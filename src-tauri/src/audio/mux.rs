use super::{now, service::Lease};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    process::{Child, Command},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::Duration,
};
pub const TITLES: [&str; 3] = ["Game Audio", "Discord Chat", "Microphone"];
pub type StderrLog = Arc<Mutex<VecDeque<String>>>;
pub fn metadata(cmd: &mut Command) {
    for (i, title) in TITLES.iter().enumerate() {
        for key in ["title", "handler_name"] {
            cmd.arg(format!("-metadata:s:a:{i}"))
                .arg(format!("{key}={title}"));
        }
    }
}
pub fn outputs(cmd: &mut Command) {
    cmd.args([
        "-map",
        "[video]",
        "-map",
        "[game]",
        "-map",
        "[chat]",
        "-map",
        "[mic]",
        "-c:a",
        "aac",
        "-profile:a",
        "aac_low",
        "-ar:a",
        "48000",
        "-ac:a",
        "2",
        "-b:a",
        "160k",
    ]);
    metadata(cmd);
}
pub const SPLIT:&str="[0:a]asplit=3[x][y][z];[x]pan=stereo|c0=c0|c1=c1[game];[y]pan=stereo|c0=c2|c1=c3[chat];[z]pan=stereo|c0=c4|c1=c5[mic]";
pub fn feed(child: &mut Child) -> StderrLog {
    let mut pipe = child.stdin.take().unwrap();
    let log = child.stderr.take().unwrap();
    let tail: StderrLog = Arc::new(Mutex::new(VecDeque::with_capacity(16)));
    let tail_writer = tail.clone();
    let (tx, rx) = mpsc::channel();
    let bus = Lease::acquire();
    thread::spawn(move || {
        for line in BufReader::new(log).lines().map_while(Result::ok) {
            if line.contains("showinfo@epoch") && line.contains("pts_time:") {
                let _ = tx.send(now());
            }
            if !line.trim().is_empty() {
                if let Ok(mut q) = tail_writer.lock() {
                    if q.len() >= 12 {
                        q.pop_front();
                    }
                    q.push_back(line.clone());
                }
            }
            if line.contains("[error]") || line.contains("[panic]") {
                eprintln!("{line}")
            }
        }
    });
    thread::spawn(move || {
        // Prime the raw demuxer. The first video frame defines sample zero.
        const PRIME: usize = 4096;
        if pipe.write_all(&[0; PRIME * 12]).is_err() {
            return;
        }
        let Ok(epoch) = rx.recv_timeout(Duration::from_secs(5)) else {
            return;
        };
        let mut pts = epoch + PRIME as i64;
        // Feed exact 1024-sample stereo 48 kHz frames into AAC-LC 160k encoder.
        const FRAME: usize = 1024;
        loop {
            // Hold audio longer than the process poll to revoke pending mixed audio.
            let available = now() - pts - 16800;
            if available < FRAME as i64 {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            let frames = bus.0.frames(pts, FRAME);
            // Windows x64, interleaved signed little-endian PCM.
            let bytes =
                unsafe { std::slice::from_raw_parts(frames.as_ptr().cast::<u8>(), FRAME * 12) };
            if pipe.write_all(bytes).is_err() {
                break;
            }
            pts += FRAME as i64;
        }
    });
    tail
}
#[test]
fn tags() {
    let mut cmd = Command::new("ffmpeg");
    metadata(&mut cmd);
    let args: Vec<_> = cmd
        .get_args()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    for (i, name) in ["Game Audio", "Discord Chat", "Microphone"]
        .iter()
        .enumerate()
    {
        assert_eq!(args[i * 4], format!("-metadata:s:a:{i}"));
        assert_eq!(args[i * 4 + 1], format!("title={name}"));
        assert_eq!(args[i * 4 + 3], format!("handler_name={name}"))
    }
}
