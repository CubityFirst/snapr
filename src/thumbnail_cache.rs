//! Small copies of the pictures on the Recent page, kept on disk so that each
//! screenshot is decoded once, not every time the page opens.
//!
//! They show what people captured, so none outlives its place in the history:
//! `history` and the Recent page say when an entry goes, and `tidy` clears up
//! what they missed (a file deleted in another app, a crash). Each is named
//! after its file's path alone, so one can be deleted once its file is gone,
//! and a replaced file's new copy takes the old one's place.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use image::{DynamicImage, ImageFormat, RgbaImage};

use crate::settings::Settings;

/// The most the folder holds, in bytes. The page's 200 cards take about
/// 14 MB, and fit even if none of them compress.
const LIMIT: u64 = 64 << 20;
/// Pictures with fewer pixels aren't kept: decoding one is about as quick as
/// reading its copy.
const WORTH_KEEPING: u32 = 640 * 480;

/// How often copies have been forgotten. One being made meanwhile may be
/// among them, so it isn't kept. Held while the folder changes.
static FORGOTTEN: Mutex<u64> = Mutex::new(0);

/// Where the copies are kept: snapr's cache folder, or for a copy of snapr
/// with a config folder of its own, in there.
fn folder() -> Option<PathBuf> {
    if std::env::var_os("SNAPR_CONFIG_DIR").is_some() {
        return Some(Settings::config_dir()?.join("thumbnails"));
    }
    // Tests leave the user's own alone.
    if cfg!(test) {
        return None;
    }
    Some(dirs::cache_dir()?.join("snapr").join("thumbnails"))
}

/// Deletes `path`'s copy, if there is one.
pub fn forget(path: &Path) {
    if let Some(dir) = folder() {
        let mut forgotten = FORGOTTEN.lock().unwrap();
        *forgotten += 1;
        let _ = std::fs::remove_file(dir.join(name(path)));
    }
}

/// Deletes every copy, and their folder.
pub fn forget_all() {
    if let Some(dir) = folder() {
        let mut forgotten = FORGOTTEN.lock().unwrap();
        *forgotten += 1;
        for file in files(&dir) {
            let _ = std::fs::remove_file(file.path());
        }
        let _ = std::fs::remove_dir(dir);
    }
}

/// For `Cache::keep`, from before the picture is decoded.
pub fn forgotten() -> u64 {
    *FORGOTTEN.lock().unwrap()
}

fn name(path: &Path) -> String {
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    format!("{:016x}.png", h.finish())
}

/// The copies in `dir`, and any left half-written: nothing else, in case the
/// folder was already someone's.
fn files(dir: &Path) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|f| {
        let name = f.file_name();
        let name = name.to_string_lossy();
        name.strip_suffix(".tmp").unwrap_or(&name).strip_suffix(".png").is_some_and(|n| {
            n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit())
        })
    })
}

/// Which version of a file a copy is of.
#[derive(Clone, Copy, Hash)]
pub struct Stamp(u64, SystemTime);

impl Stamp {
    /// Take it before decoding the file: should it change in between, the
    /// copy is out of date rather than wrong.
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self(meta.len(), meta.modified().ok()?))
    }
}

/// Ends each copy, so a damaged or outdated one isn't used.
fn check(path: &Path, stamp: Stamp, copy: &[u8]) -> [u8; 8] {
    let mut h = DefaultHasher::new();
    (path, stamp, copy).hash(&mut h);
    h.finish().to_le_bytes()
}

pub struct Cache {
    dir: PathBuf,
    /// At least how many bytes are in it.
    size: u64,
    /// Said once that it can't be written.
    complained: bool,
}

impl Cache {
    pub fn open() -> Option<Self> {
        folder().map(Self::at)
    }

    pub fn at(dir: PathBuf) -> Self {
        Self {
            dir,
            size: 0,
            complained: false,
        }
    }

    /// `path`'s small picture and its original size, if there's a good copy.
    pub fn read(&self, path: &Path, stamp: Stamp) -> Option<(RgbaImage, [u32; 2])> {
        let file = std::fs::read(self.dir.join(name(path))).ok()?;
        let (copy, end) = file.split_last_chunk::<8>()?;
        if *end != check(path, stamp, copy) {
            return None;
        }
        let (copy, height) = copy.split_last_chunk::<4>()?;
        let (png, width) = copy.split_last_chunk::<4>()?;
        let picture = image::load_from_memory_with_format(png, ImageFormat::Png).ok()?;
        let full = [u32::from_le_bytes(*width), u32::from_le_bytes(*height)];
        Some((picture.into_rgba8(), full))
    }

    /// Keeps `small`, made from the `full`-sized picture of `path`, unless
    /// any were forgotten `since`.
    pub fn keep(&mut self, path: &Path, stamp: Stamp, small: RgbaImage, full: [u32; 2], since: u64) {
        if full[0].saturating_mul(full[1]) < WORTH_KEEPING {
            return;
        }
        // Without its transparency if it has none: a quicker, smaller file.
        let small = DynamicImage::ImageRgba8(small);
        let small = if small.as_bytes().as_chunks::<4>().0.iter().all(|p| p[3] == 255) {
            small.into_rgb8().into()
        } else {
            small
        };
        let mut copy = Vec::new();
        if small.write_to(&mut Cursor::new(&mut copy), ImageFormat::Png).is_err() {
            return;
        }
        // Still a PNG: what's after the picture is ignored.
        copy.extend(full.iter().flat_map(|v| v.to_le_bytes()));
        copy.extend(check(path, stamp, &copy));

        let forgotten = FORGOTTEN.lock().unwrap();
        if *forgotten != since {
            return;
        }
        self.size += copy.len() as u64;
        if self.size > LIMIT {
            self.size = trim(&self.dir, LIMIT * 3 / 4) + copy.len() as u64;
        }
        if let Err(e) = write(&self.dir, &name(path), &copy)
            && !std::mem::replace(&mut self.complained, true)
        {
            eprintln!("couldn't keep thumbnails in {}: {e}", self.dir.display());
        }
    }

    /// Deletes all but the copies of `paths`, and the oldest of those if
    /// they're over the limit.
    pub fn tidy(&mut self, paths: &[PathBuf]) {
        let _forgotten = FORGOTTEN.lock().unwrap();
        let keep: HashSet<_> = paths.iter().map(|p| std::ffi::OsString::from(name(p))).collect();
        for file in files(&self.dir) {
            if !keep.contains(&file.file_name()) {
                let _ = std::fs::remove_file(file.path());
            }
        }
        self.size = trim(&self.dir, LIMIT);
    }
}

/// Deletes the copies made longest ago until the rest take at most `limit`
/// bytes. Returns how many they take.
fn trim(dir: &Path, limit: u64) -> u64 {
    let mut found: Vec<_> = files(dir)
        .filter_map(|f| f.metadata().ok().map(|m| (m.modified().ok(), m.len(), f.path())))
        .collect();
    found.sort_by_key(|(made, ..)| std::cmp::Reverse(*made));
    let mut size = 0;
    for (_, len, path) in found {
        if size + len <= limit || std::fs::remove_file(path).is_err() {
            size += len;
        }
    }
    size
}

/// Writes a copy beside the old one, then swaps it in. Unlike `atomic::write`
/// it doesn't wait for the disk, which takes longer than making the picture:
/// `check` finds one that a power cut left half-written.
fn write(dir: &Path, name: &str, copy: &[u8]) -> std::io::Result<()> {
    let mut make = std::fs::DirBuilder::new();
    // For this user only, as the screenshots' own folder may be.
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    make.recursive(true).create(dir)?;
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, copy)
        .and_then(|()| std::fs::rename(&tmp, dir.join(name)))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder with a made-up file and its kept copy for each name.
    fn cache_of(folder: &str, names: &[&str]) -> (Cache, Vec<PathBuf>) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(folder);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cache = Cache::at(dir.join("kept"));
        let paths: Vec<_> = names.iter().map(|n| dir.join(n)).collect();
        for path in &paths {
            std::fs::write(path, "made up").unwrap();
            keep(&mut cache, path, 0);
        }
        (cache, paths)
    }

    fn keep(cache: &mut Cache, path: &Path, since: u64) {
        let stamp = Stamp::of(path).unwrap();
        cache.keep(path, stamp, RgbaImage::new(352, 198), [1920, 1080], since);
    }

    fn is_kept(cache: &Cache, path: &Path) -> bool {
        let read = cache.read(path, Stamp::of(path).unwrap()).is_some();
        assert_eq!(read, cache.dir.join(name(path)).exists());
        read
    }

    #[test]
    fn only_listed_files_stay_and_nothing_else_is_touched() {
        let (mut cache, paths) = cache_of("thumbnails-tidy", &["a.png", "b.png", "c.png"]);
        assert!(paths.iter().all(|p| is_kept(&cache, p)));
        // One left half-written, and files that aren't snapr's.
        let half = cache.dir.join(format!("{}.tmp", name(&paths[0])));
        let others = ["notes.txt", "0123.png", "holiday-pictures.png"].map(|n| cache.dir.join(n));
        for file in others.iter().chain([&half]) {
            std::fs::write(file, "").unwrap();
        }
        cache.tidy(&paths[1..]);
        assert_eq!([0, 1, 2].map(|i| is_kept(&cache, &paths[i])), [false, true, true]);
        assert!(!half.exists() && others.iter().all(|f| f.exists()));
        cache.tidy(&[]);
        assert_eq!(files(&cache.dir).count(), 0);
    }

    /// Deleted from Recent while it was being decoded: it isn't kept.
    #[test]
    fn one_forgotten_meanwhile_isnt_kept() {
        let (mut cache, paths) = cache_of("thumbnails-forgotten", &["a.png", "b.png"]);
        std::fs::remove_dir_all(&cache.dir).unwrap();
        keep(&mut cache, &paths[0], forgotten() + 1);
        assert!(!is_kept(&cache, &paths[0]));
        keep(&mut cache, &paths[1], forgotten());
        assert!(is_kept(&cache, &paths[1]));
    }

    #[test]
    fn the_folder_has_a_limit() {
        let (mut cache, paths) = cache_of("thumbnails-limit", &["a.png", "b.png", "c.png"]);
        let size = std::fs::metadata(cache.dir.join(name(&paths[0]))).unwrap().len();
        // The oldest goes first.
        for (path, age) in paths.iter().zip([10, 30, 20]) {
            let copy = std::fs::File::options().write(true).open(cache.dir.join(name(path))).unwrap();
            copy.set_modified(SystemTime::now() - std::time::Duration::from_secs(age)).unwrap();
        }
        assert_eq!(trim(&cache.dir, size * 2), size * 2);
        assert_eq!([0, 1, 2].map(|i| is_kept(&cache, &paths[i])), [true, false, true]);

        // Close to the limit, keeping another makes room for it.
        let filler = cache.dir.join(format!("{:016x}.png", 1));
        std::fs::File::create(&filler).unwrap().set_len(LIMIT).unwrap();
        cache.size = LIMIT;
        keep(&mut cache, &paths[1], 0);
        let total: u64 = files(&cache.dir).map(|f| f.metadata().unwrap().len()).sum();
        assert!(!filler.exists() && is_kept(&cache, &paths[1]) && total <= LIMIT);
        assert_eq!(cache.size, total);
    }
}
