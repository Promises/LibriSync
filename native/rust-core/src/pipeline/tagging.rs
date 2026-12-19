//! Making sure an audio file carries the current identity tags (`crate::tags`), without
//! touching its audio, and without ever leaving it half-changed.
//!
//! - M4B/M4A: [`tags::rewrite_m4b`] writes a retagged copy (layout kept: a faststart file
//!   stays faststart) and renames it over the original.
//! - MP3: the tags sit before the audio, so the file is stream-copied (never re-encoded)
//!   with the new tags into a temp file beside it, checked — same duration, new tags —
//!   and renamed over the original.
//!
//! Either way the original is only replaced by a complete, checked file, and not at all if
//! it changed in the meantime (a download replaced it). A file that already carries the
//! current tags is only read.

use std::path::Path;
use std::time::SystemTime;

use tokio::process::Command;

use super::{BookMeta, MediaTools};
use crate::tags::{self, ExtraTag, IdentityTags};

/// What [`ensure_tagged`] found or did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tagged {
    Updated,
    /// Already carried the current tags.
    Current,
    /// A format that isn't tagged (Ogg, FLAC, …).
    Skipped,
}

/// Bring `path` up to the current identity tags for `meta`. Errors leave the file as it
/// was.
pub async fn ensure_tagged(tools: &MediaTools, path: &Path, meta: &BookMeta, identity: &IdentityTags) -> Result<Tagged, String> {
    ensure_tagged_with(tools, path, meta, identity, &[]).await
}

/// [`ensure_tagged`], also setting `m4b_extra` in an M4B/M4A (the book tags ffmpeg can't
/// write, for a file the pipeline has just produced). With extras the file is always
/// rewritten; MP3s ignore them (ffmpeg wrote their equivalents as ID3 frames).
pub(crate) async fn ensure_tagged_with(
    tools: &MediaTools,
    path: &Path,
    meta: &BookMeta,
    identity: &IdentityTags,
    m4b_extra: &[ExtraTag],
) -> Result<Tagged, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let is_mp4 = matches!(ext.as_str(), "m4b" | "m4a");
    if !is_mp4 && ext != "mp3" {
        return Ok(Tagged::Skipped);
    }
    let extra = if is_mp4 { m4b_extra.to_vec() } else { Vec::new() };
    let (probe, wanted) = (path.to_path_buf(), identity.clone());
    let current = tokio::task::spawn_blocking(move || {
        let mut f = std::fs::File::open(&probe)?;
        Ok::<_, std::io::Error>(tags::is_current(&tags::read_identity(&mut f)?, &wanted))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    if current && extra.is_empty() {
        return Ok(Tagged::Current);
    }
    if is_mp4 {
        let (p, t) = (path.to_path_buf(), identity.clone());
        tokio::task::spawn_blocking(move || tags::rewrite_m4b_with(&p, &t, &extra, true))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
    } else {
        remux_mp3(tools, path, meta, identity).await?;
    }
    Ok(Tagged::Updated)
}

/// The keys an MP3 carries, matching what a new download writes (`args::mp3_common_tags`):
/// the identity keys, with the store ids as lowercase `asin`/`isbn` TXXX frames.
fn mp3_pairs(meta: &BookMeta, identity: &IdentityTags) -> Vec<(String, String)> {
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
    pairs
}

async fn remux_mp3(tools: &MediaTools, path: &Path, meta: &BookMeta, identity: &IdentityTags) -> Result<(), String> {
    let stamp = |p: &Path| -> Result<(u64, Option<SystemTime>), String> {
        let m = std::fs::metadata(p).map_err(|e| e.to_string())?;
        Ok((m.len(), m.modified().ok()))
    };
    let before = stamp(path)?;
    let original_secs = duration(tools, path).await?;

    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = path.with_file_name(format!(".{name}.librisync-retag"));
    let mut cmd = Command::new(&tools.ffmpeg);
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(path)
        .args(["-map", "0", "-c", "copy", "-map_metadata", "0", "-id3v2_version", "3"]);
    for (k, v) in mp3_pairs(meta, identity) {
        cmd.arg("-metadata").arg(format!("{k}={v}"));
    }
    cmd.args(["-f", "mp3"]).arg(&temp);

    let result = async {
        let out = cmd.output().await.map_err(|e| format!("ffmpeg: {e}"))?;
        if !out.status.success() {
            return Err(format!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        std::fs::File::open(&temp).and_then(|f| f.sync_all()).map_err(|e| e.to_string())?;
        let remuxed_secs = duration(tools, &temp).await?;
        if (remuxed_secs - original_secs).abs() > 1.0 {
            return Err(format!("the remuxed file is {remuxed_secs:.1} s long, the original {original_secs:.1} s"));
        }
        let found = tags::read_identity(&mut std::fs::File::open(&temp).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        if !tags::is_current(&found, identity) {
            return Err("the remuxed file doesn't carry the new tags".into());
        }
        if stamp(path)? != before {
            return Err("the file changed while it was being retagged".into());
        }
        std::fs::rename(&temp, path).map_err(|e| format!("replacing the file: {e}"))
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temp).await;
    }
    result
}

/// The file's duration in seconds, from ffprobe.
async fn duration(tools: &MediaTools, path: &Path) -> Result<f64, String> {
    let out = Command::new(&tools.ffprobe)
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .await
        .map_err(|e| format!("ffprobe: {e}"))?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("ffprobe gave no duration for {}", path.display()))
}
