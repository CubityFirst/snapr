use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use image::RgbaImage;

use crate::history::{Change, Remote};
use crate::naming::{Context, Naming, Template};
use crate::settings::{Settings, Upload};
use crate::upload::{self, Body, Progress, Target};
use crate::upload_queue::{self, Queue, Queued};

/// An upload destination, ready to use (secret key included).
#[derive(Clone)]
pub struct UploadTarget {
    pub upload: Upload,
    pub target: Target,
    pub key: Template,
}

/// Where screenshots go.
pub struct Config {
    pub naming: Naming,
    pub save_to_folder: bool,
    pub copy_image: bool,
    pub copy_link: bool,
    /// The destination whose link a file gets (copied, shown in its preview
    /// and kept in Recent); empty, or one not uploaded to, for whichever
    /// finishes first.
    pub link_from: String,
    pub uploads: Vec<UploadTarget>,
}

/// What happened to a screenshot, reported back to the app.
#[derive(Debug)]
pub enum Event {
    /// A screenshot was saved, and whether it's going to be uploaded.
    Saved {
        path: PathBuf,
        uploading: bool,
    },
    /// Copied to the clipboard without saving (or a file copied from Recent).
    Copied,
    /// Uploads were started; they're in `Output::transfers` now.
    UploadsStarted,
    /// Uploaded to one destination.
    Uploaded { name: String, url: String },
    /// The link a file gets, from the destination chosen for it, or the
    /// first to finish.
    Linked {
        path: Option<PathBuf>,
        /// The destination's name.
        name: String,
        url: String,
        /// Missing where uploads can't be deleted.
        remote: Option<Remote>,
        /// It was copied to the clipboard.
        copied: bool,
    },
    /// An upload was cancelled (the destination's name).
    Cancelled(String),
    Failed(String),
    /// Every upload of this file has finished, whether it worked or not.
    UploadsFinished {
        path: PathBuf,
        /// The destinations it couldn't be uploaded to (not counting
        /// cancelled uploads), by name.
        failed: Vec<String>,
    },
}

/// An upload in progress, or waiting for its turn.
pub struct Transfer {
    /// The file's name.
    pub file: String,
    /// The destination's name.
    pub destination: String,
    pub progress: Progress,
    /// When it started; not set while it waits.
    pub started: std::sync::OnceLock<Instant>,
    /// For dropped files, how many bytes of them have been uploaded, not
    /// counting those still in progress: a big drop goes a few at a time, so
    /// what's left alone doesn't say how far it's got.
    pub done_before: Option<Arc<std::sync::atomic::AtomicU64>>,
}

/// The uploads in progress and waiting, oldest first.
pub type Transfers = Arc<Mutex<Vec<Arc<Transfer>>>>;

/// How far the uploads in progress have got all together, from 0 to 100;
/// `None` when there aren't any.
pub fn percent_done(transfers: &[Arc<Transfer>]) -> Option<u8> {
    if transfers.is_empty() {
        return None;
    }
    let (sent, total) = transfers.iter().fold((0u64, 0u64), |(s, t), x| {
        let total = x.progress.total.load(Ordering::Relaxed);
        let sent = x.progress.sent.load(Ordering::Relaxed).min(total);
        (s + sent, t + total)
    });
    let done = transfers
        .iter()
        .find_map(|t| t.done_before.as_ref())
        .map_or(0, |d| d.load(Ordering::Relaxed));
    Some(percent(sent + done, total + done))
}

/// How much of `total` has been `sent`, from 0 to 100. Rounded down, so it
/// only says 100 once it's all gone.
pub fn percent(sent: u64, total: u64) -> u8 {
    (sent.min(total) * 100).checked_div(total).unwrap_or(0) as u8
}

/// What's done with an image handed to `Output` to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Save {
    /// A screenshot: saved, copied and uploaded as the settings say.
    Capture,
    /// Uploaded (and saved, if screenshots are), but not copied: it came
    /// from the clipboard.
    Upload,
}

/// What a file uploaded with nothing saved is called in the uploads panel.
const UNSAVED: &str = "Screenshot";

enum Job {
    Save(RgbaImage, Context, Save),
    Configure(Box<Config>),
    /// Copy an existing screenshot file to the clipboard.
    CopyFile(PathBuf),
    /// Upload existing files as they are: at once, or if they were dropped
    /// on the window, a few at a time.
    UploadFiles(Vec<(PathBuf, Context)>, Start),
    CopyImage(RgbaImage),
    CopyText(String),
    /// Upload this, with this extension, without saving it; its link is
    /// copied whatever the settings say, as there's no file to keep it.
    UploadBytes(Vec<u8>, &'static str, Context),
    /// An upload thread finished.
    Uploaded {
        path: Option<PathBuf>,
        name: String,
        /// The destination's id.
        id: String,
        /// Which `upload_all` it was part of.
        batch: u64,
        remote: Option<Remote>,
        result: Result<String, String>,
    },
    Flush(Sender<()>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    Now,
    Queued,
}

pub type Notify = Box<dyn Fn(Event) + Send>;
/// Keeps changes in Recent, all with one write.
pub type Record = Box<dyn Fn(Vec<Change>) + Send>;

/// The longest a change waits to be written to Recent with others that come in
/// meanwhile.
const SHARE_WRITE: Duration = Duration::from_millis(100);

/// Saves, copies and uploads screenshots on a background thread, so the
/// overlay closes immediately; uploads get threads of their own. What it
/// saves and uploads goes in Recent from here too, so the window isn't held up
/// by it, and links that come once snapr is quitting are kept. This thread
/// also owns the clipboard handle, which on Linux must stay alive for the
/// contents to remain pasteable.
pub struct Output {
    tx: Sender<Job>,
    transfers: Transfers,
}

impl Output {
    pub fn spawn(config: Config, record: Record, notify: Notify) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let uploads_tx = tx.clone();
        let transfers = Transfers::default();
        let in_progress = transfers.clone();
        thread::spawn(move || {
            let mut config = config;
            let mut clipboard = None;
            let mut in_flight = 0usize;
            // Uploads still running for each file, and the destinations
            // that failed it so far.
            let mut pending: HashMap<PathBuf, usize> = HashMap::new();
            let mut failures = Failures::default();
            let mut waiting: Vec<Sender<()>> = Vec::new();
            // Each file's uploads, to pick the link it gets.
            let mut batches: HashMap<u64, Batch> = HashMap::new();
            let mut next_batch = 0u64;
            let mut queue = Queue::default();
            let mut drops = 0u64;
            // What's still to go in Recent, since when, and what to report
            // once it's there.
            let mut unsaved: Vec<Change> = Vec::new();
            let mut unsaved_since = Instant::now();
            let mut outbox: Vec<Event> = Vec::new();
            loop {
                queue.run(Instant::now());
                let next = rx.try_recv();
                // Uploads that finished together share a write, as do files
                // sent one at a time from File Explorer. Anything else comes
                // after it, so nothing waits long to be kept.
                let share = matches!(next, Ok(Job::Uploaded { .. } | Job::UploadFiles(..)))
                    && unsaved_since.elapsed() < SHARE_WRITE;
                if !share {
                    if !unsaved.is_empty() {
                        record(std::mem::take(&mut unsaved));
                    }
                    outbox.drain(..).for_each(&notify);
                    // Only now, as snapr quits when it hears.
                    if in_flight == 0 {
                        for w in waiting.drain(..) {
                            let _ = w.send(());
                        }
                    }
                }
                let job = match next {
                    Ok(job) => job,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) if queue.is_waiting() => {
                        match rx.recv_timeout(upload_queue::CHECK_EVERY) {
                            Ok(job) => job,
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => match rx.recv() {
                        Ok(job) => job,
                        Err(_) => break,
                    },
                };
                if outbox.is_empty() {
                    unsaved_since = Instant::now();
                }
                match job {
                    Job::Save(img, mut ctx, how) => {
                        if how == Save::Upload && config.uploads.is_empty() {
                            notify(Event::Failed(NO_DESTINATIONS.into()));
                            continue;
                        }
                        (ctx.width, ctx.height) = img.dimensions();
                        let mut path = None;
                        let uploading = !config.uploads.is_empty();
                        // Encoded once, for the file, the clipboard (on
                        // macOS) and the uploads.
                        let png = std::cell::OnceCell::new();
                        let png_bytes = || png.get_or_init(|| encode_png(&img)).as_deref();
                        if config.save_to_folder {
                            if config.naming.uses_counter() {
                                ctx.counter = next_counter();
                            }
                            // Before picking the name, so it's written as
                            // soon as it's found free (another snapr, a
                            // `--once`, may be saving too).
                            let encoded = png_bytes();
                            match save(&config.naming.path_for(&ctx), encoded) {
                                Ok(p) => {
                                    record(vec![Change::Added(vec![p.clone()])]);
                                    notify(Event::Saved {
                                        path: p.clone(),
                                        uploading,
                                    });
                                    path = Some(p);
                                }
                                Err(e) => notify(Event::Failed(e)),
                            }
                        }
                        if config.copy_image && how == Save::Capture {
                            let encoded = if cfg!(target_os = "macos") { png_bytes() } else { None };
                            if let Err(e) = copy_image(&mut clipboard, &img, encoded) {
                                notify(Event::Failed(e));
                            }
                        }
                        if uploading {
                            let png = png.into_inner().unwrap_or_else(|| encode_png(&img));
                            let Some(png) = png else {
                                notify(Event::Failed(
                                    "couldn't encode the screenshot for uploading".into(),
                                ));
                                if let Some(path) = path {
                                    unsaved.push(Change::Failed(path.clone(), everywhere(&config)));
                                    notify(Event::UploadsFinished {
                                        path,
                                        failed: everywhere(&config),
                                    });
                                }
                                continue;
                            };
                            if let Some(p) = &path {
                                *pending.entry(p.clone()).or_default() += config.uploads.len();
                            }
                            next_batch += 1;
                            let mut batch = Batch::new(&config);
                            // From the clipboard, with no file to keep the
                            // link: copy it, as for text.
                            batch.copy_link |= how == Save::Upload && path.is_none();
                            batches.insert(next_batch, batch);
                            in_flight += upload_all(
                                &config.uploads,
                                ctx,
                                Body::Bytes(Arc::new(png)),
                                "png",
                                UNSAVED,
                                path,
                                (next_batch, &uploads_tx),
                                &in_progress,
                                None,
                            );
                            notify(Event::UploadsStarted);
                        }
                    }
                    Job::UploadBytes(bytes, ext, ctx) => {
                        if config.uploads.is_empty() {
                            notify(Event::Failed(NO_DESTINATIONS.into()));
                            continue;
                        }
                        let title = ctx.title.clone().unwrap_or_else(|| UNSAVED.into());
                        next_batch += 1;
                        batches.insert(
                            next_batch,
                            Batch {
                                copy_link: true,
                                ..Batch::new(&config)
                            },
                        );
                        in_flight += upload_all(
                            &config.uploads,
                            ctx,
                            Body::Bytes(Arc::new(bytes)),
                            ext,
                            &title,
                            None,
                            (next_batch, &uploads_tx),
                            &in_progress,
                            None,
                        );
                        notify(Event::UploadsStarted);
                    }
                    Job::UploadFiles(files, start) => {
                        drops += 1;
                        if start == Start::Queued {
                            unsaved.push(Change::Added(files.iter().map(|(p, _)| p.clone()).collect()));
                        }
                        for (file, ctx) in files {
                            // Failing before any upload starts finishes the
                            // file's uploads, unless an earlier one is still
                            // running: then that one finishes them, and reports
                            // this failure too.
                            let mut fail_early = |why: String, failed: Vec<String>| {
                                outbox.push(Event::Failed(why));
                                if pending.contains_key(&file) {
                                    for name in failed {
                                        failures.failed(&file, name);
                                    }
                                } else {
                                    unsaved.push(Change::Failed(file.clone(), failed.clone()));
                                    outbox.push(Event::UploadsFinished {
                                        path: file.clone(),
                                        failed,
                                    });
                                }
                            };
                            if config.uploads.is_empty() {
                                fail_early(NO_DESTINATIONS.into(), Vec::new());
                                continue;
                            }
                            // Read as it's sent, so big recordings aren't
                            // loaded whole.
                            let body = Body::File(file.clone());
                            let len = match body.len() {
                                Ok(len) => len,
                                Err(e) => {
                                    fail_early(format!("upload failed: {e}"), everywhere(&config));
                                    continue;
                                }
                            };
                            *pending.entry(file.clone()).or_default() += config.uploads.len();
                            let ext = file
                                .extension()
                                .and_then(|e| e.to_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            next_batch += 1;
                            batches.insert(next_batch, Batch::new(&config));
                            in_flight += upload_all(
                                &config.uploads,
                                ctx,
                                body,
                                &ext,
                                UNSAVED,
                                Some(file),
                                (next_batch, &uploads_tx),
                                &in_progress,
                                (start == Start::Queued).then_some((&mut queue, drops, len)),
                            );
                        }
                        outbox.push(Event::UploadsStarted);
                    }
                    Job::Uploaded {
                        path,
                        name,
                        id,
                        batch,
                        remote,
                        result,
                    } => {
                        in_flight -= 1;
                        queue.ended(&id, batch, result.is_ok(), Instant::now());
                        let b = batches.entry(batch).or_insert_with(|| Batch::new(&config));
                        b.left = b.left.saturating_sub(1);
                        let copy_link = b.copy_link;
                        let link = match result {
                            Ok(url) => {
                                // Each destination's latest result counts:
                                // a retry that got there isn't a failure.
                                if let Some(p) = &path {
                                    failures.worked(p, &name);
                                }
                                outbox.push(Event::Uploaded {
                                    name: name.clone(),
                                    url: url.clone(),
                                });
                                b.finished(&id, (name, url, remote))
                            }
                            Err(e) => {
                                if e == upload::CANCELLED {
                                    outbox.push(Event::Cancelled(name));
                                } else {
                                    outbox.push(Event::Failed(format!("upload to {name} failed: {e}")));
                                    if let Some(p) = &path {
                                        failures.failed(p, name);
                                    }
                                }
                                b.failed(&id)
                            }
                        };
                        if b.left == 0 {
                            batches.remove(&batch);
                        }
                        if let Some((name, url, remote)) = link {
                            if let Some(p) = &path {
                                unsaved.push(Change::Linked(p.clone(), Some(url.clone()), remote.clone()));
                            }
                            let copied = copy_link
                                && copy_text(&mut clipboard, &url)
                                    .map_err(|e| outbox.push(Event::Failed(e)))
                                    .is_ok();
                            outbox.push(Event::Linked {
                                path: path.clone(),
                                name,
                                url,
                                remote,
                                copied,
                            });
                        }
                        if let Some(p) = path
                            && let Some(left) = pending.get_mut(&p)
                        {
                            *left -= 1;
                            if *left == 0 {
                                pending.remove(&p);
                                let failed = failures.take(&p);
                                unsaved.push(Change::Failed(p.clone(), failed.clone()));
                                outbox.push(Event::UploadsFinished { path: p, failed });
                            }
                        }
                    }
                    Job::Configure(c) => config = *c,
                    Job::CopyFile(path) => {
                        // A video goes on as the file, as a file manager
                        // copies it, to paste into a folder or a chat.
                        let result = if crate::thumbnail::kind(&path) == crate::thumbnail::Kind::Video {
                            copy_files(&mut clipboard, &path)
                        } else {
                            // Its pixels only, not its metadata or anything
                            // else in the file.
                            image::open(&path)
                                .map_err(|e| format!("couldn't read {}: {e}", path.display()))
                                .and_then(|img| copy_image(&mut clipboard, &img.to_rgba8(), None))
                        };
                        notify(match result {
                            Ok(()) => Event::Copied,
                            Err(e) => Event::Failed(e),
                        });
                    }
                    Job::CopyImage(img) => {
                        notify(match copy_image(&mut clipboard, &img, None) {
                            Ok(()) => Event::Copied,
                            Err(e) => Event::Failed(e),
                        });
                    }
                    Job::CopyText(text) => {
                        notify(match copy_text(&mut clipboard, &text) {
                            Ok(()) => Event::Copied,
                            Err(e) => Event::Failed(e),
                        });
                    }
                    Job::Flush(done) => waiting.push(done),
                }
            }
        });
        Self { tx, transfers }
    }

    /// The uploads in progress, kept up to date.
    pub fn transfers(&self) -> Transfers {
        self.transfers.clone()
    }

    /// Saves, copies and uploads a screenshot, as the settings say.
    pub fn submit(&self, img: RgbaImage, ctx: Context) {
        let _ = self.tx.send(Job::Save(img, ctx, Save::Capture));
    }

    /// Uploads an image from the clipboard, saved first as a screenshot
    /// would be, but not copied back.
    pub fn upload_image(&self, img: RgbaImage, ctx: Context) {
        let _ = self.tx.send(Job::Save(img, ctx, Save::Upload));
    }

    /// Uploads text as a `.txt` file, without saving it (`ctx.title` names
    /// it in the uploads panel), and copies its link.
    pub fn upload_text(&self, text: String, ctx: Context) {
        let _ = self.tx.send(Job::UploadBytes(text.into_bytes(), "txt", ctx));
    }

    pub fn copy_file(&self, path: PathBuf) {
        let _ = self.tx.send(Job::CopyFile(path));
    }

    pub fn upload_file(&self, path: PathBuf, ctx: Context) {
        let _ = self.tx.send(Job::UploadFiles(vec![(path, ctx)], Start::Now));
    }

    /// Adds files dropped together to Recent, and uploads them a few at a
    /// time.
    pub fn upload_dropped(&self, files: Vec<(PathBuf, Context)>) {
        let _ = self.tx.send(Job::UploadFiles(files, Start::Queued));
    }

    pub fn copy_image(&self, img: RgbaImage) {
        let _ = self.tx.send(Job::CopyImage(img));
    }

    pub fn copy_text(&self, text: String) {
        let _ = self.tx.send(Job::CopyText(text));
    }

    pub fn configure(&self, config: Config) {
        let _ = self.tx.send(Job::Configure(Box::new(config)));
    }

    /// Blocks until every submitted screenshot has been handled, uploads included.
    pub fn flush(&self) {
        let (done_tx, done_rx) = mpsc::channel();
        if self.tx.send(Job::Flush(done_tx)).is_ok() {
            let _ = done_rx.recv();
            upload::wait_for_clean_up();
        }
    }
}

pub const NO_DESTINATIONS: &str = "upload failed: no upload destinations are set up and enabled";

/// The destinations each file's uploads failed at, while they run. Only
/// each destination's latest result counts, so a file uploaded again while
/// it's still uploading isn't marked failed somewhere the retry got to.
#[derive(Debug, Default)]
struct Failures(HashMap<PathBuf, Vec<String>>);

impl Failures {
    fn failed(&mut self, path: &Path, name: String) {
        let names = self.0.entry(path.to_owned()).or_default();
        if !names.contains(&name) {
            names.push(name);
        }
    }

    fn worked(&mut self, path: &Path, name: &str) {
        if let Some(names) = self.0.get_mut(path) {
            names.retain(|n| n != name);
        }
    }

    /// The file's failures, once its uploads have all finished.
    fn take(&mut self, path: &Path) -> Vec<String> {
        self.0.remove(path).unwrap_or_default()
    }
}

/// Every destination's name, for an upload that failed before any started.
fn everywhere(config: &Config) -> Vec<String> {
    config.uploads.iter().map(|u| u.upload.name.clone()).collect()
}

/// Uploads `body` to each destination on threads of its own, listed in
/// `transfers` until they're done (as `path`'s file name, or else `unsaved`),
/// reporting back with `Job::Uploaded`. With a `queue`, they start in their
/// turn, as part of the drop with that number, `body` being that many bytes.
/// Returns how many uploads there are.
#[allow(clippy::too_many_arguments)]
fn upload_all(
    uploads: &[UploadTarget],
    ctx: Context,
    body: Body,
    ext: &str,
    unsaved: &str,
    path: Option<PathBuf>,
    (batch, tx): (u64, &Sender<Job>),
    transfers: &Transfers,
    mut queue: Option<(&mut Queue, u64, u64)>,
) -> usize {
    let file = match &path {
        Some(p) => p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        None => format!("{unsaved}.{ext}"),
    };
    // Shared, as every destination gets the same `%i`.
    let ctx = Arc::new(Mutex::new(ctx));
    for u in uploads {
        let transfer = Arc::new(Transfer {
            file: file.clone(),
            destination: u.upload.name.clone(),
            progress: Progress::default(),
            started: Default::default(),
            done_before: queue.as_mut().map(|(q, ..)| q.done()),
        });
        transfers.lock().unwrap().push(transfer.clone());
        let (to, ctx, body, ext, tx, path) = (
            u.clone(),
            ctx.clone(),
            body.clone(),
            ext.to_owned(),
            tx.clone(),
            path.clone(),
        );
        let (this, listed, transfers) = (transfer.clone(), transfer.clone(), transfers.clone());
        let start = move || {
            let send = move |to: UploadTarget, key: String, result: Result<String, String>| {
                if let (Ok(_), Some(done)) = (&result, &listed.done_before) {
                    done.fetch_add(listed.progress.total.load(Ordering::Relaxed), Ordering::Relaxed);
                }
                transfers.lock().unwrap().retain(|t| !Arc::ptr_eq(t, &listed));
                let _ = tx.send(Job::Uploaded {
                    path,
                    remote: to.upload.deletable().then(|| Remote {
                        upload_id: to.upload.id.clone(),
                        key,
                    }),
                    name: to.upload.name,
                    id: to.upload.id,
                    batch,
                    result,
                });
            };
            if this.progress.cancelled() {
                return send(to, String::new(), Err(upload::CANCELLED.into()));
            }
            let key = {
                let mut ctx = ctx.lock().unwrap();
                if to.key.uses_counter() && ctx.counter == 0 {
                    ctx.counter = next_counter();
                }
                to.key.render_key(&ctx, &ext)
            };
            let _ = this.started.set(Instant::now());
            thread::spawn(move || {
                let result = to.upload.put(&to.target, &key, &body, content_type(&ext), true, &this.progress);
                send(to, key, result);
            });
        };
        match &mut queue {
            Some((queue, dropped, len)) => {
                // So the tray's percentage counts it while it waits.
                transfer.progress.total.store(*len, Ordering::Relaxed);
                let upload = Queued {
                    batch,
                    dropped: *dropped,
                    transfer,
                    start: Box::new(start),
                };
                queue.push(&u.upload.id, upload);
            }
            None => start(),
        }
    }
    uploads.len()
}

/// A destination's name, the link it gave, and how to delete what's there.
type Link = (String, String, Option<Remote>);

/// One file's uploads, and which of them gives it its link.
#[derive(Debug, Default)]
struct Batch {
    /// The destination chosen to give the link, while it might still.
    chosen: Option<String>,
    /// A link that came first, kept in case the chosen one fails.
    spare: Option<Link>,
    /// The link's been given.
    done: bool,
    /// Uploads still running.
    left: usize,
    /// Copy the link once it's given.
    copy_link: bool,
}

impl Batch {
    fn new(config: &Config) -> Self {
        let chosen = &config.link_from;
        Self {
            chosen: config
                .uploads
                .iter()
                .any(|u| u.upload.id == *chosen)
                .then(|| chosen.clone()),
            left: config.uploads.len(),
            copy_link: config.copy_link,
            ..Self::default()
        }
    }

    /// Destination `id` uploaded; returns the file's link if this is it.
    fn finished(&mut self, id: &str, link: Link) -> Option<Link> {
        if self.done {
            return None;
        }
        if self.chosen.as_ref().is_none_or(|c| c == id) {
            self.done = true;
            return Some(link);
        }
        self.spare.get_or_insert(link);
        None
    }

    /// Destination `id` failed; if it was the chosen one, the link falls to
    /// one that's finished, or the next to.
    fn failed(&mut self, id: &str) -> Option<Link> {
        if self.done || self.chosen.as_deref() != Some(id) {
            return None;
        }
        self.chosen = None;
        let link = self.spare.take();
        self.done = link.is_some();
        link
    }
}

/// The `Content-Type` for a (lower-case) file extension, so browsers show
/// common files rather than downloading them.
pub fn content_type(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "json" => "application/json",
        "txt" | "log" | "md" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn encode_png(img: &RgbaImage) -> Option<Vec<u8>> {
    // On macOS, room for the worst case (incompressible pixels: each row
    // with its filter byte, plus deflate's and the chunks' few bytes), so
    // the buffer never grows: a large buffer grown by reallocating is kept
    // whole by the allocator once freed, tens of MB a capture (see
    // `macos::without_large_cache`). Pages never written aren't touched
    // there. Elsewhere it would all count against the commit for as long as
    // an upload holds the PNG, so it grows as needed.
    let mut png = if cfg!(target_os = "macos") {
        let raw = img.as_raw().len() + img.height() as usize;
        Vec::with_capacity(raw + raw / 64 + 4096)
    } else {
        Vec::new()
    };
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

/// What a picture can be saved as from a dialog, the first unless the name
/// says otherwise. One filter for them all: macOS adds the ending of the
/// filter that's picked to a name with any other.
const SAVE_AS: [&str; 3] = ["png", "jpg", "jpeg"];

/// Asks where to save a picture, suggesting `name`.
pub fn ask_where_to_save(name: &str) -> Option<PathBuf> {
    let mut path = rfd::FileDialog::new()
        .add_filter("PNG or JPEG image", &SAVE_AS)
        .set_file_name(name)
        .save_file()?;
    if path.extension().is_none() {
        path.set_extension(SAVE_AS[0]);
    }
    Some(path)
}

/// Moves a file to the Recycle Bin or Trash, which can take a while.
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    #[allow(unused_mut)]
    let mut trash = trash::TrashContext::new();
    // Not by way of Finder, the default: macOS asks whether snapr may control
    // it first, and nothing's deleted until that's answered.
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        trash.set_delete_method(DeleteMethod::NsFileManager);
    }
    trash.delete(path).map_err(|e| e.to_string())
}

/// Saves `image` where the user chose, in the format the name asks for. The
/// file is only touched once the picture is encoded: `RgbaImage::save`
/// empties it first, and then can't write a JPEG, which has no transparency.
pub fn save_image(path: &Path, image: &RgbaImage) -> Result<(), String> {
    let format = image::ImageFormat::from_path(path).map_err(|e| e.to_string())?;
    let mut bytes = std::io::Cursor::new(Vec::new());
    if format == image::ImageFormat::Jpeg {
        let on_white = |p: &image::Rgba<u8>| {
            let alpha = p.0[3] as u32;
            image::Rgb([0, 1, 2].map(|i| ((p.0[i] as u32 * alpha + 255 * (255 - alpha)) / 255) as u8))
        };
        let mut rgb = image::RgbImage::new(image.width(), image.height());
        for (to, from) in rgb.pixels_mut().zip(image.pixels()) {
            *to = on_white(from);
        }
        rgb.write_to(&mut bytes, format)
    } else {
        image.write_to(&mut bytes, format)
    }
    .map_err(|e| e.to_string())?;
    crate::atomic::write(path, bytes.into_inner()).map_err(|e| e.to_string())
}

/// Runs a clipboard write in its own autorelease pool on macOS. The output
/// thread runs as long as snapr and has no run loop to drain a pool, so the
/// objects AppKit autoreleases while copying (for an image, its pixels and
/// the pasteboard's encoded copy) would otherwise stay until snapr quits.
fn pooled<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_os = "macos")]
    {
        objc2::rc::autoreleasepool(|_| f())
    }
    #[cfg(not(target_os = "macos"))]
    {
        f()
    }
}

/// The clipboard, opened the first time it's needed.
fn opened(clipboard: &mut Option<arboard::Clipboard>) -> Result<&mut arboard::Clipboard, String> {
    if clipboard.is_none() {
        *clipboard =
            Some(arboard::Clipboard::new().map_err(|e| format!("clipboard unavailable: {e}"))?);
    }
    Ok(clipboard.as_mut().expect("just set"))
}

pub fn copy_text(clipboard: &mut Option<arboard::Clipboard>, text: &str) -> Result<(), String> {
    let clipboard = opened(clipboard)?;
    pooled(|| clipboard.set_text(text))
        .map_err(|e| format!("failed to copy to clipboard: {e}"))?;
    #[cfg(target_os = "linux")]
    crate::clipboard_holder::remember(|| crate::clipboard_holder::Clip::Text(text.to_owned()));
    Ok(())
}

/// Puts the file on the clipboard (`CF_HDROP` on Windows, a file URL on
/// macOS, `text/uri-list` on Linux).
fn copy_files(clipboard: &mut Option<arboard::Clipboard>, path: &Path) -> Result<(), String> {
    let clipboard = opened(clipboard)?;
    pooled(|| clipboard.set().file_list(&[path]))
        .map_err(|e| format!("failed to copy to clipboard: {e}"))?;
    #[cfg(target_os = "linux")]
    crate::clipboard_holder::remember(|| crate::clipboard_holder::Clip::File(path.to_owned()));
    Ok(())
}

/// Writes `png` (the screenshot, encoded; `None` if that failed) to `path`.
fn save(path: &Path, png: Option<&[u8]>) -> Result<PathBuf, String> {
    let fail = |e: &dyn std::fmt::Display| format!("failed to save {}: {e}", path.display());
    let png = png.ok_or_else(|| fail(&"couldn't encode the screenshot"))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| fail(&e))?;
    }
    std::fs::write(path, png).map_err(|e| fail(&e))?;
    Ok(path.to_owned())
}

fn counter_path() -> Option<PathBuf> {
    Some(Settings::config_dir()?.join("counter"))
}

/// The last `%i` value used (0 if none yet).
pub fn peek_counter() -> u64 {
    counter_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

pub fn next_counter() -> u64 {
    let n = peek_counter() + 1;
    if let Some(path) = counter_path()
        && let Err(e) = crate::atomic::write(&path, n.to_string())
    {
        eprintln!("couldn't save counter: {e}");
    }
    n
}

/// Puts the image on the clipboard, as PNG data: `png` if given (the image,
/// already encoded), else encoded here. Not through arboard, which hands
/// AppKit an `NSImage`: AppKit turns that into TIFF in a buffer it grows by
/// reallocating, to 16 MB for a 4K capture, which the allocator keeps once
/// freed (see `macos::without_large_cache`).
#[cfg(target_os = "macos")]
fn copy_image(
    _clipboard: &mut Option<arboard::Clipboard>,
    img: &RgbaImage,
    png: Option<&[u8]>,
) -> Result<(), String> {
    let encoded;
    let png = match png {
        Some(png) => png,
        None => {
            encoded = encode_png(img).ok_or("couldn't encode the image for the clipboard")?;
            &encoded
        }
    };
    pooled(|| crate::macos::copy_png(png))
}

/// Puts the image on the clipboard (`png` is only taken on macOS).
#[cfg(not(target_os = "macos"))]
fn copy_image(
    clipboard: &mut Option<arboard::Clipboard>,
    img: &RgbaImage,
    _png: Option<&[u8]>,
) -> Result<(), String> {
    let clipboard = opened(clipboard)?;
    let data = arboard::ImageData {
        width: img.width() as usize,
        height: img.height() as usize,
        bytes: std::borrow::Cow::Borrowed(img.as_raw()),
    };
    pooled(|| clipboard.set_image(data))
        .map_err(|e| format!("failed to copy to clipboard: {e}"))?;
    #[cfg(target_os = "linux")]
    crate::clipboard_holder::remember(|| crate::clipboard_holder::Clip::Image(img.clone()));
    Ok(())
}

/// Opens a file with its default app.
pub fn open(path: &Path) {
    #[cfg(windows)]
    let result = {
        // Not `cmd /C start`, which would treat `&` etc. in the name (a `%t`
        // window title, say) as command syntax.
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `file` is NUL-terminated and outlives the call; null
        // pointers are allowed for the other strings and the owner window.
        let code = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                std::ptr::null(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        } as isize;
        // Values above 32 mean success.
        if code > 32 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    };
    #[cfg(not(windows))]
    let result = if cfg!(target_os = "macos") {
        launch(std::process::Command::new("open").arg(path))
    } else {
        launch(std::process::Command::new("xdg-open").arg(path))
    };
    if let Err(e) = result {
        eprintln!("couldn't open {}: {e}", path.display());
    }
}

/// Starts a helper (`open`, `xdg-open`, Explorer) and leaves it to run. On
/// Unix something has to wait for it once it exits, or each one stays a
/// zombie for as long as snapr runs; a thread does, as these quit quickly.
fn launch(command: &mut std::process::Command) -> std::io::Result<()> {
    let child = command.spawn()?;
    #[cfg(unix)]
    {
        let mut child = child;
        std::thread::spawn(move || child.wait());
    }
    #[cfg(not(unix))]
    drop(child);
    Ok(())
}

/// Opens a web link in the default browser.
pub fn open_url(url: &str) {
    let result = if cfg!(windows) {
        // Not `cmd /C start`, which would treat `&` in the URL as a separator.
        launch(std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]))
    } else if cfg!(target_os = "macos") {
        launch(std::process::Command::new("open").arg(url))
    } else {
        launch(std::process::Command::new("xdg-open").arg(url))
    };
    if let Err(e) = result {
        eprintln!("couldn't open {url}: {e}");
    }
}

/// Shows a file selected in the system file manager.
pub fn show_in_folder(path: &Path) {
    let result = if cfg!(windows) {
        launch(std::process::Command::new("explorer").arg(format!("/select,{}", path.display())))
    } else if cfg!(target_os = "macos") {
        launch(std::process::Command::new("open").arg("-R").arg(path))
    } else {
        // No portable "select"; open the containing folder.
        launch(std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)))
    };
    if let Err(e) = result {
        eprintln!("couldn't show {}: {e}", path.display());
    }
}

/// Drags files out of a window, as if from Explorer; returns once they're
/// dropped (or the drag is cancelled).
#[cfg(windows)]
pub fn drag_out(window: &winit::window::Window, paths: &[PathBuf]) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, IDropSource};
    use windows::Win32::UI::Shell::{
        BHID_DataObject, ILCreateFromPathW, ILFree, SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
    };
    use windows::core::HSTRING;

    let Some(hwnd) = crate::win32::hwnd(window).map(HWND) else {
        return;
    };
    // SAFETY: COM calls on the event loop's thread, which winit set up for
    // OLE. The shell's data object carries the files (and their drag image),
    // and a null drop source gets the shell's default one. Each ID list is
    // freed once, after the data object no longer needs it.
    unsafe {
        let ids: Vec<_> = paths
            .iter()
            .map(|p| ILCreateFromPathW(&HSTRING::from(p.as_os_str())).cast_const())
            .filter(|id| !id.is_null())
            .collect();
        if ids.is_empty() {
            return;
        }
        let result = SHCreateShellItemArrayFromIDLists(&ids)
            .and_then(|items| items.BindToHandler::<_, IDataObject>(None, &BHID_DataObject))
            .and_then(|data| {
                SHDoDragDrop(
                    Some(hwnd),
                    &data,
                    None::<&IDropSource>,
                    DROPEFFECT_COPY | DROPEFFECT_LINK,
                )
            });
        for id in ids {
            ILFree(Some(id));
        }
        match result {
            Ok(_) => *OWN_DROP.lock().unwrap() = own_window_at_cursor(),
            Err(e) => eprintln!("couldn't drag files out: {}", e.message()),
        }
    }
}

/// The snapr window (by handle) that files dragged out of snapr were just
/// dropped back on. The drop reaches it as an ordinary file drop, once the
/// drag returns.
#[cfg(windows)]
static OWN_DROP: Mutex<Option<isize>> = Mutex::new(None);

/// The top-level window under the cursor, if it's one of snapr's.
#[cfg(windows)]
fn own_window_at_cursor() -> Option<isize> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetCursorPos, GetWindowThreadProcessId, WindowFromPoint,
    };
    // SAFETY: plain Win32 queries with valid out-pointers.
    unsafe {
        let mut p = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut p) == 0 {
            return None;
        }
        let root = GetAncestor(WindowFromPoint(p), GA_ROOT);
        let mut pid = 0;
        GetWindowThreadProcessId(root, &mut pid);
        (!root.is_null() && pid == GetCurrentProcessId()).then_some(root as isize)
    }
}

/// Whether the files just dropped on `window` were dragged there from snapr
/// itself, rather than from outside.
#[cfg(windows)]
pub fn own_drop(window: &winit::window::Window) -> bool {
    let own = OWN_DROP.lock().unwrap().take();
    own.is_some() && own == crate::win32::hwnd(window).map(|h| h as isize)
}

#[cfg(not(windows))]
pub fn drag_out(_window: &winit::window::Window, _paths: &[PathBuf]) {}

#[cfg(not(windows))]
pub fn own_drop(_window: &winit::window::Window) -> bool {
    false
}

/// Opens a folder (created if missing) or file in the system file manager,
/// from a thread: a folder on a network drive that's gone takes 20 seconds
/// to fail. Asked again meanwhile, only the last is opened after it.
pub fn reveal(path: &Path) {
    reveal_with(path, open_folder);
}

fn reveal_with(path: &Path, open: impl FnOnce(&Path) + Send + 'static) {
    static ASKED: LazyLock<Arc<AtomicU64>> = LazyLock::new(Arc::default);
    let path = path.to_owned();
    crate::file_check::in_turn("open folder", crate::file_check::drive(&path), &ASKED, move || {
        if path.extension().is_none() {
            let _ = std::fs::create_dir_all(&path);
        }
        open(&path);
    });
}

fn open_folder(path: &Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    if let Err(e) = launch(std::process::Command::new(program).arg(path)) {
        eprintln!("couldn't open {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Leaves a small file in the Recycle Bin or Trash:
    /// `cargo test moves_a_file_to_the_trash -- --ignored`.
    #[test]
    #[ignore]
    fn moves_a_file_to_the_trash() {
        let file = std::env::temp_dir().join(format!("snapr's trash test {}.txt", fastrand::u32(..)));
        std::fs::write(&file, "made by snapr's tests").unwrap();
        move_to_trash(&file).unwrap();
        assert!(!file.exists());
        assert!(move_to_trash(&file).is_err());
    }

    /// Each format the picture can be named as is written, see-through parts
    /// white where there's no transparency, and a picture that can't be
    /// written leaves whatever had that name alone.
    #[test]
    fn saves_a_picture_as_its_name_says() {
        let dir = std::env::temp_dir().join(format!("snapr-save-image-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&dir).unwrap();
        let picture = RgbaImage::from_fn(16, 16, |x, _| {
            image::Rgba(if x < 8 { [200, 30, 30, 255] } else { [0, 0, 0, 0] })
        });
        for name in ["a.png", "a.jpg", "a.JPEG", "a.webp", "a.bmp", "a.gif"] {
            let path = dir.join(name);
            std::fs::write(&path, "an older file").unwrap();
            save_image(&path, &picture).unwrap_or_else(|e| panic!("{name}: {e}"));
            let saved = image::ImageReader::open(&path).unwrap().with_guessed_format().unwrap();
            assert_eq!(saved.format(), image::ImageFormat::from_path(&path).ok(), "{name}");
            let saved = saved.decode().unwrap().to_rgba8();
            assert_eq!(saved.dimensions(), (16, 16), "{name}");
            assert!(saved.get_pixel(1, 1).0[0] > 150, "{name}");
            if name.to_lowercase().contains(".jp") {
                assert!(saved.get_pixel(14, 8).0[..3].iter().all(|c| *c > 240), "{name}");
            }
        }
        // One pixel too wide for a JPEG.
        let wide = RgbaImage::new(65536, 1);
        for (name, picture) in [("b.jpg", &wide), ("b.txt", &picture)] {
            let path = dir.join(name);
            std::fs::write(&path, "an older file").unwrap();
            assert!(save_image(&path, picture).is_err(), "{name}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "an older file", "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reveal_makes_the_folder_then_opens_it_off_this_thread() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/reveal/new");
        let _ = std::fs::remove_dir_all(&dir);
        let (tx, opened) = mpsc::channel();
        reveal_with(&dir, move |p| {
            tx.send((p.to_owned(), p.is_dir(), thread::current().id())).unwrap();
        });
        let (path, made, by) = opened.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        assert_eq!((path, made), (dir, true));
        assert_ne!(by, thread::current().id());
    }

    /// How long opening a folder in `BENCH_FOLDER` holds up the window, but
    /// for the file manager itself: `cargo test reveal_timing -- --ignored
    /// --nocapture`. `BENCH_HOLD=1` makes it there and then, as snapr did.
    #[test]
    #[ignore]
    fn reveal_timing() {
        let dir = Path::new(&std::env::var("BENCH_FOLDER").expect("set BENCH_FOLDER")).join("mine");
        let (tx, opened) = mpsc::channel();
        let start = Instant::now();
        if std::env::var_os("BENCH_HOLD").is_some() {
            let _ = std::fs::create_dir_all(&dir);
            tx.send(()).unwrap();
        } else {
            reveal_with(&dir, move |_| tx.send(()).unwrap());
        }
        let held = start.elapsed();
        let _ = opened.recv();
        println!("reveal: held {held:.3?}, opened after {:.3?}", start.elapsed());
    }

    fn link(name: &str) -> Link {
        (name.into(), format!("https://{name}/x.png"), None)
    }

    fn batch(chosen: Option<&str>, uploads: usize) -> Batch {
        Batch {
            chosen: chosen.map(String::from),
            left: uploads,
            ..Batch::default()
        }
    }

    #[test]
    fn adds_up_the_uploads_progress() {
        let transfer = |sent: u64, total: u64| {
            let t = Transfer {
                file: "x.png".into(),
                destination: "d".into(),
                progress: Progress::default(),
                started: Default::default(),
                done_before: None,
            };
            t.progress.sent.store(sent, Ordering::Relaxed);
            t.progress.total.store(total, Ordering::Relaxed);
            Arc::new(t)
        };
        assert_eq!(percent_done(&[]), None);
        // Not started yet.
        assert_eq!(percent_done(&[transfer(0, 0)]), Some(0));
        assert_eq!(percent_done(&[transfer(50, 200)]), Some(25));
        assert_eq!(percent_done(&[transfer(100, 100), transfer(0, 300)]), Some(25));
        assert_eq!(percent_done(&[transfer(500, 100)]), Some(100));
        assert_eq!(percent_done(&[transfer(999, 1000)]), Some(99));
    }

    #[test]
    fn a_destination_counts_as_failed_by_its_latest_result() {
        let (a, b) = (Path::new("a.png"), Path::new("b.png"));
        let mut f = Failures::default();
        // The same file uploaded twice at once: R2 fails, then works, and
        // catbox fails both times.
        f.failed(a, "R2".into());
        f.failed(a, "catbox".into());
        f.worked(a, "R2");
        f.failed(a, "catbox".into());
        f.failed(b, "R2".into());
        assert_eq!(f.take(a), ["catbox"]);
        assert!(f.take(a).is_empty());
        assert_eq!(f.take(b), ["R2"]);
    }

    #[test]
    fn the_first_to_finish_gives_the_link_unless_one_is_chosen() {
        let mut b = batch(None, 2);
        assert_eq!(b.finished("b", link("b")).unwrap().0, "b");
        assert!(b.finished("a", link("a")).is_none());

        // The chosen one's link, even when it finishes last.
        let mut b = batch(Some("a"), 2);
        assert!(b.finished("b", link("b")).is_none());
        assert_eq!(b.finished("a", link("a")).unwrap().0, "a");
    }

    #[test]
    fn a_failed_choice_falls_back_to_one_that_worked() {
        // Another finished first: it gives the link when the chosen fails.
        let mut b = batch(Some("a"), 3);
        assert!(b.finished("b", link("b")).is_none());
        assert_eq!(b.failed("a").unwrap().0, "b");
        assert!(b.finished("c", link("c")).is_none());

        // Nothing finished yet: the next to finish gives it.
        let mut b = batch(Some("a"), 2);
        assert!(b.failed("a").is_none());
        assert_eq!(b.finished("b", link("b")).unwrap().0, "b");

        // Another failing changes nothing.
        let mut b = batch(Some("a"), 2);
        assert!(b.failed("b").is_none());
        assert_eq!(b.finished("a", link("a")).unwrap().0, "a");
    }
}
