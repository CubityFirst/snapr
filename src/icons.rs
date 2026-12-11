//! Icons drawn from the SVGs in assets/icons/, compiled in. Each is white,
//! tinted as it's painted, and rasterised by resvg at the size it covers on
//! screen, so it stays sharp at any display scale.
//!
//! The rasterised pictures and their textures belong to the egui context
//! that painted them, so they go when that window closes; nothing is kept
//! while snapr waits in the tray.
//!
//! Each SVG's viewBox is in points, the size it's painted at, so its stroke
//! widths are the points they look. Where an icon is in two colours (the
//! highlighter's ink, the warning triangle's "!", a toast's lit mouse
//! button), each colour is its own SVG, painted over the other.
//!
//! To add one: draw it in white (#fff) on a viewBox of the points it's
//! painted at, with edges that should be crisp on whole points. Anything
//! inside a `<mask>` inherits the root's fill and stroke, so give it its
//! own. Then add a const here and put it in `ALL`, and look at it with
//! `cargo test icons_preview -- --ignored`.
//!
//! Still drawn in code: the tray icon (a bitmap made pixel by pixel for a
//! 16-pixel taskbar, without egui), a file's page (sized to fit, in five
//! theme colours, its outline the same width at any size), and what isn't
//! an icon: charts, colour swatches, rings and handles.

use egui::load::{Bytes, SizeHint, TexturePoll};
use egui::{Color32, Painter, Rect, TextureOptions, pos2};

/// One of the SVGs in assets/icons/.
#[derive(Clone, Copy)]
pub struct Svg {
    uri: &'static str,
    bytes: &'static [u8],
}

macro_rules! svg {
    ($name:literal) => {
        Svg {
            uri: concat!("bytes://icons/", $name, ".svg"),
            bytes: include_bytes!(concat!("../assets/icons/", $name, ".svg")),
        }
    };
}

// The icon bar's, on a 24-point square with 1.8-point strokes, painted
// 8 points inside its 40-point buttons. Edges the old drawing code put on
// whole pixels are on whole points here, so they stay crisp at 100%.

/// snapr's viewfinder (assets/icon.svg) redrawn on the 24-point grid: on
/// its own 32-unit one its edges would fall between pixels at 24 points.
pub const NAV_CAPTURE: Svg = svg!("nav-capture");
pub const NAV_RECENT: Svg = svg!("nav-recent");
pub const NAV_TOOLS: Svg = svg!("nav-tools");
pub const NAV_STATS: Svg = svg!("nav-stats");
pub const NAV_SETTINGS: Svg = svg!("nav-settings");
pub const NAV_FOLDER: Svg = svg!("nav-folder");
pub const NAV_UPDATE: Svg = svg!("nav-update");

// The capture toolbar's, also on the screen markup bar: 16 points in the
// middle of a 32-point button, with 4 more each side for the parts that
// reach past it, so painted over the button's middle 24 points.

pub const TOOL_SELECT: Svg = svg!("tool-select");
pub const TOOL_PEN: Svg = svg!("tool-pen");
pub const TOOL_LINE: Svg = svg!("tool-line");
pub const TOOL_ARROW: Svg = svg!("tool-arrow");
pub const TOOL_RECT: Svg = svg!("tool-rect");
pub const TOOL_ELLIPSE: Svg = svg!("tool-ellipse");
pub const TOOL_HIGHLIGHTER: Svg = svg!("tool-highlighter");
/// The highlighter's stroke, painted in yellow under it.
pub const TOOL_HIGHLIGHTER_INK: Svg = svg!("tool-highlighter-ink");
pub const TOOL_BLUR: Svg = svg!("tool-blur");
pub const TOOL_TEXT: Svg = svg!("tool-text");
pub const TOOL_STEP: Svg = svg!("tool-step");
pub const TOOL_ERASER: Svg = svg!("tool-eraser");
pub const TOOL_CLIP: Svg = svg!("tool-clip");
pub const TOOL_PIXELATE: Svg = svg!("tool-pixelate");
pub const TOOL_IMAGE: Svg = svg!("tool-image");
pub const TOOL_UNDO: Svg = svg!("tool-undo");
pub const TOOL_REDO: Svg = svg!("tool-redo");
pub const MARKUP_CLEAR: Svg = svg!("markup-clear");
pub const MARKUP_CLOSE: Svg = svg!("markup-close");

// The recording bar's, 14 points square.

pub const RECORD_STOP: Svg = svg!("record-stop");
pub const RECORD_PAUSE: Svg = svg!("record-pause");
pub const RECORD_RESUME: Svg = svg!("record-resume");
pub const RECORD_RESTART: Svg = svg!("record-restart");
pub const RECORD_ABORT: Svg = svg!("record-abort");

// A pinned screenshot's toolbar's, 16 points square in its 24-point
// buttons.

pub const PIN_OFF: Svg = svg!("pin-off");
pub const PIN_ON: Svg = svg!("pin-on");
pub const PIN_COPY: Svg = svg!("pin-copy");
pub const PIN_CLOSE: Svg = svg!("pin-close");

// The settings search box's, 20 points square.

pub const SEARCH: Svg = svg!("search");
pub const SEARCH_CLEAR: Svg = svg!("search-clear");

/// Under the capture button, for its menu: 12 by 8 points.
pub const CHEVRON_DOWN: Svg = svg!("chevron-down");
/// The dots that drag a destination up or down the list: 12 by 20 points.
pub const GRAB: Svg = svg!("grab");
/// A failed upload's warning triangle, on a box 15.44 by 14 points for one
/// 12 points tall (see [`WARNING_BOX`]).
pub const WARNING: Svg = svg!("warning");
/// The "!" painted over [`WARNING`].
pub const WARNING_MARK: Svg = svg!("warning-mark");
/// A mouse's outline, 10 by 14 points, beside a toast's actions.
pub const MOUSE: Svg = svg!("mouse");
pub const MOUSE_LEFT: Svg = svg!("mouse-left");
pub const MOUSE_RIGHT: Svg = svg!("mouse-right");
pub const MOUSE_WHEEL: Svg = svg!("mouse-wheel");
/// A video's play and pause, 20 points square.
pub const PLAY: Svg = svg!("play");
pub const PAUSE: Svg = svg!("pause");
/// Combining images side by side, and one above the other: 16 points.
pub const SPLIT_ACROSS: Svg = svg!("split-across");
pub const SPLIT_DOWN: Svg = svg!("split-down");
/// A ticked checkbox's tick, 18 points.
pub const CHECK: Svg = svg!("check");
/// The tick and the cross on a switch's knob, 10 points.
pub const SWITCH_ON: Svg = svg!("switch-on");
pub const SWITCH_OFF: Svg = svg!("switch-off");
/// snapr's viewfinder on its own 32-unit grid, as in assets/icon.svg.
pub const LOGO: Svg = svg!("logo");
/// The viewfinder redrawn for 18 points with its edges on whole points, so
/// it's as crisp there as the tray icon it stands for.
pub const LOGO_18: Svg = svg!("logo-18");

/// [`WARNING`]'s box over its triangle's height.
pub const WARNING_BOX: egui::Vec2 = egui::vec2(15.44 / 12.0, 14.0 / 12.0);

#[cfg(test)]
const ALL: [Svg; 54] = [
    NAV_CAPTURE,
    NAV_RECENT,
    NAV_TOOLS,
    NAV_STATS,
    NAV_SETTINGS,
    NAV_FOLDER,
    NAV_UPDATE,
    TOOL_SELECT,
    TOOL_PEN,
    TOOL_LINE,
    TOOL_ARROW,
    TOOL_RECT,
    TOOL_ELLIPSE,
    TOOL_HIGHLIGHTER,
    TOOL_HIGHLIGHTER_INK,
    TOOL_BLUR,
    TOOL_TEXT,
    TOOL_STEP,
    TOOL_ERASER,
    TOOL_CLIP,
    TOOL_PIXELATE,
    TOOL_IMAGE,
    TOOL_UNDO,
    TOOL_REDO,
    MARKUP_CLEAR,
    MARKUP_CLOSE,
    RECORD_STOP,
    RECORD_PAUSE,
    RECORD_RESUME,
    RECORD_RESTART,
    RECORD_ABORT,
    PIN_OFF,
    PIN_ON,
    PIN_COPY,
    PIN_CLOSE,
    SEARCH,
    SEARCH_CLEAR,
    CHEVRON_DOWN,
    GRAB,
    WARNING,
    WARNING_MARK,
    MOUSE,
    MOUSE_LEFT,
    MOUSE_RIGHT,
    MOUSE_WHEEL,
    PLAY,
    PAUSE,
    SPLIT_ACROSS,
    SPLIT_DOWN,
    CHECK,
    SWITCH_ON,
    SWITCH_OFF,
    LOGO,
    LOGO_18,
];

impl Svg {
    /// Paints the icon over `rect` in `color`. The first time in a window
    /// at each size it's rasterised and uploaded, about 0.1 ms in a release
    /// build; after that it's one textured rectangle.
    pub fn paint(self, painter: &Painter, rect: Rect, color: Color32) {
        let ctx = painter.ctx();
        // Every window has its own context, which needs the SVG loader;
        // adding it here means none can be missed. Once added, a lookup.
        egui_extras::install_image_loaders(ctx);
        // On whole pixels, and rasterised at exactly the pixels it covers,
        // as egui::Image does, so it isn't resampled.
        let ppp = painter.pixels_per_point();
        let rect = egui::emath::GuiRounding::round_to_pixels(rect, ppp);
        let px = (rect.size() * ppp).round();
        let source = egui::ImageSource::Bytes {
            uri: self.uri.into(),
            bytes: Bytes::Static(self.bytes),
        };
        let size = SizeHint::Size {
            width: px.x as u32,
            height: px.y as u32,
            maintain_aspect_ratio: false,
        };
        // SVGs load as they're asked for, so they're never still pending.
        if let Ok(TexturePoll::Ready { texture }) = source.load(ctx, TextureOptions::LINEAR, size) {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(texture.id, rect, uv, color);
        }
    }

    /// [`Svg::paint`] over the square `size` points across centred on `c`.
    pub fn paint_centred(self, painter: &Painter, c: egui::Pos2, size: f32, color: Color32) {
        self.paint(painter, Rect::from_center_size(c, egui::Vec2::splat(size)), color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rasterise(svg: Svg, px: u32) -> egui::ColorImage {
        let size = SizeHint::Size {
            width: px,
            height: px,
            maintain_aspect_ratio: false,
        };
        egui_extras::image::load_svg_bytes_with_size(svg.bytes, size, &Default::default())
            .unwrap_or_else(|e| panic!("{}: {e}", svg.uri))
    }

    /// Tinting multiplies the icon's colour, so only white comes out as the
    /// colour asked for.
    #[test]
    fn icons_are_white_and_draw_something() {
        for svg in ALL {
            let img = rasterise(svg, 48);
            assert!(img.pixels.iter().any(|p| p.a() == 255), "{} is empty", svg.uri);
            for p in &img.pixels {
                // Premultiplied: white at any coverage has r = g = b = a.
                assert!(
                    p.r() == p.a() && p.g() == p.a() && p.b() == p.a(),
                    "{} has a colour other than white: {p:?}",
                    svg.uri
                );
            }
        }
    }

    /// Every SVG in assets/icons/ is one of the icons, so none is left over
    /// when the code that painted it goes.
    #[test]
    fn every_svg_is_used() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icons");
        let mut files: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        let mut known: Vec<String> = ALL
            .iter()
            .map(|s| s.uri.trim_start_matches("bytes://icons/").to_string())
            .collect();
        known.sort();
        assert_eq!(files, known);
    }

    /// Renders every icon at 100%, 150% and 200%, white on dark and black
    /// on light, to `target/icons-<percent>.png`:
    /// `cargo test icons_preview -- --ignored`.
    #[test]
    #[ignore]
    fn icons_preview() {
        let all = ALL;
        let (cell, cols) = (32.0, 13);
        let rows = all.len().div_ceil(cols);
        let half = egui::vec2(cell * cols as f32, cell * rows as f32);
        for ppp in [1.0f32, 1.5, 2.0] {
            let name = format!("icons-{}", (ppp * 100.0) as u32);
            let px = [(half.x * ppp) as u32, (half.y * 2.0 * ppp) as u32];
            crate::preview::render(&name, px, ppp, |root| {
                let p = root.painter();
                for (half_i, (bg, fg)) in [(Color32::from_gray(32), Color32::WHITE), (Color32::from_gray(245), Color32::BLACK)]
                    .into_iter()
                    .enumerate()
                {
                    let top = half.y * half_i as f32;
                    p.rect_filled(Rect::from_min_size(pos2(0.0, top), half), 0.0, bg);
                    for (i, svg) in all.iter().enumerate() {
                        let (col, row) = (i % cols, i / cols);
                        let c = pos2(cell * (col as f32 + 0.5), top + cell * (row as f32 + 0.5));
                        svg.paint_centred(p, c, 24.0, fg);
                    }
                }
            });
        }
    }

    /// How long each icon takes to parse and rasterise, the first time and
    /// after: `cargo test --release svg_icon_timings -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn svg_icon_timings() {
        use std::time::Instant;

        for ppp in [1.0f32, 1.25, 1.5, 2.0] {
            let px = (24.0 * ppp).round() as u32;
            let start = Instant::now();
            let first = rasterise(ALL[1], px);
            let first_ms = start.elapsed().as_secs_f64() * 1000.0;
            let start = Instant::now();
            const RUNS: u32 = 50;
            for _ in 0..RUNS {
                for svg in ALL {
                    std::hint::black_box(rasterise(svg, px));
                }
            }
            let each = start.elapsed().as_secs_f64() * 1000.0 / (RUNS * ALL.len() as u32) as f64;
            println!(
                "ppp {ppp}: {px}x{px} px, very first {first_ms:.3} ms, then {each:.3} ms per icon ({} bytes)",
                first.pixels.len() * 4
            );
        }
    }
}
