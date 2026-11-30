//! A downloaded book's files on disk, for serving to paired devices
//! (`/books/{id}/files…`, `archive.zip`), and HTTP range handling for them.
//!
//! Only files directly inside the book's recorded folder are served, and only after
//! canonicalising: a name can't climb out with `..` or a separator, and a symlink is
//! followed only if it lands back inside the same folder.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::error::ApiError;
use crate::state::App;

/// What counts as a book's audio (the pipeline writes `.m4b` or `.mp3`; the rest
/// covers whatever a store delivered).
pub const AUDIO_EXTS: &[&str] = &["m4b", "m4a", "mp3", "aac", "flac", "ogg", "opus", "wav"];
/// The cover sidecar, included in `archive.zip`.
pub const COVER: &str = "cover.jpg";

#[derive(Debug, Clone)]
pub struct BookFolder {
    /// Canonical path of the book's folder.
    pub dir: PathBuf,
    pub format: String,
}

#[derive(Debug, Clone)]
pub struct FileInfo {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub mtime: SystemTime,
}

impl FileInfo {
    pub fn is_audio(&self) -> bool {
        is_audio_name(&self.name)
    }
}

pub fn is_audio_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

/// The folder a downloaded book was saved to. `None` when the server has no download
/// record for it, or the folder is gone or (somehow) outside the library.
pub async fn book_folder(app: &App, book_id: &str) -> Result<Option<BookFolder>, ApiError> {
    let row: Option<(String, String)> = sqlx::query_as("SELECT output_path, format FROM downloads WHERE book_id = ?")
        .bind(book_id)
        .fetch_optional(&app.db)
        .await?;
    let Some((rel, format)) = row else { return Ok(None) };
    let library = app.cfg.library_dir.clone();
    let dir = blocking(move || resolve_folder(&library, &rel)).await?;
    if dir.is_none() {
        tracing::warn!("{book_id}: its recorded folder is missing or outside the library");
    }
    Ok(dir.map(|dir| BookFolder { dir, format }))
}

fn resolve_folder(library: &Path, rel: &str) -> Option<PathBuf> {
    let rel = Path::new(rel);
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    let library = library.canonicalize().ok()?;
    let dir = library.join(rel).canonicalize().ok()?;
    (dir != library && dir.starts_with(&library) && dir.is_dir()).then_some(dir)
}

pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::internal(format!("file task failed: {e}")))
}

/// A name that can only mean a file directly inside the folder.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && matches!(Path::new(name).components().collect::<Vec<_>>().as_slice(), [Component::Normal(_)])
}

/// The regular file `name` inside `dir` (canonical), following a symlink only if it
/// stays inside `dir`.
pub fn resolve_file(dir: &Path, name: &str) -> Option<FileInfo> {
    if !valid_name(name) {
        return None;
    }
    let path = dir.join(name).canonicalize().ok()?;
    if path.parent() != Some(dir) {
        return None;
    }
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some(FileInfo { name: name.to_string(), path, size: meta.len(), mtime: meta.modified().ok()? })
}

/// Every servable file in the folder, in playback order (by name: MP3 output is
/// `NN - Chapter.mp3`).
pub fn list_dir(dir: &Path) -> io::Result<Vec<FileInfo>> {
    let mut files: Vec<FileInfo> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|name| resolve_file(dir, &name))
        .collect();
    files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
    Ok(files)
}

/// Strong validators for a file or archive.
#[derive(Debug, Clone)]
pub struct Validators {
    pub etag: String,
    pub last_modified: String,
}

impl Validators {
    pub fn for_file(f: &FileInfo) -> Self {
        let nanos = f.mtime.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        Self { etag: format!("\"{:x}-{:x}\"", f.size, nanos), last_modified: httpdate::fmt_http_date(f.mtime) }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RangeSpec {
    Full,
    /// Inclusive byte positions.
    Partial(u64, u64),
    Unsatisfiable,
}

/// One `bytes=` range (RFC 9110 §14.1.2). Anything this doesn't serve — another unit,
/// several ranges, bad syntax — means the whole file, which a server may always send.
pub fn parse_range(value: Option<&str>, total: u64) -> RangeSpec {
    let Some(v) = value.map(str::trim) else { return RangeSpec::Full };
    let Some((unit, spec)) = v.split_once('=') else { return RangeSpec::Full };
    if !unit.trim().eq_ignore_ascii_case("bytes") || spec.contains(',') {
        return RangeSpec::Full;
    }
    let Some((a, b)) = spec.trim().split_once('-') else { return RangeSpec::Full };
    let (a, b) = (a.trim(), b.trim());
    let num = |s: &str| (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())).then(|| s.parse::<u64>().ok()).flatten();
    match (a.is_empty(), b.is_empty()) {
        (true, true) => RangeSpec::Full,
        (true, false) => match num(b) {
            None => RangeSpec::Full,
            Some(0) => RangeSpec::Unsatisfiable,
            Some(_) if total == 0 => RangeSpec::Unsatisfiable,
            Some(n) => RangeSpec::Partial(total.saturating_sub(n), total - 1),
        },
        (false, _) => {
            let Some(start) = num(a) else { return RangeSpec::Full };
            let end = if b.is_empty() {
                None
            } else {
                match num(b) {
                    Some(e) if e >= start => Some(e),
                    _ => return RangeSpec::Full,
                }
            };
            if start >= total {
                return RangeSpec::Unsatisfiable;
            }
            RangeSpec::Partial(start, end.map_or(total - 1, |e| e.min(total - 1)))
        }
    }
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// `If-None-Match` names this representation (weak comparison, as for GET).
fn not_modified(headers: &HeaderMap, v: &Validators) -> bool {
    let Some(inm) = header_str(headers, header::IF_NONE_MATCH) else { return false };
    let ours = v.etag.trim_start_matches("W/");
    inm.split(',').map(str::trim).any(|t| t == "*" || t.trim_start_matches("W/") == ours)
}

/// `If-Range` absent or naming our strong ETag: a range may be served.
///
/// A date in `If-Range` is not honoured: `Last-Modified` has one-second resolution, so a
/// file rewritten within the same second would pass and the client would splice bytes of
/// two different files. A date (or a weak or other ETag) gets the whole file.
fn range_still_valid(headers: &HeaderMap, v: &Validators) -> bool {
    match header_str(headers, header::IF_RANGE).map(str::trim) {
        None => true,
        Some(t) => !v.etag.starts_with("W/") && t == v.etag,
    }
}

/// What to answer for a GET/HEAD of a `total`-byte representation.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    NotModified,
    Unsatisfiable,
    /// Send `len` bytes from `start`; `partial` = 206.
    Send { start: u64, len: u64, partial: bool },
}

pub fn decide(headers: &HeaderMap, total: u64, v: &Validators) -> Decision {
    if not_modified(headers, v) {
        return Decision::NotModified;
    }
    let range = if range_still_valid(headers, v) {
        parse_range(header_str(headers, header::RANGE), total)
    } else {
        RangeSpec::Full
    };
    match range {
        RangeSpec::Full => Decision::Send { start: 0, len: total, partial: false },
        RangeSpec::Partial(s, e) => Decision::Send { start: s, len: e - s + 1, partial: true },
        RangeSpec::Unsatisfiable => Decision::Unsatisfiable,
    }
}

/// Response headers and status for a [`Decision`]; `body` is used only for `Send` on GET.
/// Every response carries `Accept-Ranges`, which also keeps the compression layer off it
/// (gzip would break both `Content-Length` and ranges).
pub fn respond(
    method: &Method,
    decision: Decision,
    total: u64,
    v: &Validators,
    content_type: &str,
    disposition: Option<String>,
    body: impl FnOnce(u64, u64) -> Body,
) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    let set = |h: &mut HeaderMap, name: header::HeaderName, value: &str| {
        if let Ok(v) = HeaderValue::from_str(value) {
            h.insert(name, v);
        }
    };
    set(&mut headers, header::ETAG, &v.etag);
    set(&mut headers, header::LAST_MODIFIED, &v.last_modified);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    match decision {
        Decision::NotModified => (StatusCode::NOT_MODIFIED, headers).into_response(),
        Decision::Unsatisfiable => {
            set(&mut headers, header::CONTENT_RANGE, &format!("bytes */{total}"));
            let err = ApiError::new(StatusCode::RANGE_NOT_SATISFIABLE, "invalid_input", "Requested range is outside the file");
            (headers, err).into_response()
        }
        Decision::Send { start, len, partial } => {
            set(&mut headers, header::CONTENT_TYPE, content_type);
            set(&mut headers, header::CONTENT_LENGTH, &len.to_string());
            if let Some(d) = disposition {
                set(&mut headers, header::CONTENT_DISPOSITION, &d);
            }
            let status = if partial {
                if len > 0 {
                    set(&mut headers, header::CONTENT_RANGE, &format!("bytes {start}-{}/{total}", start + len - 1));
                }
                StatusCode::PARTIAL_CONTENT
            } else {
                StatusCode::OK
            };
            let body = if *method == Method::HEAD || len == 0 { Body::empty() } else { body(start, len) };
            (status, headers, body).into_response()
        }
    }
}

/// Content type by extension, explicit for audio (the guesses vary).
pub fn content_type(name: &str) -> String {
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "m4b" | "m4a" => "audio/mp4".into(),
        "mp3" => "audio/mpeg".into(),
        "aac" => "audio/aac".into(),
        "flac" => "audio/flac".into(),
        "ogg" | "opus" => "audio/ogg".into(),
        "wav" => "audio/wav".into(),
        "jpg" | "jpeg" => "image/jpeg".into(),
        _ => mime_guess::from_path(name).first_or_octet_stream().essence_str().to_string(),
    }
}

/// `attachment` with an ASCII fallback name and the real one (RFC 6266).
pub fn attachment(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' })
        .collect();
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{}", urlencoding::encode(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        use RangeSpec::*;
        assert_eq!(parse_range(None, 100), Full);
        assert_eq!(parse_range(Some("bytes=0-9"), 100), Partial(0, 9));
        assert_eq!(parse_range(Some("bytes=90-"), 100), Partial(90, 99));
        assert_eq!(parse_range(Some("bytes=90-500"), 100), Partial(90, 99));
        assert_eq!(parse_range(Some("bytes=-10"), 100), Partial(90, 99));
        assert_eq!(parse_range(Some("bytes=-500"), 100), Partial(0, 99));
        assert_eq!(parse_range(Some("bytes=100-"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-"), 0), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=5-1"), 100), Full);
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 100), Full);
        assert_eq!(parse_range(Some("items=0-1"), 100), Full);
        assert_eq!(parse_range(Some("bytes=x-1"), 100), Full);
        assert_eq!(parse_range(Some("bytes=+1-2"), 100), Full);
    }

    #[test]
    fn names_that_could_escape_the_folder_are_refused() {
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", ".hidden", "x\0y", "/etc/passwd"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        assert!(valid_name("01 - Chapter One.mp3"));
        assert!(valid_name("cover.jpg"));
    }

    #[test]
    fn folders_must_be_inside_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("lib");
        std::fs::create_dir_all(lib.join("Author/Book")).unwrap();
        std::fs::create_dir_all(dir.path().join("outside")).unwrap();
        assert!(resolve_folder(&lib, "Author/Book").is_some());
        assert!(resolve_folder(&lib, "Author/../../outside").is_none());
        assert!(resolve_folder(&lib, "/etc").is_none());
        assert!(resolve_folder(&lib, "").is_none());
        assert!(resolve_folder(&lib, "Missing").is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("outside"), lib.join("Escape")).unwrap();
            assert!(resolve_folder(&lib, "Escape").is_none());
        }
    }

    #[test]
    fn conditional_requests() {
        let v = Validators { etag: "\"a-1\"".into(), last_modified: "Sun, 29 Nov 2026 10:00:00 GMT".into() };
        let mut h = HeaderMap::new();
        h.insert(header::RANGE, HeaderValue::from_static("bytes=10-"));
        assert_eq!(decide(&h, 100, &v), Decision::Send { start: 10, len: 90, partial: true });
        h.insert(header::IF_RANGE, HeaderValue::from_static("\"other\""));
        assert_eq!(decide(&h, 100, &v), Decision::Send { start: 0, len: 100, partial: false });
        h.insert(header::IF_RANGE, HeaderValue::from_static("\"a-1\""));
        assert_eq!(decide(&h, 100, &v), Decision::Send { start: 10, len: 90, partial: true });
        // A date is not trusted (one-second resolution), even our own Last-Modified.
        h.insert(header::IF_RANGE, HeaderValue::from_static("Sun, 29 Nov 2026 10:00:00 GMT"));
        assert_eq!(decide(&h, 100, &v), Decision::Send { start: 0, len: 100, partial: false });
        // A weak ETag never validates a range.
        let weak = Validators { etag: "W/\"a-1\"".into(), last_modified: v.last_modified.clone() };
        h.insert(header::IF_RANGE, HeaderValue::from_static("W/\"a-1\""));
        assert_eq!(decide(&h, 100, &weak), Decision::Send { start: 0, len: 100, partial: false });
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("W/\"a-1\""));
        assert_eq!(decide(&h, 100, &v), Decision::NotModified);
    }
}
