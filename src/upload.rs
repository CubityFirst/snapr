//! Uploads to S3-compatible storage (Cloudflare R2, AWS S3, MinIO, Backblaze
//! B2, ...), with requests signed using AWS Signature Version 4.

use std::fmt::Write as _;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

/// Bodies larger than this are sent as a multipart upload.
const MULTIPART_THRESHOLD: u64 = 16 * 1024 * 1024;
/// Size of every part but the last: S3 needs at least 5 MiB, and R2 needs
/// all but the last part to be the same size. Bigger for huge files, which
/// would otherwise need more than `MAX_PARTS`.
const PART_SIZE: u64 = 8 * 1024 * 1024;
const MAX_PARTS: u64 = 10_000;
/// The error an upload ends with when it's cancelled.
pub const CANCELLED: &str = "cancelled";
/// The end of the error an upload fails with when it would have replaced
/// an object and wasn't allowed to.
pub const EXISTS: &str = "is already in the bucket";

/// What to upload: bytes in memory, or a file, read a part at a time so
/// big ones aren't loaded whole.
#[derive(Debug, Clone)]
pub enum Body {
    Bytes(Arc<Vec<u8>>),
    File(PathBuf),
}

impl Body {
    pub fn len(&self) -> Result<u64, String> {
        match self {
            Body::Bytes(b) => Ok(b.len() as u64),
            Body::File(p) => std::fs::metadata(p)
                .map(|m| m.len())
                .map_err(|e| format!("couldn't read {}: {e}", p.display())),
        }
    }

    /// `len` bytes from `start`.
    pub(crate) fn read(&self, start: u64, len: u64) -> Result<Vec<u8>, String> {
        match self {
            Body::Bytes(b) => Ok(b[start as usize..(start + len) as usize].to_vec()),
            Body::File(p) => {
                let read = || -> std::io::Result<Vec<u8>> {
                    let mut f = std::fs::File::open(p)?;
                    f.seek(SeekFrom::Start(start))?;
                    let mut buf = vec![0; len as usize];
                    f.read_exact(&mut buf)?;
                    Ok(buf)
                };
                read().map_err(|e| format!("couldn't read {}: {e}", p.display()))
            }
        }
    }
}

/// How far an upload has got; shared with whoever shows it, who can also
/// cancel it.
#[derive(Debug, Default)]
pub struct Progress {
    pub sent: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    /// The connection dropped or the service is busy; it's trying again.
    pub retrying: AtomicBool,
}

impl Progress {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Hands a request body to ureq, counting it into `progress` as it goes.
pub(crate) struct Counting<'a, R> {
    data: R,
    /// Bytes handed over so far.
    pub(crate) sent: usize,
    progress: &'a Progress,
}

impl<'a, R: Read> Counting<'a, R> {
    pub(crate) fn new(data: R, progress: &'a Progress) -> Self {
        Self {
            data,
            sent: 0,
            progress,
        }
    }
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.progress.cancelled() {
            return Err(std::io::Error::other(CANCELLED));
        }
        // Small steps, so the count follows the network rather than
        // jumping by whole buffers.
        let most = buf.len().min(64 * 1024);
        let mut n = 0;
        // Filled up, so a body in several pieces doesn't go out as small packets.
        while n < most {
            match self.data.read(&mut buf[n..most])? {
                0 => break,
                read => n += read,
            }
        }
        self.sent += n;
        self.progress.sent.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}
/// How long an upload keeps trying while it gets nowhere.
pub const PATIENCE: Duration = Duration::from_secs(90);
/// The same for taking a failed upload's parts back out of the bucket, which
/// nobody's waiting for.
const CLEAN_UP_PATIENCE: Duration = Duration::from_secs(600);
/// The pause before the second try; each one after is twice as long, up to
/// `LONGEST_WAIT`.
const FIRST_WAIT: Duration = Duration::from_millis(500);
const LONGEST_WAIT: Duration = Duration::from_secs(5);
/// How long a host may take none of a request's body before it's given up
/// on; as long as it gets to answer.
const STALL: Duration = Duration::from_secs(120);
/// How long a cancel still waits for the answer once a whole object has been
/// sent: most come within this, and then it's simply uploaded, link and all,
/// rather than cancelled but in the bucket.
const LAST_ANSWER: Duration = Duration::from_millis(500);
/// A connection that was already closed fails within this; one to a host that
/// isn't answering takes longer.
const LOST_AT_ONCE: Duration = Duration::from_secs(5);
/// How often a request that's under way looks for a cancel.
const LOOK_EVERY: Duration = Duration::from_millis(50);
/// Parts uploaded at the same time, unless set otherwise.
pub const DEFAULT_CONCURRENCY: u32 = 4;
/// The most parts at once a destination can be set to; each one holds its
/// part in memory while it's sent.
pub const MAX_CONCURRENCY: u32 = 32;

/// Where an upload destination's files go, ready to send.
#[derive(Debug, Clone)]
pub enum Target {
    S3(S3Target),
    Pomf(crate::pomf::PomfTarget),
}

/// Where and how to upload.
#[derive(Debug, Clone)]
pub struct S3Target {
    /// e.g. `https://<account>.r2.cloudflarestorage.com` or `https://s3.eu-west-1.amazonaws.com`.
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    /// `endpoint/bucket/key` rather than `bucket.endpoint/key`.
    pub path_style: bool,
    /// Sign a hash of the body; otherwise it's sent as `UNSIGNED-PAYLOAD`,
    /// which skips hashing it (HTTPS already protects it in transit).
    pub sign_payload: bool,
    /// Parts of a multipart upload sent at the same time.
    pub concurrency: u32,
    /// How long to keep trying when the connection drops or the service is
    /// busy; zero to try once.
    pub patience: Duration,
    /// What sends its uploads' requests if they share connections (see
    /// [`Target::share_connections`]).
    pub shared: Option<ureq::Agent>,
}

impl Target {
    /// Keeps connections open between uploads, for several files sent one
    /// after another or up to `at_once` side by side, instead of making new
    /// ones for each. (Pomf uploads are one request each and still do.)
    pub fn share_connections(&mut self, at_once: usize) {
        if let Target::S3(t) = self {
            // For parts of the biggest object any service takes (50 TB).
            t.shared = Some(agent(at_once + t.parts_at_once(), part_size(50 << 40)));
        }
    }

    /// How much of a file of `len` bytes is in memory while it's sent.
    pub fn held(&self, len: u64) -> u64 {
        match self {
            Target::S3(t) if len > MULTIPART_THRESHOLD => {
                len.min(part_size(len).saturating_mul(t.parts_at_once() as u64))
            }
            _ => len,
        }
    }
}

/// The size of the parts a file of `len` bytes is sent in.
fn part_size(len: u64) -> u64 {
    PART_SIZE.max(len.div_ceil(MAX_PARTS).next_multiple_of(1024 * 1024))
}

/// Sends requests, keeping up to `connections` open between them. `longest`
/// is the size of the biggest.
fn agent(connections: usize, longest: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        // Following one would send the next request as a GET, whose answer
        // (a sign-in page, say) looks like the file was taken.
        .max_redirects(0)
        // Only the waits are limited, not the whole request: a big part
        // on a slow connection can take many minutes to send.
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(120)))
        .timeout_recv_body(Some(Duration::from_secs(120)))
        // Slower than any connection worth waiting for (1 KB/s): this is
        // for a request already given up on, so its thread ends.
        .timeout_send_body(Some(Duration::from_secs(600 + longest / 1024)))
        .max_idle_connections(connections)
        .max_idle_connections_per_host(connections)
        .build()
        .into()
}

/// The parts of a URL the signer needs.
struct Url {
    scheme: String,
    /// Host, with the port if it isn't the scheme's default.
    host: String,
    /// Already-encoded path, starting with `/`.
    path: String,
}

impl S3Target {
    fn url(&self, key: &str) -> Result<Url, String> {
        let (scheme, rest) = self
            .endpoint
            .trim()
            .trim_end_matches('/')
            .split_once("://")
            .ok_or_else(|| format!("endpoint {:?} should start with https://", self.endpoint))?;
        let (host, base_path) = match rest.split_once('/') {
            Some((h, p)) => (h, format!("/{}", p.trim_matches('/'))),
            None => (rest, String::new()),
        };
        if host.is_empty() {
            return Err(format!("endpoint {:?} has no host", self.endpoint));
        }
        let key = encode_path(key);
        let bucket = encode_segment(&self.bucket);
        Ok(if self.path_style {
            Url {
                scheme: scheme.into(),
                host: host.into(),
                path: format!("{base_path}/{bucket}/{key}"),
            }
        } else {
            Url {
                scheme: scheme.into(),
                host: format!("{}.{host}", self.bucket),
                path: format!("{base_path}/{key}"),
            }
        })
    }

    /// The object's URL on the storage endpoint itself.
    pub fn object_url(&self, key: &str) -> Result<String, String> {
        let url = self.url(key)?;
        Ok(format!("{}://{}{}", url.scheme, url.host, url.path))
    }

    fn parts_at_once(&self) -> usize {
        self.concurrency.clamp(1, MAX_CONCURRENCY) as usize
    }

    /// What sends an upload's requests: made for each upload, so its parts
    /// share connections and none are kept once it's over, unless uploads
    /// share them too. `longest` is the size of its biggest request.
    fn client(&self, longest: u64) -> Arc<Client> {
        let shared = self.shared.clone();
        Arc::new(Client {
            target: self.clone(),
            agent: shared.unwrap_or_else(|| agent(self.parts_at_once(), longest)),
            abandoned: Mutex::default(),
        })
    }

    /// Uploads an object, as a multipart upload if it's large, following
    /// along in `progress`. If the connection drops or the service is busy,
    /// it keeps trying for `patience`. Unless `overwrite`, an object already
    /// at `key` is left alone and the upload fails with an error ending in
    /// [`EXISTS`].
    pub fn put_object(
        &self,
        key: &str,
        body: &Body,
        content_type: &str,
        overwrite: bool,
        progress: &Progress,
    ) -> Result<(), String> {
        let len = body.len()?;
        progress.total.store(len, Ordering::Relaxed);
        let url = self.object_url(key)?;
        // This one's wanted, whatever became of one that's cancelled.
        let wanted = || UNWANTED.lock().unwrap().retain(|u| *u != url);
        wanted();
        let part_size = part_size(len);
        let client = self.client(part_size.max(MULTIPART_THRESHOLD));
        let cancelled = || progress.cancelled();
        let result = (|| {
            // Asked first, so a big file isn't sent only to be turned away. A
            // key that may write but not read gets no answer; then the write
            // itself is made conditional, which S3, R2 and MinIO honour.
            let condition: &[(&str, &str)] = if overwrite {
                &[]
            } else {
                match client.exists(key, &cancelled)? {
                    Some(true) => return Err(format!("{key} {EXISTS}")),
                    Some(false) => &[],
                    None => &[("if-none-match", "*")],
                }
            };
            if len > MULTIPART_THRESHOLD {
                return client.put_multipart(key, body, len, content_type, part_size, condition, progress);
            }
            let data = Arc::new(body.read(0, len)?);
            let ask = Ask {
                extra: condition,
                content_type: Some(content_type),
                leaves: Some(Leaves::Object),
                ..Ask::new("PUT", key)
            };
            let mut watch = Watch::new(self.patience, &cancelled, Some(progress));
            watch.counts = true;
            let result = client.finish(&ask, &data, len, &mut watch);
            client.clean_up(key, None);
            result
        })();
        match result {
            Ok(()) => {
                wanted();
                Ok(())
            }
            Err(_) if progress.cancelled() => Err(CANCELLED.into()),
            Err(e) if e == PRECONDITION_FAILED => Err(format!("{key} {EXISTS}")),
            Err(e) => Err(e),
        }
    }

    pub fn delete_object(&self, key: &str) -> Result<(), String> {
        let mut watch = Watch::new(Duration::ZERO, &|| false, None);
        self.client(0)
            .send(&Ask::new("DELETE", key), &Arc::default(), &mut watch)
            .map(drop)
            .map_err(|e| e.error)
    }
}

/// The objects a cancelled upload may still put in the bucket, by URL, to be
/// deleted if it does. Another upload to the same place takes its URL out,
/// when it starts and when it's done: the same file sent twice has the same
/// ETag, so that can't tell them apart.
static UNWANTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// How many clean-ups are running, for [`wait_for_clean_up`].
static CLEANING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// Counts a clean-up while it runs.
struct Cleaning;

impl Cleaning {
    fn start() -> Self {
        *CLEANING.0.lock().unwrap() += 1;
        Self
    }
}

impl Drop for Cleaning {
    fn drop(&mut self) {
        *CLEANING.0.lock().unwrap() -= 1;
        CLEANING.1.notify_all();
    }
}

/// Before quitting: gives failed and cancelled uploads a few seconds to take
/// their parts back out of the bucket.
pub fn wait_for_clean_up() {
    let running = CLEANING.0.lock().unwrap();
    let _ = CLEANING.1.wait_timeout_while(running, Duration::from_secs(5), |n| *n > 0);
}

/// A request to make, apart from its body.
#[derive(Clone, Copy)]
struct Ask<'a> {
    method: &'static str,
    key: &'a str,
    query: &'a [(&'a str, &'a str)],
    /// More headers, with lower-case names.
    extra: &'a [(&'a str, &'a str)],
    content_type: Option<&'a str>,
    leaves: Option<Leaves>,
}

impl<'a> Ask<'a> {
    fn new(method: &'static str, key: &'a str) -> Self {
        Self {
            method,
            key,
            query: &[],
            extra: &[],
            content_type: None,
            leaves: None,
        }
    }
}

/// What a request leaves in the bucket if it works after all, once it's been
/// given up on.
#[derive(Debug, Clone, Copy)]
enum Leaves {
    /// A multipart upload with no parts yet.
    Upload,
    Part,
    Object,
}

/// What a request looks at while it's under way, and what its tries have
/// come to so far.
struct Watch<'a> {
    /// How long to keep trying.
    patience: Duration,
    stop: &'a dyn Fn() -> bool,
    progress: Option<&'a Progress>,
    /// Whether the body is part of what's being uploaded.
    counts: bool,
    /// The most of the body any try has sent, which is what's been counted:
    /// sending it again doesn't take the progress back or over 100%.
    counted: u64,
    tries: u32,
    /// An earlier try was sent whole and got no answer, so it may have
    /// worked.
    unsure: bool,
}

impl<'a> Watch<'a> {
    fn new(patience: Duration, stop: &'a dyn Fn() -> bool, progress: Option<&'a Progress>) -> Self {
        Self {
            patience,
            stop,
            progress,
            counts: false,
            counted: 0,
            tries: 0,
            unsure: false,
        }
    }

    fn sent(&mut self, bytes: u64) {
        let Some(p) = self.progress else { return };
        p.retrying.store(false, Ordering::Relaxed);
        if self.counts && bytes > self.counted {
            p.sent.fetch_add(bytes - self.counted, Ordering::Relaxed);
            self.counted = bytes;
        }
    }

    /// Does `f` until it works, is turned down, or has got nowhere for
    /// `patience`. Time spent sending doesn't count towards that, or a slow
    /// connection that drops would never get a second try.
    fn keep_trying<T>(
        &mut self,
        mut f: impl FnMut(&mut Self) -> Result<T, Failure>,
    ) -> Result<T, String> {
        let mut lost = Duration::ZERO;
        let mut wait = FIRST_WAIT;
        loop {
            let e = match f(self) {
                Ok(v) => {
                    if let Some(p) = self.progress {
                        p.retrying.store(false, Ordering::Relaxed);
                    }
                    return Ok(v);
                }
                Err(e) => e,
            };
            self.tries += 1;
            self.unsure |= e.sent_all && e.status.is_none_or(|s| s >= 500);
            // Some patience is always left after the first try, which may have
            // waited for an answer on a connection that's long gone, or
            // through the computer's sleep.
            lost += e.idle.min(self.patience * 2 / 3);
            if !e.again || lost >= self.patience || (self.stop)() {
                return Err(e.error);
            }
            if let Some(p) = self.progress {
                p.retrying.store(true, Ordering::Relaxed);
            }
            // Not all at the same moment, for a service that's struggling.
            let pause = wait.mul_f64(0.75 + fastrand::f64() / 2.0);
            let until = Instant::now() + pause;
            while Instant::now() < until && !(self.stop)() {
                thread::sleep(LOOK_EVERY.min(until.saturating_duration_since(Instant::now())));
            }
            lost += pause;
            wait = (wait * 2).min(LONGEST_WAIT);
        }
    }
}

/// Why a request didn't work.
#[derive(Debug)]
struct Failure {
    error: String,
    /// The service's answer, if there was one.
    status: Option<u16>,
    /// The connection's or the service's trouble, rather than a refusal.
    again: bool,
    /// The whole request was sent.
    sent_all: bool,
    /// How long nothing had been sent when it failed.
    idle: Duration,
}

impl Failure {
    fn new(error: String, status: Option<u16>, again: bool) -> Self {
        Self {
            error,
            status,
            again,
            sent_all: false,
            idle: Duration::ZERO,
        }
    }

    fn unreachable(host: &str, e: &ureq::Error) -> Self {
        use ureq::Error::*;
        let again = match e {
            // A certificate that isn't trusted comes as invalid data.
            Io(e) => e.kind() != std::io::ErrorKind::InvalidData,
            Timeout(_) | HostNotFound | ConnectionFailed | Protocol(_) => true,
            _ => false,
        };
        Self::new(format!("couldn't reach {host}: {e}"), None, again)
    }
}

/// What a request's thread shares with whoever waits for it.
#[derive(Default)]
struct Sending {
    sent: AtomicU64,
    /// Given up on: send no more of the body.
    stop: AtomicBool,
}

/// A request body, counted as it's sent.
struct Outgoing {
    data: Arc<Vec<u8>>,
    at: usize,
    sending: Arc<Sending>,
}

impl Read for Outgoing {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.sending.stop.load(Ordering::Relaxed) {
            return Err(std::io::Error::other(CANCELLED));
        }
        // Small steps, so the count follows the network rather than
        // jumping by whole buffers.
        let n = buf.len().min(64 * 1024).min(self.data.len() - self.at);
        buf[..n].copy_from_slice(&self.data[self.at..self.at + n]);
        self.at += n;
        self.sending.sent.store(self.at as u64, Ordering::Relaxed);
        Ok(n)
    }
}

type Answer = mpsc::Receiver<Result<Response, Failure>>;

/// Sends one upload's requests, over connections they share.
struct Client {
    target: S3Target,
    agent: ureq::Agent,
    /// Requests given up on by a cancel or a failure, which may still work.
    abandoned: Mutex<Vec<(Leaves, Answer)>>,
}

impl Client {
    /// Whether there's an object at `key`, or `None` if the service won't
    /// say (e.g. to a key that may only write).
    fn exists(&self, key: &str, stop: &dyn Fn() -> bool) -> Result<Option<bool>, String> {
        let mut watch = Watch::new(Duration::ZERO, stop, None);
        let mut ask = || self.send(&Ask::new("HEAD", key), &Arc::default(), &mut watch);
        let r = match ask() {
            // The host may close a connection kept from an earlier file just
            // as it's used again. That's not this file's failure.
            Err(e) if self.target.shared.is_some() && e.again && e.idle < LOST_AT_ONCE => ask(),
            r => r,
        };
        let r = r.map_err(|e| e.error)?;
        Ok(match r.status {
            200..=299 => Some(true),
            404 => Some(false),
            _ => None,
        })
    }

    /// Uploads `body` (`len` bytes) in `part_size` pieces, several at a
    /// time; the `condition` headers go with the request that completes it.
    /// If it fails, the upload is aborted so its parts don't linger (and get
    /// billed) in the bucket.
    #[allow(clippy::too_many_arguments)]
    fn put_multipart(
        self: &Arc<Self>,
        key: &str,
        body: &Body,
        len: u64,
        content_type: &str,
        part_size: u64,
        condition: &[(&str, &str)],
        progress: &Progress,
    ) -> Result<(), String> {
        let patience = self.target.patience;
        let cancelled = || progress.cancelled();
        let create = Ask {
            query: &[("uploads", "")],
            content_type: Some(content_type),
            leaves: Some(Leaves::Upload),
            ..Ask::new("POST", key)
        };
        let created = Watch::new(patience, &cancelled, Some(progress))
            .keep_trying(|w| self.send(&create, &Arc::default(), w));
        let upload_id = match created {
            Ok(r) => xml_tag(&r.body, "UploadId")
                .ok_or("starting multipart upload: no UploadId in the response")?,
            Err(e) => {
                self.clean_up(key, None);
                return Err(e);
            }
        };
        let result = (|| {
            let parts: Vec<(u64, u64)> = (0..len.div_ceil(part_size))
                .map(|i| {
                    let start = i * part_size;
                    (start, part_size.min(len - start))
                })
                .collect();
            let etags = self.upload_parts(key, &upload_id, body, &parts, progress)?;
            let mut parts = String::new();
            for (i, etag) in etags.iter().enumerate() {
                let _ = write!(
                    parts,
                    "<Part><PartNumber>{}</PartNumber><ETag>{etag}</ETag></Part>",
                    i + 1
                );
            }
            let xml = format!("<CompleteMultipartUpload>{parts}</CompleteMultipartUpload>");
            let complete = Ask {
                query: &[("uploadId", &upload_id)],
                extra: condition,
                content_type: Some("application/xml"),
                leaves: Some(Leaves::Object),
                ..Ask::new("POST", key)
            };
            let mut watch = Watch::new(patience, &cancelled, Some(progress));
            self.finish(&complete, &Arc::new(xml.into_bytes()), len, &mut watch)
        })();
        if result.is_err() {
            self.clean_up(key, Some(upload_id));
        }
        result
    }

    /// Sends the request that puts the object (`len` bytes) in the bucket.
    /// If the answer to an earlier try was lost, that one may have done it
    /// already, and this one is turned down: then the bucket is asked.
    fn finish(&self, ask: &Ask, body: &Arc<Vec<u8>>, len: u64, watch: &mut Watch) -> Result<(), String> {
        watch.keep_trying(|w| {
            let e = match self.send(ask, body, w) {
                // A completion can fail after the 200 status has been sent.
                Ok(r) if r.body.contains("<Error>") => {
                    let error = s3_error(&r.body);
                    let again = ["InternalError", "ServiceUnavailable", "SlowDown"]
                        .iter()
                        .any(|c| error.starts_with(c));
                    Failure {
                        sent_all: true,
                        ..Failure::new(error, None, again)
                    }
                }
                Ok(_) => return Ok(()),
                Err(e) => e,
            };
            // Only a completion (or an abort) ends a multipart upload.
            let ended = e.error.contains("NoSuchUpload");
            if !w.unsure || !(ended || e.status == Some(412)) {
                return Err(e);
            }
            let r = self.send(&Ask::new("HEAD", ask.key), &Arc::default(), w)?;
            match r.status {
                200..=299 if r.length.is_none_or(|n| n == len) => Ok(()),
                200..=299 | 404 => Err(e),
                s @ 500.. => Err(Failure::new(e.error, Some(s), true)),
                // It won't say.
                _ if ended => Ok(()),
                _ => Err(e),
            }
        })
    }

    /// Uploads the parts (start, length), up to `concurrency` at a
    /// time, and returns their ETags in order. Stops at the first failure
    /// or a cancel.
    fn upload_parts(
        &self,
        key: &str,
        upload_id: &str,
        body: &Body,
        parts: &[(u64, u64)],
        progress: &Progress,
    ) -> Result<Vec<String>, String> {
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let stop = || failed.load(Ordering::Relaxed) || progress.cancelled();
        let etags: Vec<Mutex<Option<String>>> = parts.iter().map(|_| Mutex::new(None)).collect();
        let error = Mutex::new(None);
        thread::scope(|scope| {
            for _ in 0..self.target.parts_at_once().min(parts.len()) {
                scope.spawn(|| {
                    while !stop() {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&(start, len)) = parts.get(i) else { break };
                        let part = body.read(start, len).and_then(|data| {
                            self.upload_part(key, upload_id, i + 1, &Arc::new(data), progress, &stop)
                        });
                        match part {
                            Ok(etag) => *etags[i].lock().unwrap() = Some(etag),
                            Err(e) => {
                                // Before the others are told to stop, which
                                // is an error for them too.
                                error.lock().unwrap().get_or_insert(e);
                                failed.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                });
            }
        });
        if let Some(e) = error.into_inner().unwrap() {
            return Err(e);
        }
        if progress.cancelled() {
            return Err(CANCELLED.into());
        }
        Ok(etags
            .into_iter()
            .map(|e| e.into_inner().unwrap().expect("every part uploaded"))
            .collect())
    }

    /// Uploads one part; returns its ETag.
    fn upload_part(
        &self,
        key: &str,
        upload_id: &str,
        n: usize,
        chunk: &Arc<Vec<u8>>,
        progress: &Progress,
        stop: &dyn Fn() -> bool,
    ) -> Result<String, String> {
        let n = n.to_string();
        let ask = Ask {
            query: &[("partNumber", &n), ("uploadId", upload_id)],
            leaves: Some(Leaves::Part),
            ..Ask::new("PUT", key)
        };
        let mut watch = Watch::new(self.target.patience, stop, Some(progress));
        watch.counts = true;
        watch
            .keep_trying(|w| self.send(&ask, chunk, w))
            .and_then(|r| r.etag.ok_or_else(|| "no ETag".into()))
            .map_err(|e| format!("part {n}: {e}"))
    }

    /// After a failure or a cancel, takes what was uploaded back out of the
    /// bucket, on a thread of its own: the network may well be down, and
    /// nobody needs to wait for it. Does nothing if there's nothing to do.
    fn clean_up(self: &Arc<Self>, key: &str, upload_id: Option<String>) {
        let abandoned = std::mem::take(&mut *self.abandoned.lock().unwrap());
        if upload_id.is_none() && abandoned.is_empty() {
            return;
        }
        let Ok(url) = self.target.object_url(key) else { return };
        UNWANTED.lock().unwrap().push(url.clone());
        let (client, key, running) = (self.clone(), key.to_string(), Cleaning::start());
        thread::spawn(move || {
            let _running = running;
            let may_land = abandoned.iter().any(|(l, _)| matches!(l, Leaves::Object));
            // Side by side, as either may take a while.
            let was_free = thread::scope(|scope| {
                let free = scope.spawn(|| {
                    may_land && matches!(client.exists(&key, &|| false), Ok(Some(false)))
                });
                if let Some(id) = &upload_id {
                    client.abort(&key, id);
                }
                free.join().unwrap_or(false)
            });
            let mut late_part = false;
            for (leaves, answer) in abandoned {
                let Ok(Ok(r)) = answer.recv() else { continue };
                match leaves {
                    Leaves::Upload => {
                        if let Some(id) = xml_tag(&r.body, "UploadId") {
                            client.abort(&key, &id);
                        }
                    }
                    Leaves::Part => late_part = true,
                    Leaves::Object if r.body.contains("<Error>") => {}
                    // If the name was taken, what had it is already gone, and
                    // people may have its link: better this than nothing. (It
                    // may also have been this upload, only just there.)
                    Leaves::Object if was_free => client.take_back(&key, &url, r.object_etag()),
                    Leaves::Object => eprintln!("{key} was cancelled too late, so it's still there"),
                }
            }
            // One that arrived during the abort can outlive it.
            if let Some(id) = &upload_id
                && late_part
            {
                client.abort(&key, id);
            }
            let mut unwanted = UNWANTED.lock().unwrap();
            if let Some(i) = unwanted.iter().position(|u| *u == url) {
                unwanted.swap_remove(i);
            }
        });
    }

    fn abort(&self, key: &str, upload_id: &str) {
        let ask = Ask {
            query: &[("uploadId", upload_id)],
            ..Ask::new("DELETE", key)
        };
        let result = Watch::new(CLEAN_UP_PATIENCE, &|| false, None)
            .keep_trying(|w| self.send(&ask, &Arc::default(), w));
        if let Err(e) = result
            && !e.contains("NoSuchUpload")
        {
            eprintln!("couldn't abort the upload of {key}: {e}");
        }
    }

    /// Deletes an object that got there although its upload was cancelled,
    /// if `etag`, which that upload was given, shows it's still the one
    /// there. A file left over is a nuisance; deleting a good one is a loss.
    fn take_back(&self, key: &str, url: &str, etag: Option<String>) {
        let result = Watch::new(CLEAN_UP_PATIENCE, &|| false, None).keep_trying(|w| {
            if !UNWANTED.lock().unwrap().iter().any(|u| u == url) {
                return Ok(());
            }
            let there = self.send(&Ask::new("HEAD", key), &Arc::default(), w)?;
            if there.status >= 500 {
                return Err(Failure::new(format!("{} from a HEAD", there.status), Some(there.status), true));
            }
            let ours = there.status == 200 && etag.is_some() && there.object_etag() == etag;
            if !ours {
                return Ok(());
            }
            self.send(&Ask::new("DELETE", key), &Arc::default(), w).map(drop)
        });
        if let Err(e) = result {
            eprintln!("couldn't delete {key}, whose upload was cancelled: {e}");
        }
    }

    /// Sends one request, signed as of now. A `HEAD` comes back whatever its
    /// status, as it has no error body to explain it.
    ///
    /// The request runs on a thread of its own. A blocked socket can't be
    /// woken from another thread on Windows, so when it's told to stop, or
    /// the host takes nothing for `STALL`, this returns and leaves that
    /// thread to end by itself: at once if it's sending, or when the wait
    /// it's in times out. It holds only its connection and its body.
    fn send(&self, ask: &Ask, body: &Arc<Vec<u8>>, watch: &mut Watch) -> Result<Response, Failure> {
        if (watch.stop)() {
            return Err(Failure::new(CANCELLED.into(), None, false));
        }
        let (request, host) = self
            .request(ask, body, watch.tries)
            .map_err(|e| Failure::new(e, None, false))?;
        let sending = Arc::new(Sending::default());
        let (done, answer) = mpsc::channel();
        let (agent, method, len) = (self.agent.clone(), ask.method, body.len() as u64);
        let mut outgoing = Outgoing {
            data: body.clone(),
            at: 0,
            sending: sending.clone(),
        };
        let name = host.clone();
        thread::spawn(move || {
            let request_with = |b: ureq::SendBody| {
                request.body(b).map_err(ureq::Error::from).and_then(|r| agent.run(r))
            };
            let response = match method {
                "DELETE" | "HEAD" => request_with(ureq::SendBody::none()),
                _ if len == 0 => request_with(ureq::SendBody::from_reader(&mut std::io::empty())),
                _ => request_with(ureq::SendBody::from_reader(&mut outgoing)),
            };
            // Before the answer's passed on, and the next part read.
            drop(outgoing);
            let _ = done.send(read_response(response, &name, method));
        });

        let (mut sent, mut moved) = (0, Instant::now());
        let error = loop {
            let answered = answer.recv_timeout(LOOK_EVERY);
            let now = sending.sent.load(Ordering::Relaxed);
            if now > sent {
                (sent, moved) = (now, Instant::now());
                watch.sent(sent);
            }
            match answered {
                Ok(Ok(r)) => return Ok(r),
                Ok(Err(e)) => break e,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Failure::new("the request's thread died".into(), None, false);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if (watch.stop)() {
                sending.stop.store(true, Ordering::Relaxed);
                if matches!(ask.leaves, Some(Leaves::Object))
                    && sent == len
                    && let Ok(Ok(r)) = answer.recv_timeout(LAST_ANSWER)
                {
                    return Ok(r);
                }
                if let Some(leaves) = ask.leaves {
                    self.abandoned.lock().unwrap().push((leaves, answer));
                }
                return Err(Failure::new(CANCELLED.into(), None, false));
            }
            if sent < len && moved.elapsed() > STALL {
                sending.stop.store(true, Ordering::Relaxed);
                break Failure::new(format!("couldn't reach {host}: it stopped taking data"), None, true);
            }
        };
        Err(Failure {
            sent_all: sent == len,
            idle: moved.elapsed(),
            ..error
        })
    }

    /// A signed request, ready for its body, and the host it's for.
    fn request(
        &self,
        ask: &Ask,
        body: &[u8],
        tries: u32,
    ) -> Result<(ureq::http::request::Builder, String), String> {
        let target = &self.target;
        let url = target.url(ask.key)?;
        let query = canonical_query(ask.query);
        let payload_hash = if target.sign_payload {
            hex(&Sha256::digest(body))
        } else {
            "UNSIGNED-PAYLOAD".into()
        };
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let mut headers = vec![
            ("host".to_string(), url.host.clone()),
            ("x-amz-content-sha256".to_string(), payload_hash.clone()),
            ("x-amz-date".to_string(), amz_date.clone()),
        ];
        if let Some(ct) = ask.content_type {
            headers.push(("content-type".to_string(), ct.to_string()));
        }
        headers.extend(ask.extra.iter().map(|&(n, v)| (n.to_string(), v.to_string())));
        headers.sort();
        let auth = authorization(&Request {
            method: ask.method,
            path: &url.path,
            query: &query,
            headers: &headers,
            payload_hash: &payload_hash,
            time: now,
            region: &target.region,
            access_key_id: &target.access_key_id,
            secret_access_key: &target.secret_access_key,
        });

        let mut full_url = format!("{}://{}{}", url.scheme, url.host, url.path);
        if !query.is_empty() {
            full_url = format!("{full_url}?{query}");
        }
        let mut request = ureq::http::Request::builder().method(ask.method).uri(&full_url);
        for (name, value) in headers.iter().filter(|(n, _)| n != "host") {
            request = request.header(name, value);
        }
        request = request.header("authorization", auth);
        if !matches!(ask.method, "DELETE" | "HEAD") {
            // A set length, as S3 doesn't take chunked uploads.
            request = request.header("content-length", body.len());
            // A host that refuses a request without reading its body can
            // look like a lost connection, its answer gone with it. So every
            // second try asks before sending the body.
            if tries % 2 == 1 && !body.is_empty() {
                request = request.header("expect", "100-continue");
            }
        }
        Ok((request, url.host))
    }
}

fn read_response(
    response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    host: &str,
    method: &str,
) -> Result<Response, Failure> {
    let mut response = response.map_err(|e| Failure::unreachable(host, &e))?;
    let status = response.status();
    let header = |name| response.headers().get(name).and_then(|v| v.to_str().ok());
    let etag = header("etag").map(str::to_string);
    let length = header("content-length").and_then(|v| v.parse().ok());
    let location = header("location").map(str::to_string);
    let text = match response.body_mut().read_to_string() {
        Ok(t) => t,
        // What a POST came to is in its answer.
        Err(e) if status.is_success() && method == "POST" => {
            return Err(Failure::unreachable(host, &e));
        }
        Err(_) => String::new(),
    };
    if status.is_success() || method == "HEAD" {
        return Ok(Response {
            status: status.as_u16(),
            etag,
            length,
            body: text,
        });
    }
    let code = status.as_u16();
    // The only conditions sent are that nothing be replaced.
    if code == 412 {
        return Err(Failure::new(PRECONDITION_FAILED.into(), Some(code), false));
    }
    let why = match location {
        Some(to) if status.is_redirection() => {
            // What follows can be long, and hold a token.
            let to: String = to.split(['?', '#']).next().unwrap_or_default().chars().take(200).collect();
            format!("{host} sent the upload on to {to}. Check the destination's endpoint, bucket and region")
        }
        _ => s3_error(&text),
    };
    // Busy or broken for now, and 417 is a host that can't be asked first.
    let again = matches!(code, 408 | 417 | 429 | 500 | 502..=504 | 520..=599)
        || why.starts_with("RequestTimeout:");
    let error = format!("{code} {}: {why}", status.canonical_reason().unwrap_or(""));
    Err(Failure::new(error, Some(code), again))
}

/// What a request fails with on a 412, for `put_object` to explain.
const PRECONDITION_FAILED: &str = "412 Precondition Failed";

/// What the request methods need from a response.
#[derive(Debug)]
struct Response {
    status: u16,
    etag: Option<String>,
    length: Option<u64>,
    body: String,
}

impl Response {
    /// The ETag of the object it's about, without quotes: in a header, or
    /// for a completed multipart upload, in the answer itself.
    fn object_etag(&self) -> Option<String> {
        let etag = self.etag.clone().or_else(|| xml_tag(&self.body, "ETag"))?;
        let etag = etag.replace("&quot;", "").replace("&#34;", "").replace('"', "");
        Some(etag.trim().to_string()).filter(|e| !e.is_empty())
    }
}

/// Sorted, encoded `name=value` pairs, for both the URL and the signature.
fn canonical_query(pairs: &[(&str, &str)]) -> String {
    let mut pairs: Vec<_> = pairs
        .iter()
        .map(|(n, v)| (encode_segment(n), encode_segment(v)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// The text inside the first `<name>` element.
fn xml_tag(body: &str, name: &str) -> Option<String> {
    let start = body.find(&format!("<{name}>"))? + name.len() + 2;
    let end = body[start..].find(&format!("</{name}>"))? + start;
    Some(body[start..end].to_string())
}

/// Pulls `Code: Message` out of an S3 XML error body.
fn s3_error(body: &str) -> String {
    match (xml_tag(body, "Code"), xml_tag(body, "Message")) {
        (Some(code), Some(msg)) => format!("{code}: {msg}"),
        (Some(code), None) => code,
        _ if body.trim().is_empty() => "no details".into(),
        _ => body.chars().take(200).collect(),
    }
}

struct Request<'a> {
    method: &'a str,
    /// Encoded path.
    path: &'a str,
    /// Canonical query string (already sorted and encoded).
    query: &'a str,
    /// Lower-case names, sorted, values trimmed.
    headers: &'a [(String, String)],
    payload_hash: &'a str,
    time: DateTime<Utc>,
    region: &'a str,
    access_key_id: &'a str,
    secret_access_key: &'a str,
}

type HmacSha256 = Hmac<Sha256>;

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// `bytes` in lower-case hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// The SigV4 `Authorization` header value for an S3 request.
fn authorization(r: &Request) -> String {
    let date = r.time.format("%Y%m%d").to_string();
    let amz_date = r.time.format("%Y%m%dT%H%M%SZ").to_string();
    let canonical_headers: String = r
        .headers
        .iter()
        .map(|(n, v)| format!("{n}:{}\n", v.trim()))
        .collect();
    let signed_headers = r
        .headers
        .iter()
        .map(|(n, _)| n.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "{}\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{}",
        r.method, r.path, r.query, r.payload_hash
    );
    let scope = format!("{date}/{}/s3/aws4_request", r.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical_request.as_bytes()))
    );
    let k_date = hmac(format!("AWS4{}", r.secret_access_key).as_bytes(), &date);
    let k_region = hmac(&k_date, r.region);
    let k_service = hmac(&k_region, "s3");
    let k_signing = hmac(&k_service, "aws4_request");
    let signature = hex(&hmac(&k_signing, &string_to_sign));
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        r.access_key_id
    )
}

/// URI-encodes one path segment the way S3 expects (RFC 3986 unreserved
/// characters are kept, everything else is `%XX`).
fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// Encodes an object key, keeping `/` between segments.
pub fn encode_path(key: &str) -> String {
    key.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const AK: &str = "AKIAIOSFODNN7EXAMPLE";
    const SK: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut h: Vec<_> = pairs
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect();
        h.sort();
        h
    }

    /// "Example: GET Object" from the AWS SigV4 for S3 documentation.
    #[test]
    fn matches_aws_get_object_example() {
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let auth = authorization(&Request {
            method: "GET",
            path: "/test.txt",
            query: "",
            headers: &headers(&[
                ("host", "examplebucket.s3.amazonaws.com"),
                ("range", "bytes=0-9"),
                ("x-amz-content-sha256", empty),
                ("x-amz-date", "20130524T000000Z"),
            ]),
            payload_hash: empty,
            time: Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap(),
            region: "us-east-1",
            access_key_id: AK,
            secret_access_key: SK,
        });
        assert!(
            auth.ends_with(
                "Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
            ),
            "{auth}"
        );
        assert!(auth.contains("SignedHeaders=host;range;x-amz-content-sha256;x-amz-date"));
    }

    /// "Example: PUT Object" from the same documentation, including a key
    /// that needs encoding.
    #[test]
    fn matches_aws_put_object_example() {
        let body_hash = hex(&Sha256::digest(b"Welcome to Amazon S3."));
        assert_eq!(
            body_hash,
            "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072"
        );
        let auth = authorization(&Request {
            method: "PUT",
            path: &format!("/{}", encode_path("test$file.text")),
            query: "",
            headers: &headers(&[
                ("date", "Fri, 24 May 2013 00:00:00 GMT"),
                ("host", "examplebucket.s3.amazonaws.com"),
                ("x-amz-content-sha256", &body_hash),
                ("x-amz-date", "20130524T000000Z"),
                ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
            ]),
            payload_hash: &body_hash,
            time: Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap(),
            region: "us-east-1",
            access_key_id: AK,
            secret_access_key: SK,
        });
        assert!(
            auth.ends_with(
                "Signature=98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
            ),
            "{auth}"
        );
    }

    /// "Example: GET Bucket (List Objects)", which signs a query string.
    #[test]
    fn matches_aws_list_objects_example() {
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let query = canonical_query(&[("prefix", "J"), ("max-keys", "2")]);
        assert_eq!(query, "max-keys=2&prefix=J");
        let auth = authorization(&Request {
            method: "GET",
            path: "/",
            query: &query,
            headers: &headers(&[
                ("host", "examplebucket.s3.amazonaws.com"),
                ("x-amz-content-sha256", empty),
                ("x-amz-date", "20130524T000000Z"),
            ]),
            payload_hash: empty,
            time: Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap(),
            region: "us-east-1",
            access_key_id: AK,
            secret_access_key: SK,
        });
        assert!(
            auth.ends_with(
                "Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
            ),
            "{auth}"
        );
    }

    #[test]
    fn encodes_multipart_queries() {
        assert_eq!(canonical_query(&[("uploads", "")]), "uploads=");
        assert_eq!(
            canonical_query(&[("uploadId", "a/b+c=="), ("partNumber", "2")]),
            "partNumber=2&uploadId=a%2Fb%2Bc%3D%3D"
        );
    }

    #[test]
    fn builds_path_and_virtual_host_urls() {
        let mut t = S3Target {
            endpoint: "https://acct.r2.cloudflarestorage.com/".into(),
            region: "auto".into(),
            bucket: "shots".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            path_style: true,
            sign_payload: true,
            concurrency: DEFAULT_CONCURRENCY,
            patience: PATIENCE,
            shared: None,
        };
        assert_eq!(
            t.object_url("2026-10/a b.png").unwrap(),
            "https://acct.r2.cloudflarestorage.com/shots/2026-10/a%20b.png"
        );
        t.path_style = false;
        assert_eq!(
            t.object_url("x.png").unwrap(),
            "https://shots.acct.r2.cloudflarestorage.com/x.png"
        );
        t.endpoint = "http://localhost:9000".into();
        t.path_style = true;
        assert_eq!(
            t.object_url("x.png").unwrap(),
            "http://localhost:9000/shots/x.png"
        );
        t.endpoint = "acct.r2.cloudflarestorage.com".into();
        assert!(t.object_url("x.png").is_err());
    }

    #[test]
    fn reads_s3_error_bodies() {
        let body = "<?xml version=\"1.0\"?><Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>";
        assert_eq!(s3_error(body), "AccessDenied: Access Denied");
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Uploads to a real bucket (in one go, then in parts) and deletes the
    /// objects again. Set
    /// SNAPR_TEST_S3_ENDPOINT, _BUCKET, _ACCESS_KEY_ID and
    /// _SECRET_ACCESS_KEY (and if need be _REGION, `auto` if left out,
    /// _PATH_STYLE=1 for R2/MinIO and _SIGN_PAYLOAD=1 to hash the body), then run
    /// `cargo test live_bucket -- --ignored`.
    #[test]
    #[ignore]
    fn live_bucket_round_trip() {
        let var = |n: &str| {
            std::env::var(format!("SNAPR_TEST_S3_{n}"))
                .unwrap_or_else(|_| panic!("set SNAPR_TEST_S3_{n}"))
        };
        let target = S3Target {
            endpoint: var("ENDPOINT"),
            region: std::env::var("SNAPR_TEST_S3_REGION").unwrap_or_else(|_| "auto".into()),
            bucket: var("BUCKET"),
            access_key_id: var("ACCESS_KEY_ID"),
            secret_access_key: var("SECRET_ACCESS_KEY"),
            path_style: std::env::var("SNAPR_TEST_S3_PATH_STYLE").is_ok_and(|v| v == "1"),
            sign_payload: std::env::var("SNAPR_TEST_S3_SIGN_PAYLOAD").is_ok_and(|v| v == "1"),
            concurrency: DEFAULT_CONCURRENCY,
            patience: PATIENCE,
            shared: None,
        };
        let key = format!("snapr-live-test/{} file.txt", fastrand::u32(..));
        let body = Body::Bytes(Arc::new(b"hello from snapr".to_vec()));
        target
            .put_object(&key, &body, "text/plain", false, &Progress::default())
            .unwrap();
        // Kept unless it's to be replaced.
        let err = target
            .put_object(&key, &body, "text/plain", false, &Progress::default())
            .unwrap_err();
        assert!(err.ends_with(EXISTS), "{err}");
        target
            .put_object(&key, &body, "text/plain", true, &Progress::default())
            .unwrap();
        target.delete_object(&key).unwrap();

        // Three parts at S3's 5 MiB minimum, the last one shorter.
        let len = 11 * 1024 * 1024;
        let body = Body::Bytes(Arc::new((0..len).map(|i| (i % 251) as u8).collect()));
        let key = format!("snapr-live-test/{} multipart.bin", fastrand::u32(..));
        let progress = Progress::default();
        target
            .client(len as u64)
            .put_multipart(
                &key,
                &body,
                len as u64,
                "application/octet-stream",
                5 * 1024 * 1024,
                &[],
                &progress,
            )
            .unwrap();
        assert_eq!(progress.sent.load(Ordering::Relaxed), len as u64);
        target.delete_object(&key).unwrap();
    }
}

/// Uploads against a fake S3 on localhost.
#[cfg(test)]
mod fake {
    use super::*;

    /// Each request: method, query, body length.
    type Log = Arc<Mutex<Vec<(String, String, usize)>>>;

    /// What goes wrong with a request.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Fault {
        No,
        /// The connection closes before any of the body is read.
        Drop,
        /// Or halfway through it.
        Cut,
        /// It's done, but the connection closes before the answer.
        LoseAnswer,
        /// Or in the middle of the answer.
        CutAnswer,
        /// 503, asking for less.
        Busy,
        /// 403, once the request's been read.
        Refuse,
        /// The same without reading the body, which can lose the answer.
        RefuseEarly,
        /// 302 to a page that's there, as a sign-in proxy does.
        Redirect,
        /// Whatever it stores gets there this much later (in ms), and it's
        /// answered this much after that.
        Slow(u64, u64),
        /// The same, but the answer has no ETag.
        SlowNoEtag(u64, u64),
        /// The body is never read.
        Deaf,
    }

    /// Whether a request is signed as [`authorization`] would sign it, and
    /// just now.
    fn signed_now(method: &str, path: &str, query: &str, headers: &[(String, String)]) -> bool {
        let get = |n: &str| headers.iter().find(|h| h.0 == n).map_or("", |h| h.1.as_str());
        let auth = get("authorization");
        let signed = auth.split("SignedHeaders=").nth(1).and_then(|s| s.split(',').next());
        let names: Vec<&str> = signed.unwrap_or("").split(';').collect();
        let Ok(time) = chrono::NaiveDateTime::parse_from_str(get("x-amz-date"), "%Y%m%dT%H%M%SZ") else {
            return false;
        };
        let mut headers = headers.to_vec();
        headers.retain(|h| names.contains(&h.0.as_str()));
        headers.sort();
        let hash = headers.iter().find(|h| h.0 == "x-amz-content-sha256").unwrap().1.clone();
        let expected = authorization(&Request {
            method,
            path,
            query,
            headers: &headers,
            payload_hash: &hash,
            time: time.and_utc(),
            region: "auto",
            access_key_id: "test",
            secret_access_key: "test",
        });
        auth == expected && (Utc::now() - time.and_utc()).num_seconds() < 60
    }

    /// Enough of S3 for uploads: multipart create/part/complete/abort,
    /// plain PUTs, and HEADs of what's been PUT, which `If-None-Match: *`
    /// keeps from being replaced. Records each request's method, query and
    /// body length, and fails any body that isn't sent with a
    /// Content-Length, or a request that isn't signed as it should be. With
    /// `can_read` false, HEADs are forbidden, as to a key that may only
    /// write. `fault` picks what goes wrong, from a request's method and
    /// query and how many like it came before (not counting part numbers).
    fn fake_s3_with(
        can_read: bool,
        fault: impl Fn(&str, &str, usize) -> Fault + Send + Sync + 'static,
    ) -> (S3Target, Log) {
        use std::collections::HashMap;
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let requests = log.clone();
        // Lengths and ETags by path, and the parts of the upload under way.
        let stored = Arc::new(Mutex::new(HashMap::<String, (usize, String)>::new()));
        let upload = Arc::new(Mutex::new(None::<HashMap<String, usize>>));
        let seen = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let fault = Arc::new(fault);
        thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { break };
                let (requests, stored, upload) = (requests.clone(), stored.clone(), upload.clone());
                let (seen, fault, objects) = (seen.clone(), fault.clone(), stored.clone());
                thread::spawn(move || {
                    let mut out = conn.try_clone().unwrap();
                    let mut r = BufReader::new(conn);
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut words = line.split_whitespace();
                        let method = words.next().unwrap_or("").to_string();
                        let target = words.next().unwrap_or("").to_string();
                        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
                        let (path, query) = (path.to_string(), query.to_string());
                        let mut headers = Vec::new();
                        loop {
                            let mut h = String::new();
                            if r.read_line(&mut h).unwrap_or(0) == 0 {
                                return;
                            }
                            let Some((n, v)) = h.trim_end().split_once(':') else { break };
                            headers.push((n.to_ascii_lowercase(), v.trim().to_string()));
                        }
                        let get = |n: &str| headers.iter().find(|h| h.0 == n).map(|h| h.1.as_str());
                        let len: usize = get("content-length").map_or(0, |v| v.parse().unwrap());
                        let chunked = get("transfer-encoding").is_some();
                        let if_none_match = get("if-none-match") == Some("*");
                        let kind = query.split(['=', '&']).next().unwrap_or("");
                        let nth = {
                            let mut seen = seen.lock().unwrap();
                            let n = seen.entry(format!("{method} {kind}")).or_default();
                            *n += 1;
                            *n - 1
                        };
                        let fault = fault(&method, &query, nth);
                        let refusal = "<Error><Code>AccessDenied</Code><Message>No</Message></Error>";
                        let refusal = format!(
                            "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\n\r\n{refusal}",
                            refusal.len()
                        );
                        match fault {
                            Fault::Drop => return,
                            Fault::RefuseEarly => {
                                let _ = out.write_all(refusal.as_bytes());
                                return;
                            }
                            Fault::Deaf => loop {
                                thread::park();
                            },
                            _ => {}
                        }
                        if get("expect").is_some() {
                            let _ = out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                        }
                        let mut body = vec![0; if fault == Fault::Cut { len / 2 } else { len }];
                        if r.read_exact(&mut body).is_err() || fault == Fault::Cut {
                            return;
                        }
                        requests.lock().unwrap().push((method.clone(), query.clone(), len));
                        if fault == Fault::Refuse {
                            let _ = out.write_all(refusal.as_bytes());
                            continue;
                        }
                        if path == "/sign-in" {
                            let _ = out.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nSign in");
                            continue;
                        }
                        if fault == Fault::Redirect {
                            let _ = out.write_all(b"HTTP/1.1 302 Found\r\nLocation: /sign-in\r\nContent-Length: 0\r\n\r\n");
                            continue;
                        }
                        let writes = method == "PUT" && query.is_empty()
                            || method == "POST" && query.starts_with("uploadId");
                        let mut stored = stored.lock().unwrap();
                        let mut upload = upload.lock().unwrap();
                        let gone = query.contains("uploadId") && upload.is_none();
                        // Told apart by their length and first byte.
                        let etag = format!("e{len}-{}", body.first().unwrap_or(&0));
                        let mut object = None;
                        let (status, extra, text) = if fault == Fault::Busy {
                            let xml = "<Error><Code>SlowDown</Code></Error>";
                            ("503 Service Unavailable", String::new(), xml.to_string())
                        } else if !signed_now(&method, &path, &query, &headers) {
                            ("403 Forbidden", String::new(), "a bad signature".into())
                        } else if chunked {
                            ("411 Length Required", String::new(), String::new())
                        } else if method == "HEAD" {
                            let (status, len, etag) = match stored.get(&path) {
                                _ if !can_read => ("403 Forbidden", 0, ""),
                                Some((len, etag)) => ("200 OK", *len, etag.as_str()),
                                None => ("404 Not Found", 0, ""),
                            };
                            // No body, as a HEAD has none.
                            let _ = write!(
                                out,
                                "HTTP/1.1 {status}\r\nETag: \"{etag}\"\r\nContent-Length: {len}\r\n\r\n"
                            );
                            continue;
                        } else if gone {
                            let xml = "<Error><Code>NoSuchUpload</Code></Error>";
                            ("404 Not Found", String::new(), xml.to_string())
                        } else if writes && if_none_match && stored.contains_key(&path) {
                            let xml = "<Error><Code>PreconditionFailed</Code></Error>";
                            ("412 Precondition Failed", String::new(), xml.to_string())
                        } else if method == "POST" && query == "uploads=" {
                            *upload = Some(HashMap::new());
                            let xml = "<InitiateMultipartUploadResult><UploadId>up1</UploadId></InitiateMultipartUploadResult>";
                            ("200 OK", String::new(), xml.to_string())
                        } else if method == "PUT" {
                            if let Some(parts) = upload.as_mut().filter(|_| !query.is_empty()) {
                                parts.insert(query.clone(), len);
                            }
                            if query.is_empty() {
                                object = Some((len, etag.clone()));
                            }
                            let header = match fault {
                                Fault::SlowNoEtag(..) => String::new(),
                                _ => format!("ETag: \"{etag}\"\r\n"),
                            };
                            ("200 OK", header, String::new())
                        } else if method == "DELETE" {
                            if query.is_empty() {
                                stored.remove(&path);
                            } else {
                                *upload = None;
                            }
                            ("204 No Content", String::new(), String::new())
                        } else {
                            let parts = upload.take().unwrap();
                            let etag = format!("{etag}-{}", parts.len());
                            object = Some((parts.values().sum(), etag.clone()));
                            // Escaped, as S3 does.
                            let xml = format!(
                                "<CompleteMultipartUploadResult><ETag>&quot;{etag}&quot;</ETag></CompleteMultipartUploadResult>"
                            );
                            ("200 OK", String::new(), xml)
                        };
                        drop((stored, upload));
                        if let Fault::Slow(ms, _) | Fault::SlowNoEtag(ms, _) = fault {
                            thread::sleep(Duration::from_millis(ms));
                        }
                        if let Some(object) = object {
                            objects.lock().unwrap().insert(path, object);
                        }
                        match fault {
                            Fault::LoseAnswer => return,
                            Fault::Slow(_, ms) | Fault::SlowNoEtag(_, ms) => thread::sleep(Duration::from_millis(ms)),
                            _ => {}
                        }
                        let _ = write!(
                            out,
                            "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\n\r\n",
                            text.len()
                        );
                        if fault == Fault::CutAnswer {
                            return;
                        }
                        let _ = out.write_all(text.as_bytes());
                    }
                });
            }
        });
        let target = S3Target {
            endpoint: format!("http://127.0.0.1:{port}"),
            region: "auto".into(),
            bucket: "b".into(),
            access_key_id: "test".into(),
            secret_access_key: "test".into(),
            path_style: true,
            sign_payload: false,
            concurrency: DEFAULT_CONCURRENCY,
            patience: PATIENCE,
            shared: None,
        };
        (target, log)
    }

    fn fake_s3() -> (S3Target, Log) {
        fake_s3_with(true, |_, _, _| Fault::No)
    }

    /// Waits for a request like this (`query` is how it starts, or empty for
    /// none); clean-ups run in the background.
    fn arrives(log: &Log, method: &str, query: &str) -> bool {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            if log.lock().unwrap().iter().any(|(m, q, _)| m == method && q.starts_with(query) && q.is_empty() == query.is_empty()) {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn in_parts() -> Body {
        Body::Bytes(Arc::new(vec![3; (MULTIPART_THRESHOLD + 1) as usize]))
    }

    /// Tells a fresh key, an existing one and one it can't see apart.
    #[test]
    fn keeps_or_replaces_an_existing_object() {
        let body = Body::Bytes(Arc::new(vec![1; 1000]));
        let put = |t: &S3Target, overwrite| {
            t.put_object("a/x.png", &body, "image/png", overwrite, &Progress::default())
        };
        let (target, log) = fake_s3();
        put(&target, false).unwrap();
        let err = put(&target, false).unwrap_err();
        assert_eq!(err, format!("a/x.png {EXISTS}"));
        put(&target, true).unwrap();
        let methods: Vec<_> = log.lock().unwrap().iter().map(|r| r.0.clone()).collect();
        // Replacing asks nothing first.
        assert_eq!(methods, ["HEAD", "PUT", "HEAD", "PUT"]);

        // Unable to look, it lets the write's condition turn it away.
        let (target, log) = fake_s3_with(false, |_, _, _| Fault::No);
        put(&target, false).unwrap();
        let err = put(&target, false).unwrap_err();
        assert_eq!(err, format!("a/x.png {EXISTS}"));
        assert_eq!(log.lock().unwrap().len(), 4);
        put(&target, true).unwrap();
    }

    /// A big file is turned away before any of it is sent, or if the HEAD
    /// can't tell, when the upload is completed, which is then aborted.
    #[test]
    fn keeps_an_existing_object_from_a_multipart_upload() {
        let body = Body::Bytes(Arc::new(vec![0; (MULTIPART_THRESHOLD + 1) as usize]));
        let put = |t: &S3Target, overwrite| {
            t.put_object("big.bin", &body, "x/y", overwrite, &Progress::default())
        };
        let (target, log) = fake_s3();
        put(&target, false).unwrap();
        log.lock().unwrap().clear();
        assert!(put(&target, false).unwrap_err().ends_with(EXISTS));
        assert_eq!(log.lock().unwrap().len(), 1, "only the HEAD");

        let (target, log) = fake_s3_with(false, |_, _, _| Fault::No);
        put(&target, false).unwrap();
        log.lock().unwrap().clear();
        assert!(put(&target, false).unwrap_err().ends_with(EXISTS));
        assert!(arrives(&log, "DELETE", "uploadId"));
    }

    #[test]
    fn streams_a_big_file_in_parts_with_progress() {
        let (target, log) = fake_s3();
        let path = std::env::temp_dir().join(format!("snapr-upload-{}.bin", fastrand::u32(..)));
        let len = 3 * PART_SIZE + 12345;
        std::fs::write(&path, vec![7u8; len as usize]).unwrap();
        let progress = Progress::default();
        let result = target.put_object("big.bin", &Body::File(path.clone()), "x/y", true, &progress);
        std::fs::remove_file(&path).unwrap();
        result.unwrap();
        assert_eq!(progress.total.load(Ordering::Relaxed), len);
        assert_eq!(progress.sent.load(Ordering::Relaxed), len);
        let log = log.lock().unwrap();
        let parts: Vec<usize> = log
            .iter()
            .filter(|(m, q, _)| m == "PUT" && q.contains("partNumber"))
            .map(|r| r.2)
            .collect();
        assert_eq!(parts.len(), 4, "{log:?}");
        assert_eq!(parts.iter().sum::<usize>() as u64, len);
        assert!(log.iter().any(|(m, q, _)| m == "POST" && q.starts_with("uploadId")));
    }

    #[test]
    fn small_upload_is_counted() {
        let (target, _) = fake_s3();
        let progress = Progress::default();
        let body = Body::Bytes(Arc::new(vec![1; 300_000]));
        target.put_object("small.png", &body, "image/png", true, &progress).unwrap();
        assert_eq!(progress.sent.load(Ordering::Relaxed), 300_000);
    }

    /// Following a redirect turns a PUT into a GET of another page, whose
    /// 200 isn't about the upload.
    #[test]
    fn a_redirected_upload_isnt_taken_for_done() {
        for (body, what) in [(Body::Bytes(Arc::new(vec![1; 3000])), "small"), (in_parts(), "in parts")] {
            // HEAD is redirected too, or only what would store something.
            for head_too in [true, false] {
                let (target, log) = fake_s3_with(true, move |method, _, _| match method {
                    "HEAD" if !head_too => Fault::No,
                    _ => Fault::Redirect,
                });
                let e = target.put_object("a.bin", &body, "x/y", false, &Progress::default()).unwrap_err();
                assert!(e.contains("302") && e.contains("/sign-in"), "{what}: {e}");
                assert!(!log.lock().unwrap().iter().any(|(method, ..)| method == "GET"), "{what}");
            }
        }
    }

    #[test]
    fn cancelling_aborts_the_multipart_upload() {
        let (target, log) = fake_s3_with(true, |method, _, _| match method {
            "PUT" => Fault::Slow(0, 3000),
            _ => Fault::No,
        });
        let (progress, body) = (Progress::default(), in_parts());
        thread::scope(|scope| {
            let upload = scope.spawn(|| target.put_object("big.bin", &body, "x/y", true, &progress));
            assert!(arrives(&log, "PUT", "partNumber"));
            progress.cancel.store(true, Ordering::Relaxed);
            assert_eq!(upload.join().unwrap().unwrap_err(), CANCELLED);
        });
        assert!(arrives(&log, "DELETE", "uploadId"));
        assert!(!log.lock().unwrap().iter().any(|(m, q, _)| m == "POST" && q.starts_with("uploadId")));
    }

    /// The connection drops in the middle of the parts and stays down for a
    /// while: they're sent again, and the progress never goes back.
    #[test]
    fn an_upload_outlives_an_outage() {
        let (target, log) = fake_s3_with(true, |method, query, nth| match (method, nth) {
            ("PUT", 1 | 2) if query.starts_with("partNumber") => Fault::Cut,
            ("PUT", 3..6) if query.starts_with("partNumber") => Fault::Drop,
            ("POST", 0) if query == "uploads=" => Fault::Drop,
            _ => Fault::No,
        });
        let (progress, body) = (Progress::default(), in_parts());
        let done = AtomicBool::new(false);
        let counts = thread::scope(|scope| {
            let watcher = scope.spawn(|| {
                let mut counts = Vec::new();
                while !done.load(Ordering::Relaxed) {
                    counts.push(progress.sent.load(Ordering::Relaxed));
                    thread::sleep(Duration::from_millis(1));
                }
                counts
            });
            let result = target.put_object("big.bin", &body, "x/y", true, &progress);
            done.store(true, Ordering::Relaxed);
            result.unwrap();
            watcher.join().unwrap()
        });
        assert!(counts.is_sorted());
        assert_eq!(progress.sent.load(Ordering::Relaxed), MULTIPART_THRESHOLD + 1);
        assert!(!progress.retrying.load(Ordering::Relaxed));
        // Each part arrived once, whole.
        let log = log.lock().unwrap();
        let mut parts: Vec<_> = log.iter().filter(|r| r.1.starts_with("partNumber")).collect();
        parts.sort();
        assert_eq!(parts.iter().map(|p| p.2).collect::<Vec<_>>(), [8 << 20, 8 << 20, 1]);
    }

    /// A request that worked but whose answer was lost is turned down when
    /// it's sent again, which mustn't look like a failure.
    #[test]
    fn a_lost_answer_is_not_a_failure() {
        for (can_read, fault) in [(true, Fault::LoseAnswer), (false, Fault::LoseAnswer), (true, Fault::CutAnswer)] {
            let (target, _) = fake_s3_with(can_read, move |method, query, nth| match method {
                "POST" if nth == 0 && query.starts_with("uploadId") => fault,
                "PUT" if nth == 0 => Fault::LoseAnswer,
                _ => Fault::No,
            });
            target
                .put_object("big.bin", &in_parts(), "x/y", true, &Progress::default())
                .unwrap_or_else(|e| panic!("{can_read} {fault:?}: {e}"));
        }
        // The first HEAD gets no useful answer, so the PUT is conditional.
        let (target, log) = fake_s3_with(true, |method, _, nth| match (method, nth) {
            ("HEAD", 0) => Fault::Busy,
            ("PUT", 0) => Fault::LoseAnswer,
            _ => Fault::No,
        });
        let put = |body: Vec<u8>| {
            target.put_object("a.png", &Body::Bytes(Arc::new(body)), "x/y", false, &Progress::default())
        };
        put(vec![1; 1000]).unwrap();
        let methods: Vec<_> = log.lock().unwrap().iter().map(|r| r.0.clone()).collect();
        assert_eq!(methods, ["HEAD", "PUT", "PUT", "HEAD"]);
        assert!(put(vec![1; 1000]).unwrap_err().ends_with(EXISTS));
    }

    #[test]
    fn a_busy_service_is_asked_again_but_not_a_refusal() {
        let small = Body::Bytes(Arc::new(vec![1; 1000]));
        let (target, log) = fake_s3_with(true, |_, _, nth| if nth < 1 { Fault::Busy } else { Fault::No });
        target.put_object("a.png", &small, "x/y", true, &Progress::default()).unwrap();
        assert_eq!(log.lock().unwrap().len(), 2);

        let (target, log) = fake_s3_with(true, |_, _, _| Fault::Refuse);
        let err = target.put_object("a.png", &small, "x/y", true, &Progress::default()).unwrap_err();
        assert_eq!(err, "403 Forbidden: AccessDenied: No");
        assert_eq!(log.lock().unwrap().len(), 1);

        let refuse_parts = |_: &str, query: &str, _| {
            if query.starts_with("partNumber=2&") { Fault::Refuse } else { Fault::No }
        };
        let (target, log) = fake_s3_with(true, refuse_parts);
        let err = target.put_object("a.bin", &in_parts(), "x/y", true, &Progress::default()).unwrap_err();
        assert_eq!(err, "part 2: 403 Forbidden: AccessDenied: No");
        assert!(arrives(&log, "DELETE", "uploadId"));

        // Turned away without its body being read, which can look like a
        // lost connection until it's asked first.
        let (target, _) = fake_s3_with(true, |_, _, _| Fault::RefuseEarly);
        let body = Body::Bytes(Arc::new(vec![1; 15 << 20]));
        let err = target.put_object("a.bin", &body, "x/y", true, &Progress::default()).unwrap_err();
        assert_eq!(err, "403 Forbidden: AccessDenied: No");
    }

    /// An outage that lasts too long ends with an error, and the parts are
    /// taken out of the bucket once it's over.
    #[test]
    fn gives_up_in_the_end_and_cleans_up() {
        let (mut target, log) = fake_s3_with(true, |method, query, nth| match method {
            "PUT" if query.starts_with("partNumber=2&") => Fault::Drop,
            "DELETE" if nth < 1 => Fault::Drop,
            _ => Fault::No,
        });
        target.patience = Duration::from_millis(200);
        let err = target
            .put_object("big.bin", &in_parts(), "x/y", true, &Progress::default())
            .unwrap_err();
        assert!(err.starts_with("part 2: couldn't reach 127.0.0.1:"), "{err}");
        assert!(arrives(&log, "DELETE", "uploadId"));
    }

    /// Cancelling doesn't wait for a host that isn't reading, isn't
    /// answering or isn't there.
    #[test]
    fn cancels_at_once_whatever_the_host_does() {
        // Accepts connections, and nothing more: not even TLS.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let silent = format!("https://{}", silent.local_addr().unwrap());
        let check = |what: &'static str| {
            let (mut target, log) = fake_s3_with(true, move |method, query, _| match what {
                "deaf" if method == "PUT" => Fault::Deaf,
                "slow" if method == "PUT" => Fault::Slow(2000, 1000),
                "slow completion" if method == "POST" && query.starts_with("uploadId") => {
                    Fault::Slow(2000, 1000)
                }
                "dropping" if method == "PUT" => Fault::Drop,
                _ => Fault::No,
            });
            if what == "silent" {
                target.endpoint = silent.clone();
            }
            let body = if what == "slow completion" {
                in_parts()
            } else {
                Body::Bytes(Arc::new(vec![1; 15 << 20]))
            };
            let progress = Progress::default();
            let (result, took) = thread::scope(|scope| {
                let upload = scope.spawn(|| {
                    let result = target.put_object("a.bin", &body, "x/y", true, &progress);
                    (result, Instant::now())
                });
                match what {
                    "slow" => assert!(arrives(&log, "PUT", "")),
                    "slow completion" => assert!(arrives(&log, "POST", "uploadId")),
                    _ => thread::sleep(Duration::from_millis(700)),
                }
                let cancelled = Instant::now();
                progress.cancel.store(true, Ordering::Relaxed);
                let (result, ended) = upload.join().unwrap();
                (result, ended.saturating_duration_since(cancelled))
            });
            assert_eq!(result.unwrap_err(), CANCELLED, "{what}");
            assert!(took < Duration::from_millis(1500), "{what}: {took:?}");
            // It got there after all, so it's deleted again.
            if what.starts_with("slow") {
                assert!(arrives(&log, "DELETE", ""), "{what}");
            }
        };
        thread::scope(|scope| {
            for what in ["deaf", "slow", "slow completion", "dropping", "silent"] {
                let check = &check;
                scope.spawn(move || check(what));
            }
        });
    }

    /// Uploads `len` bytes of `byte` to `a.png`.
    fn put(target: &S3Target, byte: u8, len: usize, progress: &Progress) -> Result<(), String> {
        target.put_object("a.png", &Body::Bytes(Arc::new(vec![byte; len])), "x/y", true, progress)
    }

    /// Sends a request about `a.png` as another computer would, unknown to
    /// the uploads here.
    fn elsewhere(target: &S3Target, method: &'static str, body: &[u8]) -> Response {
        let mut watch = Watch::new(Duration::ZERO, &|| false, None);
        let body = Arc::new(body.to_vec());
        target.client(0).send(&Ask::new(method, "a.png"), &body, &mut watch).unwrap()
    }

    /// Cancelled with the answer on its way, it's uploaded, and says so.
    #[test]
    fn a_cancel_that_comes_too_late_leaves_an_upload() {
        let (target, log) = fake_s3_with(true, |method, _, _| match method {
            "PUT" => Fault::Slow(0, 100),
            _ => Fault::No,
        });
        let progress = Progress::default();
        thread::scope(|scope| {
            let upload = scope.spawn(|| put(&target, 1, 1000, &progress));
            assert!(arrives(&log, "PUT", ""));
            progress.cancel.store(true, Ordering::Relaxed);
            upload.join().unwrap().unwrap();
        });
        assert_eq!(elsewhere(&target, "HEAD", &[]).status, 200);
    }

    #[test]
    fn reads_an_objects_etag() {
        let etag = |header: Option<&str>, body: &str| {
            let (etag, body) = (header.map(String::from), body.into());
            Response { status: 200, etag, length: None, body }.object_etag()
        };
        assert_eq!(etag(Some("\"abc-2\""), "").as_deref(), Some("abc-2"));
        assert_eq!(etag(None, "<R><ETag>&quot;abc-2&quot;</ETag></R>").as_deref(), Some("abc-2"));
        assert_eq!(etag(None, "<R><ETag>&#34;abc-2&#34;</ETag></R>").as_deref(), Some("abc-2"));
        assert_eq!(etag(None, "<R><ETag>\"abc-2\"</ETag></R>").as_deref(), Some("abc-2"));
        assert_eq!(etag(Some("\"\""), ""), None);
        assert_eq!(etag(None, ""), None);
    }

    /// An upload cancelled at the very end can still get there. Then it's
    /// deleted, but only if it's sure to be what's there, and nothing had
    /// that name before: people may have the link.
    #[test]
    fn deletes_a_late_upload_only_if_it_is_its_own() {
        // Deleted?
        let cases = [
            ("ours", true),
            ("uploaded again", false),
            ("overlapping", false),
            ("overlapping, same bytes", false),
            ("replaced elsewhere", false),
            ("there before", false),
            ("HEAD refused", false),
            ("no ETag", false),
        ];
        let check = |what: &'static str, deleted: bool| {
            let (target, log) = fake_s3_with(true, move |method, _, nth| match (method, nth, what) {
                // The second one ends before the first is answered.
                ("PUT", 0, "overlapping") => Fault::Slow(0, 5000),
                ("PUT", 1, "overlapping") => Fault::Slow(1500, 500),
                ("PUT", 1, "overlapping, same bytes") => Fault::Slow(1500, 0),
                // The first is what was there before.
                ("PUT", 0, "there before") => Fault::No,
                ("PUT", 1, "there before") => Fault::Slow(2000, 1000),
                ("PUT", 0, "no ETag") => Fault::SlowNoEtag(2000, 1000),
                ("PUT", 0, _) => Fault::Slow(2000, 3000),
                // Every one after the cancel's.
                ("HEAD", 1.., "HEAD refused") => Fault::Refuse,
                _ => Fault::No,
            });
            if what == "there before" {
                elsewhere(&target, "PUT", &[9; 10]);
                log.lock().unwrap().clear();
            }
            let progress = Progress::default();
            thread::scope(|scope| {
                let first = scope.spawn(|| put(&target, 1, 1000, &progress));
                assert!(arrives(&log, "PUT", ""));
                let second = what.starts_with("overlapping").then(|| {
                    let byte = if what == "overlapping" { 2 } else { 1 };
                    let second = scope.spawn({
                        let target = &target;
                        move || put(target, byte, 1000, &Progress::default())
                    });
                    while log.lock().unwrap().iter().filter(|r| r.0 == "PUT").count() < 2 {
                        thread::sleep(Duration::from_millis(5));
                    }
                    second
                });
                progress.cancel.store(true, Ordering::Relaxed);
                assert_eq!(first.join().unwrap().unwrap_err(), CANCELLED, "{what}");
                if let Some(s) = second {
                    s.join().unwrap().unwrap();
                }
            });
            match what {
                "uploaded again" => put(&target, 1, 1000, &Progress::default()).unwrap(),
                "replaced elsewhere" => {
                    while elsewhere(&target, "HEAD", &[]).status != 200 {
                        thread::sleep(Duration::from_millis(20));
                    }
                    elsewhere(&target, "PUT", &[2; 1000]);
                }
                _ => {}
            }
            if deleted {
                assert!(arrives(&log, "DELETE", ""), "{what}");
                return;
            }
            thread::sleep(Duration::from_millis(6000));
            let log = log.lock().unwrap();
            assert!(!log.iter().any(|r| r.0 == "DELETE"), "{what}: {log:?}");
        };
        let wrong: Vec<_> = thread::scope(|scope| {
            let check = &check;
            cases
                .map(|(what, deleted)| (what, scope.spawn(move || check(what, deleted))))
                .into_iter()
                .filter_map(|(what, t)| t.join().is_err().then_some(what))
                .collect()
        });
        assert!(wrong.is_empty(), "{wrong:?}");
    }
}
