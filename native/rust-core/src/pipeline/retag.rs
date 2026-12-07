//! Bringing a book that was downloaded earlier up to the current identity tags
//! (`crate::tags`) without downloading it again.
//!
//! Only the tags change. An M4B's `moov` is rewritten crash-safely: the new one is
//! appended and verified before the old one is retired, so the file is valid at every
//! moment and the audio never moves. An MP3's tags sit before its audio, so it is
//! remuxed (stream copy, no re-encode) to a temp file beside it, checked, and renamed
//! over the original: the swap is atomic. A file that already carries the current tags
//! is only read.

use std::path::{Path, PathBuf};

use serde::Serialize;
use tokio::process::Command;

use super::{sidecars, BookMeta, MediaTools};
use crate::tags::{self, IdentityTags, Placement};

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
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if !matches!(ext.as_str(), "m4b" | "m4a" | "mp3") {
            report.skipped += 1;
            continue;
        }
        let (probe_path, probe_tags) = (path.clone(), identity.clone());
        let current = tokio::task::spawn_blocking(move || {
            let mut f = std::fs::File::open(&probe_path)?;
            Ok::<_, std::io::Error>(tags::is_current(&tags::read_identity(&mut f)?, &probe_tags))
        })
        .await;
        match current {
            Ok(Ok(true)) => {
                report.current += 1;
                continue;
            }
            Ok(Ok(false)) => {}
            Ok(Err(e)) => {
                report.failed.push(format!("{name}: {e}"));
                continue;
            }
            Err(e) => {
                report.failed.push(format!("{name}: {e}"));
                continue;
            }
        }
        let result = if ext == "mp3" {
            remux_mp3(tools, &path, meta, &identity).await
        } else {
            let (p, t) = (path.clone(), identity.clone());
            tokio::task::spawn_blocking(move || tags::write_m4b(&p, &t, Placement::CrashSafe, true))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map(|_| ()).map_err(|e| e.to_string()))
        };
        match result {
            Ok(()) => report.updated += 1,
            Err(e) => report.failed.push(format!("{name}: {e}")),
        }
    }
    report
}

async fn list_audio(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut entries = tokio::fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Our own temp files (a remux in progress, or one an interruption left behind).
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
    tokio::fs::rename(&temp, &path).await?;
    Ok(true)
}

/// Stream-copy an MP3 with its tags plus ours into a temp file, check it, and rename it
/// over the original. The keys match what a new download writes (`args::mp3_common_tags`).
async fn remux_mp3(tools: &MediaTools, path: &Path, meta: &BookMeta, identity: &IdentityTags) -> Result<(), String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = path.with_file_name(format!(".{name}.librisync-retag.mp3"));
    let mut cmd = Command::new(&tools.ffmpeg);
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(path)
        .args(["-map", "0", "-c", "copy", "-map_metadata", "0", "-id3v2_version", "3"]);
    let mut pairs: Vec<(String, String)> = identity
        .pairs()
        .into_iter()
        .filter(|(k, _)| !matches!(*k, "ASIN" | "ISBN"))
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    if let Some(asin) = meta.asin.as_ref().filter(|a| !a.trim().is_empty()) {
        pairs.push(("asin".into(), asin.clone()));
    }
    if let Some(isbn) = meta.isbn.as_ref().filter(|i| !i.trim().is_empty()) {
        pairs.push(("isbn".into(), isbn.clone()));
    }
    for (k, v) in &pairs {
        cmd.arg("-metadata").arg(format!("{k}={v}"));
    }
    cmd.args(["-f", "mp3"]).arg(&temp);

    let out = cmd.output().await.map_err(|e| format!("ffmpeg: {e}"))?;
    let check = || -> Result<(), String> {
        if !out.status.success() {
            return Err(format!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        let original = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        let remuxed = std::fs::metadata(&temp).map_err(|e| e.to_string())?.len();
        // Same audio, different tags: the size can only move by about the tags' size.
        if remuxed + 1024 * 1024 < original / 2 {
            return Err(format!("the remuxed file is too small ({remuxed} of {original} bytes)"));
        }
        let found = tags::read_identity(&mut std::fs::File::open(&temp).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        if !tags::is_current(&found, identity) {
            return Err("the remuxed file doesn't carry the new tags".into());
        }
        Ok(())
    };
    if let Err(e) = check() {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(e);
    }
    tokio::fs::rename(&temp, path).await.map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        format!("replacing the file: {e}")
    })
}
