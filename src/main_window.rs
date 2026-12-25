//! The main window: an icon bar on the left (capture, recent, tools; open
//! folder and settings at the bottom) and the selected page on the right. egui, rendered through
//! egui-wgpu on the shared device.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Color32, Rect, Sense, Stroke, Vec2, vec2};
use egui_wgpu::winit::Painter;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{ModifiersState, PhysicalKey};
use winit::window::{Icon, Window};

use crate::capture::{self, DisplayInfo, WindowInfo};
use crate::gallery::{self, Gallery};
use crate::gpu::Gpu;
use crate::icons;
use crate::output::{Transfer, Transfers};
use crate::settings::{Settings, SpeedUnit, ToolAction, Upload};
use crate::settings_ui::{self, Form};
use crate::theme::{self, ACCENT};
use crate::tools::{self, Tools};

const NAV_WIDTH: f32 = 60.0;
/// The Settings page's list of sections and search box, with the gap
/// after it.
const SETTINGS_SIDEBAR_WIDTH: f32 = 200.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Recent,
    Tools,
    Stats,
    /// The General tab of Settings.
    Settings,
    Capture,
    Hotkeys,
    Naming,
    Destinations,
    Recording,
    About,
    /// First-time setup, in place of the icon bar and pages.
    Setup,
}

pub enum Action {
    Capture,
    /// Capture a window, display, everything or the last region, without
    /// picking a region first.
    CaptureTarget(capture::Target),
    /// Pick a region to record, or stop the recording in progress.
    Record,
    /// New settings, and new secret keys to store (upload id → key).
    SaveSettings(Settings, HashMap<String, String>),
    TestUpload(Upload, Option<String>),
    /// Upload snapr's icon to a destination, as a screenshot would be.
    UploadIcon(Upload, Option<String>),
    CheckForUpdates,
    /// Try registering the hotkeys that couldn't be again.
    ReloadHotkeys,
    /// Have the desktop ask the user to let snapr take screenshots.
    #[cfg(target_os = "linux")]
    AllowScreenshots,
    /// Quit and start the updated program.
    RestartToUpdate,
    /// Copy snapr to the Programs folder and start it from there, with its
    /// window on Settings if true.
    #[cfg(windows)]
    MoveToPrograms { settings: bool },
    /// Copy a link, or other text, to the clipboard.
    CopyText(String),
    CopyImage(image::RgbaImage),
    OpenUrl(String),
    /// Pick a region to read QR codes from.
    ScanQr,
    /// Pick a pixel's colour from the screen.
    PickColor,
    /// Open a folder in the file manager.
    Reveal(PathBuf),
    OpenFile(PathBuf),
    ShowInFolder(PathBuf),
    Copy(PathBuf),
    Delete(PathBuf),
    DeleteRemote(PathBuf, crate::history::Remote),
    /// Files dropped on the window, to upload.
    UploadFiles(Vec<PathBuf>),
    /// Stitch images together into a new screenshot.
    Combine(Vec<PathBuf>, crate::combine::Direction),
    /// Pick a region to pin to the screen.
    PinRegion,
    PinImage(image::RgbaImage),
    /// Pin an image file to the screen.
    PinFile(PathBuf),
    ClosePins,
    /// Draw on the screen until Esc.
    DrawOnScreen,
    /// Use the capture tools' settings from an imported file.
    ImportTools(crate::remembered::Remembered),
}

impl From<settings_ui::Action> for Action {
    fn from(a: settings_ui::Action) -> Self {
        match a {
            settings_ui::Action::Save(s, secrets) => Action::SaveSettings(s, secrets),
            settings_ui::Action::Reveal(p) => Action::Reveal(p),
            settings_ui::Action::TestUpload(u, secret) => Action::TestUpload(u, secret),
            settings_ui::Action::UploadIcon(u, secret) => Action::UploadIcon(u, secret),
            settings_ui::Action::CheckForUpdates => Action::CheckForUpdates,
            settings_ui::Action::ReloadHotkeys => Action::ReloadHotkeys,
            #[cfg(target_os = "linux")]
            settings_ui::Action::AllowScreenshots => Action::AllowScreenshots,
            settings_ui::Action::RestartToUpdate => Action::RestartToUpdate,
            #[cfg(windows)]
            settings_ui::Action::MoveToPrograms { settings } => Action::MoveToPrograms { settings },
            settings_ui::Action::OpenUrl(u) => Action::OpenUrl(u),
            settings_ui::Action::ImportTools(t) => Action::ImportTools(t),
        }
    }
}

/// One upload: what's going where, a progress bar with how much is done,
/// the speed and time left, and a button to cancel it.
fn transfer_row(ui: &mut egui::Ui, t: &Transfer, unit: SpeedUnit) {
    use std::sync::atomic::Ordering;
    let sent = t.progress.sent.load(Ordering::Relaxed);
    let total = t.progress.total.load(Ordering::Relaxed);
    let cancelling = t.progress.cancel.load(Ordering::Relaxed);
    let fraction = if total > 0 {
        sent as f32 / total as f32
    } else {
        0.0
    };
    let elapsed = t.started.get().map_or(0.0, |s| s.elapsed().as_secs_f64());
    // Average speed; steadier than the last moment's, which jumps around
    // as parts start and finish.
    let rate = if elapsed > 1.0 { sent as f64 / elapsed } else { 0.0 };
    let mut text = format!("{:.0}%", fraction * 100.0);
    if total > 0 {
        text += &format!(" \u{00b7} {} of {}", bytes(sent), bytes(total));
    }
    if cancelling {
        text += " \u{00b7} cancelling\u{2026}";
    } else if t.progress.retrying.load(Ordering::Relaxed) {
        text += " \u{00b7} trying again\u{2026}";
    } else if sent >= total && total > 0 {
        text += " \u{00b7} finishing\u{2026}";
    } else if rate > 0.0 && sent > 0 {
        text += &format!(" \u{00b7} {}", speed(rate, unit));
        let left = (total - sent) as f64 / rate;
        text += &format!(" \u{00b7} {} left", duration(left));
    }
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("Uploading {} to {}", t.file, t.destination)).strong(),
        );
    });
    ui.horizontal(|ui| {
        let cancel_width = 64.0;
        let bar_width = (ui.available_width() - cancel_width - 8.0).max(80.0);
        ui.add(
            egui::ProgressBar::new(fraction)
                .desired_width(bar_width)
                .text(text)
                .animate(sent == 0 && !cancelling),
        );
        if ui
            .add_enabled(!cancelling, egui::Button::new("Cancel"))
            .on_hover_text("Stop this upload; nothing is left in the bucket")
            .clicked()
        {
            t.progress.cancel.store(true, Ordering::Relaxed);
        }
    });
    ui.add_space(2.0);
}

/// The uploads: those under way, then those waiting for their turn, which a
/// big drop can have hundreds of, so they scroll.
fn uploads_ui(ui: &mut egui::Ui, transfers: &[Arc<Transfer>], unit: SpeedUnit) {
    use std::sync::atomic::Ordering;
    let (running, waiting): (Vec<_>, Vec<_>) = transfers.iter().partition(|t| t.started.get().is_some());
    if !waiting.is_empty() {
        ui.horizontal(|ui| {
            ui.label(format!("{} uploading \u{00b7} {} waiting", running.len(), waiting.len()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Cancel all").clicked() {
                    for t in transfers {
                        t.progress.cancel.store(true, Ordering::Relaxed);
                    }
                }
            });
        });
    }
    let height = (ui.ctx().content_rect().height() * 0.4).max(120.0);
    egui::ScrollArea::vertical()
        .max_height(height)
        // The panel is as high as this asks for, so it mustn't make do with
        // what the panel had.
        .min_scrolled_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            // By upload rather than by place, as they move up while one of
            // their buttons is pressed.
            for t in running {
                ui.push_id(Arc::as_ptr(t), |ui| transfer_row(ui, t, unit));
            }
            for t in waiting {
                let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
                let (row, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                if !ui.is_rect_visible(row) {
                    continue;
                }
                let row = egui::UiBuilder::new()
                    .id_salt(Arc::as_ptr(t))
                    .max_rect(row)
                    .layout(egui::Layout::right_to_left(egui::Align::Center));
                ui.scope_builder(row, |ui| {
                    let cancelling = t.progress.cancel.load(Ordering::Relaxed);
                    if ui.add_enabled(!cancelling, egui::Button::new("Cancel")).clicked() {
                        t.progress.cancel.store(true, Ordering::Relaxed);
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let text = format!("{} to {} \u{00b7} waiting", t.file, t.destination);
                        ui.add(egui::Label::new(text).truncate());
                    });
                });
            }
        });
}

/// A byte count in B, KB, MB or GB.
fn bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", UNITS[unit])
    } else {
        format!("{v:.0} {}", UNITS[unit])
    }
}

/// Bytes per second as MB/s (1024-based, like file sizes) or Mbps
/// (1000-based bits, like network speeds).
fn speed(bytes_per_sec: f64, unit: SpeedUnit) -> String {
    match unit {
        SpeedUnit::Bytes => format!("{}/s", bytes(bytes_per_sec as u64)),
        SpeedUnit::Bits => {
            let bits = bytes_per_sec * 8.0;
            let (v, unit) = if bits >= 1e9 {
                (bits / 1e9, "Gbps")
            } else if bits >= 1e6 {
                (bits / 1e6, "Mbps")
            } else {
                (bits / 1e3, "Kbps")
            };
            if v < 10.0 {
                format!("{v:.1} {unit}")
            } else {
                format!("{v:.0} {unit}")
            }
        }
    }
}

/// A rough time left: seconds, minutes, or hours and minutes.
fn duration(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s.div_ceil(60)),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

#[derive(Clone, Copy)]
enum NavIcon {
    Capture,
    Recent,
    Tools,
    Stats,
    Settings,
    Folder,
    /// Checks for updates; `ready` (in the accent) once a newer snapr is.
    Update { ready: bool },
}

impl NavIcon {
    /// Its picture, painted on the 24-point square in the middle of the
    /// button.
    fn svg(self) -> icons::Svg {
        match self {
            NavIcon::Capture => icons::NAV_CAPTURE,
            NavIcon::Recent => icons::NAV_RECENT,
            NavIcon::Tools => icons::NAV_TOOLS,
            NavIcon::Stats => icons::NAV_STATS,
            NavIcon::Settings => icons::NAV_SETTINGS,
            NavIcon::Folder => icons::NAV_FOLDER,
            NavIcon::Update { .. } => icons::NAV_UPDATE,
        }
    }
}

pub struct MainWindow {
    pub window: Arc<Window>,
    state: egui_winit::State,
    painter: Painter,
    modifiers: ModifiersState,
    pub page: Page,
    pub form: Form,
    pub gallery: Gallery,
    pub tools: Tools,
    pub stats: crate::stats::Stats,
    setup: crate::setup::Setup,
    /// The search in the Settings sidebar.
    search: crate::settings_search::Search,
    /// The capture hotkey, for hints.
    pub hotkey: String,
    /// The record hotkey, for the capture menu.
    pub record_hotkey: String,
    /// Where screenshots are saved, for the folder button.
    pub folder: PathBuf,
    /// When egui asked to be repainted next (e.g. for a blinking cursor).
    pub repaint_at: Option<Instant>,
    /// Uploads in progress, shown along the bottom.
    transfers: Transfers,
    pub speed_unit: SpeedUnit,
    /// The last screenshot's region, for "Last region".
    pub last_region: Option<capture::Rect>,
    /// The windows and displays listed in the capture menu, read when it opens.
    capture_menu: (Vec<WindowInfo>, Vec<DisplayInfo>),
    /// The theme the title bar was last put in; `None` to put it in the
    /// picked one at the next paint.
    title_bar: Option<egui::ThemePreference>,
}

const SIZE: LogicalSize<f64> = LogicalSize::new(980.0, 660.0);
const MIN_SIZE: LogicalSize<f64> = LogicalSize::new(800.0, 440.0);

/// The window's size when it opens: `SIZE`, but no more than about 70% of
/// the screen's width and 75% of its height (leaving room for the taskbar),
/// so it doesn't fill a small or highly scaled screen; never under
/// `MIN_SIZE`.
fn opening_size(event_loop: &ActiveEventLoop) -> LogicalSize<f64> {
    // Wayland doesn't say which screen is the primary one.
    let Some(monitor) = event_loop.primary_monitor() else { return SIZE };
    let screen: LogicalSize<f64> = monitor.size().to_logical(monitor.scale_factor());
    fit(screen)
}

fn fit(screen: LogicalSize<f64>) -> LogicalSize<f64> {
    LogicalSize::new(
        SIZE.width.min(screen.width * 0.7).max(MIN_SIZE.width),
        SIZE.height.min(screen.height * 0.75).max(MIN_SIZE.height),
    )
}

impl MainWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        event_loop: &ActiveEventLoop,
        gpu: &Gpu,
        page: Page,
        form: Form,
        gallery: Gallery,
        transfers: Transfers,
        settings: &Settings,
        stats: crate::stats::Stats,
    ) -> Result<Self, String> {
        let icon = Icon::from_rgba(crate::tray::icon_rgba(64), 64, 64).ok();
        // Named as `snapr.desktop`'s, so GNOME knows it's snapr's: it only
        // shows the dialog for a permission to the focused app's request
        // (see `portal`).
        let attrs = crate::app_id::window_attributes()
            .with_title("snapr")
            .with_inner_size(opening_size(event_loop))
            .with_min_inner_size(MIN_SIZE)
            .with_window_icon(icon);
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| e.to_string())?);

        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let config = egui_wgpu::WgpuConfiguration {
            wgpu_setup: gpu.egui_setup(),
            ..Default::default()
        };
        let mut painter =
            pollster::block_on(Painter::new(ctx.clone(), config, false, Default::default()));
        pollster::block_on(painter.set_window(egui::ViewportId::ROOT, Some(window.clone())))
            .map_err(|e| format!("couldn't set up the window: {e}"))?;
        let state = egui_winit::State::new(
            ctx,
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            painter.max_texture_side(),
        );
        crate::focus::focus(&window);
        Ok(Self {
            window,
            state,
            painter,
            modifiers: ModifiersState::empty(),
            page,
            form,
            gallery,
            tools: Tools::new(),
            stats,
            setup: Default::default(),
            search: Default::default(),
            hotkey: settings.hotkey.clone(),
            record_hotkey: settings.record_hotkey.clone(),
            folder: PathBuf::from(&settings.folder),
            repaint_at: None,
            transfers,
            speed_unit: settings.speed_unit,
            last_region: None,
            capture_menu: Default::default(),
            title_bar: None,
        })
    }

    pub fn show_page(&mut self, page: Page) {
        // Setup stays until it's finished or skipped; errors (e.g. a hotkey
        // taken by another program) show on its last page.
        if self.page != Page::Setup {
            self.page = page;
        }
        self.gallery.refresh();
        self.window.set_visible(true);
        self.window.set_minimized(false);
        crate::focus::focus(&self.window);
        self.window.request_redraw();
    }

    pub fn on_event(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            // A key for one of snapr's own windows, with no modifiers.
            WindowEvent::KeyboardInput { event, .. } if self.form.recording_window_key() => {
                if !event.repeat && self.form.record_window_key(event) {
                    self.window.request_redraw();
                }
                return; // keep the keys away from egui while recording
            }
            WindowEvent::KeyboardInput { event, .. } if self.form.recording => {
                if let PhysicalKey::Code(code) = event.physical_key
                    && !event.repeat
                    && self.form.record(self.modifiers, code, event.state)
                {
                    self.window.request_redraw();
                }
                return; // keep the keys away from egui while recording
            }
            WindowEvent::Resized(size) => {
                if let (Some(w), Some(h)) = (
                    std::num::NonZeroU32::new(size.width),
                    std::num::NonZeroU32::new(size.height),
                ) {
                    self.painter.on_window_resized(egui::ViewportId::ROOT, w, h);
                }
            }
            // Files may have been changed or deleted in another app.
            WindowEvent::Focused(true) => {
                self.gallery.refresh();
                self.form.refresh();
            }
            // Windows puts the title bar back in the system's theme when
            // that changes, even with another one picked.
            WindowEvent::ThemeChanged(_) => self.title_bar = None,
            _ => {}
        }
        if self.state.on_window_event(&self.window, event).repaint {
            self.window.request_redraw();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        theme::track_touch(ui.ctx());
        if self.page == Page::Setup {
            return self.setup_ui(ui, actions);
        }
        let nav_fill = theme::palette(ui).nav;
        egui::Panel::left("nav")
            .exact_size(NAV_WIDTH)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(nav_fill)
                    .inner_margin(egui::Margin::symmetric(8, 12)),
            )
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 6.0);
                ui.vertical_centered(|ui| {
                    let capture_tip = match self.hotkey.trim() {
                        "" => "Capture region".to_string(),
                        hotkey => format!("Capture region  ({hotkey})"),
                    };
                    if nav_button(ui, NavIcon::Capture, false, &capture_tip).clicked() {
                        actions.push(Action::Capture);
                    }
                    ui.add_space(-4.0);
                    self.capture_menu_ui(ui, actions);
                    ui.add_space(6.0);
                    if nav_button(
                        ui,
                        NavIcon::Recent,
                        self.page == Page::Recent,
                        "Recent screenshots",
                    )
                    .clicked()
                    {
                        self.page = Page::Recent;
                    }
                    if nav_button(ui, NavIcon::Tools, self.page == Page::Tools, "Tools").clicked() {
                        self.page = Page::Tools;
                    }
                    if nav_button(ui, NavIcon::Stats, self.page == Page::Stats, "Stats").clicked() {
                        self.page = Page::Stats;
                    }
                });
                // Bottom-up: the first button added sits lowest.
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    let in_settings = !matches!(self.page, Page::Recent | Page::Tools | Page::Stats);
                    if nav_button(ui, NavIcon::Settings, in_settings, "Settings").clicked()
                        && !in_settings
                    {
                        self.page = Page::Settings;
                    }
                    if nav_button(ui, NavIcon::Folder, false, "Open screenshots folder").clicked() {
                        actions.push(Action::Reveal(self.folder.clone()));
                    }
                    self.update_button_ui(ui, actions);
                });
            });
        if self.page != Page::Recent {
            self.gallery.stop_playback();
        }
        let transfers = self.transfers.lock().unwrap().clone();
        if !transfers.is_empty() {
            egui::Panel::bottom("uploads")
                .resizable(false)
                .frame(
                    egui::Frame::side_top_panel(ui.style())
                        .inner_margin(egui::Margin::symmetric(20, 10)),
                )
                .show(ui, |ui| uploads_ui(ui, &transfers, self.speed_unit));
            // Keep the numbers moving.
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        // The Recent page runs its preview to the window's edges, so it
        // pads the rest of itself (see `gallery::PAGE_MARGIN`).
        let margin = if self.page == Page::Recent {
            egui::Margin::ZERO
        } else {
            egui::Margin::symmetric(20, 16)
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).inner_margin(margin))
            .show(ui, |ui| match self.page {
                Page::Recent => {
                    let mut gallery_actions = Vec::new();
                    self.gallery.ui(ui, &self.hotkey, &mut gallery_actions);
                    actions.extend(gallery_actions.into_iter().map(|a| match a {
                        gallery::Action::Capture => Action::Capture,
                        gallery::Action::CaptureTarget(t) => Action::CaptureTarget(t),
                        gallery::Action::Record => Action::Record,
                        gallery::Action::Open(p) => Action::OpenFile(p),
                        gallery::Action::ShowInFolder(p) => Action::ShowInFolder(p),
                        gallery::Action::Copy(p) => Action::Copy(p),
                        gallery::Action::CopyLink(l) => Action::CopyText(l),
                        gallery::Action::Delete(p) => Action::Delete(p),
                        gallery::Action::DeleteRemote(p, r) => Action::DeleteRemote(p, r),
                        gallery::Action::Combine(p, d) => Action::Combine(p, d),
                        gallery::Action::Pin(p) => Action::PinFile(p),
                    }));
                }
                Page::Tools => {
                    // The tools' settings save with the rest, so something
                    // wrong elsewhere stops them too: say so here.
                    if let Some(p) = self.form.not_saved() {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("Not saved \u{2014} {p}")).color(settings_ui::ERROR),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                    }
                    let mut tool_actions = Vec::new();
                    self.tools.ui(
                        ui,
                        &self.form.saved.tool_hotkeys,
                        &self.form.saved.keys.pin,
                        &mut self.form.draft.color_picker,
                        &mut self.form.draft.draw_hotkey,
                        &mut tool_actions,
                    );
                    for a in tool_actions {
                        actions.push(match a {
                            tools::Action::ScanQr => Action::ScanQr,
                            tools::Action::PickColor => Action::PickColor,
                            tools::Action::CopyText(t) => Action::CopyText(t),
                            tools::Action::CopyImage(i) => Action::CopyImage(i),
                            tools::Action::OpenUrl(u) => Action::OpenUrl(u),
                            tools::Action::PinRegion => Action::PinRegion,
                            tools::Action::PinImage(i) => Action::PinImage(i),
                            tools::Action::PinFile(p) => Action::PinFile(p),
                            tools::Action::ClosePins => Action::ClosePins,
                            tools::Action::DrawOnScreen => Action::DrawOnScreen,
                            tools::Action::AddHotkey(tool) => {
                                self.form.add_tool_hotkey(tool);
                                self.page = Page::Hotkeys;
                                continue;
                            }
                            tools::Action::ShowHotkeys => {
                                self.page = Page::Hotkeys;
                                continue;
                            }
                        });
                    }
                }
                Page::Stats => crate::stats_ui::ui(ui, &self.stats),
                _ => {
                    let mut form_actions = Vec::new();
                    settings_page(ui, &mut self.page, &mut self.search, &mut self.form, &mut form_actions);
                    actions.extend(form_actions.into_iter().map(Action::from));
                    if std::mem::take(&mut self.form.run_setup) {
                        self.setup = Default::default();
                        self.page = Page::Setup;
                    }
                }
            });
        page_shown(&self.page, &mut self.form);
        let mut form_actions = Vec::new();
        self.form.autosave(ui.ctx(), &mut form_actions);
        actions.extend(form_actions.into_iter().map(Action::from));
        self.drop_ui(ui, actions);
    }

    /// First-time setup, filling the window.
    fn setup_ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let mut form_actions = Vec::new();
        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(ui.style())
                    .inner_margin(egui::Margin::symmetric(32, 24)),
            )
            .show(ui, |ui| match self.setup.ui(ui, &mut self.form, &mut form_actions) {
                Some(crate::setup::Finish::Done) => self.page = Page::Recent,
                Some(crate::setup::Finish::OpenSettings) => self.page = Page::Settings,
                None => {}
            });
        self.form.autosave(ui.ctx(), &mut form_actions);
        actions.extend(form_actions.into_iter().map(Action::from));
    }

    /// Saves settings edited too recently to have been saved yet.
    pub fn flush_settings(&mut self) -> Option<Action> {
        self.form.flush().map(Action::from)
    }

    /// The arrow under the capture button, and its menu of other things to
    /// capture: the last region, a window, a display, everything or a
    /// recording.
    /// Above the folder button: checks for updates when clicked, spins while
    /// it does, and once it has found a newer snapr turns blue, with a menu
    /// to restart into the installed one or to the release snapr doesn't
    /// install itself (the .deb's, or in a development build).
    fn update_button_ui(&self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let status = &self.form.update;
        if let Some(menu) = update_button(ui, status) {
            menu.show(|ui| update_menu(ui, status, actions));
        } else if check_button(ui, status).clicked() && !status.busy() {
            actions.push(Action::CheckForUpdates);
        }
    }

    fn capture_menu_ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let chevron = chevron_button(ui);
        if chevron.clicked() {
            // Read fresh each time it opens: windows come and go.
            self.capture_menu = (capture::windows(), capture::displays());
        }
        let (windows, displays) = &self.capture_menu;
        // A capture's hotkey, if it has one; where the desktop picks the
        // keys, snapr doesn't know them.
        let tool_hotkeys = &self.form.saved.tool_hotkeys;
        let hotkey = |action: ToolAction| {
            tool_hotkeys
                .iter()
                .find(|h| h.action == action && !h.hotkey.trim().is_empty())
                .map_or("", |h| h.hotkey.as_str())
        };
        egui::Popup::menu(&chevron)
            .align(egui::RectAlign::RIGHT_START)
            .gap(4.0)
            .show(|ui| {
                theme::compact_menu(ui);
                let region = egui::Button::new("Region").shortcut_text(self.hotkey.as_str());
                if ui.add(region).clicked() {
                    actions.push(Action::Capture);
                    ui.close();
                }
                let last = ui
                    .add_enabled(
                        self.last_region.is_some(),
                        egui::Button::new("Last region")
                            .shortcut_text(hotkey(ToolAction::CaptureLastRegion)),
                    )
                    .on_disabled_hover_text("Take a region screenshot first");
                if last.clicked()
                    && let Some(r) = self.last_region
                {
                    actions.push(Action::CaptureTarget(capture::Target::Region(r)));
                    ui.close();
                }
                ui.separator();
                ui.menu_button("Window", |ui| {
                    theme::compact_menu(ui);
                    if let Some(id) = window_items(ui, windows) {
                        actions.push(Action::CaptureTarget(capture::Target::Window(id)));
                        ui.close();
                    }
                });
                ui.menu_button("Display", |ui| {
                    theme::compact_menu(ui);
                    if displays.is_empty() {
                        ui.weak("No displays");
                    } else {
                        let active = egui::Button::new("Active display")
                            .shortcut_text(hotkey(ToolAction::CaptureDisplay));
                        if ui
                            .add(active)
                            .on_hover_text("The display the focused window is on")
                            .clicked()
                        {
                            actions.push(Action::CaptureTarget(capture::Target::ActiveDisplay));
                            ui.close();
                        }
                        ui.separator();
                    }
                    for (i, d) in displays.iter().enumerate() {
                        let mut label = format!("{}. {}", i + 1, d.name);
                        if d.primary {
                            label += " (primary)";
                        }
                        let size = format!("{}\u{00d7}{}", d.rect.w, d.rect.h);
                        if ui
                            .add(egui::Button::new(label).shortcut_text(size))
                            .clicked()
                        {
                            actions.push(Action::CaptureTarget(capture::Target::Display(d.id)));
                            ui.close();
                        }
                    }
                });
                let everything = if displays.len() > 1 {
                    "Fullscreen (all displays)"
                } else {
                    "Fullscreen"
                };
                let everything =
                    egui::Button::new(everything).shortcut_text(hotkey(ToolAction::CaptureEverything));
                if ui.add(everything).clicked() {
                    actions.push(Action::CaptureTarget(capture::Target::Everything));
                    ui.close();
                }
                ui.separator();
                let record = egui::Button::new("Record region\u{2026}")
                    .shortcut_text(self.record_hotkey.as_str());
                if ui.add(record).clicked() {
                    actions.push(Action::Record);
                    ui.close();
                }
            });
    }

    /// Uploads files dropped on the window, with a hint while they're dragged
    /// over it. Files dragged here from snapr itself (the gallery, a toast)
    /// are left alone.
    fn drop_ui(&self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let (hovering, dropped) = ui.input(|i| {
            (
                !i.raw.hovered_files.is_empty(),
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .collect::<Vec<_>>(),
            )
        });
        if !dropped.is_empty() && !crate::output::own_drop(&self.window) {
            actions.push(Action::UploadFiles(dropped));
        }
        if crate::policy::uploads_disabled() {
            return; // dropping only reports why not
        }
        if !hovering {
            return;
        }
        let rect = ui.ctx().content_rect();
        let painter = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("drop"),
        ));
        let p = theme::palette(ui);
        let shade = if p.dark {
            Color32::from_black_alpha(160)
        } else {
            Color32::from_white_alpha(200)
        };
        painter.rect_filled(rect, 0.0, shade);
        painter.rect_stroke(
            rect.shrink(12.0),
            10.0,
            Stroke::new(2.0, ACCENT),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Drop to upload",
            egui::FontId::proportional(22.0),
            p.text_strong,
        );
    }

    pub fn paint(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        let input = self.state.take_egui_input(&self.window);
        let ctx = self.state.egui_ctx().clone();
        // The theme being picked in Settings, before it's saved for the
        // other windows.
        let theme = theme::preference(self.form.draft.theme);
        ctx.set_theme(theme);
        if self.title_bar != Some(theme) {
            self.title_bar = Some(theme);
            self.window.set_theme(match theme {
                egui::ThemePreference::System => None,
                egui::ThemePreference::Light => Some(winit::window::Theme::Light),
                egui::ThemePreference::Dark => Some(winit::window::Theme::Dark),
            });
        }
        // egui's Ctrl +/-/0 zoom, unless it's turned off in Settings, which
        // also puts the size back.
        let zoom_keys = self.form.draft.keys.window_zoom;
        ctx.options_mut(|o| o.zoom_with_keyboard = zoom_keys);
        if !zoom_keys {
            ctx.set_zoom_factor(1.0);
        }
        let mut output = ctx.run_ui(input, |ui| self.ui(ui, &mut actions));
        self.state
            .handle_platform_output(&self.window, std::mem::take(&mut output.platform_output));

        let primitives =
            ctx.tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point);
        let clear = egui::Rgba::from(ctx.global_style().visuals.panel_fill).to_array();
        self.painter.paint_and_update_textures(
            egui::ViewportId::ROOT,
            output.pixels_per_point,
            clear,
            &primitives,
            &mut output.textures_delta,
            Vec::new(),
            &self.window,
        );
        // Anything the painter couldn't apply (e.g. the window was minimized).
        output.textures_delta.clear();

        if let Some(paths) = self.gallery.drag_out.take() {
            crate::output::drag_out(&self.window, &paths);
            // The drag swallowed the button's release; let egui know.
            let pos = ctx.input(|i| i.pointer.latest_pos()).unwrap_or_default();
            let events = &mut self.state.egui_input_mut().events;
            events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            });
            events.push(egui::Event::PointerGone);
            self.window.request_redraw();
        }

        self.repaint_at = None;
        if let Some(vp) = output.viewport_output.get(&egui::ViewportId::ROOT) {
            if vp.repaint_delay.is_zero() {
                self.window.request_redraw();
            } else if vp.repaint_delay < Duration::from_secs(3600) {
                self.repaint_at = Some(Instant::now() + vp.repaint_delay);
            }
        }
        actions
    }
}

/// Stops recording a key once any page but Hotkeys shows, where nothing says
/// it's going on: every hotkey is off meanwhile, and the next key pressed
/// would be taken for the new one.
fn page_shown(page: &Page, form: &mut Form) {
    if *page != Page::Hotkeys {
        form.stop_recording_keys();
    }
}

/// The Settings page: the sidebar of sections and search, and the section
/// that's showing beside it.
fn settings_page(
    ui: &mut egui::Ui,
    page: &mut Page,
    search: &mut crate::settings_search::Search,
    form: &mut Form,
    actions: &mut Vec<settings_ui::Action>,
) {
    // What was showing as the frame began, should the sidebar change it.
    let showing = *page;
    egui::Panel::left("settings-sidebar")
        .exact_size(SETTINGS_SIDEBAR_WIDTH)
        .resizable(false)
        .frame(egui::Frame::new().inner_margin(egui::Margin { right: 16, ..Default::default() }))
        .show(ui, |ui| search.sidebar(ui, page, &form.draft));
    if *page != Page::Destinations {
        form.picker = None;
    }
    egui::Frame::new()
        .inner_margin(egui::Margin { left: 20, ..Default::default() })
        .show(ui, |ui| {
            // Above the section, rather than in the status line at the end of
            // it, where a short window hides it: nothing works without it.
            if let Some((msg, _)) = &form.status
                && settings_ui::permission_card(ui, msg, actions)
            {
                ui.add_space(16.0);
            }
            ui.heading(crate::settings_search::section_name(showing));
            ui.add_space(10.0);
            match showing {
                Page::Capture => form.capture_ui(ui, actions),
                Page::Hotkeys => form.hotkeys_ui(ui, actions),
                Page::Naming => form.naming_ui(ui, actions),
                Page::Destinations => form.destinations_ui(ui, actions),
                Page::Recording => form.recording_ui(ui, actions),
                Page::About => form.about_ui(ui, actions),
                _ => form.ui(ui, actions),
            }
        });
}

/// A button on the icon bar: Capture and Update in the accent, the page
/// that's showing tinted with it.
fn nav_button(ui: &mut egui::Ui, icon: NavIcon, selected: bool, tip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::click());
    paint_nav_button(ui, rect, icon, selected, resp.hovered());
    resp.on_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// An icon bar button's background and icon, for the state it's in.
fn paint_nav_button(ui: &egui::Ui, rect: Rect, icon: NavIcon, selected: bool, hovered: bool) {
    let palette = theme::palette(ui);
    let accent = matches!(icon, NavIcon::Capture | NavIcon::Update { ready: true });
    let (fill, fg) = if accent {
        // snapr's logo, in its blue; an update, to catch the eye.
        if hovered {
            (palette.control_hover, theme::ACCENT_HOVER)
        } else {
            (Color32::TRANSPARENT, ACCENT)
        }
    } else if selected {
        (palette.selected, ACCENT)
    } else if hovered {
        (palette.control_hover, palette.text_strong)
    } else {
        (Color32::TRANSPARENT, palette.text_weak)
    };
    ui.painter().rect_filled(rect, 9.0, fill);
    icon.svg().paint(ui.painter(), rect.shrink(8.0), fg);
}

/// What the update button says: `None` unless a newer snapr is installed
/// or available.
fn update_tip(status: &crate::update::Status) -> Option<String> {
    use crate::update::Status;
    match status {
        Status::Installed(v, _) => Some(format!("snapr {v} is installed: restart to use it")),
        Status::Available(v, _) => Some(format!("snapr {v} is available")),
        _ => None,
    }
}

/// The update button, if there's an update, and the menu it opens.
fn update_button<'a>(ui: &mut egui::Ui, status: &crate::update::Status) -> Option<egui::Popup<'a>> {
    let button = nav_button(ui, NavIcon::Update { ready: true }, false, &update_tip(status)?);
    Some(egui::Popup::menu(&button).align(egui::RectAlign::RIGHT_END).gap(4.0))
}

/// The update button while no update is known: a spinner while checking
/// or downloading, otherwise a grey arrow that checks.
fn check_button(ui: &mut egui::Ui, status: &crate::update::Status) -> egui::Response {
    use crate::update::Status;
    let tip = match status {
        Status::Checking => "Checking for updates\u{2026}".to_string(),
        Status::Downloading(v) => format!("Downloading snapr {v}\u{2026}"),
        Status::UpToDate(at) => format!("Up to date (checked {}). Click to check again", at.format("%H:%M")),
        Status::Failed(e) => format!("Couldn't update: {e}. Click to try again"),
        _ => "Check for updates".to_string(),
    };
    if !status.busy() {
        return nav_button(ui, NavIcon::Update { ready: false }, false, &tip);
    }
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
    egui::Spinner::new()
        .color(theme::palette(ui).text_weak)
        .paint_at(ui, rect.shrink(10.0));
    resp.on_hover_text(tip)
}

fn update_menu(ui: &mut egui::Ui, status: &crate::update::Status, actions: &mut Vec<Action>) {
    use crate::update::{self, Status};
    let (heading, page) = match status {
        Status::Installed(v, page) => (format!("snapr {v} is installed"), page),
        Status::Available(v, page) => (format!("snapr {v} is available"), page),
        _ => return,
    };
    theme::compact_menu(ui);
    let installed = matches!(status, Status::Installed(..));
    // The text lines up with the buttons' labels, which sit in by the
    // button padding, and stands a little apart from them.
    let pad = ui.spacing().button_padding;
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: pad.x as i8,
            right: pad.x as i8,
            top: pad.y as i8,
            bottom: pad.y as i8 + 2,
        })
        .show(ui, |ui| {
            ui.label(egui::RichText::new(heading).strong());
            ui.weak(if installed {
                "It runs from the next start."
            } else if update::packaged() {
                "Install its .deb from the release."
            } else {
                "Development builds don't install it."
            });
        });
    if installed {
        if ui.button("Restart now").clicked() {
            actions.push(Action::RestartToUpdate);
            ui.close();
        }
        if ui.button("Release notes").clicked() {
            actions.push(Action::OpenUrl(page.clone()));
            ui.close();
        }
    } else if ui.button("Open the release").clicked() {
        actions.push(Action::OpenUrl(page.clone()));
        ui.close();
    }
}

/// A small down arrow under the capture button, for its menu.
fn chevron_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(40.0, 14.0), Sense::click());
    let palette = theme::palette(ui);
    let fg = if resp.hovered() {
        palette.text_strong
    } else {
        palette.text_weak
    };
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(rect, 4.0, palette.control_hover);
    }
    icons::CHEVRON_DOWN.paint(p, Rect::from_center_size(rect.center(), vec2(12.0, 8.0)), fg);
    resp.on_hover_text("More ways to capture")
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The windows of a capture menu, one item each; returns the id of the one
/// clicked.
pub(crate) fn window_items(ui: &mut egui::Ui, windows: &[capture::WindowInfo]) -> Option<u32> {
    if windows.is_empty() {
        ui.weak("No windows");
    }
    let mut clicked = None;
    egui::ScrollArea::vertical()
        .max_height(420.0)
        .show(ui, |ui| {
            for w in windows {
                let button =
                    egui::Button::new(ellipsize(&w.title, 60)).shortcut_text(w.app.as_str());
                if ui.add(button).on_hover_text(&w.title).clicked() {
                    clicked = Some(w.id);
                }
            }
        });
    clicked
}

/// `s` cut to `max` characters, with an ellipsis if it was longer.
fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('\u{2026}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    #[test]
    fn leaving_the_hotkeys_page_stops_recording_a_key() {
        let mut form = Form::new(&Settings::default());
        for page in [Page::Recent, Page::Tools, Page::Stats, Page::Settings, Page::Recording] {
            for window_key in [false, true] {
                form.recording = !window_key;
                if window_key {
                    form.start_recording_window_key();
                }
                page_shown(&Page::Hotkeys, &mut form);
                assert!(form.recording || form.recording_window_key());
                page_shown(&page, &mut form);
                assert!(!form.recording && !form.recording_window_key(), "{page:?}, window key: {window_key}");
            }
        }
    }

    #[test]
    fn opening_size_fits_the_screen() {
        let size = |w, h| {
            let s = fit(LogicalSize::new(w, h));
            (s.width.round(), s.height.round())
        };
        assert_eq!(size(1920.0, 1080.0), (980.0, 660.0)); // 1080p at 100%
        assert_eq!(size(1280.0, 800.0), (896.0, 600.0)); // 2560x1600 at 200%
        assert_eq!(size(1024.0, 576.0), (800.0, 440.0)); // never under the minimum
    }

    #[test]
    fn formats_sizes_and_times() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(6 * 1024 * 1024 * 1024), "6.0 GB");
        assert_eq!(bytes(250 * 1024 * 1024), "250 MB");
        assert_eq!(speed(13.0 * 1024.0 * 1024.0, SpeedUnit::Bytes), "13 MB/s");
        assert_eq!(speed(12_500_000.0, SpeedUnit::Bits), "100 Mbps");
        assert_eq!(speed(250_000_000.0, SpeedUnit::Bits), "2.0 Gbps");
        assert_eq!(speed(50_000.0, SpeedUnit::Bits), "400 Kbps");
        assert_eq!(duration(42.0), "42 s");
        assert_eq!(duration(61.0), "2 min");
        assert_eq!(duration(3.0 * 3600.0 + 125.0), "3 h 2 min");
    }

    /// Renders the Settings page at the window's usual width and its
    /// narrowest, with a search typed in the second, to
    /// `target/settings-page-<width>-preview.png`:
    /// `cargo test settings_page_preview -- --ignored`.
    #[test]
    #[ignore]
    fn settings_page_preview() {
        // The page's width beside the icon bar, inside its margins.
        for (window, query) in [(980, ""), (800, "sound")] {
            let mut page = Page::Recording;
            let mut search = crate::settings_search::Search::with_query(query);
            let mut form = Form::new(&Settings::default());
            let name = format!("settings-page-{window}-preview");
            crate::preview::render(&name, [window - 60, 640], 1.0, |root| {
                crate::theme::apply(root.ctx());
                egui::CentralPanel::default()
                    .frame(egui::Frame::central_panel(root.style()).inner_margin(egui::Margin::symmetric(20, 16)))
                    .show(root, |ui| settings_page(ui, &mut page, &mut search, &mut form, &mut Vec::new()));
            });
        }
    }

    /// Renders the icon bar's bottom with the update button's menu open, in
    /// both themes, to `target/update-button-<theme>-preview.png`:
    /// `cargo test update_button_preview -- --ignored`.
    #[test]
    #[ignore]
    fn update_button_preview() {
        let installed = crate::update::Status::Installed("0.3.4".into(), "https://example.com".into());
        let none = crate::update::Status::Idle;
        let checking = crate::update::Status::Checking;
        for (name, dark, status) in [
            ("light", false, &installed),
            ("dark", true, &installed),
            ("none", true, &none),
            ("checking", true, &checking),
        ] {
            crate::preview::render(&format!("update-button-{name}-preview"), [420, 260], 1.0, |root| {
                crate::preview::themed(root, dark);
                let nav = theme::palette(root).nav;
                egui::Panel::left("nav")
                    .exact_size(NAV_WIDTH)
                    .resizable(false)
                    .frame(egui::Frame::new().fill(nav).inner_margin(egui::Margin::symmetric(8, 12)))
                    .show(root, |ui| {
                        ui.spacing_mut().item_spacing = vec2(0.0, 6.0);
                        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                            nav_button(ui, NavIcon::Settings, false, "");
                            nav_button(ui, NavIcon::Folder, false, "");
                            if let Some(menu) = update_button(ui, status) {
                                menu.open(true).show(|ui| update_menu(ui, status, &mut Vec::new()));
                            } else {
                                check_button(ui, status);
                            }
                        });
                    });
                egui::CentralPanel::default().show(root, |_| {});
            });
        }
    }

    /// Renders every icon bar button at rest, hovered and selected, in the
    /// dark theme and the light one, at 100%, 150% and 200% to
    /// `target/nav-icons-<percent>.png`: `cargo test nav_icons_preview -- --ignored`.
    #[test]
    #[ignore]
    fn nav_icons_preview() {
        let icons = [
            NavIcon::Capture,
            NavIcon::Recent,
            NavIcon::Tools,
            NavIcon::Stats,
            NavIcon::Settings,
            NavIcon::Folder,
            NavIcon::Update { ready: false },
            NavIcon::Update { ready: true },
        ];
        // At rest, hovered, selected.
        let states = [(false, false), (false, true), (true, false)];
        let (cell, pad) = (46.0, 8.0);
        let column = pad * 2.0 + cell * states.len() as f32;
        let size = vec2(column * 2.0, pad * 2.0 + cell * icons.len() as f32);
        for ppp in [1.0, 1.5, 2.0] {
            let name = format!("nav-icons-{}", (ppp * 100.0) as u32);
            let px = [(size.x * ppp) as u32, (size.y * ppp) as u32];
            crate::preview::render(&name, px, ppp, |root| {
                crate::theme::apply(root.ctx());
                for (i, theme) in [egui::Theme::Dark, egui::Theme::Light].into_iter().enumerate() {
                    let area = Rect::from_min_size(pos2(column * i as f32, 0.0), vec2(column, size.y));
                    let mut ui = root.new_child(egui::UiBuilder::new().max_rect(area));
                    *ui.visuals_mut() = root.ctx().style_of(theme).visuals.clone();
                    ui.painter().rect_filled(area, 0.0, theme::palette(&ui).nav);
                    for (row, &icon) in icons.iter().enumerate() {
                        for (col, &(selected, hovered)) in states.iter().enumerate() {
                            let min = area.min + vec2(pad + cell * col as f32, pad + cell * row as f32);
                            let rect = Rect::from_min_size(min, Vec2::splat(40.0));
                            paint_nav_button(&ui, rect, icon, selected, hovered);
                        }
                    }
                }
            });
        }
    }

    /// Times the icon bar's buttons in a fresh context, as the main window
    /// opening draws them: the first frame (with any SVG rasterising and
    /// uploading) against the ones after, and the textures it ends up with:
    /// `cargo test --release nav_icons_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn nav_icons_timing() {
        let icons = [
            NavIcon::Capture,
            NavIcon::Recent,
            NavIcon::Tools,
            NavIcon::Stats,
            NavIcon::Settings,
            NavIcon::Folder,
            NavIcon::Update { ready: false },
        ];
        for ppp in [1.0f32, 1.5, 2.0] {
            // Twice: the first context pays for setting up the GPU and fonts.
            for round in 0..2 {
                let px = [(60.0 * ppp) as u32, (360.0 * ppp) as u32];
                let mut screen = crate::preview::Offscreen::new(px, ppp);
                let mut ui = |root: &mut egui::Ui| {
                    crate::theme::apply(root.ctx());
                    for (i, &icon) in icons.iter().enumerate() {
                        let rect = Rect::from_min_size(pos2(10.0, 10.0 + 48.0 * i as f32), Vec2::splat(40.0));
                        paint_nav_button(root, rect, icon, false, false);
                    }
                };
                let (mut frames, mut tessellated, mut triangles) = (Vec::new(), Vec::new(), 0);
                for _ in 0..4 {
                    let start = Instant::now();
                    screen.run(Vec::new(), &mut ui);
                    frames.push(format!("{:.3}", start.elapsed().as_secs_f64() * 1000.0));
                    let start = Instant::now();
                    triangles = screen.tessellate();
                    tessellated.push(format!("{:.3}", start.elapsed().as_secs_f64() * 1000.0));
                }
                if round == 1 {
                    println!(
                        "ppp {ppp}: frames {} ms, tessellating {} ms, {triangles} triangles, {} textures",
                        frames.join(", "),
                        tessellated.join(", "),
                        screen.textures()
                    );
                }
            }
        }
    }

    /// Renders the uploads panel to `target/uploads-preview.png`:
    /// `cargo test uploads_preview -- --ignored`.
    #[test]
    #[ignore]
    fn uploads_preview() {
        use std::sync::atomic::Ordering;
        let transfer = |file: &str, dest: &str, sent: u64, total: u64, secs: Option<u64>| {
            let t = Transfer {
                file: file.into(),
                destination: dest.into(),
                progress: Default::default(),
                started: Default::default(),
                done_before: None,
            };
            if let Some(secs) = secs {
                t.started.set(Instant::now() - Duration::from_secs(secs)).unwrap();
            }
            t.progress.sent.store(sent, Ordering::Relaxed);
            t.progress.total.store(total, Ordering::Relaxed);
            Arc::new(t)
        };
        const GB: u64 = 1024 * 1024 * 1024;
        let list = [
            transfer("Recording 2026-10-05 14.02.mp4", "R2", 2 * GB + GB / 2, 6 * GB, Some(200)),
            transfer("Screenshot 2026-10-05 14.10.png", "S3 backup", 0, 900_000, Some(0)),
            transfer("Dropped 3.png", "R2", 0, 900_000, None),
            transfer("Dropped 4.png", "R2", 0, 900_000, None),
        ];
        crate::preview::render("uploads-preview", [820, 520], 1.0, |root| {
            crate::theme::apply(root.ctx());
            egui::Panel::bottom("uploads")
                .resizable(false)
                .frame(
                    egui::Frame::side_top_panel(root.style())
                        .inner_margin(egui::Margin::symmetric(20, 10)),
                )
                .show(root, |ui| uploads_ui(ui, &list, SpeedUnit::Bytes));
            egui::CentralPanel::default().show(root, |ui| {
                ui.heading("Recent");
            });
        });
    }
}
