//! Hands memory back to the system once snapr has sat in the tray for a
//! while.
//!
//! Nearly all snapr holds between captures is the graphics device and its
//! driver, kept so the capture view opens quickly. Windows counts every page
//! of that snapr has touched as its own (Task Manager's figure, about 50 MB)
//! until something asks for them back, which with memory to spare is never.
//! Trimming moves them to the standby list: they stay in RAM, so a capture
//! takes back the ones it needs without reading anything from disk (some
//! 7,000 more page faults, a few milliseconds), and Task Manager shows about
//! 1 MB. The memory set aside for snapr (its commit) stays the same.

use std::time::Duration;

/// How long snapr sits with nothing open and nothing happening before
/// trimming.
pub const AFTER: Duration = Duration::from_secs(10);

/// Whether `trim` does anything here.
pub const WORKS: bool = cfg!(any(windows, all(target_os = "linux", target_env = "gnu")));

/// Lets the pages snapr isn't using go.
#[cfg(windows)]
pub fn trim() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    // `HeapCompact` on the process's heaps as well was tried: it gave back
    // nothing, before or after captures.
    // SAFETY: -1 for both sizes empties the working set of the process the
    // handle is for, this one.
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
}

/// Gives back what glibc's allocator keeps of the memory freed since, to
/// reuse: a capture's image buffers smaller than 32 MB, say.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn trim() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }
    // SAFETY: takes no pointers, and locks the allocator itself.
    unsafe { malloc_trim(0) };
}

#[cfg(not(any(windows, all(target_os = "linux", target_env = "gnu"))))]
pub fn trim() {}
