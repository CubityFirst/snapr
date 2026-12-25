//! Looks for files without holding up the window: those on the Recent page,
//! and with the same turns per drive, whatever else snapr needs of a file or
//! folder that may be on one that's gone. A
//! network drive that has gone away can take 20 seconds to say so (or, on
//! Linux, never answer), so each drive's files are looked for on a thread of
//! their own: the others' are found meanwhile.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

/// Called from the background threads when there's something new to show.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// What was found where a file should be.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum File {
    Found {
        len: u64,
        modified: Option<SystemTime>,
    },
    /// Its drive answers, and it isn't there.
    Gone,
    /// There's no telling: its drive doesn't answer, or won't let snapr look.
    Unreachable,
    /// Not looked for yet, but snapr has just saved it.
    Saved,
}

impl File {
    pub fn found(meta: &std::fs::Metadata) -> Self {
        Self::Found {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

/// Checks files for one Recent page. Dropping it stops what it asked for,
/// once the drive answers.
pub struct Checker {
    /// The first check whose results still count. Held by the page alone, so
    /// the threads can also tell when it's closed.
    page: Arc<AtomicU64>,
    wake: Wake,
    /// How many checks there have been.
    checks: u64,
    tx: Sender<(u64, PathBuf, File)>,
    rx: Receiver<(u64, PathBuf, File)>,
    scan: Option<Receiver<Vec<(PathBuf, File)>>>,
}

impl Checker {
    pub fn new(wake: Wake) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            page: Arc::default(),
            wake,
            checks: 0,
            tx,
            rx,
            scan: None,
        }
    }

    /// Looks for `paths`; `results` has what was found so far.
    pub fn check(&mut self, paths: impl Iterator<Item = PathBuf>) {
        self.checks += 1;
        let mut drives = BTreeMap::<PathBuf, Vec<PathBuf>>::new();
        for path in paths {
            drives.entry(drive(&path)).or_default().push(path);
        }
        for (drive, paths) in drives {
            let (number, tx, wake) = (self.checks, self.tx.clone(), self.wake.clone());
            let page = Arc::downgrade(&self.page);
            let look = {
                let drive = drive.clone();
                move || {
                    let mut woken: Option<Instant> = None;
                    look(&drive, paths, |p| std::fs::metadata(p), |path, file| {
                        let open = page.upgrade().is_some_and(|since| since.load(Ordering::Relaxed) <= number)
                            && tx.send((number, path, file)).is_ok();
                        // Not for each file: a wake draws the whole page.
                        if open && woken.is_none_or(|t| t.elapsed() > Duration::from_millis(50)) {
                            wake();
                            woken = Some(Instant::now());
                        }
                        open
                    });
                    wake();
                }
            };
            in_turn("file check", drive, &self.page, look);
        }
    }

    /// Ignores what the checks so far find from now on: a file saved since
    /// may be one they saw was missing.
    pub fn forget_earlier(&mut self) {
        self.page.store(self.checks + 1, Ordering::Relaxed);
    }

    pub fn results(&self) -> impl Iterator<Item = (PathBuf, File)> {
        self.rx
            .try_iter()
            .filter(|(number, ..)| *number >= self.page.load(Ordering::Relaxed))
            .map(|(_, path, file)| (path, file))
    }

    /// Looks for screenshots in `folder` (see `history::scan`).
    pub fn scan(&mut self, folder: &Path, limit: usize) {
        let (tx, rx) = mpsc::channel();
        self.scan = Some(rx);
        let (folder, wake) = (folder.to_owned(), self.wake.clone());
        let page = Arc::downgrade(&self.page);
        in_turn("folder scan", drive(&folder), &self.page, move || {
            let found = crate::history::scan(&folder, limit, &|| page.strong_count() > 0);
            let _ = tx.send(found);
            wake();
        });
    }

    pub fn scanning(&self) -> bool {
        self.scan.is_some()
    }

    pub fn stop_scan(&mut self) {
        self.scan = None;
    }

    /// The scan's screenshots, newest first, once it's done.
    pub fn scanned(&mut self) -> Option<Vec<(PathBuf, File)>> {
        let found = self.scan.as_ref()?.try_recv().ok()?;
        self.scan = None;
        Some(found)
    }
}

/// Looks for one file, on the thread that asks.
pub fn look_for(path: &Path) -> File {
    let mut found = File::Unreachable;
    look(&drive(path), vec![path.to_owned()], |p| std::fs::metadata(p), |_, file| {
        found = file;
        true
    });
    found
}

/// Looks for `paths`, all on `drive`, telling `found` about each until it
/// returns false. Once the drive doesn't answer, the rest aren't tried.
fn look(
    drive: &Path,
    paths: Vec<PathBuf>,
    stat: impl Fn(&Path) -> io::Result<std::fs::Metadata>,
    mut found: impl FnMut(PathBuf, File) -> bool,
) {
    // A relative path is on no drive in particular.
    let answers = || {
        drive.as_os_str().is_empty()
            || match stat(drive) {
                Ok(_) => true,
                Err(e) => e.kind() == ErrorKind::PermissionDenied,
            }
    };
    let (mut answered, mut dead) = (false, false);
    for path in paths {
        let file = if dead {
            File::Unreachable
        } else {
            match stat(&path) {
                Ok(meta) if meta.is_file() => File::found(&meta),
                Ok(_) => File::Gone,
                Err(e) => {
                    let missing = is_missing(&e);
                    // Asked once if files are missing, but again after any
                    // other error: the drive may have gone since.
                    if !(missing && answered) {
                        answered = answers();
                        dead = !answered;
                    }
                    if missing && answered { File::Gone } else { File::Unreachable }
                }
            }
        };
        if !found(path, file) {
            return;
        }
    }
}

/// Whether the error means there's no such file, if its drive is there.
fn is_missing(e: &io::Error) -> bool {
    // ERROR_BAD_NETPATH and ERROR_BAD_NET_NAME: it's the computer or the
    // share that wasn't found, but Rust calls that `NotFound` too.
    if cfg!(windows) && matches!(e.raw_os_error(), Some(53 | 67)) {
        return false;
    }
    matches!(
        e.kind(),
        ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidFilename
    )
}

/// The drive or share `path` is on, going by its name alone: `C:\`,
/// `\\server\share\`, or on Linux and macOS a folder that drives are mounted
/// in, else `/`. Empty for a relative path.
pub fn drive(path: &Path) -> PathBuf {
    if cfg!(windows) {
        return path
            .components()
            .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
            .collect();
    }
    // How many folders below each a drive is.
    for (mounts, depth) in [
        ("/Volumes", 1),
        ("/mnt", 1),
        ("/media", 2),
        ("/run/media", 2),
        ("/run/user", 3),
    ] {
        if let Ok(rest) = path.strip_prefix(mounts) {
            // Never the file itself.
            let folders = rest.components().count().saturating_sub(1);
            return Path::new(mounts)
                .components()
                .chain(rest.components().take(folders.min(depth)))
                .collect();
        }
    }
    path.components()
        .take_while(|c| *c == Component::RootDir)
        .collect()
}

struct Job {
    page: Weak<AtomicU64>,
    run: Box<dyn FnOnce() + Send>,
}

/// The drives being looked at, and what's to be done there next.
static BUSY: Mutex<BTreeMap<(&str, PathBuf), Vec<Job>>> = Mutex::new(BTreeMap::new());

/// Runs `run` on a thread, or once the one already doing the same kind of
/// work on that drive is done. So however often the window is opened while a
/// drive doesn't answer, only one thread waits for it. A page's newer job
/// replaces its waiting one, and those of closed pages are dropped.
pub fn in_turn(work: &'static str, drive: PathBuf, page: &Arc<AtomicU64>, run: impl FnOnce() + Send + 'static) {
    let page = Arc::downgrade(page);
    let mut busy = BUSY.lock().unwrap();
    let key = (work, drive);
    let mut job = Job { page, run: Box::new(run) };
    if let Some(waiting) = busy.get_mut(&key) {
        waiting.retain(|j| j.page.strong_count() > 0 && !j.page.ptr_eq(&job.page));
        waiting.push(job);
        return;
    }
    busy.insert(key.clone(), Vec::new());
    drop(busy);
    std::thread::Builder::new()
        .name(work.into())
        .spawn(move || {
            loop {
                (job.run)();
                let mut busy = BUSY.lock().unwrap();
                let waiting = busy.get_mut(&key).expect("only removed here");
                waiting.retain(|j| j.page.strong_count() > 0);
                if waiting.is_empty() {
                    busy.remove(&key);
                    return;
                }
                job = waiting.remove(0);
            }
        })
        .expect("spawn file check thread");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn folder(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `look` with a drive that gives `error` for any path with "bad" in it,
    /// and how often it was asked for anything.
    fn look_with(drive: &Path, paths: &[PathBuf], error: impl Fn() -> io::Error) -> (Vec<File>, usize) {
        let asked = AtomicUsize::new(0);
        let mut files = Vec::new();
        look(
            drive,
            paths.to_vec(),
            |p| {
                asked.fetch_add(1, Ordering::Relaxed);
                if p.to_string_lossy().contains("bad") { Err(error()) } else { std::fs::metadata(p) }
            },
            |_, file| {
                files.push(file);
                true
            },
        );
        (files, asked.into_inner())
    }

    /// The files that are listed are those that were when each was checked
    /// with `is_file` as the window opened.
    #[test]
    fn finds_the_files_is_file_did() {
        let dir = folder("file-check-found");
        std::fs::write(dir.join("a.png"), "12345").unwrap();
        std::fs::create_dir(dir.join("folder.png")).unwrap();
        let paths = ["a.png", "missing.png", "folder.png", "no/such/folder.png", "a.png/b.png"].map(|n| dir.join(n));
        let (files, _) = look_with(&drive(&dir), &paths, || unreachable!());
        for (path, file) in paths.iter().zip(&files) {
            assert_eq!(matches!(file, File::Found { .. }), path.is_file(), "{path:?}");
            assert_eq!(*file == File::Gone, !path.is_file(), "{path:?}");
        }
        assert_eq!(files[0], File::found(&std::fs::metadata(&paths[0]).unwrap()));
    }

    #[test]
    fn a_dead_drive_is_asked_once_and_loses_nothing() {
        let paths: Vec<PathBuf> = (0..200).map(|i| format!("bad/{i}.png").into()).collect();
        // Rust calls the first two `NotFound`, but only on Windows; there,
        // they're the computer and the share that weren't found.
        for code in [53, 67, 59, 121] {
            let (files, asked) = look_with(Path::new("bad"), &paths, || io::Error::from_raw_os_error(code));
            assert!(files.iter().all(|f| *f == File::Unreachable), "{code}");
            assert_eq!((files.len(), asked), (200, 2), "{code}");
        }
        // A drive letter or mount folder that isn't there any more.
        let (files, asked) = look_with(Path::new("bad"), &paths, || ErrorKind::NotFound.into());
        assert!(files.iter().all(|f| *f == File::Unreachable));
        assert_eq!(asked, 2);
    }

    /// One file that can't be looked at says nothing about the others.
    #[test]
    fn a_file_that_cant_be_looked_at_is_kept() {
        let dir = folder("file-check-denied");
        std::fs::write(dir.join("a.png"), "").unwrap();
        let paths = ["bad.png", "a.png", "missing.png"].map(|n| dir.join(n));
        let (files, _) = look_with(&drive(&dir), &paths, || ErrorKind::PermissionDenied.into());
        assert_eq!(files[0], File::Unreachable);
        assert!(matches!(files[1], File::Found { .. }));
        assert_eq!(files[2], File::Gone);
    }

    #[test]
    fn tells_drives_apart_by_name() {
        let cases: &[(&str, &str)] = if cfg!(windows) {
            &[
                (r"C:\shots\a.png", r"C:\"),
                (r"\\nas\shots\2026\a.png", r"\\nas\shots\"),
                ("a.png", ""),
            ]
        } else {
            &[
                ("/home/me/a.png", "/"),
                ("/Volumes/NAS/shots/a.png", "/Volumes/NAS"),
                ("/mnt/nas/a.png", "/mnt/nas"),
                ("/mnt/a.png", "/mnt"),
                ("/media/me/usb/shots/a.png", "/media/me/usb"),
                ("a.png", ""),
            ]
        };
        for (path, on) in cases {
            assert_eq!(drive(Path::new(path)), Path::new(on), "{path}");
        }
    }

    /// Opening the window again and again while a drive doesn't answer
    /// leaves one thread waiting for it, and only the last page's check runs
    /// afterwards.
    #[test]
    fn a_stuck_drive_holds_one_thread() {
        let drive = PathBuf::from("stuck");
        let (release, stuck) = mpsc::channel::<()>();
        let (done, ran) = mpsc::channel();
        let run = |page: &Arc<AtomicU64>, i: usize, wait: Option<Receiver<()>>| {
            let done = done.clone();
            in_turn("test", drive.clone(), page, move || {
                if let Some(stuck) = wait {
                    stuck.recv().unwrap();
                }
                done.send((i, std::thread::current().id())).unwrap();
            });
        };
        run(&Arc::default(), 0, Some(stuck));
        for i in 1..50 {
            run(&Arc::default(), i, None); // closed at once
        }
        let page = Arc::default();
        run(&page, 50, None);
        run(&page, 51, None);
        // Another drive isn't held up.
        let other = done.clone();
        in_turn("test", "fine".into(), &page, move || other.send((99, std::thread::current().id())).unwrap());
        assert_eq!(ran.recv().unwrap().0, 99);
        release.send(()).unwrap();
        let (first, last) = (ran.recv().unwrap(), ran.recv().unwrap());
        assert_eq!((first.0, last.0), (0, 51));
        assert_eq!(first.1, last.1);
        assert!(ran.recv_timeout(Duration::from_millis(50)).is_err());
    }
}
