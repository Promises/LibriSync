//! Audiobooks.com provider — a DRM-free MP3 audiobook store.
//!
//! Auth uses `/login` (`ci_session` + `formy_form_snack` cookies and `formy_form_token`
//! CSRF field) followed by `POST /login/authenticate`. Authenticated sessions are cached
//! in memory per account and only re-authenticated on `401`/`403`, a `/login` redirect, or
//! an expired `streamURL` response so repeated syncs and downloads do not trip
//! Audiobooks.com's per-IP login rate limit (`(ip)`).
//!
//! Owned books are scraped from `/browse/library`, metadata comes from each book page's
//! Schema.org JSON-LD, and `POST /book/streamURL/{id}` (with `formy_form_token`) returns
//! the tokenized MP3 URL.

use std::collections::HashMap;
use std::sync::{LazyLock, OnceLock};

use async_trait::async_trait;
use regex::Regex;
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use tokio::sync::Mutex;

use crate::api::library::SyncStats;
use crate::storage::{queries, Database};
use crate::{LibationError, Result};

use super::http;
use super::{
    CredentialBlob, DownloadPart, DownloadPlan, LoginInput, PlanOptions, Provider, ProviderId,
};

const BASE: &str = "https://www.audiobooks.com";
const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Prefix for Audiobooks.com ids in `Books.audible_product_id`. Their ids are short
/// integers and that column also holds ASINs, ISBNs, Chirp ids, and LibriVox ids, so an
/// unprefixed id could collide with another source's book.
const PRODUCT_PREFIX: &str = "audiobooksdotcom_";

/// Prefix for `Accounts.account_id`. Libro.fm keys accounts by bare email, so a person
/// with the same email at both stores would otherwise have one account overwrite the other.
const ACCOUNT_PREFIX: &str = "audiobooksdotcom:";

#[derive(Clone)]
struct CachedSession {
    client: Client,
    token: String,
}

static SESSIONS: OnceLock<Mutex<HashMap<String, CachedSession>>> = OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<String, CachedSession>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub struct AudiobooksdotcomProvider;

#[derive(Deserialize)]
struct ApiEnvelope<T> {
    status: Option<String>,
    message: Option<String>,
    data: Option<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamUrlData {
    #[serde(default)]
    stream_urls: Option<StreamUrls>,
    #[serde(default)]
    file_urls: Option<StreamUrls>,
    #[serde(default)]
    all_urls: Option<StreamUrls>,
}

#[derive(Deserialize)]
struct StreamUrls {
    mp3: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonLdBook {
    name: Option<String>,
    author: Option<serde_json::Value>,
    time_required: Option<String>,
    date_published: Option<String>,
    in_language: Option<String>,
    image: Option<String>,
    work_example: Option<JsonLdWorkExample>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonLdWorkExample {
    duration: Option<String>,
    read_by: Option<serde_json::Value>,
}

impl AudiobooksdotcomProvider {
    fn client() -> Result<Client> {
        http::build(http::builder(BROWSER_UA).cookie_store(true))
    }

    fn extract_token(html: &str) -> Result<String> {
        static RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r#"formy_form_token['"]?\s*(?:,\s*)?(?:value\s*:|=)\s*['"]?([0-9a-f]{32})['"]?"#,
            )
            .expect("valid regex")
        });
        RE.captures(html)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string())
            .ok_or_else(|| LibationError::ApiRequestFailed {
                message: "Audiobooks.com page did not contain formy_form_token".into(),
                status_code: None,
                endpoint: Some("/login".into()),
            })
    }

    fn credentials_of(creds: &CredentialBlob) -> Result<(String, String, String)> {
        let inner = creds.get("identity").unwrap_or(creds);
        let email = inner
            .get("email")
            .or_else(|| inner.get("username"))
            .or_else(|| creds.get("account_name"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| LibationError::AuthenticationFailed {
                message: "Missing Audiobooks.com email".into(),
                account_id: None,
            })?
            .to_string();
        let password = inner
            .get("password")
            .and_then(|v| v.as_str())
            .ok_or_else(|| LibationError::AuthenticationFailed {
                message: "Missing Audiobooks.com password".into(),
                account_id: Some(email.clone()),
            })?
            .to_string();
        let account_id = inner
            .get("account_id")
            .or_else(|| creds.get("account_id"))
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| format!("{ACCOUNT_PREFIX}{email}"));
        Ok((email, password, account_id))
    }

    async fn authenticate(email: &str, password: &str) -> Result<(Client, String)> {
        let client = Self::client()?;
        let login_html = client.get(format!("{BASE}/login")).send().await?.text().await?;
        let token = Self::extract_token(&login_html)?;

        let resp = client
            .post(format!("{BASE}/login/authenticate"))
            .header("Origin", BASE)
            .header("Referer", format!("{BASE}/login"))
            .header("X-Requested-With", "XMLHttpRequest")
            .form(&[
                ("target", "/memberhome"),
                ("ajax", "true"),
                ("loginEmail", email),
                ("loginPassword", password),
                ("formy_form_token", token.as_str()),
            ])
            .send()
            .await?;

        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            return Err(LibationError::ApiRequestFailed {
                message: format!("Audiobooks.com login rate-limited ({})", resp.status()),
                status_code: Some(resp.status().as_u16()),
                endpoint: Some("/login/authenticate".into()),
            });
        }
        if !resp.status().is_success() {
            return Err(LibationError::AuthenticationFailed {
                message: format!("Audiobooks.com login failed ({})", resp.status()),
                account_id: Some(email.to_string()),
            });
        }

        let env: ApiEnvelope<serde_json::Value> = resp.json().await?;
        if env.status.as_deref() != Some("success") {
            let msg = env
                .message
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "Invalid email or password".into());
            if msg.contains("(ip)") || msg.to_ascii_lowercase().contains("customer service") {
                return Err(LibationError::ApiRequestFailed {
                    message: format!("Audiobooks.com login rate-limited: {msg}"),
                    status_code: Some(429),
                    endpoint: Some("/login/authenticate".into()),
                });
            }
            return Err(LibationError::AuthenticationFailed {
                message: format!("Audiobooks.com login rejected: {msg}"),
                account_id: Some(email.to_string()),
            });
        }

        Ok((client, token))
    }

    async fn session_for(account_id: &str, email: &str, password: &str) -> Result<(Client, String)> {
        if let Some(cached) = sessions().lock().await.get(account_id).cloned() {
            return Ok((cached.client, cached.token));
        }
        let (client, token) = Self::authenticate(email, password).await?;
        sessions().lock().await.insert(
            account_id.to_string(),
            CachedSession {
                client: client.clone(),
                token: token.clone(),
            },
        );
        Ok((client, token))
    }

    async fn invalidate_session(account_id: &str) {
        sessions().lock().await.remove(account_id);
    }

    /// Extract `(book_id, detail_url)` pairs from `/browse/library` HTML, preserving order
    /// and deduplicating by `book_id`.
    fn parse_library_items(html: &str) -> Vec<(String, String)> {
        static RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r#"<a[^>]*\bdata-bookid="(\d+)"[^>]*\bhref="([^"]+)"|<a[^>]*\bhref="([^"]+/audiobook/[^"]+/(\d+))""#,
            )
            .expect("valid regex")
        });
        let mut seen = std::collections::HashSet::new();
        let mut items = Vec::new();
        for cap in RE.captures_iter(html) {
            let (id, href) = if let (Some(id), Some(href)) = (cap.get(1), cap.get(2)) {
                (id.as_str().to_string(), href.as_str().to_string())
            } else if let (Some(href), Some(id)) = (cap.get(3), cap.get(4)) {
                (id.as_str().to_string(), href.as_str().to_string())
            } else {
                continue;
            };
            if seen.insert(id.clone()) {
                let full_url = if href.starts_with("http") {
                    href
                } else if href.starts_with('/') {
                    format!("{BASE}{href}")
                } else {
                    format!("{BASE}/{href}")
                };
                items.push((id, full_url));
            }
        }
        items
    }

    fn has_next_page(html: &str, current_page: i32) -> bool {
        let next_page = current_page + 1;
        let next_href = format!("/browse/library?page={next_page}");
        if html.contains(&next_href) || html.contains(&format!("page={next_page}")) {
            return true;
        }
        static NEXT_RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"<li[^>]*class="[^"]*\bpage-item\b[^"]*\bnext\b[^"]*"[^>]*>"#)
                .expect("valid regex")
        });
        if let Some(m) = NEXT_RE.find(html) {
            return !m.as_str().contains("disabled");
        }
        false
    }

    fn extract_names(val: Option<&serde_json::Value>) -> Vec<String> {
        let Some(v) = val else { return Vec::new() };
        match v {
            serde_json::Value::Object(map) => map
                .get("name")
                .and_then(|n| n.as_str())
                .map(|s| vec![s.trim().to_string()])
                .unwrap_or_default(),
            serde_json::Value::Array(arr) => arr
                .iter()
                .filter_map(|item| item.get("name").and_then(|n| n.as_str()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            serde_json::Value::String(s) if !s.trim().is_empty() => vec![s.trim().to_string()],
            _ => Vec::new(),
        }
    }

    /// Parse Schema.org durations like `"13H0M0S"` or `"PT13H45M10S"` into whole minutes.
    fn parse_duration_minutes(raw: Option<&str>) -> i32 {
        static RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?").expect("valid regex")
        });
        let Some(s) = raw else { return 0 };
        let s = s.trim_start_matches("PT");
        let Some(cap) = RE.captures(s) else { return 0 };
        let h: i32 = cap.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
        let m: i32 = cap.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
        let sec: i32 = cap.get(3).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
        h * 60 + m + (sec / 60)
    }

    fn parse_json_ld(detail_html: &str) -> Option<JsonLdBook> {
        static RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?s)<script[^>]*type="application/ld\+json"[^>]*>(.*?)</script>"#)
                .expect("valid regex")
        });
        for cap in RE.captures_iter(detail_html) {
            let raw = cap.get(1)?.as_str().trim();
            if let Ok(book) = serde_json::from_str::<JsonLdBook>(raw) {
                if book.name.is_some() {
                    return Some(book);
                }
            }
        }
        None
    }

    fn parse_og_description(detail_html: &str) -> String {
        static RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?s)<meta[^>]*property="og:description"[^>]*content="([^"]*)""#)
                .expect("valid regex")
        });
        let Some(raw) = RE.captures(detail_html).and_then(|c| c.get(1)).map(|m| m.as_str()) else {
            return String::new();
        };
        raw.replace("&lt;br /&gt;", "\n")
            .replace("&lt;br/&gt;", "\n")
            .replace("&lt;br&gt;", "\n")
            .replace("&ldquo;", "\"")
            .replace("&rdquo;", "\"")
            .replace("&rsquo;", "'")
            .replace("&lsquo;", "'")
            .replace("&mdash;", "—")
            .replace("&ndash;", "–")
            .replace("&amp;", "&")
            .replace("&quot;", "\"")
            .trim()
            .to_string()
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
            .and_then(|v| v.as_str())
            .ok_or_else(|| LibationError::InvalidInput("email required".into()))?
            .trim()
            .to_string();
        let password = input
            .get("password")
            .and_then(|v| v.as_str())
            .ok_or_else(|| LibationError::InvalidInput("password required".into()))?
            .to_string();

        let (client, token) = Self::authenticate(&email, &password).await?;
        let account_id = format!("{ACCOUNT_PREFIX}{email}");
        sessions().lock().await.insert(
            account_id.clone(),
            CachedSession { client, token },
        );
        Ok(serde_json::json!({
            "account_id": account_id,
            "email": email,
            "password": password,
        }))
    }

    async fn refresh(&self, _creds: &CredentialBlob) -> Result<Option<CredentialBlob>> {
        Ok(None)
    }

    async fn sync_library_page(
        &self,
        db: &Database,
        creds: &CredentialBlob,
        page: i32,
    ) -> Result<SyncStats> {
        let (email, password, account_id) = Self::credentials_of(creds)?;
        let url = if page <= 1 {
            format!("{BASE}/browse/library")
        } else {
            format!("{BASE}/browse/library?page={page}")
        };

        let mut retried = false;
        let (client, lib_html) = loop {
            let (client, _) = Self::session_for(&account_id, &email, &password).await?;
            let resp = client.get(&url).send().await?;
            let final_path = resp.url().path().to_string();
            let status = resp.status();
            if !retried && (status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN || final_path == "/login") {
                retried = true;
                Self::invalidate_session(&account_id).await;
                continue;
            }
            if !status.is_success() {
                return Err(LibationError::ApiRequestFailed {
                    message: format!("Audiobooks.com library failed ({status})"),
                    status_code: Some(status.as_u16()),
                    endpoint: Some("/browse/library".into()),
                });
            }
            break (client, resp.text().await?);
        };
        let items = Self::parse_library_items(&lib_html);
        let has_more = Self::has_next_page(&lib_html, page);

        let mut added = 0i32;
        let mut updated = 0i32;
        let mut items_failed = 0i32;
        let mut errors = Vec::new();
        for (book_id, detail_url) in &items {
            let detail_html = match client.get(detail_url).send().await {
                Ok(r) if r.status().is_success() && r.url().path() != "/login" => {
                    match r.text().await {
                        Ok(t) => t,
                        Err(e) => {
                            items_failed += 1;
                            errors.push(format!("Audiobooks.com book {book_id} body read failed: {e}"));
                            continue;
                        }
                    }
                }
                Ok(r) => {
                    items_failed += 1;
                    errors.push(format!(
                        "Audiobooks.com book {book_id} detail failed ({}, {})",
                        r.status(),
                        r.url().path()
                    ));
                    continue;
                }
                Err(e) => {
                    items_failed += 1;
                    errors.push(format!("Audiobooks.com book {book_id} detail failed: {e}"));
                    continue;
                }
            };
            let ld = Self::parse_json_ld(&detail_html);
            let title = ld
                .as_ref()
                .and_then(|b| b.name.clone())
                .unwrap_or_else(|| format!("Audiobooks.com {book_id}"));
            let authors = Self::extract_names(ld.as_ref().and_then(|b| b.author.as_ref()));
            let narrators = Self::extract_names(
                ld.as_ref()
                    .and_then(|b| b.work_example.as_ref())
                    .and_then(|w| w.read_by.as_ref()),
            );
            let length_in_minutes = Self::parse_duration_minutes(
                ld.as_ref()
                    .and_then(|b| b.time_required.as_deref())
                    .or_else(|| {
                        ld.as_ref()
                            .and_then(|b| b.work_example.as_ref())
                            .and_then(|w| w.duration.as_deref())
                    }),
            );
            let cover_url = ld.as_ref().and_then(|b| b.image.clone());
            let date_published = ld.as_ref().and_then(|b| b.date_published.clone());
            let language = ld
                .as_ref()
                .and_then(|b| b.in_language.clone())
                .unwrap_or_else(|| "english".into());
            let description = Self::parse_og_description(&detail_html);

            let product_id = format!("{PRODUCT_PREFIX}{book_id}");
            let (_, inserted) = queries::insert_store_book(
                db.pool(),
                &queries::StoreBook {
                    source: ProviderId::Audiobooksdotcom.as_str(),
                    product_id: &product_id,
                    title: &title,
                    subtitle: None,
                    authors: &authors,
                    narrators: &narrators,
                    publisher: None,
                    description: &description,
                    length_in_minutes,
                    cover_url: cover_url.as_deref(),
                    language: &language,
                    date_published: date_published.as_deref(),
                    is_abridged: false,
                    is_downloadable: true,
                    series: None,
                    account: &account_id,
                },
            )
            .await?;
            if inserted {
                added += 1;
            } else {
                updated += 1;
            }
        }

        Ok(SyncStats {
            total_items: items.len() as i32,
            total_library_count: 0,
            books_added: added,
            books_updated: updated,
            books_absent: 0,
            errors,
            items_failed,
            has_more,
        })
    }

    async fn download_plan(
        &self,
        _db: &Database,
        creds: &CredentialBlob,
        item_ref: &str,
        _options: &PlanOptions,
    ) -> Result<DownloadPlan> {
        let (email, password, account_id) = Self::credentials_of(creds)?;
        let raw_id = item_ref.strip_prefix(PRODUCT_PREFIX).unwrap_or(item_ref);
        let endpoint = format!("/book/streamURL/{raw_id}");

        let mut retried = false;
        let url = loop {
            let (client, token) = Self::session_for(&account_id, &email, &password).await?;
            let resp = client
                .post(format!("{BASE}{endpoint}"))
                .header("Origin", BASE)
                .header("Referer", format!("{BASE}/book/stream/{raw_id}"))
                .header("X-Requested-With", "XMLHttpRequest")
                .form(&[("formy_form_token", token.as_str())])
                .send()
                .await?;
            let final_path = resp.url().path().to_string();
            let status = resp.status();
            if !retried
                && (status == StatusCode::UNAUTHORIZED
                    || status == StatusCode::FORBIDDEN
                    || final_path == "/login")
            {
                retried = true;
                Self::invalidate_session(&account_id).await;
                continue;
            }
            if !status.is_success() || final_path == "/login" {
                if status == StatusCode::UNAUTHORIZED
                    || status == StatusCode::FORBIDDEN
                    || final_path == "/login"
                {
                    return Err(LibationError::AuthenticationFailed {
                        message: format!("Audiobooks.com streamURL rejected session ({status})"),
                        account_id: Some(account_id),
                    });
                }
                return Err(LibationError::ApiRequestFailed {
                    message: format!("Audiobooks.com streamURL failed ({status})"),
                    status_code: Some(status.as_u16()),
                    endpoint: Some(endpoint),
                });
            }

            let env: ApiEnvelope<StreamUrlData> = resp.json().await?;
            let env_status = env.status.clone();
            let env_message = env.message.clone();
            let mp3_url = if env_status.as_deref() == Some("success") {
                env.data.and_then(|data| {
                    data.stream_urls
                        .and_then(|u| u.mp3)
                        .or_else(|| data.file_urls.and_then(|u| u.mp3))
                        .or_else(|| data.all_urls.and_then(|u| u.mp3))
                })
            } else {
                None
            };

            if let Some(url) = mp3_url {
                break url;
            }
            if !retried {
                // Audiobooks.com returns HTTP 200 {"status":"failure","message":"Error",...}
                // when ci_session has expired, so invalidate and re-authenticate once.
                retried = true;
                Self::invalidate_session(&account_id).await;
                continue;
            }
            let detail = match (env_status.as_deref(), env_message.as_deref()) {
                (Some(s), Some(m)) if !m.is_empty() => format!("status={s}, message={m}"),
                (Some(s), _) => format!("status={s}"),
                _ => "no mp3 URL".to_string(),
            };
            return Err(LibationError::ApiRequestFailed {
                message: format!("Audiobooks.com streamURL returned no mp3 URL ({detail})"),
                status_code: None,
                endpoint: Some(endpoint),
            });
        };

        Ok(DownloadPlan {
            parts: vec![DownloadPart::Plain {
                url,
                headers: Default::default(),
                filename: format!("{raw_id}.mp3"),
            }],
            embed_metadata: true,
            chapters: Vec::new(),
            join_parts: false,
            licence_throttled: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_duration_strings() {
        assert_eq!(AudiobooksdotcomProvider::parse_duration_minutes(Some("13H0M0S")), 780);
        assert_eq!(AudiobooksdotcomProvider::parse_duration_minutes(Some("PT2H30M45S")), 150);
        assert_eq!(AudiobooksdotcomProvider::parse_duration_minutes(Some("45M0S")), 45);
        assert_eq!(AudiobooksdotcomProvider::parse_duration_minutes(None), 0);
    }

    #[test]
    fn extracts_formy_token() {
        let html = r#"<script>var x = { name: 'formy_form_token', value: 'a750e748935267948e20a1e064ca8dc8' };</script>"#;
        assert_eq!(
            AudiobooksdotcomProvider::extract_token(html).unwrap(),
            "a750e748935267948e20a1e064ca8dc8"
        );
    }

    #[test]
    fn parses_library_items_deduped() {
        let html = r#"
            <a data-bookid="139393" href="https://www.audiobooks.com/audiobook/ask-and-the-answer/139393" class="no-decoration">
            <a href="https://www.audiobooks.com/audiobook/ask-and-the-answer/139393">dup</a>
            <a data-bookid="302441" href="/audiobook/other-book/302441">other</a>
        "#;
        let items = AudiobooksdotcomProvider::parse_library_items(html);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].0, "139393");
        assert_eq!(items[1].0, "302441");
        assert_eq!(items[1].1, "https://www.audiobooks.com/audiobook/other-book/302441");
    }

    #[test]
    fn parses_json_ld_metadata() {
        let html = r#"
            <script type="application/ld+json">
            {
                "@type": "Audiobook",
                "name": "The Ask and the Answer",
                "author": {"@type": "Person", "name": "Patrick Ness"},
                "timeRequired": "13H0M0S",
                "datePublished": "2010-09-28",
                "inLanguage": "en",
                "image": "https://covers.audiobooks.com/images/covers/large/9781441888983.jpg",
                "workExample": {
                    "duration": "13H0M0S",
                    "readBy": [{"@type": "Person", "name": "Angela Dawe"}, {"@type": "Person", "name": "Nick Podehl"}]
                }
            }
            </script>
        "#;
        let ld = AudiobooksdotcomProvider::parse_json_ld(html).unwrap();
        assert_eq!(ld.name.as_deref(), Some("The Ask and the Answer"));
        assert_eq!(AudiobooksdotcomProvider::extract_names(ld.author.as_ref()), vec!["Patrick Ness"]);
        assert_eq!(
            AudiobooksdotcomProvider::extract_names(ld.work_example.unwrap().read_by.as_ref()),
            vec!["Angela Dawe", "Nick Podehl"]
        );
    }

    #[test]
    fn reads_wrapped_server_account_credentials() {
        let wrapped = serde_json::json!({
            "account_id": "audiobooksdotcom:user@example.com",
            "account_name": "user@example.com",
            "provider": "audiobooksdotcom",
            "identity": {
                "account_id": "audiobooksdotcom:user@example.com",
                "email": "user@example.com",
                "password": "secret"
            }
        });
        let (email, password, account_id) = AudiobooksdotcomProvider::credentials_of(&wrapped).unwrap();
        assert_eq!(email, "user@example.com");
        assert_eq!(password, "secret");
        assert_eq!(account_id, "audiobooksdotcom:user@example.com");
    }
}
