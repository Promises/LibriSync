//! Connected mode over HTTP: pairing, device tokens and their limits, book files with
//! ranges, the archive, device plans and wants.

use std::io::{Cursor, Read};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt;
use rust_core::providers::{DownloadPart, DownloadPlan};
use serde_json::{json, Value};
use tower::ServiceExt;

use super::router;
use crate::state::AppState;
use crate::test_support::{add_account, add_book, test_app, test_app_configured};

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
}

async fn call(app: &AppState, req: Request<Body>) -> Resp {
    let resp = router(app.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    Resp { status, headers, body }
}

fn req(method: &str, uri: &str, auth: &[(&str, &str)], body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri).header("host", "librisync.local:8383");
    for (k, v) in auth {
        b = b.header(*k, *v);
    }
    match body {
        Some(j) => b.header("content-type", "application/json").body(Body::from(j.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

fn from_ip(mut r: Request<Body>, ip: [u8; 4]) -> Request<Body> {
    r.extensions_mut().insert(ConnectInfo(SocketAddr::from((ip, 50_000))));
    r
}

async fn admin(app: &AppState, method: &str, uri: &str, body: Option<Value>) -> Resp {
    let key = app.api_key();
    call(app, req(method, uri, &[("x-api-key", &key)], body)).await
}

async fn device(app: &AppState, token: &str, method: &str, uri: &str, body: Option<Value>) -> Resp {
    let bearer = format!("Bearer {token}");
    call(app, req(method, uri, &[("authorization", &bearer)], body)).await
}

async fn new_code(app: &AppState) -> String {
    let r = admin(app, "POST", "/api/v1/devices/pairing", None).await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert!(crate::time::parse(j["expiresAt"].as_str().unwrap()).is_some());
    j["code"].as_str().unwrap().to_string()
}

/// Pair a device with a fresh code; returns `(deviceId, token)`.
async fn pair(app: &AppState, name: &str) -> (String, String) {
    let code = new_code(app).await;
    let r = call(app, req("POST", "/api/v1/devices/pair", &[], Some(json!({ "code": code, "name": name, "platform": "android" })))).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let j = r.json();
    (j["deviceId"].as_str().unwrap().to_string(), j["token"].as_str().unwrap().to_string())
}

/// A book the server has downloaded into `Author/<title>/` with these files.
async fn downloaded_book(app: &AppState, id: &str, files: &[(&str, &[u8])]) -> PathBuf {
    add_account(app, "acct", "librofm").await;
    add_book(app, "acct", "librofm", id, &format!("Title {id}")).await;
    let rel = format!("Author/Title {id}");
    let dir = app.cfg.library_dir.join(&rel);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, content) in files {
        std::fs::write(dir.join(name), content).unwrap();
    }
    let format = if files.iter().any(|(n, _)| n.ends_with(".mp3")) { "mp3" } else { "m4b" };
    sqlx::query(
        "INSERT INTO downloads (book_id, account_id, provider, output_path, format, downloaded_at)
         VALUES (?, 'acct', 'librofm', ?, ?, '2026-11-29T10:00:00.000Z')",
    )
    .bind(id)
    .bind(&rel)
    .bind(format)
    .execute(&app.db)
    .await
    .unwrap();
    dir
}

fn audio(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 256) as u8).collect()
}

#[tokio::test]
async fn a_pairing_code_buys_one_device_token_once() {
    let (app, _dir) = test_app().await;
    let mut events = app.hub.subscribe();
    let code = new_code(&app).await;
    assert_eq!(code.len(), 8);

    // A bad body is refused without spending the code.
    let r = call(&app, req("POST", "/api/v1/devices/pair", &[], Some(json!({ "code": code })))).await;
    assert_eq!((r.status, r.json()["field"].as_str()), (StatusCode::BAD_REQUEST, Some("name")));

    // Lower case with a dash is the same code.
    let typed = format!("{}-{}", &code[..4], &code[4..]).to_lowercase();
    let r = call(&app, req("POST", "/api/v1/devices/pair", &[], Some(json!({ "code": typed, "name": "Pixel 6", "platform": "android" })))).await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    let token = j["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 64);
    assert_eq!(j.as_object().unwrap().len(), 2, "exactly {{deviceId, token}}: {j}");
    let ev = events.try_recv().unwrap();
    assert_eq!(ev.name, "device");

    // Single use.
    let r = call(&app, req("POST", "/api/v1/devices/pair", &[], Some(json!({ "code": code, "name": "Thief" })))).await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("unauthorized")));

    // Only the hash is stored.
    let stored: Vec<String> = sqlx::query_scalar("SELECT token_hash FROM devices").fetch_all(&app.db).await.unwrap();
    assert_eq!(stored, vec![crate::devices::sha256_hex(&token)]);

    // The token works, and says who it is.
    let r = device(&app, &token, "GET", "/api/v1/devices/me", None).await;
    assert_eq!(r.status, StatusCode::OK);
    let me = r.json();
    assert_eq!((me["name"].as_str(), me["platform"].as_str()), (Some("Pixel 6"), Some("android")));
    assert_eq!(me["id"], j["deviceId"]);
    assert!(me["lastSeen"].is_string());

    let r = admin(&app, "GET", "/api/v1/devices", None).await;
    assert_eq!(r.json().as_array().unwrap().len(), 1);
    assert_eq!(r.json()[0]["createdAt"], me["createdAt"]);
}

#[tokio::test]
async fn an_expired_or_unknown_code_is_refused() {
    let (app, _dir) = test_app().await;
    let code = new_code(&app).await;
    sqlx::query("UPDATE pairing_codes SET expires_at = '2020-01-01T00:00:00.000Z'").execute(&app.db).await.unwrap();
    for c in [code.as_str(), "ABCDEFGH", "short"] {
        let r = call(&app, req("POST", "/api/v1/devices/pair", &[], Some(json!({ "code": c, "name": "P" })))).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{c}");
    }
    let r = call(&app, req("POST", "/api/v1/devices/pair", &[], Some(json!({ "name": "P" })))).await;
    assert_eq!((r.status, r.json()["field"].as_str()), (StatusCode::BAD_REQUEST, Some("code")));
}

#[tokio::test]
async fn the_api_key_can_pair_instead_of_a_code_but_a_session_cannot() {
    let (app, _dir) = test_app().await;
    let key = app.api_key();
    let body = || Some(json!({ "name": "Pixel 10 Pro", "platform": "android" }));
    let r = call(&app, req("POST", "/api/v1/devices/pair", &[("x-api-key", &key)], body())).await;
    assert_eq!(r.status, StatusCode::OK);
    let token = r.json()["token"].as_str().unwrap().to_string();
    assert_eq!(device(&app, &token, "GET", "/api/v1/devices/me", None).await.status, StatusCode::OK);

    let r = call(&app, req("POST", &format!("/api/v1/devices/pair?apikey={key}"), &[], body())).await;
    assert_eq!(r.status, StatusCode::OK);

    let r = call(&app, req("POST", "/api/v1/devices/pair", &[("x-api-key", "wrong")], body())).await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("unauthorized")));

    // A session cookie is not the API-key path: without a code there is nothing to check.
    let code = app.setup_code().unwrap();
    let setup = call(&app, req("POST", "/api/v1/auth/setup", &[], Some(json!({ "username": "admin", "password": "long enough", "setupCode": code })))).await;
    let cookie = setup.header("set-cookie").unwrap().split(';').next().unwrap().to_string();
    let r = call(&app, req("POST", "/api/v1/devices/pair", &[("cookie", &cookie), ("sec-fetch-site", "same-origin")], body())).await;
    assert_eq!((r.status, r.json()["field"].as_str()), (StatusCode::BAD_REQUEST, Some("code")));
    assert_eq!(admin(&app, "GET", "/api/v1/devices", None).await.json().as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn wrong_pairing_codes_and_keys_are_limited_per_address() {
    use crate::authlimit::FREE_FAILURES;
    let (app, _dir) = test_app().await;
    let attempt = |ip: [u8; 4], key: Option<&str>| {
        let auth: Vec<(&str, &str)> = key.map(|k| vec![("x-api-key", k)]).unwrap_or_default();
        let body = if key.is_some() { json!({ "name": "P" }) } else { json!({ "code": "ABCDEFGH", "name": "P" }) };
        from_ip(req("POST", "/api/v1/devices/pair", &auth, Some(body)), ip)
    };
    let home = [192, 168, 1, 5];
    for _ in 0..FREE_FAILURES {
        assert_eq!(call(&app, attempt(home, None)).await.status, StatusCode::UNAUTHORIZED);
    }
    let r = call(&app, attempt(home, None)).await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited")));
    assert!(r.header("retry-after").unwrap().parse::<u64>().unwrap() >= 1);

    // Wrong API keys count separately, then the right key waits too: once an address
    // is limited, its key is not looked at.
    for _ in 0..FREE_FAILURES {
        assert_eq!(call(&app, attempt(home, Some("wrong"))).await.status, StatusCode::UNAUTHORIZED);
    }
    let key = app.api_key();
    assert_eq!(call(&app, attempt(home, Some(&key))).await.status, StatusCode::TOO_MANY_REQUESTS);
    // A wrong key on any other route counts the same way.
    let r = call(&app, from_ip(req("GET", "/api/v1/books", &[("x-api-key", &key)], None), home)).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);

    // Another address is not affected.
    assert_eq!(call(&app, attempt([10, 0, 0, 1], Some(&key))).await.status, StatusCode::OK);
    let r = call(&app, from_ip(req("GET", "/api/v1/books", &[("x-api-key", &key)], None), [10, 0, 0, 1])).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn wrong_device_tokens_are_limited_per_address() {
    use crate::authlimit::FREE_FAILURES;
    let (app, _dir) = test_app().await;
    let (_, token) = pair(&app, "Pixel 6").await;
    let with = |t: &str, ip: [u8; 4]| from_ip(req("GET", "/api/v1/devices/me", &[("authorization", &format!("Bearer {t}"))], None), ip);
    for _ in 0..FREE_FAILURES {
        assert_eq!(call(&app, with("forged", [203, 0, 113, 9])).await.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(call(&app, with("forged", [203, 0, 113, 9])).await.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(call(&app, with(&token, [198, 51, 100, 1])).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_revoked_phone_polling_cannot_lock_out_the_others_behind_one_router() {
    use crate::authlimit::FREE_FAILURES;
    let (app, _dir) = test_app().await;
    let (old_id, old) = pair(&app, "Old phone").await;
    let (_, current) = pair(&app, "Pixel 10").await;
    assert_eq!(admin(&app, "DELETE", &format!("/api/v1/devices/{old_id}"), None).await.status, StatusCode::NO_CONTENT);

    // Both phones reach the server through the same home router address.
    let router = [192, 168, 2, 1];
    let with = |t: &str| from_ip(req("GET", "/api/v1/system/status", &[("authorization", &format!("Bearer {t}"))], None), router);
    for _ in 0..(FREE_FAILURES * 10) {
        let r = call(&app, with(&old)).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert_eq!(r.json()["error"], "device_revoked");
    }
    assert_eq!(call(&app, with(&current)).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_device_token_can_use_what_the_app_uses_and_nothing_else() {
    let (app, _dir) = test_app().await;
    let (id, token) = pair(&app, "Pixel 6").await;

    for uri in ["/api/v1/books", "/api/v1/accounts", "/api/v1/providers", "/api/v1/queue", "/api/v1/history", "/api/v1/wanted", "/api/v1/system/status", "/api/v1/health"] {
        assert_eq!(device(&app, &token, "GET", uri, None).await.status, StatusCode::OK, "{uri}");
    }
    // Store sign-in from the phone reaches the handler (here: refused for the input, not 403).
    let r = device(&app, &token, "POST", "/api/v1/login/credentials", Some(json!({ "provider": "nope" }))).await;
    assert_ne!(r.status, StatusCode::FORBIDDEN);
    // The CSRF check is for cookies only; the allow-list still applies.
    let r = device(&app, &token, "POST", "/api/v1/accounts/missing/sync", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    let denied = [
        ("GET", "/api/v1/settings".to_string(), None),
        ("PUT", "/api/v1/settings".into(), Some(json!({}))),
        ("POST", "/api/v1/settings/api-key/regenerate".into(), None),
        ("POST", "/api/v1/auth/password".into(), Some(json!({ "currentPassword": "x", "newPassword": "yyyyyyyy" }))),
        ("POST", "/api/v1/auth/logout".into(), None),
        ("GET", "/api/v1/devices".into(), None),
        ("POST", "/api/v1/devices/pairing".into(), None),
        ("GET", "/api/v1/devices/pairing/qr".into(), None),
        ("DELETE", format!("/api/v1/devices/{id}"), None),
        ("GET", "/api/v1/notifications".into(), None),
        ("POST", "/api/v1/notifications/test".into(), Some(json!({}))),
        ("GET", "/api/v1/log".into(), None),
        ("GET", "/api/v1/system/tasks".into(), None),
        ("POST", "/api/v1/system/tasks/clientProfiles/run".into(), None),
        ("POST", "/api/v1/librivox/books".into(), Some(json!({ "refs": ["817"] }))),
        ("POST", "/api/v1/login/librivox".into(), None),
        ("DELETE", "/api/v1/queue/1".into(), None),
        ("POST", "/api/v1/queue/1/retry".into(), None),
        ("POST", "/api/v1/books/B1/skip".into(), None),
        ("POST", "/api/v1/books/B1/forget".into(), None),
    ];
    for (m, uri, body) in denied {
        let r = device(&app, &token, m, &uri, body).await;
        assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{m} {uri}");
    }
    let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices WHERE revoked = 0").fetch_one(&app.db).await.unwrap();
    assert_eq!(live, 1, "the device was not revoked");

    // Unknown tokens, and device-only endpoints for the admin.
    assert_eq!(device(&app, "nope", "GET", "/api/v1/books", None).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(admin(&app, "GET", "/api/v1/devices/me", None).await.status, StatusCode::FORBIDDEN);
    assert_eq!(admin(&app, "GET", "/api/v1/devices/me/wants", None).await.status, StatusCode::FORBIDDEN);
    assert_eq!(admin(&app, "GET", "/api/v1/books/B1/device-plan", None).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn last_seen_is_written_at_most_once_a_minute() {
    let (app, _dir) = test_app().await;
    let (id, token) = pair(&app, "Pixel 6").await;
    let seen = || async {
        sqlx::query_scalar::<_, Option<String>>("SELECT last_seen FROM devices WHERE id = ?")
            .bind(&id)
            .fetch_one(&app.db)
            .await
            .unwrap()
    };
    assert_eq!(seen().await, None);
    device(&app, &token, "GET", "/api/v1/devices/me", None).await;
    let first = seen().await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    device(&app, &token, "GET", "/api/v1/devices/me", None).await;
    assert_eq!(seen().await.unwrap(), first);
    sqlx::query("UPDATE devices SET last_seen = '2026-01-01T00:00:00.000Z'").execute(&app.db).await.unwrap();
    device(&app, &token, "GET", "/api/v1/devices/me", None).await;
    assert!(seen().await.unwrap() > first);
}

#[tokio::test]
async fn revoking_a_device_ends_its_token_and_its_wants() {
    let (app, _dir) = test_app().await;
    downloaded_book(&app, "B1", &[("Book.m4b", b"audio")]).await;
    let (id, token) = pair(&app, "Pixel 6").await;
    let (_, other) = pair(&app, "Tablet").await;
    let r = device(&app, &token, "POST", "/api/v1/devices/me/wants", Some(json!({ "bookId": "B1" }))).await;
    assert_eq!(r.status, StatusCode::OK);

    assert_eq!(admin(&app, "DELETE", &format!("/api/v1/devices/{id}"), None).await.status, StatusCode::NO_CONTENT);
    assert_eq!(device(&app, &token, "GET", "/api/v1/devices/me", None).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(device(&app, &other, "GET", "/api/v1/devices/me", None).await.status, StatusCode::OK);
    let wants: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device_wants").fetch_one(&app.db).await.unwrap();
    assert_eq!(wants, 0);
    let list = admin(&app, "GET", "/api/v1/devices", None).await.json();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["name"], "Tablet");
    assert_eq!(admin(&app, "DELETE", &format!("/api/v1/devices/{id}"), None).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn book_files_are_listed_and_served_with_ranges() {
    let (app, _dir) = test_app().await;
    let data = audio(1000);
    downloaded_book(&app, "B1", &[("Book.m4b", &data), ("cover.jpg", b"jpg"), ("desc.txt", b"d")]).await;
    let (_, token) = pair(&app, "Pixel 6").await;

    let r = device(&app, &token, "GET", "/api/v1/books/B1/files", None).await;
    assert_eq!(r.json(), json!({ "format": "m4b", "files": [{ "name": "Book.m4b", "size": 1000 }] }));

    let bearer = format!("Bearer {token}");
    let get = |extra: Vec<(&'static str, String)>| {
        let mut h: Vec<(&str, &str)> = vec![("authorization", bearer.as_str()), ("accept-encoding", "gzip")];
        h.extend(extra.iter().map(|(k, v)| (*k, v.as_str())));
        req("GET", "/api/v1/books/B1/files/Book.m4b", &h, None)
    };
    let r = call(&app, get(vec![])).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body, data);
    assert_eq!(r.header("content-length"), Some("1000"));
    assert_eq!(r.header("accept-ranges"), Some("bytes"));
    assert_eq!(r.header("content-type"), Some("audio/mp4"));
    assert_eq!(r.header("content-encoding"), None, "never gzipped");
    let etag = r.header("etag").unwrap().to_string();
    assert!(r.header("last-modified").is_some());

    let r = call(&app, get(vec![("range", "bytes=100-199".into())])).await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.header("content-range"), Some("bytes 100-199/1000"));
    assert_eq!(r.header("content-length"), Some("100"));
    assert_eq!(r.body, data[100..200]);

    let r = call(&app, get(vec![("range", "bytes=900-".into()), ("if-range", etag.clone())])).await;
    assert_eq!((r.status, r.body.len()), (StatusCode::PARTIAL_CONTENT, 100));
    let r = call(&app, get(vec![("range", "bytes=900-".into()), ("if-range", "\"stale\"".into())])).await;
    assert_eq!((r.status, r.body.len()), (StatusCode::OK, 1000), "a changed file restarts from 0");

    let r = call(&app, get(vec![("range", "bytes=1000-".into())])).await;
    assert_eq!(r.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(r.header("content-range"), Some("bytes */1000"));

    let r = call(&app, get(vec![("if-none-match", etag)])).await;
    assert_eq!((r.status, r.body.len()), (StatusCode::NOT_MODIFIED, 0));

    let r = call(&app, req("HEAD", "/api/v1/books/B1/files/Book.m4b", &[("authorization", &bearer)], None)).await;
    assert_eq!((r.status, r.header("content-length"), r.body.len()), (StatusCode::OK, Some("1000"), 0));

    // Any authenticated caller may fetch files; anonymous may not.
    assert_eq!(admin(&app, "GET", "/api/v1/books/B1/files/cover.jpg", None).await.body, b"jpg");
    let r = call(&app, req("GET", "/api/v1/books/B1/files/Book.m4b", &[], None)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn files_outside_the_book_folder_are_never_served() {
    let (app, dir) = test_app().await;
    let book = downloaded_book(&app, "B1", &[("Book.m4b", b"audio"), (".secret", b"x")]).await;
    std::fs::write(dir.path().join("config").join("outside.txt"), b"secret").unwrap();
    std::fs::write(book.parent().unwrap().join("sibling.m4b"), b"other book").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path().join("config").join("server.db"), book.join("link.m4b")).unwrap();

    let key = app.api_key();
    for name in [
        "..%2Fsibling.m4b",
        "..%2F..%2F..%2Fconfig%2Foutside.txt",
        "%2E%2E",
        ".secret",
        "link.m4b",
        "missing.m4b",
        "Book.m4b%00.txt",
    ] {
        let r = call(&app, req("GET", &format!("/api/v1/books/B1/files/{name}"), &[("x-api-key", &key)], None)).await;
        assert!(matches!(r.status, StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST), "{name}: {}", r.status);
        assert_ne!(r.body, b"secret");
    }
    let r = call(&app, req("GET", "/api/v1/books/B1/files/../../../config/outside.txt", &[("x-api-key", &key)], None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // The symlink is not listed either.
    let r = admin(&app, "GET", "/api/v1/books/B1/files", None).await;
    assert_eq!(r.json()["files"], json!([{ "name": "Book.m4b", "size": 5 }]));

    // A download record pointing out of the library serves nothing.
    sqlx::query("UPDATE downloads SET output_path = '../config' WHERE book_id = 'B1'").execute(&app.db).await.unwrap();
    assert_eq!(admin(&app, "GET", "/api/v1/books/B1/files", None).await.status, StatusCode::NOT_FOUND);
    assert_eq!(admin(&app, "GET", "/api/v1/books/B1/files/outside.txt", None).await.status, StatusCode::NOT_FOUND);
    // And a book that isn't downloaded has no files.
    add_book(&app, "acct", "librofm", "B2", "Two").await;
    assert_eq!(admin(&app, "GET", "/api/v1/books/B2/files", None).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_multi_file_book_streams_as_a_stored_zip() {
    let (app, _dir) = test_app().await;
    let one = audio(70_000);
    downloaded_book(
        &app,
        "B1",
        &[("01 - One.mp3", &one), ("02 - Två.mp3", b"two"), ("cover.jpg", b"jpg"), ("desc.txt", b"text"), ("metadata.opf", b"<x/>")],
    )
    .await;
    let (_, token) = pair(&app, "Pixel 6").await;

    let r = device(&app, &token, "GET", "/api/v1/books/B1/archive.zip", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), Some("application/zip"));
    assert_eq!(r.header("content-length").unwrap().parse::<usize>().unwrap(), r.body.len());
    assert!(r.header("content-disposition").unwrap().contains("Title B1.zip"));
    let mut zip = zip::ZipArchive::new(Cursor::new(r.body.clone())).unwrap();
    let mut entries = Vec::new();
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).unwrap();
        assert_eq!(f.compression(), zip::CompressionMethod::Stored);
        let mut data = Vec::new();
        f.read_to_end(&mut data).unwrap();
        entries.push((f.name().unwrap().to_string(), data));
    }
    assert_eq!(
        entries,
        vec![
            ("01 - One.mp3".to_string(), one.clone()),
            ("02 - Två.mp3".to_string(), b"two".to_vec()),
            ("cover.jpg".to_string(), b"jpg".to_vec()),
        ],
        "audio in playback order plus the cover; other sidecars stay on the server"
    );

    // Ranges of the archive line up with the whole.
    let bearer = format!("Bearer {token}");
    let ranged = req("GET", "/api/v1/books/B1/archive.zip", &[("authorization", &bearer), ("range", "bytes=50-69999")], None);
    let part = call(&app, ranged).await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.body, r.body[50..70_000]);
    let etag = r.header("etag").unwrap();
    let again = req("GET", "/api/v1/books/B1/archive.zip", &[("authorization", &bearer), ("if-none-match", etag)], None);
    assert_eq!(call(&app, again).await.status, StatusCode::NOT_MODIFIED);
}

fn plan_of(r: &Resp) -> DownloadPlan {
    serde_json::from_value(r.json()["plan"].clone()).expect("a rust-core DownloadPlan")
}

#[tokio::test]
async fn the_device_plan_points_the_phone_at_server_relative_files_without_a_token() {
    let (app, _dir) = test_app_configured(Default::default(), |cfg| {
        cfg.trusted_proxies = crate::net::TrustedProxies::parse("172.18.0.0/16").unwrap();
        cfg.application_url = Some("http://misconfigured.example.org".into());
    })
    .await;
    downloaded_book(&app, "B1", &[("Book.m4b", b"audio"), ("cover.jpg", b"jpg")]).await;
    downloaded_book(&app, "B2", &[("01 - A.mp3", b"a"), ("02 - B.mp3", b"b")]).await;
    add_book(&app, "acct", "librofm", "B3", "Not yet").await;
    let (_, token) = pair(&app, "Pixel 6").await;

    let r = device(&app, &token, "GET", "/api/v1/books/B1/device-plan", None).await;
    assert_eq!(r.status, StatusCode::OK);
    let raw = r.json();
    assert_eq!(raw["plan"]["parts"][0]["kind"], "plain");
    assert_eq!(raw["book"]["id"], "B1");
    assert_eq!(raw["book"]["status"], "downloaded");
    assert!(!r.body.windows(token.len()).any(|w| w == token.as_bytes()), "the token is not echoed");
    let plan = plan_of(&r);
    assert!(!plan.join_parts && !plan.embed_metadata && plan.parts.len() == 1);
    let DownloadPart::Plain { url, headers, filename } = &plan.parts[0] else { panic!("{:?}", plan.parts) };
    // Relative to the server URL the phone paired with — not the external URL.
    assert_eq!(url, "/api/v1/books/B1/files/Book.m4b");
    assert_eq!(filename, "Book.m4b");
    assert!(headers.is_empty(), "the phone adds its own token: {headers:?}");

    // The URL works with the phone's token.
    assert_eq!(device(&app, &token, "GET", url, None).await.body, b"audio");

    // Through a TLS reverse proxy (a trusted one): forwarded headers don't change it.
    let bearer = format!("Bearer {token}");
    let proxied = req(
        "GET",
        "/api/v1/books/B2/device-plan",
        &[("authorization", &bearer), ("x-forwarded-proto", "https"), ("x-forwarded-host", "books.example.com")],
        None,
    );
    let r = call(&app, from_ip(proxied, [172, 18, 0, 2])).await;
    let plan = plan_of(&r);
    let DownloadPart::Zip { url, headers } = &plan.parts[0] else { panic!("{:?}", plan.parts) };
    assert_eq!(url, "/api/v1/books/B2/archive.zip");
    assert!(headers.is_empty());
    assert_eq!(r.json()["plan"]["parts"][0]["kind"], "zip");

    let r = device(&app, &token, "GET", "/api/v1/books/B3/device-plan", None).await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::CONFLICT, Some("not_on_server")));
    assert_eq!(device(&app, &token, "GET", "/api/v1/books/nope/device-plan", None).await.status, StatusCode::NOT_FOUND);

    // Files that went missing on disk: not on the server either.
    std::fs::remove_file(app.cfg.library_dir.join("Author/Title B1/Book.m4b")).unwrap();
    let r = device(&app, &token, "GET", "/api/v1/books/B1/device-plan", None).await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::CONFLICT, Some("not_on_server")));
}

#[tokio::test]
async fn under_a_url_base_plan_urls_are_relative_to_it() {
    let (app, _dir) = test_app_configured(Default::default(), |cfg| cfg.url_base = "/librisync".into()).await;
    downloaded_book(&app, "B 1", &[("Book One.m4b", b"audio")]).await;
    let code = admin(&app, "POST", "/librisync/api/v1/devices/pairing", None).await.json()["code"].as_str().unwrap().to_string();
    let r = call(&app, req("POST", "/librisync/api/v1/devices/pair", &[], Some(json!({ "code": code, "name": "P" })))).await;
    let token = r.json()["token"].as_str().unwrap().to_string();

    let r = device(&app, &token, "GET", "/librisync/api/v1/books/B%201/device-plan", None).await;
    let DownloadPart::Plain { url, headers, .. } = &plan_of(&r).parts[0] else { panic!() };
    // The phone resolves `/api/v1/…` under its server URL (`https://host/librisync`).
    assert_eq!(url, "/api/v1/books/B%201/files/Book%20One.m4b");
    assert!(headers.is_empty());
    let r = device(&app, &token, "GET", &format!("/librisync{url}"), None).await;
    assert_eq!((r.status, r.body.as_slice()), (StatusCode::OK, b"audio".as_slice()), "the plan's URL works under the base");
}

/// The address for the pairing QR (and nothing the phone's downloads depend on).
#[tokio::test]
async fn the_public_address_prefers_the_external_url_then_a_trusted_proxy_then_host() {
    use crate::net::Client;
    let (app, _dir) = test_app_configured(Default::default(), |cfg| cfg.url_base = "/librisync".into()).await;
    let uri: axum::http::Uri = "/api/v1/devices/pairing/qr".parse().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("host", "LibriSync.local:8383".parse().unwrap());

    let direct = Client::default();
    assert_eq!(super::files::public_base(&app, &direct, &headers, &uri).unwrap(), "http://librisync.local:8383/librisync");

    let proxied = Client {
        forwarded_proto: Some("https".into()),
        forwarded_host: Some("books.example.com".into()),
        https: true,
        ..Default::default()
    };
    assert_eq!(super::files::public_base(&app, &proxied, &headers, &uri).unwrap(), "https://books.example.com/librisync");

    let mut bad = HeaderMap::new();
    bad.insert("host", "evil.example/<x>".parse().unwrap());
    assert!(super::files::public_base(&app, &direct, &bad, &uri).is_err());

    // Set in the UI: used everywhere, trailing slash trimmed; a bad scheme is refused.
    let mut settings = admin(&app, "GET", "/librisync/api/v1/settings", None).await.json();
    assert_eq!(settings["general"]["externalUrl"], Value::Null);
    assert_eq!(settings["general"]["externalUrlFromEnv"], false);
    assert_eq!(admin(&app, "POST", "/librisync/api/v1/devices/pairing", None).await.json()["url"], Value::Null);
    settings["general"]["externalUrl"] = json!("ftp://nope");
    let r = admin(&app, "PUT", "/librisync/api/v1/settings", Some(settings.clone())).await;
    assert_eq!((r.status, r.json()["field"].as_str()), (StatusCode::BAD_REQUEST, Some("general.externalUrl")));
    settings["general"]["externalUrl"] = json!("https://bergen.example.net/librisync/");
    let r = admin(&app, "PUT", "/librisync/api/v1/settings", Some(settings)).await;
    assert_eq!(r.json()["general"]["externalUrl"], "https://bergen.example.net/librisync");
    assert_eq!(super::files::public_base(&app, &proxied, &headers, &uri).unwrap(), "https://bergen.example.net/librisync");
    let r = admin(&app, "POST", "/librisync/api/v1/devices/pairing", None).await;
    assert_eq!(r.json()["url"], "https://bergen.example.net/librisync");
    assert_eq!(app.external_url().as_deref(), Some("https://bergen.example.net/librisync"), "and notifications");
}

#[tokio::test]
async fn the_application_url_overrides_the_setting() {
    let (app, _dir) = test_app_configured(Default::default(), |cfg| {
        cfg.application_url = Some("https://librisync.example.org".into());
    })
    .await;
    // The environment overrides the setting, which shows it read-only.
    let mut settings = admin(&app, "GET", "/api/v1/settings", None).await.json();
    assert_eq!(settings["general"]["externalUrl"], "https://librisync.example.org");
    assert_eq!(settings["general"]["externalUrlFromEnv"], true);
    settings["general"]["externalUrl"] = json!("https://other.example.com");
    let r = admin(&app, "PUT", "/api/v1/settings", Some(settings)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["general"]["externalUrl"], "https://librisync.example.org");
    assert_eq!(admin(&app, "POST", "/api/v1/devices/pairing", None).await.json()["url"], "https://librisync.example.org");
}

async fn settle(app: &AppState) {
    crate::queue::dispatch::dispatch_once(app).await.unwrap();
    for _ in 0..200 {
        if app.queue.running_count() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("workers did not finish");
}

#[tokio::test]
async fn a_want_queues_the_book_and_turns_ready_when_the_server_has_it() {
    let (app, _dir) = test_app().await;
    add_account(&app, "acct", "librofm").await;
    add_book(&app, "acct", "librofm", "B1", "One").await;
    let (id, token) = pair(&app, "Pixel 6").await;
    let mut events = app.hub.subscribe();

    let r = device(&app, &token, "POST", "/api/v1/devices/me/wants", Some(json!({ "bookId": "B1", "queueOnServer": true }))).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let want = r.json();
    assert_eq!((want["bookId"].as_str(), want["ready"].as_bool()), (Some("B1"), Some(false)));
    assert_eq!(want["serverStatus"], "queued");
    let priority: i64 = sqlx::query_scalar("SELECT priority FROM queue WHERE book_id = 'B1'").fetch_one(&app.db).await.unwrap();
    assert_eq!(priority, crate::queue::Priority::Manual.as_i64());

    // Adding it again keeps one want and its time.
    let again = device(&app, &token, "POST", "/api/v1/devices/me/wants", Some(json!({ "bookId": "B1" }))).await.json();
    assert_eq!(again["addedAt"], want["addedAt"]);

    // The web UI sees who wants it.
    let book = admin(&app, "GET", "/api/v1/books/B1", None).await.json();
    assert_eq!(book["wantedBy"], json!([{ "deviceId": id, "name": "Pixel 6" }]));
    let page = admin(&app, "GET", "/api/v1/books", None).await.json();
    assert_eq!(page["items"][0]["wantedBy"][0]["name"], "Pixel 6");

    settle(&app).await;
    let mut ready_event = None;
    while let Ok(ev) = events.try_recv() {
        if ev.name == "deviceWant" {
            ready_event = Some(serde_json::from_str::<Value>(&ev.data).unwrap());
        }
    }
    assert_eq!(ready_event, Some(json!({ "deviceId": id, "bookId": "B1" })));
    let list = device(&app, &token, "GET", "/api/v1/devices/me/wants", None).await.json();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!((list[0]["ready"].as_bool(), list[0]["serverStatus"].as_str()), (Some(true), Some("downloaded")));

    // Once the phone has it, the want goes; removing it twice is fine.
    for _ in 0..2 {
        let r = device(&app, &token, "DELETE", "/api/v1/devices/me/wants/B1", None).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT);
    }
    assert_eq!(device(&app, &token, "GET", "/api/v1/devices/me/wants", None).await.json(), json!([]));
    assert_eq!(admin(&app, "GET", "/api/v1/books/B1", None).await.json()["wantedBy"], json!([]));

    // A want for a book the server already has doesn't queue a second download.
    let r = device(&app, &token, "POST", "/api/v1/devices/me/wants", Some(json!({ "bookId": "B1", "queueOnServer": true }))).await;
    assert_eq!(r.json()["ready"], true);
    let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue WHERE book_id = 'B1' AND state != 'completed'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(live, 0);

    let r = device(&app, &token, "POST", "/api/v1/devices/me/wants", Some(json!({ "bookId": "nope" }))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_want_queued_into_a_cooldown_is_refused_unless_forced() {
    let (app, _dir) = test_app().await;
    add_account(&app, "amzn:us", "audible").await;
    add_book(&app, "amzn:us", "audible", "B1", "One").await;
    sqlx::query("INSERT INTO licence_pacing (pacing_key, cooldown_until) VALUES ('amzn', '2099-01-01T00:00:00.000Z') ON CONFLICT(pacing_key) DO UPDATE SET cooldown_until = excluded.cooldown_until")
        .execute(&app.db)
        .await
        .unwrap();
    let (_, token) = pair(&app, "Pixel 6").await;
    let body = |force: bool| Some(json!({ "bookId": "B1", "queueOnServer": true, "force": force }));
    let r = device(&app, &token, "POST", "/api/v1/devices/me/wants", body(false)).await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::CONFLICT, Some("account_cooldown")));
    assert_eq!(device(&app, &token, "GET", "/api/v1/devices/me/wants", None).await.json(), json!([]));

    let r = device(&app, &token, "POST", "/api/v1/devices/me/wants", body(true)).await;
    assert_eq!((r.status, r.json()["serverStatus"].as_str()), (StatusCode::OK, Some("queued")));
}

#[tokio::test]
async fn lockdown_leaves_browsing_and_downloads_but_refuses_every_change_except_to_the_admin_session() {
    let (app, _dir) = test_app_configured(Default::default(), |cfg| cfg.lockdown = true).await;
    downloaded_book(&app, "B1", &[("Book.m4b", b"audio")]).await;
    let key = app.api_key();
    // Under lockdown a reviewer pairs with the API key (creating pairing codes is admin-only).
    let r = call(&app, req("POST", "/api/v1/devices/pair", &[("x-api-key", &key)], Some(json!({ "name": "Reviewer phone", "platform": "android" })))).await;
    assert_eq!(r.status, StatusCode::OK);
    let token = r.json()["token"].as_str().unwrap().to_string();

    // The API key and a paired phone may still browse, download and get books queued.
    for who in ["key", "device"] {
        let call_as = |method: &str, uri: &str, body: Option<Value>| {
            let auth: Vec<(&str, String)> = if who == "key" {
                vec![("x-api-key", key.clone())]
            } else {
                vec![("authorization", format!("Bearer {token}"))]
            };
            let auth: Vec<(&str, &str)> = auth.iter().map(|(k, v)| (*k, v.as_str())).collect();
            req(method, uri, &auth, body)
        };
        for (method, uri) in [
            ("GET", "/api/v1/books"),
            ("GET", "/api/v1/books/B1"),
            ("GET", "/api/v1/books/B1/files"),
            ("GET", "/api/v1/queue"),
            ("GET", "/api/v1/accounts"),
            ("GET", "/api/v1/system/status"),
        ] {
            let r = call(&app, call_as(method, uri, None)).await;
            assert_eq!(r.status, StatusCode::OK, "{who} {method} {uri}");
        }
        // Getting a book onto the server is allowed (it is already there: not 403).
        let r = call(&app, call_as("POST", "/api/v1/books/B1/download", Some(json!({})))).await;
        assert_ne!(r.status, StatusCode::FORBIDDEN, "{who} single download");
        let r = call(&app, call_as("POST", "/api/v1/books/download", Some(json!({ "ids": ["B1"] })))).await;
        assert_ne!(r.status, StatusCode::FORBIDDEN, "{who} bulk download");

        // Every change is refused, and so are the logs and the device list.
        for (method, uri, body) in [
            ("PUT", "/api/v1/settings", Some(json!({}))),
            ("POST", "/api/v1/settings/api-key/regenerate", None),
            ("POST", "/api/v1/login/credentials", Some(json!({ "provider": "chirp", "email": "a@b.c", "password": "x" }))),
            ("POST", "/api/v1/login/librivox", None),
            ("POST", "/api/v1/librivox/books", Some(json!({ "refs": ["817"] }))),
            ("POST", "/api/v1/notifications", Some(json!({}))),
            ("POST", "/api/v1/notifications/test", Some(json!({}))),
            ("POST", "/api/v1/system/tasks/sync/run", None),
            ("POST", "/api/v1/books/B1/skip", None),
            ("POST", "/api/v1/devices/pairing", None),
            ("GET", "/api/v1/log", None),
            ("GET", "/api/v1/devices", None),
        ] {
            let r = call(&app, call_as(method, uri, body)).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{who} {method} {uri}");
        }
        // The device allow-list answers first for a phone; lockdown for the API key.
        let r = call(&app, call_as("GET", "/api/v1/log", None)).await;
        assert_eq!(r.json()["error"], if who == "key" { "locked_down" } else { "forbidden" });
    }

    // The signed-in admin (web UI session) keeps full control.
    let user = crate::auth::create_first_user(&app.db, "admin", "long enough").await.unwrap().unwrap();
    let session = crate::auth::create_session(&app.db, user).await.unwrap();
    let cookie = format!("librisync_session={session}");
    let as_admin = |method: &str, uri: &str| req(method, uri, &[("cookie", &cookie), ("sec-fetch-site", "same-origin")], None);
    assert_eq!(call(&app, as_admin("GET", "/api/v1/log")).await.status, StatusCode::OK);
    assert_eq!(call(&app, as_admin("POST", "/api/v1/devices/pairing")).await.status, StatusCode::OK);
}

/// A signed-in admin session cookie (`librisync_session=…`), creating the admin if needed.
async fn admin_cookie(app: &AppState) -> String {
    let user = match crate::auth::first_user(&app.db).await.unwrap() {
        Some((id, _, _)) => id,
        None => crate::auth::create_first_user(&app.db, "admin", "long enough").await.unwrap().unwrap(),
    };
    format!("librisync_session={}", crate::auth::create_session(&app.db, user).await.unwrap())
}

/// Pair a device with the API key (the way a reviewer does under lockdown).
async fn pair_by_key(app: &AppState, name: &str) -> (String, String) {
    let key = app.api_key();
    let r = call(app, req("POST", "/api/v1/devices/pair", &[("x-api-key", &key)], Some(json!({ "name": name, "platform": "android" })))).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let j = r.json();
    (j["deviceId"].as_str().unwrap().to_string(), j["token"].as_str().unwrap().to_string())
}

async fn as_session(app: &AppState, cookie: &str, method: &str, uri: &str, body: Option<Value>) -> Resp {
    call(app, req(method, uri, &[("cookie", cookie), ("sec-fetch-site", "same-origin")], body)).await
}

#[tokio::test]
async fn lockdown_refuses_force_and_big_batches_to_the_key_and_devices_but_not_the_admin() {
    let (app, _dir) = test_app_configured(Default::default(), |cfg| cfg.lockdown = true).await;
    add_account(&app, "acct", "librofm").await;
    let ids: Vec<String> = (0..21).map(|i| format!("B{i}")).collect();
    for id in &ids {
        add_book(&app, "acct", "librofm", id, id).await;
    }
    let (_, token) = pair_by_key(&app, "Pixel 6").await;
    let cookie = admin_cookie(&app).await;
    let forced = json!({ "force": true });

    for (who, r) in [
        ("key", admin(&app, "POST", "/api/v1/books/B0/download", Some(forced.clone())).await),
        ("device", device(&app, &token, "POST", "/api/v1/books/B0/download", Some(forced.clone())).await),
        (
            "device want",
            device(&app, &token, "POST", "/api/v1/devices/me/wants", Some(json!({ "bookId": "B0", "queueOnServer": true, "force": true }))).await,
        ),
    ] {
        assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::FORBIDDEN, Some("locked_down")), "{who}");
        assert_eq!(r.json()["message"], "Forcing past a cooldown is disabled on this demo server");
    }
    let wants: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device_wants").fetch_one(&app.db).await.unwrap();
    assert_eq!(wants, 0, "a refused want records nothing");
    let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue").fetch_one(&app.db).await.unwrap();
    assert_eq!(queued, 0);

    // Without force it works, and the admin may force.
    assert_eq!(device(&app, &token, "POST", "/api/v1/books/B0/download", Some(json!({}))).await.status, StatusCode::OK);
    let r = as_session(&app, &cookie, "POST", "/api/v1/books/B1/download", Some(forced.clone())).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());

    // Batches: 20 ids are fine, 21 are not — except for the admin.
    let r = admin(&app, "POST", "/api/v1/books/download", Some(json!({ "ids": ids }))).await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::FORBIDDEN, Some("locked_down")));
    let r = device(&app, &token, "POST", "/api/v1/books/download", Some(json!({ "ids": ids }))).await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::FORBIDDEN, Some("locked_down")));
    let r = admin(&app, "POST", "/api/v1/books/download", Some(json!({ "ids": ids[..20] }))).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let r = as_session(&app, &cookie, "POST", "/api/v1/books/download", Some(json!({ "ids": ids }))).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn without_lockdown_the_key_may_force_and_send_big_batches() {
    let (app, _dir) = test_app().await;
    add_account(&app, "acct", "librofm").await;
    let ids: Vec<String> = (0..21).map(|i| format!("B{i}")).collect();
    for id in &ids {
        add_book(&app, "acct", "librofm", id, id).await;
    }
    assert_eq!(admin(&app, "POST", "/api/v1/books/B0/download", Some(json!({ "force": true }))).await.status, StatusCode::OK);
    assert_eq!(admin(&app, "POST", "/api/v1/books/download", Some(json!({ "ids": ids }))).await.status, StatusCode::OK);
}

#[tokio::test]
async fn under_lockdown_the_key_and_devices_see_only_their_own_device() {
    let (app, _dir) = test_app_configured(Default::default(), |cfg| cfg.lockdown = true).await;
    add_account(&app, "acct", "librofm").await;
    add_book(&app, "acct", "librofm", "B1", "One").await;
    let (mine, token) = pair_by_key(&app, "Reviewer phone").await;
    let (_, other) = pair_by_key(&app, "Owner's Pixel").await;
    for t in [&token, &other] {
        let r = device(&app, t, "POST", "/api/v1/devices/me/wants", Some(json!({ "bookId": "B1" }))).await;
        assert_eq!(r.status, StatusCode::OK);
    }
    let only_mine = json!([{ "deviceId": mine, "name": "Reviewer phone" }]);
    assert_eq!(device(&app, &token, "GET", "/api/v1/books/B1", None).await.json()["wantedBy"], only_mine);
    assert_eq!(device(&app, &token, "GET", "/api/v1/books", None).await.json()["items"][0]["wantedBy"], only_mine);
    assert_eq!(device(&app, &token, "GET", "/api/v1/wanted", None).await.json()["items"][0]["wantedBy"], only_mine);
    assert_eq!(admin(&app, "GET", "/api/v1/books/B1", None).await.json()["wantedBy"], json!([]));
    assert_eq!(admin(&app, "GET", "/api/v1/books", None).await.json()["items"][0]["wantedBy"], json!([]));

    // The signed-in admin sees both.
    let cookie = admin_cookie(&app).await;
    let book = as_session(&app, &cookie, "GET", "/api/v1/books/B1", None).await.json();
    assert_eq!(book["wantedBy"].as_array().unwrap().len(), 2);

    // The user name only goes to the session.
    let state = |auth: Vec<(&'static str, String)>| {
        let app = app.clone();
        async move {
            let auth: Vec<(&str, &str)> = auth.iter().map(|(k, v)| (*k, v.as_str())).collect();
            call(&app, req("GET", "/api/v1/auth/state", &auth, None)).await.json()
        }
    };
    let s = state(vec![("x-api-key", app.api_key())]).await;
    assert_eq!((s["authenticated"].as_bool(), s["username"].clone()), (Some(true), Value::Null));
    let s = state(vec![("authorization", format!("Bearer {token}"))]).await;
    assert_eq!((s["authenticated"].as_bool(), s["username"].clone()), (Some(true), Value::Null));
    let s = state(vec![("cookie", cookie.clone())]).await;
    assert_eq!(s["username"], "admin");
}

#[tokio::test]
async fn without_lockdown_a_device_sees_every_device_wanting_a_book() {
    let (app, _dir) = test_app().await;
    add_account(&app, "acct", "librofm").await;
    add_book(&app, "acct", "librofm", "B1", "One").await;
    let (_, token) = pair(&app, "Pixel 6").await;
    let (_, other) = pair(&app, "Pixel 10").await;
    for t in [&token, &other] {
        device(&app, t, "POST", "/api/v1/devices/me/wants", Some(json!({ "bookId": "B1" }))).await;
    }
    assert_eq!(device(&app, &token, "GET", "/api/v1/books/B1", None).await.json()["wantedBy"].as_array().unwrap().len(), 2);
}

/// Read an SSE response until an event's data contains `until`; returns the text.
async fn sse_until(resp: axum::response::Response, until: &str) -> String {
    let mut body = resp.into_body();
    let mut text = String::new();
    while !text.contains(until) {
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame()).await.expect("an event in time");
        let Some(Ok(frame)) = frame else { panic!("stream ended: {text}") };
        if let Ok(data) = frame.into_data() {
            text.push_str(&String::from_utf8_lossy(&data));
        }
    }
    text
}

#[tokio::test]
async fn under_lockdown_the_event_stream_leaves_out_other_devices() {
    let (app, _dir) = test_app_configured(Default::default(), |cfg| cfg.lockdown = true).await;
    let (mine, token) = pair_by_key(&app, "Reviewer phone").await;
    let cookie = admin_cookie(&app).await;
    let bearer = format!("Bearer {token}");
    let key = app.api_key();
    let open = |auth: Vec<(&str, &str)>| router(app.clone()).oneshot(req("GET", "/api/v1/events", &auth, None));
    let as_device = open(vec![("authorization", &bearer)]).await.unwrap();
    let as_key = open(vec![("x-api-key", &key)]).await.unwrap();
    let as_admin = open(vec![("cookie", &cookie)]).await.unwrap();

    app.hub.publish("wantChanged", &json!({ "deviceId": "other-device", "bookId": "B1" }));
    app.hub.publish("deviceWant", &json!({ "deviceId": mine, "bookId": "B2" }));
    app.hub.publish("device", &json!({ "id": "other-device", "name": "Owner's Pixel" }));
    app.hub.publish("deviceRemoved", &json!({ "id": "other-device" }));
    app.hub.publish("queueRemoved", &json!({ "id": "end-marker" }));

    let seen = sse_until(as_device, "end-marker").await;
    assert!(seen.contains("event: deviceWant") && seen.contains(&mine), "{seen}");
    assert!(!seen.contains("other-device") && !seen.contains("Owner's Pixel"), "{seen}");
    let seen = sse_until(as_key, "end-marker").await;
    assert!(!seen.contains("deviceWant") && !seen.contains("other-device"), "{seen}");
    let seen = sse_until(as_admin, "end-marker").await;
    for name in ["wantChanged", "deviceWant", "event: device\n", "deviceRemoved"] {
        assert!(seen.contains(name), "admin sees {name}: {seen}");
    }
}

#[tokio::test]
async fn api_key_pairing_stops_at_the_device_cap_but_codes_do_not() {
    let (app, _dir) = test_app().await;
    let max = crate::devices::MAX_API_KEY_DEVICES;
    for i in 0..max - 1 {
        crate::devices::create_device(&app.db, &format!("Phone {i}"), "android", None).await.unwrap().unwrap();
    }
    let key = app.api_key();
    let pair_with_key = || call(&app, req("POST", "/api/v1/devices/pair", &[("x-api-key", &key)], Some(json!({ "name": "Reviewer", "platform": "android" }))));
    let r = pair_with_key().await;
    assert_eq!(r.status, StatusCode::OK, "the {max}th device");
    let r = pair_with_key().await;
    assert_eq!((r.status, r.json()["error"].as_str()), (StatusCode::CONFLICT, Some("too_many_devices")));
    let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices").fetch_one(&app.db).await.unwrap();
    assert_eq!(live, max);

    // A code from the admin still pairs; a revoked device makes room for the key again.
    pair(&app, "Owner's new phone").await;
    let first: String = sqlx::query_scalar("SELECT id FROM devices ORDER BY created_at LIMIT 1").fetch_one(&app.db).await.unwrap();
    assert_eq!(admin(&app, "DELETE", &format!("/api/v1/devices/{first}"), None).await.status, StatusCode::NO_CONTENT);
    assert_eq!(pair_with_key().await.status, StatusCode::CONFLICT, "still {max} live devices");
    let second: String = sqlx::query_scalar("SELECT id FROM devices WHERE revoked = 0 ORDER BY created_at LIMIT 1").fetch_one(&app.db).await.unwrap();
    admin(&app, "DELETE", &format!("/api/v1/devices/{second}"), None).await;
    assert_eq!(pair_with_key().await.status, StatusCode::OK);
}

#[test]
fn lockdown_whitelist_matches_specific_routes_before_wildcards() {
    use axum::http::Method;
    use crate::auth::lockdown_may;
    assert!(lockdown_may(&Method::POST, "/api/v1/books/download"));
    assert!(lockdown_may(&Method::POST, "/api/v1/books/B1/download"));
    assert!(!lockdown_may(&Method::POST, "/api/v1/books/B1"));
    assert!(lockdown_may(&Method::GET, "/api/v1/books/B1/files/Book.m4b"));
    assert!(!lockdown_may(&Method::DELETE, "/api/v1/devices/abc"));
    assert!(lockdown_may(&Method::DELETE, "/api/v1/devices/me/wants/B1"));
    assert!(!lockdown_may(&Method::PATCH, "/api/v1/accounts/x"));
}

#[tokio::test]
async fn the_pairing_qr_is_an_svg_for_the_api_key_even_under_lockdown_but_not_for_devices() {
    let (app, _dir) = test_app_configured(Default::default(), |cfg| {
        cfg.lockdown = true;
        cfg.application_url = Some("https://example.org/librisync-demo".into());
    })
    .await;
    let key = app.api_key();

    // The API key in the query string, as a link handed to a reviewer would carry it.
    let r = call(&app, req("GET", &format!("/api/v1/devices/pairing/qr?apikey={key}"), &[], None)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), Some("image/svg+xml"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert!(String::from_utf8_lossy(&r.body).contains("<svg"));
    // Each request issues a new single-use code.
    let codes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pairing_codes").fetch_one(&app.db).await.unwrap();
    assert_eq!(codes, 1);

    // Without credentials: refused. A paired phone: refused (device admin is not its job).
    assert_eq!(call(&app, req("GET", "/api/v1/devices/pairing/qr", &[], None)).await.status, StatusCode::UNAUTHORIZED);
    let r = call(&app, req("POST", "/api/v1/devices/pair", &[("x-api-key", &key)], Some(json!({ "name": "Phone", "platform": "android" })))).await;
    let token = r.json()["token"].as_str().unwrap().to_string();
    assert_eq!(device(&app, &token, "GET", "/api/v1/devices/pairing/qr", None).await.status, StatusCode::FORBIDDEN);
}

#[test]
fn the_pairing_link_is_encoded_the_way_the_app_parses_it() {
    let link = super::devices::pairing_link_for_tests("https://example.org/librisync-demo", "ABCD2345");
    assert_eq!(link, "librisync://pair?url=https%3A%2F%2Fexample.org%2Flibrisync-demo&code=ABCD2345");
}
