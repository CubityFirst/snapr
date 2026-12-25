//! Uploads to Pomf-compatible file hosts (pomf.lain.la, uguu.se, qu.ax, ...):
//! the file is POSTed as the `files[]` field of a form, and the host answers
//! with JSON saying where it went. Pomf has no way to delete an upload.

use std::borrow::Cow;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use serde::Deserialize;

use crate::upload::{Body, CANCELLED, Counting, Progress};

/// Files up to this size are read before they're sent, so nothing that happens
/// to them meanwhile matters; bigger ones are read as they're sent.
const READ_FIRST: u64 = 4 * 1024 * 1024;

/// Where and how to upload.
#[derive(Debug, Clone)]
pub struct PomfTarget {
    /// The upload address, e.g. `https://pomf.lain.la/upload.php`.
    pub url: String,
    /// Base for links in place of the one the host gives, e.g. a domain of
    /// your own; empty keeps the host's.
    pub public_url: String,
}

/// The host's answer: `{"success": true, "files": [{"url": ...}]}`, or
/// `{"success": false, "errorcode": 400, "description": ...}`.
#[derive(Debug, Deserialize)]
struct Reply {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    files: Vec<File>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct File {
    url: String,
}

impl PomfTarget {
    /// Uploads the file as `name` (the host usually renames it, keeping the
    /// extension), following along in `progress`. Returns its link.
    pub fn upload(
        &self,
        name: &str,
        body: &Body,
        content_type: &str,
        progress: &Progress,
    ) -> Result<String, String> {
        let boundary: String = (0..24).map(|_| fastrand::alphanumeric()).collect();
        let (head, tail) = form(&boundary, name, content_type);
        let mut content = Content::open(body)?;
        let len = head.len() as u64 + content.len() + tail.len() as u64;
        progress.total.store(len, Ordering::Relaxed);

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(30)))
            // Some hosts take a while to answer after a big file.
            .timeout_recv_response(Some(Duration::from_secs(300)))
            .build()
            .into();
        let form = head.as_bytes().chain(&mut content).chain(tail.as_bytes());
        let mut counting = Counting::new(form, progress);
        let request = ureq::http::Request::builder()
            .method("POST")
            .uri(self.url.trim())
            .header("content-type", format!("multipart/form-data; boundary={boundary}"))
            // A set length, as many hosts don't take chunked uploads.
            .header("content-length", len)
            .header("user-agent", concat!("snapr/", env!("CARGO_PKG_VERSION")))
            .body(ureq::SendBody::from_reader(&mut counting))
            .map_err(|e| e.to_string())?;
        let response = agent.run(request);
        let sent = counting.sent;
        let result = self.read_response(response);
        if result.is_err() {
            progress.sent.fetch_sub(sent as u64, Ordering::Relaxed);
            if progress.cancelled() {
                return Err(CANCELLED.into());
            }
            // Not the host's fault, whatever ureq makes of it.
            if let Content::File(FileContent { failed: Some(e), .. }) = content {
                return Err(e);
            }
        }
        result
    }

    fn read_response(
        &self,
        response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<String, String> {
        let mut response =
            response.map_err(|e| format!("couldn't reach {}: {e}", host(&self.url)))?;
        let status = response.status();
        let text = response.body_mut().read_to_string().unwrap_or_default();
        let reply = serde_json::from_str::<Reply>(&text);
        if let Ok(Reply { success: true, files, .. }) = &reply
            && let Some(file) = files.first()
        {
            return Ok(self.link(&file.url));
        }
        let why = match reply {
            Ok(Reply { description: Some(d), .. }) => d,
            Ok(_) => "no file in the reply".into(),
            Err(_) => {
                let text = text.trim();
                if text.is_empty() {
                    "an empty reply".into()
                } else {
                    // An HTML error page or the like; enough to recognise.
                    text.chars().take(200).collect()
                }
            }
        };
        Err(if status.is_success() {
            why
        } else {
            format!(
                "{} {}: {why}",
                status.as_u16(),
                status.canonical_reason().unwrap_or("")
            )
        })
    }

    /// The link for the `url` the host gave: as it is, under the public URL
    /// if there is one, or under the host's address if it's relative.
    fn link(&self, url: &str) -> String {
        let public = self.public_url.trim().trim_end_matches('/');
        if !public.is_empty() {
            let name = url.trim_end_matches('/').rsplit('/').next().unwrap_or(url);
            return format!("{public}/{name}");
        }
        if url.starts_with("https://") || url.starts_with("http://") {
            return url.to_string();
        }
        let upload = self.url.trim();
        let origin = match upload.split_once("://") {
            Some((scheme, rest)) => format!("{scheme}://{}", rest.split('/').next().unwrap_or("")),
            None => upload.to_string(),
        };
        format!("{origin}/{}", url.trim_start_matches('/'))
    }
}

/// What goes in the form: read already, or read from the file as it's sent.
enum Content<'a> {
    Bytes(io::Cursor<Cow<'a, [u8]>>),
    File(FileContent<'a>),
}

impl<'a> Content<'a> {
    fn open(body: &'a Body) -> Result<Self, String> {
        let len = body.len()?;
        match body {
            Body::Bytes(b) => Ok(Self::Bytes(io::Cursor::new(Cow::Borrowed(b)))),
            Body::File(_) if len <= READ_FIRST => Ok(Self::Bytes(io::Cursor::new(Cow::Owned(body.read(0, len)?)))),
            Body::File(path) => FileContent::open(path)
                .map(Self::File)
                .map_err(|e| couldnt_read(path, &e)),
        }
    }

    fn len(&self) -> u64 {
        match self {
            Self::Bytes(b) => b.get_ref().len() as u64,
            Self::File(f) => f.len,
        }
    }
}

impl Read for Content<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Bytes(b) => b.read(buf),
            Self::File(f) => f.read(buf),
        }
    }
}

/// A file read as it's sent. The host has been told its length and gets it
/// piece by piece, so it has to stay as it was: if it's changed meanwhile,
/// reading it fails before the last piece, and the host is left with an
/// unfinished upload rather than a broken file.
struct FileContent<'a> {
    path: &'a Path,
    file: std::fs::File,
    len: u64,
    modified: Option<SystemTime>,
    left: u64,
    /// Why reading it failed.
    failed: Option<String>,
}

impl<'a> FileContent<'a> {
    fn open(path: &'a Path) -> io::Result<Self> {
        let file = std::fs::File::open(path)?;
        let meta = file.metadata()?;
        Ok(Self {
            path,
            file,
            len: meta.len(),
            modified: meta.modified().ok(),
            left: meta.len(),
            failed: None,
        })
    }

    fn read_piece(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = self.left.min(buf.len() as u64) as usize;
        let n = self.file.read(&mut buf[..most])?;
        self.left -= n as u64;
        let ended_early = n == 0 && most > 0;
        if ended_early || (self.left == 0 && self.changed()?) {
            return Err(io::Error::other("it changed while it was being sent"));
        }
        Ok(n)
    }

    fn changed(&self) -> io::Result<bool> {
        let meta = self.file.metadata()?;
        Ok(meta.len() != self.len || meta.modified().ok() != self.modified)
    }
}

impl Read for FileContent<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.read_piece(buf);
        if let Err(e) = &read {
            self.failed = Some(couldnt_read(self.path, e));
        }
        read
    }
}

fn couldnt_read(path: &Path, e: &io::Error) -> String {
    format!("couldn't read {}: {e}", path.display())
}

/// What goes before and after the file in a `multipart/form-data` body that
/// has it as its `files[]` field.
fn form(boundary: &str, name: &str, content_type: &str) -> (String, String) {
    // Only the last part of a key like `2026-10/abc.png`; no quotes or line
    // breaks, which would end the header.
    let name: String = name
        .rsplit('/')
        .next()
        .unwrap_or(name)
        .chars()
        .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\\'))
        .collect();
    let head = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"files[]\"; filename=\"{name}\"\r\n\
         Content-Type: {content_type}\r\n\r\n"
    );
    (head, format!("\r\n--{boundary}--\r\n"))
}

/// The host of an address, for messages.
pub fn host(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::thread;

    use super::*;

    fn target(public_url: &str) -> PomfTarget {
        PomfTarget {
            url: "https://pomf.example/upload.php".into(),
            public_url: public_url.into(),
        }
    }

    #[test]
    fn links() {
        let t = target("");
        assert_eq!(t.link("https://a.pomf.example/abc.png"), "https://a.pomf.example/abc.png");
        assert_eq!(t.link("abc.png"), "https://pomf.example/abc.png");
        assert_eq!(t.link("/f/abc.png"), "https://pomf.example/f/abc.png");
        let t = target("https://i.example.com/");
        assert_eq!(t.link("https://a.pomf.example/abc.png"), "https://i.example.com/abc.png");
        assert_eq!(t.link("abc.png"), "https://i.example.com/abc.png");
    }

    /// The whole form in one piece, as it was once built and sent.
    fn whole_form(boundary: &str, name: &str, content_type: &str, data: &[u8]) -> Vec<u8> {
        let (head, tail) = form(boundary, name, content_type);
        [head.as_bytes(), data, tail.as_bytes()].concat()
    }

    #[test]
    fn form_names_the_file() {
        let form = whole_form("XYZ", "2026-10/a\"b\r\n\u{e9}\u{1f600}.png", "image/png", b"PNG");
        assert_eq!(
            String::from_utf8(form).unwrap(),
            "--XYZ\r\nContent-Disposition: form-data; name=\"files[]\"; \
             filename=\"ab\u{e9}\u{1f600}.png\"\r\n\
             Content-Type: image/png\r\n\r\nPNG\r\n--XYZ--\r\n"
        );
    }

    const LINKED: &str = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n\
        {\"success\":true,\"files\":[{\"url\":\"https://a.pomf.example/q\"}]}";

    /// A Pomf host for one upload: calls `meanwhile` once `after` bytes of the
    /// body have arrived, then reads the rest and sends `answer`. The thread
    /// returns the request's headers and as much of its body as arrived.
    fn host_once(
        after: usize,
        meanwhile: impl FnOnce() + Send + 'static,
        answer: &'static str,
    ) -> (PomfTarget, thread::JoinHandle<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/upload.php", listener.local_addr().unwrap());
        let host = thread::spawn(move || {
            let mut r = BufReader::new(listener.accept().unwrap().0);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(r.read_line(&mut headers).unwrap(), 0);
            }
            headers.make_ascii_lowercase();
            let len = headers.split("content-length: ").nth(1).expect("a length");
            let len: u64 = len.lines().next().unwrap().parse().unwrap();
            let mut body = Vec::new();
            r.by_ref().take(after as u64).read_to_end(&mut body).unwrap();
            meanwhile();
            // An upload given up on may end in a reset.
            let _ = r.by_ref().take(len - body.len() as u64).read_to_end(&mut body);
            if body.len() as u64 == len {
                r.get_mut().write_all(answer.as_bytes()).unwrap();
            }
            (headers, body)
        });
        let target = PomfTarget {
            url,
            public_url: String::new(),
        };
        (target, host)
    }

    /// A file of `len` bytes, deleted when dropped.
    struct TempFile(PathBuf);

    impl TempFile {
        fn new(len: usize) -> Self {
            let name = format!("snapr-pomf-{}-{:x}.bin", std::process::id(), fastrand::u64(..));
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, bytes(len)).unwrap();
            Self(path)
        }

        /// `LONG` zeros, which needn't be written.
        fn long() -> Self {
            let file = Self::new(0);
            let f = std::fs::OpenOptions::new().write(true).open(&file.0).unwrap();
            f.set_len(LONG as u64).unwrap();
            file
        }

        fn body(&self) -> Body {
            Body::File(self.0.clone())
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn bytes(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i / 251 + i) as u8).collect()
    }

    /// Read first or as it's sent, the host gets what it would if the form
    /// were built whole.
    #[test]
    fn sends_the_whole_form() {
        let big = READ_FIRST as usize + 70_001;
        let files = [0, 1, READ_FIRST as usize, READ_FIRST as usize + 1, big].map(TempFile::new);
        let mut cases: Vec<(Body, usize)> = vec![(Body::Bytes(bytes(big).into()), big)];
        cases.extend(files.iter().map(|f| (f.body(), std::fs::metadata(&f.0).unwrap().len() as usize)));
        for (body, len) in cases {
            let (target, host) = host_once(0, || (), LINKED);
            let progress = Progress::default();
            let link = target.upload("a/b\"\u{e9}.mp4", &body, "video/mp4", &progress);
            assert_eq!(link, Ok("https://a.pomf.example/q".into()));
            let (headers, got) = host.join().unwrap();
            assert!(!headers.contains("transfer-encoding"), "{headers}");
            let boundary = String::from_utf8(got[2..26].to_vec()).unwrap();
            assert!(headers.contains(&format!("boundary={}", boundary.to_lowercase())), "{headers}");
            let whole = whole_form(&boundary, "b\u{e9}.mp4", "video/mp4", &bytes(len));
            assert!(got == whole, "{len} bytes: the form differs");
            assert_eq!(progress.sent.load(Ordering::Relaxed), whole.len() as u64);
            assert_eq!(progress.total.load(Ordering::Relaxed), whole.len() as u64);
        }
    }

    /// Bigger than what the system buffers for a host that isn't reading, so
    /// some of it is still to be read.
    const LONG: usize = 48 * 1024 * 1024;

    /// Uploads a `LONG` file that `change` is done to part-way. Returns the
    /// result and whether the host got all it was promised.
    fn change_while_sending(change: fn(&Path)) -> (Result<String, String>, bool) {
        let file = TempFile::long();
        let path = file.0.clone();
        let (target, host) = host_once(1000, move || change(&path), LINKED);
        let progress = Progress::default();
        let result = target.upload("a.mp4", &file.body(), "video/mp4", &progress);
        let got = host.join().unwrap().1;
        if result.is_err() {
            assert_eq!(progress.sent.load(Ordering::Relaxed), 0);
        }
        (result, got.len() as u64 == progress.total.load(Ordering::Relaxed))
    }

    #[test]
    fn a_file_changed_while_it_is_sent_fails() {
        let shrink: fn(&Path) = |p| {
            let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_len(LONG as u64 / 2).unwrap();
        };
        let grow: fn(&Path) = |p| {
            let mut f = std::fs::OpenOptions::new().append(true).open(p).unwrap();
            f.write_all(b"more").unwrap();
        };
        let overwrite: fn(&Path) = |p| {
            // Longer than a tick of the clock files are dated by.
            thread::sleep(Duration::from_millis(50));
            let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.write_all(b"other").unwrap();
        };
        for change in [shrink, grow, overwrite] {
            let (result, whole) = change_while_sending(change);
            let e = result.unwrap_err();
            assert!(e.starts_with("couldn't read "), "{e}");
            assert!(e.ends_with("it changed while it was being sent"), "{e}");
            assert!(!whole);
        }
    }

    /// It's open already, so it can still be read.
    #[test]
    fn a_file_deleted_while_it_is_sent_arrives() {
        let (result, whole) = change_while_sending(|p| std::fs::remove_file(p).unwrap());
        assert_eq!(result, Ok("https://a.pomf.example/q".into()));
        assert!(whole);
    }

    #[test]
    fn cancelling_part_way_stops() {
        let file = TempFile::long();
        let progress = Arc::new(Progress::default());
        let p = progress.clone();
        let (target, host) = host_once(1000, move || p.cancel.store(true, Ordering::Relaxed), LINKED);
        let result = target.upload("a.mp4", &file.body(), "video/mp4", &progress);
        assert_eq!(result, Err(CANCELLED.into()));
        assert!(host.join().unwrap().1.len() < LONG);
        assert_eq!(progress.sent.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_missing_file_says_so() {
        let file = TempFile::new(0);
        std::fs::remove_file(&file.0).unwrap();
        let e = target("").upload("a", &file.body(), "video/mp4", &Progress::default());
        assert!(e.unwrap_err().starts_with("couldn't read "));
    }

    /// Uploads a tiny PNG to the Pomf host at `SNAPR_POMF_URL`:
    /// `SNAPR_POMF_URL=https://... cargo test upload_to_pomf -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn upload_to_pomf() {
        let url = std::env::var("SNAPR_POMF_URL").expect("set SNAPR_POMF_URL");
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let progress = Progress::default();
        let t = PomfTarget {
            url,
            public_url: String::new(),
        };
        let link = t
            .upload("2026-10/test.png", &Body::Bytes(png.into()), "image/png", &progress)
            .unwrap();
        println!("{link}");
        assert_eq!(
            progress.sent.load(Ordering::Relaxed),
            progress.total.load(Ordering::Relaxed)
        );
    }

    #[test]
    fn replies() {
        let ok = |status: u16, body: &str| {
            let response = ureq::http::Response::builder()
                .status(status)
                .body(ureq::Body::builder().data(body.to_string()))
                .unwrap();
            target("").read_response(Ok(response))
        };
        assert_eq!(
            ok(
                200,
                r#"{"success":true,"files":[{"hash":"x","name":"a.png","url":"https:\/\/a.pomf.example\/q.png","size":3}]}"#
            ),
            Ok("https://a.pomf.example/q.png".into())
        );
        assert_eq!(
            ok(400, r#"{"success":false,"errorcode":400,"description":"No input file(s)"}"#),
            Err("400 Bad Request: No input file(s)".into())
        );
        assert_eq!(ok(200, r#"{"success":true,"files":[]}"#), Err("no file in the reply".into()));
        assert_eq!(
            ok(413, "<html>Too big</html>"),
            Err("413 Payload Too Large: <html>Too big</html>".into())
        );
    }
}
