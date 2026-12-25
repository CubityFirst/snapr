//! Makes the Recent page's pictures on a thread of their own: the large
//! preview first, then the cards on screen, those that came into view last
//! first. Small ones are read back from `thumbnail_cache` when they can be.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use crate::file_check::Wake;
use crate::thumbnail;
use crate::thumbnail_cache::{self, Cache, Stamp};

/// Largest preview size to decode, in pixels.
pub const LARGE: (u32, u32) = (1920, 1200);
const SMALL: (u32, u32) = (352, 224);

/// A file, and whether it's for the large preview.
pub type Key = (PathBuf, bool);
/// The picture and its original size; none if the file has no picture.
pub type Loaded = (Key, Option<(egui::ColorImage, [u32; 2])>);

#[derive(Default)]
struct Queue {
    wanted: Vec<Key>,
    loading: Vec<Key>,
    done: Vec<Loaded>,
    /// The files whose kept thumbnails stay, when the others are to go.
    tidy: Option<Vec<PathBuf>>,
    closed: bool,
}

impl Queue {
    /// The next file to load and which sizes of it, both at once if both are
    /// wanted: it's decoded once.
    fn next(&mut self) -> Option<(PathBuf, bool, bool)> {
        let first = self.wanted.iter().position(|(_, large)| *large).unwrap_or(0);
        let (path, _) = self.wanted.get(first)?.clone();
        self.loading = self.wanted.extract_if(.., |(p, _)| *p == path).collect();
        let is_wanted = |large| self.loading.iter().any(|(_, l)| *l == large);
        Some((path, is_wanted(true), is_wanted(false)))
    }
}

enum Job {
    Tidy(Vec<PathBuf>),
    /// The file, whether its large and small pictures are wanted, and what
    /// `thumbnail_cache::forgotten` was.
    Load(PathBuf, bool, bool, u64),
}

/// Loads for one Recent page. Dropping it stops it after the file it's on.
#[cfg_attr(test, derive(Default))]
pub struct Loader(Arc<(Mutex<Queue>, Condvar)>);

impl Loader {
    /// `wake` is called when a picture is ready. `ffmpeg` decodes videos
    /// where the OS can't (Linux).
    pub fn new(cache: Option<Cache>, ffmpeg: String, wake: Wake) -> Self {
        let queue = Arc::<(Mutex<Queue>, Condvar)>::default();
        let shared = queue.clone();
        std::thread::Builder::new()
            .name("thumbnails".into())
            .spawn(move || run(&shared, cache, &ffmpeg, &wake))
            .expect("spawn thumbnail thread");
        Self(queue)
    }

    /// Loads these and forgets any others asked for before, apart from those
    /// loading or loaded by now, which it returns.
    pub fn ask(&self, keys: &[Key]) -> Vec<Key> {
        let mut queue = self.0.0.lock().unwrap();
        let q = &mut *queue;
        let new: Vec<_> = keys
            .iter()
            .filter(|k| !q.wanted.contains(k) && !q.loading.contains(k) && !q.done.iter().any(|(d, _)| d == *k))
            .cloned()
            .collect();
        q.wanted.retain(|k| keys.contains(k));
        q.wanted.splice(0..0, new);
        if !q.wanted.is_empty() {
            self.0.1.notify_one();
        }
        q.loading.iter().chain(q.done.iter().map(|(k, _)| k)).cloned().collect()
    }

    /// Deletes the kept thumbnails of all but `paths`, in the background.
    pub fn tidy(&self, paths: Vec<PathBuf>) {
        self.0.0.lock().unwrap().tidy = Some(paths);
        self.0.1.notify_one();
    }

    pub fn done(&self) -> Vec<Loaded> {
        std::mem::take(&mut self.0.0.lock().unwrap().done)
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().closed = true;
        self.0.1.notify_one();
    }
}

fn run((queue, changed): &(Mutex<Queue>, Condvar), mut cache: Option<Cache>, ffmpeg: &str, wake: &Wake) {
    loop {
        let job = {
            let mut q = queue.lock().unwrap();
            loop {
                if q.closed {
                    return;
                }
                if let Some(paths) = q.tidy.take() {
                    break Job::Tidy(paths);
                }
                if let Some((path, large, small)) = q.next() {
                    // Before the page can clear the queue and then the cache.
                    break Job::Load(path, large, small, thumbnail_cache::forgotten());
                }
                q = changed.wait(q).unwrap();
            }
        };
        match job {
            Job::Tidy(paths) => {
                if let Some(cache) = &mut cache {
                    cache.tidy(&paths);
                }
            }
            Job::Load(path, large, small, since) => {
                load(&path, large, small, ffmpeg, &mut cache, since, |large, picture| {
                    let mut q = queue.lock().unwrap();
                    let key = (path.clone(), large);
                    q.loading.retain(|k| *k != key);
                    q.done.push((key, picture));
                    drop(q);
                    wake();
                });
            }
        }
    }
}

/// Gives `done` the pictures of `path` that are wanted, each as soon as it's
/// made.
fn load(
    path: &Path,
    large: bool,
    mut small: bool,
    ffmpeg: &str,
    cache: &mut Option<Cache>,
    since: u64,
    mut done: impl FnMut(bool, Option<(egui::ColorImage, [u32; 2])>),
) {
    let stamp = if small && cache.is_some() { Stamp::of(path) } else { None };
    if let (Some(cache), Some(stamp)) = (&cache, stamp)
        && let Some((picture, full)) = cache.read(path, stamp)
    {
        // Stands in for the large one meanwhile.
        done(false, Some((thumbnail::rgba_to_egui(&picture), full)));
        small = false;
    }
    if !large && !small {
        return;
    }
    let picture = thumbnail::picture(path, ffmpeg);
    let full = picture.as_ref().map_or([0; 2], |p| [p.width(), p.height()]);
    let shrunk = |max| picture.as_ref().map(|p| thumbnail::shrink(p, max));
    if large {
        done(true, shrunk(LARGE).map(|p| (thumbnail::rgba_to_egui(&p), full)));
    }
    if small {
        let shrunk = shrunk(SMALL);
        drop(picture);
        done(false, shrunk.as_ref().map(|p| (thumbnail::rgba_to_egui(p), full)));
        // Kept once it's on screen, so a slow or full disk holds up nothing.
        if let (Some(cache), Some(stamp), Some(shrunk)) = (cache, stamp, shrunk) {
            cache.keep(path, stamp, shrunk, full, since);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgba, RgbaImage};

    type Picture = Option<(egui::ColorImage, [u32; 2])>;

    fn folder(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A busy picture, see-through in places if `alpha`.
    fn busy(w: u32, h: u32, alpha: bool) -> RgbaImage {
        let mut rng = fastrand::Rng::with_seed(u64::from(w));
        RgbaImage::from_fn(w, h, |x, y| {
            let a = if alpha { (x / 3 + y) as u8 } else { 255 };
            Rgba([(x / 5) as u8, rng.u8(..), (x ^ y) as u8, a])
        })
    }

    /// The small picture, as the page gets it.
    fn small(path: &Path, cache: &mut Option<Cache>) -> Picture {
        let mut got = Vec::new();
        load(path, false, true, "", cache, 0, |large, picture| got.push((large, picture)));
        let (large, picture) = got.pop().unwrap();
        assert!(!large && got.is_empty());
        picture
    }

    /// The first time, and again from the kept copy, a card's picture is
    /// what making it from the file each time gave.
    #[test]
    fn a_kept_picture_is_the_one_made_from_the_file() {
        let dir = folder("thumbnail-same");
        let moving = std::fs::File::create(dir.join("moving.gif")).unwrap();
        image::codecs::gif::GifEncoder::new(moving)
            .encode_frames([false, true].map(|a| image::Frame::new(busy(800, 600, a))))
            .unwrap();
        busy(1920, 1080, false).save(dir.join("opaque.png")).unwrap();
        busy(1201, 1999, true).save(dir.join("clear.png")).unwrap();
        busy(3000, 300, true).save(dir.join("wide.webp")).unwrap();
        busy(300, 1100, false).save(dir.join("tall.bmp")).unwrap();
        let picture = DynamicImage::from(busy(1000, 900, true));
        picture.to_rgb8().save(dir.join("photo.jpg")).unwrap();
        picture.to_rgba16().save(dir.join("deep.png")).unwrap();
        picture.to_luma8().save(dir.join("grey.png")).unwrap();
        // Too small to be worth keeping.
        busy(200, 100, true).save(dir.join("tiny.png")).unwrap();

        let kept = dir.join("kept");
        let mut cache = Some(Cache::at(kept.clone()));
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).collect();
        assert_eq!(files.len(), 9);
        for path in &files {
            let made = Some(thumbnail::to_egui(image::open(path).unwrap(), SMALL));
            assert!(small(path, &mut cache) == made, "{path:?}, made");
            assert!(small(path, &mut cache) == made, "{path:?}, kept");
            let is_kept = cache.as_ref().unwrap().read(path, Stamp::of(path).unwrap()).is_some();
            assert_eq!(is_kept, !path.ends_with("tiny.png"), "{path:?}");
        }
    }

    #[test]
    fn a_video_needs_its_poster_only_once() {
        let dir = folder("thumbnail-video");
        let path = dir.join("clip.mp4");
        std::fs::write(&path, "made up").unwrap();
        let mut cache = Cache::at(dir.join("kept"));
        let picture = busy(352, 198, false);
        cache.keep(&path, Stamp::of(&path).unwrap(), picture.clone(), [1920, 1080], 0);
        assert!(small(&path, &mut Some(cache)) == Some((thumbnail::rgba_to_egui(&picture), [1920, 1080])));
    }

    /// Damaged, out of date or impossible to write, a kept thumbnail never
    /// hides or changes the picture.
    #[test]
    fn a_bad_copy_is_made_again() {
        let dir = folder("thumbnail-bad");
        let path = dir.join("shot.png");
        let write = |seed_width| {
            let img = busy(seed_width, 900, false);
            img.save(&path).unwrap();
            Some(thumbnail::to_egui(img.into(), SMALL))
        };
        let made = write(1000);
        let kept = dir.join("kept");
        let mut cache = Some(Cache::at(kept.clone()));
        assert!(small(&path, &mut cache) == made);
        let copy = std::fs::read_dir(&kept).unwrap().next().unwrap().unwrap().path();
        let good = std::fs::read(&copy).unwrap();
        let mut flipped = good.clone();
        flipped[good.len() / 2] ^= 1;
        for bad in [&[][..], &good[..5], &good[..good.len() / 2], &flipped, &vec![0; good.len()]] {
            std::fs::write(&copy, bad).unwrap();
            assert!(cache.as_ref().unwrap().read(&path, Stamp::of(&path).unwrap()).is_none());
            assert!(small(&path, &mut cache) == made);
            assert!(std::fs::read(&copy).unwrap() == good, "kept again");
        }

        // Replaced by another picture: its copy takes the old one's place.
        let made = write(1100);
        assert!(small(&path, &mut cache) == made);
        assert!(small(&path, &mut cache) == made);
        assert_eq!(std::fs::read_dir(&kept).unwrap().count(), 1);

        // Nowhere to keep it: there's a file where the folder should be.
        assert!(small(&path, &mut Some(Cache::at(path.clone()))) == made);
        assert!(small(&path, &mut None) == made);

        // No longer a picture, then gone.
        std::fs::write(&path, "made up").unwrap();
        assert!(small(&path, &mut cache).is_none());
        std::fs::remove_file(&path).unwrap();
        assert!(small(&path, &mut cache).is_none());
    }

    #[test]
    fn loads_the_preview_then_the_newest_on_screen() {
        let key = |n: &str, large| (PathBuf::from(n), large);
        let loader = Loader::default();
        let next = || loader.0.0.lock().unwrap().next();
        let finish = || {
            let mut q = loader.0.0.lock().unwrap();
            let loaded = std::mem::take(&mut q.loading);
            q.done.extend(loaded.into_iter().map(|k| (k, None)));
        };
        loader.ask(&[key("b", true), key("a", false), key("b", false), key("c", false)]);
        // Both sizes from one decode.
        assert_eq!(next(), Some(("b".into(), true, true)));
        // Scrolled: a's gone, d and e are new, and b is still loading.
        let screen = [key("b", true), key("b", false), key("c", false), key("d", false), key("e", false)];
        assert_eq!(loader.ask(&screen), [key("b", true), key("b", false)]);
        finish();
        // Loaded but not taken yet: not again.
        assert_eq!(loader.ask(&screen).len(), 2);
        assert_eq!(loader.done().len(), 2);
        assert_eq!(next(), Some(("d".into(), false, true)));
        finish();
        // A click: its preview comes before the other cards.
        loader.ask(&[key("e", false), key("c", false), key("f", true)]);
        assert_eq!(next(), Some(("f".into(), true, false)));
        finish();
        assert_eq!(next().unwrap().0, Path::new("e"));
        finish();
        loader.ask(&[]);
        assert_eq!(next(), None);
    }
}
