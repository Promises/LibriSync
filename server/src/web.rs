//! The web UI, embedded from `server/web/dist` at build time. Unknown non-API paths
//! fall back to `index.html` so client-side routes work on reload.
//!
//! The build must succeed before the UI exists (`allow_missing`); the server then
//! answers UI routes with a short notice instead.
//!
//! The UI is built with relative asset paths (Vite `base: './'`), so one build works at
//! the root and under any URL base. `index.html` is rewritten as it is served: its
//! `./…` references become absolute under the base (so a deep link such as
//! `/librisync/activity/queue` still loads `/librisync/assets/…`), and a
//! `<meta name="librisync-base">` tells the app its base for the router, API calls,
//! the event stream and cover images. There is deliberately no `<base href>`: it would
//! turn the in-page `#section` links into navigations to the base.

use axum::extract::State;
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

use crate::error::ApiError;
use crate::state::AppState;

#[derive(RustEmbed)]
#[folder = "web/dist"]
#[allow_missing = true]
struct Assets;

fn file_response(path: &str) -> Option<Response> {
    let file = Assets::get(path)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    // Vite fingerprints everything under assets/; index.html must always revalidate.
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    Some(
        (
            [(header::CONTENT_TYPE, mime.as_ref().to_string()), (header::CACHE_CONTROL, cache.to_string())],
            file.data.into_owned(),
        )
            .into_response(),
    )
}

/// `index.html` for a URL base (`""` or `/librisync`; [`crate::net::normalize_url_base`]
/// guarantees it needs no escaping).
pub fn index_html(source: &str, base: &str) -> String {
    let html = source.replace("=\"./", &format!("=\"{base}/"));
    let meta = format!("<meta name=\"librisync-base\" content=\"{base}\" />\n  </head>");
    html.replacen("</head>", &meta, 1)
}

fn index_response(base: &str) -> Option<Response> {
    let file = Assets::get("index.html")?;
    let html = index_html(&String::from_utf8_lossy(&file.data), base);
    Some(
        (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")],
            html,
        )
            .into_response(),
    )
}

pub async fn serve(State(app): State<AppState>, uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return ApiError::not_found("No such API endpoint").into_response();
    }
    let base = app.cfg.url_base.as_str();
    if path.is_empty() || path == "index.html" {
        if let Some(r) = index_response(base) {
            return r;
        }
    } else if let Some(r) = file_response(path) {
        return r;
    }
    // A missing file with an extension is a real 404, not a client-side route.
    let last = path.rsplit('/').next().unwrap_or_default();
    if last.contains('.') && path != "index.html" {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    }
    index_response(base).unwrap_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "The LibriSync web UI is not included in this build. The API is available under /api/v1.",
        )
            .into_response()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_html_gets_absolute_asset_paths_and_the_base() {
        let built = r##"<html><head><link rel="icon" href="./favicon.svg" /><script type="module" crossorigin src="./assets/index-1.js"></script><link rel="stylesheet" href="./assets/index-1.css"></head><body><a href="#x">x</a></body></html>"##;
        let html = index_html(built, "/librisync");
        assert!(html.contains(r#"href="/librisync/favicon.svg""#), "{html}");
        assert!(html.contains(r#"src="/librisync/assets/index-1.js""#));
        assert!(html.contains(r#"href="/librisync/assets/index-1.css""#));
        assert!(html.contains(r#"<meta name="librisync-base" content="/librisync" />"#));
        assert!(html.contains(r##"href="#x""##), "in-page links are left alone");
        let root = index_html(built, "");
        assert!(root.contains(r#"src="/assets/index-1.js""#) && root.contains(r#"content="""#));
    }
}
