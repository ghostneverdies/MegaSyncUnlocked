//! System tray icon, the WebView2 context menu, and the tray popup window.
//!
//! Both surfaces are borderless Tauri windows, so they can be themed and rounded like the rest of
//! the app. They open next to the tray icon (using the icon rectangle reported by Windows) and hide
//! as soon as they lose focus, like the original WPF tray UI.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Listener, Manager, PhysicalPosition, Position, Rect, Size, Theme, Window,
    WindowEvent, WebviewWindow,
};

use crate::state::AppState;
use crate::{commands, settings};

const POPUP: &str = "popup";
const MENU: &str = "tray";
const TRAY_ID: &str = "main-tray";
const MARGIN: i32 = 10;
/// How long after a blur-hide a tray click is ignored. Clicking the tray icon while a window is
/// open first blurs (and hides) that window, then delivers the click: without this the click would
/// immediately reopen it instead of leaving it closed.
const REOPEN_GUARD_MS: u64 = 400;

static LAST_BLUR_HIDE_MS: AtomicU64 = AtomicU64::new(0);

/// Last tray icon rectangle, in physical pixels. Windows reports it with several tray events; we
/// cache it because the click event does not always carry a usable rectangle on every Windows SKU.
#[derive(Clone, Copy)]
struct TrayRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

struct TrayAnchor(Mutex<Option<TrayRect>>);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn setup(app: &AppHandle) -> anyhow::Result<()> {
    app.set_theme(Some(Theme::Dark));

    let icon = app
        .default_window_icon()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Missing app icon"))?;

    let tray = TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip(settings::APP_NAME)
        .on_tray_icon_event(|tray, event| {
            let app = tray.app_handle();
            cache_tray_rect(app, &event);

            match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    rect,
                    ..
                } => toggle_popup(app, Some(rect)),
                TrayIconEvent::Click {
                    button: MouseButton::Right,
                    button_state: MouseButtonState::Up,
                    rect,
                    ..
                } => toggle_menu(app, Some(rect)),
                TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } => open_main(app),
                _ => {}
            }
        })
        .build(app)?;

    app.manage(tray);
    app.manage(TrayAnchor(Mutex::new(None)));

    // The WebView surfaces render their own status line; the tray tooltip stays in sync too.
    let handle = app.clone();
    app.listen("status", move |event| {
        if let Ok(value) = serde_json::from_str::<Value>(event.payload()) {
            apply_tooltip(&handle, &value);
        }
    });
    let handle = app.clone();
    let engine = app.state::<AppState>().engine.clone();
    tauri::async_runtime::spawn(async move {
        let value = engine.status(true).await;
        apply_tooltip(&handle, &value);
    });

    if let Some(menu) = app.get_webview_window(MENU) {
        let _ = menu.hide();
    }
    if let Some(popup) = app.get_webview_window(POPUP) {
        let _ = popup.hide();
    }
    Ok(())
}

fn cache_tray_rect(app: &AppHandle, event: &TrayIconEvent) {
    let rect = match event {
        TrayIconEvent::Click { rect, .. }
        | TrayIconEvent::DoubleClick { rect, .. }
        | TrayIconEvent::Enter { rect, .. }
        | TrayIconEvent::Move { rect, .. }
        | TrayIconEvent::Leave { rect, .. } => Some(rect),
        _ => None,
    };
    let Some(data) = rect.and_then(|r| physical_rect(app, r)) else {
        return;
    };
    if data.w <= 0 || data.h <= 0 {
        return;
    }
    if let Some(anchor) = app.try_state::<TrayAnchor>() {
        *anchor.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(data);
    }
}

fn physical_rect(app: &AppHandle, rect: &Rect) -> Option<TrayRect> {
    let (cx, cy) = match &rect.position {
        Position::Physical(p) => (p.x as f64, p.y as f64),
        Position::Logical(p) => (p.x, p.y),
    };
    let scale = app
        .monitor_from_point(cx, cy)
        .ok()
        .flatten()
        .map(|m| m.scale_factor())
        .unwrap_or(1.0);
    let (x, y) = match &rect.position {
        Position::Physical(p) => (p.x, p.y),
        Position::Logical(p) => ((p.x * scale).round() as i32, (p.y * scale).round() as i32),
    };
    let (w, h) = match &rect.size {
        Size::Physical(s) => (s.width as i32, s.height as i32),
        Size::Logical(s) => ((s.width * scale).round() as i32, (s.height * scale).round() as i32),
    };
    Some(TrayRect { x, y, w, h })
}

fn apply_tooltip(app: &AppHandle, status: &Value) {
    let line = status_line(status);
    if let Some(tray) = app.try_state::<TrayIcon>() {
        let tip = truncate(&format!("{} - {}", settings::APP_NAME, line), 120);
        let _ = tray.set_tooltip(Some(tip));
    }
}

fn status_line(status: &Value) -> String {
    let code = status.get("status").and_then(Value::as_i64).unwrap_or(0);
    let text = status.get("statusText").and_then(Value::as_str).unwrap_or("");
    let signed_in = status.get("signedIn").and_then(Value::as_bool).unwrap_or(false);
    let expired = status
        .get("sessionExpired")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let active = status
        .get("activeTransfers")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    if !signed_in {
        return if expired {
            "Session expired - sign in again".to_string()
        } else {
            "Sign in to MEGA".to_string()
        };
    }
    let label = match code {
        1 if active > 1 => format!("Syncing {} files...", active),
        1 => "Syncing...".to_string(),
        _ => text.to_string(),
    };
    let glyph = match code {
        1 => "\u{21BB}",
        2 => "\u{2016}",
        3 => "!",
        _ => "\u{2713}",
    };
    format!("{} {}", glyph, label)
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn open_main(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let _ = commands::app_open_main(app.clone(), state).await;
    });
}

pub fn toggle_popup(app: &AppHandle, anchor: Option<Rect>) {
    // The popup sits in the bottom-right corner of the work area, directly above the tray, like
    // the original WPF popup. The tray rect is still used to pick the correct monitor.
    toggle_window(app, POPUP, MENU, anchor, false, true);
}

pub fn toggle_menu(app: &AppHandle, anchor: Option<Rect>) {
    toggle_window(app, MENU, POPUP, anchor, true, false);
}

fn toggle_window(app: &AppHandle, label: &str, other: &str, anchor: Option<Rect>, refresh: bool, corner: bool) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        return;
    }
    if now_ms().saturating_sub(LAST_BLUR_HIDE_MS.load(Ordering::SeqCst)) < REOPEN_GUARD_MS {
        return;
    }
    if let Some(other) = app.get_webview_window(other) {
        if other.is_visible().unwrap_or(false) {
            LAST_BLUR_HIDE_MS.store(now_ms(), Ordering::SeqCst);
            let _ = other.hide();
        }
    }

    position_window(app, &window, anchor.as_ref(), corner);
    let _ = window.show();
    let _ = window.set_focus();

    if refresh {
        let engine = app.state::<AppState>().engine.clone();
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let status = engine.status(true).await;
            let _ = handle.emit("status", status);
        });
    }

    // If Windows refused to give the window focus we would never see a blur event and it would
    // stay open. Retry once, then hide it rather than leave it stuck.
    let handle = app.clone();
    let label = label.to_string();
    tauri::async_runtime::spawn(async move {
        for attempt in 0..2 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let Some(window) = handle.get_webview_window(&label) else {
                return;
            };
            if !window.is_visible().unwrap_or(false) || window.is_focused().unwrap_or(true) {
                return;
            }
            if attempt == 0 {
                let _ = window.set_focus();
            } else {
                LAST_BLUR_HIDE_MS.store(now_ms(), Ordering::SeqCst);
                let _ = window.hide();
            }
        }
    });
}

/// Window events shared by all windows: closing hides instead of quitting, and the tray surfaces
/// dismiss themselves when they lose focus.
pub fn on_window_event(window: &Window, event: &WindowEvent) {
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            let _ = window.hide();
        }
        WindowEvent::Focused(false) if window.label() == POPUP || window.label() == MENU => {
            let window = window.clone();
            tauri::async_runtime::spawn(async move {
                // Short grace period: focus can flicker while the window is being shown.
                tokio::time::sleep(Duration::from_millis(120)).await;
                if window.is_visible().unwrap_or(false) && !window.is_focused().unwrap_or(false) {
                    LAST_BLUR_HIDE_MS.store(now_ms(), Ordering::SeqCst);
                    let _ = window.hide();
                }
            });
        }
        // Re-apply the DWM border preference on every focus change of the main window; the stray
        // light frame shows up when the window is unfocused.
        WindowEvent::Focused(_) if window.label() == "main" => crate::border::apply_window(window),
        _ => {}
    }
}

fn clamp(value: i32, low: i32, high: i32) -> i32 {
    value.min(high).max(low)
}

/// Places a tray surface on the monitor the icon is on, kept inside the work area so it never
/// covers the taskbar. The popup hugs the bottom-right corner; the context menu opens beside the
/// icon. Falls back to the primary monitor when no icon rectangle is available.
fn position_window(app: &AppHandle, window: &WebviewWindow, anchor: Option<&Rect>, corner: bool) {
    let size = window.outer_size().unwrap_or_default();
    let (w, h) = (size.width as i32, size.height as i32);
    let icon = anchor
        .and_then(|r| physical_rect(app, r))
        .or_else(|| {
            app.try_state::<TrayAnchor>()
                .and_then(|s| *s.0.lock().unwrap_or_else(|e| e.into_inner()))
        })
        .filter(|r| r.w > 0 && r.h > 0);

    let monitor = icon
        .and_then(|r| {
            app.monitor_from_point((r.x + r.w / 2) as f64, (r.y + r.h / 2) as f64)
                .ok()
                .flatten()
        })
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        return;
    };
    let area = monitor.work_area();
    let (left, top) = (area.position.x, area.position.y);
    let (right, bottom) = (left + area.size.width as i32, top + area.size.height as i32);

    let (x, y) = if corner {
        (right - w - MARGIN, bottom - h - MARGIN)
    } else {
        match icon {
            Some(r) => {
                let x = r.x + r.w / 2 - w / 2;
                // Taskbar at the bottom: open upwards. Taskbar at the top: open downwards.
                let y = if r.y + r.h / 2 > (top + bottom) / 2 {
                    r.y.min(bottom) - h - MARGIN
                } else {
                    (r.y + r.h).max(top) + MARGIN
                };
                (x, y)
            }
            None => (right - w - MARGIN, bottom - h - MARGIN),
        }
    };
    let x = clamp(x, left + MARGIN, right.saturating_sub(w + MARGIN));
    let y = clamp(y, top + MARGIN, bottom.saturating_sub(h + MARGIN));
    let _ = window.set_position(Position::Physical(PhysicalPosition { x, y }));
}
