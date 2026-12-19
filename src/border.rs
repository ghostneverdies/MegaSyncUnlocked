//! Window border handling for the borderless main window.
//!
//! A borderless Tauri window with `shadow: true` keeps a thin frame that DWM draws around it, and
//! Windows 11 renders that frame light/white while the window is not focused. We never paint a
//! border of our own; instead we defer to the user's Windows setting "Show accent color on title
//! bars and window borders" (Settings > Personalization > Colors):
//!   * on  -> DWM's own border is restored (accent colour), exactly as any other window gets it;
//!   * off -> the DWM border is switched off for this window, so no stray line remains.
//! It is re-applied on every focus change because that is when the unfocused frame appears.

#[cfg(windows)]
mod imp {
    use crate::logger;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::core::w;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR};
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    const DWMWA_COLOR_DEFAULT: u32 = 0xFFFF_FFFF; // let DWM choose (accent colour when enabled)
    const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE; // draw no border

    static LOGGED: AtomicBool = AtomicBool::new(false);

    pub fn apply_hwnd(raw: *mut core::ffi::c_void) {
        let hwnd = HWND(raw);
        let accent = accent_borders_enabled();
        let color: u32 = if accent { DWMWA_COLOR_DEFAULT } else { DWMWA_COLOR_NONE };
        // Fails harmlessly on Windows 10 (the attribute was added in Windows 11).
        let result = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &color as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            )
        };
        if !LOGGED.swap(true, Ordering::Relaxed) {
            logger::log(
                "info",
                &format!(
                    "Window border: accent borders {} in Windows settings, DwmSetWindowAttribute -> {:?}",
                    if accent { "ON" } else { "OFF" },
                    result
                ),
                None,
            );
        }
    }

    fn accent_borders_enabled() -> bool {
        let mut data: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\DWM"),
                w!("ColorPrevalence"),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut data as *mut u32 as *mut core::ffi::c_void),
                Some(&mut size),
            )
        };
        status.0 == 0 && data == 1
    }
}

/// For callers that hold a `Window` (window events).
#[cfg(windows)]
pub fn apply_window(window: &tauri::Window) {
    if let Ok(hwnd) = window.hwnd() {
        imp::apply_hwnd(hwnd.0 as *mut _);
    }
}

/// For callers that hold a `WebviewWindow` (startup).
#[cfg(windows)]
pub fn apply(window: &tauri::WebviewWindow) {
    if let Ok(hwnd) = window.hwnd() {
        imp::apply_hwnd(hwnd.0 as *mut _);
    }
}

#[cfg(not(windows))]
pub fn apply_window(_window: &tauri::Window) {}

#[cfg(not(windows))]
pub fn apply(_window: &tauri::WebviewWindow) {}
