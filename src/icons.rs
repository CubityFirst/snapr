//! Icons drawn from the SVGs in assets/icons/, compiled in. Each is white,
//! tinted as it's painted, and rasterised by resvg at the size it covers on
//! screen, so it stays sharp at any display scale.
//!
//! The rasterised pictures and their textures belong to the egui context
//! that painted them, so they go when that window closes; nothing is kept
//! while snapr waits in the tray.

use egui::{Color32, Rect};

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

#[cfg(test)]
const ALL: [Svg; 7] = [
    NAV_CAPTURE,
    NAV_RECENT,
    NAV_TOOLS,
    NAV_STATS,
    NAV_SETTINGS,
    NAV_FOLDER,
    NAV_UPDATE,
];

impl Svg {
    /// Paints the icon over `rect` in `color`. The first time in a window
    /// at each size it's rasterised and uploaded, about 0.1 ms in a release
    /// build; after that it's one textured rectangle.
    pub fn paint(self, ui: &egui::Ui, rect: Rect, color: Color32) {
        // Every window has its own context, which needs the SVG loader;
        // adding it here means none can be missed. Once added, a lookup.
        egui_extras::install_image_loaders(ui.ctx());
        egui::Image::from_bytes(self.uri, self.bytes)
            .tint(color)
            .paint_at(ui, rect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::load::SizeHint;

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
