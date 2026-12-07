//! Live test of the Audiobooks.com provider against the real API.
//!
//! Ignored by default: it needs a real Audiobooks.com account. Point
//! `AUDIOBOOKSDOTCOM_CREDS_FILE` at a file holding `email:password` on one line — keep
//! that file out of git:
//!
//! ```bash
//! AUDIOBOOKSDOTCOM_CREDS_FILE=../../testing/audiobooksdotcom-creds.txt \
//!   cargo test --test audiobooksdotcom_live_test -- --ignored --nocapture
//! ```
//!
//! Covers sign-in, a full paged library sync into a fresh database, the download plan
//! for the first book (with its chapters), and a ranged fetch of the file to prove the
//! URL needs no extra headers.

use rust_core::providers::{AnyProvider, DownloadPart, ProviderId};
use rust_core::storage::{queries, Database};

fn credentials() -> (String, String) {
    let path = std::env::var("AUDIOBOOKSDOTCOM_CREDS_FILE")
        .expect("set AUDIOBOOKSDOTCOM_CREDS_FILE to a file containing email:password");
    let line = std::fs::read_to_string(&path).expect("read AUDIOBOOKSDOTCOM_CREDS_FILE");
    let (email, password) = line.trim().split_once(':').expect("expected email:password");
    (email.to_string(), password.to_string())
}

#[tokio::test]
#[ignore]
async fn audiobooksdotcom_login_sync_and_plan() {
    let (email, password) = credentials();
    let any = AnyProvider::get(ProviderId::Audiobooksdotcom).unwrap();
    let store = any.as_provider();

    let creds = store
        .login(serde_json::json!({ "username": email, "password": password }))
        .await
        .expect("sign in");
    assert!(creds.get("password").is_none(), "the password is not kept");
    let account_id = creds["account_id"].as_str().unwrap().to_string();
    assert!(account_id.starts_with("audiobooksdotcom:"), "account id is namespaced");
    // What the bridge hands the provider: the saved account, not the bare blob.
    let account = serde_json::json!({
        "account_id": account_id,
        "account_name": email,
        "provider": "audiobooksdotcom",
        "identity": creds,
    });

    let db = Database::new_in_memory().await.unwrap();
    let mut page = 1;
    let mut synced = 0;
    loop {
        let stats = store.sync_library_page(&db, &account, page).await.expect("sync page");
        println!(
            "page {page}: {} items of {}, {} added, {} failed, errors {:?}",
            stats.total_items,
            stats.total_library_count,
            stats.books_added,
            stats.items_failed,
            stats.errors
        );
        assert_eq!(stats.items_failed, 0);
        synced += stats.books_added;
        if !stats.has_more {
            break;
        }
        page += 1;
        assert!(page < 200, "pagination never ended");
    }
    assert!(synced > 0, "test account owns at least one book");

    // A second sync must not duplicate anything.
    let again = store.sync_library_page(&db, &account, 1).await.unwrap();
    assert_eq!(again.books_added, 0);

    let product_id: String = sqlx::query_scalar(
        "SELECT audible_product_id FROM Books WHERE source = 'audiobooksdotcom' LIMIT 1",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    let book = queries::find_book_by_asin(db.pool(), &product_id).await.unwrap().unwrap();
    println!("first book: {product_id} {:?}, {} min", book.title, book.length_in_minutes);
    assert!(book.length_in_minutes > 0);
    let owner: String = sqlx::query_scalar("SELECT account FROM LibraryBooks WHERE book_id = ?")
        .bind(book.book_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(owner, account_id, "books link to the namespaced account id");

    let plan = store
        .download_plan(&db, &account, &product_id, &serde_json::json!({}))
        .await
        .expect("download plan");
    assert_eq!(plan.parts.len(), 1, "a book is one file");
    println!("plan: {} chapters, join_parts {}", plan.chapters.len(), plan.join_parts);
    if let Some(last) = plan.chapters.last() {
        // Chapter positions are ms into the file, so the last one ends near the book's
        // length (minutes, rounded down).
        let book_ms = book.length_in_minutes as u64 * 60_000;
        assert!(
            last.end_ms >= book_ms && last.end_ms <= book_ms + 60_000,
            "last chapter ends at {} ms, book is {} ms",
            last.end_ms,
            book_ms
        );
    }

    let DownloadPart::Plain { url, headers, .. } = &plan.parts[0] else {
        panic!("Audiobooks.com plans are plain parts");
    };
    assert!(headers.is_empty());
    let resp = reqwest::Client::new()
        .get(url)
        .header("Range", "bytes=0-15")
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "file fetch: {}", resp.status());
    let head = resp.bytes().await.unwrap();
    assert!(
        head.starts_with(b"ID3") || head.starts_with(&[0xFF, 0xFB]),
        "the file is an MP3: {:02x?}",
        &head[..]
    );
}
