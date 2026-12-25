//! Moves an MP4's index (`moov`) in front of its media data (`mdat`), like
//! FFmpeg's `-movflags +faststart`, so playback can start before the whole
//! file has downloaded. The index's chunk offsets (`stco`/`co64`) are moved
//! along with the data they point at.
//!
//! That copies the whole file, which takes seconds for a long recording, so
//! recordings leave room at the start for the index (`start`), and big ones
//! get it copied in there. Small ones are still copied, without the room.

#![cfg_attr(not(windows), allow(dead_code))]

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// A top-level box: its type, and where it is in the file (header included).
struct Mp4Box {
    kind: [u8; 4],
    start: u64,
    len: u64,
}

/// Where the rest of a recording begins after `start`. The index takes about
/// 630 bytes a second (30 fps with sound), so this lasts for 1.8 hours.
pub const ROOM: u64 = 4 << 20;

/// From this size on, `ROOM` is worth wasting (at most 1/16 of the file).
const FILL_FROM: u64 = 16 * ROOM;

const FTYP: [u8; 24] = *b"\0\0\0\x18ftypmp42\0\0\0\0mp41isom";

/// What a recording starts with: a file type (what Media Foundation writes)
/// and the header of a `free` box, which players skip, up to `ROOM`.
pub fn start() -> Vec<u8> {
    [&FTYP[..], &free_header(ROOM - FTYP.len() as u64)].concat()
}

fn free_header(len: u64) -> [u8; 8] {
    let mut header = *b"\0\0\0\0free";
    header[..4].copy_from_slice(&(len as u32).to_be_bytes());
    header
}

/// How many of `boxes` are only there to leave room (see `start`).
fn room_boxes(boxes: &[Mp4Box]) -> usize {
    match boxes {
        [ftyp, free, ..] if &ftyp.kind == b"ftyp" && &free.kind == b"free" && free.start + free.len == ROOM => 2,
        _ => 0,
    }
}

/// Puts the index of `path` first. Files that already have it first (or
/// have no media data) are left as they are, and those it fails on still
/// play.
pub fn apply(path: &Path) -> io::Result<()> {
    if std::fs::metadata(path)?.len() >= FILL_FROM {
        // Fails if the index is too big for the room.
        fill(path).or_else(|_| rewrite(path))
    } else {
        // Without the disk space for another copy, better a bigger file.
        rewrite(path).or_else(|e| fill(path).map_err(|_| e))
    }
}

/// Copies the index into the room at the start of `path`. The media data
/// stays where it is, so its offsets do too.
fn fill(path: &Path) -> io::Result<()> {
    let mut file = File::options().read(true).write(true).open(path)?;
    let boxes = top_level(&mut file)?;
    let (ftyp, moov) = match &boxes[room_boxes(&boxes)..] {
        [ftyp, .., mdat, moov]
            if ftyp.start == ROOM && &ftyp.kind == b"ftyp" && &mdat.kind == b"mdat" && &moov.kind == b"moov" =>
        {
            (ftyp, moov)
        }
        _ => return Err(invalid("no room for the index")),
    };
    let mut first = Vec::new();
    for b in [ftyp, moov] {
        file.seek(SeekFrom::Start(b.start))?;
        if (&mut file).take(b.len).read_to_end(&mut first)? as u64 != b.len {
            return Err(invalid("the file ended early"));
        }
    }
    // A new `free` box takes the rest, with the file type that's now first.
    let end = ftyp.start + ftyp.len;
    if first.len() as u64 + 8 > ROOM {
        return Err(invalid("the index is too big for the room"));
    }
    first.extend(free_header(end - first.len() as u64));

    // The file plays at every step, should snapr or the PC stop halfway:
    // all but the first sector goes into the old `free` box, unseen, then
    // the first sector (which a disk writes whole) makes it the index, and
    // only then does the index at the end go.
    let (sector, rest) = first.split_at(first.len().min(512));
    file.seek(SeekFrom::Start(sector.len() as u64))?;
    file.write_all(rest)?;
    file.sync_all()?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(sector)?;
    file.sync_all()?;
    file.set_len(moov.start)
}

/// Copies `path` with the index first, and without room for it.
fn rewrite(path: &Path) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mut boxes = top_level(&mut file)?;
    let room = boxes.drain(..room_boxes(&boxes)).map(|b| b.len).sum::<u64>();
    let find = |kind: &[u8; 4]| boxes.iter().position(|b| &b.kind == kind);
    let moov_at = find(b"moov").ok_or_else(|| invalid("no index"))?;
    let Some(mdat_at) = find(b"mdat") else {
        return Ok(());
    };
    if moov_at < mdat_at {
        return Ok(());
    }
    let moov = &boxes[moov_at];
    let mut index = vec![0; moov.len as usize];
    file.seek(SeekFrom::Start(moov.start))?;
    file.read_exact(&mut index)?;
    // Everything from the media data up to the index moves back by the
    // index's size, less the room that goes.
    let moved = boxes[mdat_at].start..moov.start;
    shift_offsets(&mut index, &|offset| {
        if !moved.contains(&offset) {
            return Some(offset);
        }
        (offset - room).checked_add(moov.len)
    })?;

    let temp = path.with_extension("faststart.tmp");
    let result = (|| {
        let mut out = BufWriter::new(File::create(&temp)?);
        let mut copy = |b: &Mp4Box, out: &mut BufWriter<File>| -> io::Result<()> {
            file.seek(SeekFrom::Start(b.start))?;
            let copied = io::copy(&mut (&mut file).take(b.len), out)?;
            if copied == b.len {
                Ok(())
            } else {
                Err(invalid("the file ended early"))
            }
        };
        for b in &boxes[..mdat_at] {
            copy(b, &mut out)?;
        }
        out.write_all(&index)?;
        for (i, b) in boxes.iter().enumerate().skip(mdat_at) {
            if i != moov_at {
                copy(b, &mut out)?;
            }
        }
        out.into_inner().map_err(|e| e.into_error())?.sync_all()
    })();
    drop(file);
    match result {
        Ok(()) => std::fs::rename(&temp, path),
        Err(e) => {
            let _ = std::fs::remove_file(&temp);
            Err(e)
        }
    }
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// A box's total length and header length, from the start of `data` (the
/// rest of its parent).
fn box_size(data: &[u8]) -> io::Result<(u64, usize)> {
    let short = u32::from_be_bytes(data[..4].try_into().unwrap()) as u64;
    match short {
        // Runs to the end of its parent.
        0 => Ok((data.len() as u64, 8)),
        1 => {
            let long = data.get(8..16).ok_or_else(|| invalid("truncated box"))?;
            Ok((u64::from_be_bytes(long.try_into().unwrap()), 16))
        }
        n => Ok((n, 8)),
    }
}

fn top_level(file: &mut File) -> io::Result<Vec<Mp4Box>> {
    let file_len = file.metadata()?.len();
    let mut boxes = Vec::new();
    let mut start = 0;
    while start + 8 <= file_len {
        file.seek(SeekFrom::Start(start))?;
        let mut header = [0; 16];
        let n = file.read(&mut header)?;
        let (mut len, _) = box_size(&header[..n.max(8)])?;
        if u32::from_be_bytes(header[..4].try_into().unwrap()) == 0 {
            len = file_len - start;
        }
        if len < 8 || start + len > file_len {
            return Err(invalid("broken box"));
        }
        boxes.push(Mp4Box {
            kind: header[4..8].try_into().unwrap(),
            start,
            len,
        });
        start += len;
    }
    Ok(boxes)
}

/// Applies `map` to every chunk offset in the boxes in `data`, looking into
/// the containers that lead to the sample tables.
fn shift_offsets(data: &mut [u8], map: &dyn Fn(u64) -> Option<u64>) -> io::Result<()> {
    let mut pos = 0;
    while pos + 8 <= data.len() {
        let (len, header) = box_size(&data[pos..])?;
        let len = len as usize;
        if len < header || pos + len > data.len() {
            return Err(invalid("broken box in the index"));
        }
        let kind: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap();
        let body = &mut data[pos + header..pos + len];
        match &kind {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => shift_offsets(body, map)?,
            b"stco" | b"co64" => {
                let width = if &kind == b"stco" { 4 } else { 8 };
                // Version and flags, then the entry count.
                let count = u32::from_be_bytes(
                    body.get(4..8).ok_or_else(|| invalid("truncated offsets"))?.try_into().unwrap(),
                ) as usize;
                let entries = body
                    .get_mut(8..8 + count * width)
                    .ok_or_else(|| invalid("truncated offsets"))?;
                for entry in entries.chunks_exact_mut(width) {
                    if width == 4 {
                        let old = u32::from_be_bytes(entry.try_into().unwrap()) as u64;
                        let new = map(old)
                            .and_then(|n| u32::try_from(n).ok())
                            .ok_or_else(|| invalid("offsets too large"))?;
                        entry.copy_from_slice(&new.to_be_bytes());
                    } else {
                        let old = u64::from_be_bytes(entry.try_into().unwrap());
                        let new = map(old).ok_or_else(|| invalid("offsets too large"))?;
                        entry.copy_from_slice(&new.to_be_bytes());
                    }
                }
            }
            _ => {}
        }
        pos += len;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(body);
        b
    }

    /// An index with one `stco` (two chunks) and one `co64` (one chunk).
    fn index(stco: [u32; 2], co64: u64) -> Vec<u8> {
        let mut s = vec![0, 0, 0, 0, 0, 0, 0, 2];
        s.extend(stco.iter().flat_map(|o| o.to_be_bytes()));
        let mut c = vec![0, 0, 0, 0, 0, 0, 0, 1];
        c.extend(co64.to_be_bytes());
        let stbl = |t| mp4_box(b"stbl", &mp4_box(t, if t == b"stco" { &s } else { &c }));
        let trak = |t| mp4_box(b"trak", &mp4_box(b"mdia", &mp4_box(b"minf", &stbl(t))));
        mp4_box(b"moov", &[trak(b"stco"), mp4_box(b"udta", b"keep"), trak(b"co64")].concat())
    }

    #[test]
    fn moves_the_index_first() {
        let ftyp = mp4_box(b"ftyp", b"isom\0\0\0\0");
        let mdat = mp4_box(b"mdat", b"AAAABBBBCCCC");
        let data_at = (ftyp.len() + 8) as u32;
        // Placeholder offsets just to learn the index's size.
        let moov_len = index([0, 0], 0).len() as u32;
        let file = [
            ftyp.clone(),
            mdat.clone(),
            index([data_at, data_at + 4], data_at as u64 + 8),
        ]
        .concat();
        let path = std::env::temp_dir().join(format!("snapr-faststart-{}.mp4", std::process::id()));
        std::fs::write(&path, &file).unwrap();
        apply(&path).unwrap();
        let out = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        let moved = data_at + moov_len;
        let expected = [
            ftyp,
            index([moved, moved + 4], moved as u64 + 8),
            mdat,
        ]
        .concat();
        assert_eq!(out, expected);
        // The offsets point at the same data as before.
        assert_eq!(&out[moved as usize..moved as usize + 4], b"AAAA");
        assert_eq!(&out[moved as usize + 8..moved as usize + 12], b"CCCC");
    }

    /// What Media Foundation leaves, after `room` bytes: the index last,
    /// with `more` bytes in it.
    fn recording(room: &[u8], more: usize) -> Vec<u8> {
        let mut file = room.to_vec();
        file.extend(mp4_box(b"ftyp", b"mp42\0\0\0\0"));
        file.extend(mp4_box(b"uuid", b"made by"));
        let data_at = file.len() as u32 + 8;
        file.extend(mp4_box(b"mdat", b"AAAABBBBCCCC"));
        let tracks = index([data_at, data_at + 4], data_at as u64 + 8);
        file.extend(mp4_box(b"moov", &[&tracks[8..], &mp4_box(b"udta", &vec![7; more])].concat()));
        file
    }

    /// The room as a recording has it.
    fn room() -> Vec<u8> {
        let mut room = start();
        room.resize(ROOM as usize, 0);
        room
    }

    /// Writes `file` to a file of its own (told apart by `name`), hands it
    /// to `f`, and returns what `f` did and what the file is then.
    fn on_disk(name: &str, file: &[u8], f: impl Fn(&Path) -> io::Result<()>) -> (io::Result<()>, Vec<u8>) {
        let path = std::env::temp_dir().join(format!("snapr-faststart-{name}-{}.mp4", std::process::id()));
        std::fs::write(&path, file).unwrap();
        let result = f(&path);
        let out = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        (result, out)
    }

    /// Reads `file` as a player does: the order of its boxes, and what the
    /// first index's offsets point at.
    fn play(file: &[u8]) -> (String, Vec<[u8; 4]>) {
        let (mut kinds, mut data, mut at) = (Vec::new(), None, 0);
        while at < file.len() {
            let (len, _) = box_size(&file[at..]).unwrap();
            let kind = &file[at + 4..at + 8];
            kinds.push(String::from_utf8(kind.to_vec()).unwrap());
            if kind == b"moov" && data.is_none() {
                let found = std::cell::RefCell::new(Vec::new());
                shift_offsets(&mut file[at..at + len as usize].to_vec(), &|o| {
                    found.borrow_mut().push(file[o as usize..o as usize + 4].try_into().unwrap());
                    Some(o)
                })
                .unwrap();
                data = Some(found.into_inner());
            }
            at += len as usize;
        }
        (kinds.join(" "), data.unwrap())
    }

    const DATA: [[u8; 4]; 3] = [*b"AAAA", *b"BBBB", *b"CCCC"];

    #[test]
    fn a_small_recording_comes_out_without_the_room() {
        let (_, expected) = on_disk("roomless", &recording(&[], 9), apply);
        let (result, out) = on_disk("small", &recording(&room(), 9), apply);
        result.unwrap();
        assert!(out == expected);
        assert_eq!(play(&out), ("ftyp uuid moov mdat".into(), DATA.into()));
    }

    #[test]
    fn the_index_goes_into_the_room() {
        // Within the first sector, bigger, and as big as fits: the room,
        // less the file type, the index's tracks and two headers.
        let tracks = index([0, 0], 0).len();
        for more in [0, 5000, ROOM as usize - 16 - tracks - 16] {
            let before = recording(&room(), more);
            assert_eq!(play(&before), ("ftyp free ftyp uuid mdat moov".into(), DATA.into()));
            let (result, after) = on_disk("fill", &before, fill);
            result.unwrap();
            assert_eq!(play(&after), ("ftyp moov free uuid mdat".into(), DATA.into()), "{more} more");

            // It plays if it stops before the first sector is written, and
            // before the old index goes. Nothing after the room changes.
            assert!(after[ROOM as usize..] == before[ROOM as usize..after.len()]);
            let mut stopped = before.clone();
            stopped[512..after.len()].copy_from_slice(&after[512..]);
            assert_eq!(play(&stopped), play(&before));
            stopped[..512].copy_from_slice(&after[..512]);
            assert_eq!(play(&stopped), ("ftyp moov free uuid mdat moov".into(), DATA.into()));
        }
    }

    #[test]
    fn an_index_too_big_for_the_room_leaves_the_file_to_be_rewritten() {
        // A byte more than fits.
        let before = recording(&room(), ROOM as usize - 16 - index([0, 0], 0).len() - 15);
        let (result, out) = on_disk("too-big", &before, fill);
        assert!(result.is_err() && out == before);
        let (result, out) = on_disk("too-big", &before, apply);
        result.unwrap();
        assert_eq!(play(&out), ("ftyp uuid moov mdat".into(), DATA.into()));
    }

    #[test]
    fn fills_the_room_when_there_is_no_space_for_a_copy() {
        let (result, out) = on_disk("no-space", &recording(&room(), 9), |path| {
            // In the way of the copy.
            let copy = path.with_extension("faststart.tmp");
            std::fs::create_dir(&copy).unwrap();
            let result = apply(path);
            std::fs::remove_dir(&copy).unwrap();
            result
        });
        result.unwrap();
        assert_eq!(play(&out), ("ftyp moov free uuid mdat".into(), DATA.into()));
    }

    #[test]
    fn leaves_an_index_that_is_already_first() {
        let file = [
            mp4_box(b"ftyp", b"isom\0\0\0\0"),
            index([40, 44], 48),
            mp4_box(b"mdat", b"AAAABBBBCCCC"),
        ]
        .concat();
        let path = std::env::temp_dir().join(format!("snapr-faststart-first-{}.mp4", std::process::id()));
        std::fs::write(&path, &file).unwrap();
        apply(&path).unwrap();
        let out = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(out, file);
    }
}
