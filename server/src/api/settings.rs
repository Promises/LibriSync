use axum::extract::State;
use axum::{Extension, Json};
use serde_json::json;

use crate::auth::Principal;
use crate::error::{ApiError, ApiResult, JsonBody};
use crate::settings::{self, Settings};
use crate::state::AppState;

/// Paired devices can't read settings ([`crate::auth::device_may`]); should that ever
/// change, they still must not see the API key, which would make them admin.
pub const MASK: &str = "********";

pub async fn get(State(app): State<AppState>, Extension(principal): Extension<Principal>) -> Json<Settings> {
    let mut s = app.settings();
    if !principal.is_admin() {
        s.general.api_key = MASK.to_string();
    }
    Json(s)
}

pub async fn put(State(app): State<AppState>, JsonBody(mut new): JsonBody<Settings>) -> ApiResult<Json<Settings>> {
    new.general.external_url_from_env = false;
    if app.cfg.application_url.is_some() {
        // The field shows the environment's value read-only; keep the user's own.
        new.general.external_url = app.stored_settings().general.external_url;
    }
    new.normalize();
    new.validate().map_err(|e| ApiError::invalid_field(e.field, e.message))?;
    let old = app.settings();
    settings::save(&app.db, &new).await?;
    app.set_settings(new.clone());
    if old.general.log_level != new.general.log_level {
        (app.set_log_level)(new.general.log_level.as_str());
    }
    tracing::info!("Settings updated");
    if old.audible.include_plus_catalog && !new.audible.include_plus_catalog {
        crate::backfill::drop_excluded_plus(&app).await?;
    } else if !old.audible.include_plus_catalog && new.audible.include_plus_catalog {
        // Plus titles are wanted again: let back-fill see them now, not in 15 minutes.
        let app = app.clone();
        tokio::spawn(async move { crate::backfill::run_once(&app).await });
    }
    // Concurrency, pacing, the window or the Plus switch may have changed.
    app.queue.wake();
    Ok(Json(app.settings()))
}

pub async fn regenerate_api_key(State(app): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let key = settings::generate_api_key();
    settings::store_api_key(&app.db, &key).await?;
    app.set_api_key(key.clone());
    tracing::info!("API key regenerated");
    Ok(Json(json!({ "apiKey": key })))
}
