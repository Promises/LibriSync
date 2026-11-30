//! Running behind a reverse proxy under a sub-path: the URL base, cookies, trusted
//! forwarded headers, failed-sign-in limits, the setup code and response hardening.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::router;
use crate::authlimit::FREE_FAILURES;
use crate::net::TrustedProxies;
use crate::state::AppState;
use crate::test_support::test_app_configured;

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn call(app: &AppState, req: Request<Body>) -> Resp {
    let resp = router(app.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    Resp { status, headers, body }
}

fn req(method: &str, uri: &str, headers: &[(&str, &str)], body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri).header("host", "librisync.local:8383");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    match body {
        Some(j) => b.header("content-type", "application/json").body(Body::from(j.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

fn from(mut r: Request<Body>, ip: [u8; 4]) -> Request<Body> {
    r.extensions_mut().insert(ConnectInfo(SocketAddr::from((ip, 50_000))));
    r
}

/// The nginx container's address on the Docker network in these tests.
const PROXY: [u8; 4] = [172, 18, 0, 2];

async fn behind_proxy() -> (AppState, tempfile::TempDir) {
    test_app_configured(Default::default(), |cfg| {
        cfg.url_base = "/librisync".into();
        cfg.trusted_proxies = TrustedProxies::parse("172.18.0.0/16").unwrap();
    })
    .await
}

async fn setup(app: &AppState, path: &str, headers: &[(&str, &str)], ip: [u8; 4]) -> Resp {
    let code = app.setup_code().unwrap();
    let body = json!({ "username": "admin", "password": "long enough", "setupCode": code });
    call(app, from(req("POST", path, headers, Some(body)), ip)).await
}

#[tokio::test]
async fn every_route_is_served_under_the_url_base_and_nothing_outside_it() {
    let (app, _dir) = behind_proxy().await;
    let key = app.api_key();

    let r = call(&app, req("GET", "/librisync/ping", &[], None)).await;
    assert_eq!((r.status, r.json()["status"].as_str()), (StatusCode::OK, Some("OK")));
    let r = call(&app, req("GET", "/librisync/api/v1/auth/state", &[], None)).await;
    assert_eq!((r.status, r.json()["setupRequired"].as_bool()), (StatusCode::OK, Some(true)));
    let r = call(&app, req("GET", "/librisync/api/v1/books", &[("x-api-key", &key)], None)).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = call(&app, req("GET", &format!("/librisync/api/v1/accounts?apikey={key}"), &[], None)).await;
    assert_eq!(r.status, StatusCode::OK, "the query survives the rewrite");
    assert_eq!(call(&app, req("GET", "/librisync/api/v1/books", &[], None)).await.status, StatusCode::UNAUTHORIZED);

    for outside in ["/", "/ping", "/api/v1/auth/state", "/settings", "/librisyncx", "/librisyncx/ping", "/assets/index.js"] {
        let r = call(&app, req("GET", outside, &[("x-api-key", &key)], None)).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{outside}");
        assert!(r.text().contains("/librisync/"), "{outside}: {}", r.text());
    }

    // The UI and deep links: the page (or, in a build without the UI, the notice that
    // replaces it) — never a 404. A missing asset is a 404.
    for page in ["/librisync", "/librisync/", "/librisync/settings", "/librisync/activity/queue"] {
        let r = call(&app, req("GET", page, &[], None)).await;
        match r.status {
            StatusCode::OK => {
                let html = r.text();
                assert!(html.contains(r#"<meta name="librisync-base" content="/librisync" />"#), "{page}");
                assert!(!html.contains("=\"./"), "{page}: every asset path is absolute");
                assert!(html.contains("\"/librisync/assets/"), "{page}");
            }
            StatusCode::SERVICE_UNAVAILABLE => assert!(r.text().contains("not included in this build")),
            other => panic!("{page}: {other}"),
        }
    }
    assert_eq!(call(&app, req("GET", "/librisync/assets/missing-123.js", &[], None)).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_event_stream_works_under_the_base() {
    let (app, _dir) = behind_proxy().await;
    let key = app.api_key();
    let resp = router(app.clone())
        .oneshot(req("GET", &format!("/librisync/api/v1/events?apikey={key}"), &[], None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let mut body = resp.into_body();
    app.hub.publish("health", &json!([]));
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), body.frame()).await.unwrap().unwrap().unwrap();
    let data = String::from_utf8_lossy(frame.data_ref().unwrap()).into_owned();
    assert!(data.contains("event: health"), "{data}");
}

#[tokio::test]
async fn responses_carry_the_security_headers() {
    let (app, _dir) = behind_proxy().await;
    for path in ["/librisync/ping", "/librisync/api/v1/books", "/nope", "/librisync/"] {
        let r = call(&app, req("GET", path, &[], None)).await;
        assert_eq!(r.header("x-content-type-options"), Some("nosniff"), "{path}");
        assert_eq!(r.header("referrer-policy"), Some("same-origin"), "{path}");
        assert_eq!(r.header("x-frame-options"), Some("DENY"), "{path}");
        assert_eq!(r.header("content-security-policy"), Some("frame-ancestors 'none'"), "{path}");
    }
}

#[tokio::test]
async fn request_bodies_are_capped() {
    let (app, _dir) = behind_proxy().await;
    let huge = json!({ "username": "a".repeat(super::MAX_BODY + 1), "password": "x" });
    let r = call(&app, req("POST", "/librisync/api/v1/auth/login", &[], Some(huge))).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn the_session_cookie_is_scoped_to_the_base_and_secure_over_https() {
    let (app, _dir) = behind_proxy().await;
    // Through the TLS proxy.
    let r = setup(&app, "/librisync/api/v1/auth/setup", &[("x-forwarded-proto", "https"), ("x-forwarded-for", "203.0.113.9")], PROXY).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.json());
    let cookie = r.header("set-cookie").unwrap().to_string();
    assert!(cookie.contains("; Path=/librisync;"), "{cookie}");
    assert!(cookie.contains("; Secure"), "{cookie}");

    // The same claim straight from the internet: not trusted, so not marked Secure.
    let login = json!({ "username": "admin", "password": "long enough" });
    let r = call(&app, from(req("POST", "/librisync/api/v1/auth/login", &[("x-forwarded-proto", "https")], Some(login.clone())), [198, 51, 100, 7])).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let cookie = r.header("set-cookie").unwrap().to_string();
    assert!(cookie.contains("; Path=/librisync;") && !cookie.contains("Secure"), "{cookie}");

    // Logout clears the same cookie.
    let session = cookie.split(';').next().unwrap().to_string();
    let r = call(
        &app,
        from(req("POST", "/librisync/api/v1/auth/logout", &[("cookie", &session), ("sec-fetch-site", "same-origin"), ("x-forwarded-proto", "https")], None), PROXY),
    )
    .await;
    let cleared = r.header("set-cookie").unwrap();
    assert!(cleared.starts_with("librisync_session=;") && cleared.contains("Path=/librisync;") && cleared.contains("Max-Age=0"), "{cleared}");
}

#[tokio::test]
async fn the_setup_code_is_required() {
    let (app, _dir) = behind_proxy().await;
    let code = app.setup_code().unwrap();
    assert_eq!(code.len(), 16);
    let body = |c: Option<&str>| {
        let mut b = json!({ "username": "admin", "password": "long enough" });
        if let Some(c) = c {
            b["setupCode"] = json!(c);
        }
        Some(b)
    };
    let path = "/librisync/api/v1/auth/setup";
    for wrong in [None, Some(""), Some("AAAA-BBBB-CCCC-DDDD")] {
        let r = call(&app, req("POST", path, &[], body(wrong))).await;
        assert_eq!((r.status, r.json()["field"].as_str()), (StatusCode::BAD_REQUEST, Some("setupCode")), "{wrong:?}");
    }
    assert_eq!(crate::auth::user_count(&app.db).await.unwrap(), 0, "nothing was created");

    // As printed in the log, typed in lower case: fine.
    let typed = crate::auth::display_setup_code(&code).to_lowercase();
    let r = call(&app, req("POST", path, &[], body(Some(&typed)))).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(app.setup_code(), None, "spent");
    let r = call(&app, req("POST", path, &[], body(Some(&typed)))).await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::CONFLICT, Some("conflict")));
}

#[tokio::test]
async fn guessing_the_setup_code_is_limited() {
    let (app, _dir) = behind_proxy().await;
    let attempt = || from(req("POST", "/librisync/api/v1/auth/setup", &[], Some(json!({ "username": "a", "password": "long enough", "setupCode": "nope" }))), [203, 0, 113, 9]);
    for _ in 0..FREE_FAILURES {
        assert_eq!(call(&app, attempt()).await.status, StatusCode::BAD_REQUEST);
    }
    assert_eq!(call(&app, attempt()).await.status, StatusCode::TOO_MANY_REQUESTS);
    // The owner, elsewhere, still can.
    assert_eq!(setup(&app, "/librisync/api/v1/auth/setup", &[], [192, 168, 1, 20]).await.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn failed_sign_ins_are_limited_by_the_forwarded_client_address() {
    let (app, _dir) = behind_proxy().await;
    assert_eq!(setup(&app, "/librisync/api/v1/auth/setup", &[], [192, 168, 1, 20]).await.status, StatusCode::NO_CONTENT);
    let login = |password: &str, xff: &str, peer: [u8; 4]| {
        from(
            req("POST", "/librisync/api/v1/auth/login", &[("x-forwarded-for", xff)], Some(json!({ "username": "admin", "password": password }))),
            peer,
        )
    };

    // An attacker behind the proxy: limited by its own address, which the proxy forwards.
    for _ in 0..FREE_FAILURES {
        assert_eq!(call(&app, login("guess", "203.0.113.9", PROXY)).await.status, StatusCode::UNAUTHORIZED);
    }
    let r = call(&app, login("guess", "203.0.113.9", PROXY)).await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited")));
    assert!(r.header("retry-after").is_some());
    // A forged left-most entry doesn't help: the right-most untrusted one counts.
    let r = call(&app, login("guess", "1.2.3.4, 203.0.113.9", PROXY)).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    // Even the right password waits on that address …
    assert_eq!(call(&app, login("long enough", "203.0.113.9", PROXY)).await.status, StatusCode::TOO_MANY_REQUESTS);
    // … while the admin, through the same proxy from home, signs in.
    assert_eq!(call(&app, login("long enough", "198.51.100.20", PROXY)).await.status, StatusCode::NO_CONTENT);

    // Straight from the internet, a forged X-Forwarded-For is ignored: rotating it
    // doesn't escape the limit on the real peer.
    for i in 0..FREE_FAILURES as u8 {
        let r = call(&app, login("guess", &format!("10.9.9.{i}"), [198, 51, 100, 66])).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let r = call(&app, login("guess", "10.9.9.200", [198, 51, 100, 66])).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_successful_sign_in_resets_the_address() {
    let (app, _dir) = behind_proxy().await;
    assert_eq!(setup(&app, "/librisync/api/v1/auth/setup", &[], [192, 168, 1, 20]).await.status, StatusCode::NO_CONTENT);
    let login = |password: &str| from(req("POST", "/librisync/api/v1/auth/login", &[], Some(json!({ "username": "admin", "password": password }))), [192, 168, 1, 20]);
    for _ in 0..FREE_FAILURES - 1 {
        assert_eq!(call(&app, login("typo")).await.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(call(&app, login("long enough")).await.status, StatusCode::NO_CONTENT);
    for _ in 0..FREE_FAILURES - 1 {
        assert_eq!(call(&app, login("typo")).await.status, StatusCode::UNAUTHORIZED, "the earlier typos were forgotten");
    }
}
