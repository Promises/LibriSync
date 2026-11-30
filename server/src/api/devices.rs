//! Devices and pairing, and a device's wants (CONNECTED_MODE.md).

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::books::{check_force, enqueue_error, view_or_404};
use super::no_content;
use crate::auth::{self, Principal};
use crate::authlimit::Kind;
use crate::books::{self, BookQuery};
use crate::devices::{self, DeviceView};
use crate::error::{ApiError, ApiResult, JsonBody};
use crate::net::Client;
use crate::queue::{self, Priority};
use crate::state::AppState;

fn device_of(p: &Principal) -> ApiResult<&DeviceView> {
    p.device.as_ref().ok_or_else(|| ApiError::forbidden("Only a paired device can do this"))
}

fn require_admin(p: &Principal) -> ApiResult<()> {
    if p.is_admin() {
        Ok(())
    } else {
        Err(ApiError::forbidden("A paired device can't manage devices"))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCode {
    code: String,
    expires_at: String,
    /// The external URL (`LIBRISYNC_APPLICATION_URL` or Settings → General) when set:
    /// the address to put in the QR code instead of the one the browser is on.
    url: Option<String>,
}

pub async fn create_pairing(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<PairingCode>> {
    require_admin(&principal)?;
    let (code, expires_at) = devices::create_pairing_code(&app.db).await?;
    tracing::info!("Pairing code issued (valid until {expires_at})");
    Ok(Json(PairingCode { code, expires_at, url: app.external_url() }))
}

/// `GET /devices/pairing/qr`: an SVG QR code of a fresh pairing link
/// (`librisync://pair?url=…&code=…`, as the web UI's Devices panel shows), for an admin
/// without the web UI — e.g. a link with `?apikey=` handed to a reviewer: open it, scan it
/// with the app. Every request issues a new single-use code (valid 10 minutes); the
/// response is never cached.
pub async fn pairing_qr(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    client: Client,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Response> {
    require_admin(&principal)?;
    let server_url = super::files::public_base(&app, &client, &headers, &uri)?;
    let (code, expires_at) = devices::create_pairing_code(&app.db).await?;
    let link = pairing_link(&server_url, &code);
    let svg = qrcode::QrCode::new(link.as_bytes())
        .map_err(|e| ApiError::internal(format!("QR code: {e}")))?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(320, 320)
        .quiet_zone(true)
        .build();
    tracing::info!("Pairing QR issued (valid until {expires_at})");
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "image/svg+xml"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        svg,
    )
        .into_response())
}

/// The link the app's QR scanner and `librisync://` deep link understand; parameters are
/// percent-encoded like the web UI's `encodeURIComponent`.
fn pairing_link(server_url: &str, code: &str) -> String {
    format!("librisync://pair?url={}&code={}", urlencoding::encode(server_url), urlencoding::encode(code))
}

#[cfg(test)]
pub(super) fn pairing_link_for_tests(server_url: &str, code: &str) -> String {
    pairing_link(server_url, code)
}

#[derive(Deserialize)]
pub struct PairBody {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    platform: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Paired {
    device_id: String,
    token: String,
}

fn clean(value: Option<&str>, field: &str, max: usize, required: bool) -> ApiResult<Option<String>> {
    let v = value.map(str::trim).unwrap_or_default();
    if v.is_empty() {
        return if required { Err(ApiError::invalid_field(field, "is required")) } else { Ok(None) };
    }
    if v.chars().count() > max {
        return Err(ApiError::invalid_field(field, format!("must be at most {max} characters")));
    }
    if v.chars().any(char::is_control) {
        return Err(ApiError::invalid_field(field, "must not contain control characters"));
    }
    Ok(Some(v.to_string()))
}

/// `POST /devices/pair` (anonymous): a pairing code, or the API key (`X-Api-Key` /
/// `?apikey=`, never the session cookie), buys a device token. Wrong codes and keys
/// count against the client's address ([`crate::authlimit`]); a limited address is
/// refused before its credential is looked at.
pub async fn pair(
    State(app): State<AppState>,
    client: Client,
    headers: HeaderMap,
    uri: Uri,
    JsonBody(body): JsonBody<PairBody>,
) -> ApiResult<Response> {
    let api_key = auth::api_key_from(&headers, &uri);
    let kind = if api_key.is_some() { Kind::ApiKey } else { Kind::PairingCode };
    app.auth_limiter.check(kind, client.ip).map_err(|l| ApiError::rate_limited(&l))?;
    let name = clean(body.name.as_deref(), "name", devices::NAME_MAX, true)?.unwrap_or_default();
    let platform = clean(body.platform.as_deref(), "platform", devices::PLATFORM_MAX, false)?
        .unwrap_or_else(|| "unknown".into());

    let (how, cap) = if let Some(key) = api_key {
        if !auth::check_api_key(&app, &key, &client).map_err(|l| ApiError::rate_limited(&l))? {
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized", "Invalid API key"));
        }
        ("the API key", Some(devices::MAX_API_KEY_DEVICES))
    } else {
        let code = clean(body.code.as_deref(), "code", 64, true)?.unwrap_or_default();
        if !devices::consume_code(&app.db, &code).await? {
            // fail2ban matches this line (README).
            tracing::warn!("Invalid pairing code from {}", client.ip_str());
            app.auth_limiter.fail(Kind::PairingCode, client.ip);
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized", "Invalid or expired pairing code"));
        }
        ("a pairing code", None)
    };

    // Only the API-key path is capped: a code is one admin-issued device each, while a
    // key (on a demo server, handed to reviewers) could otherwise mint devices forever.
    let Some((device, token)) = devices::create_device(&app.db, &name, &platform, cap).await? else {
        tracing::warn!("Refused API-key pairing from {}: {} devices already paired", client.ip_str(), devices::MAX_API_KEY_DEVICES);
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "too_many_devices",
            format!(
                "This server already has {} paired devices. Revoke some in Settings → Devices, or pair with a code.",
                devices::MAX_API_KEY_DEVICES
            ),
        ));
    };
    tracing::info!("Paired device '{}' ({}) with {how}", device.name, device.platform);
    app.hub.publish("device", &device);
    Ok(Json(Paired { device_id: device.id, token }).into_response())
}

pub async fn list(State(app): State<AppState>, Extension(principal): Extension<Principal>) -> ApiResult<Json<Vec<DeviceView>>> {
    require_admin(&principal)?;
    Ok(Json(devices::list(&app.db).await?))
}

pub async fn revoke(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    require_admin(&principal)?;
    if !devices::revoke(&app.db, &id).await? {
        return Err(ApiError::not_found("No such device"));
    }
    tracing::info!("Device {id} revoked");
    app.hub.publish("deviceRemoved", &json!({ "id": id }));
    Ok(no_content())
}

pub async fn me(Extension(principal): Extension<Principal>) -> ApiResult<Json<DeviceView>> {
    Ok(Json(device_of(&principal)?.clone()))
}

/// `DeviceWant` in API.md.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WantView {
    book_id: String,
    added_at: String,
    ready: bool,
    /// The book's `BookView.status`; `null` if it is no longer in the server's library.
    server_status: Option<String>,
}

async fn want_views(app: &AppState, wants: Vec<(String, String)>) -> ApiResult<Vec<WantView>> {
    if wants.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = wants.iter().map(|(b, _)| b.clone()).collect();
    let q = BookQuery {
        page_size: ids.len() as i64,
        ids: Some(ids),
        include_plus: app.settings().audible.include_plus_catalog,
        ..Default::default()
    };
    let (_, views) = books::list(&app.db, &q).await?;
    let status: std::collections::HashMap<String, String> = views.into_iter().map(|b| (b.id, b.status)).collect();
    Ok(wants
        .into_iter()
        .map(|(book_id, added_at)| {
            let server_status = status.get(&book_id).cloned();
            WantView { ready: server_status.as_deref() == Some("downloaded"), book_id, added_at, server_status }
        })
        .collect())
}

pub async fn wants(State(app): State<AppState>, Extension(principal): Extension<Principal>) -> ApiResult<Json<Vec<WantView>>> {
    let device = device_of(&principal)?;
    let wants = devices::wants(&app.db, &device.id).await?;
    Ok(Json(want_views(&app, wants).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WantBody {
    book_id: String,
    #[serde(default)]
    queue_on_server: bool,
    /// With `queueOnServer`: queue even while the account is cooling down (as
    /// `POST /books/{id}/download` with `force`).
    #[serde(default)]
    force: bool,
}

/// Add a want; with `queueOnServer`, also queue the book at manual priority unless the
/// server already has it. A refused queueing (e.g. `409 account_cooldown`) adds nothing.
pub async fn add_want(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    JsonBody(body): JsonBody<WantBody>,
) -> ApiResult<Json<WantView>> {
    let device = device_of(&principal)?;
    check_force(&app, &principal, body.force)?;
    let book = view_or_404(&app, &body.book_id).await?;
    if body.queue_on_server && book.status != "downloaded" {
        queue::enqueue(&app, &book.id, Priority::Manual, body.force).await.map_err(enqueue_error)?;
    }
    devices::add_want(&app.db, &device.id, &book.id).await?;
    app.hub.publish("wantChanged", &json!({ "deviceId": device.id, "bookId": book.id }));
    let wants = devices::wants(&app.db, &device.id).await?;
    let want = wants.into_iter().filter(|(b, _)| *b == book.id).collect();
    want_views(&app, want)
        .await?
        .pop()
        .map(Json)
        .ok_or_else(|| ApiError::internal("The want was not recorded"))
}

/// Idempotent: removing a want that isn't there is fine (the phone may retry).
pub async fn remove_want(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(book_id): Path<String>,
) -> ApiResult<Response> {
    let device = device_of(&principal)?;
    if devices::remove_want(&app.db, &device.id, &book_id).await? {
        app.hub.publish("wantChanged", &json!({ "deviceId": device.id, "bookId": book_id }));
    }
    Ok(no_content())
}
