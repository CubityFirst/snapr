//! Previews for any file snapr saved or uploaded: images are decoded, videos
//! show a poster frame (cached; decoded from videos snapr didn't record),
//! and everything else gets a generic file icon.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use egui::{Color32, FontId, Pos2, Rect, Stroke, pos2, vec2};
use image::{DynamicImage, RgbaImage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Video,
    File,
}

pub fn kind(path: &Path) -> Kind {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => Kind::Image,
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" => Kind::Video,
        _ => Kind::File,
    }
}

/// The picture to preview `path` with (full size, not yet shrunk), if it has
/// one: the image itself, or a video's poster frame.
pub fn picture(path: &Path, ffmpeg: &str) -> Option<DynamicImage> {
    match kind(path) {
        Kind::Image => image::open(path).ok(),
        Kind::Video => {
            let poster = poster_path(path)?;
            if !poster.is_file() {
                extract_frame(path, &poster, ffmpeg)?;
            }
            image::open(poster).ok()
        }
        Kind::File => None,
    }
}

/// Remembers a recording's first frame as its poster.
pub fn save_poster(video: &Path, frame: &RgbaImage) {
    let Some(poster) = poster_path(video) else {
        return;
    };
    if let Some(dir) = poster.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = poster_picture(frame).save(&poster) {
        eprintln!("couldn't save the video's preview: {e}");
    }
}

/// `frame` small enough for previews (full-size frames are big PNGs), but
/// never enlarged: Recent gives a video the size of its poster.
fn poster_picture(frame: &RgbaImage) -> DynamicImage {
    let frame = DynamicImage::ImageRgba8(frame.clone());
    if frame.width() > 1920 || frame.height() > 1200 {
        frame.thumbnail(1920, 1200)
    } else {
        frame
    }
}

/// Where a video's poster frame is cached. The name includes the file's size
/// and time, so a replaced file gets a new poster.
fn poster_path(video: &Path) -> Option<PathBuf> {
    let meta = std::fs::metadata(video).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    video.hash(&mut h);
    meta.len().hash(&mut h);
    meta.modified().ok().hash(&mut h);
    Some(
        dirs::cache_dir()?
            .join("snapr")
            .join("posters")
            .join(format!("{:016x}.png", h.finish())),
    )
}

/// Saves the first frame of a video, at most 1920 pixels wide, as `out`.
/// `ffmpeg` decodes it where the OS can't (Linux).
fn extract_frame(video: &Path, out: &Path, ffmpeg: &str) -> Option<()> {
    std::fs::create_dir_all(out.parent()?).ok()?;
    let frame = crate::decode::first_picture(video, ffmpeg, (1920, u32::MAX))?;
    frame.save(out).ok()
}

/// Shrinks a picture to fit `max` and converts it for egui, with its
/// original size.
pub fn to_egui(img: DynamicImage, max: (u32, u32)) -> (egui::ColorImage, [u32; 2]) {
    let full = [img.width(), img.height()];
    (rgba_to_egui(&shrink(&img, max)), full)
}

/// `img`, shrunk to fit `max` if it's larger.
pub fn shrink(img: &DynamicImage, max: (u32, u32)) -> RgbaImage {
    if img.width() > max.0 || img.height() > max.1 {
        img.thumbnail(max.0, max.1).into_rgba8()
    } else {
        img.to_rgba8()
    }
}

pub fn rgba_to_egui(img: &RgbaImage) -> egui::ColorImage {
    let size = [img.width() as usize, img.height() as usize];
    egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw())
}

/// The file icon's colours in each theme: the page, its edge, the folded
/// corner, the lines of "text" and the extension.
const FILE_ICON_DARK: [Color32; 5] = [
    Color32::from_rgb(58, 61, 68),
    Color32::from_rgb(120, 124, 134),
    Color32::from_rgb(88, 92, 102),
    Color32::from_rgb(100, 104, 114),
    Color32::from_rgb(170, 174, 184),
];
const FILE_ICON_LIGHT: [Color32; 5] = [
    Color32::from_rgb(0xf4, 0xf5, 0xf7),
    Color32::from_rgb(0x9a, 0x9e, 0xa8),
    Color32::from_rgb(0xdc, 0xdf, 0xe4),
    Color32::from_rgb(0xc2, 0xc6, 0xcd),
    Color32::from_rgb(0x5f, 0x63, 0x6d),
];

/// A generic document (folded corner, extension underneath) centred in
/// `area`, sized to fit it.
pub fn draw_file_icon(painter: &egui::Painter, area: Rect, path: &Path) {
    let h = (area.height() * 0.6).min(area.width() * 0.5).min(96.0);
    let w = h * 0.78;
    let page = Rect::from_center_size(area.center() - vec2(0.0, h * 0.08), vec2(w, h));
    let fold = w * 0.3;
    let [fill, edge, folded, line, ext_color] = if painter.ctx().theme() == egui::Theme::Dark {
        FILE_ICON_DARK
    } else {
        FILE_ICON_LIGHT
    };
    let edge = Stroke::new(1.5, edge);
    let outline = vec![
        page.left_top(),
        pos2(page.right() - fold, page.top()),
        pos2(page.right(), page.top() + fold),
        page.right_bottom(),
        page.left_bottom(),
    ];
    painter.add(egui::Shape::convex_polygon(outline, fill, edge));
    let corner = pos2(page.right() - fold, page.top() + fold);
    painter.add(egui::Shape::convex_polygon(
        vec![
            pos2(page.right() - fold, page.top()),
            pos2(page.right(), page.top() + fold),
            corner,
        ],
        folded,
        edge,
    ));
    // A few lines of "text" on the page.
    let line = Stroke::new(1.5, line);
    for i in 0..3 {
        let y = page.top() + h * (0.45 + 0.13 * i as f32);
        let right = if i == 2 {
            page.center().x
        } else {
            page.right() - w * 0.18
        };
        painter.line_segment([pos2(page.left() + w * 0.18, y), pos2(right, y)], line);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_uppercase())
        .unwrap_or_else(|| "FILE".into());
    painter.text(
        pos2(page.center().x, page.bottom() + 6.0),
        egui::Align2::CENTER_TOP,
        ext,
        FontId::proportional((h * 0.16).clamp(10.0, 14.0)),
        ext_color,
    );
}

/// A round play button over a video's preview.
pub fn draw_play_badge(painter: &egui::Painter, center: Pos2, radius: f32) {
    painter.circle_filled(center, radius, Color32::from_black_alpha(150));
    // The triangle half the circle's radius tall each side of its middle:
    // 7 of the icon's 20 points.
    crate::icons::PLAY.paint_centred(painter, center, radius * 0.5 * 20.0 / 7.0, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_files_by_kind() {
        assert_eq!(kind(Path::new("a/b.PNG")), Kind::Image);
        assert_eq!(kind(Path::new("clip.mp4")), Kind::Video);
        assert_eq!(kind(Path::new("notes.txt")), Kind::File);
        assert_eq!(kind(Path::new("noext")), Kind::File);
    }

    #[test]
    fn posters_shrink_but_never_grow() {
        let poster = |w, h| {
            let p = poster_picture(&RgbaImage::new(w, h));
            (p.width(), p.height())
        };
        assert_eq!(poster(400, 200), (400, 200));
        assert_eq!(poster(3840, 2160), (1920, 1080));
    }

    /// Renders a file icon to `target/file-icon-preview.png`:
    /// `cargo test file_icon_preview -- --ignored`.
    #[test]
    #[ignore]
    fn file_icon_preview() {
        crate::preview::render("file-icon-preview", [176, 112], 1.0, |root| {
            let rect = root.max_rect();
            root.painter()
                .rect_filled(rect, 6.0, Color32::from_rgb(20, 21, 24));
            draw_file_icon(root.painter(), rect, Path::new("report.pdf"));
        });
    }
}
