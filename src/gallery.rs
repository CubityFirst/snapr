//! The Recent page: a large preview of the selected screenshot, recording or
//! upload and a grid of thumbnails. Previews are made on a background thread
//! (see `thumbnail_loader`); files without a picture get a file icon. Videos
//! play in the large preview (see `player`).
//!
//! Images can be combined: Ctrl-click several (or Shift-click to pick a run
//! of them) and right-click one, or drag one
//! onto another and drop it on *Horizontal* or *Vertical*. Dragging a card
//! (or the preview) out of the window drops its file in another app.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use egui::{Color32, CornerRadius, RichText, Sense, Stroke, StrokeKind, Vec2, vec2};

use crate::capture;
use crate::combine::Direction;
use crate::file_check::{Checker, File, Wake};
use crate::history::{self, Entry, Remote};
use crate::main_window;
use crate::player::Player;
use crate::thumbnail::{self, Kind};
use crate::thumbnail_cache::Cache;
use crate::thumbnail_loader::{Key, LARGE, Loader};

use crate::theme::{self, ACCENT};
const CARD: Vec2 = vec2(176.0, 112.0);
/// How many screenshots the page lists.
const MAX_ITEMS: usize = 200;
/// The page's padding around everything but the large preview, which runs
/// to the window's edges. The window gives the page none of its own.
pub const PAGE_MARGIN: egui::Margin = egui::Margin::symmetric(20, 16);
/// The large preview's share of the page's height until it's dragged.
const PREVIEW_SHARE: f32 = 0.5;
/// The preview's shortest height, and the least room left below it.
const PREVIEW_MIN: f32 = 140.0;
const BELOW_MIN: f32 = 220.0;
/// Height of the bar under the preview that's dragged to resize it.
const SPLITTER: f32 = 10.0;

pub enum Action {
    Capture,
    /// Capture a window or every display, without picking a region first.
    CaptureTarget(capture::Target),
    /// Pick a region to record.
    Record,
    Open(PathBuf),
    ShowInFolder(PathBuf),
    Copy(PathBuf),
    CopyLink(String),
    Delete(PathBuf),
    /// Delete the uploaded copy from the storage bucket.
    DeleteRemote(PathBuf, Remote),
    /// Stitch these images together, in order, into a new screenshot.
    Combine(Vec<PathBuf>, Direction),
    /// Show the image on top of everything, in its own window.
    Pin(PathBuf),
}

enum Thumb {
    Loading,
    Ready {
        texture: egui::TextureHandle,
        size: [u32; 2],
    },
    Failed,
}

pub struct Gallery {
    /// The whole history, newest first; the page lists the first `MAX_ITEMS`.
    items: Vec<Entry>,
    /// What was last found of each file; none for one not looked for yet.
    files: HashMap<PathBuf, File>,
    checker: Checker,
    /// Look for the files again when the page is next shown.
    stale: bool,
    /// Some of `files` are gone, but still listed.
    any_gone: bool,
    selected: Option<PathBuf>,
    /// Ctrl-clicked screenshots, in the order they were picked.
    picked: Vec<PathBuf>,
    /// The card being dragged onto another to combine them.
    dragging: Option<PathBuf>,
    thumbs: HashMap<Key, Thumb>,
    /// Those on screen in this frame that haven't loaded.
    waiting: Vec<Key>,
    loader: Loader,
    /// "Clear recent" was picked from a context menu this frame.
    clear_requested: bool,
    /// The page's last message (a remote delete's or a combine's result);
    /// `true` = error.
    pub notice: Option<(String, bool)>,
    ffmpeg: String,
    /// The video playing in the large preview.
    player: Option<Player>,
    /// Where the seek bar is being dragged to, 0-1.
    scrub: Option<f32>,
    /// Whether the large preview is shown above the grid.
    show_preview: bool,
    /// The large preview's share of the page's height, as last dragged.
    preview_share: f32,
    /// Files to drag out to another app, once this frame is painted.
    pub drag_out: Option<Vec<PathBuf>>,
    /// The open windows, read when the empty page's Window menu opens.
    windows: Vec<capture::WindowInfo>,
}

impl Gallery {
    /// `wake` is called from background threads when a thumbnail is ready or
    /// files were looked for. `ffmpeg` decodes videos where the OS can't
    /// (Linux).
    pub fn new(folder: &Path, ffmpeg: String, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let wake: Wake = Arc::new(wake);
        let mut checker = Checker::new(wake.clone());
        let items = history::load();
        // Only on first run: after "Clear recent" the list should stay empty.
        if items.is_empty() && history::is_new() {
            checker.scan(folder, MAX_ITEMS);
        }
        let loader = Loader::new(Cache::open(), ffmpeg.clone(), wake);
        // While scanning, the list isn't known yet.
        if !checker.scanning() {
            loader.tidy(paths(&items));
        }
        Self {
            items,
            files: HashMap::new(),
            checker,
            stale: true,
            any_gone: false,
            selected: None,
            picked: Vec::new(),
            dragging: None,
            thumbs: HashMap::new(),
            waiting: Vec::new(),
            loader,
            clear_requested: false,
            notice: None,
            ffmpeg,
            player: None,
            scrub: None,
            show_preview: !preview_hidden_file().is_some_and(|f| f.exists()),
            preview_share: preview_height_file()
                .and_then(|f| std::fs::read_to_string(f).ok())
                .and_then(|s| s.trim().parse::<f32>().ok())
                .filter(|s| (0.05..0.95).contains(s))
                .unwrap_or(PREVIEW_SHARE),
            drag_out: None,
            windows: Vec::new(),
        }
    }

    /// A new screenshot was saved.
    pub fn add(&mut self, path: PathBuf) {
        self.items.retain(|e| e.path != path);
        self.items.insert(0, Entry::new(path.clone()));
        self.files.insert(path, File::Saved);
        // One that's running may have looked before it was saved.
        self.checker.forget_earlier();
        self.stale = true;
        // Free the thumbnails of whatever fell off the end.
        let items = &self.items[..self.items.len().min(MAX_ITEMS)];
        self.thumbs.retain(|(p, _), _| items.iter().any(|e| e.path == *p));
        self.selected = None; // show the newest
        self.picked.clear();
    }

    /// Files were dropped, the last of them newest.
    pub fn add_all(&mut self, mut paths: Vec<PathBuf>) {
        let Some(last) = paths.pop() else { return };
        // `add` looks at every thumbnail; the last one does so for them all.
        let thumbs = std::mem::take(&mut self.thumbs);
        paths.into_iter().for_each(|p| self.add(p));
        self.thumbs = thumbs;
        self.add(last);
    }

    /// A screenshot was uploaded, or (with `None`s) deleted remotely.
    pub fn set_link(&mut self, path: &Path, link: Option<String>, remote: Option<Remote>) {
        if let Some(e) = self.items.iter_mut().find(|e| e.path == path) {
            e.link = link;
            e.remote = remote;
        }
    }

    /// A file's uploads finished, failing at these destinations.
    pub fn set_failed(&mut self, path: &Path, failed: Vec<String>) {
        if let Some(e) = self.items.iter_mut().find(|e| e.path == path) {
            e.failed = failed;
        }
    }

    /// A file was deleted. Its card goes once that's safe, as for any file
    /// that's gone (see `check_files`).
    pub fn remove(&mut self, path: &Path) {
        self.files.insert(path.to_owned(), File::Gone);
        self.any_gone = true;
        // One that's running may have looked before it was deleted.
        self.checker.forget_earlier();
        self.stale = true;
    }

    /// The files may have changed: look at them again when the page is next
    /// shown.
    pub fn refresh(&mut self) {
        self.stale = true;
    }

    /// The entries the page shows.
    fn listed(&self) -> &[Entry] {
        &self.items[..self.items.len().min(MAX_ITEMS)]
    }

    /// Looks for the files if they may have changed, and takes in what was
    /// found. Files that are gone leave the list, but not the history.
    fn check_files(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.stale) && !self.items.is_empty() {
            self.checker.check(self.items.iter().map(|e| e.path.clone()));
        }
        for (path, file) in self.checker.results() {
            self.any_gone |= file == File::Gone;
            let before = self.files.insert(path.clone(), file);
            // Its drive is back: try its thumbnails again.
            if before == Some(File::Unreachable) && file != File::Unreachable {
                self.thumbs
                    .retain(|(p, _), t| *p != path || !matches!(t, Thumb::Failed));
            }
        }
        // Cards mustn't move under a click, or change what an open menu (with
        // Delete in it) is for.
        if egui::Popup::is_any_open(ctx) || ctx.input(|i| i.pointer.any_down() || i.pointer.any_released()) {
            if self.any_gone || self.checker.scanning() {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
            return;
        }
        if let Some(found) = self.checker.scanned() {
            // After any saved while it looked.
            let have: HashSet<_> = self.items.iter().map(|e| e.path.clone()).collect();
            for (path, file) in found.into_iter().filter(|(p, _)| !have.contains(p)) {
                self.files.insert(path.clone(), file);
                self.items.push(Entry::new(path));
            }
            self.loader.tidy(paths(&self.items));
        }
        if std::mem::take(&mut self.any_gone) {
            let files = &self.files;
            let gone = |p: &Path| files.get(p) == Some(&File::Gone);
            self.items.retain(|e| !gone(&e.path));
            self.thumbs.retain(|(p, _), _| !gone(p));
            self.picked.retain(|p| !gone(p));
            self.selected.take_if(|p| gone(p));
            self.loader.tidy(paths(&self.items));
        }
    }

    /// Stops the video playing in the preview, if any.
    pub fn stop_playback(&mut self) {
        self.player = None;
        self.scrub = None;
    }

    /// Shows or hides the large preview, and remembers it.
    fn set_show_preview(&mut self, show: bool) {
        self.show_preview = show;
        let Some(file) = preview_hidden_file() else {
            return;
        };
        let result = if show {
            std::fs::remove_file(&file).or_else(|e| match e.kind() {
                std::io::ErrorKind::NotFound => Ok(()),
                _ => Err(e),
            })
        } else {
            std::fs::create_dir_all(file.parent().unwrap_or(&file))
                .and_then(|()| std::fs::write(&file, ""))
        };
        if let Err(e) = result {
            eprintln!("couldn't remember the preview setting: {e}");
        }
    }

    /// Empties the list (and the history file) without touching the files.
    fn clear(&mut self) {
        // First, or one not begun yet could be kept after the rest are gone.
        self.loader.ask(&[]);
        history::clear();
        self.checker.forget_earlier();
        self.checker.stop_scan();
        self.items.clear();
        self.files.clear();
        self.thumbs.clear();
        self.waiting.clear();
        self.selected = None;
        self.picked.clear();
        self.dragging = None;
    }

    fn thumb(&mut self, path: &Path, large: bool) -> &Thumb {
        let key = (path.to_owned(), large);
        if !self.thumbs.contains_key(&key) {
            // Only files that are there: one on a drive that doesn't answer
            // would hold up all the others' thumbnails.
            match self.files.get(path) {
                Some(File::Found { .. } | File::Saved) => {}
                Some(File::Gone | File::Unreachable) => return &Thumb::Failed,
                None => return &Thumb::Loading,
            }
            // Only one large preview is shown at a time, and each is a
            // full-size texture (up to 9 MB): keep just the one asked for.
            if large {
                self.thumbs.retain(|(p, l), _| !*l || p == path);
            }
            self.thumbs.insert(key.clone(), Thumb::Loading);
        }
        if matches!(self.thumbs[&key], Thumb::Loading) && !self.waiting.contains(&key) {
            self.waiting.push(key.clone());
        }
        &self.thumbs[&key]
    }

    /// Asks for what's on screen, and forgets what has scrolled away since it
    /// was asked for: it's asked for again if it comes back.
    fn load_waiting(&mut self) {
        let waiting = std::mem::take(&mut self.waiting);
        let loading = self.loader.ask(&waiting);
        self.thumbs
            .retain(|k, t| !matches!(t, Thumb::Loading) || waiting.contains(k) || loading.contains(k));
    }

    fn receive(&mut self, ctx: &egui::Context) {
        for (key, image) in self.loader.done() {
            // Dropped while it loaded (removed, cleared, fell off the list,
            // or another large preview was asked for): don't keep it.
            if !matches!(self.thumbs.get(&key), Some(Thumb::Loading)) {
                continue;
            }
            let (path, large) = key;
            let thumb = match image {
                Some((img, size)) => {
                    let name = format!("{}{}", path.display(), if large { "#large" } else { "" });
                    Thumb::Ready {
                        texture: ctx.load_texture(name, img, egui::TextureOptions::LINEAR),
                        size,
                    }
                }
                None => Thumb::Failed,
            };
            self.thumbs.insert((path, large), thumb);
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, hotkey: &str, actions: &mut Vec<Action>) {
        self.check_files(ui.ctx());
        self.receive(ui.ctx());
        if !self.picked.is_empty() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.picked.clear();
        }

        let Some(selected) = self
            .selected
            .clone()
            .or_else(|| self.items.first().map(|e| e.path.clone()))
        else {
            self.stop_playback();
            egui::Frame::new().inner_margin(PAGE_MARGIN).show(ui, |ui| {
                self.header(ui);
                self.empty_state(ui, hotkey, actions);
            });
            self.load_waiting();
            return;
        };
        if self.player.as_ref().is_some_and(|p| p.path != selected) {
            self.stop_playback();
        }

        // The preview runs to the window's top and sides, down to a bar
        // that's dragged to share the page between it and the grid.
        // This frame keeps the layout it started with, even if the preview
        // is hidden partway through it.
        let show_preview = self.show_preview;
        let full_size = if show_preview {
            let page = ui.available_height();
            let max = (page - BELOW_MIN).max(PREVIEW_MIN);
            let height = (page * self.preview_share).clamp(PREVIEW_MIN, max);
            let spacing = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = 0.0;
            let size = self.preview(ui, &selected, height, actions);
            self.splitter(ui, page, height, max);
            ui.spacing_mut().item_spacing.y = spacing;
            size
        } else {
            self.stop_playback();
            None
        };

        let margin = if show_preview {
            egui::Margin {
                top: 4,
                ..PAGE_MARGIN
            }
        } else {
            PAGE_MARGIN
        };
        egui::Frame::new().inner_margin(margin).show(ui, |ui| {
            if !show_preview {
                self.header(ui);
            }
            self.details(ui, &selected, full_size, actions);
            self.grid(ui, &selected, actions);
        });
        if std::mem::take(&mut self.clear_requested) {
            self.clear();
        }
        self.load_waiting();
        // Clicked again before the card of a file that's gone has left.
        actions.retain(|a| !matches!(a, Action::Delete(p) if self.files.get(p) == Some(&File::Gone)));
        // Let go of the file before it's opened elsewhere or deleted.
        if let Some(p) = &self.player
            && actions
                .iter()
                .any(|a| matches!(a, Action::Open(x) | Action::Delete(x) if *x == p.path))
        {
            self.stop_playback();
        }
    }

    /// The page's title, the number of screenshots and the button that shows
    /// the large preview. While it's shown, the preview takes this row's
    /// place and its own corner button hides it.
    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Recent");
            if !self.items.is_empty() {
                ui.label(RichText::new(format!("{} screenshots", self.listed().len())).weak());
            }
            self.notice_label(ui);
            if !self.items.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button("Show preview")
                        .on_hover_text("Show the selected screenshot large, above the grid")
                        .clicked()
                    {
                        self.set_show_preview(true);
                    }
                });
            }
        });
        ui.add_space(8.0);
    }

    /// The page's last message, if any.
    fn notice_label(&self, ui: &mut egui::Ui) {
        if let Some((msg, is_err)) = &self.notice {
            let color = if *is_err {
                crate::settings_ui::ERROR
            } else {
                ui.visuals().weak_text_color()
            };
            ui.colored_label(color, msg);
        }
    }

    /// The bar under the large preview: drag it to resize the preview, or up
    /// past the preview's shortest height to hide it. Double-click resets it.
    fn splitter(&mut self, ui: &mut egui::Ui, page: f32, height: f32, max: f32) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), SPLITTER), Sense::hover());
        // Its own id, so a drag isn't lost when widgets come and go above it.
        let resp = ui
            .interact(rect, ui.id().with("preview-splitter"), Sense::click_and_drag())
            .on_hover_cursor(egui::CursorIcon::ResizeVertical);
        let active = resp.hovered() || resp.dragged();
        let visuals = ui.visuals();
        let line = if active {
            visuals.widgets.hovered.bg_stroke.color
        } else {
            visuals.widgets.noninteractive.bg_stroke.color
        };
        ui.painter().hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, line));
        let grip = egui::Rect::from_center_size(rect.center(), vec2(36.0, 4.0));
        let grip_color = if active {
            visuals.strong_text_color()
        } else {
            visuals.weak_text_color().gamma_multiply(0.6)
        };
        ui.painter().rect_filled(grip, 2.0, grip_color);

        let start_id = resp.id.with("start");
        if resp.drag_started() {
            let share = self.preview_share;
            ui.data_mut(|d| d.insert_temp(start_id, share));
        }
        if resp.dragged()
            && let Some(pointer) = resp.interact_pointer_pos()
        {
            // The pointer's height above the page's top, as a share of it.
            let top = rect.top() - height;
            let wanted = pointer.y - top - SPLITTER / 2.0;
            self.preview_share = wanted.clamp(PREVIEW_MIN / 2.0, max) / page;
        }
        if resp.drag_stopped() {
            if page * self.preview_share < PREVIEW_MIN {
                // Dragged past the shortest height: hide it, to come back
                // at the height it had before.
                let start = ui.data(|d| d.get_temp::<f32>(start_id));
                self.preview_share = start.unwrap_or(PREVIEW_SHARE);
                self.set_show_preview(false);
            } else {
                self.save_preview_share();
            }
        }
        if resp.double_clicked() {
            self.preview_share = PREVIEW_SHARE;
            self.save_preview_share();
        }
    }

    fn save_preview_share(&self) {
        let Some(file) = preview_height_file() else {
            return;
        };
        let result = std::fs::create_dir_all(file.parent().unwrap_or(&file))
            .and_then(|()| std::fs::write(&file, format!("{:.4}", self.preview_share)));
        if let Err(e) = result {
            eprintln!("couldn't remember the preview's height: {e}");
        }
    }

    /// The selected file's name, size and age, and what can be done with it.
    fn details(
        &mut self,
        ui: &mut egui::Ui,
        selected: &Path,
        full_size: Option<[u32; 2]>,
        actions: &mut Vec<Action>,
    ) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                // A caption under its title, not a separate widget.
                ui.spacing_mut().item_spacing.y = 2.0;
                let name = selected
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                ui.label(RichText::new(name).strong());
                ui.horizontal(|ui| {
                    let font = egui::FontId::proportional(11.5);
                    ui.label(RichText::new(details(self.files.get(selected), full_size)).weak().font(font.clone()));
                    if let Some(e) = self.items.iter().find(|e| e.path == *selected)
                        && let Some(f) = crate::failmark::Failure::new(&e.failed, e.link.is_some())
                    {
                        ui.add_space(2.0);
                        crate::failmark::glyph_widget(ui, &f);
                        ui.add_space(-4.0);
                        let color = f.color(theme::palette(ui));
                        ui.label(RichText::new(f.text()).color(color).font(font))
                            .on_hover_text(f.detail());
                    }
                    // The header that shows it is hidden behind the preview.
                    if self.show_preview {
                        self.notice_label(ui);
                    }
                });
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(theme::danger(ui, "Delete"))
                    .on_hover_text("Move to the Recycle Bin")
                    .clicked()
                {
                    actions.push(Action::Delete(selected.to_owned()));
                }
                if ui.button("Show in folder").clicked() {
                    actions.push(Action::ShowInFolder(selected.to_owned()));
                }
                let links = self.links_with(selected);
                if !links.is_empty()
                    && ui
                        .button(copy_links_label(links.len()))
                        .on_hover_text(links.join("\n"))
                        .clicked()
                {
                    actions.push(Action::CopyLink(links.join("\n")));
                }
                if thumbnail::kind(selected) == Kind::Image
                    && ui
                        .button("Pin")
                        .on_hover_text("Pin the image to the screen, on top of other windows")
                        .clicked()
                {
                    actions.push(Action::Pin(selected.to_owned()));
                }
                let copies = match thumbnail::kind(selected) {
                    Kind::Image => Some("Copy the image to the clipboard"),
                    Kind::Video => Some("Copy the video to the clipboard"),
                    Kind::File => None,
                };
                if let Some(hover) = copies
                    && ui.button("Copy").on_hover_text(hover).clicked()
                {
                    actions.push(Action::Copy(selected.to_owned()));
                }
                if ui.button("Open").clicked() {
                    actions.push(Action::Open(selected.to_owned()));
                }
            });
        });
        ui.add_space(6.0);
        ui.separator();
    }

    /// The thumbnail grid. The background is registered first so the cards
    /// on top of it keep their own context menu.
    fn grid(&mut self, ui: &mut egui::Ui, selected: &Path, actions: &mut Vec<Action>) {
        let background = ui.interact(
            ui.available_rect_before_wrap(),
            ui.id().with("grid-background"),
            Sense::click(),
        );
        background.context_menu(|ui| {
            theme::compact_menu(ui);
            if ui
                .button("Clear recent")
                .on_hover_text("Empty this list. The screenshot files are kept.")
                .clicked()
            {
                self.clear_requested = true;
                ui.close();
            }
        });
        let mut drop_target = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                let gap = 10.0;
                ui.spacing_mut().item_spacing = vec2(gap, gap);
                // As many columns as fit, centred: the space left over that
                // isn't enough for another card goes on both sides.
                let width = ui.available_width();
                let cols = (((width + gap) / (CARD.x + gap)).floor() as usize).max(1);
                let used = cols as f32 * CARD.x + (cols - 1) as f32 * gap;
                let indent = ((width - used) / 2.0).max(0.0);
                for row in self.listed().to_vec().chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.add_space(indent);
                        for entry in row {
                            if let Some(t) = self.card(ui, entry, selected, actions) {
                                drop_target = Some(t);
                            }
                        }
                    });
                }
            });
        self.finish_drag(ui, drop_target, actions);
    }

    /// The large preview of the selected screenshot. Returns its full size,
    /// once known.
    fn preview(
        &mut self,
        ui: &mut egui::Ui,
        selected: &Path,
        height: f32,
        actions: &mut Vec<Action>,
    ) -> Option<[u32; 2]> {
        let is_video = thumbnail::kind(selected) == Kind::Video;
        let (rect, resp) = ui.allocate_exact_size(
            vec2(ui.available_width(), height),
            Sense::click_and_drag(),
        );
        let bg = ui.visuals().extreme_bg_color;
        ui.painter().rect_filled(rect, 0.0, bg);
        let mut full_size = None;
        // The picture to show and its size at full preview quality. While the
        // large preview loads, the grid's thumbnail stands in for it, so the
        // preview doesn't blank out (or jump) on every click.
        let picture = match self.thumb(selected, true) {
            Thumb::Ready { texture, size } => {
                Ok(Some((texture.clone(), *size, texture.size_vec2())))
            }
            Thumb::Loading => Ok(None),
            Thumb::Failed => Err(()),
        };
        let picture = match picture {
            Ok(None) => match self.thumb(selected, false) {
                Thumb::Ready { texture, size } => {
                    Ok(Some((texture.clone(), *size, fit(*size, LARGE))))
                }
                _ => Ok(None),
            },
            other => other,
        };
        // A playing video's current frame replaces the poster, at the
        // poster's size so the picture doesn't jump when it starts.
        let frame = self
            .player
            .as_mut()
            .and_then(|p| p.update(ui.ctx()))
            .cloned();
        match picture {
            Ok(Some((texture, size, tex))) => {
                full_size = Some(size);
                let scale = ((rect.width() - 16.0) / tex.x)
                    .min((rect.height() - 16.0) / tex.y)
                    .min(1.0);
                let img_rect = egui::Rect::from_center_size(rect.center(), tex * scale);
                let shown = frame.as_ref().unwrap_or(&texture);
                egui::Image::new((shown.id(), tex))
                    .corner_radius(4.0)
                    .paint_at(ui, img_rect);
                if is_video {
                    match &self.player {
                        None => thumbnail::draw_play_badge(ui.painter(), img_rect.center(), 28.0),
                        Some(p) if p.loading() => egui::Spinner::new().paint_at(
                            ui,
                            egui::Rect::from_center_size(img_rect.center(), vec2(28.0, 28.0)),
                        ),
                        Some(_) => {}
                    }
                }
            }
            // No poster, but the video plays anyway.
            _ if let Some(frame) = &frame => {
                let tex = frame.size_vec2();
                let scale = ((rect.width() - 16.0) / tex.x)
                    .min((rect.height() - 16.0) / tex.y)
                    .min(1.0);
                let img_rect = egui::Rect::from_center_size(rect.center(), tex * scale);
                egui::Image::new((frame.id(), tex))
                    .corner_radius(4.0)
                    .paint_at(ui, img_rect);
            }
            // Painted rather than added, so it doesn't move what follows.
            Ok(None) => egui::Spinner::new().paint_at(
                ui,
                egui::Rect::from_center_size(rect.center(), vec2(24.0, 24.0)),
            ),
            Err(()) if thumbnail::kind(selected) == Kind::Image => {
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Couldn't load image",
                    egui::FontId::proportional(14.0),
                    ui.visuals().weak_text_color(),
                );
            }
            Err(()) => thumbnail::draw_file_icon(ui.painter(), rect, selected),
        }
        let hover = if is_video {
            "Click to play or pause, double-click to open, drag to another app"
        } else {
            "Double-click to open, drag to another app"
        };
        let resp = resp.on_hover_text(hover);
        if is_video && resp.clicked() {
            match &mut self.player {
                Some(p) => p.toggle(),
                None => self.player = Some(Player::new(selected.to_owned(), &self.ffmpeg)),
            }
        }
        if is_video && let Some(p) = &mut self.player {
            if ui.rect_contains_pointer(rect) || p.is_paused() || self.scrub.is_some() {
                video_controls(ui, rect, p, &mut self.scrub);
            }
            if p.failed() {
                ui.painter().text(
                    rect.center_top() + vec2(0.0, 14.0),
                    egui::Align2::CENTER_TOP,
                    "Couldn't play this video",
                    egui::FontId::proportional(13.0),
                    crate::settings_ui::ERROR,
                );
            }
        }
        if resp.drag_started() {
            self.drag_out = Some(vec![selected.to_owned()]);
        }
        if resp.double_clicked() {
            actions.push(Action::Open(selected.to_owned()));
        }
        // Hides the preview, from its corner while the pointer's over it. A
        // child, so the page's layout doesn't move up to it, made every frame
        // so the ids of the widgets after it stay the same.
        let button = egui::Rect::from_min_size(
            rect.right_top() + vec2(-12.0 - 104.0, 12.0),
            vec2(104.0, 26.0),
        );
        let mut corner = ui.new_child(egui::UiBuilder::new().max_rect(button));
        if ui.rect_contains_pointer(rect)
            && corner
                // Drags too, so a drag that starts on it doesn't fall
                // through to the preview and drag its file out.
                .add_sized(
                    button.size(),
                    egui::Button::new("Hide preview").sense(Sense::click_and_drag()),
                )
                .on_hover_text("Hide the large preview, to see more of the grid")
                .clicked()
        {
            self.set_show_preview(false);
        }
        full_size
    }

    /// The images dragged along with `path`: the whole Ctrl-click selection
    /// if it's part of it.
    fn dragged_with(&self, path: &Path) -> Vec<PathBuf> {
        if self.picked.len() > 1 && self.picked.iter().any(|p| p == path) {
            self.picked_images()
        } else {
            vec![path.to_owned()]
        }
    }

    /// The files dragged out to another app along with `path`: the whole
    /// Ctrl-click selection if it's part of it.
    fn dragged_out_with(&self, path: &Path) -> Vec<PathBuf> {
        if self.picked.iter().any(|p| p == path) {
            self.picked.clone()
        } else {
            vec![path.to_owned()]
        }
    }

    /// The links copied along with `path`'s: those of the whole Ctrl-click
    /// selection, in the order it was picked, if it's part of it. Files that
    /// weren't uploaded have none and are left out.
    fn links_with(&self, path: &Path) -> Vec<String> {
        let link = |p: &Path| {
            self.items
                .iter()
                .find(|e| e.path == p)
                .and_then(|e| e.link.clone())
        };
        if self.picked.iter().any(|p| p == path) {
            self.picked.iter().filter_map(|p| link(p)).collect()
        } else {
            link(path).into_iter().collect()
        }
    }

    fn picked_images(&self) -> Vec<PathBuf> {
        self.picked
            .iter()
            .filter(|p| thumbnail::kind(p) == Kind::Image)
            .cloned()
            .collect()
    }

    /// Draws one card. While another image is dragged over it, returns it
    /// and which way to combine them if dropped now (`None`: over the card
    /// but not on a button).
    fn card(
        &mut self,
        ui: &mut egui::Ui,
        entry: &Entry,
        shown: &Path,
        actions: &mut Vec<Action>,
    ) -> Option<(PathBuf, Option<Direction>)> {
        let path = entry.path.as_path();
        let is_image = thumbnail::kind(path) == Kind::Image;
        let (rect, resp) = ui.allocate_exact_size(CARD, Sense::click_and_drag());
        if !ui.is_rect_visible(rect) {
            return None; // don't load thumbnails that are scrolled away
        }
        // With a Ctrl-click selection, only its cards are highlighted (and
        // numbered in the order they'll be combined).
        let order = self.picked.iter().position(|p| p == path);
        let selected = if self.picked.is_empty() {
            path == shown
        } else {
            order.is_some()
        };
        let visuals = ui.visuals().clone();
        ui.painter()
            .rect_filled(rect, 6.0, visuals.extreme_bg_color);
        match self.thumb(path, false) {
            Thumb::Ready { texture, .. } => {
                let tex = texture.size_vec2();
                let scale = ((rect.width() - 8.0) / tex.x).min((rect.height() - 8.0) / tex.y);
                let img_rect = egui::Rect::from_center_size(rect.center(), tex * scale);
                egui::Image::new((texture.id(), tex))
                    .corner_radius(3.0)
                    .paint_at(ui, img_rect);
                if thumbnail::kind(path) == Kind::Video {
                    thumbnail::draw_play_badge(ui.painter(), img_rect.center(), 14.0);
                }
            }
            Thumb::Loading => egui::Spinner::new().paint_at(
                ui,
                egui::Rect::from_center_size(rect.center(), vec2(16.0, 16.0)),
            ),
            Thumb::Failed if thumbnail::kind(path) == Kind::Image => {
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "?",
                    egui::FontId::proportional(18.0),
                    visuals.weak_text_color(),
                );
            }
            Thumb::Failed => thumbnail::draw_file_icon(ui.painter(), rect.shrink(4.0), path),
        }
        let stroke = if selected {
            Stroke::new(2.0, ACCENT)
        } else if resp.hovered() {
            Stroke::new(1.0, visuals.widgets.hovered.bg_stroke.color)
        } else {
            Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color)
        };
        ui.painter()
            .rect_stroke(rect, CornerRadius::same(6), stroke, StrokeKind::Inside);
        if let Some(f) = crate::failmark::Failure::new(&entry.failed, entry.link.is_some()) {
            crate::failmark::card_tile(ui.painter(), theme::palette(ui), rect, &f);
        }
        if let Some(i) = order {
            let center = rect.left_top() + vec2(14.0, 14.0);
            ui.painter()
                .circle(center, 9.0, ACCENT, Stroke::new(1.5, Color32::WHITE));
            ui.painter().text(
                center,
                egui::Align2::CENTER_CENTER,
                (i + 1).to_string(),
                egui::FontId::proportional(11.0),
                Color32::WHITE,
            );
        }

        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if resp.drag_started() {
            self.dragging = Some(path.to_owned());
        }
        let mut target = None;
        if let Some(dragged) = &self.dragging
            && is_image
            && thumbnail::kind(dragged) == Kind::Image
            && !self.dragged_with(dragged).iter().any(|p| p == path)
            // Not `latest_pos`: a finger lifting is gone with it, so on a
            // touchscreen that's empty in the frame it's dropped.
            && let Some(pos) = ui.input(|i| i.pointer.interact_pos())
            && rect.contains(pos)
            && ui.clip_rect().contains(pos)
        {
            target = Some((path.to_owned(), drop_zone(ui, rect, pos)));
        }
        let resp = if self.dragging.is_some() {
            resp
        } else {
            let mut hover = format!("{name}\n{}", details(self.files.get(path), None));
            if let Some(f) = crate::failmark::Failure::new(&entry.failed, entry.link.is_some()) {
                hover = format!("{hover}\n{}", f.detail());
            }
            resp.on_hover_text(hover)
        };
        if resp.clicked() {
            if ui.input(|i| i.modifiers.shift) {
                // Shift-click: add every card from the last one picked (or
                // the one shown) up to this one, numbered in the direction
                // they run.
                let anchor = self.picked.last().map_or(shown, |p| p.as_path()).to_owned();
                if self.picked.is_empty() {
                    self.picked.push(anchor.clone());
                }
                let index = |p: &Path| self.items.iter().position(|e| e.path == p);
                if let (Some(from), Some(to)) = (index(&anchor), index(path)) {
                    let range: Vec<usize> = if from <= to {
                        (from..=to).collect()
                    } else {
                        (to..=from).rev().collect()
                    };
                    for i in range {
                        let p = &self.items[i].path;
                        if !self.picked.contains(p) {
                            self.picked.push(p.clone());
                        }
                    }
                }
                self.selected = Some(path.to_owned());
            } else if ui.input(|i| i.modifiers.command) {
                // Ctrl-click: add to (or take out of) the selection, which
                // keeps the order the images were clicked in. The one already
                // shown starts the selection.
                if self.picked.is_empty() && path != shown {
                    self.picked.push(shown.to_owned());
                }
                if let Some(i) = self.picked.iter().position(|p| p == path) {
                    self.picked.remove(i);
                } else {
                    self.picked.push(path.to_owned());
                    self.selected = Some(path.to_owned());
                }
            } else {
                self.picked.clear();
                self.selected = Some(path.to_owned());
            }
        }
        if resp.double_clicked() {
            actions.push(Action::Open(path.to_owned()));
        }
        let combinable = if self.picked.iter().any(|p| p == path) {
            self.picked_images()
        } else {
            Vec::new()
        };
        let links = self.links_with(path);
        let copy_links = copy_links_label(links.len());
        resp.context_menu(|ui| {
            theme::compact_menu(ui);
            if combinable.len() > 1 {
                for (label, dir) in [
                    ("Combine horizontally", Direction::Horizontal),
                    ("Combine vertically", Direction::Vertical),
                ] {
                    if ui
                        .button(label)
                        .on_hover_text(format!(
                            "Stitch the {} selected images into a new screenshot",
                            combinable.len()
                        ))
                        .clicked()
                    {
                        actions.push(Action::Combine(combinable.clone(), dir));
                        ui.close();
                    }
                }
                ui.separator();
            }
            let copy_link = (!links.is_empty()).then(|| Action::CopyLink(links.join("\n")));
            for (label, action) in [
                ("Open", Some(Action::Open(path.to_owned()))),
                ("Copy", Some(Action::Copy(path.to_owned()))),
                (copy_links.as_str(), copy_link),
                ("Pin to screen", Some(Action::Pin(path.to_owned()))),
                ("Show in folder", Some(Action::ShowInFolder(path.to_owned()))),
                ("Delete", Some(Action::Delete(path.to_owned()))),
            ] {
                let Some(action) = action else { continue };
                let skip = match label {
                    "Copy" => thumbnail::kind(path) == Kind::File,
                    "Pin to screen" => !is_image,
                    _ => false,
                };
                if skip {
                    continue;
                }
                let button = if label == "Delete" {
                    ui.separator();
                    theme::danger(ui, label)
                } else {
                    egui::Button::new(label)
                };
                if ui.add(button).clicked() {
                    actions.push(action);
                    ui.close();
                }
            }
            if let Some(remote) = &entry.remote
                && ui
                    .add(theme::danger(ui, "Delete remotely"))
                    .on_hover_text("Delete the uploaded copy; the file here is kept")
                    .clicked()
            {
                actions.push(Action::DeleteRemote(path.to_owned(), remote.clone()));
                ui.close();
            }
        });
        target
    }

    /// Follows a card being dragged: a ghost of it under the pointer, and
    /// on release over a drop button, the combine action. Once it leaves the
    /// window, it's dragged out to other apps instead.
    fn finish_drag(
        &mut self,
        ui: &mut egui::Ui,
        target: Option<(PathBuf, Option<Direction>)>,
        actions: &mut Vec<Action>,
    ) {
        let Some(dragged) = self.dragging.clone() else {
            return;
        };
        let (down, pos) = ui.input(|i| (i.pointer.primary_down(), i.pointer.latest_pos()));
        if !down {
            self.dragging = None;
            if let Some((target, Some(dir))) = target {
                let mut paths = vec![target];
                paths.extend(self.dragged_with(&dragged));
                actions.push(Action::Combine(paths, dir));
            }
            return;
        }
        if !pos.is_some_and(|p| ui.ctx().content_rect().contains(p)) {
            self.dragging = None;
            self.drag_out = Some(self.dragged_out_with(&dragged));
            return;
        }
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        let Some(pos) = pos else { return };
        let count = if thumbnail::kind(&dragged) == Kind::Image {
            self.dragged_with(&dragged).len()
        } else {
            self.dragged_out_with(&dragged).len()
        };
        let painter = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::new("combine-drag"),
        ));
        if let Thumb::Ready { texture, .. } = self.thumb(&dragged, false) {
            let tex = texture.size_vec2();
            let size = tex * (96.0 / tex.x).min(64.0 / tex.y);
            let rect = egui::Rect::from_min_size(pos + vec2(12.0, 12.0), size);
            painter.image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::from_white_alpha(190),
            );
            painter.rect_stroke(rect, 3.0, Stroke::new(1.0, ACCENT), StrokeKind::Outside);
            if count > 1 {
                painter.circle_filled(rect.right_top(), 10.0, ACCENT);
                painter.text(
                    rect.right_top(),
                    egui::Align2::CENTER_CENTER,
                    count.to_string(),
                    egui::FontId::proportional(12.0),
                    Color32::WHITE,
                );
            }
        }
    }

    /// The page before the first screenshot: the hotkey, and a button for
    /// each way to take one.
    fn empty_state(&mut self, ui: &mut egui::Ui, hotkey: &str, actions: &mut Vec<Action>) {
        ui.add_space((ui.available_height() / 2.0 - 140.0).max(0.0));
        ui.vertical_centered(|ui| {
            let (logo, _) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
            crate::icons::LOGO.paint(ui.painter(), logo, ACCENT);
            ui.add_space(14.0);
            let title = if self.checker.scanning() {
                "Looking for screenshots\u{2026}"
            } else {
                "No screenshots yet"
            };
            ui.label(RichText::new(title).heading());
            if !hotkey.is_empty() {
                centered_row(ui, "empty-hotkey", |ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.weak("Press");
                    key_caps(ui, hotkey);
                    ui.weak("anywhere to capture a region.");
                });
            }
            ui.add_space(14.0);
            centered_row(ui, "empty-buttons", |ui| {
                if ui.add(theme::primary("Capture region")).clicked() {
                    actions.push(Action::Capture);
                }
                let window = ui.button("Window").on_hover_text("Capture one window");
                if window.clicked() {
                    // Read fresh each time it opens: windows come and go.
                    self.windows = capture::windows();
                }
                egui::Popup::menu(&window).gap(4.0).show(|ui| {
                    theme::compact_menu(ui);
                    if let Some(id) = main_window::window_items(ui, &self.windows) {
                        actions.push(Action::CaptureTarget(capture::Target::Window(id)));
                        ui.close();
                    }
                });
                if ui
                    .button("Fullscreen")
                    .on_hover_text("Capture everything on screen")
                    .clicked()
                {
                    actions.push(Action::CaptureTarget(capture::Target::Everything));
                }
                if ui
                    .button("Record")
                    .on_hover_text("Pick a region to record")
                    .clicked()
                {
                    actions.push(Action::Record);
                }
            });
            // Dropped files are uploaded (see `MainWindow::drop_ui`).
            if !crate::policy::uploads_disabled() {
                ui.add_space(18.0);
                ui.weak("or drop files here to upload them");
            }
        });
    }
}

fn paths(items: &[Entry]) -> Vec<PathBuf> {
    items.iter().map(|e| e.path.clone()).collect()
}

/// Exists while the large preview is hidden.
fn preview_hidden_file() -> Option<PathBuf> {
    Some(crate::settings::Settings::config_dir()?.join("recent-preview-hidden"))
}

/// Holds the large preview's share of the page's height, once it's dragged.
fn preview_height_file() -> Option<PathBuf> {
    Some(crate::settings::Settings::config_dir()?.join("recent-preview-height"))
}

/// Covers a card with *Horizontal* and *Vertical* drop buttons while an
/// image is dragged over it, and returns the one under the pointer.
fn drop_zone(ui: &egui::Ui, card: egui::Rect, pointer: egui::Pos2) -> Option<Direction> {
    let p = ui.painter();
    let visuals = ui.visuals();
    let shade = if visuals.dark_mode {
        Color32::from_black_alpha(215)
    } else {
        Color32::from_white_alpha(225)
    };
    p.rect_filled(card, 6.0, shade);
    p.rect_stroke(card, 6.0, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
    let text = visuals.strong_text_color();
    p.text(
        egui::pos2(card.center().x, card.top() + 13.0),
        egui::Align2::CENTER_CENTER,
        "Combine images",
        egui::FontId::proportional(13.0),
        text,
    );
    let area = egui::Rect::from_min_max(card.min + vec2(8.0, 26.0), card.max - vec2(8.0, 8.0));
    let half = (area.width() - 8.0) / 2.0;
    let mut hit = None;
    for (i, dir, label) in [
        (0.0, Direction::Horizontal, "Horizontal"),
        (1.0, Direction::Vertical, "Vertical"),
    ] {
        let r = egui::Rect::from_min_size(
            area.min + vec2(i * (half + 8.0), 0.0),
            vec2(half, area.height()),
        );
        let hovered = r.contains(pointer);
        if hovered {
            hit = Some(dir);
        }
        let fill = if hovered {
            ACCENT.gamma_multiply(0.35)
        } else {
            visuals.extreme_bg_color
        };
        p.rect_filled(r, 5.0, fill);
        let stroke = Stroke::new(if hovered { 2.0 } else { 1.0 }, ACCENT);
        p.rect_stroke(r, 5.0, stroke, StrokeKind::Inside);
        // A square split the way the images will be laid out.
        let icon = egui::Rect::from_center_size(r.center() - vec2(0.0, 8.0), vec2(16.0, 16.0));
        let svg = match dir {
            Direction::Horizontal => crate::icons::SPLIT_ACROSS,
            Direction::Vertical => crate::icons::SPLIT_DOWN,
        };
        svg.paint(p, icon, text);
        p.text(
            egui::pos2(r.center().x, icon.bottom() + 12.0),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(11.5),
            text,
        );
    }
    hit
}

/// Lays out a row of widgets centred across `ui`, by the width it took last
/// frame: a row that changed width is laid out again before it's shown.
fn centered_row(ui: &mut egui::Ui, id_salt: &str, add: impl FnOnce(&mut egui::Ui)) {
    let id = ui.id().with(id_salt);
    let measured: Option<f32> = ui.data(|d| d.get_temp(id));
    let indent = measured.map_or(0.0, |w| ((ui.available_width() - w) / 2.0).max(0.0));
    let row = ui.horizontal(|ui| {
        ui.add_space(indent);
        add(ui);
    });
    let width = row.response.rect.width() - indent;
    if measured.is_none_or(|m| (m - width).abs() > 0.5) {
        ui.data_mut(|d| d.insert_temp(id, width));
        ui.ctx().request_discard("centred row measured");
    }
}

/// A hotkey drawn as key caps, `KeyS` as *S*. They press down together
/// under the mouse, just for show.
fn key_caps(ui: &mut egui::Ui, hotkey: &str) {
    let palette = theme::palette(ui);
    let caps: Vec<_> = hotkey
        .split('+')
        .map(|key| {
            let text = ui.painter().layout_no_wrap(
                crate::keys::label(key).unwrap_or_default(),
                egui::FontId::proportional(12.0),
                palette.text_strong,
            );
            let size = vec2((text.size().x + 14.0).max(24.0), 22.0);
            let (_, response) = ui.allocate_exact_size(size, Sense::click());
            (response, text)
        })
        .collect();
    let hovered = caps.iter().any(|(r, _)| r.hovered());
    let down = caps.iter().any(|(r, _)| r.is_pointer_button_down_on());
    let p = ui.painter();
    for (response, text) in caps {
        let rect = response.rect;
        let face = if down {
            palette.control_pressed
        } else if hovered {
            palette.control_hover
        } else {
            palette.control
        };
        // A thicker edge along the bottom, like a key; held, the key sinks
        // onto it.
        let sink = if down { 2.0 } else { 0.0 };
        let key = rect.with_min_y(rect.top() + sink);
        p.rect_filled(key, 5.0, palette.stroke);
        p.rect_filled(key.with_max_y(rect.bottom() - 2.0 + sink).shrink(1.0), 4.0, face);
        p.galley(
            rect.center() - vec2(0.0, 1.0 - sink) - text.size() / 2.0,
            text,
            palette.text_strong,
        );
    }
}

/// The size of a `size` picture shrunk to fit `max`, as the loader does.
fn fit(size: [u32; 2], max: (u32, u32)) -> Vec2 {
    let [w, h] = size.map(|v| v.max(1) as f32);
    let scale = (max.0 as f32 / w).min(max.1 as f32 / h).min(1.0);
    vec2(w * scale, h * scale)
}

/// Play/pause, a seek bar and the time, along the bottom of the preview.
fn video_controls(
    ui: &mut egui::Ui,
    preview: egui::Rect,
    player: &mut Player,
    scrub: &mut Option<f32>,
) {
    let bar = egui::Rect::from_min_max(
        preview.left_bottom() + vec2(12.0, -44.0),
        preview.right_bottom() - vec2(12.0, 12.0),
    );
    ui.painter()
        .rect_filled(bar, 6.0, Color32::from_black_alpha(170));

    // Play / pause.
    let button = egui::Rect::from_min_size(bar.min, vec2(bar.height(), bar.height()));
    let resp = ui.interact(button, ui.id().with("video-play"), Sense::click());
    let color = if resp.hovered() {
        Color32::WHITE
    } else {
        Color32::from_gray(210)
    };
    let icon = if player.is_paused() { crate::icons::PLAY } else { crate::icons::PAUSE };
    icon.paint_centred(ui.painter(), button.center(), 20.0, color);
    let tip = if player.is_paused() { "Play" } else { "Pause" };
    if resp.on_hover_text(tip).clicked() {
        player.toggle();
    }

    let Some(duration) = player.duration().filter(|d| *d > 0.0) else {
        return;
    };
    // The time, on the right.
    let at = scrub.map_or(player.position(), |f| f as f64 * duration);
    let galley = ui.painter().layout_no_wrap(
        format!("{} / {}", clock(at), clock(duration)),
        egui::FontId::monospace(12.0),
        Color32::from_gray(210),
    );
    let text_pos = egui::pos2(
        bar.right() - 10.0 - galley.size().x,
        bar.center().y - galley.size().y / 2.0,
    );
    ui.painter().galley(text_pos, galley, Color32::WHITE);

    // Seek bar: click or drag to jump. Dragging only moves the knob; the
    // video restarts from there on release.
    let track = egui::Rect::from_x_y_ranges(
        (button.right() + 4.0)..=(text_pos.x - 12.0),
        (bar.center().y - 8.0)..=(bar.center().y + 8.0),
    );
    if track.width() < 20.0 {
        return;
    }
    let resp = ui.interact(track, ui.id().with("video-seek"), Sense::click_and_drag());
    let fraction = |x: f32| ((x - track.left()) / track.width()).clamp(0.0, 1.0);
    if resp.is_pointer_button_down_on()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        *scrub = Some(fraction(pos.x));
    }
    if (resp.drag_stopped() || resp.clicked())
        && let Some(f) = scrub.take()
    {
        player.seek(f as f64 * duration);
    }
    let shown = scrub
        .unwrap_or((player.position() / duration) as f32)
        .clamp(0.0, 1.0);
    let line = egui::Rect::from_x_y_ranges(
        track.x_range(),
        (track.center().y - 2.0)..=(track.center().y + 2.0),
    );
    let played = egui::Rect::from_min_max(
        line.min,
        egui::pos2(line.left() + line.width() * shown, line.bottom()),
    );
    let painter = ui.painter();
    painter.rect_filled(line, 2.0, Color32::from_white_alpha(60));
    painter.rect_filled(played, 2.0, ACCENT);
    let knob = if resp.hovered() || scrub.is_some() { 6.0 } else { 4.5 };
    painter.circle_filled(egui::pos2(played.right(), line.center().y), knob, Color32::WHITE);
}

/// `m:ss`, or `h:mm:ss` for long videos.
fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// "Copy link", or "Copy 3 links" for a selection.
fn copy_links_label(count: usize) -> String {
    if count > 1 {
        format!("Copy {count} links")
    } else {
        "Copy link".to_owned()
    }
}

/// "1920 × 1080 · 1.2 MB · 5 min ago"
fn details(file: Option<&File>, size: Option<[u32; 2]>) -> String {
    let mut parts = Vec::new();
    if let Some([w, h]) = size {
        parts.push(format!("{w} \u{00d7} {h}"));
    }
    if let Some(File::Found { len, modified }) = file {
        parts.push(main_window::bytes(*len));
        if let Some(modified) = modified {
            parts.push(ago(*modified));
        }
    } else if file == Some(&File::Unreachable) {
        parts.push("can't be reached".into());
    }
    parts.join(" \u{00b7} ")
}

fn ago(t: SystemTime) -> String {
    let secs = SystemTime::now()
        .duration_since(t)
        .map_or(0, |d| d.as_secs());
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        86400..172800 => "yesterday".into(),
        _ => chrono::DateTime::<chrono::Local>::from(t)
            .format("%-d %b %Y")
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    /// Renders the drop buttons over a card, the left one under the pointer,
    /// to `target/combine-drop-preview.png`:
    /// `cargo test combine_drop_preview -- --ignored`.
    #[test]
    #[ignore]
    fn combine_drop_preview() {
        crate::preview::render("combine-drop-preview", [384, 256], 2.0, |root| {
            let full = root.max_rect();
            root.painter()
                .rect_filled(full, 0.0, Color32::from_rgb(27, 27, 30));
            let card = egui::Rect::from_center_size(full.center(), CARD);
            root.painter()
                .rect_filled(card, 6.0, root.visuals().extreme_bg_color);
            drop_zone(root, card, card.left_center() + vec2(40.0, 10.0));
        });
    }

    /// Three plain-colour images in a gallery, laid out at 900 × 640 so the
    /// cards' centres are at y = 477 and x = 96 (red), 282 (green), 468 (blue).
    fn test_gallery() -> Gallery {
        test_gallery_in("ctrl-click")
    }

    /// The same with its images in a folder of its own, for tests that
    /// change the files.
    fn test_gallery_in(name: &str) -> Gallery {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut items = Vec::new();
        for (i, (w, h, c)) in [
            (400, 300, [200, 60, 60]),
            (300, 400, [60, 160, 60]),
            (500, 200, [60, 90, 220]),
        ]
        .into_iter()
        .enumerate()
        {
            let p = dir.join(format!("img{i}.png"));
            image::RgbaImage::from_pixel(w, h, image::Rgba([c[0], c[1], c[2], 255]))
                .save(&p)
                .unwrap();
            items.push(Entry::new(p));
        }
        let mut g = Gallery::new(&dir, String::new(), || {});
        g.items = items;
        // Listed at once, not after a scan of the folder.
        g.checker.stop_scan();
        // The clicks fall where the cards are with the preview showing,
        // whatever the user's own setting is.
        g.show_preview = true;
        g.preview_share = PREVIEW_SHARE;
        g
    }

    /// One frame's worth of input for each step of Ctrl-clicking each point.
    fn ctrl_clicks(points: &[egui::Pos2]) -> Vec<Vec<egui::Event>> {
        clicks(points, egui::Modifiers::COMMAND | egui::Modifiers::CTRL)
    }

    /// One frame's worth of input for each step of clicking each point with
    /// `modifiers` held.
    fn clicks(points: &[egui::Pos2], modifiers: egui::Modifiers) -> Vec<Vec<egui::Event>> {
        use egui::{Event, Modifiers, PointerButton};
        let mut steps = vec![vec![Event::ModifiersChanged(modifiers)]];
        for &pos in points {
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers,
            };
            steps.push(vec![Event::PointerMoved(pos)]);
            steps.push(vec![button(true)]);
            steps.push(vec![button(false)]);
        }
        steps.push(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        steps.push(vec![]);
        steps
    }

    fn gallery_ui(g: &mut Gallery) -> impl FnMut(&mut egui::Ui) + '_ {
        |root| {
            crate::theme::apply(root.ctx());
            egui::CentralPanel::default().show(root, |ui| {
                let mut actions = Vec::new();
                g.ui(ui, "Ctrl+Shift+S", &mut actions);
            });
        }
    }

    #[test]
    fn ctrl_click_keeps_click_order() {
        let mut g = test_gallery();
        let names = g.items.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
        let ctx = egui::Context::default();
        let mut ui = gallery_ui(&mut g);
        let (green, blue) = (pos2(282.0, 477.0), pos2(468.0, 477.0));
        // The newest (red) is shown, so it's first; then blue and green in
        // the order they're clicked, not grid order.
        run(&ctx, &mut ui, ctrl_clicks(&[blue, green]));
        drop(ui);
        assert_eq!(
            g.picked,
            vec![names[0].clone(), names[2].clone(), names[1].clone()]
        );
    }

    #[test]
    fn copy_link_copies_the_selections_links() {
        let mut g = test_gallery();
        let names = g.items.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
        g.items[0].link = Some("https://x/red".into());
        g.items[2].link = Some("https://x/blue".into());
        // Not part of a selection: just its own link.
        assert_eq!(g.links_with(&names[0]), ["https://x/red"]);
        assert!(g.links_with(&names[1]).is_empty());
        // Picked blue, green, red: the ones uploaded, in that order.
        g.picked = vec![names[2].clone(), names[1].clone(), names[0].clone()];
        for p in &names {
            assert_eq!(g.links_with(p), ["https://x/blue", "https://x/red"]);
        }
        assert_eq!(copy_links_label(2), "Copy 2 links");
        assert_eq!(copy_links_label(1), "Copy link");
    }

    /// Runs a first frame to lay the gallery out, then one per step.
    fn run(ctx: &egui::Context, ui: &mut impl FnMut(&mut egui::Ui), steps: Vec<Vec<egui::Event>>) {
        for events in std::iter::once(vec![]).chain(steps) {
            crate::preview::lay_out(ctx, [900.0, 640.0], events, &mut *ui);
        }
    }

    #[test]
    fn shift_click_picks_the_run_in_order() {
        let (red, blue) = (pos2(96.0, 477.0), pos2(468.0, 477.0));
        // Forwards from the shown one (red) to blue.
        let mut g = test_gallery();
        let names = g.items.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
        let ctx = egui::Context::default();
        let mut ui = gallery_ui(&mut g);
        run(&ctx, &mut ui, clicks(&[blue], egui::Modifiers::SHIFT));
        drop(ui);
        assert_eq!(g.picked, names);
        // Backwards: blue clicked, then Shift-click red.
        let mut g = test_gallery();
        let ctx = egui::Context::default();
        let mut ui = gallery_ui(&mut g);
        let mut steps = clicks(&[blue], egui::Modifiers::NONE);
        steps.extend(clicks(&[red], egui::Modifiers::SHIFT));
        run(&ctx, &mut ui, steps);
        drop(ui);
        assert_eq!(g.picked, names.into_iter().rev().collect::<Vec<_>>());
    }

    /// Runs frames until `done`, as the wakes from the file check do.
    fn run_until(ctx: &egui::Context, g: &mut Gallery, done: impl Fn(&Gallery) -> bool) {
        let start = std::time::Instant::now();
        while !done(g) {
            assert!(start.elapsed().as_secs() < 20, "still not done");
            run(ctx, &mut gallery_ui(g), vec![]);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// The page ends up with what it did when every file was checked before
    /// it opened: the newest `MAX_ITEMS` that are there.
    #[test]
    fn lists_what_checking_first_did() {
        let mut g = test_gallery_in("recent-half-missing");
        let folder = g.items[0].path.parent().unwrap().to_owned();
        g.items = (0..500)
            .map(|i| {
                let path = folder.join(format!("{i}.txt"));
                if i % 2 == 0 {
                    std::fs::write(&path, "").unwrap();
                }
                Entry::new(path)
            })
            .collect();
        let mut before: Vec<_> = paths(&g.items).into_iter().filter(|p| p.is_file()).collect();
        before.truncate(MAX_ITEMS);
        let ctx = egui::Context::default();
        assert_eq!(g.listed().len(), MAX_ITEMS); // shown at once
        run_until(&ctx, &mut g, |g| g.files.len() == 500 && !g.any_gone);
        assert_eq!(paths(g.listed()), before);
        assert_eq!(before.len(), MAX_ITEMS);
    }

    #[test]
    fn sizes_go_up_to_gigabytes() {
        let file = |len| File::Found { len, modified: None };
        assert_eq!(details(Some(&file(2 << 30)), Some([1920, 1080])), "1920 \u{00d7} 1080 \u{00b7} 2.0 GB");
        assert_eq!(details(Some(&file(1536)), None), "1.5 KB");
    }

    /// A file deleted while the page is open leaves it once the window is
    /// used again, along with what was picked, but not under a click.
    #[test]
    fn a_deleted_file_leaves_the_list_but_not_under_a_click() {
        let mut g = test_gallery_in("recent-deleted");
        let gone = g.items[0].path.with_file_name("deleted-while-open.png");
        std::fs::copy(&g.items[0].path, &gone).unwrap();
        g.items.insert(0, Entry::new(gone.clone()));
        let rest = paths(&g.items[1..]);
        let ctx = egui::Context::default();
        run_until(&ctx, &mut g, |g| g.files.len() == 4);
        let size = main_window::bytes(std::fs::metadata(&gone).unwrap().len());
        assert!(details(g.files.get(&gone), None).starts_with(&size));
        g.selected = Some(gone.clone());
        g.picked = vec![rest[0].clone(), gone.clone()];

        let button = |pressed| egui::Event::PointerButton {
            pos: pos2(5.0, 5.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        // Held first: a quick check could be done before the click began.
        run(&ctx, &mut gallery_ui(&mut g), vec![vec![button(true)]]);
        std::fs::remove_file(&gone).unwrap();
        g.refresh();
        run_until(&ctx, &mut g, |g| g.any_gone);
        run(&ctx, &mut gallery_ui(&mut g), vec![]);
        assert_eq!(g.items.len(), 4);
        run(&ctx, &mut gallery_ui(&mut g), vec![vec![button(false)], vec![]]);
        assert_eq!(paths(&g.items), rest);
        assert_eq!((g.selected, g.picked), (None, vec![rest[0].clone()]));
    }

    /// A drive that doesn't answer keeps its cards, and isn't asked for
    /// their thumbnails until it's back.
    #[test]
    fn an_unreachable_file_stays_listed() {
        let mut g = test_gallery_in("recent-unreachable");
        let path = g.items[0].path.clone();
        let ctx = egui::Context::default();
        g.stale = false;
        g.files.insert(path.clone(), File::Unreachable);
        run(&ctx, &mut gallery_ui(&mut g), vec![]);
        assert_eq!(g.items.len(), 3);
        assert!(g.thumbs.is_empty()); // nothing was asked of the loader
        assert_eq!(details(g.files.get(&path), None), "can't be reached");
        g.refresh();
        run_until(&ctx, &mut g, |g| matches!(g.thumbs.get(&(path.clone(), false)), Some(Thumb::Ready { .. })));
    }

    /// A capture saved while a check runs, which may have seen it missing,
    /// stays; one saved while the folder is scanned stays first.
    #[test]
    fn a_capture_saved_during_a_check_stays() {
        let mut g = test_gallery_in("recent-saved");
        let new = g.items[0].path.with_file_name("saved-during-check.png");
        let _ = std::fs::remove_file(&new);
        g.items.push(Entry::new(new.clone()));
        let ctx = egui::Context::default();
        run(&ctx, &mut gallery_ui(&mut g), vec![]);
        std::fs::copy(&g.items[0].path, &new).unwrap();
        g.add(new.clone());
        run_until(&ctx, &mut g, |g| matches!(g.files.get(&new), Some(File::Found { .. })));
        assert_eq!(g.items[0].path, new);
        assert_eq!(g.items.len(), 4);

        // First run: the folder is scanned.
        let scanned: Vec<_> = crate::history::scan(new.parent().unwrap(), MAX_ITEMS, &|| true)
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        g.items.truncate(1);
        g.checker.scan(new.parent().unwrap(), MAX_ITEMS);
        run_until(&ctx, &mut g, |g| !g.checker.scanning());
        let expected: Vec<_> = std::iter::once(new.clone())
            .chain(scanned.into_iter().filter(|p| *p != new))
            .collect();
        assert_eq!(paths(&g.items), expected);
    }

    /// Scrolled past quickly, cards that haven't loaded are forgotten, and
    /// asked for again when they're back on screen.
    #[test]
    fn cards_that_scrolled_away_are_forgotten() {
        let mut g = test_gallery_in("recent-scrolled");
        g.loader = Loader::default(); // loads nothing
        g.stale = false;
        g.items = (0..200).map(|i| Entry::new(format!("{i}.png").into())).collect();
        g.files = g.items.iter().map(|e| (e.path.clone(), File::Saved)).collect();
        let ctx = egui::Context::default();
        run(&ctx, &mut gallery_ui(&mut g), vec![]);
        let first: HashSet<_> = g.thumbs.keys().cloned().collect();
        assert!(first.contains(&("0.png".into(), true)) && first.contains(&("0.png".into(), false)));
        let scroll = |y| {
            let wheel = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, y),
                phase: egui::TouchPhase::Move,
                modifiers: Default::default(),
            };
            vec![vec![egui::Event::PointerMoved(pos2(300.0, 560.0)), wheel]; 60]
        };
        run(&ctx, &mut gallery_ui(&mut g), scroll(-400.0));
        run(&ctx, &mut gallery_ui(&mut g), vec![vec![]; 60]);
        assert!(g.thumbs.contains_key(&("199.png".into(), false)));
        assert!(!g.thumbs.contains_key(&("5.png".into(), false)));
        assert!(g.thumbs.len() <= first.len() + 5, "{}", g.thumbs.len());
        run(&ctx, &mut gallery_ui(&mut g), scroll(400.0));
        run(&ctx, &mut gallery_ui(&mut g), vec![vec![]; 60]);
        assert_eq!(g.thumbs.keys().cloned().collect::<HashSet<_>>(), first);
    }

    /// A second click on Delete, landing between the file going and its card
    /// going, isn't an attempt to delete it again.
    #[test]
    fn a_file_thats_gone_isnt_deleted_again() {
        let mut g = test_gallery_in("recent-delete-twice");
        let ctx = egui::Context::default();
        let frame = |g: &mut Gallery, events: Vec<egui::Event>| {
            let mut actions = Vec::new();
            crate::preview::lay_out(&ctx, [900.0, 640.0], events, &mut |root: &mut egui::Ui| {
                crate::theme::apply(root.ctx());
                egui::CentralPanel::default().show(root, |ui| g.ui(ui, "", &mut actions));
            });
            actions.into_iter().find_map(|a| match a {
                Action::Delete(p) => Some(p),
                _ => None,
            })
        };
        let click = |g: &mut Gallery, pos, gone: Option<&Path>| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(g, vec![egui::Event::PointerMoved(pos)]);
            frame(g, vec![button(true)]);
            if let Some(path) = gone {
                std::fs::remove_file(path).unwrap();
                g.remove(path);
            }
            frame(g, vec![button(false)])
        };
        // Delete is at the right, somewhere between the preview and the grid.
        let first = g.items[0].path.clone();
        let delete = (300..440)
            .step_by(8)
            .map(|y| pos2(860.0, y as f32))
            .find(|&pos| click(&mut g, pos, None).as_ref() == Some(&first))
            .expect("a Delete button");
        assert_eq!(click(&mut g, delete, Some(&first)), None);
        // The one after it takes its place.
        run_until(&ctx, &mut g, |g| g.items.len() == 2);
        assert_eq!(click(&mut g, delete, None), Some(g.items[0].path.clone()));
    }

    /// Small pictures are kept until their file is deleted from Recent, falls
    /// off the end of the history, is found to be gone, or the list is
    /// cleared. Runs itself again with a config folder of its own.
    #[test]
    fn kept_pictures_go_with_their_entries() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("recent-kept");
        if std::env::var_os("SNAPR_CONFIG_DIR").is_none_or(|d| d != dir) {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let test = "gallery::tests::kept_pictures_go_with_their_entries";
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test])
                .env("SNAPR_CONFIG_DIR", &dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
            return;
        }
        let kept = || std::fs::read_dir(dir.join("thumbnails")).map_or(0, |d| d.count());
        let shots: Vec<_> = (0..4).map(|i| dir.join(format!("shot{i}.png"))).collect();
        for shot in &shots {
            image::RgbaImage::new(1000, 800).save(shot).unwrap();
            history::add(shot);
        }
        let ctx = egui::Context::default();
        let ready = |g: &Gallery| g.thumbs.len() == g.items.len() + 1 && g.thumbs.values().all(|t| matches!(t, Thumb::Ready { .. }));
        // A little after each is on screen.
        let settle = |g: &mut Gallery, n: usize| run_until(&ctx, g, |g| g.items.len() == n && ready(g) && kept() == n);
        let mut g = Gallery::new(&dir, String::new(), || {});
        settle(&mut g, 4);

        // Deleted from Recent, as `Action::Delete` does.
        std::fs::remove_file(&shots[3]).unwrap();
        history::remove(&shots[3]);
        assert_eq!(kept(), 3);
        // Not under the mouse, though.
        let button = |pressed| egui::Event::PointerButton {
            pos: pos2(300.0, 5.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        run(&ctx, &mut gallery_ui(&mut g), vec![vec![egui::Event::PointerMoved(pos2(300.0, 5.0)), button(true)]]);
        g.remove(&shots[3]);
        run(&ctx, &mut gallery_ui(&mut g), vec![vec![]; 3]);
        assert_eq!(g.items.len(), 4);
        run(&ctx, &mut gallery_ui(&mut g), vec![vec![button(false)]]);
        settle(&mut g, 3);

        // Deleted in another app.
        std::fs::remove_file(&shots[2]).unwrap();
        g.refresh();
        settle(&mut g, 2);

        // Pushed off the end of the history.
        let others: String = (0..499).map(|i| format!("{i}.png\n")).collect();
        std::fs::write(dir.join("history.txt"), format!("{}\n{others}", shots[0].display())).unwrap();
        history::add(Path::new("one more.png"));
        assert_eq!(kept(), 1);

        g.clear();
        assert!(!dir.join("thumbnails").exists());
        // And it stays empty, with nothing left loading.
        run(&ctx, &mut gallery_ui(&mut g), vec![]);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!dir.join("thumbnails").exists() && g.thumbs.is_empty());
    }

    /// Ctrl-clicks cards, saving the last frame as `target/ctrl-click.png`.
    /// Set `CLICKS` to `x,y;x,y;...` (points, see `test_gallery`).
    #[test]
    #[ignore]
    fn ctrl_click_preview() {
        let mut g = test_gallery();
        let mut ui = gallery_ui(&mut g);
        let mut screen = crate::preview::Offscreen::new([900, 640], 1.0);
        for _ in 0..30 {
            screen.run(Vec::new(), &mut ui);
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let clicks = std::env::var("CLICKS").unwrap_or_default();
        let points: Vec<_> = clicks
            .split(';')
            .filter_map(|p| p.split_once(','))
            .map(|(x, y)| pos2(x.parse().unwrap(), y.parse().unwrap()))
            .collect();
        for events in ctrl_clicks(&points) {
            screen.run(events, &mut ui);
        }
        screen.save("ctrl-click");
    }

    /// Renders the page with the large preview showing, the pointer over it,
    /// to `target/recent-page.png`:
    /// `cargo test recent_page_preview -- --ignored`.
    #[test]
    #[ignore]
    fn recent_page_preview() {
        let mut g = test_gallery();
        let mut screen = crate::preview::Offscreen::new([920, 640], 1.0);
        let mut ui = |root: &mut egui::Ui| {
            crate::theme::apply(root.ctx());
            egui::CentralPanel::default()
                .frame(egui::Frame::central_panel(root.style()).inner_margin(egui::Margin::ZERO))
                .show(root, |ui| g.ui(ui, crate::settings::DEFAULT_HOTKEY, &mut Vec::new()));
        };
        for _ in 0..30 {
            screen.run(vec![egui::Event::PointerMoved(pos2(460.0, 150.0))], &mut ui);
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        screen.save("recent-page");
    }

    /// Renders the page with uploads that failed, the shown one everywhere
    /// and another at one of two destinations, in both themes, to
    /// `target/recent-failed-preview.png` and `recent-failed-light-preview.png`:
    /// `cargo test recent_failed_preview -- --ignored`.
    #[test]
    #[ignore]
    fn recent_failed_preview() {
        for (name, dark) in [("recent-failed-preview", true), ("recent-failed-light-preview", false)] {
            let mut g = test_gallery();
            g.items[0].failed = vec!["Cloudflare R2".into()];
            g.items[2].link = Some("https://files.catbox.moe/abc.png".into());
            g.items[2].failed = vec!["Cloudflare R2".into()];
            crate::preview::render(name, [920, 628], 1.0, |root| {
                crate::preview::themed(root, dark);
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::central_panel(root.style())
                            .inner_margin(egui::Margin::ZERO),
                    )
                    .show(root, |ui| g.ui(ui, crate::settings::DEFAULT_HOTKEY, &mut Vec::new()));
            });
        }
    }

    /// Renders the page with nothing in it to `target/recent-empty-preview.png`:
    /// `cargo test empty_state_preview -- --ignored`.
    #[test]
    #[ignore]
    fn empty_state_preview() {
        let mut g = test_gallery();
        g.items.clear();
        crate::preview::render("recent-empty-preview", [920, 628], 1.0, |root| {
            crate::theme::apply(root.ctx());
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::central_panel(root.style())
                        .inner_margin(egui::Margin::ZERO),
                )
                .show(root, |ui| g.ui(ui, crate::settings::DEFAULT_HOTKEY, &mut Vec::new()));
        });
    }

    /// How long until every picture on screen is there, with the images in
    /// `BENCH_FOLDER` listed. `BENCH_SCENE`: `open`, `scroll` (to the end, in
    /// a second), `max` (in a maximised window) or `click` (the last card on
    /// screen in one, half a second in, until its large preview is there).
    /// `BENCH_TIMES` over, the window opened again for each. It stops at
    /// once, so the process's CPU time is what it took. Keeps thumbnails in
    /// `SNAPR_CONFIG_DIR`, so it refuses to run without one:
    /// `cargo test recent_thumbnails_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn recent_thumbnails_timing() {
        use std::time::Instant;
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
        var("SNAPR_CONFIG_DIR");
        let (folder, scene) = (PathBuf::from(var("BENCH_FOLDER")), var("BENCH_SCENE"));
        let mut files: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|f| f.unwrap().path()).collect();
        files.sort();
        let maximised = matches!(scene.as_str(), "max" | "click");
        let size = if maximised { vec2(2500.0, 1360.0) } else { vec2(920.0, 660.0) };
        let act_at = match scene.as_str() {
            "scroll" => 60,
            "click" => 30,
            _ => 0,
        };
        for _ in 0..var("BENCH_TIMES").parse().unwrap() {
            let ctx = egui::Context::default();
            let mut g = Gallery::new(&folder, String::new(), || {});
            g.checker.stop_scan();
            g.items = files.iter().cloned().map(Entry::new).collect();
            g.show_preview = true;
            g.preview_share = PREVIEW_SHARE;
            let mut started = Instant::now();
            let mut clicked = None;
            for frame in 0.. {
                let t = Instant::now();
                let mut events = vec![egui::Event::PointerMoved(pos2(size.x / 2.0, size.y - 60.0))];
                if scene == "scroll" && frame <= act_at {
                    events.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(0.0, -120.0),
                        phase: egui::TouchPhase::Move,
                        modifiers: Default::default(),
                    });
                }
                if frame == act_at && act_at > 0 {
                    started = t;
                    if scene == "click" {
                        clicked = files.iter().rev().find(|f| g.thumbs.contains_key(&((*f).clone(), false))).cloned();
                        g.selected = clicked.clone();
                    }
                }
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                };
                ctx.run_ui(input, gallery_ui(&mut g)).textures_delta.clear();
                let ready = |key: &(PathBuf, bool)| matches!(g.thumbs.get(key), Some(Thumb::Ready { .. }));
                let all = match (&clicked, scene.as_str()) {
                    (Some(f), _) => ready(&(f.clone(), true)),
                    (None, "scroll") => files.iter().rev().take(4).all(|f| ready(&(f.clone(), false))),
                    _ => g.files.len() == files.len() && g.thumbs.keys().all(ready),
                };
                if frame > act_at + 1 && all {
                    break;
                }
                assert!(started.elapsed().as_secs() < 60, "still loading");
                std::thread::sleep(Duration::from_micros(16_667).saturating_sub(t.elapsed()));
            }
            println!("{scene}, {} files: ready after {} ms", files.len(), started.elapsed().as_millis());
        }
    }

    /// How long the page holds up the window: opening it, then `BENCH_SECS`
    /// seconds of frames, with `BENCH_COUNT` entries in `BENCH_FOLDER` (made
    /// if it's a local folder; a share that isn't there works too). Writes
    /// the history in `SNAPR_CONFIG_DIR`, so it refuses to run without one:
    /// `cargo test recent_files_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn recent_files_timing() {
        use std::time::Instant;
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
        let config = PathBuf::from(var("SNAPR_CONFIG_DIR"));
        let folder = PathBuf::from(var("BENCH_FOLDER"));
        let count: usize = var("BENCH_COUNT").parse().unwrap();
        let secs = Duration::from_secs_f32(var("BENCH_SECS").parse().unwrap());
        let paths: Vec<_> = (0..count).map(|i| folder.join(format!("shot {i:03}.txt"))).collect();
        if !folder.to_string_lossy().starts_with(r"\\") {
            std::fs::create_dir_all(&folder).unwrap();
            paths.iter().for_each(|p| std::fs::write(p, "made up").unwrap());
        }
        std::fs::create_dir_all(&config).unwrap();
        let history: String = paths.iter().map(|p| format!("{}\n", p.display())).collect();
        std::fs::write(config.join("history.txt"), &history).unwrap();
        // So the antivirus has seen it before the clock starts.
        std::fs::read(config.join("history.txt")).unwrap();

        let ctx = egui::Context::default();
        let size = if std::env::var_os("BENCH_MAXIMISED").is_some() { vec2(2500.0, 1360.0) } else { vec2(920.0, 660.0) };
        let start = Instant::now();
        let mut g = Gallery::new(&folder, String::new(), || {});
        let opened = start.elapsed();
        g.show_preview = true;
        let (mut frames, mut frozen) = (Vec::new(), Duration::ZERO);
        while start.elapsed() < opened + secs {
            let t = Instant::now();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            ctx.run_ui(input, gallery_ui(&mut g)).textures_delta.clear();
            let took = t.elapsed();
            if took > Duration::from_millis(100) {
                frozen += took;
            }
            frames.push(took);
            std::thread::sleep(Duration::from_millis(16).saturating_sub(took));
        }
        frames.sort();
        println!(
            "{count} in {}: opened in {opened:.2?}; {} frames, median {:.2?}, slowest {:.2?}, frozen for {frozen:.1?}; {} listed",
            folder.display(),
            frames.len(),
            frames[frames.len() / 2],
            frames[frames.len() - 1],
            g.items.len().min(MAX_ITEMS),
        );
        assert_eq!(std::fs::read_to_string(config.join("history.txt")).unwrap(), history);
    }
}
