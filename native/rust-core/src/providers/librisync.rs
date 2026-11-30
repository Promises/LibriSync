//! LibriSync Server provider — the phone as a client of a LibriSync Server
//! ("connected mode", `server/CONNECTED_MODE.md`).
//!
//! Not a store: the server owns the store accounts, licences and decryption, and the
//! phone only pulls finished books from it. So this provider is deliberately small:
//!
//! * `login` exchanges a one-time pairing code — or, alternatively, the server's API
//!   key — for a per-device token (`POST /api/v1/devices/pair`). The API key is used for
//!   that one request and never put in the credential blob.
//! * `refresh` has nothing to do: device tokens don't expire, they are revoked.
//! * `sync_library_page` is an error: the connected library is read live from the
//!   server (`GET /api/v1/books`), never mirrored into the phone DB.
//! * `download_plan` asks the server for the book's device plan
//!   (`GET /api/v1/books/{id}/device-plan`), records the book's metadata locally so the
//!   download engine can name the files, and hands back the server's plan — one `Plain`
//!   part (single file) or one `Zip` part (multi-file), both shapes the Kotlin engine
//!   already executes.
//!
//! Credential blob: `{ server_url, device_token, device_id, account_id }`.

use async_trait::async_trait;
use reqwest::{Client, Response, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::library::SyncStats;
use crate::storage::{queries, Database};
use crate::{LibationError, Result};

use super::http;
use super::{
    CredentialBlob, DownloadPart, DownloadPlan, Headers, LoginInput, PlanOptions, Provider,
    ProviderId,
};

/// Prefix for `Accounts.account_id`. The server's device id is a bare id that could
/// collide with another provider's key. Mirrored by `isServerAccountId` in
/// `modules/expo-rust-bridge/index.ts`.
const ACCOUNT_PREFIX: &str = "librisync:";

/// The server is ours, so there is no store WAF to satisfy; a plain, honest UA.
const USER_AGENT: &str = concat!("LibriSync-Android/", env!("CARGO_PKG_VERSION"));

pub struct LibrisyncProvider;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairResponse {
    device_id: String,
    token: String,
}

/// The parts of the server's `BookView` the phone records. Everything is optional
/// except the id and title, so a server that adds or drops a field doesn't break
/// downloads.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerBook {
    id: String,
    /// The book's original store ("audible", "librofm", "chirp"). Stored as the local
    /// `Books.source` so the phone's Library and source filter stay meaningful.
    #[serde(default)]
    provider: Option<String>,
    title: String,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default)]
    authors: Vec<String>,
    #[serde(default)]
    narrators: Vec<String>,
    #[serde(default)]
    series: Option<String>,
    #[serde(default)]
    series_sequence: Option<String>,
    #[serde(default)]
    cover_url: Option<String>,
    #[serde(default)]
    length_minutes: Option<i32>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

/// The server's error envelope: `{"error": "<code>", "message": "<text>"}`.
#[derive(Deserialize, Default)]
struct ServerError {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// The connection details read out of a credential blob.
struct Connection {
    server_url: String,
    token: String,
    account_id: String,
}

impl LibrisyncProvider {
    fn client() -> Result<Client> {
        http::client(USER_AGENT)
    }

    /// Validate and normalise a server URL: http(s) only, no trailing slash, no
    /// query or fragment. Whatever the user typed or the QR carried goes through here.
    fn normalize_server_url(raw: &str) -> Result<String> {
        let trimmed = raw.trim();
        let parsed = url::Url::parse(trimmed)
            .map_err(|e| LibationError::InvalidInput(format!("Invalid server URL: {e}")))?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(LibationError::InvalidInput(
                "Server URL must start with http:// or https://".into(),
            ));
        }
        if parsed.host_str().is_none() {
            return Err(LibationError::InvalidInput("Server URL has no host".into()));
        }
        let mut base = parsed.clone();
        base.set_query(None);
        base.set_fragment(None);
        Ok(base.as_str().trim_end_matches('/').to_string())
    }

    /// Look a field up on the raw blob or on a full account (`{identity:{..}}`):
    /// the bridge hands providers the whole saved account.
    fn field<'a>(creds: &'a CredentialBlob, key: &str) -> Option<&'a str> {
        creds
            .get(key)
            .and_then(|v| v.as_str())
            .or_else(|| creds.get("identity").and_then(|i| i.get(key)).and_then(|v| v.as_str()))
    }

    fn connection_of(creds: &CredentialBlob) -> Result<Connection> {
        let missing = |what: &str| LibationError::AuthenticationFailed {
            message: format!("Not connected to a LibriSync Server (no {what})"),
            account_id: None,
        };
        let server_url = Self::field(creds, "server_url").ok_or_else(|| missing("server URL"))?;
        let token = Self::field(creds, "device_token")
            .filter(|t| !t.is_empty())
            .ok_or_else(|| missing("device token"))?;
        let account_id = Self::field(creds, "account_id")
            .map(String::from)
            .or_else(|| Self::field(creds, "device_id").map(|id| format!("{ACCOUNT_PREFIX}{id}")))
            .ok_or_else(|| missing("account id"))?;
        Ok(Connection {
            server_url: Self::normalize_server_url(server_url)?,
            token: token.to_string(),
            account_id,
        })
    }

    /// Turn a non-2xx server response into an error the callers can branch on
    /// (`LibationError::error_code`): 401 → `auth_expired` (the device was revoked, or
    /// the pairing code / API key was refused), 400/409 → `invalid_input` carrying the
    /// server's message (409 `not_on_server`: the server doesn't have the book yet),
    /// everything else keeps its status, so 404 → `not_found` and 429/5xx → `network`.
    async fn error_from(resp: Response, endpoint: &str) -> LibationError {
        let status = resp.status();
        let body: ServerError = resp.json().await.unwrap_or_default();
        let code = body.error.unwrap_or_default();
        let message = body
            .message
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| format!("LibriSync Server request failed ({status})"));

        match status {
            StatusCode::UNAUTHORIZED => LibationError::AuthenticationFailed {
                message,
                account_id: None,
            },
            StatusCode::BAD_REQUEST | StatusCode::CONFLICT => {
                LibationError::InvalidInput(if code.is_empty() {
                    message
                } else {
                    format!("{message} ({code})")
                })
            }
            _ => LibationError::ApiRequestFailed {
                message,
                status_code: Some(status.as_u16()),
                endpoint: Some(endpoint.to_string()),
            },
        }
    }

    /// Resolve a part URL against the server and make sure parts served by this server
    /// carry the device token. The server is meant to put the header in itself; adding
    /// it when missing costs nothing and keeps a server that forgets from producing a
    /// plan that 401s on every byte.
    ///
    /// A relative URL is relative to the server URL, path included: a server behind a
    /// reverse proxy at `https://host/librisync` that sends `/api/v1/…` means
    /// `https://host/librisync/api/v1/…`, not the proxy's root. The token goes only to
    /// URLs under the server URL (same origin and path prefix), never to another site
    /// or another app on the same host.
    fn authorize_part(part: &mut DownloadPart, conn: &Connection) -> Result<()> {
        let (url, headers) = match part {
            DownloadPart::Plain { url, headers, .. }
            | DownloadPart::Aaxc { url, headers, .. }
            | DownloadPart::Aax { url, headers, .. }
            | DownloadPart::Zip { url, headers } => (url, headers),
        };
        let base = url::Url::parse(&format!("{}/", conn.server_url))
            .map_err(|e| LibationError::InvalidInput(format!("Invalid server URL: {e}")))?;
        // `/x` is server-relative; `//host/x` is a network-path reference (another host).
        let relative = match url.strip_prefix('/') {
            Some(rest) if !rest.starts_with('/') => rest,
            _ => url.as_str(),
        };
        let resolved = base
            .join(relative)
            .map_err(|e| LibationError::InvalidData(format!("Invalid part URL from server: {e}")))?;
        *url = resolved.to_string();

        let ours = resolved.origin() == base.origin() && resolved.path().starts_with(base.path());
        if ours && !has_header(headers, "authorization") {
            headers.insert("Authorization".into(), format!("Bearer {}", conn.token));
        }
        Ok(())
    }

    /// Record the server's book in the phone DB, so the download engine has title,
    /// author and series for the file name and the phone's Library shows the book.
    ///
    /// The product id is the server's book id, which *is* the store's product id
    /// (ASIN / `chirp_<id>` / ISBN), so a standalone row for the same book is reused —
    /// `insert_store_book` only links it to this account — rather than duplicated.
    async fn record_book(db: &Database, book: &ServerBook, account_id: &str) -> Result<()> {
        let source = book
            .provider
            .as_deref()
            .and_then(|p| ProviderId::from_str(p).ok())
            // A server that doesn't say: tag it as the server's rather than guess a store.
            .unwrap_or(ProviderId::Librisync);
        let series_key = book.series.as_ref().map(|name| {
            format!("librisync_series_{}_{}", source.as_str(), name.to_lowercase())
        });
        let series = book.series.as_deref().zip(series_key.as_deref()).map(|(name, key)| {
            queries::StoreSeries {
                series_key: key,
                name,
                order: book.series_sequence.as_deref(),
            }
        });
        let date_published = book
            .release_date
            .as_deref()
            .map(|d| d.get(..10).unwrap_or(d));

        queries::insert_store_book(
            db.pool(),
            &queries::StoreBook {
                source: source.as_str(),
                product_id: &book.id,
                title: &book.title,
                subtitle: book.subtitle.as_deref(),
                authors: &book.authors,
                narrators: &book.narrators,
                publisher: None,
                description: book.description.as_deref().unwrap_or(""),
                length_in_minutes: book.length_minutes.unwrap_or(0),
                cover_url: book.cover_url.as_deref(),
                // The server's BookView carries no language.
                language: "",
                date_published,
                is_abridged: false,
                is_downloadable: true,
                series,
                account: account_id,
            },
        )
        .await?;
        Ok(())
    }
}

/// Record a server book (a `BookView`-shaped JSON object) in the phone DB, exactly as a
/// download through this provider would, linked to the connected server's account.
///
/// Used where the phone adopts a server book without downloading it: the download
/// folder reconcile found its files already on the phone, so the completed task it
/// creates needs a book row to belong to. Only `id` and `title` are required.
pub async fn record_server_book(db: &Database, book: Value, account_id: &str) -> Result<()> {
    if account_id.trim().is_empty() {
        return Err(LibationError::InvalidInput("Missing account id".into()));
    }
    let book: ServerBook = serde_json::from_value(book)
        .map_err(|e| LibationError::InvalidInput(format!("Invalid server book: {e}")))?;
    if book.id.trim().is_empty() || book.title.trim().is_empty() {
        return Err(LibationError::InvalidInput("A server book needs an id and a title".into()));
    }
    LibrisyncProvider::record_book(db, &book, account_id).await
}

fn has_header(headers: &Headers, name: &str) -> bool {
    headers.keys().any(|k| k.eq_ignore_ascii_case(name))
}

fn required<'a>(input: &'a LoginInput, key: &str) -> Result<&'a str> {
    input
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| LibationError::InvalidInput(format!("{key} required")))
}

#[async_trait]
impl Provider for LibrisyncProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Librisync
    }

    /// `{server_url, code, name, platform}` or `{server_url, api_key, name, platform}`
    /// → `{server_url, device_token, device_id, account_id}`.
    async fn login(&self, input: LoginInput) -> Result<CredentialBlob> {
        let server_url = Self::normalize_server_url(required(&input, "server_url")?)?;
        let name = required(&input, "name")?;
        let platform = input
            .get("platform")
            .and_then(|v| v.as_str())
            .filter(|p| !p.is_empty())
            .unwrap_or("android");
        let code = input.get("code").and_then(|v| v.as_str()).map(str::trim);
        let api_key = input.get("api_key").and_then(|v| v.as_str()).map(str::trim);

        let endpoint = "/api/v1/devices/pair";
        let request = Self::client()?.post(format!("{server_url}{endpoint}"));
        let request = match (code.filter(|c| !c.is_empty()), api_key.filter(|k| !k.is_empty())) {
            (Some(code), _) => request.json(&json!({ "code": code, "name": name, "platform": platform })),
            (None, Some(key)) => request
                .header("X-Api-Key", key)
                .json(&json!({ "name": name, "platform": platform })),
            (None, None) => {
                return Err(LibationError::InvalidInput(
                    "A pairing code or the server's API key is required".into(),
                ))
            }
        };

        let resp = request.send().await?;
        if !resp.status().is_success() {
            return Err(Self::error_from(resp, endpoint).await);
        }
        let paired: PairResponse = resp.json().await?;

        Ok(json!({
            "server_url": server_url,
            "device_token": paired.token,
            "device_id": paired.device_id,
            "account_id": format!("{ACCOUNT_PREFIX}{}", paired.device_id),
        }))
    }

    async fn refresh(&self, _creds: &CredentialBlob) -> Result<Option<CredentialBlob>> {
        Ok(None)
    }

    async fn sync_library_page(
        &self,
        _db: &Database,
        _creds: &CredentialBlob,
        _page: i32,
    ) -> Result<SyncStats> {
        Err(LibationError::InvalidInput(
            "A LibriSync Server library is read live from the server, not synced".into(),
        ))
    }

    async fn download_plan(
        &self,
        db: &Database,
        creds: &CredentialBlob,
        item_ref: &str,
        _options: &PlanOptions,
    ) -> Result<DownloadPlan> {
        let conn = Self::connection_of(creds)?;
        let endpoint = format!("/api/v1/books/{}/device-plan", urlencoding::encode(item_ref));

        let resp = Self::client()?
            .get(format!("{}{endpoint}", conn.server_url))
            .bearer_auth(&conn.token)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(Self::error_from(resp, &endpoint).await);
        }
        let mut body: Value = resp.json().await?;

        // `{plan, book}`, or the plan's fields at the top level beside `book`.
        let book = body
            .get_mut("book")
            .map(Value::take)
            .filter(|b| !b.is_null())
            .map(serde_json::from_value::<ServerBook>)
            .transpose()?;
        let plan_value = match body.get_mut("plan") {
            Some(plan) => plan.take(),
            None => body,
        };
        let mut plan: DownloadPlan = serde_json::from_value(plan_value)
            .map_err(|e| LibationError::InvalidData(format!("Invalid device plan: {e}")))?;
        if plan.parts.is_empty() {
            return Err(LibationError::InvalidData(
                "The server's device plan has no files".into(),
            ));
        }
        for part in &mut plan.parts {
            Self::authorize_part(part, &conn)?;
        }

        if let Some(book) = book {
            Self::record_book(db, &book, &conn.account_id).await?;
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// One request as the mock server saw it.
    #[derive(Debug, Clone)]
    struct Seen {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    /// A one-route-at-a-time HTTP/1.1 server on localhost: answers every request
    /// with `status` and `body`, and records what it was sent.
    async fn mock_server(status: u16, body: Value) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let body = body.to_string();

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { return };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, content_length) = loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break (String::new(), 0);
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_string();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        buf.drain(..end + 4);
                        break (head, len);
                    }
                };
                while buf.len() < content_length {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }

                let mut lines = head.lines();
                let mut request_line = lines.next().unwrap_or("").split_whitespace();
                log.lock().unwrap().push(Seen {
                    method: request_line.next().unwrap_or("").to_string(),
                    path: request_line.next().unwrap_or("").to_string(),
                    headers: lines
                        .filter_map(|l| l.split_once(':'))
                        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                        .collect(),
                    body: String::from_utf8_lossy(&buf).to_string(),
                });

                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        (format!("http://{addr}"), seen)
    }

    fn creds(server_url: &str) -> Value {
        // The bridge hands over the whole saved account, credentials under `identity`.
        json!({
            "account_id": "librisync:dev1",
            "account_name": "LibriSync Server",
            "provider": "librisync",
            "identity": { "server_url": server_url, "device_token": "tok123", "device_id": "dev1" }
        })
    }

    fn device_plan(url: &str) -> Value {
        json!({
            "plan": {
                "parts": [{ "kind": "plain", "url": url, "filename": "Book.m4b" }],
                "embed_metadata": false,
                "chapters": []
            },
            "book": {
                "id": "B0TEST0001",
                "provider": "audible",
                "accounts": ["amzn1.account.X"],
                "title": "The Test Book",
                "subtitle": null,
                "authors": ["Ann Author"],
                "narrators": ["Ned Narrator"],
                "series": "Testing",
                "seriesSequence": "2",
                "coverUrl": null,
                "lengthMinutes": 321,
                "releaseDate": "2020-05-01T00:00:00Z",
                "status": "downloaded"
            }
        })
    }

    async fn book_rows(db: &Database, product_id: &str) -> Vec<(i64, Option<String>)> {
        sqlx::query_as("SELECT book_id, source FROM Books WHERE audible_product_id = ?")
            .bind(product_id)
            .fetch_all(db.pool())
            .await
            .unwrap()
    }

    #[test]
    fn server_url_is_normalised_and_validated() {
        let n = LibrisyncProvider::normalize_server_url;
        assert_eq!(n(" https://books.example.com/ ").unwrap(), "https://books.example.com");
        assert_eq!(n("http://192.168.1.5:8484").unwrap(), "http://192.168.1.5:8484");
        assert_eq!(n("https://example.com/librisync/?x=1").unwrap(), "https://example.com/librisync");
        assert!(n("ftp://example.com").is_err());
        assert!(n("example.com").is_err());
    }

    #[tokio::test]
    async fn pairing_code_login_returns_a_device_credential() {
        let (url, seen) = mock_server(200, json!({"deviceId": "dev1", "token": "tok123"})).await;
        let creds = LibrisyncProvider
            .login(json!({"server_url": format!("{url}/"), "code": "ABCD2345", "name": "Pixel 6", "platform": "android"}))
            .await
            .unwrap();

        assert_eq!(creds["server_url"], url);
        assert_eq!(creds["device_token"], "tok123");
        assert_eq!(creds["account_id"], "librisync:dev1");

        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/api/v1/devices/pair");
        assert!(seen[0].header("x-api-key").is_none());
        let body: Value = serde_json::from_str(&seen[0].body).unwrap();
        assert_eq!(body, json!({"code": "ABCD2345", "name": "Pixel 6", "platform": "android"}));
    }

    #[tokio::test]
    async fn api_key_login_sends_the_key_once_and_never_keeps_it() {
        let (url, seen) = mock_server(200, json!({"deviceId": "dev9", "token": "tok9"})).await;
        let creds = LibrisyncProvider
            .login(json!({"server_url": url, "api_key": "secret-key", "name": "Pixel 6", "platform": "android"}))
            .await
            .unwrap();

        assert_eq!(creds["account_id"], "librisync:dev9");
        assert!(!creds.to_string().contains("secret-key"), "API key leaked into {creds}");

        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].header("x-api-key"), Some("secret-key"));
        let body: Value = serde_json::from_str(&seen[0].body).unwrap();
        assert_eq!(body, json!({"name": "Pixel 6", "platform": "android"}));
    }

    #[tokio::test]
    async fn login_needs_a_code_or_key_and_maps_refusals_to_auth_expired() {
        let missing = LibrisyncProvider
            .login(json!({"server_url": "https://x.example", "name": "P"}))
            .await
            .unwrap_err();
        assert_eq!(missing.error_code(), "invalid_input");

        let (url, _) = mock_server(401, json!({"error": "unauthorized", "message": "Invalid or expired pairing code"})).await;
        let refused = LibrisyncProvider
            .login(json!({"server_url": url, "code": "WRONG", "name": "P"}))
            .await
            .unwrap_err();
        assert_eq!(refused.error_code(), "auth_expired");
        assert!(refused.to_string().contains("Invalid or expired pairing code"));
    }

    #[tokio::test]
    async fn download_plan_records_the_book_and_authorizes_relative_parts() {
        let (url, seen) = mock_server(200, device_plan("/api/v1/books/B0TEST0001/files/Book.m4b")).await;
        let db = Database::new_in_memory().await.unwrap();

        let plan = LibrisyncProvider
            .download_plan(&db, &creds(&url), "B0TEST0001", &json!({}))
            .await
            .unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].path, "/api/v1/books/B0TEST0001/device-plan");
        assert_eq!(seen[0].header("authorization"), Some("Bearer tok123"));

        match &plan.parts[0] {
            DownloadPart::Plain { url: part_url, headers, filename } => {
                assert_eq!(part_url, &format!("{url}/api/v1/books/B0TEST0001/files/Book.m4b"));
                assert_eq!(headers.get("Authorization").map(String::as_str), Some("Bearer tok123"));
                assert_eq!(filename, "Book.m4b");
            }
            other => panic!("unexpected part {other:?}"),
        }

        // Stored under the book's original store, so the local source filter still works.
        let rows = book_rows(&db, "B0TEST0001").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1.as_deref(), Some("audible"));
        let book = queries::find_book_by_asin(db.pool(), "B0TEST0001").await.unwrap().unwrap();
        assert_eq!(book.title, "The Test Book");
        assert_eq!(book.length_in_minutes, 321);
    }

    /// A server behind a reverse proxy under a sub-path (`https://host/librisync`):
    /// pairing, the device plan and the plan's file URLs all keep the path.
    #[tokio::test]
    async fn a_server_under_a_sub_path_keeps_its_path_everywhere() {
        let (url, seen) = mock_server(200, json!({"deviceId": "dev1", "token": "tok123"})).await;
        let creds_out = LibrisyncProvider
            .login(json!({"server_url": format!("{url}/librisync/"), "code": "ABCD2345", "name": "Pixel 6"}))
            .await
            .unwrap();
        assert_eq!(creds_out["server_url"], format!("{url}/librisync"));
        assert_eq!(seen.lock().unwrap()[0].path, "/librisync/api/v1/devices/pair");

        let (url, seen) = mock_server(200, device_plan("/api/v1/books/B0TEST0001/files/Book.m4b")).await;
        let server = format!("{url}/librisync");
        let db = Database::new_in_memory().await.unwrap();
        let plan = LibrisyncProvider
            .download_plan(&db, &creds(&server), "B0TEST0001", &json!({}))
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap()[0].path, "/librisync/api/v1/books/B0TEST0001/device-plan");
        match &plan.parts[0] {
            DownloadPart::Plain { url: part_url, headers, .. } => {
                assert_eq!(part_url, &format!("{server}/api/v1/books/B0TEST0001/files/Book.m4b"));
                assert_eq!(headers.get("Authorization").map(String::as_str), Some("Bearer tok123"));
            }
            other => panic!("unexpected part {other:?}"),
        }
    }

    #[test]
    fn part_urls_resolve_under_the_server_path_and_the_token_stays_there() {
        let conn = Connection {
            server_url: "https://host.example/librisync".into(),
            token: "tok".into(),
            account_id: "librisync:dev1".into(),
        };
        let cases = [
            ("https://host.example/librisync/api/v1/books/B1/files/a.m4b", "https://host.example/librisync/api/v1/books/B1/files/a.m4b", true),
            ("/api/v1/books/B1/archive.zip", "https://host.example/librisync/api/v1/books/B1/archive.zip", true),
            ("api/v1/books/B1/archive.zip", "https://host.example/librisync/api/v1/books/B1/archive.zip", true),
            // Same host, but another app on it: no token.
            ("https://host.example/other-app/x.zip", "https://host.example/other-app/x.zip", false),
            ("https://host.example/librisyncx/x.zip", "https://host.example/librisyncx/x.zip", false),
            ("http://host.example/librisync/x.zip", "http://host.example/librisync/x.zip", false),
            ("//cdn.example.com/x.zip", "https://cdn.example.com/x.zip", false),
            ("https://cdn.example.com/x.zip", "https://cdn.example.com/x.zip", false),
        ];
        for (input, expected, token) in cases {
            let mut part = DownloadPart::Zip { url: input.into(), headers: Default::default() };
            LibrisyncProvider::authorize_part(&mut part, &conn).unwrap();
            let DownloadPart::Zip { url, headers } = part else { unreachable!() };
            assert_eq!(url, expected, "{input}");
            assert_eq!(headers.contains_key("Authorization"), token, "{input}");
        }

        // At the root, a server-relative URL is simply under the root.
        let root = Connection { server_url: "http://192.168.1.5:8383".into(), ..conn };
        let mut part = DownloadPart::Zip { url: "/api/v1/books/B1/archive.zip".into(), headers: Default::default() };
        LibrisyncProvider::authorize_part(&mut part, &root).unwrap();
        let DownloadPart::Zip { url, headers } = part else { unreachable!() };
        assert_eq!(url, "http://192.168.1.5:8383/api/v1/books/B1/archive.zip");
        assert!(headers.contains_key("Authorization"));
    }

    #[tokio::test]
    async fn download_plan_keeps_a_servers_own_header_and_foreign_urls_untouched() {
        let mut body = device_plan("https://cdn.example.com/x.zip");
        body["plan"]["parts"][0] = json!({"kind": "zip", "url": "https://cdn.example.com/x.zip"});
        let (url, _) = mock_server(200, body).await;
        let db = Database::new_in_memory().await.unwrap();

        let plan = LibrisyncProvider
            .download_plan(&db, &creds(&url), "B0TEST0001", &json!({}))
            .await
            .unwrap();
        match &plan.parts[0] {
            DownloadPart::Zip { url, headers } => {
                assert_eq!(url, "https://cdn.example.com/x.zip");
                assert!(headers.is_empty(), "token must not go to another host");
            }
            other => panic!("unexpected part {other:?}"),
        }
    }

    #[tokio::test]
    async fn record_server_book_stores_a_compact_book_under_its_store_and_is_idempotent() {
        let db = Database::new_in_memory().await.unwrap();
        let book = json!({
            "id": "chirp_42",
            "title": "Found On The Phone",
            "authors": ["Ann Author"],
            "series": "Saga",
            "seriesSequence": "2",
            "provider": "chirp"
        });

        record_server_book(&db, book.clone(), "librisync:dev1").await.unwrap();
        record_server_book(&db, book, "librisync:dev1").await.unwrap();

        let rows = book_rows(&db, "chirp_42").await;
        assert_eq!(rows.len(), 1, "a second record must reuse the row");
        assert_eq!(rows[0].1.as_deref(), Some("chirp"));
        let stored = queries::find_book_by_asin(db.pool(), "chirp_42").await.unwrap().unwrap();
        assert_eq!(stored.title, "Found On The Phone");
    }

    #[tokio::test]
    async fn record_server_book_rejects_a_book_without_id_or_title() {
        let db = Database::new_in_memory().await.unwrap();
        assert!(record_server_book(&db, json!({"id": "", "title": "X"}), "a").await.is_err());
        assert!(record_server_book(&db, json!({"id": "B0X"}), "a").await.is_err());
        assert!(record_server_book(&db, json!({"id": "B0X", "title": "X"}), " ").await.is_err());
    }

    #[tokio::test]
    async fn download_plan_reuses_an_existing_standalone_row() {
        let (url, _) = mock_server(200, device_plan("/api/v1/books/B0TEST0001/files/Book.m4b")).await;
        let db = Database::new_in_memory().await.unwrap();
        let authors = vec!["Ann Author".to_string()];
        let (existing_id, _) = queries::insert_store_book(
            db.pool(),
            &queries::StoreBook {
                source: "audible",
                product_id: "B0TEST0001",
                title: "Synced On The Phone",
                subtitle: None,
                authors: &authors,
                narrators: &[],
                publisher: None,
                description: "",
                length_in_minutes: 1,
                cover_url: None,
                language: "english",
                date_published: None,
                is_abridged: false,
                is_downloadable: true,
                series: None,
                account: "phone-audible-account",
            },
        )
        .await
        .unwrap();

        LibrisyncProvider
            .download_plan(&db, &creds(&url), "B0TEST0001", &json!({}))
            .await
            .unwrap();

        let rows = book_rows(&db, "B0TEST0001").await;
        assert_eq!(rows, vec![(existing_id, Some("audible".to_string()))]);
    }

    #[tokio::test]
    async fn not_on_server_is_invalid_input_with_the_servers_message() {
        let (url, _) = mock_server(409, json!({"error": "not_on_server", "message": "The server doesn't have this book yet"})).await;
        let db = Database::new_in_memory().await.unwrap();
        let err = LibrisyncProvider
            .download_plan(&db, &creds(&url), "B0TEST0001", &json!({}))
            .await
            .unwrap_err();
        assert_eq!(err.error_code(), "invalid_input");
        assert!(err.to_string().contains("doesn't have this book yet"));
        assert!(err.to_string().contains("not_on_server"));
    }

    #[tokio::test]
    async fn a_revoked_device_is_auth_expired_and_missing_creds_are_too() {
        let (url, _) = mock_server(401, json!({"error": "unauthorized"})).await;
        let db = Database::new_in_memory().await.unwrap();
        let err = LibrisyncProvider
            .download_plan(&db, &creds(&url), "B0TEST0001", &json!({}))
            .await
            .unwrap_err();
        assert_eq!(err.error_code(), "auth_expired");

        let disconnected = json!({"account_id": "librisync:dev1", "identity": {"server_url": url}});
        let err = LibrisyncProvider
            .download_plan(&db, &disconnected, "B0TEST0001", &json!({}))
            .await
            .unwrap_err();
        assert_eq!(err.error_code(), "auth_expired");
    }

    #[tokio::test]
    async fn library_sync_is_refused() {
        let db = Database::new_in_memory().await.unwrap();
        assert!(LibrisyncProvider
            .sync_library_page(&db, &creds("https://x.example"), 1)
            .await
            .is_err());
    }
}
