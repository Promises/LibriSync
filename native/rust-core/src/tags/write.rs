//! Writing identity tags into an M4B without changing its audio.
//!
//! ffmpeg can't write iTunes freeform (`----`) atoms — its mp4 muxer drops unknown keys,
//! or turns them into QuickTime `mdta` keys that iTunes-style taggers don't read — so
//! the tags are added afterwards by editing the `moov` box directly.
//!
//! Three ways to put the new `moov` in place ([`Placement`]):
//! - **Compact**, for a file still being produced: `moov` rewritten where it is when it is
//!   the last box (no dead space), else appended. Not crash-safe.
//! - **CrashSafe**, for a file people already have, edited where it lies (on Android, a
//!   descriptor into the user's folder): the new `moov` is appended, the layout is read
//!   back, and only then is the old one retired by renaming it `free` (one 4-byte write).
//!   Players use the first `moov` they find, so the file is valid at every moment. It
//!   leaves the old box behind as padding.
//! - **[`rewrite_m4b`]**, where a full copy is affordable (the server): a new file with
//!   the new `moov` where the old one was — chunk offsets shifted when the audio follows
//!   it, so a faststart file stays faststart — checked, then renamed over the original.
//!
//! Every mode refuses a file whose boxes don't tile it exactly (a box running to the end
//! of the file, stray bytes, a box overrunning the end) or that is fragmented: appending
//! to such a file could land the new `moov` inside another box.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// The version of the identity-tag format, written as `LIBRISYNC_TAGS`. Bump it when
/// what is written changes, so a retag knows which files are out of date.
///
/// Adding `AUDIBLE_ACR` / `AUDIBLE_LOCALE` (Libation's `org.libation` atoms, MP3 TXXX)
/// deliberately did not bump it: they come from the download's licence
/// (`DownloadPlan::acr` / `locale`), which a retag doesn't have — it works from the stored
/// book (`BookMeta`) alone. A bump would mark every file out of date and send each one
/// through a retag that can't add them.
pub const TAG_FORMAT_VERSION: u32 = 1;

/// A `moov` larger than this isn't edited. Most are well under 20 MB, cover included, but
/// its sample tables grow with length: a 265-hour box set has a 164 MB one.
const MAX_MOOV: u64 = 512 * 1024 * 1024;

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

/// The `mean` of iTunes freeform atoms, where the identity tags go.
pub const ITUNES_MEAN: &str = "com.apple.iTunes";

/// The `mean` of the freeform atoms the `tone` tagger writes and Audiobookshelf reads
/// (`SUBTITLE`, `PUBLISHER`, `SERIES`, …), as Libation writes them.
pub const PILABOR_MEAN: &str = "com.pilabor.tone";

/// The `mean` Libation writes its Audible provenance atoms under (`AUDIBLE_ACR`,
/// `AUDIBLE_LOCALE`; `DownloadDecryptBook.FillMissingTags`), used for the same keys so
/// tools that read Libation's files read ours.
pub const LIBATION_MEAN: &str = "org.libation";

/// An `ilst` item to set besides the identity tags. Text values only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtraTag {
    /// A freeform `----` atom: `mean` (the tagger's domain), `name`, value.
    Freeform { mean: &'static str, name: &'static str, value: String },
    /// A plain item atom holding text, e.g. `asin`.
    Text { atom: [u8; 4], value: String },
}

/// Every item a retag sets: the identity tags (iTunes freeform), then `extra`.
fn items(tags: &IdentityTags, extra: &[ExtraTag]) -> Vec<ExtraTag> {
    let mut items: Vec<ExtraTag> = tags
        .pairs()
        .into_iter()
        .map(|(name, value)| ExtraTag::Freeform { mean: ITUNES_MEAN, name, value })
        .collect();
    items.extend(extra.iter().cloned());
    items
}

/// How [`write_m4b`] puts the new `moov` in place. See the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    Compact,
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
    let mut len = file.seek(SeekFrom::End(0))?;
    let mut layout = top_level(file, len)?;

    // An interrupted crash-safe run can leave the start of its new moov at the end of
    // the file. The old moov is still the active one, so the leftover is cut off.
    if let Some(tail) = layout.tail {
        let first_moov = layout.boxes.iter().find(|b| &b.typ == b"moov").map(|b| b.offset);
        let leftover = placement == Placement::CrashSafe && first_moov.is_some_and(|m| tail.offset > m) && tail.ours_or_tiny;
        if !leftover {
            return Err(unsupported(&tail.problem));
        }
        file.set_len(tail.offset)?;
        file.sync_all()?;
        len = tail.offset;
        layout = top_level(file, len)?;
        if let Some(tail) = layout.tail {
            return Err(unsupported(&tail.problem));
        }
    }

    let moovs: Vec<&Box_> = layout.boxes.iter().filter(|b| &b.typ == b"moov").collect();
    let moov = *moovs.first().ok_or_else(|| unsupported("no moov box"))?;
    let old = read_moov(file, moov)?;
    let new = retag_moov(&old, &items(tags, &[]), if drop_grouping { Some(tags.id.as_str()) } else { None })?;

    let is_last = layout.boxes.last().map(|b| b.offset) == Some(moov.offset);
    if placement == Placement::Compact && is_last && moovs.len() == 1 {
        file.seek(SeekFrom::Start(moov.offset))?;
        file.write_all(&new)?;
        file.set_len(moov.offset + new.len() as u64)?;
        file.sync_all()?;
        return Ok(Written::InPlace);
    }

    // A second, complete moov at the very end is a copy an interrupted run appended but
    // never switched to: drop it and start again.
    let mut end = len;
    if let Some(stale) = moovs.get(1) {
        if is_last_box(&layout, stale.offset) {
            file.set_len(stale.offset)?;
            end = stale.offset;
        }
    }
    file.seek(SeekFrom::Start(end))?;
    if let Err(e) = file.write_all(&new).and_then(|_| file.sync_all()) {
        // A full disk mid-append: take the partial copy back off; the old moov is intact.
        let _ = file.set_len(end);
        return Err(e);
    }

    // Before retiring the old moov, make sure the new one is really there: a complete,
    // last, top-level box holding exactly what was written.
    let after_len = file.seek(SeekFrom::End(0))?;
    let after = top_level(file, after_len)?;
    let placed = after.tail.is_none()
        && after.boxes.last().is_some_and(|b| &b.typ == b"moov" && b.offset == end && b.size == new.len() as u64)
        && read_back(file, end, new.len())? == new;
    if !placed {
        // Leave the file as it was: the old moov is still the active one.
        file.set_len(end)?;
        file.sync_all()?;
        return Err(io::Error::other("the new moov did not land as a box at the end of the file"));
    }
    file.seek(SeekFrom::Start(moov.offset + 4))?;
    file.write_all(b"free")?;
    file.sync_all()?;
    Ok(Written::Appended)
}

/// Retag the M4B at `path` by writing a new copy beside it and renaming it over the
/// original. The new `moov` takes the old one's place, and when audio follows it (a
/// faststart file) every chunk offset is shifted by the size change, so the layout is
/// kept and nothing is left behind. The original is never modified; if it changes while
/// the copy is made (a download replaced it), the copy is discarded.
pub fn rewrite_m4b(path: &Path, tags: &IdentityTags, drop_grouping: bool) -> io::Result<()> {
    rewrite_m4b_with(path, tags, &[], drop_grouping)
}

/// [`rewrite_m4b`], also setting the `extra` items: each replaces an item with the same
/// mean and name (freeform) or the same atom (text) where the file has one.
pub fn rewrite_m4b_with(path: &Path, tags: &IdentityTags, extra: &[ExtraTag], drop_grouping: bool) -> io::Result<()> {
    let before = std::fs::metadata(path)?;
    let mut src = File::open(path)?;
    let len = src.seek(SeekFrom::End(0))?;
    let layout = top_level(&mut src, len)?;
    if let Some(tail) = layout.tail {
        return Err(unsupported(&tail.problem));
    }
    let moovs: Vec<&Box_> = layout.boxes.iter().filter(|b| &b.typ == b"moov").collect();
    let [moov] = moovs.as_slice() else {
        return Err(unsupported("expected exactly one moov box"));
    };
    let old = read_moov(&mut src, moov)?;
    let mut new = retag_moov(&old, &items(tags, extra), if drop_grouping { Some(tags.id.as_str()) } else { None })?;
    let old_end = moov.offset + moov.size;
    let delta = new.len() as i64 - moov.size as i64;
    if delta != 0 && layout.boxes.iter().any(|b| b.offset >= old_end) {
        shift_chunk_offsets(&mut new, old_end, delta)?;
    }

    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = path.with_file_name(format!(".{name}.librisync-retag"));
    let result = (|| -> io::Result<()> {
        let mut out = File::create(&temp)?;
        copy_range(&mut src, &mut out, 0, moov.offset)?;
        out.write_all(&new)?;
        copy_range(&mut src, &mut out, old_end, len - old_end)?;
        out.sync_all()?;
        drop(out);

        let mut check = File::open(&temp)?;
        let check_len = check.seek(SeekFrom::End(0))?;
        let checked = top_level(&mut check, check_len)?;
        if checked.tail.is_some() || checked.boxes.iter().filter(|b| &b.typ == b"moov").count() != 1 {
            return Err(io::Error::other("the rewritten file's layout is wrong"));
        }
        let found = crate::tags::read_identity(&mut check)?;
        if !crate::tags::is_current(&found, tags) {
            return Err(io::Error::other("the rewritten file doesn't carry the new tags"));
        }
        // Every chunk must still point into the audio: the last guard against a table the
        // shift missed.
        let mdats: Vec<(u64, u64)> = checked
            .boxes
            .iter()
            .filter(|b| &b.typ == b"mdat")
            .map(|b| (b.offset + b.header, b.offset + b.size))
            .collect();
        let new_moov = checked.boxes.iter().find(|b| &b.typ == b"moov").expect("counted above");
        let moov_bytes = read_back(&mut check, new_moov.offset, new_moov.size as usize)?;
        for offset in chunk_offsets(&moov_bytes)? {
            if !mdats.iter().any(|(start, end)| offset >= *start && offset < *end) {
                return Err(io::Error::other(format!("a chunk offset ({offset}) doesn't point into the audio")));
            }
        }
        let now = std::fs::metadata(path)?;
        if now.len() != before.len() || now.modified().ok() != before.modified().ok() {
            return Err(io::Error::other("the file changed while it was being retagged"));
        }
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn read_moov(file: &mut File, moov: &Box_) -> io::Result<Vec<u8>> {
    if moov.header != 8 {
        return Err(unsupported("a 64-bit moov box isn't supported"));
    }
    if moov.size > MAX_MOOV {
        return Err(unsupported("moov box too large"));
    }
    let mut buf = vec![0u8; moov.size as usize];
    file.seek(SeekFrom::Start(moov.offset))?;
    file.read_exact(&mut buf)?;
    // A fragmented file keeps sample tables in `moof` boxes after the audio; an appended
    // moov would sit after them. Not something we write, so not something we edit.
    if children(&buf, 8, buf.len())?.iter().any(|(t, _, _)| t == b"mvex") {
        return Err(unsupported("fragmented MP4 files aren't retagged"));
    }
    Ok(buf)
}

fn read_back(file: &mut File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn copy_range(src: &mut File, out: &mut File, offset: u64, len: u64) -> io::Result<()> {
    src.seek(SeekFrom::Start(offset))?;
    let copied = io::copy(&mut Read::by_ref(src).take(len), out)?;
    if copied != len {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the file ended early"));
    }
    Ok(())
}

fn unsupported(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not retagged: {msg}"))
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

/// What follows the last complete box when the boxes don't tile the file.
struct Tail {
    offset: u64,
    problem: String,
    /// Fewer than 8 bytes, or the start of a `moov` that overruns the end: what an
    /// interrupted append leaves.
    ours_or_tiny: bool,
}

struct Layout {
    boxes: Vec<Box_>,
    tail: Option<Tail>,
}

fn is_last_box(layout: &Layout, offset: u64) -> bool {
    layout.boxes.last().map(|b| b.offset) == Some(offset)
}

/// The top-level boxes. A size-0 box ("runs to the end of the file") is refused outright:
/// nothing can be appended after it.
fn top_level(file: &mut File, len: u64) -> io::Result<Layout> {
    let mut boxes = Vec::new();
    let mut off = 0;
    while off < len {
        if len - off < 8 {
            let tail = Tail { offset: off, problem: format!("{} stray bytes at the end", len - off), ours_or_tiny: true };
            return Ok(Layout { boxes, tail: Some(tail) });
        }
        let mut h = [0u8; 16];
        file.seek(SeekFrom::Start(off))?;
        file.read_exact(&mut h[..8])?;
        let size32 = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let typ = [h[4], h[5], h[6], h[7]];
        let (size, header) = match size32 {
            0 => return Err(unsupported("a box runs to the end of the file")),
            1 => {
                if len - off < 16 {
                    let tail = Tail { offset: off, problem: "a truncated box header at the end".into(), ours_or_tiny: true };
                    return Ok(Layout { boxes, tail: Some(tail) });
                }
                file.read_exact(&mut h[8..16])?;
                (u64::from_be_bytes(h[8..16].try_into().expect("8 bytes")), 16)
            }
            s => (s, 8),
        };
        if size < header || off.checked_add(size).is_none_or(|e| e > len) {
            let tail = Tail {
                offset: off,
                problem: format!("a box at {off} overruns the end of the file"),
                ours_or_tiny: &typ == b"moov",
            };
            return Ok(Layout { boxes, tail: Some(tail) });
        }
        boxes.push(Box_ { typ, offset: off, size, header });
        off += size;
    }
    Ok(Layout { boxes, tail: None })
}

// ---- moov editing (in memory) ------------------------------------------------------

/// Children of the box body `buf[start..end]`, as (type, offset, size). 32-bit sizes only.
fn children(buf: &[u8], start: usize, end: usize) -> io::Result<Vec<([u8; 4], usize, usize)>> {
    let mut out = Vec::new();
    let mut off = start;
    while off + 8 <= end {
        let size = u32::from_be_bytes(buf[off..off + 4].try_into().expect("4 bytes")) as usize;
        if size < 8 || off.checked_add(size).is_none_or(|e| e > end) {
            return Err(invalid("malformed box inside moov"));
        }
        out.push((buf[off + 4..off + 8].try_into().expect("4 bytes"), off, size));
        off += size;
    }
    Ok(out)
}

/// Every chunk offset in every track of `moov`.
fn chunk_offsets(moov: &[u8]) -> io::Result<Vec<u64>> {
    let mut out = Vec::new();
    for (typ, off, size) in chunk_tables(moov)? {
        let count_at = off + 12;
        if count_at + 4 > off + size {
            return Err(invalid("short chunk offset table"));
        }
        let count = u32::from_be_bytes(moov[count_at..count_at + 4].try_into().expect("4")) as usize;
        let width = if &typ == b"co64" { 8 } else { 4 };
        if count_at + 4 + count * width > off + size {
            return Err(invalid("chunk offset table overruns its box"));
        }
        for i in 0..count {
            let at = count_at + 4 + i * width;
            out.push(if width == 8 {
                u64::from_be_bytes(moov[at..at + 8].try_into().expect("8"))
            } else {
                u32::from_be_bytes(moov[at..at + 4].try_into().expect("4")) as u64
            });
        }
    }
    Ok(out)
}

/// The `stco`/`co64` boxes of every track: (type, offset, size) within `moov`.
fn chunk_tables(moov: &[u8]) -> io::Result<Vec<([u8; 4], usize, usize)>> {
    let mut tables = Vec::new();
    for (t, o, s) in children(moov, 8, moov.len())? {
        if &t != b"trak" {
            continue;
        }
        let path = [b"mdia", b"minf", b"stbl"];
        let mut level = vec![(o, s)];
        for want in path {
            let mut next = Vec::new();
            for (o, s) in &level {
                // A box we can't parse could hide a chunk-offset table: refuse rather than
                // leave its offsets unshifted.
                for (t, co, cs) in children(moov, o + 8, o + s)? {
                    if &t == want {
                        next.push((co, cs));
                    }
                }
            }
            level = next;
        }
        for (o, s) in level {
            for (t, co, cs) in children(moov, o + 8, o + s)? {
                if &t == b"stco" || &t == b"co64" {
                    tables.push((t, co, cs));
                }
            }
        }
    }
    Ok(tables)
}

/// Add `delta` to every chunk offset (`stco`/`co64` in each track) that points at or past
/// `from`: the data that moves when the `moov` before it changes size.
fn shift_chunk_offsets(moov: &mut [u8], from: u64, delta: i64) -> io::Result<()> {
    for (typ, off, size) in chunk_tables(moov)? {
        let count_at = off + 12;
        if count_at + 4 > off + size {
            return Err(invalid("short chunk offset table"));
        }
        let count = u32::from_be_bytes(moov[count_at..count_at + 4].try_into().expect("4")) as usize;
        let width = if &typ == b"co64" { 8 } else { 4 };
        if count_at + 4 + count * width > off + size {
            return Err(invalid("chunk offset table overruns its box"));
        }
        for i in 0..count {
            let at = count_at + 4 + i * width;
            let value = if width == 8 {
                u64::from_be_bytes(moov[at..at + 8].try_into().expect("8"))
            } else {
                u32::from_be_bytes(moov[at..at + 4].try_into().expect("4")) as u64
            };
            if value < from {
                continue;
            }
            let shifted = value as i64 + delta;
            if width == 8 {
                moov[at..at + 8].copy_from_slice(&(shifted as u64).to_be_bytes());
            } else {
                let narrow = u32::try_from(shifted).map_err(|_| unsupported("a chunk offset would pass 4 GB"))?;
                moov[at..at + 4].copy_from_slice(&narrow.to_be_bytes());
            }
        }
    }
    Ok(())
}

fn boxed(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((8 + body.len()) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    out
}

/// A UTF-8 `data` atom.
fn text_data(value: &str) -> Vec<u8> {
    boxed(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], value.as_bytes()].concat())
}

fn freeform(mean: &str, name: &str, value: &str) -> Vec<u8> {
    let mean = boxed(b"mean", &[&[0u8; 4][..], mean.as_bytes()].concat());
    let name = boxed(b"name", &[&[0u8; 4][..], name.as_bytes()].concat());
    boxed(b"----", &[mean, name, text_data(value)].concat())
}

impl ExtraTag {
    fn encode(&self) -> Vec<u8> {
        match self {
            ExtraTag::Freeform { mean, name, value } => freeform(mean, name, value),
            ExtraTag::Text { atom, value } => boxed(atom, &text_data(value)),
        }
    }

    /// Whether this item takes the place of the file's `----` item `mean`:`name`. An
    /// iTunes-domain key (the identity tags) replaces the name in any domain, because
    /// readers, ours included, match freeform keys by name alone.
    fn replaces_freeform(&self, mean: Option<&str>, name: &str) -> bool {
        match self {
            ExtraTag::Freeform { mean: ours, name: our_name, .. } => {
                our_name.eq_ignore_ascii_case(name.trim())
                    && (*ours == ITUNES_MEAN || mean.map_or(true, |m| m.trim().eq_ignore_ascii_case(ours)))
            }
            ExtraTag::Text { .. } => false,
        }
    }
}

/// The `name` of a `----` item, and the text of a `©grp` item's data.
fn item_text(buf: &[u8], body: usize, end: usize, child: &[u8; 4], skip: usize) -> Option<String> {
    let parts = children(buf, body, end).ok()?;
    let (_, off, size) = parts.into_iter().find(|(t, _, _)| t == child)?;
    let start = off + 8 + skip;
    (start <= off + size).then(|| String::from_utf8_lossy(&buf[start..off + size]).into_owned())
}

/// A new `ilst` body: the old items minus the ones we replace, then ours.
fn new_ilst_body(buf: &[u8], ilst: Option<(usize, usize)>, items: &[ExtraTag], drop_grouping: Option<&str>) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    if let Some((start, end)) = ilst {
        for (typ, off, size) in children(buf, start, end)? {
            let keep = match &typ {
                b"----" => match item_text(buf, off + 8, off + size, b"name", 4) {
                    Some(name) => {
                        let mean = item_text(buf, off + 8, off + size, b"mean", 4);
                        !items.iter().any(|item| item.replaces_freeform(mean.as_deref(), &name))
                    }
                    None => true,
                },
                b"\xa9grp" => match (drop_grouping, item_text(buf, off + 8, off + size, b"data", 8)) {
                    (Some(id), Some(value)) => !value.trim().eq_ignore_ascii_case(id.trim()),
                    _ => true,
                },
                other => !items.iter().any(|item| matches!(item, ExtraTag::Text { atom, .. } if atom == other)),
            };
            if keep {
                body.extend_from_slice(&buf[off..off + size]);
            }
        }
    }
    for item in items {
        body.extend_from_slice(&item.encode());
    }
    Ok(body)
}

/// `moov` with our tags set, every enclosing box resized; missing `udta`/`meta`/`ilst`
/// boxes are created.
fn retag_moov(moov: &[u8], items: &[ExtraTag], drop_grouping: Option<&str>) -> io::Result<Vec<u8>> {
    let find = |start: usize, end: usize, typ: &[u8; 4]| -> io::Result<Option<(usize, usize)>> {
        Ok(children(moov, start, end)?.into_iter().find(|(t, _, _)| t == typ).map(|(_, o, s)| (o, s)))
    };
    let udta = find(8, moov.len(), b"udta")?;
    let meta = match udta { Some((o, s)) => find(o + 8, o + s, b"meta")?, None => None };
    let ilst = match meta { Some((o, s)) => find(o + 12, o + s, b"ilst")?, None => None };

    let ilst_body = new_ilst_body(moov, ilst.map(|(o, s)| (o + 8, o + s)), items, drop_grouping)?;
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
        Some(m) => boxed(b"meta", &replace(m, 8, ilst, &new_ilst)),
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
    let moov_len = moov.len();
    let out = boxed(b"moov", &replace((0, moov_len), 8, udta, &new_udta));
    if out.len() > u32::MAX as usize {
        return Err(unsupported("moov box too large"));
    }
    Ok(out)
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
    /// A track whose chunk-offset table points into the mdat at `mdat_body`.
    fn trak(mdat_body: u32) -> Vec<u8> {
        let stco = atom(b"stco", &[&[0u8; 4][..], &2u32.to_be_bytes(), &mdat_body.to_be_bytes(), &(mdat_body + 1000).to_be_bytes()].concat());
        atom(b"trak", &atom(b"mdia", &atom(b"minf", &atom(b"stbl", &stco))))
    }
    fn book(moov_last: bool, items: &[Vec<u8>]) -> Vec<u8> {
        let ftyp = atom(b"ftyp", b"M4B \0\0\0\0M4B mp42isom");
        let ilst = atom(b"ilst", &[atom(b"covr", &vec![0xAB; 50_000]), items.concat()].concat());
        let meta = atom(b"meta", &[vec![0, 0, 0, 0], atom(b"hdlr", &[0; 25]), ilst].concat());
        let mdat = atom(b"mdat", &vec![0x55; 100_000]);
        let moov_for = |mdat_body: u32| atom(b"moov", &[atom(b"mvhd", &[1; 100]), trak(mdat_body), atom(b"udta", &meta)].concat());
        if moov_last {
            let mdat_body = (ftyp.len() + 8) as u32;
            [ftyp, mdat, moov_for(mdat_body)].concat()
        } else {
            let moov_len = moov_for(0).len();
            let mdat_body = (ftyp.len() + moov_len + 8) as u32;
            [ftyp, moov_for(mdat_body), mdat].concat()
        }
    }
    fn mdat_of(bytes: &[u8]) -> (usize, Vec<u8>) {
        let i = bytes.windows(4).position(|w| w == b"mdat").unwrap() - 4;
        let size = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        (i, bytes[i..i + size].to_vec())
    }
    /// The first chunk offset in the file's (first) stco.
    fn first_chunk(bytes: &[u8]) -> usize {
        let i = bytes.windows(4).position(|w| w == b"stco").unwrap() - 4;
        u32::from_be_bytes(bytes[i + 16..i + 20].try_into().unwrap()) as usize
    }
    fn tags() -> IdentityTags {
        IdentityTags { source: "audible".into(), id: "B00I2VWW5U".into(), asin: Some("B00I2VWW5U".into()), isbn: None }
    }
    fn read(path: &Path) -> crate::tags::FileIdentity {
        read_identity(&mut File::open(path).unwrap()).unwrap()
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
            assert_eq!(mdat_of(&after), mdat_of(&original), "audio unchanged and unmoved");
            let id = read(&path);
            assert_eq!(id.source.as_deref(), Some("audible"), "{moov_last} {placement:?}");
            assert_eq!(id.asin.as_deref(), Some("B00I2VWW5U"));
            assert_eq!(id.version.as_deref(), Some("1"));
            assert!(after.windows(4).any(|w| w == b"\xa9nam"), "other tags kept");
        }
    }

    #[test]
    fn rewrite_keeps_a_faststart_layout_and_shifts_the_chunk_offsets() {
        for moov_last in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("b.m4b");
            let original = book(moov_last, &[atom(b"\xa9grp", &data("B00I2VWW5U"))]);
            std::fs::write(&path, &original).unwrap();
            let (mdat_at, mdat) = mdat_of(&original);
            assert_eq!(first_chunk(&original), mdat_at + 8);

            rewrite_m4b(&path, &tags(), true).unwrap();

            let after = std::fs::read(&path).unwrap();
            let (new_mdat_at, new_mdat) = mdat_of(&after);
            assert_eq!(new_mdat, mdat, "audio bytes unchanged");
            assert_eq!(first_chunk(&after), new_mdat_at + 8, "chunk offsets point at the audio ({moov_last})");
            let moov_at = after.windows(4).position(|w| w == b"moov").unwrap();
            assert_eq!(moov_at < new_mdat_at, !moov_last, "layout kept");
            assert_eq!(after.windows(4).filter(|w| *w == b"free").count(), 0, "nothing left behind");
            assert_eq!(read(&path).grouping, None);
            assert_eq!(read(&path).id.as_deref(), Some("B00I2VWW5U"));
            assert!(std::fs::read_dir(dir.path()).unwrap().count() == 1, "no temp file left");
        }
    }

    /// A very long book's sample tables make its `moov` far bigger than usual; a 265-hour
    /// one (164 MB) was left without identity tags.
    #[test]
    fn a_very_long_books_moov_is_still_tagged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.m4b");
        // Padding stands in for the sample tables.
        let padding = atom(b"free", &vec![0; 170 * 1024 * 1024]);
        let ftyp = atom(b"ftyp", b"M4B \0\0\0\0M4B mp42isom");
        let moov = atom(b"moov", &[atom(b"mvhd", &[1; 100]), padding].concat());
        std::fs::write(&path, [ftyp, moov, atom(b"mdat", &[0x55; 16])].concat()).unwrap();

        rewrite_m4b(&path, &tags(), true).unwrap();

        assert_eq!(read(&path).id.as_deref(), Some("B00I2VWW5U"));
    }

    /// Review finding 1: appending after a box that runs to the end of the file, or after
    /// stray bytes, put the new moov inside the audio and retired the only good one.
    #[test]
    fn files_whose_boxes_dont_tile_are_refused_and_left_untouched() {
        let mut to_end = book(false, &[]);
        let (mdat_at, _) = mdat_of(&to_end);
        to_end[mdat_at..mdat_at + 4].copy_from_slice(&0u32.to_be_bytes()); // mdat size 0
        let mut stray = book(false, &[]);
        stray.extend_from_slice(b"\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a"); // 10 junk bytes
        for bytes in [to_end, stray] {
            for placement in [Placement::Compact, Placement::CrashSafe] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("b.m4b");
                std::fs::write(&path, &bytes).unwrap();
                assert!(write_m4b(&path, &tags(), placement, false).is_err());
                assert_eq!(std::fs::read(&path).unwrap(), bytes, "untouched");
                assert!(rewrite_m4b(&path, &tags(), false).is_err());
                assert_eq!(std::fs::read(&path).unwrap(), bytes, "untouched by rewrite");
            }
        }
    }

    /// Review finding 3: a crash during the append leaves part of the new moov at the end.
    #[test]
    fn a_half_written_moov_from_an_interrupted_run_is_cut_off_and_the_retag_finished() {
        for cut in [3usize, 200] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("b.m4b");
            let original = book(false, &[]);
            let moov_at = original.windows(4).position(|w| w == b"moov").unwrap() - 4;
            let moov_size = u32::from_be_bytes(original[moov_at..moov_at + 4].try_into().unwrap()) as usize;
            let mut bytes = original.clone();
            bytes.extend_from_slice(&original[moov_at..moov_at + moov_size][..cut]);
            std::fs::write(&path, &bytes).unwrap();

            assert_eq!(write_m4b(&path, &tags(), Placement::CrashSafe, false).unwrap(), Written::Appended);
            let after = std::fs::read(&path).unwrap();
            assert_eq!(mdat_of(&after), mdat_of(&original));
            assert_eq!(read(&path).source.as_deref(), Some("audible"), "cut {cut}");
            assert_eq!(after.windows(4).filter(|w| *w == b"moov").count(), 1);
        }
    }

    #[test]
    fn retagging_replaces_our_keys_and_drops_the_old_grouping_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.m4b");
        let items = [atom(b"\xa9grp", &data("B00I2VWW5U")), freeform(ITUNES_MEAN, "ASIN", "WRONG"), freeform(ITUNES_MEAN, "MY_TAG", "keep me")];
        std::fs::write(&path, book(true, &items)).unwrap();

        write_m4b(&path, &tags(), Placement::CrashSafe, true).unwrap();
        write_m4b(&path, &tags(), Placement::CrashSafe, true).unwrap(); // twice: still one of each

        let bytes = std::fs::read(&path).unwrap();
        let id = read(&path);
        assert_eq!(id.asin.as_deref(), Some("B00I2VWW5U"), "ASIN replaced");
        assert_eq!(id.grouping, None, "©grp product-id marker dropped");
        assert!(bytes.windows(6).any(|w| w == b"MY_TAG"), "someone else's tag kept");
        assert_eq!(bytes.windows(4).filter(|w| *w == b"moov").count(), 1, "one active moov; retired ones are free");
    }

    /// The `ilst` items of the file at `path`, as (atom, mean, name, value).
    fn ilst_items(path: &Path) -> Vec<(String, Option<String>, Option<String>, Option<String>)> {
        let bytes = std::fs::read(path).unwrap();
        let ilst = bytes.windows(4).position(|w| w == b"ilst").unwrap() - 4;
        let size = u32::from_be_bytes(bytes[ilst..ilst + 4].try_into().unwrap()) as usize;
        children(&bytes, ilst + 8, ilst + size)
            .unwrap()
            .into_iter()
            .filter(|(typ, _, _)| typ != b"covr")
            .map(|(typ, off, size)| {
                let end = off + size;
                (
                    String::from_utf8_lossy(&typ).into_owned(),
                    item_text(&bytes, off + 8, end, b"mean", 4),
                    item_text(&bytes, off + 8, end, b"name", 4),
                    item_text(&bytes, off + 8, end, b"data", 8),
                )
            })
            .collect()
    }

    #[test]
    fn extra_items_replace_their_own_kind_and_leave_other_domains_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.m4b");
        let items = [
            freeform(PILABOR_MEAN, "SERIES", "Old Saga"),
            freeform(ITUNES_MEAN, "SERIES", "someone else's"),
            atom(b"asin", &data("B0OLD")),
        ];
        std::fs::write(&path, book(false, &items)).unwrap();
        let extra = [
            ExtraTag::Freeform { mean: PILABOR_MEAN, name: "SERIES", value: "Saga".into() },
            ExtraTag::Freeform { mean: PILABOR_MEAN, name: "AUDIBLE_ASIN", value: "B00I2VWW5U".into() },
            ExtraTag::Text { atom: *b"asin", value: "B00I2VWW5U".into() },
        ];
        rewrite_m4b_with(&path, &tags(), &extra, true).unwrap();
        rewrite_m4b_with(&path, &tags(), &extra, true).unwrap(); // twice: still one of each

        let found = ilst_items(&path);
        let item = |typ: &str, mean: Option<&str>, name: Option<&str>| {
            found
                .iter()
                .filter(|(t, m, n, _)| t == typ && m.as_deref() == mean && n.as_deref() == name)
                .map(|(_, _, _, v)| v.clone().unwrap_or_default())
                .collect::<Vec<_>>()
        };
        assert_eq!(item("----", Some(PILABOR_MEAN), Some("SERIES")), vec!["Saga"]);
        assert_eq!(item("----", Some(ITUNES_MEAN), Some("SERIES")), vec!["someone else's"]);
        assert_eq!(item("----", Some(PILABOR_MEAN), Some("AUDIBLE_ASIN")), vec!["B00I2VWW5U"]);
        assert_eq!(item("asin", None, None), vec!["B00I2VWW5U"]);
        assert_eq!(item("----", Some(ITUNES_MEAN), Some("LIBRISYNC_ID")), vec!["B00I2VWW5U"]);
        assert_eq!(read(&path).asin.as_deref(), Some("B00I2VWW5U"));
    }

    #[test]
    fn a_file_without_tags_gets_a_fresh_metadata_box() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.m4a");
        let moov = atom(b"moov", &atom(b"mvhd", &[1; 100]));
        let bytes = [atom(b"ftyp", b"M4A \0\0\0\0"), atom(b"mdat", &[7; 1000]), moov].concat();
        std::fs::write(&path, bytes).unwrap();
        write_m4b(&path, &tags(), Placement::Compact, false).unwrap();
        assert_eq!(read(&path).id.as_deref(), Some("B00I2VWW5U"));
    }

    #[test]
    fn a_complete_leftover_copy_from_an_interrupted_run_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.m4b");
        let mut bytes = book(false, &[]);
        let moov_at = bytes.windows(4).position(|w| w == b"moov").unwrap() - 4;
        let size = u32::from_be_bytes(bytes[moov_at..moov_at + 4].try_into().unwrap()) as usize;
        let copy = bytes[moov_at..moov_at + size].to_vec();
        bytes.extend_from_slice(&copy);
        std::fs::write(&path, &bytes).unwrap();

        write_m4b(&path, &tags(), Placement::CrashSafe, false).unwrap();
        let after = std::fs::read(&path).unwrap();
        assert_eq!(after.windows(4).filter(|w| *w == b"moov").count(), 1, "the stale copy is gone");
        assert_eq!(read(&path).source.as_deref(), Some("audible"));
    }

    /// Second review, B1: a box in a track we can't parse (here a 64-bit size header) could
    /// hide a chunk-offset table; the rewrite must refuse instead of leaving it unshifted.
    #[test]
    fn a_rewrite_refuses_a_track_it_cannot_fully_parse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.m4b");
        let stco = atom(b"stco", &[&[0u8; 4][..], &1u32.to_be_bytes(), &700u32.to_be_bytes()].concat());
        let mut largesize = 1u32.to_be_bytes().to_vec(); // size 1: a 64-bit size follows
        largesize.extend_from_slice(b"hdlr");
        largesize.extend_from_slice(&24u64.to_be_bytes());
        largesize.extend_from_slice(&[0u8; 8]);
        let mdia = atom(b"mdia", &[largesize, atom(b"minf", &atom(b"stbl", &stco))].concat());
        let moov = atom(b"moov", &[atom(b"mvhd", &[1; 100]), atom(b"trak", &mdia)].concat());
        let bytes = [atom(b"ftyp", b"M4B \0\0\0\0"), moov, atom(b"mdat", &[7; 2000])].concat();
        std::fs::write(&path, &bytes).unwrap();
        assert!(rewrite_m4b(&path, &tags(), false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "original untouched");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temp file left");
    }

    #[test]
    fn fragmented_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.m4a");
        let moov = atom(b"moov", &[atom(b"mvhd", &[1; 100]), atom(b"mvex", &[0; 20])].concat());
        let bytes = [atom(b"ftyp", b"M4A \0\0\0\0"), moov, atom(b"moof", &[0; 30]), atom(b"mdat", &[7; 100])].concat();
        std::fs::write(&path, &bytes).unwrap();
        assert!(write_m4b(&path, &tags(), Placement::CrashSafe, false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}
