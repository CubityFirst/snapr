//! The list of saved screenshots shown on the Recent page, stored in the
//! config folder as one line per screenshot (oldest first):
//! `path`, or `path<TAB>link<TAB>upload id<TAB>object key` once uploaded,
//! followed, if some of its uploads failed, by a field for each destination
//! that failed (by name), with any of the others left empty if there's no
//! link.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::file_check::File;
use crate::settings::Settings;

/// How many entries the history file keeps.
const MAX_ENTRIES: usize = 500;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    /// Where it was uploaded, if it was.
    pub link: Option<String>,
    /// The uploaded object, so it can be deleted again. `None` if it
    /// wasn't uploaded, or its destination can't delete (Pomf).
    pub remote: Option<Remote>,
    /// The destinations its last uploads failed at, by name.
    pub failed: Vec<String>,
}

impl Entry {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            link: None,
            remote: None,
            failed: Vec::new(),
        }
    }
}

/// An uploaded object: the destination's id in the settings, and its key.
#[derive(Debug, Clone, PartialEq)]
pub struct Remote {
    pub upload_id: String,
    pub key: String,
}

/// Something to change in the list.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Files were saved or dropped, the last one newest.
    Added(Vec<PathBuf>),
    /// Where a screenshot was uploaded, or with `None`s that it no longer is.
    Linked(PathBuf, Option<String>, Option<Remote>),
    /// Which destinations a file's uploads failed at (none, if they all
    /// worked).
    Failed(PathBuf, Vec<String>),
}

/// Held while the list is changed, as the window and the output thread both
/// do.
fn lock() -> MutexGuard<'static, ()> {
    static CHANGING: Mutex<()> = Mutex::new(());
    CHANGING.lock().unwrap_or_else(|e| e.into_inner())
}

fn file() -> Option<PathBuf> {
    Some(Settings::config_dir()?.join("history.txt"))
}

/// The list, or `None` if it's there but can't be read: it mustn't then be
/// written, as that would leave only what's new.
fn read() -> Option<Vec<Entry>> {
    file().map_or_else(|| Some(Vec::new()), |path| read_from(&path))
}

fn read_from(path: &Path) -> Option<Vec<Entry>> {
    let text = match crate::atomic::read(path) {
        Ok(text) => text.unwrap_or_default(),
        // One odd line doesn't cost the rest.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            let bytes = std::fs::read(path).ok()?;
            // These bytes, as another thread may be writing it anew.
            let kept = crate::atomic::keep(path, Some(&bytes));
            eprintln!("history isn't all UTF-8 (kept as it was: {kept:?})");
            String::from_utf8_lossy(&bytes).into_owned()
        }
        Err(e) => {
            eprintln!("couldn't read history, so it's left as it is: {e}");
            return None;
        }
    };
    Some(text.lines().filter(|l| !l.trim().is_empty()).map(parse).collect())
}

fn parse(line: &str) -> Entry {
    let mut fields = line.splitn(5, '\t');
    let path = fields.next().unwrap_or_default();
    let link = fields.next().filter(|l| !l.is_empty()).map(str::to_string);
    let remote = match (fields.next(), fields.next()) {
        (Some(id), Some(key)) if !id.is_empty() && !key.is_empty() => Some(Remote {
            upload_id: id.to_string(),
            key: key.to_string(),
        }),
        _ => None,
    };
    let failed = fields
        .next()
        .into_iter()
        .flat_map(|f| f.split('\t'))
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect();
    Entry {
        path: path.into(),
        link,
        remote,
        failed,
    }
}

fn format(e: &Entry) -> String {
    let mut fields = vec![e.path.display().to_string()];
    if let Some(link) = &e.link {
        fields.push(link.clone());
    }
    if let Some(r) = e.remote.as_ref().filter(|_| e.link.is_some()) {
        fields.extend([r.upload_id.clone(), r.key.clone()]);
    }
    if !e.failed.is_empty() {
        fields.resize(4, String::new());
        // A tab in a name would split it in two.
        fields.extend(e.failed.iter().map(|n| n.replace(['\t', '\r', '\n'], " ")));
    }
    fields.join("\t") + "\n"
}

fn write(entries: &[Entry]) {
    if let Some(path) = file() {
        write_to(&path, entries);
    }
}

fn write_to(path: &Path, entries: &[Entry]) {
    let start = entries.len().saturating_sub(MAX_ENTRIES);
    for old in &entries[..start] {
        crate::thumbnail_cache::forget(&old.path);
    }
    let text: String = entries[start..].iter().map(format).collect();
    if let Err(e) = crate::atomic::write(path, text) {
        eprintln!("couldn't save history: {e}");
    }
}

/// Adds files uploaded side by side, with one write. `place` says where a
/// file comes among them, if it's been added: each goes where it would be if
/// they had been uploaded one after another, whichever was done first.
pub fn add_in_place(new: Vec<Entry>, place: &dyn Fn(&Path) -> Option<usize>) {
    let Some(mut entries) = read() else { return };
    insert(&mut entries, new, place);
    write(&entries);
}

/// [`add_in_place`], to a list in memory.
pub(crate) fn insert(entries: &mut Vec<Entry>, new: Vec<Entry>, place: &dyn Fn(&Path) -> Option<usize>) {
    entries.retain(|e| new.iter().all(|n| n.path != e.path));
    for n in new {
        let later = entries.iter().position(|e| place(&e.path) > place(&n.path));
        entries.insert(later.unwrap_or(entries.len()), n);
    }
}

/// Whether there's no history file yet, i.e. snapr hasn't saved anything.
pub fn is_new() -> bool {
    file().is_none_or(|f| !f.exists())
}

/// Every screenshot, newest first, including any deleted since: looking for
/// the files can take long, so that's done in the background (see
/// `file_check`).
pub fn load() -> Vec<Entry> {
    let mut seen = std::collections::HashSet::new();
    read()
        .unwrap_or_default()
        .into_iter()
        .rev()
        .filter(|e| seen.insert(e.path.clone()))
        .collect()
}

pub fn add(path: &Path) {
    save(vec![Change::Added(vec![path.to_owned()])]);
}

/// Leaves what adding them one by one would: each once, where it's last.
fn push_all(entries: &mut Vec<Entry>, paths: &[PathBuf]) {
    let mut new = HashSet::new();
    let mut added: Vec<_> = paths.iter().rev().filter(|p| new.insert(p.as_path())).collect();
    added.reverse();
    entries.retain(|e| !new.contains(e.path.as_path()));
    entries.extend(added.into_iter().cloned().map(Entry::new));
}

/// Records where a screenshot was uploaded, or with `None`s that it no
/// longer is.
pub fn set_link(path: &Path, link: Option<&str>, remote: Option<Remote>) {
    save(vec![Change::Linked(path.to_owned(), link.map(str::to_string), remote)]);
}

/// Makes changes, in order, with one write (or none, if nothing's changed).
pub fn save(changes: Vec<Change>) {
    let _lock = lock();
    if let Some(path) = file() {
        save_to(&path, changes);
    }
}

fn save_to(path: &Path, changes: Vec<Change>) {
    let Some(mut entries) = read_from(path) else { return };
    let mut changed = false;
    for change in changes {
        changed |= apply(&mut entries, change);
    }
    if changed {
        write_to(path, &entries);
    }
}

/// Returns whether it changed anything.
fn apply(entries: &mut Vec<Entry>, change: Change) -> bool {
    let (path, nothing) = match &change {
        Change::Added(paths) => {
            push_all(entries, paths);
            return true;
        }
        Change::Linked(path, link, _) => (path, link.is_none()),
        Change::Failed(path, failed) => (path, failed.is_empty()),
    };
    // Those past the limit go when it's written, so they don't count.
    let start = entries.len().saturating_sub(MAX_ENTRIES);
    let i = match entries[start..].iter().rposition(|e| e.path == *path) {
        Some(i) => start + i,
        None if nothing => return false,
        None => {
            entries.push(Entry::new(path.clone()));
            entries.len() - 1
        }
    };
    let entry = &mut entries[i];
    match change {
        Change::Linked(_, link, remote) => (entry.link, entry.remote) = (link, remote),
        Change::Failed(_, failed) if entry.failed == failed => return false,
        Change::Failed(_, failed) => entry.failed = failed,
        Change::Added(_) => unreachable!("done above"),
    }
    true
}

pub fn remove(path: &Path) {
    let _lock = lock();
    if let Some(mut entries) = read() {
        entries.retain(|e| e.path != path);
        write(&entries);
    }
    crate::thumbnail_cache::forget(path);
}

/// Forgets every entry. The screenshots themselves are left alone.
pub fn clear() {
    let _lock = lock();
    write(&[]);
    crate::thumbnail_cache::forget_all();
}

/// Screenshots and recordings in the save folder (and up to three levels of sub-folders), newest
/// first, for when there's no history file yet. Gives up once `wanted` says
/// no.
pub fn scan(folder: &Path, limit: usize, wanted: &dyn Fn() -> bool) -> Vec<(PathBuf, File)> {
    type Found = (std::time::SystemTime, PathBuf, File);
    fn walk(dir: &Path, depth: u32, wanted: &dyn Fn() -> bool, out: &mut Vec<Found>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if !wanted() {
                return;
            }
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() && depth < 3 {
                walk(&path, depth + 1, wanted, out);
            } else if meta.is_file()
                && matches!(
                    crate::thumbnail::kind(&path),
                    crate::thumbnail::Kind::Image | crate::thumbnail::Kind::Video
                )
            {
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                out.push((modified, path, File::found(&meta)));
            }
        }
    }
    let mut found = Vec::new();
    walk(folder, 0, wanted, &mut found);
    found.sort_by_key(|(t, ..)| std::cmp::Reverse(*t));
    found.into_iter().take(limit).map(|(_, p, f)| (p, f)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list that can't be read, or not all of it, isn't replaced by just
    /// what's new.
    #[test]
    fn history_that_cant_be_read_isnt_lost() {
        let dir = std::env::temp_dir().join(format!("snapr-history-{}", fastrand::u64(..)));
        let path = dir.join("history.txt");
        let add = |name: &str| save_to(&path, vec![Change::Added(vec![name.into()])]);
        let paths = || read_from(&path).unwrap().into_iter().map(|e| e.path).collect::<Vec<_>>();
        let old = b"one.png\nf\xfcr.png\ttwo\nthree.png\n";
        crate::atomic::write(&path, old).unwrap();
        add("four.png");
        assert_eq!(paths(), ["one.png", "f\u{fffd}r.png", "three.png", "four.png"].map(PathBuf::from));
        assert_eq!(std::fs::read(dir.join("history.txt.broken")).unwrap(), old);

        crate::atomic::while_unreadable(&path, || add("five.png"));
        assert_eq!(paths().len(), 4);
        add("six.png");
        assert_eq!(paths().len(), 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_uploaded_side_by_side_are_kept_in_the_order_given() {
        let entry = |name: String| Entry::new(name.into());
        // Two were there already.
        let before = || vec![entry("file 3".into()), entry("old".into()), entry("file 0".into())];
        let mut one_by_one = before();
        for i in 0..8 {
            one_by_one.retain(|e| e.path != Path::new(&format!("file {i}")));
            one_by_one.push(entry(format!("file {i}")));
        }
        for done in [vec![vec![0, 1, 2, 3, 4, 5, 6, 7]], vec![vec![5, 1], vec![7, 0, 6], vec![2], vec![4, 3]]] {
            let mut entries = before();
            let mut added = Vec::new();
            for batch in done {
                added.extend(batch.iter().copied());
                let place = |p: &Path| {
                    let i = p.to_str()?.strip_prefix("file ")?.parse().ok()?;
                    added.contains(&i).then_some(i)
                };
                insert(&mut entries, batch.iter().map(|i| entry(format!("file {i}"))).collect(), &place);
            }
            assert_eq!(entries, one_by_one);
        }
    }

    #[test]
    fn lines_round_trip() {
        for e in [
            Entry::new("C:\\shots\\a b.png".into()),
            Entry {
                path: "/home/me/x.png".into(),
                link: Some("https://img.example.com/2026-10/x.png".into()),
                remote: None,
                failed: Vec::new(),
            },
            Entry {
                path: "/home/me/y.png".into(),
                link: Some("https://img.example.com/y.png".into()),
                remote: Some(Remote {
                    upload_id: "pt5uva7kmher".into(),
                    key: "y.png".into(),
                }),
                failed: Vec::new(),
            },
            // Failed everywhere.
            Entry {
                failed: vec!["Cloudflare R2".into(), "catbox".into()],
                ..Entry::new("/home/me/z.png".into())
            },
            // Failed at one, linked from another that can't delete.
            Entry {
                link: Some("https://files.catbox.moe/abc.png".into()),
                failed: vec!["Cloudflare R2".into()],
                ..Entry::new("/home/me/w.png".into())
            },
            // Failed at one, linked from another that can.
            Entry {
                link: Some("https://img.example.com/v.png".into()),
                remote: Some(Remote {
                    upload_id: "pt5uva7kmher".into(),
                    key: "v.png".into(),
                }),
                failed: vec!["catbox".into()],
                ..Entry::new("/home/me/v.png".into())
            },
        ] {
            assert_eq!(parse(format(&e).trim_end_matches('\n')), e);
        }
    }

    /// What each change did when it was written on its own.
    fn one_by_one(entries: &mut Vec<Entry>, change: &Change) {
        match change.clone() {
            Change::Added(paths) => {
                for path in paths {
                    entries.retain(|e| e.path != path);
                    entries.push(Entry::new(path));
                    limit(entries);
                }
            }
            Change::Linked(path, link, remote) => match entries.iter_mut().rfind(|e| e.path == path) {
                Some(e) => (e.link, e.remote) = (link, remote),
                None if link.is_none() => {}
                None => entries.push(Entry { link, remote, ..Entry::new(path) }),
            },
            Change::Failed(path, failed) => match entries.iter_mut().rfind(|e| e.path == path) {
                Some(e) => e.failed = failed,
                None if failed.is_empty() => {}
                None => entries.push(Entry { failed, ..Entry::new(path) }),
            },
        }
        limit(entries);
    }

    fn limit(entries: &mut Vec<Entry>) {
        entries.drain(..entries.len().saturating_sub(MAX_ENTRIES));
    }

    #[test]
    fn one_write_leaves_the_same_list_as_one_each() {
        let mut rng = fastrand::Rng::with_seed(7);
        for before in [0, 10, MAX_ENTRIES - 3, MAX_ENTRIES] {
            for size in [1, 40, 700] {
                let mut each: Vec<_> = (0..before).map(|i| Entry::new(format!("old {i}").into())).collect();
                let mut together = each.clone();
                for _ in 0..2 {
                    let changes: Vec<_> = (0..size)
                        .map(|_| {
                            let kind = if rng.bool() { "old" } else { "new" };
                            let path = PathBuf::from(format!("{kind} {}", rng.usize(..600)));
                            match rng.u8(..3) {
                                0 => Change::Added(vec![path]),
                                1 => Change::Linked(path, rng.bool().then(|| format!("https://{}", rng.u8(..))), None),
                                _ => Change::Failed(path, vec!["R2".into(); rng.usize(..2)]),
                            }
                        })
                        .collect();
                    for c in changes {
                        one_by_one(&mut each, &c);
                        apply(&mut together, c);
                    }
                    limit(&mut together);
                    assert_eq!(together, each);
                    // Files dropped together, some of them twice.
                    let drop: Vec<_> = (0..size).map(|_| PathBuf::from(format!("old {}", rng.usize(..600)))).collect();
                    one_by_one(&mut each, &Change::Added(drop.clone()));
                    apply(&mut together, Change::Added(drop));
                    limit(&mut together);
                    assert_eq!(together, each);
                }
            }
        }
    }

    /// Lines written before failures were kept still read the same.
    #[test]
    fn reads_older_lines() {
        let e = parse("/home/me/y.png\thttps://img.example.com/y.png\tpt5uva7kmher\ty.png");
        assert_eq!(e.remote.unwrap().key, "y.png");
        assert!(e.failed.is_empty());
        assert!(parse("/home/me/a.png").failed.is_empty());
    }
}
