//! Bringing a book that was downloaded earlier up to the current identity tags
//! (`crate::tags`) without downloading it again.
//!
//! Each audio file goes through `tagging::ensure_tagged`: only its tags change (an M4B
//! by a checked copy that keeps its layout, an MP3 by a checked stream-copy remux), the
//! original is replaced atomically and only by a complete file, and not at all if it
//! changed meanwhile. A file that already carries the current tags is only read.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::tagging::{ensure_tagged, Tagged};
use super::{sidecars, BookMeta, MediaTools};

/// What [`retag_book`] did, file by file.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct RetagReport {
    /// Audio files whose tags were updated.
    pub updated: usize,
    /// Audio files that already had the current tags.
    pub current: usize,
    /// Audio files in a format that isn't retagged (Ogg, FLAC, …).
    pub skipped: usize,
    /// Files that couldn't be updated, with why. They are left as they were.
    pub failed: Vec<String>,
    /// Whether `metadata.opf` was (re)written.
    pub sidecar_written: bool,
}

/// Retag every audio file directly in `dir` (the book's folder) for `meta`, and rewrite
/// its `metadata.opf` when `write_sidecars` (only if it would change). A book whose
/// store isn't known (`meta.source`) is left alone.
pub async fn retag_book(tools: &MediaTools, dir: &Path, meta: &BookMeta, write_sidecars: bool) -> RetagReport {
    let mut report = RetagReport::default();
    let Some(identity) = meta.identity() else { return report };
    sweep_leftovers(dir).await;

    if write_sidecars {
        match write_opf(dir, meta).await {
            Ok(written) => report.sidecar_written = written,
            Err(e) => report.failed.push(format!("metadata.opf: {e}")),
        }
    }

    let mut files = match list_audio(dir).await {
        Ok(files) => files,
        Err(e) => {
            report.failed.push(format!("{}: {e}", dir.display()));
            return report;
        }
    };
    files.sort();
    for path in files {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match ensure_tagged(tools, &path, meta, &identity).await {
            Ok(Tagged::Updated) => report.updated += 1,
            Ok(Tagged::Current) => report.current += 1,
            Ok(Tagged::Skipped) => report.skipped += 1,
            Err(e) => report.failed.push(format!("{name}: {e}")),
        }
    }
    report
}

/// Remove temp copies an interrupted retag left behind (`.<name>.librisync-retag`): each is
/// as large as the book, and nothing else would ever delete it. Callers don't run a retag
/// and a download in the same folder at once (the server skips books in the queue).
async fn sweep_leftovers(dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else { return };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') && name.ends_with(".librisync-retag") {
            match tokio::fs::remove_file(entry.path()).await {
                Ok(()) => log::info!("retag: removed a leftover temp file {}", entry.path().display()),
                Err(e) => log::warn!("retag: couldn't remove {}: {e}", entry.path().display()),
            }
        }
    }
}

async fn list_audio(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut entries = tokio::fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Our own temp files (a retag in progress, or one an interruption left behind).
        if name.starts_with('.') || !entry.file_type().await?.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()).is_some_and(|e| super::fsutil::AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str())) {
            out.push(path);
        }
    }
    Ok(out)
}

/// Write `metadata.opf` if it would change. Written to a temp file and renamed, so a
/// reader never sees half a file.
async fn write_opf(dir: &Path, meta: &BookMeta) -> std::io::Result<bool> {
    let path = dir.join("metadata.opf");
    let contents = sidecars::opf(meta);
    if tokio::fs::read_to_string(&path).await.ok().as_deref() == Some(contents.as_str()) {
        return Ok(false);
    }
    let temp = dir.join(".metadata.opf.librisync-retag");
    tokio::fs::write(&temp, contents.as_bytes()).await?;
    tokio::fs::File::open(&temp).await?.sync_all().await?;
    tokio::fs::rename(&temp, &path).await?;
    Ok(true)
}
