//! A stored (uncompressed) ZIP of files on disk, streamed without holding the archive
//! in memory.
//!
//! Audio doesn't compress, and storing keeps the archive's layout a pure function of
//! the file names and sizes, so its length is known before the first byte (the phone
//! shows real progress) and any byte range of it can be produced on its own (resumable
//! downloads).
//!
//! Every local header carries the entry's CRC-32 and sizes: no data descriptors. Java's
//! `ZipInputStream`, which the Android app extracts with, refuses a stored entry that
//! defers them. So a file's CRC is computed (and cached) just before its header is
//! sent. ZIP64 records are added only when a size or offset needs them.

use std::collections::HashMap;
use std::io::{self, Read, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use axum::body::{Body, Bytes};
use chrono::{DateTime, Datelike, Timelike, Utc};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

const LIMIT32: u64 = 0xFFFF_FFFF;
const LIMIT16: usize = 0xFFFF;
const CHUNK: usize = 64 * 1024;
/// Unix regular file, rw-r--r--.
const EXTERNAL_ATTRS: u32 = 0o100644 << 16;
const MADE_BY_UNIX: u16 = 3 << 8;

#[derive(Debug, Clone)]
pub struct ZipEntry {
    /// The name inside the archive.
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub mtime: SystemTime,
}

/// Where every record of the archive sits.
#[derive(Debug)]
pub struct ZipLayout {
    entries: Vec<ZipEntry>,
    header_offsets: Vec<u64>,
    cd_offset: u64,
    cd_len: u64,
    total: u64,
}

fn local_header_len(e: &ZipEntry) -> u64 {
    30 + e.name.len() as u64 + if e.size >= LIMIT32 { 20 } else { 0 }
}

fn zip64_central_extra_len(size: u64, offset: u64) -> u64 {
    let fields = if size >= LIMIT32 { 2 } else { 0 } + u64::from(offset >= LIMIT32);
    if fields == 0 {
        0
    } else {
        4 + 8 * fields
    }
}

fn central_entry_len(e: &ZipEntry, offset: u64) -> u64 {
    46 + e.name.len() as u64 + zip64_central_extra_len(e.size, offset)
}

fn needs_zip64_end(count: usize, cd_offset: u64, cd_len: u64) -> bool {
    count >= LIMIT16 || cd_offset >= LIMIT32 || cd_len >= LIMIT32
}

impl ZipLayout {
    pub fn new(entries: Vec<ZipEntry>) -> Self {
        let mut header_offsets = Vec::with_capacity(entries.len());
        let mut pos = 0u64;
        for e in &entries {
            header_offsets.push(pos);
            pos += local_header_len(e) + e.size;
        }
        let cd_offset = pos;
        let cd_len: u64 = entries.iter().zip(&header_offsets).map(|(e, o)| central_entry_len(e, *o)).sum();
        let end_len = 22 + if needs_zip64_end(entries.len(), cd_offset, cd_len) { 56 + 20 } else { 0 };
        Self { total: cd_offset + cd_len + end_len, entries, header_offsets, cd_offset, cd_len }
    }

    /// The archive's exact length in bytes.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Changes whenever a name, size or modification time does (and only then).
    pub fn etag(&self) -> String {
        let mut h = Sha256::new();
        for e in &self.entries {
            h.update(e.name.as_bytes());
            h.update([0]);
            h.update(e.size.to_le_bytes());
            h.update(nanos(e.mtime).to_le_bytes());
        }
        format!("\"z-{}\"", &hex::encode(h.finalize())[..20])
    }

    pub fn last_modified(&self) -> SystemTime {
        self.entries.iter().map(|e| e.mtime).max().unwrap_or(SystemTime::UNIX_EPOCH)
    }

    /// Stream bytes `start .. start + len` of the archive.
    pub fn stream(self: Arc<Self>, start: u64, len: u64) -> Body {
        let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(4);
        tokio::spawn(async move {
            if let Err(e) = self.write_range(start, start + len, &tx).await {
                if e.kind() != io::ErrorKind::BrokenPipe {
                    tracing::warn!("Archive stream stopped: {e}");
                }
                // Ends the response early, so the client sees a short body, not a
                // complete-looking corrupt archive.
                let _ = tx.send(Err(e)).await;
            }
        });
        Body::from_stream(ReceiverStream::new(rx))
    }

    async fn write_range(&self, start: u64, end: u64, tx: &mpsc::Sender<io::Result<Bytes>>) -> io::Result<()> {
        let mut crcs: Vec<Option<u32>> = vec![None; self.entries.len()];
        for (i, e) in self.entries.iter().enumerate() {
            let h0 = self.header_offsets[i];
            let d0 = h0 + local_header_len(e);
            let d1 = d0 + e.size;
            if d1 <= start {
                continue;
            }
            if h0 >= end {
                return Ok(());
            }
            if d0 > start {
                let crc = crc_for(e, &mut crcs[i]).await?;
                send_slice(tx, &local_header(e, crc), h0, start, end).await?;
            }
            if d1 > start && d0 < end && e.size > 0 {
                let from = start.saturating_sub(d0);
                let to = (end - d0).min(e.size);
                send_file(tx, e, from, to - from).await?;
            }
        }
        if end > self.cd_offset {
            for (i, e) in self.entries.iter().enumerate() {
                crc_for(e, &mut crcs[i]).await?;
            }
            let crcs: Vec<u32> = crcs.into_iter().map(Option::unwrap_or_default).collect();
            send_slice(tx, &self.central_directory(&crcs), self.cd_offset, start, end).await?;
        }
        Ok(())
    }

    /// The central directory and end records.
    fn central_directory(&self, crcs: &[u32]) -> Vec<u8> {
        let mut out = Vec::with_capacity((self.total - self.cd_offset) as usize);
        for ((e, offset), crc) in self.entries.iter().zip(&self.header_offsets).zip(crcs) {
            let big = e.size >= LIMIT32;
            let far = *offset >= LIMIT32;
            let zip64 = big || far;
            let (time, date) = dos_time(e.mtime);
            put32(&mut out, 0x0201_4b50);
            put16(&mut out, MADE_BY_UNIX | if zip64 { 45 } else { 20 });
            put16(&mut out, if zip64 { 45 } else { 20 });
            put16(&mut out, flags(&e.name));
            put16(&mut out, 0); // stored
            put16(&mut out, time);
            put16(&mut out, date);
            put32(&mut out, *crc);
            put32(&mut out, if big { LIMIT32 as u32 } else { e.size as u32 });
            put32(&mut out, if big { LIMIT32 as u32 } else { e.size as u32 });
            put16(&mut out, e.name.len() as u16);
            put16(&mut out, zip64_central_extra_len(e.size, *offset) as u16);
            put16(&mut out, 0); // comment
            put16(&mut out, 0); // disk
            put16(&mut out, 0); // internal attributes
            put32(&mut out, EXTERNAL_ATTRS);
            put32(&mut out, if far { LIMIT32 as u32 } else { *offset as u32 });
            out.extend_from_slice(e.name.as_bytes());
            if zip64 {
                put16(&mut out, 0x0001);
                put16(&mut out, (zip64_central_extra_len(e.size, *offset) - 4) as u16);
                if big {
                    put64(&mut out, e.size);
                    put64(&mut out, e.size);
                }
                if far {
                    put64(&mut out, *offset);
                }
            }
        }
        let count = self.entries.len();
        if needs_zip64_end(count, self.cd_offset, self.cd_len) {
            let record_at = self.cd_offset + self.cd_len;
            put32(&mut out, 0x0606_4b50);
            put64(&mut out, 44);
            put16(&mut out, MADE_BY_UNIX | 45);
            put16(&mut out, 45);
            put32(&mut out, 0);
            put32(&mut out, 0);
            put64(&mut out, count as u64);
            put64(&mut out, count as u64);
            put64(&mut out, self.cd_len);
            put64(&mut out, self.cd_offset);
            put32(&mut out, 0x0706_4b50);
            put32(&mut out, 0);
            put64(&mut out, record_at);
            put32(&mut out, 1);
        }
        put32(&mut out, 0x0605_4b50);
        put16(&mut out, 0);
        put16(&mut out, 0);
        put16(&mut out, count.min(LIMIT16) as u16);
        put16(&mut out, count.min(LIMIT16) as u16);
        put32(&mut out, self.cd_len.min(LIMIT32) as u32);
        put32(&mut out, self.cd_offset.min(LIMIT32) as u32);
        put16(&mut out, 0);
        out
    }
}

fn local_header(e: &ZipEntry, crc: u32) -> Vec<u8> {
    let big = e.size >= LIMIT32;
    let (time, date) = dos_time(e.mtime);
    let mut out = Vec::with_capacity(local_header_len(e) as usize);
    put32(&mut out, 0x0403_4b50);
    put16(&mut out, if big { 45 } else { 20 });
    put16(&mut out, flags(&e.name));
    put16(&mut out, 0); // stored
    put16(&mut out, time);
    put16(&mut out, date);
    put32(&mut out, crc);
    put32(&mut out, if big { LIMIT32 as u32 } else { e.size as u32 });
    put32(&mut out, if big { LIMIT32 as u32 } else { e.size as u32 });
    put16(&mut out, e.name.len() as u16);
    put16(&mut out, if big { 20 } else { 0 });
    out.extend_from_slice(e.name.as_bytes());
    if big {
        put16(&mut out, 0x0001);
        put16(&mut out, 16);
        put64(&mut out, e.size);
        put64(&mut out, e.size);
    }
    out
}

/// Bit 11: the name is UTF-8 (chapter titles often aren't ASCII).
fn flags(name: &str) -> u16 {
    if name.is_ascii() {
        0
    } else {
        0x0800
    }
}

fn put16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn nanos(t: SystemTime) -> u128 {
    t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

/// MS-DOS time and date (UTC, 2-second resolution, 1980 at the earliest).
fn dos_time(t: SystemTime) -> (u16, u16) {
    let dt: DateTime<Utc> = t.into();
    if dt.year() < 1980 {
        return (0, (1 << 5) | 1);
    }
    let time = (dt.hour() << 11) | (dt.minute() << 5) | (dt.second() / 2);
    let date = (((dt.year() - 1980) as u32 & 0x7F) << 9) | (dt.month() << 5) | dt.day();
    (time as u16, date as u16)
}

/// Send the part of `bytes` (which sit at archive offset `at`) inside `start..end`.
async fn send_slice(tx: &mpsc::Sender<io::Result<Bytes>>, bytes: &[u8], at: u64, start: u64, end: u64) -> io::Result<()> {
    let from = start.saturating_sub(at).min(bytes.len() as u64) as usize;
    let to = (end.saturating_sub(at)).min(bytes.len() as u64) as usize;
    if from < to {
        send(tx, Bytes::copy_from_slice(&bytes[from..to])).await?;
    }
    Ok(())
}

async fn send(tx: &mpsc::Sender<io::Result<Bytes>>, b: Bytes) -> io::Result<()> {
    tx.send(Ok(b)).await.map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client went away"))
}

fn changed(e: &ZipEntry) -> io::Error {
    io::Error::other(format!("{} changed while it was being sent", e.name))
}

fn unchanged(e: &ZipEntry, meta: &std::fs::Metadata) -> bool {
    meta.len() == e.size && meta.modified().ok() == Some(e.mtime)
}

/// Stream `len` bytes of the entry's file from `from`, checking it is still the file
/// the layout was computed for.
async fn send_file(tx: &mpsc::Sender<io::Result<Bytes>>, e: &ZipEntry, from: u64, len: u64) -> io::Result<()> {
    let mut file = tokio::fs::File::open(&e.path).await?;
    if !unchanged(e, &file.metadata().await?) {
        return Err(changed(e));
    }
    file.seek(SeekFrom::Start(from)).await?;
    let mut left = len;
    while left > 0 {
        let mut buf = vec![0u8; CHUNK.min(left as usize)];
        let n = file.read(&mut buf).await?;
        if n == 0 {
            return Err(changed(e));
        }
        buf.truncate(n);
        left -= n as u64;
        send(tx, Bytes::from(buf)).await?;
    }
    Ok(())
}

type CrcCache = Mutex<HashMap<PathBuf, (u64, SystemTime, u32)>>;

/// CRC-32s by path, valid while size and modification time are unchanged. Bounded: a
/// big library's worth of chapter files is ~100 bytes each, and a miss only costs a
/// re-read.
fn crc_cache() -> &'static CrcCache {
    static CACHE: OnceLock<CrcCache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}
const CRC_CACHE_MAX: usize = 50_000;

async fn crc_for(e: &ZipEntry, slot: &mut Option<u32>) -> io::Result<u32> {
    if let Some(c) = *slot {
        return Ok(c);
    }
    let cached = crc_cache()
        .lock()
        .ok()
        .and_then(|c| c.get(&e.path).copied())
        .filter(|(size, mtime, _)| *size == e.size && *mtime == e.mtime)
        .map(|(_, _, crc)| crc);
    let crc = match cached {
        Some(c) => c,
        None => {
            let entry = e.clone();
            let crc = tokio::task::spawn_blocking(move || file_crc(&entry))
                .await
                .map_err(|err| io::Error::other(format!("CRC task failed: {err}")))??;
            if let Ok(mut c) = crc_cache().lock() {
                if c.len() >= CRC_CACHE_MAX {
                    c.clear();
                }
                c.insert(e.path.clone(), (e.size, e.mtime, crc));
            }
            crc
        }
    };
    *slot = Some(crc);
    Ok(crc)
}

fn file_crc(e: &ZipEntry) -> io::Result<u32> {
    let mut file = std::fs::File::open(&e.path)?;
    if !unchanged(e, &file.metadata()?) {
        return Err(changed(e));
    }
    let mut hasher = crc32fast::Hasher::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
    if total != e.size || !unchanged(e, &file.metadata()?) {
        return Err(changed(e));
    }
    Ok(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use std::io::Cursor;

    fn entry(dir: &std::path::Path, name: &str, content: &[u8]) -> ZipEntry {
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        ZipEntry { name: name.into(), path, size: meta.len(), mtime: meta.modified().unwrap() }
    }

    async fn collect(body: Body) -> Vec<u8> {
        body.collect().await.unwrap().to_bytes().to_vec()
    }

    #[tokio::test]
    async fn a_stored_archive_unzips_and_any_range_matches_the_whole() {
        let dir = tempfile::tempdir().unwrap();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let entries = vec![
            entry(dir.path(), "01 - Opening.mp3", &big),
            entry(dir.path(), "02 - Kapittel ø.mp3", b"second"),
            entry(dir.path(), "empty.mp3", b""),
            entry(dir.path(), "cover.jpg", b"\xff\xd8jpeg"),
        ];
        let layout = Arc::new(ZipLayout::new(entries));
        let whole = collect(layout.clone().stream(0, layout.total())).await;
        assert_eq!(whole.len() as u64, layout.total(), "Content-Length is exact");

        let mut zip = zip::ZipArchive::new(Cursor::new(whole.clone())).unwrap();
        assert_eq!(zip.len(), 4);
        let mut names = Vec::new();
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).unwrap();
            assert_eq!(f.compression(), zip::CompressionMethod::Stored);
            let mut data = Vec::new();
            f.read_to_end(&mut data).unwrap(); // checks the CRC
            names.push((f.name().unwrap().to_string(), data.len()));
        }
        assert_eq!(names[0], ("01 - Opening.mp3".to_string(), 200_000));
        assert_eq!(names[1], ("02 - Kapittel ø.mp3".to_string(), 6));

        // The streaming reader (what Java's ZipInputStream does) needs sizes and CRC
        // in the local headers.
        let mut cursor = Cursor::new(whole.clone());
        let mut seen = 0;
        while let Some(mut f) = zip::read::read_zipfile_from_stream(&mut cursor).unwrap() {
            let mut data = Vec::new();
            f.read_to_end(&mut data).unwrap();
            seen += 1;
        }
        assert_eq!(seen, 4);

        for (start, end) in [(0, 10), (5, 200_100), (200_000, layout.total()), (layout.total() - 30, layout.total())] {
            let part = collect(layout.clone().stream(start, end - start)).await;
            assert_eq!(part, whole[start as usize..end as usize], "{start}..{end}");
        }
    }

    #[test]
    fn sizes_and_offsets_past_4_gib_get_zip64_records() {
        let e = |name: &str, size: u64| ZipEntry { name: name.into(), path: PathBuf::new(), size, mtime: SystemTime::UNIX_EPOCH };
        let small = ZipLayout::new(vec![e("a", 10)]);
        assert_eq!(small.total(), 30 + 1 + 10 + 46 + 1 + 22);
        let big = ZipLayout::new(vec![e("a", 5 << 30), e("b", 1)]);
        // a: zip64 local extra; b: offset past 4 GiB in the central entry; zip64 end.
        let expected = (30 + 1 + 20 + (5 << 30)) + (30 + 1 + 1) + (46 + 1 + 20) + (46 + 1 + 12) + 22 + 76;
        assert_eq!(big.total(), expected);
        let cd = big.central_directory(&[0, 0]);
        assert_eq!(cd.len() as u64, big.total() - big.cd_offset);
    }

    #[test]
    fn dos_times() {
        assert_eq!(dos_time(SystemTime::UNIX_EPOCH), (0, 33));
        let t: SystemTime = "2026-11-29T10:24:30Z".parse::<DateTime<Utc>>().unwrap().into();
        let (time, date) = dos_time(t);
        assert_eq!(time, (10 << 11) | (24 << 5) | 15);
        assert_eq!(date, (46 << 9) | (11 << 5) | 29);
    }
}
