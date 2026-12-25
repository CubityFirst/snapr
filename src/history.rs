//! The list of saved screenshots shown on the Recent page, stored in the
//! config folder as one line per screenshot (oldest first):
//! `path`, or `path<TAB>link<TAB>upload id<TAB>object key` once uploaded,
//! followed, if some of its uploads failed, by a field for each destination
//! that failed (by name), with any of the others left empty if there's no
//! link.

use std::path::{Path, PathBuf};

use crate::file_check::File;
use crate::settings::Settings;

/// How many entries the history file keeps.
const MAX_ENTRIES: usize = 500;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    /// Where it was uploaded, if it was.
    pub link: Option<String>,
    /// The uploaded object, so it can be deleted again. Missing for uploads
    /// recorded before this was kept.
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

fn file() -> Option<PathBuf> {
    Some(Settings::config_dir()?.join("history.txt"))
}

fn read() -> Vec<Entry> {
    let Some(text) = file().and_then(|f| std::fs::read_to_string(f).ok()) else {
        return Vec::new();
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(parse)
        .collect()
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
    let Some(path) = file() else { return };
    let start = entries.len().saturating_sub(MAX_ENTRIES);
    for old in &entries[..start] {
        crate::thumbnail_cache::forget(&old.path);
    }
    let text: String = entries[start..].iter().map(format).collect();
    if let Err(e) = crate::atomic::write(&path, text) {
        eprintln!("couldn't save history: {e}");
    }
}

/// Adds files uploaded side by side, with one write. `place` says where a
/// file comes among them, if it's been added: each goes where it would be if
/// they had been uploaded one after another, whichever was done first.
pub fn add_in_place(new: Vec<Entry>, place: &dyn Fn(&Path) -> Option<usize>) {
    let mut entries = read();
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
        .into_iter()
        .rev()
        .filter(|e| seen.insert(e.path.clone()))
        .collect()
}

pub fn add(path: &Path) {
    let mut entries = read();
    entries.retain(|e| e.path != path);
    entries.push(Entry::new(path.to_owned()));
    write(&entries);
}

/// Records where a screenshot was uploaded, or with `None`s that it no
/// longer is.
pub fn set_link(path: &Path, link: Option<&str>, remote: Option<Remote>) {
    let mut entries = read();
    let entry = match entries.iter().rposition(|e| e.path == path) {
        Some(i) => &mut entries[i],
        None if link.is_none() => return,
        None => {
            entries.push(Entry::new(path.to_owned()));
            entries.last_mut().expect("just pushed")
        }
    };
    entry.link = link.map(str::to_string);
    entry.remote = remote;
    write(&entries);
}

/// Records which destinations a file's uploads failed at (none, if they all
/// worked).
pub fn set_failed(path: &Path, failed: &[String]) {
    let mut entries = read();
    let entry = match entries.iter().rposition(|e| e.path == path) {
        Some(i) => &mut entries[i],
        None if failed.is_empty() => return,
        None => {
            entries.push(Entry::new(path.to_owned()));
            entries.last_mut().expect("just pushed")
        }
    };
    if entry.failed == failed {
        return;
    }
    entry.failed = failed.to_vec();
    write(&entries);
}

pub fn remove(path: &Path) {
    let mut entries = read();
    entries.retain(|e| e.path != path);
    write(&entries);
    crate::thumbnail_cache::forget(path);
}

/// Forgets every entry. The screenshots themselves are left alone.
pub fn clear() {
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

    /// Lines written before failures were kept still read the same.
    #[test]
    fn reads_older_lines() {
        let e = parse("/home/me/y.png\thttps://img.example.com/y.png\tpt5uva7kmher\ty.png");
        assert_eq!(e.remote.unwrap().key, "y.png");
        assert!(e.failed.is_empty());
        assert!(parse("/home/me/a.png").failed.is_empty());
    }
}
