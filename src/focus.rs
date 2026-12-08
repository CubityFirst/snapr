//! Bringing a window to the front.

use winit::window::Window;

/// Brings `window` to the front with the keyboard focus, if it's showing.
///
/// On Windows, winit's `focus_window` first taps a synthetic Left Alt to get
/// past the foreground lock. Other apps' keyboard hooks can't tell it from a
/// real press, so one bound to a lone Alt went off (Hex starts dictating).
/// snapr doesn't need it: Windows already lets it come to the front after a
/// click on its tray icon or its hotkey, and a second snapr passes its own
/// say on (`tray::signal_running_instance`).
pub fn focus(window: &Window) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, SetForegroundWindow,
        };
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        if window.is_visible() == Some(false) || window.is_minimized() == Some(true) {
            return;
        }
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(h) = handle.as_raw()
        {
            let hwnd = h.hwnd.get() as _;
            // SAFETY: a window of ours, alive for the call.
            unsafe {
                if GetForegroundWindow() != hwnd {
                    SetForegroundWindow(hwnd);
                }
            }
        }
    }
    #[cfg(not(windows))]
    window.focus_window();
}
