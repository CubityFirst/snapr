//! One capture: the frozen overlays, annotating them, and dragging out the
//! region to save. Releasing the region drag takes the screenshot.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::CursorIcon;
use egui_wgpu::wgpu;
use image::RgbaImage;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, ModifiersState, NamedKey, PhysicalKey};
use winit::window::WindowId;

use crate::annotate::{Annotation, Canvas, CaretMove, Handle, RedactImage, Style, Tool};
use crate::capture::{self, Rect};
use crate::gpu::Gpu;
use crate::naming::Context;
use crate::overlay::{Frame, Overlay};
use crate::settings::{CrosshairInfo, MagnifierScroll, ToolKeys};
use crate::toolbar::{Action, CursorInfo};
use crate::touch::Finger;

pub enum Outcome {
    Continue,
    Cancel,
    Done {
        image: RgbaImage,
        save_file: bool,
        /// The region taken, for capturing it again.
        rect: Rect,
    },
    /// A region was picked for screen recording.
    Record(Rect),
    /// A region was picked to look for QR codes in.
    Scan(RgbaImage),
    /// A pixel's colour was picked (the colour picker).
    Color([u8; 3]),
    /// A region was picked to pin to the screen, where it was.
    Pin(RgbaImage, Rect),
}

/// What the region being picked is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Screenshot,
    Record,
    /// Reading QR codes (the QR code tool).
    Scan,
    /// Picking a pixel's colour: a click picks, there's no region.
    PickColor,
    /// Pinning a region to the screen.
    Pin,
}

impl Purpose {
    /// Shown at the top of the screen while picking, for anything but a
    /// screenshot.
    fn hint(self, scroll: MagnifierScroll) -> Option<&'static str> {
        match self {
            Purpose::Screenshot => None,
            Purpose::Record => Some("Select a region to record"),
            Purpose::Scan => Some("Select a QR code to read"),
            Purpose::PickColor => Some(match scroll {
                MagnifierScroll::Zoom => crate::locale::spelled!(
                    "Click to pick a colour \u{2014} arrow keys move one pixel, scroll zooms"
                ),
                MagnifierScroll::Resize => crate::locale::spelled!(
                    "Click to pick a colour \u{2014} arrow keys move one pixel, \
                     scroll resizes the magnifier"
                ),
            }),
            Purpose::Pin => Some("Select a region to pin to the screen"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Grab {
    None,
    /// Dragging out the region from `anchor`. Holding Ctrl moves the whole
    /// region with the mouse instead of resizing it.
    Region {
        anchor: (f64, f64),
    },
    Draw,
    /// Typing text: keys go to it until Enter, Esc or a click elsewhere.
    Type,
    /// Pressed on the text being typed, at `at`: let go there, it puts the
    /// caret there; dragged, it moves the text.
    Caret {
        at: (f64, f64),
    },
}

thread_local! {
    /// Where text copied out of text being typed goes; kept, as on Linux the
    /// copy lasts only as long as it does.
    static CLIPBOARD: std::cell::RefCell<Option<arboard::Clipboard>> = const { std::cell::RefCell::new(None) };
}

/// How far (in pixels) the mouse has to move with the button down before
/// it's a drag rather than a click.
const DRAG_THRESHOLD: f64 = 3.0;

/// Pixels across the magnifier at first (odd, so one is in the middle).
pub const MAGNIFIER_PIXELS: u32 = 15;
/// The fewest and most pixels the mouse wheel zooms (or resizes) the
/// magnifier between. Resizing goes one step smaller still, to hide it.
pub const MAGNIFIER_ZOOM: (i32, i32) = (5, 45);

/// How close (in pixels) a press must be to a line's or an arrow's middle
/// node, a step's point or a clip's corner to grab it. Well beyond the handle drawn, so
/// it's easy to hit.
const NODE_RADIUS: f64 = 16.0;

/// Whether a key is one of the arrow keys, which move the cursor a pixel.
fn is_arrow(key: &NamedKey) -> bool {
    matches!(
        key,
        NamedKey::ArrowLeft | NamedKey::ArrowRight | NamedKey::ArrowUp | NamedKey::ArrowDown
    )
}

/// Whether a region is too small to be a drag, so it was meant as a click.
fn is_click(r: &Rect) -> bool {
    r.w < 4 && r.h < 4
}

/// The region between `anchor` and the cursor; a square with `square` (Shift).
fn region_rect(anchor: (f64, f64), cursor: (f64, f64), square: bool) -> Rect {
    let mut end = cursor;
    if square {
        let (dx, dy) = (cursor.0 - anchor.0, cursor.1 - anchor.1);
        let side = dx.abs().max(dy.abs());
        end = (anchor.0 + side.copysign(dx), anchor.1 + side.copysign(dy));
    }
    Rect::from_points(anchor, end)
}

/// State that decides which overlays need redrawing after a change.
struct Snap {
    cursor: Option<(f64, f64)>,
    selection: Option<Rect>,
    host: Option<WindowId>,
    canvas: Option<Rect>,
}

pub struct Session {
    overlays: HashMap<WindowId, Overlay>,
    pub context: Context,
    annotate: bool,
    pub purpose: Purpose,
    /// Custom frame-rate limit, if any.
    interval: Option<Duration>,
    /// What's shown beside the crosshair while selecting a region.
    crosshair_info: CrosshairInfo,
    /// Pixels across the magnifier; the mouse wheel zooms or resizes it. 0
    /// when resizing has hidden it.
    pub magnifier: u32,
    /// Mouse wheel movement not yet used up by a whole step (touchpads
    /// scroll in small amounts).
    wheel: f64,
    cursor: Option<(f64, f64)>,
    grab: Grab,
    /// Where the left button last went down, to tell clicks from drags.
    pressed_at: Option<(f64, f64)>,
    /// The mouse has gone further than [`DRAG_THRESHOLD`] from `pressed_at`
    /// since: a drag, even if it comes back.
    dragged: bool,
    /// Other apps' windows (ids and frames) when the capture started,
    /// topmost first. Hovering one highlights it, and a click takes it.
    windows: Vec<(u32, Rect)>,
    /// Annotations drawn on the frozen screen, if any.
    canvas: Option<Canvas>,
    /// The GPU copy of the annotations, shared by all overlays.
    layer: Option<wgpu::Texture>,
    pub tool: Tool,
    pub style: Style,
    /// What the image redaction tool covers areas with; black boxes without.
    pub redact_image: Option<RedactImage>,
    /// Said while the tool is picked and there's no picture: why not.
    pub redact_hint: &'static str,
    /// The keys that pick the tools, set in Settings.
    pub tool_keys: Arc<ToolKeys>,
    modifiers: ModifiersState,
    /// A right-click that will close the capture when the button is released,
    /// so the release doesn't reach the window underneath (and, say, open
    /// its context menu).
    close_on_right_release: bool,
    /// A touchscreen finger, played as the mouse.
    finger: Finger,
    /// Keys pressed inside the overlay, so their auto-repeat isn't mistaken
    /// for a key held from before it opened.
    keys_down: HashSet<PhysicalKey>,
    /// Keys already held when the overlay opened, e.g. the H of a Ctrl+H
    /// hotkey. They're ignored until released, or they'd pick a tool.
    stale_keys: HashSet<PhysicalKey>,
}

impl Session {
    /// Blanks the overlays before they close (see `Overlay::clear`).
    #[cfg(target_os = "linux")]
    pub fn clear(&mut self, gpu: &Gpu) {
        for overlay in self.overlays.values_mut() {
            overlay.clear(gpu);
        }
    }

    /// A capture of every monitor. `gpu` is asked for the device once the
    /// screen's been grabbed.
    #[allow(clippy::too_many_arguments)]
    pub fn new<'g>(
        event_loop: &ActiveEventLoop,
        gpu: impl FnOnce() -> Result<&'g Gpu, String>,
        annotate: bool,
        overlay_fps: u32,
        crosshair_info: CrosshairInfo,
        magnifier: u32,
        style: Style,
        snap_to: &[&winit::window::Window],
        cursor: bool,
    ) -> Result<Self, String> {
        // Grab every monitor first so the "frozen" frame is from the moment
        // the hotkey was pressed, before any of our windows appear.
        let time = chrono::Local::now();
        #[cfg(target_os = "macos")]
        if !crate::macos::screen_recording_allowed() {
            return Err(crate::macos::SCREEN_RECORDING_OFF.into());
        }
        // Before any overlay is up, which would count as in front.
        let (process, title) = capture::foreground_window();
        let windows = capture::window_rects(snap_to);
        let monitors: Vec<_> = event_loop.available_monitors().collect();
        // On macOS the overlays' windows go up (clear, so they're not in the
        // capture) while the screen is captured: macOS takes a few frames to
        // count a new window as on screen, and none can be drawn until then.
        #[cfg(target_os = "macos")]
        let mut opened: Vec<_> = monitors
            .iter()
            .filter_map(|m| {
                let window = Overlay::open_window(event_loop, m, m.size()).ok()?;
                window.set_visible(true);
                Some((m.position(), window))
            })
            .collect();
        let shots = match capture::capture_all(cursor) {
            Ok(s) if !s.is_empty() => s,
            Ok(_) => return Err("no monitors found".into()),
            Err(e) => return Err(capture::failure(e)),
        };
        // Only now: a device let go of in the tray is opened again meanwhile.
        let gpu = gpu()?;
        let mut overlays = HashMap::new();
        for shot in shots {
            #[cfg(target_os = "macos")]
            let window = crate::overlay::nearest(&monitors, shot.pos)
                .and_then(|m| opened.iter().position(|(p, _)| *p == m.position()))
                .map(|i| opened.remove(i).1);
            #[cfg(not(target_os = "macos"))]
            let window = None;
            match Overlay::new(event_loop, gpu, shot, &monitors, overlay_fps == 0, window) {
                Ok(o) => {
                    overlays.insert(o.window.id(), o);
                }
                Err(e) => eprintln!("failed to create overlay: {e}"),
            }
        }
        if overlays.is_empty() {
            return Err("couldn't open any overlay windows".into());
        }
        let mut session = Self {
            overlays,
            context: Context {
                process,
                title,
                ..Context::new(time)
            },
            annotate,
            purpose: Purpose::Screenshot,
            interval: (overlay_fps > 0).then(|| Duration::from_secs_f64(1.0 / overlay_fps as f64)),
            crosshair_info,
            // Hidden by resizing, then switched to zooming: show it again.
            magnifier: match crosshair_info.scroll {
                MagnifierScroll::Zoom if magnifier == 0 => MAGNIFIER_PIXELS,
                _ => magnifier,
            },
            wheel: 0.0,
            cursor: capture::cursor_position(),
            grab: Grab::None,
            pressed_at: None,
            dragged: false,
            windows,
            canvas: None,
            layer: None,
            // Every capture starts by selecting a region.
            tool: Tool::Select,
            style,
            redact_image: None,
            redact_hint: crate::redact_picture::NOT_CHOSEN,
            tool_keys: Arc::default(),
            modifiers: ModifiersState::empty(),
            close_on_right_release: false,
            finger: Finger::default(),
            keys_down: HashSet::new(),
            stale_keys: HashSet::new(),
        };
        let ids: Vec<_> = session.overlays.keys().copied().collect();
        for id in ids {
            let frame = session.frame_for(id);
            session
                .overlays
                .get_mut(&id)
                .expect("exists")
                .show(gpu, &frame);
        }
        // Focus just one, for the keyboard shortcuts: focusing each in turn
        // makes them fight over it.
        if let Some(o) = session
            .focus_target()
            .and_then(|id| session.overlays.get(&id))
        {
            crate::focus::focus(&o.window);
        }
        Ok(session)
    }

    /// The overlay to give keyboard focus: the toolbar's, else the one under
    /// the cursor.
    fn focus_target(&self) -> Option<WindowId> {
        self.toolbar_host().or_else(|| {
            let c = self.cursor?;
            self.overlays
                .iter()
                .find(|(_, o)| o.global_rect().contains(c))
                .map(|(id, _)| *id)
                .or_else(|| self.overlays.keys().next().copied())
        })
    }

    pub fn has_window(&self, id: WindowId) -> bool {
        self.overlays.contains_key(&id)
    }

    /// Takes focus back after a capture stacked on top of this one closed.
    pub fn resume(&mut self) {
        self.finish_typing();
        self.grab = Grab::None;
        // The cursor may have moved while the other capture was open.
        self.cursor = capture::cursor_position().or(self.cursor);
        let target = self.focus_target();
        for (id, o) in &mut self.overlays {
            o.request_redraw();
            if Some(*id) == target {
                crate::focus::focus(&o.window);
            }
        }
    }

    /// The region being dragged out (not counting a click that hasn't moved
    /// far enough to be a drag).
    fn selection(&self) -> Option<Rect> {
        if self.purpose == Purpose::PickColor {
            return None;
        }
        match (self.grab, self.cursor) {
            (Grab::Region { anchor }, Some(c)) => {
                Some(region_rect(anchor, c, self.modifiers.shift_key())).filter(|r| !is_click(r))
            }
            _ => None,
        }
    }

    /// The window under the cursor while choosing a region, clipped to its
    /// monitor: what a click would take.
    fn hovered_window(&self) -> Option<Rect> {
        let region_tool = self.tool == Tool::Select || !self.annotate;
        let choosing = match self.grab {
            Grab::None => true,
            Grab::Region { .. } => self.selection().is_none(),
            Grab::Draw | Grab::Type | Grab::Caret { .. } => false,
        };
        if !region_tool || !choosing || self.over_toolbar() || self.purpose == Purpose::PickColor {
            return None;
        }
        let c = self.cursor?;
        let monitor = self.monitor_at(c)?;
        self.windows
            .iter()
            .find(|(_, w)| w.contains(c))?
            .1
            .intersect(&monitor)
    }

    /// The dragged region, or else the window a click would take.
    fn shown_selection(&self) -> Option<Rect> {
        self.selection().or_else(|| self.hovered_window())
    }

    fn monitor_at(&self, p: (f64, f64)) -> Option<Rect> {
        self.overlays
            .values()
            .map(|o| o.global_rect())
            .find(|r| r.contains(p))
    }

    /// The overlay showing the toolbar: the one under the cursor.
    fn toolbar_host(&self) -> Option<WindowId> {
        if !self.annotate {
            return None;
        }
        let find = |p| {
            self.overlays
                .iter()
                .find(|(_, o)| o.global_rect().contains(p))
                .map(|(id, _)| *id)
        };
        self.cursor
            .and_then(find)
            .or_else(|| find((0.0, 0.0)))
            .or_else(|| self.overlays.keys().next().copied())
    }

    /// The whole monitor under the cursor (or hosting the toolbar).
    fn current_monitor(&self) -> Option<Rect> {
        self.cursor.and_then(|c| self.monitor_at(c)).or_else(|| {
            self.toolbar_host()
                .and_then(|id| self.overlays.get(&id))
                .map(|o| o.global_rect())
        })
    }

    fn frame_for(&self, id: WindowId) -> Frame {
        let dragging = self.selection().is_some();
        let selection = self.shown_selection();
        let region_tool = self.tool == Tool::Select || !self.annotate;
        let canvas = self.canvas.as_ref();
        let editing = canvas.is_some_and(Canvas::is_editing);
        let text_tool = self.tool == Tool::Text && self.annotate;
        let arrow_nodes = match canvas {
            Some(c)
                if matches!(self.tool, Tool::Line | Tool::Arrow | Tool::Step | Tool::Clip)
                    && (editing || self.grab == Grab::None) =>
            {
                c.bend_nodes(self.tool)
            }
            _ => Vec::new(),
        };
        // The handle being dragged, or that a press here would grab.
        let handle = canvas.zip(self.cursor).and_then(|(c, p)| match self.grab {
            Grab::Draw => c.held_corner(),
            Grab::None => c.handle_at((p.0 as f32, p.1 as f32), NODE_RADIUS as f32, self.tool),
            _ => None,
        });
        let over_movable = self.grab == Grab::None
            && canvas
                .zip(self.cursor)
                .is_some_and(|(c, p)| c.movable_at((p.0 as f32, p.1 as f32), self.tool));
        let hovered = canvas
            .zip(self.cursor)
            .filter(|_| self.annotate && self.grab == Grab::None && !self.over_toolbar())
            .and_then(|(c, p)| c.deletable_highlight((p.0 as f32, p.1 as f32)));
        let picking = self.purpose == Purpose::PickColor;
        let on_this_monitor = self
            .cursor
            .zip(self.overlays.get(&id))
            .is_some_and(|(c, o)| o.global_rect().contains(c));
        Frame {
            selection,
            layer: self.canvas.as_ref().map(|c| c.rect),
            // Dim while choosing a region; draw, or pick a colour, on an
            // undimmed screen.
            dim_all: region_tool && !picking,
            show_toolbar: !dragging && self.toolbar_host() == Some(id),
            tool_keys: self.tool_keys.clone(),
            tool: self.tool,
            style: self.style,
            can_undo: self.canvas.as_ref().is_some_and(|c| c.can_undo()),
            can_redo: self.canvas.as_ref().is_some_and(|c| c.can_redo()),
            // Over text, the text tool shows where a click puts the caret;
            // the hand is only for once it's dragged.
            cursor: if let Some(Handle::Corner { falling }) = handle {
                if falling { CursorIcon::ResizeNwSe } else { CursorIcon::ResizeNeSw }
            } else if editing && self.grab == Grab::Draw && (!text_tool || self.dragged) {
                CursorIcon::Grabbing
            } else if handle.is_some() || (over_movable && !text_tool) {
                CursorIcon::Grab
            } else if text_tool {
                CursorIcon::Text
            } else {
                CursorIcon::Crosshair
            },
            hovered,
            arrow_nodes: arrow_nodes
                .into_iter()
                .map(|(x, y)| (x as f64, y as f64))
                .collect(),
            // On the monitor with the cursor, unless the region covers it.
            hint: self
                .purpose
                .hint(self.crosshair_info.scroll)
                .or_else(|| {
                    matches!(self.grab, Grab::Type | Grab::Caret { .. }).then_some(
                        "Type your text \u{2014} Enter to finish, Shift+Enter for a new line",
                    )
                })
                .or_else(|| {
                    (self.annotate && self.tool == Tool::Image && self.redact_image.is_none())
                        .then_some(self.redact_hint)
                })
                .filter(|_| !dragging && on_this_monitor),
            cursor_info: self
                .cursor
                .filter(|_| on_this_monitor)
                .and_then(|c| Some((c, self.cursor_info(c)?))),
        }
    }

    /// The card beside the cursor at `c`: the colour picker's magnifier and
    /// colour, or while selecting a region, the crosshair info chosen in
    /// Settings.
    fn cursor_info(&self, c: (f64, f64)) -> Option<CursorInfo> {
        let show = self.crosshair_info;
        let (magnifier, color) = self.card()?;
        Some(CursorInfo {
            magnifier: (magnifier && self.magnifier > 0).then(|| self.loupe_pixels(c)),
            fixed_cells: show.scroll == MagnifierScroll::Resize,
            color: color.then(|| self.pixel_at(c)),
            position: show
                .position
                .then(|| [c.0.floor() as i32, c.1.floor() as i32]),
        })
    }

    /// Whether the card beside the cursor shows, and if so whether it has
    /// the magnifier (even one resized away) and the colour.
    fn card(&self) -> Option<(bool, bool)> {
        let show = self.crosshair_info;
        let selecting = (self.tool == Tool::Select || !self.annotate)
            && self.grab != Grab::Draw
            && !self.over_toolbar();
        match self.purpose {
            Purpose::PickColor => Some((true, true)),
            _ if selecting && show.any() => Some((show.magnifier, show.color)),
            _ => None,
        }
    }

    /// Whether the cursor is over the toolbar (or one of its popups).
    fn over_toolbar(&self) -> bool {
        let Some(c) = self.cursor else { return false };
        self.toolbar_host()
            .and_then(|id| self.overlays.get(&id))
            .is_some_and(|o| o.over_toolbar(c))
    }

    fn snap(&self) -> Snap {
        Snap {
            cursor: self.cursor,
            selection: self.shown_selection(),
            host: self.toolbar_host(),
            canvas: self.canvas.as_ref().map(|c| c.rect),
        }
    }

    /// Redraws overlays affected by a change: those holding the old or new
    /// cursor or touching the old or new selection, plus (with `everything`)
    /// the toolbar and annotations.
    fn invalidate(&mut self, before: Snap, everything: bool) {
        let after = self.snap();
        // Generous margin so the border and size label above are included.
        let grow = |r: Rect| Rect {
            x: r.x - 60,
            y: r.y - 60,
            w: r.w + 120,
            h: r.h + 120,
        };
        let mut rects: Vec<Rect> = [before.selection, after.selection]
            .into_iter()
            .flatten()
            .map(grow)
            .collect();
        if everything || self.grab == Grab::Draw {
            rects.extend([before.canvas, after.canvas].into_iter().flatten());
        }
        let cursors: Vec<(f64, f64)> = [before.cursor, after.cursor]
            .into_iter()
            .flatten()
            .collect();
        let mut hosts = Vec::new();
        if everything || before.host != after.host {
            hosts.extend([before.host, after.host].into_iter().flatten());
        }
        let interval = self.interval;
        for (id, o) in &mut self.overlays {
            let win = o.global_rect();
            let touched = hosts.contains(id)
                || cursors.iter().any(|&c| win.contains(c))
                || rects.iter().any(|r| r.intersect(&win).is_some());
            if touched {
                request_redraw(o, interval);
            }
        }
    }

    fn crop(&self, rect: Rect) -> RgbaImage {
        let shots: Vec<_> = self.overlays.values().map(|o| o.placed_shot()).collect();
        capture::crop(&shots, rect).unwrap_or_else(|| RgbaImage::new(rect.w.max(1), rect.h.max(1)))
    }

    /// Window `i` at `rect` (its frame, clipped to a monitor) when other
    /// windows were covering part of it: its own pixels over the frozen
    /// screen, the frozen screen showing through its rounded corners. `None`
    /// when nothing covered it (the frozen screen already shows it) or it
    /// can't be captured.
    fn uncovered_window(&self, i: usize, rect: Rect) -> Option<RgbaImage> {
        let (id, frame) = self.windows[i];
        // A recording films the screen as it is.
        if self.purpose == Purpose::Record || !self.windows[..i].iter().any(|(_, w)| w.intersect(&frame).is_some()) {
            return None;
        }
        let mut pixels = capture::window_image(id)?;
        // Taken at its monitor's scale; a window across monitors with
        // different scales may come back another size.
        if pixels.dimensions() != (frame.w, frame.h) {
            pixels = image::imageops::resize(&pixels, frame.w, frame.h, image::imageops::FilterType::Triangle);
        }
        let mut image = self.crop(rect);
        image::imageops::overlay(&mut image, &pixels, (frame.x - rect.x).into(), (frame.y - rect.y).into());
        Some(image)
    }

    /// Makes sure the annotation canvas covers the monitor at `p`.
    fn ensure_canvas_at(&mut self, p: (f64, f64)) -> bool {
        let Some(monitor) = self.monitor_at(p) else {
            return false;
        };
        let rect = match &self.canvas {
            None => monitor,
            Some(c) if c.rect.contains(p) => return true,
            Some(c) => c.rect.union(&monitor),
        };
        let base = self.crop(rect);
        match &mut self.canvas {
            None => self.canvas = Some(Canvas::new(rect, base)),
            Some(c) => c.set_region(rect, base),
        }
        true
    }

    /// Uploads the changed part of the canvas to the GPU layer.
    fn sync_layer(&mut self, gpu: &Gpu) {
        let Some(canvas) = &mut self.canvas else {
            return;
        };
        let Some((mut areas, pixmap)) = canvas.take_dirty() else {
            return;
        };
        let (w, h) = (pixmap.width(), pixmap.height());
        let fits = self
            .layer
            .as_ref()
            .is_some_and(|l| l.width() >= w && l.height() >= h);
        if !fits {
            // Grow in steps so growing the canvas doesn't reallocate often.
            let round = |v: u32| v.div_ceil(256) * 256;
            let old = self.layer.as_ref().map_or((0, 0), |l| (l.width(), l.height()));
            let size = (round(w).max(old.0), round(h).max(old.1));
            let format = self
                .overlays
                .values()
                .next()
                .map_or(wgpu::TextureFormat::Rgba8Unorm, |o| o.texture_format);
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("annotation layer"),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            for o in self.overlays.values_mut() {
                o.set_layer(gpu, &view);
            }
            self.layer = Some(texture);
            areas = vec![Rect { x: 0, y: 0, w, h }];
        }
        let layer = self.layer.as_ref().expect("just created");
        // Send only the changed areas, not whole rows of the canvas: wgpu
        // copies just their part of each row.
        for r in areas {
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: layer,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: r.x as u32,
                        y: r.y as u32,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                pixmap.data(),
                wgpu::TexelCopyBufferLayout {
                    offset: (r.y as u64 * w as u64 + r.x as u64) * 4,
                    bytes_per_row: Some(w * 4),
                    rows_per_image: None,
                },
                wgpu::Extent3d {
                    width: r.w,
                    height: r.h,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    pub fn window_event(&mut self, gpu: &Gpu, id: WindowId, event: &WindowEvent) -> Outcome {
        // In place of the touch, so egui doesn't get both.
        if let WindowEvent::Touch(touch) = event {
            for event in self.finger.mouse_events(touch) {
                match self.window_event(gpu, id, &event) {
                    Outcome::Continue => {}
                    done => return done,
                }
            }
            return Outcome::Continue;
        }
        let Some(overlay) = self.overlays.get_mut(&id) else {
            return Outcome::Continue;
        };
        let typing_in_field = overlay.egui_event(event);
        match event {
            WindowEvent::RedrawRequested => self.redraw(gpu, id),
            WindowEvent::Resized(_) => overlay.request_redraw(),
            WindowEvent::ModifiersChanged(m) => {
                // Shift changes the shape of the region being dragged.
                let before = self.snap();
                self.modifiers = m.state();
                self.invalidate(before, false);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = overlay.to_global(*position);
                self.on_move(p);
            }
            WindowEvent::MouseWheel { delta, .. } => self.on_wheel(*delta),
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let over_toolbar = self.cursor.is_some_and(|c| overlay.over_toolbar(c));
                match state {
                    ElementState::Pressed if !over_toolbar => self.on_press(),
                    ElementState::Released => return self.on_release(),
                    _ => {}
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Right,
                ..
            } => match state {
                ElementState::Pressed => self.on_right_press(),
                ElementState::Released if self.close_on_right_release => return Outcome::Cancel,
                ElementState::Released => {}
            },
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                let key = event.physical_key;
                match event.state {
                    // Typed into a field, like the font search: not a
                    // shortcut.
                    ElementState::Pressed if typing_in_field => {}
                    ElementState::Released => {
                        self.keys_down.remove(&key);
                        self.stale_keys.remove(&key);
                    }
                    // Holding a key down repeats it into text, or keeps an
                    // arrow key moving the cursor.
                    ElementState::Pressed
                        if event.repeat
                            && !*is_synthetic
                            && (matches!(self.grab, Grab::Type | Grab::Caret { .. })
                                || matches!(&event.logical_key, Key::Named(k) if is_arrow(k)))
                            && self.keys_down.contains(&key) =>
                    {
                        return self.on_key(event);
                    }
                    // A key held as the overlay opened shows up as a synthetic
                    // press when it takes focus, or as auto-repeat.
                    ElementState::Pressed if *is_synthetic || event.repeat => {
                        if !self.keys_down.contains(&key) {
                            self.stale_keys.insert(key);
                        }
                    }
                    ElementState::Pressed if self.stale_keys.contains(&key) => {}
                    ElementState::Pressed => {
                        self.keys_down.insert(key);
                        return self.on_key(event);
                    }
                }
            }
            WindowEvent::CloseRequested => return Outcome::Cancel,
            _ => {}
        }
        Outcome::Continue
    }

    /// Draws the overlay Windows asked to paint, and any others waiting to
    /// be redrawn. Windows paints one window at a time, and only once no input
    /// is waiting: while the mouse moves, the overlay it's captured by gets
    /// every turn, and one it's dragged onto would hardly ever update.
    fn redraw(&mut self, gpu: &Gpu, id: WindowId) {
        self.sync_layer(gpu);
        let waiting: Vec<WindowId> = self
            .overlays
            .iter()
            .filter(|(other, o)| **other != id && o.redraw_pending)
            .map(|(other, _)| *other)
            .collect();
        for id in std::iter::once(id).chain(waiting) {
            self.render(gpu, id);
        }
    }

    fn render(&mut self, gpu: &Gpu, id: WindowId) {
        let frame = self.frame_for(id);
        let Some(overlay) = self.overlays.get_mut(&id) else {
            return;
        };
        overlay.due = None;
        let actions = overlay.render(gpu, &frame);
        for action in actions {
            self.apply(action);
        }
    }

    fn apply(&mut self, action: Action) {
        let before = self.snap();
        match action {
            Action::Tool(t) => {
                if t != self.tool {
                    self.finish_typing();
                }
                self.tool = t;
            }
            Action::Color(c) => self.style.set_color(self.tool, c),
            Action::Size(s) => self.style.size = s,
            Action::Pixelate(o) => self.style.pixelate = o,
            Action::Arrow(o) => self.style.arrow = o,
            Action::Bends(n) => self.style.bends = n,
            Action::ClipShadow(on) => self.style.clip_shadow = on,
            Action::Step(o) => self.style.step = o,
            Action::Text(t) => self.style.text = t,
            Action::Highlighter(shape) => self.style.highlighter = shape,
            Action::HighlighterInk(ink) => self.style.highlighter_ink = ink,
            // Mid-drag the annotation being drawn or moved is out of the
            // list undo swaps, and goes back in where it was on release.
            Action::Undo | Action::Redo if self.grab == Grab::Draw => {}
            Action::Undo => {
                self.finish_typing();
                self.canvas.iter_mut().for_each(Canvas::undo);
            }
            Action::Redo => {
                self.finish_typing();
                self.canvas.iter_mut().for_each(Canvas::redo);
            }
        }
        if let Some(c) = &mut self.canvas {
            c.restyle_typing(self.style);
        }
        self.invalidate(before, true);
    }

    /// The frozen pixels around `p` for the magnifier. Off-screen pixels
    /// are transparent.
    fn loupe_pixels(&self, p: (f64, f64)) -> RgbaImage {
        let n = self.magnifier;
        let half = n as i32 / 2;
        self.crop(Rect {
            x: p.0.floor() as i32 - half,
            y: p.1.floor() as i32 - half,
            w: n,
            h: n,
        })
    }

    /// Zooms the magnifier, if it's on: fewer, bigger pixels scrolling up,
    /// more scrolling down, its size staying the same. Or, if Settings says
    /// so, resizes it: bigger scrolling up, smaller scrolling down until it
    /// hides, its pixels staying the same size.
    fn on_wheel(&mut self, delta: MouseScrollDelta) {
        if self.cursor.is_none() || !self.card().is_some_and(|(magnifier, _)| magnifier) {
            return;
        }
        self.wheel += match delta {
            MouseScrollDelta::LineDelta(_, y) => y as f64,
            MouseScrollDelta::PixelDelta(p) => p.y / 60.0,
        };
        let steps = self.wheel.trunc();
        if steps == 0.0 {
            return;
        }
        self.wheel -= steps;
        let before = self.snap();
        let (min, max) = MAGNIFIER_ZOOM;
        let (n, steps) = (self.magnifier as i32, steps as i32);
        self.magnifier = match self.crosshair_info.scroll {
            MagnifierScroll::Zoom => (n - 2 * steps).clamp(min, max),
            MagnifierScroll::Resize => {
                // Hidden is one step below the smallest.
                let hidden = min - 2;
                let n = (n.max(hidden) + 2 * steps).clamp(hidden, max);
                if n == hidden { 0 } else { n }
            }
        } as u32;
        self.invalidate(before, false);
    }

    /// The frozen colour of the pixel at `p`.
    fn pixel_at(&self, p: (f64, f64)) -> [u8; 3] {
        let rect = Rect {
            x: p.0.floor() as i32,
            y: p.1.floor() as i32,
            w: 1,
            h: 1,
        };
        let [r, g, b, _] = self.crop(rect).get_pixel(0, 0).0;
        [r, g, b]
    }

    /// The colour of the pixel under the cursor.
    fn pick_color(&self) -> Outcome {
        match self.cursor {
            Some(c) => Outcome::Color(self.pixel_at(c)),
            None => Outcome::Continue,
        }
    }

    /// Moves the mouse pointer by whole pixels, for picking a colour exactly.
    fn nudge(&self, dx: f64, dy: f64) {
        let Some(c) = self.cursor else { return };
        let Some(o) = self.overlays.values().find(|o| o.global_rect().contains(c)) else {
            return;
        };
        let r = o.global_rect();
        // A whole pixel: Windows rounds the position, so half a pixel more
        // (to aim at its middle) went two pixels right, and none left.
        let local = winit::dpi::PhysicalPosition::new(
            c.0.floor() + dx - r.x as f64,
            c.1.floor() + dy - r.y as f64,
        );
        let _ = o.window.set_cursor_position(local);
    }

    /// Takes the screenshot of `rect`: the frozen screen plus annotations.
    fn finish(&mut self, rect: Rect, save_file: bool) -> Outcome {
        self.finish_on(rect, None, save_file)
    }

    /// Takes the screenshot of `rect`, from `base` if given (else the frozen
    /// screen), plus annotations.
    fn finish_on(&mut self, rect: Rect, base: Option<RgbaImage>, save_file: bool) -> Outcome {
        match self.purpose {
            Purpose::Record => return Outcome::Record(rect),
            Purpose::PickColor => return self.pick_color(),
            Purpose::Scan | Purpose::Pin | Purpose::Screenshot => {}
        }
        let base = base.unwrap_or_else(|| self.crop(rect));
        match self.purpose {
            Purpose::Scan => return Outcome::Scan(base),
            Purpose::Pin => return Outcome::Pin(base, rect),
            _ => {}
        }
        let mut image = base;
        if let Some(canvas) = &mut self.canvas {
            canvas.commit();
            canvas.copy_into(&mut image, rect);
        }
        Outcome::Done {
            image,
            save_file,
            rect,
        }
    }

    /// Takes the whole monitor under the cursor.
    fn finish_monitor(&mut self, save_file: bool) -> Outcome {
        match self.current_monitor() {
            Some(rect) => self.finish(rect, save_file),
            None => Outcome::Continue,
        }
    }

    fn on_move(&mut self, p: (f64, f64)) {
        let before = self.snap();
        let previous = self.cursor.replace(p);
        if !self.dragged
            && let Some(at) = self.pressed_at
        {
            self.dragged = (at.0 - p.0).hypot(at.1 - p.1) >= DRAG_THRESHOLD;
        }
        match self.grab {
            // Text picked up with the text tool stays put until it's
            // dragged: a click on it puts the caret there instead.
            Grab::Draw
                if !self.dragged
                    && self.tool == Tool::Text
                    && self.canvas.as_ref().is_some_and(Canvas::is_editing) => {}
            // Dragging the text being typed: finish it, and move it.
            Grab::Caret { at } if self.dragged => {
                self.finish_typing();
                // Dragged onto another monitor: grow the canvas to cover it.
                self.ensure_canvas_at(p);
                if let Some(c) = &mut self.canvas
                    && c.begin_move((at.0 as f32, at.1 as f32), Tool::Text)
                {
                    c.drag_to((p.0 as f32, p.1 as f32), false);
                    self.grab = Grab::Draw;
                }
            }
            Grab::Draw => {
                // Dragging (say, a clip) onto another monitor: grow the canvas
                // to cover it, or the drag disappears off its edge.
                self.ensure_canvas_at(p);
                let shift = self.modifiers.shift_key();
                if let Some(c) = &mut self.canvas {
                    match previous {
                        // Ctrl moves what's being drawn instead of reshaping it.
                        Some(prev) if self.modifiers.control_key() => {
                            c.shift_active(((p.0 - prev.0) as f32, (p.1 - prev.1) as f32))
                        }
                        _ => c.drag_to((p.0 as f32, p.1 as f32), shift),
                    }
                }
            }
            Grab::Region { anchor } if self.modifiers.control_key() => {
                // Ctrl moves the whole region.
                if let Some(prev) = previous {
                    self.grab = Grab::Region {
                        anchor: (anchor.0 + p.0 - prev.0, anchor.1 + p.1 - prev.1),
                    };
                }
            }
            Grab::Region { .. } | Grab::Type | Grab::Caret { .. } | Grab::None => {}
        }
        self.invalidate(before, false);
    }

    fn on_press(&mut self) {
        let Some(p) = self.cursor else { return };
        let before = self.snap();
        self.pressed_at = Some(p);
        self.dragged = false;
        // A click on the text being typed moves the caret (or, dragged, the
        // text) when it's let go; anywhere else it finishes the text first.
        if self.grab == Grab::Type
            && self.canvas.as_ref().is_some_and(|c| c.on_typed_text((p.0 as f32, p.1 as f32)))
        {
            self.grab = Grab::Caret { at: p };
            self.invalidate(before, true);
            return;
        }
        self.finish_typing();
        if self.tool == Tool::Select || !self.annotate {
            self.grab = Grab::Region { anchor: p };
        } else if let Some(canvas) = &mut self.canvas
            && canvas.begin_bend((p.0 as f32, p.1 as f32), NODE_RADIUS as f32, self.tool)
        {
            // Grabbed a line's or an arrow's middle node: drag to curve it.
            // Or a step's: drag to draw it out to a point. Or a clip's
            // corner: drag to resize it.
            self.grab = Grab::Draw;
        } else if let Some(canvas) = &mut self.canvas
            && canvas.begin_move((p.0 as f32, p.1 as f32), self.tool)
        {
            // Grabbed a clip, an area, a pen stroke, a line, an arrow or
            // text: drag to move it.
            self.grab = Grab::Draw;
        } else if self.ensure_canvas_at(p)
            && let (Some(canvas), Some(a)) = (
                &mut self.canvas,
                Annotation::new(self.tool, self.style, (p.0 as f32, p.1 as f32))
                    .map(|a| a.with_image(self.redact_image.clone())),
            )
        {
            // Text is typed once the click, or the drag out of a box for it,
            // is let go.
            canvas.begin(a);
            self.grab = Grab::Draw;
        }
        self.invalidate(before, true);
    }

    fn on_release(&mut self) -> Outcome {
        let before = self.snap();
        match std::mem::replace(&mut self.grab, Grab::None) {
            Grab::Region { .. } if self.purpose == Purpose::PickColor => return self.pick_color(),
            Grab::Region { anchor } => {
                let Some(cursor) = self.cursor else {
                    return Outcome::Continue;
                };
                let rect = region_rect(anchor, cursor, self.modifiers.shift_key());
                // A plain click takes the window under it, or else the
                // whole monitor.
                if is_click(&rect) {
                    let window = self.windows.iter().position(|(_, w)| w.contains(cursor));
                    let monitor = self.monitor_at(cursor);
                    if let Some((i, m)) = window.zip(monitor)
                        && let Some(rect) = self.windows[i].1.intersect(&m)
                    {
                        let base = self.uncovered_window(i, rect);
                        return self.finish_on(rect, base, true);
                    }
                    if let Some(m) = monitor {
                        return self.finish(m, true);
                    }
                } else {
                    return self.finish(rect, true);
                }
            }
            Grab::Draw => {
                // New text, and text clicked without dragging it, open for
                // typing; clicked, with the caret where it was clicked.
                let clicked = !self.dragged;
                if let Some(c) = &mut self.canvas {
                    let picked_up = c.is_editing();
                    if self.tool == Tool::Text && (clicked || !picked_up) && c.begin_typing() {
                        if picked_up && let Some(p) = self.pressed_at {
                            c.place_caret((p.0 as f32, p.1 as f32), false);
                        }
                        self.grab = Grab::Type;
                    } else {
                        c.commit();
                    }
                }
            }
            Grab::Caret { at } => {
                // Shift+click selects from the caret to there.
                if let Some(c) = &mut self.canvas {
                    c.place_caret((at.0 as f32, at.1 as f32), self.modifiers.shift_key());
                }
                self.grab = Grab::Type;
            }
            // Still typing: the click was on the toolbar.
            Grab::Type => self.grab = Grab::Type,
            Grab::None => {}
        }
        self.invalidate(before, true);
        Outcome::Continue
    }

    /// Finishes typing, keeping the text (unless there's none).
    fn finish_typing(&mut self) {
        if matches!(self.grab, Grab::Type | Grab::Caret { .. }) {
            self.grab = Grab::None;
            if let Some(c) = &mut self.canvas {
                c.commit();
            }
        }
    }

    /// Keys typed into text. Returns whether the key was used.
    fn type_key(&mut self, event: &KeyEvent, ctrl: bool) -> bool {
        let shift = self.modifiers.shift_key();
        let Some(c) = &mut self.canvas else {
            return false;
        };
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => self.finish_typing(),
            // Ctrl, Shift and the like pressed on their own, on the way to
            // a shortcut: not one yet, so typing goes on.
            Key::Named(
                NamedKey::Control
                | NamedKey::Shift
                | NamedKey::Alt
                | NamedKey::AltGraph
                | NamedKey::Super
                | NamedKey::Meta
                | NamedKey::Hyper,
            ) => {}
            Key::Named(NamedKey::Enter) if self.modifiers.shift_key() => c.type_text("\n"),
            Key::Named(NamedKey::Enter) => self.finish_typing(),
            // Ctrl moves and deletes a word at a time, or (Home and End)
            // to either end of the text, and Shift selects what the caret
            // moves over, as in any text box.
            Key::Named(NamedKey::Backspace) if ctrl => c.backspace_word(),
            Key::Named(NamedKey::Backspace) => c.backspace(),
            Key::Named(NamedKey::Delete) if ctrl => c.delete_word(),
            Key::Named(NamedKey::Delete) => c.delete(),
            Key::Named(NamedKey::ArrowLeft) if ctrl => c.move_caret(CaretMove::WordLeft, shift),
            Key::Named(NamedKey::ArrowLeft) => c.move_caret(CaretMove::Left, shift),
            Key::Named(NamedKey::ArrowRight) if ctrl => c.move_caret(CaretMove::WordRight, shift),
            Key::Named(NamedKey::ArrowRight) => c.move_caret(CaretMove::Right, shift),
            Key::Named(NamedKey::ArrowUp) => c.move_caret(CaretMove::Up, shift),
            Key::Named(NamedKey::ArrowDown) => c.move_caret(CaretMove::Down, shift),
            Key::Named(NamedKey::Home) if ctrl => c.move_caret(CaretMove::TextStart, shift),
            Key::Named(NamedKey::Home) => c.move_caret(CaretMove::Home, shift),
            Key::Named(NamedKey::End) if ctrl => c.move_caret(CaretMove::TextEnd, shift),
            Key::Named(NamedKey::End) => c.move_caret(CaretMove::End, shift),
            Key::Character(k) if ctrl && k.eq_ignore_ascii_case("a") => c.select_all(),
            // Copying or cutting selected text; with none selected, Ctrl+C
            // finishes the text and copies the screenshot, as below.
            Key::Character(k)
                if ctrl && (k.eq_ignore_ascii_case("c") || k.eq_ignore_ascii_case("x"))
                    && let Some(text) = c.selected_text() =>
            {
                // Cut text goes only once it's safely on the clipboard.
                match CLIPBOARD.with_borrow_mut(|cb| crate::output::copy_text(cb, &text)) {
                    Ok(()) if k.eq_ignore_ascii_case("x") => _ = c.delete_selection(),
                    Ok(()) => {}
                    Err(e) => eprintln!("{e}"),
                }
            }
            Key::Character(k) if ctrl && k.eq_ignore_ascii_case("v") => {
                let pasted = arboard::Clipboard::new().and_then(|mut cb| cb.get_text());
                if let Ok(text) = pasted {
                    let text = text.replace("\r\n", "\n").replace('\t', "    ");
                    c.type_text(&text.chars().filter(|ch| *ch == '\n' || !ch.is_control()).collect::<String>());
                }
            }
            // Other shortcuts (Ctrl+C, Ctrl+Z, ...) finish the text and go
            // on to do what they do; held down (say, Ctrl+X after cutting),
            // they don't. AltGr (Ctrl+Alt) types characters.
            _ if ctrl && !self.modifiers.alt_key() && event.repeat => {}
            _ if ctrl && !self.modifiers.alt_key() => {
                self.finish_typing();
                return false;
            }
            _ => {
                if let Some(text) = &event.text {
                    let text: String = text.chars().filter(|ch| !ch.is_control()).collect();
                    c.type_text(&text);
                }
            }
        }
        true
    }

    /// Right-click abandons the current drag, or closes the capture (on
    /// release) if there's none.
    fn on_right_press(&mut self) {
        let before = self.snap();
        // Right-clicking anything drawn deletes it; anywhere else it closes
        // the overlay.
        let deleted = self.grab == Grab::None
            && self.annotate
            && self
                .canvas
                .as_mut()
                .zip(self.cursor)
                .is_some_and(|(c, p)| c.delete_at((p.0 as f32, p.1 as f32)));
        self.close_on_right_release = !deleted && !self.cancel_grab();
        self.invalidate(before, true);
    }

    /// Abandons the current drag, if any. Returns whether there was one.
    fn cancel_grab(&mut self) -> bool {
        match std::mem::replace(&mut self.grab, Grab::None) {
            Grab::None => false,
            Grab::Draw => {
                if let Some(c) = &mut self.canvas {
                    c.cancel_active();
                }
                true
            }
            Grab::Region { .. } => true,
            grab @ (Grab::Type | Grab::Caret { .. }) => {
                self.grab = grab;
                self.finish_typing();
                true
            }
        }
    }

    fn on_key(&mut self, event: &KeyEvent) -> Outcome {
        let before = self.snap();
        let ctrl = self.modifiers.control_key() || self.modifiers.super_key();
        if matches!(self.grab, Grab::Type | Grab::Caret { .. }) && self.type_key(event, ctrl) {
            self.invalidate(before, true);
            return Outcome::Continue;
        }
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                if !self.cancel_grab() {
                    return Outcome::Cancel;
                }
            }
            Key::Named(NamedKey::Enter) if self.purpose == Purpose::PickColor => {
                return self.pick_color();
            }
            // Placing the cursor (a region's corners, or the pixel to pick)
            // exactly.
            Key::Named(arrow) if is_arrow(arrow) => {
                let step = if self.modifiers.shift_key() {
                    10.0
                } else {
                    1.0
                };
                match arrow {
                    NamedKey::ArrowLeft => self.nudge(-step, 0.0),
                    NamedKey::ArrowRight => self.nudge(step, 0.0),
                    NamedKey::ArrowUp => self.nudge(0.0, -step),
                    _ => self.nudge(0.0, step),
                }
            }
            Key::Named(NamedKey::Enter) if self.annotate => return self.finish_monitor(true),
            Key::Character(c) if self.annotate && ctrl => {
                let c = c.to_ascii_uppercase();
                match c.as_str() {
                    "C" => return self.finish_monitor(false),
                    "S" => return self.finish_monitor(true),
                    "Z" if self.modifiers.shift_key() => self.apply(Action::Redo),
                    "Z" => self.apply(Action::Undo),
                    "Y" => self.apply(Action::Redo),
                    _ => {}
                }
            }
            // The tools' keys, set in Settings.
            _ if self.annotate && crate::keys::plain(self.modifiers) => {
                if let Some(t) = crate::keys::pressed(event).and_then(|code| self.tool_keys.tool_for(code)) {
                    self.apply(Action::Tool(t));
                }
            }
            _ => {}
        }
        self.invalidate(before, true);
        Outcome::Continue
    }

    /// Covers areas with this picture from now on, or with black boxes and
    /// says why. Those covered already stay as they are.
    pub fn set_redact_image(&mut self, image: Option<RedactImage>, hint: &'static str) {
        let before = self.snap();
        self.redact_image = image;
        self.redact_hint = hint;
        self.invalidate(before, true);
    }

    /// Fires postponed redraws that are due; returns when to wake next.
    pub fn poll(&mut self, now: Instant) -> Option<Instant> {
        let mut wake: Option<Instant> = None;
        for o in self.overlays.values_mut() {
            match o.due {
                Some(t) if t <= now => {
                    o.due = None;
                    o.request_redraw();
                }
                Some(t) => wake = Some(wake.map_or(t, |w| w.min(t))),
                None => {}
            }
            match o.repaint_at() {
                Some(t) if t <= now => o.request_redraw(),
                Some(t) => wake = Some(wake.map_or(t, |w| w.min(t))),
                None => {}
            }
        }
        wake
    }
}

/// Asks an overlay to redraw, respecting a custom frame-rate limit.
fn request_redraw(o: &mut Overlay, interval: Option<Duration>) {
    let next = interval.zip(o.last_frame).map(|(i, last)| last + i);
    match next {
        Some(t) if t > Instant::now() => o.due = Some(o.due.map_or(t, |d| d.min(t))),
        _ => o.request_redraw(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_makes_the_region_square() {
        let r = region_rect((100.0, 100.0), (180.0, 130.0), true);
        assert_eq!((r.x, r.y, r.w, r.h), (100, 100, 80, 80));
        // Dragging up-left keeps the square on that side of the anchor.
        let r = region_rect((100.0, 100.0), (70.0, 40.0), true);
        assert_eq!((r.x, r.y, r.w, r.h), (40, 40, 60, 60));
        let r = region_rect((100.0, 100.0), (180.0, 130.0), false);
        assert_eq!((r.w, r.h), (80, 30));
    }

    /// A session drawing on `canvas` with `tool`, with no overlays.
    fn session(canvas: Canvas, tool: Tool) -> Session {
        Session {
            overlays: HashMap::new(),
            context: Context::new(chrono::Local::now()),
            annotate: true,
            purpose: Purpose::Screenshot,
            interval: None,
            crosshair_info: CrosshairInfo::default(),
            magnifier: MAGNIFIER_PIXELS,
            wheel: 0.0,
            cursor: None,
            grab: Grab::None,
            pressed_at: None,
            dragged: false,
            windows: Vec::new(),
            canvas: Some(canvas),
            layer: None,
            tool,
            style: Style::default(),
            redact_image: None,
            redact_hint: crate::redact_picture::NOT_CHOSEN,
            tool_keys: Arc::default(),
            modifiers: ModifiersState::empty(),
            close_on_right_release: false,
            finger: Finger::default(),
            keys_down: HashSet::new(),
            stale_keys: HashSet::new(),
        }
    }

    /// Presses the left button at `from`, moves to `to` and lets go.
    fn click(s: &mut Session, from: (f64, f64), to: (f64, f64)) {
        s.cursor = Some(from);
        s.on_press();
        s.on_move(to);
        s.on_release();
    }

    /// The picture arriving partway through covers what's drawn after it;
    /// what was covered before stays covered as it was.
    #[test]
    fn a_redaction_image_that_arrives_late_changes_nothing_covered() {
        let picture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/late-redaction.png");
        RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(&picture).unwrap();
        let picture = RedactImage::load(&picture).unwrap();
        let screen = RgbaImage::from_pixel(100, 100, image::Rgba([10, 200, 30, 255]));
        let mut s = session(Canvas::new(Rect { x: 0, y: 0, w: 100, h: 100 }, screen), Tool::Image);
        // As a press does, with an overlay there.
        let press = |s: &mut Session, p| {
            let a = Annotation::new(s.tool, s.style, p).unwrap().with_image(s.redact_image.clone());
            s.canvas.as_mut().unwrap().begin(a);
            s.grab = Grab::Draw;
        };
        let drag = |s: &mut Session, p| s.canvas.as_mut().unwrap().drag_to(p, false);
        press(&mut s, (10.0, 10.0));
        drag(&mut s, (40.0, 40.0));
        s.on_release();
        // In the middle of a drag, too.
        press(&mut s, (50.0, 10.0));
        drag(&mut s, (60.0, 20.0));
        s.set_redact_image(Some(picture), "");
        drag(&mut s, (90.0, 40.0));
        s.on_release();
        press(&mut s, (10.0, 60.0));
        drag(&mut s, (40.0, 90.0));
        s.on_release();
        let image = s.canvas.as_mut().unwrap().image();
        let at = |x, y| image.get_pixel(x, y).0;
        assert_eq!((at(25, 25), at(75, 25)), ([0, 0, 0, 255], [0, 0, 0, 255]));
        assert_eq!(at(25, 75), [255, 0, 0, 255]);
    }

    #[test]
    fn clicking_in_text_puts_the_caret_there_and_dragging_moves_it() {
        let rect = Rect { x: 0, y: 0, w: 200, h: 100 };
        let mut canvas = Canvas::new(rect, RgbaImage::from_pixel(200, 100, image::Rgba([200, 200, 200, 255])));
        canvas.begin(Annotation::new(Tool::Text, Style::default(), (20.0, 50.0)).unwrap());
        assert!(canvas.begin_typing());
        canvas.type_text("Hello");
        let mut s = session(canvas, Tool::Text);
        s.grab = Grab::Type;
        let caret = |s: &Session| s.canvas.as_ref().unwrap().typed_and_caret();

        // A click near the start of the text being typed: the caret goes
        // there, and typing goes on.
        click(&mut s, (21.0, 50.0), (22.0, 51.0));
        assert_eq!(s.grab, Grab::Type);
        assert_eq!(caret(&s), Some(("Hello".into(), 0)));
        assert!(!s.canvas.as_ref().unwrap().can_undo(), "not finished");

        // Finished, then clicked again with a little wobble: back to typing
        // at the click, and the text hasn't moved.
        s.finish_typing();
        let placed = s.canvas.as_mut().unwrap().image();
        click(&mut s, (21.0, 50.0), (23.0, 51.0));
        assert_eq!(s.grab, Grab::Type);
        assert_eq!(caret(&s), Some(("Hello".into(), 0)));
        s.finish_typing();
        assert_eq!(s.canvas.as_mut().unwrap().image().as_raw(), placed.as_raw());

        // Dragged while being typed: finished and moved.
        click(&mut s, (21.0, 50.0), (22.0, 51.0));
        click(&mut s, (21.0, 50.0), (41.0, 60.0));
        assert_eq!(s.grab, Grab::None);
        assert_eq!(caret(&s), None);
        assert_ne!(s.canvas.as_mut().unwrap().image().as_raw(), placed.as_raw());
    }

    /// A clip's corner shows which way it resizes, and does; the rest of it
    /// still moves it.
    #[test]
    fn clips_resize_with_the_mouse() {
        let mut canvas = Canvas::new(Rect { x: 0, y: 0, w: 200, h: 200 }, RgbaImage::new(200, 200));
        canvas.begin(Annotation::new(Tool::Clip, Style::default(), (20.0, 20.0)).unwrap());
        canvas.drag_to((120.0, 120.0), false);
        canvas.commit();
        let mut s = session(canvas, Tool::Clip);
        let cursor = |s: &mut Session, p| {
            s.cursor = Some(p);
            s.frame_for(WindowId::dummy()).cursor
        };
        assert_eq!(cursor(&mut s, (121.0, 121.0)), CursorIcon::ResizeNwSe);
        assert_eq!(cursor(&mut s, (121.0, 19.0)), CursorIcon::ResizeNeSw);
        assert_eq!(cursor(&mut s, (70.0, 70.0)), CursorIcon::Grab);
        assert_eq!(cursor(&mut s, (170.0, 170.0)), CursorIcon::Crosshair);

        s.cursor = Some((120.0, 120.0));
        s.on_press();
        s.on_move((70.0, 70.0));
        let frame = s.frame_for(WindowId::dummy());
        assert_eq!(frame.cursor, CursorIcon::ResizeNwSe);
        assert_eq!(frame.arrow_nodes, [(20.0, 20.0), (70.0, 20.0), (70.0, 70.0), (20.0, 70.0)]);
        s.on_release();
        click(&mut s, (45.0, 45.0), (55.0, 45.0));
        assert_eq!(s.frame_for(WindowId::dummy()).arrow_nodes[0], (30.0, 20.0));
    }

    /// Ctrl+Z mid-drag used to put the moved annotation back at an index
    /// undo had taken away, and panic.
    #[test]
    fn undo_waits_for_the_drag_to_end() {
        let rect = Rect { x: 0, y: 0, w: 100, h: 100 };
        let mut canvas = Canvas::new(rect, RgbaImage::new(100, 100));
        for (tool, a, b) in [(Tool::Rect, (10.0, 10.0), (30.0, 30.0)), (Tool::Clip, (5.0, 5.0), (35.0, 35.0))] {
            canvas.begin(Annotation::new(tool, Style::default(), a).unwrap());
            canvas.drag_to(b, false);
            canvas.commit();
        }
        assert!(canvas.begin_move((20.0, 20.0), Tool::Clip));
        let mut s = session(canvas, Tool::Clip);
        s.cursor = Some((20.0, 20.0));
        s.pressed_at = s.cursor;
        s.grab = Grab::Draw;
        s.modifiers = ModifiersState::CONTROL;
        s.apply(Action::Undo);
        s.apply(Action::Undo);
        s.on_release();
        let canvas = s.canvas.as_mut().unwrap();
        assert!(!canvas.can_redo());
        // Both annotations and the move are still there to undo.
        canvas.undo();
        canvas.undo();
        canvas.undo();
        assert!(!canvas.can_undo());
    }
}
