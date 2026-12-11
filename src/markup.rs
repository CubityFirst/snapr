//! Drawing on the live screen. The "Draw on the screen" tool puts a clear
//! window over every monitor: nothing freezes, whatever's on the screen
//! keeps moving underneath, and the mouse draws on top of it. A small bar at
//! the top of the screen picks the tool, colour and thickness, much like the
//! capture toolbar; scrolling anywhere makes the line thicker or thinner.
//!
//! Opened with its hotkey, it lasts as long as the hotkey's key is held:
//! letting go clears the drawing away. Opened from the tray or the Tools
//! page, Esc does.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Align2, Color32, CornerRadius, FontId, Sense, Shape, pos2, vec2};
use egui_wgpu::wgpu;
use livesplit_hotkey::Hotkey;
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Transform};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::monitor::MonitorHandle;
use winit::window::{Window, WindowId, WindowLevel};

use crate::annotate::{COLORS, Tool};
use crate::capture::Rect;
use crate::gpu::Gpu;
use crate::theme;
use crate::toolbar;

/// The tools on the bar, in order.
const TOOLS: [Tool; 6] = [
    Tool::Pen,
    Tool::Highlighter,
    Tool::Line,
    Tool::Arrow,
    Tool::Rect,
    Tool::Ellipse,
];
/// Each notch of the mouse wheel makes the line this much thicker or thinner.
const WHEEL_STEP: f32 = 1.15;
/// How thick lines can be, in points.
const WIDTHS: std::ops::RangeInclusive<f32> = 1.0..=80.0;
const PEN_WIDTH: f32 = 4.0;
const HIGHLIGHTER_WIDTH: f32 = 22.0;
/// How see-through the highlighter is (alpha, of 255). There's no picture
/// under it to darken, as there is in a capture, so it's a wash of colour.
const HIGHLIGHTER_ALPHA: u8 = 110;
/// How often to check that the hotkey's key is still held.
const HOLD_POLL: Duration = Duration::from_millis(15);
/// How often to look for the shortcuts portal starting to say when the
/// hotkey's let go of.
#[cfg(target_os = "linux")]
const PORTAL_POLL: Duration = Duration::from_millis(50);
/// How long the focus can be off every board before the held hotkey counts
/// as let go of, where that can't be seen: it may just be moving to another
/// board.
const FOCUS_GRACE: Duration = Duration::from_millis(150);
/// How long the thickness shows beside the cursor after scrolling.
const WIDTH_SHOWN: Duration = Duration::from_millis(900);
/// A freehand point closer than this (pixels) to the last isn't added.
const MIN_STEP: f32 = 0.75;

type Point = (f32, f32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Close,
}

/// Something drawn. Points are in global units: pixels on Windows and X11,
/// points on macOS and Wayland. Those two give each monitor's position in
/// its own pixels, which don't line up across monitors of different scales.
#[derive(Debug, Clone)]
struct Mark {
    tool: Tool,
    color: [u8; 3],
    /// Line thickness in global units.
    width: f32,
    /// Freehand marks' every point; the others' two ends.
    points: Vec<Point>,
}

impl Mark {
    fn freehand(&self) -> bool {
        matches!(self.tool, Tool::Pen | Tool::Highlighter)
    }

    /// The area it covers (global pixels), for redrawing just that.
    fn bounds(&self) -> Option<Rect> {
        let (first, rest) = self.points.split_first()?;
        let (mut x0, mut y0, mut x1, mut y1) = (first.0, first.1, first.0, first.1);
        for p in rest {
            x0 = x0.min(p.0);
            y0 = y0.min(p.1);
            x1 = x1.max(p.0);
            y1 = y1.max(p.1);
        }
        let pad = match self.tool {
            Tool::Arrow => arrow_head(self.width).1 + self.width,
            _ => self.width / 2.0,
        } + 2.0;
        Some(Rect::from_points(
            ((x0 - pad) as f64, (y0 - pad) as f64),
            ((x1 + pad) as f64, (y1 + pad) as f64),
        ))
    }

    /// The area changed by adding its latest point.
    fn tail_bounds(&self) -> Option<Rect> {
        if !self.freehand() {
            return self.bounds();
        }
        // A curve through the last three points moves as a point is added.
        let from = self.points.len().saturating_sub(3);
        Mark {
            points: self.points[from..].to_vec(),
            ..*self
        }
        .bounds()
    }

    /// Draws it on `pm`, `t` taking global units to `pm`'s pixels.
    fn draw(&self, pm: &mut Pixmap, t: Transform) {
        let [r, g, b] = self.color;
        let mut paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        let alpha = if self.tool == Tool::Highlighter { HIGHLIGHTER_ALPHA } else { 255 };
        paint.set_color_rgba8(r, g, b, alpha);
        let stroke = tiny_skia::Stroke {
            width: self.width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        let dot = |pm: &mut Pixmap, p: Point| {
            if let Some(path) = PathBuilder::from_circle(p.0, p.1, self.width / 2.0) {
                pm.fill_path(&path, &paint, FillRule::Winding, t, None);
            }
        };
        let pts = &self.points;
        let (Some(&a), Some(&b)) = (pts.first(), pts.last()) else {
            return;
        };
        match self.tool {
            Tool::Pen | Tool::Highlighter => {
                if pts.len() == 1 {
                    return dot(pm, a);
                }
                if let Some(path) = smooth_path(pts) {
                    pm.stroke_path(&path, &paint, &stroke, t, None);
                }
            }
            Tool::Line => {
                let mut pb = PathBuilder::new();
                pb.move_to(a.0, a.1);
                pb.line_to(b.0, b.1);
                match pb.finish() {
                    Some(path) => pm.stroke_path(&path, &paint, &stroke, t, None),
                    None => dot(pm, a),
                }
            }
            Tool::Arrow => {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let len = dx.hypot(dy);
                if len < 1.0 {
                    return;
                }
                let (ux, uy) = (dx / len, dy / len);
                let (head_len, head_half) = arrow_head(self.width);
                let head_len = head_len.min(len);
                let head_half = head_half * head_len / arrow_head(self.width).0;
                let base = (b.0 - ux * head_len, b.1 - uy * head_len);
                // The shaft stops inside the head, so its round end doesn't
                // poke out of the point.
                let shaft_end = (base.0 + ux * head_len * 0.3, base.1 + uy * head_len * 0.3);
                let mut pb = PathBuilder::new();
                pb.move_to(a.0, a.1);
                pb.line_to(shaft_end.0, shaft_end.1);
                if len > head_len
                    && let Some(path) = pb.finish()
                {
                    pm.stroke_path(&path, &paint, &stroke, t, None);
                }
                let mut pb = PathBuilder::new();
                pb.move_to(b.0, b.1);
                pb.line_to(base.0 - uy * head_half, base.1 + ux * head_half);
                pb.line_to(base.0 + uy * head_half, base.1 - ux * head_half);
                pb.close();
                if let Some(path) = pb.finish() {
                    // Stroked too, with round joins, to soften its corners.
                    let rounded = tiny_skia::Stroke {
                        width: (self.width * 0.5).max(1.0),
                        ..stroke.clone()
                    };
                    pm.fill_path(&path, &paint, FillRule::Winding, t, None);
                    pm.stroke_path(&path, &paint, &rounded, t, None);
                }
            }
            Tool::Rect | Tool::Ellipse => {
                let rect = tiny_skia::Rect::from_ltrb(a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
                let Some(rect) = rect else { return };
                let path = if self.tool == Tool::Rect {
                    Some(PathBuilder::from_rect(rect))
                } else {
                    PathBuilder::from_oval(rect)
                };
                if let Some(path) = path {
                    let stroke = tiny_skia::Stroke {
                        line_join: if self.tool == Tool::Rect { LineJoin::Miter } else { LineJoin::Round },
                        ..stroke
                    };
                    pm.stroke_path(&path, &paint, &stroke, t, None);
                }
            }
            _ => {}
        }
    }
}

/// An arrow head's length and half its width, for a line `width` thick.
fn arrow_head(width: f32) -> (f32, f32) {
    let len = width * 3.0 + 9.0;
    (len, len * 0.55)
}

/// A smooth curve through freehand points: quadratic curves between their
/// midpoints, as the capture's pen draws.
fn smooth_path(pts: &[Point]) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(pts.first()?.0, pts[0].1);
    for w in pts.windows(2).skip(1) {
        let mid = ((w[0].0 + w[1].0) / 2.0, (w[0].1 + w[1].1) / 2.0);
        pb.quad_to(w[0].0, w[0].1, mid.0, mid.1);
    }
    let last = pts[pts.len() - 1];
    pb.line_to(last.0, last.1);
    pb.finish()
}

/// `p` moved to the nearest 45° line from `a`.
fn snap_45(a: Point, p: Point) -> Point {
    let (dx, dy) = (p.0 - a.0, p.1 - a.1);
    let len = dx.hypot(dy);
    let angle = (dy.atan2(dx) / std::f32::consts::FRAC_PI_4).round() * std::f32::consts::FRAC_PI_4;
    (a.0 + len * angle.cos(), a.1 + len * angle.sin())
}

/// `p` moved so the box from `a` to it is square.
fn square(a: Point, p: Point) -> Point {
    let (dx, dy) = (p.0 - a.0, p.1 - a.1);
    let side = dx.abs().max(dy.abs());
    (a.0 + side.copysign(dx), a.1 + side.copysign(dy))
}

fn union(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.union(&b)),
        (a, b) => a.or(b),
    }
}

/// What the bar asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    Tool(Tool),
    Color([u8; 3]),
    Undo,
    Redo,
    Clear,
    Close,
}

/// What the bar shows.
struct BarView {
    tool: Tool,
    color: [u8; 3],
    /// The thickness in points.
    width: f32,
    can_undo: bool,
    can_redo: bool,
    can_clear: bool,
    /// Held open by the hotkey, rather than closed with Esc or its button.
    held: bool,
    /// A mark is being drawn: the bar fades so it doesn't get in the way.
    drawing: bool,
}

/// The clear window over one monitor. Drawn with egui's renderer straight
/// onto its surface, as the capture overlay is: egui-wgpu's `Painter` looks
/// over every graphics adapter as it starts (200 ms or more), even given the
/// device to use, and the drawing should be up as soon as the key goes down.
struct Board {
    window: Arc<Window>,
    state: egui_winit::State,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    renderer: egui_wgpu::Renderer,
    /// Its top-left corner, in global units (see `Mark`).
    origin: (f64, f64),
    /// Its size in pixels.
    size: (u32, u32),
    /// Whether global units are points, not pixels (see `Mark`).
    in_points: bool,
    /// What's drawn on this monitor, made once something is.
    texture: Option<egui::TextureHandle>,
    /// Whether the bar is on this monitor.
    has_bar: bool,
    /// The bar's area in window pixels, once shown.
    bar: Option<egui::Rect>,
    /// When egui wants another frame: the bar laying itself out, fades,
    /// tooltips.
    repaint_at: Option<Instant>,
}

impl Board {
    fn open(event_loop: &ActiveEventLoop, gpu: &Gpu, monitor: &MonitorHandle, has_bar: bool) -> Result<Self, String> {
        let window = open_window(event_loop, monitor)?;
        let surface = gpu.instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        let caps = surface.get_capabilities(&gpu.adapter);
        // As the capture overlay's: pixel values pass through untouched.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .or_else(|| caps.formats.first().copied())
            .ok_or("the screen can't be drawn on")?;
        let size = window.inner_size();
        let alpha_mode = [wgpu::CompositeAlphaMode::PreMultiplied, wgpu::CompositeAlphaMode::PostMultiplied]
            .into_iter()
            .find(|m| caps.alpha_modes.contains(m))
            .unwrap_or(caps.alpha_modes[0]);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 1,
            alpha_mode,
            view_formats: vec![],
            ..surface
                .get_default_config(&gpu.adapter, size.width.max(1), size.height.max(1))
                .ok_or("the screen can't be drawn on")?
        };
        surface.configure(&gpu.device, &config);
        let renderer = egui_wgpu::Renderer::new(&gpu.device, format, Default::default());
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        ctx.all_styles_mut(|s| s.interaction.tooltip_delay = 0.1);
        let state = egui_winit::State::new(
            ctx,
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(gpu.device.limits().max_texture_dimension_2d as usize),
        );
        let in_points = global_units_are_points(event_loop);
        let (p, s) = (monitor.position(), monitor.size());
        let origin = if in_points {
            let p = p.to_logical::<f64>(monitor.scale_factor());
            (p.x, p.y)
        } else {
            (p.x as f64, p.y as f64)
        };
        Ok(Self {
            window,
            state,
            surface,
            config,
            renderer,
            origin,
            size: (s.width, s.height),
            in_points,
            texture: None,
            has_bar,
            bar: None,
            repaint_at: None,
        })
    }

    /// Window pixels per global unit.
    fn scale(&self) -> f32 {
        if self.in_points { self.window.scale_factor() as f32 } else { 1.0 }
    }

    /// The area it covers, in global units.
    fn rect(&self) -> Rect {
        let s = self.scale() as f64;
        let (x, y) = self.origin;
        Rect::from_points((x, y), (x + self.size.0 as f64 / s, y + self.size.1 as f64 / s))
    }

    /// Window pixels to global units.
    fn to_global(&self, p: Point) -> Point {
        let s = self.scale();
        (self.origin.0 as f32 + p.0 / s, self.origin.1 as f32 + p.1 / s)
    }

    /// Global units to window pixels.
    fn to_local(&self, p: Point) -> Point {
        let s = self.scale();
        ((p.0 - self.origin.0 as f32) * s, (p.1 - self.origin.1 as f32) * s)
    }

    /// Shows `pm`, whose top-left corner is at `at` (window pixels).
    fn update(&mut self, pm: &Pixmap, at: (u32, u32)) {
        let ctx = self.state.egui_ctx();
        let options = egui::TextureOptions::NEAREST;
        let texture = self.texture.get_or_insert_with(|| {
            let size = [self.size.0 as usize, self.size.1 as usize];
            ctx.load_texture("markup", egui::ColorImage::filled(size, Color32::TRANSPARENT), options)
        });
        let image = egui::ColorImage::from_rgba_premultiplied([pm.width() as usize, pm.height() as usize], pm.data());
        texture.set_partial([at.0 as usize, at.1 as usize], image, options);
        self.window.request_redraw();
    }

    /// Draws again what of `marks` is in `area` (global units) here.
    fn redraw<'a>(&mut self, area: Rect, marks: impl Iterator<Item = &'a Mark> + Clone) {
        let Some(r) = area.intersect(&self.rect()) else { return };
        let touches = |m: &&Mark| m.bounds().is_some_and(|mb| mb.intersect(&r).is_some());
        // Nothing drawn here yet, and nothing to draw.
        if self.texture.is_none() && !marks.clone().any(|m| touches(&m)) {
            return;
        }
        let (s, (ox, oy)) = (self.scale(), (self.origin.0 as f32, self.origin.1 as f32));
        let x0 = ((r.x as f32 - ox) * s).floor().max(0.0) as u32;
        let y0 = ((r.y as f32 - oy) * s).floor().max(0.0) as u32;
        let x1 = (((r.right() as f32 - ox) * s).ceil().max(0.0) as u32).min(self.size.0);
        let y1 = (((r.bottom() as f32 - oy) * s).ceil().max(0.0) as u32).min(self.size.1);
        let Some(mut pm) = Pixmap::new(x1.saturating_sub(x0), y1.saturating_sub(y0)) else { return };
        let t = Transform::from_row(s, 0.0, 0.0, s, -ox * s - x0 as f32, -oy * s - y0 as f32);
        for m in marks.filter(touches) {
            m.draw(&mut pm, t);
        }
        self.update(&pm, (x0, y0));
    }

    /// Draws a frame: the marks, the ring showing the thickness at the
    /// cursor (window pixels, if it's over this monitor), and the bar.
    fn paint(&mut self, gpu: &Gpu, view: &BarView, cursor: Option<Point>, width_px: f32, show_width: bool) -> Vec<Action> {
        let input = self.state.take_egui_input(&self.window);
        let ctx = self.state.egui_ctx().clone();
        theme::follow(&ctx);
        let texture = self.texture.as_ref().map(|t| t.id());
        let has_bar = self.has_bar;
        let mut actions = Vec::new();
        let mut bar = None;
        let mut output = ctx.run_ui(input, |ui| {
            let ctx = ui.ctx().clone();
            let ppp = ctx.pixels_per_point();
            let screen = ctx.content_rect();
            if let Some(id) = texture {
                let size = vec2(self.size.0 as f32, self.size.1 as f32) / ppp;
                let uv = egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                ui.painter().image(id, egui::Rect::from_min_size(screen.min, size), uv, Color32::WHITE);
            }
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            if has_bar {
                let area = bar_ui(&ctx, view, &mut actions);
                if area.hovered() && !view.drawing {
                    ctx.set_cursor_icon(egui::CursorIcon::Default);
                }
                bar = Some(area.rect);
            }
            let over_bar = bar.zip(cursor).is_some_and(|(r, c)| r.contains(pos2(c.0, c.1) / ppp));
            if let Some(c) = cursor.filter(|_| !over_bar || view.drawing) {
                draw_width_ring(ui.painter(), pos2(c.0, c.1) / ppp, width_px / ppp, view, show_width);
            }
        });
        let ppp = output.pixels_per_point;
        self.bar = bar.map(|r| r * ppp);
        self.repaint_at = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .filter(|d| *d < Duration::from_secs(60))
            .map(|d| Instant::now() + d);
        self.state
            .handle_platform_output(&self.window, std::mem::take(&mut output.platform_output));
        let primitives = ctx.tessellate(std::mem::take(&mut output.shapes), ppp);
        self.render(gpu, &primitives, ppp, output.textures_delta);
        actions
    }

    /// Puts egui's shapes on the screen, over nothing.
    fn render(&mut self, gpu: &Gpu, primitives: &[egui::ClippedPrimitive], ppp: f32, textures: egui::TexturesDelta) {
        // egui insists every texture update is handled, even for frames
        // that can't be drawn.
        for (id, deltas) in &textures.set {
            for delta in deltas {
                self.renderer.update_texture(&gpu.device, &gpu.queue, *id, delta);
            }
        }
        let size = self.window.inner_size();
        if size.width > 0 && size.height > 0 && (size.width, size.height) != (self.config.width, self.config.height) {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(&gpu.device, &self.config);
        }
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => Some(f),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&gpu.device, &self.config);
                self.window.request_redraw();
                None
            }
            _ => None,
        };
        if let Some(frame) = frame {
            let view = frame.texture.create_view(&Default::default());
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            let screen = egui_wgpu::ScreenDescriptor {
                size_in_pixels: [self.config.width, self.config.height],
                pixels_per_point: ppp,
            };
            let commands = self.renderer.update_buffers(&gpu.device, &gpu.queue, &mut encoder, primitives, &screen);
            // macOS lets clicks through where a window is fully clear.
            let clear = if cfg!(target_os = "macos") {
                wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 / 255.0 }
            } else {
                wgpu::Color::TRANSPARENT
            };
            {
                let mut pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("markup"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(clear),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    })
                    .forget_lifetime();
                self.renderer.render(&mut pass, primitives, &screen);
            }
            gpu.queue.submit(commands.into_iter().chain([encoder.finish()]));
            self.window.pre_present_notify();
            gpu.queue.present(frame);
        }
        for id in &textures.free {
            self.renderer.free_texture(id);
        }
    }

    fn over_bar(&self, local: Point) -> bool {
        self.bar.is_some_and(|r| r.contains(pos2(local.0, local.1)))
    }
}

/// A clear, borderless window over `monitor`, on top of everything, still
/// hidden.
fn open_window(event_loop: &ActiveEventLoop, monitor: &MonitorHandle) -> Result<Arc<Window>, String> {
    #[allow(unused_mut)]
    let mut attrs = crate::app_id::window_attributes()
        .with_title("snapr markup")
        .with_decorations(false)
        .with_resizable(false)
        .with_visible(false)
        .with_transparent(true)
        .with_window_level(WindowLevel::AlwaysOnTop)
        .with_position(monitor.position())
        .with_inner_size(monitor.size());
    // As the capture overlay is placed (see `Overlay::open_window`).
    #[cfg(target_os = "macos")]
    {
        let scale = monitor.scale_factor();
        attrs = attrs
            .with_position(monitor.position().to_logical::<f64>(scale))
            .with_inner_size(monitor.size().to_logical::<f64>(scale));
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        attrs = attrs.with_fullscreen(Some(winit::window::Fullscreen::Borderless(Some(monitor.clone()))));
    }
    #[cfg(windows)]
    {
        use winit::platform::windows::WindowAttributesExtWindows;
        // Drawn only through DirectComposition, which keeps its see-through
        // parts, rather than also into a bitmap Windows fills in black.
        attrs = attrs.with_skip_taskbar(true).with_no_redirection_bitmap(true);
    }
    let window = Arc::new(event_loop.create_window(attrs).map_err(|e| e.to_string())?);
    #[cfg(windows)]
    {
        crate::overlay::suppress_alt_menu(&window);
        // Video in browsers underneath keeps playing (see `make_tool_window`).
        crate::overlay::make_tool_window(&window);
        crate::overlay::no_close_animation(&window);
    }
    #[cfg(target_os = "macos")]
    crate::macos::cover_everything(&window);
    Ok(window)
}

/// The bar at the top of the screen. Returns its area's response.
fn bar_ui(ctx: &egui::Context, view: &BarView, actions: &mut Vec<Action>) -> egui::Response {
    let p = theme::palette_of(ctx.theme() == egui::Theme::Dark);
    egui::Area::new(egui::Id::new("markup bar"))
        .anchor(Align2::CENTER_TOP, vec2(0.0, 14.0))
        .order(egui::Order::Foreground)
        .fade_in(false)
        .show(ctx, |ui| {
            if view.drawing {
                ui.multiply_opacity(0.35);
            }
            egui::Frame::new()
                .fill(p.floating)
                .stroke(egui::Stroke::new(1.0, p.stroke))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(6)
                .shadow(egui::Shadow {
                    offset: [0, 4],
                    blur: 16,
                    spread: 0,
                    color: p.shadow,
                })
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
                    ui.horizontal(|ui| bar_contents(ui, view, actions));
                });
        })
        .response
}

fn bar_contents(ui: &mut egui::Ui, view: &BarView, actions: &mut Vec<Action>) {
    for tool in TOOLS {
        let tip = match tool.alias() {
            Some(alias) => format!("{}  ({} or {alias})", tool.name(), tool.key()),
            None => format!("{}  ({})", tool.name(), tool.key()),
        };
        if toolbar::tool_button(ui, tool, view.tool == tool, &tip).clicked() {
            actions.push(Action::Tool(tool));
        }
    }
    toolbar::divider(ui);
    for (i, color) in COLORS.into_iter().enumerate() {
        let name = crate::color_names::name(color);
        let tip = format!("{name}  ({})", i + 1);
        if toolbar::color_dot(ui, color, view.color == color).on_hover_text(tip).clicked() {
            actions.push(Action::Color(color));
        }
    }
    toolbar::divider(ui);
    width_readout(ui, view);
    toolbar::divider(ui);
    if toolbar::undo_button(ui, false, view.can_undo, "Undo  (Ctrl+Z, or right-click)").clicked() {
        actions.push(Action::Undo);
    }
    if toolbar::undo_button(ui, true, view.can_redo, "Redo  (Ctrl+Y)").clicked() {
        actions.push(Action::Redo);
    }
    if icon_button(ui, view.can_clear, "Clear  (C or Delete)", draw_clear_icon).clicked() {
        actions.push(Action::Clear);
    }
    if !view.held && icon_button(ui, true, "Close  (Esc)", draw_close_icon).clicked() {
        actions.push(Action::Close);
    }
}

/// The thickness: a dot that size (up to a point) and the number.
fn width_readout(ui: &mut egui::Ui, view: &BarView) {
    let (rect, resp) = ui.allocate_exact_size(vec2(64.0, toolbar::BUTTON), Sense::hover());
    let palette = theme::palette(ui);
    let p = ui.painter();
    let dot = pos2(rect.left() + 16.0, rect.center().y);
    let [r, g, b] = view.color;
    let radius = (view.width / 2.0).clamp(1.0, 11.0);
    p.circle_filled(dot, radius, Color32::from_rgb(r, g, b));
    p.circle_stroke(dot, radius, egui::Stroke::new(1.0, palette.wash(60)));
    p.text(
        pos2(rect.left() + 32.0, rect.center().y),
        Align2::LEFT_CENTER,
        format!("{:.0}", view.width),
        FontId::proportional(13.0),
        palette.icon,
    );
    resp.on_hover_text("Thickness: scroll anywhere to change it");
}

/// A bar button with an icon `paint` draws in the given rect and colour.
fn icon_button(
    ui: &mut egui::Ui,
    enabled: bool,
    tip: &str,
    paint: fn(&egui::Painter, egui::Rect, Color32),
) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(toolbar::BUTTON, toolbar::BUTTON), sense);
    let palette = theme::palette(ui);
    let color = if enabled { palette.icon } else { palette.icon_disabled };
    if enabled && resp.hovered() {
        ui.painter().rect_filled(rect, 7.0, palette.wash(22));
    }
    paint(ui.painter(), rect.shrink(8.0), color);
    let resp = resp.on_hover_text(tip);
    if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp }
}

/// A bin.
fn draw_clear_icon(p: &egui::Painter, r: egui::Rect, color: Color32) {
    let s = egui::Stroke::new(1.7, color);
    let at = |x: f32, y: f32| pos2(r.left() + r.width() * x, r.top() + r.height() * y);
    p.line_segment([at(0.1, 0.22), at(0.9, 0.22)], s);
    p.add(Shape::line(vec![at(0.36, 0.22), at(0.38, 0.06), at(0.62, 0.06), at(0.64, 0.22)], s));
    p.add(Shape::line(vec![at(0.2, 0.22), at(0.27, 0.94), at(0.73, 0.94), at(0.8, 0.22)], s));
    p.line_segment([at(0.42, 0.4), at(0.43, 0.76)], s);
    p.line_segment([at(0.58, 0.4), at(0.57, 0.76)], s);
}

/// A cross.
fn draw_close_icon(p: &egui::Painter, r: egui::Rect, color: Color32) {
    let s = egui::Stroke::new(1.7, color);
    let r = r.shrink(2.0);
    p.line_segment([r.left_top(), r.right_bottom()], s);
    p.line_segment([r.right_top(), r.left_bottom()], s);
}

/// A ring at the cursor as big as the line it draws (`width` across, in
/// points), and its thickness beside it for a moment after scrolling.
fn draw_width_ring(p: &egui::Painter, at: egui::Pos2, width: f32, view: &BarView, show_width: bool) {
    let radius = width / 2.0;
    // Too small to see beside the crosshair, unless it's changing.
    if radius >= 3.0 || show_width {
        let radius = radius.max(1.5);
        p.circle_stroke(at, radius + 0.75, egui::Stroke::new(2.5, Color32::from_black_alpha(110)));
        p.circle_stroke(at, radius + 0.75, egui::Stroke::new(1.0, Color32::from_white_alpha(220)));
    }
    if show_width {
        let galley = p.layout_no_wrap(format!("{:.0}", view.width), FontId::proportional(12.0), Color32::WHITE);
        let size = galley.size() + vec2(12.0, 6.0);
        let min = at + vec2(radius + 10.0, -size.y / 2.0);
        let bg = egui::Rect::from_min_size(min, size);
        p.rect_filled(bg, 4.0, Color32::from_black_alpha(190));
        p.galley(bg.min + vec2(6.0, 3.0), galley, Color32::WHITE);
    }
}

/// The tool, colours and thicknesses picked, kept from one use to the next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pens {
    tool: Tool,
    color: [u8; 3],
    highlighter_color: [u8; 3],
    /// Thickness in points: the pen's and shapes', and the highlighter's.
    width: f32,
    highlighter_width: f32,
}

impl Default for Pens {
    fn default() -> Self {
        Self {
            tool: Tool::Pen,
            color: COLORS[0],
            highlighter_color: COLORS[2],
            width: PEN_WIDTH,
            highlighter_width: HIGHLIGHTER_WIDTH,
        }
    }
}

pub struct Markup {
    boards: Vec<Board>,
    marks: Vec<Mark>,
    /// Earlier and undone states of `marks`.
    undo: Vec<Vec<Mark>>,
    redo: Vec<Vec<Mark>>,
    /// The mark being drawn.
    active: Option<Mark>,
    pens: Pens,
    /// The hotkey that opened it, while its key is held.
    hold: Option<Hotkey>,
    /// The hotkey that turned it on (when it turns it on and off), until
    /// its key is let go of: X11 repeats it while it's held, and those
    /// mustn't turn it off again.
    pressed: Option<Hotkey>,
    /// The board with the keyboard focus, if one has it.
    focus: Option<usize>,
    /// When the focus went to another app, having been on a board. Where
    /// the hotkey can't be watched, its release then goes there unseen.
    focus_lost_at: Option<Instant>,
    /// The board the mouse is over and where it is (global units).
    cursor: Option<(usize, Point)>,
    modifiers: ModifiersState,
    /// The area to draw again (global units).
    dirty: Option<Rect>,
    /// When to stop showing the thickness beside the cursor.
    width_shown_until: Option<Instant>,
    /// Whether the bar may still move to the monitor the mouse turns up on:
    /// where it was when it opened is only known on Windows.
    bar_unplaced: bool,
}

impl Markup {
    /// Covers every monitor. `hold` is the hotkey that opened it, whose
    /// key closes it when it's let go of; `pressed`, one that opened it and
    /// closes it when pressed again.
    pub fn open(
        event_loop: &ActiveEventLoop,
        gpu: &Gpu,
        hold: Option<Hotkey>,
        pressed: Option<Hotkey>,
        pens: Pens,
    ) -> Result<Self, String> {
        let monitors: Vec<MonitorHandle> = event_loop.available_monitors().collect();
        if monitors.is_empty() {
            return Err("no monitors".into());
        }
        // The bar goes on the monitor with the mouse.
        let cursor = crate::capture::cursor_position();
        let with_bar = cursor
            .and_then(|c| board_at(&monitors, c))
            .or_else(|| {
                let primary = event_loop.primary_monitor()?;
                monitors.iter().position(|m| *m == primary)
            })
            .unwrap_or(0);
        let mut boards = Vec::new();
        for (i, m) in monitors.iter().enumerate() {
            boards.push(Board::open(event_loop, gpu, m, i == with_bar)?);
        }
        let mut markup = Self {
            boards,
            marks: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            active: None,
            pens,
            hold,
            pressed,
            focus: None,
            focus_lost_at: None,
            cursor: cursor.and_then(|c| {
                let i = board_at(&monitors, c)?;
                Some((i, (c.0 as f32, c.1 as f32)))
            }),
            modifiers: ModifiersState::default(),
            dirty: None,
            width_shown_until: None,
            bar_unplaced: cursor.is_none(),
        };
        // Painted before they're shown, so nothing flashes.
        for i in 0..markup.boards.len() {
            let _ = markup.paint(gpu, i);
            markup.boards[i].window.set_visible(true);
            #[cfg(target_os = "macos")]
            crate::macos::fade_in(&markup.boards[i].window);
        }
        crate::focus::focus(&markup.boards[with_bar].window);
        Ok(markup)
    }

    /// The tool, colours and thicknesses picked, for next time.
    pub fn pens(&self) -> Pens {
        self.pens
    }

    pub fn owns(&self, id: WindowId) -> bool {
        self.boards.iter().any(|b| b.window.id() == id)
    }

    /// Opened again by the hotkey: it now lasts while that's held.
    pub fn hold(&mut self, hotkey: Option<Hotkey>) {
        // X11 repeats the hotkey while it's held.
        if self.hold == hotkey {
            return;
        }
        self.hold = hotkey;
        // The bar loses its Close button.
        self.redraw_bar();
    }

    /// Whether the key that turned it on is still held, so the hotkey
    /// firing again is it repeating, not a second press.
    pub fn still_pressed(&self) -> bool {
        self.pressed.is_some()
    }

    /// Checks the hotkey is still held, and stops showing the thickness
    /// once it's been up long enough. Returns whether to close, and when to
    /// look again.
    pub fn poll(&mut self, now: Instant) -> (Outcome, Option<Instant>) {
        let mut wake = None;
        let mut wake_at = |t: Instant| wake = Some(wake.map_or(t, |w: Instant| w.min(t)));
        if let Some(hotkey) = self.hold {
            match crate::hotkey::key_down(hotkey) {
                Some(false) => return (Outcome::Close, None),
                Some(true) => wake_at(now + HOLD_POLL),
                None => {
                    // Its release goes to the window with the focus; with
                    // the focus in another app, it's let go of unseen.
                    if let Some(lost) = self.focus_lost_at {
                        if lost + FOCUS_GRACE <= now {
                            return (Outcome::Close, None);
                        }
                        wake_at(lost + FOCUS_GRACE);
                    }
                    // The shortcuts portal may yet say when it's let go
                    // of (see `hotkey::key_down`).
                    #[cfg(target_os = "linux")]
                    wake_at(now + PORTAL_POLL);
                }
            }
        }
        if let Some(hotkey) = self.pressed
            && let Some(down) = crate::hotkey::key_down(hotkey)
        {
            if down {
                wake_at(now + HOLD_POLL);
            } else {
                self.pressed = None;
            }
        }
        if let Some(until) = self.width_shown_until {
            if until <= now {
                self.width_shown_until = None;
                self.redraw_cursor();
            } else {
                wake_at(until);
            }
        }
        for b in &mut self.boards {
            if let Some(at) = b.repaint_at {
                if at <= now {
                    b.repaint_at = None;
                    b.window.request_redraw();
                } else {
                    wake_at(at);
                }
            }
        }
        (Outcome::Continue, wake)
    }

    fn color(&self) -> [u8; 3] {
        if self.pens.tool == Tool::Highlighter { self.pens.highlighter_color } else { self.pens.color }
    }

    fn width_points(&self) -> f32 {
        if self.pens.tool == Tool::Highlighter { self.pens.highlighter_width } else { self.pens.width }
    }

    fn scale(&self, board: usize) -> f32 {
        self.boards[board].window.scale_factor() as f32
    }

    fn redraw_bar(&self) {
        for b in self.boards.iter().filter(|b| b.has_bar) {
            b.window.request_redraw();
        }
    }

    fn redraw_cursor(&self) {
        if let Some((i, _)) = self.cursor {
            self.boards[i].window.request_redraw();
        }
    }

    fn mark_dirty(&mut self, area: Option<Rect>) {
        self.dirty = union(self.dirty, area);
    }

    /// Draws the dirty area again, on each monitor it covers.
    fn flush(&mut self) {
        let Some(area) = self.dirty.take() else { return };
        for b in &mut self.boards {
            b.redraw(area, self.marks.iter().chain(&self.active));
        }
    }

    fn paint(&mut self, gpu: &Gpu, i: usize) -> Outcome {
        self.flush();
        let view = BarView {
            tool: self.pens.tool,
            color: self.color(),
            width: self.width_points(),
            can_undo: !self.undo.is_empty(),
            can_redo: !self.redo.is_empty(),
            can_clear: !self.marks.is_empty(),
            held: self.hold.is_some(),
            drawing: self.active.is_some(),
        };
        let cursor = self.cursor.filter(|(c, _)| *c == i).map(|(_, p)| self.boards[i].to_local(p));
        let width_px = view.width * self.scale(i);
        let show_width = self.width_shown_until.is_some();
        let actions = self.boards[i].paint(gpu, &view, cursor, width_px, show_width);
        let mut outcome = Outcome::Continue;
        for a in actions {
            if self.act(a) == Outcome::Close {
                outcome = Outcome::Close;
            }
        }
        outcome
    }

    fn act(&mut self, action: Action) -> Outcome {
        match action {
            Action::Tool(tool) => self.pens.tool = tool,
            Action::Color(color) => {
                if self.pens.tool == Tool::Highlighter {
                    self.pens.highlighter_color = color;
                } else {
                    self.pens.color = color;
                }
            }
            Action::Undo => self.undo(),
            Action::Redo => self.redo(),
            Action::Clear => self.clear(),
            Action::Close => return Outcome::Close,
        }
        self.redraw_bar();
        self.redraw_cursor();
        Outcome::Continue
    }

    /// The area all of `marks` cover.
    fn area(marks: &[Mark]) -> Option<Rect> {
        marks.iter().fold(None, |a, m| union(a, m.bounds()))
    }

    /// Replaces the marks, keeping the old ones to undo to.
    fn replace_marks(&mut self, marks: Vec<Mark>) {
        let area = union(Self::area(&self.marks), Self::area(&marks));
        self.mark_dirty(area);
        let before = std::mem::replace(&mut self.marks, marks);
        self.undo.push(before);
        self.redo.clear();
    }

    fn undo(&mut self) {
        self.cancel();
        if let Some(before) = self.undo.pop() {
            self.mark_dirty(union(Self::area(&self.marks), Self::area(&before)));
            self.redo.push(std::mem::replace(&mut self.marks, before));
        }
    }

    fn redo(&mut self) {
        self.cancel();
        if let Some(after) = self.redo.pop() {
            self.mark_dirty(union(Self::area(&self.marks), Self::area(&after)));
            self.undo.push(std::mem::replace(&mut self.marks, after));
        }
    }

    /// Takes everything off the screen; undo brings it back.
    fn clear(&mut self) {
        self.cancel();
        if !self.marks.is_empty() {
            self.replace_marks(Vec::new());
        }
    }

    /// Drops the mark being drawn.
    fn cancel(&mut self) {
        if let Some(m) = self.active.take() {
            self.mark_dirty(m.bounds());
        }
    }

    fn begin(&mut self, board: usize, at: Point) {
        let width = self.width_points() * self.scale(board) / self.boards[board].scale();
        let mark = Mark {
            tool: self.pens.tool,
            color: self.color(),
            width,
            points: if matches!(self.pens.tool, Tool::Pen | Tool::Highlighter) { vec![at] } else { vec![at, at] },
        };
        self.mark_dirty(mark.bounds());
        self.active = Some(mark);
        self.redraw_bar();
    }

    fn extend(&mut self, at: Point) {
        let constrain = self.modifiers.shift_key();
        let Some(m) = &mut self.active else { return };
        if m.freehand() {
            let last = *m.points.last().expect("marks start with a point");
            if (at.0 - last.0).hypot(at.1 - last.1) < MIN_STEP {
                return;
            }
            m.points.push(at);
            let area = m.tail_bounds();
            self.mark_dirty(area);
        } else {
            let before = m.bounds();
            let start = m.points[0];
            m.points[1] = match (constrain, m.tool) {
                (true, Tool::Line | Tool::Arrow) => snap_45(start, at),
                (true, _) => square(start, at),
                (false, _) => at,
            };
            let after = m.bounds();
            self.mark_dirty(union(before, after));
        }
    }

    fn commit(&mut self) {
        let Some(m) = self.active.take() else { return };
        let mut marks = self.marks.clone();
        marks.push(m);
        // Only what the new mark covers changed.
        let before = std::mem::replace(&mut self.marks, marks);
        self.undo.push(before);
        self.redo.clear();
        self.redraw_bar();
    }

    /// Makes the line thicker (positive `steps`) or thinner.
    fn change_width(&mut self, steps: f32) {
        let w = if self.pens.tool == Tool::Highlighter { &mut self.pens.highlighter_width } else { &mut self.pens.width };
        let new = (*w * WHEEL_STEP.powf(steps)).clamp(*WIDTHS.start(), *WIDTHS.end());
        // Still changes by at least one at the thin end, where the step is
        // less than one.
        *w = if steps > 0.0 {
            new.max((*w + 1.0).min(*WIDTHS.end())).round()
        } else {
            new.min((*w - 1.0).max(*WIDTHS.start())).round()
        };
        self.width_shown_until = Some(Instant::now() + WIDTH_SHOWN);
        self.redraw_bar();
        self.redraw_cursor();
    }

    /// Whether `code` is the held hotkey's key.
    fn is_hold_key(&self, code: PhysicalKey) -> bool {
        is_key(self.hold, code)
    }

    pub fn window_event(&mut self, gpu: &Gpu, id: WindowId, event: &WindowEvent) -> Outcome {
        let Some(i) = self.boards.iter().position(|b| b.window.id() == id) else {
            return Outcome::Continue;
        };
        let board = &mut self.boards[i];
        let response = board.state.on_window_event(&board.window, event);
        if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
            board.window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => return Outcome::Close,
            WindowEvent::Focused(true) => {
                self.focus = Some(i);
                self.focus_lost_at = None;
            }
            // Not when it's gone to another board (which may say so first).
            WindowEvent::Focused(false) if self.focus == Some(i) => {
                self.focus = None;
                self.focus_lost_at = Some(Instant::now());
            }
            WindowEvent::RedrawRequested => return self.paint(gpu, i),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::CursorMoved { position, .. } => {
                let at = self.boards[i].to_global((position.x as f32, position.y as f32));
                if std::mem::take(&mut self.bar_unplaced) && !self.boards[i].has_bar {
                    for (j, b) in self.boards.iter_mut().enumerate() {
                        if b.has_bar || j == i {
                            b.has_bar = j == i;
                            b.bar = None;
                            b.window.request_redraw();
                        }
                    }
                }
                if let Some((was, _)) = self.cursor
                    && was != i
                {
                    self.boards[was].window.request_redraw();
                }
                self.cursor = Some((i, at));
                self.extend(at);
                self.boards[i].window.request_redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                // While drawing the mouse stays with the window it started
                // in, wherever it goes.
                if self.active.is_none() && self.cursor.is_some_and(|(c, _)| c == i) {
                    self.cursor = None;
                    self.boards[i].window.request_redraw();
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if let Some((c, at)) = self.cursor
                    && c == i
                {
                    let local = self.boards[i].to_local(at);
                    if !self.boards[i].over_bar(local) {
                        self.begin(i, at);
                    }
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => self.commit(),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } => {
                if self.active.is_some() {
                    self.cancel();
                } else {
                    self.undo();
                }
                self.redraw_bar();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => *y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 60.0,
                };
                if steps != 0.0 {
                    self.change_width(steps);
                }
            }
            // winit makes up presses and releases of the keys held as the
            // focus comes and goes: they say nothing about the hotkey.
            WindowEvent::KeyboardInput {
                is_synthetic: true, ..
            } => {}
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Released {
                    if is_key(self.pressed, event.physical_key) {
                        self.pressed = None;
                    }
                    // Where the key can be watched wherever the focus is,
                    // `poll` does; elsewhere only its release here tells.
                    let watched = self.hold.and_then(crate::hotkey::key_down).is_some();
                    if !watched && self.is_hold_key(event.physical_key) {
                        return Outcome::Close;
                    }
                    return Outcome::Continue;
                }
                // The hotkey's key repeats while it's held.
                if event.repeat || self.is_hold_key(event.physical_key) || is_key(self.pressed, event.physical_key) {
                    return Outcome::Continue;
                }
                return self.key(&event.logical_key, event.physical_key);
            }
            _ => {}
        }
        Outcome::Continue
    }

    fn key(&mut self, key: &Key, code: PhysicalKey) -> Outcome {
        let ctrl = self.modifiers.control_key() || self.modifiers.super_key();
        let digit = match code {
            PhysicalKey::Code(KeyCode::Digit1 | KeyCode::Numpad1) => Some(0),
            PhysicalKey::Code(KeyCode::Digit2 | KeyCode::Numpad2) => Some(1),
            PhysicalKey::Code(KeyCode::Digit3 | KeyCode::Numpad3) => Some(2),
            PhysicalKey::Code(KeyCode::Digit4 | KeyCode::Numpad4) => Some(3),
            PhysicalKey::Code(KeyCode::Digit5 | KeyCode::Numpad5) => Some(4),
            PhysicalKey::Code(KeyCode::Digit6 | KeyCode::Numpad6) => Some(5),
            PhysicalKey::Code(KeyCode::Digit7 | KeyCode::Numpad7) => Some(6),
            PhysicalKey::Code(KeyCode::Digit8 | KeyCode::Numpad8) => Some(7),
            _ => None,
        };
        let action = match key.as_ref() {
            Key::Named(NamedKey::Escape) => {
                if self.active.is_some() {
                    self.cancel();
                    self.redraw_bar();
                    return Outcome::Continue;
                }
                Action::Close
            }
            Key::Named(NamedKey::Delete | NamedKey::Backspace) => Action::Clear,
            Key::Character(c) if ctrl && c.eq_ignore_ascii_case("z") => {
                if self.modifiers.shift_key() { Action::Redo } else { Action::Undo }
            }
            Key::Character(c) if ctrl && c.eq_ignore_ascii_case("y") => Action::Redo,
            _ if ctrl => return Outcome::Continue,
            _ if digit.is_some() => Action::Color(COLORS[digit.unwrap_or(0)]),
            Key::Character(c) if c.eq_ignore_ascii_case("c") => Action::Clear,
            Key::Character(c) => {
                let mut chars = c.chars();
                let (Some(ch), None) = (chars.next(), chars.next()) else {
                    return Outcome::Continue;
                };
                let ch = ch.to_ascii_uppercase();
                match TOOLS.into_iter().find(|t| t.key() == ch || t.alias() == Some(ch)) {
                    Some(tool) => Action::Tool(tool),
                    None => return Outcome::Continue,
                }
            }
            _ => return Outcome::Continue,
        };
        self.act(action)
    }
}

/// Which of `monitors` has the global point `c`.
/// Whether `code` is `hotkey`'s key.
fn is_key(hotkey: Option<Hotkey>, code: PhysicalKey) -> bool {
    match (hotkey, code) {
        (Some(h), PhysicalKey::Code(code)) => format!("{code:?}") == h.key_code.name(),
        _ => false,
    }
}

/// Whether marks are kept in points rather than pixels (see `Mark`).
fn global_units_are_points(event_loop: &ActiveEventLoop) -> bool {
    #[cfg(target_os = "linux")]
    {
        use winit::platform::wayland::ActiveEventLoopExtWayland;
        event_loop.is_wayland()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = event_loop;
        cfg!(target_os = "macos")
    }
}

fn board_at(monitors: &[MonitorHandle], c: (f64, f64)) -> Option<usize> {
    monitors.iter().position(|m| {
        let (p, s) = (m.position(), m.size());
        Rect { x: p.x, y: p.y, w: s.width, h: s.height }.contains(c)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(tool: Tool, points: &[Point]) -> Mark {
        Mark {
            tool,
            color: [255, 0, 0],
            width: 6.0,
            points: points.to_vec(),
        }
    }

    fn alpha_at(pm: &Pixmap, x: u32, y: u32) -> u8 {
        pm.pixel(x, y).map_or(0, |p| p.alpha())
    }

    #[test]
    fn draws_where_the_mark_is_on_each_monitor() {
        // A line across the edge between two monitors side by side.
        let line = mark(Tool::Line, &[(1900.0, 100.0), (2020.0, 100.0)]);
        let mut left = Pixmap::new(1920, 200).unwrap();
        let mut right = Pixmap::new(1920, 200).unwrap();
        line.draw(&mut left, Transform::identity());
        line.draw(&mut right, Transform::from_translate(-1920.0, 0.0));
        assert_eq!(alpha_at(&left, 1910, 100), 255);
        assert_eq!(alpha_at(&right, 50, 100), 255);
        assert_eq!(alpha_at(&right, 50, 150), 0);
    }

    #[test]
    fn a_mark_in_points_lands_in_the_same_place_at_any_scale() {
        // A 2x monitor at (1920, 0) points beside a 1x one: a line across
        // the edge carries on at the same height and thickness.
        let line = mark(Tool::Line, &[(1900.0, 100.0), (1940.0, 100.0)]);
        let mut left = Pixmap::new(1920, 200).unwrap();
        let mut right = Pixmap::new(3840, 400).unwrap();
        line.draw(&mut left, Transform::identity());
        line.draw(&mut right, Transform::from_row(2.0, 0.0, 0.0, 2.0, -1920.0 * 2.0, 0.0));
        assert_eq!(alpha_at(&left, 1910, 100), 255);
        assert_eq!(alpha_at(&right, 20, 200), 255);
        // 6 points thick: 12 pixels there.
        assert_eq!(alpha_at(&right, 20, 205), 255);
        assert_eq!(alpha_at(&right, 20, 208), 0);
        assert_eq!(alpha_at(&right, 100, 200), 0);
    }

    #[test]
    fn highlighter_is_see_through_and_doesnt_build_up() {
        // Crossing itself, the stroke is still one wash.
        let h = mark(Tool::Highlighter, &[(10.0, 50.0), (90.0, 50.0), (50.0, 10.0), (50.0, 90.0)]);
        let mut pm = Pixmap::new(100, 100).unwrap();
        h.draw(&mut pm, Transform::identity());
        let a = alpha_at(&pm, 50, 50);
        assert!(a > 0 && a <= HIGHLIGHTER_ALPHA + 1, "alpha {a}");
    }

    #[test]
    fn bounds_cover_what_is_drawn() {
        for tool in TOOLS {
            let m = mark(tool, &[(40.0, 40.0), (70.0, 60.0), (60.0, 90.0)]);
            let m = if m.freehand() { m } else { Mark { points: vec![(40.0, 40.0), (90.0, 70.0)], ..m } };
            let b = m.bounds().unwrap();
            let mut pm = Pixmap::new(200, 200).unwrap();
            m.draw(&mut pm, Transform::identity());
            for y in 0..200 {
                for x in 0..200 {
                    if alpha_at(&pm, x, y) > 0 {
                        assert!(b.contains((x as f64, y as f64)), "{tool:?} drew at {x},{y} outside {b:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn shift_snaps_lines_and_squares_boxes() {
        let p = snap_45((0.0, 0.0), (100.0, 10.0));
        assert!((p.1).abs() < 0.01 && (p.0 - 100.5).abs() < 0.1, "{p:?}");
        let p = snap_45((0.0, 0.0), (100.0, 90.0));
        assert!((p.0 - p.1).abs() < 0.01, "{p:?}");
        assert_eq!(square((10.0, 10.0), (50.0, -5.0)), (50.0, -30.0));
    }
}
