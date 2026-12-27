use super::{
    convert::apply_gain_and_quantize,
    wasapi::{self, Change, DiscordDiscovery, Route, Stream},
};
use crate::config::Config;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc, Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};

const JITTER_TOLERANCE_SAMPLES: i64 = 7_200; // 150 ms at 48 kHz
const FADE_SAMPLES: usize = 144; // 3 ms linear fade at 48 kHz

#[derive(Default)]
struct Lane {
    packets: VecDeque<(i64, Vec<[i16; 2]>)>,
    end: i64,
    initialized: bool,
}
impl Lane {
    fn put(&mut self, stamp: i64, data: &[[f32; 2]], gain: u16, meter: bool) -> u16 {
        let (mut packet, peak) = apply_gain_and_quantize(data, gain, meter);
        if packet.is_empty() {
            return peak;
        }
        // Keep active streams sample-continuous across QPC/clock jitter (< 150 ms)
        // and spurious DATA_DISCONTINUITY flags (common on VoiceMeeter & USB mics).
        let start = if !self.initialized {
            self.initialized = true;
            stamp
        } else if (stamp - self.end).abs() < JITTER_TOLERANCE_SAMPLES {
            self.end
        } else {
            // Genuine dropout / mute gap (> 150 ms): apply 3 ms linear fade-out & fade-in.
            if let Some((_, prev)) = self.packets.back_mut() {
                let n = prev.len().min(FADE_SAMPLES);
                let start_idx = prev.len() - n;
                for (i, sample) in prev[start_idx..].iter_mut().enumerate() {
                    let scale = (n - 1 - i) as f32 / n as f32;
                    sample[0] = (f32::from(sample[0]) * scale).round() as i16;
                    sample[1] = (f32::from(sample[1]) * scale).round() as i16;
                }
            }
            let n = packet.len().min(FADE_SAMPLES);
            for (i, sample) in packet[..n].iter_mut().enumerate() {
                let scale = i as f32 / n as f32;
                sample[0] = (f32::from(sample[0]) * scale).round() as i16;
                sample[1] = (f32::from(sample[1]) * scale).round() as i16;
            }
            stamp
        };
        self.end = start + packet.len() as i64;
        self.packets.push_back((start, packet));
        while self.packets.front().is_some_and(|p| p.0 < start - 144_000) {
            self.packets.pop_front();
        }
        peak
    }
    fn fill(&self, pts: i64, frames: &mut [[i16; 6]], lane: usize) {
        for (start, data) in self.packets.iter().rev() {
            if *start + data.len() as i64 <= pts {
                break;
            }
            let skip = (pts - start).max(0) as usize;
            let offset = (start - pts).max(0) as usize;
            if offset >= frames.len() || skip >= data.len() {
                continue;
            }
            for (frame, pair) in frames[offset..].iter_mut().zip(&data[skip..]) {
                frame[lane * 2..lane * 2 + 2].copy_from_slice(pair);
            }
        }
    }
}
#[derive(Default)]
pub struct Bus {
    lanes: Mutex<[Lane; 3]>,
    verified_until: std::sync::atomic::AtomicI64,
    view: AtomicBool,
    users: AtomicUsize,
    settings: Mutex<Config>,
    wake: OnceLock<thread::Thread>,
}
static BUS: OnceLock<Arc<Bus>> = OnceLock::new();
#[derive(Clone, serde::Serialize)]
struct Meter {
    connected: bool,
    multiple: bool,
    isolated: bool,
    isolation_failed: bool,
    discord_pid: Option<u32>,
    session_matched: bool,
    levels: [f32; 3],
    online: [bool; 3],
}
fn routes(c: &Config, disc: Option<&DiscordDiscovery>) -> [Route; 3] {
    let endpoint = |s: &String, mic| {
        if s == "off" {
            Route::Silent
        } else {
            Route::Endpoint(s.clone(), mic)
        }
    };
    let game = if c.audio_device == "off" {
        Route::Silent
    } else if c.isolate_discord {
        match disc {
            Some(d) if !d.running => endpoint(&c.audio_device, false),
            Some(d) if d.pid.is_some() => Route::Tree(d.pid.unwrap(), false),
            // Never silently fall back to unisolated loopback while Discord is running or snapshot failed.
            _ => Route::Silent,
        }
    } else {
        endpoint(&c.audio_device, false)
    };
    let chat = if c.auto_chat {
        match disc {
            Some(d) if d.pid.is_some() => Route::Tree(d.pid.unwrap(), true),
            _ => Route::Silent,
        }
    } else {
        endpoint(&c.chat_device, false)
    };
    [
        game,
        chat,
        if c.mic_muted {
            Route::Silent
        } else {
            endpoint(&c.mic_input, true)
        },
    ]
}
impl Bus {
    fn active(&self) -> bool {
        self.view.load(SeqCst) || self.users.load(SeqCst) > 0
    }
    fn wake(&self) {
        if let Some(t) = self.wake.get() {
            t.unpark()
        }
    }
    pub fn frames(&self, pts: i64, n: usize) -> Vec<[i16; 6]> {
        let mut block = vec![[0; 6]; n];
        for (i, lane) in self.lanes.lock().unwrap().iter().enumerate() {
            if i != 0 || pts + n as i64 <= self.verified_until.load(SeqCst) {
                lane.fill(pts, &mut block, i)
            }
        }
        block
    }
    fn run(&self, app: &AppHandle) -> windows::core::Result<()> {
        let _apt = wasapi::Apartment::new()?;
        let e = wasapi::enumerator()?;
        let (tx, rx) = mpsc::channel();
        let _watch = wasapi::Watch::new(&e, tx)?;
        let mut streams: [Option<Stream>; 3] = [None, None, None];
        let mut current: [Route; 3] = Default::default();
        let mut retry = [Instant::now(); 3];
        let mut poll = Instant::now();
        let mut emit = poll;
        let mut disc: Option<DiscordDiscovery> = None;
        let mut verified = 0;
        let mut peaks = [0u16; 3];
        while self.active() {
            let time = Instant::now();
            let (gain, isolate_enabled, preferred_render) = {
                let c = self.settings.lock().unwrap();
                (
                    c.mic_gain.min(200),
                    c.isolate_discord,
                    c.audio_device.clone(),
                )
            };
            if time >= poll {
                verified = super::now();
                disc = wasapi::discord(&e, &preferred_render).ok();
                poll = time + Duration::from_millis(250);
            }
            let desired = {
                let c = self.settings.lock().unwrap();
                routes(&c, disc.as_ref())
            };
            for change in rx.try_iter() {
                for (i, r) in current.iter().enumerate() {
                    if let Route::Endpoint(key, mic) = r {
                        let reset = match &change {
                            Change::Default(input, comm) => {
                                mic == input
                                    && key == if *comm { "communications" } else { "default" }
                            }
                            Change::Device(id) => {
                                key == id || streams[i].as_ref().is_some_and(|s| s.id == *id)
                            }
                        };
                        if reset {
                            streams[i] = None;
                            retry[i] = time
                        }
                    }
                }
                if self.view.load(SeqCst) {
                    let _ = app.emit("audio-devices-changed", ());
                }
            }
            for (i, route) in desired.into_iter().enumerate() {
                if current[i] != route {
                    streams[i] = None;
                    current[i] = route;
                    retry[i] = time;
                    peaks[i] = 0;
                    // Discard pending endpoint audio on a Discord start before it reaches the encoder.
                    self.lanes.lock().unwrap()[i] = Lane::default();
                }
                if streams[i].is_none() && current[i] != Route::Silent && time >= retry[i] {
                    streams[i] = Stream::open(&e, &current[i]).ok();
                    retry[i] = time + Duration::from_secs(2);
                }
                if let Some(stream) = streams[i].as_mut() {
                    let need_meter = self.view.load(SeqCst);
                    if stream
                        .drain(|pts, data, _disc_flag| {
                            let peak = self.lanes.lock().unwrap()[i].put(
                                pts,
                                data,
                                if i == 2 { gain } else { 100 },
                                need_meter,
                            );
                            peaks[i] = peaks[i].max(peak)
                        })
                        .is_err()
                    {
                        streams[i] = None;
                    }
                }
            }
            // Only release game audio covered by a completed process/session snapshot.
            self.verified_until.store(verified, SeqCst);
            if time >= emit {
                if self.view.load(SeqCst) && app.get_webview_window("main").is_some() {
                    let d = disc.as_ref();
                    let discord_pid = d.and_then(|x| x.pid);
                    let isolated = isolate_enabled
                        && matches!(current[0], Route::Tree(_, false))
                        && streams[0].is_some();
                    let isolation_failed = isolate_enabled
                        && d.is_some_and(|x| x.running)
                        && !isolated;
                    let _ = app.emit(
                        "audio-meter",
                        Meter {
                            connected: discord_pid.is_some(),
                            multiple: d.is_some_and(|x| x.multiple),
                            isolated,
                            isolation_failed,
                            discord_pid,
                            session_matched: d.is_some_and(|x| x.session_matched),
                            levels: peaks.map(|v| v as f32 / 32768.),
                            online: std::array::from_fn(|i| streams[i].is_some()),
                        },
                    );
                }
                peaks = [0; 3];
                emit = time + Duration::from_millis(80);
            }
            // Event-driven wakeup on the capture mic stream (or crisp 5ms wait fallback).
            let waited = streams[2]
                .as_ref()
                .is_some_and(|s| s.wait_event(5));
            if !waited {
                thread::park_timeout(Duration::from_millis(5));
            }
        }
        Ok(())
    }
}
pub fn setup(app: AppHandle, c: &Config) {
    let bus = Arc::new(Bus::default());
    *bus.settings.lock().unwrap() = c.clone();
    let _ = BUS.set(bus.clone());
    thread::spawn(move || {
        let _ = bus.wake.set(thread::current());
        loop {
            while !bus.active() {
                thread::park()
            }
            if bus.run(&app).is_err() {
                thread::park_timeout(Duration::from_secs(1))
            }
            *bus.lanes.lock().unwrap() = Default::default();
        }
    });
}
pub fn configure(c: &Config) {
    if let Some(bus) = BUS.get() {
        *bus.settings.lock().unwrap() = c.clone();
        bus.wake()
    }
}
pub fn preview(open: bool) {
    if let Some(bus) = BUS.get() {
        bus.view.store(open, SeqCst);
        bus.wake()
    }
}
pub struct Lease(pub Arc<Bus>);
impl Lease {
    pub fn acquire() -> Self {
        let bus = BUS.get().cloned().unwrap_or_default();
        bus.users.fetch_add(1, SeqCst);
        bus.wake();
        Self(bus)
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.users.fetch_sub(1, SeqCst);
        self.0.wake()
    }
}
#[test]
fn routing() {
    let c = Config::default();
    let active = DiscordDiscovery {
        pid: Some(22),
        multiple: false,
        session_matched: true,
        running: true,
    };
    let idle = DiscordDiscovery::default();
    let multi = DiscordDiscovery {
        pid: None,
        multiple: true,
        session_matched: false,
        running: true,
    };
    assert_eq!(
        routes(&c, Some(&active))[..2],
        [Route::Tree(22, false), Route::Tree(22, true)]
    );
    assert_eq!(routes(&c, Some(&idle))[1], Route::Silent);
    assert_eq!(
        routes(&c, Some(&idle))[0],
        Route::Endpoint("default".into(), false)
    );
    assert_eq!(routes(&c, Some(&multi))[0], Route::Silent);
    assert_eq!(routes(&c, None)[0], Route::Silent)
}
#[test]
fn gaps_gain_and_alignment() {
    let b = Bus::default();
    let t = super::samples(3600 * 10000000);
    assert_eq!(t, 172800000);
    b.lanes.lock().unwrap()[2].put(t, &[[0.9, -0.9]; 480], 200, true);
    let f = b.frames(t - 1, 482);
    assert_eq!(f[0], [0; 6]);
    // Soft-limiter prevents hard-clipping (+/-32768) while staying loud & clean
    assert!(f[1][4] > 30_000 && f[1][4] <= 32_113);
    assert!(f[1][5] < -30_000 && f[1][5] >= -32_113);
    assert_eq!(f[481], [0; 6]);
    for n in 0..=366000u64 {
        assert_eq!(super::samples(n * 100000), n as i64 * 480)
    }
}
#[test]
fn mic_fifo_absorbs_jitter_without_zero_gaps_and_fades_real_dropouts() {
    let b = Bus::default();
    let base = 100_000i64;
    // Continuous packets with +/- 25 ms QPC arrival jitter (< 150 ms tolerance):
    // must stay strictly contiguous with ZERO silent zero-gaps!
    {
        let mut lanes = b.lanes.lock().unwrap();
        lanes[2].put(base, &[[0.5, 0.5]; 480], 100, false);
        lanes[2].put(base + 480 + 1200, &[[0.5, 0.5]; 480], 100, false);
        lanes[2].put(base + 960 - 700, &[[0.5, 0.5]; 480], 100, false);
    }
    let cont = b.frames(base, 1440);
    assert!(
        cont.iter().all(|f| f[4] > 15_000 && f[5] > 15_000),
        "jitter < 150ms must never insert zero-gap micro-clicks"
    );

    // Genuine dropout > 150 ms (250 ms = 12,000 samples): re-anchors with 3 ms linear fade
    let after_gap = base + 1440 + 12_000;
    {
        let mut lanes = b.lanes.lock().unwrap();
        lanes[2].put(after_gap, &[[0.5, 0.5]; 480], 100, false);
    }
    let resumed = b.frames(after_gap, 200);
    assert_eq!(resumed[0][4], 0, "fade-in starts at 0");
    assert!(resumed[72][4] > 6_000 && resumed[72][4] < 10_000, "midpoint fade-in");
    assert!(resumed[150][4] > 15_000, "full volume after 3 ms fade-in");
}
