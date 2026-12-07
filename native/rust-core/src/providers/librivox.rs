//! LibriVox provider (librivox.org) — public-domain audiobooks read by volunteers.
//!
//! LibriVox has no accounts and no purchase library: every book is free. So the
//! provider is a *catalogue* plus a *shelf*. The catalogue is LibriVox's JSON feed API
//! (`https://librivox.org/api/feed/audiobooks`, documented at
//! <https://librivox.org/api/info>), the same API the app's TypeScript client in
//! `src/services/librivox.ts` uses. The shelf is the books someone chose to add: each is
//! inserted with [`record_book`] and linked to the single `librivox` account. A library
//! "sync" therefore has nothing to fetch and changes nothing (see
//! [`Provider::sync_library_page`]).
//!
//! A book is its *sections*: one MP3 per section on archive.org, each with a stated
//! length in whole seconds. The download plan is one `Plain` part per section with
//! `join_parts` set and a chapter per section, exactly like Chirp's tracks, so the
//! engine joins them into one chaptered M4B, or cuts one MP3 per chapter.
//!
//! Facts verified against the live API on 2026-11-30:
//! * `?id=N&extended=1` returns the book with `sections[]` (`section_number`, `title`,
//!   `listen_url`, `playtime` in seconds as a string, `readers[]`); without
//!   `extended=1` there are no sections.
//! * "Not found" is HTTP 404 with `{"error":"Audiobooks could not be found"}`.
//! * `title=^words` is a prefix match on the title; a bare `title=words` must match the
//!   whole title. Leading articles are dropped from stored titles ("Time Machine").
//! * `coverart=1` adds `coverart_jpg` (CD cover art on archive.org); otherwise
//!   `https://archive.org/services/img/<item>` serves the archive.org item's image.
//! * There is no lookup by page URL. A book page (`https://librivox.org/<slug>/`) links
//!   its feed as `https://librivox.org/rss/<id>`, and archive.org's item metadata for a
//!   LibriVox recording carries the id as `call_number`.

use std::collections::HashSet;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

use crate::api::library::SyncStats;
use crate::storage::{queries, Database};
use crate::{LibationError, Result};

use super::http;
use super::{
    CredentialBlob, DownloadPart, DownloadPlan, LoginInput, PlanChapter, PlanOptions, Provider,
    ProviderId,
};

const API_URL: &str = "https://librivox.org/api/feed/audiobooks/";
const ARCHIVE_METADATA_URL: &str = "https://archive.org/metadata";

/// Prefix for LibriVox ids in `Books.audible_product_id` (the app uses the same one).
/// LibriVox ids are small integers that could collide with other stores' ids.
pub const PRODUCT_PREFIX: &str = "librivox_";

/// The one LibriVox "account": the shelf every added book is linked to.
pub const ACCOUNT_ID: &str = "librivox";

/// Most results one search returns (each carries its section list).
pub const MAX_SEARCH_RESULTS: u32 = 50;

/// Identifies the client without naming anyone. LibriVox and archive.org are volunteer
/// services; a recognisable User-Agent lets them see (and contact the project about)
/// the traffic, which a browser imitation would hide.
fn user_agent() -> String {
    format!(
        "LibriSync/{} (open-source audiobook manager; LibriVox catalogue client)",
        env!("CARGO_PKG_VERSION")
    )
}

fn client() -> Result<Client> {
    http::build(http::builder(&user_agent()).timeout(Duration::from_secs(30)))
}

/// One LibriVox recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibrivoxBook {
    /// The LibriVox project id ("817").
    pub id: String,
    pub title: String,
    pub authors: Vec<String>,
    /// Every reader of any section, in order of first appearance.
    pub readers: Vec<String>,
    /// Plain text (LibriVox descriptions are HTML).
    pub description: String,
    /// As LibriVox gives it ("English").
    pub language: String,
    pub total_secs: u64,
    pub cover_url: Option<String>,
    /// `https://librivox.org/<slug>/`.
    pub librivox_url: Option<String>,
    /// The archive.org item identifier (`time_machine_0805_librivox`).
    pub archive_item: Option<String>,
    /// The whole book as a ZIP of 64 kbps MP3s.
    pub zip_url: Option<String>,
    /// Year of the source text, when given.
    pub copyright_year: Option<String>,
    pub genres: Vec<String>,
    /// In playback order. Empty for search results fetched without sections.
    pub sections: Vec<LibrivoxSection>,
}

/// One section (usually a chapter) of a recording: one MP3 file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibrivoxSection {
    pub number: u32,
    pub title: String,
    pub duration_secs: u64,
    pub listen_url: String,
    pub readers: Vec<String>,
}

impl LibrivoxBook {
    /// `librivox_<id>`, the book's `Books.audible_product_id`.
    pub fn product_id(&self) -> String {
        product_id(&self.id)
    }
}

/// `librivox_<id>`.
pub fn product_id(id: &str) -> String {
    format!("{PRODUCT_PREFIX}{id}")
}

// ---------------------------------------------------------------- API shapes

/// Ids and numbers arrive as strings ("817", "1764"); accept numbers too.
fn loose_string<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<String>, D::Error> {
    Ok(match Option::<Value>::deserialize(d)? {
        Some(Value::String(s)) => Some(s),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    })
}

#[derive(Deserialize)]
struct ApiPage {
    #[serde(default)]
    books: Vec<ApiBook>,
}

#[derive(Deserialize)]
struct ApiBook {
    #[serde(deserialize_with = "loose_string", default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(deserialize_with = "loose_string", default)]
    copyright_year: Option<String>,
    #[serde(deserialize_with = "loose_string", default)]
    totaltimesecs: Option<String>,
    #[serde(default)]
    url_librivox: Option<String>,
    #[serde(default)]
    url_iarchive: Option<String>,
    #[serde(default)]
    url_zip_file: Option<String>,
    #[serde(default)]
    coverart_jpg: Option<String>,
    #[serde(default)]
    authors: Vec<ApiAuthor>,
    #[serde(default)]
    genres: Vec<ApiGenre>,
    #[serde(default)]
    sections: Vec<ApiSection>,
}

#[derive(Deserialize)]
struct ApiAuthor {
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    last_name: Option<String>,
}

#[derive(Deserialize)]
struct ApiGenre {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct ApiSection {
    #[serde(deserialize_with = "loose_string", default)]
    section_number: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    listen_url: Option<String>,
    #[serde(deserialize_with = "loose_string", default)]
    playtime: Option<String>,
    #[serde(default)]
    readers: Vec<ApiReader>,
}

#[derive(Deserialize)]
struct ApiReader {
    #[serde(default)]
    display_name: Option<String>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// `playtime` is seconds ("1764") today; older records used `H:MM:SS`.
fn parse_playtime(s: &str) -> u64 {
    let s = s.trim();
    if let Ok(secs) = s.parse::<u64>() {
        return secs;
    }
    s.split(':')
        .map(|p| p.trim().parse::<u64>().unwrap_or(0))
        .fold(0, |acc, p| acc * 60 + p)
}

/// The archive.org item identifier from `https://www.archive.org/details/<item>`.
fn archive_item_of(url: &str) -> Option<String> {
    let rest = url.split("/details/").nth(1)?;
    let item = rest.split(['/', '?', '#']).next()?.trim();
    (!item.is_empty()).then(|| item.to_string())
}

impl ApiBook {
    fn into_book(self) -> Option<LibrivoxBook> {
        let id = non_empty(self.id)?;
        let title = non_empty(self.title).unwrap_or_else(|| format!("LibriVox {id}"));

        let authors = self
            .authors
            .into_iter()
            .filter_map(|a| {
                let name = format!(
                    "{} {}",
                    a.first_name.unwrap_or_default().trim(),
                    a.last_name.unwrap_or_default().trim()
                );
                non_empty(Some(name))
            })
            .collect();

        let mut sections: Vec<LibrivoxSection> = self
            .sections
            .into_iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let listen_url = non_empty(s.listen_url)?;
                let number = s
                    .section_number
                    .as_deref()
                    .and_then(|n| n.trim().parse().ok())
                    .unwrap_or(i as u32);
                Some(LibrivoxSection {
                    number,
                    title: non_empty(s.title).unwrap_or_else(|| format!("Section {}", i + 1)),
                    duration_secs: s.playtime.as_deref().map(parse_playtime).unwrap_or(0),
                    listen_url,
                    readers: s.readers.into_iter().filter_map(|r| non_empty(r.display_name)).collect(),
                })
            })
            .collect();
        // Stable: sections that share a number keep the API's order.
        sections.sort_by_key(|s| s.number);

        let mut seen = HashSet::new();
        let readers = sections
            .iter()
            .flat_map(|s| s.readers.iter())
            .filter(|r| seen.insert(r.to_lowercase()))
            .cloned()
            .collect();

        let archive_item = self.url_iarchive.as_deref().and_then(archive_item_of);
        let cover_url = non_empty(self.coverart_jpg)
            .map(|u| u.replacen("http://", "https://", 1))
            .or_else(|| archive_item.as_ref().map(|item| format!("https://archive.org/services/img/{item}")));
        let total_secs = self
            .totaltimesecs
            .as_deref()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or_else(|| sections.iter().map(|s| s.duration_secs).sum());

        Some(LibrivoxBook {
            id,
            title,
            authors,
            readers,
            description: strip_html(self.description.as_deref().unwrap_or_default()),
            language: non_empty(self.language).unwrap_or_else(|| "English".into()),
            total_secs,
            cover_url,
            librivox_url: non_empty(self.url_librivox),
            archive_item,
            zip_url: non_empty(self.url_zip_file),
            copyright_year: non_empty(self.copyright_year)
                .filter(|y| y.len() == 4 && y.chars().all(|c| c.is_ascii_digit())),
            genres: self.genres.into_iter().filter_map(|g| non_empty(g.name)).collect(),
            sections,
        })
    }
}

/// Parse a feed response body. A 404's `{"error": ...}` body is an empty result.
pub fn parse_books(body: &str) -> Result<Vec<LibrivoxBook>> {
    let page: ApiPage = serde_json::from_str(body)?;
    Ok(page.books.into_iter().filter_map(ApiBook::into_book).collect())
}

/// Reduce LibriVox's HTML descriptions to plain text: `<br>`/`<p>` become line breaks,
/// other tags go, common entities are decoded.
pub fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after = &rest[lt + 1..];
        let looks_like_tag = after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!');
        match after.find('>') {
            Some(gt) if looks_like_tag => {
                let name: String = after[..gt]
                    .trim_start_matches('/')
                    .chars()
                    .take_while(char::is_ascii_alphanumeric)
                    .collect::<String>()
                    .to_ascii_lowercase();
                if matches!(name.as_str(), "br" | "p" | "div" | "li") {
                    out.push('\n');
                }
                rest = &after[gt + 1..];
            }
            _ => {
                out.push('<');
                rest = after;
            }
        }
    }
    out.push_str(rest);

    let decoded = decode_entities(&out);
    let mut text = String::new();
    let mut blank = 0;
    for line in decoded.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")) {
        if line.is_empty() {
            blank += 1;
            if blank > 1 || text.is_empty() {
                continue;
            }
        } else {
            blank = 0;
        }
        text.push_str(&line);
        text.push('\n');
    }
    text.trim_end().to_string()
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let decoded = after.find(';').filter(|semi| *semi <= 8).and_then(|semi| {
            let entity = &after[..semi];
            let c = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                e if e.starts_with("#x") || e.starts_with("#X") => {
                    u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32)
                }
                e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
                _ => None,
            };
            c.map(|c| (c, semi))
        });
        match decoded {
            Some((c, semi)) => {
                out.push(c);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------- catalogue

/// GET the feed with `params`; a 404 (LibriVox's "could not be found") is no books.
async fn feed(client: &Client, params: &[(&str, String)]) -> Result<Vec<LibrivoxBook>> {
    let mut query: Vec<(&str, String)> = vec![("format", "json".into())];
    query.extend(params.iter().cloned());
    let resp = client.get(API_URL).query(&query).send().await?;
    let status = resp.status();
    if status == StatusCode::NOT_FOUND {
        return Ok(Vec::new());
    }
    if !status.is_success() {
        return Err(LibationError::ApiRequestFailed {
            message: format!("LibriVox catalogue request failed ({status})"),
            status_code: Some(status.as_u16()),
            endpoint: Some("librivox/audiobooks".into()),
        });
    }
    parse_books(&resp.text().await?)
}

/// LibriVox stores titles without a leading article ("Time Machine").
fn without_article(q: &str) -> &str {
    let lower = q.to_ascii_lowercase();
    for article in ["the ", "a ", "an "] {
        if lower.starts_with(article) {
            return q[article.len()..].trim_start();
        }
    }
    q
}

/// Search the catalogue: titles starting with `query` (a leading article ignored),
/// then authors whose name starts with it, without duplicates, at most `limit`
/// (capped at [`MAX_SEARCH_RESULTS`]). Results include their sections.
pub async fn search(query: &str, limit: u32) -> Result<Vec<LibrivoxBook>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let limit = limit.clamp(1, MAX_SEARCH_RESULTS);
    let client = client()?;
    let params = |field: &'static str, prefix: &str| {
        [
            (field, format!("^{prefix}")),
            ("extended", "1".to_string()),
            ("coverart", "1".to_string()),
            ("limit", limit.to_string()),
        ]
    };
    let mut books = feed(&client, &params("title", without_article(query))).await?;
    if (books.len() as u32) < limit {
        // The author filter matches a last name ("wells"), so try the query's last word.
        let last = query.split_whitespace().last().unwrap_or(query);
        let by_author = feed(&client, &params("author", last)).await?;
        let mut seen: HashSet<String> = books.iter().map(|b| b.id.clone()).collect();
        books.extend(by_author.into_iter().filter(|b| seen.insert(b.id.clone())));
    }
    books.truncate(limit as usize);
    Ok(books)
}

/// One book with its sections, by LibriVox id.
pub async fn fetch_book(id: &str) -> Result<LibrivoxBook> {
    let id = id.trim().trim_start_matches(PRODUCT_PREFIX);
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err(LibationError::InvalidInput(format!("Not a LibriVox id: {id}")));
    }
    let client = client()?;
    let params = [
        ("id", id.to_string()),
        ("extended", "1".to_string()),
        ("coverart", "1".to_string()),
    ];
    feed(&client, &params)
        .await?
        .into_iter()
        .find(|b| b.id == id)
        .ok_or_else(|| LibationError::RecordNotFound(format!("LibriVox book {id}")))
}

// ---------------------------------------------------------------- references

/// What a user may paste to name a book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BookRef {
    /// A LibriVox id: `817`, `librivox_817`, `https://librivox.org/rss/817`, or an API
    /// URL with `id=817`.
    Id(String),
    /// A book page, `https://librivox.org/<slug>/` (normalised to that form).
    Page(String),
    /// An archive.org item, `https://archive.org/details/<item>`.
    ArchiveItem(String),
}

/// Recognise a book reference without any network access. Supported:
/// * a bare id (`817`) or product id (`librivox_817`);
/// * `librivox.org/rss/817` and API URLs carrying `id=817`;
/// * a book page `librivox.org/<slug>/` (http/https, `www.` optional, trailing slash
///   optional) — resolved by [`resolve_book_ref`];
/// * an archive.org item `archive.org/details/<item>` — resolved by its metadata.
pub fn parse_book_ref(input: &str) -> Option<BookRef> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let bare = s.strip_prefix(PRODUCT_PREFIX).unwrap_or(s);
    if bare.chars().all(|c| c.is_ascii_digit()) {
        return id_ref(bare);
    }

    let with_scheme = if s.contains("://") { s.to_string() } else { format!("https://{s}") };
    let url = url::Url::parse(&with_scheme).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let segments: Vec<&str> = url.path_segments()?.filter(|p| !p.is_empty()).collect();
    match host {
        "librivox.org" => {
            if let Some((_, id)) = url.query_pairs().find(|(k, _)| k == "id" || k == "project_id") {
                return id_ref(&id);
            }
            match segments.as_slice() {
                ["rss", id] => id_ref(id),
                [slug] if is_slug(slug) => Some(BookRef::Page(format!("https://librivox.org/{slug}/"))),
                _ => None,
            }
        }
        "archive.org" => match segments.as_slice() {
            ["details", item, ..] if is_slug(item) => Some(BookRef::ArchiveItem(item.to_string())),
            _ => None,
        },
        _ => None,
    }
}

/// A plausible LibriVox id (digits, no leading zeros, at most nine of them).
fn id_ref(s: &str) -> Option<BookRef> {
    let id = s.trim().trim_start_matches('0');
    (!id.is_empty() && id.len() <= 9 && id.chars().all(|c| c.is_ascii_digit()))
        .then(|| BookRef::Id(id.to_string()))
}

/// Page slugs and archive.org identifiers: letters, digits, `-`, `_`, `.`.
fn is_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !matches!(s, "search" | "api" | "rss" | "pages" | "category" | "author" | "reader" | "group")
}

/// The id a book page links its feed under (`librivox.org/rss/<id>`), if any.
pub fn id_from_page_html(html: &str) -> Option<String> {
    const MARKER: &str = "librivox.org/rss/";
    let mut ids = html.match_indices(MARKER).filter_map(|(i, _)| {
        let digits: String = html[i + MARKER.len()..].chars().take_while(char::is_ascii_digit).collect();
        (!digits.is_empty()).then_some(digits)
    });
    let first = ids.next()?;
    // A page that links several feeds isn't one book's page.
    ids.all(|id| id == first).then_some(first)
}

/// The LibriVox id archive.org's item metadata carries (`call_number`), if any.
pub fn id_from_archive_metadata(metadata: &Value) -> Option<String> {
    let m = metadata.get("result").unwrap_or(metadata);
    let id = m.get("call_number").and_then(|v| match v {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })?;
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then_some(id)
}

fn same_page(a: &str, b: &str) -> bool {
    let norm = |u: &str| {
        u.trim()
            .trim_end_matches('/')
            .replacen("http://", "https://", 1)
            .replacen("://www.", "://", 1)
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

/// The LibriVox id a reference names. Book pages are resolved by reading the page's
/// feed link, falling back to a title search built from the slug; archive.org items by
/// their metadata's `call_number`. Either is confirmed against the book's own
/// `url_librivox` / `url_iarchive` before it is believed.
pub async fn resolve_book_ref(r: &BookRef) -> Result<String> {
    match r {
        BookRef::Id(id) => Ok(id.clone()),
        BookRef::Page(page) => resolve_page(page).await,
        BookRef::ArchiveItem(item) => resolve_archive_item(item).await,
    }
}

async fn resolve_page(page: &str) -> Result<String> {
    let client = client()?;
    let resp = client.get(page).send().await?;
    let status = resp.status();
    if status.is_success() {
        let html = resp.text().await?;
        if let Some(id) = id_from_page_html(&html) {
            let book = fetch_book(&id).await?;
            if book.librivox_url.as_deref().is_some_and(|u| same_page(u, page)) {
                return Ok(id);
            }
        }
    } else if status != StatusCode::NOT_FOUND {
        return Err(LibationError::ApiRequestFailed {
            message: format!("LibriVox page {page} failed ({status})"),
            status_code: Some(status.as_u16()),
            endpoint: Some("librivox/page".into()),
        });
    }

    // Fallback: "the-time-machine-by-hg-wells" → titles starting "time machine".
    let slug = page.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    let title_part = slug.rsplit_once("-by-").map(|(t, _)| t).unwrap_or(slug);
    let words = title_part.replace('-', " ");
    let params = [
        ("title", format!("^{}", without_article(&words))),
        ("fields", "{id,title,url_librivox}".to_string()),
        ("limit", "50".to_string()),
    ];
    let candidates = feed(&client, &params).await?;
    candidates
        .into_iter()
        .find(|b| b.librivox_url.as_deref().is_some_and(|u| same_page(u, page)))
        .map(|b| b.id)
        .ok_or_else(|| LibationError::RecordNotFound(format!("No LibriVox book at {page}")))
}

async fn resolve_archive_item(item: &str) -> Result<String> {
    let client = client()?;
    let resp = client.get(format!("{ARCHIVE_METADATA_URL}/{item}/metadata")).send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(LibationError::ApiRequestFailed {
            message: format!("archive.org metadata for {item} failed ({status})"),
            status_code: Some(status.as_u16()),
            endpoint: Some("archive.org/metadata".into()),
        });
    }
    let metadata: Value = resp.json().await?;
    let id = id_from_archive_metadata(&metadata).ok_or_else(|| {
        LibationError::RecordNotFound(format!("archive.org item {item} is not a LibriVox recording"))
    })?;
    let book = fetch_book(&id).await?;
    if book.archive_item.as_deref().is_some_and(|i| i.eq_ignore_ascii_case(item)) {
        Ok(id)
    } else {
        Err(LibationError::RecordNotFound(format!(
            "archive.org item {item} does not match LibriVox book {id}"
        )))
    }
}

// ---------------------------------------------------------------- shelf and plan

/// Put `book` on the shelf: insert it (source `librivox`, product id
/// `librivox_<id>`) or link an existing row to `account_id`. Returns the book id and
/// whether it was newly inserted.
pub async fn record_book(db: &Database, account_id: &str, book: &LibrivoxBook) -> Result<(i64, bool)> {
    let product_id = book.product_id();
    let language = book.language.to_ascii_lowercase();
    // The column is read back as a date, so the text's year is stored as 1 January.
    let published = book.copyright_year.as_deref().map(|y| format!("{y}-01-01"));
    queries::insert_store_book(
        db.pool(),
        &queries::StoreBook {
            source: ProviderId::Librivox.as_str(),
            product_id: &product_id,
            isbn: None,
            title: &book.title,
            subtitle: None,
            authors: &book.authors,
            narrators: &book.readers,
            publisher: Some("LibriVox"),
            description: &book.description,
            length_in_minutes: ((book.total_secs + 30) / 60) as i32,
            cover_url: book.cover_url.as_deref(),
            language: &language,
            date_published: published.as_deref(),
            is_abridged: false,
            is_downloadable: !book.sections.is_empty(),
            series: None,
            account: account_id,
        },
    )
    .await
}

/// Take a book off the shelf: mark its link to `account_id` deleted (the `Books` row
/// stays, so adding it again restores it). Returns whether it was on the shelf.
pub async fn remove_book(db: &Database, account_id: &str, product_id: &str) -> Result<bool> {
    let unlinked = sqlx::query(
        "UPDATE BookAccounts SET is_deleted = 1
         WHERE account = ? AND is_deleted = 0
           AND book_id = (SELECT book_id FROM Books WHERE audible_product_id = ?)",
    )
    .bind(account_id)
    .bind(product_id)
    .execute(db.pool())
    .await?
    .rows_affected();
    Ok(unlinked > 0)
}

/// The download plan for a book with sections: one MP3 part per section, joined, with a
/// chapter per section timed by the stated lengths (the engine re-times them from the
/// files).
pub fn plan_from_book(book: &LibrivoxBook) -> Result<DownloadPlan> {
    if book.sections.is_empty() {
        return Err(LibationError::InvalidData(format!(
            "LibriVox book {} has no sections to download",
            book.id
        )));
    }
    let mut parts = Vec::with_capacity(book.sections.len());
    let mut chapters = Vec::with_capacity(book.sections.len());
    let mut cursor = 0u64;
    for (i, section) in book.sections.iter().enumerate() {
        parts.push(DownloadPart::Plain {
            url: section.listen_url.replacen("http://", "https://", 1),
            headers: [("User-Agent".to_string(), user_agent())].into_iter().collect(),
            filename: format!("{:03}.{}", i + 1, audio_extension(&section.listen_url)),
        });
        let end = cursor + section.duration_secs * 1000;
        chapters.push(PlanChapter { title: section.title.clone(), start_ms: cursor, end_ms: end });
        cursor = end;
    }
    Ok(DownloadPlan { parts, embed_metadata: true, chapters, join_parts: true, licence_throttled: false })
}

fn audio_extension(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    if path.ends_with(".ogg") {
        "ogg"
    } else if path.ends_with(".m4a") {
        "m4a"
    } else {
        "mp3"
    }
}

pub struct LibrivoxProvider;

#[async_trait]
impl Provider for LibrivoxProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Librivox
    }

    /// No sign-in: LibriVox is free. The "credential" only names the shelf account.
    async fn login(&self, _input: LoginInput) -> Result<CredentialBlob> {
        Ok(json!({ "account_id": ACCOUNT_ID }))
    }

    async fn refresh(&self, _creds: &CredentialBlob) -> Result<Option<CredentialBlob>> {
        Ok(None)
    }

    /// LibriVox has no purchase library to read: the shelf is whatever was added with
    /// [`record_book`], so a sync finds nothing and changes nothing.
    async fn sync_library_page(&self, _db: &Database, _creds: &CredentialBlob, _page: i32) -> Result<SyncStats> {
        Ok(SyncStats {
            total_items: 0,
            total_library_count: 0,
            books_added: 0,
            books_updated: 0,
            books_absent: 0,
            errors: Vec::new(),
            items_failed: 0,
            has_more: false,
        })
    }

    /// `item_ref` is `librivox_<id>` (or the bare id). The output format is applied by
    /// the engine after joining, so there are no per-download options.
    async fn download_plan(
        &self,
        _db: &Database,
        _creds: &CredentialBlob,
        item_ref: &str,
        _options: &PlanOptions,
    ) -> Result<DownloadPlan> {
        let book = fetch_book(item_ref).await?;
        plan_from_book(&book)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOK_FIXTURE: &str = include_str!("../../test_fixtures/librivox_book_12492.json");
    const SEARCH_FIXTURE: &str = include_str!("../../test_fixtures/librivox_search_raven.json");

    fn fixture_book() -> LibrivoxBook {
        parse_books(BOOK_FIXTURE).unwrap().remove(0)
    }

    #[test]
    fn a_book_parses_with_sections_readers_and_cover() {
        let book = fixture_book();
        assert_eq!(book.id, "12492");
        assert_eq!(book.product_id(), "librivox_12492");
        assert_eq!(book.authors, vec!["Edgar Allan Poe"]);
        assert_eq!(book.sections.len(), 3);
        assert!(book.sections.windows(2).all(|w| w[0].number <= w[1].number));
        assert!(book.sections.iter().all(|s| s.listen_url.ends_with(".mp3") && s.duration_secs > 0));
        assert!(!book.readers.is_empty());
        assert!(book.total_secs > 0);
        assert!(book.cover_url.as_deref().is_some_and(|u| u.starts_with("https://")));
        assert!(book.archive_item.is_some());
        assert!(book.librivox_url.as_deref().is_some_and(|u| u.starts_with("https://librivox.org/")));
        assert!(!book.description.contains('<'), "{}", book.description);
    }

    #[test]
    fn search_results_parse_and_not_found_is_empty() {
        let books = parse_books(SEARCH_FIXTURE).unwrap();
        assert!(books.len() >= 2);
        assert!(books.iter().all(|b| !b.id.is_empty() && !b.title.is_empty()));
        assert!(parse_books(r#"{"error":"Audiobooks could not be found"}"#).unwrap().is_empty());
    }

    #[test]
    fn the_plan_joins_one_mp3_per_section_with_cumulative_chapters() {
        let book = fixture_book();
        let plan = plan_from_book(&book).unwrap();
        assert!(plan.join_parts && plan.embed_metadata && !plan.licence_throttled);
        assert_eq!(plan.parts.len(), 3);
        for (i, part) in plan.parts.iter().enumerate() {
            match part {
                DownloadPart::Plain { url, filename, headers } => {
                    assert_eq!(filename, &format!("{:03}.mp3", i + 1));
                    assert!(url.starts_with("https://"));
                    assert!(headers["User-Agent"].starts_with("LibriSync/"));
                }
                _ => panic!("LibriVox plans are plain parts only"),
            }
        }
        assert_eq!(plan.chapters[0].start_ms, 0);
        for w in plan.chapters.windows(2) {
            assert_eq!(w[0].end_ms, w[1].start_ms);
        }
        let total: u64 = book.sections.iter().map(|s| s.duration_secs * 1000).sum();
        assert_eq!(plan.chapters.last().unwrap().end_ms, total);
        assert_eq!(plan.chapters[0].title, book.sections[0].title);
    }

    #[test]
    fn a_book_without_sections_has_no_plan() {
        let mut book = fixture_book();
        book.sections.clear();
        assert!(plan_from_book(&book).is_err());
    }

    #[test]
    fn playtime_is_seconds_or_clock_time() {
        assert_eq!(parse_playtime("1764"), 1764);
        assert_eq!(parse_playtime("0:29:24"), 1764);
        assert_eq!(parse_playtime("29:24"), 1764);
        assert_eq!(parse_playtime("junk"), 0);
    }

    #[test]
    fn references_are_recognised_without_the_network() {
        let id = |s: &str| Some(BookRef::Id(s.into()));
        assert_eq!(parse_book_ref("817"), id("817"));
        assert_eq!(parse_book_ref(" librivox_817 "), id("817"));
        assert_eq!(parse_book_ref("https://librivox.org/rss/817"), id("817"));
        assert_eq!(parse_book_ref("https://librivox.org/api/feed/audiobooks/?id=817&format=json"), id("817"));
        assert_eq!(
            parse_book_ref("https://librivox.org/the-time-machine-by-hg-wells/"),
            Some(BookRef::Page("https://librivox.org/the-time-machine-by-hg-wells/".into()))
        );
        assert_eq!(
            parse_book_ref("http://www.librivox.org/the-time-machine-by-hg-wells"),
            Some(BookRef::Page("https://librivox.org/the-time-machine-by-hg-wells/".into()))
        );
        assert_eq!(
            parse_book_ref("librivox.org/the-time-machine-by-hg-wells/"),
            Some(BookRef::Page("https://librivox.org/the-time-machine-by-hg-wells/".into()))
        );
        assert_eq!(
            parse_book_ref("https://www.archive.org/details/time_machine_0805_librivox"),
            Some(BookRef::ArchiveItem("time_machine_0805_librivox".into()))
        );
        for bad in ["", "abc", "https://example.com/817", "https://librivox.org/", "https://librivox.org/search/",
            "https://librivox.org/a/b/", "1234567890123"]
        {
            assert_eq!(parse_book_ref(bad), None, "{bad}");
        }
    }

    #[test]
    fn page_and_archive_ids_are_read_from_their_markers() {
        let html = r#"<a href="itpc://librivox.org/rss/817">x</a><a href="https://librivox.org/rss/817">RSS</a>"#;
        assert_eq!(id_from_page_html(html), Some("817".into()));
        assert_eq!(id_from_page_html("<p>no feed</p>"), None);
        assert_eq!(id_from_page_html("librivox.org/rss/1 librivox.org/rss/2"), None, "a list page");
        assert_eq!(
            id_from_archive_metadata(&json!({ "result": { "call_number": "817", "title": "x" } })),
            Some("817".into())
        );
        assert_eq!(id_from_archive_metadata(&json!({ "result": { "title": "x" } })), None);
        assert!(same_page("https://librivox.org/x/", "http://www.librivox.org/x"));
    }

    #[test]
    fn html_descriptions_become_plain_text() {
        assert_eq!(
            strip_html("Letters &amp; more.<br /><br />Read by <i>K</i> &#8212; ok"),
            "Letters & more.\n\nRead by K \u{2014} ok"
        );
        assert_eq!(strip_html("3 < 4 &nope; end"), "3 < 4 &nope; end");
    }

    #[test]
    fn titles_lose_a_leading_article_for_search() {
        assert_eq!(without_article("The Time Machine"), "Time Machine");
        assert_eq!(without_article("an Iliad"), "Iliad");
        assert_eq!(without_article("Theory"), "Theory");
    }

    #[tokio::test]
    async fn recording_a_book_puts_it_on_the_shelf_once() {
        let db = Database::new_in_memory().await.unwrap();
        let book = fixture_book();
        let (id, inserted) = record_book(&db, ACCOUNT_ID, &book).await.unwrap();
        assert!(inserted);
        let (again, inserted) = record_book(&db, ACCOUNT_ID, &book).await.unwrap();
        assert_eq!((again, inserted), (id, false));
        let (source, product, minutes): (String, String, i64) = sqlx::query_as(
            "SELECT source, audible_product_id, length_in_minutes FROM Books WHERE book_id = ?",
        )
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!((source.as_str(), product.as_str()), ("librivox", "librivox_12492"));
        assert_eq!(minutes, ((book.total_secs + 30) / 60) as i64);
        let linked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM BookAccounts WHERE book_id = ? AND account = ?")
            .bind(id)
            .bind(ACCOUNT_ID)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(linked, 1);

        assert!(remove_book(&db, ACCOUNT_ID, "librivox_12492").await.unwrap());
        assert!(!remove_book(&db, ACCOUNT_ID, "librivox_12492").await.unwrap(), "already off the shelf");
        let (back, inserted) = record_book(&db, ACCOUNT_ID, &book).await.unwrap();
        assert_eq!((back, inserted), (id, false), "adding it again restores the same row");
        let deleted: i64 = sqlx::query_scalar("SELECT is_deleted FROM BookAccounts WHERE book_id = ?")
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(deleted, 0);
    }

    #[tokio::test]
    async fn no_sign_in_and_nothing_to_sync() {
        let db = Database::new_in_memory().await.unwrap();
        let p = LibrivoxProvider;
        let creds = p.login(json!({})).await.unwrap();
        assert_eq!(creds["account_id"], ACCOUNT_ID);
        assert!(p.refresh(&creds).await.unwrap().is_none());
        let stats = p.sync_library_page(&db, &creds, 1).await.unwrap();
        assert!(!stats.has_more);
        assert_eq!((stats.books_added, stats.books_updated, stats.items_failed), (0, 0, 0));
    }
}
