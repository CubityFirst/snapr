// No console window for release builds on Windows; snapr lives in the tray.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod about;
mod annotate;
mod app_id;
mod atomic;
#[cfg(any(windows, target_os = "linux"))]
mod autostart;
mod audio;
mod capture;
mod cli;
#[cfg(target_os = "linux")]
mod clipboard_holder;
mod clipboard_upload;
mod color_names;
mod combine;
mod cursor;
mod decode;
mod destination_picker;
mod destinations_ui;
#[cfg(windows)]
mod dxgi;
mod encode;
#[cfg(windows)]
mod explorer_menu;
mod failmark;
mod file_check;
mod focus;
mod fonts;
mod gallery;
mod gpu;
#[cfg(windows)]
mod hdr;
mod history;
mod hotkey;
mod icons;
#[cfg(windows)]
mod install;
mod interrupt;
mod keys;
mod locale;
#[cfg(target_os = "macos")]
mod macos;
mod main_window;
mod markup;
#[cfg(windows)]
mod mf;
mod naming;
#[cfg(windows)]
mod nvidia;
mod output;
mod overlay;
mod pin;
mod policy;
mod player;
mod pomf;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(test)]
mod preview;
mod qr;
mod record;
mod record_ui;
mod recording_lock;
mod redact_picture;
mod remembered;
mod secrets;
mod session;
mod settings;
mod settings_search;
mod settings_ui;
mod setup;
#[cfg(windows)]
mod shortcut;
mod side_by_side;
mod sound;
mod stats;
mod stats_ui;
mod theme;
mod thumbnail;
mod thumbnail_cache;
mod thumbnail_loader;
mod toast;
mod toolbar;
mod touch;
mod tools;
mod transfer;
mod tray;
mod trim;
mod update;
mod upload;
mod upload_queue;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::annotate::{Style, Tool};
use crate::gallery::Gallery;
use crate::hotkey::GlobalHotkey;
use crate::main_window::{Action, MainWindow, Page};
use crate::output::Output;
use crate::pin::{Pin, Place};
use crate::session::{Outcome, Purpose, Session};
use crate::settings::{Loaded, RecordFormat, Settings, ToolAction, ToolHotkey, TrayClick, Upload};
use crate::settings_ui::Form;
use crate::settings_ui::Test;
#[cfg(windows)]
use crate::shortcut::Shortcut;
use crate::sound::Sound;
use crate::toast::Toast;
use crate::tray::{Tray, TrayAction};

#[derive(Debug)]
enum UserEvent {
    Hotkey,
    RecordHotkey,
    /// A screen recording was written (or failed), with its id.
    RecordingDone(u64, Result<Option<record::Recorded>, String>, naming::Context),
    Tray(TrayAction),
    /// Something happened to a screenshot (saved, copied, uploaded, failed).
    Output(output::Event),
    /// An upload destination's test finished.
    UploadTest(String, Result<String, String>),
    /// The image redaction tool's picture was looked for.
    RedactImage(redact_picture::Looked),
    /// A thumbnail finished loading for the main window.
    ThumbnailReady,
    /// Deleting an uploaded copy finished (destination name, result).
    RemoteDeleted(PathBuf, String, Result<(), String>),
    /// A saved screenshot's corner preview was decoded.
    /// `None` for a file without a picture, which gets an icon.
    /// A corner preview's picture was decoded; with the destinations its
    /// uploads failed at.
    ToastReady(PathBuf, Option<egui::ColorImage>, Vec<String>),
    /// Mouse input for the corner preview, when it's an X11 window.
    #[cfg(target_os = "linux")]
    ToastX11(x11::X11Event),
    /// The desktop's dark style was read, or changed (Linux).
    #[cfg(target_os = "linux")]
    DesktopStyleChanged,
    /// Mouse input for the recording bar, when it's an X11 window.
    #[cfg(target_os = "linux")]
    RecordingX11(x11::X11Event),
    /// A region was read for QR codes: their text, and a preview of it.
    QrScanned(Vec<String>, egui::ColorImage),
    /// A tool's global hotkey was pressed.
    ToolHotkey(ToolAction),
    /// The Draw on the screen hotkey was pressed: these keys, which it
    /// lasts as long as they're held.
    DrawHotkey(String),
    /// Images from Recent were stitched together (how many, the result).
    Combined(usize, Result<image::RgbaImage, String>),
    /// An image file to pin to the screen was read.
    PinLoaded(PathBuf, Result<image::RgbaImage, String>),
    /// Time for the automatic check for updates.
    UpdateDue,
    /// Checking for or installing an update got further.
    Update(update::Status),
    /// Files to upload from File Explorer's "Upload with Snapr".
    #[cfg(windows)]
    UploadFiles(Vec<PathBuf>),
    /// The graphics device snapr started opening is open, or couldn't be.
    #[cfg(windows)]
    GpuOpened,
    /// The desktop couldn't bind the hotkeys (Wayland binds them later).
    HotkeyProblem(String),
    /// The keys the desktop has bound to the hotkeys changed.
    HotkeyKeysChanged,
    /// The desktop answered snapr's request to take screenshots.
    #[cfg(target_os = "linux")]
    ScreenshotsAllowed(Result<(), String>),
}

/// A global hotkey, or why it's unavailable.
struct Hotkeys(Result<GlobalHotkey, String>);

impl Hotkeys {
    /// A hotkey that sends `event` (made fresh each time) when pressed.
    /// `id` and `description` name it to the desktop (see `GlobalHotkey::new`).
    fn new(
        proxy: EventLoopProxy<UserEvent>,
        id: &str,
        description: &str,
        event: impl Fn() -> UserEvent + Send + 'static,
    ) -> Self {
        let proxy = Mutex::new(proxy);
        Self(GlobalHotkey::new(id, description, Box::new(move || {
            let _ = proxy.lock().unwrap().send_event(event());
        })))
    }

    fn set(&mut self, spec: &str) -> Result<(), String> {
        self.0.as_mut().map_err(|e| e.clone())?.set(spec)
    }

    /// Like `set`, but an empty spec removes the hotkey, everywhere: the
    /// capture and record hotkeys, which can be turned off.
    fn set_optional(&mut self, spec: &str) -> Result<(), String> {
        if spec.trim().is_empty() {
            self.clear();
            return Ok(());
        }
        self.set(spec)
    }

    /// Like `set`, but an empty spec is no hotkey, or where the desktop
    /// picks the keys lets it ask for some: a tool hotkey, which is turned
    /// off by removing it.
    fn set_or_offer(&mut self, spec: &str) -> Result<(), String> {
        let h = self.0.as_mut().map_err(|e| e.clone())?;
        if spec.trim().is_empty() {
            if hotkey::desktop_picks_keys() {
                return h.offer();
            }
            h.clear();
            return Ok(());
        }
        h.set(spec)
    }

    /// Unregisters the hotkey and waits until it's free for another.
    fn clear(&mut self) {
        if let Ok(h) = &mut self.0 {
            h.clear();
        }
    }

    fn is_registered(&self) -> bool {
        self.0.as_ref().is_ok_and(|h| h.current().is_some())
    }
}

/// A capture started from the main window.
#[derive(Debug, Clone, Copy)]
enum Start {
    /// Pick a region (or pixel) on the frozen screen.
    Pick(Purpose),
    /// Take this straight away.
    Grab(capture::Target),
}

/// A recording in progress and its border and buttons.
struct ActiveRecording {
    /// Tells its `RecordingDone` from an earlier (restarted) one's.
    id: u64,
    recording: record::Recording,
    ui: Option<record_ui::RecordingUi>,
    /// The selection it was started from, and its naming, for Restart.
    selection: capture::Rect,
    context: naming::Context,
}

struct App {
    proxy: EventLoopProxy<UserEvent>,
    settings: Settings,
    /// `--once` or `--record`: one capture, then quit.
    once: bool,
    /// `--record`: that capture is a recording.
    once_record: bool,
    /// `--monitor`: that capture is this, taken straight away.
    once_grab: Option<capture::Target>,
    gpu: gpu::Held,
    hotkeys: Option<Hotkeys>,
    record_hotkeys: Option<Hotkeys>,
    /// The tools' hotkeys (none with `--once`).
    tool_hotkeys: Vec<Hotkeys>,
    /// The hotkeys that couldn't be registered, by id (see
    /// `GlobalHotkey::new`), and why: e.g. another app has their keys.
    hotkey_failures: Vec<(String, String)>,
    /// The global hotkeys are let go of while Settings records a new key
    /// combination, so it can be one of theirs (see `pause_hotkeys`).
    hotkeys_paused: bool,
    /// The screen recording in progress.
    recording: Option<ActiveRecording>,
    /// Stopped recordings, by id, whose files aren't done yet. Quitting drops
    /// them, which waits for that.
    finishing: Vec<(u64, record::Recording)>,
    /// Saved ones `recording_done` hasn't seen, to add to Recent on quitting.
    untold: record::Untold,
    /// Held while recording (all along with `--record`), so `snapr --record`
    /// can stop it (see `recording_lock`).
    recording_lock: Option<std::fs::File>,
    tray: Option<Tray>,
    /// How far the uploads have got, as last shown on the tray icon.
    tray_progress: Option<tray::Progress>,
    /// Whether the tray's Record item last said Stop.
    tray_recording: bool,
    output: Output,
    /// Open captures. Pressing the hotkey during a capture stacks a new one
    /// on top (so the overlay itself can be captured); the last is active.
    sessions: Vec<Session>,
    /// Annotation colour and size, remembered between captures.
    style: Style,
    /// Pixels across the magnifier (its zoom), remembered between captures.
    magnifier: u32,
    /// Both of those (and the text tool's font) as last saved, for the next
    /// run.
    remembered: remembered::Remembered,
    /// The saved font, looked up among the installed fonts at the first
    /// capture rather than holding up the start.
    font_pending: Option<String>,
    main_window: Option<MainWindow>,
    /// The preview in the corner of the screen after a capture.
    toast: Option<Toast>,
    /// Images pinned to the screen.
    pins: Vec<Pin>,
    /// Drawing on the screen (the Draw on the screen tool).
    markup: Option<markup::Markup>,
    /// Its tool, colours and thicknesses, kept from one use to the next.
    pens: markup::Pens,
    /// How many windows of each kind drawn on the GPU were open when last
    /// counted, to notice one closing (see `free_gpu_of_closed_windows`).
    gpu_windows: [usize; 6],
    /// When snapr last handled an event. Its memory is trimmed and its GPU
    /// device let go of a while after this, if it's `idle` by then: work
    /// that goes on with no window open (an update downloading, a recording
    /// being finished, a capture saved without a preview) ends with one.
    last_event: Instant,
    /// Trimmed since `last_event`.
    trimmed: bool,
    /// The latest upload's screenshot and link, for a preview that's still
    /// being decoded when the upload finishes.
    last_upload: Option<(PathBuf, String)>,
    /// Files whose corner preview waits until their uploads finish, so it
    /// can carry the link: with the preview already made (recordings), or
    /// `None` to decode it then.
    toast_after_upload: HashMap<PathBuf, Option<egui::ColorImage>>,
    /// The image redaction tool's picture.
    redact_picture: redact_picture::RedactPicture,
    /// A capture started from the main window, delayed until it's hidden.
    capture_at: Option<(Instant, Start)>,
    /// A recording of this region, started once the capture overlay that
    /// chose it is off the screen.
    record_at: Option<(Instant, capture::Rect, naming::Context)>,
    /// Show the main window again once the capture it started is over.
    restore_main_window: bool,
    /// The app that was in front when the capture started, to give the
    /// focus back to once it's over.
    #[cfg(target_os = "macos")]
    focus_back: Option<objc2::rc::Retained<objc2_app_kit::NSRunningApplication>>,
    /// Chime when the next copy-to-clipboard finishes (copies from the
    /// Recent page; a capture already played the shutter).
    chime_on_copy: bool,
    /// Shown in the settings page, e.g. a startup error.
    status: Option<(String, bool)>,
    last_capture: Option<PathBuf>,
    /// The last screenshot's region, for capturing it again.
    last_region: Option<capture::Rect>,
    open_settings_on_start: bool,
    /// Open the window on Recent rather than Settings: snapr was just moved.
    open_recent_on_start: bool,
    /// What's been captured and which tools were used, for the Stats page.
    stats: stats::Stats,
    /// Where checking for and installing updates is up to.
    update: update::Status,
    /// Start the program again once the event loop exits (to run an update).
    restart: bool,
    /// Start this copy of the program once the event loop exits, with its
    /// window on Settings if true: snapr's been moved to the Programs folder.
    #[cfg(windows)]
    moved_to: Option<(PathBuf, bool)>,
    /// Files to upload once started, from File Explorer's "Upload with
    /// Snapr" when snapr wasn't running.
    #[cfg(windows)]
    upload_on_start: Vec<PathBuf>,
}

impl App {
    fn start_capture(&mut self, event_loop: &ActiveEventLoop) {
        self.open_session(event_loop, Purpose::Screenshot);
    }

    fn run_tool(&mut self, event_loop: &ActiveEventLoop, action: ToolAction) {
        let purpose = match action {
            ToolAction::PickColor => Purpose::PickColor,
            ToolAction::ScanQr => Purpose::Scan,
            ToolAction::PinRegion => Purpose::Pin,
            // Not while the user is recording a new hotkey.
            _ if self.main_window.as_ref().is_some_and(|w| w.form.recording) => return,
            ToolAction::CaptureDisplay => {
                return self.grab(event_loop, capture::Target::ActiveDisplay);
            }
            ToolAction::CaptureLastRegion => {
                return match self.last_region {
                    Some(r) => self.grab(event_loop, capture::Target::Region(r)),
                    None => self.report(event_loop, "take a region screenshot first".into(), true),
                };
            }
            ToolAction::CaptureWindow => {
                return match capture::active_window() {
                    Some(id) => self.grab(event_loop, capture::Target::Window(id)),
                    None => self.report(event_loop, "no window is focused".into(), true),
                };
            }
            ToolAction::CaptureEverything => {
                return self.grab(event_loop, capture::Target::Everything);
            }
            ToolAction::UploadClipboard => return self.upload_clipboard(event_loop),
            ToolAction::DrawOnScreen => return self.draw_on_screen(event_loop, None),
        };
        self.open_session(event_loop, purpose);
    }

    /// Does what clicking or double-clicking the tray icon is set to.
    fn tray_click(&mut self, event_loop: &ActiveEventLoop, click: TrayClick) {
        match click {
            // `Menu` never gets here: the tray shows the menu itself.
            TrayClick::Open | TrayClick::Menu => self.open_main_window(event_loop, Page::Recent),
            TrayClick::Record => self.toggle_recording(event_loop),
            // Not a second capture on top of one already open (say, from
            // a double-click while it does nothing).
            _ if !self.sessions.is_empty() => {}
            TrayClick::Capture => self.start_capture(event_loop),
            TrayClick::Tool(action) => self.run_tool(event_loop, action),
        }
    }

    /// Lets the screen be drawn on. `by` is the hotkey that asked, if one
    /// did: held to draw, or pressed to start and again to stop.
    fn draw_on_screen(&mut self, event_loop: &ActiveEventLoop, by: Option<livesplit_hotkey::Hotkey>) {
        let toggle = by.is_some() && self.settings.draw_hotkey == settings::DrawHotkey::Toggle;
        if let Some(m) = &mut self.markup {
            if !toggle {
                m.hold(by);
            } else if !m.still_pressed() {
                self.close_markup();
            }
            return;
        }
        // Let go of already (a quick tap): there'd be nothing to draw with.
        if !toggle && by.and_then(hotkey::key_down) == Some(false) {
            return;
        }
        let gpu = match self.gpu.open() {
            Ok(g) => g,
            Err(e) => return self.report(event_loop, e, true),
        };
        // Only X11 repeats a held hotkey, and there its key can be watched;
        // elsewhere each press is a press.
        let (hold, pressed) = if toggle { (None, by.filter(|h| hotkey::key_down(*h).is_some())) } else { (by, None) };
        match markup::Markup::open(event_loop, gpu, hold, pressed, self.pens) {
            Ok(mut m) => {
                m.tool_keys = Arc::new(self.settings.keys.tools.clone());
                self.markup = Some(m);
            }
            Err(e) => self.report(event_loop, e, true),
        }
    }

    /// Takes the drawing off the screen, keeping its pens for next time.
    fn close_markup(&mut self) {
        if let Some(m) = self.markup.take() {
            self.pens = m.pens();
        }
    }

    /// The record hotkey: stops the recording in progress, or picks a region
    /// to start one.
    fn toggle_recording(&mut self, event_loop: &ActiveEventLoop) {
        if self.recording.is_some() {
            return self.recording_action(event_loop, record_ui::Action::Stop);
        }
        // A `snapr --record` is recording (or picking a region to): stop it
        // rather than start another (see `recording_lock`).
        if !self.once
            && self.recording_lock.is_none()
            && matches!(recording_lock::claim(), recording_lock::Claim::Busy)
        {
            if let Err(e) = recording_lock::request_stop() {
                eprintln!("{e}");
            }
            return;
        }
        if self.sessions.is_empty() && self.record_at.is_none() {
            self.open_session(event_loop, Purpose::Record);
        }
    }

    /// A button on the recording bar (or the hotkey, for Stop).
    fn recording_action(&mut self, event_loop: &ActiveEventLoop, action: record_ui::Action) {
        use record_ui::Action;
        let Some(active) = &mut self.recording else {
            return;
        };
        match action {
            Action::TogglePause => {
                let paused = !active.ui.as_ref().is_some_and(|u| u.paused());
                active.recording.set_paused(paused);
                if let (Some(ui), Some(gpu)) = (&mut active.ui, self.gpu.get()) {
                    ui.set_paused(gpu, paused);
                }
            }
            Action::Stop => {
                let mut active = self.recording.take().expect("checked above");
                active.recording.stop();
                self.finishing.push((active.id, active.recording));
                self.set_status("Finishing the recording\u{2026}".into());
            }
            Action::Abort => {
                let mut active = self.recording.take().expect("checked above");
                active.recording.abort();
                self.finishing.push((active.id, active.recording));
            }
            Action::Restart => {
                let mut old = self.recording.take().expect("checked above");
                old.recording.abort();
                drop(old.ui.take());
                self.finishing.push((old.id, old.recording));
                let context = naming::Context {
                    time: chrono::Local::now(),
                    ..old.context
                };
                self.start_recording(event_loop, old.selection, context);
            }
        }
    }

    fn set_status(&mut self, msg: String) {
        println!("{msg}");
        self.status = Some((msg, false));
        if let Some(w) = &mut self.main_window {
            w.form.status = self.status.clone();
            w.window.request_redraw();
        }
    }

    /// Pins only redraw when something happens to them, so after the theme
    /// changes they're asked to.
    fn redraw_pins(&self) {
        for pin in &self.pins {
            pin.window.request_redraw();
        }
    }

    fn start_recording(
        &mut self,
        event_loop: &ActiveEventLoop,
        rect: capture::Rect,
        ctx: naming::Context,
    ) {
        let naming = match self.settings.naming() {
            Ok(n) => n,
            Err(e) => {
                self.report_on(event_loop, e, true, Page::Naming);
                return self.quit_if_once_done(event_loop);
            }
        };
        let out = record::SaveAs {
            naming,
            context: ctx.clone(),
            extension: self.settings.record_format.extension(),
        };
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let proxy = Mutex::new(self.proxy.clone());
        let done_ctx = ctx.clone();
        let done = self.untold.noting(id, move |result| {
            let _ = proxy
                .lock()
                .unwrap()
                .send_event(UserEvent::RecordingDone(id, result, done_ctx));
        });
        match record::Recording::start(
            rect,
            self.settings.record_fps,
            &crate::encode::FfmpegConfig {
                program: self.settings.ffmpeg_path.clone(),
                options: self.settings.ffmpeg.clone(),
            },
            self.settings.record_with_ffmpeg,
            &self.settings.audio_sources(),
            self.settings.record_cursor,
            self.settings.record_hdr,
            self.settings.record_format == RecordFormat::Av1,
            out,
            done,
        ) {
            Ok(recording) => {
                let ui = match self.gpu.open() {
                    Ok(gpu) => {
                        #[cfg(target_os = "linux")]
                        let send_x11 = {
                            let proxy = Mutex::new(self.proxy.clone());
                            move |e| {
                                let _ = proxy.lock().unwrap().send_event(UserEvent::RecordingX11(e));
                            }
                        };
                        record_ui::RecordingUi::open(
                            event_loop,
                            gpu,
                            recording.rect,
                            #[cfg(target_os = "linux")]
                            send_x11,
                        )
                        .inspect_err(|e| eprintln!("recording border: {e}"))
                        .ok()
                    }
                    Err(e) => {
                        eprintln!("recording border: {e}");
                        None
                    }
                };
                self.recording = Some(ActiveRecording {
                    id,
                    recording,
                    ui,
                    selection: rect,
                    context: ctx,
                });
                if self.recording_lock.is_none() {
                    if let recording_lock::Claim::Held(lock) = recording_lock::claim() {
                        self.recording_lock = Some(lock);
                    }
                } else {
                    // Asked before it started, say while the region was
                    // picked: the record hotkey does nothing then either.
                    recording_lock::stop_requested();
                }
                // `--record` has no hotkeys.
                let stop = match self.settings.record_hotkey.trim() {
                    _ if self.once => " \u{2014} stop it on the recording bar, or run snapr --record again".into(),
                    "" => String::new(),
                    hk => format!(" \u{2014} press {hk} to stop"),
                };
                self.set_status(format!("Recording{stop}"));
            }
            Err(e) => {
                self.show_main_window_again();
                self.report_on(event_loop, format!("recording failed: {e}"), true, Page::Recording);
                self.quit_if_once_done(event_loop);
            }
        }
    }

    /// Shows the main window again if a capture started from it hid it.
    fn show_main_window_again(&mut self) {
        if std::mem::take(&mut self.restore_main_window)
            && let Some(w) = &mut self.main_window
        {
            w.gallery.refresh();
            w.window.set_visible(true);
        }
    }

    fn recording_done(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: u64,
        result: Result<Option<record::Recorded>, String>,
        ctx: naming::Context,
    ) {
        self.finishing.retain(|(finishing, _)| *finishing != id);
        self.untold.told(id);
        // Still showing: it couldn't start, or failed partway.
        if self.recording.as_ref().is_some_and(|r| r.id == id) {
            self.recording = None;
        }
        if self.recording.is_none() {
            self.show_main_window_again();
        }
        let (path, first_frame, warning) = match result {
            Ok(Some(r)) => (r.path, r.first_frame, r.warning),
            Ok(None) => return self.set_status("Recording discarded".into()),
            Err(e) => return self.report_on(event_loop, format!("recording failed: {e}"), true, Page::Recording),
        };
        println!("recorded {}", path.display());
        self.play(Sound::Done);
        self.count(|s| s.count(stats::Kind::Recording, chrono::Local::now()));
        self.last_capture = Some(path.clone());
        // Before uploading, so a copied link replaces it, as for screenshots.
        if self.settings.copy_to_clipboard {
            self.output.copy_file(path.clone());
        }
        let uploading = !policy::uploads_disabled() && self.settings.uploads.iter().any(|u| u.enabled);
        // Before its link can come, which adding it again would lose.
        history::add(&path);
        if uploading {
            self.output.upload_file(path.clone(), ctx);
        }
        // The video's fine, so a warning (say, H.264 where AV1 wasn't
        // available) only goes on the status line, without opening the window.
        self.status = Some(match warning {
            Some(w) => {
                eprintln!("recording: {w}");
                (format!("Recording saved to {} \u{2014} {w}", path.display()), true)
            }
            None => (format!("Recording saved to {}", path.display()), false),
        });
        if let Some(w) = &mut self.main_window {
            w.form.status = self.status.clone();
            w.form.last_capture = self.last_capture.clone();
            w.window.request_redraw();
        }
        if let Some(w) = &mut self.main_window {
            w.gallery.add(path.clone());
        }
        if self.settings.show_toast && !self.once {
            let preview = toast::preview_of(first_frame);
            if uploading {
                self.toast_after_upload.insert(path, Some(preview));
            } else {
                self.show_toast(event_loop, path, Some(preview), Vec::new());
            }
        }
    }

    fn open_session(&mut self, event_loop: &ActiveEventLoop, purpose: Purpose) {
        if self.sessions.len() >= MAX_NESTED_CAPTURES {
            return;
        }
        if self.main_window.as_ref().is_some_and(|w| w.form.recording) {
            return; // the user is recording a new hotkey
        }
        #[cfg(target_os = "linux")]
        if self.close_toast_first(Start::Pick(purpose)) {
            return;
        }
        if let Some(e) = self.gpu.error() {
            self.report(event_loop, e.to_string(), true);
            return self.quit_if_once_done(event_loop);
        }
        // Opened again while the screen's grabbed, if it was let go of.
        #[cfg(windows)]
        self.gpu.open_soon();
        let held = &mut self.gpu;
        let gpu = move || {
            // Moved out of the closure, so the device lent is the session's
            // to keep while it's set up.
            let held = held;
            held.open()
        };
        let s = &self.settings;
        // Every capture starts by selecting a region; a nested capture keeps
        // the colour and size of the one below.
        let style = self.sessions.last().map_or(self.style, |s| s.style);
        let magnifier = self.sessions.last().map_or(self.magnifier, |s| s.magnifier);
        // Our own windows a click can take, like any other app's.
        // Before the overlay takes the focus.
        #[cfg(target_os = "macos")]
        let in_front = self.sessions.is_empty().then(macos::other_app_in_front).flatten();
        let snap_to: Vec<&winit::window::Window> = self
            .main_window
            .iter()
            .map(|w| &*w.window)
            .chain(self.pins.iter().map(|p| &*p.window))
            .collect();
        match Session::new(
            event_loop,
            gpu,
            s.annotate && purpose == Purpose::Screenshot,
            s.overlay_fps,
            s.crosshair_info,
            magnifier,
            Tool::Select,
            style,
            &snap_to,
            // A pointer in the frozen screen would get in the way of the tools.
            s.screenshot_cursor && purpose == Purpose::Screenshot,
        ) {
            Ok(mut session) => {
                // Only now, as the screen would be grabbed late if the fonts
                // are still being found (snapr just started).
                if let Some(family) = self.font_pending.take() {
                    self.style.text.font = fonts::find(&family);
                    if self.sessions.is_empty() {
                        session.style.text.font = self.style.text.font;
                    }
                }
                #[cfg(target_os = "macos")]
                if self.sessions.is_empty() {
                    self.focus_back = in_front;
                }
                session.purpose = purpose;
                session.tool_keys = std::sync::Arc::new(self.settings.keys.tools.clone());
                if purpose == Purpose::Screenshot && self.settings.annotate {
                    self.look_for_redact_image();
                    let (image, hint) = self.redact_picture.now(&self.settings);
                    (session.redact_image, session.redact_hint) = (image, hint);
                }
                self.sessions.push(session);
            }
            Err(e) => {
                self.report(event_loop, e, true);
                self.quit_if_once_done(event_loop);
            }
        }
    }

    /// Lets go of the GPU device once snapr has sat in the tray a while
    /// with nothing on the screen (see `gpu::Held::release`); the next
    /// capture or window opens it again. When to check again, if it's to go.
    #[cfg(windows)]
    fn release_gpu_when_idle(&mut self, now: Instant) -> Option<Instant> {
        if !(self.gpu.has_device() && self.idle()) {
            return None;
        }
        let at = self.last_event + RELEASE_GPU_AFTER;
        if now < at {
            return Some(at);
        }
        self.gpu.release();
        // What letting go touched.
        trim::trim();
        self.trimmed = true;
        None
    }

    /// Loads the image redaction tool's picture in the background, if one is
    /// set and it's new or has changed.
    fn look_for_redact_image(&self) {
        let proxy = Mutex::new(self.proxy.clone());
        self.redact_picture.look(&self.settings, move |looked| {
            let _ = proxy.lock().unwrap().send_event(UserEvent::RedactImage(looked));
        });
    }

    fn end_capture(&mut self, event_loop: &ActiveEventLoop, index: usize, outcome: Outcome) {
        if index >= self.sessions.len() {
            return;
        }
        // What leaves nothing of snapr's that needs the focus; the others
        // open a window (results, a pin).
        #[cfg(target_os = "macos")]
        let back_to_app = matches!(outcome, Outcome::Cancel | Outcome::Done { .. } | Outcome::Record(_));
        {
            // Its windows close at the end of this block.
            #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
            let mut session = self.sessions.remove(index);
            // So a compositor animating the overlays closing doesn't put
            // them at the start of the recording.
            #[cfg(target_os = "linux")]
            if let (Outcome::Record(_), Some(gpu)) = (&outcome, self.gpu.get()) {
                session.clear(gpu);
            }
            self.style = session.style;
            self.magnifier = session.magnifier;
            let remembered = remembered::Remembered::new(self.style, self.magnifier);
            if remembered != self.remembered {
                remembered.save();
                self.remembered = remembered;
            }
            match outcome {
                Outcome::Done {
                    image,
                    save_file,
                    rect,
                } => {
                    self.last_region = Some(rect);
                    if let Some(w) = &mut self.main_window {
                        w.last_region = Some(rect);
                    }
                    self.play(Sound::Capture);
                    self.count(|s| s.count(stats::Kind::Screenshot, chrono::Local::now()));
                    self.output.submit(image, session.context, save_file);
                }
                Outcome::Record(rect) => {
                    self.play(Sound::Capture);
                    // The overlay only leaves the screen once the event
                    // loop has handled its windows closing; starting now
                    // would put the frozen screen at the start of the
                    // recording.
                    let at = Instant::now() + Duration::from_millis(50);
                    self.record_at = Some((at, rect, session.context));
                }
                Outcome::Scan(image) => {
                    self.play(Sound::Capture);
                    self.count(|s| s.qr_scans += 1);
                    self.read_qr(image);
                }
                Outcome::Color(rgb) => self.color_picked(event_loop, rgb),
                Outcome::Pin(image, rect) => {
                    self.play(Sound::Capture);
                    let at = winit::dpi::PhysicalPosition::new(rect.x, rect.y);
                    self.pin(event_loop, image, Place::At(at));
                }
                _ => {}
            }
        }
        // Back to the capture underneath, if any.
        if let Some(below) = self.sessions.last_mut() {
            below.resume();
            return;
        }
        // A recording keeps it hidden until it's done, so it isn't in the video.
        if self.recording.is_none() && self.record_at.is_none() {
            self.show_main_window_again();
        }
        #[cfg(target_os = "macos")]
        if let Some(app) = self.focus_back.take()
            && back_to_app
        {
            macos::give_focus_to(&app);
        }
        self.quit_if_once_done(event_loop);
    }

    /// With `--once` or `--record`, quits once there's nothing left to do:
    /// no capture open, and no recording to start or finish.
    fn quit_if_once_done(&mut self, event_loop: &ActiveEventLoop) {
        if self.once && self.sessions.is_empty() && self.record_at.is_none()
            && self.recording.is_none()
            && self.finishing.is_empty()
        {
            // Give the output thread a chance to finish before quitting.
            self.output.flush();
            event_loop.exit();
        }
    }

    fn open_main_window(&mut self, event_loop: &ActiveEventLoop, page: Page) {
        if let Some(w) = &mut self.main_window {
            return w.show_page(page);
        }
        let gpu = match self.gpu.open() {
            Ok(g) => g,
            Err(e) => return eprintln!("can't open the window: {e}"),
        };
        // It may have been turned on or off in the desktop's settings since.
        #[cfg(target_os = "linux")]
        {
            self.settings.start_with_windows = autostart::enabled();
        }
        // Or the shortcut deleted from the desktop.
        #[cfg(windows)]
        {
            self.settings.desktop_shortcut = shortcut::exists(Shortcut::Desktop);
        }
        let mut form = Form::new(&self.settings);
        form.status = self.status.clone();
        form.hotkey_failures = self.hotkey_failures.clone();
        form.last_capture = self.last_capture.clone();
        form.update = self.update.clone();
        let proxy = Mutex::new(self.proxy.clone());
        let wake = Box::new(move || {
            let _ = proxy.lock().unwrap().send_event(UserEvent::ThumbnailReady);
        });
        let gallery = Gallery::new(
            std::path::Path::new(&self.settings.folder),
            self.settings.ffmpeg_path.clone(),
            wake,
        );
        let transfers = self.output.transfers();
        let stats = self.stats.clone();
        match MainWindow::open(
            event_loop,
            gpu,
            page,
            form,
            gallery,
            transfers,
            &self.settings,
            stats,
        ) {
            Ok(mut w) => {
                w.last_region = self.last_region;
                w.tools.pinned = self.pins.len();
                self.main_window = Some(w);
                #[cfg(target_os = "macos")]
                macos::show_in_dock(true);
            }
            Err(e) => eprintln!("{e}"),
        }
    }

    /// Updates the stats, saves them and shows them on the Stats page.
    fn count(&mut self, update: impl FnOnce(&mut stats::Stats)) {
        update(&mut self.stats);
        self.stats.save();
        if let Some(w) = &mut self.main_window {
            w.stats = self.stats.clone();
            if w.page == Page::Stats {
                w.window.request_redraw();
            }
        }
    }

    fn play(&self, sound: Sound) {
        if self.settings.play_sounds {
            sound::play(sound, self.settings.sound_volume);
        }
    }

    /// Shows a message on the settings page, opening it for errors.
    fn report(&mut self, event_loop: &ActiveEventLoop, msg: String, is_error: bool) {
        self.report_on(event_loop, msg, is_error, Page::Settings);
    }

    /// Shows a message, opening the window on `page` for errors.
    fn report_on(&mut self, event_loop: &ActiveEventLoop, msg: String, is_error: bool, page: Page) {
        eprintln!("{msg}");
        if is_error {
            self.play(Sound::Error);
        }
        self.status = Some((msg, is_error));
        if is_error && !self.once {
            self.open_main_window(event_loop, page);
        }
        if let Some(w) = &mut self.main_window {
            w.form.status = self.status.clone();
            w.window.request_redraw();
        }
    }

    fn apply_settings(
        &mut self,
        event_loop: &ActiveEventLoop,
        new: Settings,
        new_secrets: HashMap<String, String>,
    ) {
        for (id, secret) in &new_secrets {
            // Stored by kind and id, so it needs the destination itself.
            let Some(upload) = new.uploads.iter().find(|u| u.id == *id) else {
                continue;
            };
            if let Err(e) = secrets::set(upload, secret) {
                return self.report_on(event_loop, e, true, Page::Destinations);
            }
        }
        let config = match output_config(&new) {
            Ok(c) => c,
            Err(e) => return self.report_on(event_loop, e, true, Page::Naming),
        };
        // A hotkey that can't be registered (taken by another app, no
        // Accessibility access, no shortcuts portal) still lets the rest be
        // saved; it's reported once they are.
        let tools = !self.once && new.tool_hotkeys != self.settings.tool_hotkeys;
        let hotkey_error = self.register_hotkeys(&new, tools);
        // Only on a change: another copy (e.g. with its own SNAPR_CONFIG_DIR)
        // shouldn't undo this one's.
        #[cfg(any(windows, target_os = "linux"))]
        if new.start_with_windows != self.settings.start_with_windows
            && let Err(e) = autostart::set(new.start_with_windows)
        {
            return self.report(event_loop, e, true);
        }
        #[cfg(windows)]
        if new.start_menu != self.settings.start_menu
            && let Err(e) = shortcut::set(Shortcut::StartMenu, new.start_menu)
        {
            return self.report(event_loop, e, true);
        }
        #[cfg(windows)]
        if new.desktop_shortcut != self.settings.desktop_shortcut
            && let Err(e) = shortcut::set(Shortcut::Desktop, new.desktop_shortcut)
        {
            return self.report(event_loop, e, true);
        }
        #[cfg(windows)]
        if new.explorer_menu != self.settings.explorer_menu
            && let Err(e) = explorer_menu::set(new.explorer_menu)
        {
            return self.report(event_loop, e, true);
        }
        if let Err(e) = new.save() {
            return self.report(event_loop, e, true);
        }
        self.output.configure(config);
        // Forget the secret keys of removed upload destinations.
        for old in &self.settings.uploads {
            if !new.uploads.iter().any(|u| u.id == old.id) {
                secrets::delete(old);
            }
        }
        if let Some(t) = &self.tray {
            t.set_hotkey(tray_hotkey(&new.hotkey));
            t.set_click(new.tray_click, new.tray_double_click.is_some());
            t.set_style(new.tray_icon);
        }
        if new.theme != self.settings.theme {
            theme::pick(new.theme);
            self.redraw_pins();
        }
        self.settings = new;
        if let Some(w) = &mut self.main_window {
            w.form.saved(&self.settings);
            w.hotkey = self.settings.hotkey.clone();
            w.record_hotkey = self.settings.record_hotkey.clone();
            w.folder = PathBuf::from(&self.settings.folder);
            w.speed_unit = self.settings.speed_unit;
        }
        match hotkey_error {
            Some(e) => self.report_on(event_loop, e, true, Page::Hotkeys),
            None => self.report(event_loop, "Settings saved".into(), false),
        }
    }

    /// Registers `settings`' hotkeys, keeping those already registered, and
    /// replaces the tools' if `tools` (they've changed); otherwise tries
    /// those that failed last time again. Notes the ones that fail in
    /// `hotkey_failures` (and on the Hotkeys tab), and returns why the first
    /// did; the others are still registered.
    fn register_hotkeys(&mut self, settings: &Settings, tools: bool) -> Option<String> {
        // Registered from the settings saved by then, once Settings has
        // recorded the key combination.
        if self.hotkeys_paused {
            return None;
        }
        let mut failures = Vec::new();
        if let Some(hk) = &mut self.hotkeys
            && let Err(e) = hk.set_optional(&settings.hotkey)
        {
            failures.push((hotkey::CAPTURE.to_string(), e));
        }
        if let Some(hk) = &mut self.record_hotkeys
            && let Err(e) = hk.set_optional(&settings.record_hotkey)
        {
            failures.push((hotkey::RECORD.to_string(), format!("Record hotkey: {e}")));
        }
        if tools {
            // Free the old keys first: one may move to another tool.
            for h in &mut self.tool_hotkeys {
                h.clear();
            }
            let (hotkeys, tool_failures) = tool_hotkeys(&self.proxy, &settings.tool_hotkeys);
            self.tool_hotkeys = hotkeys;
            failures.extend(tool_failures);
        } else {
            let list = &settings.tool_hotkeys;
            for i in 0..list.len() {
                let id = ToolHotkey::id(list, i);
                if self.hotkey_failures.iter().any(|(f, _)| *f == id) {
                    match tool_hotkey(&self.proxy, list, i) {
                        Ok(h) => self.tool_hotkeys.push(h),
                        Err(failure) => failures.push(failure),
                    }
                }
            }
        }
        let first = failures.first().map(|(_, e)| e.clone());
        if let Some(w) = &mut self.main_window {
            w.form.hotkey_failures = failures.clone();
        }
        self.hotkey_failures = failures;
        first
    }

    /// Tries the hotkeys that couldn't be registered again, e.g. once the
    /// app that had their keys has let go of them.
    fn reload_hotkeys(&mut self, event_loop: &ActiveEventLoop) {
        let settings = self.settings.clone();
        self.register_hotkeys(&settings, false);
        match self.hotkey_failures.len() {
            0 => self.report(event_loop, "All hotkeys are available".into(), false),
            1 => self.report_on(event_loop, "1 hotkey is still unavailable".into(), true, Page::Hotkeys),
            n => self.report_on(event_loop, format!("{n} hotkeys are still unavailable"), true, Page::Hotkeys),
        }
    }

    /// Starts a capture from the main window, once it's hidden so it isn't
    /// in the screenshot.
    fn capture_from_main_window(&mut self, start: Start) {
        if let Some(w) = &mut self.main_window {
            // Its sound would end up in a recording.
            w.gallery.stop_playback();
            w.window.set_visible(false);
            self.restore_main_window = true;
        }
        let at = Instant::now() + Duration::from_millis(250);
        // No sooner than one already waiting (for the corner preview to go).
        let at = self.capture_at.map_or(at, |(t, _)| t.max(at));
        self.capture_at = Some((at, start));
    }

    /// X11 and Wayland can't keep the corner preview out of a capture, so it
    /// closes and the capture waits until it's gone: compositors may animate
    /// it closing (Wayfire's takes 400ms). Whether the capture waits, or
    /// is dropped because another is already on its way.
    #[cfg(target_os = "linux")]
    fn close_toast_first(&mut self, start: Start) -> bool {
        if self.capture_at.is_some() {
            return true;
        }
        if self.toast.take().is_none() {
            return false;
        }
        self.capture_at = Some((Instant::now() + Duration::from_millis(500), start));
        true
    }

    /// Captures a window, display, everything or a known region straight
    /// away, with no overlay to pick or annotate on.
    fn grab(&mut self, event_loop: &ActiveEventLoop, target: capture::Target) {
        #[cfg(target_os = "linux")]
        if self.close_toast_first(Start::Grab(target)) {
            return;
        }
        let time = chrono::Local::now();
        match capture::grab(&target, self.settings.screenshot_cursor) {
            Ok((image, process, title)) => {
                self.play(Sound::Capture);
                self.count(|s| s.count(stats::Kind::Screenshot, time));
                let ctx = naming::Context {
                    process,
                    title,
                    ..naming::Context::new(time)
                };
                self.output.submit(image, ctx, true);
            }
            Err(e) => self.report(event_loop, e, true),
        }
    }

    /// Looks for QR codes in a captured region, off the event loop, and
    /// shows what was found on the Tools page.
    fn read_qr(&self, image: image::RgbaImage) {
        let proxy = Mutex::new(self.proxy.clone());
        std::thread::spawn(move || {
            let texts = qr::decode(&image);
            let (preview, _) = thumbnail::to_egui(image.into(), (320, 320));
            let _ = proxy
                .lock()
                .unwrap()
                .send_event(UserEvent::QrScanned(texts, preview));
        });
    }

    /// Copies a picked colour's hex code and shows it on the Tools page.
    fn color_picked(&mut self, event_loop: &ActiveEventLoop, rgb: [u8; 3]) {
        self.count(|s| s.colors_picked += 1);
        self.chime_on_copy = true;
        let picker = self.settings.color_picker;
        let text = tools::color_text(picker.copy_as, rgb);
        self.output.copy_text(text.clone());
        self.set_status(format!("Copied {text}"));
        // Picked from the Tools page, the window comes back by itself.
        if picker.show_window && !self.restore_main_window {
            self.open_main_window(event_loop, Page::Tools);
        }
        if let Some(w) = &mut self.main_window {
            w.tools.picked(rgb);
            w.window.request_redraw();
        }
    }

    fn main_window_action(&mut self, event_loop: &ActiveEventLoop, action: Action) {
        match action {
            Action::Capture => self.capture_from_main_window(Start::Pick(Purpose::Screenshot)),
            Action::CaptureTarget(t) => self.capture_from_main_window(Start::Grab(t)),
            Action::Record if self.recording.is_some() => {
                self.recording_action(event_loop, record_ui::Action::Stop)
            }
            Action::Record => self.capture_from_main_window(Start::Pick(Purpose::Record)),
            Action::ScanQr => self.capture_from_main_window(Start::Pick(Purpose::Scan)),
            Action::PickColor => self.capture_from_main_window(Start::Pick(Purpose::PickColor)),
            Action::PinRegion => self.capture_from_main_window(Start::Pick(Purpose::Pin)),
            Action::PinImage(image) => {
                let monitor = self.main_window.as_ref().and_then(|w| w.window.current_monitor());
                self.pin(event_loop, image, Place::Center(monitor));
            }
            Action::PinFile(path) => {
                let proxy = Mutex::new(self.proxy.clone());
                std::thread::spawn(move || {
                    let image = image::open(&path)
                        .map(|i| i.to_rgba8())
                        .map_err(|e| e.to_string());
                    let _ = proxy
                        .lock()
                        .unwrap()
                        .send_event(UserEvent::PinLoaded(path, image));
                });
            }
            Action::ClosePins => {
                self.pins.clear();
                self.pins_changed();
            }
            Action::DrawOnScreen => self.draw_on_screen(event_loop, None),
            Action::SaveSettings(s, secrets) => self.apply_settings(event_loop, s, secrets),
            Action::ImportTools(tools) => {
                self.style = tools.style();
                self.magnifier = tools.magnifier();
                self.font_pending = tools.font().map(String::from);
                tools.save();
                self.remembered = tools;
            }
            Action::TestUpload(upload, secret) => self.test_upload(upload, secret, false),
            Action::UploadIcon(upload, secret) => self.test_upload(upload, secret, true),
            Action::CheckForUpdates => self.check_for_updates(),
            Action::ReloadHotkeys => self.reload_hotkeys(event_loop),
            #[cfg(target_os = "linux")]
            Action::AllowScreenshots => {
                let proxy = Mutex::new(self.proxy.clone());
                std::thread::spawn(move || {
                    let result = portal::ask_for_screenshots();
                    let _ = proxy.lock().unwrap().send_event(UserEvent::ScreenshotsAllowed(result));
                });
            }
            Action::RestartToUpdate => {
                if let Some(save) = self.main_window.as_mut().and_then(|w| w.flush_settings()) {
                    self.main_window_action(event_loop, save);
                }
                self.restart = true;
                event_loop.exit();
            }
            #[cfg(windows)]
            Action::MoveToPrograms { settings } => {
                if let Some(save) = self.main_window.as_mut().and_then(|w| w.flush_settings()) {
                    self.main_window_action(event_loop, save);
                }
                match install::copy_home() {
                    Ok(installed) => {
                        // Hidden now: closing it would wait for the event
                        // loop, which is ending, and the new copy opens its own.
                        if let Some(w) = &self.main_window {
                            w.window.set_visible(false);
                        }
                        self.moved_to = Some((installed, settings));
                        event_loop.exit();
                    }
                    Err(e) => self.report_on(event_loop, e, true, Page::Settings),
                }
            }
            Action::CopyText(text) => {
                self.chime_on_copy = true;
                self.output.copy_text(text);
            }
            Action::CopyImage(image) => {
                self.chime_on_copy = true;
                self.output.copy_image(image);
            }
            Action::OpenUrl(url) => output::open_url(&url),
            Action::Reveal(p) => output::reveal(&p),
            Action::OpenFile(p) => output::open(&p),
            Action::ShowInFolder(p) => output::show_in_folder(&p),
            Action::Copy(p) => {
                self.chime_on_copy = true;
                self.output.copy_file(p);
            }
            Action::DeleteRemote(p, remote) => self.delete_remote(event_loop, p, remote),
            Action::UploadFiles(paths) => self.upload_files(event_loop, paths),
            Action::Combine(paths, dir) => {
                let proxy = Mutex::new(self.proxy.clone());
                std::thread::spawn(move || {
                    let result = combine::files(&paths, dir);
                    let event = UserEvent::Combined(paths.len(), result);
                    let _ = proxy.lock().unwrap().send_event(event);
                });
            }
            Action::Delete(p) => match trash::delete(&p) {
                Ok(()) => {
                    history::remove(&p);
                    if let Some(w) = &mut self.main_window {
                        w.gallery.remove(&p);
                    }
                }
                Err(e) => self.report(
                    event_loop,
                    format!("couldn't delete {}: {e}", p.display()),
                    true,
                ),
            },
        }
    }

    /// Uploads files dropped on the main window to the enabled destinations.
    /// They're added to Recent (by the output thread, all with one write) so
    /// their links show up there.
    fn upload_files(&mut self, event_loop: &ActiveEventLoop, paths: Vec<PathBuf>) {
        if policy::uploads_disabled() {
            return self.report_on(event_loop, policy::UPLOADS_OFF.into(), true, Page::Destinations);
        }
        let mut files = Vec::new();
        for path in paths {
            if !path.is_file() {
                self.report_on(
                    event_loop,
                    format!("upload failed: {} isn't a file", path.display()),
                    true,
                    Page::Destinations,
                );
                continue;
            }
            let mut ctx = naming::Context::new(chrono::Local::now());
            ctx.title = path.file_stem().map(|s| s.to_string_lossy().into_owned());
            if let Ok((w, h)) = image::image_dimensions(&path) {
                (ctx.width, ctx.height) = (w, h);
            }
            // Its link from an earlier upload isn't this one's: if this one
            // fails everywhere, its preview mustn't offer that link.
            if self.last_upload.as_ref().is_some_and(|(p, _)| *p == path) {
                self.last_upload = None;
            }
            if self.settings.show_toast {
                self.toast_after_upload.insert(path.clone(), None);
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            self.status = Some((format!("Uploading {name}\u{2026}"), false));
            if let Some(w) = &mut self.main_window {
                w.form.status = self.status.clone();
                w.window.request_redraw();
            }
            files.push((path, ctx));
        }
        if files.is_empty() {
            return;
        }
        if let Some(w) = &mut self.main_window {
            w.gallery.add_all(files.iter().map(|(p, _)| p.clone()).collect());
        }
        self.output.upload_dropped(files);
    }

    /// Uploads what's on the clipboard to the enabled destinations: copied
    /// files as they are, an image as a screenshot (saved first, if they
    /// are), or text as a `.txt` file.
    fn upload_clipboard(&mut self, event_loop: &ActiveEventLoop) {
        if policy::uploads_disabled() {
            return self.report_on(event_loop, policy::UPLOADS_OFF.into(), true, Page::Destinations);
        }
        if !self.settings.uploads.iter().any(|u| u.enabled) {
            return self.report_on(
                event_loop,
                "upload failed: no upload destinations are set up and enabled".into(),
                true,
                Page::Destinations,
            );
        }
        let contents = match clipboard_upload::read() {
            Ok(c) => c,
            Err(e) => return self.report_on(event_loop, e, true, Page::Destinations),
        };
        let ctx = naming::Context::new(chrono::Local::now());
        match contents {
            clipboard_upload::Contents::Files(paths) => return self.upload_files(event_loop, paths),
            clipboard_upload::Contents::Image(image) => self.output.upload_image(image, ctx),
            clipboard_upload::Contents::Text(text) => {
                let ctx = naming::Context {
                    title: Some(clipboard_upload::TEXT_TITLE.into()),
                    ..ctx
                };
                self.output.upload_text(text, ctx);
            }
        }
        self.set_status("Uploading the clipboard\u{2026}".into());
    }

    /// Deletes an uploaded copy of a screenshot from its bucket.
    fn delete_remote(
        &mut self,
        event_loop: &ActiveEventLoop,
        path: PathBuf,
        remote: history::Remote,
    ) {
        let Some(upload) = self
            .settings
            .uploads
            .iter()
            .find(|u| u.id == remote.upload_id)
            .cloned()
        else {
            let msg = "Couldn't delete remotely: that upload destination was removed from Settings"
                .into();
            return self.gallery_notice(event_loop, msg, true);
        };
        let proxy = Mutex::new(self.proxy.clone());
        std::thread::spawn(move || {
            let result = secrets::get(&upload)
                .ok_or_else(|| "its secret access key isn't saved".to_string())
                .and_then(|secret| match upload.target(secret) {
                    crate::upload::Target::S3(t) => t.delete_object(&remote.key),
                    crate::upload::Target::Pomf(_) => Err("Pomf uploads can't be deleted".into()),
                });
            let _ = proxy.lock().unwrap().send_event(UserEvent::RemoteDeleted(
                path,
                upload.name,
                result,
            ));
        });
    }

    /// Shows a message on the Recent page.
    fn gallery_notice(&mut self, _event_loop: &ActiveEventLoop, msg: String, is_error: bool) {
        eprintln!("{msg}");
        self.play(if is_error { Sound::Error } else { Sound::Done });
        if let Some(w) = &mut self.main_window {
            w.gallery.notice = Some((msg, is_error));
            w.window.request_redraw();
        }
    }

    /// Uploads a tiny file to the destination and deletes it again, or with
    /// `icon` (or where uploads can't be deleted), uploads snapr's icon where
    /// a screenshot would go and leaves it there to look at.
    fn test_upload(&self, upload: Upload, secret: Option<String>, icon: bool) {
        let proxy = Mutex::new(self.proxy.clone());
        let id = upload.id.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let template = upload.validate()?;
                let secret = if upload.needs_secret() {
                    secret
                        .or_else(|| secrets::get(&upload))
                        .ok_or("enter the secret access key")?
                } else {
                    String::new()
                };
                let mut target = upload.target(secret);
                // A wrong address should say so at once.
                if let crate::upload::Target::S3(t) = &mut target {
                    t.patience = Duration::ZERO;
                }
                if icon || !upload.deletable() {
                    const SIZE: u32 = 256;
                    let image = image::RgbaImage::from_raw(SIZE, SIZE, crate::tray::icon_rgba(SIZE))
                        .ok_or("couldn't draw the icon")?;
                    let mut png = Vec::new();
                    image
                        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                        .map_err(|e| format!("couldn't encode the icon: {e}"))?;
                    let ctx = naming::Context {
                        title: Some("snapr".into()),
                        width: SIZE,
                        height: SIZE,
                        ..naming::Context::new(chrono::Local::now())
                    };
                    let key = template.render_key(&ctx, "png");
                    let body = crate::upload::Body::Bytes(Arc::new(png));
                    let progress = crate::upload::Progress::default();
                    let link = upload.put(&target, &key, &body, "image/png", true, &progress)?;
                    return Ok(format!("Uploaded the icon: {link}"));
                }
                let crate::upload::Target::S3(target) = target else {
                    unreachable!("only S3 uploads can be deleted");
                };
                let key = format!(
                    "snapr-test-{}.txt",
                    (0..8).map(|_| fastrand::alphanumeric()).collect::<String>()
                );
                let body = crate::upload::Body::Bytes(Arc::new(b"snapr upload test".to_vec()));
                let progress = crate::upload::Progress::default();
                target.put_object(&key, &body, "text/plain", true, &progress)?;
                let deleted = target.delete_object(&key);
                let link = upload.link(&key)?;
                Ok(match deleted {
                    Ok(()) => format!("Upload works. Links will look like {link}"),
                    Err(e) => {
                        format!("Upload works, but deleting the test file failed ({e}): {link}")
                    }
                })
            })();
            let _ = proxy
                .lock()
                .unwrap()
                .send_event(UserEvent::UploadTest(id, result.map_err(|e: String| e)));
        });
    }

    /// Looks for a newer release and installs it, in the background.
    fn check_for_updates(&self) {
        let proxy = Mutex::new(self.proxy.clone());
        update::check(move |status| {
            let _ = proxy.lock().unwrap().send_event(UserEvent::Update(status));
        });
    }

    /// Decodes a saved screenshot for the corner preview, off the event loop.
    /// `failed` goes along with it, so another file's uploads finishing in
    /// the meantime can't change what this one's preview shows.
    fn prepare_toast(&self, path: PathBuf, failed: Vec<String>) {
        let proxy = Mutex::new(self.proxy.clone());
        let ffmpeg = self.settings.ffmpeg_path.clone();
        std::thread::spawn(move || {
            let image = toast::load_preview(&path, &ffmpeg);
            let _ = proxy
                .lock()
                .unwrap()
                .send_event(UserEvent::ToastReady(path, image, failed));
        });
    }

    fn show_toast(
        &mut self,
        event_loop: &ActiveEventLoop,
        path: PathBuf,
        image: Option<egui::ColorImage>,
        failed: Vec<String>,
    ) {
        let gpu = match self.gpu.open() {
            Ok(gpu) => gpu,
            Err(e) => return eprintln!("preview: {e}"),
        };
        let link = self
            .last_upload
            .as_ref()
            .filter(|(p, _)| *p == path)
            .map(|(_, l)| l.clone());
        // A new capture replaces the previous preview.
        self.toast = None;
        #[cfg(target_os = "linux")]
        let send_x11 = {
            let proxy = Mutex::new(self.proxy.clone());
            move |e| {
                let _ = proxy.lock().unwrap().send_event(UserEvent::ToastX11(e));
            }
        };
        match Toast::open(
            event_loop,
            gpu,
            path,
            image,
            link,
            failed,
            self.settings.toast_size,
            self.settings.toast_icons,
            #[cfg(target_os = "linux")]
            send_x11,
        ) {
            Ok(t) => self.toast = Some(t),
            Err(e) => eprintln!("{e}"),
        }
    }

    fn toast_event(&mut self, event: WindowEvent) {
        let Some(t) = &mut self.toast else { return };
        let action = t.on_event(&event);
        self.toast_action(action);
    }

    fn toast_action(&mut self, action: Option<toast::Action>) {
        let Some(t) = &mut self.toast else { return };
        match action {
            None => {}
            Some(toast::Action::Open) => {
                match &t.link {
                    Some(link) => output::open_url(link),
                    None => output::open(&t.path),
                }
                self.toast = None;
            }
            Some(toast::Action::CopyImage) => {
                self.chime_on_copy = true;
                self.output.copy_file(t.path.clone());
                self.toast = None;
            }
            Some(toast::Action::Dismiss) => self.toast = None,
        }
    }

    /// Pins an image to the screen, on top of everything.
    fn pin(&mut self, event_loop: &ActiveEventLoop, image: image::RgbaImage, place: Place) {
        let gpu = match self.gpu.open() {
            Ok(g) => g,
            Err(e) => return self.report(event_loop, e, true),
        };
        match Pin::open(event_loop, gpu, image, place) {
            Ok(pin) => {
                self.pins.push(pin);
                self.count(|s| s.pins += 1);
                self.pins_changed();
            }
            Err(e) => self.report(event_loop, e, true),
        }
    }

    /// Shows how many images are pinned on the Tools page.
    fn pins_changed(&mut self) {
        if let Some(w) = &mut self.main_window {
            w.tools.pinned = self.pins.len();
            if w.page == Page::Tools {
                w.window.request_redraw();
            }
        }
    }

    /// Once a window drawn on the GPU has closed, has wgpu free what its
    /// last frames used. It only does that when it next checks on its work,
    /// which nothing does while snapr sits in the tray, so a capture's frozen
    /// screens (a texture per monitor, 33 MB at 4K) would stay until the
    /// next window draws.
    fn free_gpu_of_closed_windows(&mut self) {
        // By kind, as one can close as another opens: a capture pinned, say,
        // whose pin draws before the capture's windows have gone.
        let open = [
            self.sessions.len(),
            self.pins.len(),
            usize::from(self.toast.is_some()),
            usize::from(self.main_window.is_some()),
            usize::from(self.recording.as_ref().is_some_and(|r| r.ui.is_some())),
            usize::from(self.markup.is_some()),
        ];
        if open.iter().zip(self.gpu_windows).any(|(&now, was)| now < was)
            && let Some(gpu) = self.gpu.get()
        {
            gpu.free_unused();
        }
        self.gpu_windows = open;
    }

    /// Nothing open or on its way, and nothing uploading: snapr is just
    /// waiting in the tray for the hotkey.
    fn idle(&self) -> bool {
        !self.once
            && self.sessions.is_empty()
            && self.pins.is_empty()
            && self.markup.is_none()
            && self.toast.is_none()
            && self.main_window.is_none()
            && self.recording.is_none()
            && self.capture_at.is_none()
            && self.record_at.is_none()
            && self.toast_after_upload.is_empty()
            && self.output.transfers().lock().unwrap().is_empty()
    }

    /// Something happened: put off trimming and letting go of the GPU.
    fn note_event(&mut self) {
        self.last_event = Instant::now();
        self.trimmed = false;
    }

    /// Trims snapr's memory once it's idle and nothing has happened for
    /// `trim::AFTER`; returns when to wake to do so.
    fn trim_when_idle(&mut self, now: Instant) -> Option<Instant> {
        // Not even woken for it where there's nothing to trim.
        if !trim::WORKS || self.trimmed || !self.idle() {
            return None;
        }
        let at = self.last_event + trim::AFTER;
        if now < at {
            return Some(at);
        }
        trim::trim();
        self.trimmed = true;
        None
    }

    fn pin_event(&mut self, index: usize, event: WindowEvent) {
        match self.pins[index].on_event(&event, &self.settings.keys.pin) {
            None => {}
            Some(pin::Action::Copy(image)) => {
                self.chime_on_copy = true;
                self.output.copy_image(image);
            }
            Some(pin::Action::Close) => {
                self.pins.remove(index);
                self.pins_changed();
            }
        }
    }

    fn main_window_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        let Some(w) = &mut self.main_window else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => {
                let save = w.flush_settings();
                self.main_window = None;
                #[cfg(target_os = "macos")]
                macos::show_in_dock(false);
                if let Some(save) = save {
                    self.main_window_action(event_loop, save);
                }
            }
            WindowEvent::RedrawRequested => {
                for action in w.paint() {
                    self.main_window_action(event_loop, action);
                }
            }
            other => w.on_event(&other),
        }
        self.pause_hotkeys(event_loop);
    }

    /// Lets go of the global hotkeys while Settings records a key
    /// combination (or a key for snapr's windows: a global hotkey may be a
    /// bare key, e.g. Print Screen), and registers them again after.
    /// Registered, their keys
    /// would never reach the window: the OS (or the X server, or the
    /// compositor) takes them for the hotkey, so one couldn't be moved to
    /// another hotkey. Not where the desktop picks the keys, as nothing is
    /// recorded there.
    fn pause_hotkeys(&mut self, event_loop: &ActiveEventLoop) {
        let recording = !self.once
            && self.main_window.as_ref().is_some_and(|w| w.form.recording || w.form.recording_window_key())
            && !hotkey::desktop_picks_keys();
        if recording == self.hotkeys_paused {
            return;
        }
        self.hotkeys_paused = recording;
        if recording {
            for h in self.hotkeys.iter_mut().chain(&mut self.record_hotkeys).chain(&mut self.tool_hotkeys) {
                h.clear();
            }
        } else {
            let settings = self.settings.clone();
            // Saving the new keys skipped them (see `register_hotkeys`).
            if let Some(e) = self.register_hotkeys(&settings, true) {
                // Not back to Hotkeys, if leaving it is what ended this.
                let page = self.main_window.as_ref().map_or(Page::Hotkeys, |w| w.page);
                self.report_on(event_loop, e, true, page);
            }
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if cause != StartCause::Init {
            return;
        }
        if let Some(target) = self.once_grab {
            self.grab(event_loop, target);
            return self.quit_if_once_done(event_loop);
        }
        if self.once_record {
            return self.open_session(event_loop, Purpose::Record);
        }
        if self.once {
            return self.start_capture(event_loop);
        }
        // The tray has to be created once the event loop is running (macOS).
        let proxy = Mutex::new(self.proxy.clone());
        let callback: tray::Callback = Arc::new(move |action| {
            let _ = proxy.lock().unwrap().send_event(UserEvent::Tray(action));
        });
        let hotkey = self
            .hotkeys
            .as_ref()
            .is_some_and(Hotkeys::is_registered)
            .then(|| tray_hotkey(&self.settings.hotkey))
            .flatten();
        match Tray::new(hotkey, callback) {
            Ok(t) => {
                t.set_click(self.settings.tray_click, self.settings.tray_double_click.is_some());
                t.set_style(self.settings.tray_icon);
                #[cfg(windows)]
                {
                    let proxy = Mutex::new(self.proxy.clone());
                    t.on_files(Arc::new(move |paths| {
                        let _ = proxy.lock().unwrap().send_event(UserEvent::UploadFiles(paths));
                    }));
                }
                self.tray = Some(t);
            }
            Err(e) => {
                // Without a tray the window is the only way in.
                self.status.get_or_insert((
                    format!("{e} \u{2014} closing this window keeps snapr running"),
                    true,
                ));
                self.open_settings_on_start = true;
            }
        }
        if self.open_settings_on_start {
            let page = if !self.settings.setup_done {
                Page::Setup
            } else if self.open_recent_on_start {
                Page::Recent
            } else if !self.hotkey_failures.is_empty() {
                Page::Hotkeys
            } else {
                Page::Settings
            };
            self.open_main_window(event_loop, page);
        }
        #[cfg(windows)]
        if !self.upload_on_start.is_empty() {
            let paths = std::mem::take(&mut self.upload_on_start);
            self.upload_files(event_loop, paths);
        }
    }

    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        self.note_event();
        match event {
            UserEvent::Hotkey | UserEvent::Tray(TrayAction::Capture) => {
                self.start_capture(event_loop)
            }
            UserEvent::Tray(TrayAction::Record) => self.toggle_recording(event_loop),
            UserEvent::RecordHotkey => {
                if !self.main_window.as_ref().is_some_and(|w| w.form.recording) {
                    self.toggle_recording(event_loop)
                }
            }
            UserEvent::RecordingDone(id, result, ctx) => {
                self.recording_done(event_loop, id, result, ctx);
                self.quit_if_once_done(event_loop);
            }
            UserEvent::Tray(TrayAction::Click) => self.tray_click(event_loop, self.settings.tray_click),
            UserEvent::Tray(TrayAction::DoubleClick) => {
                if let Some(click) = self.settings.tray_double_click {
                    self.tray_click(event_loop, click);
                }
            }
            UserEvent::Tray(TrayAction::Recent) => self.open_main_window(event_loop, Page::Recent),
            UserEvent::Tray(TrayAction::Settings) => {
                self.open_main_window(event_loop, Page::Settings)
            }
            UserEvent::Tray(TrayAction::OpenFolder) => {
                output::reveal(&PathBuf::from(&self.settings.folder))
            }
            UserEvent::Tray(TrayAction::Quit) => event_loop.exit(),
            #[cfg(windows)]
            UserEvent::UploadFiles(paths) => self.upload_files(event_loop, paths),
            UserEvent::Output(output::Event::Copied) => {
                println!("copied to clipboard");
                if std::mem::take(&mut self.chime_on_copy) {
                    self.play(Sound::Done);
                }
            }
            UserEvent::Output(output::Event::Saved { path, uploading }) => {
                println!("saved {}", path.display());
                self.status = None;
                self.last_capture = Some(path.clone());
                if self.settings.show_toast && !self.once {
                    if uploading {
                        self.toast_after_upload.insert(path.clone(), None);
                    } else {
                        self.prepare_toast(path.clone(), Vec::new());
                    }
                }
                if let Some(w) = &mut self.main_window {
                    w.form.status = None;
                    w.form.last_capture = self.last_capture.clone();
                    w.gallery.add(path);
                    w.window.request_redraw();
                }
            }
            // The tray icon picks them up in `about_to_wait`.
            UserEvent::Output(output::Event::UploadsStarted) => {}
            UserEvent::Output(output::Event::Uploaded { name, url }) => {
                self.play(Sound::Done);
                println!("{url}");
                self.set_status(format!("Uploaded to {name}"));
            }
            UserEvent::Output(output::Event::Linked {
                path,
                name,
                url,
                remote,
                copied,
            }) => {
                if let Some(path) = &path {
                    self.last_upload = Some((path.clone(), url.clone()));
                    if let Some(t) = self.toast.as_mut().filter(|t| t.path == *path) {
                        t.set_link(url.clone());
                    }
                }
                if copied {
                    self.set_status(format!("Uploaded to {name} (link copied)"));
                }
                if let Some(w) = &mut self.main_window
                    && let Some(path) = &path
                {
                    w.gallery.set_link(path, Some(url), remote);
                    w.window.request_redraw();
                }
            }
            UserEvent::Output(output::Event::UploadsFinished { path, failed }) => {
                if let Some(w) = &mut self.main_window {
                    w.gallery.set_failed(&path, failed.clone());
                    w.window.request_redraw();
                }
                match self.toast_after_upload.remove(&path) {
                    Some(Some(preview)) => self.show_toast(event_loop, path, Some(preview), failed),
                    Some(None) => self.prepare_toast(path, failed),
                    None => {}
                }
            }
            UserEvent::Output(output::Event::Cancelled(name)) => {
                self.set_status(locale::spell(&format!("Upload to {name} cancelled")).into_owned());
            }
            UserEvent::Output(output::Event::Failed(e)) => {
                let page = if e.starts_with("upload") {
                    Page::Destinations
                } else {
                    Page::Settings
                };
                self.report_on(event_loop, e, true, page);
            }
            UserEvent::UploadTest(id, result) => {
                if let Some(w) = &mut self.main_window {
                    let test = match result {
                        Ok(msg) => Test::Passed(msg),
                        Err(e) => Test::Failed(e),
                    };
                    w.form.tests.insert(id, test);
                    w.window.request_redraw();
                }
            }
            UserEvent::RemoteDeleted(path, name, result) => {
                let (msg, is_error) = match result {
                    Ok(()) => {
                        history::set_link(&path, None, None);
                        if let Some(w) = &mut self.main_window {
                            w.gallery.set_link(&path, None, None);
                        }
                        (format!("Deleted from {name}"), false)
                    }
                    Err(e) => (format!("Couldn't delete from {name}: {e}"), true),
                };
                self.gallery_notice(event_loop, msg, is_error);
            }
            UserEvent::ToastReady(path, image, failed) => {
                self.show_toast(event_loop, path, image, failed)
            }
            #[cfg(target_os = "linux")]
            UserEvent::ToastX11(e) => {
                let action = self.toast.as_mut().and_then(|t| t.on_x11_event(e));
                self.toast_action(action);
            }
            #[cfg(target_os = "linux")]
            UserEvent::DesktopStyleChanged => {
                if theme::picked() == settings::Theme::System {
                    self.redraw_pins();
                    if let Some(w) = &self.main_window {
                        w.window.request_redraw();
                    }
                }
            }
            #[cfg(target_os = "linux")]
            UserEvent::RecordingX11(e) => {
                let action = self
                    .recording
                    .as_mut()
                    .and_then(|r| r.ui.as_mut())
                    .and_then(|ui| ui.on_x11_event(e));
                if let Some(action) = action {
                    self.recording_action(event_loop, action);
                }
            }
            UserEvent::ToolHotkey(action) | UserEvent::Tray(TrayAction::Tool(action)) => {
                self.run_tool(event_loop, action)
            }
            UserEvent::DrawHotkey(keys) => {
                if !self.main_window.as_ref().is_some_and(|w| w.form.recording) {
                    let hold = settings::parse_hotkey(&keys).ok();
                    self.draw_on_screen(event_loop, hold);
                }
            }
            UserEvent::Combined(count, Ok(image)) => {
                // A new screenshot: saved, copied and uploaded like a capture.
                let mut ctx = naming::Context::new(chrono::Local::now());
                ctx.title = Some("combined".into());
                self.output.submit(image, ctx, true);
                self.gallery_notice(event_loop, format!("Combined {count} images"), false);
            }
            UserEvent::PinLoaded(_, Ok(image)) => {
                let monitor = self.main_window.as_ref().and_then(|w| w.window.current_monitor());
                self.pin(event_loop, image, Place::Center(monitor));
            }
            UserEvent::PinLoaded(path, Err(e)) => self.report(
                event_loop,
                format!("couldn't pin {}: {e}", path.display()),
                true,
            ),
            UserEvent::Combined(_, Err(e)) => {
                self.gallery_notice(event_loop, format!("Couldn't combine: {e}"), true)
            }
            UserEvent::QrScanned(texts, preview) => {
                self.count(|s| s.qr_codes += texts.len() as u64);
                self.play(if texts.is_empty() {
                    Sound::Error
                } else {
                    Sound::Done
                });
                self.open_main_window(event_loop, Page::Tools);
                if let Some(w) = &mut self.main_window {
                    w.tools.scanned(texts, preview);
                    w.window.request_redraw();
                }
            }
            UserEvent::UpdateDue => {
                if self.settings.check_for_updates {
                    self.check_for_updates();
                }
            }
            UserEvent::Update(status) => {
                if let Some(w) = &mut self.main_window {
                    w.form.update = status.clone();
                    w.window.request_redraw();
                }
                self.update = status;
            }
            #[cfg(windows)]
            UserEvent::GpuOpened => {
                // Unless a capture that needed it has already said so.
                if let Some(e) = self.gpu.opened()
                    && !matches!(&self.status, Some((msg, true)) if msg == e)
                {
                    eprintln!("{e}");
                    self.status = Some((e.to_string(), true));
                }
            }
            UserEvent::HotkeyProblem(e) => self.report_on(event_loop, e, true, Page::Hotkeys),
            UserEvent::HotkeyKeysChanged => {
                if let Some(w) = &self.main_window {
                    w.window.request_redraw();
                }
            }
            #[cfg(target_os = "linux")]
            UserEvent::ScreenshotsAllowed(result) => {
                let (msg, is_error) = match result {
                    Ok(()) => ("snapr can take screenshots now".into(), false),
                    // Still the card, with why.
                    Err(e) => (format!("{e} \u{2014} {}", portal::SCREENSHOTS_OFF), true),
                };
                self.report(event_loop, msg, is_error);
            }
            UserEvent::RedactImage(looked) => {
                if self.redact_picture.looked(looked, &self.settings) {
                    let (image, hint) = self.redact_picture.now(&self.settings);
                    for s in &mut self.sessions {
                        s.set_redact_image(image.clone(), hint);
                    }
                }
            }
            UserEvent::ThumbnailReady => {
                if let Some(w) = &self.main_window {
                    w.window.request_redraw();
                }
            }
        }
    }

    /// Waits for recordings to be finished here rather than when the app is
    /// dropped, as it never is with macOS's own Quit (its menu, Cmd+Q, the
    /// Dock): that ends the process straight after this.
    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.recording = None;
        self.finishing.clear();
        for path in self.untold.take() {
            history::add(&path);
            self.count(|s| s.count(stats::Kind::Recording, chrono::Local::now()));
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if let Some((at, start)) = self.capture_at
            && at <= now
        {
            self.capture_at = None;
            match start {
                Start::Pick(purpose) => self.open_session(event_loop, purpose),
                Start::Grab(target) => self.grab(event_loop, target),
            }
            // Not while it waits for the corner preview to go.
            if self.sessions.is_empty() && self.capture_at.is_none() {
                self.show_main_window_again();
            }
        }
        if self.record_at.as_ref().is_some_and(|(at, ..)| *at <= now)
            && let Some((_, rect, context)) = self.record_at.take()
        {
            #[cfg(windows)]
            overlay::wait_until_off_screen();
            self.start_recording(event_loop, rect, context);
        }
        let mut wake = self.sessions.iter_mut().filter_map(|s| s.poll(now)).min();
        if let Some(m) = &mut self.markup {
            match m.poll(now) {
                (markup::Outcome::Close, _) => self.close_markup(),
                (markup::Outcome::Continue, t) => wake = wake.into_iter().chain(t).min(),
            }
        }
        wake = [
            wake,
            self.capture_at.map(|(t, _)| t),
            self.record_at.as_ref().map(|(t, ..)| *t),
        ]
        .into_iter()
            .flatten()
            .min();
        match self.toast.as_ref().and_then(|t| t.expires_at) {
            Some(t) if t <= now => self.toast = None,
            Some(t) => wake = Some(wake.map_or(t, |w| w.min(t))),
            None => {}
        }
        if let Some(active) = &mut self.recording
            && let Some(ui) = &mut active.ui
        {
            // Red until the encoder has started, then green.
            if !ui.live() {
                match self.gpu.get() {
                    Some(gpu) if active.recording.live() => ui.set_live(gpu),
                    _ => {
                        let t = now + Duration::from_millis(30);
                        wake = Some(wake.map_or(t, |w| w.min(t)));
                    }
                }
            }
            ui.tick(now);
            if let Some(t) = ui.repaint_at() {
                wake = Some(wake.map_or(t, |w| w.min(t)));
            }
        }
        // `snapr --record` asks the recording to stop by leaving a request.
        if self.recording.is_some() && self.recording_lock.is_some() {
            if recording_lock::stop_requested() {
                self.recording_action(event_loop, record_ui::Action::Stop);
            } else {
                let t = now + Duration::from_millis(100);
                wake = Some(wake.map_or(t, |w| w.min(t)));
            }
        }
        // `--record` holds it until it quits.
        if self.recording.is_none() && !self.once {
            self.recording_lock = None;
        }
        if let Some(tray) = &self.tray {
            let progress = output::percent_done(&self.output.transfers().lock().unwrap())
                .map(|percent| tray::Progress {
                    percent,
                    number: self.settings.tray_percentage,
                });
            if progress != self.tray_progress {
                // An upload that's just finished counts as an event, so the
                // GPU isn't let go of before what it finished with arrives.
                if progress.is_none() {
                    self.last_event = now;
                    self.trimmed = false;
                }
                self.tray_progress = progress;
                tray.set_progress(progress);
            }
            let recording = self.recording.is_some();
            if recording != self.tray_recording {
                self.tray_recording = recording;
                tray.set_recording(recording);
            }
            if progress.is_some() {
                let t = now + Duration::from_millis(250);
                wake = Some(wake.map_or(t, |w| w.min(t)));
            }
        }
        if let Some(w) = &mut self.main_window {
            match w.repaint_at {
                Some(t) if t <= now => {
                    w.repaint_at = None;
                    w.window.request_redraw();
                }
                Some(t) => wake = Some(wake.map_or(t, |w| w.min(t))),
                None => {}
            }
        }
        // Last, after the toast may have timed out above.
        self.free_gpu_of_closed_windows();
        #[cfg(windows)]
        if let Some(t) = self.release_gpu_when_idle(now) {
            wake = Some(wake.map_or(t, |w| w.min(t)));
        }
        if let Some(t) = self.trim_when_idle(now) {
            wake = Some(wake.map_or(t, |w| w.min(t)));
        }
        event_loop.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        self.note_event();
        if self
            .main_window
            .as_ref()
            .is_some_and(|w| w.window.id() == id)
        {
            return self.main_window_event(event_loop, event);
        }
        if self.toast.as_ref().is_some_and(|t| t.is_window(id)) {
            return self.toast_event(event);
        }
        if let Some(index) = self.pins.iter().position(|p| p.window.id() == id) {
            return self.pin_event(index, event);
        }
        let Some(gpu) = self.gpu.get() else { return };
        if let Some(m) = &mut self.markup
            && m.owns(id)
        {
            if m.window_event(gpu, id, &event) == markup::Outcome::Close {
                self.close_markup();
            }
            return;
        }
        if let Some(ui) = self.recording.as_mut().and_then(|r| r.ui.as_mut())
            && ui.owns(id)
        {
            if let Some(action) = ui.on_event(gpu, id, &event) {
                self.recording_action(event_loop, action);
            }
            return;
        }
        let Some(index) = self.sessions.iter().position(|s| s.has_window(id)) else {
            return;
        };
        match self.sessions[index].window_event(gpu, id, &event) {
            Outcome::Continue => {}
            outcome => self.end_capture(event_loop, index, outcome),
        }
    }
}

/// Where screenshots go, from the settings. Enabled uploads with a problem
/// (or no stored secret key) are left out and reported; all of them are
/// while uploading is turned off by policy.
fn output_config(settings: &Settings) -> Result<output::Config, String> {
    let mut uploads = Vec::new();
    let enabled = settings.uploads.iter().filter(|u| u.enabled && !policy::uploads_disabled());
    for u in enabled {
        let key = match u.validate() {
            Ok(k) => k,
            Err(e) => {
                eprintln!("upload destination {}: {e}", u.name);
                continue;
            }
        };
        let secret = if u.needs_secret() {
            let Some(secret) = secrets::get(u) else {
                eprintln!("upload destination {}: no secret key stored", u.name);
                continue;
            };
            secret
        } else {
            String::new()
        };
        uploads.push(output::UploadTarget {
            upload: u.clone(),
            target: u.target(secret),
            key,
        });
    }
    Ok(output::Config {
        naming: settings.naming()?,
        save_to_folder: settings.save_to_folder,
        copy_image: settings.copy_to_clipboard,
        copy_link: settings.copy_link,
        link_from: settings.link_from.clone(),
        uploads,
    })
}

/// Registers a hotkey for each tool hotkey setting. Returns those that
/// worked, and the first error.
fn tool_hotkeys(
    proxy: &EventLoopProxy<UserEvent>,
    list: &[ToolHotkey],
) -> (Vec<Hotkeys>, Vec<(String, String)>) {
    let mut failures = Vec::new();
    let mut hotkeys = Vec::new();
    for i in 0..list.len() {
        match tool_hotkey(proxy, list, i) {
            Ok(h) => hotkeys.push(h),
            Err(failure) => failures.push(failure),
        }
    }
    (hotkeys, failures)
}

/// The `i`th of `list`'s tool hotkeys, registered, or its id and why it
/// couldn't be.
fn tool_hotkey(
    proxy: &EventLoopProxy<UserEvent>,
    list: &[ToolHotkey],
    i: usize,
) -> Result<Hotkeys, (String, String)> {
    let action = list[i].action;
    let id = ToolHotkey::id(list, i);
    let keys = list[i].hotkey.clone();
    let mut h = Hotkeys::new(proxy.clone(), &id, action.label(), move || match action {
        ToolAction::DrawOnScreen => UserEvent::DrawHotkey(keys.clone()),
        _ => UserEvent::ToolHotkey(action),
    });
    match h.set_or_offer(&list[i].hotkey) {
        Ok(()) => Ok(h),
        Err(e) => Err((id, format!("{} hotkey: {e}", action.label()))),
    }
}

/// The capture hotkey for the tray's menu: none where the desktop picks the
/// keys, as it may have picked others, or if it's turned off.
fn tray_hotkey(spec: &str) -> Option<&str> {
    let spec = spec.trim();
    (!spec.is_empty() && !hotkey::desktop_picks_keys()).then_some(spec)
}

/// How many captures can be stacked by pressing the hotkey during a capture.
const MAX_NESTED_CAPTURES: usize = 4;

/// How long snapr sits in the tray with nothing on the screen before it
/// lets go of the GPU device. The capture after that comes up as quickly
/// (its device opens while the screen's grabbed), but for the first since
/// snapr started, about 20 ms later, and windows other than captures (the
/// settings, a pin) about 100 ms later.
#[cfg(windows)]
const RELEASE_GPU_AFTER: Duration = Duration::from_secs(3 * 60);

const HELP: &str = "snapr - region screenshot tool

Runs in the system tray; use its menu or the settings window to configure.

USAGE: snapr [OPTIONS]
       snapr upload [OPTIONS] <FILE>...

OPTIONS:
      --once       Capture immediately with the saved settings, then exit
      --record     Pick a region to record, then exit once it's saved; run it
                   again to stop the recording in progress
      --monitor    Capture the display the focused window is on, then exit
      --settings   Open the settings window on start
  -h, --help       Show this help

COMMANDS:
  upload           Upload files and print their links (see snapr upload --help)";

/// Holds an exclusive lock on a file in the config folder for as long as
/// snapr runs, so only one instance handles the hotkey.
/// `uploads` are files from File Explorer's "Upload with Snapr", handed to
/// the running snapr if there is one.
fn single_instance(#[cfg(windows)] uploads: &[PathBuf]) -> Option<std::fs::File> {
    let dir = Settings::config_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    let file = std::fs::File::create(dir.join("snapr.lock")).ok()?;
    match file.try_lock() {
        Ok(()) => Some(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            #[cfg(windows)]
            if uploads.is_empty() {
                tray::signal_running_instance();
            } else {
                // Explorer starts one snapr per file selected, so the one
                // that got the lock may not have its window yet.
                let sent = (0..50).any(|i| {
                    if i > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    tray::send_files(uploads)
                });
                if !sent {
                    eprintln!("couldn't hand the files to the running snapr");
                    std::process::exit(1);
                }
            }
            // Without a tray, the window is the only way back to it.
            #[cfg(unix)]
            if show_request::send() {
                println!("snapr is already running; showing its window");
                std::process::exit(0);
            }
            eprintln!("snapr is already running");
            std::process::exit(0);
        }
        Err(_) => None, // locking unsupported; run anyway
    }
}

/// Lets a second snapr ask the running one to show its window, on Linux
/// and macOS (Windows finds its tray window instead). The running one
/// listens on a socket in the config folder; a connection is the request.
#[cfg(unix)]
mod show_request {
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};

    fn path() -> Option<PathBuf> {
        crate::settings::Settings::config_dir().map(|dir| dir.join("snapr.sock"))
    }

    /// Asks the running snapr to show its window. Whether one was listening.
    pub fn send() -> bool {
        path().is_some_and(|p| UnixStream::connect(p).is_ok())
    }

    /// Calls `show` for each request. Only for the snapr holding the
    /// instance lock, which can take over a socket left by one that crashed.
    pub fn listen(show: impl Fn() + Send + 'static) {
        if let Some(p) = path()
            && let Err(e) = listen_on(&p, show)
        {
            eprintln!("couldn't listen for another snapr starting: {e}");
        }
    }

    fn listen_on(path: &Path, show: impl Fn() + Send + 'static) -> std::io::Result<()> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::thread::Builder::new().name("show-request".into()).spawn(move || {
            for stream in listener.incoming() {
                if stream.is_ok() {
                    show();
                }
            }
        })?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_connection_asks_to_show() {
            let dir = std::env::temp_dir().join(format!("snapr-show-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let sock = dir.join("snapr.sock");
            // One left over from a crash is taken over.
            std::fs::write(&sock, b"").unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let tx = std::sync::Mutex::new(tx);
            listen_on(&sock, move || tx.lock().unwrap().send(()).unwrap()).unwrap();
            assert!(UnixStream::connect(&sock).is_ok());
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn main() {
    // First, before any other thread: it may start snapr over.
    #[cfg(target_os = "macos")]
    macos::without_large_cache();
    // Release builds have no console; reattach to the launching terminal (if
    // any) so --help and errors are still visible there.
    #[cfg(all(windows, not(debug_assertions)))]
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(
            windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }

    let mut args = std::env::args().skip(1).peekable();
    if args.next_if_eq("upload").is_some() {
        std::process::exit(cli::upload(args));
    }
    // What a one-off capture's copies are handed to.
    #[cfg(target_os = "linux")]
    if args.next_if_eq(clipboard_holder::ARG).is_some() {
        std::process::exit(clipboard_holder::run(args));
    }
    // What Settings > Apps runs.
    #[cfg(windows)]
    if args.next_if_eq("--uninstall").is_some() {
        std::process::exit(install::uninstall());
    }
    // What snapr runs itself as, elevated, to keep NVIDIA's overlay out.
    #[cfg(windows)]
    if args.next_if_eq(nvidia::ARG).is_some() {
        std::process::exit(nvidia::add());
    }
    let (mut once, mut once_record, mut open_settings) = (false, false, false);
    let mut once_grab = None;
    // The copy snapr was moved from, to remove (`install::relaunch`).
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut moved_from: Option<PathBuf> = None;
    // From File Explorer's "Upload with Snapr".
    #[cfg(windows)]
    let mut uploads: Vec<PathBuf> = Vec::new();
    // Not `for`: Windows' flags take the next argument too.
    #[cfg_attr(not(windows), allow(clippy::while_let_on_iterator))]
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--once" => once = true,
            // `--once`, for a recording.
            "--record" => (once, once_record) = (true, true),
            // `--once`, for the focused window's display.
            "--monitor" => (once, once_grab) = (true, Some(capture::Target::ActiveDisplay)),
            "--settings" => open_settings = true,
            #[cfg(windows)]
            "--moved-from" if args.peek().is_some() => moved_from = args.next().map(PathBuf::from),
            #[cfg(windows)]
            "--upload" if args.peek().is_some() => {
                let path = PathBuf::from(args.next().unwrap_or_default());
                uploads.push(std::path::absolute(&path).unwrap_or(path));
            }
            "--help" | "-h" => {
                println!("{HELP}");
                return;
            }
            other => {
                eprintln!("unknown argument: {other} (see --help)");
                std::process::exit(2);
            }
        }
    }
    // A second `--record` stops the recording in progress, as the record
    // hotkey does, rather than starting another.
    let recording_lock = if once_record {
        match recording_lock::claim() {
            recording_lock::Claim::Held(lock) => Some(lock),
            recording_lock::Claim::Busy => match recording_lock::request_stop() {
                Ok(()) => {
                    println!("Stopping the recording in progress");
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            },
            recording_lock::Claim::Unknown => None,
        }
    } else {
        None
    };
    update::init();
    #[cfg(windows)]
    if let Some(old) = moved_from.clone() {
        install::remove_moved(old);
    }
    // Ready for the text tool's font list by the time it's opened.
    fonts::preload();
    // snapr quits after a one-off capture, which would take its copies with
    // it (see `clipboard_holder`).
    #[cfg(target_os = "linux")]
    if once {
        clipboard_holder::enable();
    }
    let lock = if once {
        None
    } else {
        single_instance(
            #[cfg(windows)]
            &uploads,
        )
    };

    #[cfg_attr(not(any(windows, target_os = "linux")), allow(unused_mut))]
    let (mut settings, loaded) = Settings::load();
    theme::pick(settings.theme);
    // On Linux the desktop's settings can turn it on or off too.
    #[cfg(target_os = "linux")]
    {
        settings.start_with_windows = autostart::enabled();
    }
    // Each of these is shared by every copy of snapr, so a copy with its own
    // `SNAPR_CONFIG_DIR` (a second instance, a test run) leaves them with the
    // one they point at; turning one on in its settings still takes it over.
    #[cfg(any(windows, target_os = "linux"))]
    let repoint = !once && !Settings::own_config_dir();
    // Point it at this file again, in case snapr was moved.
    #[cfg(any(windows, target_os = "linux"))]
    if settings.start_with_windows
        && repoint
        && let Err(e) = autostart::refresh()
    {
        eprintln!("{e}");
    }
    // Development builds would point it at themselves.
    #[cfg(windows)]
    if settings.start_menu
        && repoint
        && !cfg!(debug_assertions)
        && let Err(e) = shortcut::refresh(Shortcut::StartMenu)
    {
        eprintln!("{e}");
    }
    // One deleted from the desktop stays deleted: the switch follows it.
    #[cfg(windows)]
    {
        settings.desktop_shortcut = shortcut::exists(Shortcut::Desktop);
    }
    #[cfg(windows)]
    if settings.desktop_shortcut
        && repoint
        && !cfg!(debug_assertions)
        && let Err(e) = shortcut::refresh(Shortcut::Desktop)
    {
        eprintln!("{e}");
    }
    #[cfg(windows)]
    if settings.explorer_menu
        && repoint
        && !cfg!(debug_assertions)
        && let Err(e) = explorer_menu::refresh()
    {
        eprintln!("{e}");
    }
    // Listed in Settings > Apps, to uninstall it from there.
    #[cfg(windows)]
    if repoint && let Err(e) = install::register() {
        eprintln!("{e}");
    }
    // Before the GPU's set up, which is when NVIDIA's overlay gets in.
    // Not while setup's still to be done.
    #[cfg(windows)]
    if !once
        && matches!(loaded, Loaded::Existing)
        && settings.setup_done
        && !settings.nvidia_checked
        && nvidia::offer()
    {
        settings.nvidia_checked = true;
        if let Err(e) = settings.save() {
            eprintln!("{e}");
        }
    }
    let mut status = None;
    match loaded {
        Loaded::FirstRun => open_settings = true,
        Loaded::Existing => {}
        Loaded::Broken(e) => {
            status = Some((format!("{e} \u{2014} using defaults"), true));
            open_settings = true;
        }
    }

    #[allow(unused_mut)]
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let event_loop = builder.build().expect("failed to create event loop");
    event_loop.set_control_flow(ControlFlow::Wait);
    #[cfg(target_os = "macos")]
    macos::ask_for_screen_recording();
    let proxy = event_loop.create_proxy();
    // As Windows does for its second snapr (`tray::signal_running_instance`).
    #[cfg(unix)]
    if lock.is_some() {
        let proxy = Mutex::new(proxy.clone());
        show_request::listen(move || {
            let _ = proxy.lock().unwrap().send_event(UserEvent::Tray(TrayAction::Recent));
        });
    }
    // Under *System*, windows follow the desktop's style (see `theme::preference`).
    #[cfg(target_os = "linux")]
    {
        let proxy = Mutex::new(proxy.clone());
        portal::watch_dark_style(move |dark| {
            theme::set_desktop_dark(dark);
            let _ = proxy.lock().unwrap().send_event(UserEvent::DesktopStyleChanged);
        });
    }
    // Development builds are restarted too often to check each time.
    if !once && !cfg!(debug_assertions) {
        let proxy = Mutex::new(proxy.clone());
        update::schedule(move || {
            let _ = proxy.lock().unwrap().send_event(UserEvent::UpdateDue);
        });
    }

    if !once {
        let problems = Mutex::new(proxy.clone());
        hotkey::on_problem(move |e| {
            let _ = problems.lock().unwrap().send_event(UserEvent::HotkeyProblem(e));
        });
        let keys = Mutex::new(proxy.clone());
        hotkey::on_keys_changed(move || {
            let _ = keys.lock().unwrap().send_event(UserEvent::HotkeyKeysChanged);
        });
    }
    let mut hotkey_failures = Vec::new();
    let hotkeys = (!once).then(|| {
        let mut h = Hotkeys::new(proxy.clone(), hotkey::CAPTURE, "Capture region", || UserEvent::Hotkey);
        if let Err(e) = h.set_optional(&settings.hotkey) {
            hotkey_failures.push((hotkey::CAPTURE.to_string(), e));
        }
        h
    });
    let record_hotkeys = (!once).then(|| {
        let mut h = Hotkeys::new(proxy.clone(), hotkey::RECORD, "Record region", || {
            UserEvent::RecordHotkey
        });
        if let Err(e) = h.set_optional(&settings.record_hotkey) {
            hotkey_failures.push((hotkey::RECORD.to_string(), format!("Record hotkey: {e}")));
        }
        h
    });
    let tool_hotkeys = if once {
        Vec::new()
    } else {
        let (hotkeys, failures) = tool_hotkeys(&proxy, &settings.tool_hotkeys);
        hotkey_failures.extend(failures);
        hotkeys
    };
    if let Some((_, e)) = hotkey_failures.first() {
        status = Some((e.clone(), true));
        open_settings = true;
    }
    // Asked for from the window, as GNOME only asks the focused app, and a
    // capture from the hotkey or the tray has no snapr window focused.
    #[cfg(target_os = "linux")]
    if !once && portal::gnome() && portal::screenshots_blocked() {
        status.get_or_insert((portal::SCREENSHOTS_OFF.into(), true));
        open_settings = true;
    }

    let config = output_config(&settings).unwrap_or_else(|e| {
        status = Some((format!("{e} \u{2014} using default naming"), true));
        open_settings = true;
        output_config(&Settings::default()).expect("default naming is valid")
    });
    let output_proxy = Mutex::new(proxy.clone());
    let output = Output::spawn(
        config,
        // `--once` quits before it's heard about any of it.
        if once { Box::new(|_| {}) } else { Box::new(history::save) },
        Box::new(move |event| {
            let _ = output_proxy
                .lock()
                .unwrap()
                .send_event(UserEvent::Output(event));
        }),
    );

    // Finding the graphics card takes most of a second on some PCs, which
    // the tray, the hotkeys and the first capture's grab needn't wait for.
    #[cfg(windows)]
    let gpu = {
        let mut gpu = gpu::Held::unopened();
        // `--monitor` never draws anything.
        if once_grab.is_none() {
            let proxy = Mutex::new(proxy.clone());
            gpu.open_soon_then(move || {
                let _ = proxy.lock().unwrap().send_event(UserEvent::GpuOpened);
            });
        }
        gpu
    };
    #[cfg(not(windows))]
    let gpu = gpu::Held::new();
    #[cfg(not(windows))]
    if let Some(e) = gpu.error() {
        status = Some((e.to_string(), true));
    }

    if let Some((msg, true)) = &status {
        eprintln!("{msg}");
    }

    let remembered = remembered::Remembered::load();
    let mut app = App {
        proxy,
        settings,
        once,
        once_record,
        once_grab,
        gpu,
        hotkeys,
        record_hotkeys,
        tool_hotkeys,
        hotkey_failures,
        hotkeys_paused: false,
        recording: None,
        finishing: Vec::new(),
        untold: Default::default(),
        recording_lock,
        tray: None,
        tray_progress: None,
        tray_recording: false,
        output,
        sessions: Vec::new(),
        style: remembered.style(),
        magnifier: remembered.magnifier(),
        font_pending: remembered.font().map(String::from),
        remembered,
        main_window: None,
        toast: None,
        pins: Vec::new(),
        markup: None,
        pens: markup::Pens::default(),
        gpu_windows: [0; 6],
        last_event: Instant::now(),
        trimmed: false,
        last_upload: None,
        toast_after_upload: HashMap::new(),
        redact_picture: Default::default(),
        capture_at: None,
        record_at: None,
        restore_main_window: false,
        #[cfg(target_os = "macos")]
        focus_back: None,
        chime_on_copy: false,
        status,
        last_capture: None,
        last_region: None,
        open_settings_on_start: open_settings || moved_from.is_some(),
        open_recent_on_start: moved_from.is_some() && !open_settings,
        stats: stats::Stats::load(),
        update: update::Status::default(),
        restart: false,
        #[cfg(windows)]
        moved_to: None,
        #[cfg(windows)]
        upload_on_start: uploads,
    };
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("event loop error: {e}");
    }
    app.output.flush();
    // After the last copy, with `--once` or `--record`.
    #[cfg(target_os = "linux")]
    clipboard_holder::hand_off();
    hotkey::release();
    #[cfg(windows)]
    let moved_to = app.moved_to.take();
    #[cfg(not(windows))]
    let moved_to = None::<()>;
    if app.restart || moved_to.is_some() {
        // Let go of the tray icon and the single-instance lock first, or the
        // new copy would hand over to this one and quit.
        drop(app);
        drop(lock);
        #[cfg(windows)]
        let started = match moved_to {
            Some((installed, settings)) => install::relaunch(&installed, settings),
            None => update::restart(),
        };
        #[cfg(not(windows))]
        let started = update::restart();
        if let Err(e) = started {
            eprintln!("{e}");
        }
    }
}
