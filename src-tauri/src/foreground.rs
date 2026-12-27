use crate::{games, monitors::*};
use std::{
    path::Path,
    ptr::null_mut,
    sync::{mpsc, OnceLock},
    time::Duration,
};
use tauri::{AppHandle, Manager};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::Threading::*,
    UI::{Accessibility::*, WindowsAndMessaging::*},
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

const STILL_ACTIVE_CODE: u32 = 259;

static SIGNAL: OnceLock<mpsc::Sender<()>> = OnceLock::new();
unsafe extern "system" fn changed(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if let Some(tx) = SIGNAL.get() {
        let _ = tx.send(());
    }
}

#[derive(Default, Clone, Debug, serde::Serialize, PartialEq)]
pub struct Game {
    pub name: String,
    pub device: String,
    #[serde(default)]
    pub pid: u32,
}

#[derive(Default, Debug, Clone, PartialEq)]
pub struct StickySession {
    pub active: Option<Game>,
}

impl StickySession {
    /// Maintain a sticky active game session across Alt+Tab / Win / Alt+Esc.
    /// Ends ONLY when the locked game's PID exits or a different known game becomes foreground.
    pub fn update(
        &mut self,
        foreground: Option<Game>,
        mut is_alive: impl FnMut(u32) -> bool,
    ) -> Option<Game> {
        if let Some(fg) = foreground {
            self.active = Some(fg);
            return self.active.clone();
        }
        if let Some(ref locked) = self.active {
            if locked.pid != 0 && is_alive(locked.pid) {
                return Some(locked.clone());
            }
            self.active = None;
        }
        None
    }
}

/// Vanguard-safe Toolhelp32 fallback for elevated games whose process handle cannot be opened.
fn snapshot_exe_name(target_pid: u32) -> Option<String> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = None;
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                if entry.th32ProcessID == target_pid {
                    found = Some(wide(&entry.szExeFile));
                    break;
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
        found
    }
}

unsafe fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if !handle.is_null() {
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        return ok != 0 && code == STILL_ACTIVE_CODE;
    }
    snapshot_exe_name(pid).is_some()
}

unsafe fn detect_foreground_game() -> Option<Game> {
    let hwnd = GetForegroundWindow();
    if hwnd.is_null() || hwnd == GetShellWindow() || IsIconic(hwnd) != 0 {
        return None;
    }
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == 0 {
        return None;
    }
    let path = {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if !handle.is_null() {
            let mut buf = vec![0u16; 32768];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(handle);
            if ok != 0 {
                Some(String::from_utf16_lossy(&buf[..len as usize]))
            } else {
                snapshot_exe_name(pid)
            }
        } else {
            snapshot_exe_name(pid)
        }
    }?;
    // Known games (games.json or Steam/Epic/Riot manifest) match immediately in
    // Fullscreen, Borderless, or Windowed mode without requiring pixel-exact bounds.
    let name = games::resolve(Path::new(&path))?;
    let screen = info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))?;
    Some(Game {
        name,
        device: wide(&screen.szDevice),
        pid,
    })
}

pub fn start(app: AppHandle) {
    let (tx, rx) = mpsc::channel();
    SIGNAL.set(tx.clone()).unwrap();
    // Tauri pumps the installing thread's Windows message loop.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            null_mut(),
            Some(changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if hook.is_null() {
        eprintln!("foreground hook unavailable")
    }
    tx.send(()).unwrap();
    std::thread::spawn(move || {
        let mut session = StickySession::default();
        loop {
            // Event-driven via EVENT_SYSTEM_FOREGROUND + lightweight 1s tick to detect
            // late-resizing games AND check whether the sticky game PID exited.
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(()) => {
                    std::thread::sleep(Duration::from_millis(120));
                    while rx.try_recv().is_ok() {}
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            let fg = unsafe { detect_foreground_game() };
            let resolved = session.update(fg, |pid| unsafe { is_process_alive(pid) });
            use crate::capture::controller::{Engine, Event};
            let _ = app.state::<Engine>().tx.send(Event::Game(resolved));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticky_game_survives_alt_tab_until_pid_exits_or_new_game_focuses() {
        let mut s = StickySession::default();
        let lol = Game {
            name: "League of Legends".into(),
            device: "\\\\.\\DISPLAY1".into(),
            pid: 4242,
        };
        let val = Game {
            name: "Valorant".into(),
            device: "\\\\.\\DISPLAY1".into(),
            pid: 9001,
        };

        // 1. Enter League of Legends -> locked as sticky session
        assert_eq!(s.update(Some(lol.clone()), |_| true), Some(lol.clone()));

        // 2. Alt+Tab to Desktop / Discord / VRM / Riot Client (foreground=None) while PID 4242 is alive:
        //    MUST stay locked on League of Legends!
        assert_eq!(s.update(None, |pid| pid == 4242), Some(lol.clone()));
        assert_eq!(s.update(None, |pid| pid == 4242), Some(lol.clone()));

        // 3. Another known game (Valorant) becomes foreground -> switches cleanly
        assert_eq!(s.update(Some(val.clone()), |_| true), Some(val.clone()));

        // 4. Alt+Tab while Valorant PID 9001 is alive -> stays locked on Valorant
        assert_eq!(s.update(None, |pid| pid == 9001), Some(val.clone()));

        // 5. Valorant PID 9001 exits -> cleanly ends sticky session (returns None)
        assert_eq!(s.update(None, |_| false), None);
        assert_eq!(s.active, None);
    }
}
