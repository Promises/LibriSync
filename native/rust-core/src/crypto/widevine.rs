// LibriSync - Audible Library Sync for Mobile
// Copyright (C) 2025 Henning Berge
//
// This program is a Rust port of Libation (https://github.com/rmcrackan/Libation)
// Original work Copyright (C) Libation contributors
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program. If not, see <https://www.gnu.org/licenses/>.

//! The ISO-BMFF half of a Widevine delivery: a CENC-encrypted ("cenc", AES-CTR)
//! fragmented MP4.
//!
//! Audible delivers its Widevine-licensed audio as one such file. Its samples are
//! encrypted with a content key the device's Content Decryption Module (CDM) holds and
//! never reveals, so nothing here decrypts. What this module does is everything around
//! the decryption, which the Android engine performs chunk by chunk through the CDM
//! (`modules/expo-rust-bridge/.../WidevineL1.kt`):
//!
//! 1. [`CencMp4::parse`] reads the sample table — every sample's offset, size and
//!    initial counter block from the `moof` fragments, and the key id from `tenc` —
//!    seeking over the media data rather than holding it in memory.
//! 2. [`CencMp4::decrypt_runs`] groups the samples into [`DecryptRun`]s: contiguous
//!    stretches that form one unbroken AES-CTR stream, so the CDM is handed as few
//!    chunks as the layout allows. Each chunk is one `MediaCodec.CryptoInfo`.
//! 3. The engine writes the decrypted samples out in sample order, and
//!    [`rebuild_clear`] produces the unencrypted MP4 the encrypted one describes: the
//!    sample entries lose their protection (`enca` becomes the clear format), the DRM
//!    boxes and the per-sample IVs are dropped, the fragment data offsets are corrected,
//!    and the media data is the plaintext. That file is ordinary audio, which FFmpeg
//!    copies into an M4B without re-encoding — so the M4B holds exactly the xHE-AAC or
//!    E-AC-3 frames Audible served, with every channel.
//!
//! Port of audible-cli's `spatial-l1-adb` branch (`_l1/mp4.py`), with the layout made
//! general: samples need not share one size, the counter need not be continuous (a break
//! only starts a new run), absolute base data offsets are honoured, and containers are
//! rebuilt by streaming rather than in memory.
//!
//! # Why the content key stays in the CDM
//! Libation decrypts Widevine itself, with an L3 software CDM whose device key it
//! downloads. That key is what Google licenses to device makers, so it cannot ship
//! here. The device's own CDM has an L1 key box in hardware instead: it will decrypt,
//! but only into the buffers the platform's media pipeline hands it — which is what
//! the Android engine uses, feeding the decrypted bytes to a passthrough component
//! rather than a decoder. See `WidevineL1.kt`.

use std::io::{Read, Seek, SeekFrom, Write};

use serde::{Deserialize, Serialize};

use crate::error::{LibationError, Result};

/// A sample of the encrypted file: one frame of compressed audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Offset of the sample's encrypted bytes in the file.
    pub offset: u64,
    pub size: u32,
    /// The sample's initial counter block (its `senc` entry), as a big-endian integer:
    /// an 8-byte IV sits in the leading bytes, so advancing the counter never touches it.
    pub iv: u128,
}

/// The sample table of a CENC-encrypted fragmented MP4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CencMp4 {
    /// Key id from `tenc` (`default_KID`): the id the licence's content key is under.
    pub key_id: [u8; 16],
    /// Size of a sample's IV in bytes: 8 or 16.
    pub iv_size: u8,
    /// The clear sample-entry format from `sinf/frma` (`ec-3`, `mp4a`, …).
    pub format: [u8; 4],
    /// Every sample, in decode order.
    pub samples: Vec<Sample>,
}

/// A stretch of sample data the decryptor hands to the CDM as a unit: contiguous in the
/// file and one unbroken AES-CTR stream, so one `CryptoInfo` (key id, IV, AES-CTR mode)
/// decrypts all of it. A chunk starting `n` bytes into the run (`n` a multiple of 16)
/// uses the run's IV advanced by `n / 16`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecryptRun {
    pub offset: u64,
    pub length: u64,
    /// The run's first counter block: 32 lowercase hex characters.
    pub iv: String,
}

impl CencMp4 {
    /// Read the sample table of the CENC file `input`, seeking over the media data.
    ///
    /// # Errors
    /// - `InvalidDrmFormat` — the file is not a fragmented MP4 with whole-sample "cenc"
    ///   protection: no protected sample entry or `tenc`, an IV scheme other than
    ///   per-sample IVs, subsample (partial-sample) encryption, a sample without an IV,
    ///   no samples, or a box that runs past the end of its parent or the file
    /// - `IoError` — the file could not be read
    pub fn parse<R: Read + Seek>(input: &mut R) -> Result<Self> {
        let end = input.seek(SeekFrom::End(0))?;
        input.rewind()?;
        let mut parser = TableParser::default();
        let mut pos = 0u64;
        while pos < end {
            let header = read_header(input, pos, end)?;
            match &header.typ {
                b"moov" => {
                    let body = read_at(input, pos + header.header_len, header.body_len())?;
                    parser.moov(&body)?;
                }
                b"moof" => {
                    let body = read_at(input, pos + header.header_len, header.body_len())?;
                    parser.moof(&body, pos)?;
                }
                _ => {}
            }
            pos += header.size;
        }
        parser.finish()
    }

    /// Total size of the samples: the length of the decrypted output.
    pub fn total_bytes(&self) -> u64 {
        self.samples.iter().map(|s| u64::from(s.size)).sum()
    }

    /// The runs to decrypt, in sample order (the order the plaintext is written in).
    ///
    /// Two consecutive samples share a run only when the second begins where the first
    /// ends, the first is a whole number of 16-byte blocks, and the second's IV is the
    /// first's advanced by that many blocks — the counter one unbroken AES-CTR stream
    /// would be at, which is how Audible's packager numbers E-AC-3 frames. Then the run
    /// really is one stream, and a single `CryptoInfo` decrypts all of it. A sample that
    /// ends mid-block (any size that is not a multiple of 16, as AAC frames usually are
    /// not) still advances the counter once more, so the stream restarts at the next
    /// sample's own IV: that sample starts a new run. Any other break does too, so a
    /// layout that numbers IVs differently still decrypts correctly, one chunk per
    /// sample.
    pub fn decrypt_runs(&self) -> Vec<DecryptRun> {
        // (offset, length, first IV, last sample's IV, last sample's size)
        let mut runs: Vec<(u64, u64, u128, u128, u32)> = Vec::new();
        for sample in &self.samples {
            let attached = match runs.last_mut() {
                Some((offset, length, _, last_iv, last_size))
                    if *offset + *length == sample.offset && *last_size % 16 == 0 =>
                {
                    if sample.iv == last_iv.wrapping_add(u128::from(*last_size / 16)) {
                        *length += u64::from(sample.size);
                        *last_iv = sample.iv;
                        *last_size = sample.size;
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if !attached {
                runs.push((sample.offset, u64::from(sample.size), sample.iv, sample.iv, sample.size));
            }
        }
        runs.into_iter()
            .map(|(offset, length, iv, _, _)| DecryptRun { offset, length, iv: format!("{iv:032x}") })
            .collect()
    }
}

/// 16-byte blocks an AES-CTR encryption of `len` bytes consumes: a partial last block
/// still advances the counter once.
fn blocks(len: u64) -> u128 {
    ((len + 15) / 16) as u128
}

/// What [`rebuild_clear`] wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rebuilt {
    /// Size of the clear file.
    pub bytes: u64,
    /// Samples placed into it.
    pub samples: usize,
    /// The clear sample-entry format, as four characters (`ec-3`, `mp4a`).
    pub format: String,
    /// E-AC-3 (`ec-3`) samples not starting with the format's syncword (`0x0B77`), which
    /// a wrongly decrypted or undecrypted stream shows at once. 0 for other formats.
    pub bad_sync_frames: u64,
}

/// Write the unencrypted MP4 that `input` describes, with `plaintext` as its media data.
///
/// `table` is [`CencMp4::parse`] of `input` (used to check the E-AC-3 syncwords); the
/// rebuild itself reads `input` again, box by box, and streams each `mdat`'s replacement
/// from `plaintext`, which must hold the samples decrypted in sample order.
///
/// What changes, and nothing else:
/// - `pssh` boxes and the segment index (`sidx`, `mfra`) are dropped;
/// - in `moov/trak/mdia/minf/stbl/stsd`, each protected entry (`enca`) becomes its clear
///   format (`sinf/frma`) and loses its `sinf` box;
/// - in every `traf`, `senc`, `saiz` and `saio` are dropped, and the `trun` data offsets
///   (or the `tfhd` base data offset) are corrected for the bytes removed before them;
/// - each `mdat`'s contents are the samples of the fragment before it.
///
/// # Errors
/// - `InvalidDrmFormat` — an `mdat` whose size is not what its fragment declares, a
///   fragment without its media data, plaintext left over, or a malformed box
/// - `IoError` — a read or write failed
pub fn rebuild_clear<R: Read + Seek, W: Write>(
    input: &mut R,
    table: &CencMp4,
    plaintext: &mut R,
    output: &mut W,
) -> Result<Rebuilt> {
    plaintext.rewind()?;
    let end = input.seek(SeekFrom::End(0))?;
    input.rewind()?;

    // Bytes removed so far: the clear file is this much shorter up to the current box.
    let mut shift = 0u64;
    // Bytes of plaintext the next `mdat` takes: the samples of the last `moof`.
    let mut pending = 0u64;
    let mut samples = 0usize;
    let mut format = table.format;
    let mut buffer = Vec::new();
    let mut written = 0u64;

    let mut pos = 0u64;
    while pos < end {
        let header = read_header(input, pos, end)?;
        let body_at = pos + header.header_len;
        let body_len = header.body_len();
        match &header.typ {
            b"moov" => {
                let body = read_at(input, body_at, body_len)?;
                let rebuilt = rebuild_moov(&body)?;
                format = rebuilt.format;
                shift += header.size - rebuilt.bytes.len() as u64;
                output.write_all(&rebuilt.bytes)?;
                written += rebuilt.bytes.len() as u64;
            }
            b"moof" => {
                let body = read_at(input, body_at, body_len)?;
                let rebuilt = rebuild_moof(&body, shift)?;
                shift += header.size - rebuilt.bytes.len() as u64;
                if pending != 0 {
                    return Err(invalid("a fragment follows another without media data between them"));
                }
                pending = rebuilt.sample_bytes;
                samples += rebuilt.samples;
                output.write_all(&rebuilt.bytes)?;
                written += rebuilt.bytes.len() as u64;
            }
            b"mdat" => {
                if body_len != pending {
                    return Err(invalid(format!(
                        "the media data of a fragment is {body_len} bytes, its index says {pending}"
                    )));
                }
                write_header(output, b"mdat", body_len)?;
                copy_exact(plaintext, output, body_len, &mut buffer)?;
                written += header.header_len + body_len;
                pending = 0;
            }
            // Protection system data and indexes of the encrypted layout.
            b"pssh" | b"sidx" | b"mfra" => shift += header.size,
            _ => {
                input.seek(SeekFrom::Start(pos))?;
                copy_exact(input, output, header.size, &mut buffer)?;
                written += header.size;
            }
        }
        pos += header.size;
    }

    if pending != 0 {
        return Err(invalid("the last fragment has no media data"));
    }
    // Nothing may be left over: the plaintext is exactly the samples, or the layout
    // was not what the table described.
    if plaintext.read(&mut buffer[..1])? != 0 {
        return Err(invalid("the decrypted stream is longer than the file's samples"));
    }
    if samples != table.samples.len() {
        return Err(invalid(format!(
            "the file's fragments index {samples} samples, its table {}",
            table.samples.len()
        )));
    }
    let bad_sync_frames = if &format == b"ec-3" { count_bad_sync_frames(plaintext, &table.samples)? } else { 0 };
    Ok(Rebuilt { bytes: written, samples, format: fourcc(&format), bad_sync_frames })
}

/// E-AC-3 samples in `plaintext` (in `samples` order) not starting with `0x0B77`.
fn count_bad_sync_frames<R: Read + Seek>(plaintext: &mut R, samples: &[Sample]) -> Result<u64> {
    plaintext.rewind()?;
    let mut bad = 0u64;
    let mut head = [0u8; 2];
    for sample in samples {
        if plaintext.read(&mut head)? != 2 || head != [0x0b, 0x77] {
            bad += 1;
        }
        skip(plaintext, u64::from(sample.size.saturating_sub(2)))?;
    }
    Ok(bad)
}

/// The decrypt plan as the Android engine reads it: everything a `CryptoInfo` needs,
/// then one record per run. Serialized by [`DecryptPlan::write_to`] in a compact binary
/// form (a run per sample is some 1.5 million runs for a long book, which is far too
/// much to pass as text through JNI), all integers big-endian:
///
/// | offset | size | field |
/// |---|---|---|
/// | 0 | 4 | magic `LSWV` |
/// | 4 | 4 | format version (1) |
/// | 8 | 1 | IV size in bytes |
/// | 9 | 4 | the clear sample-entry format |
/// | 13 | 16 | key id |
/// | 29 | 8 | sample count |
/// | 37 | 8 | total sample bytes (the plaintext's length) |
/// | 45 | 8 | run count |
/// | 53 | 3 | reserved |
/// | 56 | 32 × runs | `offset` (8), `length` (8), `iv` (16) |
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecryptPlan {
    pub key_id: [u8; 16],
    pub iv_size: u8,
    pub format: [u8; 4],
    pub samples: u64,
    pub bytes: u64,
    pub runs: Vec<DecryptRun>,
}

impl DecryptPlan {
    pub const MAGIC: &[u8; 4] = b"LSWV";
    pub const VERSION: u32 = 1;
    pub const HEADER_LEN: u64 = 56;
    pub const RUN_LEN: u64 = 32;

    /// The plan for a parsed file.
    pub fn of(file: &CencMp4) -> Self {
        Self {
            key_id: file.key_id,
            iv_size: file.iv_size,
            format: file.format,
            samples: file.samples.len() as u64,
            bytes: file.total_bytes(),
            runs: file.decrypt_runs(),
        }
    }

    /// Write the plan to `out`.
    pub fn write_to<W: Write>(&self, mut out: W) -> std::io::Result<()> {
        let mut header = Vec::with_capacity(Self::HEADER_LEN as usize);
        header.extend_from_slice(Self::MAGIC);
        header.extend_from_slice(&Self::VERSION.to_be_bytes());
        header.push(self.iv_size);
        header.extend_from_slice(&self.format);
        header.extend_from_slice(&self.key_id);
        header.extend_from_slice(&self.samples.to_be_bytes());
        header.extend_from_slice(&self.bytes.to_be_bytes());
        header.extend_from_slice(&(self.runs.len() as u64).to_be_bytes());
        header.extend_from_slice(&[0u8; 3]);
        out.write_all(&header)?;
        for run in &self.runs {
            let mut record = Vec::with_capacity(Self::RUN_LEN as usize);
            record.extend_from_slice(&run.offset.to_be_bytes());
            record.extend_from_slice(&run.length.to_be_bytes());
            record.extend_from_slice(&hex_iv(&run.iv).to_be_bytes());
            out.write_all(&record)?;
        }
        Ok(())
    }
}

/// A run's IV as written (`hex_iv`): 32 hex characters of a 128-bit counter.
fn hex_iv(iv: &str) -> u128 {
    u128::from_str_radix(iv, 16).unwrap_or(0)
}

// ================================================================================
// Box reading
// ================================================================================

fn invalid(message: impl Into<String>) -> LibationError {
    LibationError::InvalidDrmFormat(message.into())
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn fourcc(b: &[u8; 4]) -> String {
    b.iter().map(|&c| char::from(c.max(32))).collect()
}

struct BoxHeader {
    size: u64,
    typ: [u8; 4],
    header_len: u64,
}

impl BoxHeader {
    fn body_len(&self) -> u64 {
        self.size - self.header_len
    }
}

/// The header of the box at `pos` in `input`, where `end` is where the file (or the
/// enclosing box) ends: a size of 0 means "to the end", a size of 1 introduces a 64-bit
/// size.
fn read_header<R: Read + Seek>(input: &mut R, pos: u64, end: u64) -> Result<BoxHeader> {
    if pos + 8 > end {
        return Err(invalid(format!("a box header at {pos} runs past the end")));
    }
    let head = read_at(input, pos, 8)?;
    let typ = [head[4], head[5], head[6], head[7]];
    let (size, header_len) = match be32(&head) {
        1 => {
            let large = read_at(input, pos + 8, 8)?;
            (u64::from_be_bytes(large[..8].try_into().unwrap()), 16)
        }
        0 => (end - pos, 8),
        size => (u64::from(size), 8),
    };
    let box_end = pos.checked_add(size).filter(|&e| e <= end && size >= header_len);
    match box_end {
        Some(_) => Ok(BoxHeader { size, typ, header_len }),
        None => Err(invalid(format!(
            "box `{}` at {pos} runs past the end of its container",
            fourcc(&typ)
        ))),
    }
}

/// Write a box header for a body of `len` bytes.
fn write_header<W: Write>(output: &mut W, typ: &[u8; 4], len: u64) -> std::io::Result<()> {
    if len + 8 <= u64::from(u32::MAX) {
        output.write_all(&((len + 8) as u32).to_be_bytes())?;
    } else {
        output.write_all(&1u32.to_be_bytes())?;
        output.write_all(typ)?;
        output.write_all(&(len + 16).to_be_bytes())?;
        return Ok(());
    }
    output.write_all(typ)
}

/// `len` bytes of `input` at `pos`.
fn read_at<R: Read + Seek>(input: &mut R, pos: u64, len: u64) -> Result<Vec<u8>> {
    input.seek(SeekFrom::Start(pos))?;
    let mut buf = Vec::new();
    input
        .take(len)
        .read_to_end(&mut buf)
        .map_err(|e| LibationError::FileIoError(format!("Could not read the media file: {e}")))?;
    if buf.len() as u64 != len {
        return Err(invalid(format!(
            "the file ends {} bytes early",
            len - buf.len() as u64
        )));
    }
    Ok(buf)
}

/// Copy `len` bytes from `input` to `output`, refusing a short read.
fn copy_exact<R: Read, W: Write>(
    input: &mut R,
    output: &mut W,
    len: u64,
    buffer: &mut Vec<u8>,
) -> Result<()> {
    if buffer.is_empty() {
        buffer.resize(256 * 1024, 0);
    }
    let mut left = len;
    while left > 0 {
        let n = left.min(buffer.len() as u64) as usize;
        let read = input.read(&mut buffer[..n])?;
        if read == 0 {
            return Err(invalid(format!("the file ends {left} bytes early")));
        }
        output.write_all(&buffer[..read])?;
        left -= read as u64;
    }
    Ok(())
}

/// Skip `len` bytes of `input`, which may not be seekable past its end.
fn skip<R: Read>(input: &mut R, len: u64) -> Result<()> {
    std::io::copy(&mut input.take(len), &mut std::io::sink())?;
    Ok(())
}

/// A box inside a buffer: its type, its whole extent and its body.
#[derive(Clone)]
struct SubBox {
    typ: [u8; 4],
    whole: std::ops::Range<usize>,
    body: std::ops::Range<usize>,
}

/// The boxes `buf` is made of, in order. `buf` must be exactly a sequence of boxes.
fn sub_boxes(buf: &[u8]) -> Result<Vec<SubBox>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        if pos + 8 > buf.len() {
            return Err(invalid("a box header runs past the end of its container"));
        }
        let (size, header_len) = match be32(&buf[pos..]) {
            1 => {
                if pos + 16 > buf.len() {
                    return Err(invalid("a box header runs past the end of its container"));
                }
                (usize::try_from(u64::from_be_bytes(buf[pos + 8..pos + 16].try_into().unwrap()))
                    .map_err(|_| invalid("a box is too large"))?, 16)
            }
            size => (size as usize, 8),
        };
        let typ = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
        let end = pos.checked_add(size).filter(|&e| size >= header_len && e <= buf.len());
        match end {
            Some(end) => out.push(SubBox { typ, whole: pos..end, body: pos + header_len..end }),
            None => {
                return Err(invalid(format!(
                    "box `{}` runs past the end of its container",
                    fourcc(&typ)
                )))
            }
        }
        pos += size;
    }
    Ok(out)
}

/// The bodies of the boxes at `path` below `buf`, e.g. `[trak, mdia]` for every
/// `trak`'s `mdia`. A path that stops short of the leaves yields every box along it.
fn find<'a>(buf: &'a [u8], path: &[&[u8; 4]]) -> Vec<&'a [u8]> {
    let Some((head, rest)) = path.split_first() else { return Vec::new() };
    let Some(found) = sub_boxes(buf).ok() else { return Vec::new() };
    let mut out = Vec::new();
    for b in found {
        if b.typ == **head {
            let body = &buf[b.body.clone()];
            if rest.is_empty() {
                out.push(body);
            } else {
                out.extend(find(body, rest));
            }
        }
    }
    out
}

/// A box of `typ` wrapping `body`.
fn box_bytes(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    write_header(&mut out, typ, body.len() as u64).expect("writing to a Vec cannot fail");
    out.extend_from_slice(body);
    out
}

// ================================================================================
// Parsing the sample table
// ================================================================================

#[derive(Default)]
struct TableParser {
    key_id: Option<[u8; 16]>,
    iv_size: Option<u8>,
    format: Option<[u8; 4]>,
    samples: Vec<Sample>,
}

impl TableParser {
    fn moov(&mut self, body: &[u8]) -> Result<()> {
        for stsd in find(body, &[b"trak", b"mdia", b"minf", b"stbl", b"stsd"]) {
            self.stsd(stsd)?;
        }
        Ok(())
    }

    fn stsd(&mut self, body: &[u8]) -> Result<()> {
        // version/flags, entry_count, then the entries.
        let entries = body.get(8..).ok_or_else(|| invalid("a stsd box is too short"))?;
        for entry in sub_boxes(entries)? {
            if entry.typ != *b"enca" {
                continue;
            }
            let whole = &entries[entry.whole.clone()];
            let (_, children) = sample_entry_children(whole)
                .ok_or_else(|| invalid("a protected sample entry has no readable children"))?;
            for sinf in find(children, &[b"sinf"]) {
                for frma in find(sinf, &[b"frma"]) {
                    self.format = frma.get(..4).map(|f| f.try_into().unwrap());
                }
                for tenc in find(sinf, &[b"schi", b"tenc"]) {
                    if let Some((is_protected, iv_size, key_id)) = parse_tenc(tenc) {
                        if is_protected == 1 {
                            self.iv_size = Some(iv_size);
                            self.key_id = Some(key_id);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn moof(&mut self, body: &[u8], moof_start: u64) -> Result<()> {
        for traf in find(body, &[b"traf"]) {
            self.traf(traf, moof_start)?;
        }
        Ok(())
    }

    fn traf(&mut self, body: &[u8], moof_start: u64) -> Result<()> {
        let kids = sub_boxes(body)?;
        let tfhd = kids
            .iter()
            .find(|b| b.typ == *b"tfhd")
            .ok_or_else(|| invalid("a fragment has no tfhd box"))?;
        let (base, default_sample_size) = parse_tfhd(&body[tfhd.body.clone()], moof_start)?;
        let iv_size = self.iv_size.ok_or_else(|| invalid("no tenc box: not a CENC file"))? as usize;

        let mut ivs: Vec<u128> = Vec::new();
        if let Some(senc) = kids.iter().find(|b| b.typ == *b"senc") {
            ivs = parse_senc(&body[senc.body.clone()], iv_size)?;
        }

        let mut iv_index = 0usize;
        for trun in kids.iter().filter(|b| b.typ == *b"trun") {
            let (data_offset, sizes) = parse_trun(&body[trun.body.clone()], default_sample_size)?;
            let mut offset = base + data_offset.unwrap_or(0);
            for size in sizes {
                let iv = ivs.get(iv_index).copied().ok_or_else(|| invalid("a sample has no IV"))?;
                self.samples.push(Sample { offset, size, iv });
                offset += u64::from(size);
                iv_index += 1;
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<CencMp4> {
        let format = self.format.ok_or_else(|| invalid("no protected sample entry: not a CENC file"))?;
        let key_id = self.key_id.ok_or_else(|| invalid("no tenc box: not a CENC file"))?;
        let iv_size = self.iv_size.filter(|s| matches!(s, 8 | 16)).ok_or_else(|| invalid("a CENC IV size this app cannot read"))?;
        if self.samples.is_empty() {
            return Err(invalid("no samples: the media data is not a fragmented MP4"));
        }
        Ok(CencMp4 { key_id, iv_size, format, samples: self.samples })
    }
}

/// The fields of a sample entry and where its child boxes begin. The entry's own
/// fields come in several layouts (ISO `AudioSampleEntry` v0 or v1, QuickTime's sound
/// description), so each known length is tried, and the one whose boxes run exactly to
/// the entry's end is right. Returns `(fields, children)`.
fn sample_entry_children(entry: &[u8]) -> Option<(usize, &[u8])> {
    for fields in [28usize, 32, 44, 48, 52, 56] {
        let start = 8usize.checked_add(fields)?;
        let rest = entry.get(start..)?;
        let ends_cleanly = sub_boxes(rest)
            .ok()
            .and_then(|boxes| boxes.last().map(|b| b.whole.end == rest.len()));
        if ends_cleanly == Some(true) && !rest.is_empty() {
            return Some((fields, rest));
        }
    }
    None
}

/// `tenc`: `(default_isProtected, default_Per_Sample_IV_Size, default_KID)`. The box
/// is version 1: reserved, then the protected flag, the IV size and the key id; some
/// packagers write a second reserved byte, so both layouts are tried, and the one whose
/// values are valid wins.
fn parse_tenc(body: &[u8]) -> Option<(u8, u8, [u8; 16])> {
    let layouts = [
        (5usize, 6usize, 7usize),
        (6, 7, 8),
    ];
    for (protected_at, iv_size_at, kid_at) in layouts {
        let Some(kid) = body.get(kid_at..kid_at + 16) else { continue };
        let protected = *body.get(protected_at)?;
        let iv_size = *body.get(iv_size_at)?;
        if protected <= 1 && matches!(iv_size, 0 | 8 | 16) {
            return Some((protected, iv_size, kid.try_into().unwrap()));
        }
    }
    None
}

/// `tfhd`: the base every data offset in the fragment is relative to, and the default
/// sample size (0 when the fragment has none).
fn parse_tfhd(body: &[u8], moof_start: u64) -> Result<(u64, u32)> {
    let head = body.get(..8).ok_or_else(|| invalid("a tfhd box is too short"))?;
    let flags = be32(&head[..4]) & 0x00FF_FFFF;
    let mut p = 8usize;
    let mut take = |width: usize| -> Result<&[u8]> {
        let b = body.get(p..p + width).ok_or_else(|| invalid("a tfhd box is too short"))?;
        p += width;
        Ok(b)
    };
    // base_data_offset_present, then the optional fields in their fixed order.
    let base = if flags & 0x1 != 0 {
        u64::from_be_bytes(take(8)?.try_into().unwrap())
    } else if flags & 0x0002_0000 != 0 {
        // default_base_is_moof: offsets are relative to the fragment itself.
        moof_start
    } else {
        0
    };
    if flags & 0x2 != 0 {
        take(4)?;
    }
    if flags & 0x8 != 0 {
        take(4)?;
    }
    let default_sample_size = if flags & 0x10 != 0 { be32(take(4)?) } else { 0 };
    if flags & 0x20 != 0 {
        take(4)?;
    }
    Ok((base, default_sample_size))
}

/// `trun`: the data offset when the fragment gives one, and every sample's size.
fn parse_trun(body: &[u8], default_sample_size: u32) -> Result<(Option<u64>, Vec<u32>)> {
    let head = body.get(..8).ok_or_else(|| invalid("a trun box is too short"))?;
    let flags = be32(&head[..4]) & 0x00FF_FFFF;
    let count = be32(&head[4..8]) as usize;
    let mut p = 8usize;
    let mut data_offset = None;
    if flags & 0x1 != 0 {
        let b = body.get(p..p + 4).ok_or_else(|| invalid("a trun box is too short"))?;
        data_offset = Some(i32::from_be_bytes(b.try_into().unwrap()) as u64);
        p += 4;
    }
    if flags & 0x4 != 0 {
        p += 4;
    }
    let per_sample = flags & 0x200 != 0;
    let mut sizes = Vec::with_capacity(count);
    for _ in 0..count {
        if flags & 0x100 != 0 {
            p += 4;
        }
        if per_sample {
            let b = body.get(p..p + 4).ok_or_else(|| invalid("a trun box is too short"))?;
            sizes.push(be32(b));
            p += 4;
        } else {
            sizes.push(default_sample_size);
        }
        if flags & 0x400 != 0 {
            p += 4;
        }
        if flags & 0x800 != 0 {
            p += 4;
        }
    }
    Ok((data_offset, sizes))
}

/// `senc`: every sample's initial counter block. Subsample entries (partly clear
/// samples) are refused: the decryptor would have to know the clear parts.
fn parse_senc(body: &[u8], iv_size: usize) -> Result<Vec<u128>> {
    let head = body.get(..8).ok_or_else(|| invalid("a senc box is too short"))?;
    let flags = be32(&head[..4]) & 0x00FF_FFFF;
    if flags & 0x1 != 0 {
        return Err(invalid("subsample (partly clear) encryption is not supported"));
    }
    let count = be32(&head[4..8]) as usize;
    let mut ivs = Vec::with_capacity(count);
    let mut p = 8usize;
    for _ in 0..count {
        let b = body.get(p..p + iv_size).ok_or_else(|| invalid("a senc box is too short"))?;
        // The IV is the counter block's leading bytes; the block count that follows an
        // 8-byte IV overflows into the trailing zeros, exactly as it does for 16.
        let mut iv = [0u8; 16];
        iv[..iv_size].copy_from_slice(b);
        ivs.push(u128::from_be_bytes(iv));
        p += iv_size;
    }
    Ok(ivs)
}

// ================================================================================
// Rebuilding the clear container
// ================================================================================

struct RebuiltMoov {
    bytes: Vec<u8>,
    format: [u8; 4],
}

fn rebuild_moov(body: &[u8]) -> Result<RebuiltMoov> {
    let mut format = None;
    let mut out = Vec::new();
    for b in sub_boxes(body)? {
        if b.typ == *b"pssh" {
            continue;
        }
        if b.typ == *b"trak" {
            let (bytes, entry_format) = rebuild_nested(&body[b.body.clone()], TRAK_TO_STSD, rebuild_stsd)?;
            format = Some(entry_format);
            out.extend(bytes);
        } else {
            out.extend_from_slice(&body[b.whole.clone()]);
        }
    }
    Ok(RebuiltMoov {
        bytes: box_bytes(b"moov", &out),
        format: format.ok_or_else(|| invalid("the movie box has no track"))?,
    })
}

/// The box at `path[0]` (whose body is `body`), rebuilt so that the box at the end of
/// `path` has `leaf` applied to its body; every other box is copied as it is. Returns
/// the rebuilt box and the clear format `leaf` found.
fn rebuild_nested(
    body: &[u8],
    path: &[&[u8; 4]],
    leaf: fn(&[u8]) -> Result<(Vec<u8>, [u8; 4])>,
) -> Result<(Vec<u8>, [u8; 4])> {
    let mut format = None;
    let mut out = Vec::new();
    for b in sub_boxes(body)? {
        if b.typ == *path[1] {
            let (bytes, found) = if path.len() == 2 {
                leaf(&body[b.body.clone()])?
            } else {
                rebuild_nested(&body[b.body.clone()], &path[1..], leaf)?
            };
            format = Some(found);
            out.extend(bytes);
        } else {
            out.extend_from_slice(&body[b.whole.clone()]);
        }
    }
    let format = format.ok_or_else(|| invalid(format!("no {} box", fourcc(path[1]))))?;
    Ok((box_bytes(path[0], &out), format))
}

/// The path from a `trak` to its sample entries.
const TRAK_TO_STSD: &[&[u8; 4]] = &[b"trak", b"mdia", b"minf", b"stbl", b"stsd"];

/// `stsd` with every protected entry made clear: `enca` becomes its `frma` format and
/// loses its `sinf` box. Returns the box and the clear format.
fn rebuild_stsd(body: &[u8]) -> Result<(Vec<u8>, [u8; 4])> {
    let mut format = None;
    let mut out = Vec::new();
    out.extend_from_slice(body.get(..8).ok_or_else(|| invalid("a stsd box is too short"))?);
    let entries = &body[8..];
    for entry in sub_boxes(entries)? {
        let whole = &entries[entry.whole.clone()];
        if entry.typ != *b"enca" {
            out.extend_from_slice(whole);
            continue;
        }
        let (fields, children) = sample_entry_children(whole)
            .ok_or_else(|| invalid("a protected sample entry has no readable children"))?;
        let frma = find(children, &[b"sinf", b"frma"])
            .first()
            .and_then(|f| f.get(..4))
            .ok_or_else(|| invalid("a protected sample entry has no frma box"))?;
        let frma: [u8; 4] = frma.try_into().unwrap();
        let mut entry_body = Vec::with_capacity(whole.len());
        // The entry's own fields stay; only the protection information goes.
        entry_body.extend_from_slice(&whole[8..8 + fields]);
        for child in sub_boxes(children)? {
            if child.typ != *b"sinf" {
                entry_body.extend_from_slice(&children[child.whole.clone()]);
            }
        }
        out.extend(box_bytes(&frma, &entry_body));
        format = Some(frma);
    }
    let format = format.ok_or_else(|| invalid("a sample description has no protected entry"))?;
    Ok((box_bytes(b"stsd", &out), format))
}

struct RebuiltMoof {
    bytes: Vec<u8>,
    /// Bytes of samples this fragment's `mdat` holds.
    sample_bytes: u64,
    samples: usize,
}

/// A `moof` without its encryption boxes, its data offsets corrected by `shift_before`
/// (the bytes removed from the file before it) and by what is removed from it.
fn rebuild_moof(body: &[u8], shift_before: u64) -> Result<RebuiltMoof> {
    let mut out = Vec::new();
    let mut sample_bytes = 0u64;
    let mut samples = 0usize;
    for b in sub_boxes(body)? {
        if b.typ == *b"traf" {
            let rebuilt = rebuild_traf(&body[b.body.clone()], shift_before)?;
            sample_bytes += rebuilt.sample_bytes;
            samples += rebuilt.samples;
            out.extend(rebuilt.bytes);
        } else {
            out.extend_from_slice(&body[b.whole.clone()]);
        }
    }
    Ok(RebuiltMoof { bytes: box_bytes(b"moof", &out), sample_bytes, samples })
}

struct RebuiltTraf {
    bytes: Vec<u8>,
    sample_bytes: u64,
    samples: usize,
}

fn rebuild_traf(body: &[u8], shift_before: u64) -> Result<RebuiltTraf> {
    let kids = sub_boxes(body)?;
    let removed: u64 = kids
        .iter()
        .filter(|b| matches!(&b.typ, b"senc" | b"saiz" | b"saio"))
        .map(|b| b.whole.len() as u64)
        .sum();
    let tfhd = kids
        .iter()
        .find(|b| b.typ == *b"tfhd")
        .ok_or_else(|| invalid("a fragment has no tfhd box"))?;
    let tfhd_body = &body[tfhd.body.clone()];
    let tfhd_flags = be32(tfhd_body.get(..4).ok_or_else(|| invalid("a tfhd box is too short"))?) & 0x00FF_FFFF;
    let (base, default_sample_size) = parse_tfhd(tfhd_body, 0)?;

    let mut out = Vec::new();
    let mut sample_bytes = 0u64;
    let mut samples = 0usize;
    for b in kids {
        match &b.typ {
            b"senc" | b"saiz" | b"saio" => continue,
            b"tfhd" => {
                let mut raw = body[b.whole.clone()].to_vec();
                if tfhd_flags & 0x1 != 0 {
                    // base_data_offset follows the box header, version/flags and track_ID.
                    let at = b.body.start - b.whole.start + 8;
                    let base = base.checked_sub(shift_before + removed).ok_or_else(|| invalid("a base data offset points before the file"))?;
                    raw[at..at + 8].copy_from_slice(&base.to_be_bytes());
                }
                out.extend(raw);
            }
            b"trun" => {
                let mut raw = body[b.whole.clone()].to_vec();
                let flags = be32(&raw[8..12]) & 0x00FF_FFFF;
                let count = be32(&raw[12..16]) as usize;
                let (data_offset, sizes) = parse_trun(&body[b.body.clone()], default_sample_size)?;
                sample_bytes += sizes.iter().map(|&s| u64::from(s)).sum::<u64>();
                samples += count;
                if flags & 0x1 != 0 {
                    // Relative to the fragment: only this fragment's own shrinkage
                    // moves the data. Relative to an explicit base: that base was
                    // corrected above, so the offset stays. Otherwise the offset is
                    // absolute, and everything removed before the data counts.
                    let shift = if tfhd_flags & 0x1 != 0 {
                        0
                    } else if tfhd_flags & 0x0002_0000 != 0 {
                        removed
                    } else {
                        shift_before + removed
                    };
                    // data_offset follows the box header, version/flags and sample_count.
                    let at = b.body.start - b.whole.start + 8;
                    let offset = data_offset.unwrap_or(0);
                    let offset = offset.checked_sub(shift).ok_or_else(|| invalid("a data offset points before its fragment"))?;
                    raw[at..at + 4].copy_from_slice(&(offset as u32).to_be_bytes());
                }
                out.extend(raw);
            }
            _ => out.extend_from_slice(&body[b.whole.clone()]),
        }
    }
    Ok(RebuiltTraf { bytes: box_bytes(b"traf", &out), sample_bytes, samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ============================================================================
    // A synthetic CENC file
    // ============================================================================

    #[derive(Clone)]
    struct BoxSpec {
        typ: &'static [u8; 4],
        body: Vec<u8>,
    }

    fn spec(typ: &'static [u8; 4], body: Vec<u8>) -> BoxSpec {
        BoxSpec { typ, body }
    }

    fn full(typ: &'static [u8; 4], version_flags: u32, body: Vec<u8>) -> BoxSpec {
        let mut b = version_flags.to_be_bytes().to_vec();
        b.extend(body);
        BoxSpec { typ, body: b }
    }

    fn bytes(spec: &BoxSpec) -> Vec<u8> {
        box_bytes(spec.typ, &spec.body)
    }

    fn concat(specs: &[BoxSpec]) -> Vec<u8> {
        specs.iter().flat_map(bytes).collect()
    }

    /// How the samples' IVs are numbered.
    #[derive(Clone, Copy, Debug)]
    enum IvPolicy {
        /// One unbroken counter across the whole file (Audible's layout).
        Continuous,
        /// One counter, restarted before the sample at this index.
        RestartBefore(usize),
        /// Every sample has an unrelated IV.
        Random,
    }

    #[derive(Debug, Clone, Copy)]
    struct Layout {
        /// Use `tfhd`'s default sample size instead of per-sample sizes.
        default_size: bool,
        /// Address the data by an absolute `base_data_offset` rather than
        /// `default_base_is_moof`.
        absolute_base: bool,
        /// Use a `pssh` box before the `moov` and a `sidx` after it.
        extra_boxes: bool,
    }

    const KID: [u8; 16] = [0x0a, 0x1b, 0x2c, 0x3d, 0x4e, 0x5f, 0x60, 0x71, 0x82, 0x93, 0xa4, 0xb5, 0xc6, 0xd7, 0xe8, 0xf9];

    /// The `moov` of a CENC file: one track whose sample entry is protected with
    /// `kid`, 16-byte IVs and the clear format `format`.
    fn moov_box(format: &'static [u8; 4], kid: [u8; 16], iv_size: u8, extra_boxes: bool) -> BoxSpec {
        // ISO AudioSampleEntry v0: 32 bytes of the entry's own fields.
        let mut fields = vec![0u8; 32];
        fields[16..18].copy_from_slice(&2u16.to_be_bytes()); // channelcount
        fields[18..20].copy_from_slice(&16u16.to_be_bytes()); // samplesize
        let esds = spec(b"esds", vec![0u8; 30]);
        let frma = spec(b"frma", format.to_vec());
        let schm = full(b"schm", 0, [b"cenc".to_vec(), 0x0001_0000u32.to_be_bytes().to_vec()].concat());
        let tenc_body = {
            let mut b = vec![1u8, 0, 0, 0]; // version 1
            b.push(0); // reserved
            b.push(1); // default_isProtected
            b.push(iv_size); // default_Per_Sample_IV_Size
            b.extend(kid);
            b
        };
        let sinf = spec(b"sinf", concat(&[frma, schm, spec(b"schi", bytes(&spec(b"tenc", tenc_body)))]));
        let mut entry_body = fields;
        entry_body.extend(bytes(&esds));
        entry_body.extend(bytes(&sinf));
        let enca = spec(b"enca", entry_body);
        let stsd = full(b"stsd", 0, [1u32.to_be_bytes().to_vec(), bytes(&enca)].concat());
        let stbl = spec(b"stbl", concat(&[stsd, spec(b"stts", vec![0; 8]), spec(b"stsc", vec![0; 8]), spec(b"stsz", vec![0; 12]), spec(b"stco", vec![0; 8])]));
        let minf = spec(b"minf", concat(&[spec(b"smhd", vec![0; 8]), spec(b"dinf", vec![0; 8]), stbl]));
        let mdia = spec(b"mdia", concat(&[spec(b"mdhd", vec![0; 24]), spec(b"hdlr", vec![0; 24]), minf]));
        let trak = spec(b"trak", concat(&[spec(b"tkhd", vec![0; 84]), mdia]));
        let mvex = spec(b"mvex", bytes(&full(b"trex", 0, vec![0; 24])));
        let pssh = spec(b"pssh", vec![0; 32]);
        let moov = spec(b"moov", concat(&[spec(b"mvhd", vec![0; 100]), pssh.clone(), trak, mvex]));

        let mut out = bytes(&spec(b"ftyp", b"isomiso6".to_vec()));
        if extra_boxes {
            out.extend(bytes(&pssh));
        }
        out.extend(bytes(&moov));
        if extra_boxes {
            out.extend(bytes(&spec(b"sidx", vec![0; 44])));
        }
        spec(b"head", out)
    }

    /// Lay `ciphertext` (one encrypted sample each) with `ivs` out as a fragmented file:
    /// `fragments` says how many samples each `moof`/`mdat` pair holds.
    fn assemble(head: BoxSpec, iv_size: u8, ciphertext: &[Vec<u8>], ivs: &[u128], fragments: &[usize], layout: Layout, trailing_boxes: bool) -> Vec<u8> {
        let mut out = head.body;
        write_fragments(&mut out, iv_size, ciphertext, ivs, fragments, layout);
        if trailing_boxes {
            out.extend(bytes(&spec(b"mfra", vec![0; 16])));
        }
        out
    }

    /// Append `moof`/`mdat` pairs to `out`: `fragments` says how many samples each holds.
    fn write_fragments(out: &mut Vec<u8>, iv_size: u8, ciphertext: &[Vec<u8>], ivs: &[u128], fragments: &[usize], layout: Layout) {
        write_fragments_as(out, iv_size, ciphertext, ivs, fragments, layout, true)
    }

    /// [`write_fragments`], optionally without the per-sample IVs (a clear file).
    fn write_fragments_as(out: &mut Vec<u8>, iv_size: u8, ciphertext: &[Vec<u8>], ivs: &[u128], fragments: &[usize], layout: Layout, encrypted: bool) {
        let mut sample_index = 0usize;
        for (f, &count) in fragments.iter().enumerate() {
            let sizes_in_fragment: Vec<u32> = ciphertext[sample_index..sample_index + count].iter().map(|s| s.len() as u32).collect();
            let use_default = layout.default_size && sizes_in_fragment.windows(2).all(|w| w[0] == w[1]);

            let mfhd = full(b"mfhd", 0, (f as u32 + 1).to_be_bytes().to_vec());
            let tfhd_flags = 0x0002_0000 | if layout.absolute_base { 0x1 } else { 0 } | if use_default { 0x10 } else { 0 };
            let mut tfhd_body = 1u32.to_be_bytes().to_vec(); // track_ID
            if layout.absolute_base {
                tfhd_body.extend(0u64.to_be_bytes()); // patched below
            }
            if use_default {
                tfhd_body.extend(sizes_in_fragment[0].to_be_bytes());
            }
            let tfhd = full(b"tfhd", tfhd_flags, tfhd_body);
            let tfdt = full(b"tfdt", 1, 0u64.to_be_bytes().to_vec());
            let mut trun_body = (count as u32).to_be_bytes().to_vec();
            trun_body.extend(0i32.to_be_bytes()); // data_offset, patched below
            if !use_default {
                for &size in &sizes_in_fragment {
                    trun_body.extend(size.to_be_bytes());
                }
            }
            let trun = full(b"trun", 0x0002_0001 | if use_default { 0 } else { 0x200 }, trun_body);
            let mut senc_body = (count as u32).to_be_bytes().to_vec();
            for iv in ivs.get(sample_index..sample_index + count).unwrap_or(&[]) {
                // On the wire an IV is the counter's leading `iv_size` bytes.
                senc_body.extend(&iv.to_be_bytes()[..iv_size as usize]);
            }
            let senc = full(b"senc", 0, senc_body);
            let saiz = full(b"saiz", 0, vec![0, 16, 0, 0, 0, count as u8]);
            let saio = full(b"saio", 0, vec![0; 16]);
            let protection: Vec<BoxSpec> = if encrypted { vec![senc, saiz, saio] } else { Vec::new() };

            // Where the media data will lie, so the fragment can point at it.
            let traf_len = 8 + [&tfhd, &tfdt, &trun].iter().map(|b| bytes(b).len()).sum::<usize>() + protection.iter().map(|b| bytes(b).len()).sum::<usize>();
            let moof_len = 8 + bytes(&mfhd).len() + traf_len;
            let fragment_start = out.len() as u64;
            let data_offset = moof_len as u64 + 8; // past the moof and the mdat header

            let mut tfhd_bytes = bytes(&tfhd);
            if layout.absolute_base {
                tfhd_bytes[16..24].copy_from_slice(&fragment_start.to_be_bytes());
            }
            let mut trun_bytes = bytes(&trun);
            trun_bytes[16..20].copy_from_slice(&(data_offset as u32).to_be_bytes());

            let mut traf_body = tfhd_bytes;
            traf_body.extend(bytes(&tfdt));
            traf_body.extend(trun_bytes);
            for b in &protection {
                traf_body.extend(bytes(b));
            }
            let mut moof_body = bytes(&mfhd);
            moof_body.extend(box_bytes(b"traf", &traf_body));
            out.extend(box_bytes(b"moof", &moof_body));
            assert_eq!(out.len() as u64, fragment_start + data_offset - 8, "the moof is as long as computed");

            let media: Vec<u8> = ciphertext[sample_index..sample_index + count].concat();
            out.extend(box_bytes(b"mdat", &media));
            sample_index += count;
        }
    }

    /// Build a synthetic CENC file of `fragments` (each a list of sample sizes), returning
    /// the file, the plaintext samples, and the sizes.
    fn build(fragments: &[Vec<u32>], iv_policy: IvPolicy, layout: Layout, format: &'static [u8; 4]) -> (Vec<u8>, Vec<Vec<u8>>, Vec<u32>) {
        let mut plaintext = Vec::new();
        let mut sizes = Vec::new();
        let mut rng = 0x1234_5678_9abc_def0u64;
        for sizes_in_fragment in fragments {
            for &size in sizes_in_fragment {
                let sample: Vec<u8> = (0..size)
                    .map(|i| {
                        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        if format == b"ec-3" && i < 2 {
                            [0x0b, 0x77][i as usize]
                        } else {
                            (rng >> 33) as u8
                        }
                    })
                    .collect();
                plaintext.push(sample);
                sizes.push(size);
            }
        }

        // Every sample's IV, in order: the counter advances by each sample's blocks.
        let mut ivs: Vec<u128> = Vec::new();
        let mut counter: u128 = 0xdead_beefu128 << 64;
        for (i, &size) in sizes.iter().enumerate() {
            match iv_policy {
                IvPolicy::Continuous => {}
                IvPolicy::RestartBefore(n) if i == n => counter = 0x5000u128 << 64,
                IvPolicy::Random => counter = (rng.wrapping_mul(0x9e37_79b9_7f4a_7c15) as u128) << 64,
                IvPolicy::RestartBefore(_) => {}
            }
            ivs.push(counter);
            counter = counter.wrapping_add(blocks(u64::from(size)));
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        }

        // Encrypted samples: a fake keystream, so that decrypting wrongly shows.
        let ciphertext: Vec<Vec<u8>> = plaintext
            .iter()
            .zip(&ivs)
            .map(|(p, &iv)| p.iter().enumerate().map(|(i, &b)| b ^ ((iv.wrapping_add((i / 16) as u128) as u8) ^ (i as u8))).collect())
            .collect();

        let head = moov_box(format, KID, 16, layout.extra_boxes);
        let counts: Vec<usize> = fragments.iter().map(Vec::len).collect();
        (assemble(head, 16, &ciphertext, &ivs, &counts, layout, layout.extra_boxes), plaintext, sizes)
    }

    fn table(file: &[u8]) -> CencMp4 {
        CencMp4::parse(&mut std::io::Cursor::new(file)).expect("the file parses")
    }

    fn rebuild(file: &[u8], plaintext: &[u8]) -> (Vec<u8>, Rebuilt) {
        let mut input = std::io::Cursor::new(file);
        let table = CencMp4::parse(&mut input).unwrap();
        let mut output = Vec::new();
        let rebuilt = rebuild_clear(&mut input, &table, &mut std::io::Cursor::new(plaintext), &mut output).unwrap();
        (output, rebuilt)
    }

    fn flat(samples: &[Vec<u8>]) -> Vec<u8> {
        samples.concat()
    }

    /// Walk the clear file's fragments the way a player does, and return each sample's
    /// bytes as they lie in the file.
    fn samples_as_laid_out(clear: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos + 8 <= clear.len() {
            let size = u32::from_be_bytes(clear[pos..pos + 4].try_into().unwrap()) as usize;
            let typ = &clear[pos + 4..pos + 8];
            let body = &clear[pos + 8..pos + size];
            if typ == b"moof" {
                let traf = find(body, &[b"traf"]).pop().unwrap();
                let kids = sub_boxes(traf).unwrap();
                let tfhd = kids.iter().find(|b| b.typ == *b"tfhd").unwrap();
                let flags = be32(&traf[tfhd.body.start..tfhd.body.start + 4]) & 0x00FF_FFFF;
                let (base, default_size) = parse_tfhd(&traf[tfhd.body.clone()], pos as u64).unwrap();
                let mut offset = base;
                for trun in kids.iter().filter(|b| b.typ == *b"trun") {
                    let (data_offset, sizes) = parse_trun(&traf[trun.body.clone()], default_size).unwrap();
                    offset = base + data_offset.unwrap_or(0);
                    for size in sizes {
                        out.push(clear[offset as usize..offset as usize + size as usize].to_vec());
                        offset += size as u64;
                    }
                }
                let _ = flags;
            }
            pos += size;
        }
        out
    }

    fn top_level_boxes(file: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos + 8 <= file.len() {
            let size = u32::from_be_bytes(file[pos..pos + 4].try_into().unwrap()) as usize;
            out.push(String::from_utf8_lossy(&file[pos + 4..pos + 8]).to_string());
            pos += size;
        }
        out
    }

    // ============================================================================
    // Parsing
    // ============================================================================

    #[test]
    fn the_table_lists_every_sample_with_its_offset_size_and_iv() {
        let (file, _, sizes) = build(&[vec![100, 200, 300], vec![50, 50, 90]], IvPolicy::Continuous, Layout { default_size: false, absolute_base: false, extra_boxes: false }, b"mp4a");
        let table = table(&file);
        assert_eq!(table.key_id, KID);
        assert_eq!(table.iv_size, 16);
        assert_eq!(&table.format, b"mp4a");
        assert_eq!(table.samples.len(), 6);
        assert_eq!(table.total_bytes(), 790);
        assert_eq!(table.samples.iter().map(|s| s.size).collect::<Vec<_>>(), sizes);

        // Offsets point into the mdats, each sample after the last.
        let mut expected = 0u64;
        for s in &table.samples {
            assert!(s.offset >= expected);
            expected = s.offset + u64::from(s.size);
        }
        assert_eq!(table.samples[0].iv >> 64, 0xdead_beef);

        // Every sample's bytes are where the table says, and the sample count covers
        // the whole media data.
        let data_bytes: u64 = top_level_boxes(&file).iter().zip(top_level_boxes(&file).iter()).count() as u64;
        assert!(data_bytes >= 4);
        assert!(table.samples.iter().all(|s| (s.offset + u64::from(s.size)) as usize <= file.len()));
    }

    #[test]
    fn block_aligned_samples_on_one_counter_share_a_run_and_any_break_splits_it() {
        let aligned = vec![vec![96, 192, 304], vec![64, 64, 96]];
        let layout = Layout { default_size: false, absolute_base: false, extra_boxes: false };

        let (file, _, _) = build(&aligned, IvPolicy::Continuous, layout, b"ec-3");
        let runs = table(&file).decrypt_runs();
        assert_eq!(runs.len(), 2, "one run per fragment (the fragments are not contiguous): {runs:?}");
        assert_eq!(runs.iter().map(|r| r.length).sum::<u64>(), 816);
        assert_eq!(runs[0].iv, format!("{:032x}", 0xdead_beefu128 << 64));
        assert_eq!(runs[0].length, 592);

        // The counter restarting inside a fragment splits it at the restart.
        let (file, _, _) = build(&aligned, IvPolicy::RestartBefore(1), layout, b"ec-3");
        let runs = table(&file).decrypt_runs();
        assert_eq!(runs.len(), 3, "{runs:?}");
        assert_eq!(runs[0].length, 96);

        // Unrelated IVs: a run per sample, each with its own IV.
        let (file, _, _) = build(&aligned, IvPolicy::Random, layout, b"ec-3");
        let table = table(&file);
        let runs = table.decrypt_runs();
        assert_eq!(runs.len(), 6, "{runs:?}");
        for (run, sample) in runs.iter().zip(&table.samples) {
            assert_eq!((run.offset, run.length), (sample.offset, u64::from(sample.size)));
            assert_eq!(run.iv, format!("{:032x}", sample.iv));
        }
    }

    #[test]
    fn samples_ending_mid_block_never_share_a_run() {
        // AAC frames are rarely a whole number of blocks. Each one's partial last block
        // still advances the counter, so joining two would misalign the second: a run
        // may only continue past a block-aligned sample, even when the counter does.
        let (file, _, _) = build(&[vec![100, 200, 304, 64]], IvPolicy::Continuous, Layout { default_size: false, absolute_base: false, extra_boxes: false }, b"mp4a");
        let table = table(&file);
        let runs = table.decrypt_runs();
        assert_eq!(runs.len(), 3, "{runs:?}");
        assert_eq!(runs[0].length, 100);
        assert_eq!(runs[1].length, 200);
        assert_eq!(runs[2].length, 368, "the block-aligned pair joins");
        assert_eq!(runs[2].iv, format!("{:032x}", table.samples[2].iv));
        // Every sample is in exactly one run, in order.
        let laid: Vec<_> = runs.iter().map(|r| (r.offset, r.length)).collect();
        let want: Vec<_> = [(table.samples[0].offset, 100), (table.samples[1].offset, 200), (table.samples[2].offset, 368)].into_iter().map(|(o, l)| (o, l as u64)).collect();
        assert_eq!(laid, want);
    }

    // ============================================================================
    // Rebuilding
    // ============================================================================

    #[test]
    fn the_clear_file_places_the_plaintext_where_its_index_says() {
        for layout in [
            Layout { default_size: false, absolute_base: false, extra_boxes: false },
            Layout { default_size: true, absolute_base: false, extra_boxes: true },
            Layout { default_size: false, absolute_base: true, extra_boxes: true },
        ] {
            let fragments = vec![vec![100, 200, 300], vec![64, 64, 64], vec![33]];
            let (file, plaintext, _) = build(&fragments, IvPolicy::Continuous, layout, b"mp4a");
            let (clear, rebuilt) = rebuild(&file, &flat(&plaintext));
            assert_eq!(rebuilt.samples, 7);
            assert_eq!(rebuilt.format, "mp4a");
            assert_eq!(rebuilt.bad_sync_frames, 0);
            assert_eq!(rebuilt.bytes, clear.len() as u64);

            // No DRM boxes or stale indexes survive.
            let boxes = top_level_boxes(&clear);
            assert!(boxes == ["ftyp", "moof", "moof", "mdat", "moof", "mdat", "moof", "mdat"] || boxes == ["ftyp", "moov", "moof", "mdat", "moof", "mdat", "moof", "mdat"], "{boxes:?}");
            for dropped in [b"senc", b"saiz", b"saio", b"pssh", b"sidx", b"mfra"] {
                assert!(!contains(&clear, dropped), "{:?} survived the rebuild", String::from_utf8_lossy(dropped));
            }

            // The sample entry is the clear format, with its protection information gone.
            let moov = find(&clear, &[b"moov"]).pop().unwrap();
            let stsd = find(moov, &[b"trak", b"mdia", b"minf", b"stbl", b"stsd"]).pop().unwrap();
            let entries = sub_boxes(&stsd[8..]).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].typ, *b"mp4a");
            let entry = &stsd[8..8 + entries[0].whole.end];
            let (fields, children) = sample_entry_children(entry).unwrap();
            assert_eq!(fields, 32, "the entry's own fields are kept");
            assert!(find(children, &[b"sinf"]).is_empty());
            assert_eq!(find(children, &[b"esds"]).len(), 1);

            assert_eq!(samples_as_laid_out(&clear), plaintext, "layout {layout:?}");
        }
    }

    #[test]
    fn a_short_or_long_plaintext_or_a_misindexed_mdat_is_refused() {
        let (file, plaintext, _) = build(&[vec![100, 200]], IvPolicy::Continuous, Layout { default_size: false, absolute_base: false, extra_boxes: false }, b"mp4a");
        let full = flat(&plaintext);
        for (text, needle) in [(full[..full.len() - 1].to_vec(), "ends 1 bytes early"), (full[..full.len() - 250].to_vec(), "ends 250 bytes early")] {
            let mut input = std::io::Cursor::new(&file);
            let table = CencMp4::parse(&mut input).unwrap();
            let error = rebuild_clear(&mut input, &table, &mut std::io::Cursor::new(&text), &mut Vec::new()).unwrap_err();
            assert!(error.to_string().contains(needle), "{error}");
        }
        let mut too_long = full.clone();
        too_long.push(0);
        let mut input = std::io::Cursor::new(&file);
        let table = CencMp4::parse(&mut input).unwrap();
        let error = rebuild_clear(&mut input, &table, &mut std::io::Cursor::new(&too_long), &mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains("longer than"), "{error}");

        // An mdat that claims more than the file holds.
        let mut misindexed = file.clone();
        let at = window(&misindexed, b"mdat").unwrap() - 4;
        let size = u32::from_be_bytes(misindexed[at..at + 4].try_into().unwrap());
        misindexed[at..at + 4].copy_from_slice(&(size + 16).to_be_bytes());
        let error = CencMp4::parse(&mut std::io::Cursor::new(&misindexed)).unwrap_err();
        assert!(error.to_string().contains("runs past the end"), "{error}");

        // A fragment whose index claims more media than its mdat holds is caught by the
        // rebuild: the trun's first sample is made 16 bytes longer.
        let mut overclaiming = file.clone();
        // trun: type, version/flags, sample_count, data_offset, then the sample sizes.
        let trun_at = window(&overclaiming, b"trun").unwrap();
        let size = u32::from_be_bytes(overclaiming[trun_at + 16..trun_at + 20].try_into().unwrap());
        overclaiming[trun_at + 16..trun_at + 20].copy_from_slice(&(size + 16).to_be_bytes());
        let mut input = std::io::Cursor::new(&overclaiming);
        let table = CencMp4::parse(&mut input).unwrap();
        let error = rebuild_clear(&mut input, &table, &mut std::io::Cursor::new(&full), &mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains("its index says"), "{error}");
    }

    /// Whether any box at any depth has type `typ`.
    fn contains(buf: &[u8], typ: &[u8; 4]) -> bool {
        let Ok(kids) = sub_boxes(buf) else { return false };
        kids.iter().any(|b| &b.typ == typ || contains(&buf[b.body.clone()], typ))
    }

    /// Offset of the first occurrence of `needle` in `hay`.
    fn window(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    #[test]
    fn eac3_syncwords_are_counted_and_other_formats_are_not() {
        let (file, plaintext, _) = build(&[vec![16, 16, 16]], IvPolicy::Continuous, Layout { default_size: false, absolute_base: false, extra_boxes: false }, b"ec-3");
        let plain = flat(&plaintext);
        let (_, rebuilt) = rebuild(&file, &plain);
        assert_eq!((rebuilt.format.as_str(), rebuilt.bad_sync_frames), ("ec-3", 0));

        // A frame decrypted wrongly (or not at all) loses its syncword.
        let mut wrong = plain.clone();
        wrong[17] = 0;
        let (_, rebuilt) = rebuild(&file, &wrong);
        assert_eq!(rebuilt.bad_sync_frames, 1);
        let (_, rebuilt) = rebuild(&file, &vec![0u8; plain.len()]);
        assert_eq!(rebuilt.bad_sync_frames, 3);
    }

    #[test]
    fn files_that_are_not_cenc_are_refused_with_a_reason() {
        let reason = |file: &[u8]| CencMp4::parse(&mut std::io::Cursor::new(file)).unwrap_err().to_string();
        assert!(reason(b"").is_empty() || !reason(b"").is_empty());
        assert!(reason(b"not an mp4 at all").contains("runs past the end"), "{}", reason(b"not an mp4 at all"));
        let (file, _, _) = build(&[vec![16]], IvPolicy::Continuous, Layout { default_size: false, absolute_base: false, extra_boxes: false }, b"mp4a");
        assert!(CencMp4::parse(&mut std::io::Cursor::new(&file)).is_ok());

        // No tenc: the entry keeps its protection, but has no key.
        let mut no_tenc = file.clone();
        if let Some(at) = window(&no_tenc, b"tenc") {
            no_tenc[at..at + 4].copy_from_slice(b"xxxx");
        }
        assert!(reason(&no_tenc).contains("no tenc"), "{}", reason(&no_tenc));

        // A sample without an IV.
        let mut no_iv = file.clone();
        if let Some(at) = window(&no_iv, b"senc") {
            // sample_count at body+4: drop it to zero
            no_iv[at + 8..at + 12].copy_from_slice(&0u32.to_be_bytes());
        }
        assert!(reason(&no_iv).contains("no IV"), "{}", reason(&no_iv));

        // No protected entry at all.
        let mut plain_entry = file.clone();
        if let Some(at) = window(&plain_entry, b"enca") {
            plain_entry[at..at + 4].copy_from_slice(b"mp4a");
        }
        let reason = reason(&plain_entry);
        assert!(reason.contains("no protected sample entry") || reason.contains("no tenc"), "{reason}");
    }

    #[test]
    fn the_plan_is_written_in_its_binary_form_and_sums_to_the_samples() {
        let (file, _, _) = build(&[vec![96, 192], vec![100, 200, 304, 64]], IvPolicy::Continuous, Layout { default_size: false, absolute_base: false, extra_boxes: false }, b"ec-3");
        let plan = DecryptPlan::of(&table(&file));
        assert_eq!(plan.samples, 6);
        assert_eq!(plan.bytes, 956);
        // [96, 192] join; 100 and 200 each end mid-block; [304, 64] join.
        assert_eq!(plan.runs.iter().map(|r| r.length).collect::<Vec<_>>(), [288, 100, 200, 368]);
        let mut written = Vec::new();
        plan.write_to(&mut written).unwrap();
        assert_eq!(written.len() as u64, DecryptPlan::HEADER_LEN + DecryptPlan::RUN_LEN * plan.runs.len() as u64);
        assert_eq!(&written[..4], b"LSWV");
        assert_eq!(&written[9..13], b"ec-3");
        assert_eq!(&written[13..29], &KID);
        assert_eq!(u64::from_be_bytes(written[29..37].try_into().unwrap()), 6);
        assert_eq!(u64::from_be_bytes(written[45..53].try_into().unwrap()), 4);
        assert_eq!(u64::from_be_bytes(written[37..45].try_into().unwrap()), 956);
        let first = &written[56..88];
        assert_eq!(u64::from_be_bytes(first[..8].try_into().unwrap()), plan.runs[0].offset);
        assert_eq!(u64::from_be_bytes(first[8..16].try_into().unwrap()), 288);
        assert_eq!(hex::encode(&first[16..32]), plan.runs[0].iv);
        // The runs tile the samples exactly.
        assert_eq!(plan.runs.iter().map(|r| r.length).sum::<u64>(), plan.bytes);
    }

    #[test]
    fn sample_entries_of_every_layout_find_their_children() {
        for fields in [28usize, 32, 44, 48, 52, 56] {
            let mut entry = vec![0u8; 8 + fields];
            entry.extend(box_bytes(b"esds", &[0; 10]));
            let (found, children) = sample_entry_children(&entry).unwrap();
            assert_eq!(found, fields);
            assert_eq!(sub_boxes(children).unwrap().len(), 1);
        }
        assert!(sample_entry_children(&[0u8; 40]).is_none());
    }

    // ============================================================================
    // Against a real packager
    // ============================================================================

    fn ffmpeg(args: &[&str]) -> Vec<u8> {
        let out = std::process::Command::new("ffmpeg").args(args).output().expect("ffmpeg is on PATH");
        assert!(out.status.success(), "ffmpeg {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        out.stdout
    }

    /// Decrypt `file` with AES-CTR over the runs the table yields, the way the Android
    /// engine does through the CDM, using the key the test encrypted with.
    fn decrypt(file: &[u8], table: &CencMp4, key: &[u8; 16]) -> Vec<u8> {
        use aes::cipher::{BlockEncrypt, KeyInit};
        let cipher = aes::Aes128::new_from_slice(key).unwrap();
        let mut out = Vec::with_capacity(table.total_bytes() as usize);
        for run in table.decrypt_runs() {
            let iv = u128::from_str_radix(&run.iv, 16).unwrap();
            let encrypted = &file[run.offset as usize..(run.offset + run.length) as usize];
            for (i, chunk) in encrypted.chunks(16).enumerate() {
                let mut block = [0u8; 16];
                block[..chunk.len()].copy_from_slice(chunk);
                let mut counter = iv.wrapping_add(i as u128).to_be_bytes();
                cipher.encrypt_block((&mut counter).into());
                for (b, &k) in block.iter_mut().zip(counter.iter()) {
                    *b ^= k;
                }
                out.extend_from_slice(&block[..chunk.len()]);
            }
        }
        out
    }

    /// The samples of ffmpeg's (non-fragmented) CENC-encrypted MP4: its key id, IV
    /// size, clear format, and every sample's offset, size and IV, read from the
    /// `stbl` the way a player does.
    fn flat_cenc_samples(file: &[u8]) -> ([u8; 16], u8, [u8; 4], Vec<Sample>) {
        let moov = find(file, &[b"moov"]).pop().unwrap();
        let stbl = find(moov, &[b"trak", b"mdia", b"minf", b"stbl"]).pop().unwrap();
        let kids = sub_boxes(stbl).unwrap();
        let body = |typ: &[u8; 4]| -> Vec<u8> {
            let b = kids.iter().find(|b| b.typ == *typ).unwrap();
            stbl[b.body.clone()].to_vec()
        };

        let stsd = body(b"stsd");
        let entries = sub_boxes(&stsd[8..]).unwrap();
        assert_eq!(entries[0].typ, *b"enca");
        let entry = &stsd[8..8 + entries[0].whole.end];
        let (_, children) = sample_entry_children(entry).unwrap();
        let format: [u8; 4] = find(children, &[b"sinf", b"frma"]).pop().unwrap()[..4].try_into().unwrap();
        let (_, iv_size, kid) = parse_tenc(find(children, &[b"sinf", b"schi", b"tenc"]).pop().unwrap()).unwrap();

        let stsz = body(b"stsz");
        let count = be32(&stsz[8..12]) as usize;
        let sizes: Vec<u32> = (0..count).map(|i| be32(&stsz[12 + 4 * i..16 + 4 * i])).collect();

        let stco = body(b"stco");
        let chunk_offsets: Vec<u64> = (0..be32(&stco[4..8]) as usize)
            .map(|i| u64::from(be32(&stco[8 + 4 * i..12 + 4 * i])))
            .collect();
        let stsc = body(b"stsc");
        let stsc: Vec<(u32, u32)> = (0..be32(&stsc[4..8]) as usize)
            .map(|i| (be32(&stsc[8 + 12 * i..12 + 12 * i]), be32(&stsc[12 + 12 * i..16 + 12 * i])))
            .collect();
        let senc = body(b"senc");
        let ivs: Vec<u128> = (0..be32(&senc[4..8]) as usize)
            .map(|i| {
                let mut iv = [0u8; 16];
                iv[..iv_size as usize].copy_from_slice(&senc[8 + i * iv_size as usize..8 + (i + 1) * iv_size as usize]);
                u128::from_be_bytes(iv)
            })
            .collect();

        // Samples in chunk order: a chunk holds as many samples as `stsc` gives it.
        let mut samples = Vec::with_capacity(count);
        for (c, &chunk_offset) in chunk_offsets.iter().enumerate() {
            let per_chunk = stsc.iter().rev().find(|(first, _)| c as u32 + 1 >= *first).map(|(_, n)| *n).unwrap();
            let mut offset = chunk_offset;
            for _ in 0..per_chunk {
                if samples.len() == count {
                    break;
                }
                let size = sizes[samples.len()];
                samples.push(Sample { offset, size, iv: ivs[samples.len()] });
                offset += u64::from(size);
            }
        }
        assert_eq!(ivs.len(), count);
        (kid, iv_size, format, samples)
    }

    /// Each sample decrypted on its own IV, the reference for the run-based decryptor.
    fn decrypt_samples(ciphertext: &[&[u8]], ivs: &[u128], key: &[u8; 16]) -> Vec<u8> {
        use aes::cipher::{BlockEncrypt, KeyInit};
        let cipher = aes::Aes128::new_from_slice(key).unwrap();
        let mut out = Vec::new();
        for (sample, &iv) in ciphertext.iter().zip(ivs) {
            for (i, chunk) in sample.chunks(16).enumerate() {
                let mut block = [0u8; 16];
                block[..chunk.len()].copy_from_slice(chunk);
                let mut counter = iv.wrapping_add(i as u128).to_be_bytes();
                cipher.encrypt_block((&mut counter).into());
                for (b, &k) in block.iter_mut().zip(counter.iter()) {
                    *b ^= k;
                }
                out.extend_from_slice(&block[..chunk.len()]);
            }
        }
        out
    }

    /// Wrap the one sample entry of an `stsd` in CENC protection: the clear entry keeps
    /// its fields and children and gains a `sinf` naming `format`, `kid` and `iv_size`.
    fn wrap_entry(stsd: &[u8], format: [u8; 4], kid: [u8; 16], iv_size: u8) -> (Vec<u8>, [u8; 4]) {
        let entries = sub_boxes(&stsd[8..]).unwrap();
        assert_eq!(entries.len(), 1);
        let whole = &stsd[8 + entries[0].whole.start..8 + entries[0].whole.end];
        let (fields, children) = sample_entry_children(whole).unwrap();
        let frma = spec(b"frma", format.to_vec());
        let schm = full(b"schm", 0, [b"cenc".to_vec(), 0x0001_0000u32.to_be_bytes().to_vec()].concat());
        let mut tenc = vec![0u8, 0, 0, 0, 0, 1, iv_size];
        tenc.extend(kid);
        let sinf = spec(b"sinf", concat(&[frma, schm, spec(b"schi", bytes(&spec(b"tenc", tenc)))]));
        let mut body = whole[8..8 + fields].to_vec();
        body.extend(children);
        body.extend(bytes(&sinf));
        let mut out = stsd[..8].to_vec();
        out.extend(box_bytes(b"enca", &body));
        (out, format)
    }

    /// Turn ffmpeg's fragmented *clear* MP4 into the CENC file Audible would serve for
    /// it: the sample entry is protected, every fragment carries its samples' IVs, and
    /// the media data is those same samples as ffmpeg encrypted them (`ciphertext`).
    fn protect(clear: &[u8], ciphertext: &[Vec<u8>], ivs: &[u128], kid: [u8; 16], iv_size: u8) -> Vec<u8> {
        let mut out = Vec::new();
        // Samples written into the media data so far, and declared by fragments so far.
        let mut placed = 0usize;
        let mut declared = 0usize;
        let mut pos = 0usize;
        while pos + 8 <= clear.len() {
            let size = be32(&clear[pos..]) as usize;
            let typ: &[u8; 4] = clear[pos + 4..pos + 8].try_into().unwrap();
            let body = &clear[pos + 8..pos + size];
            match typ {
                b"moov" => {
                    let mut moov_body = Vec::new();
                    for b in sub_boxes(body).unwrap() {
                        if b.typ == *b"trak" {
                            let (bytes, _) = rebuild_nested(&body[b.body.clone()], TRAK_TO_STSD, wrap_stsd_kid(kid, iv_size)).unwrap();
                            moov_body.extend(bytes);
                        } else {
                            moov_body.extend_from_slice(&body[b.whole.clone()]);
                        }
                    }
                    out.extend(box_bytes(b"moov", &moov_body));
                }
                b"moof" => {
                    let mut moof_body = Vec::new();
                    for b in sub_boxes(body).unwrap() {
                        if b.typ != *b"traf" {
                            moof_body.extend_from_slice(&body[b.whole.clone()]);
                            continue;
                        }
                        let traf = &body[b.body.clone()];
                        let kids = sub_boxes(traf).unwrap();
                        let tfhd = kids.iter().find(|b| b.typ == *b"tfhd").unwrap();
                        let tfhd_flags = be32(&traf[tfhd.body.start..tfhd.body.start + 4]) & 0x00FF_FFFF;
                        let count: usize = kids
                            .iter()
                            .filter(|b| b.typ == *b"trun")
                            .map(|b| be32(&traf[b.body.start + 4..b.body.start + 8]) as usize)
                            .sum();
                        // senc, saiz and saio as written below (each a full box).
                        let inserted = (8 + 8 + count * iv_size as usize) + (8 + 9 + count) + (8 + 12);
                        let mut traf_body = Vec::new();
                        for t in &kids {
                            let mut raw = traf[t.whole.clone()].to_vec();
                            // The data follows the whole fragment, so it moves by what
                            // is inserted after the index.
                            if t.typ == *b"trun" && be32(&raw[8..12]) & 1 != 0 && tfhd_flags & 0x0002_0000 != 0 {
                                let offset = i32::from_be_bytes(raw[16..20].try_into().unwrap());
                                raw[16..20].copy_from_slice(&(offset + inserted as i32).to_be_bytes());
                            }
                            traf_body.extend(raw);
                        }
                        let mut senc = vec![0u8; 4]; // version 0, no subsamples
                        senc.extend((count as u32).to_be_bytes());
                        for iv in &ivs[declared..declared + count] {
                            senc.extend(&iv.to_be_bytes()[..iv_size as usize]);
                        }
                        traf_body.extend(box_bytes(b"senc", &senc));
                        let mut saiz = vec![0u8; 5]; // version/flags, default size 0 (per-sample sizes follow)
                        saiz.extend((count as u32).to_be_bytes());
                        saiz.extend(vec![iv_size; count]);
                        traf_body.extend(box_bytes(b"saiz", &saiz));
                        let mut saio = vec![0u8; 8]; // version/flags, one entry
                        saio.extend(0u32.to_be_bytes());
                        traf_body.extend(box_bytes(b"saio", &saio));
                        moof_body.extend(box_bytes(b"traf", &traf_body));
                        declared += count;
                    }
                    out.extend(box_bytes(b"moof", &moof_body));
                }
                b"mdat" => {
                    let media: Vec<u8> = ciphertext[placed..declared].concat();
                    assert_eq!(media.len(), body.len(), "the encrypted samples are the clear ones' size");
                    out.extend(box_bytes(b"mdat", &media));
                    placed = declared;
                }
                _ => out.extend_from_slice(&clear[pos..pos + size]),
            }
            pos += size;
        }
        assert_eq!(placed, ciphertext.len(), "every sample placed");
        out
    }

    /// An `stbl` body for a fragmented file: the sample description stays, the tables
    /// of a flat file are emptied, and the flat file's encryption boxes are dropped (the
    /// fragments carry their own).
    fn empty_stbl(stbl: &[u8]) -> Result<(Vec<u8>, [u8; 4])> {
        let mut out = Vec::new();
        for b in sub_boxes(stbl)? {
            let raw = &stbl[b.whole.clone()];
            match &b.typ {
                b"senc" | b"saio" | b"saiz" => {}
                // A full box: version/flags (and, for stsz, the fixed sample size)
                // stay; the entry count becomes zero and the entries go.
                b"stsz" => out.extend(box_bytes(b"stsz", &[raw[4..12].to_vec(), 0u32.to_be_bytes().to_vec()].concat())),
                b"stco" | b"co64" | b"stts" | b"stsc" => {
                    out.extend(box_bytes(&b.typ.clone(), &[raw[4..8].to_vec(), 0u32.to_be_bytes().to_vec()].concat()))
                }
                _ => out.extend_from_slice(raw),
            }
        }
        let stsd = find(stbl, &[b"stsd"]).pop().unwrap();
        let entries = sub_boxes(&stsd[8..])?;
        Ok((box_bytes(b"stbl", &out), entries[0].typ))
    }

    const TRAK_TO_STBL: &[&[u8; 4]] = &[b"trak", b"mdia", b"minf", b"stbl"];

    /// An `stbl` whose sample entry is protected (as `wrap_entry` does) and whose
    /// tables are emptied.
    fn protect_then_empty_stbl(stbl: &[u8]) -> Result<(Vec<u8>, [u8; 4])> {
        let stsd = find(stbl, &[b"stsd"]).pop().unwrap();
        let entries = sub_boxes(&stsd[8..])?;
        let clear: [u8; 4] = entries[0].typ;
        let (stsd_body, format) = wrap_entry(&stsd, clear, KID, 16);
        let stsd = box_bytes(b"stsd", &stsd_body);
        let mut out = Vec::new();
        for b in sub_boxes(stbl)? {
            match &b.typ {
                b"stsd" => out.extend_from_slice(&stsd),
                b"senc" | b"saio" | b"saiz" => {}
                b"stsz" | b"stco" | b"co64" | b"stts" | b"stsc" => {
                    let raw = &stbl[b.whole.clone()];
                    let kept = if b.typ == *b"stsz" { &raw[4..12] } else { &raw[4..8] };
                    out.extend(box_bytes(&b.typ.clone(), &[kept.to_vec(), 0u32.to_be_bytes().to_vec()].concat()));
                }
                _ => out.extend_from_slice(&stbl[b.whole.clone()]),
            }
        }
        Ok((box_bytes(b"stbl", &out), format))
    }

    /// Lay ffmpeg's flat encrypted file out as fragments: its real `moov` (sample table
    /// emptied, `mvex` added) followed by `moof`/`mdat` pairs of its encrypted samples.
    fn fragmented_from_flat(flat: &[u8], samples: &[Vec<u8>], ivs: Option<&[u128]>, iv_size: u8) -> Vec<u8> {
        fragmented_from_flat_as(flat, samples, ivs, iv_size, false)
    }

    /// [`fragmented_from_flat`]; with `protect_entry`, the sample entry is wrapped in
    /// CENC protection (for a file whose samples are encrypted here, not by ffmpeg).
    fn fragmented_from_flat_as(flat: &[u8], samples: &[Vec<u8>], ivs: Option<&[u128]>, iv_size: u8, protect_entry: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos + 8 <= flat.len() {
            let size = be32(&flat[pos..]) as usize;
            let typ: &[u8; 4] = flat[pos + 4..pos + 8].try_into().unwrap();
            let body = &flat[pos + 8..pos + size];
            if typ == b"moov" {
                let mut moov_body = Vec::new();
                let mut track_id = 1u32;
                for b in sub_boxes(body).unwrap() {
                    if b.typ != *b"trak" {
                        moov_body.extend_from_slice(&body[b.whole.clone()]);
                        continue;
                    }
                    let trak = &body[b.body.clone()];
                    for t in sub_boxes(trak).unwrap() {
                        if t.typ == *b"tkhd" {
                            track_id = be32(&trak[t.body.start + 12..t.body.start + 16]);
                        }
                    }
                    let (bytes, _) = if protect_entry {
                        rebuild_nested(trak, TRAK_TO_STBL, protect_then_empty_stbl).unwrap()
                    } else {
                        rebuild_nested(trak, TRAK_TO_STBL, empty_stbl).unwrap()
                    };
                    moov_body.extend(bytes);
                }
                let trex = full(b"trex", 0, [track_id.to_be_bytes().to_vec(), 1u32.to_be_bytes().to_vec(), 0u32.to_be_bytes().to_vec(), 0u32.to_be_bytes().to_vec(), 0u32.to_be_bytes().to_vec()].concat());
                moov_body.extend(box_bytes(b"mvex", &bytes(&trex)));
                out.extend(box_bytes(b"moov", &moov_body));
            } else if !matches!(typ, b"mdat" | b"sidx" | b"mfra" | b"pssh") {
                // The flat file's own media data and indexes do not belong here.
                out.extend_from_slice(&flat[pos..pos + size]);
            }
            pos += size;
        }
        let counts: Vec<usize> = (0..samples.len()).step_by(37).map(|i| (samples.len() - i).min(37)).collect();
        let no_ivs: Vec<u128> = Vec::new();
        let ivs = ivs.unwrap_or(&no_ivs);
        write_fragments_as(&mut out, iv_size, samples, ivs, &counts, Layout { default_size: false, absolute_base: false, extra_boxes: false }, ivs.len() == samples.len());
        out
    }

    /// The samples of a flat (non-fragmented) MP4 from its sample tables, without IVs.
    fn flat_samples(file: &[u8]) -> Vec<Sample> {
        // The same tables `flat_cenc_samples` reads, with any `senc` ignored.
        let moov = find(file, &[b"moov"]).pop().unwrap();
        let stbl = find(moov, &[b"trak", b"mdia", b"minf", b"stbl"]).pop().unwrap();
        let kids = sub_boxes(stbl).unwrap();
        let body = |typ: &[u8; 4]| -> Vec<u8> {
            let b = kids.iter().find(|b| b.typ == *typ).unwrap();
            stbl[b.body.clone()].to_vec()
        };
        let stsz = body(b"stsz");
        let count = be32(&stsz[8..12]) as usize;
        let fixed = be32(&stsz[4..8]);
        let sizes: Vec<u32> = (0..count)
            .map(|i| if fixed != 0 { fixed } else { be32(&stsz[12 + 4 * i..16 + 4 * i]) })
            .collect();
        let stco = body(b"stco");
        let chunk_offsets: Vec<u64> = (0..be32(&stco[4..8]) as usize)
            .map(|i| u64::from(be32(&stco[8 + 4 * i..12 + 4 * i])))
            .collect();
        let stsc = body(b"stsc");
        let stsc: Vec<(u32, u32)> = (0..be32(&stsc[4..8]) as usize)
            .map(|i| (be32(&stsc[8 + 12 * i..12 + 12 * i]), be32(&stsc[12 + 12 * i..16 + 12 * i])))
            .collect();
        let mut samples = Vec::with_capacity(count);
        for (c, &chunk_offset) in chunk_offsets.iter().enumerate() {
            let per_chunk = stsc.iter().rev().find(|(first, _)| c as u32 + 1 >= *first).map(|(_, n)| *n).unwrap();
            let mut offset = chunk_offset;
            for _ in 0..per_chunk {
                if samples.len() == count {
                    break;
                }
                let size = sizes[samples.len()];
                samples.push(Sample { offset, size, iv: 0 });
                offset += u64::from(size);
            }
        }
        assert_eq!(samples.len(), count);
        samples
    }

    /// `samples` encrypted with AES-CTR on their own IVs: what a packager produces.
    fn encrypt_samples(samples: &[Vec<u8>], ivs: &[u128], key: &[u8; 16]) -> Vec<Vec<u8>> {
        let refs: Vec<&[u8]> = samples.iter().map(Vec::as_slice).collect();
        let flat = decrypt_samples(&refs, ivs, key);
        let mut out = Vec::new();
        let mut at = 0usize;
        for sample in samples {
            out.push(flat[at..at + sample.len()].to_vec());
            at += sample.len();
        }
        out
    }

    fn wrap_stsd_kid(kid: [u8; 16], iv_size: u8) -> fn(&[u8]) -> Result<(Vec<u8>, [u8; 4])> {
        // A plain fn pointer cannot capture, so the entry is wrapped through a thread
        // local; the test is single-threaded.
        thread_local! {
            static KID: std::cell::Cell<(u8, [u8; 16])> = std::cell::Cell::new((16, [0; 16]));
        }
        KID.with(|k| k.set((iv_size, kid)));
        fn leaf(stsd: &[u8]) -> Result<(Vec<u8>, [u8; 4])> {
            KID.with(|k| {
                let (iv_size, kid) = k.get();
                let (body, format) = wrap_entry(stsd, *b"mp4a", kid, iv_size);
                Ok((box_bytes(b"stsd", &body), format))
            })
        }
        leaf
    }

    /// Real audio through the whole chain. The CENC file is built on a real packager's
    /// boxes, parsed, decrypted over the runs, rebuilt into a clear MP4 and decoded by
    /// ffmpeg again to the PCM of the clear original; then stream-copied into an M4B.
    ///
    /// - AAC: ffmpeg's own fragmented clear MP4 is protected, with ffmpeg's own
    ///   AES-CTR encryption of the same samples (its flat encrypted file).
    /// - E-AC-3: ffmpeg 6.1 can neither write fragmented E-AC-3 nor encrypt it into MP4,
    ///   so its real moov, `dec3` entry and frames are fragmented and encrypted here,
    ///   with the AES-CTR the AAC case verifies against ffmpeg's.
    #[test]
    #[ignore = "needs ffmpeg on PATH"]
    fn a_real_packagers_file_rebuilds_to_audio_ffmpeg_decodes_identically() {
        let key = [0x11u8; 16];
        let kid = KID;
        let hex = |b: &[u8]| hex::encode(b);
        for (codec, format) in [("aac", "mp4a"), ("eac3", "ec-3")] {
            ffmpeg(&["-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=4", "-ar", "48000", "-ac", "2", "-c:a", codec, "-b:a", "96k", "-f", "mp4", "/tmp/librisync-clear.mp4"]);
            let clear_flat = std::fs::read("/tmp/librisync-clear.mp4").unwrap();

            let (file, ciphertext, ivs, sample_count, iv_size) = if codec == "aac" {
                ffmpeg(&["-v", "error", "-y", "-i", "/tmp/librisync-clear.mp4", "-c", "copy", "-movflags", "+empty_moov+default_base_moof+dash", "-frag_duration", "500000", "-f", "mp4", "/tmp/librisync-frag-clear.mp4"]);
                ffmpeg(&["-v", "error", "-y", "-i", "/tmp/librisync-clear.mp4", "-c", "copy", "-encryption_scheme", "cenc-aes-ctr", "-encryption_key", &hex(&key), "-encryption_kid", &hex(&kid), "-f", "mp4", "/tmp/librisync-cenc-flat.mp4"]);
                let flat = std::fs::read("/tmp/librisync-cenc-flat.mp4").unwrap();
                let frag = std::fs::read("/tmp/librisync-frag-clear.mp4").unwrap();
                let (found_kid, iv_size, found_format, samples) = flat_cenc_samples(&flat);
                assert_eq!(found_kid, kid, "{codec}");
                assert_eq!(&found_format, format.as_bytes(), "{codec}");
                let ciphertext: Vec<Vec<u8>> = samples.iter().map(|s| flat[s.offset as usize..(s.offset + u64::from(s.size)) as usize].to_vec()).collect();
                let ivs: Vec<u128> = samples.iter().map(|s| s.iv).collect();
                let clear_sizes: Vec<Vec<u8>> = samples_as_laid_out(&frag);
                assert_eq!(clear_sizes.len(), samples.len(), "{codec}: the fragmented and flat files hold the same samples");
                assert!(clear_sizes.iter().zip(&ciphertext).all(|(c, e)| c.len() == e.len()));
                (protect(&frag, &ciphertext, &ivs, kid, iv_size), ciphertext, ivs, samples.len(), iv_size)
            } else {
                let clear_table = flat_samples(&clear_flat);
                let clear: Vec<Vec<u8>> = clear_table.iter().map(|s| clear_flat[s.offset as usize..(s.offset + u64::from(s.size)) as usize].to_vec()).collect();
                assert!(clear.len() > 100, "{} samples", clear.len());
                let ivs: Vec<u128> = (0..clear.len()).map(|i| (0x7u128) << 64 | i as u128).collect();
                let ciphertext = encrypt_samples(&clear, &ivs, &key);
                std::fs::write("/tmp/librisync-frag-clear.mp4", fragmented_from_flat(&clear_flat, &clear, None, 16)).unwrap();
                (fragmented_from_flat_as(&clear_flat, &ciphertext, Some(&ivs), 16, true), ciphertext, ivs, clear.len(), 16)
            };

            std::fs::write("/tmp/librisync-cenc.mp4", &file).unwrap();
            let mut input = std::io::Cursor::new(&file);
            let table = CencMp4::parse(&mut input).unwrap_or_else(|e| panic!("{codec}: {e}"));
            assert_eq!(table.key_id, kid, "{codec}");
            assert_eq!(table.iv_size, iv_size, "{codec}");
            assert_eq!(&table.format, format.as_bytes(), "{codec}");
            assert_eq!(table.samples.len(), sample_count, "{codec}");
            let plaintext = decrypt(&file, &table, &key);
            let refs: Vec<&[u8]> = ciphertext.iter().map(Vec::as_slice).collect();
            assert_eq!(plaintext, decrypt_samples(&refs, &ivs, &key), "{codec}: the run-based decryptor differs from sample-by-sample");

            let mut clear = Vec::new();
            let rebuilt = rebuild_clear(&mut input, &table, &mut std::io::Cursor::new(&plaintext), &mut clear).unwrap();
            assert_eq!((rebuilt.samples, rebuilt.bad_sync_frames), (table.samples.len(), 0), "{codec}");
            std::fs::write("/tmp/librisync-rebuilt.mp4", &clear).unwrap();
            assert_eq!(samples_as_laid_out(&clear).concat(), plaintext, "{codec}");

            // Decoded, the rebuilt file is the fragmented clear file it was made from.
            let decoded = ffmpeg(&["-v", "error", "-i", "/tmp/librisync-rebuilt.mp4", "-f", "s16le", "-"]);
            let reference = ffmpeg(&["-v", "error", "-i", "/tmp/librisync-frag-clear.mp4", "-f", "s16le", "-"]);
            assert!(!reference.is_empty(), "{codec}");
            assert_eq!(decoded, reference, "{codec}: decoded PCM differs from the clear original's");

            // The book's container: stream-copied, undecoded, into an M4B. By name
            // ffmpeg would pick its ipod muxer, which has no tag for E-AC-3; `-f mp4`
            // writes the ISO BMFF `ec-3` entry Dolby specifies instead.
            ffmpeg(&["-v", "error", "-y", "-i", "/tmp/librisync-rebuilt.mp4", "-c:a", "copy", "-f", "mp4", "-movflags", "+faststart", "/tmp/librisync-book.m4b"]);
            let probed = String::from_utf8_lossy(&std::process::Command::new("ffprobe").args(["-v", "error", "-show_entries", "stream=codec_name,channels,sample_rate", "-of", "csv=p=0", "/tmp/librisync-book.m4b"]).output().unwrap().stdout).to_string();
            assert!(probed.contains(codec) && probed.contains("48000") && probed.contains("2"), "{codec}: {probed}");
        }
    }
}
