//! DRAFT, for product exploration: the page "+ Add destination" opens on the
//! Destinations tab. Every service snapr might upload to, with its logo:
//! the ones it can add today first, then the planned ones, muted. A search
//! box and filters for what each one can upload narrow both, and the page
//! can show them as cards or as a list, to compare the two.
//!
//! Only the S3-compatible and Pomf services can be added today. What each
//! one can upload is a guess for trying the filters out: uploads don't tell
//! images, text, files and video apart yet.
//!
//! The logos are from Simple Icons (CC0), filled white so a tint gives them
//! their brand colour. The brands are their owners' trademarks.

use egui::{
    Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Key, Label, Layout, Pos2, Rect,
    Response, RichText, Sense, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, WidgetInfo, WidgetType,
    pos2, vec2,
};

use crate::settings::Upload;
use crate::settings_ui::{Form, card, heading};
use crate::theme;

/// What a service can upload, as bits of [`Service::takes`].
const IMAGE: u8 = 1;
const TEXT: u8 = 2;
const FILE: u8 = 4;
const VIDEO: u8 = 8;
const ANY: u8 = IMAGE | TEXT | FILE | VIDEO;

/// The filters across the top.
const KINDS: [(u8, &str); 4] = [
    (IMAGE, "Images"),
    (TEXT, "Text"),
    (FILE, "Files"),
    (VIDEO, "Video"),
];

const GAP: f32 = 12.0;
/// Inside a card, from its edge.
const PAD: f32 = 14.0;
/// The corners of cards and controls, as the theme's.
const RADIUS: u8 = 8;
const MIN_CARD_WIDTH: f32 = 260.0;
const MIN_PLANNED_WIDTH: f32 = 190.0;
/// The square a logo fills on a card.
const LOGO: f32 = 30.0;

/// How the services are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum View {
    #[default]
    Cards,
    List,
}

/// The search and filters, while the page is open.
#[derive(Default)]
pub struct Picker {
    query: String,
    /// The kinds every service shown must upload, as [`KINDS`] bits.
    takes: u8,
    /// Whether the search box has been given focus yet.
    focused: bool,
    /// Whether something other than this page's own controls (the settings
    /// search, say) had keyboard focus last frame, so Esc was for that.
    other_focus: bool,
}

/// Which [`View`] the page is in: kept while the window is open.
fn view_id() -> Id {
    Id::new("destination-picker-view")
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
    takes: u8,
    /// Searched as well as the name, category and blurb.
    keywords: &'static str,
    /// The destination it adds, if snapr can upload there yet.
    adds: Option<fn() -> Upload>,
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
/// if there's one address for everyone.
fn s3(name: &str, region: &str, endpoint: &str) -> Upload {
    Upload {
        name: name.into(),
        region: region.into(),
        endpoint: endpoint.into(),
        ..Upload::default()
    }
}

const SERVICES: &[Service] = &[
    Service {
        name: "Cloudflare R2",
        category: "S3-compatible storage",
        blurb: "Object storage with no fees for downloads. Links from r2.dev or your own domain.",
        logo: svg!("cloudflare"),
        color: hex(0xF38020),
        takes: ANY,
        keywords: "r2 s3 bucket object",
        adds: Some(|| s3("Cloudflare R2", "auto", "")),
    },
    Service {
        name: "Amazon S3",
        category: "S3-compatible storage",
        blurb: "A bucket on AWS, in any region.",
        logo: Logo::Mark("S3"),
        color: hex(0xE25444),
        takes: ANY,
        keywords: "aws amazon bucket object",
        adds: Some(|| {
            s3(
                "Amazon S3",
                "us-east-1",
                "https://s3.us-east-1.amazonaws.com",
            )
        }),
    },
    Service {
        name: "Pomf host",
        category: "File host",
        blurb: "pomf.lain.la, uguu.se and the other Pomf clones. No account needed.",
        logo: Logo::Mark("P"),
        color: theme::ACCENT,
        takes: ANY,
        keywords: "pomf uguu lain anonymous temporary",
        adds: Some(Upload::pomf),
    },
    Service {
        name: "Backblaze B2",
        category: "S3-compatible storage",
        blurb: "Low-cost object storage, through B2's S3-compatible API.",
        logo: svg!("backblaze"),
        color: hex(0xE21E29),
        takes: ANY,
        keywords: "b2 s3 bucket object",
        adds: Some(|| s3("Backblaze B2", "us-west-004", "")),
    },
    Service {
        name: "Wasabi",
        category: "S3-compatible storage",
        blurb: "Hot cloud storage at a flat price per terabyte.",
        logo: svg!("wasabi"),
        color: hex(0x01CD3E),
        takes: ANY,
        keywords: "s3 bucket object",
        adds: Some(|| s3("Wasabi", "us-east-1", "https://s3.wasabisys.com")),
    },
    Service {
        name: "DigitalOcean Spaces",
        category: "S3-compatible storage",
        blurb: "Object storage with a built-in CDN.",
        logo: svg!("digitalocean"),
        color: hex(0x0080FF),
        takes: ANY,
        keywords: "do spaces s3 bucket cdn",
        adds: Some(|| {
            s3(
                "DigitalOcean Spaces",
                "nyc3",
                "https://nyc3.digitaloceanspaces.com",
            )
        }),
    },
    Service {
        name: "MinIO",
        category: "S3-compatible storage",
        blurb: "Object storage on a server of your own.",
        logo: svg!("minio"),
        color: hex(0xC72E49),
        takes: ANY,
        keywords: "self-hosted selfhosted s3 bucket",
        adds: Some(|| Upload {
            path_style: true,
            ..s3("MinIO", "us-east-1", "")
        }),
    },
    Service {
        name: "Google Cloud Storage",
        category: "S3-compatible storage",
        blurb: "A bucket on Google Cloud, through its S3 interoperability.",
        logo: svg!("googlecloudstorage"),
        color: hex(0x4285F4),
        takes: ANY,
        keywords: "gcs gcp google bucket",
        adds: Some(|| {
            s3(
                "Google Cloud Storage",
                "auto",
                "https://storage.googleapis.com",
            )
        }),
    },
    Service {
        name: "Supabase Storage",
        category: "S3-compatible storage",
        blurb: "The storage of a Supabase project, over its S3 protocol.",
        logo: svg!("supabase"),
        color: hex(0x3FCF8E),
        takes: ANY,
        keywords: "s3 bucket postgres",
        adds: Some(|| s3("Supabase Storage", "", "")),
    },
    Service {
        name: "Custom uploader",
        category: "Anything with an upload API",
        blurb: "Any host that takes a form upload, set up by hand or from a ShareX .sxcu file.",
        logo: Logo::Mark("{ }"),
        color: theme::ACCENT,
        takes: ANY,
        keywords: "sharex sxcu http api form zipline chevereto",
        adds: None,
    },
    Service {
        name: "Imgur",
        category: "Image host",
        blurb: "Share to Imgur, anonymously or to your account.",
        logo: svg!("imgur"),
        color: hex(0x1BB76E),
        takes: IMAGE | VIDEO,
        keywords: "gif",
        adds: None,
    },
    Service {
        name: "Catbox",
        category: "File host",
        blurb: "Free, permanent hosting for files up to 200 MB. Litterbox for ones that expire.",
        logo: Logo::Mark("C"),
        color: hex(0x8E6FD6),
        takes: ANY,
        keywords: "catbox.moe litterbox anonymous",
        adds: None,
    },
    Service {
        name: "Discord",
        category: "Chat",
        blurb: "Post to a channel through a webhook.",
        logo: svg!("discord"),
        color: hex(0x5865F2),
        takes: ANY,
        keywords: "webhook channel server",
        adds: None,
    },
    Service {
        name: "Telegram",
        category: "Chat",
        blurb: "Send to a chat or channel through a bot.",
        logo: svg!("telegram"),
        color: hex(0x26A5E4),
        takes: ANY,
        keywords: "bot channel",
        adds: None,
    },
    Service {
        name: "Dropbox",
        category: "Cloud drive",
        blurb: "Save to a folder and copy its shared link.",
        logo: svg!("dropbox"),
        color: hex(0x0061FF),
        takes: IMAGE | FILE | VIDEO,
        keywords: "drive folder share",
        adds: None,
    },
    Service {
        name: "Google Drive",
        category: "Cloud drive",
        blurb: "Save to a folder in your Drive, shared by link.",
        logo: svg!("googledrive"),
        color: hex(0x4285F4),
        takes: IMAGE | FILE | VIDEO,
        keywords: "gdrive folder share",
        adds: None,
    },
    Service {
        name: "Box",
        category: "Cloud drive",
        blurb: "Save to a Box folder, shared by link.",
        logo: svg!("box"),
        color: hex(0x0061D5),
        takes: IMAGE | FILE | VIDEO,
        keywords: "drive folder share",
        adds: None,
    },
    Service {
        name: "MEGA",
        category: "Cloud drive",
        blurb: "End-to-end encrypted storage, with the key in the link.",
        logo: svg!("mega"),
        color: hex(0xD9272E),
        takes: IMAGE | FILE | VIDEO,
        keywords: "encrypted drive",
        adds: None,
    },
    Service {
        name: "Proton Drive",
        category: "Cloud drive",
        blurb: "Encrypted storage from Proton.",
        logo: svg!("protondrive"),
        color: hex(0xEB508D),
        takes: IMAGE | FILE | VIDEO,
        keywords: "encrypted drive",
        adds: None,
    },
    Service {
        name: "Nextcloud",
        category: "Cloud drive",
        blurb: "Your own Nextcloud, over WebDAV, with a public share link.",
        logo: svg!("nextcloud"),
        color: hex(0x0082C9),
        takes: IMAGE | FILE | VIDEO,
        keywords: "webdav self-hosted selfhosted owncloud",
        adds: None,
    },
    Service {
        name: "bunny.net Storage",
        category: "CDN storage",
        blurb: "Edge storage served from bunny.net's CDN.",
        logo: svg!("bunnydotnet"),
        color: hex(0xFFAA49),
        takes: ANY,
        keywords: "bunny cdn edge",
        adds: None,
    },
    Service {
        name: "GitHub Gist",
        category: "Paste site",
        blurb: "Text and code as a secret or public gist.",
        logo: svg!("github"),
        color: hex(0x181717),
        takes: TEXT,
        keywords: "gist code snippet",
        adds: None,
    },
    Service {
        name: "Pastebin",
        category: "Paste site",
        blurb: "Text as an unlisted paste.",
        logo: svg!("pastebin"),
        color: hex(0x02456C),
        takes: TEXT,
        keywords: "paste snippet",
        adds: None,
    },
    Service {
        name: "YouTube",
        category: "Video host",
        blurb: "Recordings as unlisted videos.",
        logo: svg!("youtube"),
        color: hex(0xFF0000),
        takes: VIDEO,
        keywords: "recording unlisted",
        adds: None,
    },
    Service {
        name: "Vimeo",
        category: "Video host",
        blurb: "Recordings to Vimeo, private by default.",
        logo: svg!("vimeo"),
        color: hex(0x1AB7EA),
        takes: VIDEO,
        keywords: "recording",
        adds: None,
    },
];

impl Service {
    fn ready(&self) -> bool {
        self.adds.is_some()
    }

    fn matches(&self, terms: &[String], takes: u8) -> bool {
        if self.takes & takes != takes {
            return false;
        }
        let haystack = format!(
            "{} {} {} {}",
            self.name, self.category, self.blurb, self.keywords
        )
        .to_lowercase();
        terms.iter().all(|t| haystack.contains(t.as_str()))
    }

    /// What it can upload, in words: "images, files and video".
    fn kinds(&self) -> String {
        if self.takes == ANY {
            return "anything".into();
        }
        let names: Vec<String> = KINDS
            .iter()
            .filter(|(bit, _)| self.takes & bit != 0)
            .map(|(_, n)| n.to_lowercase())
            .collect();
        match names.as_slice() {
            [] => String::new(),
            [one] => one.clone(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        }
    }

    /// What it can upload, if not everything: "Video only", "Images and
    /// video".
    fn limits(&self) -> Option<String> {
        if self.takes == ANY {
            return None;
        }
        let kinds = self.kinds();
        let kinds = if self.takes.count_ones() == 1 {
            format!("{kinds} only")
        } else {
            kinds
        };
        let mut chars = kinds.chars();
        chars
            .next()
            .map(|first| first.to_uppercase().chain(chars).collect())
    }

    /// Under its name: what it is, and what it can't upload.
    fn subtitle(&self) -> String {
        match self.limits() {
            Some(limits) => format!("{} \u{00b7} {limits}", self.category),
            None => self.category.into(),
        }
    }

    /// Shown on hovering a planned one.
    fn planned_tip(&self) -> String {
        format!(
            "{}\n\nNot in snapr yet. It would upload {}.",
            self.blurb,
            self.kinds()
        )
    }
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
        let mut view = ui
            .data(|d| d.get_temp::<View>(view_id()))
            .unwrap_or_default();
        let (esc, enter) = ui.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::Enter)));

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
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                theme::segmented(ui, |ui| {
                    ui.selectable_value(&mut view, View::List, "List");
                    ui.selectable_value(&mut view, View::Cards, "Cards");
                });
            });
        });
        ui.data_mut(|d| d.insert_temp(view_id(), view));
        ui.add_space(12.0);

        let search = ui.add(
            TextEdit::singleline(&mut picker.query)
                .hint_text("Search destinations")
                .margin(egui::Margin {
                    left: 30,
                    right: 28,
                    ..theme::FIELD_MARGIN
                })
                .desired_width(f32::INFINITY),
        );
        focus.note(&search);
        crate::settings_search::magnifier(ui.painter(), search.rect, p.text_weak);
        if !picker.query.is_empty()
            && crate::settings_search::clear_button(ui, search.rect, search.id.with("clear"))
                .clicked()
        {
            picker.query.clear();
            search.request_focus();
        }
        if !picker.focused {
            search.request_focus();
            picker.focused = true;
        }

        let terms: Vec<String> = picker
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new("Can upload").color(p.text_weak));
            ui.add_space(4.0);
            for (bit, name) in KINDS {
                let r = chip(ui, picker.takes & bit != 0, name);
                focus.note(&r);
                if r.clicked() {
                    picker.takes ^= bit;
                }
            }
            if picker.takes != 0 {
                ui.add_space(4.0);
                let r = ui.button("Clear filters");
                focus.note(&r);
                if r.clicked() {
                    picker.takes = 0;
                }
            }
        });
        ui.add_space(6.0);

        let (ready, planned): (Vec<&Service>, Vec<&Service>) = SERVICES
            .iter()
            .filter(|s| s.matches(&terms, picker.takes))
            .partition(|s| s.ready());
        // Enter in the search adds the one it found.
        if enter && search.lost_focus() && ready.len() == 1 {
            added = ready[0].adds;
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
                        top: 0,
                        bottom: 3,
                    })
                    .show(ui, |ui| {
                        if ready.is_empty() && planned.is_empty() {
                            ui.add_space(40.0);
                            let filtered = picker.takes != 0;
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("No destinations match")
                                        .size(15.0)
                                        .color(p.text_strong),
                                );
                                let hint = if filtered {
                                    "Try another search, or turn a filter off."
                                } else {
                                    "Try another search."
                                };
                                ui.label(RichText::new(hint).color(p.text_weak));
                                ui.add_space(8.0);
                                let r = ui.button(if filtered {
                                    "Clear search and filters"
                                } else {
                                    "Clear search"
                                });
                                focus.note(&r);
                                if r.clicked() {
                                    picker.query.clear();
                                    picker.takes = 0;
                                }
                            });
                            return;
                        }
                        let width = ui.available_width();
                        heading(
                            ui,
                            &format!("Ready to add  \u{00b7}  {}", ready.len()),
                            None,
                        );
                        ui.add_space(6.0);
                        if ready.is_empty() {
                            ui.label(
                                RichText::new("None of the destinations snapr can add match.")
                                    .color(p.text_weak),
                            );
                        } else {
                            let clicked = match view {
                                View::Cards => ready_cards(ui, &ready, width, &mut focus),
                                View::List => ready_list(ui, &ready, &mut focus),
                            };
                            if let Some(s) = clicked {
                                added = s.adds;
                            }
                        }
                        if !planned.is_empty() {
                            heading(
                                ui,
                                &format!("Planned  \u{00b7}  {}", planned.len()),
                                Some("Not in snapr yet. Hover over one to see what it would do."),
                            );
                            ui.add_space(6.0);
                            match view {
                                View::Cards => planned_tiles(ui, &planned, width),
                                View::List => planned_list(ui, &planned),
                            }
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

/// The services that can be added, as cards. Returns the one clicked.
fn ready_cards<'a>(
    ui: &mut Ui,
    list: &[&'a Service],
    width: f32,
    focus: &mut Focus,
) -> Option<&'a Service> {
    let (cols, card_width) = columns(width, MIN_CARD_WIDTH, GAP);
    let mut clicked = None;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(GAP, GAP);
        for row in list.chunks(cols) {
            // As tall as the longest description in the row.
            let blurb = row
                .iter()
                .map(|s| blurb(ui, s, card_width - 2.0 * PAD).size().y)
                .fold(0.0, f32::max);
            let height = PAD + LOGO + 10.0 + blurb + PAD;
            ui.horizontal(|ui| {
                for s in row {
                    let r = ready_card(ui, s, vec2(card_width, height));
                    focus.note(&r);
                    if r.clicked() {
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

/// One service that can be added: its logo, name and description, and
/// "Add". The whole card adds it.
fn ready_card(ui: &mut Ui, s: &Service, size: egui::Vec2) -> Response {
    let p = theme::palette(ui);
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    r.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, format!("Add {}", s.name)));
    let hot = r.hovered() || r.has_focus();
    let painter = ui.painter().clone();
    let stroke = if r.hovered() {
        p.stroke_hover
    } else {
        p.divider
    };
    painter.rect(
        rect,
        RADIUS,
        p.card,
        Stroke::new(1.0, stroke),
        StrokeKind::Inside,
    );
    if r.hovered() {
        painter.rect_filled(rect.shrink(1.0), RADIUS - 1, p.wash(6));
    }
    focus_ring(&painter, rect, &r);

    let inner = rect.shrink(PAD);
    let logo = Rect::from_min_size(inner.min, vec2(LOGO, LOGO));
    paint_logo(ui, s, logo, logo_color(s.color, p));
    let add = paint_add(ui, pos2(inner.right(), logo.center().y), hot);
    two_lines(
        ui,
        Rect::from_min_max(
            pos2(logo.right() + 12.0, logo.top() - 2.0),
            pos2(add.left() - 8.0, logo.bottom() + 2.0),
        ),
        RichText::new(s.name).size(14.0).color(p.text_strong),
        RichText::new(s.subtitle()).size(11.5).color(p.text_weak),
    );
    painter.galley(
        pos2(inner.left(), logo.bottom() + 10.0),
        blurb(ui, s, inner.width()),
        p.text,
    );
    r.on_hover_cursor(CursorIcon::PointingHand)
}

/// The services that can be added, as rows on one card. Returns the one
/// clicked.
fn ready_list<'a>(ui: &mut Ui, list: &[&'a Service], focus: &mut Focus) -> Option<&'a Service> {
    let mut clicked = None;
    card(ui, |ui| {
        let p = theme::palette(ui);
        for (i, s) in list.iter().enumerate() {
            let (rect, r) =
                ui.allocate_exact_size(vec2(ui.available_width(), 58.0), Sense::click());
            r.widget_info(|| {
                WidgetInfo::labeled(WidgetType::Button, true, format!("Add {}", s.name))
            });
            focus.note(&r);
            let painter = ui.painter().clone();
            if i > 0 {
                painter.hline(rect.x_range(), rect.top(), Stroke::new(1.0, p.divider));
            }
            if r.hovered() {
                painter.rect_filled(rect.shrink(1.0), row_corners(i, list.len()), p.wash(6));
            }
            if r.has_focus() {
                painter.rect_stroke(
                    rect.shrink(3.0),
                    RADIUS - 2,
                    Stroke::new(1.5, theme::ACCENT),
                    StrokeKind::Inside,
                );
            }
            let logo = Rect::from_center_size(
                pos2(rect.left() + PAD + 13.0, rect.center().y),
                vec2(26.0, 26.0),
            );
            paint_logo(ui, s, logo, logo_color(s.color, p));
            let add = paint_add(
                ui,
                pos2(rect.right() - PAD, rect.center().y),
                r.hovered() || r.has_focus(),
            );
            let mut text = RichText::new(s.blurb).size(12.0).color(p.text_weak);
            if let Some(limits) = s.limits() {
                text = RichText::new(format!("{limits} \u{00b7} {}", s.blurb))
                    .size(12.0)
                    .color(p.text_weak);
            }
            two_lines(
                ui,
                Rect::from_min_max(
                    pos2(logo.right() + 14.0, rect.top() + 10.0),
                    pos2(add.left() - 12.0, rect.bottom()),
                ),
                RichText::new(s.name).size(14.0).color(p.text_strong),
                text,
            );
            if r.clicked() {
                clicked = Some(*s);
            }
            r.on_hover_cursor(CursorIcon::PointingHand);
        }
    });
    clicked
}

/// The corners of row `i` of `n` on a card: rounded at the card's own.
fn row_corners(i: usize, n: usize) -> CornerRadius {
    let r = RADIUS - 1;
    let top = if i == 0 { r } else { 0 };
    let bottom = if i + 1 == n { r } else { 0 };
    CornerRadius {
        nw: top,
        ne: top,
        sw: bottom,
        se: bottom,
    }
}

/// The planned services, as small muted tiles. They can't be clicked, or
/// tabbed to; hovering one says what it would do.
fn planned_tiles(ui: &mut Ui, list: &[&Service], width: f32) {
    const TILE_GAP: f32 = 8.0;
    let (cols, tile_width) = columns(width, MIN_PLANNED_WIDTH, TILE_GAP);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(TILE_GAP, TILE_GAP);
        for row in list.chunks(cols) {
            ui.horizontal(|ui| {
                for s in row {
                    let p = theme::palette(ui);
                    let (rect, r) = ui.allocate_exact_size(vec2(tile_width, 50.0), Sense::hover());
                    ui.painter().rect_stroke(
                        rect,
                        RADIUS,
                        Stroke::new(1.0, p.divider),
                        StrokeKind::Inside,
                    );
                    let logo = Rect::from_center_size(
                        pos2(rect.left() + 12.0 + 10.0, rect.center().y),
                        vec2(20.0, 20.0),
                    );
                    paint_logo(ui, s, logo, p.text_weak);
                    two_lines(
                        ui,
                        Rect::from_min_max(
                            pos2(logo.right() + 12.0, rect.top() + 7.0),
                            rect.max - vec2(10.0, 0.0),
                        ),
                        RichText::new(s.name).size(13.0).color(p.text),
                        RichText::new(s.category).size(11.5).color(p.text_weak),
                    );
                    r.on_hover_text(s.planned_tip());
                }
            });
        }
    });
}

/// The planned services, as muted rows on one card.
fn planned_list(ui: &mut Ui, list: &[&Service]) {
    card(ui, |ui| {
        let p = theme::palette(ui);
        for (i, s) in list.iter().enumerate() {
            let (rect, r) =
                ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
            if i > 0 {
                ui.painter()
                    .hline(rect.x_range(), rect.top(), Stroke::new(1.0, p.divider));
            }
            let logo = Rect::from_center_size(
                pos2(rect.left() + PAD + 10.0, rect.center().y),
                vec2(20.0, 20.0),
            );
            paint_logo(ui, s, logo, p.text_weak);
            let name =
                ui.painter()
                    .layout_no_wrap(s.name.into(), FontId::proportional(13.0), p.text);
            let at = pos2(logo.right() + 14.0, rect.center().y - name.size().y / 2.0);
            let right = at.x + name.size().x;
            ui.painter().galley(at, name, p.text);
            let what = match s.limits() {
                Some(limits) => format!("{} \u{00b7} {limits}", s.category),
                None => s.category.into(),
            };
            ui.painter().text(
                pos2(right + 10.0, rect.center().y),
                Align2::LEFT_CENTER,
                what,
                FontId::proportional(11.5),
                p.text_weak,
            );
            r.on_hover_text(s.planned_tip());
        }
    });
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
/// while its card or row is hovered or focused. Returns where it is.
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

/// The outline round a card that has keyboard focus.
fn focus_ring(painter: &egui::Painter, rect: Rect, r: &Response) {
    if r.has_focus() {
        painter.rect_stroke(
            rect.expand(2.0),
            RADIUS + 2,
            Stroke::new(1.5, theme::ACCENT),
            StrokeKind::Outside,
        );
    }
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

/// A filter: on, it's ticked and filled with the accent's tint.
fn chip(ui: &mut Ui, on: bool, label: &str) -> Response {
    let p = theme::palette(ui);
    let (fg, fill, stroke) = if on {
        (
            p.selected_text,
            p.selected,
            p.selected_text.gamma_multiply(0.5),
        )
    } else {
        (p.text, p.control, p.stroke)
    };
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(12.5), fg);
    let tick = if on { 16.0 } else { 0.0 };
    let height = ui.spacing().interact_size.y;
    let (rect, r) = ui.allocate_exact_size(vec2(28.0 + tick + g.size().x, height), Sense::click());
    r.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, true, on, label));
    let hover = r.hovered() && !on;
    let painter = ui.painter();
    painter.rect(
        rect,
        rect.height() / 2.0,
        if hover { p.control_hover } else { fill },
        Stroke::new(1.0, if hover { p.stroke_hover } else { stroke }),
        StrokeKind::Inside,
    );
    if r.has_focus() {
        painter.rect_stroke(
            rect.expand(2.0),
            rect.height() / 2.0 + 2.0,
            Stroke::new(1.5, theme::ACCENT),
            StrokeKind::Outside,
        );
    }
    let left = rect.left() + 14.0;
    if on {
        let c = pos2(left + 5.0, rect.center().y);
        let stroke = Stroke::new(1.6, fg);
        painter.line_segment([c + vec2(-4.0, 0.0), c + vec2(-1.0, 3.0)], stroke);
        painter.line_segment([c + vec2(-1.0, 3.0), c + vec2(5.0, -3.5)], stroke);
    }
    painter.galley(pos2(left + tick, rect.center().y - g.size().y / 2.0), g, fg);
    r.on_hover_cursor(CursorIcon::PointingHand)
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
    use super::{
        ANY, FILE, IMAGE, Picker, SERVICES, TEXT, VIDEO, View, contrast, logo_color, view_id,
    };
    use crate::settings::{Settings, Upload};
    use crate::settings_ui::Form;

    #[test]
    fn search_and_filters_narrow_the_services() {
        let terms = |q: &str| {
            q.split_whitespace()
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
        };
        let names = |q: &str, takes| {
            SERVICES
                .iter()
                .filter(|s| s.matches(&terms(q), takes))
                .map(|s| s.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("aws", 0), ["Amazon S3"]);
        assert!(names("", VIDEO).contains(&"YouTube"));
        assert!(!names("", IMAGE | FILE).contains(&"YouTube"));
        assert_eq!(names("", TEXT), names("", TEXT | TEXT));
        assert!(names("zzz", 0).is_empty());
    }

    #[test]
    fn limits_name_what_a_service_cant_take() {
        let limits = |name: &str| SERVICES.iter().find(|s| s.name == name).unwrap().limits();
        assert_eq!(limits("Cloudflare R2"), None);
        assert_eq!(limits("YouTube").as_deref(), Some("Video only"));
        assert_eq!(limits("Imgur").as_deref(), Some("Images and video"));
        assert_eq!(
            limits("Dropbox").as_deref(),
            Some("Images, files and video")
        );
        assert!(
            SERVICES
                .iter()
                .all(|s| s.takes & ANY == s.takes && s.takes != 0)
        );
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
        form.add_destination(
            &ctx,
            Upload {
                name: "Wasabi".into(),
                ..Upload::default()
            },
        );
        form.add_destination(
            &ctx,
            Upload {
                name: "Wasabi".into(),
                ..Upload::default()
            },
        );
        form.add_destination(
            &ctx,
            Upload {
                name: "Wasabi".into(),
                ..Upload::default()
            },
        );
        let names: Vec<_> = form.draft.uploads.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(names, ["Wasabi", "Wasabi 2", "Wasabi 3"]);
        assert_eq!(form.expanded.as_ref(), Some(&form.draft.uploads[2].id));
    }

    /// Esc with the search box focused clears it, then goes back.
    #[test]
    fn esc_clears_then_goes_back() {
        use egui::{Event, Key, Modifiers};
        let mut form = Form::new(&Settings::default());
        form.picker = Some(Picker {
            query: "r2".into(),
            ..Picker::default()
        });
        let ctx = egui::Context::default();
        let frame = |form: &mut Form, events: Vec<Event>| {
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
        };
        let esc = || Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&mut form, vec![]);
        frame(&mut form, vec![]);
        frame(&mut form, vec![esc()]);
        assert_eq!(
            form.picker.as_ref().map(|p| p.query.as_str()),
            Some(""),
            "the first Esc clears"
        );
        frame(&mut form, vec![]);
        frame(&mut form, vec![esc()]);
        assert!(form.picker.is_none(), "the second goes back");
    }

    fn tab() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// Renders the picker at the settings window's opening size to
    /// `target/destination-picker-*.png`, as cards and as a list, in both
    /// themes, filtered, with nothing found, and the Destinations tab after
    /// adding one: `cargo test destination_picker_preview -- --ignored`.
    #[test]
    #[ignore]
    fn destination_picker_preview() {
        for (name, dark, view, query, takes, tall) in [
            ("cards-dark", true, View::Cards, "", 0, false),
            ("cards-light", false, View::Cards, "", 0, false),
            ("cards-all", true, View::Cards, "", 0, true),
            ("list-dark", true, View::List, "", 0, false),
            ("list-all-light", false, View::List, "", 0, true),
            ("filtered", true, View::Cards, "", VIDEO | IMAGE, false),
            ("nothing", true, View::Cards, "flickr", 0, false),
        ] {
            let mut form = Form::new(&Settings::default());
            form.picker = Some(Picker {
                query: query.into(),
                takes,
                focused: true,
                ..Picker::default()
            });
            let size = if tall { [700, 1500] } else { [700, 640] };
            crate::preview::render(&format!("destination-picker-{name}"), size, 1.0, |root| {
                crate::preview::themed(root, dark);
                root.data_mut(|d| d.insert_temp(view_id(), view));
                egui::CentralPanel::default().show(root, |ui| {
                    ui.heading("Destinations");
                    ui.add_space(10.0);
                    form.destinations_ui(ui, &mut Vec::new());
                });
            });
        }

        // Hovering the first card, and keyboard focus on the second.
        for (name, events) in [
            (
                "hover",
                vec![egui::Event::PointerMoved(egui::pos2(200.0, 270.0))],
            ),
            ("focus", vec![tab(); 6]),
        ] {
            let mut form = Form::new(&Settings::default());
            form.picker = Some(Picker::default());
            let mut screen = crate::preview::Offscreen::new([700, 640], 1.0);
            let mut ui = |root: &mut egui::Ui| {
                crate::preview::themed(root, true);
                root.data_mut(|d| d.insert_temp(view_id(), View::Cards));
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
                form.add_destination(root.ctx(), (r2.adds.unwrap())());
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
