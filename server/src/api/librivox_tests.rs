//! The LibriVox shelf through the API, with a fixture-backed catalogue.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::router;
use crate::queue::dispatch::dispatch_once;
use crate::queue::{self, Priority};
use crate::state::AppState;
use crate::test_support::{add_account, add_book, test_app, test_app_with_catalog, FakeCatalog};

async fn call(app: &AppState, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri).header("x-api-key", app.api_key());
    let req = match body {
        Some(j) => b.header("content-type", "application/json").body(Body::from(j.to_string())).unwrap(),
        None => {
            b = b.header("content-length", "0");
            b.body(Body::empty()).unwrap()
        }
    };
    let resp = router(app.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn history_count(app: &AppState, event: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM history WHERE event = ?").bind(event).fetch_one(&app.db).await.unwrap()
}

fn ids(list: &Value) -> Vec<String> {
    let mut v: Vec<String> = list.as_array().unwrap().iter().map(|b| b["id"].as_str().unwrap().to_string()).collect();
    v.sort();
    v
}

#[tokio::test]
async fn librivox_is_offered_and_adding_it_is_idempotent() {
    let (app, _dir) = test_app().await;
    let (_, providers) = call(&app, "GET", "/api/v1/providers", None).await;
    let lv = providers.as_array().unwrap().iter().find(|p| p["id"] == "librivox").expect("librivox listed");
    assert_eq!(lv["name"], "LibriVox");
    assert_eq!(lv["loginMethods"], json!(["none"]));

    let (s, first) = call(&app, "POST", "/api/v1/login/librivox", None).await;
    assert_eq!(s, StatusCode::OK, "{first}");
    assert_eq!(first["id"], "librivox");
    assert_eq!(first["provider"], "librivox");
    assert_eq!(first["name"], "LibriVox");
    assert_eq!(first["authStatus"], "ok");
    let (s, second) = call(&app, "POST", "/api/v1/login/librivox", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(second["id"], "librivox");

    let (_, accounts) = call(&app, "GET", "/api/v1/accounts", None).await;
    assert_eq!(accounts.as_array().unwrap().len(), 1);
    assert_eq!(history_count(&app, "accountAdded").await, 1);
    let baseline: Option<String> = sqlx::query_scalar("SELECT baseline_at FROM account_state WHERE account_id = 'librivox'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert!(baseline.is_some(), "a shelf has nothing to sync, so its books are wanted at once");
}

#[tokio::test]
async fn books_are_added_by_id_and_link_and_reported_per_reference() {
    let (app, _dir) = test_app().await;
    let refs = json!([
        "12492",
        "https://librivox.org/the-time-machine-by-hg-wells/",
        "not a book",
        "999",
        "librivox_12492",
        "https://librivox.org/no-such-book/",
    ]);
    let (s, out) = call(&app, "POST", "/api/v1/librivox/books", Some(json!({ "refs": refs }))).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(ids(&out["added"]), vec!["librivox_12492", "librivox_817"]);
    assert_eq!(out["alreadyInLibrary"], json!(["librivox_12492"]), "a duplicate within one request");
    let failed: Vec<&str> = out["failed"].as_array().unwrap().iter().map(|f| f["ref"].as_str().unwrap()).collect();
    assert_eq!(failed, vec!["not a book", "999", "https://librivox.org/no-such-book/"]);
    assert!(out["failed"][1]["message"].as_str().unwrap().contains("no audio"));
    let statuses: Vec<&str> = out["results"].as_array().unwrap().iter().map(|r| r["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, vec!["added", "added", "failed", "failed", "alreadyInLibrary", "failed"]);
    assert_eq!(out["results"][1]["bookId"], "librivox_817");
    assert_eq!(out["added"][0]["provider"], "librivox");
    assert_eq!(out["added"][0]["accounts"], json!(["librivox"]));

    // The shelf account was created on the way, and the books are wanted.
    let (_, page) = call(&app, "GET", "/api/v1/books?provider=librivox", None).await;
    assert_eq!(page["total"], 2);
    assert!(page["items"].as_array().unwrap().iter().all(|b| b["status"] == "wanted"));
    let (_, account) = call(&app, "GET", "/api/v1/accounts/librivox", None).await;
    assert_eq!(account["bookCount"], 2);

    // Adding again changes nothing, and asking to download queues them by hand.
    let (_, again) = call(
        &app,
        "POST",
        "/api/v1/librivox/books",
        Some(json!({ "refs": ["https://archive.org/details/time_machine_0805_librivox"], "download": true })),
    )
    .await;
    assert_eq!(again["alreadyInLibrary"], json!(["https://archive.org/details/time_machine_0805_librivox"]));
    assert_eq!(again["results"][0]["queued"], true);
    let slot = queue::slot_for_book(&app.db, "librivox_817").await.unwrap().expect("queued");
    assert_eq!(slot.priority(), Priority::Manual);
    assert_eq!(slot.provider, "librivox");

    let (s, _) = call(&app, "POST", "/api/v1/librivox/books", Some(json!({ "refs": [] }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn search_marks_what_is_already_on_the_shelf() {
    let (app, _dir) = test_app().await;
    call(&app, "POST", "/api/v1/librivox/books", Some(json!({ "refs": ["817"] }))).await;
    let (s, results) = call(&app, "GET", "/api/v1/librivox/search?q=time&limit=5", None).await;
    assert_eq!(s, StatusCode::OK, "{results}");
    let tm = &results[0];
    assert_eq!((tm["id"].as_str(), tm["bookId"].as_str()), (Some("817"), Some("librivox_817")));
    assert_eq!(tm["inLibrary"], true);
    assert_eq!(tm["sections"], 3);
    assert_eq!(tm["coverUrl"], "https://archive.org/services/img/time_machine_0805_librivox");
    let (_, raven) = call(&app, "GET", "/api/v1/librivox/search?q=raven", None).await;
    assert_eq!(raven[0]["inLibrary"], false);
    let (s, _) = call(&app, "GET", "/api/v1/librivox/search?q=", None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn removing_a_book_takes_it_off_the_shelf_but_leaves_its_files() {
    let (app, dir) = test_app().await;
    call(&app, "POST", "/api/v1/librivox/books", Some(json!({ "refs": ["817", "12492"], "download": true }))).await;
    // Pretend 817 was downloaded.
    let file = dir.path().join("library/H. G. Wells/Time Machine/Time Machine.m4b");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"audio").unwrap();
    sqlx::query("DELETE FROM queue WHERE book_id = 'librivox_817'").execute(&app.db).await.unwrap();
    sqlx::query(
        "INSERT INTO downloads (book_id, account_id, provider, output_path, format, total_bytes, audio_files, downloaded_at)
         VALUES ('librivox_817', 'librivox', 'librivox', 'H. G. Wells/Time Machine', 'm4b', 5, 1, '2026-11-30T00:00:00.000Z')",
    )
    .execute(&app.db)
    .await
    .unwrap();

    for id in ["librivox_817", "librivox_12492"] {
        let (s, _) = call(&app, "POST", &format!("/api/v1/librivox/books/{id}/remove"), None).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    let (_, page) = call(&app, "GET", "/api/v1/books?provider=librivox", None).await;
    assert_eq!(page["total"], 0, "{page}");
    assert!(queue::slot_for_book(&app.db, "librivox_12492").await.unwrap().is_none(), "its queue item is gone");
    assert!(file.exists(), "files on disk are untouched");

    let (s, _) = call(&app, "POST", "/api/v1/librivox/books/librivox_817/remove", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Only LibriVox books on the shelf can be removed this way.
    add_account(&app, "chirp:1", "chirp").await;
    add_book(&app, "chirp:1", "chirp", "chirp_1", "Other").await;
    let (s, _) = call(&app, "POST", "/api/v1/librivox/books/chirp_1/remove", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Adding it again brings it back.
    let (_, out) = call(&app, "POST", "/api/v1/librivox/books", Some(json!({ "refs": ["817"] }))).await;
    assert_eq!(ids(&out["added"]), vec!["librivox_817"]);
}

#[tokio::test]
async fn seeding_is_idempotent_and_needs_no_fetch_for_books_already_there() {
    let catalog = Arc::new(FakeCatalog::default());
    let (app, dir) = test_app_with_catalog(catalog.clone()).await;
    let seed_file = dir.path().join("seed.txt");
    std::fs::write(&seed_file, "# demo shelf\n12492\nhttps://librivox.org/the-time-machine-by-hg-wells/  # by URL\nnot-a-ref\n").unwrap();
    let spec = format!("@{}", seed_file.display());

    crate::librivox::seed(&app, &spec).await;
    let (_, page) = call(&app, "GET", "/api/v1/books?provider=librivox", None).await;
    assert_eq!(page["total"], 2);
    let fetched = catalog.fetches.lock().unwrap().len();
    assert_eq!(fetched, 2);

    crate::librivox::seed(&app, &spec).await;
    let (_, page) = call(&app, "GET", "/api/v1/books?provider=librivox", None).await;
    assert_eq!(page["total"], 2, "nothing added twice");
    assert_eq!(catalog.fetches.lock().unwrap().len(), fetched, "books already on the shelf aren't fetched again");
    assert_eq!(history_count(&app, "bookAdded").await, 2);
    assert_eq!(history_count(&app, "accountAdded").await, 1);
}

#[tokio::test]
async fn a_librivox_sync_changes_nothing_and_reports_no_failure() {
    let (app, _dir) = test_app().await;
    call(&app, "POST", "/api/v1/librivox/books", Some(json!({ "refs": ["12492"] }))).await;
    crate::sync::sync_account(&app, "librivox").await.unwrap();
    let (_, account) = call(&app, "GET", "/api/v1/accounts/librivox", None).await;
    assert_eq!(account["lastSyncResult"]["ok"], true, "{account}");
    assert_eq!(account["lastSyncResult"]["message"], Value::Null);
    assert_eq!(account["lastSyncResult"]["total"], 1);
    assert_eq!(account["authStatus"], "ok");
    assert_eq!(account["bookCount"], 1);
    assert_eq!(history_count(&app, "syncCompleted").await, 0, "no daily 'synced 0 items'");
    assert_eq!(history_count(&app, "syncFailed").await, 0);
    assert!(queue::slot_for_book(&app.db, "librivox_12492").await.unwrap().is_none(), "not queued as a new purchase");
}

#[tokio::test]
async fn librivox_downloads_run_one_at_a_time_whatever_the_concurrency() {
    let (app, _dir) = test_app().await;
    let mut s = app.settings();
    s.downloads.concurrency = 3;
    app.set_settings(s);
    call(&app, "POST", "/api/v1/librivox/books", Some(json!({ "refs": ["12492", "817"], "download": true }))).await;
    add_account(&app, "chirp:1", "chirp").await;
    add_book(&app, "chirp:1", "chirp", "chirp_1", "Other").await;
    queue::enqueue(&app, "chirp_1", Priority::Manual, false).await.unwrap();

    dispatch_once(&app).await.unwrap();
    let state = |book: &'static str| {
        let app = app.clone();
        async move { queue::slot_for_book(&app.db, book).await.unwrap() }
    };
    let first = state("librivox_12492").await;
    let second = state("librivox_817").await.expect("still queued");
    assert_ne!(first.map(|r| r.state), Some("queued".to_string()), "the first LibriVox book started");
    assert_eq!(second.state, "waiting");
    assert!(second.waiting_reason.as_deref().unwrap_or_default().contains("LibriVox"), "{:?}", second.waiting_reason);
    let other = state("chirp_1").await;
    assert_ne!(other.map(|r| r.state), Some("queued".to_string()), "other stores still use the free slots");

    // Once the first has finished, the second may start.
    for _ in 0..200 {
        if app.queue.running_count() == 0 {
            break;
        }
        tokio::time::sleep(StdDuration::from_millis(10)).await;
    }
    dispatch_once(&app).await.unwrap();
    let second = state("librivox_817").await;
    assert_ne!(second.map(|r| r.state), Some("waiting".to_string()));
}
