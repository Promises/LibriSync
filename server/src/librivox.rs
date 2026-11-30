//! The LibriVox shelf (DESIGN.md "LibriVox").
//!
//! LibriVox books are public domain and free, so there is nothing to sign in to and no
//! purchase library to sync. The `librivox` account is a shelf: books are put on it by
//! id or link (`POST /librivox/books`), from a catalogue search, or from the
//! `LIBRISYNC_LIBRIVOX_SEED` list at start-up. From then on they are ordinary library
//! books: wanted by back-fill, downloadable by hand, planned by rust-core's
//! `LibrivoxProvider`.
//!
//! The catalogue (search, fetch, resolving a link to an id) sits behind [`Catalog`], so
//! the shelf logic is tested without the network.

use std::sync::Arc;

use async_trait::async_trait;
use rust_core::providers::librivox::{self as core, BookRef, LibrivoxBook};
use rust_core::providers::ProviderId;
use serde::Serialize;
use serde_json::json;

use crate::accounts::{self, AccountView};
use crate::books::{self, BookView};
use crate::history::{self, NewEvent};
use crate::queue::{self, EnqueueError, Priority};
use crate::state::{App, AppState};
use crate::time;

/// The shelf's account id (also the app's).
pub const ACCOUNT_ID: &str = core::ACCOUNT_ID;
/// At most this many LibriVox downloads run at once, whatever `downloads.concurrency`
/// says: archive.org is a volunteer-run service.
pub const MAX_CONCURRENT_DOWNLOADS: usize = 1;
/// References one request may add.
pub const MAX_REFS: usize = 200;

/// LibriVox's catalogue: search, fetch a book, resolve a link to an id.
#[async_trait]
pub trait Catalog: Send + Sync + 'static {
    async fn search(&self, query: &str, limit: u32) -> Result<Vec<LibrivoxBook>, String>;
    async fn fetch(&self, id: &str) -> Result<LibrivoxBook, String>;
    async fn resolve(&self, r: &BookRef) -> Result<String, String>;
}

pub type SharedCatalog = Arc<dyn Catalog>;

/// The live catalogue (librivox.org and archive.org, through rust-core).
pub struct LiveCatalog;

#[async_trait]
impl Catalog for LiveCatalog {
    async fn search(&self, query: &str, limit: u32) -> Result<Vec<LibrivoxBook>, String> {
        core::search(query, limit).await.map_err(|e| e.to_string())
    }
    async fn fetch(&self, id: &str) -> Result<LibrivoxBook, String> {
        core::fetch_book(id).await.map_err(|e| e.to_string())
    }
    async fn resolve(&self, r: &BookRef) -> Result<String, String> {
        core::resolve_book_ref(r).await.map_err(|e| e.to_string())
    }
}

/// Create the `librivox` account if it doesn't exist; either way return it.
///
/// The account has no credentials and its library can't change by syncing, so its
/// baseline is set at once: books put on the shelf are "wanted" straight away.
pub async fn ensure_account(app: &AppState) -> anyhow::Result<AccountView> {
    let existed = accounts::load_json(app, ACCOUNT_ID).await?.is_some();
    if !existed {
        let account = json!({
            "account_id": ACCOUNT_ID,
            "account_name": "LibriVox",
            "provider": ProviderId::Librivox.as_str(),
            "identity": { "account_id": ACCOUNT_ID },
        });
        rust_core::storage::accounts::save_account(app.core.pool(), ACCOUNT_ID, &account.to_string()).await?;
    }
    accounts::ensure_state(app, ACCOUNT_ID).await?;
    sqlx::query("UPDATE account_state SET auth_status = 'ok', baseline_at = COALESCE(baseline_at, ?) WHERE account_id = ?")
        .bind(time::now_str())
        .bind(ACCOUNT_ID)
        .execute(&app.db)
        .await?;
    if !existed {
        history::record(app, NewEvent::new("accountAdded", "Added the LibriVox shelf").account(ACCOUNT_ID)).await;
        tracing::info!("Added the LibriVox shelf");
    }
    let view = accounts::get(app, ACCOUNT_ID).await?.ok_or_else(|| anyhow::anyhow!("the LibriVox account vanished"))?;
    if !existed {
        app.hub.publish("account", &view);
    }
    Ok(view)
}

/// Is `product_id` on the shelf (linked to the LibriVox account and not removed)?
pub async fn on_shelf(app: &App, product_id: &str) -> sqlx::Result<bool> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM core.Books b JOIN core.BookAccounts ba ON ba.book_id = b.book_id
         WHERE b.audible_product_id = ? AND ba.account = ? AND ba.is_deleted = 0",
    )
    .bind(product_id)
    .bind(ACCOUNT_ID)
    .fetch_optional(&app.db)
    .await?;
    Ok(found.is_some())
}

/// A catalogue entry as the API shows it (`LibrivoxBookView` in API.md).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogBook {
    /// The LibriVox id.
    pub id: String,
    /// The library book id it has (or would have): `librivox_<id>`.
    pub book_id: String,
    pub title: String,
    pub authors: Vec<String>,
    pub readers: Vec<String>,
    pub description: String,
    pub language: String,
    pub length_minutes: u64,
    pub sections: usize,
    pub cover_url: Option<String>,
    pub librivox_url: Option<String>,
    pub in_library: bool,
}

pub async fn search(app: &AppState, query: &str, limit: u32) -> anyhow::Result<Result<Vec<CatalogBook>, String>> {
    let books = match app.catalog.search(query, limit).await {
        Ok(b) => b,
        Err(e) => return Ok(Err(e)),
    };
    let mut out = Vec::with_capacity(books.len());
    for b in books {
        let book_id = b.product_id();
        out.push(CatalogBook {
            in_library: on_shelf(app, &book_id).await?,
            id: b.id,
            book_id,
            title: b.title,
            authors: b.authors,
            readers: b.readers,
            description: b.description,
            language: b.language,
            length_minutes: (b.total_secs + 30) / 60,
            sections: b.sections.len(),
            // archive.org's item image is small and cheap; the CD art can be megabytes.
            cover_url: b
                .archive_item
                .as_deref()
                .map(|item| format!("https://archive.org/services/img/{item}"))
                .or(b.cover_url),
            librivox_url: b.librivox_url,
        });
    }
    Ok(Ok(out))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RefStatus {
    Added,
    AlreadyInLibrary,
    Failed,
}

/// What became of one reference, in the order they were given.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefResult {
    #[serde(rename = "ref")]
    pub reference: String,
    pub status: RefStatus,
    pub book_id: Option<String>,
    pub title: Option<String>,
    pub message: Option<String>,
    /// Queued for download by this request (`download: true`).
    pub queued: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FailedRef {
    #[serde(rename = "ref")]
    pub reference: String,
    pub message: String,
}

/// `POST /librivox/books` response.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddOutcome {
    pub added: Vec<BookView>,
    /// The references (as given) whose book was already on the shelf.
    pub already_in_library: Vec<String>,
    pub failed: Vec<FailedRef>,
    /// One entry per reference, in order.
    pub results: Vec<RefResult>,
}

impl RefResult {
    fn failed(reference: &str, message: impl Into<String>) -> Self {
        Self {
            reference: reference.to_string(),
            status: RefStatus::Failed,
            book_id: None,
            title: None,
            message: Some(message.into()),
            queued: false,
        }
    }
}

/// Put each reference's book on the shelf (creating the shelf if needed); with
/// `download`, queue each one that isn't downloaded yet at manual priority. One bad
/// reference fails alone. References are handled one at a time, to go easy on
/// LibriVox's servers.
pub async fn add_refs(app: &AppState, refs: &[String], download: bool) -> anyhow::Result<AddOutcome> {
    ensure_account(app).await?;
    let mut out = AddOutcome::default();
    for raw in refs {
        let reference = raw.trim();
        if reference.is_empty() {
            continue;
        }
        let result = add_one(app, reference, download).await?;
        match result.status {
            RefStatus::Added => {
                if let Some(id) = &result.book_id {
                    if let Some(view) = books::get(&app.db, id, app.settings().audible.include_plus_catalog).await? {
                        out.added.push(view);
                    }
                }
            }
            RefStatus::AlreadyInLibrary => out.already_in_library.push(reference.to_string()),
            RefStatus::Failed => out.failed.push(FailedRef {
                reference: reference.to_string(),
                message: result.message.clone().unwrap_or_default(),
            }),
        }
        out.results.push(result);
    }
    Ok(out)
}

async fn add_one(app: &AppState, reference: &str, download: bool) -> anyhow::Result<RefResult> {
    let Some(parsed) = core::parse_book_ref(reference) else {
        return Ok(RefResult::failed(
            reference,
            "Not a LibriVox id or link (expected e.g. 817, https://librivox.org/<book>/ or https://archive.org/details/<item>)",
        ));
    };
    // A bare id is checked before any network request, so re-seeding is cheap.
    let id = match &parsed {
        BookRef::Id(id) => id.clone(),
        other => match app.catalog.resolve(other).await {
            Ok(id) => id,
            Err(e) => return Ok(RefResult::failed(reference, format!("Could not find this book on LibriVox: {e}"))),
        },
    };
    let product_id = core::product_id(&id);

    if on_shelf(app, &product_id).await? {
        let title: Option<String> = sqlx::query_scalar("SELECT title FROM core.Books WHERE audible_product_id = ?")
            .bind(&product_id)
            .fetch_optional(&app.db)
            .await?;
        let queued = download && queue_if_wanted(app, &product_id).await?;
        return Ok(RefResult {
            reference: reference.to_string(),
            status: RefStatus::AlreadyInLibrary,
            book_id: Some(product_id),
            title,
            message: None,
            queued,
        });
    }

    let book = match app.catalog.fetch(&id).await {
        Ok(b) => b,
        Err(e) => return Ok(RefResult::failed(reference, format!("Could not fetch LibriVox book {id}: {e}"))),
    };
    if book.sections.is_empty() {
        return Ok(RefResult::failed(
            reference,
            format!("LibriVox book {id} ({}) has no audio files yet", book.title),
        ));
    }
    core::record_book(&app.core, ACCOUNT_ID, &book).await?;
    history::record(
        app,
        NewEvent::new("bookAdded", format!("Added to the LibriVox shelf: {}", book.title))
            .account(ACCOUNT_ID)
            .book(&product_id, &book.title),
    )
    .await;
    let queued = download && queue_if_wanted(app, &product_id).await?;
    Ok(RefResult {
        reference: reference.to_string(),
        status: RefStatus::Added,
        book_id: Some(product_id),
        title: Some(book.title),
        message: None,
        queued,
    })
}

/// Queue a shelf book at manual priority unless it is already downloaded.
async fn queue_if_wanted(app: &AppState, product_id: &str) -> anyhow::Result<bool> {
    let downloaded: Option<i64> = sqlx::query_scalar("SELECT 1 FROM downloads WHERE book_id = ?")
        .bind(product_id)
        .fetch_optional(&app.db)
        .await?;
    if downloaded.is_some() {
        return Ok(false);
    }
    match queue::enqueue(app, product_id, Priority::Manual, false).await {
        Ok(_) => Ok(true),
        Err(EnqueueError::Db(e)) => Err(e.into()),
        Err(e) => {
            tracing::info!("Not queueing {product_id}: {}", e.reason());
            Ok(false)
        }
    }
}

/// Take a book off the shelf: unlink it from the LibriVox account, drop its queue
/// items (a running download is cancelled) and forget its download record, so it
/// leaves the library view. Files on disk are left alone. Returns false if the book
/// isn't a LibriVox book on the shelf.
pub async fn remove(app: &AppState, product_id: &str) -> anyhow::Result<bool> {
    if !product_id.starts_with(core::PRODUCT_PREFIX) || !on_shelf(app, product_id).await? {
        return Ok(false);
    }
    let running: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM queue WHERE book_id = ? AND state IN ('planning','running')")
            .bind(product_id)
            .fetch_all(&app.db)
            .await?;
    for qid in running {
        app.queue.cancel(qid);
    }
    let removed: Vec<i64> =
        sqlx::query_scalar("DELETE FROM queue WHERE book_id = ? AND state IN ('queued','waiting','failed') RETURNING id")
            .bind(product_id)
            .fetch_all(&app.db)
            .await?;
    for qid in removed {
        app.hub.publish("queueRemoved", &json!({ "id": qid.to_string() }));
    }
    core::remove_book(&app.core, ACCOUNT_ID, product_id).await?;
    sqlx::query("DELETE FROM downloads WHERE book_id = ?").bind(product_id).execute(&app.db).await?;
    tracing::info!("Removed {product_id} from the LibriVox shelf");
    accounts::publish(app, ACCOUNT_ID).await;
    Ok(true)
}

/// The seed references in `LIBRISYNC_LIBRIVOX_SEED`: ids or links separated by commas
/// or newlines, or `@/path/to/file` with one per line. `#` starts a comment (at the
/// start of a line or after whitespace, so a URL's `#fragment` survives).
pub fn parse_seed(spec: &str) -> anyhow::Result<Vec<String>> {
    let spec = spec.trim();
    let text = match spec.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path.trim())
            .map_err(|e| anyhow::anyhow!("reading the LibriVox seed file {}: {e}", path.trim()))?,
        None => spec.to_string(),
    };
    let mut refs = Vec::new();
    for line in text.lines() {
        let line = strip_comment(line);
        for item in line.split(',') {
            let item = item.trim();
            if !item.is_empty() && !refs.iter().any(|r: &String| r == item) {
                refs.push(item.to_string());
            }
        }
    }
    Ok(refs)
}

fn strip_comment(line: &str) -> &str {
    let mut prev_space = true;
    for (i, c) in line.char_indices() {
        if c == '#' && prev_space {
            return &line[..i];
        }
        prev_space = c.is_whitespace();
    }
    line
}

/// Start-up seeding: make sure the shelf exists and put every seed reference on it
/// that isn't there yet. Failures are logged; none stops the server.
pub async fn seed(app: &AppState, spec: &str) {
    let refs = match parse_seed(spec) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("LibriVox seed: {e:#}");
            return;
        }
    };
    if refs.is_empty() {
        return;
    }
    tracing::info!("LibriVox seed: checking {} book(s)", refs.len());
    match add_refs(app, &refs, false).await {
        Ok(out) => {
            for f in &out.failed {
                tracing::warn!("LibriVox seed: {} not added: {}", f.reference, f.message);
            }
            tracing::info!(
                "LibriVox seed: {} added, {} already on the shelf, {} failed",
                out.added.len(),
                out.already_in_library.len(),
                out.failed.len()
            );
            if !out.added.is_empty() {
                let app = app.clone();
                tokio::spawn(async move { crate::backfill::run_once(&app).await });
            }
        }
        Err(e) => tracing::error!("LibriVox seed failed: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_lists_split_on_commas_and_lines_and_skip_comments() {
        let refs = parse_seed("817, 12492\n# a comment\nhttps://librivox.org/x/  # trailing\n\n817\nhttps://a.example/b#frag").unwrap();
        assert_eq!(refs, vec!["817", "12492", "https://librivox.org/x/", "https://a.example/b#frag"]);
        assert!(parse_seed("").unwrap().is_empty());
        assert!(parse_seed("@/definitely/not/here.txt").is_err());
    }

    #[test]
    fn the_documented_example_seed_is_valid() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/librivox-seed-example.txt");
        let refs = parse_seed(&format!("@{path}")).unwrap();
        assert!(refs.len() >= 10, "{refs:?}");
        for r in &refs {
            assert!(core::parse_book_ref(r).is_some(), "not a reference: {r}");
        }
    }

    #[test]
    fn a_seed_file_is_read_with_an_at_sign() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seed.txt");
        std::fs::write(&path, "# demo\n200\n140 # Christmas Carol\n").unwrap();
        assert_eq!(parse_seed(&format!("@{}", path.display())).unwrap(), vec!["200", "140"]);
    }
}
