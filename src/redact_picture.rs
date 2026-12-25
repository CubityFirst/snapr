//! The picture the image redaction tool covers areas with. It's looked for
//! and loaded on a thread each time a capture opens, as it may be on a
//! network drive that's gone, which can take 20 seconds to say so. Until
//! that's done the picture already loaded is used, and with none the tool
//! draws black boxes: never anything that shows what's under them.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::annotate::RedactImage;
use crate::file_check::{self, File};
use crate::settings::Settings;

/// What the tool says when it draws black boxes, by why it does.
pub const NOT_CHOSEN: &str = "No redaction image chosen \u{2014} pick one in Settings. Drawing black boxes for now.";
const LOADING: &str = "Still loading your redaction image. Drawing black boxes until it's here.";
const GONE: &str = "Your redaction image isn't there any more \u{2014} pick one in Settings. Drawing black boxes for now.";
const UNREACHABLE: &str = "Your redaction image can't be reached: is its drive connected? Drawing black boxes for now.";
const BROKEN: &str = "Your redaction image couldn't be opened \u{2014} pick one in Settings. Drawing black boxes for now.";

#[derive(Default)]
pub struct RedactPicture {
    /// The picture, and its file as it was when it was loaded, so it's only
    /// decoded again when that changes.
    loaded: Option<(PathBuf, File, RedactImage)>,
    /// Why this file gave no picture, when last looked for.
    failed: Option<(PathBuf, &'static str)>,
    /// So that however many captures open while a drive doesn't answer, one
    /// thread waits for it (see `file_check::in_turn`).
    turn: Arc<AtomicU64>,
}

/// What was found where the picture should be.
#[derive(Debug)]
pub struct Looked {
    path: PathBuf,
    found: Found,
}

#[derive(Debug)]
enum Found {
    /// The file that's loaded already.
    Same,
    Loaded(File, RedactImage),
    Unreachable,
    /// There's no picture to be had, and why.
    Nothing(&'static str),
}

/// The picture's file, if one's chosen.
fn chosen(settings: &Settings) -> Option<&Path> {
    Some(settings.redact_image.trim()).filter(|p| !p.is_empty()).map(Path::new)
}

impl RedactPicture {
    /// Looks for the picture on a thread, loading it if it's new or has
    /// changed, and hands `done` what to give `looked`.
    pub fn look(&self, settings: &Settings, done: impl FnOnce(Looked) + Send + 'static) {
        let Some(path) = chosen(settings).map(Path::to_owned) else {
            return;
        };
        let have = self.loaded.as_ref().filter(|(p, ..)| *p == path).map(|(_, f, _)| *f);
        file_check::in_turn("redaction image", file_check::drive(&path), &self.turn, move || {
            let found = look(&path, have);
            done(Looked { path, found });
        });
    }

    /// Takes in what was found. True if that's news to the captures open:
    /// not if it's the picture they have, or another has been chosen since.
    pub fn looked(&mut self, looked: Looked, settings: &Settings) -> bool {
        let Looked { path, found } = looked;
        if chosen(settings) != Some(&path) {
            return false;
        }
        self.failed = None;
        match found {
            Found::Same => return false,
            Found::Loaded(file, image) => self.loaded = Some((path, file, image)),
            // One that's loaded is still the picture that was chosen.
            Found::Unreachable => self.failed = Some((path, UNREACHABLE)),
            Found::Nothing(why) => {
                self.loaded = None;
                self.failed = Some((path, why));
            }
        }
        true
    }

    /// The picture to cover areas with, and what to say if there's none.
    pub fn now(&self, settings: &Settings) -> (Option<RedactImage>, &'static str) {
        let Some(path) = chosen(settings) else {
            return (None, NOT_CHOSEN);
        };
        let image = self.loaded.as_ref().filter(|(p, ..)| p == path).map(|(.., image)| {
            let mut image = image.clone();
            image.stretch = settings.redact_stretch;
            image
        });
        let failed = self.failed.as_ref().filter(|(p, _)| p == path);
        (image, failed.map_or(LOADING, |(_, why)| *why))
    }
}

/// Looks for the picture at `path`, and loads it unless it's the one snapr
/// has.
fn look(path: &Path, have: Option<File>) -> Found {
    let file = file_check::look_for(path);
    match file {
        File::Found { .. } if have == Some(file) => Found::Same,
        File::Found { .. } => match RedactImage::load(path, false) {
            Ok(image) => Found::Loaded(file, image),
            Err(e) => {
                eprintln!("redaction image: {e}");
                Found::Nothing(BROKEN)
            }
        },
        File::Gone => {
            eprintln!("redaction image: there's no {}", path.display());
            Found::Nothing(GONE)
        }
        File::Unreachable | File::Saved => {
            eprintln!("redaction image: can't reach {}", path.display());
            Found::Unreachable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::{Annotation, Canvas, Style, Tool};
    use crate::capture::Rect;
    use std::sync::mpsc;
    use std::time::Duration;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];

    fn file(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/redact-picture");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let _ = std::fs::remove_file(&path);
        path
    }

    fn picture(path: &Path, size: u32, color: [u8; 4]) {
        image::RgbaImage::from_pixel(size, size, image::Rgba(color)).save(path).unwrap();
    }

    fn choose(path: &Path) -> Settings {
        Settings { redact_image: path.display().to_string(), ..Settings::default() }
    }

    /// What an area covered now looks like: a flat colour, and never a pixel
    /// of what's under it.
    fn covered(p: &RedactPicture, settings: &Settings) -> [u8; 4] {
        let (w, h) = (24, 24);
        let secret = image::RgbaImage::from_pixel(w, h, image::Rgba([10, 200, 30, 255]));
        let mut canvas = Canvas::new(Rect { x: 0, y: 0, w, h }, secret);
        let (image, _) = p.now(settings);
        canvas.begin(Annotation::new(Tool::Image, Style::default(), (0.0, 0.0)).unwrap().with_image(image));
        canvas.drag_to((24.0, 24.0), false);
        canvas.commit();
        let out = canvas.image();
        let first = out.get_pixel(0, 0).0;
        assert!(out.pixels().all(|p| p.0 == first), "not all covered");
        first
    }

    fn start(p: &RedactPicture, settings: &Settings) -> mpsc::Receiver<Looked> {
        let (tx, rx) = mpsc::channel();
        p.look(settings, move |l| drop(tx.send(l)));
        rx
    }

    fn finish(p: &mut RedactPicture, settings: &Settings, looked: mpsc::Receiver<Looked>) -> bool {
        p.looked(looked.recv_timeout(Duration::from_secs(20)).unwrap(), settings)
    }

    #[test]
    fn follows_the_file_and_always_covers() {
        let path = file("follows.png");
        let s = choose(&path);
        let mut p = RedactPicture::default();
        assert_eq!(p.now(&Settings::default()).1, NOT_CHOSEN);
        assert_eq!((covered(&p, &s), p.now(&s).1), (BLACK, LOADING));

        picture(&path, 8, RED);
        let looked = start(&p, &s);
        assert!(finish(&mut p, &s, looked));
        assert_eq!(covered(&p, &s), RED);
        // Looked for again, it isn't loaded again.
        let looked = start(&p, &s).recv().unwrap();
        assert!(matches!(looked.found, Found::Same));
        p.looked(looked, &s);
        assert_eq!(covered(&p, &s), RED);

        // Replaced: the old one until that's known.
        picture(&path, 9, BLUE);
        let looked = start(&p, &s);
        assert_eq!(covered(&p, &s), RED);
        finish(&mut p, &s, looked);
        assert_eq!(covered(&p, &s), BLUE);

        // Its drive goes: the one that's loaded is kept. And comes back.
        p.looked(Looked { path: path.clone(), found: Found::Unreachable }, &s);
        assert_eq!(covered(&p, &s), BLUE);
        let looked = start(&p, &s);
        finish(&mut p, &s, looked);
        assert_eq!(covered(&p, &s), BLUE);

        // Not a picture any more, a see-through one, then deleted.
        std::fs::write(&path, "half a pic").unwrap();
        let looked = start(&p, &s);
        finish(&mut p, &s, looked);
        assert_eq!((covered(&p, &s), p.now(&s).1), (BLACK, BROKEN));
        picture(&path, 8, [255, 255, 255, 0]);
        let looked = start(&p, &s);
        finish(&mut p, &s, looked);
        assert_eq!((covered(&p, &s), p.now(&s).0.is_some()), (BLACK, true));
        std::fs::remove_file(&path).unwrap();
        let looked = start(&p, &s);
        finish(&mut p, &s, looked);
        assert_eq!((covered(&p, &s), p.now(&s).1), (BLACK, GONE));
    }

    #[test]
    fn a_dead_drive_with_nothing_loaded_draws_black_and_says_why() {
        let path = PathBuf::from("dead/cover.png");
        let s = choose(&path);
        let mut p = RedactPicture::default();
        p.looked(Looked { path: path.clone(), found: Found::Unreachable }, &s);
        assert_eq!((covered(&p, &s), p.now(&s).1), (BLACK, UNREACHABLE));
        // Back again.
        let real = file("back.png");
        picture(&real, 8, RED);
        let image = RedactImage::load(&real, false).unwrap();
        p.looked(Looked { path, found: Found::Loaded(File::Gone, image) }, &s);
        assert_eq!(covered(&p, &s), RED);
    }

    /// Another picture's chosen while a slow drive looks for the first,
    /// which mustn't take its place when it's found.
    #[test]
    fn choosing_another_while_one_is_looked_for() {
        let (first, second) = (file("first.png"), file("second.png"));
        picture(&first, 8, RED);
        picture(&second, 8, BLUE);
        let mut p = RedactPicture::default();
        let slow = start(&p, &choose(&first)).recv().unwrap();
        let s = choose(&second);
        assert_eq!((covered(&p, &s), p.now(&s).1), (BLACK, LOADING));
        assert!(!p.looked(slow, &s));
        assert_eq!((covered(&p, &s), p.now(&s).1), (BLACK, LOADING));
        let looked = start(&p, &s);
        finish(&mut p, &s, looked);
        assert_eq!(covered(&p, &s), BLUE);
    }

    /// How long a capture is held up by looking for the picture at
    /// `BENCH_IMAGE`, and how long until it's here, twice: the second time
    /// it's loaded already. `BENCH_HOLD=1` does it there and then, as snapr
    /// used to: `cargo test redact_picture_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn redact_picture_timing() {
        let s = choose(Path::new(&std::env::var("BENCH_IMAGE").expect("set BENCH_IMAGE")));
        let hold = std::env::var_os("BENCH_HOLD").is_some();
        let mut p = RedactPicture::default();
        for n in ["first", "again"] {
            let t = std::time::Instant::now();
            let looked = start(&p, &s);
            let held = t.elapsed();
            let looked = looked.recv().unwrap();
            let here = t.elapsed();
            p.looked(looked, &s);
            println!("redact {n}: held {:.3?}, known after {here:.3?}, loaded: {}", if hold { here } else { held }, p.now(&s).0.is_some());
        }
    }
}
