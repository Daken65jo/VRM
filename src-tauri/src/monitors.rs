use std::{
    mem::{size_of, zeroed},
    ptr::null_mut,
};
use windows_sys::Win32::{Devices::Display::*, Foundation::*, Graphics::Gdi::*};
#[derive(serde::Serialize)]
pub struct Display {
    pub id: String,
    pub name: String,
    pub device: String,
    width: i32,
    height: i32,
    hz: f64,
    pub primary: bool,
}
pub fn wide(s: &[u16]) -> String {
    String::from_utf16_lossy(s.split(|c| *c == 0).next().unwrap())
}
pub unsafe fn info(h: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut m: MONITORINFOEXW = zeroed();
    m.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as _;
    (GetMonitorInfoW(h, &mut m.monitorInfo) != 0).then_some(m)
}
unsafe extern "system" fn collect(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    if let Some(m) = info(h) {
        (*(data as *mut Vec<MONITORINFOEXW>)).push(m)
    }
    1
}
#[tauri::command]
pub fn monitors() -> Result<Vec<Display>, String> {
    unsafe {
        for _ in 0..4 {
            let (mut n, mut k) = (0, 0);
            let e = GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n, &mut k);
            if e != 0 {
                return Err(e.to_string());
            }
            let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![zeroed(); n as usize];
            let mut modes = vec![zeroed(); k as usize];
            let e = QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut n,
                paths.as_mut_ptr(),
                &mut k,
                modes.as_mut_ptr(),
                null_mut(),
            );
            if e == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if e != 0 {
                return Err(e.to_string());
            }
            let mut screens: Vec<MONITORINFOEXW> = vec![];
            EnumDisplayMonitors(
                null_mut(),
                null_mut(),
                Some(collect),
                &mut screens as *mut _ as _,
            );
            let mut out = vec![];
            for p in &paths[..n as usize] {
                let mut t: DISPLAYCONFIG_TARGET_DEVICE_NAME = zeroed();
                let mut s: DISPLAYCONFIG_SOURCE_DEVICE_NAME = zeroed();
                t.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: size_of_val(&t) as _,
                    adapterId: p.targetInfo.adapterId,
                    id: p.targetInfo.id,
                };
                s.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of_val(&s) as _,
                    adapterId: p.sourceInfo.adapterId,
                    id: p.sourceInfo.id,
                };
                if DisplayConfigGetDeviceInfo(&mut s.header) != 0 {
                    continue;
                }
                let device = wide(&s.viewGdiDeviceName);
                let Some(m) = screens.iter().find(|m| wide(&m.szDevice) == device) else {
                    continue;
                };
                DisplayConfigGetDeviceInfo(&mut t.header);
                let name = wide(&t.monitorFriendlyDeviceName);
                let id = wide(&t.monitorDevicePath);
                let r = m.monitorInfo.rcMonitor;
                let f = p.targetInfo.refreshRate;
                out.push(Display {
                    id: if id.is_empty() { device.clone() } else { id },
                    name: if name.is_empty() {
                        device.clone()
                    } else {
                        name
                    },
                    device,
                    width: r.right - r.left,
                    height: r.bottom - r.top,
                    hz: f.Numerator as f64 / f.Denominator.max(1) as f64,
                    primary: m.monitorInfo.dwFlags & 1 != 0,
                });
            }
            return Ok(out);
        }
        Err("تغيّر توصيل الشاشات".into())
    }
}

#[test]
#[ignore = "requires interactive desktop"]
fn connected_displays() {
    let list = monitors().unwrap();
    assert!(list.iter().any(|s| s.primary));
    for s in list {
        println!("{} {}x{} {} Hz", s.name, s.width, s.height, s.hz);
    }
}
