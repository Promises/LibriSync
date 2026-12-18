//! Download pipeline for hosts that run the system `ffmpeg` (LibriSync Server,
//! <https://github.com/Promises/librisync-server>; later the iOS port and, potentially,
//! the Android app).
//!
//! Executes one provider [`DownloadPlan`] end to end: resumable download of every part,
//! AAXC/AAX decryption, ZIP extraction, joining per-track parts, full-decode validation,
//! output as one chaptered M4B or one MP3 per chapter, tags and cover, and Audiobookshelf
//! sidecar files. It is deliberately stateless — no database access. The caller owns
//! queueing, retries, licence pacing and recording the result.
//!
//! Port of the Android engine in
//! `modules/expo-rust-bridge/android/.../DownloadOrchestrator.kt` (`enqueuePlan`,
//! `triggerConversion`, `triggerPlainAudioCopy`, `joinParts`, `encodeChaptersToMp3`).
//!
//! Layout:
//! - `exec` — stage sequencing per plan shape (the orchestrator port)
//! - `download` — resumable, verified HTTP download of one part
//! - `tools` — `ffmpeg`/`ffprobe` capability check, probing, cancellable runner
//! - `args` — tag sets and ffmpeg argument vectors
//! - `chapters` — FFMETADATA chapter file, concat list, `NN - Title.mp3` names
//! - `extract` — ZIP extraction
//! - `sidecars` — cover download, `desc.txt`, `reader.txt`, `metadata.opf`
//! - `sniff` — rejects a downloaded part that is an error page rather than media
//! - `supplement` — the book's PDF supplement (Audible's companion PDF), opt-in
//! - `fsutil` — free space, error classification, sanitising, atomic placement
//! - `progress` — throttled progress reporting
//!
//! Logging goes through the `log` facade (`pipeline:` prefix); the host installs the
//! logger.

mod args;
mod chapters;
pub(crate) mod download;
mod exec;
mod extract;
mod fsutil;
mod progress;
mod retag;
mod sidecars;
mod sniff;
mod supplement;
mod tagging;
mod tools;

pub use retag::{retag_book, RetagReport};
pub use tagging::{ensure_tagged, Tagged};

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::providers::{DownloadPlan, PlanSupplement};

/// Prefix of the pipeline's own files in the work dir (kept apart from part files).
pub(crate) const WORK_PREFIX: &str = "librisync.";

/// Book metadata used for tags, sidecars and file names. Built by the caller from the
/// core DB; every field except `product_id` and `title` is optional.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BookMeta {
    /// `Books.audible_product_id` (ASIN, `chirp_<id>`, ISBN).
    pub product_id: String,
    /// `Books.source`: the store the book came from. With it, every output carries the
    /// identity tags (`crate::tags`) and the OPF names the store.
    #[serde(default)]
    pub source: Option<String>,
    /// Book title (`title` and `album` tags, OPF `dc:title`).
    pub title: String,
    /// Appended to the M4B `comment` tag as Android did.
    pub subtitle: Option<String>,
    /// `artist`/`album_artist` tags (joined with ", "), OPF creators with role `aut`.
    pub authors: Vec<String>,
    /// `composer` tag, `reader.txt`, OPF creators with role `nrt`.
    pub narrators: Vec<String>,
    /// Series name (`show` in M4B, `series` in MP3, `calibre:series` in OPF).
    pub series: Option<String>,
    /// As the store gives it ("1", "2.5"), never reformatted as a float.
    pub series_sequence: Option<String>,
    /// Publisher (MP3 `publisher` tag, OPF, the M4B's `PUBLISHER` freeform atom).
    pub publisher: Option<String>,
    /// The store's copyright line (`Books.copyright`, e.g. "&#169;2024 Author (P)2025
    /// Publisher"), written as the M4B `copyright` tag with "(P)" → "℗" and "&#169;" →
    /// "©". Only a fallback: a source file's own `cprt` wins (Libation 178b7ee1,
    /// `tags.Copyright ??= book.Copyright`) and is normalised the same way. Joined parts
    /// have their metadata dropped, so a join gets this line.
    #[serde(default)]
    pub copyright: Option<String>,
    /// `YYYY-MM-DD` or `YYYY`.
    pub release_date: Option<String>,
    /// Description (`description`/`comment` tags, `desc.txt`, OPF).
    pub description: Option<String>,
    /// Language name as the store gives it (OPF `dc:language`).
    pub language: Option<String>,
    /// Genres (`genre` tag joined with "; ", OPF `dc:subject`). Empty → "Audiobook".
    pub genres: Vec<String>,
    /// Audible ASIN (MP3 `asin` tag, OPF identifier).
    pub asin: Option<String>,
    /// ISBN (MP3 `isbn` tag, OPF identifier).
    pub isbn: Option<String>,
    /// Cover image URL. Downloaded with the caller's client, embedded and written as
    /// `cover.<jpg|png|webp>`; a failed download is logged and skipped.
    pub cover_url: Option<String>,
}

impl BookMeta {
    /// The identity tags for this book's files, when its store is known.
    pub fn identity(&self) -> Option<crate::tags::IdentityTags> {
        let source = self.source.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
        Some(crate::tags::IdentityTags {
            source: source.to_string(),
            id: self.product_id.clone(),
            asin: self.asin.clone(),
            isbn: self.isbn.clone(),
        })
    }
}

/// The user's output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    /// One chaptered `.m4b` (Audible/Chirp), or the store's own single file.
    M4b,
    /// One `NN - Chapter Title.mp3` per chapter.
    Mp3,
}

/// Everything [`run`] needs for one book.
#[derive(Debug, Clone)]
pub struct PipelineJob {
    pub plan: DownloadPlan,
    pub meta: BookMeta,
    pub format: OutputFormat,
    /// Scratch directory for this book, unique to the job and the same across its
    /// retries. Partial downloads left here by an earlier, interrupted run are resumed
    /// when the part file names match. Removed on success. Its name also marks the job's
    /// temp files in `dest_dir`, so a run only ever cleans up its own.
    pub work_dir: PathBuf,
    /// The finished book's folder (absolute). Created if missing. Audio files are written
    /// to a temp name inside it and renamed into place, so a crash never leaves a
    /// truncated file under the final name. **Must hold this one book only**: on
    /// success, earlier outputs (`{file_stem}.<audio>` and every `NN - *.mp3`) not
    /// rewritten by this run are deleted.
    pub dest_dir: PathBuf,
    /// File name (without extension) for single-file output, e.g. the sanitised title.
    pub file_stem: String,
    /// Write `cover.jpg`, `desc.txt`, `reader.txt` and `metadata.opf` into `dest_dir`.
    pub write_sidecars: bool,
    /// Whether to save the plan's PDF supplement beside the book. Off by default.
    pub supplement: SupplementOptions,
}

/// What a job does with the plan's PDF supplement ([`DownloadPlan::supplement`]).
/// The default fetches nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupplementOptions {
    /// Save the supplement as `<file_stem>.pdf` in `dest_dir` after the book is in
    /// place. A failure never fails the book ([`PipelineOutput::supplement`]).
    pub fetch: bool,
    /// Replace a PDF already there. Off, a valid one is kept and nothing is fetched.
    pub overwrite: bool,
}

/// What became of a book's PDF supplement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SupplementOutcome {
    /// The plan came from a granted licence that names no supplement: Audible saying the
    /// title has none (Libation writes it off as `LiberatedStatus.Error`). Also every
    /// plan of a store without supplements.
    NotOffered,
    /// The plan came from no licence at all (Audible's AAX fallback, which rescued the
    /// audio after the licence was refused), so nothing is known about a supplement.
    /// Not a "no": record nothing, and ask again with a licence later.
    NoLicence,
    /// The PDF is at `path`. `kept_existing`: a valid one was already there and the job
    /// didn't ask to overwrite it, so nothing was fetched.
    Saved { path: PathBuf, bytes: u64, kept_existing: bool },
    /// Not saved, and nothing was left behind (a PDF already there is untouched).
    /// `Expired` (the signed link was refused) and `Network`/`Http` (including the
    /// download's deadline) are worth a later try with a fresh link; `NotPdf` (the store
    /// answered with something that isn't a PDF, or one over the size cap) is not.
    Failed { kind: FailureKind, message: String },
}

/// Pipeline stages, reported through [`Progress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Downloading,
    Decrypting,
    Extracting,
    Joining,
    Validating,
    Encoding,
    Finalizing,
}

/// A progress report. Download progress is reported at most about once per second.
#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    pub stage: Stage,
    /// 1-based index of the part being downloaded (1 outside `Downloading`).
    pub part: usize,
    pub parts: usize,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
    pub bytes_per_sec: Option<u64>,
    /// 0..=1 within the current stage, when known.
    pub fraction: Option<f32>,
}

/// What a successful run produced.
#[derive(Debug, Clone, Serialize)]
pub struct PipelineOutput {
    pub dest_dir: PathBuf,
    /// Audio files written, in playback order.
    pub audio_files: Vec<PathBuf>,
    /// Sum of the audio files' sizes.
    pub total_bytes: u64,
    pub duration_ms: Option<u64>,
    pub chapter_count: usize,
    pub format: OutputFormat,
    /// The PDF supplement, when the job asked for it ([`SupplementOptions::fetch`]);
    /// `None` otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplement: Option<SupplementOutcome>,
}

/// Why a run failed. The caller decides retries from this, not from the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// Connection reset, timeout, DNS — retry later.
    Network,
    /// Unexpected HTTP status (other than the `Expired` ones).
    Http,
    /// A signed URL was refused (401/403/410) — the plan must be fetched again.
    Expired,
    /// Not enough free space (checked up front, and ENOSPC during writes).
    DiskFull,
    /// ffmpeg/ffprobe failed or is missing.
    Ffmpeg,
    /// The decoded audio failed validation (truncated or corrupt source).
    Validation,
    /// The plan itself is unusable (e.g. `join_parts` with a non-plain part), or a part
    /// it pointed at downloaded as text (an error page) rather than media: the store
    /// refused it, and the same plan would fetch the same refusal.
    InvalidPlan,
    /// Other local I/O failure.
    Io,
    /// A PDF supplement's body is not a PDF (an error page, a ZIP, nothing at all), or
    /// is over the size cap. The same link would serve the same thing: don't retry. Only
    /// [`SupplementOutcome::Failed`] carries it; it never fails a book.
    NotPdf,
    /// The cancellation token fired.
    Cancelled,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct PipelineError {
    pub kind: FailureKind,
    pub message: String,
}

impl PipelineError {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }

    /// Worth retrying the same book later without user action.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.kind,
            FailureKind::Network | FailureKind::Http | FailureKind::Expired | FailureKind::Validation
        )
    }
}

/// Locations of the `ffmpeg`/`ffprobe` binaries.
#[derive(Debug, Clone)]
pub struct MediaTools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl MediaTools {
    /// `FFMPEG_PATH` / `FFPROBE_PATH`, else `ffmpeg` / `ffprobe` on `PATH`.
    pub fn from_env() -> Self {
        Self::resolve_from_env()
    }

    /// Run `ffmpeg -version`; returns the version string (e.g. `7.1.1-1`, the token
    /// after "ffmpeg version"). Fails with [`FailureKind::Ffmpeg`] if either binary is
    /// missing or ffmpeg lacks what the pipeline needs: the `libmp3lame` and `aac`
    /// encoders, the mov demuxer's `audible_key`/`activation_bytes` options (FFmpeg ≥ 4.4)
    /// and the concat demuxer.
    pub async fn check(&self) -> Result<String, PipelineError> {
        self.run_check().await
    }
}

/// Progress callback. Called from the pipeline's task; must not block.
pub type ProgressFn = Arc<dyn Fn(Progress) + Send + Sync>;

/// Execute `job`. On success `work_dir` is removed; on failure or cancellation the
/// downloaded parts stay in it for the next attempt (temp outputs in `dest_dir` are
/// removed). `http` is used for every download (parts and cover) so the caller
/// controls timeouts and proxies; the plan's per-part headers are added per request.
pub async fn run(
    job: PipelineJob,
    tools: &MediaTools,
    http: &reqwest::Client,
    on_progress: ProgressFn,
    cancel: CancellationToken,
) -> Result<PipelineOutput, PipelineError> {
    exec::execute(job, tools, http, on_progress, cancel).await
}

/// Whether a valid PDF supplement (a file starting with `%PDF`) is already at
/// `<dest_dir>/<file_stem>.pdf`, `file_stem` sanitised exactly as [`save_supplement`]
/// does. A cheap local check: a caller that finds one needs no licence request.
pub async fn supplement_present(dest_dir: &std::path::Path, file_stem: &str) -> bool {
    supplement::present(dest_dir, file_stem).await
}

/// Save a book's PDF supplement into `dest_dir` (which must exist: it holds the book)
/// as `<file_stem>.pdf`, outside a pipeline run: for a book downloaded before its PDF
/// was wanted (Libation 870b596d). `supplement` comes from a fresh plan, e.g. Audible's
/// `{"supplement_only": true}` plan. Never panics or errors: every problem is a
/// [`SupplementOutcome::Failed`]. The body must start with `%PDF`; the download is
/// capped at 256 MB and 10 minutes (a timeout is a `Network` failure). Concurrent saves
/// into one folder use separate temp files.
pub async fn save_supplement(
    http: &reqwest::Client,
    supplement: &PlanSupplement,
    dest_dir: &std::path::Path,
    file_stem: &str,
    overwrite: bool,
    cancel: CancellationToken,
) -> SupplementOutcome {
    supplement::save_standalone(http, supplement, dest_dir, file_stem, overwrite, &cancel).await
}
