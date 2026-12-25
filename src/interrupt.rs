//! Ctrl+C while `snapr upload` runs. It would end snapr on the spot, with
//! uploads half done and links not printed yet, so it's noted here instead
//! for the uploads to stop by themselves. A second one still ends it on the
//! spot.

use std::sync::atomic::{AtomicI32, Ordering};

/// The signal (or on Windows, the event) that came, or -1.
static CAME: AtomicI32 = AtomicI32::new(-1);

/// Whether snapr has been told to stop, since [`watch`].
pub fn came() -> bool {
    CAME.load(Ordering::Relaxed) != -1
}

#[cfg(windows)]
mod os {
    use super::*;
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
    use windows_sys::core::BOOL;

    unsafe extern "system" fn note(event: u32) -> BOOL {
        let first = matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT)
            && CAME.swap(event as i32, Ordering::Relaxed) == -1;
        // Otherwise it's left to Windows, which ends snapr.
        first.into()
    }

    pub fn watch() {
        // SAFETY: `note` only touches an atomic, so it may run on any thread.
        unsafe { SetConsoleCtrlHandler(Some(note), 1) };
    }

    pub fn end() -> ! {
        // STATUS_CONTROL_C_EXIT, as without a handler.
        std::process::exit(0xC000_013A_u32 as i32);
    }
}

#[cfg(unix)]
mod os {
    use super::*;
    use std::ffi::c_int;

    // The same on Linux and macOS.
    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;
    const SIG_DFL: usize = 0;
    const SIG_IGN: usize = 1;

    unsafe extern "C" {
        fn signal(signal: c_int, handler: usize) -> usize;
        fn raise(signal: c_int) -> c_int;
    }

    extern "C" fn note(came: c_int) {
        CAME.store(came, Ordering::Relaxed);
        // SAFETY: `signal` may be called from a handler.
        unsafe { signal(came, SIG_DFL) };
    }

    pub fn watch() {
        let handler: extern "C" fn(c_int) = note;
        for s in [SIGINT, SIGTERM] {
            // SAFETY: `note` only does what a handler may.
            unsafe {
                // Left ignored if it was, as `nohup` and a script's `&` do.
                if signal(s, handler as usize) == SIG_IGN {
                    signal(s, SIG_IGN);
                }
            }
        }
    }

    pub fn end() -> ! {
        let came = CAME.load(Ordering::Relaxed);
        // By the signal itself, so a script running snapr stops as well.
        // SAFETY: plain calls; the default handler ends snapr.
        unsafe {
            signal(came, SIG_DFL);
            raise(came);
        }
        std::process::exit(128 + came);
    }
}

/// Starts noting Ctrl+C (and on Linux and macOS, being told to end).
pub fn watch() {
    os::watch();
}

/// Ends snapr as what came would have.
pub fn end() -> ! {
    os::end();
}
