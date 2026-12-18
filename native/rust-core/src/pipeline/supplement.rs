//! The book's PDF supplement (Audible's companion PDF), saved beside the book.
//!
//! Port of Libation's `FileLiberator/DownloadPdf.cs`:
//! - 54485c08: the PDF goes in the book's own folder, named like the book
//!   (`<file stem>.pdf`), never loose in the library root.
//! - 537f53d8 / fa30c104: only a body that starts with `%PDF` (after a byte-order mark)
//!   is kept; an error page or JSON body served with `200` is discarded, never saved
//!   under the PDF's name.
//! - e97c6825: the link comes from the licence the audiobook download already holds
//!   ([`crate::providers::DownloadPlan::supplement`]), so a PDF costs no second licence.
//! - a922cfdf: an overwrite option. Off, a valid PDF already there is kept and nothing
//!   is fetched (Libation would write a numbered copy beside it instead; one book folder
//!   holds one book here, and a second copy would only show up twice in Audiobookshelf).
//!
//! A supplement never fails the book: every problem is reported as
//! [`SupplementOutcome::Failed`] for the caller to record and maybe retry later. The
//! download is bounded ([`LIMITS`]: 256 MB, a 60 s idle timeout, 10 minutes overall); a
//! timeout is a transient `Network` failure, a body that isn't a PDF (or is over the
//! cap) is `NotPdf`, which isn't worth retrying.
//!
//! Deliberately different: Libation retries a carried licence's link once with a fresh
//! licence. This module never requests a licence; a link that expired during a long
//! decrypt is reported as [`FailureKind::Expired`], and the caller fetches a new one later.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::providers::PlanSupplement;

use super::download::{header_map, network_error, status_error};
use super::fsutil::{io_error, require_free_space, sanitize_file_name, temp_path_for, TEMP_PREFIX};
use super::{FailureKind, PipelineError, SupplementOutcome};

/// How a supplement download is bounded. A PDF is a side dish: a slow or endless body
/// must never hold a worker (or a licence's pacing slot) for long.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// Largest body accepted. Audible's PDFs are a few MB, rarely over 100 MB.
    pub max_bytes: u64,
    /// How long the server may take to answer, and to send each next piece of the body.
    pub idle: Duration,
    /// The whole fetch, from request to the last byte.
    pub deadline: Duration,
}

pub(crate) const LIMITS: Limits = Limits {
    max_bytes: 256 * 1024 * 1024,
    idle: Duration::from_secs(60),
    deadline: Duration::from_secs(10 * 60),
};

/// Bytes looked at to recognise the file: a byte-order mark plus `%PDF`.
const HEAD_BYTES: usize = 8;
/// Token prefix of a supplement fetched outside a pipeline run; each save adds its own
/// unique suffix ([`standalone_token`]).
const STANDALONE_PREFIX: &str = "supplement-";
/// A standalone temp file older than this is a leftover of a crashed process: no live
/// save outlives its deadline.
const STALE_AFTER: Duration = Duration::from_secs(60 * 60);

/// Where a book's supplement goes: `<dest_dir>/<file stem>.pdf`.
pub(crate) fn supplement_path(dest_dir: &Path, file_stem: &str) -> PathBuf {
    dest_dir.join(format!("{file_stem}.pdf"))
}

/// [`super::supplement_present`]: a valid PDF is already at `<dest_dir>/<file_stem>.pdf`
/// (`file_stem` sanitised as [`save_standalone`] does).
pub(crate) async fn present(dest_dir: &Path, file_stem: &str) -> bool {
    let stem = sanitize_file_name(file_stem, STANDALONE_PREFIX.trim_end_matches('-'));
    existing_pdf(&supplement_path(dest_dir, &stem)).await.is_some()
}

/// A temp-file token no other save, in this process or another, is using: two saves for
/// the same book (a back-fill item and a manual request) must not write one temp file.
fn standalone_token() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!(
        "{STANDALONE_PREFIX}{}-{nanos:x}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Remove standalone supplement temp files a crashed process left in `dest_dir`. Only
/// old ones: a younger one may belong to a save still running.
async fn remove_stale_standalone_temps(dest_dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(dest_dir).await else {
        return;
    };
    let prefix = format!("{TEMP_PREFIX}{STANDALONE_PREFIX}");
    while let Ok(Some(entry)) = entries.next_entry().await {
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let old = entry
            .metadata()
            .await
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > STALE_AFTER);
        if old {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// [`super::save_supplement`]: a supplement fetched on its own, for a book already in
/// `dest_dir`.
pub(crate) async fn save_standalone(
    http: &reqwest::Client,
    supplement: &PlanSupplement,
    dest_dir: &Path,
    file_stem: &str,
    overwrite: bool,
    cancel: &CancellationToken,
) -> SupplementOutcome {
    let stem = sanitize_file_name(file_stem, STANDALONE_PREFIX.trim_end_matches('-'));
    remove_stale_standalone_temps(dest_dir).await;
    save_with(http, supplement, dest_dir, &stem, overwrite, &standalone_token(), cancel, LIMITS).await
}

/// Fetch `supplement` into `dest_dir` as `<file_stem>.pdf` (`file_stem` already
/// sanitised). `token` marks the temp file as the caller's (see `fsutil::job_token`).
pub(crate) async fn save(
    http: &reqwest::Client,
    supplement: &PlanSupplement,
    dest_dir: &Path,
    file_stem: &str,
    overwrite: bool,
    token: &str,
    cancel: &CancellationToken,
) -> SupplementOutcome {
    save_with(http, supplement, dest_dir, file_stem, overwrite, token, cancel, LIMITS).await
}

#[allow(clippy::too_many_arguments)]
async fn save_with(
    http: &reqwest::Client,
    supplement: &PlanSupplement,
    dest_dir: &Path,
    file_stem: &str,
    overwrite: bool,
    token: &str,
    cancel: &CancellationToken,
    limits: Limits,
) -> SupplementOutcome {
    // The book is already there; a missing folder means it was moved or deleted, and a
    // PDF alone in a recreated folder would be a book without audio.
    if !tokio::fs::metadata(dest_dir).await.is_ok_and(|m| m.is_dir()) {
        return failed(PipelineError::new(
            FailureKind::Io,
            format!("the book's folder {} does not exist", dest_dir.display()),
        ));
    }
    let target = supplement_path(dest_dir, file_stem);
    if !overwrite {
        if let Some(bytes) = existing_pdf(&target).await {
            log::info!("pipeline: keeping the PDF supplement already at {}", target.display());
            return SupplementOutcome::Saved { path: target, bytes, kept_existing: true };
        }
    }

    let temp = temp_path_for(&target, token);
    let fetched = tokio::select! {
        _ = cancel.cancelled() => Err(PipelineError::new(FailureKind::Cancelled, "cancelled")),
        r = tokio::time::timeout(limits.deadline, fetch(http, supplement, &temp, limits)) => {
            r.unwrap_or_else(|_| Err(PipelineError::new(
                FailureKind::Network,
                format!("the PDF supplement took longer than {} s to download", limits.deadline.as_secs()),
            )))
        }
    };
    // The rename replaces an older PDF only now, with a whole, checked one: on any
    // failure the file already there (if any) is untouched.
    let placed = match fetched {
        Ok(bytes) => tokio::fs::rename(&temp, &target)
            .await
            .map(|()| bytes)
            .map_err(|e| io_error(format_args!("saving {}", target.display()), e)),
        Err(e) => Err(e),
    };
    match placed {
        Ok(bytes) => {
            log::info!("pipeline: saved the PDF supplement {} ({bytes} bytes)", target.display());
            SupplementOutcome::Saved { path: target, bytes, kept_existing: false }
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&temp).await;
            if e.kind != FailureKind::Cancelled {
                log::warn!("pipeline: PDF supplement for {} not saved ({:?}): {}", target.display(), e.kind, e.message);
            }
            failed(e)
        }
    }
}

fn failed(e: PipelineError) -> SupplementOutcome {
    SupplementOutcome::Failed { kind: e.kind, message: e.message }
}

/// The size of a PDF already at `path`, if one is there (a file that isn't a PDF, such
/// as an error page an older version saved, doesn't count).
async fn existing_pdf(path: &Path) -> Option<u64> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let size = file.metadata().await.ok().filter(|m| m.is_file())?.len();
    let mut head = Vec::with_capacity(HEAD_BYTES);
    (&mut file).take(HEAD_BYTES as u64).read_to_end(&mut head).await.ok()?;
    check_head(&head).ok().map(|()| size)
}

/// `Ok` when `head` (the first bytes of the body) is a PDF. Port of
/// `DownloadPdf.verifyDownload`, held to the PDF header as Libation holds every `.pdf`.
/// Anything else is [`FailureKind::NotPdf`]: the same link would serve the same thing.
pub(crate) fn check_head(head: &[u8]) -> Result<(), PipelineError> {
    let body = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    if body.is_empty() {
        return Err(PipelineError::new(FailureKind::NotPdf, "the PDF supplement came back empty"));
    }
    if body.starts_with(b"%PDF") {
        return Ok(());
    }
    let what = match body.iter().find(|b| !b.is_ascii_whitespace()) {
        Some(b'<') => "a web page",
        Some(b'{' | b'[') => "a JSON document",
        _ if body.starts_with(b"PK\x03\x04") => "a ZIP archive",
        _ => "a file that is not a PDF",
    };
    Err(PipelineError::new(
        FailureKind::NotPdf,
        format!("the store returned {what} instead of the PDF supplement; nothing was saved"),
    ))
}

/// Download the body into `temp`, checking its first bytes before writing any of it.
/// Returns its size. The caller bounds the whole call by `limits.deadline`.
async fn fetch(
    http: &reqwest::Client,
    supplement: &PlanSupplement,
    temp: &Path,
    limits: Limits,
) -> Result<u64, PipelineError> {
    let headers = header_map(&supplement.headers)?;
    let response = tokio::time::timeout(limits.idle, http.get(&supplement.url).headers(headers).send())
        .await
        .map_err(|_| PipelineError::new(FailureKind::Network, "the PDF supplement request timed out"))?
        .map_err(network_error)?;
    let status = response.status();
    if !status.is_success() {
        let e = status_error(status);
        return Err(PipelineError::new(e.kind, format!("PDF supplement: {}", e.message)));
    }
    if let Some(len) = response.content_length() {
        if len > limits.max_bytes {
            return Err(too_large(limits));
        }
        if let Some(dir) = temp.parent() {
            require_free_space(dir, len)?;
        }
    }

    let mut stream = response.bytes_stream();
    let mut file: Option<tokio::fs::File> = None;
    let mut head: Vec<u8> = Vec::with_capacity(HEAD_BYTES);
    let mut written: u64 = 0;
    loop {
        let chunk = match tokio::time::timeout(limits.idle, stream.next()).await {
            Err(_) => return Err(PipelineError::new(FailureKind::Network, "the PDF supplement download stalled")),
            Ok(None) => break,
            Ok(Some(chunk)) => chunk.map_err(network_error)?,
        };
        written += chunk.len() as u64;
        if written > limits.max_bytes {
            return Err(too_large(limits));
        }
        match file.as_mut() {
            Some(f) => write(f, &chunk, temp).await?,
            None => {
                head.extend_from_slice(&chunk);
                if head.len() >= HEAD_BYTES {
                    check_head(&head)?;
                    let mut f = create(temp).await?;
                    write(&mut f, &head, temp).await?;
                    file = Some(f);
                }
            }
        }
    }
    let mut file = match file {
        Some(f) => f,
        // A body shorter than the head: still checked, and a short PDF is kept.
        None => {
            check_head(&head)?;
            let mut f = create(temp).await?;
            write(&mut f, &head, temp).await?;
            f
        }
    };
    file.flush().await.map_err(|e| io_error(format_args!("writing {}", temp.display()), e))?;
    file.sync_all().await.map_err(|e| io_error(format_args!("writing {}", temp.display()), e))?;
    Ok(written)
}

/// Over the cap: the same link would serve the same body, so not worth a retry.
fn too_large(limits: Limits) -> PipelineError {
    PipelineError::new(
        FailureKind::NotPdf,
        format!("the PDF supplement is larger than {} MB; not saved", limits.max_bytes / (1024 * 1024)),
    )
}

async fn create(path: &Path) -> Result<tokio::fs::File, PipelineError> {
    tokio::fs::File::create(path)
        .await
        .map_err(|e| io_error(format_args!("creating {}", path.display()), e))
}

async fn write(file: &mut tokio::fs::File, bytes: &[u8], path: &Path) -> Result<(), PipelineError> {
    file.write_all(bytes)
        .await
        .map_err(|e| io_error(format_args!("writing {}", path.display()), e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_pdf_header_passes() {
        assert!(check_head(b"%PDF-1.7\n").is_ok());
        assert!(check_head(b"\xEF\xBB\xBF%PDF-1.4").is_ok(), "a byte-order mark is skipped");
        assert!(check_head(b"%PDF").is_ok(), "a short body is judged on what there is");
        for (body, says) in [
            (&b"<!DOCTYPE html><html>"[..], "a web page"),
            (b"{\"message\":\"Not found\"}", "a JSON document"),
            (b"PK\x03\x04zip", "a ZIP archive"),
            (b"\x00\x01binary", "not a PDF"),
        ] {
            let e = check_head(body).unwrap_err();
            assert_eq!(e.kind, FailureKind::NotPdf);
            assert!(e.message.contains(says), "{}", e.message);
        }
        assert!(check_head(b"").unwrap_err().message.contains("empty"));
        assert!(check_head(b"\xEF\xBB\xBF").unwrap_err().message.contains("empty"));
    }

    #[test]
    fn the_pdf_is_named_after_the_book() {
        assert_eq!(supplement_path(Path::new("/lib/A/Book"), "Book"), PathBuf::from("/lib/A/Book/Book.pdf"));
    }

    const PDF: &[u8] = b"%PDF-1.7\n%%EOF\n";

    /// How the test server answers one request.
    #[derive(Clone)]
    enum Body {
        /// `Content-Length` and the whole body at once.
        Whole(Vec<u8>),
        /// Chunked: these bytes, then one byte every `every` until `total` bytes are out.
        Trickle { first: Vec<u8>, every: Duration, total: usize },
        /// These bytes (no length), then nothing, with the connection held open.
        Stall(Vec<u8>),
        /// Headers announcing `len` bytes, then the body in 64 KB chunks.
        Big { len: u64, chunked: bool },
    }

    /// Serve `body` to every request on 127.0.0.1; returns the URL.
    async fn serve(body: Body) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/companion.pdf", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = socket.read(&mut buf).await;
                    let chunk = |bytes: &[u8]| {
                        let mut out = format!("{:x}\r\n", bytes.len()).into_bytes();
                        out.extend_from_slice(bytes);
                        out.extend_from_slice(b"\r\n");
                        out
                    };
                    const CHUNKED: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
                    match body {
                        Body::Whole(bytes) => {
                            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", bytes.len());
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.write_all(&bytes).await;
                        }
                        Body::Trickle { first, every, total } => {
                            let _ = socket.write_all(CHUNKED).await;
                            let _ = socket.write_all(&chunk(&first)).await;
                            for _ in first.len()..total {
                                tokio::time::sleep(every).await;
                                if socket.write_all(&chunk(b"x")).await.is_err() {
                                    return;
                                }
                            }
                            let _ = socket.write_all(b"0\r\n\r\n").await;
                        }
                        Body::Stall(first) => {
                            let _ = socket.write_all(CHUNKED).await;
                            let _ = socket.write_all(&chunk(&first)).await;
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                        Body::Big { len, chunked } => {
                            let head = if chunked {
                                String::from_utf8(CHUNKED.to_vec()).unwrap()
                            } else {
                                format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n\r\n")
                            };
                            let _ = socket.write_all(head.as_bytes()).await;
                            let mut block = vec![b'x'; 64 * 1024];
                            block[..PDF.len()].copy_from_slice(PDF);
                            let mut sent = 0u64;
                            while sent < len {
                                let n = block.len().min((len - sent) as usize);
                                let piece = if chunked { chunk(&block[..n]) } else { block[..n].to_vec() };
                                if socket.write_all(&piece).await.is_err() {
                                    return;
                                }
                                sent += n as u64;
                            }
                            if chunked {
                                let _ = socket.write_all(b"0\r\n\r\n").await;
                            }
                        }
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });
        url
    }

    fn link(url: String) -> PlanSupplement {
        PlanSupplement { url, headers: Default::default() }
    }

    const TEST_LIMITS: Limits =
        Limits { max_bytes: 1024 * 1024, idle: Duration::from_secs(5), deadline: Duration::from_secs(5) };

    async fn save_in(dir: &Path, body: Body, overwrite: bool, limits: Limits) -> SupplementOutcome {
        let url = serve(body).await;
        save_with(&reqwest::Client::new(), &link(url), dir, "Book", overwrite, "t", &CancellationToken::new(), limits)
            .await
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// The check happens before the temp file exists: a body that isn't a PDF never
    /// touches the disk, not even under a temp name.
    #[tokio::test]
    async fn nothing_is_written_before_the_pdf_check() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join("probe.pdf");
        for body in [
            Body::Whole(b"<!DOCTYPE html><html>sign in</html>".to_vec()),
            Body::Whole(b"PK\x03\x04 zipped".to_vec()),
            Body::Trickle { first: b"<html>".to_vec(), every: Duration::from_millis(1), total: 40 },
        ] {
            let url = serve(body).await;
            let e = fetch(&reqwest::Client::new(), &link(url), &temp, TEST_LIMITS).await.unwrap_err();
            assert_eq!(e.kind, FailureKind::NotPdf, "{}", e.message);
            assert!(!temp.exists(), "fetch created the file before checking it");
            assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
        }
    }

    #[tokio::test]
    async fn a_supplement_over_the_size_cap_is_refused() {
        let limits = Limits { max_bytes: 256 * 1024, ..TEST_LIMITS };
        for chunked in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let outcome = save_in(dir.path(), Body::Big { len: 512 * 1024, chunked }, false, limits).await;
            match outcome {
                SupplementOutcome::Failed { kind: FailureKind::NotPdf, message } => {
                    assert!(message.contains("larger than"), "{message}")
                }
                other => panic!("chunked={chunked}: {other:?}"),
            }
            assert!(names(dir.path()).is_empty(), "chunked={chunked}: {:?}", names(dir.path()));
        }
        // At the cap is fine.
        let dir = tempfile::tempdir().unwrap();
        let outcome = save_in(dir.path(), Body::Big { len: 256 * 1024, chunked: true }, false, limits).await;
        assert!(matches!(outcome, SupplementOutcome::Saved { bytes: 262_144, .. }), "{outcome:?}");
    }

    /// A body that stops arriving, and one that never stops arriving, both end as a
    /// transient `Network` failure with nothing left behind.
    #[tokio::test]
    async fn a_stalled_or_endless_download_times_out_as_transient() {
        let dir = tempfile::tempdir().unwrap();
        let stall = Limits { idle: Duration::from_millis(300), ..TEST_LIMITS };
        let outcome = save_in(dir.path(), Body::Stall(PDF.to_vec()), false, stall).await;
        match &outcome {
            SupplementOutcome::Failed { kind: FailureKind::Network, message } => assert!(message.contains("stalled"), "{message}"),
            other => panic!("{other:?}"),
        }
        assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));

        // Each byte arrives well within the idle timeout, but the whole never ends.
        let endless = Limits { idle: Duration::from_secs(2), deadline: Duration::from_millis(500), ..TEST_LIMITS };
        let body = Body::Trickle { first: PDF.to_vec(), every: Duration::from_millis(20), total: 1_000_000 };
        let started = std::time::Instant::now();
        let outcome = save_in(dir.path(), body, false, endless).await;
        match &outcome {
            SupplementOutcome::Failed { kind: FailureKind::Network, message } => assert!(message.contains("longer than"), "{message}"),
            other => panic!("{other:?}"),
        }
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
    }

    /// Overwriting replaces the old PDF only with a whole, valid one.
    #[tokio::test]
    async fn overwriting_with_a_bad_body_keeps_the_old_pdf() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("Book.pdf");
        std::fs::write(&pdf, PDF).unwrap();
        let outcome = save_in(dir.path(), Body::Whole(b"<html>expired</html>".to_vec()), true, TEST_LIMITS).await;
        assert!(matches!(outcome, SupplementOutcome::Failed { kind: FailureKind::NotPdf, .. }), "{outcome:?}");
        assert_eq!(std::fs::read(&pdf).unwrap(), PDF);
        assert_eq!(names(dir.path()), vec!["Book.pdf"]);

        let stall = Limits { idle: Duration::from_millis(300), ..TEST_LIMITS };
        let outcome = save_in(dir.path(), Body::Stall(b"%PDF-2.0 new".to_vec()), true, stall).await;
        assert!(matches!(outcome, SupplementOutcome::Failed { kind: FailureKind::Network, .. }), "{outcome:?}");
        assert_eq!(std::fs::read(&pdf).unwrap(), PDF, "a half-fetched replacement never lands");
        assert_eq!(names(dir.path()), vec!["Book.pdf"]);
    }

    #[test]
    fn every_standalone_save_gets_its_own_temp_file() {
        let (a, b) = (standalone_token(), standalone_token());
        assert_ne!(a, b);
        assert!(a.starts_with(STANDALONE_PREFIX), "{a}");
        let target = Path::new("/lib/Book/Book.pdf");
        assert_ne!(temp_path_for(target, &a), temp_path_for(target, &b));
    }

    /// Two saves for one book at once (a back-fill item and a manual request) both
    /// finish with a whole PDF, and neither deletes the other's temp file.
    #[tokio::test]
    async fn concurrent_saves_do_not_collide() {
        let dir = tempfile::tempdir().unwrap();
        let mut big = PDF.to_vec();
        big.resize(200_000, b'x');
        let url = serve(Body::Whole(big.clone())).await;
        let http = reqwest::Client::new();
        let cancel = CancellationToken::new();
        let supplement = link(url);
        let one = save_standalone(&http, &supplement, dir.path(), "Book", true, &cancel);
        let two = save_standalone(&http, &supplement, dir.path(), "Book", true, &cancel);
        let (one, two) = tokio::join!(one, two);
        assert!(matches!(one, SupplementOutcome::Saved { .. }), "{one:?}");
        assert!(matches!(two, SupplementOutcome::Saved { .. }), "{two:?}");
        assert_eq!(std::fs::read(dir.path().join("Book.pdf")).unwrap(), big);
        assert_eq!(names(dir.path()), vec!["Book.pdf"]);
    }

    #[tokio::test]
    async fn a_present_pdf_is_recognised_without_a_request() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!present(dir.path(), "Book: Part 1").await);
        // Sanitised like a save: ':' becomes a space, then collapsed.
        std::fs::write(dir.path().join("Book Part 1.pdf"), b"<html>error page</html>").unwrap();
        assert!(!present(dir.path(), "Book: Part 1").await, "an error page saved as .pdf isn't a PDF");
        std::fs::write(dir.path().join("Book Part 1.pdf"), PDF).unwrap();
        assert!(present(dir.path(), "Book: Part 1").await);
        assert!(!present(dir.path(), "Other").await);
    }

    #[tokio::test]
    async fn only_old_standalone_temps_are_swept() {
        let dir = tempfile::tempdir().unwrap();
        let young = temp_path_for(&dir.path().join("Book.pdf"), &standalone_token());
        let old = temp_path_for(&dir.path().join("Book.pdf"), "supplement-1-0-0");
        let job = temp_path_for(&dir.path().join("Book.pdf"), "1234");
        for path in [&young, &old, &job] {
            std::fs::write(path, b"x").unwrap();
        }
        let past = std::time::SystemTime::now() - STALE_AFTER - Duration::from_secs(60);
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(past).unwrap();
        remove_stale_standalone_temps(dir.path()).await;
        assert!(young.exists(), "a save may still be writing it");
        assert!(!old.exists());
        assert!(job.exists(), "a pipeline job's temp is not ours");
    }
}
