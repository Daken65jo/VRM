use crate::capture::{controller::Engine, encoder};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_autostart::ManagerExt;

const FFPROBE_HASH: &str = "54B944D6095C4588D7548424D7ACD5118390A9D4F01B1C92F841547FC9A7429C";
const LIBMPV_HASH: &str = "E38319752B698D15A38B8AFB89AEB94120E7842AFCED81C81F7EBBB05D224F1F";

#[derive(Serialize)]
pub struct ReadinessItem {
    pub id: &'static str,
    pub label: &'static str,
    pub ok: bool,
    pub detail: String,
}

fn sha256_hex(path: &Path) -> io::Result<String> {
    let mut h = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut h)?;
    Ok(format!("{:X}", h.finalize()))
}

fn has_blocked_hook_files(dirs: &[&Path]) -> bool {
    for dir in dirs {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if name.contains("graphics-hook")
                    || name.contains("win-capture.dll")
                    || name.contains("game_capture")
                {
                    return true;
                }
            }
        }
    }
    false
}

#[tauri::command]
pub async fn readiness_check(
    app: AppHandle,
    engine: State<'_, Engine>,
) -> Result<Vec<ReadinessItem>, String> {
    let status = engine.snapshot();
    let resource_dir = app.path().resource_dir().map_err(|e| e.to_string())?;
    let exe_dir = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or_else(|| "exe dir missing".to_string())?
        .to_path_buf();
    let autostart_enabled = app.autolaunch().is_enabled().unwrap_or(false);

    tauri::async_runtime::spawn_blocking(move || {
        let runtime_dir = resource_dir.join("runtime");
        let ffprobe = runtime_dir.join("ffprobe.exe");
        let libmpv = exe_dir.join("player").join("libmpv-2.dll");

        // 1. GPU + Profile
        let gpu = status.gpu;
        let gpu_ok = !gpu.name.is_empty() && !gpu.name.contains("غير متوفرة");
        let gpu_detail = if gpu_ok {
            format!(
                "{} ({:.1} GB) — ملف {}",
                gpu.name,
                gpu.mib as f64 / 1024.0,
                gpu.profile
            )
        } else {
            "لم يُكتشف كرت شاشة NVIDIA مدعوم".into()
        };

        // 2. FFmpeg & FFprobe
        let ffmpeg_ok = encoder::runtime(&runtime_dir).is_ok();
        let ffprobe_ok = sha256_hex(&ffprobe).is_ok_and(|h| h == FFPROBE_HASH);
        let media_detail = match (ffmpeg_ok, ffprobe_ok) {
            (true, true) => "ffmpeg.exe و ffprobe.exe جاهزان ومتحقق من بصمتهما".into(),
            (true, false) => "ffmpeg.exe جاهز، لكن ffprobe.exe مفقود أو غير مطابق".into(),
            (false, true) => "ffprobe.exe جاهز، لكن ffmpeg.exe مفقود أو غير مطابق".into(),
            (false, false) => "ملفات runtime/ffmpeg.exe و ffprobe.exe مفقودة".into(),
        };

        // 3. libmpv-2.dll
        let mpv_ok = sha256_hex(&libmpv).is_ok_and(|h| h == LIBMPV_HASH);
        let mpv_detail = if mpv_ok {
            "player/libmpv-2.dll جاهز للمعاينة ثلاثية المسارات".into()
        } else if libmpv.is_file() {
            "player/libmpv-2.dll موجود لكن ببصمة مختلفة".into()
        } else {
            "ملف player/libmpv-2.dll غير موجود".into()
        };

        // 4. Capture backend + Vanguard safety
        let guard_active = encoder::guard("game_capture").is_err()
            && encoder::guard("graphics-hook64.dll").is_err()
            && encoder::guard("win-capture.dll").is_err()
            && encoder::guard("ddagrab").is_ok()
            && encoder::guard("gfxcapture").is_ok();
        let clean_dirs = !has_blocked_hook_files(&[&resource_dir, &runtime_dir, &exe_dir]);
        let vanguard_ok = guard_active && clean_dirs;
        let backend_label = if status.source.is_empty() {
            "DXGI Desktop Duplication / WGC (جاهز — خامل)"
        } else if status.source == "WGC" {
            "Windows Graphics Capture (WGC نشط)"
        } else {
            "DXGI Desktop Duplication (نشط)"
        };
        let vanguard_detail = if vanguard_ok {
            format!(
                "{backend_label} • خالٍ تمامًا من graphics-hook و game_capture (بدون حقن DLL)"
            )
        } else {
            "تم رصد ملفات حقن محظورة أو تعطل حارس الأمان".into()
        };

        // 5. Autostart (--minimized) & Close-to-Tray WebView2 destroy
        let lifecycle_detail = format!(
            "التشغيل التلقائي (--minimized): {} • تدمير WebView2 عند الإغلاق للعلبة: مفعّل • نسخة واحدة: مفعّل",
            if autostart_enabled { "مفعّل" } else { "غير مفعّل" }
        );

        vec![
            ReadinessItem {
                id: "gpu",
                label: "كرت الشاشة وملف NVENC",
                ok: gpu_ok,
                detail: gpu_detail,
            },
            ReadinessItem {
                id: "ffmpeg",
                label: "محرك FFmpeg و FFprobe",
                ok: ffmpeg_ok && ffprobe_ok,
                detail: media_detail,
            },
            ReadinessItem {
                id: "libmpv",
                label: "مشغّل المعاينة libmpv-2.dll",
                ok: mpv_ok,
                detail: mpv_detail,
            },
            ReadinessItem {
                id: "vanguard",
                label: "محرك الالتقاط وسلامة Vanguard",
                ok: vanguard_ok,
                detail: vanguard_detail,
            },
            ReadinessItem {
                id: "lifecycle",
                label: "البدء التلقائي (--minimized) وتوفير الذاكرة",
                ok: true,
                detail: lifecycle_detail,
            },
        ]
    })
    .await
    .map_err(|e| e.to_string())
}
