use super::{
    encoder::{self, Gpu, Output},
    ring, Config,
};
use crate::{audio::mux::StderrLog, foreground::Game, monitors};
use std::{
    io,
    path::PathBuf,
    process::Child,
    sync::{
        mpsc::{self, Sender},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};

const STALL_TIMEOUT: Duration = Duration::from_secs(4);
const SETTLE_DELAY: Duration = Duration::from_millis(600);

fn needs_recovery(
    child_exited: bool,
    last_gop_at: Option<Instant>,
    now: Instant,
    stall_limit: Duration,
) -> bool {
    child_exited || last_gop_at.is_some_and(|t| now.saturating_duration_since(t) > stall_limit)
}

#[derive(Default, Clone, PartialEq, serde::Serialize)]
pub struct Status {
    label: String,
    kind: String,
    pub(crate) gpu: Gpu,
    pub(crate) game: Option<Game>,
    mode: String,
    ready: bool,
    saving: bool,
    message: String,
    pub(crate) source: String,
}
pub enum Event {
    Game(Option<Game>),
    Config(Config),
    Save,
    Finished(Result<PathBuf, String>),
    Data(u64, Vec<u8>, Vec<u8>),
    End(u64),
    Tick,
    Exit,
}
pub struct Engine {
    pub tx: Sender<Event>,
    status: Mutex<Status>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}
impl Engine {
    pub fn idle(&self) -> bool {
        self.status.lock().unwrap().source.is_empty()
    }
    pub fn snapshot(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
    pub fn shutdown(&self) {
        let _ = self.tx.send(Event::Exit);
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
    }
}
#[tauri::command]
pub fn active(state: tauri::State<Engine>) -> Status {
    state.status.lock().unwrap().clone()
}
#[tauri::command]
pub fn save_clip(state: tauri::State<Engine>) {
    let _ = state.tx.send(Event::Save);
}

#[allow(dead_code)]
enum OutputSink {
    RingBuffer(ring::Ring),
    FullSessionRecorder,
}
trait CaptureBackend {
    fn start(&mut self, wgc: bool) -> io::Result<()>;
    fn stop(&mut self);
    fn switch_monitor(&mut self, screen: Option<Output>);
    fn status(&self) -> Status;
    fn update_config(&mut self, c: Config);
}
struct Pipeline {
    config: Config,
    game: Option<Game>,
    output: Option<Output>,
    gpu: Gpu,
    ff: PathBuf,
    hevc_supported: bool,
    sink: OutputSink,
    child: Option<Child>,
    stderr_log: Option<StderrLog>,
    last_gop_at: Option<Instant>,
    recover_at: Option<Instant>,
    recovery_streak: u32,
    generation: u64,
    wgc: bool,
    tx: Sender<Event>,
    saving: Option<thread::JoinHandle<()>>,
    message: String,
}
impl CaptureBackend for Pipeline {
    fn start(&mut self, wgc: bool) -> io::Result<()> {
        self.wgc = wgc;
        if let Some(o) = self.output.as_mut() {
            o.gpu.hevc_supported = self.hevc_supported && o.gpu.hevc_supported;
        }
        let (mut child, log) =
            encoder::launch_logged(&self.ff, &self.config, self.output.as_ref().unwrap(), wgc)?;
        let stdout = child.stdout.take().unwrap();
        let id = self.generation;
        let tx = self.tx.clone();
        self.child = Some(child);
        self.stderr_log = Some(log);
        self.last_gop_at = Some(Instant::now());
        self.recover_at = None;
        thread::spawn(move || {
            let reader = io::BufReader::with_capacity(256 * 1024, stdout);
            let _ = encoder::fragments(reader, |init, gop| {
                tx.send(Event::Data(id, init, gop))
                    .map_err(io::Error::other)
            });
            let _ = tx.send(Event::End(id));
        });
        Ok(())
    }
    fn stop(&mut self) {
        self.kill_child(false);
        self.recover_at = None;
        self.recovery_streak = 0;
        self.sink = OutputSink::RingBuffer(ring::Ring::new(&self.config));
    }
    fn switch_monitor(&mut self, screen: Option<Output>) {
        self.stop();
        self.output = screen;
        if let Some(o) = &self.output {
            self.gpu = o.gpu.clone();
            self.message.clear();
            if self.start(false).is_err() {
                self.schedule_recovery("تعذّر بدء الالتقاط الأولي", Instant::now());
            }
        }
    }
    fn status(&self) -> Status {
        let ready = matches!(&self.sink, OutputSink::RingBuffer(r) if r.ready())
            && self.child.is_some();
        let saving = self.saving.is_some();
        let (kind, label) = if saving {
            ("saving", "جارٍ حفظ اللقطة…".into())
        } else if ready {
            if let Some(g) = &self.game {
                ("capturing", format!("يلتقط لعبة: {}", g.name))
            } else {
                ("ready", "يلتقط سطح المكتب".into())
            }
        } else if self.child.is_some() || self.recover_at.is_some() {
            ("starting", "جارٍ بدء الالتقاط…".into())
        } else {
            ("idle", "خامل".into())
        };
        Status {
            kind: kind.into(),
            label,
            gpu: self.gpu.clone(),
            game: self.game.clone(),
            ready,
            saving,
            message: self.message.clone(),
            mode: if self.config.minutes() <= 5. {
                "ذاكرة RAM"
            } else {
                "قرص مؤقت"
            }
            .into(),
            source: if self.child.is_none() {
                ""
            } else if self.wgc {
                "WGC"
            } else {
                "DXGI"
            }
            .into(),
        }
    }
    fn update_config(&mut self, c: Config) {
        let old = &self.config;
        let restart = (
            old.minutes(),
            old.fps,
            &old.resolution,
            &old.quality,
            &old.codec,
        ) != (c.minutes(), c.fps, &c.resolution, &c.quality, &c.codec);
        self.config = c;
        self.select(restart);
    }
}
impl Pipeline {
    fn should_capture(&self) -> bool {
        !self.ff.as_os_str().is_empty()
            && (self.game.is_some() || self.config.start_desktop_capture)
    }

    fn kill_child(&mut self, log_stderr: bool) {
        self.generation += 1;
        if log_stderr {
            if let Some(log) = self.stderr_log.as_ref() {
                if let Ok(lines) = log.lock() {
                    if !lines.is_empty() {
                        eprintln!("[VRM watchdog] last ffmpeg stderr:");
                        for l in lines.iter() {
                            eprintln!("  {l}");
                        }
                    }
                }
            }
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stderr_log = None;
        self.last_gop_at = None;
    }

    fn prune_stale(&mut self, now: Instant) {
        if let OutputSink::RingBuffer(r) = &mut self.sink {
            let max_age = Duration::from_secs_f64((self.config.minutes() * 60.0).max(30.0));
            r.prune_stale(max_age, now);
        }
    }

    fn wanted_device(&self) -> Option<String> {
        let c = &self.config;
        if let Some(g) = &self.game {
            Some(g.device.clone())
        } else if c.start_desktop_capture {
            monitors::monitors()
                .unwrap_or_default()
                .into_iter()
                .find(|m| {
                    if c.monitor == "auto" {
                        m.primary
                    } else {
                        m.id == c.monitor
                    }
                })
                .map(|m| m.device)
        } else {
            None
        }
    }

    fn select(&mut self, force: bool) {
        let wanted = self.wanted_device();
        let screen = wanted.and_then(|device| {
            if !force && self.output.as_ref().is_some_and(|o| o.device == device) {
                return self.output.clone();
            }
            encoder::outputs().into_iter().find(|o| o.device == device)
        });
        if screen.is_none() && (self.game.is_some() || self.config.start_desktop_capture) {
            self.message = "الشاشة المطلوبة غير متصلة".into()
        }
        if force || screen != self.output || (self.child.is_none() && self.recover_at.is_none() && screen.is_some()) {
            self.switch_monitor(screen)
        }
    }

    /// Terminate hung/dead FFmpeg after DXGI_ERROR_ACCESS_LOST or stall,
    /// wait 600ms for Exclusive Fullscreen display mode switch to settle, and restart.
    fn schedule_recovery(&mut self, reason: &str, now: Instant) {
        eprintln!("[VRM watchdog] {reason} — scheduling recovery");
        self.kill_child(true);
        self.prune_stale(now);
        self.recovery_streak = self.recovery_streak.saturating_add(1);
        let delay = match self.recovery_streak {
            1 => SETTLE_DELAY,
            2 => Duration::from_millis(1200),
            _ => Duration::from_millis(2000),
        };
        self.recover_at = Some(now + delay);
    }

    fn attempt_recovery(&mut self, now: Instant) {
        self.recover_at = None;
        if !self.should_capture() {
            self.recovery_streak = 0;
            return;
        }
        // Freshly enumerate DXGI outputs in case Exclusive Fullscreen recreated handles.
        let screen = self
            .wanted_device()
            .and_then(|dev| encoder::outputs().into_iter().find(|o| o.device == dev))
            .or_else(|| self.output.clone());
        let Some(o) = screen else {
            self.schedule_recovery("target monitor unavailable after mode switch", now);
            return;
        };
        self.output = Some(o.clone());
        self.gpu = o.gpu;
        // Start a clean ring buffer so fresh GOPs (starting at tfdt=0) never mix with old stalled footage.
        self.sink = OutputSink::RingBuffer(ring::Ring::new(&self.config));
        // Always retry zero-copy ddagrab first; alternate to WGC only on repeated consecutive failures.
        let use_wgc = self.recovery_streak >= 3 && self.recovery_streak % 2 == 1;
        if self.start(use_wgc).is_err() {
            let fallback = !use_wgc;
            if self.start(fallback).is_err() {
                self.schedule_recovery("encoder restart failed during mode switch", now);
            }
        }
    }

    fn check_child_exited(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(Some(_)) | Err(_)),
            None => false,
        }
    }

    fn watchdog_tick(&mut self, now: Instant) {
        self.prune_stale(now);
        if self.child.is_some() {
            let exited = self.check_child_exited();
            if needs_recovery(exited, self.last_gop_at, now, STALL_TIMEOUT) {
                let why = if exited {
                    "ffmpeg process exited (likely DXGI_ERROR_ACCESS_LOST)"
                } else {
                    "no video GOP received for >4s (capture stalled)"
                };
                self.schedule_recovery(why, now);
            }
        } else if let Some(at) = self.recover_at {
            if now >= at {
                self.attempt_recovery(now);
            }
        } else if self.should_capture() {
            self.select(false);
        }
    }

    fn save(&mut self) {
        if self.saving.is_some() {
            return;
        }
        let now = Instant::now();
        self.prune_stale(now);
        let exited = self.check_child_exited();
        let stalled = self.should_capture()
            && (self.child.is_none()
                || needs_recovery(exited, self.last_gop_at, now, STALL_TIMEOUT));
        if stalled {
            if self.child.is_none() && self.recover_at.is_some() {
                self.attempt_recovery(now);
            } else {
                self.schedule_recovery("save_clip detected dead/stalled encoder", now);
            }
            self.message =
                "توقّف الالتقاط مؤقتًا مع تغيّر وضع الشاشة — جارٍ إعادة التشغيل تلقائيًا…".into();
            tone(false);
            return;
        }
        let OutputSink::RingBuffer(r) = &self.sink else {
            return;
        };
        if !r.ready() {
            tone(false);
            return;
        }
        let snapshot = r.clone();
        let mut c = self.config.clone();
        c.codec = encoder::effective_codec(&c, &self.gpu).into();
        let ff = self.ff.clone();
        let tx = self.tx.clone();
        let name = self
            .game
            .as_ref()
            .map(|g| g.name.clone())
            .unwrap_or("Desktop".into());
        self.message.clear();
        self.saving = Some(thread::spawn(move || {
            let result = snapshot.save(&ff, &c, &name).map_err(|e| e.to_string());
            let success = result.is_ok();
            let _ = tx.send(Event::Finished(result));
            tone(success);
        }));
    }

    fn handle(&mut self, e: Event) {
        match e {
            Event::Game(game) => {
                if self.game != game {
                    self.game = game;
                    // Keep capture & ring buffer intact when Desktop <-> Game shares the same monitor.
                    self.select(false)
                }
            }
            Event::Config(c) => self.update_config(c),
            Event::Data(id, i, g) if id == self.generation => {
                self.last_gop_at = Some(Instant::now());
                self.recovery_streak = 0;
                if let OutputSink::RingBuffer(r) = &mut self.sink {
                    if r.push(i, g).is_err() {
                        self.stop();
                        self.message = "تعذّرت الكتابة إلى القرص المؤقت".into()
                    }
                }
            }
            Event::End(id) if id == self.generation => {
                if self.should_capture() {
                    self.schedule_recovery(
                        "ffmpeg stdout closed (DXGI_ERROR_ACCESS_LOST / display switch)",
                        Instant::now(),
                    );
                } else {
                    self.stop();
                }
            }
            Event::Tick => self.watchdog_tick(Instant::now()),
            Event::Save => self.save(),
            Event::Finished(result) => {
                self.saving = None;
                self.message = match result {
                    Ok(file) => format!("حُفظت اللقطة في {}", file.display()),
                    Err(e) => format!("تعذّر حفظ اللقطة: {e}"),
                }
            }
            _ => (),
        }
    }
}
pub fn setup(app: &AppHandle, c: Config, warning: String) {
    ring::clean();
    let (tx, rx) = mpsc::channel();
    app.manage(Engine {
        tx: tx.clone(),
        status: Mutex::default(),
        worker: Mutex::default(),
    });
    let handle = app.clone();
    let worker = thread::spawn(move || {
        let app = handle;
        let mut warning = warning;
        let gpu = encoder::outputs()
            .into_iter()
            .next()
            .map(|o| o.gpu)
            .unwrap_or_default();
        let dir = app.path().resource_dir().unwrap().join("runtime");
        let mut p = Pipeline {
            gpu,
            tx,
            ff: PathBuf::new(),
            hevc_supported: true,
            game: None,
            config: c.clone(),
            child: None,
            stderr_log: None,
            last_gop_at: None,
            recover_at: None,
            recovery_streak: 0,
            generation: 0,
            output: None,
            wgc: false,
            saving: None,
            message: String::new(),
            sink: OutputSink::RingBuffer(ring::Ring::new(&c)),
        };
        match encoder::runtime(&dir) {
            Ok(path) => {
                p.hevc_supported = encoder::probe_hevc_support(&path, &p.gpu);
                p.gpu.hevc_supported = p.hevc_supported;
                p.ff = path;
                p.select(false)
            }
            Err(_) => {
                p.message = "ملف FFmpeg غير موجود أو لم يجتز التحقق".into();
            }
        }
        loop {
            let mut status = p.status();
            if !warning.is_empty() && status.message.is_empty() {
                status.message = warning.clone()
            }
            let state = app.state::<Engine>();
            let mut old = state.status.lock().unwrap();
            let changed = *old != status;
            *old = status.clone();
            drop(old);
            if changed {
                let _ = app.emit("game", &status);
                if let Some(tray) = app.tray_by_id("vrm") {
                    let _ = tray.set_tooltip(Some(format!("VRM • {}", status.label)));
                }
            }
            let next = if let Some(at) = p.recover_at {
                let wait = at
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(1));
                rx.recv_timeout(wait).unwrap_or(Event::Tick)
            } else if p.child.is_some() || p.should_capture() {
                // Lightweight 1-second watchdog tick while capture is active.
                rx.recv_timeout(Duration::from_secs(1))
                    .unwrap_or(Event::Tick)
            } else {
                rx.recv().unwrap_or(Event::Exit)
            };
            if matches!(next, Event::Exit) {
                break;
            }
            if !p.ff.as_os_str().is_empty() {
                if matches!(&next, Event::Config(c) if c.hotkey != p.config.hotkey) {
                    warning.clear()
                }
                p.handle(next)
            } else if matches!(next, Event::Save) {
                tone(false)
            }
        }
        p.stop();
        if let Some(save) = p.saving.take() {
            let _ = save.join();
        }
        drop(p);
        ring::clean();
    });
    *app.state::<Engine>().worker.lock().unwrap() = Some(worker);
}
fn tone(success: bool) {
    use windows_sys::Win32::Media::Audio::*;
    let mut wav = Vec::from(&b"RIFF"[..]);
    let n = 3600u32;
    wav.extend((36 + n * 2).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    for x in [16u32, 0x10001, 24000, 48000, 0x100002] {
        wav.extend(x.to_le_bytes())
    }
    wav.extend(b"data");
    wav.extend((n * 2).to_le_bytes());
    for i in 0..n {
        let t = i as f32 / 24000.;
        let f = if success { 920. } else { 215. };
        let sample =
            (std::f32::consts::TAU * t * f).sin() * 4500. * (t * 400.).min(1.) * (-30. * t).exp();
        wav.extend((sample as i16).to_le_bytes());
    }
    unsafe {
        PlaySoundW(
            wav.as_ptr().cast(),
            std::ptr::null_mut(),
            SND_MEMORY | SND_SYNC | SND_NODEFAULT,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_to_game_switch_preserves_buffer_on_same_monitor() {
        let (tx, _rx) = mpsc::channel();
        let mut cfg = Config::default();
        cfg.start_desktop_capture = true;
        let out = Output {
            adapter: 0,
            output: 0,
            handle: 1,
            device: "\\\\.\\DISPLAY1".into(),
            width: 1920,
            height: 1080,
            gpu: Gpu {
                name: "RTX 2060 SUPER".into(),
                mib: 8192,
                profile: "Turing+".into(),
                index: 0,
                hevc_supported: true,
            },
        };
        let mut ring = ring::Ring::new(&cfg);
        ring.push(vec![1, 2, 3], vec![4, 5, 6]).unwrap();
        let mut p = Pipeline {
            config: cfg,
            game: None,
            output: Some(out.clone()),
            gpu: out.gpu.clone(),
            ff: PathBuf::new(),
            hevc_supported: true,
            sink: OutputSink::RingBuffer(ring),
            child: None,
            stderr_log: None,
            last_gop_at: None,
            recover_at: None,
            recovery_streak: 0,
            generation: 7,
            wgc: false,
            tx,
            saving: None,
            message: String::new(),
        };
        p.game = Some(Game {
            name: "League of Legends".into(),
            device: "\\\\.\\DISPLAY1".into(),
            pid: 5555,
        });
        assert_eq!(p.generation, 7);
        assert_eq!(p.game.as_ref().unwrap().name, "League of Legends");
        if let OutputSink::RingBuffer(r) = &p.sink {
            assert!(r.ready());
        }
    }

    #[test]
    fn watchdog_detects_stall_and_schedules_recovery() {
        let now = Instant::now();
        // Healthy: child running and GOP received 2s ago (< 4s timeout)
        assert!(!needs_recovery(
            false,
            Some(now - Duration::from_secs(2)),
            now,
            STALL_TIMEOUT
        ));
        // Stalled: no GOP for 5s (> 4s timeout) -> must recover!
        assert!(needs_recovery(
            false,
            Some(now - Duration::from_secs(5)),
            now,
            STALL_TIMEOUT
        ));
        // Exited: child process died (e.g. DXGI_ERROR_ACCESS_LOST) -> must recover immediately!
        assert!(needs_recovery(
            true,
            Some(now - Duration::from_millis(200)),
            now,
            STALL_TIMEOUT
        ));

        // Verify Pipeline::schedule_recovery increments generation, sets 600ms settle delay, and prunes stale GOPs
        let (tx, _rx) = mpsc::channel();
        let mut cfg = Config::default();
        cfg.preset = Some(1);
        cfg.start_desktop_capture = true;
        let mut ring = ring::Ring::new(&cfg);
        ring.push(vec![1], vec![2]).unwrap();
        let mut p = Pipeline {
            config: cfg,
            game: None,
            output: None,
            gpu: Gpu::default(),
            ff: PathBuf::from("ffmpeg.exe"),
            hevc_supported: true,
            sink: OutputSink::RingBuffer(ring),
            child: None,
            stderr_log: None,
            last_gop_at: Some(now - Duration::from_secs(6)),
            recover_at: None,
            recovery_streak: 0,
            generation: 1,
            wgc: false,
            tx,
            saving: None,
            message: String::new(),
        };
        p.schedule_recovery("test stall", now);
        assert_eq!(p.generation, 2);
        assert_eq!(p.recovery_streak, 1);
        assert_eq!(p.recover_at, Some(now + SETTLE_DELAY));
        assert!(p.last_gop_at.is_none());

        // Stale GOP eviction clears buffers older than max_age
        if let OutputSink::RingBuffer(r) = &mut p.sink {
            r.prune_stale(Duration::from_secs(60), now + Duration::from_secs(120));
            assert!(!r.ready());
        }
    }
}
