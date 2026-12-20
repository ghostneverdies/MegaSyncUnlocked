//! Moves local files and folders to the Windows Recycle Bin (never a permanent delete).

use std::path::Path;

#[cfg(windows)]
pub fn move_to_recycle_bin(path: &Path) -> anyhow::Result<()> {
    use anyhow::anyhow;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW,
    };

    // The shell API rejects `\\?\` paths and needs a double-NUL terminated list.
    let plain = crate::util::strip_verbatim(&path.to_string_lossy());
    let mut wide: Vec<u16> = std::ffi::OsStr::new(&plain).encode_wide().collect();
    wide.push(0);
    wide.push(0);

    let mut op = SHFILEOPSTRUCTW {
        hwnd: HWND(std::ptr::null_mut()),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(wide.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0) as u16,
        fAnyOperationsAborted: Default::default(),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    let aborted = op.fAnyOperationsAborted; // copy out first (the struct is packed on 32-bit targets)
    if code != 0 || aborted.as_bool() {
        return Err(anyhow!(
            "Windows could not move \"{}\" to the Recycle Bin (code 0x{:X}). Is it open in another program?",
            plain,
            code
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn move_to_recycle_bin(_path: &Path) -> anyhow::Result<()> {
    Err(anyhow::anyhow!("The Recycle Bin is only available on Windows"))
}
