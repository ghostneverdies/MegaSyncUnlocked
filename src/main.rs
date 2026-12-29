#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod border;
mod commands;
mod db;
mod logger;
mod mega;
mod mega_api;
mod mega_crypto;
mod mega_node;
mod recycle;
mod security;
mod settings;
mod state;
mod sync;
mod transfer;
mod tray;
mod updater;
mod util;
mod version;

use std::fs::OpenOptions;
#[cfg(not(windows))]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use fs2::FileExt;
use tauri::Manager;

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

    let result = tauri::Builder::default()
        .manage(app_state)
        .setup(|app| {
            let state = app.state::<AppState>();
            state.restore_session();
            state.engine.start(app.handle().clone());
            tray::setup(app.handle())?;
            if let Some(popup) = app.get_webview_window("popup") {
                let _ = popup.hide();
            }
            if let Some(main) = app.get_webview_window("main") {
                border::apply(&main);
            }
            Ok(())
        })
        .on_window_event(|window, event| tray::on_window_event(window, event))
        .invoke_handler(tauri::generate_handler![
            commands::window_minimize,
            commands::window_maximize,
            commands::window_close,
            commands::window_drag,
            commands::app_get_status,
            commands::app_pick_folder,
            commands::app_add_folder,
            commands::app_remove_folder,
            commands::app_set_folder_remote,
            commands::app_set_folder_enabled,
            commands::app_pause,
            commands::app_resume,
            commands::app_scan_now,
            commands::app_scan_folder,
            commands::app_list_entries,
            commands::app_delete_entry,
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
            commands::app_toggle_startup,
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
            commands::app_cancel_transfer,
            commands::app_retry_transfer,
            commands::app_add_backup,
            commands::app_quit,
        ])
        .run(tauri::generate_context!());

    if let Err(err) = result {
        let detail = err.to_string();
        logger::log("fatal", &format!("Tauri startup failed: {}", detail), None);
        report_startup_error(&detail);
        let _ = SINGLE_INSTANCE.swap(false, Ordering::SeqCst);
        std::process::exit(1);
    }

    let _ = SINGLE_INSTANCE.swap(false, Ordering::SeqCst);
}

/// Startup failures must be visible even when WebView2 is missing, because in that case Tauri
/// cannot create any window to show an in-app error. rfd uses the native Win32 dialog APIs and
/// does not depend on WebView2.
#[cfg(windows)]
fn report_startup_error(detail: &str) {
    use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

    const WEBVIEW2_URL: &str =
        "https://developer.microsoft.com/en-us/microsoft-edge/webview2/";

    let lowered = detail.to_ascii_lowercase();
    let webview2 = lowered.contains("webview") || lowered.contains("edge webview");

    let (title, body, buttons) = if webview2 {
        (
            "WebView2 Runtime Missing",
            format!(
                "This application requires the Microsoft Edge WebView2 Runtime to run.\n\n\
                 Download WebView2 to open the Microsoft download page, or click Exit to quit.\n\n\
                 Technical details: {}",
                detail
            ),
            MessageButtons::OkCancel,
        )
    } else {
        (
            "MegaSyncUnlocked failed to start",
            format!(
                "MegaSyncUnlocked could not start.\n\nTechnical details: {}",
                detail
            ),
            MessageButtons::Ok,
        )
    };

    let choice = MessageDialog::new()
        .set_level(MessageLevel::Error)
        .set_title(title)
        .set_description(&body)
        .set_buttons(buttons)
        .show();

    if webview2 && choice == MessageDialogResult::Ok {
        let _ = open::that(WEBVIEW2_URL);
    }
}

#[cfg(not(windows))]
fn report_startup_error(detail: &str) {
    eprintln!("MegaSyncUnlocked failed to start: {}", detail);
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
