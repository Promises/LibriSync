//! Authentication: the single admin user (argon2), cookie sessions, and the API key.
//!
//! Every `/api/*` route except the anonymous ones below needs a session cookie, the API
//! key (`X-Api-Key` header or `?apikey=` query) or a paired device's token
//! (`Authorization: Bearer`). `GET /ping` and the embedded web UI are anonymous.
//!
//! Device tokens may use only what the app uses ([`device_may`], an allow-list): the
//! library and its files, getting books onto the server, the device's own wants, the
//! store accounts and their sign-in flows, and the status, queue, history and events.

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use chrono::Duration;
use rand::RngCore;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::sync::OnceLock;
use tokio::sync::Semaphore;

use crate::authlimit::{Kind, Limited};
use crate::devices::{self, DeviceView};
use crate::error::ApiError;
use crate::net::Client;
use crate::state::AppState;
use crate::time;

pub const COOKIE: &str = "librisync_session";
pub const SESSION_DAYS: i64 = 30;
pub const MIN_PASSWORD: usize = 8;

/// `devices/pair` authenticates itself: the pairing code (or the API key) is the
/// credential, and every attempt is rate-limited there.
const ANONYMOUS: &[&str] = &["/api/v1/auth/state", "/api/v1/auth/setup", "/api/v1/auth/login", "/api/v1/devices/pair"];

/// Who is calling, attached to authenticated requests.
#[derive(Debug, Clone)]
pub struct Principal {
    /// The session's user; `None` when authenticated by API key or device token.
    pub user: Option<(i64, String)>,
    /// The paired device, when authenticated by its bearer token.
    pub device: Option<DeviceView>,
}

impl Principal {
    fn api_key() -> Self {
        Self { user: None, device: None }
    }

    /// The admin: a session or the API key, not a device.
    pub fn is_admin(&self) -> bool {
        self.device.is_none()
    }
}

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| anyhow::anyhow!("hashing password: {e}"))
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
        .unwrap_or(false)
}

/// Argon2 is deliberately expensive (~20 MB and tens of ms per hash); this many may
/// run at once, so a flood of login attempts queues instead of exhausting CPU and
/// memory.
const MAX_CONCURRENT_HASHES: usize = 2;

fn hash_permits() -> &'static Semaphore {
    static PERMITS: OnceLock<Semaphore> = OnceLock::new();
    PERMITS.get_or_init(|| Semaphore::new(MAX_CONCURRENT_HASHES))
}

/// Run an argon2 operation off the async threads, at most [`MAX_CONCURRENT_HASHES`] at
/// a time.
async fn limited<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> anyhow::Result<T> {
    let _permit = hash_permits().acquire().await.map_err(|e| anyhow::anyhow!("hash limiter closed: {e}"))?;
    tokio::task::spawn_blocking(f).await.map_err(|e| anyhow::anyhow!("hashing task failed: {e}"))
}

/// [`verify_password`], rate-limited (login, password change).
pub async fn verify_password_limited(password: &str, hash: &str) -> bool {
    let (password, hash) = (password.to_string(), hash.to_string());
    limited(move || verify_password(&password, &hash)).await.unwrap_or(false)
}

/// [`hash_password`], rate-limited (setup, password change, unknown-user login).
pub async fn hash_password_limited(password: &str) -> anyhow::Result<String> {
    let password = password.to_string();
    limited(move || hash_password(&password)).await?
}

/// Compare secrets without leaking where they differ.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub async fn user_count(pool: &SqlitePool) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(pool).await
}

pub async fn first_user(pool: &SqlitePool) -> sqlx::Result<Option<(i64, String, String)>> {
    sqlx::query_as("SELECT id, username, password_hash FROM users ORDER BY id LIMIT 1")
        .fetch_optional(pool)
        .await
}

pub async fn find_user(pool: &SqlitePool, username: &str) -> sqlx::Result<Option<(i64, String, String)>> {
    sqlx::query_as("SELECT id, username, password_hash FROM users WHERE username = ?")
        .bind(username)
        .fetch_optional(pool)
        .await
}

pub fn check_new_password(password: &str) -> Result<(), ApiError> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(ApiError::invalid_field("password", format!("must be at least {MIN_PASSWORD} characters")));
    }
    Ok(())
}

/// Create the admin user, only while none exists. Returns the new user id, or `None`
/// if a user was created concurrently.
pub async fn create_first_user(pool: &SqlitePool, username: &str, password: &str) -> anyhow::Result<Option<i64>> {
    let hash = hash_password_limited(password).await?;
    let id = sqlx::query(
        "INSERT INTO users (username, password_hash, created_at)
         SELECT ?, ?, ? WHERE NOT EXISTS (SELECT 1 FROM users)",
    )
    .bind(username)
    .bind(hash)
    .bind(time::now_str())
    .execute(pool)
    .await?;
    Ok((id.rows_affected() == 1).then(|| id.last_insert_rowid()))
}

pub async fn set_password(pool: &SqlitePool, user_id: i64, password: &str) -> anyhow::Result<()> {
    let hash = hash_password_limited(password).await?;
    sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
        .bind(hash)
        .bind(user_id)
        .execute(pool)
        .await?;
    // Changing the password signs out every other session.
    sqlx::query("DELETE FROM sessions WHERE user_id = ?")
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Start a session; returns the cookie token (only its hash is stored).
pub async fn create_session(pool: &SqlitePool, user_id: i64) -> sqlx::Result<String> {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let token = hex::encode(bytes);
    let now = time::now();
    sqlx::query("INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?, ?, ?, ?)")
        .bind(token_hash(&token))
        .bind(user_id)
        .bind(time::fmt(now))
        .bind(time::fmt(now + Duration::days(SESSION_DAYS)))
        .execute(pool)
        .await?;
    Ok(token)
}

pub async fn session_user(pool: &SqlitePool, token: &str) -> sqlx::Result<Option<(i64, String)>> {
    sqlx::query_as(
        "SELECT u.id, u.username FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = ? AND s.expires_at > ?",
    )
    .bind(token_hash(token))
    .bind(time::now_str())
    .fetch_optional(pool)
    .await
}

pub async fn delete_session(pool: &SqlitePool, token: &str) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
        .bind(token_hash(token))
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn prune_sessions(pool: &SqlitePool) -> sqlx::Result<u64> {
    Ok(sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
        .bind(time::now_str())
        .execute(pool)
        .await?
        .rows_affected())
}

/// Where the cookie applies: the URL base (`/librisync`, which by the cookie path rules
/// covers `/librisync` and everything under `/librisync/` but not `/librisyncfoo`), or
/// `/`. `Secure` when the request came over HTTPS (through a trusted proxy).
fn cookie_attributes(url_base: &str, secure: bool) -> String {
    let path = if url_base.is_empty() { "/" } else { url_base };
    let secure = if secure { "; Secure" } else { "" };
    format!("Path={path}; HttpOnly; SameSite=Lax{secure}")
}

pub fn session_cookie(token: &str, url_base: &str, secure: bool) -> HeaderValue {
    let v = format!("{COOKIE}={token}; {}; Max-Age={}", cookie_attributes(url_base, secure), SESSION_DAYS * 24 * 3600);
    HeaderValue::from_str(&v).unwrap_or_else(|_| HeaderValue::from_static(""))
}

pub fn clear_cookie(url_base: &str, secure: bool) -> HeaderValue {
    let v = format!("{COOKIE}=; {}; Max-Age=0", cookie_attributes(url_base, secure));
    HeaderValue::from_str(&v).unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// Characters of the first-run setup code: the pairing alphabet (no 0/O, 1/I/L).
const SETUP_CODE_LEN: usize = 16;

/// A new first-run setup code: 16 characters (~79 bits) from the pairing alphabet.
pub fn new_setup_code() -> String {
    (0..SETUP_CODE_LEN / devices::CODE_LEN).map(|_| devices::new_code()).collect()
}

/// `ABCD-EFGH-JKMN-PQRS`, for the log.
pub fn display_setup_code(code: &str) -> String {
    code.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
}

/// Does `typed` match the setup code (any case, dashes and spaces ignored)?
pub fn is_setup_code(app: &AppState, typed: &str) -> bool {
    let Some(code) = app.setup_code() else { return false };
    constant_time_eq(devices::normalize_code(typed).as_bytes(), code.as_bytes())
}

pub fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty())
}

pub fn api_key_from(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    if let Some(k) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        return Some(k.to_string());
    }
    uri.query().and_then(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(k, _)| k == "apikey")
            .map(|(_, v)| v.into_owned())
    })
}

/// Is `key` the API key?
pub fn is_api_key(app: &AppState, key: &str) -> bool {
    constant_time_eq(key.as_bytes(), app.api_key().as_bytes())
}

/// The `Authorization: Bearer <token>` value, if any.
pub fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = v.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then(|| token.to_string())
}

/// The outcome of [`authenticate`].
pub enum Auth {
    Ok(Principal),
    /// No credential, or an expired session cookie.
    Anonymous,
    /// A wrong API key or device token (counted and logged).
    Denied,
    /// The token of a device that was revoked. Answered `device_revoked` and **not**
    /// counted: an old phone polling with it is not guessing, and counting it would let
    /// one revoked phone lock out every device behind the same address (a home router).
    Revoked,
    /// Too many wrong ones from this address; the credential was not looked at.
    Limited(Limited),
}

impl Auth {
    pub fn principal(self) -> Option<Principal> {
        match self {
            Auth::Ok(p) => Some(p),
            _ => None,
        }
    }
}

/// Check an API key from `client`, counting a wrong one against its address.
pub fn check_api_key(app: &AppState, key: &str, client: &Client) -> Result<bool, Limited> {
    app.auth_limiter.check(Kind::ApiKey, client.ip)?;
    if is_api_key(app, key) {
        return Ok(true);
    }
    tracing::warn!("Invalid API key from {}", client.ip_str());
    app.auth_limiter.fail(Kind::ApiKey, client.ip);
    Ok(false)
}

/// Resolve the caller from the API key, a device token or the session cookie, in that
/// order. A bearer token that doesn't name a live device is refused even if a valid
/// cookie comes with it. Wrong keys and tokens count against the client's address
/// ([`crate::authlimit`]); a session cookie is not limited (an expired one is normal).
pub async fn authenticate(app: &AppState, headers: &HeaderMap, uri: &Uri, client: &Client) -> Auth {
    if let Some(key) = api_key_from(headers, uri) {
        return match check_api_key(app, &key, client) {
            Ok(true) => Auth::Ok(Principal::api_key()),
            Ok(false) => Auth::Denied,
            Err(l) => Auth::Limited(l),
        };
    }
    if let Some(token) = bearer_token(headers) {
        if let Err(l) = app.auth_limiter.check(Kind::DeviceToken, client.ip) {
            return Auth::Limited(l);
        }
        return match devices::token_state(&app.db, &token).await {
            Ok(devices::TokenState::Live(mut device)) => {
                devices::touch(&app.db, &mut device).await;
                Auth::Ok(Principal { user: None, device: Some(device) })
            }
            Ok(devices::TokenState::Revoked) => {
                tracing::debug!("Revoked device token from {}", client.ip_str());
                Auth::Revoked
            }
            Ok(devices::TokenState::Unknown) => {
                tracing::warn!("Invalid device token from {}", client.ip_str());
                app.auth_limiter.fail(Kind::DeviceToken, client.ip);
                Auth::Denied
            }
            Err(e) => {
                tracing::error!("Device lookup failed: {e}");
                Auth::Anonymous
            }
        };
    }
    let Some(token) = cookie_token(headers) else { return Auth::Anonymous };
    match session_user(&app.db, &token).await {
        Ok(Some(user)) => Auth::Ok(Principal { user: Some(user), device: None }),
        Ok(None) => Auth::Anonymous,
        Err(e) => {
            tracing::error!("Session lookup failed: {e}");
            Auth::Anonymous
        }
    }
}

pub fn is_anonymous(path: &str) -> bool {
    !path.starts_with("/api/") || ANONYMOUS.contains(&path)
}

/// Did this request come from our own pages? `Sec-Fetch-Site` (sent by every current
/// browser) must be `same-origin` or `none` (typed into the address bar); without it,
/// the `Origin` must name the host the request was sent to. A request with neither
/// header isn't trusted. `forwarded_host` is a trusted proxy's `X-Forwarded-Host`
/// ([`Client::forwarded_host`]); from anyone else that header is ignored.
pub fn same_origin(headers: &HeaderMap, forwarded_host: Option<&str>) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return matches!(site.to_str().map(str::to_ascii_lowercase).as_deref(), Ok("same-origin" | "none"));
    }
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else { return false };
    let Ok(origin) = url::Url::parse(origin) else { return false };
    let Some(host) = origin.host_str() else { return false };
    let authority = match origin.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    // Behind a reverse proxy that rewrites Host, the original host is forwarded.
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .into_iter()
        .chain(forwarded_host)
        .any(|h| h.trim().eq_ignore_ascii_case(&authority))
}

/// May a device token make this request (`path` relative to the URL base)? An
/// allow-list of what the app uses, so a new endpoint is admin-only until it is added
/// here: the library, its covers and files and device plans; getting books onto the
/// server; the device's own wants; the store accounts (list, change, remove, sync, clear a
/// cooldown) and the store sign-in flows (the owner can add an account from the phone);
/// providers, status, health, queue, history, wanted and the event stream.
///
/// Not: settings, the API key, the password, notifications, logs, tasks, device
/// administration and pairing codes, the LibriVox shelf, queue edits, skip/forget.
pub fn device_may(method: &Method, path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1") else { return true };
    let read = matches!(*method, Method::GET | Method::HEAD);
    let post = *method == Method::POST;
    let segs: Vec<&str> = rest.trim_start_matches('/').split('/').collect();
    match segs.as_slice() {
        ["system", "status"] | ["health"] | ["events"] | ["providers"] | ["queue"] | ["history"] | ["wanted"]
        | ["books"] | ["accounts"] | ["devices", "me"] => read,
        // Specific before the `["books", _]` wildcard: arms match in order.
        ["books", "download"] => post,
        ["books", _, "download"] => post,
        ["books", _] | ["books", _, "cover" | "files" | "archive.zip" | "device-plan"] | ["books", _, "files", _] => read,
        ["devices", "me", "wants"] => read || post,
        ["devices", "me", "wants", _] => *method == Method::DELETE,
        ["accounts", _] => read || matches!(*method, Method::PATCH | Method::DELETE),
        ["accounts", _, "sync" | "clear-cooldown"] => post,
        ["login", "audible", "device-code"] | ["login", "audible", "external"] | ["login", "credentials"] => post,
        ["login", "audible", "device-code", _] => read || *method == Method::DELETE,
        ["login", "audible", "external", _] => post,
        _ => false,
    }
}

/// Is this caller held to [`lockdown_may`] and the demo limits in the handlers: the
/// server is locked down and the caller is not a signed-in admin (the API key or a device).
pub fn restricted(app: &AppState, principal: &Principal) -> bool {
    app.cfg.lockdown && principal.user.is_none()
}

/// `403 locked_down` with `message`.
pub fn locked_down(message: &str) -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, "locked_down", message)
}

/// Under `LIBRISYNC_LOCKDOWN`, what the API key and paired devices may still do (`path`
/// relative to the URL base). Everything else needs a signed-in admin in the web UI.
///
/// Allowed: reading the library, books, covers, accounts, queue, history, status and the
/// event stream; fetching book files and device plans; getting a book onto the server;
/// the device's own wants; pairing (handled before this check). Refused: every account,
/// sign-in, sync, LibriVox-shelf, settings, API-key, notification, task, queue-edit,
/// skip/forget and device-administration change — and reading the logs or the device list.
pub fn lockdown_may(method: &Method, path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1") else { return true };
    let read = matches!(*method, Method::GET | Method::HEAD);
    let segs: Vec<&str> = rest.trim_start_matches('/').split('/').collect();
    match segs.as_slice() {
        ["system", "status"] | ["health"] | ["events"] | ["system", "tasks"] | ["providers"]
        | ["accounts"] | ["accounts", _] | ["books"] | ["wanted"] | ["queue"] | ["history"]
        | ["devices", "me"] => read,
        // Specific before the `["books", _]` wildcard: arms match in order.
        ["books", "download"] => *method == Method::POST,
        ["books", _, "download"] => *method == Method::POST,
        ["books", _] | ["books", _, "cover" | "files" | "archive.zip" | "device-plan"]
        | ["books", _, "files", _] => read,
        ["devices", "me", "wants"] => read || *method == Method::POST,
        // A QR of a fresh pairing link for the API key (paired devices are already kept
        // off `/devices/*` by `device_may`), so a reviewer can be sent one link to scan.
        ["devices", "pairing", "qr"] => read,
        ["devices", "me", "wants", _] => *method == Method::DELETE,
        _ => false,
    }
}

/// Middleware guarding `/api/*`.
///
/// A cookie-authenticated request that changes something must also pass
/// [`same_origin`] (CSRF): the session cookie is sent by the browser on cross-site
/// requests too, the API key and device tokens never are, so those are exempt.
pub async fn require_auth(State(app): State<AppState>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    if is_anonymous(&path) {
        return next.run(req).await;
    }
    let client = req.extensions().get::<Client>().cloned().unwrap_or_default();
    match authenticate(&app, req.headers(), req.uri(), &client).await {
        Auth::Ok(principal) => {
            let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
            if principal.user.is_some() && !safe && !same_origin(req.headers(), client.forwarded_host.as_deref()) {
                tracing::warn!("Refused a cross-site {} {path}", req.method());
                return ApiError::new(StatusCode::FORBIDDEN, "forbidden", "Cross-site request refused").into_response();
            }
            if principal.device.is_some() && !device_may(req.method(), &path) {
                return ApiError::forbidden("A paired device can't do this; use the web interface").into_response();
            }
            if restricted(&app, &principal) && !lockdown_may(req.method(), &path) {
                return locked_down(
                    "This server is in read-only demo mode: changes are disabled. Browsing, \
                     downloading and getting books onto the server still work.",
                )
                .into_response();
            }
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Auth::Limited(l) => ApiError::rate_limited(&l).into_response(),
        Auth::Anonymous | Auth::Denied => ApiError::unauthorized().into_response(),
        Auth::Revoked => ApiError::new(
            StatusCode::UNAUTHORIZED,
            "device_revoked",
            "This device was disconnected from the server. Pair it again to reconnect.",
        )
        .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_hash_and_verify() {
        let h = hash_password("correct horse").unwrap();
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong horse", &h));
        assert!(!verify_password("x", "not a hash"));
    }

    #[test]
    fn constant_time_comparison() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }

    #[test]
    fn reads_the_session_cookie_among_others() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("a=1; librisync_session=tok; b=2"));
        assert_eq!(cookie_token(&h).as_deref(), Some("tok"));
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("librisync_session="));
        assert_eq!(cookie_token(&h), None);
    }

    #[test]
    fn api_key_from_header_or_query() {
        let mut h = HeaderMap::new();
        let uri: Uri = "/api/v1/events?apikey=abc%20d".parse().unwrap();
        assert_eq!(api_key_from(&h, &uri).as_deref(), Some("abc d"));
        h.insert("x-api-key", HeaderValue::from_static("hdr"));
        assert_eq!(api_key_from(&h, &uri).as_deref(), Some("hdr"));
    }

    #[test]
    fn anonymous_paths() {
        assert!(is_anonymous("/ping"));
        assert!(is_anonymous("/"));
        assert!(is_anonymous("/assets/app.js"));
        assert!(is_anonymous("/api/v1/auth/state"));
        assert!(!is_anonymous("/api/v1/auth/logout"));
        assert!(!is_anonymous("/api/v1/books"));
        assert!(is_anonymous("/api/v1/devices/pair"));
        assert!(!is_anonymous("/api/v1/devices/pairing"));
    }

    #[test]
    fn bearer_tokens() {
        let mut h = HeaderMap::new();
        assert_eq!(bearer_token(&h), None);
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer  abc "));
        assert_eq!(bearer_token(&h).as_deref(), Some("abc"));
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert_eq!(bearer_token(&h), None);
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer "));
        assert_eq!(bearer_token(&h), None);
    }

    #[test]
    fn what_a_device_may_do() {
        let allowed = [
            (Method::GET, "/api/v1/system/status"),
            (Method::GET, "/api/v1/health"),
            (Method::GET, "/api/v1/providers"),
            (Method::GET, "/api/v1/events"),
            (Method::GET, "/api/v1/queue"),
            (Method::GET, "/api/v1/history"),
            (Method::GET, "/api/v1/wanted"),
            (Method::GET, "/api/v1/books"),
            (Method::GET, "/api/v1/books/B1"),
            (Method::HEAD, "/api/v1/books/B1/cover"),
            (Method::GET, "/api/v1/books/B1/files"),
            (Method::GET, "/api/v1/books/B1/files/Book.m4b"),
            (Method::HEAD, "/api/v1/books/B1/files/Book.m4b"),
            (Method::GET, "/api/v1/books/B1/archive.zip"),
            (Method::GET, "/api/v1/books/B1/device-plan"),
            (Method::POST, "/api/v1/books/B1/download"),
            (Method::POST, "/api/v1/books/download"),
            (Method::GET, "/api/v1/devices/me"),
            (Method::GET, "/api/v1/devices/me/wants"),
            (Method::POST, "/api/v1/devices/me/wants"),
            (Method::DELETE, "/api/v1/devices/me/wants/B1"),
            (Method::GET, "/api/v1/accounts"),
            (Method::GET, "/api/v1/accounts/a1"),
            (Method::PATCH, "/api/v1/accounts/a1"),
            (Method::DELETE, "/api/v1/accounts/a1"),
            (Method::POST, "/api/v1/accounts/a1/sync"),
            (Method::POST, "/api/v1/accounts/a1/clear-cooldown"),
            (Method::POST, "/api/v1/login/audible/device-code"),
            (Method::GET, "/api/v1/login/audible/device-code/s1"),
            (Method::DELETE, "/api/v1/login/audible/device-code/s1"),
            (Method::POST, "/api/v1/login/audible/external"),
            (Method::POST, "/api/v1/login/audible/external/s1"),
            (Method::POST, "/api/v1/login/credentials"),
            // Not the API: the web UI and `/ping` are anonymous anyway.
            (Method::GET, "/ping"),
            (Method::GET, "/"),
        ];
        for (m, p) in allowed {
            assert!(device_may(&m, p), "{m} {p}");
        }
        let denied = [
            (Method::POST, "/api/v1/auth/password"),
            (Method::POST, "/api/v1/auth/logout"),
            (Method::GET, "/api/v1/settings"),
            (Method::PUT, "/api/v1/settings"),
            (Method::POST, "/api/v1/settings/api-key/regenerate"),
            (Method::GET, "/api/v1/notifications"),
            (Method::POST, "/api/v1/notifications"),
            (Method::POST, "/api/v1/notifications/test"),
            (Method::PUT, "/api/v1/notifications/n1"),
            (Method::GET, "/api/v1/log"),
            (Method::GET, "/api/v1/system/tasks"),
            (Method::POST, "/api/v1/system/tasks/sync/run"),
            (Method::GET, "/api/v1/devices"),
            (Method::POST, "/api/v1/devices/pairing"),
            (Method::GET, "/api/v1/devices/pairing/qr"),
            (Method::DELETE, "/api/v1/devices/some-id"),
            (Method::DELETE, "/api/v1/devices/mean"),
            (Method::DELETE, "/api/v1/devices/me"),
            (Method::POST, "/api/v1/devices/me/wants/B1"),
            (Method::GET, "/api/v1/librivox/search"),
            (Method::POST, "/api/v1/librivox/books"),
            (Method::POST, "/api/v1/librivox/books/1/remove"),
            (Method::POST, "/api/v1/login/librivox"),
            (Method::DELETE, "/api/v1/queue/1"),
            (Method::POST, "/api/v1/queue/1/retry"),
            (Method::POST, "/api/v1/queue/1/move"),
            (Method::POST, "/api/v1/books/B1/skip"),
            (Method::POST, "/api/v1/books/B1/unskip"),
            (Method::POST, "/api/v1/books/B1/forget"),
            (Method::DELETE, "/api/v1/books/B1"),
            (Method::POST, "/api/v1/books"),
            (Method::GET, "/api/v1/books/download"),
            (Method::PUT, "/api/v1/accounts/a1"),
            (Method::GET, "/api/v1/accounts/a1/sync"),
            (Method::POST, "/api/v1/queue"),
            (Method::GET, "/api/v1/nope"),
            (Method::GET, "/api/v1"),
        ];
        for (m, p) in denied {
            assert!(!device_may(&m, p), "{m} {p}");
        }
    }
}
