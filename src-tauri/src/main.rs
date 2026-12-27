#![cfg_attr(
    any(not(debug_assertions), feature = "custom-protocol"),
    windows_subsystem = "windows"
)]
mod audio;
mod capture;
mod config;
mod export;
mod foreground;
mod games;
mod hotkeys;
mod instance;
mod library;
mod monitors;
mod player;
mod readiness;
mod screenshot;
use capture::controller::{self, Engine, Event};
use config::Config;
use std::sync::Mutex;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, WebviewWindowBuilder,
};
use tauri_plugin_autostart::ManagerExt;
#[tauri::command]
fn load_config(app: AppHandle) -> Result<Config, String> {
    let mut c = config::read(&config::path()).map_err(|e| e.to_string())?;
    c.auto_start_windows = app.autolaunch().is_enabled().map_err(|e| e.to_string())?;
    Ok(c)
}
#[tauri::command]
fn save_config(app: AppHandle, config: Config) -> Result<(), String> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap();
    capture::estimate(config.clone())?;
    if config.mic_gain > 200
        || !matches!(config.preset, None | Some(1 | 2 | 3 | 5))
        || !(0.5..=30.).contains(&config.custom_minutes)
        || !matches!(config.container.as_str(), "MP4" | "MKV")
    {
        return Err("إعدادات غير صالحة".into());
    }
    let startup = app.autolaunch();
    let before = startup.is_enabled().map_err(|e| e.to_string())?;
    let set = |enabled| {
        if enabled {
            startup.enable()
        } else {
            startup.disable()
        }
    };
    if before != config.auto_start_windows {
        set(config.auto_start_windows).map_err(|e| e.to_string())?;
    }
    let poller = app.state::<hotkeys::HotkeyPoller>();
    if let Err(e) = poller.update(&config.hotkey, &config.screenshot_hotkey) {
        if before != config.auto_start_windows {
            let _ = set(before);
        }
        return Err(e);
    }
    config::write(&config::path(), &config).map_err(|e| {
        let old = config::read(&config::path()).unwrap_or_default();
        let _ = poller.update(&old.hotkey, &old.screenshot_hotkey);
        if before != config.auto_start_windows {
            let _ = set(before);
        }
        e.to_string()
    })?;
    app.state::<library::Library>().set(&config.storage_folder);
    audio::configure(&config);
    let _ = app.state::<Engine>().tx.send(Event::Config(config));
    Ok(())
}
fn open(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    if let Err(e) =
        WebviewWindowBuilder::from_config(app, &app.config().app.windows[0]).and_then(|b| b.build())
    {
        eprintln!("{e}")
    }
}
// Release cold WebView and UI pages once on entering the tray. No polling.
fn enter_tray(app: AppHandle) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(900));
        if app.get_webview_window("main").is_none() && app.state::<Engine>().idle() {
            use windows_sys::Win32::System::Threading::{
                GetCurrentProcess, SetProcessWorkingSetSize,
            };
            unsafe {
                SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
        }
    });
}
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--clip-preview") {
        player::helper();
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--probe-displays") {
        capture::encoder::probe();
        return;
    }
    let Some(event) = instance::acquire() else {
        return;
    };
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .args(["--minimized"])
                .build(),
        )
        .manage(player::Player::default())
        .manage(export::ExportManager::default())
        .invoke_handler(tauri::generate_handler![
            player::preview_open,
            player::preview_control,
            player::preview_fullscreen,
            library::clips,
            library::thumbnail,
            library::clip_action,
            library::waveforms::clip_waveforms,
            export::export_plan,
            export::export_trim,
            export::export_discord,
            export::export_cancel,
            export::copy_file_to_clipboard,
            export::reveal_file,
            screenshot::take_screenshot,
            screenshot::screenshots_list,
            screenshot::screenshot_data,
            screenshot::screenshot_action,
            hotkeys::hotkeys_suspend,
            readiness::readiness_check,
            load_config,
            save_config,
            audio::audio_preview,
            audio::audio_devices,
            capture::estimate,
            monitors::monitors,
            controller::active,
            controller::save_clip
        ])
        .setup(move |app| {
            let show = MenuItem::with_id(app, "open", "فتح VRM", true, None::<&str>)?;
            let shot = MenuItem::with_id(app, "screenshot", "لقطة شاشة الآن", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "خروج", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &shot, &quit])?;
            TrayIconBuilder::with_id("vrm")
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("VRM • في وضع الانتظار")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "open" => open(app),
                    "screenshot" => {
                        let handle = app.clone();
                        std::thread::spawn(move || {
                            if let Some(engine) = handle.try_state::<Engine>() {
                                let _ = screenshot::capture_now(&handle, &engine);
                            }
                        });
                    }
                    "quit" => app.exit(0),
                    _ => (),
                })
                .on_tray_icon_event(|tray, e| {
                    if matches!(
                        e,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        }
                    ) {
                        open(tray.app_handle())
                    }
                })
                .build(app)?;
            instance::listen(event, app.handle().clone());
            // If portable autostart is already enabled, refresh HKCU Run path to current_exe() + --minimized.
            if app.autolaunch().is_enabled().unwrap_or(false) {
                let _ = app.autolaunch().enable();
            }
            let c = config::read(&config::path()).unwrap_or_default();
            let poller = hotkeys::HotkeyPoller::start(
                app.handle().clone(),
                &c.hotkey,
                &c.screenshot_hotkey,
            );
            let warning = if hotkeys::Chord::parse(&c.hotkey).is_err() {
                "تعذّر تفعيل الاختصار. اختر اختصارًا آخر.".into()
            } else {
                String::new()
            };
            app.manage(poller);
            library::setup(app.handle(), &c.storage_folder)?;
            audio::setup(app.handle().clone(), &c);
            controller::setup(app.handle(), c, warning);
            foreground::start(app.handle().clone());
            if !std::env::args().any(|a| a == "--minimized") {
                open(app.handle())
            } else {
                enter_tray(app.handle().clone())
            }
            Ok(())
        })
        .on_window_event(|w, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                w.state::<hotkeys::HotkeyPoller>().set_suspended(false);
                w.state::<player::Player>().close();
                let _ = w.destroy();
            }
            if matches!(event, tauri::WindowEvent::Destroyed) {
                w.state::<hotkeys::HotkeyPoller>().set_suspended(false);
                w.state::<player::Player>().close();
                audio::preview(false);
                enter_tray(w.app_handle().clone());
            }
        })
        .build(tauri::generate_context!())
        .expect("VRM startup")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                app.state::<hotkeys::HotkeyPoller>().shutdown();
                app.state::<export::ExportManager>().cancel();
                app.state::<player::Player>().close();
                app.state::<Engine>().shutdown();
            }
            if let tauri::RunEvent::ExitRequested {
                api, code: None, ..
            } = event
            {
                api.prevent_exit()
            }
        });
}
