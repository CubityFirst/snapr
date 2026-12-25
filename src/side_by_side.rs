//! Uploads several files side by side for `snapr upload`, which prints
//! their links in the order they were given. Most of a small file's time
//! goes on waiting for the host, so many can wait together. (Files dropped
//! on the window go through `Output`.)

use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::upload::{CANCELLED, Progress};

/// How many go at the same time, whatever their size. More don't get there
/// any sooner once they fill the connection, and the first link takes longer.
const ANY_SIZE: usize = 4;
/// Beyond those, only as many as have this much to send between them.
const SMALL_BYTES: u64 = 16 * 1024 * 1024;
/// The most they may hold in memory between them, unless one alone holds
/// more.
const MOST_HELD: u64 = 64 * 1024 * 1024;
/// How often to look whether to stop.
const LOOK_EVERY: Duration = Duration::from_millis(50);
/// How often to ask for one that isn't ready yet.
const ASK_EVERY: Duration = Duration::from_millis(5);
/// How long results may wait to be written down together while more uploads
/// are being started.
const GATHER: Duration = Duration::from_millis(100);
/// How long those under way get to end once told to stop. Buckets are done
/// sooner; a Pomf host may still answer with its link.
const LAST_ANSWERS: Duration = Duration::from_secs(2);

/// What sends a file.
type Sending = dyn FnOnce(&Progress) -> Result<String, String> + Send;

/// An upload, ready to go.
pub struct Ready {
    /// Two with the same name never go at the same time, so that the first
    /// given gets it. `None` if they can't clash.
    pub name: Option<String>,
    /// Bytes to send.
    pub len: u64,
    /// Bytes it holds in memory meanwhile.
    pub held: u64,
    /// Sends it; returns its link.
    pub send: Box<Sending>,
}

struct Running {
    place: usize,
    name: Option<String>,
    len: u64,
    held: u64,
    progress: Arc<Progress>,
}

/// How an upload ended, and its place among those given.
pub type Ended = (usize, Result<String, String>);

/// Uploads `count` files, at most `at_once` side by side. `prepare` is called
/// for each in turn, when it may be next to go, and again in a moment if it
/// says `None`. `ended` is told about them as they end, and then `report` in
/// the order given, each as soon as all before it are over.
///
/// Once `stop` says so, those under way are cancelled and no more start;
/// `report` then gets whatever else was uploaded. Returns whether it was
/// stopped.
pub fn run(
    count: usize,
    at_once: usize,
    stop: &dyn Fn() -> bool,
    mut prepare: impl FnMut(usize) -> Result<Option<Ready>, String>,
    mut ended: impl FnMut(&[Ended]),
    mut report: impl FnMut(usize, Result<String, String>),
) -> bool {
    let (tx, rx) = mpsc::channel::<Ended>();
    let mut results: Vec<_> = (0..count).map(|_| None).collect();
    let (mut prepared, mut reported) = (0, 0);
    let mut next: Option<(usize, Ready)> = None;
    let mut running: Vec<Running> = Vec::new();
    let mut new: Vec<Ended> = Vec::new();
    let mut gathered = Instant::now();
    let mut stopped: Option<Instant> = None;
    loop {
        if stopped.is_none() && stop() {
            stopped = Some(Instant::now());
            next = None;
            for r in &running {
                r.progress.cancel.store(true, Ordering::Relaxed);
            }
        }
        let mut not_yet = false;
        if stopped.is_none() && next.is_none() && prepared < count && running.len() < at_once {
            match prepare(prepared) {
                Ok(Some(ready)) => next = Some((prepared, ready)),
                Ok(None) => not_yet = true,
                Err(e) => new.push((prepared, Err(e))),
            }
            prepared += usize::from(!not_yet);
        }
        let start = next.take_if(|(_, ready)| has_room(&running, at_once, ready));
        // Whether another may start straight away.
        let more = stopped.is_none()
            && !not_yet
            && (start.is_some() || (next.is_none() && prepared < count && running.len() < at_once));
        if let Some((place, ready)) = start {
            let progress = Arc::new(Progress::default());
            running.push(Running {
                place,
                name: ready.name,
                len: ready.len,
                held: ready.held,
                progress: progress.clone(),
            });
            let mut over = Over { place, tx: tx.clone(), result: None };
            thread::spawn(move || over.with((ready.send)(&progress)));
        }

        if !more && new.is_empty() && (not_yet || !running.is_empty()) {
            new.extend(rx.recv_timeout(if not_yet { ASK_EVERY } else { LOOK_EVERY }));
        }
        new.extend(rx.try_iter());
        running.retain(|r| !new.iter().any(|(place, _)| *place == r.place));
        let over = match stopped {
            Some(at) => running.is_empty() || at.elapsed() > LAST_ANSWERS,
            None => prepared == count && next.is_none() && running.is_empty(),
        };
        // What can start does so first, as writing them down takes a moment.
        if !new.is_empty() && (over || !more || gathered.elapsed() > GATHER) {
            ended(&new);
            for (place, result) in new.drain(..) {
                results[place] = Some(result);
            }
            while let Some(result) = results.get_mut(reported).and_then(Option::take) {
                if !cancelled(&result) {
                    report(reported, result);
                }
                reported += 1;
            }
            gathered = Instant::now();
        }
        if over {
            break;
        }
    }
    // If it was stopped, those that were waiting for one before them.
    for (place, result) in results.into_iter().enumerate() {
        if let Some(result) = result.filter(|r| !cancelled(r)) {
            report(place, result);
        }
    }
    stopped.is_some()
}

/// Stopped along with the rest, which needs no saying for each.
fn cancelled(result: &Result<String, String>) -> bool {
    result.as_ref().is_err_and(|e| e == CANCELLED)
}

/// Whether `ready` may go beside those `running`.
fn has_room(running: &[Running], at_once: usize, ready: &Ready) -> bool {
    let sending: u64 = running.iter().map(|r| r.len).sum();
    let held: u64 = running.iter().map(|r| r.held).sum();
    let clashes = ready.name.is_some() && running.iter().any(|r| r.name == ready.name);
    running.is_empty()
        || !clashes
            && running.len() < at_once
            && held + ready.held <= MOST_HELD
            && (running.len() < ANY_SIZE || sending + ready.len <= SMALL_BYTES)
}

/// Says how an upload ended, even if its thread panicked.
struct Over {
    place: usize,
    tx: mpsc::Sender<Ended>,
    result: Option<Result<String, String>>,
}

impl Over {
    fn with(&mut self, result: Result<String, String>) {
        self.result = Some(result);
    }
}

impl Drop for Over {
    fn drop(&mut self) {
        let result = self.result.take().unwrap_or_else(|| Err("the upload's thread died".into()));
        let _ = self.tx.send((self.place, result));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    const MB: u64 = 1024 * 1024;

    fn ready(name: &str, len: u64, send: impl FnOnce(&Progress) -> Result<String, String> + Send + 'static) -> Ready {
        Ready { name: Some(name.into()), len, held: len, send: Box::new(send) }
    }

    fn ms(ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }

    /// Waits for something other threads do, however busy the computer is.
    fn until(done: impl Fn() -> bool) {
        let since = Instant::now();
        while !done() && since.elapsed() < Duration::from_secs(20) {
            ms(1);
        }
    }

    /// Runs uploads that each wait for `expected` to have gone at once, and
    /// checks that no more did.
    fn go_at_once(expected: usize, count: usize, at_once: usize, len: u64, held: u64) {
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let prepare = |i: usize| {
            let (now, most) = (now.clone(), most.clone());
            let send = move |_: &Progress| {
                most.fetch_max(now.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
                until(|| most.load(Ordering::Relaxed) >= expected);
                ms(5);
                now.fetch_sub(1, Ordering::Relaxed);
                Ok(String::new())
            };
            Ok(Some(Ready { held, ..ready(&i.to_string(), len, send) }))
        };
        let mut reported = 0;
        run(count, at_once, &|| false, prepare, |_| {}, |_, _| reported += 1);
        assert_eq!(reported, count);
        assert_eq!(most.load(Ordering::Relaxed), expected);
    }

    #[test]
    fn big_files_go_a_few_at_a_time() {
        go_at_once(16, 40, 16, 1000, 1000);
        go_at_once(2, 20, 2, 1000, 1000);
        go_at_once(8, 20, 16, 2 * MB, 2 * MB);
        go_at_once(ANY_SIZE, 10, 16, 10 * MB, 10 * MB);
        go_at_once(2, 5, 16, 1000 * MB, 32 * MB);
        go_at_once(1, 3, 16, 1000 * MB, 256 * MB);
    }

    #[test]
    fn reports_in_order_whichever_is_done_first() {
        let since = Instant::now();
        let over = Arc::new(AtomicUsize::new(0));
        let prepare = |i: usize| match i {
            3 => Err("not a file".into()),
            5 => Ok(Some(ready("5", 1, |_| panic!("made up")))),
            _ if i == 6 && since.elapsed() < Duration::from_millis(50) => Ok(None),
            _ => Ok(Some(ready(&i.to_string(), 1, {
                let over = over.clone();
                move |_| {
                    // The first is the last to end.
                    match i {
                        0 => until(|| over.load(Ordering::Relaxed) == 17),
                        _ => ms(20 - i as u64),
                    }
                    over.fetch_add(1, Ordering::Relaxed);
                    if i == 4 { Err("refused".into()) } else { Ok(i.to_string()) }
                }
            }))),
        };
        let (mut ended, mut reported) = (Vec::new(), Vec::new());
        let stopped = run(
            20,
            16,
            &|| false,
            prepare,
            |e| ended.extend(e.iter().map(|e| e.0)),
            |i, r| reported.push((i, r)),
        );
        assert!(!stopped);
        // Kept safe as they ended, though the first held up the rest.
        assert_ne!(ended[0], 0);
        assert_eq!(ended.len(), 20);
        let expected: Vec<Ended> = (0..20)
            .map(|i| {
                (i, match i {
                    3 => Err("not a file".into()),
                    4 => Err("refused".into()),
                    5 => Err("the upload's thread died".into()),
                    _ => Ok(i.to_string()),
                })
            })
            .collect();
        assert_eq!(reported, expected);
    }

    #[test]
    fn the_first_given_gets_the_name() {
        let taken = Arc::new(Mutex::new(Vec::<String>::new()));
        let prepare = |i: usize| {
            let name = ["a", "b", "a", "a", "c", "b"][i];
            let taken = taken.clone();
            Ok(Some(ready(name, 1, move |_| {
                // As a bucket is asked, and then sent the file: the first
                // takes longest.
                if taken.lock().unwrap().iter().any(|n| n == name) {
                    return Err("taken".into());
                }
                ms(60 - 10 * i as u64);
                taken.lock().unwrap().push(name.into());
                Ok(String::new())
            })))
        };
        let mut worked = Vec::new();
        run(6, 16, &|| false, prepare, |_| {}, |_, r| worked.push(r.is_ok()));
        assert_eq!(worked, [true, true, false, false, true, false]);
    }

    #[test]
    fn stopping_cancels_the_rest_and_reports_what_is_done() {
        let stop = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicUsize::new(0));
        let prepare = |i: usize| {
            let (stop, started) = (stop.clone(), started.clone());
            Ok(Some(ready(&i.to_string(), 1, move |p| {
                started.fetch_add(1, Ordering::Relaxed);
                match i {
                    1 => return Ok("done".into()),
                    // Never notices.
                    2 => ms(60_000),
                    // Once there's one in place of the one that was done.
                    3 => {
                        until(|| started.load(Ordering::Relaxed) == 5);
                        stop.store(true, Ordering::Relaxed);
                    }
                    _ => {}
                }
                while !p.cancelled() {
                    ms(1);
                }
                Err(CANCELLED.into())
            })))
        };
        let (mut ended, mut reported) = (Vec::new(), Vec::new());
        let since = Instant::now();
        let stop = || stop.load(Ordering::Relaxed);
        assert!(run(50, 4, &stop, prepare, |e| ended.extend(e.to_vec()), |i, r| reported.push((i, r))));
        assert!(since.elapsed() < Duration::from_secs(20));
        assert_eq!(reported, [(1, Ok("done".into()))]);
        assert_eq!(ended.iter().filter(|e| e.1.is_ok()).count(), 1);
        assert_eq!(started.load(Ordering::Relaxed), 5);
    }
}
