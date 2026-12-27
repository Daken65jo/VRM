mod clipboard;
pub mod plan;

use crate::{capture::encoder, library::Library, player::Player};
use plan::{DiscordPlan, DiscordPreset, TrimMode};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, State};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct RunningJob {
    id: u64,
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

#[derive(Default)]
pub struct ExportManager {
    active: Mutex<Option<RunningJob>>,
    last_output: Mutex<Option<PathBuf>>,
}

impl ExportManager {
    pub fn cancel(&self) {
        if let Some(job) = self.active.lock().unwrap().as_ref() {
            job.cancelled.store(true, Ordering::SeqCst);
            if let Some(child) = job.child.lock().unwrap().as_mut() {
                let _ = child.kill();
            }
        }
    }

    fn finish(&self, id: u64) {
        let mut guard = self.active.lock().unwrap();
        if guard.as_ref().is_some_and(|j| j.id == id) {
            *guard = None;
        }
    }
}

#[derive(Deserialize)]
pub struct TrimRequest {
    pub clip_id: i64,
    pub start: f64,
    pub end: f64,
    pub mode: TrimMode,
    pub mix: Vec<f64>,
    pub replace: bool,
}

#[derive(Deserialize)]
pub struct DiscordRequest {
    pub clip_id: i64,
    pub start: f64,
    pub end: f64,
    pub preset_mb: u32,
    pub mix: Vec<f64>,
}

#[derive(Serialize, Clone)]
pub struct ExportProgress {
    pub job_id: u64,
    pub percent: u8,
    pub stage: String,
    pub done: bool,
    pub cancelled: bool,
    pub error: Option<String>,
    pub output_path: Option<String>,
    pub output_name: Option<String>,
    pub size_bytes: Option<u64>,
    pub replaced: bool,
}

struct TempGuard(PathBuf);
impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct PassLogGuard(PathBuf);
impl Drop for PassLogGuard {
    fn drop(&mut self) {
        if let Some(parent) = self.0.parent() {
            let prefix = self.0.file_name().unwrap_or_default().to_string_lossy();
            if let Ok(entries) = fs::read_dir(parent) {
                for entry in entries.flatten() {
                    if entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(prefix.as_ref())
                    {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
}

fn temp_file(dir: &Path, ext: &str) -> TempGuard {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    TempGuard(dir.join(format!("vrm-{}-{n}.{ext}", std::process::id())))
}

fn validate_range(start: f64, end: f64) -> Result<f64, String> {
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start + 0.1 {
        return Err("نطاق القص غير صالح".into());
    }
    Ok(end - start)
}

fn run_ffmpeg_with_progress(
    app: &AppHandle,
    job_id: u64,
    ff: &Path,
    args: &[String],
    duration_sec: f64,
    stage: &str,
    range_start: u8,
    range_end: u8,
    cancelled: &Arc<AtomicBool>,
    slot: &Arc<Mutex<Option<Child>>>,
) -> Result<(), String> {
    if cancelled.load(Ordering::SeqCst) {
        return Err("cancelled".into());
    }
    let mut cmd = encoder::command(ff);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("تعذّر تشغيل FFmpeg: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    *slot.lock().unwrap() = Some(child);

    let err_handle = thread::spawn(move || {
        let mut out = String::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if out.len() < 800 {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&line);
            }
        }
        out
    });

    let mut last_pct = range_start;
    let total_us = (duration_sec * 1_000_000.0).max(1.0);
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Some(val) = line.strip_prefix("out_time_us=") {
            if let Ok(us) = val.trim().parse::<f64>() {
                let frac = (us / total_us).clamp(0.0, 1.0);
                let pct = range_start
                    + ((f64::from(range_end.saturating_sub(range_start)) * frac).round() as u8);
                if pct != last_pct {
                    last_pct = pct;
                    let _ = app.emit(
                        "export-progress",
                        ExportProgress {
                            job_id,
                            percent: pct,
                            stage: stage.into(),
                            done: false,
                            cancelled: false,
                            error: None,
                            output_path: None,
                            output_name: None,
                            size_bytes: None,
                            replaced: false,
                        },
                    );
                }
            }
        }
    }

    let status = {
        let mut guard = slot.lock().unwrap();
        if let Some(mut c) = guard.take() {
            c.wait().map_err(|e| e.to_string())?
        } else {
            return Err("cancelled".into());
        }
    };
    let err_msg = err_handle.join().unwrap_or_default();
    if cancelled.load(Ordering::SeqCst) {
        return Err("cancelled".into());
    }
    if !status.success() {
        return Err(if err_msg.is_empty() {
            "فشلت عملية FFmpeg".into()
        } else {
            format!("فشلت عملية FFmpeg: {err_msg}")
        });
    }
    Ok(())
}

fn emit_done(app: &AppHandle, progress: ExportProgress) {
    let _ = app.emit("export-progress", progress);
}

#[tauri::command]
pub fn export_plan(duration_sec: f64, preset_mb: u32, has_audio: bool) -> Result<DiscordPlan, String> {
    let preset = DiscordPreset::from_mb(preset_mb)?;
    plan::plan_discord(duration_sec, preset, has_audio)
}

#[tauri::command]
pub fn export_cancel(manager: State<ExportManager>) {
    manager.cancel();
}

#[tauri::command]
pub fn export_trim(
    app: AppHandle,
    library: State<Library>,
    player: State<Player>,
    manager: State<ExportManager>,
    req: TrimRequest,
) -> Result<u64, String> {
    let duration = validate_range(req.start, req.end)?;
    let (input, track_count) = library.clip(req.clip_id)?;
    let dir = app
        .path()
        .resource_dir()
        .map_err(|e| e.to_string())?
        .join("runtime");
    let ff = encoder::runtime(&dir).map_err(|e| e.to_string())?;
    let parent = input
        .parent()
        .ok_or_else(|| "مسار الملف غير صالح".to_string())?
        .to_path_buf();
    let orig_ext = input
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4")
        .to_ascii_lowercase();
    let out_ext = if req.replace {
        orig_ext.clone()
    } else if req.mode == TrimMode::Lossless && matches!(orig_ext.as_str(), "webm" | "avi") {
        orig_ext.clone()
    } else {
        "mp4".into()
    };
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("clip");
    let final_path = if req.replace {
        input.clone()
    } else {
        parent.join(format!(
            "{stem}_trim_{}.{out_ext}",
            chrono::Local::now().format("%Y%m%d_%H%M%S")
        ))
    };

    let job_id = SEQ.fetch_add(1, Ordering::Relaxed);
    let cancelled = Arc::new(AtomicBool::new(false));
    let child_slot = Arc::new(Mutex::new(None));
    {
        let mut active = manager.active.lock().unwrap();
        if active.is_some() {
            return Err("توجد عملية تصدير جارية بالفعل".into());
        }
        *active = Some(RunningJob {
            id: job_id,
            cancelled: cancelled.clone(),
            child: child_slot.clone(),
        });
    }

    let mix: Vec<f64> = req.mix.into_iter().take(track_count.min(3)).collect();
    if req.replace {
        // Release libmpv file handle before replacing the original clip.
        player.close();
    }

    let handle = app.clone();
    thread::spawn(move || {
        let tmp = temp_file(&parent, &out_ext);
        let stage = match req.mode {
            TrimMode::Lossless => "جارٍ القص الفوري…",
            TrimMode::AudioMix => "جارٍ القص وحفظ تعديلات الصوت…",
        };
        emit_done(
            &handle,
            ExportProgress {
                job_id,
                percent: 2,
                stage: stage.into(),
                done: false,
                cancelled: false,
                error: None,
                output_path: None,
                output_name: None,
                size_bytes: None,
                replaced: req.replace,
            },
        );
        let args = match req.mode {
            TrimMode::Lossless => plan::lossless_trim_args(&input, &tmp.0, req.start, req.end),
            TrimMode::AudioMix => {
                plan::audio_mix_trim_args(&input, &tmp.0, req.start, req.end, &mix)
            }
        };
        let run = run_ffmpeg_with_progress(
            &handle,
            job_id,
            &ff,
            &args,
            duration,
            stage,
            2,
            94,
            &cancelled,
            &child_slot,
        );
        let outcome = run.and_then(|()| {
            if req.replace {
                // Allow helper process a brief moment to close the file handle on Windows.
                let mut recycled = Err("تعذّر نقل الملف الأصلي إلى سلة المحذوفات".to_string());
                for _ in 0..10 {
                    match trash::delete(&input) {
                        Ok(()) => {
                            recycled = Ok(());
                            break;
                        }
                        Err(e) => {
                            recycled = Err(format!("تعذّر نقل الملف الأصلي إلى سلة المحذوفات: {e}"));
                            thread::sleep(Duration::from_millis(120));
                        }
                    }
                }
                recycled?;
            }
            fs::rename(&tmp.0, &final_path).map_err(|e| format!("تعذّر حفظ الملف الناتج: {e}"))?;
            let size = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
            Ok(size)
        });

        let mgr = handle.state::<ExportManager>();
        mgr.finish(job_id);
        match outcome {
            Ok(size) => {
                *mgr.last_output.lock().unwrap() = Some(final_path.clone());
                handle.state::<Library>().reindex(final_path.clone());
                emit_done(
                    &handle,
                    ExportProgress {
                        job_id,
                        percent: 100,
                        stage: "اكتمل القص بنجاح".into(),
                        done: true,
                        cancelled: false,
                        error: None,
                        output_path: Some(final_path.to_string_lossy().into_owned()),
                        output_name: Some(
                            final_path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        ),
                        size_bytes: Some(size),
                        replaced: req.replace,
                    },
                );
            }
            Err(e) if e == "cancelled" => {
                emit_done(
                    &handle,
                    ExportProgress {
                        job_id,
                        percent: 0,
                        stage: "تم إلغاء العملية".into(),
                        done: true,
                        cancelled: true,
                        error: None,
                        output_path: None,
                        output_name: None,
                        size_bytes: None,
                        replaced: false,
                    },
                );
            }
            Err(e) => {
                emit_done(
                    &handle,
                    ExportProgress {
                        job_id,
                        percent: 0,
                        stage: "فشل القص".into(),
                        done: true,
                        cancelled: false,
                        error: Some(e),
                        output_path: None,
                        output_name: None,
                        size_bytes: None,
                        replaced: false,
                    },
                );
            }
        }
    });

    Ok(job_id)
}

#[tauri::command]
pub fn export_discord(
    app: AppHandle,
    library: State<Library>,
    manager: State<ExportManager>,
    req: DiscordRequest,
) -> Result<u64, String> {
    let duration = validate_range(req.start, req.end)?;
    let preset = DiscordPreset::from_mb(req.preset_mb)?;
    let (input, track_count) = library.clip(req.clip_id)?;
    let mix: Vec<f64> = req.mix.into_iter().take(track_count.min(3)).collect();
    let mut plan = plan::plan_discord(duration, preset, !mix.is_empty())?;

    let dir = app
        .path()
        .resource_dir()
        .map_err(|e| e.to_string())?
        .join("runtime");
    let ff = encoder::runtime(&dir).map_err(|e| e.to_string())?;
    let parent = input
        .parent()
        .ok_or_else(|| "مسار الملف غير صالح".to_string())?
        .to_path_buf();
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("clip");
    let final_path = parent.join(format!(
        "{stem}_discord_{}mb_{}.mp4",
        preset.cap_mb(),
        chrono::Local::now().format("%Y%m%d_%H%M%S")
    ));

    let job_id = SEQ.fetch_add(1, Ordering::Relaxed);
    let cancelled = Arc::new(AtomicBool::new(false));
    let child_slot = Arc::new(Mutex::new(None));
    {
        let mut active = manager.active.lock().unwrap();
        if active.is_some() {
            return Err("توجد عملية تصدير جارية بالفعل".into());
        }
        *active = Some(RunningJob {
            id: job_id,
            cancelled: cancelled.clone(),
            child: child_slot.clone(),
        });
    }

    let handle = app.clone();
    thread::spawn(move || {
        let tmp = temp_file(&parent, "mp4");
        let passlog = PassLogGuard(
            std::env::temp_dir().join(format!("vrm-x264-{}-{job_id}", std::process::id())),
        );
        emit_done(
            &handle,
            ExportProgress {
                job_id,
                percent: 1,
                stage: "المرحلة 1 من 2 — تحليل الفيديو…".into(),
                done: false,
                cancelled: false,
                error: None,
                output_path: None,
                output_name: None,
                size_bytes: None,
                replaced: false,
            },
        );

        let encode_two_pass = |p: &DiscordPlan, p1_a: u8, p1_b: u8, p2_a: u8, p2_b: u8| -> Result<u64, String> {
            let pass1 = plan::discord_pass1_args(&input, &passlog.0, req.start, req.end, p);
            run_ffmpeg_with_progress(
                &handle,
                job_id,
                &ff,
                &pass1,
                duration,
                "المرحلة 1 من 2 — تحليل الفيديو…",
                p1_a,
                p1_b,
                &cancelled,
                &child_slot,
            )?;
            let pass2 = plan::discord_pass2_args(
                &input,
                &tmp.0,
                &passlog.0,
                req.start,
                req.end,
                p,
                &mix,
            );
            run_ffmpeg_with_progress(
                &handle,
                job_id,
                &ff,
                &pass2,
                duration,
                "المرحلة 2 من 2 — ترميز لـ Discord…",
                p2_a,
                p2_b,
                &cancelled,
                &child_slot,
            )?;
            fs::metadata(&tmp.0)
                .map(|m| m.len())
                .map_err(|e| format!("تعذّر قراءة حجم الملف: {e}"))
        };

        let outcome = encode_two_pass(&plan, 1, 45, 45, 96).and_then(|mut size| {
            // Strict size-cap check: if output somehow exceeded cap, retry once with tighter video bitrate.
            if size >= preset.hard_cap_bytes() {
                let ratio = (preset.budget_bytes() as f64 / size as f64) * 0.90;
                plan.video_kbps = ((plan.video_kbps as f64 * ratio).floor() as u32).max(120);
                size = encode_two_pass(&plan, 96, 97, 97, 99)?;
            }
            plan::validate_size_cap(size, preset)?;
            fs::rename(&tmp.0, &final_path).map_err(|e| format!("تعذّر حفظ الملف الناتج: {e}"))?;
            Ok(size)
        });

        drop(passlog);
        let mgr = handle.state::<ExportManager>();
        mgr.finish(job_id);
        match outcome {
            Ok(size) => {
                *mgr.last_output.lock().unwrap() = Some(final_path.clone());
                handle.state::<Library>().reindex(final_path.clone());
                emit_done(
                    &handle,
                    ExportProgress {
                        job_id,
                        percent: 100,
                        stage: "اكتمل التصدير لـ Discord".into(),
                        done: true,
                        cancelled: false,
                        error: None,
                        output_path: Some(final_path.to_string_lossy().into_owned()),
                        output_name: Some(
                            final_path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        ),
                        size_bytes: Some(size),
                        replaced: false,
                    },
                );
            }
            Err(e) if e == "cancelled" => {
                emit_done(
                    &handle,
                    ExportProgress {
                        job_id,
                        percent: 0,
                        stage: "تم إلغاء التصدير".into(),
                        done: true,
                        cancelled: true,
                        error: None,
                        output_path: None,
                        output_name: None,
                        size_bytes: None,
                        replaced: false,
                    },
                );
            }
            Err(e) => {
                emit_done(
                    &handle,
                    ExportProgress {
                        job_id,
                        percent: 0,
                        stage: "فشل التصدير".into(),
                        done: true,
                        cancelled: false,
                        error: Some(e),
                        output_path: None,
                        output_name: None,
                        size_bytes: None,
                        replaced: false,
                    },
                );
            }
        }
    });

    Ok(job_id)
}

fn verify_exported_path(
    library: &Library,
    manager: &ExportManager,
    path: &str,
) -> Result<PathBuf, String> {
    let p = PathBuf::from(path);
    if !p.is_file() {
        return Err("الملف غير موجود".into());
    }
    let is_last = manager
        .last_output
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|last| last == &p);
    if !is_last && !library.contains(&p) {
        return Err("مسار الملف خارج مجلد الحفظ".into());
    }
    Ok(p)
}

#[tauri::command]
pub fn copy_file_to_clipboard(
    library: State<Library>,
    manager: State<ExportManager>,
    path: String,
) -> Result<(), String> {
    let p = verify_exported_path(&library, &manager, &path)?;
    clipboard::copy_file(&p)
}

#[tauri::command]
pub fn reveal_file(
    library: State<Library>,
    manager: State<ExportManager>,
    path: String,
) -> Result<(), String> {
    let p = verify_exported_path(&library, &manager, &path)?;
    Command::new("explorer.exe")
        .arg("/select,")
        .arg(p)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
#[ignore = "requires bundled FFmpeg"]
fn real_trim_and_discord_export() {
    let dir = std::env::temp_dir().join(format!("vrm-export-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let ff = encoder::runtime(Path::new("runtime")).unwrap();
    let src = dir.join("source.mkv");
    let status = encoder::command(&ff)
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=48000",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=stereo",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-map",
            "3:a",
            "-t",
            "8",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
            "-y",
        ])
        .arg(&src)
        .status()
        .unwrap();
    assert!(status.success());

    // 1. Lossless trim preserves all 3 audio tracks
    let lossless_out = dir.join("lossless.mp4");
    let args = plan::lossless_trim_args(&src, &lossless_out, 1.0, 5.0);
    assert!(encoder::command(&ff).args(&args).status().unwrap().success());
    assert!(fs::metadata(&lossless_out).unwrap().len() > 1000);

    // 2. Audio-mix trim copies video and mixes 3 tracks to 1 stereo AAC
    let mix_out = dir.join("mix.mp4");
    let args = plan::audio_mix_trim_args(&src, &mix_out, 1.0, 5.0, &[1.0, 0.0, 0.8]);
    assert!(encoder::command(&ff).args(&args).status().unwrap().success());
    assert!(fs::metadata(&mix_out).unwrap().len() > 1000);

    // 3. Discord 2-pass export (< 10 MB) produces valid H.264 MP4 under hard cap
    let p = plan::plan_discord(4.0, DiscordPreset::Cap10, true).unwrap();
    let passlog = PassLogGuard(dir.join("x264pass"));
    let discord_out = dir.join("discord.mp4");
    let p1 = plan::discord_pass1_args(&src, &passlog.0, 1.0, 5.0, &p);
    assert!(encoder::command(&ff).args(&p1).status().unwrap().success());
    let p2 = plan::discord_pass2_args(&src, &discord_out, &passlog.0, 1.0, 5.0, &p, &[1.0, 0.5, 0.0]);
    assert!(encoder::command(&ff).args(&p2).status().unwrap().success());
    let sz = fs::metadata(&discord_out).unwrap().len();
    plan::validate_size_cap(sz, DiscordPreset::Cap10).unwrap();

    drop(passlog);
    fs::remove_dir_all(dir).unwrap();
}
