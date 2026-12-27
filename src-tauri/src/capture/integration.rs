use super::*;
use std::{fs, path::Path, process::Stdio};
#[test]
#[ignore = "requires NVIDIA hardware and pinned FFmpeg"]
fn remux() {
    let ff = encoder::runtime(Path::new("runtime")).unwrap();
    let dir = std::env::temp_dir().join(format!("vrm-test-{}", std::process::id()));
    let mut c = Config {
        storage_folder: dir.to_string_lossy().into(),
        fps: 30,
        ..Default::default()
    };
    for (codec, profile) in [("HEVC", "Turing+"), ("H.264", "Maxwell")] {
        c.codec = codec.into();
        let mut cmd = encoder::command(&ff);
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=sin(440*t)|sin(440*t)|sin(880*t)|sin(880*t)|sin(1200*t)|sin(1200*t):s=48000",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30",
            "-filter_complex",
            &format!("[1:v]format=nv12[video];{}", crate::audio::mux::SPLIT),
            "-t",
            "34",
            "-pix_fmt",
            "nv12",
        ])
        .args(encoder::options(
            &c,
            &encoder::Gpu {
                profile: profile.into(),
                ..Default::default()
            },
        ));
        crate::audio::mux::outputs(&mut cmd);
        let mut child = cmd
            .args([
                "-movflags",
                "+frag_keyframe+delay_moov+default_base_moof",
                "-f",
                "mp4",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ram = ring::Ring::new(&c);
        ram.max = 11;
        let mut disk = ram.clone();
        disk.dir = Some(dir.clone());
        let _ = encoder::fragments(child.stdout.take().unwrap(), |i, g| {
            ram.push(i.clone(), g.clone())?;
            disk.push(i, g)
        });
        assert!(child.wait().unwrap().success());
        for (name, r) in [("ram", ram), ("disk", disk)] {
            c.container = if codec == "HEVC" { "MP4" } else { "MKV" }.into();
            let file = r.save(&ff, &c, &format!("{name}-{codec}")).unwrap();
            let result = encoder::command(&ff)
                .arg("-i")
                .arg(&file)
                .args(["-progress", "pipe:1", "-f", "null", "-"])
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&result.stdout);
            println!("{name} {codec}: {log}");
            assert!(
                result.status.success() && result.stderr.is_empty(),
                "{file:?} {}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(log.contains("frame=660"));
            let meta = encoder::command(&ff)
                .arg("-loglevel")
                .arg("info")
                .arg("-i")
                .arg(&file)
                .args(["-map", "0:a", "-t", "0.1", "-f", "null", "-"])
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&meta.stderr);
            assert_eq!(
                text.lines()
                    .filter(|l| l.contains("Audio: aac (LC)") && l.contains("48000 Hz, stereo"))
                    .count(),
                3,
                "{text}"
            );
            for tag in crate::audio::mux::TITLES {
                assert!(text.contains(tag), "{text}")
            }
            fs::remove_file(file).unwrap()
        }
    }
    fs::remove_dir_all(dir).unwrap()
}

#[test]
#[ignore = "requires active Windows desktop and NVIDIA GPU"]
fn live_sources() {
    let ff = encoder::runtime(Path::new("runtime")).unwrap();
    let o = encoder::outputs().remove(0);
    println!("{o:?}");
    for wgc in [false, true] {
        let mut child = encoder::launch(&ff, &Config::default(), &o, wgc).unwrap();
        let input = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = encoder::fragments(input, |i, g| {
                let _ = tx.send((i.len(), g.len()));
                Err(std::io::Error::other("done"))
            });
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(12));
        let _ = child.kill();
        let _ = child.wait();
        println!("wgc {wgc}: {result:?}");
        let (i, g) = result.unwrap();
        assert!(i > 0 && g > 0)
    }
}

#[test]
#[ignore = "requires active Windows desktop, NVIDIA GPU, and audio endpoints"]
fn live_60fps_capture_and_mic_check() {
    let ff = encoder::runtime(Path::new("runtime")).unwrap();
    let probe = Path::new("runtime/ffprobe.exe");
    let o = encoder::outputs().remove(0);
    let dir = std::env::temp_dir().join(format!("vrm-60fps-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let c = Config {
        storage_folder: dir.to_string_lossy().into(),
        preset: Some(1),
        resolution: "1080p".into(),
        fps: 60,
        quality: "High".into(),
        codec: "HEVC".into(),
        container: "MP4".into(),
        mic_gain: 120,
        mic_muted: false,
        ..Default::default()
    };
    let mut child = encoder::launch(&ff, &c, &o, false).unwrap();
    let pid = child.id();
    let stdout = std::io::BufReader::with_capacity(256 * 1024, child.stdout.take().unwrap());
    let mut ring = ring::Ring::new(&c);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut count = 0usize;
        let _ = encoder::fragments(stdout, |i, g| {
            let _ = tx.send((i, g));
            count += 1;
            if count >= 8 {
                Err(std::io::Error::other("collected 16s"))
            } else {
                Ok(())
            }
        });
    });
    // Collect 8 two-second GOPs (~16 seconds / ~960 frames) and measure ffmpeg stats mid-run.
    let mut gops = 0;
    let mut stats = String::new();
    while let Ok((i, g)) = rx.recv_timeout(std::time::Duration::from_secs(12)) {
        ring.push(i, g).unwrap();
        gops += 1;
        if gops == 4 {
            if let Ok(out) = std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-Command",
                    &format!(
                        "$p=Get-Process -Id {pid}; \"CPU=$($p.CPU)s WS=$([math]::Round($p.WorkingSet64/1MB,1))MB Priv=$([math]::Round($p.PrivateMemorySize64/1MB,1))MB\""
                    ),
                ])
                .output()
            {
                stats = String::from_utf8_lossy(&out.stdout).trim().to_string();
            }
        }
        if gops >= 8 {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(gops >= 8, "only collected {gops} GOPs");
    println!("FFMPEG_LIVE_STATS: {stats}");

    let file = ring.save(&ff, &c, "Smoke60").unwrap();
    let info = std::process::Command::new(probe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=index,codec_type,codec_name,width,height,avg_frame_rate,r_frame_rate,sample_rate,channels:stream_tags=title,handler_name",
            "-of",
            "compact=p=0",
        ])
        .arg(&file)
        .output()
        .unwrap();
    let info_text = String::from_utf8_lossy(&info.stdout);
    println!("STREAMS:\n{info_text}");
    assert!(info_text.contains("60/1"), "expected 60/1 fps: {info_text}");

    let frames_out = std::process::Command::new(probe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "frame=pts_time,pkt_dts_time,duration_time,pict_type",
            "-of",
            "csv=p=0",
        ])
        .arg(&file)
        .output()
        .unwrap();
    let pts: Vec<f64> = String::from_utf8_lossy(&frames_out.stdout)
        .lines()
        .filter_map(|l| l.split(',').next()?.trim().parse::<f64>().ok())
        .collect();
    let mut non_mono = 0usize;
    let mut min_d = f64::INFINITY;
    let mut max_d = 0.0f64;
    let mut sum_d = 0.0f64;
    for w in pts.windows(2) {
        if w[1] <= w[0] {
            non_mono += 1;
        }
        let d = (w[1] - w[0]) * 1000.0;
        min_d = min_d.min(d);
        max_d = max_d.max(d);
        sum_d += d;
    }
    let avg_d = sum_d / (pts.len().saturating_sub(1).max(1) as f64);
    println!(
        "FRAME_PTS_CHECK: frames={} nonMono={} minMs={:.3} avgMs={:.3} maxMs={:.3}",
        pts.len(),
        non_mono,
        min_d,
        avg_d,
        max_d
    );
    assert!(pts.len() >= 900, "expected >=900 frames, got {}", pts.len());
    assert_eq!(non_mono, 0, "found non-monotonic PTS jumps");
    assert!(max_d <= 35.0, "inter-frame gap exceeded 35 ms: {max_d}");
    assert!((avg_d - 16.667).abs() < 0.2, "avg delta {avg_d}");

    // Decode Track 3 (Microphone) to raw f32 and verify zero NaN/Inf/hard-clipping
    let pcm_out = encoder::command(&ff)
        .arg("-i")
        .arg(&file)
        .args(["-map", "0:a:2", "-f", "f32le", "pipe:1"])
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    assert!(pcm_out.status.success());
    let mut bad = 0usize;
    let mut clipped = 0usize;
    let mut peak = 0.0f32;
    for chunk in pcm_out.stdout.chunks_exact(4) {
        let v = f32::from_le_bytes(chunk.try_into().unwrap());
        if !v.is_finite() {
            bad += 1;
        } else {
            let av = v.abs();
            peak = peak.max(av);
            if av >= 0.995 {
                clipped += 1;
            }
        }
    }
    println!(
        "MIC_TRACK3: samples={} badNaN={} clipped={} peak={:.4}",
        pcm_out.stdout.len() / 4,
        bad,
        clipped,
        peak
    );
    assert_eq!(bad, 0);
    assert_eq!(clipped, 0);
    fs::remove_dir_all(dir).unwrap();
}
