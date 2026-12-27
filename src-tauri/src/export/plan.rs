use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrimMode {
    Lossless,
    AudioMix,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiscordPreset {
    #[serde(rename = "10")]
    Cap10,
    #[serde(rename = "20")]
    Cap20,
    #[serde(rename = "50")]
    Cap50,
}

impl DiscordPreset {
    pub fn from_mb(mb: u32) -> Result<Self, String> {
        match mb {
            10 => Ok(Self::Cap10),
            20 => Ok(Self::Cap20),
            50 => Ok(Self::Cap50),
            _ => Err("حد حجم Discord غير صالح".into()),
        }
    }

    pub fn cap_mb(self) -> u32 {
        match self {
            Self::Cap10 => 10,
            Self::Cap20 => 20,
            Self::Cap50 => 50,
        }
    }

    /// Target encoding budget in MiB (leaves headroom below the hard MB limit).
    pub fn budget_mib(self) -> f64 {
        match self {
            Self::Cap10 => 9.4,
            Self::Cap20 => 19.0,
            Self::Cap50 => 47.5,
        }
    }

    pub fn budget_bytes(self) -> u64 {
        (self.budget_mib() * 1024.0 * 1024.0).floor() as u64
    }

    /// Hard ceiling enforced after encoding (strictly below decimal MB and MiB).
    pub fn hard_cap_bytes(self) -> u64 {
        u64::from(self.cap_mb()) * 1_000_000
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiscordPlan {
    pub cap_mb: u32,
    pub budget_mib: f64,
    pub hard_cap_bytes: u64,
    pub duration_sec: f64,
    pub audio_kbps: u32,
    pub video_kbps: u32,
    pub max_height: u32,
    pub target_fps: Option<u32>,
    pub scale_label: String,
    pub warning: Option<String>,
}

/// Compute Discord bitrate budget and auto-downscale ladder.
pub fn plan_discord(
    duration_sec: f64,
    preset: DiscordPreset,
    has_audio: bool,
) -> Result<DiscordPlan, String> {
    if !duration_sec.is_finite() || duration_sec < 0.2 {
        return Err("مدة المقطع قصيرة جدًا للتصدير".into());
    }
    // Reserve 1.5% for MP4 container overhead on top of the budget headroom.
    let target_bits = (preset.budget_bytes() as f64) * 8.0 * 0.985;
    let initial_audio_kbps = if !has_audio {
        0
    } else if duration_sec >= 90.0 {
        96
    } else {
        128
    };
    let mut audio_kbps = initial_audio_kbps;
    let calc = |ak: u32| -> f64 {
        let audio_bits = f64::from(ak) * 1000.0 * duration_sec;
        ((target_bits - audio_bits) / duration_sec / 1000.0).floor()
    };
    let mut raw_video = calc(audio_kbps);
    if has_audio && audio_kbps == 128 && raw_video < 1100.0 {
        audio_kbps = 96;
        raw_video = calc(audio_kbps);
    }
    if raw_video < 120.0 {
        return Err(
            "مدة المقطع طويلة جدًا لهذا الحجم؛ قصّر المقطع أو اختر حدًا أكبر لـ Discord.".into(),
        );
    }
    let video_kbps = (raw_video as u32).min(25_000);
    let (max_height, target_fps, scale_label, warning) = if video_kbps >= 2000 {
        (1080, None, "الأصلية (حتى 1080p)".into(), None)
    } else if video_kbps >= 1100 {
        (720, Some(30), "720p @ 30fps".into(), None)
    } else if video_kbps >= 600 {
        (480, Some(30), "480p @ 30fps".into(), None)
    } else {
        (
            360,
            Some(30),
            "360p @ 30fps".into(),
            Some(
                "مدة المقطع طويلة بالنسبة للحد المختار؛ سيُخفض الدقة إلى 360p @ 30fps وقد تتأثر حدة الصورة."
                    .into(),
            ),
        )
    };
    Ok(DiscordPlan {
        cap_mb: preset.cap_mb(),
        budget_mib: preset.budget_mib(),
        hard_cap_bytes: preset.hard_cap_bytes(),
        duration_sec,
        audio_kbps,
        video_kbps,
        max_height,
        target_fps,
        scale_label,
        warning,
    })
}

pub fn validate_size_cap(size_bytes: u64, preset: DiscordPreset) -> Result<(), String> {
    if size_bytes == 0 {
        return Err("الملف الناتج فارغ".into());
    }
    let cap = preset.hard_cap_bytes();
    if size_bytes >= cap {
        return Err(format!(
            "تجاوز حجم الملف ({:.2} MB) الحد المطلوب ({} MB)",
            size_bytes as f64 / 1_000_000.0,
            preset.cap_mb()
        ));
    }
    Ok(())
}

pub fn audio_mix_filter(mix: &[f64]) -> Option<String> {
    let count = mix.len().min(3);
    if count == 0 {
        return None;
    }
    if count == 1 {
        let v = mix[0].clamp(0.0, 2.0);
        return Some(format!("[0:a:0]volume={v:.3},alimiter=latency=1[aout]"));
    }
    let mut filters = String::new();
    let mut pads = String::new();
    for (i, v) in mix.iter().take(count).enumerate() {
        let vol = v.clamp(0.0, 2.0);
        filters.push_str(&format!("[0:a:{i}]volume={vol:.3}[a{i}];"));
        pads.push_str(&format!("[a{i}]"));
    }
    Some(format!(
        "{filters}{pads}amix=inputs={count}:duration=first:normalize=0,alimiter=latency=1[aout]"
    ))
}

fn fmt_sec(sec: f64) -> String {
    format!("{:.3}", sec.max(0.0))
}

fn is_mp4_like(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v"))
}

pub fn lossless_trim_args(input: &Path, output: &Path, start: f64, end: f64) -> Vec<String> {
    let mut args = vec![
        "-ss".into(),
        fmt_sec(start),
        "-to".into(),
        fmt_sec(end),
        "-i".into(),
        input.to_string_lossy().into_owned(),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "0:a?".into(),
        "-c".into(),
        "copy".into(),
    ];
    if is_mp4_like(output) {
        args.push("-movflags".into());
        args.push("+faststart".into());
    }
    args.extend([
        "-progress".into(),
        "pipe:1".into(),
        "-nostats".into(),
        "-y".into(),
        output.to_string_lossy().into_owned(),
    ]);
    args
}

pub fn audio_mix_trim_args(
    input: &Path,
    output: &Path,
    start: f64,
    end: f64,
    mix: &[f64],
) -> Vec<String> {
    let mut args = vec![
        "-ss".into(),
        fmt_sec(start),
        "-to".into(),
        fmt_sec(end),
        "-i".into(),
        input.to_string_lossy().into_owned(),
    ];
    if let Some(graph) = audio_mix_filter(mix) {
        args.extend([
            "-filter_complex".into(),
            graph,
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "[aout]".into(),
            "-c:v".into(),
            "copy".into(),
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "160k".into(),
            "-ar".into(),
            "48000".into(),
            "-ac".into(),
            "2".into(),
        ]);
    } else {
        args.extend(["-map".into(), "0:v:0".into(), "-c:v".into(), "copy".into()]);
    }
    if is_mp4_like(output) {
        args.push("-movflags".into());
        args.push("+faststart".into());
    }
    args.extend([
        "-progress".into(),
        "pipe:1".into(),
        "-nostats".into(),
        "-y".into(),
        output.to_string_lossy().into_owned(),
    ]);
    args
}

fn video_filter(plan: &DiscordPlan) -> String {
    let scale = format!("scale=-2:'min(ih,{})'", plan.max_height);
    if let Some(fps) = plan.target_fps {
        format!("{scale},fps={fps},format=yuv420p")
    } else {
        format!("{scale},format=yuv420p")
    }
}

pub fn discord_pass1_args(
    input: &Path,
    passlog: &Path,
    start: f64,
    end: f64,
    plan: &DiscordPlan,
) -> Vec<String> {
    let maxrate = (plan.video_kbps as f64 * 1.4).round() as u32;
    let bufsize = plan.video_kbps * 2;
    vec![
        "-ss".into(),
        fmt_sec(start),
        "-to".into(),
        fmt_sec(end),
        "-i".into(),
        input.to_string_lossy().into_owned(),
        "-map".into(),
        "0:v:0".into(),
        "-vf".into(),
        video_filter(plan),
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "medium".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-b:v".into(),
        format!("{}k", plan.video_kbps),
        "-maxrate".into(),
        format!("{maxrate}k"),
        "-bufsize".into(),
        format!("{bufsize}k"),
        "-pass".into(),
        "1".into(),
        "-passlogfile".into(),
        passlog.to_string_lossy().into_owned(),
        "-an".into(),
        "-progress".into(),
        "pipe:1".into(),
        "-nostats".into(),
        "-f".into(),
        "mp4".into(),
        "-y".into(),
        "NUL".into(),
    ]
}

pub fn discord_pass2_args(
    input: &Path,
    output: &Path,
    passlog: &Path,
    start: f64,
    end: f64,
    plan: &DiscordPlan,
    mix: &[f64],
) -> Vec<String> {
    let maxrate = (plan.video_kbps as f64 * 1.4).round() as u32;
    let bufsize = plan.video_kbps * 2;
    let mut args = vec![
        "-ss".into(),
        fmt_sec(start),
        "-to".into(),
        fmt_sec(end),
        "-i".into(),
        input.to_string_lossy().into_owned(),
    ];
    let audio_graph = (plan.audio_kbps > 0).then(|| audio_mix_filter(mix)).flatten();
    if let Some(graph) = audio_graph {
        args.extend([
            "-filter_complex".into(),
            graph,
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "[aout]".into(),
        ]);
    } else {
        args.extend(["-map".into(), "0:v:0".into(), "-an".into()]);
    }
    args.extend([
        "-vf".into(),
        video_filter(plan),
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "medium".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-b:v".into(),
        format!("{}k", plan.video_kbps),
        "-maxrate".into(),
        format!("{maxrate}k"),
        "-bufsize".into(),
        format!("{bufsize}k"),
        "-pass".into(),
        "2".into(),
        "-passlogfile".into(),
        passlog.to_string_lossy().into_owned(),
    ]);
    if plan.audio_kbps > 0 && !mix.is_empty() {
        args.extend([
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            format!("{}k", plan.audio_kbps),
            "-ar".into(),
            "48000".into(),
            "-ac".into(),
            "2".into(),
        ]);
    }
    args.extend([
        "-movflags".into(),
        "+faststart".into(),
        "-progress".into(),
        "pipe:1".into(),
        "-nostats".into(),
        "-y".into(),
        output.to_string_lossy().into_owned(),
    ]);
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_command_builders() {
        let inp = Path::new("D:/Clips/Val.mkv");
        let out = Path::new("D:/Clips/Val_trim.mp4");
        let lossless = lossless_trim_args(inp, out, 2.5, 14.25);
        assert!(lossless.windows(2).any(|w| w == ["-ss", "2.500"]));
        assert!(lossless.windows(2).any(|w| w == ["-to", "14.250"]));
        assert!(lossless.windows(2).any(|w| w == ["-map", "0:v:0"]));
        assert!(lossless.windows(2).any(|w| w == ["-map", "0:a?"]));
        assert!(lossless.windows(2).any(|w| w == ["-c", "copy"]));
        assert!(lossless.windows(2).any(|w| w == ["-movflags", "+faststart"]));

        let mixed = audio_mix_trim_args(inp, out, 1.0, 10.0, &[1.0, 0.0, 1.5]);
        assert!(mixed.windows(2).any(|w| w == ["-c:v", "copy"]));
        assert!(mixed.windows(2).any(|w| w == ["-c:a", "aac"]));
        assert!(mixed.windows(2).any(|w| w == ["-b:a", "160k"]));
        assert!(mixed.windows(2).any(|w| w == ["-ar", "48000"]));
        let graph = mixed
            .iter()
            .find(|a| a.contains("amix=inputs=3"))
            .expect("3-track amix filter");
        assert!(graph.contains("[0:a:0]volume=1.000[a0]"));
        assert!(graph.contains("[0:a:1]volume=0.000[a1]"));
        assert!(graph.contains("[0:a:2]volume=1.500[a2]"));
        assert!(graph.contains("alimiter=latency=1[aout]"));
    }

    #[test]
    fn discord_bitrate_and_downscale_ladder() {
        // 10 MB cap (9.4 MiB budget): short 20s clip -> high bitrate, keep 1080p
        let p10_short = plan_discord(20.0, DiscordPreset::Cap10, true).unwrap();
        assert_eq!(p10_short.audio_kbps, 128);
        assert!(p10_short.video_kbps >= 2000);
        assert_eq!(p10_short.max_height, 1080);
        assert_eq!(p10_short.target_fps, None);
        assert!(p10_short.warning.is_none());

        // 10 MB cap, 45s clip -> ~1598 kbps -> 720p @ 30fps
        let p10_mid = plan_discord(45.0, DiscordPreset::Cap10, true).unwrap();
        assert!((1100..2000).contains(&p10_mid.video_kbps));
        assert_eq!(p10_mid.max_height, 720);
        assert_eq!(p10_mid.target_fps, Some(30));

        // 20 MB cap (19.0 MiB budget), 150s clip -> ~950 kbps -> 480p @ 30fps, 96k audio
        let p20_long = plan_discord(150.0, DiscordPreset::Cap20, true).unwrap();
        assert_eq!(p20_long.audio_kbps, 96);
        assert!((600..1100).contains(&p20_long.video_kbps));
        assert_eq!(p20_long.max_height, 480);
        assert_eq!(p20_long.target_fps, Some(30));

        // 50 MB cap (47.5 MiB budget), 650s clip -> < 600 kbps -> 360p @ 30fps + warning
        let p50_very_long = plan_discord(650.0, DiscordPreset::Cap50, true).unwrap();
        assert_eq!(p50_very_long.audio_kbps, 96);
        assert!(p50_very_long.video_kbps < 600);
        assert_eq!(p50_very_long.max_height, 360);
        assert_eq!(p50_very_long.target_fps, Some(30));
        assert!(p50_very_long.warning.is_some());

        // Impossibly long clip for 10 MB returns clear error
        assert!(plan_discord(3600.0, DiscordPreset::Cap10, true).is_err());
    }

    #[test]
    fn size_cap_validation_enforced() {
        assert!(validate_size_cap(9_850_000, DiscordPreset::Cap10).is_ok());
        assert!(validate_size_cap(10_000_000, DiscordPreset::Cap10).is_err());
        assert!(validate_size_cap(19_900_000, DiscordPreset::Cap20).is_ok());
        assert!(validate_size_cap(20_000_001, DiscordPreset::Cap20).is_err());
        assert!(validate_size_cap(49_900_000, DiscordPreset::Cap50).is_ok());
        assert!(validate_size_cap(50_000_000, DiscordPreset::Cap50).is_err());
        assert!(validate_size_cap(0, DiscordPreset::Cap20).is_err());
    }

    #[test]
    fn discord_pass_commands_contain_h264_faststart() {
        let plan = plan_discord(45.0, DiscordPreset::Cap10, true).unwrap();
        let p1 = discord_pass1_args(
            Path::new("D:/in.mp4"),
            Path::new("C:/temp/pass"),
            0.0,
            45.0,
            &plan,
        );
        let p2 = discord_pass2_args(
            Path::new("D:/in.mp4"),
            Path::new("D:/out.mp4"),
            Path::new("C:/temp/pass"),
            0.0,
            45.0,
            &plan,
            &[1.0, 0.5],
        );
        assert!(p1.windows(2).any(|w| w == ["-c:v", "libx264"]));
        assert!(p1.windows(2).any(|w| w == ["-pass", "1"]));
        assert!(p2.windows(2).any(|w| w == ["-pass", "2"]));
        assert!(p2.windows(2).any(|w| w == ["-pix_fmt", "yuv420p"]));
        assert!(p2.windows(2).any(|w| w == ["-movflags", "+faststart"]));
        assert!(p2.iter().any(|a| a.contains("amix=inputs=2")));
    }
}
