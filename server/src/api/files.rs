//! A downloaded book's files for the phone (CONNECTED_MODE.md "Files for the phone"):
//! the listing, single files with ranges, a stored zip of a multi-file book, and the
//! device plan that points the phone's download engine at them.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, Method, Uri};
use axum::response::Response;
use axum::{Extension, Json};
use rust_core::providers::{DownloadPart, DownloadPlan};
use serde::Serialize;

use super::books::{hide_other_devices, view_or_404};
use crate::auth::Principal;
use crate::books::BookView;
use crate::error::{ApiError, ApiResult};
use crate::files::{self, BookFolder, Decision, FileInfo, Validators};
use crate::net::Client;
use crate::state::AppState;
use crate::zipstream::{ZipEntry, ZipLayout};

#[derive(Serialize)]
pub struct FileView {
    name: String,
    size: u64,
}

#[derive(Serialize)]
pub struct FilesView {
    format: String,
    files: Vec<FileView>,
}

async fn folder_or_404(app: &AppState, id: &str) -> ApiResult<BookFolder> {
    files::book_folder(app, id)
        .await?
        .ok_or_else(|| ApiError::not_found("The server doesn't have this book's files"))
}

async fn list_folder(folder: &BookFolder) -> ApiResult<Vec<FileInfo>> {
    let dir = folder.dir.clone();
    files::blocking(move || files::list_dir(&dir))
        .await?
        .map_err(|e| ApiError::internal(format!("Could not read the book's folder: {e}")))
}

async fn audio_files(folder: &BookFolder) -> ApiResult<Vec<FileInfo>> {
    Ok(list_folder(folder).await?.into_iter().filter(FileInfo::is_audio).collect())
}

pub async fn list(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<FilesView>> {
    let folder = folder_or_404(&app, &id).await?;
    let files = audio_files(&folder).await?;
    Ok(Json(FilesView {
        format: folder.format,
        files: files.into_iter().map(|f| FileView { name: f.name, size: f.size }).collect(),
    }))
}

pub async fn file(
    State(app): State<AppState>,
    Path((id, name)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let folder = folder_or_404(&app, &id).await?;
    let dir = folder.dir.clone();
    let lookup = name.clone();
    let info = files::blocking(move || files::resolve_file(&dir, &lookup))
        .await?
        .ok_or_else(|| ApiError::not_found("No such file in this book"))?;
    let v = Validators::for_file(&info);
    let decision = files::decide(&headers, info.size, &v);
    // Open before answering, so a file that vanished is a 404, not a cut-off 200.
    let mut file = None;
    if let Decision::Send { len, .. } = decision {
        if len > 0 && method != Method::HEAD {
            file = Some(
                tokio::fs::File::open(&info.path)
                    .await
                    .map_err(|e| ApiError::internal(format!("Could not open {name}: {e}")))?,
            );
        }
    }
    let ct = files::content_type(&info.name);
    let disposition = Some(files::attachment(&info.name));
    Ok(files::respond(&method, decision, info.size, &v, &ct, disposition, move |start, len| {
        file.map(|f| file_body(f, start, len)).unwrap_or_default()
    }))
}

fn file_body(file: tokio::fs::File, start: u64, len: u64) -> axum::body::Body {
    use futures_util::TryStreamExt;
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let stream = futures_util::stream::once(async move {
        let mut file = file;
        file.seek(std::io::SeekFrom::Start(start)).await?;
        Ok::<_, std::io::Error>(tokio_util::io::ReaderStream::with_capacity(file.take(len), 64 * 1024))
    })
    .try_flatten();
    axum::body::Body::from_stream(stream)
}

/// The archive's entries: the audio files, then the cover if there is one.
fn archive_entries(all: Vec<FileInfo>) -> Vec<ZipEntry> {
    let (audio, other): (Vec<_>, Vec<_>) = all.into_iter().partition(FileInfo::is_audio);
    let cover = other.into_iter().find(|f| f.name.eq_ignore_ascii_case(files::COVER));
    audio
        .into_iter()
        .chain(cover)
        .map(|f| ZipEntry { name: f.name, path: f.path, size: f.size, mtime: f.mtime })
        .collect()
}

pub async fn archive(
    State(app): State<AppState>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let folder = folder_or_404(&app, &id).await?;
    let entries = archive_entries(list_folder(&folder).await?);
    if !entries.iter().any(|e| files::is_audio_name(&e.name)) {
        return Err(ApiError::not_found("The server doesn't have this book's files"));
    }
    let layout = Arc::new(ZipLayout::new(entries));
    let v = Validators { etag: layout.etag(), last_modified: httpdate::fmt_http_date(layout.last_modified()) };
    let decision = files::decide(&headers, layout.total(), &v);
    let base = folder.dir.file_name().and_then(|n| n.to_str()).unwrap_or(&id).to_string();
    let disposition = Some(files::attachment(&format!("{base}.zip")));
    let total = layout.total();
    Ok(files::respond(&method, decision, total, &v, "application/zip", disposition, move |start, len| {
        layout.stream(start, len)
    }))
}

#[derive(Serialize)]
pub struct DevicePlanView {
    plan: DownloadPlan,
    book: BookView,
}

/// The address the caller reached us on, URL base included: the external URL when set
/// (`LIBRISYNC_APPLICATION_URL`, else Settings → General), else a trusted proxy's
/// `X-Forwarded-Proto` / `X-Forwarded-Host`, else the request's own `Host` over http.
/// For the pairing QR only; device plans are server-relative ([`device_plan`]).
pub(super) fn public_base(app: &AppState, client: &Client, headers: &HeaderMap, uri: &Uri) -> ApiResult<String> {
    if let Some(url) = app.external_url() {
        return Ok(url);
    }
    let proto = client.forwarded_proto.as_deref().unwrap_or("http");
    let host = match &client.forwarded_host {
        Some(h) => h.clone(),
        None => headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_string)
            .or_else(|| uri.authority().map(|a| a.to_string()))
            .ok_or_else(|| ApiError::invalid("The request has no Host header"))?,
    }
    .to_ascii_lowercase();
    let valid = !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]_".contains(&b));
    if !valid {
        return Err(ApiError::invalid("The request's Host header is not a host name"));
    }
    Ok(format!("{proto}://{host}{}", app.cfg.url_base))
}

/// `GET /books/{id}/device-plan`: a plan the phone's download engine runs as-is.
///
/// Part URLs are server-relative (`/api/v1/books/…`, without the URL base) and carry no
/// headers: the phone resolves them under the server URL it paired with (base path
/// included) and adds its own token only there. An absolute URL built from the external
/// URL or proxy headers could, misconfigured, send the token to another address or over
/// cleartext, and would take a LAN-paired phone off the LAN.
pub async fn device_plan(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<DevicePlanView>> {
    if principal.device.is_none() {
        return Err(ApiError::forbidden("Only a paired device can ask for a device plan"));
    }
    let mut book = view_or_404(&app, &id).await?;
    hide_other_devices(&app, &principal, [&mut book]);
    if book.status != "downloaded" {
        return Err(ApiError::not_on_server("The server hasn't downloaded this book yet"));
    }
    let not_there = || ApiError::not_on_server("The book's files are no longer on the server");
    let folder = files::book_folder(&app, &id).await?.ok_or_else(not_there)?;
    let audio = audio_files(&folder).await?;
    let base = format!("/api/v1/books/{}", urlencoding::encode(&id));
    let part = match audio.as_slice() {
        [] => return Err(not_there()),
        [one] => DownloadPart::Plain {
            url: format!("{base}/files/{}", urlencoding::encode(&one.name)),
            headers: BTreeMap::new(),
            filename: one.name.clone(),
        },
        _ => DownloadPart::Zip { url: format!("{base}/archive.zip"), headers: BTreeMap::new() },
    };
    let plan = DownloadPlan {
        parts: vec![part],
        // The server's output is final: tagged, chaptered, in the chosen format.
        embed_metadata: false,
        chapters: Vec::new(),
        join_parts: false,
        licence_throttled: false,
    };
    Ok(Json(DevicePlanView { plan, book }))
}
