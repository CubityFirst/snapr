//! User settings, stored as TOML in the OS config folder.

use std::path::{Path, PathBuf};

use livesplit_hotkey::Hotkey;
use serde::{Deserialize, Serialize};

use crate::annotate::Tool;
use crate::naming::{Naming, Template, migrate_legacy};
use crate::pomf::PomfTarget;
use crate::atomic;
use crate::upload::{Body, Progress, S3Target, Target, encode_path};

pub const DEFAULT_HOTKEY: &str = "Alt + Shift + KeyS";
pub const DEFAULT_RECORD_HOTKEY: &str = "Alt + Shift + KeyV";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub hotkey: String,
    /// Starts recording a region, and stops it. Empty: no hotkey.
    pub record_hotkey: String,
    /// Base folder screenshots are saved in.
    pub folder: String,
    /// Sub-folder template, e.g. `%pn/%y-%mo`.
    pub subfolder: String,
    /// File name template, `.png` is added.
    pub file_name: String,
    /// Save each screenshot to the folder above.
    pub save_to_folder: bool,
    pub copy_to_clipboard: bool,
    /// After uploading, copy the link to the clipboard (replacing the image).
    pub copy_link: bool,
    /// The upload destination (by id) whose link is copied and kept; empty
    /// for whichever finishes first.
    pub link_from: String,
    /// S3-compatible upload destinations.
    pub uploads: Vec<Upload>,
    /// Show the annotation toolbar while capturing. Either way, releasing a
    /// region drag takes the screenshot.
    pub annotate: bool,
    /// Shutter sound on capture, chime/error sounds for results.
    pub play_sounds: bool,
    /// How loud those sounds are, in percent.
    pub sound_volume: u8,
    /// Pop up a preview in the corner of the screen after each capture.
    pub show_toast: bool,
    /// How big that preview is.
    pub toast_size: ToastSize,
    /// Draw the mouse buttons in that preview, rather than naming them.
    pub toast_icons: bool,
    /// Overlay frame-rate limit; 0 matches each monitor's refresh rate.
    pub overlay_fps: u32,
    /// What's shown beside the crosshair while selecting a region.
    pub crosshair_info: CrosshairInfo,
    pub color_picker: ColorPicker,
    /// How the Draw on the screen hotkey works.
    pub draw_hotkey: DrawHotkey,
    /// The picture the image redaction tool covers areas with; empty draws
    /// black boxes.
    pub redact_image: String,
    /// Squash or stretch the redaction image to each area's shape, rather
    /// than keeping its proportions and cropping it.
    pub redact_stretch: bool,
    /// Frame rate of screen recordings.
    pub record_fps: u32,
    /// File format of screen recordings.
    pub record_format: RecordFormat,
    /// Record displays in HDR mode in HDR (HDR10; Windows, MP4 only).
    pub record_hdr: bool,
    /// Encode MP4 (H.264) and WebM recordings with FFmpeg rather than the
    /// system's encoder (Windows and macOS; Linux always uses FFmpeg).
    pub record_with_ffmpeg: bool,
    /// The FFmpeg program videos are encoded and decoded with on Linux, and
    /// recordings encoded with when `record_with_ffmpeg` is on; empty finds
    /// it on PATH.
    pub ffmpeg_path: String,
    /// How FFmpeg encodes recordings.
    pub ffmpeg: FfmpegOptions,
    /// Record what's playing along with the screen.
    pub record_system_audio: bool,
    /// Draw the mouse pointer into recordings.
    pub record_cursor: bool,
    /// Draw the mouse pointer into screenshots (Windows).
    pub screenshot_cursor: bool,
    /// Record a microphone along with the screen.
    pub record_microphone: bool,
    /// The microphone's name; empty for the system default.
    pub microphone: String,
    /// Global hotkeys that run a tool straight away.
    pub tool_hotkeys: Vec<ToolHotkey>,
    /// Single keys inside snapr's own windows: the capture overlay's tools,
    /// a pinned image's zoom. Boxed: there are a lot of them, and settings
    /// are passed around by value.
    pub keys: Box<Keys>,
    /// How upload speeds are shown.
    pub speed_unit: SpeedUnit,
    /// Show the percentage uploaded on the tray icon, above its progress bar.
    pub tray_percentage: bool,
    /// What left-clicking the tray (menu bar) icon does.
    pub tray_click: TrayClick,
    /// What double-clicking it does, if anything. While it does something, a
    /// single click waits a moment to be sure it isn't the first of two.
    pub tray_double_click: Option<TrayClick>,
    /// The tray icon's colour (Windows and Linux; macOS tints its menu bar
    /// icons itself).
    pub tray_icon: TrayIconStyle,
    /// Light or dark windows, or whichever the system is in.
    pub theme: Theme,
    /// Look for a new release now and then, and install it.
    pub check_for_updates: bool,
    /// Start snapr when you sign in (Windows and Linux; the name is from
    /// before Linux had it). On Linux the autostart entry is what counts:
    /// this is read back from it on starting.
    pub start_with_windows: bool,
    /// Keep a shortcut to snapr in the Start menu (Windows).
    pub start_menu: bool,
    /// Keep a shortcut to snapr on the desktop (Windows). The shortcut is
    /// what counts: this is read back from it on starting.
    pub desktop_shortcut: bool,
    /// "Upload with Snapr" on File Explorer's right-click menu (Windows).
    pub explorer_menu: bool,
    /// First-time setup was finished or skipped. Config files from before
    /// it existed don't have it, which counts as done.
    pub setup_done: bool,
    /// snapr has kept NVIDIA's in-game overlay out of itself, or been told
    /// not to (Windows, `nvidia::offer`).
    pub nvidia_checked: bool,
}

/// Single keys that work inside snapr's own windows (see `crate::keys`).
/// Each is a key's name, as hotkeys name them (`KeyP`, `Equal`, `Digit0`);
/// empty for none, which stays none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keys {
    /// Ctrl and + / - / 0 zoom the main window's text and controls.
    pub window_zoom: bool,
    /// Picking a tool in the capture overlay.
    pub tools: ToolKeys,
    /// A pinned image's keys.
    pub pin: PinKeys,
}

impl Default for Keys {
    fn default() -> Self {
        Self {
            window_zoom: true,
            tools: ToolKeys::default(),
            pin: PinKeys::default(),
        }
    }
}

/// The capture overlay's keys for its tools. Pen has two (F for freehand).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolKeys {
    pub select: String,
    pub pen: String,
    pub pen_alt: String,
    pub line: String,
    pub arrow: String,
    pub text: String,
    pub step: String,
    pub rect: String,
    pub ellipse: String,
    pub highlighter: String,
    pub blur: String,
    pub pixelate: String,
    pub image: String,
    pub eraser: String,
    pub clip: String,
}

impl Default for ToolKeys {
    fn default() -> Self {
        let k = |s: &str| s.to_string();
        Self {
            select: k("KeyS"),
            pen: k("KeyP"),
            pen_alt: k("KeyF"),
            line: k("KeyL"),
            arrow: k("KeyA"),
            text: k("KeyT"),
            step: k("KeyN"),
            rect: k("KeyR"),
            ellipse: k("KeyE"),
            highlighter: k("KeyH"),
            blur: k("KeyB"),
            pixelate: k("KeyX"),
            image: k("KeyI"),
            eraser: k("KeyD"),
            clip: k("KeyC"),
        }
    }
}

/// The tool keys' rows in Settings, in `ToolKeys::all`'s order: the id the
/// search points them out by, and their titles.
pub const TOOL_KEY_ROWS: [(&str, &str); 15] = [
    ("key-tool-select", "Select a region"),
    ("key-tool-pen", "Pen"),
    ("key-tool-pen-alt", "Pen (second key)"),
    ("key-tool-line", "Line"),
    ("key-tool-arrow", "Arrow"),
    ("key-tool-text", "Text"),
    ("key-tool-step", "Step"),
    ("key-tool-rect", "Box"),
    ("key-tool-ellipse", "Ellipse"),
    ("key-tool-highlighter", "Highlighter"),
    ("key-tool-blur", "Blur"),
    ("key-tool-pixelate", "Pixelate"),
    ("key-tool-image", "Image redaction"),
    ("key-tool-eraser", "Smart eraser"),
    ("key-tool-clip", "Clip"),
];

impl ToolKeys {
    /// Each key and the tool it picks.
    pub fn all(&self) -> [(Tool, &str); 15] {
        [
            (Tool::Select, &self.select),
            (Tool::Pen, &self.pen),
            (Tool::Pen, &self.pen_alt),
            (Tool::Line, &self.line),
            (Tool::Arrow, &self.arrow),
            (Tool::Text, &self.text),
            (Tool::Step, &self.step),
            (Tool::Rect, &self.rect),
            (Tool::Ellipse, &self.ellipse),
            (Tool::Highlighter, &self.highlighter),
            (Tool::Blur, &self.blur),
            (Tool::Pixelate, &self.pixelate),
            (Tool::Image, &self.image),
            (Tool::Eraser, &self.eraser),
            (Tool::Clip, &self.clip),
        ]
    }

    /// The keys to edit, in [`Self::all`]'s order.
    pub fn all_mut(&mut self) -> [&mut String; 15] {
        [
            &mut self.select,
            &mut self.pen,
            &mut self.pen_alt,
            &mut self.line,
            &mut self.arrow,
            &mut self.text,
            &mut self.step,
            &mut self.rect,
            &mut self.ellipse,
            &mut self.highlighter,
            &mut self.blur,
            &mut self.pixelate,
            &mut self.image,
            &mut self.eraser,
            &mut self.clip,
        ]
    }

    /// The tool `code` picks, if any.
    pub fn tool_for(&self, code: winit::keyboard::KeyCode) -> Option<Tool> {
        self.all().into_iter().find(|(_, k)| crate::keys::matches(k, code)).map(|(t, _)| t)
    }

    /// The keys that pick `tool`, shown, e.g. "P or F"; `None` without any.
    pub fn label(&self, tool: Tool) -> Option<String> {
        crate::keys::labels(self.all().into_iter().filter(|(t, _)| *t == tool).map(|(_, k)| k))
    }
}

/// A pinned image's keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PinKeys {
    /// Keep it on top of other windows, or not.
    pub on_top: String,
    pub zoom_in: String,
    pub zoom_out: String,
    /// Back to its real size.
    pub zoom_reset: String,
}

impl Default for PinKeys {
    fn default() -> Self {
        Self {
            on_top: "KeyT".into(),
            zoom_in: "Equal".into(),
            zoom_out: "Minus".into(),
            zoom_reset: "Digit0".into(),
        }
    }
}

/// The pin keys' rows in Settings, in `PinKeys::all_mut`'s order.
pub const PIN_KEY_ROWS: [(&str, &str); 4] = [
    ("key-pin-on-top", "Keep on top, or not"),
    ("key-pin-zoom-in", "Zoom in"),
    ("key-pin-zoom-out", "Zoom out"),
    ("key-pin-zoom-reset", "Back to real size"),
];

impl PinKeys {
    pub fn all(&self) -> [&str; 4] {
        [&self.on_top, &self.zoom_in, &self.zoom_out, &self.zoom_reset]
    }

    pub fn all_mut(&mut self) -> [&mut String; 4] {
        [&mut self.on_top, &mut self.zoom_in, &mut self.zoom_out, &mut self.zoom_reset]
    }
}

/// Details shown beside the crosshair while selecting a region. The colour
/// picker always shows the magnifier and colour, and the position if it's on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CrosshairInfo {
    /// The pixel's position on the screen.
    pub position: bool,
    /// The pixel's colour.
    pub color: bool,
    /// The pixels around the cursor, enlarged.
    pub magnifier: bool,
    /// What the mouse wheel does to the magnifier (the colour picker's too).
    pub scroll: MagnifierScroll,
}

impl CrosshairInfo {
    pub fn any(self) -> bool {
        self.position || self.color || self.magnifier
    }
}

/// How a picked colour is copied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorFormat {
    /// `#3D9BFF`
    #[default]
    Hex,
    /// `3D9BFF`
    HexBare,
    /// `rgb(61, 155, 255)`
    Rgb,
    /// `61, 155, 255`
    RgbBare,
    /// `hsl(211, 100%, 62%)`
    Hsl,
}

impl ColorFormat {
    pub const ALL: [ColorFormat; 5] = [
        ColorFormat::Hex,
        ColorFormat::HexBare,
        ColorFormat::Rgb,
        ColorFormat::RgbBare,
        ColorFormat::Hsl,
    ];
}

/// The colour picker tool's settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorPicker {
    /// What's copied when a colour is picked.
    pub copy_as: ColorFormat,
    /// Show the colour on the Tools page after picking it with a hotkey or
    /// from the tray. Picked from the page, it's always shown there.
    pub show_window: bool,
}

/// How the Draw on the screen hotkey works.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrawHotkey {
    /// Draw while it's held; letting go clears the drawing away.
    #[default]
    Hold,
    /// Press it to start drawing, and again to stop.
    Toggle,
}

/// What scrolling over the magnifier does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MagnifierScroll {
    /// The same size pixels in a bigger or smaller magnifier, down to hiding
    /// it.
    #[default]
    Resize,
    /// Fewer, bigger pixels in the same size magnifier, or more, smaller ones.
    Zoom,
}

/// Recordings as MP4 (H.264 + AAC; plays everywhere), MP4 with AV1 video
/// (sharper for the size; Windows with a GPU that encodes AV1) or WebM
/// (VP9 + Opus; Windows and Linux only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordFormat {
    #[default]
    Mp4,
    Av1,
    Webm,
}

impl RecordFormat {
    /// The file extension, falling back to MP4 where WebM can't be made.
    pub fn extension(self) -> &'static str {
        match self {
            RecordFormat::Webm if crate::encode::webm_supported() => "webm",
            _ => "mp4",
        }
    }
}

/// How FFmpeg encodes recordings: x264 for MP4, libvpx for WebM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FfmpegOptions {
    /// x264's preset, one of `X264_PRESETS`: slower ones make smaller files
    /// at the same quality, for more CPU.
    pub x264_preset: String,
    /// x264's constant rate factor, 0 (lossless) to 51: lower is better
    /// quality and bigger files.
    pub x264_crf: u8,
    /// libvpx's speed (`-cpu-used`), 0 (slowest, smallest files) to 8.
    pub vp9_speed: u8,
    /// libvpx's constant rate factor, 0 to 63: lower is better quality and
    /// bigger files, up to the usual bit rate.
    pub vp9_crf: u8,
    /// More arguments for the output, after snapr's own (so they win), split
    /// like a shell command line.
    pub extra_args: String,
}

impl Default for FfmpegOptions {
    fn default() -> Self {
        Self {
            x264_preset: "veryfast".into(),
            x264_crf: 23,
            vp9_speed: 8,
            vp9_crf: 32,
            extra_args: String::new(),
        }
    }
}

impl FfmpegOptions {
    pub const X264_PRESETS: &[&str] = &[
        "ultrafast",
        "superfast",
        "veryfast",
        "faster",
        "fast",
        "medium",
        "slow",
        "slower",
        "veryslow",
    ];

    /// `extra_args` split into separate arguments.
    pub fn extra_args(&self) -> Result<Vec<String>, String> {
        shlex::split(&self.extra_args).ok_or_else(|| "a quote isn't closed".into())
    }
}

/// Upload speeds in bytes (MB/s, like file sizes) or bits (Mbps, like
/// internet plans).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeedUnit {
    #[default]
    Bytes,
    Bits,
}

/// A global hotkey that runs one of the tools.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolHotkey {
    pub action: ToolAction,
    /// e.g. `Ctrl + Shift + KeyC`.
    pub hotkey: String,
}

impl ToolHotkey {
    /// The id of the `i`th of `list`'s hotkeys (see `GlobalHotkey::new`),
    /// the same each run: e.g. `tool-pick-color`, `tool-pick-color-2`.
    pub fn id(list: &[ToolHotkey], i: usize) -> String {
        let action = list[i].action;
        let nth = list[..=i].iter().filter(|t| t.action == action).count();
        match nth {
            1 => format!("tool-{}", action.id()),
            n => format!("tool-{}-{n}", action.id()),
        }
    }
}

/// A tool, or a capture with nothing to pick, that can be given a hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAction {
    PickColor,
    ScanQr,
    PinRegion,
    /// Screenshot the display the focused window is on.
    CaptureDisplay,
    /// Screenshot the same region as the last screenshot.
    CaptureLastRegion,
    /// Screenshot the focused window.
    CaptureWindow,
    /// Screenshot every display.
    CaptureEverything,
    /// Upload what's on the clipboard: copied files, an image or text.
    UploadClipboard,
    /// Draw over the live screen until the hotkey is let go of.
    DrawOnScreen,
}

impl ToolAction {
    /// The tools (the tray's Tools menu, the Tools hotkeys).
    pub const ALL: [ToolAction; 5] = [
        ToolAction::PickColor,
        ToolAction::ScanQr,
        ToolAction::PinRegion,
        ToolAction::UploadClipboard,
        ToolAction::DrawOnScreen,
    ];

    /// The captures that can have a hotkey besides region and record.
    pub const CAPTURES: [ToolAction; 4] = [
        ToolAction::CaptureDisplay,
        ToolAction::CaptureLastRegion,
        ToolAction::CaptureWindow,
        ToolAction::CaptureEverything,
    ];

    pub fn is_capture(self) -> bool {
        Self::CAPTURES.contains(&self)
    }

    /// Names the tool in its hotkey's id, which has to stay the same.
    pub fn id(self) -> &'static str {
        match self {
            ToolAction::PickColor => "pick-color",
            ToolAction::ScanQr => "scan-qr",
            ToolAction::PinRegion => "pin-region",
            ToolAction::CaptureDisplay => "capture-display",
            ToolAction::CaptureLastRegion => "capture-last-region",
            ToolAction::CaptureWindow => "capture-window",
            ToolAction::CaptureEverything => "capture-everything",
            ToolAction::UploadClipboard => "upload-clipboard",
            ToolAction::DrawOnScreen => "draw-on-screen",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ToolAction::PickColor => crate::locale::spelled!("Pick a colour"),
            ToolAction::ScanQr => "Read a QR code",
            ToolAction::PinRegion => "Pin a region to the screen",
            ToolAction::CaptureDisplay => "Capture active display",
            ToolAction::CaptureLastRegion => "Capture last region",
            ToolAction::CaptureWindow => "Capture active window",
            ToolAction::CaptureEverything => "Capture fullscreen",
            ToolAction::UploadClipboard => "Upload the clipboard",
            ToolAction::DrawOnScreen => "Draw on the screen",
        }
    }
}

/// What left-clicking the tray icon (the menu bar item on macOS) does. A
/// right-click always shows the menu.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayClick {
    /// Open the main window on Recent. On macOS too, though menu bar items
    /// normally show their menu: people expected snapr there.
    #[default]
    Open,
    /// Show the menu, as a right-click does (Windows and macOS).
    Menu,
    Capture,
    /// Start recording a region, or stop the recording in progress.
    Record,
    Tool(ToolAction),
}

impl TrayClick {
    /// The choices this platform's tray can make: Linux's always shows the
    /// menu on a right-click and never on a left one.
    pub fn all() -> Vec<TrayClick> {
        let mut all = vec![TrayClick::Open];
        if !cfg!(target_os = "linux") {
            all.push(TrayClick::Menu);
        }
        all.extend([TrayClick::Capture, TrayClick::Record]);
        all.extend(ToolAction::ALL.map(TrayClick::Tool));
        all
    }

    /// The choices for a double-click, after doing nothing: the same, but
    /// for the menu, which a single click or a right-click is quicker for.
    pub fn all_double() -> Vec<TrayClick> {
        let mut all = Self::all();
        all.retain(|&c| c != TrayClick::Menu);
        all
    }

    /// What a double-click does, or that it does nothing.
    pub fn double_label(double: Option<TrayClick>) -> &'static str {
        double.map_or("Does nothing", Self::label)
    }

    pub fn label(self) -> &'static str {
        match self {
            TrayClick::Open => "Opens snapr",
            TrayClick::Menu => "Shows the menu",
            TrayClick::Capture => "Captures a region",
            TrayClick::Record => "Records a region",
            TrayClick::Tool(ToolAction::PickColor) => crate::locale::spelled!("Picks a colour"),
            TrayClick::Tool(ToolAction::ScanQr) => "Reads a QR code",
            TrayClick::Tool(ToolAction::PinRegion) => "Pins a region to the screen",
            TrayClick::Tool(ToolAction::CaptureDisplay) => "Captures the active display",
            TrayClick::Tool(ToolAction::CaptureLastRegion) => "Captures the last region",
            TrayClick::Tool(ToolAction::CaptureWindow) => "Captures the active window",
            TrayClick::Tool(ToolAction::CaptureEverything) => "Captures everything",
            TrayClick::Tool(ToolAction::UploadClipboard) => "Uploads the clipboard",
            TrayClick::Tool(ToolAction::DrawOnScreen) => "Lets you draw on the screen",
        }
    }
}

/// The tray icon's colour: the app's blue, or plain white or black like the
/// system's own icons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayIconStyle {
    #[default]
    Blue,
    /// White on a dark taskbar, black on a light one, following the system
    /// theme as it changes (Windows).
    Taskbar,
    White,
    Black,
}

impl TrayIconStyle {
    /// The styles this platform's tray can show: only Windows says what
    /// colour its taskbar is.
    pub fn all() -> Vec<TrayIconStyle> {
        let mut all = vec![TrayIconStyle::Blue];
        if cfg!(windows) {
            all.push(TrayIconStyle::Taskbar);
        }
        all.extend([TrayIconStyle::White, TrayIconStyle::Black]);
        all
    }

    pub fn label(self) -> &'static str {
        match self {
            TrayIconStyle::Blue => "Blue",
            TrayIconStyle::Taskbar => "Match taskbar",
            TrayIconStyle::White => "White",
            TrayIconStyle::Black => "Black",
        }
    }
}

/// How big the preview in the corner is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToastSize {
    /// The picture, with what clicking does under it.
    #[default]
    Large,
    /// A thumbnail, with the link and what clicking does beside it.
    Compact,
}

impl ToastSize {
    pub const ALL: [ToastSize; 2] = [ToastSize::Large, ToastSize::Compact];

    pub fn label(self) -> &'static str {
        match self {
            ToastSize::Large => "Large",
            ToastSize::Compact => "Compact",
        }
    }
}

/// The theme snapr's windows are in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Light or dark as the system is, changing when it does.
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Theme::System => "System",
            Theme::Light => "Light",
            Theme::Dark => "Dark",
        }
    }

    pub fn preference(self) -> egui::ThemePreference {
        match self {
            Theme::System => egui::ThemePreference::System,
            Theme::Light => egui::ThemePreference::Light,
            Theme::Dark => egui::ThemePreference::Dark,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: DEFAULT_HOTKEY.into(),
            record_hotkey: DEFAULT_RECORD_HOTKEY.into(),
            folder: default_folder().display().to_string(),
            subfolder: "%y-%mo".into(),
            file_name: "%rna{10}".into(),
            save_to_folder: true,
            copy_to_clipboard: true,
            copy_link: true,
            link_from: String::new(),
            uploads: Vec::new(),
            annotate: true,
            play_sounds: true,
            sound_volume: 100,
            show_toast: true,
            toast_size: ToastSize::default(),
            toast_icons: false,
            overlay_fps: 0,
            crosshair_info: CrosshairInfo::default(),
            color_picker: ColorPicker::default(),
            draw_hotkey: DrawHotkey::default(),
            redact_image: String::new(),
            redact_stretch: false,
            record_fps: 30,
            record_format: RecordFormat::default(),
            record_hdr: true,
            record_with_ffmpeg: false,
            ffmpeg_path: String::new(),
            ffmpeg: FfmpegOptions::default(),
            record_cursor: true,
            screenshot_cursor: true,
            record_system_audio: false,
            record_microphone: false,
            microphone: String::new(),
            tool_hotkeys: Vec::new(),
            keys: Box::default(),
            speed_unit: SpeedUnit::default(),
            tray_percentage: false,
            tray_click: TrayClick::default(),
            tray_double_click: None,
            tray_icon: TrayIconStyle::default(),
            theme: Theme::default(),
            check_for_updates: true,
            start_with_windows: false,
            start_menu: true,
            desktop_shortcut: false,
            explorer_menu: false,
            setup_done: true,
            nvidia_checked: false,
        }
    }
}

pub enum Loaded {
    FirstRun,
    Existing,
    /// The file exists but couldn't be read; defaults are used instead.
    Broken(String),
}

impl Settings {
    /// `SNAPR_CONFIG_DIR` overrides the location, e.g. for a portable copy or
    /// to run a second, independent instance.
    pub fn config_dir() -> Option<PathBuf> {
        if let Some(dir) = std::env::var_os("SNAPR_CONFIG_DIR") {
            return Some(PathBuf::from(dir));
        }
        Some(dirs::config_dir()?.join("snapr"))
    }

    /// Whether `SNAPR_CONFIG_DIR` gives this copy a config folder of its own.
    #[cfg(any(windows, target_os = "linux"))]
    pub fn own_config_dir() -> bool {
        std::env::var_os("SNAPR_CONFIG_DIR").is_some()
    }

    fn path() -> Option<PathBuf> {
        Some(Self::config_dir()?.join("config.toml"))
    }

    pub fn load() -> (Self, Loaded) {
        Self::load_from(Self::path().as_deref())
    }

    fn load_from(path: Option<&Path>) -> (Self, Loaded) {
        let first_run = || {
            let s = Self {
                setup_done: false,
                ..Self::default()
            };
            (s, Loaded::FirstRun)
        };
        let Some(path) = path else {
            return first_run();
        };
        match atomic::read(path) {
            Ok(None) => first_run(),
            Err(e) => (
                Self::default(),
                Loaded::Broken(format!("couldn't read {}{}: {e}", path.display(), atomic::kept(path))),
            ),
            Ok(Some(text)) => match toml::from_str::<Self>(&text) {
                Ok(mut s) => {
                    s.migrate_templates();
                    // Saved, or the new ids would change every launch and
                    // lose track of what was uploaded under them.
                    if s.fix_duplicate_ids() > 0
                        && let Err(e) = s.save_to(path)
                    {
                        eprintln!("{e}");
                    }
                    (s, Loaded::Existing)
                }
                Err(e) => (
                    Self::default(),
                    Loaded::Broken(format!("couldn't parse {}{}: {e}", path.display(), atomic::kept(path))),
                ),
            },
        }
    }

    /// Gives a new id to each upload destination whose id an earlier one
    /// already has (the first keeps it), so no two share a stored key.
    /// Returns how many changed.
    pub(crate) fn fix_duplicate_ids(&mut self) -> usize {
        let mut seen = std::collections::HashSet::new();
        let mut fixed = 0;
        for u in &mut self.uploads {
            if !seen.insert(u.id.clone()) {
                eprintln!("upload destination {} had a duplicate id; it gets a new one", u.name);
                u.id = new_upload_id();
                seen.insert(u.id.clone());
                fixed += 1;
            }
        }
        fixed
    }

    /// Rewrites templates from the old `{random}` syntax to ShareX's `%rna{10}`.
    fn migrate_templates(&mut self) {
        for t in [&mut self.subfolder, &mut self.file_name]
            .into_iter()
            .chain(self.uploads.iter_mut().map(|u| &mut u.key_template))
        {
            *t = migrate_legacy(t);
        }
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::path().ok_or("no config folder on this system")?)
    }

    fn save_to(&self, path: &Path) -> Result<(), String> {
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        atomic::write(path, text).map_err(|e| format!("couldn't write {}: {e}", path.display()))
    }

    /// The sound to record with the screen.
    pub fn audio_sources(&self) -> Vec<crate::audio::Source> {
        let mut sources = Vec::new();
        if self.record_system_audio {
            sources.push(crate::audio::Source::System);
        }
        if self.record_microphone {
            sources.push(crate::audio::Source::Microphone(
                self.microphone.trim().to_string(),
            ));
        }
        sources
    }

    pub fn naming(&self) -> Result<Naming, String> {
        Ok(Naming {
            dir: PathBuf::from(&self.folder),
            subdir: self
                .subfolder
                .parse::<Template>()
                .map_err(|e| format!("Sub-folder: {e}"))?,
            name: self
                .file_name
                .parse::<Template>()
                .map_err(|e| format!("File name: {e}"))?,
        })
    }
}

/// The kind of service an upload destination is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadKind {
    /// An S3-compatible bucket.
    #[default]
    S3,
    /// A Pomf-compatible file host (version 1 of its API).
    Pomf,
}

impl UploadKind {
    /// How it's written in the config file and credential names.
    pub fn slug(self) -> &'static str {
        match self {
            UploadKind::S3 => "s3",
            UploadKind::Pomf => "pomf",
        }
    }
}

/// A new destination's id: 12 lower-case letters and digits, drawn from a
/// generator of its own seeded by the OS, as the shared one is reseeded to
/// draw previews the same each frame.
fn new_upload_id() -> String {
    use std::hash::BuildHasher;
    let seed = std::collections::hash_map::RandomState::new().hash_one(0u8);
    let mut rng = fastrand::Rng::with_seed(seed);
    (0..12)
        .map(|_| rng.alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

/// Where screenshots are uploaded to: an S3-compatible bucket, whose secret
/// key is kept in the OS credential store under `id`, or a Pomf host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Upload {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub kind: UploadKind,
    /// The storage endpoint, or for Pomf the upload address (e.g.
    /// `https://pomf.lain.la/upload.php`).
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    /// Object key template, using the file-name placeholders; `.png` is added.
    /// Pomf hosts are sent its last part as the file name, which most
    /// replace with their own.
    pub key_template: String,
    /// Base for links, e.g. `https://pub-xxxx.r2.dev` or a custom domain.
    /// Empty uses the storage endpoint's own URL, or the link the Pomf host
    /// gives.
    pub public_url: String,
    pub path_style: bool,
    /// Include a hash of the file in the request signature.
    pub signed_payload: bool,
    /// Parts of a large upload sent at the same time.
    pub parallel_parts: u32,
}

impl Default for Upload {
    fn default() -> Self {
        Self {
            id: new_upload_id(),
            name: "S3".into(),
            enabled: true,
            kind: UploadKind::S3,
            endpoint: String::new(),
            region: "us-east-1".into(),
            bucket: String::new(),
            access_key_id: String::new(),
            key_template: "%y-%mo/%rna{10}".into(),
            public_url: String::new(),
            path_style: false,
            signed_payload: false,
            parallel_parts: crate::upload::DEFAULT_CONCURRENCY,
        }
    }
}

impl Upload {
    /// A new Pomf destination.
    pub fn pomf() -> Self {
        Self {
            name: "Pomf".into(),
            kind: UploadKind::Pomf,
            key_template: "%rna{10}".into(),
            ..Self::default()
        }
    }

    /// Whether it needs a secret key from the credential store.
    pub fn needs_secret(&self) -> bool {
        self.kind == UploadKind::S3
    }

    /// Whether what's uploaded there can be deleted again.
    pub fn deletable(&self) -> bool {
        self.kind == UploadKind::S3
    }

    /// Checks the fields; returns the parsed key template.
    pub fn validate(&self) -> Result<Template, String> {
        let endpoint = self.endpoint.trim();
        if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
            return Err(match self.kind {
                UploadKind::S3 => "Endpoint should start with https://",
                UploadKind::Pomf => "Upload URL should start with https://",
            }
            .into());
        }
        if self.kind == UploadKind::S3 {
            if self.bucket.trim().is_empty() {
                return Err("Bucket is required".into());
            }
            if self.access_key_id.trim().is_empty() {
                return Err("Access key ID is required".into());
            }
        }
        let public = self.public_url.trim();
        if !(public.is_empty() || public.starts_with("https://") || public.starts_with("http://")) {
            return Err("Public URL should start with https://".into());
        }
        self.key_template.parse::<Template>().map_err(|e| match self.kind {
            UploadKind::S3 => format!("Object key: {e}"),
            UploadKind::Pomf => format!("File name: {e}"),
        })
    }

    /// Where its files go; the secret key is only used for S3.
    pub fn target(&self, secret_access_key: String) -> Target {
        match self.kind {
            UploadKind::S3 => Target::S3(self.s3_target(secret_access_key)),
            UploadKind::Pomf => Target::Pomf(PomfTarget {
                url: self.endpoint.trim().to_string(),
                public_url: self.public_url.trim().to_string(),
            }),
        }
    }

    /// Uploads `body` to `target` (from [`Self::target`]) as `key`, following
    /// along in `progress`. Returns its link. Unless `overwrite`, it fails
    /// rather than replace what's at `key` in a bucket; Pomf hosts never
    /// replace anything.
    pub fn put(
        &self,
        target: &Target,
        key: &str,
        body: &Body,
        content_type: &str,
        overwrite: bool,
        progress: &Progress,
    ) -> Result<String, String> {
        if crate::policy::uploads_disabled() {
            return Err(crate::policy::UPLOADS_OFF.into());
        }
        match target {
            Target::S3(t) => {
                t.put_object(key, body, content_type, overwrite, progress)?;
                self.link(key)
            }
            Target::Pomf(t) => t.upload(key, body, content_type, progress),
        }
    }

    fn s3_target(&self, secret_access_key: String) -> S3Target {
        S3Target {
            endpoint: self.endpoint.trim().to_string(),
            region: if self.region.trim().is_empty() {
                "auto".into()
            } else {
                self.region.trim().to_string()
            },
            bucket: self.bucket.trim().to_string(),
            access_key_id: self.access_key_id.trim().to_string(),
            // A pasted secret often brings a stray space or newline along.
            secret_access_key: secret_access_key.trim().to_string(),
            path_style: self.path_style,
            sign_payload: self.signed_payload,
            concurrency: self.parallel_parts,
            patience: crate::upload::PATIENCE,
            shared: None,
        }
    }

    /// The link to share for an uploaded object.
    pub fn link(&self, key: &str) -> Result<String, String> {
        let public = self.public_url.trim().trim_end_matches('/');
        if public.is_empty() {
            self.s3_target(String::new()).object_url(key)
        } else {
            Ok(format!("{public}/{}", encode_path(key)))
        }
    }
}

pub fn parse_hotkey(s: &str) -> Result<Hotkey, String> {
    s.parse()
        .map_err(|_| format!("not a valid hotkey (expected e.g. \"{DEFAULT_HOTKEY}\")"))
}

pub fn default_folder() -> PathBuf {
    dirs::picture_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("snapr")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However it can't be read, and whatever's saved after, what was in the
    /// file is still there.
    #[test]
    fn settings_that_cant_be_read_arent_lost() {
        let dir = std::env::temp_dir().join(format!("snapr-settings-{}", fastrand::u64(..)));
        let path = dir.join("config.toml");
        let broken = dir.join("config.toml.broken");
        assert!(matches!(Settings::load_from(Some(&path)).1, Loaded::FirstRun));

        // Saved by an editor as something other than UTF-8.
        let latin = b"subfolder = \"Aufnahmen f\xfcr heute\"\n";
        // And with a mistake in it.
        let mistake = b"subfolder = heute\n";
        for contents in [&latin[..], &mistake[..]] {
            let _ = std::fs::remove_dir_all(&dir);
            atomic::write(&path, contents).unwrap();
            let (s, loaded) = Settings::load_from(Some(&path));
            assert!(matches!(loaded, Loaded::Broken(e) if e.contains("config.toml.broken")));
            s.save_to(&path).unwrap();
            assert_eq!(std::fs::read(&broken).unwrap(), contents);
        }

        // Held open by another program while snapr starts.
        let _ = std::fs::remove_dir_all(&dir);
        let mine = Settings { subfolder: "mine".into(), ..Settings::default() };
        mine.save_to(&path).unwrap();
        atomic::while_unreadable(&path, || {
            let (s, loaded) = Settings::load_from(Some(&path));
            assert!(matches!(loaded, Loaded::Broken(_)));
            assert!(s.save_to(&path).is_err());
        });
        assert_eq!(Settings::load_from(Some(&path)).0.subfolder, "mine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_ids_ignore_the_shared_rng() {
        // Previews seed it to draw the same every frame.
        fastrand::seed(7);
        let a = Upload::default();
        fastrand::seed(7);
        let b = Upload::pomf();
        assert_ne!(a.id, b.id);
        assert_eq!(a.id.len(), 12);
    }

    #[test]
    fn duplicate_ids_get_new_ones() {
        let r2 = Upload::default();
        let mut settings = Settings {
            uploads: vec![
                r2.clone(),
                Upload { id: r2.id.clone(), ..Upload::pomf() },
                Upload::pomf(),
            ],
            ..Settings::default()
        };
        let pomf = settings.uploads[2].id.clone();
        assert_eq!(settings.fix_duplicate_ids(), 1);
        assert_eq!(settings.uploads[0].id, r2.id, "the first keeps its id");
        assert_ne!(settings.uploads[1].id, r2.id);
        assert_eq!(settings.uploads[2].id, pomf);
        assert_eq!(settings.fix_duplicate_ids(), 0);
    }

    #[test]
    fn tool_hotkey_ids_number_repeats() {
        let list: Vec<ToolHotkey> = [ToolAction::PickColor, ToolAction::ScanQr, ToolAction::PickColor]
            .into_iter()
            .map(|action| ToolHotkey { action, hotkey: String::new() })
            .collect();
        let ids: Vec<_> = (0..list.len()).map(|i| ToolHotkey::id(&list, i)).collect();
        assert_eq!(ids, ["tool-pick-color", "tool-scan-qr", "tool-pick-color-2"]);
    }

    #[test]
    fn cleared_hotkeys_stay_cleared() {
        let settings = Settings {
            hotkey: String::new(),
            record_hotkey: String::new(),
            ..Settings::default()
        };
        let text = toml::to_string_pretty(&settings).unwrap();
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(back.hotkey, "");
        assert_eq!(back.record_hotkey, "");
        // Missing, they're the defaults.
        let old: Settings = toml::from_str("folder = \"x\"").unwrap();
        assert_eq!(old.hotkey, DEFAULT_HOTKEY);
        assert_eq!(old.record_hotkey, DEFAULT_RECORD_HOTKEY);
    }

    #[test]
    fn tool_hotkeys_round_trip() {
        let settings = Settings {
            tool_hotkeys: vec![ToolHotkey {
                action: ToolAction::PickColor,
                hotkey: "Ctrl + Shift + KeyC".into(),
            }],
            ..Settings::default()
        };
        let text = toml::to_string_pretty(&settings).unwrap();
        assert!(text.contains("[[tool_hotkeys]]"), "{text}");
        assert!(text.contains("action = \"pick_color\""), "{text}");
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
        // Older config files have none.
        let old: Settings = toml::from_str("hotkey = \"Alt + Shift + KeyS\"").unwrap();
        assert!(old.tool_hotkeys.is_empty());
    }

    #[test]
    fn capture_hotkeys_round_trip() {
        let settings = Settings {
            tool_hotkeys: ToolAction::CAPTURES
                .map(|action| ToolHotkey { action, hotkey: String::new() })
                .to_vec(),
            ..Settings::default()
        };
        let text = toml::to_string_pretty(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings, "{text}");
        let ids: std::collections::HashSet<_> = ToolAction::CAPTURES.map(ToolAction::id).into();
        assert_eq!(ids.len(), ToolAction::CAPTURES.len());
    }

    #[test]
    fn tray_click_round_trip() {
        for click in TrayClick::all() {
            let settings = Settings {
                tray_click: click,
                ..Settings::default()
            };
            let text = toml::to_string_pretty(&settings).unwrap();
            assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings, "{text}");
        }
        let old: Settings = toml::from_str("hotkey = \"Alt + Shift + KeyS\"").unwrap();
        assert_eq!(old.tray_click, TrayClick::default());
        let tool: Settings = toml::from_str("tray_click = { tool = \"scan_qr\" }").unwrap();
        assert_eq!(tool.tray_click, TrayClick::Tool(ToolAction::ScanQr));
    }

    #[test]
    fn tray_double_click_round_trip() {
        let old: Settings = toml::from_str("tray_click = \"capture\"").unwrap();
        assert_eq!(old.tray_double_click, None);
        for double in std::iter::once(None).chain(TrayClick::all_double().into_iter().map(Some)) {
            let settings = Settings {
                tray_double_click: double,
                ..Settings::default()
            };
            let text = toml::to_string_pretty(&settings).unwrap();
            assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings, "{text}");
        }
        assert!(!TrayClick::all_double().contains(&TrayClick::Menu));
    }

    #[test]
    fn tray_icon_style_round_trip() {
        let old: Settings = toml::from_str("hotkey = \"Alt + Shift + KeyS\"").unwrap();
        assert_eq!(old.tray_icon, TrayIconStyle::Blue);
        let taskbar: Settings = toml::from_str("tray_icon = \"taskbar\"").unwrap();
        assert_eq!(taskbar.tray_icon, TrayIconStyle::Taskbar);
        let text = toml::to_string_pretty(&taskbar).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), taskbar, "{text}");
    }

    #[test]
    fn theme_round_trip() {
        let old: Settings = toml::from_str("hotkey = \"Alt + Shift + KeyS\"").unwrap();
        assert_eq!(old.theme, Theme::System);
        let light: Settings = toml::from_str("theme = \"light\"").unwrap();
        assert_eq!(light.theme, Theme::Light);
        let text = toml::to_string_pretty(&light).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), light, "{text}");
    }

    #[test]
    fn setup_done_for_older_configs() {
        let old: Settings = toml::from_str("hotkey = \"Alt + Shift + KeyS\"").unwrap();
        assert!(old.setup_done);
        let unfinished: Settings = toml::from_str("setup_done = false").unwrap();
        assert!(!unfinished.setup_done);
    }

    #[test]
    fn window_keys_default_for_older_configs() {
        let old: Settings = toml::from_str("hotkey = \"Alt + Shift + KeyS\"").unwrap();
        assert_eq!(*old.keys, Keys::default());
        assert_eq!(old.keys.tools.pen, "KeyP");
        assert_eq!(old.keys.tools.pen_alt, "KeyF");
        assert_eq!(old.keys.pin.zoom_reset, "Digit0");
        assert!(old.keys.window_zoom);
        // A table with only some keys: the rest are the defaults.
        let some: Settings = toml::from_str("[keys.tools]\npen = \"KeyQ\"\n").unwrap();
        assert_eq!(some.keys.tools.pen, "KeyQ");
        assert_eq!(some.keys.tools.line, "KeyL");
        assert_eq!(some.keys.pin, PinKeys::default());
    }

    #[test]
    fn cleared_window_keys_stay_cleared() {
        let mut settings = Settings::default();
        settings.keys.tools.pen_alt.clear();
        settings.keys.pin.on_top.clear();
        settings.keys.window_zoom = false;
        let text = toml::to_string_pretty(&settings).unwrap();
        assert!(text.contains("[keys.tools]"), "{text}");
        assert!(text.contains("pen_alt = \"\""), "{text}");
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(back, settings);
        assert_eq!(back.keys.tools.pen_alt, "");
        assert_eq!(back.keys.pin.on_top, "");
        assert!(!back.keys.window_zoom);
        assert_eq!(back.keys.tools.label(Tool::Pen).as_deref(), Some("P"));
    }

    #[test]
    fn rebound_window_keys_are_kept() {
        let mut settings = Settings::default();
        settings.keys.tools.arrow = "KeyQ".into();
        settings.keys.pin.zoom_in = "BracketRight".into();
        let back: Settings = toml::from_str(&toml::to_string_pretty(&settings).unwrap()).unwrap();
        assert_eq!(back.keys.tools.arrow, "KeyQ");
        assert_eq!(back.keys.pin.zoom_in, "BracketRight");
        use winit::keyboard::KeyCode;
        assert_eq!(back.keys.tools.tool_for(KeyCode::KeyQ), Some(Tool::Arrow));
        assert_eq!(back.keys.tools.tool_for(KeyCode::KeyA), None);
        assert_eq!(back.keys.tools.tool_for(KeyCode::KeyF), Some(Tool::Pen));
    }
}
