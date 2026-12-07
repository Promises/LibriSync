//! Writing identity tags into an M4B without touching its audio.
//!
//! ffmpeg can't write iTunes freeform (`----`) atoms — its mp4 muxer drops unknown keys,
//! or turns them into QuickTime `mdta` keys that iTunes-style taggers don't read — so
//! the tags are added afterwards by editing the `moov` box directly. Only `moov` is ever
//! rewritten; the audio (`mdat`) never moves, so every chunk offset stays valid.
//!
//! [`Placement::CrashSafe`] keeps the file valid at every moment: the new `moov` is
//! appended and read back, and only then is the old one retired by renaming it `free`
//! (one 4-byte write). Players use the first `moov` they find, so until that rename the
//! old tags simply stay in effect. It leaves the old box behind as padding.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// The version of the identity-tag format, written as `LIBRISYNC_TAGS`. Bump it when
/// what is written changes, so a retag knows which files are out of date.
pub const TAG_FORMAT_VERSION: u32 = 1;

/// A `moov` larger than this isn't edited (real ones are well under 20 MB, cover included).
const MAX_MOOV: u64 = 128 * 1024 * 1024;

/// What identifies a book in its file. `id` is the product id LibriSync stores it under.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityTags {
    pub source: String,
    pub id: String,
    pub asin: Option<String>,
    pub isbn: Option<String>,
}

impl IdentityTags {
    /// The key/value pairs written into a file, in a fixed order.
    pub fn pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = vec![("LIBRISYNC_SOURCE", self.source.clone()), ("LIBRISYNC_ID", self.id.clone())];
        if let Some(asin) = self.asin.as_ref().filter(|a| !a.trim().is_empty()) {
            pairs.push(("ASIN", asin.trim().to_string()));
        }
        if let Some(isbn) = self.isbn.as_ref().filter(|i| !i.trim().is_empty()) {
            pairs.push(("ISBN", isbn.trim().to_string()));
        }
        pairs.push(("LIBRISYNC_TAGS", TAG_FORMAT_VERSION.to_string()));
        pairs
    }
}

/// How the new `moov` is put in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Rewrite `moov` where it is when it is the last box (no dead space), else append.
    /// A crash mid-write leaves a broken file: only for files still being produced.
    Compact,
    /// Append, verify, then retire the old `moov` with one 4-byte write. The file is valid
    /// at every point; the old box stays behind as `free` padding.
    CrashSafe,
}

/// What [`write_m4b`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    /// `moov` rewritten where it was.
    InPlace,
    /// A new `moov` appended and the old one turned into padding.
    Appended,
}

/// Set `tags` in the M4B/M4A at `path` as freeform atoms, replacing ours where present.
/// With `drop_grouping`, a `©grp` holding the same value as `LIBRISYNC_ID` is removed: the
/// Android app wrote the product id there, and Audiobookshelf reads `grouping` as the
/// series. Other tags are left as they are.
pub fn write_m4b(path: &Path, tags: &IdentityTags, placement: Placement, drop_grouping: bool) -> io::Result<Written> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    write_m4b_file(&mut file, tags, placement, drop_grouping)
}

/// [`write_m4b`] on a file already open for reading and writing (on Android, a
/// descriptor from the storage framework for a file in the user's folder).
pub fn write_m4b_file(file: &mut File, tags: &IdentityTags, placement: Placement, drop_grouping: bool) -> io::Result<Written> {
    let len = file.seek(SeekFrom::End(0))?;
    let top = top_level(file, len)?;
    let moovs: Vec<&Box_> = top.iter().filter(|b| &b.typ == b"moov").collect();
    let moov = *moovs.first().ok_or_else(|| invalid("no moov box"))?;
    if moov.header != 8 {
        return Err(invalid("a 64-bit moov box isn't supported"));
    }
    if moov.size > MAX_MOOV {
        return Err(invalid("moov box too large"));
    }

    let mut old = vec![0u8; moov.size as usize];
    file.seek(SeekFrom::Start(moov.offset))?;
    file.read_exact(&mut old)?;
    let new = retag_moov(&old, &tags.pairs(), if drop_grouping { Some(tags.id.as_str()) } else { None })?;

    let last = top.last().map(|b| b.offset) == Some(moov.offset);
    if placement == Placement::Compact && last && moovs.len() == 1 {
        file.seek(SeekFrom::Start(moov.offset))?;
        file.write_all(&new)?;
        file.set_len(moov.offset + new.len() as u64)?;
        file.sync_all()?;
        return Ok(Written::InPlace);
    }

    // A second moov at the very end is a copy an interrupted run appended before it could
    // retire the first: drop it and start again.
    let mut end = len;
    if let Some(stale) = moovs.get(1) {
        if top.last().map(|b| b.offset) == Some(stale.offset) {
            file.set_len(stale.offset)?;
            end = stale.offset;
        }
    }
    file.seek(SeekFrom::Start(end))?;
    file.write_all(&new)?;
    file.sync_all()?;
    verify(file, end, &new)?;
    file.seek(SeekFrom::Start(moov.offset + 4))?;
    file.write_all(b"free")?;
    file.sync_all()?;
    Ok(Written::Appended)
}

fn verify(file: &mut File, offset: u64, expected: &[u8]) -> io::Result<()> {
    let mut back = vec![0u8; expected.len()];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut back)?;
    if back != expected {
        return Err(io::Error::other("the new moov did not read back as written"));
    }
    Ok(())
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

#[allow(non_camel_case_types)]
struct Box_ {
    typ: [u8; 4],
    offset: u64,
    size: u64,
    header: u64,
}

fn top_level(file: &mut File, len: u64) -> io::Result<Vec<Box_>> {
    let mut out = Vec::new();
    let mut off = 0;
    while off + 8 <= len {
        let mut h = [0u8; 16];
        file.seek(SeekFrom::Start(off))?;
        file.read_exact(&mut h[..8])?;
        let size32 = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let (size, header) = match size32 {
            0 => (len - off, 8),
            1 => {
                file.read_exact(&mut h[8..16])?;
                (u64::from_be_bytes(h[8..16].try_into().expect("8 bytes")), 16)
            }
            s => (s, 8),
        };
        if size < header || off + size > len {
            return Err(invalid("malformed top-level box"));
        }
        out.push(Box_ { typ: [h[4], h[5], h[6], h[7]], offset: off, size, header });
        off += size;
    }
    Ok(out)
}

// ---- moov editing (in memory) ------------------------------------------------------

/// Children of the box body `buf[start..end]`, as (type, offset, size). 32-bit sizes only.
fn children(buf: &[u8], start: usize, end: usize) -> io::Result<Vec<([u8; 4], usize, usize)>> {
    let mut out = Vec::new();
    let mut off = start;
    while off + 8 <= end {
        let size = u32::from_be_bytes(buf[off..off + 4].try_into().expect("4 bytes")) as usize;
        if size < 8 || off + size > end {
            return Err(invalid("malformed box inside moov"));
        }
        out.push((buf[off + 4..off + 8].try_into().expect("4 bytes"), off, size));
        off += size;
    }
    Ok(out)
}

fn boxed(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((8 + body.len()) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    out
}

fn freeform(name: &str, value: &str) -> Vec<u8> {
    let mean = boxed(b"mean", &[&[0u8; 4][..], b"com.apple.iTunes"].concat());
    let name = boxed(b"name", &[&[0u8; 4][..], name.as_bytes()].concat());
    let data = boxed(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], value.as_bytes()].concat());
    boxed(b"----", &[mean, name, data].concat())
}

/// The `name` of a `----` item, and the text of a `©grp` item's data.
fn item_text(buf: &[u8], body: usize, end: usize, child: &[u8; 4], skip: usize) -> Option<String> {
    let parts = children(buf, body, end).ok()?;
    let (_, off, size) = parts.into_iter().find(|(t, _, _)| t == child)?;
    let start = off + 8 + skip;
    (start <= off + size).then(|| String::from_utf8_lossy(&buf[start..off + size]).into_owned())
}

/// A new `ilst` body: the old items minus the ones we replace, then ours.
fn new_ilst_body(buf: &[u8], ilst: Option<(usize, usize)>, pairs: &[(&str, String)], drop_grouping: Option<&str>) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    if let Some((start, end)) = ilst {
        for (typ, off, size) in children(buf, start, end)? {
            let keep = match &typ {
                b"----" => match item_text(buf, off + 8, off + size, b"name", 4) {
                    Some(name) => !pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case(name.trim())),
                    None => true,
                },
                b"\xa9grp" => match (drop_grouping, item_text(buf, off + 8, off + size, b"data", 8)) {
                    (Some(id), Some(value)) => !value.trim().eq_ignore_ascii_case(id.trim()),
                    _ => true,
                },
                _ => true,
            };
            if keep {
                body.extend_from_slice(&buf[off..off + size]);
            }
        }
    }
    for (key, value) in pairs {
        body.extend_from_slice(&freeform(key, value));
    }
    Ok(body)
}

/// `moov` with our tags set, every enclosing box resized; missing `udta`/`meta`/`ilst`
/// boxes are created.
fn retag_moov(moov: &[u8], pairs: &[(&str, String)], drop_grouping: Option<&str>) -> io::Result<Vec<u8>> {
    let find = |start: usize, end: usize, typ: &[u8; 4]| -> io::Result<Option<(usize, usize)>> {
        Ok(children(moov, start, end)?.into_iter().find(|(t, _, _)| t == typ).map(|(_, o, s)| (o, s)))
    };
    let udta = find(8, moov.len(), b"udta")?;
    let meta = match udta { Some((o, s)) => find(o + 8, o + s, b"meta")?, None => None };
    let ilst = match meta { Some((o, s)) => find(o + 12, o + s, b"ilst")?, None => None };

    let ilst_body = new_ilst_body(moov, ilst.map(|(o, s)| (o + 8, o + s)), pairs, drop_grouping)?;
    let new_ilst = boxed(b"ilst", &ilst_body);

    // Rebuild from the inside out, keeping every sibling as it was.
    let replace = |container: (usize, usize), header: usize, old_child: Option<(usize, usize)>, new_child: &[u8]| -> Vec<u8> {
        let (o, s) = container;
        let mut body = Vec::new();
        match old_child {
            Some((co, cs)) => {
                body.extend_from_slice(&moov[o + header..co]);
                body.extend_from_slice(new_child);
                body.extend_from_slice(&moov[co + cs..o + s]);
            }
            None => {
                body.extend_from_slice(&moov[o + header..o + s]);
                body.extend_from_slice(new_child);
            }
        }
        body
    };

    let new_meta = match meta {
        Some(m) => {
            let body = replace(m, 8, ilst, &new_ilst);
            boxed(b"meta", &body)
        }
        None => {
            // A fresh iTunes metadata box: full-box header, an `mdir` handler, the items.
            let hdlr = boxed(b"hdlr", &[&[0u8; 8][..], b"mdirappl", &[0u8; 9]].concat());
            boxed(b"meta", &[&[0u8; 4][..], &hdlr, &new_ilst].concat())
        }
    };
    let new_udta = match udta {
        Some(u) => boxed(b"udta", &replace(u, 8, meta, &new_meta)),
        None => boxed(b"udta", &new_meta),
    };
    Ok(boxed(b"moov", &replace((0, moov.len()), 8, udta, &new_udta)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tags::read_identity;

    fn atom(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        boxed(typ, body)
    }
    fn data(text: &str) -> Vec<u8> {
        atom(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], text.as_bytes()].concat())
    }
    fn book(moov_last: bool, items: &[Vec<u8>]) -> Vec<u8> {
        let ilst = atom(b"ilst", &[atom(b"covr", &vec![0xAB; 50_000]), items.concat()].concat());
        let meta = atom(b"meta", &[vec![0, 0, 0, 0], atom(b"hdlr", &[0; 25]), ilst].concat());
        let moov = atom(b"moov", &[atom(b"mvhd", &[1; 100]), atom(b"trak", &[2; 300]), atom(b"udta", &meta)].concat());
        let mdat = atom(b"mdat", &vec![0x55; 100_000]);
        let ftyp = atom(b"ftyp", b"M4B \0\0\0\0M4B mp42isom");
        if moov_last { [ftyp, mdat, moov].concat() } else { [ftyp, moov, mdat].concat() }
    }
    fn mdat_of(bytes: &[u8]) -> Vec<u8> {
        let i = bytes.windows(4).position(|w| w == b"mdat").unwrap() - 4;
        let size = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        bytes[i..i + size].to_vec()
    }
    fn tags() -> IdentityTags {
        IdentityTags { source: "audible".into(), id: "B00I2VWW5U".into(), asin: Some("B00I2VWW5U".into()), isbn: None }
    }

    #[test]
    fn tags_are_written_in_both_layouts_without_moving_the_audio() {
        for (moov_last, placement, expected) in [
            (true, Placement::Compact, Written::InPlace),
            (true, Placement::CrashSafe, Written::Appended),
            (false, Placement::Compact, Written::Appended),
            (false, Placement::CrashSafe, Written::Appended),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("b.m4b");
            let original = book(moov_last, &[atom(b"\xa9nam", &data("Red Rising"))]);
            std::fs::write(&path, &original).unwrap();

            assert_eq!(write_m4b(&path, &tags(), placement, false).unwrap(), expected);
            let after = std::fs::read(&path).unwrap();
            let audio_at = |b: &[u8]| b.windows(4).position(|w| w == b"mdat").unwrap();
            assert_eq!(audio_at(&after), audio_at(&original), "audio did not move");
            assert_eq!(mdat_of(&after), mdat_of(&original), "audio unchanged");

            let id = read_identity(&mut std::fs::File::open(&path).unwrap()).unwrap();
            assert_eq!(id.source.as_deref(), Some("audible"), "{moov_last} {placement:?}");
            assert_eq!(id.id.as_deref(), Some("B00I2VWW5U"));
            assert_eq!(id.asin.as_deref(), Some("B00I2VWW5U"));
            assert_eq!(id.version.as_deref(), Some("1"));
            assert!(after.windows(4).any(|w| w == b"\xa9nam"), "other tags kept");
            assert!(after.windows(4).any(|w| w == b"covr"), "cover kept");
        }
    }

    #[test]
    fn retagging_replaces_our_keys_and_drops_the_old_grouping_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.m4b");
        let items = [atom(b"\xa9grp", &data("B00I2VWW5U")), freeform("ASIN", "WRONG"), freeform("MY_TAG", "keep me")];
        std::fs::write(&path, book(true, &items)).unwrap();

        write_m4b(&path, &tags(), Placement::CrashSafe, true).unwrap();
        write_m4b(&path, &tags(), Placement::CrashSafe, true).unwrap(); // twice: still one of each

        let bytes = std::fs::read(&path).unwrap();
        let count = |needle: &[u8]| bytes.windows(needle.len()).filter(|w| *w == needle).count();
        let id = read_identity(&mut std::fs::File::open(&path).unwrap()).unwrap();
        assert_eq!(id.asin.as_deref(), Some("B00I2VWW5U"), "ASIN replaced");
        assert_eq!(id.grouping, None, "©grp product-id marker dropped");
        assert!(count(b"MY_TAG") >= 1, "someone else's tag kept");
        assert_eq!(count(b"moov"), 1, "one active moov; retired ones are free");
    }

    #[test]
    fn a_file_without_tags_gets_a_fresh_metadata_box() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.m4a");
        let moov = atom(b"moov", &atom(b"mvhd", &[1; 100]));
        let bytes = [atom(b"ftyp", b"M4A \0\0\0\0"), atom(b"mdat", &[7; 1000]), moov].concat();
        std::fs::write(&path, bytes).unwrap();
        write_m4b(&path, &tags(), Placement::Compact, false).unwrap();
        let id = read_identity(&mut std::fs::File::open(&path).unwrap()).unwrap();
        assert_eq!(id.id.as_deref(), Some("B00I2VWW5U"));
    }

    #[test]
    fn a_leftover_copy_from_an_interrupted_run_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.m4b");
        let mut bytes = book(false, &[]);
        // An interrupted crash-safe run: a second moov appended, the first never retired.
        let moov_at = bytes.windows(4).position(|w| w == b"moov").unwrap() - 4;
        let size = u32::from_be_bytes(bytes[moov_at..moov_at + 4].try_into().unwrap()) as usize;
        let copy = bytes[moov_at..moov_at + size].to_vec();
        bytes.extend_from_slice(&copy);
        std::fs::write(&path, &bytes).unwrap();

        write_m4b(&path, &tags(), Placement::CrashSafe, false).unwrap();
        let after = std::fs::read(&path).unwrap();
        assert_eq!(after.windows(4).filter(|w| *w == b"moov").count(), 1, "the stale copy is gone");
        assert!(after.len() < bytes.len() + copy.len(), "the stale copy was cut, not kept as padding");
        assert_eq!(read_identity(&mut std::fs::File::open(&path).unwrap()).unwrap().source.as_deref(), Some("audible"));
    }
}
