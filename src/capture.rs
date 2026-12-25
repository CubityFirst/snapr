use image::RgbaImage;

/// An integer rectangle in global (virtual desktop) physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn from_points(a: (f64, f64), b: (f64, f64)) -> Self {
        let (x0, x1) = (a.0.min(b.0).floor() as i32, a.0.max(b.0).ceil() as i32);
        let (y0, y1) = (a.1.min(b.1).floor() as i32, a.1.max(b.1).ceil() as i32);
        Self {
            x: x0,
            y: y0,
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
        }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w as i32
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h as i32
    }

    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x as f64
            && y >= self.y as f64
            && x < self.right() as f64
            && y < self.bottom() as f64
    }

    /// The smallest rectangle containing both.
    pub fn union(&self, other: &Rect) -> Rect {
        let (x0, y0) = (self.x.min(other.x), self.y.min(other.y));
        let (x1, y1) = (
            self.right().max(other.right()),
            self.bottom().max(other.bottom()),
        );
        Rect {
            x: x0,
            y: y0,
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
        }
    }

    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        (x1 > x0 && y1 > y0).then(|| Rect {
            x: x0,
            y: y0,
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
        })
    }
}

/// A frozen frame of one monitor.
pub struct Shot {
    pub image: RgbaImage,
    /// Best guess of the monitor's top-left corner in physical pixels, used to
    /// match it to the windowing system's monitor list.
    pub pos: (i32, i32),
}

/// A shot together with the global rectangle its overlay window covers.
pub struct PlacedShot<'a> {
    pub image: &'a RgbaImage,
    pub rect: Rect,
}

/// Draws the mouse pointer, if it's showing, into `image`, whose top-left
/// corner is at `origin` (global physical pixels). Only Windows can tell.
fn draw_cursor(cursors: &mut crate::cursor::Cursors, image: &mut RgbaImage, origin: (i32, i32)) {
    if let Some((at, cursor)) = cursors.current() {
        let (w, h) = image.dimensions();
        crate::cursor::blend(image, w, h, cursor, (at.0 - origin.0, at.1 - origin.1));
    }
}

/// Every monitor, with the mouse pointer drawn in if `cursor`.
pub fn capture_all(cursor: bool) -> Result<Vec<Shot>, xcap::XCapError> {
    Ok(capture_placed(cursor)?.into_iter().map(|(shot, _)| shot).collect())
}

/// `capture_all`, with where each shot is in the global space (see
/// `untangle`).
fn capture_placed(cursor: bool) -> Result<Vec<(Shot, Rect)>, xcap::XCapError> {
    // wlroots compositors copy their outputs to us themselves, pointer and
    // all, and place them as the overlays are placed.
    #[cfg(target_os = "linux")]
    if let Some(outputs) = crate::wayland::screenshot(cursor) {
        let shots = outputs
            .into_iter()
            .filter_map(|(output, f)| {
                let shot = Shot {
                    image: RgbaImage::from_raw(f.width, f.height, f.raw)?,
                    pos: output.at,
                };
                Some((shot, output.rect))
            })
            .collect();
        return Ok(shots);
    }
    let mut shots = capture_monitors()?;
    if cursor {
        let mut cursors = crate::cursor::Cursors::new();
        for (shot, _) in &mut shots {
            draw_cursor(&mut cursors, &mut shot.image, shot.pos);
        }
    }
    let monitors: Vec<_> = shots
        .iter()
        .map(|(s, scale)| {
            let (w, h) = s.image.dimensions();
            (Rect { x: s.pos.0, y: s.pos.1, w, h }, *scale)
        })
        .collect();
    Ok(shots.into_iter().map(|(s, _)| s).zip(untangle(&monitors)).collect())
}

/// Where each of `monitors` is and its size, as the platform places windows:
/// in physical pixels, or points on macOS.
pub fn monitor_bounds(monitors: &[xcap::Monitor]) -> Vec<Result<Rect, xcap::XCapError>> {
    // xcap divides them by the desktop's scale on X11, where everything's in
    // pixels, and rounds down, so multiplying again doesn't undo it.
    #[cfg(target_os = "linux")]
    let x11 = if crate::portal::wayland() {
        Vec::new()
    } else {
        crate::x11::Screen::connect()
            .inspect_err(|e| eprintln!("can't ask X11 where the monitors are: {e}"))
            .map_or_else(|_| Vec::new(), |screen| screen.monitors_by_output())
    };
    monitors
        .iter()
        .map(|m| {
            #[cfg(target_os = "linux")]
            if let Some(rect) = on_output(&x11, m.id()?) {
                return Ok(rect);
            }
            Ok(Rect { x: m.x()?, y: m.y()?, w: m.width()?, h: m.height()? })
        })
        .collect()
}

/// The monitor on `output`, of those X11 gives.
#[cfg(target_os = "linux")]
fn on_output(monitors: &[(Vec<u32>, Rect)], output: u32) -> Option<Rect> {
    monitors.iter().find(|(outputs, _)| outputs.contains(&output)).map(|(_, rect)| *rect)
}

/// Each monitor's picture, and its scale.
fn capture_monitors() -> Result<Vec<(Shot, f64)>, xcap::XCapError> {
    #[cfg(windows)]
    let hdr = crate::hdr::displays();
    let monitors = xcap::Monitor::all()?;
    monitors
        .iter()
        .zip(monitor_bounds(&monitors))
        .map(|(m, bounds)| {
            let bounds = bounds?;
            #[cfg(windows)]
            let image = monitor_image(m, &hdr)?;
            #[cfg(not(windows))]
            let image = monitor_image(m)?;
            // macOS reports monitor positions in points rather than pixels.
            let scale = if cfg!(target_os = "macos") {
                m.scale_factor()?
            } else {
                1.0
            };
            let pos = (
                (bounds.x as f32 * scale).round() as i32,
                (bounds.y as f32 * scale).round() as i32,
            );
            Ok((Shot { image, pos }, scale as f64))
        })
        .collect()
}

/// One monitor's picture. On Windows, displays in HDR mode (`hdr`, from
/// `hdr::displays`) are captured in full range and mapped to SDR.
#[cfg(windows)]
fn monitor_image(m: &xcap::Monitor, hdr: &[crate::hdr::HdrDisplay]) -> Result<RgbaImage, xcap::XCapError> {
    let at = (m.x()?, m.y()?);
    match hdr.iter().find(|d| (d.rect.x, d.rect.y) == at) {
        Some(d) => d.capture().or_else(|e| {
            eprintln!("{e}; capturing it as SDR");
            m.capture_image()
        }),
        None => m.capture_image(),
    }
}

#[cfg(not(windows))]
fn monitor_image(m: &xcap::Monitor) -> Result<RgbaImage, xcap::XCapError> {
    m.capture_image()
}

/// One monitor's picture, with the mouse pointer drawn in if `cursor`.
fn grab_monitor(m: &xcap::Monitor, cursor: bool) -> Result<RgbaImage, String> {
    #[cfg(windows)]
    let mut image = monitor_image(m, &crate::hdr::displays()).map_err(failure)?;
    #[cfg(not(windows))]
    let mut image = monitor_image(m).map_err(failure)?;
    if cursor && let Some(Ok(at)) = monitor_bounds(std::slice::from_ref(m)).pop() {
        draw_cursor(&mut crate::cursor::Cursors::new(), &mut image, (at.x, at.y));
    }
    Ok(image)
}

/// The mouse position in global physical pixels, where the platform makes
/// it cheap to ask (Windows). Elsewhere it's learned from the first move.
pub fn cursor_position() -> Option<(f64, f64)> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut p = POINT { x: 0, y: 0 };
        // SAFETY: writes into a valid POINT.
        if unsafe { GetCursorPos(&mut p) } != 0 {
            return Some((p.x as f64, p.y as f64));
        }
    }
    None
}

/// Which of xcap's windows are ordinary app windows. On macOS that leaves
/// out the menu bar, the Dock and invisible full-screen windows; elsewhere
/// xcap only lists ordinary ones.
struct OrdinaryWindows(Option<std::collections::HashSet<u32>>);

fn ordinary_windows() -> OrdinaryWindows {
    #[cfg(target_os = "macos")]
    return OrdinaryWindows(Some(crate::macos::normal_windows()));
    #[cfg(not(target_os = "macos"))]
    OrdinaryWindows(None)
}

impl OrdinaryWindows {
    fn is_ordinary(&self, window: &xcap::Window) -> bool {
        self.0
            .as_ref()
            .is_none_or(|ids| window.id().is_ok_and(|id| ids.contains(&id)))
    }
}

/// The visible windows' ids and frames (global physical pixels), topmost
/// first, for snapping the region to a window. Must be called before our
/// overlays open.
/// `own` are snapr's windows to include (the main window, pins): on Windows
/// xcap leaves out the calling process's windows.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn window_rects(own: &[&winit::window::Window]) -> Vec<(u32, Rect)> {
    #[cfg(target_os = "macos")]
    return macos_window_rects();
    #[cfg(not(target_os = "macos"))]
    xcap_window_rects(own)
}

#[cfg(not(target_os = "macos"))]
#[cfg_attr(not(windows), allow(unused_variables))]
fn xcap_window_rects(own: &[&winit::window::Window]) -> Vec<(u32, Rect)> {
    let Ok(windows) = xcap::Window::all() else {
        return Vec::new();
    };
    let ordinary = ordinary_windows();
    let others = windows
        .into_iter()
        .filter(|w| !w.is_minimized().unwrap_or(true))
        .filter(|w| ordinary.is_ordinary(w))
        // Untitled windows are mostly invisible helpers and overlays.
        .filter(|w| w.title().is_ok_and(|t| !t.trim().is_empty()))
        .filter_map(|w| {
            let rect = Rect {
                x: w.x().ok()?,
                y: w.y().ok()?,
                w: w.width().ok()?,
                h: w.height().ok()?,
            };
            // macOS gives frames in points. `capture_all` places each monitor
            // at its point position times its scale, so a frame scales the
            // same way.
            #[cfg(target_os = "macos")]
            let rect = {
                let s = w.current_monitor().ok()?.scale_factor().ok()?;
                Rect {
                    x: (rect.x as f32 * s).round() as i32,
                    y: (rect.y as f32 * s).round() as i32,
                    w: (rect.w as f32 * s).round() as u32,
                    h: (rect.h as f32 * s).round() as u32,
                }
            };
            Some((w.id().ok()?, rect))
        });
    #[cfg(windows)]
    let others = win32_windows::with_own(others.collect(), own);
    others.filter(|(_, r)| r.w >= 8 && r.h >= 8).collect()
}

/// `window_rects` from one pass over the window list. Frames are in points,
/// scaled like `capture_all` places monitors: by the scale of the monitor
/// under the window's centre (else one it overlaps, else the main one), as
/// xcap picks it, and moved with that monitor where `untangle` moves it.
#[cfg(target_os = "macos")]
fn macos_window_rects() -> Vec<(u32, Rect)> {
    let monitors: Vec<([f64; 4], f32, bool)> = xcap::Monitor::all()
        .unwrap_or_default()
        .iter()
        .filter_map(|m| {
            let frame = [m.x().ok()? as f64, m.y().ok()? as f64, m.width().ok()? as f64, m.height().ok()? as f64];
            Some((frame, m.scale_factor().ok()?, m.is_primary().unwrap_or(false)))
        })
        .collect();
    // Each monitor as `capture_monitors` places it, and how far `untangle`
    // moves it from there.
    let placed: Vec<(Rect, f64)> = monitors
        .iter()
        .map(|&([x, y, w, h], s, _)| {
            let px = |v: f64| (v as f32 * s).round();
            let rect = Rect { x: px(x) as i32, y: px(y) as i32, w: px(w) as u32, h: px(h) as u32 };
            (rect, s as f64)
        })
        .collect();
    let moved: Vec<(i32, i32)> = placed
        .iter()
        .zip(untangle(&placed))
        .map(|((from, _), to)| (to.x - from.x, to.y - from.y))
        .collect();
    let contains = |[x, y, w, h]: [f64; 4], (px, py): (f64, f64)| px >= x && px < x + w && py >= y && py < y + h;
    let overlaps = |[x, y, w, h]: [f64; 4], [ox, oy, ow, oh]: [f64; 4]| {
        x < ox + ow && ox < x + w && y < oy + oh && oy < y + h
    };
    crate::macos::titled_windows()
        .into_iter()
        .filter_map(|w| {
            let [x, y, width, height] = w.frame;
            let centre = (x + width / 2.0, y + height / 2.0);
            let i = monitors
                .iter()
                .position(|(m, ..)| contains(*m, centre) || overlaps(*m, w.frame))
                .or_else(|| monitors.iter().position(|(.., primary)| *primary))?;
            let (s, (dx, dy)) = (monitors[i].1, moved[i]);
            let rect = Rect {
                x: (x as i32 as f32 * s).round() as i32 + dx,
                y: (y as i32 as f32 * s).round() as i32 + dy,
                w: (width as u32 as f32 * s).round() as u32,
                h: (height as u32 as f32 * s).round() as u32,
            };
            Some((w.id, rect))
        })
        .filter(|(_, r)| r.w >= 8 && r.h >= 8)
        .collect()
}

/// One window's own pixels, as if nothing covered it. `None` if it's gone or
/// can't be captured (on Windows, snapr's own).
pub fn window_image(id: u32) -> Option<RgbaImage> {
    let window = xcap::Window::all()
        .ok()?
        .into_iter()
        .find(|w| w.id().is_ok_and(|i| i == id))?;
    window.capture_image().ok()
}

#[cfg(windows)]
mod win32_windows {
    use std::collections::HashMap;

    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GW_HWNDNEXT, GetTopWindow, GetWindow, IsIconic, IsWindowVisible,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::Rect;

    /// `others` (xcap's windows, by id) and `own`, in z-order, topmost first.
    pub fn with_own(
        others: Vec<(u32, Rect)>,
        own: &[&winit::window::Window],
    ) -> impl Iterator<Item = (u32, Rect)> {
        let mut by_id: HashMap<u32, Rect> = others.iter().copied().collect();
        by_id.extend(own.iter().filter_map(|w| {
            let RawWindowHandle::Win32(h) = w.window_handle().ok()?.as_raw() else {
                return None;
            };
            let hwnd = h.hwnd.get() as HWND;
            Some((hwnd as usize as u32, frame(hwnd)?))
        }));
        let mut ordered = Vec::with_capacity(by_id.len());
        // SAFETY: walks the top-level windows; a null handle ends it.
        let mut hwnd = unsafe { GetTopWindow(std::ptr::null_mut()) };
        while !hwnd.is_null() {
            // xcap's ids are its handles, cut to 32 bits.
            if let Some(r) = by_id.remove(&(hwnd as usize as u32)) {
                ordered.push((hwnd as usize as u32, r));
            }
            // SAFETY: as above.
            hwnd = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        }
        ordered.into_iter()
    }

    /// The window's frame as xcap measures others' (without the invisible
    /// resize borders), if it's showing.
    fn frame(hwnd: HWND) -> Option<Rect> {
        let mut cloaked = 0u32;
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: `hwnd` is a live window of ours; the out-pointers are valid
        // and sized as given.
        let showing = unsafe {
            IsWindowVisible(hwnd) != 0
                && IsIconic(hwnd) == 0
                && (DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&raw mut cloaked).cast(), 4) != 0
                    || cloaked == 0)
                && DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                    (&raw mut r).cast(),
                    size_of::<RECT>() as u32,
                ) == 0
        };
        (showing && r.right > r.left && r.bottom > r.top).then(|| Rect {
            x: r.left,
            y: r.top,
            w: (r.right - r.left) as u32,
            h: (r.bottom - r.top) as u32,
        })
    }
}

/// Process name (e.g. `chrome`) and title of the focused window. Must be
/// called before our overlay windows take focus.
pub fn foreground_window() -> (Option<String>, Option<String>) {
    // xcap only sees XWayland's windows; wlroots compositors say which of
    // all of them is focused (its app id stands in for the process).
    #[cfg(target_os = "linux")]
    if let Some(focused) = crate::wayland::active_window() {
        return (focused.app_id, focused.title);
    }
    focused_window().map_or((None, None), |w| names(&w))
}

/// The focused window, as xcap sees it: not snapr's own on Windows.
fn focused_window() -> Option<xcap::Window> {
    xcap::Window::all()
        .ok()?
        .into_iter()
        .find(|w| w.is_focused().unwrap_or(false))
}

/// The focused window's id, for `Target::Window`.
pub fn active_window() -> Option<u32> {
    focused_window()?.id().ok()
}

/// A window's process name and title, for naming.
fn names(window: &xcap::Window) -> (Option<String>, Option<String>) {
    let by_pid = window.pid().ok().and_then(process_name);
    let process = by_pid
        .or_else(|| window.app_name().ok())
        .filter(|n| !n.is_empty());
    let title = window.title().ok().filter(|t| !t.is_empty());
    (process, title)
}

#[cfg(windows)]
fn process_name(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: the handle is checked and closed, and `buf`/`len` describe a valid buffer.
    let ok = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        ok != 0
    };
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    ok.then(|| {
        std::path::Path::new(&path)
            .file_stem()?
            .to_str()
            .map(str::to_owned)
    })
    .flatten()
}

#[cfg(target_os = "linux")]
fn process_name(pid: u32) -> Option<String> {
    Some(
        std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()?
            .trim()
            .to_owned(),
    )
}

/// macOS: xcap's app name is already the owning process's name.
#[cfg(not(any(windows, target_os = "linux")))]
fn process_name(_pid: u32) -> Option<String> {
    None
}

/// What to capture without picking a region on the frozen screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The same region as the last screenshot.
    Region(Rect),
    /// One window, by its xcap id.
    Window(u32),
    /// One monitor, by its xcap id.
    Display(u32),
    /// The monitor the focused window is on, as it is when it's captured
    /// (see `active_display`).
    ActiveDisplay,
    /// Every monitor, stitched together.
    Everything,
}

/// An app's window, for the capture menu.
#[derive(Debug, Clone)]
pub struct WindowInfo {
    pub id: u32,
    pub app: String,
    pub title: String,
}

/// A monitor, for the capture menu.
#[derive(Debug, Clone)]
pub struct DisplayInfo {
    pub id: u32,
    pub name: String,
    pub rect: Rect,
    pub primary: bool,
}

/// Other apps' visible windows, topmost first.
pub fn windows() -> Vec<WindowInfo> {
    let Ok(windows) = xcap::Window::all() else {
        return Vec::new();
    };
    let me = std::process::id();
    let ordinary = ordinary_windows();
    windows
        .into_iter()
        .filter(|w| !w.is_minimized().unwrap_or(true))
        .filter(|w| ordinary.is_ordinary(w))
        .filter(|w| w.pid().is_ok_and(|p| p != me))
        .filter(|w| w.width().unwrap_or(0) >= 8 && w.height().unwrap_or(0) >= 8)
        .filter_map(|w| {
            let title = w.title().ok().filter(|t| !t.trim().is_empty())?;
            let app = w
                .pid()
                .ok()
                .and_then(process_name)
                .or_else(|| w.app_name().ok())
                .unwrap_or_default();
            Some(WindowInfo {
                id: w.id().ok()?,
                app,
                title,
            })
        })
        .collect()
}

/// The monitors, left to right.
pub fn displays() -> Vec<DisplayInfo> {
    let Ok(monitors) = xcap::Monitor::all() else {
        return Vec::new();
    };
    let mut list: Vec<_> = monitors
        .iter()
        .zip(monitor_bounds(&monitors))
        .filter_map(|(m, rect)| {
            let name = m
                .friendly_name()
                .ok()
                .filter(|n| !n.trim().is_empty())
                .or_else(|| m.name().ok())
                .unwrap_or_default();
            Some(DisplayInfo {
                id: m.id().ok()?,
                name,
                rect: rect.ok()?,
                primary: m.is_primary().unwrap_or(false),
            })
        })
        .collect();
    list.sort_by_key(|d| (d.rect.x, d.rect.y));
    list
}

/// Why capturing the screen failed with `e`, as the user is told: on
/// Wayland without the desktop's permission, what to do about it, since
/// xcap's own error then is about the last thing it tried.
pub fn failure(e: impl std::fmt::Display) -> String {
    #[cfg(target_os = "linux")]
    if crate::portal::screenshots_blocked() {
        return crate::portal::SCREENSHOTS_OFF.into();
    }
    format!("screen capture failed: {e}")
}

/// Captures `target` straight away, with the naming details of what was
/// captured (process and title), and the mouse pointer drawn in if `cursor`.
pub fn grab(target: &Target, cursor: bool) -> Result<(RgbaImage, Option<String>, Option<String>), String> {
    #[cfg(target_os = "macos")]
    if !crate::macos::screen_recording_allowed() {
        return Err(crate::macos::SCREEN_RECORDING_OFF.into());
    }
    match target {
        Target::Window(id) => {
            let window = xcap::Window::all()
                .map_err(failure)?
                .into_iter()
                .find(|w| w.id().is_ok_and(|i| i == *id))
                .ok_or("that window has closed")?;
            let mut image = window.capture_image().map_err(failure)?;
            if cursor && let (Ok(x), Ok(y)) = (window.x(), window.y()) {
                draw_cursor(&mut crate::cursor::Cursors::new(), &mut image, (x, y));
            }
            let process = window
                .pid()
                .ok()
                .and_then(process_name)
                .or_else(|| window.app_name().ok())
                .filter(|n| !n.is_empty());
            let title = window.title().ok().filter(|t| !t.is_empty());
            Ok((image, process, title))
        }
        Target::Display(id) => {
            let monitor = xcap::Monitor::all()
                .map_err(failure)?
                .into_iter()
                .find(|m| m.id().is_ok_and(|i| i == *id))
                .ok_or("that display is no longer connected")?;
            let image = grab_monitor(&monitor, cursor)?;
            let (process, title) = foreground_window();
            Ok((image, process, title))
        }
        Target::ActiveDisplay => active_display(cursor),
        Target::Region(_) | Target::Everything => {
            let (process, title) = foreground_window();
            let shots = capture_placed(cursor).map_err(failure)?;
            let placed: Vec<_> = shots
                .iter()
                .map(|(s, rect)| PlacedShot { image: &s.image, rect: *rect })
                .collect();
            let region = match target {
                Target::Region(r) => *r,
                _ => placed
                    .iter()
                    .map(|s| s.rect)
                    .reduce(|a, b| a.union(&b))
                    .ok_or("no monitors found")?,
            };
            let image = crop(&placed, region).ok_or("that region is off the screen")?;
            Ok((image, process, title))
        }
    }
}

/// The monitor the focused window is on, with that window's naming details.
/// Where there's no telling (nothing focused, snapr's own window on Windows,
/// GNOME and KDE on Wayland), the one under the mouse pointer (Windows),
/// else the primary one.
fn active_display(cursor: bool) -> Result<(RgbaImage, Option<String>, Option<String>), String> {
    // wlroots compositors say which output the focused window is on, and
    // copy just that one.
    #[cfg(target_os = "linux")]
    let wayland = crate::wayland::active_window();
    #[cfg(target_os = "linux")]
    if let Some(focused) = &wayland
        && let Some((_, frame)) = crate::wayland::screenshot_output(focused.output.as_deref(), cursor)
    {
        let image = RgbaImage::from_raw(frame.width, frame.height, frame.raw)
            .ok_or("the compositor's picture was the wrong size")?;
        return Ok((image, focused.app_id.clone(), focused.title.clone()));
    }
    let monitors = xcap::Monitor::all().map_err(failure)?;
    let displays: Vec<DisplayInfo> = monitors
        .iter()
        .zip(monitor_bounds(&monitors))
        .filter_map(|(m, rect)| {
            Some(DisplayInfo {
                id: m.id().ok()?,
                name: m.name().unwrap_or_default(),
                rect: rect.ok()?,
                primary: m.is_primary().unwrap_or(false),
            })
        })
        .collect();
    let window = focused_window();
    let (process, title) = window.as_ref().map_or((None, None), names);
    let on = window.as_ref().and_then(|w| {
        // On X11 xcap compares the window with monitors divided by the scale
        // (see `monitor_bounds`), and takes one's left edge for its top.
        #[cfg(target_os = "linux")]
        if !crate::portal::wayland() {
            let frame = Rect { x: w.x().ok()?, y: w.y().ok()?, w: w.width().ok()?, h: w.height().ok()? };
            return most_on(&displays, frame);
        }
        w.current_monitor().ok()?.id().ok()
    });
    // The compositor named the output, but couldn't copy it.
    #[cfg(target_os = "linux")]
    let (on, process, title) = match wayland {
        Some(f) => (
            on.or_else(|| displays.iter().find(|d| f.output.as_ref() == Some(&d.name)).map(|d| d.id)),
            f.app_id,
            f.title,
        ),
        None => (on, process, title),
    };
    let id = pick_display(&displays, on, cursor_position()).ok_or("no displays found")?;
    let monitor = monitors
        .iter()
        .find(|m| m.id().is_ok_and(|i| i == id))
        .ok_or("that display is no longer connected")?;
    Ok((grab_monitor(monitor, cursor)?, process, title))
}

/// The display that most of `window` is on, if any of it is on one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn most_on(displays: &[DisplayInfo], window: Rect) -> Option<u32> {
    let shown = |d: &DisplayInfo| d.rect.intersect(&window).map_or(0, |r| r.w as u64 * r.h as u64);
    let most = displays.iter().filter(|d| shown(d) > 0).max_by_key(|d| shown(d))?;
    Some(most.id)
}

/// Which of `displays` is the active one: `focused` (the focused window's),
/// else the one under `pointer`, else the primary one, else the first.
fn pick_display(displays: &[DisplayInfo], focused: Option<u32>, pointer: Option<(f64, f64)>) -> Option<u32> {
    let focused = focused.filter(|id| displays.iter().any(|d| d.id == *id));
    focused
        .or_else(|| {
            let p = pointer?;
            displays.iter().find(|d| d.rect.contains(p)).map(|d| d.id)
        })
        .or_else(|| displays.iter().find(|d| d.primary).map(|d| d.id))
        .or_else(|| displays.first().map(|d| d.id))
}

/// Where each monitor is in the global space the screenshot is cut from,
/// given where the platform places it (`monitors`: its rect, from winit or
/// the compositor, and its scale). macOS and Wayland put a monitor at its
/// logical position times its own scale but give it its full size in pixels,
/// so with mixed scales they overlap, and a region on one would take the
/// other's pixels. Then each axis is laid out again from the logical layout,
/// every stretch of it as many pixels as its densest monitor needs, so
/// monitors keep their order and neighbours and no longer overlap (lower
/// scale ones may leave a gap). Where nothing overlaps, they're as given.
pub fn untangle(monitors: &[(Rect, f64)]) -> Vec<Rect> {
    let overlapping = monitors
        .iter()
        .enumerate()
        .any(|(i, (a, _))| monitors[i + 1..].iter().any(|(b, _)| a.intersect(b).is_some()));
    if !overlapping {
        return monitors.iter().map(|(r, _)| *r).collect();
    }
    let max_scale = monitors.iter().map(|(_, s)| *s).fold(1.0, f64::max);
    // Each monitor's logical (start, length) along one axis, and its scale.
    let axis = |get: fn(&Rect) -> (i32, u32)| -> Vec<i32> {
        let spans: Vec<(f64, f64, f64)> = monitors
            .iter()
            .map(|(r, s)| {
                let s = s.max(f64::MIN_POSITIVE);
                let (at, len) = get(r);
                (at as f64 / s, len as f64 / s, s)
            })
            .collect();
        let mut stops: Vec<f64> = spans.iter().flat_map(|&(a, l, _)| [a, a + l]).chain([0.0]).collect();
        stops.sort_by(f64::total_cmp);
        stops.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
        // Pixels for each stretch between stops: at the scale of the
        // densest monitor across it (or of any, between monitors).
        let pixels: Vec<i32> = stops
            .windows(2)
            .map(|w| {
                let scale = spans
                    .iter()
                    .filter(|&&(a, l, _)| a <= w[0] + 1e-9 && a + l >= w[1] - 1e-9)
                    .map(|&(.., s)| s)
                    .reduce(f64::max)
                    .unwrap_or(max_scale);
                ((w[1] - w[0]) * scale - 1e-6).ceil() as i32
            })
            .collect();
        // Logical 0 stays at pixel 0, so the main monitor doesn't move.
        let zero = stops.iter().position(|s| s.abs() < 1e-9).expect("0 is a stop");
        let mut at = vec![0; stops.len()];
        for i in zero + 1..stops.len() {
            at[i] = at[i - 1] + pixels[i - 1];
        }
        for i in (0..zero).rev() {
            at[i] = at[i + 1] - pixels[i];
        }
        spans
            .iter()
            .map(|&(a, ..)| {
                let i = stops.iter().position(|s| (s - a).abs() < 1e-9).expect("a stop");
                at[i]
            })
            .collect()
    };
    let xs = axis(|r| (r.x, r.w));
    let ys = axis(|r| (r.y, r.h));
    monitors
        .iter()
        .zip(xs.into_iter().zip(ys))
        .map(|((r, _), (x, y))| Rect { x, y, ..*r })
        .collect()
}

/// winit's monitors as `untangle` takes them.
pub fn winit_monitors(monitors: impl IntoIterator<Item = winit::monitor::MonitorHandle>) -> Vec<(Rect, f64)> {
    monitors
        .into_iter()
        .map(|m| {
            let (p, s) = (m.position(), m.size());
            (Rect { x: p.x, y: p.y, w: s.width, h: s.height }, m.scale_factor())
        })
        .collect()
}

/// `rect`, in the global space `untangle` makes of `monitors`, where the
/// platform places windows: moved back as the monitor its centre is on (else
/// the nearest) was moved. Unchanged where `untangle` moves nothing.
pub fn to_platform(monitors: &[(Rect, f64)], rect: Rect) -> Rect {
    let untangled = untangle(monitors);
    let centre = (rect.x as f64 + rect.w as f64 / 2.0, rect.y as f64 + rect.h as f64 / 2.0);
    let away = |r: &Rect| {
        let dx = (r.x as f64 - centre.0).max(centre.0 - r.right() as f64).max(0.0);
        let dy = (r.y as f64 - centre.1).max(centre.1 - r.bottom() as f64).max(0.0);
        dx * dx + dy * dy
    };
    let Some(i) = (0..untangled.len()).min_by(|&a, &b| away(&untangled[a]).total_cmp(&away(&untangled[b]))) else {
        return rect;
    };
    let (from, to) = (monitors[i].0, untangled[i]);
    Rect {
        x: rect.x + from.x - to.x,
        y: rect.y + from.y - to.y,
        ..rect
    }
}

/// Builds the final screenshot for `region`, stitching together every monitor
/// it overlaps. Areas not covered by any monitor are left transparent.
pub fn crop(shots: &[PlacedShot], region: Rect) -> Option<RgbaImage> {
    if region.w == 0 || region.h == 0 {
        return None;
    }
    let mut out = RgbaImage::new(region.w, region.h);
    let mut any = false;
    for shot in shots {
        let Some(inter) = region.intersect(&shot.rect) else {
            continue;
        };
        any = true;
        let (iw, ih) = shot.image.dimensions();
        // Overlay windows normally match the capture 1:1, but scale in case
        // the platform gave us a differently sized window.
        let sx = iw as f64 / shot.rect.w as f64;
        let sy = ih as f64 / shot.rect.h as f64;
        for gy in inter.y..inter.bottom() {
            let src_y = (((gy - shot.rect.y) as f64 * sy) as u32).min(ih - 1);
            for gx in inter.x..inter.right() {
                let src_x = (((gx - shot.rect.x) as f64 * sx) as u32).min(iw - 1);
                let px = *shot.image.get_pixel(src_x, src_y);
                out.put_pixel((gx - region.x) as u32, (gy - region.y) as u32, px);
            }
        }
    }
    any.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn crop_stitches_across_monitors() {
        let left = RgbaImage::from_pixel(10, 10, Rgba([255, 0, 0, 255]));
        let right = RgbaImage::from_pixel(10, 10, Rgba([0, 0, 255, 255]));
        let shots = [
            PlacedShot {
                image: &left,
                rect: Rect {
                    x: 0,
                    y: 0,
                    w: 10,
                    h: 10,
                },
            },
            PlacedShot {
                image: &right,
                rect: Rect {
                    x: 10,
                    y: 0,
                    w: 10,
                    h: 10,
                },
            },
        ];
        let out = crop(&shots, Rect::from_points((8.0, 2.0), (12.0, 4.0))).unwrap();
        assert_eq!(out.dimensions(), (4, 2));
        assert_eq!(out.get_pixel(1, 0), &Rgba([255, 0, 0, 255]));
        assert_eq!(out.get_pixel(2, 1), &Rgba([0, 0, 255, 255]));
    }

    #[test]
    fn a_window_is_on_the_display_with_most_of_it() {
        let display = |id, x, y, w, h| DisplayInfo {
            id,
            name: String::new(),
            rect: Rect { x, y, w, h },
            primary: id == 1,
        };
        // One beside the main one, further right than it is tall, and one below.
        let displays = [
            display(1, 0, 0, 2560, 1440),
            display(2, 2560, 0, 1920, 1080),
            display(3, 0, 1440, 1920, 1080),
        ];
        let window = |x, y| Rect { x, y, w: 800, h: 600 };
        assert_eq!(most_on(&displays, window(100, 100)), Some(1));
        assert_eq!(most_on(&displays, window(2700, 100)), Some(2));
        assert_eq!(most_on(&displays, window(2300, 100)), Some(2));
        assert_eq!(most_on(&displays, window(2000, 100)), Some(1));
        assert_eq!(most_on(&displays, window(100, 1300)), Some(3));
        assert_eq!(most_on(&displays, window(9000, 0)), None);
    }

    /// On an X server with a scale set (`Xft.dpi`), monitors are where
    /// xrandr has them, and the active one is the focused window's, if one
    /// is focused: `cargo test x11_ -- --ignored`.
    #[test]
    #[ignore]
    #[cfg(target_os = "linux")]
    fn x11_places_scaled_monitors_in_pixels() {
        assert!(!crate::portal::wayland(), "needs an X11 session");
        let by_place = |mut rects: Vec<Rect>| {
            rects.sort_by_key(|r| (r.x, r.y));
            rects
        };
        let monitors = by_place(crate::x11::Screen::connect().unwrap().monitors());
        println!("{monitors:?} at {}", xcap::Monitor::all().unwrap()[0].scale_factor().unwrap());
        assert_eq!(by_place(displays().iter().map(|d| d.rect).collect()), monitors);
        let shots = capture_placed(false).unwrap();
        assert_eq!(by_place(shots.iter().map(|(_, rect)| *rect).collect()), monitors);
        if let Some(w) = focused_window() {
            let frame = Rect { x: w.x().unwrap(), y: w.y().unwrap(), w: w.width().unwrap(), h: w.height().unwrap() };
            let on = monitors.iter().max_by_key(|m| m.intersect(&frame).map_or(0, |r| r.w * r.h)).unwrap();
            println!("focused: {frame:?}, on {on:?}");
            let (image, ..) = active_display(false).unwrap();
            let shot = shots.iter().find(|(_, rect)| rect == on).unwrap();
            assert!(image == shot.0.image, "another display's picture");
        }
    }

    #[test]
    fn active_display_is_the_focused_windows_then_the_pointers_then_the_primary() {
        let display = |id, x, primary| DisplayInfo {
            id,
            name: String::new(),
            rect: Rect { x, y: 0, w: 100, h: 100 },
            primary,
        };
        let displays = [display(1, 0, false), display(2, 100, true), display(3, 200, false)];
        assert_eq!(pick_display(&displays, Some(3), Some((150.0, 50.0))), Some(3));
        assert_eq!(pick_display(&displays, None, Some((50.0, 50.0))), Some(1));
        // A display that's gone, and a pointer off every display.
        assert_eq!(pick_display(&displays, Some(9), Some((-5.0, 50.0))), Some(2));
        assert_eq!(pick_display(&displays[..1], None, None), Some(1));
        assert_eq!(pick_display(&[], Some(1), None), None);
    }

    /// A 4K monitor at scale 2 with a 1080p one at scale 1 to its right, as
    /// macOS and Wayland place them: the second starts at the first's
    /// logical width (1920), inside the first's 3840 pixels.
    #[test]
    fn mixed_scales_are_untangled_side_by_side() {
        let rect = |x, y, w, h| Rect { x, y, w, h };
        let placed = untangle(&[(rect(0, 0, 3840, 2160), 2.0), (rect(1920, 0, 1920, 1080), 1.0)]);
        assert_eq!(placed, [rect(0, 0, 3840, 2160), rect(3840, 0, 1920, 1080)]);
        assert!(placed[0].intersect(&placed[1]).is_none());

        // A region in the right half of the 4K monitor is all its own, and
        // one over the seam takes each monitor's pixels on its side.
        let big = RgbaImage::from_pixel(3840, 2160, Rgba([255, 0, 0, 255]));
        let small = RgbaImage::from_pixel(1920, 1080, Rgba([0, 0, 255, 255]));
        let shots = [
            PlacedShot { image: &big, rect: placed[0] },
            PlacedShot { image: &small, rect: placed[1] },
        ];
        let inside = crop(&shots, rect(2000, 100, 1800, 200)).unwrap();
        assert!(inside.pixels().all(|p| *p == Rgba([255, 0, 0, 255])));
        let seam = crop(&shots, rect(3830, 0, 20, 10)).unwrap();
        assert_eq!(seam.get_pixel(9, 5), &Rgba([255, 0, 0, 255]));
        assert_eq!(seam.get_pixel(10, 5), &Rgba([0, 0, 255, 255]));
    }

    #[test]
    fn mixed_scales_are_untangled_stacked_and_on_three_monitors() {
        let rect = |x, y, w, h| Rect { x, y, w, h };
        // A scale 1 monitor below a scale 2 one (logically at y 1080).
        let placed = untangle(&[(rect(0, 0, 3840, 2160), 2.0), (rect(0, 1080, 1920, 1080), 1.0)]);
        assert_eq!(placed, [rect(0, 0, 3840, 2160), rect(0, 2160, 1920, 1080)]);
        // Scale 1 monitors on both sides of a scale 2 one: the one on the
        // left (which didn't overlap anything) stays put.
        let placed = untangle(&[
            (rect(-1920, 0, 1920, 1080), 1.0),
            (rect(0, 0, 2880, 1800), 2.0),
            (rect(1440, 0, 1920, 1080), 1.0),
        ]);
        assert_eq!(placed, [rect(-1920, 0, 1920, 1080), rect(0, 0, 2880, 1800), rect(2880, 0, 1920, 1080)]);
        for (i, a) in placed.iter().enumerate() {
            assert!(placed[i + 1..].iter().all(|b| a.intersect(b).is_none()));
        }
    }

    /// Monitors that don't overlap (one scale, or Windows' and X11's own
    /// pixel layout) are left exactly where the platform put them.
    #[test]
    fn monitors_that_dont_overlap_stay_put() {
        let rect = |x, y, w, h| Rect { x, y, w, h };
        let same_scale = [(rect(0, 0, 2880, 1800), 2.0), (rect(2880, -200, 3840, 2160), 2.0)];
        assert_eq!(untangle(&same_scale), [same_scale[0].0, same_scale[1].0]);
        let windows = [(rect(0, 0, 3840, 2160), 1.5), (rect(3840, 0, 1920, 1080), 1.0)];
        assert_eq!(untangle(&windows), [windows[0].0, windows[1].0]);
        // Overlapping, but at one scale (mirrored displays): as they were.
        let mirrored = [(rect(0, 0, 2880, 1800), 2.0), (rect(0, 0, 2880, 1800), 2.0), (rect(2880, 0, 200, 100), 2.0)];
        assert_eq!(untangle(&mirrored), mirrored.map(|(r, _)| r));
        let ones = [(rect(0, 0, 1920, 1080), 1.0), (rect(1000, 0, 1920, 1080), 1.0)];
        assert_eq!(untangle(&ones), ones.map(|(r, _)| r));
        assert_eq!(to_platform(&windows, rect(4000, 10, 50, 50)), rect(4000, 10, 50, 50));
    }

    /// A window placed at a selection goes where winit puts that spot.
    #[test]
    fn selections_go_back_to_the_platforms_place() {
        let rect = |x, y, w, h| Rect { x, y, w, h };
        let monitors = [(rect(0, 0, 3840, 2160), 2.0), (rect(1920, 0, 1920, 1080), 1.0)];
        // On the scale 1 monitor (untangled to x 3840): back by 1920.
        assert_eq!(to_platform(&monitors, rect(3900, 100, 200, 100)), rect(1980, 100, 200, 100));
        // On the scale 2 one, which didn't move.
        assert_eq!(to_platform(&monitors, rect(3000, 100, 200, 100)), rect(3000, 100, 200, 100));
        assert_eq!(to_platform(&[], rect(5, 5, 5, 5)), rect(5, 5, 5, 5));
    }

    #[test]
    fn crop_outside_monitors_is_none() {
        let img = RgbaImage::new(10, 10);
        let shots = [PlacedShot {
            image: &img,
            rect: Rect {
                x: 0,
                y: 0,
                w: 10,
                h: 10,
            },
        }];
        assert!(
            crop(
                &shots,
                Rect {
                    x: 50,
                    y: 50,
                    w: 5,
                    h: 5
                }
            )
            .is_none()
        );
    }
}
