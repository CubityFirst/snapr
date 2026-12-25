//! Crash-safe file saves: the new contents go to a temporary file beside the
//! old, which is replaced only once they're all on disk. A crash or power cut
//! mid-save leaves the old file as it was, never an empty or half-written one.

use std::io::{Error, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Files whose contents haven't been seen: they couldn't be read or copied
/// (see `keep_broken`), or weren't there, as when their drive is connected
/// after snapr starts. `write` keeps a copy of what it finds.
static UNKEPT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The text in a file that's going to be saved over, or `None` if there
/// isn't one. Any error means there is, so what's in it mustn't be lost: see
/// `keep_broken`.
pub fn read(path: &Path) -> std::io::Result<Option<String>> {
    // As in `write`, it can be held open for a moment.
    read_with(path, || std::thread::sleep(std::time::Duration::from_millis(20)))
}

/// `read`, calling `wait` before each new try.
fn read_with(path: &Path, mut wait: impl FnMut()) -> std::io::Result<Option<String>> {
    let mut tries = 0;
    loop {
        match std::fs::read_to_string(path) {
            Ok(text) => return Ok(Some(text)),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                set_unkept(path, true);
                return Ok(None);
            }
            Err(e) if e.kind() == ErrorKind::InvalidData || tries == 5 => return Err(e),
            Err(_) => {
                tries += 1;
                wait();
            }
        }
    }
}

fn set_unkept(path: &Path, is: bool) {
    let mut unkept = UNKEPT.lock().unwrap();
    unkept.retain(|p| p != path);
    if is {
        unkept.push(path.to_owned());
    }
}

/// Writes `contents` to `path`, creating its folder if need be. Fails while
/// there's something at `path` that `keep_broken` still couldn't copy.
pub fn write(path: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    let unkept = UNKEPT.lock().unwrap().iter().any(|p| p == path);
    if unkept && path.try_exists().unwrap_or(true) && keep_broken(path).is_none() {
        return Err(Error::other("what's in it couldn't be read, so it isn't replaced"));
    }
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
    if let Some(dir) = dir {
        std::fs::create_dir_all(dir)?;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(contents.as_ref())?;
        file.sync_all()
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // A virus scanner or backup can hold the old file open for a moment,
    // and Windows won't replace it until it's let go.
    let mut tries = 0;
    loop {
        match std::fs::rename(&tmp, path) {
            Ok(()) => {
                if unkept {
                    set_unkept(path, false);
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && tries < 5 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
}

/// Keeps a copy of a file that couldn't be read, as `<name>.broken` beside
/// it, before it's saved over with defaults. Returns the copy's name. If it
/// can't be copied either, `write` leaves the file alone until it can.
pub fn keep_broken(path: &Path) -> Option<String> {
    keep(path, std::fs::read(path).ok().as_deref())
}

/// `keep_broken`, given what's in the file (`None` if that isn't known).
pub fn keep(path: &Path, contents: Option<&[u8]>) -> Option<String> {
    let name = contents.and_then(|c| copy_beside(path, c));
    set_unkept(path, name.is_none());
    name
}

/// Writes `contents` as `<name>.broken`, or `<name>.2.broken` and so on: a
/// copy that's there already may be the only one of something else. Returns
/// its name, or that of one that's the same.
fn copy_beside(path: &Path, contents: &[u8]) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    for n in 1.. {
        let copy = if n == 1 { format!("{name}.broken") } else { format!("{name}.{n}.broken") };
        let to = path.with_file_name(&copy);
        match std::fs::File::create_new(&to) {
            Ok(mut file) => {
                let written = file.write_all(contents).and_then(|()| file.sync_all());
                if written.is_err() {
                    drop(file);
                    let _ = std::fs::remove_file(&to);
                }
                return written.is_ok().then_some(copy);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                if std::fs::read(&to).is_ok_and(|c| c == contents) {
                    return Some(copy);
                }
            }
            Err(_) => return None,
        }
    }
    None
}

/// What became of a file that couldn't be read, to follow its name in the
/// error: keeps a copy, as `keep_broken` does.
pub fn kept(path: &Path) -> String {
    match keep_broken(path) {
        Some(name) => format!(" (it's kept as {name})"),
        None => " (it won't be saved over until it can be)".into(),
    }
}

/// Runs `f` while `path` can't be read, as when another program has it open.
/// `false` if there's no stopping this user reading it (root).
#[cfg(test)]
pub fn while_unreadable(path: &Path, f: impl FnOnce()) -> bool {
    #[cfg(windows)]
    let _held = {
        use std::os::windows::fs::OpenOptionsExt;
        // Shared for deleting only, so that it can still be replaced.
        const FILE_SHARE_DELETE: u32 = 4;
        let mut hold = std::fs::OpenOptions::new();
        hold.read(true).share_mode(FILE_SHARE_DELETE);
        // A virus scanner can be looking at a file that's just been written.
        (0..200)
            .find_map(|_| hold.open(path).inspect_err(|_| std::thread::sleep(std::time::Duration::from_millis(20))).ok())
            .expect("let go of within a few seconds")
    };
    #[cfg(unix)]
    let allow = |mode| {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    };
    #[cfg(unix)]
    allow(0o000);
    let unreadable = std::fs::read(path).is_err();
    if unreadable {
        f();
    }
    #[cfg(unix)]
    allow(0o600);
    unreadable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_the_file_and_leaves_nothing_behind() {
        let dir = std::env::temp_dir().join(format!("snapr-atomic-{}", fastrand::u64(..)));
        let path = dir.join("nested").join("config.toml");
        write(&path, "one").unwrap();
        write(&path, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        let files: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files, ["config.toml"]);

        assert_eq!(keep_broken(&path).as_deref(), Some("config.toml.broken"));
        assert_eq!(std::fs::read_to_string(dir.join("nested/config.toml.broken")).unwrap(), "two");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One that can't be read isn't replaced until there's a copy of it.
    #[test]
    fn leaves_a_file_it_cant_keep_alone() {
        let dir = std::env::temp_dir().join(format!("snapr-atomic-{}", fastrand::u64(..)));
        let path = dir.join("config.toml");
        assert_eq!(read(&path).unwrap(), None);
        write(&path, "one").unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some("one"));
        while_unreadable(&path, || {
            assert!(read(&path).is_err());
            assert_eq!(keep_broken(&path), None);
            assert!(write(&path, "two").is_err());
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one");
        write(&path, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Held open for a moment, as by a backup or a virus scanner.
    #[test]
    fn waits_for_a_file_thats_let_go_of() {
        let dir = std::env::temp_dir().join(format!("snapr-atomic-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&dir).unwrap();
        // A folder can't be read as a file, until there's a file instead.
        let path = dir.join("config.toml");
        std::fs::create_dir(&path).unwrap();
        let mut waits = 0;
        let text = read_with(&path, || {
            waits += 1;
            if waits == 3 {
                std::fs::remove_dir(&path).unwrap();
                std::fs::write(&path, "one").unwrap();
            }
        });
        assert_eq!((text.unwrap().as_deref(), waits), (Some("one"), 3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// As when the drive it's on is connected after snapr starts.
    #[test]
    fn keeps_a_file_that_turns_up_later() {
        let dir = std::env::temp_dir().join(format!("snapr-atomic-{}", fastrand::u64(..)));
        let path = dir.join("stats.toml");
        assert_eq!(read(&path).unwrap(), None);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "a year of it").unwrap();
        // Only the first time: after that it's what was written here.
        for new in ["a day of it", "two days of it"] {
            write(&path, new).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), new);
            assert_eq!(std::fs::read_to_string(dir.join("stats.toml.broken")).unwrap(), "a year of it");
            assert!(!dir.join("stats.toml.2.broken").exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Going wrong again doesn't cost what was kept the first time.
    #[test]
    fn copies_dont_replace_earlier_ones() {
        let dir = std::env::temp_dir().join(format!("snapr-atomic-{}", fastrand::u64(..)));
        let path = dir.join("stats.toml");
        for (contents, copy) in [
            ("a year of it", "stats.toml.broken"),
            ("a day of it", "stats.toml.2.broken"),
            ("a year of it", "stats.toml.broken"),
            ("a week of it", "stats.toml.3.broken"),
        ] {
            write(&path, contents).unwrap();
            assert_eq!(keep_broken(&path).as_deref(), Some(copy));
            assert_eq!(std::fs::read_to_string(dir.join(copy)).unwrap(), contents);
        }
        // The same copy will do, even one that can't be written to.
        let first = dir.join("stats.toml.broken");
        let mut read_only = std::fs::metadata(&first).unwrap().permissions();
        read_only.set_readonly(true);
        std::fs::set_permissions(&first, read_only.clone()).unwrap();
        write(&path, "a year of it").unwrap();
        assert_eq!(keep_broken(&path).as_deref(), Some("stats.toml.broken"));
        #[allow(clippy::permissions_set_readonly_false)]
        read_only.set_readonly(false);
        std::fs::set_permissions(&first, read_only).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
