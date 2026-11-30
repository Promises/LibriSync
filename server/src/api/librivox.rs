//! The LibriVox shelf: catalogue search, adding books by id or link, removing them.

use axum::extract::{Path, State};
use axum::response::Response;
use axum::Json;
use serde::Deserialize;

use super::no_content;
use crate::error::{ApiError, ApiResult, JsonBody, QueryParams};
use crate::librivox::{self, AddOutcome, CatalogBook, MAX_REFS};
use crate::state::AppState;

#[derive(Deserialize)]
pub struct SearchQuery {
    q: Option<String>,
    limit: Option<u32>,
}

pub async fn search(State(app): State<AppState>, QueryParams(q): QueryParams<SearchQuery>) -> ApiResult<Json<Vec<CatalogBook>>> {
    let query = q.q.unwrap_or_default();
    let query = query.trim();
    if query.is_empty() {
        return Err(ApiError::invalid_field("q", "must not be empty"));
    }
    if query.chars().count() > 200 {
        return Err(ApiError::invalid_field("q", "must be at most 200 characters"));
    }
    let limit = q.limit.unwrap_or(20);
    if !(1..=rust_core::providers::librivox::MAX_SEARCH_RESULTS).contains(&limit) {
        return Err(ApiError::invalid_field("limit", "must be between 1 and 50"));
    }
    match librivox::search(&app, query, limit).await? {
        Ok(books) => Ok(Json(books)),
        Err(e) => Err(ApiError::provider(format!("LibriVox search failed: {e}"))),
    }
}

#[derive(Deserialize)]
pub struct AddBody {
    refs: Vec<String>,
    #[serde(default)]
    download: bool,
}

pub async fn add(State(app): State<AppState>, JsonBody(b): JsonBody<AddBody>) -> ApiResult<Json<AddOutcome>> {
    let refs: Vec<String> = b.refs.into_iter().filter(|r| !r.trim().is_empty()).collect();
    if refs.is_empty() {
        return Err(ApiError::invalid_field("refs", "must name at least one book"));
    }
    if refs.len() > MAX_REFS {
        return Err(ApiError::invalid_field("refs", format!("at most {MAX_REFS} per request")));
    }
    if refs.iter().any(|r| r.len() > 2048) {
        return Err(ApiError::invalid_field("refs", "an entry is too long"));
    }
    Ok(Json(librivox::add_refs(&app, &refs, b.download).await?))
}

pub async fn remove(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    if librivox::remove(&app, &id).await? {
        Ok(no_content())
    } else {
        Err(ApiError::not_found("No such book on the LibriVox shelf"))
    }
}
