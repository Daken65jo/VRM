pub mod convert;
mod wasapi;
fn samples(t: u64) -> i64 {
    (u128::from(t) * 48000 / 10000000) as i64
}
fn now() -> i64 {
    use windows::Win32::System::Performance::*;
    unsafe {
        let mut t = 0;
        let mut f = 0;
        QueryPerformanceFrequency(&mut f).unwrap();
        QueryPerformanceCounter(&mut t).unwrap();
        (i128::from(t) * 48000 / i128::from(f)) as i64
    }
}

pub mod mux;
mod service;
pub use service::{configure, preview, setup};
#[tauri::command]
pub fn audio_preview(open: bool) {
    preview(open)
}
#[tauri::command]
pub async fn audio_devices() -> Result<Vec<wasapi::Device>, String> {
    tauri::async_runtime::spawn_blocking(wasapi::devices)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}
