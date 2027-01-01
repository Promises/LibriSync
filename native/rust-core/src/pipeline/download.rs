//! Resumable single-file HTTP download.
//!
//! The core, [`fetch_resumable`], is shared by both download engines: the pipeline
//! (here, via [`fetch_part`]) and the Android app's `download::PersistentDownloadManager`.
//! A cancel is reported as [`FailureKind::Cancelled`], never as a finished download; the
//! final length is checked against `Content-Length` / `Content-Range`; a `200` answer to
//! a `Range` request restarts from zero instead of appending a second copy (Libation
//! 44cae690); stalled sockets time out; a `206` that delivers its whole range short of
//! the end is followed at once by a request for the next range (0debb98d); and dropped
//! connections and early EOFs reconnect with a new `Range`, with backoff, until
//! [`RetryPolicy::max_attempts`] consecutive attempts gain nothing (Libation e165d300,
//! 5503a9d7, 4cd78478, a606a552, 8cc9da4f). A response that announces no length is
//! accepted as complete only when nothing else states the size (`Fetch::expected_len`).
//! The engines differ only in their [`FetchSink`]: where the validator of a partial is
//! kept and where progress goes.
//!
//! Pipeline layout: bytes stream into `<target>.part`; only a verified-complete file is
//! renamed to `<target>`. A later run finds either the finished file (reused) or the
//! partial (resumed with `Range`).
//!
//! A partial is only resumed against the object it came from. When a download starts,
//! `<target>.part.meta` records the total length and the `ETag` / `Last-Modified` the
//! server sent; a resume sends `If-Range` with that validator, and the partial is
//! discarded if the server answers with the whole file, a different total length or a
//! different validator. A partial without its sidecar is never resumed.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE,
};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio_util::sync::CancellationToken;

use crate::providers::Headers;

use super::fsutil::io_error;
use super::progress::Reporter;
use super::tools::cancelled;
use super::{FailureKind, PipelineError};

/// Give up on a response whose headers or next chunk take longer than this.
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Consecutive failed attempts (no bytes gained) before giving up.
const MAX_ATTEMPTS: u32 = 5;
/// First retry delay; doubles per consecutive failure, capped at [`MAX_BACKOFF`].
const BASE_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const WRITE_BUFFER: usize = 256 * 1024;
/// The least a whole short `206` must deliver for the next range to be requested at once.
/// A server serving in blocks sends real blocks (megabytes); one that hands out a few
/// bytes per response is misbehaving, and following it without a pause would be a tight
/// request loop. Below this, it is a retry with the usual backoff.
const MIN_BLOCK: u64 = 64 * 1024;

/// Timing of [`fetch_resumable`]. Production uses [`RetryPolicy::default`]; tests
/// shorten it so a reconnect or a stall doesn't cost real seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RetryPolicy {
    /// Give up on a response whose headers or next chunk take longer than this.
    pub stall_timeout: Duration,
    /// Consecutive failed attempts (no bytes gained) before giving up.
    pub max_attempts: u32,
    /// First retry delay; doubles per consecutive failure, capped at `max_backoff`.
    pub base_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            stall_timeout: STALL_TIMEOUT,
            max_attempts: MAX_ATTEMPTS,
            base_backoff: BASE_BACKOFF,
            max_backoff: MAX_BACKOFF,
        }
    }
}

/// Where [`fetch_resumable`] keeps the record of which object a partial file holds, and
/// where it reports progress. Only `fetch_resumable` calls these.
pub(crate) trait FetchSink {
    /// Which object the non-empty partial at `partial` came from. `None` means unknown:
    /// the partial is discarded and the download starts over.
    async fn recall(&mut self, partial: &Path) -> Option<PartMeta>;
    /// Record the object a download from zero is about to write into `partial`. Called
    /// before its first byte lands.
    async fn remember(&mut self, partial: &Path, meta: &PartMeta) -> Result<(), PipelineError>;
    /// `partial` was emptied; forget what it held.
    async fn forget(&mut self, partial: &Path);
    /// `done` bytes are in `partial` (some may still be buffered) of `total`, if known.
    /// `force` marks the start and end of an attempt; anything else may be throttled.
    async fn progress(&mut self, done: u64, total: Option<u64>, rate: Option<u64>, force: bool);
}

/// The pipeline's sink: the validator lives in `<partial>.meta`, progress goes to the
/// job's [`Reporter`].
struct PipelineSink<'a> {
    reporter: &'a Reporter,
    part: usize,
}

impl FetchSink for PipelineSink<'_> {
    async fn recall(&mut self, partial: &Path) -> Option<PartMeta> {
        read_meta(partial).await
    }

    async fn remember(&mut self, partial: &Path, meta: &PartMeta) -> Result<(), PipelineError> {
        write_meta(partial, meta).await
    }

    async fn forget(&mut self, partial: &Path) {
        remove_meta(partial).await;
    }

    async fn progress(&mut self, done: u64, total: Option<u64>, rate: Option<u64>, force: bool) {
        self.reporter.download(self.part, done, total, rate, force);
    }
}

/// Where a part's bytes came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fetched {
    /// A complete file from an earlier run was found; nothing was downloaded.
    Reused,
    /// Downloaded (or finished resuming) in this run.
    Downloaded,
}

/// One part to fetch.
pub(crate) struct PartRequest<'a> {
    pub url: &'a str,
    pub headers: &'a Headers,
    /// Final path of the complete file.
    pub target: &'a Path,
    /// 1-based part number, for progress.
    pub part: usize,
    /// The size the plan states for this part ([`crate::providers::DownloadPart::Aaxc`]'s
    /// `content_size`), used only when the server announces no length.
    pub expected_len: Option<u64>,
}

/// The partial-download path for `target`.
pub(crate) fn partial_path(target: &Path) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    target.with_file_name(name)
}

/// The sidecar describing which object a partial download belongs to.
pub(crate) fn partial_meta_path(partial: &Path) -> PathBuf {
    let mut name = partial.file_name().unwrap_or_default().to_os_string();
    name.push(".meta");
    partial.with_file_name(name)
}

/// What the server said about the object when a download started (`<name>.part.meta`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PartMeta {
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_modified: Option<String>,
}

impl PartMeta {
    fn from_headers(headers: &HeaderMap, total: Option<u64>) -> Self {
        let text = |name| {
            headers
                .get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        PartMeta { total, etag: text(ETAG), last_modified: text(LAST_MODIFIED) }
    }

    /// The validator for `If-Range`: a strong ETag, else `Last-Modified`. A weak ETag
    /// may not be used there (RFC 9110 §13.1.5); the server would always send the
    /// whole file.
    pub(crate) fn if_range(&self) -> Option<&str> {
        self.etag
            .as_deref()
            .filter(|tag| !tag.starts_with("W/"))
            .or(self.last_modified.as_deref())
    }

    /// Whether `seen` (from a resumed response) describes the same object. Only values
    /// both sides know are compared; the ETag decides when both have one.
    pub(crate) fn same_object(&self, seen: &PartMeta) -> bool {
        if let (Some(a), Some(b)) = (self.total, seen.total) {
            if a != b {
                return false;
            }
        }
        let weak = |tag: &str| tag.trim_start_matches("W/").to_string();
        match (&self.etag, &seen.etag) {
            (Some(a), Some(b)) => weak(a) == weak(b),
            _ => match (&self.last_modified, &seen.last_modified) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            },
        }
    }
}

pub(crate) async fn read_meta(partial: &Path) -> Option<PartMeta> {
    let bytes = tokio::fs::read(partial_meta_path(partial)).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) async fn write_meta(partial: &Path, meta: &PartMeta) -> Result<(), PipelineError> {
    let path = partial_meta_path(partial);
    let json = serde_json::to_vec(meta).map_err(|e| {
        PipelineError::new(FailureKind::Io, format!("encoding {}: {e}", path.display()))
    })?;
    tokio::fs::write(&path, json)
        .await
        .map_err(|e| io_error(format_args!("writing {}", path.display()), e))
}

pub(crate) async fn remove_meta(partial: &Path) {
    let _ = tokio::fs::remove_file(partial_meta_path(partial)).await;
}

/// Outcome of one HTTP attempt.
enum Attempt {
    /// The partial holds the whole object, of this length.
    Complete(u64),
    /// A `206` delivered its whole range cleanly, at least [`MIN_BLOCK`] bytes of it, and
    /// stopped short of the object's end: a server that serves large files in blocks. Ask
    /// for the next range at once — no backoff, no warning (Libation 0debb98d: only a
    /// range that itself ended early is a failure).
    NextRange,
    /// Worth another try. `progressed` = the partial now holds more than it did before the
    /// attempt, so the failure counter resets.
    Retry { error: PipelineError, progressed: bool },
}

/// Parse `Content-Range: bytes <start>-<end>/<total|*>` (or `bytes */<total>` on 416).
/// Returns `(start, total)`; `start` is `None` for the unsatisfied form.
pub(crate) fn parse_content_range(value: &str) -> Option<(Option<u64>, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    let start = match range.trim() {
        "*" => None,
        r => Some(r.split_once('-')?.0.trim().parse().ok()?),
    };
    Some((start, total))
}

pub(crate) fn header_map<'h>(
    headers: impl IntoIterator<Item = (&'h String, &'h String)>,
) -> Result<HeaderMap, PipelineError> {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|e| {
            PipelineError::new(FailureKind::InvalidPlan, format!("bad header name {name:?}: {e}"))
        })?;
        let value = HeaderValue::from_str(value).map_err(|e| {
            PipelineError::new(FailureKind::InvalidPlan, format!("bad value for header {name}: {e}"))
        })?;
        map.insert(name, value);
    }
    Ok(map)
}

/// Classify a reqwest error. Everything that isn't a malformed request is transient.
/// The URL is stripped from the message: download links are signed, and this message
/// ends up in queue errors, history and webhooks.
pub(crate) fn network_error(e: reqwest::Error) -> PipelineError {
    let e = e.without_url();
    if e.is_builder() {
        PipelineError::new(FailureKind::InvalidPlan, format!("bad download URL: {e}"))
    } else {
        PipelineError::new(FailureKind::Network, format!("network error: {e}"))
    }
}

pub(crate) fn status_error(status: StatusCode) -> PipelineError {
    match status.as_u16() {
        401 | 403 | 410 => PipelineError::new(
            FailureKind::Expired,
            format!("the download link was refused (HTTP {status}); it has probably expired"),
        ),
        _ => PipelineError::new(FailureKind::Http, format!("download failed with HTTP {status}")),
    }
}

fn is_transient_status(status: StatusCode) -> bool {
    status.is_server_error()
        || status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
}

/// Download one part with resume, verification and in-run retries.
pub(crate) async fn fetch_part(
    http: &reqwest::Client,
    req: &PartRequest<'_>,
    reporter: &Reporter,
    cancel: &CancellationToken,
) -> Result<Fetched, PipelineError> {
    if let Ok(meta) = tokio::fs::metadata(req.target).await {
        if meta.is_file() {
            log::info!(
                "pipeline: reusing complete part {} ({} bytes)",
                req.target.display(),
                meta.len()
            );
            reporter.download(req.part, meta.len(), Some(meta.len()), None, true);
            return Ok(Fetched::Reused);
        }
    }
    let headers = header_map(req.headers)?;
    let partial = partial_path(req.target);
    let label = format!("pipeline: part {}", req.part);
    let fetch = Fetch {
        url: req.url,
        headers: &headers,
        partial: &partial,
        label: &label,
        expected_len: req.expected_len,
    };
    let mut sink = PipelineSink { reporter, part: req.part };
    fetch_resumable(http, &fetch, &mut sink, &RetryPolicy::default(), cancel).await?;
    tokio::fs::rename(&partial, req.target)
        .await
        .map_err(|e| io_error(format_args!("finishing {}", req.target.display()), e))?;
    remove_meta(&partial).await;
    Ok(Fetched::Downloaded)
}

/// One resumable download into `partial`.
pub(crate) struct Fetch<'a> {
    pub url: &'a str,
    pub headers: &'a HeaderMap,
    /// The file the bytes go into. A non-empty one is resumed if the sink can say which
    /// object it holds.
    pub partial: &'a Path,
    /// Prefix for log lines ("pipeline: part 2").
    pub label: &'a str,
    /// The object's size from elsewhere (an Audible licence's `content_size_in_bytes`).
    /// The server's own length always wins; this only stands in when the server gives
    /// none (a `200` without `Content-Length`, a `Content-Range` total of `*`). Then the
    /// download is complete only at exactly this size, instead of at whatever EOF.
    pub expected_len: Option<u64>,
}

/// Download `fetch.url` into `fetch.partial`, resuming what is there, reconnecting with a
/// new `Range` after a dropped connection, early EOF or short `206`, and verifying the
/// final length against what the server announced. Returns the complete file's length.
///
/// Gives up when `policy.max_attempts` consecutive attempts gain no bytes. A cancel
/// returns [`FailureKind::Cancelled`] with the partial flushed, so it can be resumed;
/// any other error leaves whatever verified-in-order bytes were received in place.
pub(crate) async fn fetch_resumable<S: FetchSink>(
    http: &reqwest::Client,
    fetch: &Fetch<'_>,
    sink: &mut S,
    policy: &RetryPolicy,
    cancel: &CancellationToken,
) -> Result<u64, PipelineError> {
    let mut failures = 0u32;
    loop {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        match attempt(http, fetch, sink, policy, cancel).await? {
            Attempt::Complete(len) => return Ok(len),
            Attempt::NextRange => {
                failures = 0;
                log::debug!("{}: range delivered; requesting the next one", fetch.label);
            }
            Attempt::Retry { error, progressed } => {
                failures = if progressed { 1 } else { failures + 1 };
                if failures >= policy.max_attempts.max(1) {
                    return Err(error);
                }
                let delay = policy
                    .base_backoff
                    .saturating_mul(1 << (failures - 1).min(8))
                    .min(policy.max_backoff);
                log::warn!(
                    "{}: attempt failed ({}); retrying in {delay:?}",
                    fetch.label,
                    error.message
                );
                tokio::select! {
                    _ = cancel.cancelled() => return Err(cancelled()),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
}

/// Empty a partial download and forget which object it belonged to.
async fn truncate<S: FetchSink>(sink: &mut S, path: &Path) -> Result<(), PipelineError> {
    sink.forget(path).await;
    File::create(path)
        .await
        .map(|_| ())
        .map_err(|e| io_error(format_args!("resetting {}", path.display()), e))
}

/// One request: send, interpret the status, stream the body onto the partial file.
/// `Err` is final (cancel, expired, disk full, bad plan); `Attempt::Retry` is not.
async fn attempt<S: FetchSink>(
    http: &reqwest::Client,
    fetch: &Fetch<'_>,
    sink: &mut S,
    policy: &RetryPolicy,
    cancel: &CancellationToken,
) -> Result<Attempt, PipelineError> {
    let label = fetch.label;
    let partial = fetch.partial;
    let mut offset = tokio::fs::metadata(partial).await.map(|m| m.len()).unwrap_or(0);
    let stored = if offset > 0 { sink.recall(partial).await } else { None };
    if offset > 0 && stored.is_none() {
        // Nothing says which object these bytes came from, so they can't be trusted.
        log::warn!("{label}: partial file has no record of its source; restarting");
        truncate(sink, partial).await?;
        offset = 0;
    }
    let mut request = http.get(fetch.url).headers(fetch.headers.clone());
    if offset > 0 {
        request = request.header(RANGE, format!("bytes={offset}-"));
        if let Some(validator) = stored.as_ref().and_then(PartMeta::if_range) {
            if let Ok(value) = HeaderValue::from_str(validator) {
                request = request.header(IF_RANGE, value);
            }
        }
    }
    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(cancelled()),
        r = tokio::time::timeout(policy.stall_timeout, request.send()) => r,
    };
    let response = match response {
        Err(_) => {
            return Ok(Attempt::Retry {
                error: PipelineError::new(FailureKind::Network, "no response from the server"),
                progressed: false,
            })
        }
        Ok(Err(e)) => {
            let error = network_error(e);
            if error.kind == FailureKind::InvalidPlan {
                return Err(error);
            }
            return Ok(Attempt::Retry { error, progressed: false });
        }
        Ok(Ok(r)) => r,
    };

    let status = response.status();
    let content_range = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range);

    // What this response says about the object, to compare with the stored record.
    let different_object = |total: Option<u64>| {
        let seen = PartMeta::from_headers(response.headers(), total);
        stored.as_ref().is_some_and(|stored| !stored.same_object(&seen))
    };

    // (write offset, expected total)
    let (start_at, total) = match status {
        StatusCode::PARTIAL_CONTENT if offset > 0 => match content_range {
            Some((Some(start), total)) if start == offset && different_object(total) => {
                log::warn!(
                    "{label}: the file on the server changed since the partial download; \
                     restarting"
                );
                truncate(sink, partial).await?;
                return Ok(Attempt::Retry {
                    error: PipelineError::new(
                        FailureKind::Http,
                        "the file on the server changed during the download",
                    ),
                    progressed: false,
                });
            }
            Some((Some(start), total)) if start == offset => (offset, total),
            _ => {
                log::warn!("{label}: server resumed at the wrong offset; restarting");
                truncate(sink, partial).await?;
                return Ok(Attempt::Retry {
                    error: PipelineError::new(FailureKind::Http, "server sent an unexpected range"),
                    progressed: false,
                });
            }
        },
        // No range was asked for, yet the server sent part of the object: it serves the
        // object in pieces, and `Content-Range` says how long the whole of it is. The
        // body's own `Content-Length` is the length of this piece, not of the object.
        // Audible's DASH media (a Widevine download) does this: a plain GET, and even
        // `bytes=0-`, bring the first 16 KB, the header before the first media fragment,
        // and the next range brings the rest. Taking the piece for the object finished
        // such a download at 16 KB.
        StatusCode::PARTIAL_CONTENT => match content_range {
            Some((start, total)) if start.unwrap_or(0) == 0 => (0, total),
            _ => {
                log::warn!("{label}: server sent an unexpected range; restarting");
                truncate(sink, partial).await?;
                return Ok(Attempt::Retry {
                    error: PipelineError::new(FailureKind::Http, "server sent an unexpected range"),
                    progressed: false,
                });
            }
        },
        StatusCode::RANGE_NOT_SATISFIABLE if offset > 0 => {
            if matches!(content_range, Some((None, Some(total))) if total == offset)
                && !different_object(Some(offset))
            {
                // The partial already holds every byte.
                sink.progress(offset, Some(offset), None, true).await;
                return Ok(Attempt::Complete(offset));
            }
            log::warn!("{label}: partial file is unusable; restarting");
            truncate(sink, partial).await?;
            return Ok(Attempt::Retry {
                error: PipelineError::new(FailureKind::Http, "server refused the resume range"),
                progressed: false,
            });
        }
        s if s.is_success() => {
            if offset > 0 {
                // A 200 to a Range request is the whole file: appending it would corrupt
                // the partial (Libation 44cae690), so start over.
                log::info!("{label}: server ignored the resume range; restarting from zero");
            }
            (0, response.content_length())
        }
        s if is_transient_status(s) => {
            return Ok(Attempt::Retry { error: status_error(s), progressed: false });
        }
        s => return Err(status_error(s)),
    };

    let file = if start_at == 0 {
        // Record which object the partial will hold before the first byte lands in it.
        sink.remember(partial, &PartMeta::from_headers(response.headers(), total)).await?;
        File::create(partial).await
    } else {
        OpenOptions::new().append(true).open(partial).await
    }
    .map_err(|e| io_error(format_args!("opening {}", partial.display()), e))?;
    let mut writer = BufWriter::with_capacity(WRITE_BUFFER, file);

    let mut done = start_at;
    let mut window_start = Instant::now();
    let mut window_bytes = 0u64;
    let mut rate: Option<u64> = None;
    sink.progress(done, total, None, true).await;

    // A 206's own Content-Length is the size of the range it serves.
    let body_len = response.content_length();
    let mut stream = response.bytes_stream();
    let stream_error: Option<PipelineError> = loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => {
                // Keep what we have for a later resume.
                let _ = writer.flush().await;
                return Err(cancelled());
            }
            next = tokio::time::timeout(policy.stall_timeout, stream.next()) => next,
        };
        match next {
            Err(_) => {
                break Some(PipelineError::new(
                    FailureKind::Network,
                    format!("download stalled for {}s", policy.stall_timeout.as_secs()),
                ))
            }
            Ok(None) => break None,
            Ok(Some(Err(e))) => break Some(network_error(e)),
            Ok(Some(Ok(chunk))) => {
                if let Err(e) = writer.write_all(&chunk).await {
                    let _ = writer.flush().await;
                    return Err(io_error(format_args!("writing {}", partial.display()), e));
                }
                done += chunk.len() as u64;
                window_bytes += chunk.len() as u64;
                let elapsed = window_start.elapsed();
                if elapsed >= super::progress::REPORT_INTERVAL {
                    rate = Some((window_bytes as f64 / elapsed.as_secs_f64()) as u64);
                    window_start = Instant::now();
                    window_bytes = 0;
                }
                sink.progress(done, total, rate, false).await;
            }
        }
    };
    writer
        .flush()
        .await
        .map_err(|e| io_error(format_args!("writing {}", partial.display()), e))?;
    drop(writer);
    // Progress is measured against what was on disk before this attempt, not where this
    // response started writing: after a `200` restart that is zero, and a server that
    // ignores `Range` and keeps dropping the connection (archive.org's on-the-fly zips)
    // would otherwise "progress" on every attempt and be retried forever.
    let progressed = done > offset;

    if let Some(error) = stream_error {
        return Ok(Attempt::Retry { error, progressed });
    }
    let on_disk = tokio::fs::metadata(partial).await.map(|m| m.len()).unwrap_or(0);
    // A whole range, as its own Content-Length announced it, received in order: the
    // server serves in blocks. One without a length, or cut short, is not that.
    let whole_range = is_whole_block(
        status == StatusCode::PARTIAL_CONTENT && progressed,
        body_len,
        done - start_at,
    );
    judge_length(
        on_disk,
        total,
        fetch.expected_len,
        whole_range,
        progressed,
        sink,
        partial,
        rate,
    )
    .await
}

/// Whether a cleanly ended `206` that gained bytes (`partial_and_progressed`) was a whole
/// block: it delivered exactly the length it announced (`body_len`), and at least
/// [`MIN_BLOCK`] of it.
fn is_whole_block(partial_and_progressed: bool, body_len: Option<u64>, received: u64) -> bool {
    partial_and_progressed && body_len == Some(received) && received >= MIN_BLOCK
}

/// Decide what a cleanly ended response left on disk. The server's length (`announced`)
/// decides; without one, `expected` (the licence's size) stands in, and only with
/// neither is whatever arrived accepted (Libation 44cae690 refuses that case outright;
/// non-Audible stores have no other size to check against). `whole_range`: the response
/// was a `206` that delivered its entire range, so stopping short of the end is a server
/// serving in blocks, not a failure.
#[allow(clippy::too_many_arguments)]
async fn judge_length<S: FetchSink>(
    on_disk: u64,
    announced: Option<u64>,
    expected: Option<u64>,
    whole_range: bool,
    progressed: bool,
    sink: &mut S,
    partial: &Path,
    rate: Option<u64>,
) -> Result<Attempt, PipelineError> {
    let (total, whose) = match (announced, expected) {
        (Some(total), _) => (Some(total), "the server announced"),
        (None, Some(expected)) => (Some(expected), "the licence states"),
        (None, None) => (None, ""),
    };
    match total {
        Some(total) if on_disk < total && whole_range => Ok(Attempt::NextRange),
        Some(total) if on_disk < total => Ok(Attempt::Retry {
            error: PipelineError::new(
                FailureKind::Network,
                format!("the response ended after {on_disk} of {total} bytes {whose}"),
            ),
            progressed,
        }),
        Some(total) if on_disk > total => {
            truncate(sink, partial).await?;
            Ok(Attempt::Retry {
                error: PipelineError::new(
                    FailureKind::Http,
                    format!("received {on_disk} bytes but {whose} {total}"),
                ),
                progressed: false,
            })
        }
        _ => {
            sink.progress(on_disk, Some(on_disk), rate, true).await;
            Ok(Attempt::Complete(on_disk))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_parsing() {
        assert_eq!(parse_content_range("bytes 100-199/1000"), Some((Some(100), Some(1000))));
        assert_eq!(parse_content_range("bytes 100-199/*"), Some((Some(100), None)));
        assert_eq!(parse_content_range("bytes */1000"), Some((None, Some(1000))));
        assert_eq!(parse_content_range("items 1-2/3"), None);
        assert_eq!(parse_content_range("bytes x-y/z"), None);
    }

    #[test]
    fn only_a_whole_block_of_real_size_skips_the_backoff() {
        assert!(is_whole_block(true, Some(MIN_BLOCK), MIN_BLOCK));
        assert!(is_whole_block(true, Some(4 * 1024 * 1024), 4 * 1024 * 1024));
        // A few bytes per response is a misbehaving server: back off.
        assert!(!is_whole_block(true, Some(1_000), 1_000));
        // Cut short of its own length, or no length at all.
        assert!(!is_whole_block(true, Some(MIN_BLOCK * 2), MIN_BLOCK));
        assert!(!is_whole_block(true, None, MIN_BLOCK));
        // Not a 206, or nothing gained.
        assert!(!is_whole_block(false, Some(MIN_BLOCK), MIN_BLOCK));
    }

    #[test]
    fn partial_path_appends_part() {
        assert_eq!(partial_path(Path::new("/w/001.m4a")), Path::new("/w/001.m4a.part"));
    }

    #[test]
    fn partial_meta_sits_next_to_the_partial() {
        assert_eq!(
            partial_meta_path(&partial_path(Path::new("/w/001.m4a"))),
            Path::new("/w/001.m4a.part.meta")
        );
    }

    fn meta(total: Option<u64>, etag: Option<&str>, modified: Option<&str>) -> PartMeta {
        PartMeta {
            total,
            etag: etag.map(str::to_string),
            last_modified: modified.map(str::to_string),
        }
    }

    #[test]
    fn if_range_prefers_a_strong_etag() {
        let lm = "Wed, 21 Oct 2026 07:28:00 GMT";
        assert_eq!(meta(None, Some("\"a\""), Some(lm)).if_range(), Some("\"a\""));
        assert_eq!(meta(None, Some("W/\"a\""), Some(lm)).if_range(), Some(lm));
        assert_eq!(meta(None, Some("W/\"a\""), None).if_range(), None);
        assert_eq!(meta(Some(5), None, None).if_range(), None);
    }

    #[test]
    fn same_object_compares_what_both_sides_know() {
        let stored = meta(Some(100), Some("\"a\""), Some("Mon"));
        assert!(stored.same_object(&meta(Some(100), Some("\"a\""), Some("Tue"))));
        assert!(stored.same_object(&meta(Some(100), Some("W/\"a\""), None)));
        assert!(stored.same_object(&meta(None, None, None)));
        assert!(!stored.same_object(&meta(Some(101), Some("\"a\""), None)));
        assert!(!stored.same_object(&meta(Some(100), Some("\"b\""), None)));
        let no_tag = meta(Some(100), None, Some("Mon"));
        assert!(!no_tag.same_object(&meta(Some(100), None, Some("Tue"))));
        assert!(no_tag.same_object(&meta(Some(100), Some("\"x\""), Some("Mon"))));
    }

    /// A sink that keeps the partial's record in memory.
    #[derive(Default)]
    struct MemorySink {
        meta: Option<PartMeta>,
    }

    impl FetchSink for MemorySink {
        async fn recall(&mut self, _partial: &Path) -> Option<PartMeta> {
            self.meta.clone()
        }
        async fn remember(&mut self, _partial: &Path, meta: &PartMeta) -> Result<(), PipelineError> {
            self.meta = Some(meta.clone());
            Ok(())
        }
        async fn forget(&mut self, _partial: &Path) {
            self.meta = None;
        }
        async fn progress(&mut self, _: u64, _: Option<u64>, _: Option<u64>, _: bool) {}
    }

    /// Answer every request `200` with `body` and no `Content-Length` (the end of the
    /// body is the connection closing). Counts requests.
    async fn lengthless_server(body: &'static [u8]) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/book.aaxc", listener.local_addr().unwrap());
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n").await;
                let _ = socket.write_all(body).await;
                let _ = socket.shutdown().await;
            }
        });
        (url, hits)
    }

    async fn fetch_lengthless(expected_len: Option<u64>) -> (Result<u64, PipelineError>, usize) {
        static BODY: &[u8] = b"0123456789";
        let (url, hits) = lengthless_server(BODY).await;
        let dir = tempfile::tempdir().unwrap();
        let partial = dir.path().join("book.aaxc.part");
        let headers = HeaderMap::new();
        let fetch = Fetch { url: &url, headers: &headers, partial: &partial, label: "test", expected_len };
        let policy = RetryPolicy {
            stall_timeout: Duration::from_secs(2),
            max_attempts: 2,
            base_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(1),
        };
        let result = fetch_resumable(
            &reqwest::Client::new(),
            &fetch,
            &mut MemorySink::default(),
            &policy,
            &CancellationToken::new(),
        )
        .await;
        (result, hits.load(std::sync::atomic::Ordering::SeqCst))
    }

    #[tokio::test]
    async fn a_lengthless_response_is_complete_only_at_the_licences_size() {
        // No size from anywhere: whatever arrived is all there is (as before).
        let (result, _) = fetch_lengthless(None).await;
        assert_eq!(result.unwrap(), 10);
        // The licence agrees: complete.
        let (result, _) = fetch_lengthless(Some(10)).await;
        assert_eq!(result.unwrap(), 10);
        // The licence says there is more: an early end, retried, never "complete".
        let (result, hits) = fetch_lengthless(Some(20)).await;
        let error = result.unwrap_err();
        assert_eq!(error.kind, FailureKind::Network, "{error:?}");
        assert!(error.message.contains("10 of 20 bytes the licence states"), "{}", error.message);
        assert!(hits >= 2, "retried: {hits}");
        // More than the licence states: refused.
        let (result, _) = fetch_lengthless(Some(5)).await;
        assert!(result.unwrap_err().message.contains("received 10 bytes but the licence states 5"));
    }

    #[test]
    fn status_mapping() {
        assert_eq!(status_error(StatusCode::FORBIDDEN).kind, FailureKind::Expired);
        assert_eq!(status_error(StatusCode::GONE).kind, FailureKind::Expired);
        assert_eq!(status_error(StatusCode::UNAUTHORIZED).kind, FailureKind::Expired);
        assert_eq!(status_error(StatusCode::NOT_FOUND).kind, FailureKind::Http);
        assert!(is_transient_status(StatusCode::BAD_GATEWAY));
        assert!(is_transient_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(!is_transient_status(StatusCode::NOT_FOUND));
    }

    /// Serve one object the way Audible's DASH media does: a request without `Range`
    /// gets `206` with the first `split` bytes only (the header before the media), and a
    /// range from `split` on gets the rest. Records the `Range` of each request.
    async fn piecewise_server(
        body: Vec<u8>,
        split: usize,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/media.mp4", listener.local_addr().unwrap());
        let ranges = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = ranges.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                let range = text
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("range:"))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                seen.lock().unwrap().push(range.clone());
                let from = range
                    .as_deref()
                    .and_then(|value| value.strip_prefix("bytes="))
                    .and_then(|spec| spec.split('-').next())
                    .and_then(|start| start.parse::<usize>().ok())
                    .unwrap_or(0);
                let (start, end) = if from < split {
                    (0, split)
                } else {
                    (from, body.len())
                };
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{}\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    end - 1,
                    body.len(),
                    end - start
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body[start..end]).await;
                let _ = socket.shutdown().await;
            }
        });
        (url, ranges)
    }

    #[tokio::test]
    async fn a_range_less_206_is_a_piece_and_the_next_range_brings_the_rest() {
        let body: Vec<u8> = (0..300_000u32).map(|index| (index % 251) as u8).collect();
        // Audible's split: 16 KB, under MIN_BLOCK, so the next range is asked for after
        // the usual backoff rather than at once.
        let (url, ranges) = piecewise_server(body.clone(), 16_596).await;
        let dir = tempfile::tempdir().unwrap();
        let partial = dir.path().join("media.mp4.part");
        let headers = HeaderMap::new();
        let fetch = Fetch {
            url: &url,
            headers: &headers,
            partial: &partial,
            label: "test",
            expected_len: None,
        };
        let policy = RetryPolicy {
            stall_timeout: Duration::from_secs(2),
            max_attempts: 2,
            base_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(1),
        };
        let result = fetch_resumable(
            &reqwest::Client::new(),
            &fetch,
            &mut MemorySink::default(),
            &policy,
            &CancellationToken::new(),
        )
        .await;
        // The whole object, not the first piece, is what the file holds.
        assert_eq!(result.unwrap(), body.len() as u64);
        assert_eq!(std::fs::read(&partial).unwrap(), body);
        // A plain GET brought the header; one more range brought the rest.
        assert_eq!(
            *ranges.lock().unwrap(),
            vec![None, Some("bytes=16596-".to_string())]
        );
    }
}
