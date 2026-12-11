//! The page "+ Add destination" opens on the Destinations tab: every service
//! snapr can upload to, as cards with its logo, and a search box to find one
//! by its name or what it's for. Picking one adds a destination with what's
//! known about that service filled in (its region, endpoint, path-style), and
//! opens it for editing. A new kind of uploader is one more entry in
//! [`SERVICES`].
//!
//! The logos are from Simple Icons (CC0), filled white so a tint gives them
//! their brand colour. The brands are their owners' trademarks.

use std::sync::LazyLock;

use egui::{
    Align, Align2, Color32, CursorIcon, FontId, Id, Key, Label, Layout, Modifiers, Pos2, Rect,
    Response, RichText, Sense, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, WidgetInfo, WidgetType,
    pos2, vec2,
};

use crate::settings::Upload;
use crate::settings_ui::Form;
use crate::theme;

const GAP: f32 = 12.0;
/// Inside a card, from its edge.
const PAD: f32 = 14.0;
/// The corners of cards and controls, as the theme's.
const RADIUS: u8 = 8;
const MIN_CARD_WIDTH: f32 = 260.0;
/// The square a logo fills on a card.
const LOGO: f32 = 30.0;

/// The search, and the service Enter would add, while the page is open.
#[derive(Default)]
pub struct Picker {
    query: String,
    /// The one Enter adds, of those shown; moved with the arrow keys.
    selected: usize,
    /// Whether an arrow key has been pressed, which picks one out for Enter
    /// with nothing typed. Typing picks out the first that matches.
    arrowed: bool,
    /// Whether the search box has been given focus yet.
    focused: bool,
    /// Whether something other than this page's own controls (the settings
    /// search, say) had keyboard focus last frame, so Esc was for that.
    other_focus: bool,
}

fn search_id() -> Id {
    Id::new("destination-picker-search")
}

enum Logo {
    /// A Simple Icons SVG, filled white.
    Svg(&'static str, &'static [u8]),
    /// Letters in its place, for a brand with no logo to hand.
    Mark(&'static str),
}

struct Service {
    name: &'static str,
    category: &'static str,
    blurb: &'static str,
    logo: Logo,
    color: Color32,
    /// Searched as well as the name, category and blurb.
    keywords: &'static str,
    /// The destination it adds.
    adds: fn() -> Upload,
}

macro_rules! svg {
    ($slug:literal) => {
        Logo::Svg(
            concat!("bytes://destinations/", $slug, ".svg"),
            include_bytes!(concat!("../assets/destinations/", $slug, ".svg")),
        )
    };
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// An S3-compatible destination named `name`, in `region`, at `endpoint`
/// if there's one address for everyone. Left empty, they're for the user
/// to fill in from their account.
fn s3(name: &str, region: &str, endpoint: &str) -> Upload {
    Upload {
        name: name.into(),
        region: region.into(),
        endpoint: endpoint.into(),
        ..Upload::default()
    }
}

/// Every service, in alphabetical order.
const SERVICES: &[Service] = &[
    Service {
        name: "Amazon S3",
        category: "S3-compatible storage",
        blurb: "A bucket on AWS, in any region.",
        logo: Logo::Mark("S3"),
        color: hex(0xE25444),
        keywords: "aws amazon bucket object",
        adds: || {
            s3(
                "Amazon S3",
                "us-east-1",
                "https://s3.us-east-1.amazonaws.com",
            )
        },
    },
    Service {
        name: "Backblaze B2",
        category: "S3-compatible storage",
        blurb: "Low-cost object storage, through B2's S3-compatible API.",
        logo: svg!("backblaze"),
        color: hex(0xE21E29),
        keywords: "b2 s3 bucket object",
        // Its region is in the endpoint the bucket's page shows, which
        // differs from account to account.
        adds: || s3("Backblaze B2", "", ""),
    },
    Service {
        name: "Cloudflare R2",
        category: "S3-compatible storage",
        blurb: "Object storage with no fees for downloads. Links from r2.dev or your own domain.",
        logo: svg!("cloudflare"),
        color: hex(0xF38020),
        keywords: "r2 s3 bucket object",
        adds: || s3("Cloudflare R2", "auto", ""),
    },
    Service {
        name: "DigitalOcean Spaces",
        category: "S3-compatible storage",
        blurb: "Object storage with a built-in CDN.",
        logo: svg!("digitalocean"),
        color: hex(0x0080FF),
        keywords: "do spaces s3 bucket cdn",
        adds: || {
            s3(
                "DigitalOcean Spaces",
                "nyc3",
                "https://nyc3.digitaloceanspaces.com",
            )
        },
    },
    Service {
        name: "Google Cloud Storage",
        category: "S3-compatible storage",
        blurb: "A bucket on Google Cloud, through its S3 interoperability.",
        logo: svg!("googlecloudstorage"),
        color: hex(0x4285F4),
        keywords: "gcs gcp google bucket",
        adds: || {
            s3(
                "Google Cloud Storage",
                "auto",
                "https://storage.googleapis.com",
            )
        },
    },
    Service {
        name: "MinIO",
        category: "S3-compatible storage",
        blurb: "Object storage on a server of your own.",
        logo: svg!("minio"),
        color: hex(0xC72E49),
        keywords: "self-hosted selfhosted s3 bucket",
        adds: || Upload {
            path_style: true,
            ..s3("MinIO", "us-east-1", "")
        },
    },
    Service {
        name: "Pomf host",
        category: "File host",
        blurb: "pomf.lain.la, uguu.se and the other Pomf clones. No account needed.",
        logo: Logo::Mark("P"),
        color: theme::ACCENT,
        keywords: "pomf uguu lain qu.ax anonymous temporary",
        adds: Upload::pomf,
    },
    Service {
        name: "Supabase Storage",
        category: "S3-compatible storage",
        blurb: "The storage of a Supabase project, over its S3 protocol.",
        logo: svg!("supabase"),
        color: hex(0x3FCF8E),
        keywords: "s3 bucket postgres",
        // The endpoint and region are the project's own; Supabase only
        // takes path-style requests.
        adds: || Upload {
            path_style: true,
            ..s3("Supabase Storage", "", "")
        },
    },
    Service {
        name: "Wasabi",
        category: "S3-compatible storage",
        blurb: "Hot cloud storage at a flat price per terabyte.",
        logo: svg!("wasabi"),
        color: hex(0x01CD3E),
        keywords: "s3 bucket object",
        adds: || s3("Wasabi", "us-east-1", "https://s3.wasabisys.com"),
    },
];

/// Every service's name and keywords, lower-cased: what the settings search
/// finds "+ Add destination" by.
pub(crate) static SEARCH_TERMS: LazyLock<String> = LazyLock::new(|| {
    let mut terms = String::from("upload destination new service host bucket storage");
    for s in SERVICES {
        terms.push(' ');
        terms.push_str(&format!("{} {}", s.name, s.keywords).to_lowercase());
    }
    terms
});

impl Service {
    fn matches(&self, terms: &[String]) -> bool {
        let haystack = format!(
            "{} {} {} {}",
            self.name, self.category, self.blurb, self.keywords
        )
        .to_lowercase();
        terms.iter().all(|t| haystack.contains(t.as_str()))
    }
}

/// The services `query` finds, in order.
fn found(query: &str) -> Vec<&'static Service> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    SERVICES.iter().filter(|s| s.matches(&terms)).collect()
}

/// Keyboard focus on the page's own controls, gathered as they're laid out.
#[derive(Default)]
struct Focus {
    has: bool,
    lost: bool,
}

impl Focus {
    fn note(&mut self, r: &Response) {
        self.has |= r.has_focus();
        self.lost |= r.lost_focus();
    }
}

impl Form {
    /// The page for picking a destination to add, in place of the
    /// Destinations tab while [`Form::picker`] is set.
    pub(crate) fn destination_picker_ui(&mut self, ui: &mut Ui) {
        egui_extras::install_image_loaders(ui.ctx());
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let p = theme::palette(ui);
        let mut back = false;
        let mut added: Option<fn() -> Upload> = None;
        let mut focus = Focus::default();
        let (esc, enter) = ui.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::Enter)));

        // In the search box, the arrow keys move through the services rather
        // than the text. The first press picks out the first (or last) one.
        let mut moved = false;
        let count = found(&picker.query).len();
        if ui.memory(|m| m.has_focus(search_id())) && count > 0 {
            let (down, up) = ui.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                )
            });
            if down || up {
                let picking = picker.arrowed || !picker.query.trim().is_empty();
                picker.selected = match (picking, down) {
                    (false, true) => 0,
                    (false, false) => count - 1,
                    (true, true) => (picker.selected + 1) % count,
                    (true, false) => picker.selected.checked_sub(1).unwrap_or(count - 1),
                };
                picker.arrowed = true;
                moved = true;
            }
        }

        ui.horizontal(|ui| {
            let r = ui
                .button("Back")
                .on_hover_text("Back to Destinations (Esc)");
            focus.note(&r);
            back |= r.clicked();
            ui.add_space(6.0);
            ui.label(
                RichText::new("Add a destination")
                    .size(17.0)
                    .color(p.text_strong),
            );
        });
        ui.add_space(12.0);

        let search = ui.add(
            TextEdit::singleline(&mut picker.query)
                .id(search_id())
                .hint_text("Search destinations")
                .margin(egui::Margin {
                    left: 30,
                    right: 28,
                    ..theme::FIELD_MARGIN
                })
                .desired_width(f32::INFINITY),
        );
        focus.note(&search);
        if search.changed() {
            picker.selected = 0;
        }
        crate::settings_search::magnifier(ui.painter(), search.rect, p.text_weak);
        if !picker.query.is_empty()
            && crate::settings_search::clear_button(ui, search.rect, search.id.with("clear"))
                .clicked()
        {
            picker.query.clear();
            picker.arrowed = false;
            search.request_focus();
        }
        if !picker.focused {
            search.request_focus();
            picker.focused = true;
        }
        ui.add_space(12.0);

        let shown = found(&picker.query);
        picker.selected = picker.selected.min(shown.len().saturating_sub(1));
        // The one Enter adds, outlined while typing in the search box.
        let picked = ((search.has_focus() || search.lost_focus())
            && (picker.arrowed || !picker.query.trim().is_empty())
            && !shown.is_empty())
        .then_some(picker.selected);
        if enter && search.lost_focus() {
            match picked {
                Some(i) => added = Some(shown[i].adds),
                // Nothing to add: stay in the box.
                None => search.request_focus(),
            }
        }

        egui::ScrollArea::vertical()
            .id_salt("destination-picker")
            .auto_shrink(false)
            .show(ui, |ui| {
                // Room for focus outlines, which the scroll area would cut off.
                egui::Frame::new()
                    .inner_margin(egui::Margin {
                        left: 3,
                        right: 10,
                        top: 3,
                        bottom: 3,
                    })
                    .show(ui, |ui| {
                        if shown.is_empty() {
                            ui.add_space(40.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("No destinations match")
                                        .size(15.0)
                                        .color(p.text_strong),
                                );
                                ui.label(RichText::new("Try another search.").color(p.text_weak));
                                ui.add_space(8.0);
                                let r = ui.button("Clear search");
                                focus.note(&r);
                                if r.clicked() {
                                    picker.query.clear();
                                    picker.arrowed = false;
                                }
                            });
                            return;
                        }
                        let width = ui.available_width();
                        let clicked = service_cards(ui, &shown, width, picked, moved, &mut focus);
                        if let Some(s) = clicked {
                            added = Some(s.adds);
                        }
                        ui.add_space(12.0);
                    });
            });

        // Esc clears the search, then goes back; unless it was for
        // something else that had focus, such as the settings search.
        if esc && (focus.lost || !picker.other_focus) {
            if picker.query.is_empty() {
                back = true;
            } else {
                picker.query.clear();
                picker.arrowed = false;
                search.request_focus();
            }
        }
        picker.other_focus = ui.memory(|m| m.focused().is_some()) && !focus.has;

        if let Some(add) = added {
            self.add_destination(ui.ctx(), add());
            back = true;
        }
        if back {
            self.picker = None;
        }
    }

    /// Adds `u` to the Destinations tab, open for editing and pointed out,
    /// numbered if another has its name.
    fn add_destination(&mut self, ctx: &egui::Context, mut u: Upload) {
        let base = u.name.clone();
        let mut n = 2;
        while self.draft.uploads.iter().any(|o| o.name == u.name) {
            u.name = format!("{base} {n}");
            n += 1;
        }
        self.expanded = Some(u.id.clone());
        crate::settings_search::reveal(ctx, u.id.clone());
        self.draft.uploads.push(u);
    }
}

/// How many columns of at least `min` fit across `width`, `gap` apart, and
/// how wide each is.
fn columns(width: f32, min: f32, gap: f32) -> (usize, f32) {
    let cols = ((width + gap) / (min + gap)).floor().max(1.0) as usize;
    (
        cols,
        ((width - gap * (cols - 1) as f32) / cols as f32).floor(),
    )
}

/// The services, as cards; `picked` is outlined for Enter, and scrolled to
/// if it's just `moved`. Returns the one clicked.
fn service_cards<'a>(
    ui: &mut Ui,
    list: &[&'a Service],
    width: f32,
    picked: Option<usize>,
    moved: bool,
    focus: &mut Focus,
) -> Option<&'a Service> {
    let (cols, card_width) = columns(width, MIN_CARD_WIDTH, GAP);
    let mut clicked = None;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(GAP, GAP);
        for (r, row) in list.chunks(cols).enumerate() {
            // As tall as the longest description in the row.
            let blurb = row
                .iter()
                .map(|s| blurb(ui, s, card_width - 2.0 * PAD).size().y)
                .fold(0.0, f32::max);
            let height = PAD + LOGO + 10.0 + blurb + PAD;
            ui.horizontal(|ui| {
                for (c, s) in row.iter().enumerate() {
                    let is_picked = picked == Some(r * cols + c);
                    let resp = service_card(ui, s, vec2(card_width, height), is_picked);
                    if is_picked && moved {
                        ui.scroll_to_rect(resp.rect, None);
                    }
                    focus.note(&resp);
                    if resp.clicked() {
                        clicked = Some(*s);
                    }
                }
            });
        }
    });
    clicked
}

fn blurb(ui: &Ui, s: &Service, wrap: f32) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout(
        s.blurb.into(),
        FontId::proportional(12.0),
        theme::palette(ui).text,
        wrap,
    )
}

/// One service: its logo, name and description, and "Add". The whole card
/// adds it. `picked`, it's the one Enter in the search box adds.
fn service_card(ui: &mut Ui, s: &Service, size: egui::Vec2, picked: bool) -> Response {
    let p = theme::palette(ui);
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    r.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, format!("Add {}", s.name)));
    let lit = r.hovered() || picked;
    let painter = ui.painter().clone();
    let stroke = if lit { p.stroke_hover } else { p.divider };
    painter.rect(
        rect,
        RADIUS,
        p.card,
        Stroke::new(1.0, stroke),
        StrokeKind::Inside,
    );
    if lit {
        painter.rect_filled(rect.shrink(1.0), RADIUS - 1, p.wash(6));
    }
    if r.has_focus() || picked {
        painter.rect_stroke(
            rect.expand(2.0),
            RADIUS + 2,
            Stroke::new(1.5, theme::ACCENT),
            StrokeKind::Outside,
        );
    }

    let inner = rect.shrink(PAD);
    let logo = Rect::from_min_size(inner.min, vec2(LOGO, LOGO));
    paint_logo(ui, s, logo, logo_color(s.color, p));
    let add = paint_add(
        ui,
        pos2(inner.right(), logo.center().y),
        lit || r.has_focus(),
    );
    two_lines(
        ui,
        Rect::from_min_max(
            pos2(logo.right() + 12.0, logo.top() - 2.0),
            pos2(add.left() - 8.0, logo.bottom() + 2.0),
        ),
        RichText::new(s.name).size(14.0).color(p.text_strong),
        RichText::new(s.category).size(11.5).color(p.text_weak),
    );
    painter.galley(
        pos2(inner.left(), logo.bottom() + 10.0),
        blurb(ui, s, inner.width()),
        p.text,
    );
    r.on_hover_cursor(CursorIcon::PointingHand)
}

/// A name over a smaller line, cut short with "…" if they don't fit `rect`.
fn two_lines(ui: &mut Ui, rect: Rect, top: RichText, bottom: RichText) {
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    child.spacing_mut().item_spacing.y = 2.0;
    child.add(Label::new(top).truncate().selectable(false));
    child.add(Label::new(bottom).truncate().selectable(false));
}

/// "Add", ending at `right_center`: a quiet button, filled with the accent
/// while its card is hovered, focused or picked. Returns where it is.
fn paint_add(ui: &Ui, right_center: Pos2, hot: bool) -> Rect {
    let p = theme::palette(ui);
    let color = if hot { theme::ON_ACCENT } else { p.text };
    let g = ui
        .painter()
        .layout_no_wrap("Add".into(), FontId::proportional(12.5), color);
    let size = vec2(g.size().x + 26.0, 26.0);
    let rect = Rect::from_min_size(
        pos2(right_center.x - size.x, right_center.y - size.y / 2.0),
        size,
    );
    if hot {
        ui.painter().rect_filled(rect, RADIUS, theme::ACCENT);
    } else {
        ui.painter().rect(
            rect,
            RADIUS,
            p.control,
            Stroke::new(1.0, p.stroke),
            StrokeKind::Inside,
        );
    }
    ui.painter()
        .galley(rect.center() - g.size() / 2.0, g, color);
    rect
}

fn paint_logo(ui: &Ui, s: &Service, rect: Rect, color: Color32) {
    match s.logo {
        Logo::Svg(uri, bytes) => {
            egui::Image::from_bytes(uri, bytes)
                .tint(color)
                .paint_at(ui, rect);
        }
        Logo::Mark(letters) => {
            let size = rect.height()
                * if letters.chars().count() > 1 {
                    0.62
                } else {
                    0.8
                };
            // Twice, a little apart: the UI font has no bold.
            for dx in [0.0, 0.6] {
                ui.painter().text(
                    rect.center() + vec2(dx, 0.0),
                    Align2::CENTER_CENTER,
                    letters,
                    FontId::proportional(size),
                    color,
                );
            }
        }
    }
}

/// The brand colour, moved toward the text's until it stands out from the
/// card at 3:1, as graphics need to.
fn logo_color(brand: Color32, p: &theme::Palette) -> Color32 {
    if p.dark && luminance(brand) < 0.06 {
        return p.text_strong;
    }
    let toward = if p.dark {
        Color32::WHITE
    } else {
        Color32::BLACK
    };
    let mut color = brand;
    let mut t = 0.0;
    while contrast(color, p.card) < 3.0 && t < 1.0 {
        t += 0.04;
        color = mix(brand, toward, t);
    }
    color
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// The WCAG contrast ratio of two colours, 1 to 21.
fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Relative luminance, 0 (black) to 1 (white).
fn luminance(c: Color32) -> f32 {
    let lin = |v: u8| egui::ecolor::linear_f32_from_gamma_u8(v);
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

#[cfg(test)]
mod tests {
    use super::{Picker, SEARCH_TERMS, SERVICES, contrast, found, logo_color};
    use crate::settings::{Settings, Upload, UploadKind};
    use crate::settings_ui::Form;
    use egui::Key;

    #[test]
    fn search_narrows_the_services() {
        let names = |q: &str| found(q).iter().map(|s| s.name).collect::<Vec<_>>();
        assert_eq!(names("aws"), ["Amazon S3"]);
        assert_eq!(names("Self-Hosted"), ["MinIO"]);
        assert_eq!(names("cloudflare r2"), ["Cloudflare R2"], "every word");
        assert_eq!(names("").len(), SERVICES.len());
        assert!(names("s3").len() > 5);
        assert!(names("zzz").is_empty());
    }

    #[test]
    fn services_are_in_alphabetical_order() {
        let names: Vec<String> = SERVICES.iter().map(|s| s.name.to_lowercase()).collect();
        assert!(names.is_sorted(), "{names:?}");
    }

    /// The settings search finds "+ Add destination" by any service's name.
    #[test]
    fn settings_search_knows_every_service() {
        for s in SERVICES {
            let name = s.name.to_lowercase();
            assert!(SEARCH_TERMS.contains(&name), "{}", s.name);
        }
        assert_eq!(*SEARCH_TERMS, SEARCH_TERMS.to_lowercase());
    }

    /// What each service adds is a destination of the right kind, named
    /// after it, that only lacks what has to come from the user's account.
    #[test]
    fn services_add_their_own_destination() {
        for s in SERVICES {
            let u = (s.adds)();
            if u.kind == UploadKind::Pomf {
                assert_eq!(s.name, "Pomf host");
                continue;
            }
            assert_eq!(u.name, s.name);
            assert!(u.bucket.is_empty() && u.access_key_id.is_empty(), "{}", s.name);
            assert!(
                u.endpoint.is_empty() || u.endpoint.starts_with("https://"),
                "{}",
                s.name
            );
        }
    }

    /// Every logo stands out from the card at 3:1, in both themes.
    #[test]
    fn logos_stand_out_from_the_card() {
        for p in [&crate::theme::DARK, &crate::theme::LIGHT] {
            for s in SERVICES {
                let ratio = contrast(logo_color(s.color, p), p.card);
                assert!(
                    ratio >= 3.0,
                    "{} at {ratio:.2} in the {} theme",
                    s.name,
                    if p.dark { "dark" } else { "light" }
                );
            }
        }
    }

    /// Adding one that's there already numbers it, and opens it.
    #[test]
    fn adding_twice_numbers_the_name() {
        let mut form = Form::new(&Settings::default());
        let ctx = egui::Context::default();
        for _ in 0..3 {
            form.add_destination(
                &ctx,
                Upload {
                    name: "Wasabi".into(),
                    ..Upload::default()
                },
            );
        }
        let names: Vec<_> = form.draft.uploads.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(names, ["Wasabi", "Wasabi 2", "Wasabi 3"]);
        assert_eq!(form.expanded.as_ref(), Some(&form.draft.uploads[2].id));
    }

    fn key(key: Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// Runs a frame of the Destinations tab with `events`.
    fn frame(ctx: &egui::Context, form: &mut Form, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 640.0),
            )),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| form.destinations_ui(ui, &mut Vec::new()))
            .textures_delta
            .clear();
    }

    /// Opens the picker, with its search box focused, and runs `keys` one
    /// frame each. Returns the names of the destinations then added.
    fn press(keys: &[egui::Event]) -> (Form, Vec<String>) {
        let mut form = Form::new(&Settings::default());
        form.picker = Some(Picker::default());
        let ctx = egui::Context::default();
        frame(&ctx, &mut form, vec![]);
        frame(&ctx, &mut form, vec![]);
        for k in keys {
            frame(&ctx, &mut form, vec![k.clone()]);
        }
        let names = form.draft.uploads.iter().map(|u| u.name.clone()).collect();
        (form, names)
    }

    /// Esc with the search box focused clears it, then goes back.
    #[test]
    fn esc_clears_then_goes_back() {
        let mut form = Form::new(&Settings::default());
        form.picker = Some(Picker {
            query: "r2".into(),
            ..Picker::default()
        });
        let ctx = egui::Context::default();
        frame(&ctx, &mut form, vec![]);
        frame(&ctx, &mut form, vec![]);
        frame(&ctx, &mut form, vec![key(Key::Escape)]);
        assert_eq!(
            form.picker.as_ref().map(|p| p.query.as_str()),
            Some(""),
            "the first Esc clears"
        );
        frame(&ctx, &mut form, vec![]);
        frame(&ctx, &mut form, vec![key(Key::Escape)]);
        assert!(form.picker.is_none(), "the second goes back");
        assert!(form.draft.uploads.is_empty());
    }

    /// Typing picks out the first match, which Enter adds.
    #[test]
    fn enter_adds_the_first_match() {
        let (form, added) = press(&[egui::Event::Text("storage".into()), key(Key::Enter)]);
        assert!(form.picker.is_none());
        assert_eq!(added, [found("storage")[0].name]);
    }

    /// The arrow keys move through the services, round from either end.
    #[test]
    fn arrow_keys_pick_the_one_enter_adds() {
        let (_, added) = press(&[key(Key::ArrowDown), key(Key::ArrowDown), key(Key::Enter)]);
        assert_eq!(added, [SERVICES[1].name]);
        let (_, added) = press(&[key(Key::ArrowUp), key(Key::Enter)]);
        assert_eq!(added, [SERVICES[SERVICES.len() - 1].name]);
        let (_, added) = press(&[key(Key::ArrowDown), key(Key::ArrowUp), key(Key::Enter)]);
        assert_eq!(added, [SERVICES[SERVICES.len() - 1].name], "up from the first");
        let (_, added) = press(&[key(Key::ArrowUp), key(Key::ArrowDown), key(Key::Enter)]);
        assert_eq!(added, [SERVICES[0].name], "down from the last");
    }

    /// With nothing typed or picked out, Enter adds nothing.
    #[test]
    fn enter_alone_adds_nothing() {
        let (form, added) = press(&[key(Key::Enter)]);
        assert!(form.picker.is_some());
        assert!(added.is_empty());
    }

    /// Renders the picker at the settings window's opening size to
    /// `target/destination-picker-*.png`: in both themes, all of it, found
    /// by a search, with nothing found, in a narrow window, hovered, tabbed
    /// to, picked out with the arrow keys, and the Destinations tab after
    /// adding one: `cargo test destination_picker_preview -- --ignored`.
    #[test]
    #[ignore]
    fn destination_picker_preview() {
        let hover = egui::Event::PointerMoved(egui::pos2(200.0, 150.0));
        for (name, dark, query, size, events) in [
            ("dark", true, "", [700, 640], vec![]),
            ("light", false, "", [700, 640], vec![]),
            ("all", true, "", [700, 820], vec![]),
            ("search", true, "self-hosted", [700, 640], vec![]),
            ("nothing", true, "flickr", [700, 640], vec![]),
            ("narrow", true, "", [420, 640], vec![]),
            ("hover", true, "", [700, 640], vec![hover]),
            ("focus", true, "", [700, 640], vec![key(Key::Tab); 2]),
            ("arrows", true, "", [700, 640], vec![key(Key::ArrowDown); 4]),
            ("arrows-light", false, "", [700, 640], vec![key(Key::ArrowDown); 4]),
        ] {
            let mut form = Form::new(&Settings::default());
            form.picker = Some(Picker {
                query: query.into(),
                ..Picker::default()
            });
            let mut screen = crate::preview::Offscreen::new(size, 1.0);
            let mut ui = |root: &mut egui::Ui| {
                crate::preview::themed(root, dark);
                egui::CentralPanel::default().show(root, |ui| {
                    ui.heading("Destinations");
                    ui.add_space(10.0);
                    form.destinations_ui(ui, &mut Vec::new());
                });
            };
            for _ in 0..3 {
                screen.run(vec![], &mut ui);
            }
            for e in events {
                screen.run(vec![e], &mut ui);
            }
            screen.run(vec![], &mut ui);
            screen.save(&format!("destination-picker-{name}"));
        }

        let r2 = SERVICES.iter().find(|s| s.name == "Cloudflare R2").unwrap();
        let mut form = Form::new(&Settings::default());
        let mut screen = crate::preview::Offscreen::new([700, 640], 1.0);
        let mut added = false;
        let mut ui = |root: &mut egui::Ui| {
            crate::preview::themed(root, true);
            if !added {
                form.add_destination(root.ctx(), (r2.adds)());
                added = true;
            }
            egui::CentralPanel::default().show(root, |ui| {
                ui.heading("Destinations");
                ui.add_space(10.0);
                form.destinations_ui(ui, &mut Vec::new());
            });
        };
        for _ in 0..4 {
            screen.run(vec![], &mut ui);
        }
        screen.save("destination-picker-added");
    }
}
