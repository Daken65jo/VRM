mod db;
mod media;
pub mod waveforms;
use base64::Engine;
use db::Db;
use notify_debouncer_mini::{new_debouncer, DebounceEventResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{mpsc, Mutex},
    thread,
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Serialize, Deserialize, Clone)]
pub struct Track {
    index: u64,
    title: String,
    codec: String,
    channels: u64,
}
#[derive(Default, Serialize)]
pub struct Clip {
    id: i64,
    file_path: String,
    file_name: String,
    game_name: String,
    created_at: i64,
    modified_at: i64,
    size_bytes: u64,
    duration_ms: u64,
    width: u64,
    height: u64,
    fps: f64,
    video_codec: String,
    audio: Vec<Track>,
    is_favorite: bool,
    thumb_path: String,
}
#[derive(Default, Deserialize)]
pub struct Filter {
    search: String,
    sort: String,
    game: Option<String>,
    favorite: bool,
    offset: usize,
}
#[derive(Serialize)]
pub struct Page {
    groups: Vec<(String, usize, usize)>,
    total: usize,
    clips: Vec<Clip>,
}
enum Job {
    Root(String),
    Paths(String, Vec<PathBuf>),
}
pub struct Library {
    root: Mutex<String>,
    db: Mutex<Db>,
    tx: mpsc::Sender<Job>,
}
fn normalize_root(path: &str) -> String {
    Path::new(path)
        .components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .into_owned()
}
impl Library {
    pub fn set(&self, path: &str) {
        let normalized = normalize_root(path);
        let mut root = self.root.lock().unwrap();
        if *root != normalized {
            *root = normalized;
            let _ = self.tx.send(Job::Root(root.clone()));
        }
    }
    pub fn clip(&self, id: i64) -> Result<(PathBuf, usize), String> {
        let root = self.root.lock().unwrap().clone();
        let (p, json, _) = self.db.lock().unwrap().path(&root, id).map_err(err)?;
        let p = PathBuf::from(p);
        if !p.is_file()
            || !media::video(&p)
            || !p
                .canonicalize()
                .map_err(err)?
                .starts_with(fs::canonicalize(root).map_err(err)?)
        {
            return Err("الملف غير متاح في مجلد الحفظ".into());
        }
        Ok((
            p,
            serde_json::from_str::<Vec<Track>>(&json)
                .map_err(err)?
                .len(),
        ))
    }
    pub fn contains(&self, path: &Path) -> bool {
        let root = self.root.lock().unwrap().clone();
        let Ok(canon_root) = fs::canonicalize(&root) else {
            return false;
        };
        let Ok(canon_path) = fs::canonicalize(path) else {
            return false;
        };
        canon_path.starts_with(canon_root)
    }
    pub fn reindex(&self, path: PathBuf) {
        let root = self.root.lock().unwrap().clone();
        let _ = self.tx.send(Job::Paths(root, vec![path]));
    }
}
fn err(e: impl ToString) -> String {
    e.to_string()
}
pub fn setup(app: &AppHandle, root: &str) -> Result<(), Box<dyn std::error::Error>> {
    let dir = app.path().local_data_dir()?.join("VRM");
    fs::create_dir_all(dir.join("thumbs"))?;
    let (tx, rx) = mpsc::channel();
    let reader = Db::open(&dir)?;
    let worker = Db::open(&dir)?;
    app.manage(Library {
        db: Mutex::new(reader),
        root: Mutex::default(),
        tx: tx.clone(),
    });
    let handle = app.clone();
    let bin = app.path().resource_dir()?.join("runtime");
    thread::spawn(move || work(handle, worker, bin, tx, rx));
    app.state::<Library>().set(root);
    Ok(())
}
fn enqueue(p: &Path, q: &mut VecDeque<PathBuf>, pending: &mut HashSet<PathBuf>) {
    if media::video(p) && pending.insert(p.into()) {
        q.push_back(p.into())
    }
}
fn scan(p: &Path, q: &mut VecDeque<PathBuf>, pending: &mut HashSet<PathBuf>) {
    for item in walkdir::WalkDir::new(p)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if item.file_type().is_file() {
            enqueue(item.path(), q, pending)
        }
    }
}
fn index(db: &Db, bin: &Path, root: &str, p: &Path) -> Result<bool, String> {
    let path = p.to_string_lossy();
    let m = match p.symlink_metadata() {
        Ok(m) if m.is_file() => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return db.remove(root, &path).map(|n| n > 0).map_err(err)
        }
        _ => return Ok(false),
    };
    if db.current(root, &path, &m) {
        return Ok(false);
    }
    let mut c = media::probe(bin, Path::new(root), p, &m);
    let name = format!(
        "{:x}.webp",
        Sha256::digest(format!("{}\0{}\0{}", path, c.modified_at, c.size_bytes))
    );
    let thumb = db.thumbs.join(name);
    if media::thumbnail(bin, p, &thumb, c.duration_ms) {
        c.thumb_path = thumb.to_string_lossy().into()
    }
    if !p.is_file() {
        let _ = fs::remove_file(&thumb);
        return Ok(false);
    }
    db.upsert(root, &c).map_err(err)?;
    Ok(true)
}
fn work(app: AppHandle, db: Db, bin: PathBuf, tx: mpsc::Sender<Job>, rx: mpsc::Receiver<Job>) {
    let mut root = String::new();
    let mut queue = VecDeque::new();
    let mut pending = HashSet::new();
    let mut watch = None;
    let _ = db.sweep();
    loop {
        let job = if queue.is_empty() {
            rx.recv().ok()
        } else {
            rx.try_recv().ok()
        };
        match job {
            Some(Job::Root(folder)) => {
                drop(watch.take());
                queue.clear();
                pending.clear();
                root = folder;
                let base = Path::new(&root);
                let _ = app.emit("library-change", ());
                if !base.is_absolute() || fs::create_dir_all(base).is_err() {
                    let _ = app.emit("library-error", "تعذّر الوصول إلى مجلد الحفظ");
                    continue;
                }
                let sender = tx.clone();
                let key = root.clone();
                match new_debouncer(
                    Duration::from_millis(500),
                    move |res: DebounceEventResult| {
                        if let Ok(events) = res {
                            let _ = sender.send(Job::Paths(
                                key.clone(),
                                events.into_iter().map(|e| e.path).collect(),
                            ));
                        }
                    },
                )
                .and_then(|mut d| {
                    d.watcher().watch(base, notify::RecursiveMode::Recursive)?;
                    Ok(d)
                }) {
                    Ok(w) => watch = Some(w),
                    Err(_) => {
                        let _ = app.emit("library-error", "تعذّر تفعيل مراقبة المجلد");
                    }
                }
                scan(base, &mut queue, &mut pending);
                let _ = db.prune(&root);
                let _ = app.emit("library-change", ());
            }
            Some(Job::Paths(key, paths)) if root == key => {
                for p in paths {
                    if !p.starts_with(&root) || p == Path::new(&root) {
                        continue;
                    }
                    if p.is_dir() {
                        scan(&p, &mut queue, &mut pending)
                    } else if matches!(p.try_exists(), Ok(false)) {
                        if db.remove(&root, &p.to_string_lossy()).unwrap_or(0) > 0 {
                            let _ = app.emit("library-change", ());
                        }
                    } else {
                        enqueue(&p, &mut queue, &mut pending)
                    }
                }
            }
            Some(_) => (),
            None => {
                let Some(p) = queue.pop_front() else { break };
                pending.remove(&p);
                match index(&db, &bin, &root, &p) {
                    Ok(true) => {
                        let _ = app.emit("library-change", ());
                        thread::sleep(Duration::from_millis(85))
                    }
                    Err(e) => {
                        let _ = app.emit("library-error", e);
                    }
                    _ => (),
                }
            }
        }
    }
}
#[tauri::command]
pub async fn clips(state: State<'_, Library>, filter: Filter) -> Result<Page, String> {
    let root = state.root.lock().unwrap().clone();
    let result = state.db.lock().unwrap().list(&root, &filter).map_err(err);
    result
}
#[tauri::command]
pub async fn thumbnail(state: State<'_, Library>, id: i64) -> Result<String, String> {
    let root = state.root.lock().unwrap().clone();
    let path = {
        let db = state.db.lock().unwrap();
        let p = PathBuf::from(db.path(&root, id).map_err(err)?.2);
        if p.parent() != Some(db.thumbs.as_path()) || p.extension().is_none_or(|s| s != "webp") {
            return Err("missing thumbnail".into());
        }
        p
    };
    let bytes = fs::read(path).map_err(err)?;
    Ok(format!(
        "data:image/webp;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}
#[tauri::command]
pub async fn clip_action(
    app: AppHandle,
    state: State<'_, Library>,
    id: i64,
    action: String,
    tag: Option<String>,
) -> Result<(), String> {
    let root = state.root.lock().unwrap().clone();
    match action.as_str() {
        "folder" => {
            let (p, _) = state.clip(id)?;
            Command::new("explorer.exe")
                .arg("/select,")
                .arg(p)
                .spawn()
                .map_err(err)?;
            return Ok(());
        }
        "trash" => {
            let (p, _) = state.clip(id)?;
            let path = p.to_string_lossy().to_string();
            tauri::async_runtime::spawn_blocking(move || trash::delete(p))
                .await
                .map_err(err)?
                .map_err(err)?;
            state.db.lock().unwrap().remove(&root, &path).map_err(err)?;
        }
        "favorite" | "tag" => {
            let value = if action == "tag" {
                Some(
                    tag.as_deref()
                        .map(str::trim)
                        .filter(|v| !v.is_empty() && v.len() <= 512)
                        .ok_or("أدخل اسم اللعبة")?,
                )
            } else {
                None
            };
            state
                .db
                .lock()
                .unwrap()
                .edit(&root, id, value)
                .map_err(err)?;
        }
        _ => return Err("إجراء غير صالح".into()),
    }
    app.emit("library-change", ()).map_err(err)
}
