//! Reading identity tags without reading the audio.
//!
//! An M4B's tags live in its `moov` box, which can sit after hundreds of MB of audio, so
//! the reader seeks from box header to box header and reads only the tag atoms it wants
//! (never the cover art). An MP3's ID3v2 tag sits at the start of the file; frames other
//! than the few that can hold an id are skipped by seeking.

use std::io::{self, Read, Seek, SeekFrom};

use serde::Serialize;

/// The identity tags found in one file. Values are trimmed; empty ones are absent.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct FileIdentity {
    /// `LIBRISYNC_SOURCE`: the provider the file came from.
    pub source: Option<String>,
    /// `LIBRISYNC_ID`: the product id LibriSync stores the book under.
    pub id: Option<String>,
    pub asin: Option<String>,
    pub isbn: Option<String>,
    /// `grouping`: where the Android app wrote the product id before `LIBRISYNC_ID`.
    pub grouping: Option<String>,
    /// `LIBRISYNC_TAGS`: the tag format version.
    pub version: Option<String>,
    /// `asin` came from an `AUDIBLE_ASIN` key, which a real `ASIN` key overrides.
    #[serde(skip)]
    pub(crate) asin_from_alias: bool,
}

impl FileIdentity {
    /// Every value that may be a book's product id, most specific first, without repeats.
    pub fn candidate_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for value in [&self.id, &self.grouping, &self.asin, &self.isbn].into_iter().flatten() {
            if !ids.iter().any(|v| v.eq_ignore_ascii_case(value)) {
                ids.push(value.clone());
            }
        }
        ids
    }

    pub fn is_empty(&self) -> bool {
        self.candidate_ids().is_empty() && self.source.is_none() && self.version.is_none()
    }

    /// Record `value` under `key` if the key is one of ours. Names are matched without
    /// regard to case: the server writes `asin`, other tools `ASIN`.
    fn set(&mut self, key: &str, value: &str) {
        let value = value.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        if value.is_empty() {
            return;
        }
        let key = key.trim().to_ascii_lowercase();
        // Other tools write AUDIBLE_ASIN; a real ASIN (ours) wins whichever comes first.
        if key == "asin" && self.asin_from_alias {
            self.asin = Some(value.to_string());
            self.asin_from_alias = false;
            return;
        }
        if key == "audible_asin" && self.asin.is_none() {
            self.asin = Some(value.to_string());
            self.asin_from_alias = true;
            return;
        }
        let slot = match key.as_str() {
            "librisync_source" => &mut self.source,
            "librisync_id" => &mut self.id,
            "asin" => &mut self.asin,
            "isbn" => &mut self.isbn,
            "grouping" => &mut self.grouping,
            "librisync_tags" => &mut self.version,
            _ => return,
        };
        if slot.is_none() {
            *slot = Some(value.to_string());
        }
    }
}

/// The identity tags of an M4B/M4A or MP3. Any other file, or one too damaged to read,
/// gives an empty [`FileIdentity`]; only I/O failures are errors.
pub fn read_identity<R: Read + Seek>(r: &mut R) -> io::Result<FileIdentity> {
    let mut head = [0u8; 10];
    r.seek(SeekFrom::Start(0))?;
    let n = read_up_to(r, &mut head)?;
    if n == 10 && &head[..3] == b"ID3" {
        return id3::read(r, &head);
    }
    if n >= 8 && &head[4..8] == b"ftyp" {
        return mp4::read(r);
    }
    Ok(FileIdentity::default())
}

/// Read until `buf` is full or the input ends.
fn read_up_to<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

fn read_exact_at<R: Read + Seek>(r: &mut R, offset: u64, len: usize) -> io::Result<Option<Vec<u8>>> {
    r.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    Ok((read_up_to(r, &mut buf)? == len).then_some(buf))
}

mod mp4 {
    use super::*;

    /// No tag atom we want is anywhere near this; larger ones (cover art) are skipped.
    const MAX_ITEM: u64 = 64 * 1024;

    struct Atom {
        typ: [u8; 4],
        /// Where the atom's body starts (after its header).
        body: u64,
        /// Where the atom ends.
        end: u64,
    }

    /// The atoms directly inside `[start, end)`. Stops at the first malformed header.
    fn children<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> io::Result<Vec<Atom>> {
        let mut out = Vec::new();
        let mut off = start;
        while off + 8 <= end {
            let Some(h) = read_exact_at(r, off, 8)? else { break };
            let size32 = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
            let typ = [h[4], h[5], h[6], h[7]];
            let (size, header) = match size32 {
                0 => (end - off, 8),
                1 => {
                    let Some(l) = read_exact_at(r, off + 8, 8)? else { break };
                    (u64::from_be_bytes(l.try_into().expect("8 bytes")), 16)
                }
                s => (s, 8),
            };
            // Sizes come from whatever file is in the folder: never let them overflow.
            let Some(box_end) = off.checked_add(size).filter(|e| *e <= end) else { break };
            if size < header {
                break;
            }
            out.push(Atom { typ, body: off + header, end: box_end });
            off = box_end;
        }
        Ok(out)
    }

    fn find(atoms: &[Atom], typ: &[u8; 4]) -> Option<(u64, u64)> {
        atoms.iter().find(|a| &a.typ == typ).map(|a| (a.body, a.end))
    }

    pub(super) fn read<R: Read + Seek>(r: &mut R) -> io::Result<FileIdentity> {
        let mut identity = FileIdentity::default();
        let len = r.seek(SeekFrom::End(0))?;
        let top = children(r, 0, len)?;
        let Some((moov, moov_end)) = find(&top, b"moov") else { return Ok(identity) };
        let Some((udta, udta_end)) = find(&children(r, moov, moov_end)?, b"udta") else { return Ok(identity) };
        let Some((meta, meta_end)) = find(&children(r, udta, udta_end)?, b"meta") else { return Ok(identity) };
        // `meta` is a full box: version and flags come before its children.
        let Some((ilst, ilst_end)) = find(&children(r, meta + 4, meta_end)?, b"ilst") else { return Ok(identity) };

        for item in children(r, ilst, ilst_end)? {
            let wanted = &item.typ == b"----" || &item.typ == b"\xa9grp";
            if !wanted || item.end - item.body > MAX_ITEM {
                continue;
            }
            let parts = children(r, item.body, item.end)?;
            let Some(value) = data_text(r, &parts)? else { continue };
            if &item.typ == b"\xa9grp" {
                identity.set("grouping", &value);
            } else if let Some(name) = full_box_text(r, &parts, b"name")? {
                identity.set(&name, &value);
            }
        }
        Ok(identity)
    }

    /// The text of a `mean`/`name` full box (version and flags, then the text).
    fn full_box_text<R: Read + Seek>(r: &mut R, parts: &[Atom], typ: &[u8; 4]) -> io::Result<Option<String>> {
        let Some(a) = parts.iter().find(|a| &a.typ == typ) else { return Ok(None) };
        if a.end < a.body + 4 {
            return Ok(None);
        }
        let bytes = read_exact_at(r, a.body + 4, (a.end - a.body - 4) as usize)?;
        Ok(bytes.map(|b| String::from_utf8_lossy(&b).into_owned()))
    }

    /// The value of a `data` atom when it holds UTF-8 text (type 1) or a number-free
    /// string a tool wrote as type 0.
    fn data_text<R: Read + Seek>(r: &mut R, parts: &[Atom]) -> io::Result<Option<String>> {
        let Some(a) = parts.iter().find(|a| &a.typ == b"data") else { return Ok(None) };
        if a.end < a.body + 8 {
            return Ok(None);
        }
        let Some(head) = read_exact_at(r, a.body, 8)? else { return Ok(None) };
        let kind = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) & 0x00ff_ffff;
        if kind != 1 && kind != 0 {
            return Ok(None);
        }
        let bytes = read_exact_at(r, a.body + 8, (a.end - a.body - 8) as usize)?;
        Ok(bytes.and_then(|b| String::from_utf8(b).ok()))
    }
}

mod id3 {
    use super::*;

    /// A TXXX/TIT1 frame bigger than this holds no id; it is skipped.
    const MAX_FRAME: u32 = 64 * 1024;

    fn syncsafe(b: &[u8]) -> u32 {
        b.iter().take(4).fold(0, |acc, &x| (acc << 7) | (x & 0x7f) as u32)
    }

    pub(super) fn read<R: Read + Seek>(r: &mut R, header: &[u8; 10]) -> io::Result<FileIdentity> {
        let mut identity = FileIdentity::default();
        let major = header[3];
        let flags = header[5];
        // v2.2 has 3-letter frames and predates anything we write; a whole-tag
        // unsynchronised tag would need un-escaping that no writer we know of uses.
        if !(major == 3 || major == 4) || flags & 0x80 != 0 {
            return Ok(identity);
        }
        let end = 10 + syncsafe(&header[6..10]) as u64;
        let mut off = 10u64;
        if flags & 0x40 != 0 {
            let Some(ext) = read_exact_at(r, off, 4)? else { return Ok(identity) };
            // v2.3 gives the size after the size field; v2.4 the whole header, syncsafe.
            off += if major == 4 { syncsafe(&ext) as u64 } else { 4 + u32::from_be_bytes(ext.try_into().expect("4")) as u64 };
        }

        while off + 10 <= end {
            let Some(h) = read_exact_at(r, off, 10)? else { break };
            if h[0] == 0 {
                break; // padding
            }
            let id = [h[0], h[1], h[2], h[3]];
            // v2.4 sizes are sync-safe, but some writers (iTunes) put plain sizes there. A
            // byte with its top bit set can't be sync-safe; otherwise the reading that lands
            // on a plausible next frame (or the end of the frames) wins.
            let plain = u32::from_be_bytes([h[4], h[5], h[6], h[7]]);
            let size = if major != 4 {
                plain
            } else if h[4..8].iter().any(|b| b & 0x80 != 0) {
                plain
            } else {
                let safe = syncsafe(&h[4..8]);
                if safe != plain && !next_frame_ok(r, off + 10 + safe as u64, end)? && next_frame_ok(r, off + 10 + plain as u64, end)? {
                    plain
                } else {
                    safe
                }
            };
            let mut body = off + 10;
            off = body + size as u64;
            if off > end {
                break;
            }
            let wanted = matches!(&id, b"TXXX" | b"TIT1" | b"GRP1");
            // Format flags. Compressed, encrypted or unsynchronised frames aren't text we
            // can read; a grouping-identity byte and a data-length indicator precede the
            // text and are skipped.
            let flags = h[9];
            let (encoded, prefix) = if major == 4 {
                (flags & 0x0e != 0, (flags & 0x40 != 0) as u64 + 4 * (flags & 0x01 != 0) as u64)
            } else {
                (flags & 0xc0 != 0, (flags & 0x20 != 0) as u64)
            };
            if !wanted || encoded || size as u64 <= prefix || size > MAX_FRAME {
                continue;
            }
            body += prefix;
            let Some(frame) = read_exact_at(r, body, (size as u64 - prefix) as usize)? else { break };
            let (encoding, text) = (frame[0], &frame[1..]);
            if &id == b"TXXX" {
                let (description, value) = split_txxx(encoding, text);
                identity.set(&description, &value);
            } else {
                identity.set("grouping", &decode(encoding, text));
            }
        }
        Ok(identity)
    }

    /// Whether `at` is where a frame (four uppercase letters or digits), the padding, or the
    /// end of the frames begins.
    fn next_frame_ok<R: Read + Seek>(r: &mut R, at: u64, end: u64) -> io::Result<bool> {
        if at > end {
            return Ok(false);
        }
        if at + 4 > end {
            return Ok(true);
        }
        Ok(match read_exact_at(r, at, 4)? {
            Some(id) => id[0] == 0 || id.iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
            None => true,
        })
    }

    /// A TXXX body: description, terminator, value.
    fn split_txxx(encoding: u8, text: &[u8]) -> (String, String) {
        let wide = encoding == 1 || encoding == 2;
        let split = if wide {
            text.chunks(2).position(|c| c == [0, 0]).map(|i| (i * 2, i * 2 + 2))
        } else {
            text.iter().position(|&b| b == 0).map(|i| (i, i + 1))
        };
        match split {
            Some((d, v)) => {
                let value = &text[v..];
                // UTF-16 values carry their own BOM; a value after a BOM'd description
                // may omit it, so give it the description's (only if it has one).
                let has_bom = |b: &[u8]| b.starts_with(&[0xff, 0xfe]) || b.starts_with(&[0xfe, 0xff]);
                let value = if encoding == 1 && has_bom(text) && !has_bom(value) {
                    let mut with_bom = text[..2].to_vec();
                    with_bom.extend_from_slice(value);
                    decode(encoding, &with_bom)
                } else {
                    decode(encoding, value)
                };
                (decode(encoding, &text[..d]), value)
            }
            None => (decode(encoding, text), String::new()),
        }
    }

    fn decode(encoding: u8, bytes: &[u8]) -> String {
        let text = match encoding {
            0 => bytes.iter().map(|&b| b as char).collect(),
            1 | 2 => {
                let (big_endian, body) = match bytes {
                    [0xfe, 0xff, rest @ ..] => (true, rest),
                    [0xff, 0xfe, rest @ ..] => (false, rest),
                    _ => (encoding == 2, bytes),
                };
                let units: Vec<u16> = (0..body.len() / 2)
                    .map(|i| [body[2 * i], body[2 * i + 1]])
                    .map(|c| if big_endian { u16::from_be_bytes(c) } else { u16::from_le_bytes(c) })
                    .collect();
                String::from_utf16_lossy(&units)
            }
            _ => String::from_utf8_lossy(bytes).into_owned(),
        };
        text.trim_end_matches('\0').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn atom(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(typ);
        out.extend_from_slice(body);
        out
    }
    fn data(text: &str) -> Vec<u8> {
        let mut body = vec![0, 0, 0, 1, 0, 0, 0, 0];
        body.extend_from_slice(text.as_bytes());
        atom(b"data", &body)
    }
    fn freeform(name: &str, value: &str) -> Vec<u8> {
        let mean = atom(b"mean", &[b"\0\0\0\0".as_slice(), b"com.apple.iTunes"].concat());
        let name = atom(b"name", &[b"\0\0\0\0".as_slice(), name.as_bytes()].concat());
        atom(b"----", &[mean, name, data(value)].concat())
    }
    fn m4b(items: &[Vec<u8>], moov_last: bool) -> Vec<u8> {
        let ilst = atom(b"ilst", &[atom(b"covr", &vec![0xAB; 200_000]), items.concat()].concat());
        let meta = atom(b"meta", &[vec![0, 0, 0, 0], atom(b"hdlr", &[0; 25]), ilst].concat());
        let moov = atom(b"moov", &[atom(b"mvhd", &[0; 100]), atom(b"udta", &meta)].concat());
        let mdat = atom(b"mdat", &vec![0x55; 300_000]);
        let ftyp = atom(b"ftyp", b"M4B \0\0\0\0M4B mp42isom");
        if moov_last { [ftyp, mdat, moov].concat() } else { [ftyp, moov, mdat].concat() }
    }

    #[test]
    fn m4b_ids_are_read_wherever_the_metadata_sits() {
        let items = [
            atom(b"\xa9nam", &data("Red Rising")),
            atom(b"\xa9grp", &data("B00I2VWW5U")),
            freeform("LIBRISYNC_SOURCE", "audible"),
            freeform("asin", "B00I2VWW5U"),
            freeform("ISBN", "9781470380281"),
        ];
        for moov_last in [true, false] {
            let id = read_identity(&mut Cursor::new(m4b(&items, moov_last))).unwrap();
            assert_eq!(id.source.as_deref(), Some("audible"));
            assert_eq!(id.grouping.as_deref(), Some("B00I2VWW5U"));
            assert_eq!(id.asin.as_deref(), Some("B00I2VWW5U"));
            assert_eq!(id.isbn.as_deref(), Some("9781470380281"));
            assert_eq!(id.candidate_ids(), ["B00I2VWW5U", "9781470380281"], "no repeats");
        }
    }

    #[test]
    fn an_m4b_without_tags_or_with_a_truncated_moov_is_just_empty() {
        let plain = m4b(&[atom(b"\xa9nam", &data("x"))], true);
        assert!(read_identity(&mut Cursor::new(plain.clone())).unwrap().is_empty());
        let cut = &plain[..plain.len() - 1000];
        assert!(read_identity(&mut Cursor::new(cut.to_vec())).unwrap().is_empty());
    }

    fn id3_frame_v3(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(body);
        out
    }
    fn id3_tag(major: u8, frames: &[Vec<u8>]) -> Vec<u8> {
        let mut body = frames.concat();
        body.extend_from_slice(&[0; 64]); // padding
        let n = body.len() as u32;
        let size = [(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f];
        let mut out = vec![b'I', b'D', b'3', major, 0, 0];
        out.extend_from_slice(&size);
        out.extend_from_slice(&body);
        out.extend_from_slice(&[0xff, 0xfb, 0x90, 0x00]); // an MPEG frame header follows
        out
    }

    #[test]
    fn mp3_txxx_and_grouping_are_read_in_each_text_encoding() {
        let utf16 = |s: &str| -> Vec<u8> {
            let mut out = vec![0xff, 0xfe];
            s.encode_utf16().for_each(|u| out.extend_from_slice(&u.to_le_bytes()));
            out
        };
        let frames = vec![
            id3_frame_v3(b"APIC", &vec![0; 5000]),
            id3_frame_v3(b"TXXX", &[b"\x00asin\x00B00I2VWW5U".as_slice()].concat()),
            id3_frame_v3(b"TXXX", &[vec![3], b"LIBRISYNC_ID\0audiobooksdotcom_207032".to_vec()].concat()),
            id3_frame_v3(b"TXXX", &[vec![1], utf16("LIBRISYNC_SOURCE"), vec![0, 0], utf16("audiobooksdotcom")].concat()),
            id3_frame_v3(b"TIT1", &[vec![0], b"audiobooksdotcom_207032".to_vec()].concat()),
        ];
        let id = read_identity(&mut Cursor::new(id3_tag(3, &frames))).unwrap();
        assert_eq!(id.asin.as_deref(), Some("B00I2VWW5U"));
        assert_eq!(id.id.as_deref(), Some("audiobooksdotcom_207032"));
        assert_eq!(id.source.as_deref(), Some("audiobooksdotcom"));
        assert_eq!(id.grouping.as_deref(), Some("audiobooksdotcom_207032"));
        assert_eq!(id.candidate_ids(), ["audiobooksdotcom_207032", "B00I2VWW5U"]);
    }

    #[test]
    fn id3_frame_flags_and_plain_v24_sizes_are_handled() {
        // v2.4 frame with a data-length indicator (flag 0x01): 4 bytes before the text.
        let body = [vec![0, 0, 0, 20], b"\x00LIBRISYNC_ID\x00chirp_42".to_vec()].concat();
        let n = body.len() as u32;
        let mut frame = b"TXXX".to_vec();
        frame.extend_from_slice(&[(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]);
        frame.extend_from_slice(&[0, 0x01]);
        frame.extend_from_slice(&body);
        let id = read_identity(&mut Cursor::new(id3_tag(4, &[frame]))).unwrap();
        assert_eq!(id.id.as_deref(), Some("chirp_42"));

        // v2.4 with a plain (non-sync-safe) size of 200 bytes: 0x00 0x00 0x00 0xC8.
        let value = "x".repeat(200 - 1 - "asin".len() - 1);
        let mut frame = b"TXXX".to_vec();
        frame.extend_from_slice(&200u32.to_be_bytes());
        frame.extend_from_slice(&[0, 0]);
        frame.extend_from_slice(&[b"\x00asin\x00".as_slice(), value.as_bytes()].concat());
        let id = read_identity(&mut Cursor::new(id3_tag(4, &[frame]))).unwrap();
        assert_eq!(id.asin.as_deref(), Some(value.as_str()));

        // A plain size whose bytes are all below 0x80 (300 = 00 00 01 2C), followed by a
        // second frame that must still be found.
        let value = "y".repeat(300 - 1 - "asin".len() - 1);
        let mut first = b"TXXX".to_vec();
        first.extend_from_slice(&300u32.to_be_bytes());
        first.extend_from_slice(&[0, 0]);
        first.extend_from_slice(&[b"\x00asin\x00".as_slice(), value.as_bytes()].concat());
        let body = b"\x00LIBRISYNC_ID\x00chirp_42";
        let mut second = b"TXXX".to_vec();
        second.extend_from_slice(&(body.len() as u32).to_be_bytes());
        second.extend_from_slice(&[0, 0]);
        second.extend_from_slice(body);
        let id = read_identity(&mut Cursor::new(id3_tag(4, &[first, second]))).unwrap();
        assert_eq!(id.asin.as_deref(), Some(value.as_str()));
        assert_eq!(id.id.as_deref(), Some("chirp_42"));
    }

    #[test]
    fn a_real_asin_wins_over_audible_asin_in_any_order() {
        for items in [
            [freeform("AUDIBLE_ASIN", "B0OLD00000"), freeform("ASIN", "B0NEW00000")],
            [freeform("ASIN", "B0NEW00000"), freeform("AUDIBLE_ASIN", "B0OLD00000")],
        ] {
            let id = read_identity(&mut Cursor::new(m4b(&items, true))).unwrap();
            assert_eq!(id.asin.as_deref(), Some("B0NEW00000"));
        }
        let only_alias = read_identity(&mut Cursor::new(m4b(&[freeform("AUDIBLE_ASIN", "B0OLD00000")], true))).unwrap();
        assert_eq!(only_alias.asin.as_deref(), Some("B0OLD00000"));
    }

    #[test]
    fn other_files_have_no_identity() {
        for bytes in [b"RIFF....WAVEfmt ".to_vec(), Vec::new(), b"ID3".to_vec()] {
            assert!(read_identity(&mut Cursor::new(bytes)).unwrap().is_empty());
        }
    }
}
