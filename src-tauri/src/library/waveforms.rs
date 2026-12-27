use crate::capture::encoder;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
};
use tauri::{AppHandle, Manager, State};

const DEFAULT_BUCKETS: usize = 400;

/// Compute `buckets` perceptual peak bars (0..=255) per track from interleaved s16le PCM.
pub fn bucket_interleaved_peaks(pcm_bytes: &[u8], tracks: usize, buckets: usize) -> Vec<Vec<u8>> {
    if tracks == 0 || buckets == 0 {
        return Vec::new();
    }
    let frame_bytes = tracks * 2;
    let total_frames = pcm_bytes.len() / frame_bytes;
    let mut out = vec![vec![0u8; buckets]; tracks];
    if total_frames == 0 {
        return out;
    }

    for b in 0..buckets {
        let start = (b * total_frames) / buckets;
        let end = (((b + 1) * total_frames) / buckets).max(start + 1).min(total_frames);
        let mut peaks = vec![0u16; tracks];
        for frame in start..end {
            let base = frame * frame_bytes;
            for t in 0..tracks {
                let off = base + t * 2;
                let s = i16::from_le_bytes([pcm_bytes[off], pcm_bytes[off + 1]]).unsigned_abs();
                if s > peaks[t] {
                    peaks[t] = s;
                }
            }
        }
        for t in 0..tracks {
            let norm = f32::from(peaks[t]) / 32768.0;
            // Perceptual curve keeps silence at 0 while making quiet speech clearly visible.
            let val = if norm <= 0.0005 {
                0
            } else {
                (norm.powf(0.62) * 255.0).round().clamp(1.0, 255.0) as u8
            };
            out[t][b] = val;
        }
    }
    out
}

fn cache_key(path: &Path, modified_ms: i64, size_bytes: u64, tracks: usize) -> String {
    format!(
        "{:x}.json",
        Sha256::digest(format!(
            "{}\0{}\0{}\0{}\0v1",
            path.to_string_lossy(),
            modified_ms,
            size_bytes,
            tracks
        ))
    )
}

fn cache_read(cache_file: &Path, expected_tracks: usize) -> Option<Vec<Vec<u8>>> {
    let bytes = fs::read(cache_file).ok()?;
    let data: Vec<Vec<u8>> = serde_json::from_slice(&bytes).ok()?;
    (data.len() == expected_tracks).then_some(data)
}

fn cache_write(cache_file: &Path, data: &[Vec<u8>]) {
    if let Some(parent) = cache_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = cache_file.with_extension("tmp");
    if let Ok(json) = serde_json::to_vec(data) {
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, cache_file);
        } else {
            let _ = fs::remove_file(&tmp);
        }
    }
}

fn extract_merged(ff: &Path, input: &Path, tracks: usize) -> Option<Vec<Vec<u8>>> {
    let mut filter = String::new();
    let mut pads = String::new();
    for i in 0..tracks {
        filter.push_str(&format!(
            "[0:a:{i}]aformat=channel_layouts=mono,aresample=2000[a{i}];"
        ));
        pads.push_str(&format!("[a{i}]"));
    }
    let graph = if tracks == 1 {
        "[0:a:0]aformat=channel_layouts=mono,aresample=2000[out]".to_string()
    } else {
        format!("{filter}{pads}amerge=inputs={tracks}[out]")
    };
    let out = encoder::command(ff)
        .args(["-protocol_whitelist", "file", "-vn", "-threads", "2", "-i"])
        .arg(input)
        .args([
            "-filter_complex",
            &graph,
            "-map",
            "[out]",
            "-ac",
            &tracks.to_string(),
            "-ar",
            "2000",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    Some(bucket_interleaved_peaks(&out.stdout, tracks, DEFAULT_BUCKETS))
}

fn extract_single_track(ff: &Path, input: &Path, track_idx: usize) -> Vec<u8> {
    let out = encoder::command(ff)
        .args(["-protocol_whitelist", "file", "-vn", "-threads", "1", "-i"])
        .arg(input)
        .args([
            "-map",
            &format!("0:a:{track_idx}"),
            "-ac",
            "1",
            "-ar",
            "2000",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() && !o.stdout.is_empty() => bucket_interleaved_peaks(&o.stdout, 1, DEFAULT_BUCKETS)
            .into_iter()
            .next()
            .unwrap_or_else(|| vec![0; DEFAULT_BUCKETS]),
        _ => vec![0; DEFAULT_BUCKETS],
    }
}

pub fn load_or_extract(
    ff: &Path,
    cache_dir: &Path,
    input: &Path,
    tracks: usize,
) -> Result<Vec<Vec<u8>>, String> {
    let tracks = tracks.min(3);
    if tracks == 0 {
        return Ok(Vec::new());
    }
    let meta = fs::metadata(input).map_err(|e| e.to_string())?;
    let mtime = super::media::stamp(meta.modified());
    let cache_file = cache_dir.join(cache_key(input, mtime, meta.len(), tracks));
    if let Some(cached) = cache_read(&cache_file, tracks) {
        return Ok(cached);
    }
    let peaks = extract_merged(ff, input, tracks).unwrap_or_else(|| {
        (0..tracks)
            .map(|i| extract_single_track(ff, input, i))
            .collect()
    });
    cache_write(&cache_file, &peaks);
    Ok(peaks)
}

#[tauri::command]
pub async fn clip_waveforms(
    app: AppHandle,
    library: State<'_, super::Library>,
    id: i64,
) -> Result<Vec<Vec<u8>>, String> {
    let (file, track_count) = library.clip(id)?;
    let tracks = track_count.min(3);
    if tracks == 0 {
        return Ok(Vec::new());
    }
    let cache_dir: PathBuf = app
        .path()
        .local_data_dir()
        .map_err(|e| e.to_string())?
        .join("VRM")
        .join("waveforms");
    let ff = app
        .path()
        .resource_dir()
        .map_err(|e| e.to_string())?
        .join("runtime")
        .join("ffmpeg.exe");
    tauri::async_runtime::spawn_blocking(move || load_or_extract(&ff, &cache_dir, &file, tracks))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waveform_peak_bucketing_and_cache_roundtrip() {
        // 3 interleaved tracks, 1200 frames:
        // Track 0: full-scale 16000 in first half, silent in second half
        // Track 1: silent everywhere
        // Track 2: 24000 in second half only
        let frames = 1200;
        let mut pcm = Vec::with_capacity(frames * 6);
        for i in 0..frames {
            let t0: i16 = if i < 600 { 16000 } else { 0 };
            let t1: i16 = 0;
            let t2: i16 = if i >= 600 { -24000 } else { 0 };
            pcm.extend_from_slice(&t0.to_le_bytes());
            pcm.extend_from_slice(&t1.to_le_bytes());
            pcm.extend_from_slice(&t2.to_le_bytes());
        }
        let peaks = bucket_interleaved_peaks(&pcm, 3, 20);
        assert_eq!(peaks.len(), 3);
        assert_eq!(peaks[0].len(), 20);
        // Track 0 active in buckets 0..10, silent in 10..20
        assert!(peaks[0][..10].iter().all(|&v| v > 120));
        assert!(peaks[0][10..].iter().all(|&v| v == 0));
        // Track 1 silent throughout
        assert!(peaks[1].iter().all(|&v| v == 0));
        // Track 2 silent in 0..10, loud in 10..20
        assert!(peaks[2][..10].iter().all(|&v| v == 0));
        assert!(peaks[2][10..].iter().all(|&v| v > 180));

        // Cache write + read roundtrip
        let dir = std::env::temp_dir().join(format!("vrm-wf-{}", std::process::id()));
        let file = dir.join("sample.json");
        cache_write(&file, &peaks);
        assert_eq!(cache_read(&file, 3).unwrap(), peaks);
        assert!(cache_read(&file, 2).is_none());
        let _ = fs::remove_dir_all(dir);
    }
}
