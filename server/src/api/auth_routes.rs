use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

use crate::auth::{self, Principal};
use crate::authlimit::{loggable_username, Kind};
use crate::error::{ApiError, ApiResult, JsonBody};
use crate::net::Client;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct Credentials {
    username: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Setup {
    username: String,
    password: String,
    /// The one-time code printed to the server log at start-up.
    #[serde(default)]
    setup_code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasswordChange {
    current_password: String,
    new_password: String,
}

pub async fn state(
    State(app): State<AppState>,
    client: Client,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Json<serde_json::Value>> {
    let setup_required = auth::user_count(&app.db).await? == 0;
    let principal = auth::authenticate(&app, &headers, &uri, &client).await.principal();
    // The user name only to the signed-in admin: not to the API key (on a demo server,
    // handed to reviewers) nor to a phone.
    let username = match &principal {
        Some(Principal { user: Some((_, name)), .. }) => Some(name.clone()),
        _ => None,
    };
    Ok(Json(json!({
        "setupRequired": setup_required,
        "authenticated": principal.is_some(),
        "username": username,
    })))
}

fn with_session(app: &AppState, client: &Client, token: &str) -> Response {
    let cookie = auth::session_cookie(token, &app.cfg.url_base, client.https);
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
}

/// `POST /auth/setup`: create the admin user, once, with the setup code from the log.
/// Anyone who can reach a fresh server could otherwise claim it.
pub async fn setup(State(app): State<AppState>, client: Client, JsonBody(c): JsonBody<Setup>) -> ApiResult<Response> {
    app.auth_limiter.check(Kind::SetupCode, client.ip).map_err(|l| ApiError::rate_limited(&l))?;
    if auth::user_count(&app.db).await? > 0 {
        return Err(ApiError::conflict("Setup is already complete"));
    }
    if !auth::is_setup_code(&app, &c.setup_code) {
        tracing::warn!("Invalid setup code from {}", client.ip_str());
        app.auth_limiter.fail(Kind::SetupCode, client.ip);
        return Err(ApiError::invalid_field("setupCode", "is not the setup code shown in the server log"));
    }
    let username = c.username.trim();
    if username.is_empty() || username.chars().count() > 64 {
        return Err(ApiError::invalid_field("username", "must be 1–64 characters"));
    }
    auth::check_new_password(&c.password)?;
    let Some(user_id) = auth::create_first_user(&app.db, username, &c.password).await? else {
        return Err(ApiError::conflict("Setup is already complete"));
    };
    app.clear_setup_code();
    tracing::info!("Created the admin user");
    let token = auth::create_session(&app.db, user_id).await?;
    Ok(with_session(&app, &client, &token))
}

pub async fn login(State(app): State<AppState>, client: Client, JsonBody(c): JsonBody<Credentials>) -> ApiResult<Response> {
    if auth::user_count(&app.db).await? == 0 {
        return Err(ApiError::setup_required());
    }
    let username = c.username.trim();
    app.auth_limiter.check_login(client.ip, username).map_err(|l| ApiError::rate_limited(&l))?;
    let user = auth::find_user(&app.db, username).await?;
    let ok = match &user {
        Some((_, _, hash)) => auth::verify_password_limited(&c.password, hash).await,
        // Hash anyway so an unknown username takes as long as a wrong password.
        None => {
            let _ = auth::hash_password_limited(&c.password).await;
            false
        }
    };
    match (ok, user) {
        (true, Some((id, _, _))) => {
            app.auth_limiter.succeed_login(client.ip, username);
            let token = auth::create_session(&app.db, id).await?;
            Ok(with_session(&app, &client, &token))
        }
        _ => {
            // fail2ban matches this line (README).
            tracing::warn!("Failed login for user '{}' from {}", loggable_username(username), client.ip_str());
            if app.auth_limiter.fail_login(client.ip, username) {
                tracing::warn!("Sign-in from {} locked out for a while after repeated failures", client.ip_str());
            }
            Err(ApiError::bad_credentials())
        }
    }
}

pub async fn logout(State(app): State<AppState>, client: Client, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(token) = auth::cookie_token(&headers) {
        auth::delete_session(&app.db, &token).await?;
    }
    let cookie = auth::clear_cookie(&app.cfg.url_base, client.https);
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

pub async fn password(
    State(app): State<AppState>,
    client: Client,
    Extension(principal): Extension<Principal>,
    JsonBody(body): JsonBody<PasswordChange>,
) -> ApiResult<Response> {
    let user = match principal.user {
        Some((id, _)) => sqlx::query_as::<_, (i64, String, String)>("SELECT id, username, password_hash FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&app.db)
            .await?,
        None => auth::first_user(&app.db).await?,
    };
    let Some((id, username, hash)) = user else { return Err(ApiError::setup_required()) };
    // A stolen session must not become a way to guess the password.
    app.auth_limiter.check_login(client.ip, &username).map_err(|l| ApiError::rate_limited(&l))?;
    if !auth::verify_password_limited(&body.current_password, &hash).await {
        tracing::warn!("Failed login for user '{}' from {}", loggable_username(&username), client.ip_str());
        app.auth_limiter.fail_login(client.ip, &username);
        return Err(ApiError::invalid_field("currentPassword", "is not correct"));
    }
    auth::check_new_password(&body.new_password).map_err(|_| {
        ApiError::invalid_field("newPassword", format!("must be at least {} characters", auth::MIN_PASSWORD))
    })?;
    auth::set_password(&app.db, id, &body.new_password).await?;
    // The caller's own session ended with the others; start a fresh one.
    let token = auth::create_session(&app.db, id).await?;
    Ok(with_session(&app, &client, &token))
}
