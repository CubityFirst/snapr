//! `snapr upload`: uploads files to a destination set up in Settings and
//! prints their links, for scripts and AI agents. Keys stay in the
//! credential store (or on Linux a private file, see `secrets`); nothing but
//! the links is printed.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Arguments;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::RgbaImage;

use crate::history::{self, Entry, Remote};
use crate::settings::{Loaded, Settings, Upload};
use crate::side_by_side::{self, Ended, Ready};
use crate::upload::{Body, Target};
use crate::clipboard_upload::{self, Contents};
use crate::{interrupt, naming, output, policy, secrets};

const HELP: &str = "snapr upload - upload files and print their links

USAGE: snapr upload [OPTIONS] <FILE>...
       snapr upload [OPTIONS] --clipboard

Uploads each file to one destination from Settings and prints its link, one
per line, in the order given. They're added to Recent, as dropped files are.
Failures are reported on stderr, and the exit status is then 1.

--clipboard uploads what's on the clipboard, after any files given: files
copied in a file manager, an image (saved first, as a screenshot is, if
screenshots are saved) or text (as a .txt file).

Files are named by the destination's object key or file name, unless
--name is given. A file already in a bucket under that name is left alone
and reported as a failure, unless --force is given.

OPTIONS:
  -d, --destination <NAME>  Upload there (its name or id) instead of to the
                            Link from destination, or the first ticked one
  -n, --name <KEY>          Upload the file (only one) as this, e.g.
                            docs/shot.png; `/` makes folders, and the file's
                            extension is added if it has none. Pomf hosts
                            are sent it too, though most pick their own
  -f, --force               Replace a file already in the bucket under the
                            same name (Pomf hosts never replace anything)
  -c, --clipboard           Upload what's on the clipboard
  -l, --list                List the destinations, then exit
  -h, --help                Show this help";

/// Runs `snapr upload` with the arguments after `upload`; returns the exit
/// status.
pub fn upload(mut args: impl Iterator<Item = String>) -> i32 {
    let (mut files, mut wanted, mut list) = (Vec::new(), None, false);
    let (mut name, mut force, mut clipboard) = (None, false, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-d" | "--destination" => match args.next() {
                Some(name) => wanted = Some(name),
                None => return usage("--destination needs a destination's name"),
            },
            "-n" | "--name" => match args.next() {
                Some(n) => name = Some(n),
                None => return usage("--name needs a name to upload the file as"),
            },
            "-f" | "--force" => force = true,
            "-c" | "--clipboard" => clipboard = true,
            "-l" | "--list" => list = true,
            "-h" | "--help" => {
                say(format_args!("{HELP}"));
                return 0;
            }
            "--" => files.extend(args.by_ref().map(PathBuf::from)),
            s if s.starts_with('-') && s.len() > 1 => {
                return usage(&format!("unknown option: {s}"));
            }
            _ => files.push(PathBuf::from(arg)),
        }
    }

    let settings = match Settings::load() {
        (_, Loaded::Broken(e)) => return fail(&e),
        (s, _) => s,
    };
    if list {
        print_list(&settings);
        return 0;
    }
    let mut items: Vec<Item> = files.into_iter().map(Item::File).collect();
    // A clipboard that can't be read fails, as a file would, without
    // stopping the files given.
    let mut status = 0;
    if clipboard {
        // Its errors are written for snapr's window.
        let plain = |e: String| e.trim_start_matches("upload failed: ").to_owned();
        match clipboard_upload::read().map_err(plain) {
            Ok(Contents::Files(paths)) => items.extend(paths.into_iter().map(Item::File)),
            Ok(Contents::Image(image)) => items.push(Item::Image(image)),
            Ok(Contents::Text(text)) => items.push(Item::Text(text)),
            Err(e) if items.is_empty() => return fail(&e),
            Err(e) => {
                warn(format_args!("snapr upload: the clipboard: {e}"));
                status = 1;
            }
        }
    }
    if items.is_empty() {
        return usage("no files given");
    }
    if name.is_some() && items.len() > 1 {
        return usage("--name names one file, but more were given");
    }
    if let Some(n) = &name
        && object_name(n, "").is_none()
    {
        return usage(&format!("--name {n:?} has no name in it"));
    }
    if policy::uploads_disabled() {
        return fail(policy::UPLOADS_OFF);
    }
    let upload = match pick(&settings, wanted.as_deref()) {
        Ok(u) => u,
        Err(e) => return fail(&e),
    };
    let key = match upload.validate() {
        Ok(k) => k,
        Err(e) => return fail(&format!("destination {}: {e}", upload.name)),
    };
    let secret = if upload.needs_secret() {
        match secrets::for_command(upload) {
            Ok(Some(s)) => s,
            Ok(None) => {
                let hint = "no secret key stored; enter it in Settings";
                #[cfg(target_os = "linux")]
                let hint = match secrets::key_file(upload) {
                    Some(path) => format!("{hint}, or put it in {}", path.display()),
                    None => hint.to_owned(),
                };
                return fail(&format!("destination {}: {hint}", upload.name));
            }
            Err(e) => return fail(&format!("destination {}: {e}", upload.name)),
        }
    } else {
        String::new()
    };
    let sender = Sender {
        settings: &settings,
        upload: Arc::new(upload.clone()),
        target: upload.target(secret),
        key: &key,
        name: name.as_deref(),
        force,
        given: HashSet::new(),
    };
    interrupt::watch();
    let print = |line: Result<String, String>| match line {
        Ok(url) => say(format_args!("{url}")),
        Err(e) => {
            warn(format_args!("snapr upload: {e}"));
            status = 1;
        }
    };
    let stopped = sender.send_all(items, &interrupt::came, history::add_in_place, print);
    crate::upload::wait_for_clean_up();
    if stopped {
        interrupt::end();
    }
    status
}

/// Something to upload: a file, or what was on the clipboard.
enum Item {
    File(PathBuf),
    Image(RgbaImage),
    Text(String),
}

impl Item {
    /// What it's called in errors.
    fn name(&self) -> String {
        match self {
            Item::File(file) => file.display().to_string(),
            Item::Image(_) => "the clipboard's image".into(),
            Item::Text(_) => "the clipboard's text".into(),
        }
    }
}

/// An item ready to be named and sent.
struct Checked {
    /// The file, for Recent, if it is one.
    path: Option<PathBuf>,
    body: Body,
    ext: String,
    ctx: naming::Context,
    /// When it was first to be named.
    since: Instant,
}

/// How many files go to a bucket at the same time (see `side_by_side` for
/// what else limits it).
const AT_ONCE: usize = 16;
/// The same for Pomf hosts. They're small and public, and one that finds it
/// too much turns files away, which can't be tried again without risking
/// having them there twice.
const POMF_AT_ONCE: usize = 2;
/// How long to wait for a file's name to differ from those already given out.
const NEXT_TICK: Duration = Duration::from_millis(1100);

/// What uploads the items.
struct Sender<'a> {
    settings: &'a Settings,
    upload: Arc<Upload>,
    target: Target,
    key: &'a naming::Template,
    name: Option<&'a str>,
    force: bool,
    /// The names given out so far.
    given: HashSet<String>,
}

impl Sender<'_> {
    /// Uploads `items` side by side, and has `print` print each one's link or
    /// error in the order given. The files among them go in Recent, through
    /// `record`, as soon as they're uploaded. Returns whether `stop` ended it
    /// early.
    fn send_all(
        mut self,
        items: Vec<Item>,
        stop: &dyn Fn() -> bool,
        record: impl Fn(Vec<Entry>, &dyn Fn(&Path) -> Option<usize>),
        mut print: impl FnMut(Result<String, String>),
    ) -> bool {
        let bucket = matches!(self.target, Target::S3(_));
        let at_once = if bucket { AT_ONCE } else { POMF_AT_ONCE };
        if items.len() > 1 {
            self.target.share_connections(at_once);
        }
        let names: Vec<String> = items.iter().map(Item::name).collect();
        // Each file's path and object key, for Recent.
        let sent = RefCell::new(vec![None; items.len()]);
        // Where files in Recent come among the items.
        let mut places = HashMap::<PathBuf, usize>::new();
        let deletable = self.upload.deletable().then(|| self.upload.id.clone());
        let count = items.len();
        let mut items = items.into_iter();
        let mut unnamed = None;
        let prepare = |i: usize| {
            let mut item = match unnamed.take() {
                Some(item) => item,
                None => self.check(items.next().expect("one of them"))?,
            };
            let Some(object) = self.object_key(&mut item) else {
                unnamed = Some(item);
                return Ok(None);
            };
            let Checked { path, body, ext, .. } = item;
            sent.borrow_mut()[i] = path.map(|p| (p, object.clone()));
            // One that can't be read says so when it's sent.
            let len = body.len().unwrap_or(0);
            let (upload, target, force) = (self.upload.clone(), self.target.clone(), self.force);
            Ok(Some(Ready {
                name: bucket.then(|| object.clone()),
                len,
                held: self.target.held(len),
                send: Box::new(move |progress| {
                    upload.put(&target, &object, &body, output::content_type(&ext), force, progress)
                }),
            }))
        };
        let ended = |ended: &[Ended]| {
            let mut new = Vec::new();
            for (i, result) in ended {
                let Ok(url) = result else { continue };
                let Some((path, key)) = sent.borrow_mut()[*i].take() else { continue };
                // The same file given twice is listed where it's last.
                if places.get(&path).is_some_and(|p| p > i) {
                    continue;
                }
                places.insert(path.clone(), *i);
                new.retain(|e: &Entry| e.path != path);
                new.push(Entry {
                    link: Some(url.clone()),
                    remote: deletable.clone().map(|upload_id| Remote { upload_id, key }),
                    ..Entry::new(path)
                });
            }
            if !new.is_empty() {
                record(new, &|p| places.get(p).copied());
            }
        };
        let report = |i: usize, result: Result<String, String>| {
            print(result.map_err(|e| {
                let hint = if e.ends_with(crate::upload::EXISTS) {
                    " (--force replaces it)"
                } else {
                    ""
                };
                format!("{}: {e}{hint}", names[i])
            }));
        };
        side_by_side::run(count, at_once, stop, prepare, ended, report)
    }

    /// Checks there's something to send.
    fn check(&self, item: Item) -> Result<Checked, String> {
        match item {
            Item::File(file) => file_item(std::path::absolute(&file).map_err(|e| e.to_string())?),
            Item::Image(image) => self.image(&image),
            Item::Text(text) => {
                let mut ctx = naming::Context::new(chrono::Local::now());
                ctx.title = Some(clipboard_upload::TEXT_TITLE.into());
                Ok(bytes_item(text.into_bytes(), "txt", ctx))
            }
        }
    }

    /// An image from the clipboard: saved first as a screenshot would be, if
    /// they are, and then sent as that file; else sent as a PNG with nothing
    /// kept.
    fn image(&self, image: &RgbaImage) -> Result<Checked, String> {
        let mut ctx = naming::Context::new(chrono::Local::now());
        (ctx.width, ctx.height) = image.dimensions();
        if self.settings.save_to_folder {
            let naming = self.settings.naming()?;
            if naming.uses_counter() {
                ctx.counter = output::next_counter();
            }
            let path = naming.path_for(&ctx);
            let saved = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .map_err(|e| e.to_string())
                .and_then(|()| image.save(&path).map_err(|e| e.to_string()));
            if let Err(e) = saved {
                return Err(format!("couldn't save {}: {e}", path.display()));
            }
            return file_item(path);
        }
        let mut png = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| format!("couldn't encode it: {e}"))?;
        Ok(bytes_item(png, "png", ctx))
    }

    /// The object key: `--name` (checked before anything was sent), or else
    /// rendered from the destination's key template. `None` if it's better
    /// to ask again in a moment.
    fn object_key(&mut self, item: &mut Checked) -> Option<String> {
        if let Some(n) = self.name {
            return Some(object_name(n, &item.ext).expect("a name"));
        }
        if self.key.uses_counter() && item.ctx.counter == 0 {
            item.ctx.counter = output::next_counter();
        }
        let mut object = self.key.render_key(&item.ctx, &item.ext);
        // Files named by the second got names of their own when each took a
        // while to upload. Now they're quicker than that, so they wait for it.
        if self.key.ticks()
            && matches!(self.target, Target::S3(_))
            && self.given.contains(&object)
        {
            item.ctx.time = chrono::Local::now();
            object = self.key.render_key(&item.ctx, &item.ext);
            if self.given.contains(&object) && item.since.elapsed() < NEXT_TICK {
                return None;
            }
        }
        self.given.insert(object.clone());
        Some(object)
    }
}

/// A file, to be named as a dropped file would be.
fn file_item(path: PathBuf) -> Result<Checked, String> {
    if !path.is_file() {
        return Err("isn't a file".into());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut ctx = naming::Context::new(chrono::Local::now());
    ctx.title = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    if let Ok((w, h)) = image::image_dimensions(&path) {
        (ctx.width, ctx.height) = (w, h);
    }
    Ok(Checked {
        body: Body::File(path.clone()),
        path: Some(path),
        ext,
        ctx,
        since: Instant::now(),
    })
}

/// Something that isn't a file.
fn bytes_item(bytes: Vec<u8>, ext: &str, ctx: naming::Context) -> Checked {
    Checked {
        path: None,
        body: Body::Bytes(Arc::new(bytes)),
        ext: ext.into(),
        ctx,
        since: Instant::now(),
    }
}

/// The object key for `--name`: its folders tidied as a key template's are
/// (no empty ones or `..`), with `.ext` added if its last part has no
/// extension. `None` if nothing's left.
fn object_name(name: &str, ext: &str) -> Option<String> {
    let key = naming::components(name).collect::<Vec<_>>().join("/");
    if key.is_empty() {
        return None;
    }
    let last = key.rsplit('/').next().unwrap_or(&key);
    Some(match Path::new(last).extension() {
        None if !ext.is_empty() => format!("{key}.{ext}"),
        _ => key,
    })
}

/// The destination asked for by name or id (ticked or not), or else the
/// *Link from* one if it's ticked, or else the first ticked one.
fn pick<'a>(settings: &'a Settings, wanted: Option<&str>) -> Result<&'a Upload, String> {
    let uploads = &settings.uploads;
    if let Some(w) = wanted {
        return uploads
            .iter()
            .find(|u| u.id == w)
            .or_else(|| {
                uploads
                    .iter()
                    .find(|u| u.name.trim().eq_ignore_ascii_case(w.trim()))
            })
            .ok_or_else(|| format!("no destination called {w:?} (see snapr upload --list)"));
    }
    let ticked = || uploads.iter().filter(|u| u.enabled);
    ticked()
        .find(|u| u.id == settings.link_from)
        .or_else(|| ticked().next())
        .ok_or_else(|| "no upload destinations are ticked in Settings".into())
}

fn print_list(settings: &Settings) {
    if settings.uploads.is_empty() {
        say(format_args!(
            "No upload destinations; add one in Settings > Destinations."
        ));
        return;
    }
    let default = pick(settings, None).ok().map(|u| u.id.as_str());
    for u in &settings.uploads {
        let state = if Some(u.id.as_str()) == default {
            "default"
        } else if u.enabled {
            "ticked"
        } else {
            "not ticked"
        };
        say(format_args!("{}\t{:?}\t{state}\t{}", u.name, u.kind, u.id));
    }
}

/// Prints a line to stdout. Unlike `println!`, it doesn't panic once the
/// reader has gone, e.g. a Windows shell that didn't wait for snapr (a
/// windowed app there); the upload still happens.
fn say(line: Arguments) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

/// `say`, for stderr.
fn warn(line: Arguments) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

fn usage(msg: &str) -> i32 {
    warn(format_args!(
        "snapr upload: {msg} (see snapr upload --help)"
    ));
    2
}

fn fail(msg: &str) -> i32 {
    warn(format_args!("snapr upload: {msg}"));
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::UploadKind;
    use std::io::{BufRead, BufReader, Read};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn settings(uploads: &[(&str, bool)], link_from: &str) -> Settings {
        Settings {
            uploads: uploads
                .iter()
                .map(|&(name, enabled)| Upload {
                    id: name.to_lowercase(),
                    name: name.into(),
                    enabled,
                    ..Upload::default()
                })
                .collect(),
            link_from: link_from.into(),
            ..Settings::default()
        }
    }

    fn picked(s: &Settings, wanted: Option<&str>) -> Result<String, String> {
        pick(s, wanted).map(|u| u.name.clone())
    }

    #[test]
    fn picks_link_from_then_first_ticked() {
        let s = settings(&[("Off", false), ("A", true), ("B", true)], "b");
        assert_eq!(picked(&s, None).unwrap(), "B");
        let s = settings(&[("Off", false), ("A", true), ("B", true)], "off");
        assert_eq!(picked(&s, None).unwrap(), "A");
        let s = settings(&[("Off", false)], "");
        assert!(picked(&s, None).is_err());
    }

    #[test]
    fn names_objects() {
        let name = |n, ext| object_name(n, ext);
        assert_eq!(name("shot", "png").as_deref(), Some("shot.png"));
        assert_eq!(name("shot.jpg", "png").as_deref(), Some("shot.jpg"));
        assert_eq!(name("notes", "").as_deref(), Some("notes"));
        assert_eq!(name("/docs//a b/x.png", "png").as_deref(), Some("docs/a b/x.png"));
        assert_eq!(name(r"..\..\etc\x", "txt").as_deref(), Some("etc/x.txt"));
        assert_eq!(name("v1.2/readme", "md").as_deref(), Some("v1.2/readme.md"));
        assert_eq!(name(" / .. / ", "png"), None);
    }

    #[test]
    fn picks_by_id_or_name_even_unticked() {
        let mut s = settings(&[("Off", false), ("My R2", true)], "");
        s.uploads[1].id = "3f9a".into();
        assert_eq!(picked(&s, Some("off")).unwrap(), "Off");
        assert_eq!(picked(&s, Some("my r2")).unwrap(), "My R2");
        assert_eq!(picked(&s, Some("3f9a")).unwrap(), "My R2");
        assert!(picked(&s, Some("nope")).is_err());
    }

    /// A made-up host on this computer: a bucket that ignores conditions, as
    /// some do, and a Pomf host. A file whose name has `slow` in it takes a
    /// while to arrive, and `refused` is. Counts the connections made and the
    /// most requests there were at once.
    #[derive(Default)]
    struct Host {
        stored: Mutex<Vec<String>>,
        connections: AtomicUsize,
        now: AtomicUsize,
        most: AtomicUsize,
    }

    impl Host {
        fn start() -> (Arc<Self>, String) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            let host = Arc::new(Self::default());
            let h = host.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    h.connections.fetch_add(1, Ordering::Relaxed);
                    let h = h.clone();
                    std::thread::spawn(move || {
                        let mut r = BufReader::new(stream);
                        while h.answer(&mut r).is_some() {}
                    });
                }
            });
            (host, address)
        }

        fn answer(&self, r: &mut BufReader<TcpStream>) -> Option<()> {
            let (mut request, mut len) = (String::new(), 0);
            r.read_line(&mut request).ok().filter(|n| *n > 0)?;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).ok()?;
                let line = line.trim_end().to_ascii_lowercase();
                if line.is_empty() {
                    break;
                }
                if let Some(n) = line.strip_prefix("content-length:") {
                    len = n.trim().parse().ok()?;
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).ok()?;
            self.most.fetch_max(self.now.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
            let mut words = request.split(' ');
            let (method, path) = (words.next()?, words.next()?.to_owned());
            std::thread::sleep(Duration::from_millis(if path.contains("slow") { 150 } else { 5 }));
            let mut stored = self.stored.lock().unwrap();
            let (status, text) = match method {
                "HEAD" if stored.contains(&path) => ("200 OK", String::new()),
                "HEAD" => ("404 Not Found", String::new()),
                _ if path.contains("refused") => ("403 Forbidden", String::new()),
                "POST" => {
                    let link = String::from_utf8(body).unwrap().split("filename=\"").nth(1)?.split('"').next()?.to_owned();
                    ("200 OK", format!(r#"{{"success":true,"files":[{{"url":"https://pomf.example/{link}"}}]}}"#))
                }
                _ => {
                    stored.push(path);
                    ("200 OK", String::new())
                }
            };
            drop(stored);
            self.now.fetch_sub(1, Ordering::Relaxed);
            write!(r.get_mut(), "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{text}", text.len()).ok()
        }
    }

    /// What `snapr upload` prints for these files, and what's in Recent
    /// after.
    fn uploads(address: &str, kind: UploadKind, key: &str, force: bool, files: &[PathBuf]) -> (Vec<Result<String, String>>, Vec<Entry>) {
        let upload = Upload {
            id: "bench".into(),
            kind,
            endpoint: address.into(),
            bucket: "b".into(),
            access_key_id: "made-up".into(),
            public_url: if kind == UploadKind::S3 { "https://s3.example".into() } else { String::new() },
            path_style: true,
            ..Upload::default()
        };
        let sender = Sender {
            settings: &Settings::default(),
            target: upload.target("made-up".into()),
            upload: Arc::new(upload),
            key: &key.parse().unwrap(),
            name: None,
            force,
            given: HashSet::new(),
        };
        let recent = RefCell::new(Vec::new());
        let mut printed = Vec::new();
        let items = files.iter().cloned().map(Item::File).collect();
        let record = |new, place: &dyn Fn(&Path) -> Option<usize>| history::insert(&mut recent.borrow_mut(), new, place);
        assert!(!sender.send_all(items, &|| false, record, |line| printed.push(line)));
        (printed, recent.into_inner())
    }

    fn files(test: &str, names: &[&str]) -> Vec<PathBuf> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/cli-upload").join(test);
        let file = |name: &&str| {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if !name.contains("missing") {
                std::fs::write(&path, "made up").unwrap();
            }
            path
        };
        names.iter().map(file).collect()
    }

    /// Prints what uploading them one after another did.
    #[test]
    fn many_files_come_to_the_same_as_one_by_one() {
        let (host, address) = Host::start();
        let mut names = vec![
            "slow.txt", "a.txt", "b.txt", "missing.txt", "other/slow.txt", "a.txt", "refused.txt", "c.txt",
        ];
        let more: Vec<String> = (0..60).map(|i| format!("shot {i}.txt")).collect();
        names.extend(more.iter().map(String::as_str));
        let files = files("many", &names);
        let (printed, recent) = uploads(&address, UploadKind::S3, "%t", false, &files);

        let (mut taken, mut links) = (HashSet::new(), Vec::new());
        for (name, (file, line)) in names.iter().zip(files.iter().zip(&printed)) {
            let name = name.rsplit('/').next().unwrap();
            let expected = if name.contains("missing") {
                Err("isn't a file".into())
            } else if name.contains("refused") {
                Err("403 Forbidden: no details".into())
            } else if !taken.insert(name) {
                Err(format!("{name} is already in the bucket (--force replaces it)"))
            } else {
                Ok(format!("https://s3.example/{}", name.replace(' ', "%20")))
            };
            let expected = expected.map_err(|e: String| format!("{}: {e}", file.display()));
            assert_eq!(*line, expected);
            if let Ok(link) = expected {
                links.push((file.clone(), Some(link), Some(name.to_owned())));
            }
        }
        assert_eq!(printed.len(), files.len());
        let recent: Vec<_> = recent.into_iter().map(|e| (e.path, e.link, e.remote.map(|r| r.key))).collect();
        assert_eq!(recent, links);
        let most = host.most.load(Ordering::Relaxed);
        assert!((2..=AT_ONCE).contains(&most), "{most}");
        // Two requests each, over connections kept from file to file.
        assert!(host.connections.load(Ordering::Relaxed) <= AT_ONCE);
    }

    #[test]
    fn a_name_given_twice_goes_to_the_last_with_force() {
        let (host, address) = Host::start();
        let files = files("force", &["slow.txt", "other/slow.txt", "a.txt", "a.txt"]);
        let (printed, recent) = uploads(&address, UploadKind::S3, "%t", true, &files);
        assert!(printed.iter().all(Result::is_ok), "{printed:?}");
        // Each was there before the next with its name was sent.
        assert_eq!(host.stored.lock().unwrap().iter().filter(|p| p.contains("slow")).count(), 2);
        assert_eq!(recent.iter().map(|e| &e.path).collect::<Vec<_>>(), [&files[0], &files[1], &files[3]]);
    }

    /// They had different names when each took a while.
    #[test]
    fn files_named_by_the_clock_wait_for_a_name_of_their_own() {
        let (_host, address) = Host::start();
        let files = files("clock", &["a.txt", "b.txt", "c.txt"]);
        for key in ["%h-%mi-%s", "%s %ms"] {
            let (printed, _) = uploads(&address, UploadKind::S3, key, false, &files);
            assert!(printed.iter().all(Result::is_ok), "{printed:?}");
        }
    }

    /// However long a busy computer takes to ask again, it's named by the
    /// time it is then.
    #[test]
    fn a_file_that_waited_is_named_by_the_time_now() {
        let upload = Upload { endpoint: "http://127.0.0.1:1".into(), bucket: "b".into(), ..Upload::default() };
        let mut item = bytes_item(Vec::new(), "txt", naming::Context::new(chrono::Local::now()));
        item.ctx.time -= chrono::Duration::seconds(5);
        item.since = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
        let key = "%h-%mi-%s".parse::<naming::Template>().unwrap();
        let taken = key.render_key(&item.ctx, "txt");
        let mut sender = Sender {
            settings: &Settings::default(),
            target: upload.target(String::new()),
            upload: Arc::new(upload),
            key: &key,
            name: None,
            force: false,
            given: HashSet::from([taken.clone()]),
        };
        assert_ne!(sender.object_key(&mut item).unwrap(), taken);
    }

    #[test]
    fn a_pomf_host_gets_fewer_at_once() {
        let (host, address) = Host::start();
        let names: Vec<String> = (0..12).map(|i| format!("{i}.txt")).collect();
        let files = files("pomf", &names.iter().map(String::as_str).collect::<Vec<_>>());
        let (printed, recent) = uploads(&address, UploadKind::Pomf, "%t", false, &files);
        let links: Vec<_> = names.iter().map(|n| Ok(format!("https://pomf.example/{n}"))).collect();
        assert_eq!(printed, links);
        assert_eq!(recent.len(), 12);
        assert!(recent.iter().all(|e| e.remote.is_none()));
        assert!(host.most.load(Ordering::Relaxed) <= POMF_AT_ONCE);
    }
}
