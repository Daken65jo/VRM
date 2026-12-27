use std::ptr::null;
use windows_sys::Win32::{Foundation::*, System::Threading::*};
pub fn acquire() -> Option<usize> {
    unsafe {
        let event = CreateEventW(null(), 0, 0, windows_sys::w!("Local\\VRM.Open.1"));
        assert!(!event.is_null());
        let mutex = CreateMutexW(null(), 0, windows_sys::w!("Local\\VRM.Instance.1"));
        let err = GetLastError();
        assert!(!mutex.is_null());
        // Keep both handles for the lifetime of this process.
        if err == ERROR_ALREADY_EXISTS {
            SetEvent(event);
            return None;
        }
        Some(event as usize)
    }
}
pub fn listen(event: usize, app: tauri::AppHandle) {
    std::thread::spawn(move || {
        while unsafe { WaitForSingleObject(event as HANDLE, INFINITE) } == WAIT_OBJECT_0 {
            let a = app.clone();
            let _ = app.run_on_main_thread(move || crate::open(&a));
        }
    });
}
