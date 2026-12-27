use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};
fn acf(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut parts = line.split('"');
        if parts.nth(1)?.eq_ignore_ascii_case(key) {
            Some(parts.nth(1)?.to_owned())
        } else {
            None
        }
    })
}
fn inside(exe: &Path, root: &Path) -> bool {
    !root.as_os_str().is_empty()
        && Path::new(&exe.to_string_lossy().to_lowercase())
            .starts_with(root.to_string_lossy().to_lowercase())
}
fn manifest(exe: &Path, dir: &Path, steam: bool) -> Option<String> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        let file = entry.file_name().to_string_lossy().to_lowercase();
        if steam {
            if !file.starts_with("appmanifest_") || !file.ends_with(".acf") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(p) {
                if let Some(folder) = acf(&text, "installdir") {
                    if inside(exe, &dir.join("common").join(folder)) {
                        return acf(&text, "name");
                    }
                }
            }
        } else if file.ends_with(".item") || file.ends_with(".json") {
            let Some(v) = fs::read(p)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            else {
                continue;
            };
            for key in [
                "InstallLocation",
                "product_install_full_path",
                "product_install_root",
            ] {
                if let Some(root) = v[key].as_str() {
                    if inside(exe, Path::new(root)) {
                        return v["DisplayName"]
                            .as_str()
                            .or_else(|| v["product_name"].as_str())
                            .map(String::from)
                            .or_else(|| {
                                Path::new(root)
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                            });
                    }
                }
            }
        }
    }
    None
}
const EXCLUDED_EXES: &[&str] = &[
    "leagueclientux.exe",
    "leagueclient.exe",
    "leagueclientuxrender.exe",
    "riotclientux.exe",
    "riotclientservices.exe",
    "riotclientcrashhandler.exe",
    "explorer.exe",
    "discord.exe",
    "discordptb.exe",
    "discordcanary.exe",
    "brave.exe",
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "obs64.exe",
    "vrm.exe",
];

pub fn resolve(exe: &Path) -> Option<String> {
    let fname = exe.file_name()?.to_str()?.to_ascii_lowercase();
    if EXCLUDED_EXES.contains(&fname.as_str()) {
        return None;
    }
    let map: Value = serde_json::from_str(include_str!("games.json")).ok()?;
    if let Some(name) = map[fname].as_str() {
        return Some(name.into());
    }
    if let Some(dir) = exe.ancestors().find(|a| {
        a.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
    }) {
        if let Some(name) = manifest(exe, dir, true) {
            return Some(name);
        }
    }
    let data = PathBuf::from(std::env::var_os("ProgramData")?);
    if let Some(name) = manifest(
        exe,
        &data.join("Epic/EpicGamesLauncher/Data/Manifests"),
        false,
    ) {
        return Some(name);
    }
    for folder in fs::read_dir(data.join("Riot Games/Metadata"))
        .ok()?
        .flatten()
    {
        if let Some(name) = manifest(exe, &folder.path(), false) {
            return Some(name);
        }
    }
    None
}
#[test]
fn game_names() {
    assert_eq!(resolve(Path::new("CS2.EXE")).unwrap(), "Counter-Strike 2");
    assert_eq!(
        resolve(Path::new("C:\\Riot Games\\League of Legends\\Game\\League of Legends.exe"))
            .unwrap(),
        "League of Legends"
    );
    assert_eq!(
        resolve(Path::new("C:\\Riot Games\\VALORANT\\live\\ShooterGame\\Binaries\\Win64\\VALORANT-Win64-Shipping.exe"))
            .unwrap(),
        "Valorant"
    );
    assert_eq!(
        resolve(Path::new("D:\\Games\\RematchClient-Win64-Shipping.exe")).unwrap(),
        "Rematch"
    );
    assert_eq!(
        resolve(Path::new("D:\\Games\\StarRail.exe")).unwrap(),
        "Honkai: Star Rail"
    );
    // Launchers, browsers, Discord, OBS, and VRM must NEVER be mistaken for games
    for excluded in [
        "C:\\Riot Games\\League of Legends\\LeagueClientUx.exe",
        "C:\\Riot Games\\Riot Client\\RiotClientUx.exe",
        "C:\\Windows\\explorer.exe",
        "C:\\Users\\a\\AppData\\Local\\Discord\\Discord.exe",
        "C:\\Program Files\\BraveSoftware\\Brave-Browser\\Application\\brave.exe",
        "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
        "C:\\Program Files\\obs-studio\\bin\\64bit\\obs64.exe",
        "D:\\VRM-Release\\vrm.exe",
    ] {
        assert!(
            resolve(Path::new(excluded)).is_none(),
            "excluded process falsely matched: {excluded}"
        );
    }
    let dir = std::env::temp_dir().join(format!("vrm-games-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("appmanifest_1.acf"),
        "\"name\" \"Test Game\"\n\"installdir\" \"Test\"",
    )
    .unwrap();
    assert_eq!(
        manifest(&dir.join("common/Test/bin/game.exe"), &dir, true).unwrap(),
        "Test Game"
    );
    assert!(manifest(&dir.join("common/Test2/game.exe"), &dir, true).is_none());
    fs::write(
        dir.join("a.item"),
        r#"{"InstallLocation":"C:/Test","DisplayName":"Epic Test"}"#,
    )
    .unwrap();
    assert_eq!(
        manifest(Path::new("C:/Test/game.exe"), &dir, false).unwrap(),
        "Epic Test"
    );
    fs::remove_dir_all(dir).unwrap()
}
