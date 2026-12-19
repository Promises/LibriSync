//! Audiobooks.com provider — a DRM-free MP3 audiobook store.
//!
//! First contributed by William Tanksley (PR #49) as a scraper of the website. Rebuilt
//! on the REST API the store's own Android app uses (`api.audiobooks.com/api/v2/`), so
//! it stores a token instead of the password and reads JSON instead of HTML.
//!
//! The protocol facts come from reading the app (com.audiobooks.androidapp 14.0.0) and
//! were each re-verified against the live API on 2026-12-07; no code is taken from it.
//!
//! * Every call is a form-encoded `POST` carrying `apiKey` (the app's fixed key, from
//!   [`client_profiles`]) and, once signed in, `token`. There are no headers to sign and
//!   no cookies.
//! * Responses are `{status, data, messages, tokenExpired}`, and **every failure is HTTP
//!   200**: `status: "failure"` with the reason in `data.message`. An expired session is
//!   `tokenExpired: true`; an unknown token is a message about a "(ihu)Token"; a missing
//!   or wrong `apiKey` is `(E:AD)`.
//! * Sign-in (`authenticate/login`) returns a token and the `customerId`. There is no
//!   expiry, no refresh grant, and signing in again doesn't invalidate older tokens.
//! * The library (`booklist/library`) pages by `offset`/`numberOfBooks` and gives a real
//!   `totalBooks`. `books` is an object keyed by id — but an empty page sends `[]`.
//!   Sending `customerId` asks for *someone else's* library ("This customer is private").
//! * A book is one MP3 (`book/mediaurls/{id}` → `downloadUrl`), a plain GET with no
//!   headers, ranges supported, signed with an expiry about 24 h out. Chapters come
//!   separately (`book/tracklist/{id}`), as offsets into that one file in **ms**.

use async_trait::async_trait;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

use crate::api::library::SyncStats;
use crate::client_profiles;
use crate::storage::{queries, Database};
use crate::{LibationError, Result};

use super::http;
use super::{
    ChaptersFrom, CredentialBlob, DownloadPart, DownloadPlan, LoginInput, PlanChapter, PlanOptions, Provider,
    ProviderId,
};

const API_BASE: &str = "https://api.audiobooks.com/api/v2/";

/// Prefix for Audiobooks.com ids in `Books.audible_product_id`. Their ids are short
/// integers and that column also holds ASINs, ISBNs, Chirp ids and LibriVox ids, so an
/// unprefixed id could collide with another source's book.
const PRODUCT_PREFIX: &str = "audiobooksdotcom_";

/// Prefix for `Accounts.account_id`, followed by the store's `customerId`: stable across
/// email changes, and namespaced so it can't collide with another store's account.
const ACCOUNT_PREFIX: &str = "audiobooksdotcom:";

/// The page size the app itself requests. Offsets advance by this, so a larger value
/// the server silently capped would skip books; this one is known to be honoured.
const PAGE_SIZE: i32 = 20;

pub struct AudiobooksdotcomProvider;

impl AudiobooksdotcomProvider {
    fn client() -> Result<Client> {
        http::client(&client_profiles::current().audiobooksdotcom_user_agent)
    }

    /// POST one API call and return its `data`, or the failure it carries.
    async fn call(path: &str, fields: &[(&str, &str)], token: Option<&str>) -> Result<Value> {
        let api_key = client_profiles::current().audiobooksdotcom_api_key;
        let mut form: Vec<(&str, &str)> = fields.to_vec();
        form.push(("apiKey", &api_key));
        if let Some(token) = token {
            form.push(("token", token));
        }

        let resp = Self::client()?
            .post(format!("{API_BASE}{path}"))
            .form(&form)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let message = if status == StatusCode::TOO_MANY_REQUESTS {
                format!("Audiobooks.com is rate-limiting requests ({status}); try again later")
            } else {
                format!("Audiobooks.com {path} failed ({status})")
            };
            return Err(LibationError::ApiRequestFailed {
                message,
                status_code: Some(status.as_u16()),
                endpoint: Some(path.to_string()),
            });
        }
        let body: Value = resp.json().await?;
        Self::data_of(path, body)
    }

    /// Split a response envelope into its `data`, or a classified error.
    fn data_of(path: &str, body: Value) -> Result<Value> {
        if body.get("tokenExpired").and_then(Value::as_bool) == Some(true) {
            return Err(Self::session_expired());
        }
        let data = body.get("data").cloned().unwrap_or(Value::Null);
        if body.get("status").and_then(Value::as_str) == Some("success") {
            return Ok(data);
        }

        let message = data
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                let joined = body
                    .get("messages")
                    .and_then(Value::as_array)?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; ");
                (!joined.is_empty()).then_some(joined)
            })
            .unwrap_or_else(|| "request failed".to_string());

        // "A valid (ihu)Token attached to a customerId must be provided"
        if message.contains("Token") {
            return Err(Self::session_expired());
        }
        if message.contains("(E:AD)") {
            return Err(LibationError::ApiRequestFailed {
                message: "Audiobooks.com rejected LibriSync's app key. The store may have \
                          changed its app; a LibriSync update is likely needed."
                    .into(),
                status_code: None,
                endpoint: Some(path.to_string()),
            });
        }
        Err(LibationError::ApiRequestFailed {
            message: format!("Audiobooks.com: {message}"),
            status_code: None,
            endpoint: Some(path.to_string()),
        })
    }

    fn session_expired() -> LibationError {
        LibationError::AuthenticationFailed {
            message: "Audiobooks.com session expired. Sign in to Audiobooks.com again from \
                      the Accounts tab."
                .into(),
            account_id: None,
        }
    }

    /// A field from the credential blob, whether `creds` is the raw blob or a full
    /// account (`{identity: {..}}`) — the bridge passes either.
    fn cred<'a>(creds: &'a CredentialBlob, key: &str) -> Option<&'a str> {
        creds
            .get(key)
            .or_else(|| creds.get("identity").and_then(|i| i.get(key)))
            .and_then(Value::as_str)
    }

    fn token_of(creds: &CredentialBlob) -> Result<String> {
        Self::cred(creds, "access_token")
            .map(String::from)
            .ok_or_else(|| LibationError::AuthenticationFailed {
                message: "Missing Audiobooks.com access token. Sign in again.".into(),
                account_id: None,
            })
    }

    fn account_of(creds: &CredentialBlob) -> Result<String> {
        Self::cred(creds, "account_id").map(String::from).ok_or_else(|| {
            LibationError::InvalidInput("Audiobooks.com account has no account_id".into())
        })
    }

    /// The API sends most numbers as strings ("207032", "0") and some as numbers.
    fn as_text(v: Option<&Value>) -> Option<String> {
        match v? {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }

    fn as_u64(v: Option<&Value>) -> Option<u64> {
        Self::as_text(v)?.parse().ok()
    }

    fn names(v: Option<&Value>) -> Vec<String> {
        v.and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// One library page's books. Non-empty pages are an object keyed by book id, in
    /// listing order; an empty page is `[]`. Accept either shape for both.
    fn page_books(data: &Value) -> Vec<Value> {
        match data.get("books") {
            Some(Value::Object(map)) => map.values().cloned().collect(),
            Some(Value::Array(list)) => list.clone(),
            _ => Vec::new(),
        }
    }

    /// The chapter list, ordered by position. Tracks are offsets into the one MP3.
    fn chapters_from_tracklist(data: &Value) -> Vec<PlanChapter> {
        let mut tracks: Vec<(u64, u64, String)> = data
            .as_array()
            .map(|list| {
                list.iter()
                    .enumerate()
                    .filter_map(|(i, t)| {
                        let start = Self::as_u64(t.get("position"))?;
                        let duration = Self::as_u64(t.get("duration")).unwrap_or(0);
                        let title = Self::as_text(t.get("name"))
                            .unwrap_or_else(|| format!("Chapter {}", i + 1));
                        Some((start, duration, title))
                    })
                    .collect()
            })
            .unwrap_or_default();
        tracks.sort_by_key(|t| t.0);
        tracks
            .into_iter()
            .map(|(start, duration, title)| PlanChapter {
                title,
                start_ms: start,
                end_ms: start + duration,
            })
            .collect()
    }

    fn plan(book_id: &str, url: String, chapters: Vec<PlanChapter>) -> DownloadPlan {
        let path = url.split(['?', '#']).next().unwrap_or(&url).to_ascii_lowercase();
        let extension = path.rsplit_once('.').map(|(_, e)| e).filter(|e| e.len() <= 4);
        // With chapters, the one file is a one-part "join": both engines then write the
        // chapter markers and tags, and honour the MP3-per-chapter setting. A plain
        // single file would be copied as-is, chapters and format ignored.
        let join_parts = !chapters.is_empty();
        DownloadPlan {
            parts: vec![DownloadPart::Plain {
                url,
                headers: Default::default(),
                filename: format!("{book_id}.{}", extension.unwrap_or("mp3")),
            }],
            embed_metadata: true,
            chapters,
            join_parts,
            licence_throttled: false, acr: None, locale: None, supplement: None,
            chapters_from: ChaptersFrom::Unspecified,
        }
    }
}

#[async_trait]
impl Provider for AudiobooksdotcomProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Audiobooksdotcom
    }

    async fn login(&self, input: LoginInput) -> Result<CredentialBlob> {
        let email = input
            .get("username")
            .or_else(|| input.get("email"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .ok_or_else(|| LibationError::InvalidInput("email required".into()))?;
        let password = input
            .get("password")
            .and_then(Value::as_str)
            .ok_or_else(|| LibationError::InvalidInput("password required".into()))?;

        // The app sends "A-" + ANDROID_ID. Nothing ties requests to it afterwards, so a
        // fresh random id per sign-in is enough; it's kept only for the record.
        let device_id = format!("A-{}", hex::encode(rand::random::<[u8; 8]>()));
        let app_version = client_profiles::current().audiobooksdotcom_app_version;
        let data = Self::call(
            "authenticate/login",
            &[
                ("emailAddress", email),
                ("password", password),
                ("alreadyHashed", "0"),
                ("deviceId", &device_id),
                ("deviceType", "LibriSync"),
                ("appVersion", &app_version),
                ("OSVersion", "LibriSync"),
            ],
            None,
        )
        .await
        .map_err(|e| match e {
            // A wrong password is an ordinary failure envelope; it is an auth failure.
            LibationError::ApiRequestFailed { message, status_code: None, .. } => {
                LibationError::AuthenticationFailed {
                    message: message.replace("Audiobooks.com: ", "Audiobooks.com sign-in failed: "),
                    account_id: Some(email.to_string()),
                }
            }
            other => other,
        })?;

        let token = data
            .pointer("/tokenInformation/token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty());
        let customer_id = Self::as_text(data.get("customerId"));
        let (Some(token), Some(customer_id)) = (token, customer_id) else {
            return Err(LibationError::AuthenticationFailed {
                message: "Audiobooks.com returned no session token".into(),
                account_id: Some(email.to_string()),
            });
        };

        // The password is deliberately not kept: the token is all later calls need.
        Ok(json!({
            "access_token": token,
            "account_id": format!("{ACCOUNT_PREFIX}{customer_id}"),
            "customer_id": customer_id,
            "username": email,
            "device_id": device_id,
        }))
    }

    async fn refresh(&self, _creds: &CredentialBlob) -> Result<Option<CredentialBlob>> {
        // No refresh grant and no expiry on the token. Expiry surfaces as
        // AuthenticationFailed asking the user to sign in again.
        Ok(None)
    }

    async fn sync_library_page(
        &self,
        db: &Database,
        creds: &CredentialBlob,
        page: i32,
    ) -> Result<SyncStats> {
        let token = Self::token_of(creds)?;
        let account = Self::account_of(creds)?;

        let offset = (page.max(1) - 1) * PAGE_SIZE;
        let data = Self::call(
            "booklist/library",
            &[("offset", &offset.to_string()), ("numberOfBooks", &PAGE_SIZE.to_string())],
            Some(&token),
        )
        .await?;
        let books = Self::page_books(&data);
        let total = Self::as_u64(data.get("totalBooks"));

        let seen = offset as u64 + books.len() as u64;
        let mut stats = SyncStats {
            total_items: books.len() as i32,
            total_library_count: total.map_or(0, |t| t as i32),
            books_added: 0,
            books_updated: 0,
            books_absent: 0,
            errors: Vec::new(),
            notes: Vec::new(),
            items_failed: 0,
            // An empty page always ends it. The total ends it too, but only as a second
            // opinion: a library that grew mid-sync still gets its last page.
            has_more: !books.is_empty() && total.is_none_or(|t| seen < t),
            marketplace: None,
        };

        // One item at a time, so one odd item costs that item and not the page.
        for book in &books {
            let Some(book_id) = Self::as_text(book.get("bookId")) else {
                stats.items_failed += 1;
                stats.errors.push("Audiobooks.com library entry without a bookId".into());
                continue;
            };
            // The library can list titles the customer doesn't own (club or subscription
            // listening); only purchased books are theirs to download.
            if Self::as_u64(book.get("isPurchased")) == Some(0) {
                log::info!("Audiobooks.com: skipping {book_id}, listed but not purchased");
                continue;
            }

            let product_id = format!("{PRODUCT_PREFIX}{book_id}");
            // `synccastMediaName` is the audio edition's ISBN-13 (checked: 9781470380281
            // for book 207032); taken only when it validates as one.
            let isbn = Self::as_text(book.get("synccastMediaName")).and_then(|v| crate::tags::isbn13(&v));
            let title = Self::as_text(book.get("title")).unwrap_or_else(|| product_id.clone());
            let language = Self::as_text(book.get("language"))
                .unwrap_or_else(|| "english".into())
                .to_ascii_lowercase();
            let series_info = book.get("seriesInformation");
            let series_id = Self::as_text(series_info.and_then(|s| s.get("seriesId")));
            let series_name = Self::as_text(series_info.and_then(|s| s.get("seriesTitle")));
            let series_order = Self::as_text(series_info.and_then(|s| s.get("seriesPosition")));
            let series_key = series_id.map(|id| format!("{PRODUCT_PREFIX}series_{id}"));
            let series = series_key.as_deref().zip(series_name.as_deref()).map(|(key, name)| {
                queries::StoreSeries { series_key: key, name, order: series_order.as_deref() }
            });

            let (_, inserted) = queries::insert_store_book(
                db.pool(),
                &queries::StoreBook {
                    source: ProviderId::Audiobooksdotcom.as_str(),
                    product_id: &product_id,
                    isbn: isbn.as_deref(),
                    title: &title,
                    subtitle: None,
                    authors: &Self::names(book.get("authorArray")),
                    narrators: &Self::names(book.get("narratorArray")),
                    publisher: None,
                    description: &Self::as_text(book.get("synopsis")).unwrap_or_default(),
                    length_in_minutes: (Self::as_u64(book.get("duration")).unwrap_or(0) / 60)
                        as i32,
                    cover_url: Self::as_text(book.get("coverUrl")).as_deref(),
                    language: &language,
                    date_published: Self::as_text(book.get("publicationDate")).as_deref(),
                    is_abridged: Self::as_u64(book.get("abridged")) == Some(1),
                    is_downloadable: true,
                    series,
                    account: &account,
                },
            )
            .await?;
            if inserted {
                stats.books_added += 1;
            } else {
                stats.books_updated += 1;
            }
        }

        Ok(stats)
    }

    async fn download_plan(
        &self,
        _db: &Database,
        creds: &CredentialBlob,
        item_ref: &str,
        _options: &PlanOptions,
    ) -> Result<DownloadPlan> {
        // The output format (single file vs MP3 per chapter) is applied by the engine,
        // so there are no per-download options.
        let token = Self::token_of(creds)?;
        let book_id = item_ref.strip_prefix(PRODUCT_PREFIX).unwrap_or(item_ref);

        let path = format!("book/mediaurls/{book_id}");
        let urls = Self::call(&path, &[], Some(&token)).await?;
        let url = Self::as_text(urls.get("downloadUrl"))
            .or_else(|| Self::as_text(urls.get("mediaUrl")))
            .ok_or_else(|| {
                let reason = match Self::as_text(urls.get("issue")).as_deref() {
                    Some("credits") => "this account doesn't own it".to_string(),
                    _ => Self::as_text(urls.get("message"))
                        .unwrap_or_else(|| "no download link was returned".into()),
                };
                LibationError::ApiRequestFailed {
                    message: format!("Audiobooks.com book {book_id} can't be downloaded: {reason}"),
                    status_code: None,
                    endpoint: Some(path.clone()),
                }
            })?
            // The app upgrades http links before fetching; so do we.
            .replacen("http://", "https://", 1);

        // Chapters are a nicety: a book without a tracklist still downloads.
        let chapters = match Self::call(&format!("book/tracklist/{book_id}"), &[], Some(&token))
            .await
        {
            Ok(data) => Self::chapters_from_tracklist(&data),
            Err(e @ LibationError::AuthenticationFailed { .. }) => return Err(e),
            Err(e) => {
                log::warn!("Audiobooks.com: no chapters for {book_id}: {e}");
                Vec::new()
            }
        };

        Ok(Self::plan(book_id, url, chapters))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_envelope_is_classified() {
        let expired = json!({"status":"failure","data":{},"messages":[],"tokenExpired":true});
        assert!(matches!(
            AudiobooksdotcomProvider::data_of("x", expired),
            Err(LibationError::AuthenticationFailed { .. })
        ));

        let bad_token = json!({"status":"failure","data":{"message":
            "A valid (ihu)Token attached to a customerId must be provided"},
            "messages":[],"tokenExpired":false});
        assert!(matches!(
            AudiobooksdotcomProvider::data_of("x", bad_token),
            Err(LibationError::AuthenticationFailed { .. })
        ));

        let no_key = json!({"status":"failure","data":{"message":
            "This API call requires developer authentication. Please supply a valid apiKey. (E:AD)"},
            "messages":[],"tokenExpired":false});
        let err = AudiobooksdotcomProvider::data_of("x", no_key).unwrap_err();
        assert!(err.to_string().contains("app key"), "{err}");

        let ok = json!({"status":"success","data":{"a":1},"messages":[],"tokenExpired":false});
        assert_eq!(AudiobooksdotcomProvider::data_of("x", ok).unwrap(), json!({"a":1}));
    }

    #[test]
    fn library_pages_come_as_an_object_or_an_empty_list() {
        let page = json!({"totalBooks": 2, "books": {
            "207032": {"bookId": "207032"}, "1": {"bookId": "1"}}});
        assert_eq!(AudiobooksdotcomProvider::page_books(&page).len(), 2);
        let empty = json!({"totalBooks": 1, "books": []});
        assert!(AudiobooksdotcomProvider::page_books(&empty).is_empty());
    }

    #[test]
    fn tracklist_positions_are_milliseconds_into_the_one_file() {
        // Shape and values as returned for book 207032 (16 h 12 m 24 s).
        let data = json!([
            {"name":"Prologue","trackNumber":"2","position":"15699","duration":"163447"},
            {"name":"Introduction","trackNumber":"1","position":"0","duration":"15699"},
            {"name":"","trackNumber":"3","position":"179146","duration":"171520"}
        ]);
        let chapters = AudiobooksdotcomProvider::chapters_from_tracklist(&data);
        let titles: Vec<_> = chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Introduction", "Prologue", "Chapter 3"]);
        assert_eq!((chapters[1].start_ms, chapters[1].end_ms), (15_699, 179_146));
    }

    #[test]
    fn a_chaptered_book_is_a_one_part_join() {
        let url = "https://stream.audiobooks.com/STREAM/9781470380281.mp3?token=1_abc".to_string();
        let chapter = PlanChapter { title: "One".into(), start_ms: 0, end_ms: 1 };
        let plan = AudiobooksdotcomProvider::plan("207032", url.clone(), vec![chapter]);
        assert!(plan.join_parts);
        assert_eq!(plan.parts.len(), 1);
        match &plan.parts[0] {
            DownloadPart::Plain { url: u, headers, filename } => {
                assert_eq!(u, &url);
                assert!(headers.is_empty());
                assert_eq!(filename, "207032.mp3");
            }
            other => panic!("expected a plain part, got {other:?}"),
        }

        let plain = AudiobooksdotcomProvider::plan("207032", url, Vec::new());
        assert!(!plain.join_parts, "nothing to join chapters from");
    }

    #[test]
    fn credentials_are_read_from_a_blob_or_a_wrapped_account() {
        let blob = json!({"access_token": "t", "account_id": "audiobooksdotcom:13218818"});
        let wrapped = json!({"account_id": "audiobooksdotcom:13218818", "identity": blob});
        for creds in [&blob, &wrapped] {
            assert_eq!(AudiobooksdotcomProvider::token_of(creds).unwrap(), "t");
            assert_eq!(
                AudiobooksdotcomProvider::account_of(creds).unwrap(),
                "audiobooksdotcom:13218818"
            );
        }
        assert!(AudiobooksdotcomProvider::token_of(&json!({"password": "x"})).is_err());
    }
}
