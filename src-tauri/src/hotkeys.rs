use crate::{
    capture::controller::{Engine, Event},
    screenshot,
};
use std::{
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager, State};
use windows_sys::Win32::{
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
            MOD_SHIFT, VK_CONTROL, VK_F1, VK_MENU, VK_NUMPAD0, VK_SHIFT, VK_SNAPSHOT,
        },
        WindowsAndMessaging::{
            GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_APP, WM_HOTKEY,
        },
    },
};

const POLL_INTERVAL_MS: u64 = 16;
const DEBOUNCE_MS: u64 = 400;

const ID_CLIP: i32 = 1;
const ID_SHOT: i32 = 2;
const WM_SYNC_HOTKEYS: u32 = WM_APP + 1;
const WM_QUIT_HOTKEYS: u32 = WM_APP + 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    SaveClip,
    Screenshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: i32,
}

impl Chord {
    pub fn parse(spec: &str) -> Result<Self, String> {
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut vk: Option<i32> = None;

        for raw in spec.split('+').map(str::trim).filter(|s| !s.is_empty()) {
            let tok = raw.to_ascii_uppercase();
            match tok.as_str() {
                "CTRL" | "CONTROL" => ctrl = true,
                "ALT" | "MENU" => alt = true,
                "SHIFT" => shift = true,
                "PRINTSCREEN" | "PRTSC" | "SNAPSHOT" | "PRINT" => vk = Some(i32::from(VK_SNAPSHOT)),
                s if s.starts_with("NUMPAD") && s.len() == 7 => {
                    let digit = s.as_bytes()[6];
                    if digit.is_ascii_digit() {
                        vk = Some(i32::from(VK_NUMPAD0) + i32::from(digit - b'0'));
                    } else {
                        return Err(format!("مفتاح غير مدعوم: {raw}"));
                    }
                }
                s if s.starts_with('F') && s.len() >= 2 => {
                    let n: u8 = s[1..]
                        .parse()
                        .map_err(|_| format!("مفتاح غير مدعوم: {raw}"))?;
                    if (1..=12).contains(&n) {
                        vk = Some(i32::from(VK_F1) + i32::from(n - 1));
                    } else {
                        return Err(format!("مفتاح غير مدعوم: {raw}"));
                    }
                }
                s if s.len() == 1 => {
                    let b = s.as_bytes()[0];
                    if b.is_ascii_uppercase() || b.is_ascii_digit() {
                        vk = Some(i32::from(b));
                    } else {
                        return Err(format!("مفتاح غير مدعوم: {raw}"));
                    }
                }
                _ => return Err(format!("مفتاح غير مدعوم: {raw}")),
            }
        }

        let key = vk.ok_or_else(|| "اختر مفتاحًا صالحًا للاختصار".to_string())?;
        Ok(Self {
            ctrl,
            alt,
            shift,
            vk: key,
        })
    }

    /// Win32 `RegisterHotKey` modifier bitmask (always includes `MOD_NOREPEAT`).
    pub fn win32_modifiers(&self) -> u32 {
        let mut m = MOD_NOREPEAT;
        if self.alt {
            m |= MOD_ALT;
        }
        if self.ctrl {
            m |= MOD_CONTROL;
        }
        if self.shift {
            m |= MOD_SHIFT;
        }
        m
    }

    /// Win32 virtual-key code for `RegisterHotKey`.
    pub fn win32_vk(&self) -> u32 {
        self.vk as u32
    }

    /// Returns true only when the exact required modifier set + target key are physically held.
    pub fn is_pressed(&self, mut down: impl FnMut(i32) -> bool) -> bool {
        if !down(self.vk) {
            return false;
        }
        let ctrl = down(i32::from(VK_CONTROL));
        let alt = down(i32::from(VK_MENU));
        let shift = down(i32::from(VK_SHIFT));
        ctrl == self.ctrl && alt == self.alt && shift == self.shift
    }
}

/// Shared 400 ms per-action debounce gate deduplicating WM_HOTKEY and GetAsyncKeyState.
#[derive(Default)]
pub struct ActionGate {
    last_clip: Option<Instant>,
    last_shot: Option<Instant>,
}

impl ActionGate {
    pub fn try_fire(&mut self, action: Action, now: Instant) -> bool {
        let slot = match action {
            Action::SaveClip => &mut self.last_clip,
            Action::Screenshot => &mut self.last_shot,
        };
        if let Some(prev) = *slot {
            if now.saturating_duration_since(prev) < Duration::from_millis(DEBOUNCE_MS) {
                return false;
            }
        }
        *slot = Some(now);
        true
    }
}

#[derive(Default)]
struct EdgeState {
    armed: bool,
}

impl EdgeState {
    fn new() -> Self {
        Self { armed: true }
    }

    /// Fires once on release -> press transition; requires key release before re-arming.
    fn update(&mut self, pressed: bool) -> bool {
        if !pressed {
            self.armed = true;
            return false;
        }
        if !self.armed {
            return false;
        }
        self.armed = false;
        true
    }

    fn reset(&mut self) {
        self.armed = false;
    }
}

struct Bindings {
    clip: Option<Chord>,
    screenshot: Option<Chord>,
}

fn dispatch(app: &AppHandle, gate: &Arc<Mutex<ActionGate>>, action: Action) {
    let allowed = gate.lock().unwrap().try_fire(action, Instant::now());
    if !allowed {
        return;
    }
    match action {
        Action::SaveClip => {
            if let Some(engine) = app.try_state::<Engine>() {
                let _ = engine.tx.send(Event::Save);
            }
        }
        Action::Screenshot => {
            let handle = app.clone();
            thread::spawn(move || {
                if let Some(engine) = handle.try_state::<Engine>() {
                    let _ = screenshot::capture_now(&handle, &engine);
                }
            });
        }
    }
}

unsafe fn sync_win32_hotkeys(bindings: &Arc<Mutex<Bindings>>, suspended: bool) {
    let _ = UnregisterHotKey(null_mut(), ID_CLIP);
    let _ = UnregisterHotKey(null_mut(), ID_SHOT);
    if suspended {
        return;
    }
    let (clip_chord, shot_chord) = {
        let g = bindings.lock().unwrap();
        (g.clip, g.screenshot)
    };
    if let Some(c) = clip_chord {
        if RegisterHotKey(null_mut(), ID_CLIP, c.win32_modifiers(), c.win32_vk()) == 0 {
            eprintln!(
                "[VRM hotkeys] RegisterHotKey failed for SaveClip (vk=0x{:X}); using GetAsyncKeyState fallback",
                c.win32_vk()
            );
        }
    }
    if let Some(c) = shot_chord {
        if RegisterHotKey(null_mut(), ID_SHOT, c.win32_modifiers(), c.win32_vk()) == 0 {
            eprintln!(
                "[VRM hotkeys] RegisterHotKey failed for Screenshot (vk=0x{:X}); using GetAsyncKeyState fallback",
                c.win32_vk()
            );
        }
    }
}

pub struct HotkeyPoller {
    bindings: Arc<Mutex<Bindings>>,
    suspended: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    wm_thread_id: u32,
}

impl HotkeyPoller {
    pub fn start(app: AppHandle, clip: &str, shot: &str) -> Self {
        let bindings = Arc::new(Mutex::new(Bindings {
            clip: Chord::parse(clip).ok(),
            screenshot: Chord::parse(shot).ok(),
        }));
        let suspended = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(Mutex::new(ActionGate::default()));

        // Thread 1: Dedicated Win32 RegisterHotKey / WM_HOTKEY message loop.
        // Dispatched by win32k.sys, so it bypasses UIPI for Admin-elevated games (e.g. StarRail.exe)
        // while keeping VRM non-Admin (asInvoker) and 100% Riot Vanguard-safe (zero hooks).
        let (tid_tx, tid_rx) = mpsc::channel();
        {
            let app_wm = app.clone();
            let b_wm = bindings.clone();
            let susp_wm = suspended.clone();
            let gate_wm = gate.clone();
            thread::spawn(move || unsafe {
                let mut msg: MSG = std::mem::zeroed();
                // Force creation of this thread's Win32 message queue before exposing its TID.
                PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                let tid = GetCurrentThreadId();
                sync_win32_hotkeys(&b_wm, susp_wm.load(Ordering::Relaxed));
                let _ = tid_tx.send(tid);

                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    match msg.message {
                        WM_HOTKEY => {
                            if !susp_wm.load(Ordering::Relaxed) {
                                if msg.wParam as i32 == ID_CLIP {
                                    dispatch(&app_wm, &gate_wm, Action::SaveClip);
                                } else if msg.wParam as i32 == ID_SHOT {
                                    dispatch(&app_wm, &gate_wm, Action::Screenshot);
                                }
                            }
                        }
                        WM_SYNC_HOTKEYS => {
                            sync_win32_hotkeys(&b_wm, susp_wm.load(Ordering::Relaxed));
                        }
                        WM_QUIT_HOTKEYS => break,
                        _ => {}
                    }
                }
                let _ = UnregisterHotKey(null_mut(), ID_CLIP);
                let _ = UnregisterHotKey(null_mut(), ID_SHOT);
            });
        }
        let wm_thread_id = tid_rx.recv().unwrap_or(0);

        // Thread 2: 16 ms physical-key poller via Win32 GetAsyncKeyState.
        // Handles Exclusive Fullscreen / DirectInput games (e.g. League of Legends) that swallow WM_HOTKEY.
        // ZERO keyboard hooks (no WH_KEYBOARD_LL), ZERO DLL injection.
        {
            let b = bindings.clone();
            let susp = suspended.clone();
            let st = stop.clone();
            let gate_poll = gate.clone();
            thread::spawn(move || {
                let mut clip_edge = EdgeState::new();
                let mut shot_edge = EdgeState::new();
                while !st.load(Ordering::Relaxed) {
                    if susp.load(Ordering::Relaxed) {
                        clip_edge.reset();
                        shot_edge.reset();
                        thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
                        continue;
                    }
                    let (clip_chord, shot_chord) = {
                        let g = b.lock().unwrap();
                        (g.clip, g.screenshot)
                    };
                    let key_down =
                        |vk: i32| unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 };

                    if let Some(chord) = clip_chord {
                        if clip_edge.update(chord.is_pressed(key_down)) {
                            dispatch(&app, &gate_poll, Action::SaveClip);
                        }
                    } else {
                        clip_edge.armed = true;
                    }

                    if let Some(chord) = shot_chord {
                        if shot_edge.update(chord.is_pressed(key_down)) {
                            dispatch(&app, &gate_poll, Action::Screenshot);
                        }
                    } else {
                        shot_edge.armed = true;
                    }

                    thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
                }
            });
        }

        Self {
            bindings,
            suspended,
            stop,
            wm_thread_id,
        }
    }

    fn notify_wm(&self, msg: u32) {
        if self.wm_thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(self.wm_thread_id, msg, 0, 0);
            }
        }
    }

    pub fn update(&self, clip: &str, shot: &str) -> Result<(), String> {
        let clip_chord = Chord::parse(clip)?;
        let shot_chord = Chord::parse(shot)?;
        if clip_chord == shot_chord {
            return Err("لا يمكن استخدام نفس الاختصار للحفظ ولقطة الشاشة".into());
        }
        {
            let mut g = self.bindings.lock().unwrap();
            g.clip = Some(clip_chord);
            g.screenshot = Some(shot_chord);
        }
        self.notify_wm(WM_SYNC_HOTKEYS);
        Ok(())
    }

    pub fn set_suspended(&self, paused: bool) {
        self.suspended.store(paused, Ordering::Relaxed);
        self.notify_wm(WM_SYNC_HOTKEYS);
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.notify_wm(WM_QUIT_HOTKEYS);
    }
}

#[tauri::command]
pub fn hotkeys_suspend(poller: State<HotkeyPoller>, paused: bool) {
    poller.set_suspended(paused);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_supported_chords_and_win32_mappings() {
        let c1 = Chord::parse("Alt + 1").unwrap();
        assert_eq!(c1.win32_modifiers(), MOD_ALT | MOD_NOREPEAT);
        assert_eq!(c1.win32_vk(), u32::from(b'1'));

        let c2 = Chord::parse("Ctrl + F2").unwrap();
        assert_eq!(c2.win32_modifiers(), MOD_CONTROL | MOD_NOREPEAT);
        assert_eq!(c2.win32_vk(), u32::from(VK_F1) + 1);

        let c3 = Chord::parse("Alt + F12").unwrap();
        assert_eq!(c3.win32_modifiers(), MOD_ALT | MOD_NOREPEAT);
        assert_eq!(c3.win32_vk(), u32::from(VK_F1) + 11);

        let c4 = Chord::parse("PrintScreen").unwrap();
        assert_eq!(c4.win32_modifiers(), MOD_NOREPEAT);
        assert_eq!(c4.win32_vk(), u32::from(VK_SNAPSHOT));

        let c5 = Chord::parse("Ctrl + Shift + PrintScreen").unwrap();
        assert_eq!(c5.win32_modifiers(), MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT);
        assert_eq!(c5.win32_vk(), u32::from(VK_SNAPSHOT));

        let c6 = Chord::parse("Ctrl + Numpad5").unwrap();
        assert_eq!(c6.win32_modifiers(), MOD_CONTROL | MOD_NOREPEAT);
        assert_eq!(c6.win32_vk(), u32::from(VK_NUMPAD0) + 5);

        assert!(Chord::parse("Alt + ").is_err());
    }

    #[test]
    fn hybrid_deduplication_fires_once_when_both_wm_hotkey_and_poller_see_press() {
        let alt1 = Chord::parse("Alt + 1").unwrap();
        let alt_f12 = Chord::parse("Alt + F12").unwrap();
        let mut clip_edge = EdgeState::new();
        let mut shot_edge = EdgeState::new();
        let mut gate = ActionGate::default();
        let t0 = Instant::now();

        // 1. WM_HOTKEY fires SaveClip at t0 -> allowed (count = 1)
        assert!(gate.try_fire(Action::SaveClip, t0));

        // 2. 12 ms later, GetAsyncKeyState poller also detects Alt+1 -> deduplicated!
        let hold_alt1 = |vk: i32| vk == i32::from(VK_MENU) || vk == i32::from(b'1');
        assert!(clip_edge.update(alt1.is_pressed(hold_alt1)));
        assert!(!gate.try_fire(Action::SaveClip, t0 + Duration::from_millis(12)));

        // 3. Holding Alt+1 does NOT re-trigger poller even after 500 ms
        assert!(!clip_edge.update(alt1.is_pressed(hold_alt1)));

        // 4. Extra Ctrl held does NOT falsely match Alt+1
        let ctrl_alt1 = |vk: i32| {
            vk == i32::from(VK_CONTROL) || vk == i32::from(VK_MENU) || vk == i32::from(b'1')
        };
        assert!(!alt1.is_pressed(ctrl_alt1));

        // 5. Screenshot (Alt+F12) has an independent 400 ms gate and fires immediately
        let hold_f12 = |vk: i32| vk == i32::from(VK_MENU) || vk == i32::from(VK_F1) + 11;
        assert!(shot_edge.update(alt_f12.is_pressed(hold_f12)));
        assert!(gate.try_fire(Action::Screenshot, t0 + Duration::from_millis(20)));
        // Duplicate WM_HOTKEY for Screenshot 10 ms later -> deduplicated!
        assert!(!gate.try_fire(Action::Screenshot, t0 + Duration::from_millis(30)));

        // 6. Release and re-press Alt+1 within 400 ms -> blocked by debounce
        let none = |_: i32| false;
        assert!(!clip_edge.update(alt1.is_pressed(none)));
        assert!(clip_edge.update(alt1.is_pressed(hold_alt1)));
        assert!(!gate.try_fire(Action::SaveClip, t0 + Duration::from_millis(250)));

        // 7. Release and re-press after 400 ms -> fires cleanly again
        assert!(!clip_edge.update(alt1.is_pressed(none)));
        assert!(clip_edge.update(alt1.is_pressed(hold_alt1)));
        assert!(gate.try_fire(Action::SaveClip, t0 + Duration::from_millis(450)));
    }
}
