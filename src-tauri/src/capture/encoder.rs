use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};
use windows::Win32::Graphics::Dxgi::*;

fn default_true() -> bool {
    true
}
#[derive(Clone, serde::Serialize, serde::Deserialize, Debug, PartialEq)]
pub struct Gpu {
    pub name: String,
    pub mib: usize,
    pub profile: String,
    pub index: usize,
    #[serde(default = "default_true")]
    pub hevc_supported: bool,
}
impl Default for Gpu {
    fn default() -> Self {
        Self {
            name: String::new(),
            mib: 0,
            profile: String::new(),
            index: 0,
            hevc_supported: true,
        }
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize, Debug, PartialEq)]
pub struct Output {
    pub adapter: u32,
    pub output: u32,
    pub handle: usize,
    pub device: String,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    pub gpu: Gpu,
}
fn gpu_name_supports_hevc(name: &str) -> bool {
    if name.contains("غير متوفرة") {
        return false;
    }
    let up = name.to_ascii_uppercase();
    // Maxwell GM107 (GTX 750/850M/950M/960M), GM204 (GTX 970/980/980 Ti), Kepler (GTX 6xx/7xx),
    // and GT 1030 / MX series lack hardware HEVC NVENC.
    for no_hevc in [
        "GTX 6", "GTX 7", "GTX 8", "GTX 970", "GTX 980", "GTX 950M", "GTX 960M", "GT 1030",
        "MX1", "MX2", "MX3", "MX4", "MX5",
    ] {
        if up.contains(no_hevc) {
            return false;
        }
    }
    true
}
pub fn probe_hevc_support(ff: &Path, g: &Gpu) -> bool {
    if !gpu_name_supports_hevc(&g.name) {
        return false;
    }
    command(ff)
        .args([
            "-f",
            "lavfi",
            "-i",
            "color=black:s=256x256:r=30",
            "-frames:v",
            "1",
            "-c:v",
            "hevc_nvenc",
            "-gpu",
            &g.index.to_string(),
            "-f",
            "null",
            "-",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
pub(crate) fn effective_codec<'a>(c: &'a Config, g: &Gpu) -> &'a str {
    if c.codec == "HEVC" && g.hevc_supported && gpu_name_supports_hevc(&g.name) {
        "HEVC"
    } else {
        "H.264"
    }
}
fn profile(name: &str, mib: usize) -> &'static str {
    if mib <= 3072 || name.contains("GTX 9") {
        return "Maxwell";
    }
    if mib >= 6144 && (name.contains("RTX") || name.contains("GTX 16") || name.contains("Quadro T"))
    {
        "Turing+"
    } else {
        "Fallback"
    }
}
fn enumerate() -> Vec<Output> {
    let mut out = vec![];
    let mut cards = vec![];
    let mut luids = vec![];
    unsafe {
        // Resolve DXGI only in the disposable probe. Static imports cause
        // unrelated desktop overlay tools to treat the tray as a 3D app.
        use windows::core::Interface;
        use windows_sys::Win32::System::LibraryLoader::*;
        let dxgi = LoadLibraryExW(
            windows_sys::w!("dxgi.dll"),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if dxgi.is_null() {
            return out;
        }
        let Some(proc) = GetProcAddress(dxgi, windows_sys::s!("CreateDXGIFactory1")) else {
            return out;
        };
        let create: unsafe extern "system" fn(
            *const windows::core::GUID,
            *mut *mut std::ffi::c_void,
        ) -> windows::core::HRESULT = std::mem::transmute(proc);
        let mut ptr = std::ptr::null_mut();
        if create(&IDXGIFactory1::IID, &mut ptr).is_err() || ptr.is_null() {
            return out;
        }
        let factory = IDXGIFactory1::from_raw(ptr);
        for adapter in 0.. {
            let Ok(a) = factory.EnumAdapters1(adapter) else {
                break;
            };
            let Ok(desc) = a.GetDesc1() else { continue };
            let mut gpu = Gpu::default();
            if desc.VendorId == 0x10de {
                let name = crate::monitors::wide(&desc.Description);
                let mib = desc.DedicatedVideoMemory >> 20;
                let hevc_supported = gpu_name_supports_hevc(&name);
                gpu = Gpu {
                    profile: profile(&name, mib).into(),
                    name,
                    mib,
                    index: cards.len(),
                    hevc_supported,
                };
                luids.push(
                    (desc.AdapterLuid.HighPart as u64) << 32 | desc.AdapterLuid.LowPart as u64,
                );
                cards.push(gpu.clone());
            }
            for output in 0.. {
                let Ok(o) = a.EnumOutputs(output) else { break };
                if let Ok(d) = o.GetDesc() {
                    if d.AttachedToDesktop.as_bool() {
                        let r = d.DesktopCoordinates;
                        out.push(Output {
                            adapter,
                            output,
                            handle: d.Monitor.0 as usize,
                            device: crate::monitors::wide(&d.DeviceName),
                            width: (r.right - r.left).max(0),
                            height: (r.bottom - r.top).max(0),
                            gpu: gpu.clone(),
                        });
                    }
                }
            }
        }
    }
    let ordinals = if cards.len() > 1 {
        cuda_ordinals().unwrap_or_default()
    } else {
        vec![]
    };
    for o in &mut out {
        if o.gpu.name.is_empty() {
            o.gpu = cards.first().cloned().unwrap_or_else(|| Gpu {
                name: "NVIDIA غير متوفرة".into(),
                profile: "Fallback".into(),
                hevc_supported: false,
                ..Default::default()
            })
        }
        if let Some(luid) = luids.get(o.gpu.index) {
            if let Some(index) = ordinals.iter().position(|l| l == luid) {
                o.gpu.index = index;
            }
        }
    }
    out
}
// DXGI drivers can keep allocations until process exit. Query them in a
// short-lived copy of VRM, leaving the tray process free of driver state.
pub fn probe() {
    let _ = serde_json::to_writer(io::stdout(), &enumerate());
}
pub fn outputs() -> Vec<Output> {
    if cfg!(test) {
        return enumerate();
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            Command::new(exe)
                .creation_flags(0x08000000)
                .arg("--probe-displays")
                .output()
                .ok()
        })
        .and_then(|output| serde_json::from_slice(&output.stdout).ok())
        .unwrap_or_default()
}
// With two NVIDIA adapters the CUDA ordinal can differ from DXGI order.
fn cuda_ordinals() -> Option<Vec<u64>> {
    use windows_sys::Win32::System::LibraryLoader::*;
    unsafe {
        let dll = LoadLibraryExW(
            windows_sys::w!("nvcuda.dll"),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if dll.is_null() {
            return None;
        }
        // CUDA Driver API functions have the system calling convention on Windows.
        let init: unsafe extern "system" fn(u32) -> i32 =
            std::mem::transmute(GetProcAddress(dll, windows_sys::s!("cuInit"))?);
        let count: unsafe extern "system" fn(*mut i32) -> i32 =
            std::mem::transmute(GetProcAddress(dll, windows_sys::s!("cuDeviceGetCount"))?);
        let get: unsafe extern "system" fn(*mut i32, i32) -> i32 =
            std::mem::transmute(GetProcAddress(dll, windows_sys::s!("cuDeviceGet"))?);
        let luid: unsafe extern "system" fn(*mut u8, *mut u32, i32) -> i32 =
            std::mem::transmute(GetProcAddress(dll, windows_sys::s!("cuDeviceGetLuid"))?);
        let mut n = 0;
        if init(0) != 0 || count(&mut n) != 0 {
            return None;
        }
        (0..n)
            .map(|i| {
                let (mut dev, mut bytes, mut mask) = (0, [0u8; 8], 0);
                if get(&mut dev, i) != 0 || luid(bytes.as_mut_ptr(), &mut mask, dev) != 0 {
                    return None;
                }
                Some(u64::from_le_bytes(bytes))
            })
            .collect()
    }
}
pub fn guard(source: &str) -> io::Result<()> {
    let s = source.to_ascii_lowercase();
    if s.contains("game_capture")
        || s.contains("graphics-hook")
        || s.contains("win-capture.dll")
        || !matches!(s.as_str(), "ddagrab" | "gfxcapture")
    {
        return Err(io::Error::other("blocked capture source"));
    }
    Ok(())
}
pub fn runtime(dir: &Path) -> io::Result<PathBuf> {
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name().to_string_lossy().to_lowercase();
        if name.ends_with(".dll") || name.contains("game_capture") {
            guard(&name)?
        }
    }
    let path = dir.join("ffmpeg.exe");
    let mut h = Sha256::new();
    io::copy(&mut fs::File::open(&path)?, &mut h)?;
    if format!("{:X}", h.finalize())
        != "1A65D5B0B10D8D9A81D2824A3538046A40ED3607C906B335A166ADD87613F705"
    {
        return Err(io::Error::other("unexpected FFmpeg build"));
    }
    Ok(path)
}
pub fn command(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    cmd.creation_flags(0x08000000)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        .env_remove("FFREPORT")
        .stdin(Stdio::null());
    cmd
}
pub(super) fn options(c: &Config, g: &Gpu) -> Vec<String> {
    let low = g.profile != "Turing+";
    let i = match c.quality.as_str() {
        "Medium" => 0,
        "High" => 1,
        "Very High" => 2,
        "Ultra" => 3,
        _ => 1,
    };
    let chosen = effective_codec(c, g);
    let rate = if i == 3 {
        if chosen == "H.264" {
            60
        } else if low {
            48
        } else {
            42
        }
    } else if low {
        [15, 22, 30][i]
    } else {
        [13, 19, 26][i]
    };
    let codec = if chosen == "HEVC" {
        "hevc_nvenc"
    } else {
        "h264_nvenc"
    };
    let tune = if low {
        "-preset p4 -bf 0 -rc-lookahead 0 -multipass disabled -spatial-aq 0"
    } else {
        "-preset p4 -bf 2 -b_ref_mode middle -multipass disabled -spatial-aq 1"
    };
    format!(
        "-c:v {codec} -gpu {} -surfaces 32 -g {} -forced-idr 1 -rc vbr -cq {} -b:v 0 -maxrate {rate}M {tune}",
        g.index,
        c.fps * 2,
        [26, 23, 20, 17][i]
    )
    .split_whitespace()
    .map(String::from)
    .collect()
}
pub(crate) fn target_dimensions(res: &str) -> (i32, i32) {
    match res {
        "720p" => (1280, 720),
        "1440p" => (2560, 1440),
        _ => (1920, 1080),
    }
}
pub(crate) fn build_launch_args(c: &Config, o: &Output, wgc: bool) -> io::Result<Vec<String>> {
    let source_name = if wgc { "gfxcapture" } else { "ddagrab" };
    guard(source_name)?;
    let fps = c.fps;
    let input = if wgc {
        format!(
            "{source_name}=hmonitor={}:max_framerate={fps}:display_border=0",
            o.handle
        )
    } else {
        format!("{source_name}=output_idx={}:framerate={fps}:draw_mouse=1:dup_frames=1", o.output)
    };
    let (tw, th) = target_dimensions(&c.resolution);
    // Zero-copy GPU D3D11 -> NVENC whenever monitor resolution matches target (or unknown).
    let needs_scale = o.width > 0 && o.height > 0 && (o.width != tw || o.height != th);

    let mut args: Vec<String> = [
        "-init_hw_device",
        &format!("d3d11va=gpu:{}", o.adapter),
        "-filter_hw_device",
        "gpu",
        "-loglevel",
        "level+info",
        "-nostats",
        "-probesize",
        "32",
        "-analyzeduration",
        "1",
        "-thread_queue_size",
        "512",
        "-f",
        "s16le",
        "-ar",
        "48000",
        "-ac",
        "6",
        "-channel_layout",
        "5.1",
        "-i",
        "pipe:0",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    let video_filter = if !needs_scale {
        // 100% GPU Zero-Copy: ddagrab/gfxcapture D3D11 frames go straight to NVENC (no hwdownload).
        if wgc || o.adapter == 0 {
            args.extend([
                "-thread_queue_size".into(),
                "512".into(),
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                input,
            ]);
            "[1:v]split=2[video][stamp];[stamp]trim=end_frame=1,showinfo@epoch=checksum=0,nullsink"
                .to_owned()
        } else {
            format!(
                "{input},split=2[video][stamp];[stamp]trim=end_frame=1,showinfo@epoch=checksum=0,nullsink"
            )
        }
    } else {
        // Explicit downscale/upscale when monitor dimensions differ from requested output resolution.
        let src = if wgc || o.adapter == 0 {
            args.extend([
                "-thread_queue_size".into(),
                "512".into(),
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                format!("{input},hwdownload,format=bgra"),
            ]);
            "[1:v]".to_owned()
        } else {
            format!("{input},hwdownload,format=bgra,")
        };
        format!(
            "{src}split=2[v][stamp];[stamp]trim=end_frame=1,showinfo@epoch=checksum=0,nullsink;[v]scale={tw}:{th}:flags=fast_bilinear,format=nv12[video]"
        )
    };

    args.extend([
        "-filter_complex".into(),
        video_filter,
        "-filter_complex".into(),
        crate::audio::mux::SPLIT.into(),
        "-fps_mode".into(),
        "cfr".into(),
        "-r".into(),
        fps.to_string(),
        "-video_track_timescale".into(),
        (u32::from(fps) * 1000).to_string(),
    ]);
    args.extend(options(c, &o.gpu));
    if effective_codec(c, &o.gpu) == "HEVC" {
        args.extend(["-tag:v".into(), "hvc1".into()]);
    }
    Ok(args)
}
pub fn launch_logged(
    path: &Path,
    c: &Config,
    o: &Output,
    wgc: bool,
) -> io::Result<(Child, crate::audio::mux::StderrLog)> {
    use crate::audio::mux;
    let args = build_launch_args(c, o, wgc)?;
    let mut cmd = command(path);
    cmd.args(args);
    mux::outputs(&mut cmd);
    let mut child = cmd
        .args([
            "-movflags",
            "+frag_keyframe+delay_moov+default_base_moof",
            "-flush_packets",
            "1",
            "-f",
            "mp4",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let log = mux::feed(&mut child);
    Ok((child, log))
}
#[cfg(test)]
pub fn launch(path: &Path, c: &Config, o: &Output, wgc: bool) -> io::Result<Child> {
    launch_logged(path, c, o, wgc).map(|(c, _)| c)
}
// FFmpeg emits one moof/mdat pair per closed, fixed-length GOP.
pub fn fragments(
    mut input: impl Read,
    mut send: impl FnMut(Vec<u8>, Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    let (mut init, mut gop) = (vec![], vec![]);
    loop {
        let mut header = [0; 8];
        input.read_exact(&mut header)?;
        let n = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        if !(8..=64 * 1024 * 1024).contains(&n) {
            return Err(io::Error::other("invalid fragment"));
        }
        let kind = &header[4..];
        let buf = if matches!(kind, b"ftyp" | b"moov") {
            &mut init
        } else {
            &mut gop
        };
        buf.extend(header);
        let start = buf.len();
        buf.resize(start + n - 8, 0);
        input.read_exact(&mut buf[start..])?;
        if kind == b"mdat" {
            send(std::mem::take(&mut init), std::mem::take(&mut gop))?;
        }
    }
}
#[test]
fn safe_sources() {
    for s in [
        "game_capture",
        "GRAPHICS-HOOK64.DLL",
        "graphics-hook32.dll",
        "graphics-hook-new.dll",
        "win-capture.dll",
        "unknown",
    ] {
        assert!(guard(s).is_err())
    }
    assert!(guard("ddagrab").is_ok());
    assert!(guard("gfxcapture").is_ok())
}
#[test]
fn profiles() {
    for (name, mib, p, rate) in [
        ("RTX 2060 SUPER", 8192, "Turing+", "19M"),
        ("GTX 950", 2048, "Maxwell", "22M"),
        ("GTX 960", 2048, "Maxwell", "22M"),
    ] {
        assert_eq!(profile(name, mib), p);
        let args = options(
            &Config::default(),
            &Gpu {
                profile: p.into(),
                ..Default::default()
            },
        );
        assert!(args.contains(&rate.into()));
        assert!(args.contains(&"p4".into()))
    }
    // Verify Ultra tier (CQ 17, 42M HEVC Turing+ / 48M HEVC Maxwell / 60M H.264)
    let mut ultra = Config::default();
    ultra.quality = "Ultra".into();
    for (codec, profile_name, expected_rate) in [
        ("HEVC", "Turing+", "42M"),
        ("HEVC", "Maxwell", "48M"),
        ("H.264", "Turing+", "60M"),
        ("H.264", "Maxwell", "60M"),
    ] {
        ultra.codec = codec.into();
        let args = options(
            &ultra,
            &Gpu {
                name: if profile_name == "Maxwell" {
                    "GTX 960".into()
                } else {
                    "RTX 2060 SUPER".into()
                },
                profile: profile_name.into(),
                hevc_supported: true,
                ..Default::default()
            },
        );
        assert!(args.windows(2).any(|w| w == ["-cq", "17"]));
        assert!(args.windows(2).any(|w| w == ["-maxrate", expected_rate]));
    }
    // Older non-HEVC Maxwell (GTX 970/980/750 Ti) or probed-false GPU safely falls back to H.264
    let hevc_cfg = Config::default(); // codec = "HEVC"
    for name in [
        "NVIDIA GeForce GTX 970",
        "NVIDIA GeForce GTX 980 Ti",
        "NVIDIA GeForce GTX 750 Ti",
    ] {
        let g = Gpu {
            name: name.into(),
            mib: 4096,
            profile: "Maxwell".into(),
            index: 0,
            hevc_supported: true,
        };
        assert_eq!(effective_codec(&hevc_cfg, &g), "H.264");
        let args = options(&hevc_cfg, &g);
        assert!(args.windows(2).any(|w| w == ["-c:v", "h264_nvenc"]));
    }
    let probed_false = Gpu {
        name: "NVIDIA GeForce GTX 960".into(),
        mib: 2048,
        profile: "Maxwell".into(),
        index: 0,
        hevc_supported: false,
    };
    assert_eq!(effective_codec(&hevc_cfg, &probed_false), "H.264");
}
#[test]
fn zero_copy_cfr_60fps_ddagrab_args() {
    let out = Output {
        adapter: 0,
        output: 0,
        handle: 1,
        device: "\\\\.\\DISPLAY1".into(),
        width: 1920,
        height: 1080,
        gpu: Gpu {
            name: "RTX 2060 SUPER".into(),
            mib: 8192,
            profile: "Turing+".into(),
            index: 0,
            hevc_supported: true,
        },
    };
    for codec in ["HEVC", "H.264"] {
        let mut c = Config::default();
        c.codec = codec.into();
        c.fps = 60;
        c.resolution = "1080p".into();
        let args = build_launch_args(&c, &out, false).unwrap();
        let joined = args.join(" ");
        assert!(joined.contains("ddagrab=output_idx=0:framerate=60:draw_mouse=1:dup_frames=1"));
        assert!(!joined.contains("hwdownload"), "native 1080p must be GPU zero-copy: {joined}");
        assert!(!args.windows(2).any(|w| w == ["-threads", "1"]));
        assert!(args.windows(2).filter(|w| w == &["-thread_queue_size", "512"]).count() == 2);
        assert!(args.windows(2).any(|w| w == ["-fps_mode", "cfr"]));
        assert!(args.windows(2).any(|w| w == ["-r", "60"]));
        assert!(args.windows(2).any(|w| w == ["-video_track_timescale", "60000"]));
        assert!(args.windows(2).any(|w| w == ["-surfaces", "32"]));
        assert!(args.windows(2).any(|w| w == ["-multipass", "disabled"]));
    }
}
