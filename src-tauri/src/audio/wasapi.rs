use super::convert::{AudioConverter, SampleFormat, WaveInfo, TARGET_RATE};
use std::{
    collections::HashMap,
    mem::{size_of, ManuallyDrop},
    sync::mpsc::{self, Sender},
    time::Duration,
};
use windows::{
    core::*,
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::{CloseHandle, E_FAIL, HANDLE, PROPERTYKEY},
        Media::Audio::*,
        System::{
            Com::{StructuredStorage::*, *},
            Diagnostics::ToolHelp::*,
            Threading::{CreateEventW, WaitForSingleObject},
            Variant::VT_BLOB,
        },
    },
};

pub struct Apartment;
impl Apartment {
    pub fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}
unsafe fn take(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0.cast()));
    s
}
#[derive(serde::Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub mic: bool,
}
pub fn devices() -> Result<Vec<Device>> {
    unsafe {
        let _com = Apartment::new()?;
        let e = enumerator()?;
        let mut out = vec![];
        for flow in [eRender, eCapture] {
            let all = e.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
            for n in 0..all.GetCount()? {
                let Ok(d) = all.Item(n) else { continue };
                let Ok(raw) = d.GetId() else { continue };
                let id = take(raw);
                let name = (|| -> Result<String> {
                    let value = d
                        .OpenPropertyStore(STGM_READ)?
                        .GetValue(&PKEY_Device_FriendlyName)?;
                    let text = PropVariantToStringAlloc(&value);
                    Ok(take(text?))
                })()
                .unwrap_or_else(|_| id.clone());
                out.push(Device {
                    id,
                    name,
                    mic: flow == eCapture,
                })
            }
        }
        Ok(out)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscordDiscovery {
    pub pid: Option<u32>,
    pub multiple: bool,
    pub session_matched: bool,
    pub running: bool,
}

fn ancestor_root(pid: u32, rows: &[(u32, u32, String)]) -> u32 {
    let Some((_, mut parent, name)) = rows.iter().find(|r| r.0 == pid) else {
        return pid;
    };
    let mut root = pid;
    for _ in 0..rows.len() {
        let Some(row) = rows.iter().find(|r| r.0 == parent && r.2 == *name) else {
            break;
        };
        root = parent;
        parent = row.1;
    }
    root
}

fn roots(rows: &[(u32, u32, String)]) -> Vec<u32> {
    let mut ids = vec![];
    for (pid, _, _) in rows {
        let root = ancestor_root(*pid, rows);
        if !ids.contains(&root) {
            ids.push(root)
        }
    }
    ids.sort_unstable();
    ids
}

/// Resolve the exact Discord PID to target for process loopback isolation.
/// Priority:
/// 1. Active audio session PID from `IAudioSessionManager2` belonging to Discord
///    (resolves Electron's `audio.mojom.AudioService` utility subprocess even when
///    `Update.exe` exited or stray helper roots exist).
/// 2. Inactive audio session PID belonging to Discord.
/// 3. Unique live Discord root process tree from `CreateToolhelp32Snapshot`.
pub fn select_discord_target(
    rows: &[(u32, u32, String)],
    sessions: &[(u32, bool)],
) -> DiscordDiscovery {
    if rows.is_empty() {
        return DiscordDiscovery::default();
    }
    let discord_pids: HashMap<u32, &str> = rows.iter().map(|(p, _, n)| (*p, n.as_str())).collect();

    // Collect Discord audio session PIDs, active first.
    let mut active_trees = Vec::new();
    let mut inactive_trees = Vec::new();
    for &(spid, active) in sessions {
        if discord_pids.contains_key(&spid) {
            let target = ancestor_root(spid, rows);
            let bucket = if active {
                &mut active_trees
            } else {
                &mut inactive_trees
            };
            if !bucket.contains(&target) {
                bucket.push(target);
            }
        }
    }

    if !active_trees.is_empty() {
        return if active_trees.len() == 1 {
            DiscordDiscovery {
                pid: Some(active_trees[0]),
                multiple: false,
                session_matched: true,
                running: true,
            }
        } else {
            DiscordDiscovery {
                pid: None,
                multiple: true,
                session_matched: true,
                running: true,
            }
        };
    }

    if !inactive_trees.is_empty() {
        return if inactive_trees.len() == 1 {
            DiscordDiscovery {
                pid: Some(inactive_trees[0]),
                multiple: false,
                session_matched: true,
                running: true,
            }
        } else {
            DiscordDiscovery {
                pid: None,
                multiple: true,
                session_matched: true,
                running: true,
            }
        };
    }

    let all_roots = roots(rows);
    if all_roots.len() == 1 {
        return DiscordDiscovery {
            pid: Some(all_roots[0]),
            multiple: false,
            session_matched: false,
            running: true,
        };
    }

    // If multiple roots exist with no audio session yet, check if strictly one root
    // owns child processes (the real Electron main tree vs an orphaned helper).
    let with_children: Vec<u32> = all_roots
        .iter()
        .copied()
        .filter(|&r| rows.iter().any(|(pid, _, _)| *pid != r && ancestor_root(*pid, rows) == r))
        .collect();
    if with_children.len() == 1 {
        return DiscordDiscovery {
            pid: Some(with_children[0]),
            multiple: false,
            session_matched: false,
            running: true,
        };
    }

    DiscordDiscovery {
        pid: None,
        multiple: all_roots.len() > 1,
        session_matched: false,
        running: true,
    }
}

unsafe fn collect_sessions_on_device(dev: &IMMDevice, out: &mut Vec<(u32, bool)>) {
    let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
        return;
    };
    let Ok(en) = mgr.GetSessionEnumerator() else {
        return;
    };
    let Ok(count) = en.GetCount() else {
        return;
    };
    for i in 0..count {
        let Ok(ctrl) = en.GetSession(i) else { continue };
        let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
            continue;
        };
        let Ok(pid) = ctrl2.GetProcessId() else {
            continue;
        };
        if pid == 0 {
            continue;
        }
        let active = ctrl.GetState().is_ok_and(|s| s == AudioSessionStateActive);
        if let Some(existing) = out.iter_mut().find(|(p, _)| *p == pid) {
            existing.1 |= active;
        } else {
            out.push((pid, active));
        }
    }
}

unsafe fn render_audio_sessions(e: &IMMDeviceEnumerator, preferred_key: &str) -> Vec<(u32, bool)> {
    let mut out = Vec::new();
    // 1. Scan the user's selected playback device first.
    let preferred = match preferred_key {
        "default" => e.GetDefaultAudioEndpoint(eRender, eMultimedia).ok(),
        "communications" => e.GetDefaultAudioEndpoint(eRender, eCommunications).ok(),
        "off" | "" => None,
        id => e.GetDevice(&HSTRING::from(id)).ok(),
    };
    if let Some(dev) = preferred {
        collect_sessions_on_device(&dev, &mut out);
    }
    // 2. Also scan all active render endpoints (covers headsets with Chat channel, VoiceMeeter, Sonar, etc.).
    if let Ok(all) = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
        if let Ok(n) = all.GetCount() {
            for i in 0..n {
                if let Ok(dev) = all.Item(i) {
                    collect_sessions_on_device(&dev, &mut out);
                }
            }
        }
    }
    out
}

pub fn discord(e: &IMMDeviceEnumerator, preferred_render: &str) -> Result<DiscordDiscovery> {
    unsafe {
        let h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut row = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as _,
            ..Default::default()
        };
        let mut rows = vec![];
        let mut result = Process32FirstW(h, &mut row);
        while result.is_ok() {
            let name = crate::monitors::wide(&row.szExeFile).to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "discord.exe" | "discordptb.exe" | "discordcanary.exe"
            ) {
                rows.push((row.th32ProcessID, row.th32ParentProcessID, name))
            }
            result = Process32NextW(h, &mut row);
        }
        let _ = CloseHandle(h);
        if let Err(err) = result {
            if err.code() != windows::Win32::Foundation::ERROR_NO_MORE_FILES.to_hresult() {
                return Err(err);
            }
        }
        if rows.is_empty() {
            return Ok(DiscordDiscovery::default());
        }
        let sessions = render_audio_sessions(e, preferred_render);
        Ok(select_discord_target(&rows, &sessions))
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Complete(Sender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Complete_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}
unsafe fn process(pid: u32, include: bool) -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: if include {
                    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                } else {
                    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                },
            },
        },
    };
    // VT_BLOB borrows the activation structure. It is not a COM allocation.
    let pv = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as _,
                        pBlobData: std::ptr::addr_of_mut!(params).cast(),
                    },
                },
                ..Default::default()
            }),
        },
    });
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Complete(tx).into();
    let op = ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some(&*pv),
        &handler,
    )?;
    rx.recv_timeout(Duration::from_secs(2))
        .map_err(|_| Error::from(E_FAIL))?;
    let mut hr = E_FAIL;
    let mut value = None;
    op.GetActivateResult(&mut hr, &mut value)?;
    hr.ok()?;
    value.ok_or_else(|| Error::from(E_FAIL))?.cast()
}

pub enum Change {
    Default(bool, bool),
    Device(String),
}
#[implement(IMMNotificationClient)]
struct Notify(Sender<Change>);
impl Notify_Impl {
    fn changed(&self, p: &PCWSTR) -> Result<()> {
        let _ = self
            .0
            .send(Change::Device(unsafe { p.to_string() }.unwrap_or_default()));
        Ok(())
    }
}
impl IMMNotificationClient_Impl for Notify_Impl {
    fn OnDeviceAdded(&self, p: &PCWSTR) -> Result<()> {
        self.changed(p)
    }
    fn OnDeviceRemoved(&self, p: &PCWSTR) -> Result<()> {
        self.changed(p)
    }
    fn OnDeviceStateChanged(&self, p: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        self.changed(p)
    }
    fn OnDefaultDeviceChanged(&self, f: EDataFlow, r: ERole, _: &PCWSTR) -> Result<()> {
        if r == eMultimedia || r == eCommunications {
            let _ = self
                .0
                .send(Change::Default(f == eCapture, r == eCommunications));
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, p: &PCWSTR, k: &PROPERTYKEY) -> Result<()> {
        if *k == PKEY_AudioEngine_DeviceFormat {
            self.changed(p)?
        }
        Ok(())
    }
}
pub struct Watch(IMMDeviceEnumerator, IMMNotificationClient);
impl Watch {
    pub fn new(e: &IMMDeviceEnumerator, tx: Sender<Change>) -> Result<Self> {
        let cb: IMMNotificationClient = Notify(tx).into();
        unsafe { e.RegisterEndpointNotificationCallback(&cb)? };
        Ok(Self(e.clone(), cb))
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.UnregisterEndpointNotificationCallback(&self.1);
        }
    }
}
#[derive(Clone, PartialEq, Default, Debug)]
pub enum Route {
    #[default]
    Silent,
    Tree(u32, bool),
    Endpoint(String, bool),
}
pub struct Stream {
    client: IAudioClient,
    reader: IAudioCaptureClient,
    converter: AudioConverter,
    event: Option<HANDLE>,
    pub id: String,
}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            if let Some(h) = self.event.take() {
                let _ = CloseHandle(h);
            }
        }
    }
}
impl Stream {
    pub fn wait_event(&self, timeout_ms: u32) -> bool {
        if let Some(h) = self.event {
            unsafe { WaitForSingleObject(h, timeout_ms) };
            true
        } else {
            false
        }
    }

    pub fn open(e: &IMMDeviceEnumerator, route: &Route) -> Result<Self> {
        unsafe {
            match route {
                Route::Silent => Err(E_FAIL.into()),
                Route::Tree(pid, include) => {
                    let client = process(*pid, *include)?;
                    // Process loopback does not implement GetMixFormat; request native 48 kHz Stereo Float32.
                    let format = WAVEFORMATEX {
                        wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                        nChannels: 2,
                        nSamplesPerSec: TARGET_RATE,
                        nAvgBytesPerSec: TARGET_RATE * 8,
                        nBlockAlign: 8,
                        wBitsPerSample: 32,
                        cbSize: 0,
                    };
                    let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                    client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        flags,
                        1_000_000,
                        0,
                        &format,
                        None,
                    )?;
                    let reader = client.GetService::<IAudioCaptureClient>()?;
                    client.Start()?;
                    let info = WaveInfo {
                        format: SampleFormat::Float32,
                        channels: 2,
                        sample_rate: TARGET_RATE,
                        block_align: 8,
                    };
                    Ok(Self {
                        client,
                        reader,
                        converter: AudioConverter::new(info, false),
                        event: None,
                        id: String::new(),
                    })
                }
                Route::Endpoint(key, mic) => {
                    let flow = if *mic { eCapture } else { eRender };
                    let dev = match key.as_str() {
                        "default" => e.GetDefaultAudioEndpoint(flow, eMultimedia)?,
                        "communications" => e.GetDefaultAudioEndpoint(flow, eCommunications)?,
                        _ => e.GetDevice(&HSTRING::from(key))?,
                    };
                    if dev.cast::<IMMEndpoint>()?.GetDataFlow()? != flow {
                        return Err(E_FAIL.into());
                    }
                    let id = take(dev.GetId()?);
                    let mut client = dev.Activate::<IAudioClient>(CLSCTX_ALL, None)?;
                    // Inspect exact native mix format from the endpoint — never assume rate/channels/depth.
                    let raw_fmt = client.GetMixFormat()?;
                    let info = WaveInfo::from_raw(raw_fmt).map_err(|_| Error::from(E_FAIL));
                    let info = match info {
                        Ok(i) => i,
                        Err(err) => {
                            CoTaskMemFree(Some(raw_fmt.cast()));
                            return Err(err);
                        }
                    };

                    let mut event_handle = None;
                    let init_res = if *mic {
                        // Prefer Event-Driven WASAPI on capture endpoints for zero dropouts on VoiceMeeter/USB mics.
                        let ev = CreateEventW(None, false, false, None).ok();
                        if let Some(h) = ev {
                            match client.Initialize(
                                AUDCLNT_SHAREMODE_SHARED,
                                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                                1_000_000,
                                0,
                                raw_fmt,
                                None,
                            ) {
                                Ok(()) => {
                                    if client.SetEventHandle(h).is_ok() {
                                        event_handle = Some(h);
                                        Ok(())
                                    } else {
                                        let _ = CloseHandle(h);
                                        // Re-activate fresh IAudioClient for polling fallback.
                                        client = dev.Activate::<IAudioClient>(CLSCTX_ALL, None)?;
                                        client.Initialize(
                                            AUDCLNT_SHAREMODE_SHARED,
                                            0,
                                            1_000_000,
                                            0,
                                            raw_fmt,
                                            None,
                                        )
                                    }
                                }
                                Err(_) => {
                                    let _ = CloseHandle(h);
                                    // Some capture drivers reject EVENTCALLBACK; fall back to high-precision polling.
                                    client = dev.Activate::<IAudioClient>(CLSCTX_ALL, None)?;
                                    client.Initialize(
                                        AUDCLNT_SHAREMODE_SHARED,
                                        0,
                                        1_000_000,
                                        0,
                                        raw_fmt,
                                        None,
                                    )
                                }
                            }
                        } else {
                            client.Initialize(
                                AUDCLNT_SHAREMODE_SHARED,
                                0,
                                1_000_000,
                                0,
                                raw_fmt,
                                None,
                            )
                        }
                    } else {
                        client.Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            AUDCLNT_STREAMFLAGS_LOOPBACK,
                            1_000_000,
                            0,
                            raw_fmt,
                            None,
                        )
                    };
                    CoTaskMemFree(Some(raw_fmt.cast()));
                    init_res?;

                    let reader = client.GetService::<IAudioCaptureClient>()?;
                    client.Start()?;
                    Ok(Self {
                        client,
                        reader,
                        converter: AudioConverter::new(info, *mic),
                        event: event_handle,
                        id,
                    })
                }
            }
        }
    }

    pub fn drain(&mut self, mut push: impl FnMut(i64, &[[f32; 2]], bool)) -> Result<()> {
        unsafe {
            // Drain ALL queued packets per wake to prevent crackling/dropouts on VoiceMeeter & USB mics.
            while self.reader.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags, mut time) = (std::ptr::null_mut(), 0, 0, 0);
                self.reader
                    .GetBuffer(&mut data, &mut n, &mut flags, None, Some(&mut time))?;
                if n == 0 {
                    let _ = self.reader.ReleaseBuffer(0);
                    break;
                }
                let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null();
                let discontinuity =
                    (flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32) != 0;
                let byte_len = (n as usize) * self.converter.info.block_align;
                let slice = if silent {
                    &[]
                } else {
                    std::slice::from_raw_parts(data, byte_len)
                };
                let converted = self.converter.convert(slice, n as usize, silent, discontinuity);
                let _ = self.reader.ReleaseBuffer(n);
                if !converted.is_empty() {
                    let start = if time == 0
                        || (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32) != 0
                    {
                        super::now() - converted.len() as i64
                    } else {
                        super::samples(time)
                    };
                    push(start, &converted, discontinuity);
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_tree() {
        let rows = [
            (5, 7, "discord.exe"),
            (9, 5, "discord.exe"),
            (7, 1, "discord.exe"),
            (12, 1, "discordptb.exe"),
            (13, 12, "discordptb.exe"),
            (44, 8, "discordcanary.exe"),
        ]
        .map(|(p, a, n)| (p, a, n.into()));
        assert_eq!(roots(&rows), [7, 12, 44]);
        assert_eq!(roots(&rows[3..]), [12, 44]);
        assert!(roots(&[]).is_empty())
    }

    #[test]
    fn audio_session_selects_live_discord_tree_even_with_orphaned_roots() {
        // Simulates real Windows 11 Discord after Update.exe exits:
        // - Tree A: main PID 1000 -> AudioService subprocess PID 1050 (active audio session!)
        // - Tree B: orphaned stray Discord.exe helper PID 2000 (no audio session)
        let rows = [
            (1000, 1, "discord.exe"),
            (1050, 1000, "discord.exe"),
            (2000, 1, "discord.exe"),
        ]
        .map(|(p, a, n)| (p, a, n.into()));

        // Active audio session on PID 1050 resolves cleanly to root 1000 (contains 1050)
        let res = select_discord_target(&rows, &[(9999, true), (1050, true)]);
        assert_eq!(
            res,
            DiscordDiscovery {
                pid: Some(1000),
                multiple: false,
                session_matched: true,
                running: true,
            }
        );

        // If AudioService itself is orphaned (parent Update.exe exited), target its own PID directly!
        let orphan_rows = [(3050, 1, "discord.exe"), (4000, 1, "discord.exe")]
            .map(|(p, a, n)| (p, a, n.into()));
        let res2 = select_discord_target(&orphan_rows, &[(3050, true)]);
        assert_eq!(res2.pid, Some(3050));
        assert!(res2.session_matched);
        assert!(!res2.multiple);

        // Two simultaneous active Discord clients (e.g. Stable + PTB both playing audio) -> multiple=true
        let dual_rows = [
            (1000, 1, "discord.exe"),
            (2000, 1, "discordptb.exe"),
        ]
        .map(|(p, a, n)| (p, a, n.into()));
        let res3 = select_discord_target(&dual_rows, &[(1000, true), (2000, true)]);
        assert_eq!(res3.pid, None);
        assert!(res3.multiple);
    }

    #[test]
    #[ignore = "requires Windows 11 audio endpoints"]
    fn live_audio() -> Result<()> {
        let list = devices()?;
        println!("{} endpoints", list.len());
        let _com = Apartment::new()?;
        let e = enumerator()?;
        let (tx, _rx) = mpsc::channel();
        let _watch = Watch::new(&e, tx)?;
        let disc = discord(&e, "default")?;
        println!("discord: {disc:?}");
        let pid = disc.pid.unwrap_or(std::process::id());
        for route in [
            Route::Tree(pid, false),
            Route::Tree(pid, true),
            Route::Endpoint("default".into(), false),
            Route::Endpoint("default".into(), true),
        ] {
            println!("{route:?}");
            let mut stream = Stream::open(&e, &route)?;
            std::thread::sleep(Duration::from_millis(90));
            stream.drain(|pts, data, _| {
                assert!((super::super::now() - pts).abs() < 48000);
                assert!(data.iter().all(|&[l, r]| l.is_finite() && r.is_finite()));
            })?;
        }
        Ok(())
    }
}
