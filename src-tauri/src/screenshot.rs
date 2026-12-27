use crate::{
    capture::{controller::Engine, ring::sanitize},
    config,
    foreground::Game,
    monitors::{self, wide},
};
use base64::Engine as _;
use serde::Serialize;
use std::{
    fs,
    io::BufWriter,
    mem::{size_of, zeroed},
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
    time::SystemTime,
};
use tauri::{AppHandle, Emitter, State};
use windows_sys::Win32::{
    Foundation::{GlobalFree, POINT},
    Graphics::Gdi::*,
    Media::Audio::*,
    System::{DataExchange::*, Memory::*},
    UI::WindowsAndMessaging::*,
};

const CF_DIB: u32 = 8;

#[derive(Serialize, Clone)]
pub struct ScreenshotResult {
    pub path: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub width: u32,
    pub height: u32,
    pub copied: bool,
}

#[derive(Serialize)]
pub struct ScreenshotItem {
    pub file_path: String,
    pub file_name: String,
    pub created_at: i64,
    pub size_bytes: u64,
}

pub fn monitor_rect(left: i32, top: i32, right: i32, bottom: i32) -> Result<(i32, i32, u32, u32), String> {
    let w = right.saturating_sub(left);
    let h = bottom.saturating_sub(top);
    if w <= 0 || h <= 0 {
        return Err("أبعاد الشاشة غير صالحة".into());
    }
    Ok((left, top, w as u32, h as u32))
}

fn select_cursor_monitor() -> Result<((i32, i32, u32, u32), String), String> {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt) == 0 {
            return Err("تعذّر قراءة موقع المؤشر".into());
        }
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if hmon.is_null() {
            return Err("تعذّر تحديد الشاشة النشطة".into());
        }
        let info = monitors::info(hmon).ok_or_else(|| "تعذّر قراءة بيانات الشاشة".to_string())?;
        let r = info.monitorInfo.rcMonitor;
        let rect = monitor_rect(r.left, r.top, r.right, r.bottom)?;
        let device = wide(&info.szDevice);
        Ok((rect, device))
    }
}

fn capture_rect_bgra(x: i32, y: i32, w: u32, h: u32) -> Result<Vec<u8>, String> {
    unsafe {
        let screen_dc = GetDC(null_mut());
        if screen_dc.is_null() {
            return Err("تعذّر الوصول إلى سطح المكتب".into());
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(null_mut(), screen_dc);
            return Err("تعذّر إنشاء ذاكرة الالتقاط".into());
        }
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w as i32;
        // Negative height requests top-down DIB rows.
        bmi.bmiHeader.biHeight = -(h as i32);
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits = null_mut();
        let hbm = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if hbm.is_null() || bits.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);
            return Err("تعذّر حجز صورة لقطة الشاشة".into());
        }
        let prev = SelectObject(mem_dc, hbm);
        let ok = BitBlt(mem_dc, 0, 0, w as i32, h as i32, screen_dc, x, y, SRCCOPY);
        let byte_len = (w as usize) * (h as usize) * 4;
        let pixels = if ok != 0 {
            let slice = std::slice::from_raw_parts(bits.cast::<u8>(), byte_len);
            Ok(slice.to_vec())
        } else {
            Err("تعذّر نسخ صورة الشاشة".into())
        };
        SelectObject(mem_dc, prev);
        DeleteObject(hbm);
        DeleteDC(mem_dc);
        ReleaseDC(null_mut(), screen_dc);
        pixels
    }
}

fn write_png_atomic(path: &Path, w: u32, h: u32, bgra: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp.png");
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in bgra.chunks_exact(4) {
        rgb.push(px[2]);
        rgb.push(px[1]);
        rgb.push(px[0]);
    }
    {
        let file = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut enc = png::Encoder::new(BufWriter::new(file), w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

fn build_dib_bytes(w: u32, h: u32, bgra_top_down: &[u8]) -> Vec<u8> {
    let header_size = size_of::<BITMAPINFOHEADER>();
    let row_bytes = (w as usize) * 4;
    let img_bytes = row_bytes * (h as usize);
    let mut buf = Vec::with_capacity(header_size + img_bytes);
    let header = BITMAPINFOHEADER {
        biSize: header_size as u32,
        biWidth: w as i32,
        // Positive height = standard bottom-up DIB for maximum Windows/Discord compatibility.
        biHeight: h as i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: img_bytes as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    let header_bytes = unsafe {
        std::slice::from_raw_parts((&header as *const BITMAPINFOHEADER).cast::<u8>(), header_size)
    };
    buf.extend_from_slice(header_bytes);
    for y in (0..h as usize).rev() {
        let row = &bgra_top_down[y * row_bytes..(y + 1) * row_bytes];
        for px in row.chunks_exact(4) {
            buf.extend_from_slice(&[px[0], px[1], px[2], 0xFF]);
        }
    }
    buf
}

fn copy_dib_to_clipboard(w: u32, h: u32, bgra_top_down: &[u8]) -> Result<(), String> {
    let payload = build_dib_bytes(w, h, bgra_top_down);
    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return Err("تعذّر فتح حافظة Windows".into());
        }
        if EmptyClipboard() == 0 {
            CloseClipboard();
            return Err("تعذّر تفريغ الحافظة".into());
        }
        let hmem = GlobalAlloc(GMEM_MOVEABLE, payload.len());
        if hmem.is_null() {
            CloseClipboard();
            return Err("تعذّر تخصيص ذاكرة الحافظة".into());
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("تعذّر قفل ذاكرة الحافظة".into());
        }
        std::ptr::copy_nonoverlapping(payload.as_ptr(), ptr.cast::<u8>(), payload.len());
        GlobalUnlock(hmem);
        if SetClipboardData(CF_DIB, hmem).is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("تعذّر نسخ الصورة إلى الحافظة".into());
        }
        CloseClipboard();
    }
    Ok(())
}

fn copy_png_file_to_clipboard(path: &Path) -> Result<(), String> {
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut raw = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut raw).map_err(|e| e.to_string())?;
    let bytes = &raw[..info.buffer_size()];
    let mut bgra = Vec::with_capacity((info.width as usize) * (info.height as usize) * 4);
    match info.color_type {
        png::ColorType::Rgb => {
            for px in bytes.chunks_exact(3) {
                bgra.extend_from_slice(&[px[2], px[1], px[0], 0xFF]);
            }
        }
        png::ColorType::Rgba => {
            for px in bytes.chunks_exact(4) {
                bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in bytes {
                bgra.extend_from_slice(&[g, g, g, 0xFF]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in bytes.chunks_exact(2) {
                bgra.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        _ => return Err("صيغة صورة غير مدعومة".into()),
    }
    copy_dib_to_clipboard(info.width, info.height, &bgra)
}

/// Brief, crisp, non-musical camera shutter click synthesized in memory.
fn shutter_click() {
    let sr = 24_000u32;
    let n = 1320u32; // 55 ms
    let mut wav = Vec::with_capacity(44 + (n as usize) * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + n * 2).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    for x in [16u32, 0x10001, sr, sr * 2, 0x100002] {
        wav.extend_from_slice(&x.to_le_bytes());
    }
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(n * 2).to_le_bytes());
    let mut rng = 0x5EED_CAFEu32;
    let mut prev = 0.0f32;
    for i in 0..n {
        // Deterministic white noise filtered lightly into a mechanical click.
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        let white = ((rng as f32) / (u32::MAX as f32)) * 2.0 - 1.0;
        let hp = white - 0.65 * prev;
        prev = white;
        let t = i as f32 / sr as f32;
        // Two crisp 8 ms mechanical impulses separated by 22 ms (shutter open + close).
        let env1 = (-t * 420.0).exp();
        let env2 = if t >= 0.022 {
            0.75 * (-(t - 0.022) * 480.0).exp()
        } else {
            0.0
        };
        let sample = (hp * (env1 + env2) * 6500.0).clamp(-32767.0, 32767.0) as i16;
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    unsafe {
        PlaySoundW(
            wav.as_ptr().cast(),
            null_mut(),
            SND_MEMORY | SND_SYNC | SND_NODEFAULT,
        );
    }
}

/// Resolve the clean screenshot filename prefix for the monitor under the cursor.
/// Uses the currently locked sticky game name when the cursor is on that game's monitor.
pub fn screenshot_label(game: Option<&Game>, cursor_device: &str) -> String {
    let Some(g) = game else {
        return "Desktop".into();
    };
    if !g.device.eq_ignore_ascii_case(cursor_device) {
        return "Desktop".into();
    }
    let clean = sanitize(&g.name);
    let mut out = String::with_capacity(clean.len());
    let mut prev_sep = false;
    for ch in clean.chars() {
        if ch.is_whitespace() || ch == '_' {
            if !prev_sep && !out.is_empty() {
                out.push('_');
                prev_sep = true;
            }
        } else {
            out.push(ch);
            prev_sep = false;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "Desktop".into()
    } else {
        trimmed.into()
    }
}

fn capture_with_game(app: &AppHandle, status_game: Option<Game>) -> Result<ScreenshotResult, String> {
    let cfg = config::read(&config::path()).unwrap_or_default();
    let ((x, y, w, h), device) = select_cursor_monitor()?;
    let pixels = capture_rect_bgra(x, y, w, h)?;
    let label = screenshot_label(status_game.as_ref(), &device);

    let dir = PathBuf::from(&cfg.storage_folder).join("Screenshots");
    let file_name = format!(
        "{}_{}.png",
        label,
        chrono::Local::now().format("%Y-%m-%d_%H-%M-%S")
    );
    let mut path = dir.join(&file_name);
    if path.exists() {
        path = dir.join(format!(
            "{}_{}.png",
            label,
            chrono::Local::now().format("%Y-%m-%d_%H-%M-%S_%3f")
        ));
    }
    write_png_atomic(&path, w, h, &pixels)?;
    let copied = if cfg.screenshot_clipboard {
        copy_dib_to_clipboard(w, h, &pixels).is_ok()
    } else {
        false
    };
    let size_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let res = ScreenshotResult {
        path: path.to_string_lossy().into_owned(),
        file_name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        size_bytes,
        width: w,
        height: h,
        copied,
    };
    let _ = app.emit("screenshot-taken", &res);
    std::thread::spawn(shutter_click);
    Ok(res)
}

pub fn capture_now(app: &AppHandle, engine: &Engine) -> Result<ScreenshotResult, String> {
    capture_with_game(app, engine.snapshot().game)
}

fn screenshots_dir() -> PathBuf {
    let cfg = config::read(&config::path()).unwrap_or_default();
    PathBuf::from(cfg.storage_folder).join("Screenshots")
}

fn verified_screenshot(path: &str) -> Result<PathBuf, String> {
    let dir = screenshots_dir();
    let p = PathBuf::from(path);
    if !p.is_file()
        || !p
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("png"))
    {
        return Err("ملف لقطة الشاشة غير موجود".into());
    }
    let canon_dir = fs::canonicalize(&dir).map_err(|e| e.to_string())?;
    let canon_p = fs::canonicalize(&p).map_err(|e| e.to_string())?;
    if !canon_p.starts_with(canon_dir) {
        return Err("مسار غير مصرح به".into());
    }
    Ok(p)
}

#[tauri::command]
pub async fn take_screenshot(
    app: AppHandle,
    engine: State<'_, Engine>,
) -> Result<ScreenshotResult, String> {
    let handle = app.clone();
    let status_game = engine.snapshot().game;
    tauri::async_runtime::spawn_blocking(move || capture_with_game(&handle, status_game))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn screenshots_list() -> Result<Vec<ScreenshotItem>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let dir = screenshots_dir();
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut items = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
            let p = entry.path();
            if !p.is_file()
                || !p
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("png"))
            {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let created_at = meta
                .created()
                .or_else(|_| meta.modified())
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as i64);
            items.push(ScreenshotItem {
                file_path: p.to_string_lossy().into_owned(),
                file_name: p
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                created_at,
                size_bytes: meta.len(),
            });
        }
        items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(items)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn screenshot_data(path: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let p = verified_screenshot(&path)?;
        let bytes = fs::read(p).map_err(|e| e.to_string())?;
        Ok(format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn screenshot_action(
    app: AppHandle,
    path: String,
    action: String,
) -> Result<(), String> {
    let p = verified_screenshot(&path)?;
    match action.as_str() {
        "copy" => {
            tauri::async_runtime::spawn_blocking(move || copy_png_file_to_clipboard(&p))
                .await
                .map_err(|e| e.to_string())??;
        }
        "folder" => {
            Command::new("explorer.exe")
                .arg("/select,")
                .arg(p)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        "trash" => {
            tauri::async_runtime::spawn_blocking(move || trash::delete(p))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            let _ = app.emit("screenshot-taken", ());
        }
        _ => return Err("إجراء غير صالح".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_monitor_rect_and_dib_layout() {
        // Secondary monitor at negative/offset coordinates (e.g. above or right of primary)
        assert_eq!(monitor_rect(269, -768, 1635, 0).unwrap(), (269, -768, 1366, 768));
        assert_eq!(monitor_rect(0, 0, 1920, 1080).unwrap(), (0, 0, 1920, 1080));
        assert!(monitor_rect(100, 100, 100, 200).is_err());
        assert!(monitor_rect(200, 100, 100, 200).is_err());

        // Verify bottom-up DIB layout (2x2 image: top row red, bottom row blue)
        let top_down = vec![
            0, 0, 255, 255, 0, 0, 255, 255, // top row BGRA (red)
            255, 0, 0, 255, 255, 0, 0, 255, // bottom row BGRA (blue)
        ];
        let dib = build_dib_bytes(2, 2, &top_down);
        assert_eq!(dib.len(), 40 + 16);
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
        // First pixel in bottom-up DIB must be the bottom row (blue: B=255, G=0, R=0, A=255)
        assert_eq!(&dib[40..44], &[255, 0, 0, 255]);
        // Second row in bottom-up DIB must be the top row (red: B=0, G=0, R=255, A=255)
        assert_eq!(&dib[48..52], &[0, 0, 255, 255]);

        // Active sticky game name on matching monitor produces clean PNG prefix
        let hsr = Game {
            name: "Honkai: Star Rail".into(),
            device: "\\\\.\\DISPLAY1".into(),
            pid: 7777,
        };
        assert_eq!(screenshot_label(Some(&hsr), "\\\\.\\DISPLAY1"), "Honkai_Star_Rail");
        assert_eq!(screenshot_label(Some(&hsr), "\\\\.\\display1"), "Honkai_Star_Rail");
        // Cursor on a different monitor falls back to Desktop
        assert_eq!(screenshot_label(Some(&hsr), "\\\\.\\DISPLAY2"), "Desktop");
        assert_eq!(screenshot_label(None, "\\\\.\\DISPLAY1"), "Desktop");
    }
}
