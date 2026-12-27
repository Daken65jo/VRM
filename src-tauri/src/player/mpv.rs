use libloading::Library;
use std::{
    ffi::{c_char, c_void, CString},
    path::Path,
};
type Handle = *mut c_void;
type Set = unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> i32;
type Cmd = unsafe extern "C" fn(Handle, *const *const c_char) -> i32;
type Get = unsafe extern "C" fn(Handle, *const c_char, i32, *mut c_void) -> i32;
#[repr(C)]
struct Event {
    id: i32,
    error: i32,
    userdata: u64,
    data: *mut c_void,
}
pub struct Mpv {
    handle: Handle,
    set: Set,
    cmd: Cmd,
    get: Get,
    wait: unsafe extern "C" fn(Handle, f64) -> *const Event,
    destroy: unsafe extern "C" fn(Handle),
    _lib: Library,
}
fn check(code: i32) -> Result<(), String> {
    if code < 0 {
        Err(format!("libmpv ({code})"))
    } else {
        Ok(())
    }
}
fn c(s: &str) -> CString {
    CString::new(s).expect("invalid null in media argument")
}
pub fn graph(values: &[f64]) -> String {
    let mut filters = String::new();
    let mut pads = String::new();
    for (i, v) in values.iter().take(3).enumerate() {
        let n = i + 1;
        filters.push_str(&format!("[aid{n}]volume={}[a{n}];", v.clamp(0., 2.)));
        pads.push_str(&format!("[a{n}]"));
    }
    match values.len() {
        0 => String::new(),
        1 => format!("{filters}{pads}alimiter=latency=1[ao]"),
        n => format!(
            "{filters}{pads}amix=inputs={}:duration=first:normalize=0,alimiter=latency=1[ao]",
            n.min(3)
        ),
    }
}
impl Drop for Mpv {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.handle) }
    }
}
impl Mpv {
    pub fn new(dll: &Path, wid: usize, mix: &[f64]) -> Result<Self, String> {
        unsafe {
            let lib = Library::new(dll).map_err(|e| e.to_string())?;
            macro_rules! sym {
                ($name:literal,$ty:ty) => {
                    *lib.get::<$ty>($name).map_err(|e| e.to_string())?
                };
            }
            let create = sym!(b"mpv_create", unsafe extern "C" fn() -> Handle);
            let init = sym!(b"mpv_initialize", unsafe extern "C" fn(Handle) -> i32);
            let opt = sym!(b"mpv_set_option_string", Set);
            let set = sym!(b"mpv_set_property_string", Set);
            let cmd = sym!(b"mpv_command", Cmd);
            let get = sym!(b"mpv_get_property", Get);
            let wait = sym!(
                b"mpv_wait_event",
                unsafe extern "C" fn(Handle, f64) -> *const Event
            );
            let destroy = sym!(b"mpv_terminate_destroy", unsafe extern "C" fn(Handle));
            let handle = create();
            if handle.is_null() {
                return Err("mpv_create".into());
            }
            let mpv = Self {
                handle,
                set,
                cmd,
                get,
                wait,
                destroy,
                _lib: lib,
            };
            let option = |key: &str, value: &str| {
                check(opt(handle, c(key).as_ptr(), c(value).as_ptr()))
                    .map_err(|e| format!("{key} {e}"))
            };
            for (key, val) in [
                ("config", "no"),
                ("load-scripts", "no"),
                ("ytdl", "no"),
                ("input-default-bindings", "no"),
                ("input-vo-keyboard", "no"),
                ("audio-file-auto", "no"),
                ("sub-auto", "no"),
                ("keep-open", "yes"),
                ("idle", "yes"),
                ("hwdec", "auto-safe"),
                ("video-sync", "audio"),
                ("hr-seek", "yes"),
                ("osd-level", "0"),
                ("terminal", "no"),
            ] {
                option(key, val)?
            }
            if wid != 0 {
                option("wid", &wid.to_string())?;
                option("vo", "gpu-next")?;
                option("gpu-api", "d3d11")?
            } else {
                option("vo", "null")?;
                option("ao", "null")?
            }
            if !mix.is_empty() {
                option("lavfi-complex", &graph(mix))?
            }
            check(init(handle))?;
            Ok(mpv)
        }
    }
    pub fn property(&self, key: &str, val: &str) -> Result<(), String> {
        unsafe { check((self.set)(self.handle, c(key).as_ptr(), c(val).as_ptr())) }
    }
    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let strings: Vec<_> = args.iter().map(|s| c(s)).collect();
        let mut ptrs: Vec<_> = strings.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        unsafe { check((self.cmd)(self.handle, ptrs.as_ptr())) }
    }
    pub fn number(&self, key: &str) -> Option<f64> {
        let mut n = 0f64;
        let ok =
            unsafe { (self.get)(self.handle, c(key).as_ptr(), 5, (&mut n as *mut f64).cast()) };
        (ok >= 0 && n.is_finite()).then_some(n)
    }
    pub fn flag(&self, key: &str) -> bool {
        let mut n = 0i32;
        unsafe {
            (self.get)(self.handle, c(key).as_ptr(), 3, (&mut n as *mut i32).cast());
        }
        n != 0
    }
    pub fn events(&self) -> Result<(), String> {
        unsafe {
            loop {
                let e = &*(self.wait)(self.handle, 0.);
                match e.id {
                    0 => return Ok(()),
                    1 => return Err("توقّف المشغّل".into()),
                    7 if !e.data.is_null() && *e.data.cast::<i32>() == 4 => {
                        return Err("تعذّر تشغيل المقطع".into())
                    }
                    _ => (),
                }
            }
        }
    }
}
#[test]
fn mixers() {
    assert_eq!(graph(&[]), "");
    assert_eq!(
        graph(&[0.]),
        "[aid1]volume=0[a1];[a1]alimiter=latency=1[ao]"
    );
    assert_eq!(graph(&[0.5,1.]),"[aid1]volume=0.5[a1];[aid2]volume=1[a2];[a1][a2]amix=inputs=2:duration=first:normalize=0,alimiter=latency=1[ao]");
    assert_eq!(graph(&[1.,0.,2.]),"[aid1]volume=1[a1];[aid2]volume=0[a2];[aid3]volume=2[a3];[a1][a2][a3]amix=inputs=3:duration=first:normalize=0,alimiter=latency=1[ao]")
}

#[test]
#[ignore = "requires FFmpeg and libmpv"]
fn real_player() {
    let path = std::env::temp_dir().join(format!("vrm-player-{}.mkv", std::process::id()));
    let mut ff = crate::capture::encoder::command(Path::new("runtime/ffmpeg.exe"));
    assert!(ff
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=stereo",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "1:a",
            "-map",
            "1:a",
            "-t",
            "5",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "-y"
        ])
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let dll = std::env::current_dir().unwrap().join("player/libmpv-2.dll");
    let m = Mpv::new(&dll, 0, &[1., 1., 1.]).unwrap();
    m.command(&["loadfile", path.to_str().unwrap()]).unwrap();
    for _ in 0..50 {
        std::thread::sleep(std::time::Duration::from_millis(60));
        m.events().unwrap();
        if m.number("time-pos").unwrap_or_default() > 0.1 {
            break;
        }
    }
    assert!(m.number("time-pos").unwrap_or_default() > 0.1);
    m.property("lavfi-complex", &graph(&[0., 0.5, 1.])).unwrap();
    m.property("pause", "yes").unwrap();
    m.command(&["seek", "2", "absolute+exact"]).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(250));
    m.events().unwrap();
    assert!(m.flag("pause"));
    assert!(m.number("time-pos").is_some_and(|t| (t - 2.).abs() < 0.1));
    drop(m);
    std::fs::remove_file(path).unwrap();
}
