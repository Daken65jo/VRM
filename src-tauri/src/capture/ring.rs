use super::{encoder, Config};
use std::{
    collections::VecDeque,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
type GopChunk = Arc<[u8]>;
static ID: AtomicU64 = AtomicU64::new(1);
fn cap(total: u64) -> usize {
    (total / 100 * 15).min(1024 * 1024 * 1024) as usize
}
fn memory() -> usize {
    unsafe {
        let mut s: MEMORYSTATUSEX = std::mem::zeroed();
        s.dwLength = std::mem::size_of_val(&s) as _;
        if GlobalMemoryStatusEx(&mut s) == 0 {
            256 << 20
        } else {
            cap(s.ullTotalPhys)
        }
    }
}
pub fn cache() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA")).join("VRM/ring_cache")
}
pub fn clean() {
    if let Ok(entries) = fs::read_dir(cache()) {
        for f in entries.flatten() {
            if f.file_name().to_string_lossy().starts_with("vrm-") {
                let _ = fs::remove_file(f.path());
            }
        }
    }
}
struct Temp(PathBuf);
impl Temp {
    fn new(dir: &Path, ext: &str) -> Self {
        Self(dir.join(format!(
            "vrm-{}-{}.{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed),
            ext
        )))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
#[derive(Clone)]
pub struct Ring {
    init: GopChunk,
    ram: VecDeque<GopChunk>,
    ram_at: VecDeque<Instant>,
    files: VecDeque<Arc<Temp>>,
    file_at: VecDeque<Instant>,
    pub(super) dir: Option<PathBuf>,
    pub(super) max: usize,
    limit: usize,
    bytes: usize,
}
impl Ring {
    pub fn new(c: &Config) -> Self {
        Self {
            init: Arc::from([]),
            ram: VecDeque::new(),
            ram_at: VecDeque::new(),
            files: VecDeque::new(),
            file_at: VecDeque::new(),
            dir: (c.minutes() > 5.).then(cache),
            max: (c.minutes() * 30.).ceil() as usize,
            limit: memory(),
            bytes: 0,
        }
    }
    pub fn ready(&self) -> bool {
        !self.ram.is_empty() || !self.files.is_empty()
    }
    /// Evict stale GOPs/chunks older than `max_age` so frozen old footage is never re-saved.
    pub fn prune_stale(&mut self, max_age: Duration, now: Instant) {
        while let Some(&ts) = self.file_at.front() {
            if now.saturating_duration_since(ts) > max_age {
                self.file_at.pop_front();
                self.files.pop_front();
            } else {
                break;
            }
        }
        while let Some(&ts) = self.ram_at.front() {
            if now.saturating_duration_since(ts) > max_age {
                self.ram_at.pop_front();
                if let Some(chunk) = self.ram.pop_front() {
                    self.bytes = self.bytes.saturating_sub(chunk.len());
                }
            } else {
                break;
            }
        }
    }
    fn file(&self, dir: &Path) -> io::Result<Arc<Temp>> {
        fs::create_dir_all(dir)?;
        let tmp = Temp::new(dir, "mp4");
        let mut f = fs::File::create_new(&tmp.0)?;
        self.write(&mut f)?;
        Ok(Arc::new(tmp))
    }
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&self.init)?;
        for g in &self.ram {
            out.write_all(g)?
        }
        Ok(())
    }
    pub fn push(&mut self, init: Vec<u8>, gop: Vec<u8>) -> io::Result<()> {
        let now = Instant::now();
        if !init.is_empty() {
            self.init = init.into()
        }
        self.bytes += gop.len();
        self.ram.push_back(gop.into());
        self.ram_at.push_back(now);
        if let Some(dir) = &self.dir {
            if self.ram.len() == 5 {
                self.files.push_back(self.file(dir)?);
                self.file_at.push_back(now);
                self.ram.clear();
                self.ram_at.clear();
                self.bytes = 0;
            }
            while self.files.len() * 5 + self.ram.len() >= self.max + 5 {
                self.files.pop_front();
                self.file_at.pop_front();
            }
        } else {
            while self.bytes > self.limit || self.ram.len() > self.max {
                self.bytes -= self.ram.pop_front().unwrap().len();
                self.ram_at.pop_front();
            }
        }
        Ok(())
    }
    pub fn save(self, ff: &Path, c: &Config, name: &str) -> io::Result<PathBuf> {
        if !self.ready() {
            return Err(io::Error::other("empty buffer"));
        }
        let name = sanitize(name);
        let dir = Path::new(&c.storage_folder).join(&name);
        fs::create_dir_all(&dir)?;
        let ext = if c.container == "MKV" { "mkv" } else { "mp4" };
        let path = dir.join(format!(
            "{}_{}.{}",
            name,
            chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"),
            ext
        ));
        let tmp = Temp::new(&dir, ext);
        let mut cmd = encoder::command(ff);
        // Stream one ftyp/moov init followed by contiguous moof/mdat GOPs in both
        // RAM and Disk modes so native B-frame PTS/DTS stay strictly monotonic
        // with zero chunk-seam shifts and zero `setts` rewriting.
        cmd.args([
            "-i",
            "pipe:0",
            "-map",
            "0",
            "-c",
            "copy",
            "-avoid_negative_ts",
            "make_zero",
        ])
        .stdin(Stdio::piped());
        crate::audio::mux::metadata(&mut cmd);
        if ext == "mp4" {
            cmd.args(["-movflags", "+faststart"]);
            if c.codec == "HEVC" {
                cmd.args(["-tag:v", "hvc1"]);
            }
        }
        let mut child = cmd.arg(&tmp.0).spawn()?;
        let written = if let Some(mut stdin) = child.stdin.take() {
            if self.dir.is_some() {
                let extra = (self.files.len() * 5 + self.ram.len()).saturating_sub(self.max);
                let mut wrote_init = false;
                let mut skip = extra;
                let mut stream_res = Ok(());
                for part in &self.files {
                    let file = match fs::File::open(&part.0) {
                        Ok(f) => io::BufReader::with_capacity(256 * 1024, f),
                        Err(e) => {
                            stream_res = Err(e);
                            break;
                        }
                    };
                    let r = encoder::fragments(file, |init, gop| {
                        if !wrote_init && !init.is_empty() {
                            stdin.write_all(&init)?;
                            wrote_init = true;
                        }
                        if skip > 0 {
                            skip -= 1;
                            return Ok(());
                        }
                        stdin.write_all(&gop)
                    });
                    if let Err(e) = r {
                        if e.kind() != io::ErrorKind::UnexpectedEof {
                            stream_res = Err(e);
                            break;
                        }
                    }
                }
                if stream_res.is_ok() {
                    if !wrote_init && !self.init.is_empty() {
                        stream_res = stdin.write_all(&self.init);
                    }
                    if stream_res.is_ok() {
                        for g in &self.ram {
                            if skip > 0 {
                                skip -= 1;
                                continue;
                            }
                            if let Err(e) = stdin.write_all(g) {
                                stream_res = Err(e);
                                break;
                            }
                        }
                    }
                }
                stream_res
            } else {
                self.write(&mut stdin)
            }
        } else {
            Ok(())
        };
        let result = child.wait()?;
        written?;
        if !result.success() {
            return Err(io::Error::other("remux failed"));
        }
        fs::hard_link(&tmp.0, &path).or_else(|_| {
            if path.exists() {
                Err(io::Error::other("duplicate clip"))
            } else {
                fs::rename(&tmp.0, &path)
            }
        })?;
        Ok(path)
    }
}
pub(crate) fn sanitize(s: &str) -> String {
    let s: String = s
        .chars()
        .take(90)
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let s = s.trim_matches([' ', '.']);
    if s.is_empty() {
        return "Desktop".into();
    }
    let stem = s.split('.').next().unwrap().trim().to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "AUX" | "NUL" | "PRN" | "CONIN$" | "CONOUT$"
    ) || (["COM", "LPT"].iter().any(|x| stem.starts_with(x))
        && stem[3..].chars().count() == 1
        && stem.ends_with(|c: char| c.is_ascii_digit() || "¹²³".contains(c)))
    {
        format!("_{s}")
    } else {
        s.into()
    }
}
#[test]
fn paths() {
    assert_eq!(sanitize(".."), "Desktop");
    assert_eq!(sanitize("NUL.txt"), "_NUL.txt");
    assert_eq!(sanitize("A:B/لعبة. "), "A_B_لعبة");
    assert_eq!(sanitize("COM1"), "_COM1")
}
#[test]
fn eviction() {
    assert_eq!(cap(16 << 30), 1 << 30);
    assert_eq!(cap(1000), 150);
    let mut r = Ring::new(&Config::default());
    r.limit = 6;
    r.max = 2;
    for i in 1..=3 {
        r.push(vec![], vec![i; 2]).unwrap()
    }
    assert_eq!(r.ram.front().unwrap()[0], 2);
    r.push(vec![], vec![4; 5]).unwrap();
    assert_eq!(r.bytes, 5);
    assert_eq!(r.ram.len(), 1)
}
#[test]
fn disk_rollover() {
    let mut r = Ring::new(&Config::default());
    let dir = std::env::temp_dir().join(format!("vrm-ring-{}", std::process::id()));
    r.dir = Some(dir.clone());
    r.max = 5;
    for _ in 0..5 {
        r.push(vec![], vec![1]).unwrap()
    }
    let snapshot = r.clone();
    for _ in 0..5 {
        r.push(vec![], vec![2]).unwrap()
    }
    assert_eq!(r.files.len(), 1);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    drop(snapshot);
    drop(r);
    fs::remove_dir(dir).unwrap()
}
