//! Small helpers for calling the Windows API.

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HWND};
use windows_sys::Win32::System::Registry::{HKEY, RRF_RT_REG_DWORD, RegGetValueW};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

/// The window's handle.
pub fn hwnd(window: &Window) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as _),
        _ => None,
    }
}

/// `s` as NUL-terminated UTF-16.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// The DWORD `value` under `root\key` in the registry, if there is one.
pub fn registry_dword(root: HKEY, key: &str, value: &str) -> Option<u32> {
    let (key, value) = (wide(key), wide(value));
    let mut dword = 0u32;
    let mut len = 4u32;
    // SAFETY: the strings are NUL-terminated and outlive the call; `len` is
    // the size of `dword` in bytes.
    let err = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut dword).cast(),
            &mut len,
        )
    };
    (err == ERROR_SUCCESS).then_some(dword)
}
