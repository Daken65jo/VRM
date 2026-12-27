use super::*;
use regex::Regex;
use serde_json::Value;
use std::{
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::LazyLock,
    time::SystemTime,
};

pub fn video(p: &Path) -> bool {
    static TEMP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^vrm-\d+-\d+\.(mp4|mkv|webm|mov|avi)$").unwrap());
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    !TEMP.is_match(name)
        && p.extension().is_some_and(|s| {
            matches!(
                s.to_string_lossy().to_ascii_lowercase().as_str(),
                "mp4" | "mkv" | "webm" | "mov" | "avi"
            )
        })
}
fn tag(v: &Value, key: &str) -> Option<String> {
    let value = v
        .get("tags")?
        .as_object()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))?
        .1
        .as_str()?
        .trim();
    (!value.is_empty()).then(|| value.chars().take(120).collect())
}
fn infer(root: &Path, p: &Path, meta: &Value) -> String {
    if let Some(parent) = p.parent().filter(|f| *f != root && f.starts_with(root)) {
        if let Some(name) = parent.file_name().and_then(|s| s.to_str()) {
            if !matches!(
                name.trim().to_lowercase().as_str(),
                "clips"
                    | "videos"
                    | "captures"
                    | "new folder"
                    | "moments"
                    | "recordings"
                    | "highlights"
            ) {
                return name.into();
            }
        }
    }
    for key in ["game", "title", "comment"] {
        if let Some(s) = tag(meta, key) {
            return s;
        }
    }
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:(?:steelseries(?: gg)?(?: moments)?|moments|shadowplay|nvidia(?: geforce experience)?)[ _-]+)?(.+?)[ _.-]+(?:20\d\d(?:[-_. ]?\d\d){0,2}\b|20\d{6}|clip\b|highlight\b|moment\b)").unwrap()
    });
    let stem = p
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .replace('_', " ");
    if let Some(m) = PREFIX.captures(&stem) {
        let name = m[1].trim_matches([' ', '-', '.']);
        if !name.is_empty()
            && !matches!(
                name.to_ascii_lowercase().as_str(),
                "video"
                    | "recording"
                    | "clip"
                    | "capture"
                    | "desktop"
                    | "obs"
                    | "shadowplay"
                    | "moments"
                    | "steelseries moments"
            )
            && !name.starts_with(|c: char| c.is_ascii_digit())
        {
            return name.into();
        }
    }
    "سطح المكتب / أخرى".into()
}
pub fn stamp(t: std::io::Result<SystemTime>) -> i64 {
    t.ok()
        .and_then(|v| v.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |v| v.as_millis() as i64)
}
fn rate(s: &str) -> f64 {
    let (a, b) = s.split_once('/').unwrap_or((s, "1"));
    let n = a.parse::<f64>().unwrap_or_default() / b.parse::<f64>().unwrap_or_default();
    if n.is_finite() {
        (n * 100.).round() / 100.
    } else {
        0.
    }
}
pub fn probe(bin: &Path, root: &Path, p: &Path, m: &fs::Metadata) -> Clip {
    let info=Command::new(bin.join("ffprobe.exe")).creation_flags(0x08000000)
 .args(["-v","error","-threads","1","-protocol_whitelist","file","-show_entries","format=duration:format_tags=title,game,comment:stream=index,codec_name,codec_type,width,height,avg_frame_rate,r_frame_rate,channels,duration:stream_disposition=attached_pic:stream_tags=title,handler_name","-of","json","-i"]).arg(p).output().ok().and_then(|o|serde_json::from_slice::<Value>(&o.stdout).ok()).unwrap_or_default();
    let streams = info["streams"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let v = streams
        .iter()
        .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1)
        .unwrap_or(&Value::Null);
    let audio = streams
        .iter()
        .filter(|s| s["codec_type"] == "audio")
        .map(|s| Track {
            index: s["index"].as_u64().unwrap_or_default(),
            title: tag(s, "title")
                .or_else(|| tag(s, "handler_name"))
                .unwrap_or_default(),
            codec: s["codec_name"].as_str().unwrap_or_default().into(),
            channels: s["channels"].as_u64().unwrap_or_default(),
        })
        .collect();
    let duration = info["format"]["duration"]
        .as_str()
        .or_else(|| v["duration"].as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or_default();
    let fps = rate(v["avg_frame_rate"].as_str().unwrap_or_default());
    Clip {
        id: 0,
        file_path: p.to_string_lossy().into(),
        file_name: p.file_name().unwrap().to_string_lossy().into(),
        game_name: infer(root, p, &info["format"]),
        created_at: stamp(m.created()),
        modified_at: stamp(m.modified()),
        size_bytes: m.len(),
        duration_ms: (duration * 1000.) as u64,
        width: v["width"].as_u64().unwrap_or_default(),
        height: v["height"].as_u64().unwrap_or_default(),
        fps: if fps > 0. {
            fps
        } else {
            rate(v["r_frame_rate"].as_str().unwrap_or_default())
        },
        video_codec: v["codec_name"].as_str().unwrap_or_default().into(),
        audio,
        is_favorite: false,
        thumb_path: String::new(),
    }
}
pub fn thumbnail(bin: &Path, p: &Path, to: &Path, ms: u64) -> bool {
    let tmp = to.with_extension("tmp.webp");
    let ok = crate::capture::encoder::command(&bin.join("ffmpeg.exe"))
        .args([
            "-protocol_whitelist",
            "file",
            "-threads",
            "1",
            "-ss",
            &format!("{:.3}", ms.min(10000) as f64 / 5000.),
            "-i",
        ])
        .arg(p)
        .args([
            "-map",
            "0:V:0",
            "-an",
            "-frames:v",
            "1",
            "-vf",
            "scale=320:-2",
            "-c:v",
            "libwebp",
            "-quality",
            "65",
            "-threads",
            "1",
            "-y",
        ])
        .arg(&tmp)
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
        && fs::rename(&tmp, to).is_ok();
    if !ok {
        let _ = fs::remove_file(tmp);
    }
    ok
}
#[test]
fn grouping() {
    let root = Path::new("D:/Videos");
    let tags = serde_json::json!({"tags":{"GAME":"Game","title":"Title","comment":"Comment"}});
    for (file, meta, result) in [
        ("Apex/a.mp4", &tags, "Apex"),
        ("Clips/a.mov", &tags, "Game"),
        ("Valorant_2025-05-01.mp4", &Value::Null, "Valorant"),
        (
            "New folder/SteelSeries Moments - Rocket League 2024.01.01.mkv",
            &Value::Null,
            "Rocket League",
        ),
        (
            "Captures/ShadowPlay - Doom 2024-01-01.avi",
            &Value::Null,
            "Doom",
        ),
        ("random.webm", &Value::Null, "سطح المكتب / أخرى"),
    ] {
        assert_eq!(infer(root, &root.join(file), meta), result)
    }
}
