//! Dropped files waiting for their turn to upload. Sent all at once, a big
//! drop fills memory with their contents and gives each so little of the
//! connection that no link comes for a long time, so only a few go at a time
//! to each destination. Screenshots, recordings and the clipboard aren't
//! queued.
//!
//! Each destination has a line of its own, so one that's stuck doesn't hold
//! up files going elsewhere. Nor does it keep its own line waiting for long:
//! see `Line::room`.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::output::Transfer;

/// How many files go to a destination at the same time, whatever their size.
const AT_ONCE: usize = 4;
/// Small files spend most of their time waiting for the host, not sending.
/// So for each that's done within `QUICK`, one more may go at the same time,
/// up to `MOST_EXTRA`, while what's being sent stays under `EXTRA_BYTES`.
const QUICK: Duration = Duration::from_secs(3);
const MOST_EXTRA: usize = 60;
const EXTRA_BYTES: u64 = 16 * 1024 * 1024;
/// An upload that hasn't sent anything for this long is stuck.
const STUCK: Duration = Duration::from_secs(10);
/// How often to look for stuck and cancelled uploads while files wait.
pub const CHECK_EVERY: Duration = Duration::from_millis(250);

/// A file's upload to one destination.
pub struct Queued {
    /// Which file it is (see `output::Batch`).
    pub batch: u64,
    /// Which drop the file was part of.
    pub dropped: u64,
    pub transfer: Arc<Transfer>,
    /// Starts it, or if it's been cancelled, says so.
    pub start: Box<dyn FnOnce() + Send>,
}

/// The queued uploads, by destination.
#[derive(Default)]
pub struct Queue {
    lines: HashMap<String, Line>,
    /// See `Transfer::done_before`.
    done: Arc<AtomicU64>,
}

#[derive(Default)]
struct Line {
    waiting: VecDeque<Queued>,
    running: Vec<Running>,
    /// How many more than `AT_ONCE` small files may go.
    extra: usize,
    /// The drop the last file to start was part of.
    last_drop: u64,
}

struct Running {
    batch: u64,
    transfer: Arc<Transfer>,
    since: Instant,
    /// The most it's sent so far (sending something again takes it back),
    /// and when it got there.
    sent: u64,
    moved: Instant,
}

impl Queue {
    /// Where to count what's been uploaded, for `Transfer::done_before`.
    pub fn done(&mut self) -> Arc<AtomicU64> {
        if self.lines.is_empty() {
            self.done = Arc::default();
        }
        self.done.clone()
    }

    /// Adds an upload to the `destination`'s line. It starts at the next
    /// `run`, if there's room.
    pub fn push(&mut self, destination: &str, upload: Queued) {
        self.lines.entry(destination.into()).or_default().waiting.push_back(upload);
    }

    /// An upload to `destination` is over.
    pub fn ended(&mut self, destination: &str, batch: u64, worked: bool, now: Instant) {
        let Some(line) = self.lines.get_mut(destination) else { return };
        // Not one of these: not queued, or cancelled before it started.
        let Some(i) = line.running.iter().position(|r| r.batch == batch) else { return };
        let r = line.running.swap_remove(i);
        if now.duration_since(r.since) > QUICK {
            line.extra = line.extra.saturating_sub(1);
        } else if worked {
            line.extra = (line.extra + 1).min(MOST_EXTRA);
        }
    }

    pub fn is_waiting(&self) -> bool {
        self.lines.values().any(|l| !l.waiting.is_empty())
    }

    /// Drops what's been cancelled, and starts what there's room for.
    pub fn run(&mut self, now: Instant) {
        for line in self.lines.values_mut() {
            let cancelled = |q: &Queued| q.transfer.progress.cancel.load(Ordering::Relaxed);
            if line.waiting.iter().any(cancelled) {
                let (gone, left) = line.waiting.drain(..).partition::<VecDeque<_>, _>(cancelled);
                line.waiting = left;
                gone.into_iter().for_each(|q| (q.start)());
            }
            for r in &mut line.running {
                let sent = r.transfer.progress.sent.load(Ordering::Relaxed);
                if sent > r.sent {
                    (r.sent, r.moved) = (sent, now);
                }
            }
            while let Some(i) = line.next()
                && line.room(line.waiting[i].transfer.progress.total.load(Ordering::Relaxed), now)
            {
                let q = line.waiting.remove(i).expect("`next` found it");
                line.last_drop = q.dropped;
                line.running.push(Running {
                    batch: q.batch,
                    transfer: q.transfer,
                    since: now,
                    sent: 0,
                    moved: now,
                });
                (q.start)();
            }
        }
        self.lines.retain(|_, l| !l.waiting.is_empty() || !l.running.is_empty());
    }
}

impl Line {
    /// The next to start. Drops take turns, so a file dropped while a
    /// hundred others upload doesn't wait for all of them.
    fn next(&self) -> Option<usize> {
        let next_drop = self.waiting.iter().position(|q| q.dropped > self.last_drop);
        next_drop.or((!self.waiting.is_empty()).then_some(0))
    }

    /// Whether another upload, of `len` bytes, may start.
    ///
    /// One that's stuck makes room for two more: one for itself, and one
    /// more, so that if they all get stuck, twice as many go each time. A
    /// host that never answers has then been tried with every file within a
    /// minute or so, rather than four of them for each time it's waited for.
    fn room(&self, len: u64, now: Instant) -> bool {
        let stuck = self.running.iter().filter(|r| now.duration_since(r.moved) >= STUCK).count();
        let slots = AT_ONCE + 2 * stuck;
        let sending = || -> u64 {
            let total = |r: &Running| r.transfer.progress.total.load(Ordering::Relaxed);
            self.running.iter().map(total).sum()
        };
        self.running.len() < slots
            || (self.running.len() < slots + self.extra && sending() + len <= EXTRA_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Mutex, mpsc};
    use std::thread;

    use crate::history::Change;
    use crate::naming::{Context, Naming};
    use crate::output::{Config, Event, Output, UploadTarget};
    use crate::settings::Upload;

    const MB: u64 = 1024 * 1024;

    /// A queue whose uploads only say that they've started.
    struct Bench {
        queue: Queue,
        started: mpsc::Receiver<u64>,
        tx: mpsc::Sender<u64>,
        transfers: Vec<Arc<Transfer>>,
        now: Instant,
    }

    impl Bench {
        fn new() -> Self {
            let (tx, started) = mpsc::channel();
            Self {
                queue: Queue::default(),
                started,
                tx,
                transfers: Vec::new(),
                now: Instant::now(),
            }
        }

        /// Files numbered from 0, in the order they're added.
        fn add(&mut self, destination: &str, dropped: u64, files: usize, len: u64) {
            for _ in 0..files {
                let batch = self.transfers.len() as u64;
                let transfer = Arc::new(Transfer {
                    file: String::new(),
                    destination: destination.into(),
                    progress: Default::default(),
                    started: Default::default(),
                    done_before: None,
                });
                transfer.progress.total.store(len, Ordering::Relaxed);
                self.transfers.push(transfer.clone());
                let tx = self.tx.clone();
                let start = Box::new(move || tx.send(batch).unwrap());
                self.queue.push(destination, Queued { batch, dropped, transfer, start });
            }
        }

        /// What starts `after` this long.
        fn run(&mut self, after: Duration) -> Vec<u64> {
            self.now += after;
            self.queue.run(self.now);
            self.started.try_iter().collect()
        }
    }

    const SOON: Duration = Duration::from_millis(100);
    const LATER: Duration = Duration::from_secs(5);

    #[test]
    fn the_next_starts_whatever_became_of_the_one_before() {
        let mut b = Bench::new();
        b.add("a", 1, 10, 100 * MB);
        assert_eq!(b.run(SOON), [0, 1, 2, 3]);
        assert!(b.run(SOON).is_empty());
        for (over, worked) in [(2, true), (0, false)] {
            b.transfers[4].progress.sent.fetch_add(1, Ordering::Relaxed);
            b.queue.ended("a", over, worked, b.now);
            assert_eq!(b.run(SOON).len(), 1);
        }
        // Cancelled while they wait: they say so at once, and take no slot.
        b.transfers[7].progress.cancel.store(true, Ordering::Relaxed);
        b.transfers[9].progress.cancel.store(true, Ordering::Relaxed);
        assert_eq!(b.run(SOON), [7, 9]);
        b.queue.ended("a", 7, false, b.now);
        assert!(b.run(SOON).is_empty());
        b.queue.ended("a", 1, true, b.now);
        assert_eq!(b.run(SOON), [6]);
    }

    #[test]
    fn more_small_files_go_at_once_while_the_host_is_quick() {
        let most = |len: u64| {
            let mut b = Bench::new();
            b.add("a", 1, 1000, len);
            let mut running = b.run(SOON);
            let mut most = running.len();
            while !running.is_empty() {
                running.drain(..).for_each(|f| b.queue.ended("a", f, true, b.now + SOON));
                running = b.run(SOON);
                most = most.max(running.len());
            }
            assert!(!b.queue.is_waiting());
            most
        };
        assert_eq!(most(1000), AT_ONCE + MOST_EXTRA);
        assert_eq!(most(MB), 16); // 16 MB in all
        assert_eq!(most(20 * MB), AT_ONCE);
    }

    #[test]
    fn a_stuck_host_holds_up_no_other_and_its_own_files_not_for_long() {
        let mut b = Bench::new();
        b.add("dead", 1, 1000, 1000);
        b.add("good", 1, 5, 100 * MB);
        assert_eq!(b.run(SOON).len(), 2 * AT_ONCE);
        b.queue.ended("good", 1000, true, b.now);
        assert_eq!(b.run(SOON), [1004]);
        // All tried well before the first has been waited for (two minutes).
        let started = b.now;
        while !b.queue.lines["dead"].waiting.is_empty() {
            b.run(LATER);
        }
        assert!(b.now - started < Duration::from_secs(100), "{:?}", b.now - started);
    }

    #[test]
    fn a_slow_upload_that_moves_is_not_stuck() {
        let mut b = Bench::new();
        b.add("a", 1, 10, 100 * MB);
        b.run(SOON);
        for _ in 0..10 {
            b.transfers.iter().for_each(|t| _ = t.progress.sent.fetch_add(1, Ordering::Relaxed));
            assert!(b.run(LATER).is_empty());
        }
    }

    #[test]
    fn drops_take_turns() {
        let mut b = Bench::new();
        b.add("a", 1, 10, 100 * MB);
        b.run(SOON);
        b.add("a", 2, 2, 100 * MB);
        let mut order = Vec::new();
        for f in 0..4 {
            b.queue.ended("a", f, true, b.now + LATER);
            order.extend(b.run(LATER));
        }
        assert_eq!(order[..4], [10, 4, 11, 5]);
    }

    /// A made-up S3 host on this computer, noting each object it's sent.
    /// What it does goes by the bucket.
    struct Host {
        endpoint: String,
        got: Arc<Mutex<Vec<String>>>,
        /// `held` answers once this is off.
        hold: Arc<AtomicBool>,
    }

    impl Host {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let host = Self {
                endpoint: format!("http://{}", listener.local_addr().unwrap()),
                got: Arc::default(),
                hold: Arc::new(AtomicBool::new(true)),
            };
            let (got, hold) = (host.got.clone(), host.hold.clone());
            thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let (got, hold) = (got.clone(), hold.clone());
                    thread::spawn(move || -> Option<()> {
                        let mut r = BufReader::new(stream);
                        let mut line = String::new();
                        r.read_line(&mut line).ok()?;
                        let path = line.split(' ').nth(1)?.trim_start_matches('/').to_owned();
                        let mut len = 0;
                        loop {
                            line.clear();
                            r.read_line(&mut line).ok()?;
                            let l = line.trim_end().to_ascii_lowercase();
                            if l.is_empty() {
                                break;
                            }
                            if let Some(n) = l.strip_prefix("content-length:") {
                                len = n.trim().parse().ok()?;
                            }
                        }
                        r.read_exact(&mut vec![0; len]).ok()?;
                        got.lock().unwrap().push(path.clone());
                        let mut status = "200 OK";
                        match path.split('/').next()? {
                            "held" => {
                                while hold.load(Ordering::Relaxed) {
                                    thread::sleep(Duration::from_millis(5));
                                }
                            }
                            "flaky" if path.contains('3') => status = "403 Forbidden",
                            _ => {}
                        }
                        write!(r.get_mut(), "HTTP/1.1 {status}\r\nETag: \"e\"\r\nContent-Length: 0\r\n\r\n").ok()
                    });
                }
            });
            host
        }

        fn destination(&self, bucket: &str) -> UploadTarget {
            let upload = Upload {
                id: bucket.into(),
                name: bucket.into(),
                endpoint: self.endpoint.clone(),
                bucket: bucket.into(),
                access_key_id: "made-up".into(),
                public_url: format!("https://{bucket}.example"),
                path_style: true,
                ..Default::default()
            };
            UploadTarget {
                target: upload.target("made-up".into()),
                upload,
                key: "%t".parse().unwrap(),
            }
        }

        fn got(&self) -> usize {
            self.got.lock().unwrap().len()
        }
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed().as_secs() < 20, "{what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    type Recorded = Arc<Mutex<Vec<Change>>>;

    fn output(uploads: Vec<UploadTarget>, link_from: &str) -> (Output, Recorded, mpsc::Receiver<Event>) {
        let config = Config {
            naming: Naming {
                dir: PathBuf::new(),
                subdir: "x".parse().unwrap(),
                name: "x".parse().unwrap(),
            },
            save_to_folder: false,
            copy_image: false,
            copy_link: false,
            link_from: link_from.into(),
            uploads,
        };
        let recorded = Recorded::default();
        let (keep, kept) = (recorded.clone(), recorded.clone());
        let (tx, events) = mpsc::channel();
        let output = Output::spawn(
            config,
            Box::new(move |c| keep.lock().unwrap().extend(c)),
            Box::new(move |e| {
                // Killed at any point after this, snapr still has the link.
                if let Event::Linked { path: Some(p), url, remote, .. } = &e {
                    let linked = Change::Linked(p.clone(), Some(url.clone()), remote.clone());
                    assert!(kept.lock().unwrap().contains(&linked));
                }
                _ = tx.send(e);
            }),
        );
        (output, recorded, events)
    }

    fn files(name: &str, count: usize) -> Vec<PathBuf> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/upload-queue").join(name);
        let file = |i: usize| {
            // The same names again in another folder.
            let path = dir.join(format!("folder {}", i % 2)).join(format!("shot {}.txt", i / 2));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "made up").unwrap();
            path
        };
        (0..count).map(file).collect()
    }

    fn named(path: &Path) -> (PathBuf, Context) {
        let mut ctx = Context::new(chrono::Local::now());
        ctx.title = path.file_stem().map(|s| s.to_string_lossy().into_owned());
        (path.to_owned(), ctx)
    }

    /// What Recent ends up with for each file, whatever order they came in.
    fn kept(recorded: &Recorded) -> BTreeMap<PathBuf, (Option<String>, Vec<String>)> {
        let mut kept = BTreeMap::<_, (_, Vec<_>)>::new();
        for change in recorded.lock().unwrap().iter().cloned() {
            match change {
                Change::Linked(p, link, _) => kept.entry(p).or_default().0 = link,
                Change::Failed(p, failed) => kept.entry(p).or_default().1 = failed,
                Change::Added(_) => {}
            }
        }
        kept.values_mut().for_each(|(_, failed)| failed.sort());
        kept
    }

    #[test]
    fn queued_files_get_the_links_they_would_all_at_once() {
        let host = Host::start();
        let mut paths = files("same", 60);
        paths.extend([paths[7].clone(), paths[8].clone()]); // twice
        let run = |queued: bool| {
            let to = vec![host.destination("good"), host.destination("flaky")];
            let (output, recorded, events) = output(to, "flaky");
            let before = host.got();
            if queued {
                output.upload_dropped(paths.iter().map(|p| named(p)).collect());
            } else {
                for (path, ctx) in paths.iter().map(|p| named(p)) {
                    output.upload_file(path, ctx);
                }
            }
            output.flush();
            assert!(output.transfers().lock().unwrap().is_empty());
            if queued {
                assert_eq!(recorded.lock().unwrap()[0], Change::Added(paths.clone()));
            }
            let mut events: Vec<_> = events
                .try_iter()
                .filter(|e| !matches!(e, Event::UploadsStarted))
                .map(|e| format!("{e:?}"))
                // The same but for the port each connection had.
                .map(|e| if e.starts_with("Failed") { "Failed".into() } else { e })
                .collect();
            events.sort();
            let mut got = host.got.lock().unwrap()[before..].to_vec();
            got.sort();
            // Everything's been kept by the time snapr may quit.
            (kept(&recorded), got, events)
        };
        let (at_once, queued) = (run(false), run(true));
        assert_eq!(queued, at_once);
        assert_eq!(queued.0.len(), 60);
        assert_eq!(queued.1.len(), 124);
        assert!(queued.0.values().any(|(_, failed)| !failed.is_empty()));
    }

    #[test]
    fn a_screenshot_does_not_wait_behind_a_drop() {
        let host = Host::start();
        let (output, _, _events) = output(vec![host.destination("held")], "");
        output.upload_dropped(files("screenshot", 10).iter().map(|p| named(p)).collect());
        until("four files go", || host.got() == 4);
        output.upload_image(image::RgbaImage::new(2, 2), Context::new(chrono::Local::now()));
        until("the screenshot goes", || host.got() == 5);
        // Those waiting count as under way.
        assert_eq!(output.transfers().lock().unwrap().len(), 11);
        host.hold.store(false, Ordering::Relaxed);
        output.flush();
        assert_eq!(host.got(), 11);
        assert!(output.transfers().lock().unwrap().is_empty());
    }

    #[test]
    fn waiting_files_can_be_cancelled_or_deleted() {
        let host = Host::start();
        let (output, recorded, _events) = output(vec![host.destination("held")], "");
        let paths = files("cancel", 8);
        output.upload_dropped(paths.iter().map(|p| named(p)).collect());
        until("four files go", || host.got() == 4);
        std::fs::remove_file(&paths[5]).unwrap();
        let transfers = output.transfers().lock().unwrap().clone();
        transfers[6].progress.cancel.store(true, Ordering::Relaxed);
        until("the cancelled one goes", || output.transfers().lock().unwrap().len() == 7);
        assert!(transfers[6].started.get().is_none());
        host.hold.store(false, Ordering::Relaxed);
        output.flush();
        assert_eq!(host.got(), 6);
        let kept = kept(&recorded);
        assert_eq!(kept[&paths[5]], (None, vec!["held".into()]));
        assert_eq!(kept[&paths[6]], (None, vec![]));
        assert_eq!(kept.values().filter(|(link, _)| link.is_some()).count(), 6);
    }

    #[test]
    fn cancelling_them_all_sends_no_more() {
        let host = Host::start();
        let (output, recorded, events) = output(vec![host.destination("held")], "");
        // Big enough that those running are still being sent.
        let paths = files("cancel-all", 100);
        for p in &paths {
            std::fs::File::create(p).unwrap().set_len(15 * MB).unwrap();
        }
        output.upload_dropped(paths.iter().map(|p| named(p)).collect());
        let transfers = output.transfers();
        until("they go", || transfers.lock().unwrap().iter().any(|t| t.started.get().is_some()));
        transfers.lock().unwrap().iter().for_each(|t| t.progress.cancel.store(true, Ordering::Relaxed));
        host.hold.store(false, Ordering::Relaxed);
        output.flush();
        assert!(output.transfers().lock().unwrap().is_empty());
        let events: Vec<_> = events.try_iter().collect();
        let count = |what: fn(&Event) -> bool| events.iter().filter(|e| what(e)).count();
        let linked = count(|e| matches!(e, Event::Linked { .. }));
        // Any the host had whole by then still count.
        assert!(linked <= AT_ONCE);
        assert_eq!(count(|e| matches!(e, Event::Cancelled(_))), 100 - linked);
        assert_eq!(count(|e| matches!(e, Event::UploadsFinished { failed, .. } if failed.is_empty())), 100);
        assert_eq!(kept(&recorded).values().filter(|(link, _)| link.is_some()).count(), linked);
        std::fs::remove_dir_all(paths[0].ancestors().nth(2).unwrap()).unwrap();
    }
}
