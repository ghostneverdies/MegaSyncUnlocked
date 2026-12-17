#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod db;
mod logger;
mod mega;
mod security;
mod settings;
mod state;
mod sync;
mod transfer;
mod updater;
mod util;
mod version;

use std::fs::OpenOptions;
#[cfg(not(windows))]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use fs2::FileExt;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, Position, WindowEvent};

use state::AppState;

static SINGLE_INSTANCE: AtomicBool = AtomicBool::new(false);

fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown".into());
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-string panic".into());
        logger::log("fatal", &format!("panic at {}: {}", location, payload), None);
        default(info);
    }));
}

fn main() {
    install_panic_hook();
    wait_for_previous_instance();
    if !acquire_single_instance() {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            let _ = std::process::Command::new("cmd")
                .creation_flags(CREATE_NO_WINDOW)
                .args([
                    "/c",
                    "echo MegaSyncUnlocked is already running. & pause",
                ])
                .status();
        }
        return;
    }

    let app_state = match AppState::new() {
        Ok(state) => state,
        Err(e) => {
            logger::log("error", &format!("Startup failed: {}", e), None);
            return;
        }
    };

    tauri::Builder::default()
        .manage(app_state)
        .setup(|app| {
            let state = app.state::<AppState>();
            state.restore_session();
            state.engine.start(app.handle().clone());
            setup_tray(app.handle())?;
            if let Some(popup) = app.get_webview_window("popup") {
                let _ = popup.hide();
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::window_minimize,
            commands::window_maximize,
            commands::window_close,
            commands::window_drag,
            commands::app_get_status,
            commands::app_pick_folder,
            commands::app_add_folder,
            commands::app_remove_folder,
            commands::app_pause,
            commands::app_resume,
            commands::app_scan_now,
            commands::app_scan_folder,
            commands::app_list_entries,
            commands::app_list_files,
            commands::app_folder_details,
            commands::app_search_entries,
            commands::app_export_db,
            commands::app_import_db,
            commands::app_import_notice,
            commands::app_relocate_folder,
            commands::app_list_versions,
            commands::app_folder_versions,
            commands::app_restore_version,
            commands::app_restore_file_at,
            commands::app_rewind_to_date,
            commands::app_snapshot_now,
            commands::app_set_settings_dirty,
            commands::app_save_settings,
            commands::app_confirm_close,
            commands::app_open_url,
            commands::app_login,
            commands::app_login_session,
            commands::app_logout,
            commands::app_get_log_path,
            commands::app_open_path,
            commands::app_bin,
            commands::app_bin_days,
            commands::app_bin_restore,
            commands::app_bin_purge,
            commands::app_check_update,
            commands::app_apply_update,
            commands::app_log,
            commands::app_open_main,
            commands::app_open_transfers,
            commands::app_add_backup,
            commands::app_quit,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");

    let _ = SINGLE_INSTANCE.swap(false, Ordering::SeqCst);
}

fn wait_for_previous_instance() {
    for arg in std::env::args() {
        let lowered = arg.to_lowercase();
        let Some(value) = lowered.strip_prefix("--wait-pid=") else {
            continue;
        };
        let Ok(pid) = value.parse::<u32>() else {
            continue;
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline && process_alive(pid) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(handle) => {
                let _ = windows::Win32::Foundation::CloseHandle(handle);
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(not(windows))]
fn process_alive(pid: u32) -> bool {
    PathBuf::from(format!("/proc/{}", pid)).exists()
}

fn acquire_single_instance() -> bool {
    if SINGLE_INSTANCE.swap(true, Ordering::SeqCst) {
        return false;
    }
    let dir = settings::app_data_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return true;
    }
    let path = dir.join("single-instance.lock");
    let Ok(file) = OpenOptions::new().create(true).write(true).open(path) else {
        return true;
    };
    if file.try_lock_exclusive().is_err() {
        SINGLE_INSTANCE.store(false, Ordering::SeqCst);
        return false;
    }
    std::mem::forget(file);
    true
}

fn setup_tray(app: &AppHandle) -> anyhow::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open MegaSyncUnlocked", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", "Pause sync", true, None::<&str>)?;
    let logs = MenuItem::with_id(app, "logs", "Open logs", true, None::<&str>)?;
    let update = MenuItem::with_id(app, "update", "Check for updates", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &pause, &logs, &update, &separator, &quit])?;

    let icon = app
        .default_window_icon()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Missing app icon"))?;
    let tray = TrayIconBuilder::new()
        .icon(icon)
        .menu(&menu)
        .tooltip(settings::APP_NAME)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_popup(tray.app_handle());
            }
        })
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "open" => {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
            "pause" => {
                let engine = app.state::<AppState>().engine.clone();
                let paused = engine.is_paused();
                tauri::async_runtime::spawn(async move {
                    let _ = engine.set_paused(!paused).await;
                });
            }
            "logs" => {
                let path = logger::log_path();
                let parent = path.parent().unwrap_or(&path);
                let _ = open::that(parent);
            }
            "update" => {
                let (db, settings) = {
                    let state = app.state::<AppState>();
                    (state.db.clone(), state.settings.clone())
                };
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let result = updater::check(&db, &settings, true).await;
                    if result.available {
                        if let Some(url) = result.release_url.as_deref() {
                            let _ = open::that(url);
                        }
                    } else {
                        let _ = app_handle.emit(
                            "toast",
                            serde_json::json!({"message": "MegaSyncUnlocked is up to date", "kind": "info"}),
                        );
                    }
                });
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    app.manage(tray);
    Ok(())
}

fn toggle_popup(app: &AppHandle) {
    let Some(popup) = app.get_webview_window("popup") else {
        return;
    };
    if popup.is_visible().unwrap_or(false) {
        let _ = popup.hide();
        return;
    }
    if let Some(monitor) = app.primary_monitor().ok().flatten() {
        let area = monitor.work_area();
        let size = popup.outer_size().unwrap_or_default();
        let x = area.position.x + area.size.width as i32 - size.width as i32 - 10;
        let y = area.position.y + area.size.height as i32 - size.height as i32 - 10;
        let _ = popup.set_position(Position::Physical(PhysicalPosition { x, y }));
    }
    let _ = popup.show();
    let _ = popup.set_focus();
    let engine = app.state::<AppState>().engine.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let status = engine.status(true).await;
        let _ = handle.emit("status", status);
    });
}
