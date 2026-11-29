//! Devices and pairing, and a device's wants (CONNECTED_MODE.md).

use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::books::{enqueue_error, view_or_404};
use super::no_content;
use crate::auth::{self, Principal};
use crate::books::{self, BookQuery};
use crate::devices::{self, DeviceView};
use crate::error::{ApiError, ApiResult, JsonBody};
use crate::queue::{self, Priority};
use crate::state::AppState;

/// The client's socket address, when the server was started with connect info.
pub struct ClientIp(pub Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip())))
    }
}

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
    /// `LIBRISYNC_APPLICATION_URL` when set: the address to put in the QR code instead
    /// of the one the browser is on.
    url: Option<String>,
}

pub async fn create_pairing(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<PairingCode>> {
    require_admin(&principal)?;
    let (code, expires_at) = devices::create_pairing_code(&app.db).await?;
    tracing::info!("Pairing code issued (valid until {expires_at})");
    let url = Some(app.cfg.application_url.trim().trim_end_matches('/').to_string()).filter(|u| !u.is_empty());
    Ok(Json(PairingCode { code, expires_at, url }))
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
/// `?apikey=`, never the session cookie), buys a device token. Every attempt counts
/// against the rate limit before its credential is looked at.
pub async fn pair(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    uri: Uri,
    JsonBody(body): JsonBody<PairBody>,
) -> ApiResult<Response> {
    if let Err(wait) = app.pair_limiter.check(ip) {
        let secs = wait.as_secs().max(1).to_string();
        let err = ApiError::rate_limited("Too many pairing attempts; try again in a minute");
        return Ok(([(header::RETRY_AFTER, secs)], err).into_response());
    }
    let name = clean(body.name.as_deref(), "name", devices::NAME_MAX, true)?.unwrap_or_default();
    let platform = clean(body.platform.as_deref(), "platform", devices::PLATFORM_MAX, false)?
        .unwrap_or_else(|| "unknown".into());

    let how = if let Some(key) = auth::api_key_from(&headers, &uri) {
        if !auth::is_api_key(&app, &key) {
            tracing::warn!("Pairing refused: wrong API key (from {})", ip.map_or("?".into(), |i| i.to_string()));
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized", "Invalid API key"));
        }
        "the API key"
    } else {
        let code = clean(body.code.as_deref(), "code", 64, true)?.unwrap_or_default();
        if !devices::consume_code(&app.db, &code).await? {
            tracing::warn!("Pairing refused: unknown or expired code (from {})", ip.map_or("?".into(), |i| i.to_string()));
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized", "Invalid or expired pairing code"));
        }
        "a pairing code"
    };

    let (device, token) = devices::create_device(&app.db, &name, &platform).await?;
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
