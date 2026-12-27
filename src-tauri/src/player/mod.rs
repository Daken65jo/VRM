mod mpv;
use crate::library::Library;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{mpsc, Mutex},
    thread,
    time::Duration,
};
use tauri::{Emitter, State, WebviewWindow};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
type Rect = [i32; 4];
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    Bounds(Rect),
    Pause(bool),
    Seek(f64),
    Scrub(f64),
    Speed(f64),
    Mix(Vec<f64>),
    Close,
}
pub struct Player(Mutex<Option<(String, Child)>>);
impl Default for Player {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}
fn stop(mut child: Child) {
    child.stdin.take();
    thread::spawn(move || {
        for _ in 0..40 {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(25))
        }
        let _ = child.kill();
        let _ = child.wait();
    });
}
impl Player {
    pub fn close(&self) {
        if let Some((_, child)) = self.0.lock().unwrap().take() {
            stop(child)
        }
    }
}
fn err(e: impl ToString) -> String {
    e.to_string()
}
#[tauri::command]
pub fn preview_open(
    window: WebviewWindow,
    library: State<Library>,
    player: State<Player>,
    id: i64,
    token: String,
    bounds: Rect,
) -> Result<(), String> {
    let (file, n) = library.clip(id)?;
    let hwnd = window.hwnd().map_err(err)?.0 as usize;
    player.close();
    let mut child = Command::new(std::env::current_exe().map_err(err)?)
        .creation_flags(0x08000000)
        .arg("--clip-preview")
        .arg(hwnd.to_string())
        .arg(n.min(3).to_string())
        .arg(serde_json::to_string(&bounds).unwrap())
        .arg(file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(err)?;
    let out = child.stdout.take().unwrap();
    *player.0.lock().unwrap() = Some((token.clone(), child));
    thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Ok(data) = serde_json::from_str::<serde_json::Value>(&line) {
                let _ = window.emit("preview-state", (&token, data));
            }
        }
        let _ = window.emit("preview-state", (&token, serde_json::json!({"ended":true})));
    });
    Ok(())
}
#[tauri::command]
pub fn preview_control(
    window: WebviewWindow,
    player: State<Player>,
    token: String,
    control: Control,
) -> Result<(), String> {
    let mut guard = player.0.lock().unwrap();
    let Some((current, child)) = guard.as_mut() else {
        return Ok(());
    };
    if current != &token {
        return Ok(());
    }
    if matches!(control, Control::Close) {
        stop(guard.take().unwrap().1);
        drop(guard);
        if window.is_fullscreen().unwrap_or(false) {
            let _ = window.set_fullscreen(false);
        }
        return Ok(());
    }
    let pipe = child.stdin.as_mut().ok_or("توقّف المشغّل")?;
    writeln!(pipe, "{}", serde_json::to_string(&control).map_err(err)?).map_err(err)
}
#[tauri::command]
pub fn preview_fullscreen(window: WebviewWindow) -> Result<(), String> {
    window
        .set_fullscreen(!window.is_fullscreen().map_err(err)?)
        .map_err(err)
}
// The helper owns both the HWND and all libmpv resources. Closing stdin
// signals shutdown, including when the Tauri host exits unexpectedly.
fn surface(parent: usize, bounds: Rect) -> Result<(usize, mpsc::Sender<Rect>), String> {
    let (tx, rx) = mpsc::channel::<Rect>();
    let (ready, get) = mpsc::channel();
    thread::spawn(move || unsafe {
        let [x, y, w, h] = bounds;
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            windows_sys::w!("STATIC"),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_DISABLED | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            x,
            y,
            w,
            h,
            parent as _,
            null,
            null,
            null,
        );
        if hwnd.is_null() {
            let _ = ready.send(0);
            return;
        }
        SetWindowPos(hwnd, HWND_TOP, x, y, w, h, SWP_NOACTIVATE);
        let _ = ready.send(hwnd as usize);
        let mut msg = std::mem::zeroed();
        while IsWindow(hwnd) != 0 {
            while PeekMessageW(&mut msg, null, 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            match rx.recv_timeout(Duration::from_millis(12)) {
                Ok([x, y, w, h]) => {
                    SetWindowPos(hwnd, HWND_TOP, x, y, w, h, SWP_NOACTIVATE);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                _ => (),
            }
        }
        DestroyWindow(hwnd);
    });
    let h = get.recv().map_err(err)?;
    if h == 0 {
        return Err("تعذّر فتح نافذة العرض".into());
    }
    Ok((h, tx))
}
fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 6 {
        return Err("invalid preview".into());
    }
    let n = args[3].parse::<usize>().map_err(err)?.min(3);
    let file = PathBuf::from(&args[5]);
    if !file.is_absolute() || !file.is_file() {
        return Err("الملف غير متاح".into());
    }
    let (wid, resize) = surface(
        args[2].parse().map_err(err)?,
        serde_json::from_str(&args[4]).map_err(err)?,
    )?;
    let dll = std::env::current_exe()
        .map_err(err)?
        .with_file_name("player")
        .join("libmpv-2.dll");
    let player = mpv::Mpv::new(&dll, wid, &vec![1.; n])?;
    player.command(&["loadfile", &args[5]])?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if let Ok(c) = serde_json::from_str::<Control>(&line) {
                if tx.send(c).is_err() {
                    break;
                }
            }
        }
    });
    loop {
        player.events()?;
        match rx.recv_timeout(Duration::from_millis(125)) {
            Ok(Control::Close) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Control::Bounds(b)) => resize.send(b).map_err(err)?,
            Ok(Control::Pause(value)) => {
                if !value && player.flag("eof-reached") {
                    player.command(&["seek", "0", "absolute+exact"])?
                }
                player.property("pause", if value { "yes" } else { "no" })?
            }
            Ok(Control::Speed(v)) => player.property("speed", &v.clamp(0.5, 2.).to_string())?,
            Ok(Control::Seek(v)) => {
                player.command(&["seek", &v.max(0.).to_string(), "absolute+exact"])?
            }
            Ok(Control::Scrub(v)) => {
                player.command(&["seek", &v.max(0.).to_string(), "absolute+keyframes"])?
            }
            Ok(Control::Mix(v)) if v.len() == n && n > 0 => {
                player.property("lavfi-complex", &mpv::graph(&v))?
            }
            _ => (),
        }
        println!(
            "{}",
            serde_json::json!({"time":player.number("time-pos"),"duration":player.number("duration"),"paused":player.flag("pause")})
        );
    }
    Ok(())
}
pub fn helper() {
    if let Err(error) = run() {
        println!("{}", serde_json::json!({"error":error}))
    }
}
