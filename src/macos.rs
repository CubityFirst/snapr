//! macOS specifics: the Screen Recording permission, the capture overlay's
//! window level and the notch, a Dock icon while the main window is open,
//! the clipboard's images, and the allocator's large-allocation cache.

use std::collections::HashSet;
use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSApplication, NSApplicationActivationOptions,
    NSApplicationActivationPolicy, NSRunningApplication, NSView, NSWindow, NSWindowAnimationBehavior,
    NSPasteboard, NSPasteboardTypePNG, NSWindowCollectionBehavior, NSWorkspace,
};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSNumber, NSString};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *mut c_void;
}

/// The ids of the ordinary app windows on screen, for snapping to. macOS
/// also lists the menu bar, the Dock and other apps' invisible full-screen
/// windows (window managers, menu bar tools), which sit on higher layers or
/// are fully transparent; snapping found those first, everywhere.
pub fn normal_windows() -> HashSet<u32> {
    const ON_SCREEN_ONLY: u32 = 1 << 0;
    const EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
    // SAFETY: a Copy function, so the CFArray (an NSArray of NSDictionary,
    // toll-free bridged) is ours to release.
    let windows = unsafe {
        Retained::from_raw(
            CGWindowListCopyWindowInfo(ON_SCREEN_ONLY | EXCLUDE_DESKTOP_ELEMENTS, 0)
                .cast::<NSArray<NSDictionary<NSString, AnyObject>>>(),
        )
    };
    let Some(windows) = windows else {
        return HashSet::new();
    };
    let number = |window: &NSDictionary<NSString, AnyObject>, key: &str| {
        window
            .objectForKey(&NSString::from_str(key))
            .and_then(|v| v.downcast::<NSNumber>().ok())
    };
    windows
        .iter()
        .filter(|w| number(w, "kCGWindowLayer").is_some_and(|l| l.intValue() == 0))
        .filter(|w| number(w, "kCGWindowAlpha").is_none_or(|a| a.doubleValue() > 0.0))
        .filter_map(|w| number(&w, "kCGWindowNumber").map(|n| n.unsignedIntValue()))
        .collect()
}

/// A titled, ordinary app window on screen (as `normal_windows` counts
/// them), from `titled_windows`.
pub struct ListedWindow {
    pub id: u32,
    /// Its frame in points: x, y, width, height.
    pub frame: [f64; 4],
}

/// The titled ordinary windows on screen, topmost first, from one copy of
/// the window list. (xcap copies the whole list again for every property
/// asked of a window, which made listing them take tens of milliseconds.)
pub fn titled_windows() -> Vec<ListedWindow> {
    const ON_SCREEN_ONLY: u32 = 1 << 0;
    const EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
    // SAFETY: as in `normal_windows`.
    let windows = unsafe {
        Retained::from_raw(
            CGWindowListCopyWindowInfo(ON_SCREEN_ONLY | EXCLUDE_DESKTOP_ELEMENTS, 0)
                .cast::<NSArray<NSDictionary<NSString, AnyObject>>>(),
        )
    };
    let Some(windows) = windows else {
        return Vec::new();
    };
    let get = |dict: &NSDictionary<NSString, AnyObject>, key: &str| dict.objectForKey(&NSString::from_str(key));
    let number = |dict: &NSDictionary<NSString, AnyObject>, key: &str| {
        get(dict, key).and_then(|v| v.downcast::<NSNumber>().ok())
    };
    windows
        .iter()
        .filter(|w| number(w, "kCGWindowLayer").is_some_and(|l| l.intValue() == 0))
        .filter(|w| number(w, "kCGWindowAlpha").is_none_or(|a| a.doubleValue() > 0.0))
        .filter(|w| {
            get(w, "kCGWindowName")
                .and_then(|v| v.downcast::<NSString>().ok())
                .is_some_and(|t| !t.to_string().trim().is_empty())
        })
        .filter_map(|w| {
            let bounds = get(&w, "kCGWindowBounds")?
                .downcast::<NSDictionary>()
                .ok()?;
            // SAFETY: kCGWindowBounds maps strings to numbers.
            let bounds: &NSDictionary<NSString, AnyObject> = unsafe { &*(&*bounds as *const NSDictionary).cast() };
            let frame = ["X", "Y", "Width", "Height"].map(|k| number(bounds, k).map(|n| n.doubleValue()));
            Some(ListedWindow {
                id: number(&w, "kCGWindowNumber")?.unsignedIntValue(),
                frame: [frame[0]?, frame[1]?, frame[2]?, frame[3]?],
            })
        })
        .collect()
}

/// What to do when snapr can't see the screen. (Paths are written with `>`,
/// as Apple does: egui's font has no arrows.)
pub const SCREEN_RECORDING_OFF: &str = "snapr can't see the screen: turn it on under System \
    Settings > Privacy & Security > Screen & System Audio Recording, then restart snapr";

/// What to do when snapr can't watch the keyboard for hotkeys. macOS 27
/// renamed Accessibility; the pane's link is unchanged.
pub const ACCESSIBILITY_OFF: &str = "global hotkeys need snapr turned on under System Settings \
    > Privacy & Security > Device Control and Data Access (Accessibility before macOS 27), \
    then snapr restarted";

/// A permission snapr is missing, as the settings window explains it.
pub struct MissingPermission {
    /// What doesn't work without it.
    pub title: &'static str,
    /// Where it's turned on.
    pub steps: &'static str,
    /// The System Settings pane it's in.
    pub pane: &'static str,
}

/// The missing permission `msg` reports, if it's one.
pub fn missing_permission(msg: &str) -> Option<MissingPermission> {
    if msg.ends_with(SCREEN_RECORDING_OFF) {
        Some(MissingPermission {
            title: "snapr can't see the screen",
            steps: "Turn snapr on under System Settings > Privacy & Security > Screen & System \
                Audio Recording, then restart snapr.",
            pane: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
        })
    } else if msg.ends_with(ACCESSIBILITY_OFF) {
        Some(MissingPermission {
            title: "Global hotkeys are off",
            steps: "Turn snapr on under System Settings > Privacy & Security > Device Control and \
                Data Access (Accessibility before macOS 27), then restart snapr.",
            pane: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        })
    } else {
        None
    }
}

/// Whether snapr may capture the screen. Without the permission macOS hands
/// back blank pictures rather than an error.
pub fn screen_recording_allowed() -> bool {
    // SAFETY: no arguments; safe from any thread.
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Has macOS ask for the Screen Recording permission if snapr doesn't have
/// it. macOS only asks the first time; after that it lists snapr, off, in
/// System Settings.
pub fn ask_for_screen_recording() {
    if !screen_recording_allowed() {
        // SAFETY: as above.
        unsafe { CGRequestScreenCaptureAccess() };
    }
}

/// Puts the capture overlay above the menu bar and Dock (the floating level
/// winit's always-on-top gives is below them), on whichever Space is
/// showing, full-screen apps' included.
pub fn cover_everything(window: &Window) {
    /// NSScreenSaverWindowLevel.
    const LEVEL: isize = 1000;
    if let Some(ns_window) = ns_window(window) {
        ns_window.setLevel(LEVEL);
        ns_window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary,
        );
        // Not macOS's zoom as it appears: scaled, the dimmed frozen screen
        // doubles up with the real one showing through. `fade_in` fades it
        // in where it is instead. Not quite 0: macOS doesn't count a fully
        // transparent window as on screen, and the first frame waits for it.
        ns_window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        ns_window.setAlphaValue(0.01);
        // Said outright, so the mouse (and the crosshair) stays with it while
        // it's still faint, rather than going through to the window below.
        ns_window.setIgnoresMouseEvents(false);
    }
}

/// Fades in an overlay `cover_everything` set up, once it's shown.
pub fn fade_in(window: &Window) {
    if let Some(ns_window) = ns_window(window) {
        NSAnimationContext::beginGrouping();
        NSAnimationContext::currentContext().setDuration(0.15);
        ns_window.animator().setAlphaValue(1.0);
        NSAnimationContext::endGrouping();
    }
}

/// Makes a window too faint to see until `show_drawn`, but still the one that
/// gets clicks on it. Not quite clear: see `cover_everything`.
pub fn hide_until_drawn(window: &Window) {
    if let Some(ns_window) = ns_window(window) {
        ns_window.setAlphaValue(0.01);
        ns_window.setIgnoresMouseEvents(false);
    }
}

/// Shows a window `hide_until_drawn` hid, now that something's drawn on it.
pub fn show_drawn(window: &Window) {
    if let Some(ns_window) = ns_window(window) {
        ns_window.setAlphaValue(1.0);
    }
}

/// How far down from the top of `window`'s screen things are clear of the
/// camera notch, in points; 0 on screens without one.
pub fn top_inset(window: &Window) -> f32 {
    let Some(screen) = ns_window(window).and_then(|w| w.screen()) else {
        return 0.0;
    };
    // macOS 12 brought safe areas, and the notch with them.
    if !screen.respondsToSelector(sel!(safeAreaInsets)) {
        return 0.0;
    }
    screen.safeAreaInsets().top as f32
}

/// The AppKit window behind one of winit's.
fn ns_window(window: &Window) -> Option<Retained<NSWindow>> {
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else {
        return None;
    };
    // SAFETY: winit's view, made on this (the main) thread, alive while
    // `window` is.
    let view: &NSView = unsafe { h.ns_view.cast().as_ref() };
    view.window()
}

/// The app in front, unless it's snapr: where the focus goes back to once a
/// capture closes. Focusing the overlay makes snapr the active app, and with
/// one of its windows still open macOS would leave snapr in front.
pub fn other_app_in_front() -> Option<Retained<NSRunningApplication>> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    (app.processIdentifier() != std::process::id() as i32).then_some(app)
}

/// Makes `app` the active app again.
pub fn give_focus_to(app: &NSRunningApplication) {
    #[allow(deprecated)]
    app.activateWithOptions(NSApplicationActivationOptions::empty());
}

/// Shows snapr in the Dock and the app switcher (while the main window is
/// open), or keeps it to the menu bar.
pub fn show_in_dock(show: bool) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let policy = if show {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    };
    app.setActivationPolicy(policy);
    if show {
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
}

/// Puts `png` (an encoded PNG) on the clipboard, replacing what's there.
/// Any thread; the caller drains the autorelease pool.
pub fn copy_png(png: &[u8]) -> Result<(), String> {
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    // SAFETY: an AppKit constant, always set.
    let png_type = unsafe { NSPasteboardTypePNG };
    if pasteboard.setData_forType(Some(&NSData::with_bytes(png)), png_type) {
        Ok(())
    } else {
        Err("failed to copy to clipboard".into())
    }
}

/// The image on the clipboard as PNG data, if there is one: what
/// `copy_png` puts there. arboard only reads TIFF.
pub fn clipboard_image() -> Option<image::RgbaImage> {
    let png = objc2::rc::autoreleasepool(|_| {
        // SAFETY: an AppKit constant, always set.
        let png_type = unsafe { NSPasteboardTypePNG };
        NSPasteboard::generalPasteboard().dataForType(png_type).map(|d| d.to_vec())
    })?;
    image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .ok()
        .map(|i| i.to_rgba8())
}

/// The environment variable that turns libmalloc's cache of freed large
/// allocations on or off.
const LARGE_CACHE: &str = "MallocLargeCache";

/// Starts snapr over (the same process, by `exec`) with libmalloc's cache of
/// freed large allocations off, unless the variable is set already.
///
/// With it on, a buffer of several MB grown by reallocating (an encoder's
/// output, say) is kept, dirty, once freed, and isn't reused: measured on
/// macOS 27, each full-screen 4K capture added ~43 MB to snapr for good,
/// over 1 GB after 20, and `malloc_zone_pressure_relief` gave none of it
/// back. With it off the same 20 captures left snapr where it started. The
/// variable is read once, as the process starts, hence the restart; this
/// runs first thing in `main`, before any other thread. snapr.app sets it
/// in its Info.plist (`LSEnvironment`), so this is only for the bare binary
/// or a launch that skipped Launch Services. Children (the updater's
/// relaunch) inherit it.
pub fn without_large_cache() {
    use std::os::unix::process::CommandExt;
    if std::env::var_os(LARGE_CACHE).is_some() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut args = std::env::args_os();
    let mut command = std::process::Command::new(exe);
    if let Some(arg0) = args.next() {
        command.arg0(arg0);
    }
    // Only returns if it failed; snapr carries on with the cache then.
    let e = command.args(args).env(LARGE_CACHE, "0").exec();
    eprintln!("couldn't restart with {LARGE_CACHE}=0: {e}");
}
