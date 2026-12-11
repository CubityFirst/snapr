//! How a file whose uploads failed is marked: the status in words wherever
//! there's text (the corner preview, Recent's details line), and a small
//! tile with a warning triangle on its Recent card. Red where every upload
//! failed; amber where one failed but another gave it a link.

use egui::{Color32, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};

use crate::theme::Palette;

/// A file whose uploads failed at `failed` (destination names); `linked`
/// when another destination gave it a link anyway.
#[derive(Clone, Copy)]
pub struct Failure<'a> {
    pub failed: &'a [String],
    pub linked: bool,
}

/// The light theme's danger red, which white reads on in either theme.
const RED: Color32 = Color32::from_rgb(0xc8, 0x32, 0x3b);

impl Failure<'_> {
    /// `None` when nothing failed.
    pub fn new(failed: &[String], linked: bool) -> Option<Failure<'_>> {
        (!failed.is_empty()).then_some(Failure { failed, linked })
    }

    /// "Upload failed", or, when it got a link anyway, which destinations
    /// it didn't reach.
    pub fn text(&self) -> String {
        match self.failed {
            _ if !self.linked => "Upload failed".into(),
            [name] => format!("{name} failed"),
            names => format!("{} uploads failed", names.len()),
        }
    }

    /// Every destination it didn't reach, for a tooltip.
    pub fn detail(&self) -> String {
        format!("Couldn't upload to {}", self.failed.join(", "))
    }

    /// The status's colour as text.
    pub fn color(&self, p: &Palette) -> Color32 {
        if self.linked { amber(p) } else { p.danger }
    }
}

fn amber(p: &Palette) -> Color32 {
    if p.dark {
        Color32::from_rgb(0xf2, 0xbe, 0x63)
    } else {
        Color32::from_rgb(0x93, 0x60, 0x00)
    }
}

/// A filled warning triangle `size` tall, centred on `c`: red with a white
/// "!", or amber with a dark one (white in the light theme).
pub fn glyph(painter: &Painter, p: &Palette, c: Pos2, size: f32, f: &Failure) {
    let (fill, bang) = if f.linked {
        let bang = if p.dark {
            Color32::from_rgb(0x2a, 0x1c, 0x00)
        } else {
            Color32::WHITE
        };
        (amber(p), bang)
    } else {
        (RED, Color32::WHITE)
    };
    let (h, w) = (size, size * 1.12);
    let corners = vec![
        pos2(c.x, c.y - h / 2.0),
        pos2(c.x + w / 2.0, c.y + h / 2.0),
        pos2(c.x - w / 2.0, c.y + h / 2.0),
    ];
    // The stroke rounds its corners off a little.
    painter.add(egui::Shape::convex_polygon(corners, fill, Stroke::new(1.0, fill)));
    let top = c.y - h * 0.12;
    painter.line_segment([pos2(c.x, top), pos2(c.x, c.y + h * 0.18)], Stroke::new(1.3, bang));
    painter.circle_filled(pos2(c.x, c.y + h * 0.33), 0.8, bang);
}

/// The warning triangle as a widget, before the status in text.
pub fn glyph_widget(ui: &mut egui::Ui, f: &Failure) {
    let (rect, _) = ui.allocate_exact_size(vec2(13.0, 12.0), egui::Sense::hover());
    glyph(ui.painter(), crate::theme::palette(ui), rect.center(), 11.5, f);
}

/// The tile in a Recent card's bottom-right corner (the top-left one has
/// the number a Ctrl-click gives it). It's placed by the card, not the
/// picture, so it's in the same place whatever the picture's shape, and
/// has its own background so it shows on any picture.
pub fn card_tile(painter: &Painter, p: &Palette, card: Rect, f: &Failure) {
    let tile = Rect::from_min_size(card.right_bottom() - vec2(28.0, 28.0), vec2(22.0, 22.0));
    let shadow = Color32::from_black_alpha(if p.dark { 90 } else { 40 });
    painter.rect_filled(tile.translate(vec2(0.0, 1.0)).expand(0.5), 5.0, shadow);
    painter.rect(tile, 5.0, p.surface, Stroke::new(1.0, p.stroke), StrokeKind::Inside);
    glyph(painter, p, tile.center(), 13.0, f);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_failed() {
        let one = ["Cloudflare R2".to_string()];
        let two = ["Cloudflare R2".to_string(), "catbox".to_string()];
        assert!(Failure::new(&[], false).is_none());
        assert_eq!(Failure::new(&one, false).unwrap().text(), "Upload failed");
        assert_eq!(Failure::new(&two, false).unwrap().text(), "Upload failed");
        assert_eq!(Failure::new(&one, true).unwrap().text(), "Cloudflare R2 failed");
        assert_eq!(Failure::new(&two, true).unwrap().text(), "2 uploads failed");
        assert_eq!(
            Failure::new(&two, true).unwrap().detail(),
            "Couldn't upload to Cloudflare R2, catbox"
        );
    }
}
