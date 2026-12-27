use serde::{Deserialize, Serialize};
use std::{
    env, fs, io,
    io::Write,
    path::{Path, PathBuf},
};
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    pub storage_folder: String,
    pub preset: Option<u8>,
    pub custom_minutes: f64,
    pub resolution: String,
    pub fps: u8,
    pub quality: String,
    pub codec: String,
    pub maxwell: bool,
    pub container: String,
    pub monitor: String,
    pub start_desktop_capture: bool,
    pub audio_device: String,
    pub chat_device: String,
    pub mic_input: String,
    pub isolate_discord: bool,
    pub auto_chat: bool,
    pub mic_gain: u16,
    pub mic_muted: bool,
    pub hotkey: String,
    pub screenshot_hotkey: String,
    pub screenshot_clipboard: bool,
    pub auto_start_windows: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            storage_folder: PathBuf::from(env::var_os("USERPROFILE").unwrap_or_default())
                .join("Videos")
                .join("VRM")
                .display()
                .to_string(),
            preset: Some(3),
            custom_minutes: 7.5,
            resolution: "1080p".into(),
            fps: 60,
            quality: "High".into(),
            codec: "HEVC".into(),
            maxwell: false,
            container: "MP4".into(),
            monitor: "auto".into(),
            start_desktop_capture: false,
            audio_device: "default".into(),
            chat_device: "communications".into(),
            mic_input: "default".into(),
            isolate_discord: true,
            auto_chat: true,
            mic_gain: 100,
            mic_muted: false,
            hotkey: "Alt + F10".into(),
            screenshot_hotkey: "Alt + F12".into(),
            screenshot_clipboard: true,
            auto_start_windows: false,
        }
    }
}
impl Config {
    pub fn minutes(&self) -> f64 {
        self.preset.map(f64::from).unwrap_or(self.custom_minutes)
    }
}
pub fn path() -> PathBuf {
    PathBuf::from(env::var_os("APPDATA").expect("APPDATA")).join("VRM/config.json")
}
pub fn read(path: &Path) -> io::Result<Config> {
    match fs::read(path) {
        Ok(b) => Ok(serde_json::from_slice(&b)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e),
    }
}
pub fn write(path: &Path, c: &Config) -> io::Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension("tmp");
    let mut file = fs::File::create(&tmp)?;
    file.write_all(&serde_json::to_vec_pretty(c)?)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, path)
}
#[test]
fn atomic_config() -> io::Result<()> {
    let dir = env::temp_dir().join(format!("vrm-test-{}", std::process::id()));
    let path = dir.join("config.json");
    let mut c = Config::default();
    // Verify clean portable first-run defaults (no machine-specific device IDs or paths)
    assert!(!c.start_desktop_capture);
    assert_eq!(c.monitor, "auto");
    assert_eq!(c.audio_device, "default");
    assert_eq!(c.chat_device, "communications");
    assert_eq!(c.mic_input, "default");
    assert_eq!(c.hotkey, "Alt + F10");
    assert_eq!(c.screenshot_hotkey, "Alt + F12");
    assert!(c.screenshot_clipboard);
    assert!(c.storage_folder.ends_with("Videos\\VRM"));
    write(&path, &c)?;
    fs::write(path.with_extension("tmp"), "{")?;
    assert_eq!(read(&path)?, c);
    c.isolate_discord = false;
    c.auto_chat = false;
    c.mic_gain = 175;
    c.mic_muted = true;
    c.chat_device = "endpoint-id".into();
    c.storage_folder = "لقطات".into();
    c.quality = "Ultra".into();
    c.screenshot_hotkey = "Ctrl + Shift + S".into();
    c.screenshot_clipboard = false;
    write(&path, &c)?;
    assert_eq!(read(&path)?, c);
    assert!(!path.with_extension("tmp").exists());
    fs::remove_dir_all(dir)
}
