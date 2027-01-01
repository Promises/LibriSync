// LibriSync - Audible Library Sync for Mobile
// Copyright (C) 2025 Henning Berge
//
// This program is a Rust port of Libation (https://github.com/rmcrackan/Libation)
// Original work Copyright (C) Libation contributors
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program. If not, see <https://www.gnu.org/licenses/>.

//! Library management and synchronization
//!
//! This module implements library sync functionality to retrieve and synchronize audiobook
//! data from the Audible API, porting from Libation's C# implementation.
//!
//! # Reference C# Sources
//! - **`AudibleUtilities/ApiExtended.cs`** - GetLibraryValidatedAsync() and getItemsAsync()
//! - **External: `AudibleApi/LibraryOptions.cs`** - Query parameters for library endpoint
//! - **External: `AudibleApi/Common/Item.cs`** - Library item model (LibraryDtoV10.cs)
//! - **`DtoImporterService/LibraryBookImporter.cs`** - Import library items to database
//! - **`DtoImporterService/BookImporter.cs`** - Import book metadata
//! - **`DtoImporterService/SeriesImporter.cs`** - Import series relationships
//! - **`DtoImporterService/ContributorImporter.cs`** - Import author/narrator data
//! - **`ApplicationServices/LibraryCommands.cs`** - High-level library sync operations
//!
//! # API Endpoint Reference
//! **Primary endpoint:** `GET https://api.audible.{domain}/1.0/library`
//!
//! **Query Parameters:**
//! - `num_results` - Page size (default 50, max 1000)
//! - `page` - Page number (starts at 1)
//! - `response_groups` - Comma-separated list of data groups to include:
//!   - `media` - Cover images
//!   - `product_attrs` - Available codecs and audio assets
//!   - `product_desc` - Product description
//!   - `product_extended_attrs` - Extended attributes
//!   - `relationships` - Series/episode relationships
//!   - `contributors` - Author/narrator details
//!   - `rating` - Rating information
//!   - `series` - Series information
//!   - `category_ladders` - Category hierarchies
//!   - `pdf_url` - PDF supplement URL
//!   - `origin_asin` - Original ASIN
//!   - `is_finished` - Completion status
//!   - `provided_review` - User review
//!   - `product_plans` - Subscription plans
//!
//! # Pagination Pattern (from ApiExtended.cs:98-123)
//! 1. Fetch pages concurrently (MaxConcurrency = 10)
//! 2. Process in batches of 50 items
//! 3. Handle episode/series parent relationships separately
//! 4. Merge all results into single collection
//!
//! # Database Upsert Strategy (from LibraryBookImporter.cs:30-96)
//! 1. Import books via BookImporter (creates/updates Book records)
//! 2. Upsert LibraryBook records (account ownership)
//! 3. Link contributors (authors, narrators, publishers)
//! 4. Link series with order
//! 5. Link categories via ladders
//! 6. Mark absent books (removed from library)

use crate::api::auth::Account;
use crate::api::client::AudibleClient;
use crate::error::{LibationError, Result};
use crate::storage::models::{ContentType, NewCategoryLadder, Role};
use crate::storage::queries::CURRENT_SYNC_OF_ACCOUNT_2;
use crate::storage::{Database, WriteTransaction};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{types::Json, SqliteConnection};
use std::collections::{HashMap, HashSet};

fn null_to_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// A bad format entry should not cost the title or its other encodings.
fn audio_entries<'de, D, T>(deserializer: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let serde_json::Value::Array(entries) = serde_json::Value::deserialize(deserializer)? else {
        return Ok(Vec::new());
    };
    Ok(entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect())
}

/// A contributor list as Audible sends it, cleaned: `null` lists and `null` entries are
/// dropped, and so are people without a name. Upstream's `ContributorSanitizer`
/// (Libation 09e610fe): a nameless contributor would be linked as a blank author or
/// narrator, and would defeat the "no narrators means the authors narrate" fallback.
fn people<'de, D>(deserializer: D) -> std::result::Result<Vec<Person>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let list = Option::<Vec<Option<Person>>>::deserialize(deserializer)?.unwrap_or_default();
    Ok(list
        .into_iter()
        .flatten()
        .filter(|person| !person.name.trim().is_empty())
        .collect())
}

/// A title, with upstream's `[blank title]` stand-in for a missing or blank one (podcast
/// episodes have arrived without). Reference: AudibleApiValidators.cs `BookValidator`.
fn title_or_placeholder<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let title = Option::<String>::deserialize(deserializer)?.unwrap_or_default();
    Ok(if title.trim().is_empty() {
        "[blank title]".to_string()
    } else {
        title
    })
}

/// Any JSON value; only a non-blank string is kept (trimmed). Audible has only ever sent a
/// string or null as `copyright`, and anything else must not reach a file tag.
/// Reference: Libation 178b7ee1 `Item.CopyrightString()`.
fn string_only<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    })
}

/// An integer that may arrive as a number or a numeric string; anything else is `None`
/// rather than a failed item.
fn lenient_i64<'de, D>(deserializer: D) -> std::result::Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

/// An RFC 3339 timestamp, or `None` for anything unparseable rather than a failed item.
fn lenient_datetime<'de, D>(deserializer: D) -> std::result::Result<Option<DateTime<Utc>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(s) => DateTime::parse_from_rfc3339(s.trim())
            .ok()
            .map(|dt| dt.with_timezone(&Utc)),
        _ => None,
    })
}

// ============================================================================
// API REQUEST/RESPONSE STRUCTURES
// ============================================================================

/// Library query options
/// Maps to C# `LibraryOptions` in AudibleApi/LibraryOptions.cs
///
/// Reference: ApiExtended.cs:122-133
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryOptions {
    /// Number of results per page (default 50, max 1000)
    #[serde(rename = "num_results")]
    pub number_of_results_per_page: i32,

    /// Page number (1-indexed)
    #[serde(rename = "page")]
    pub page_number: i32,

    /// Filter by purchase date (ISO 8601)
    #[serde(rename = "purchased_after", skip_serializing_if = "Option::is_none")]
    pub purchased_after: Option<String>,

    /// Response groups (controls which fields are included)
    /// Comma-separated string: "media,product_desc,relationships,contributors"
    #[serde(rename = "response_groups")]
    pub response_groups: String,

    /// Sort order (PURCHASE_DATE, TITLE, AUTHOR, etc.)
    #[serde(rename = "sort_by")]
    pub sort_by: String,

    /// Image sizes to include (e.g., "500,1215")
    #[serde(rename = "image_sizes", skip_serializing_if = "Option::is_none")]
    pub image_sizes: Option<String>,
}

impl Default for LibraryOptions {
    /// Default options for full library sync
    /// Reference: ApplicationServices/LibraryCommands.cs:122-133
    fn default() -> Self {
        Self {
            // Audible allows up to 1000 per page. Bigger pages mean fewer requests for a
            // large library (a 600-book library is 3 requests, not 13), and every request
            // is a chance for a transient empty/failed response to truncate the sync.
            number_of_results_per_page: 250,
            page_number: 1,
            purchased_after: None,
            response_groups: [
                "rating",
                "media",
                "product_attrs",
                "relationships",
                "product_desc",
                "contributors",
                "provided_review",
                "product_plans",
                "series",
                "category_ladders",
                "product_extended_attrs",
                "pdf_url",
                "origin_asin",
                "is_finished",
                // `copyright` (Libation 178b7ee1).
                "product_details",
            ]
            .join(","),
            sort_by: "PurchaseDate".to_string(),
            image_sizes: Some("500,1215".to_string()),
        }
    }
}

/// Library API response container
/// Maps to response from GET /1.0/library
#[derive(Debug, Clone, Deserialize)]
pub struct LibraryResponse {
    /// List of library items
    #[serde(default, deserialize_with = "null_to_default")]
    pub items: Vec<LibraryItem>,

    /// Total number of items in library (optional - not always included)
    #[serde(default)]
    pub total_results: Option<i32>,

    /// Current page number (optional - not always included)
    #[serde(default)]
    pub page: Option<i32>,

    /// Number of items in this page (optional - not always included)
    #[serde(default)]
    pub num_results: Option<i32>,

    /// Response groups included in response (array of strings)
    #[serde(default)]
    pub response_groups: Option<Vec<String>>,
}

/// Individual library item from Audible API
/// Maps to C# `Item` class in AudibleApi/Common/LibraryDtoV10.cs
///
/// This structure matches the JSON response from Audible's library endpoint.
/// Field names use snake_case to match Audible API JSON, with serde rename where needed.
#[derive(Debug, Clone, Deserialize)]
pub struct LibraryItem {
    // === CORE IDENTIFIERS ===
    /// Audible Standard Identification Number (unique product ID)
    pub asin: String,

    /// Primary title (`[blank title]` when Audible sends none)
    #[serde(default = "blank_title", deserialize_with = "title_or_placeholder")]
    pub title: String,

    /// Subtitle (if present)
    #[serde(default)]
    pub subtitle: Option<String>,

    // === CONTENT TYPE ===
    /// Content type: "Product", "Episode", or "Parent"
    /// Maps to ContentType enum in database
    #[serde(default)]
    pub content_type: Option<String>,

    /// Content delivery type: "SinglePartBook", "MultiPartBook", etc.
    #[serde(default)]
    pub content_delivery_type: Option<String>,

    // === DATES ===
    /// Date added to library (purchase date)
    /// Optional on purpose: real accounts have titles with a missing or
    /// beginning-of-time `purchase_date`, and a book must not be lost over it.
    /// Reference: Libation 2c882e88 "#1378 : allow for invalid beginning-of-time
    /// 'purchase_date'. This is the case for an actual user".
    #[serde(rename = "purchase_date", default)]
    pub purchase_date: Option<DateTime<Utc>>,

    /// Release date (publication date)
    #[serde(rename = "release_date", default)]
    pub release_date: Option<NaiveDate>,

    /// Issue date (for serials/podcasts) - date only, no time
    #[serde(rename = "issue_date", default)]
    pub issue_date: Option<NaiveDate>,

    /// Publication date
    #[serde(rename = "publication_datetime", default)]
    pub publication_datetime: Option<DateTime<Utc>>,

    // === DESCRIPTION ===
    /// Short marketing teaser (often truncated with a trailing ellipsis)
    #[serde(rename = "merchandising_summary", default)]
    pub description: Option<String>,

    /// Full publisher summary from the product_desc response group
    #[serde(rename = "publisher_summary", default)]
    pub publisher_summary: Option<String>,

    /// Publisher/studio name
    #[serde(rename = "publisher_name", default)]
    pub publisher: Option<String>,

    // === AUDIO METADATA ===
    /// Runtime in minutes
    #[serde(rename = "runtime_length_min", default)]
    pub length_in_minutes: Option<i32>,

    /// Language code (e.g., "en_US")
    #[serde(default)]
    pub language: Option<String>,

    /// Is abridged version
    #[serde(rename = "is_abridged", default)]
    pub is_abridged: Option<bool>,

    /// Available audio codecs
    #[serde(default, deserialize_with = "audio_entries")]
    pub available_codecs: Vec<CodecInfo>,

    /// Asset details (includes is_spatial for Dolby Atmos)
    #[serde(default, deserialize_with = "audio_entries")]
    pub asset_details: Vec<AssetDetail>,

    // === CONTRIBUTORS ===
    /// Authors (null entries and nameless people dropped)
    #[serde(default, deserialize_with = "people")]
    pub authors: Vec<Person>,

    /// Narrators (null entries and nameless people dropped)
    #[serde(default, deserialize_with = "people")]
    pub narrators: Vec<Person>,

    // === RATING ===
    /// Product rating (aggregate)
    #[serde(default)]
    pub rating: Option<RatingInfo>,

    /// User's personal rating (overall)
    #[serde(rename = "customer_review_overall_rating", default)]
    pub my_user_rating_overall: Option<i32>,

    /// User's personal rating (performance)
    #[serde(rename = "customer_review_performance_rating", default)]
    pub my_user_rating_performance: Option<i32>,

    /// User's personal rating (story)
    #[serde(rename = "customer_review_story_rating", default)]
    pub my_user_rating_story: Option<i32>,

    // === SERIES ===
    /// Series information (if book is part of series)
    #[serde(default)]
    pub series: Option<Vec<SeriesInfo>>,

    // === CATEGORIES ===
    /// Category ladders (hierarchical category paths)
    #[serde(
        rename = "category_ladders",
        default,
        deserialize_with = "null_to_default"
    )]
    pub category_ladders: Vec<CategoryLadder>,

    // === IMAGES ===
    /// Product images at various sizes
    #[serde(
        rename = "product_images",
        default,
        deserialize_with = "null_to_default"
    )]
    pub product_images: HashMap<String, String>,

    // === SUPPLEMENTS ===
    /// PDF companion URL
    #[serde(rename = "pdf_url", default)]
    pub pdf_url: Option<String>,

    /// `false` when Audible says outright that the title has no supplement; missing
    /// says nothing (Libation f0d34409).
    #[serde(rename = "is_pdf_url_available", default)]
    pub is_pdf_url_available: Option<bool>,

    /// The publisher's copyright line (`product_details` response group), string only.
    #[serde(default, deserialize_with = "string_only")]
    pub copyright: Option<String>,

    // === USER STATE ===
    /// Has user finished listening?
    #[serde(rename = "is_finished", default)]
    pub is_finished: Option<bool>,

    // === AVAILABILITY ===
    /// Is downloadable
    #[serde(rename = "is_downloadable", default)]
    pub is_downloadable: Option<bool>,

    /// Is Audible Plus Catalog title
    #[serde(rename = "is_ayce", default)]
    pub is_ayce: Option<bool>,

    /// Subscription plans (API may return null)
    #[serde(default)]
    pub plans: Option<Vec<Plan>>,

    // === RELATIONSHIPS (for episodes/series) ===
    /// Relationships to other products (parent/child)
    #[serde(default)]
    pub relationships: Option<Vec<Relationship>>,

    /// Episode number (for podcast episodes), as sent. May be a sentinel such as
    /// `2147483647`; read it through [`LibraryItem::usable_episode_number`].
    #[serde(rename = "episode_number", default, deserialize_with = "lenient_i64")]
    pub episode_number: Option<i64>,

    // === ORIGIN ===
    /// Original ASIN (for regional variants)
    #[serde(rename = "origin_asin", default)]
    pub origin_asin: Option<String>,
}

impl LibraryItem {
    /// Get full title with subtitle
    /// Reference: BookImporter.cs:106 (TitleWithSubtitle property)
    pub fn title_with_subtitle(&self) -> String {
        match &self.subtitle {
            Some(sub) if !sub.is_empty() => format!("{}: {}", self.title, sub),
            _ => self.title.clone(),
        }
    }

    /// Get content type as enum
    /// Reference: BookImporter.cs:204-212
    pub fn get_content_type(&self) -> ContentType {
        match self.content_type.as_deref() {
            Some("Episode") => ContentType::Episode,
            Some("Parent") => ContentType::Parent,
            Some("Product") | _ => ContentType::Product,
        }
    }

    /// Check if this is an episode
    pub fn is_episode(&self) -> bool {
        matches!(self.get_content_type(), ContentType::Episode)
    }

    /// Check if this is a series parent
    pub fn is_series_parent(&self) -> bool {
        matches!(self.get_content_type(), ContentType::Parent)
    }

    /// Podcast and periodical parents do not carry downloadable audio.
    pub fn is_podcast_parent(&self) -> bool {
        if self.is_series_parent() {
            return true;
        }

        matches!(
            self.content_delivery_type.as_deref(),
            Some("Periodical") | Some("PodcastParent") | Some("PodcastSeries")
        )
    }

    /// Get picture ID (highest quality image)
    /// Reference: BookImporter.cs:156-160
    pub fn get_picture_id(&self) -> Option<String> {
        // Try to get largest image (1215, then 500)
        self.product_images
            .get("1215")
            .or_else(|| self.product_images.get("500"))
            .cloned()
    }

    /// Get large picture URL
    pub fn get_picture_large(&self) -> Option<String> {
        self.product_images.get("500").cloned()
    }

    /// Whether Audible offers this title in spatial audio (Dolby Atmos).
    pub fn is_spatial(&self) -> bool {
        self.spatial_availability().unwrap_or(false)
    }

    // A partial response can omit format information. Only an explicit set of
    // non-spatial assets should clear a previously known spatial edition.
    fn spatial_availability(&self) -> Option<bool> {
        self.asset_details
            .iter()
            .filter_map(|asset| asset.is_spatial)
            .reduce(|available, spatial| available || spatial)
    }

    fn audio_codecs(&self) -> Option<Json<Vec<&CodecInfo>>> {
        let codecs: Vec<_> = self
            .available_codecs
            .iter()
            .filter(|c| c.name.is_some() || c.enhanced_codec.is_some() || c.format.is_some())
            .collect();
        (!codecs.is_empty()).then_some(Json(codecs))
    }

    // Asset details also contain unrelated features such as recaps and previews.
    // Only retain entries that identify an encoding or report spatial availability.
    fn audio_assets(&self) -> Option<Json<Vec<&AssetDetail>>> {
        let assets: Vec<_> = self
            .asset_details
            .iter()
            .filter(|asset| {
                asset.is_spatial.is_some() || asset.codec.is_some() || asset.format.is_some()
            })
            .collect();
        (!assets.is_empty()).then_some(Json(assets))
    }

    /// Get publication date (tries multiple date fields)
    pub fn get_publication_date(&self) -> Option<NaiveDate> {
        self.release_date
            .or_else(|| self.publication_datetime.map(|dt| dt.date_naive()))
    }

    /// When this Plus / free title leaves the library: the first AYCE plan end date that
    /// is neither a "never" sentinel (year 2099 or 9999) nor already past. `None` for a
    /// title that is owned or doesn't expire.
    /// Reference: AudibleUtilities/Extensions.cs `GetExpirationDate` (fa8f7617, b07e61e6).
    pub fn included_until(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.plans
            .as_ref()?
            .iter()
            .filter(|plan| plan.is_ayce())
            .filter_map(|plan| plan.end_date)
            .find(|end| !matches!(end.year(), 2099 | 9999) && *end >= now)
    }

    /// Whether the account can't use this title right now, so its library row is marked
    /// absent at import (and cleared by the first scan after that stops being true): a
    /// pre-order not yet released, or an Audible Plus title the account has no active Plus
    /// plan for.
    /// Reference: LibraryBookImporter.cs `isUnavailable`.
    pub fn is_unavailable(&self, now: DateTime<Utc>) -> bool {
        self.is_future_release(now) || self.is_plus_title_unavailable()
    }

    /// Reference: LibraryBookImporter.cs `isFutureRelease` (`IssueDate > UtcNow`).
    /// `release_date` stands in when `issue_date` is missing; upstream's `Item` notes the
    /// two are the same date.
    fn is_future_release(&self, now: DateTime<Utc>) -> bool {
        self.issue_date
            .or(self.release_date)
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .is_some_and(|start| start.and_utc() > now)
    }

    /// Reference: LibraryBookImporter.cs `isPlusTitleUnavailable`: no content type at
    /// all, or a Plus title (`is_ayce`) without any AYCE plan behind it.
    fn is_plus_title_unavailable(&self) -> bool {
        self.content_type.is_none()
            || (self.is_ayce == Some(true)
                && !self.plans.iter().flatten().any(Plan::is_ayce))
    }

    /// The description to store: the full publisher summary, else the merchandising
    /// teaser, flattened from Audible's HTML to plain text. Empty when there is none.
    /// Reference: AudibleUtilities/Extensions.cs `PlainTextDescription` (bc72aad3).
    pub fn plain_text_description(&self) -> String {
        let html = self
            .publisher_summary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(self.description.as_deref())
            .unwrap_or("");
        crate::text::html_to_plain_text(html)
    }

    /// The episode number to store. Audible sometimes sends a sentinel (2147483647) or a
    /// timestamp instead of omitting the field; those count as missing, and the item then
    /// falls back to its podcast-parent relationship's sort, then that relationship's
    /// sequence. Only an *episode* relationship counts: a book's series is a parent too, and
    /// its position there is not an episode number (found on device: "The Green Mile ·
    /// Episode 2"). Reference: ApiExtended.cs `UsableEpisodeNumber` (67b476ea).
    pub fn usable_episode_number(&self) -> Option<i64> {
        if let Some(n) = self
            .episode_number
            .filter(|n| is_plausible_series_order(*n))
        {
            return Some(n);
        }
        self.relationships
            .as_ref()?
            .iter()
            .filter(|r| {
                r.relationship_to_product
                    .as_deref()
                    .is_some_and(|v| v.eq_ignore_ascii_case("parent"))
                    && r.relationship_type
                        .as_deref()
                        .is_some_and(|v| v.eq_ignore_ascii_case("episode"))
            })
            .find_map(|r| {
                r.sort
                    .as_deref()
                    .and_then(plausible_integer)
                    .or_else(|| r.sequence.as_deref().and_then(plausible_integer))
            })
    }
}

/// Nine digits: big enough for YYYYMMDD-style numbering, too small for unix timestamps,
/// `Integer.MAX_VALUE` and the other sentinels Audible has sent as episode order.
/// Reference: ApiExtended.cs `MaxPlausibleSeriesOrder` (issue #2024).
const MAX_PLAUSIBLE_SERIES_ORDER: i64 = 1_000_000_000;

fn is_plausible_series_order(n: i64) -> bool {
    (0..MAX_PLAUSIBLE_SERIES_ORDER).contains(&n)
}

/// A bare, plausible integer ("12"). `Books.episode_number` is an integer column, so a
/// mixed order such as "1-6" or "2.1" can't be stored there and reads as missing.
fn plausible_integer(value: &str) -> Option<i64> {
    value
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|n| is_plausible_series_order(*n))
}

/// The episode number of a catalog product imported as an episode of `parent_asin`:
/// its own number if plausible, else the parent's child-relationship sort (passed in by
/// the caller, who read the parent), else the product's own parent-relationship sort, else
/// its series sequence under that parent. Reference: ApiExtended.cs `FallbackSeriesSequence`.
fn catalog_episode_number(
    product: &crate::api::content::CatalogProduct,
    parent_asin: &str,
    sort_from_parent: Option<i64>,
) -> Option<i64> {
    product
        .episode_number
        .map(i64::from)
        .filter(|n| is_plausible_series_order(*n))
        .or(sort_from_parent.filter(|n| is_plausible_series_order(*n)))
        .or_else(|| {
            product
                .relationships
                .iter()
                .find(|r| r.asin == parent_asin)
                .and_then(|r| relationship_order(r.sort.map(i64::from), r.sequence.as_deref()))
        })
        .or_else(|| {
            product
                .series
                .iter()
                .find(|s| s.asin == parent_asin)
                .and_then(|s| s.sequence.as_deref())
                .and_then(plausible_integer)
        })
}

pub(crate) fn blank_title() -> String {
    "[blank title]".to_string()
}

/// A language as upstream stores it: trimmed, first letter upper case ("english" →
/// "English"); `None` when blank. Reference: DataLayer/EfClasses/Book.cs
/// `UpdateBookDetails` (`language?.Trim().FirstCharToUpper()`).
fn normalize_language(language: Option<&str>) -> Option<String> {
    let language = language?.trim();
    let mut chars = language.chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}

/// A relationship's position as an episode number: its sort when plausible, else its
/// sequence when that is a plausible bare integer. Reference: ApiExtended.cs
/// `UsableRelationshipOrder`.
fn relationship_order(sort: Option<i64>, sequence: Option<&str>) -> Option<i64> {
    sort.filter(|n| is_plausible_series_order(*n))
        .or_else(|| sequence.and_then(plausible_integer))
}

/// Codec information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodecInfo {
    /// Codec name (e.g., "aax", "mp4_22_64")
    #[serde(default, deserialize_with = "string_only")]
    pub name: Option<String>,

    /// Encoding identifier (e.g., "LC_128_44100_stereo")
    #[serde(default, deserialize_with = "string_only")]
    pub enhanced_codec: Option<String>,

    /// Format type (e.g., "Format4")
    #[serde(default, deserialize_with = "string_only")]
    pub format: Option<String>,

    /// Is Kindle enhanced
    #[serde(default)]
    pub is_kindle_enhanced: Option<bool>,
}

/// Asset detail information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetDetail {
    /// Asset name, for example "Dolby".
    #[serde(default, deserialize_with = "string_only")]
    pub name: Option<String>,

    /// Is spatial audio (Dolby Atmos)
    #[serde(rename = "is_spatial", default)]
    pub is_spatial: Option<bool>,

    /// Codec
    #[serde(default, deserialize_with = "string_only")]
    pub codec: Option<String>,

    /// Format
    #[serde(default, deserialize_with = "string_only")]
    pub format: Option<String>,
}

/// Person information (author, narrator)
/// Maps to C# `Person` class in AudibleApi/Common/Person.cs
#[derive(Debug, Clone, Deserialize)]
pub struct Person {
    /// Person's name. Defaulted rather than required: Audible occasionally returns a
    /// contributor with no name (missing or `null`), and that must not fail the item.
    /// Such a person is dropped when the list is read (see `people`).
    #[serde(default, deserialize_with = "null_to_default")]
    pub name: String,

    /// Audible contributor ID (ASIN)
    #[serde(default)]
    pub asin: Option<String>,
}

/// Rating information
/// Maps to C# `Rating` class in AudibleApi/Common/Rating.cs
#[derive(Debug, Clone, Deserialize)]
pub struct RatingInfo {
    /// Overall rating distribution
    #[serde(rename = "overall_distribution", default)]
    pub overall_distribution: Option<RatingDistribution>,

    /// Performance rating distribution
    #[serde(rename = "performance_distribution", default)]
    pub performance_distribution: Option<RatingDistribution>,

    /// Story rating distribution
    #[serde(rename = "story_distribution", default)]
    pub story_distribution: Option<RatingDistribution>,
}

/// Rating distribution
#[derive(Debug, Clone, Deserialize)]
pub struct RatingDistribution {
    /// Average rating (0.0-5.0)
    #[serde(rename = "average_rating", default)]
    pub average_rating: Option<f32>,

    /// Number of reviews
    #[serde(rename = "num_ratings", default)]
    pub num_ratings: Option<i32>,
}

/// Series information
/// Maps to C# `SeriesInfo` class in AudibleApi/Common/SeriesInfo.cs
#[derive(Debug, Clone, Deserialize)]
pub struct SeriesInfo {
    /// Series ASIN
    /// Defaulted; a series entry without an ASIN is skipped when linking rather than
    /// failing the whole item. Libation had to relax the same check for a real user.
    #[serde(rename = "asin", default, deserialize_with = "null_to_default")]
    pub series_id: String,

    /// Series title
    #[serde(rename = "title", default)]
    pub title: Option<String>,

    /// Book's position in series (e.g., "1", "2.5", "Book 3")
    #[serde(rename = "sequence", default)]
    pub sequence: Option<String>,
}

/// Category ladder (hierarchical category path)
/// Maps to C# `CategoryLadder` class in AudibleApi/Common/CategoryLadder.cs
#[derive(Debug, Clone, Deserialize)]
pub struct CategoryLadder {
    /// Ladder structure (array of category nodes)
    #[serde(default, deserialize_with = "null_to_default")]
    pub ladder: Vec<CategoryNode>,
}

/// Category node in ladder
#[derive(Debug, Clone, Deserialize)]
pub struct CategoryNode {
    /// Category ID
    #[serde(rename = "id", default)]
    pub category_id: Option<String>,

    /// Category name
    #[serde(default)]
    pub name: Option<String>,
}

/// Subscription plan a title is in the library under (`product_plans` response group).
/// Maps to C# `Plan` in AudibleApi/Common/LibraryDtoV10.generated.cs.
#[derive(Debug, Clone, Deserialize)]
pub struct Plan {
    /// Plan name ("US Minerva", "Audible-AYCL", "Free Tier", "SpecialBenefit", …)
    #[serde(rename = "plan_name", default)]
    pub plan_name: Option<String>,

    /// When the title leaves the library under this plan.
    #[serde(rename = "end_date", default, deserialize_with = "lenient_datetime")]
    pub end_date: Option<DateTime<Utc>>,
}

impl Plan {
    /// An Audible Plus or free plan: the title is borrowed, not bought.
    /// Reference: AudibleApi.Common/LibraryDtoV10.cs `Plan.IsAyce`.
    pub fn is_ayce(&self) -> bool {
        let name = self
            .plan_name
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        name.contains("minerva") || name.contains("aycl") || name.contains("free")
    }
}

/// Relationship to other products (for episodes/series)
/// Maps to C# `Relationship` class in AudibleApi/Common/Relationship.cs
#[derive(Debug, Clone, Deserialize)]
pub struct Relationship {
    /// Related product ASIN. Defaulted: a malformed relationship must not cost the
    /// book it belongs to.
    #[serde(default, deserialize_with = "null_to_default")]
    pub asin: String,

    /// Relationship type ("Episode", "Season", etc.)
    #[serde(rename = "relationship_type", default)]
    pub relationship_type: Option<String>,

    /// Relationship to this product ("Parent", "Child")
    #[serde(rename = "relationship_to_product", default)]
    pub relationship_to_product: Option<String>,

    /// Content delivery type
    #[serde(rename = "content_delivery_type", default)]
    pub content_delivery_type: Option<String>,

    /// Sequence number in series/collection (as string, e.g., "1", "2")
    #[serde(default)]
    pub sequence: Option<String>,

    /// SKU identifier
    #[serde(default)]
    pub sku: Option<String>,

    /// SKU lite identifier
    #[serde(rename = "sku_lite", default)]
    pub sku_lite: Option<String>,

    /// Sort order (as string, e.g., "1", "2")
    #[serde(default)]
    pub sort: Option<String>,

    /// Title of related item
    #[serde(default)]
    pub title: Option<String>,

    /// URL to related item
    #[serde(default)]
    pub url: Option<String>,
}

// ============================================================================
// SYNC OPTIONS
// ============================================================================

/// What a library sync imports. Read once per sync by the caller, like upstream reads
/// its import settings once per scan so a change mid-scan can't half-filter a library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibrarySyncOptions {
    /// Import Audible Plus catalogue titles (`is_ayce`). Off skips them: existing Plus
    /// books are left as they are, and since the sync no longer sees them, the end of
    /// a complete sync marks them absent, as upstream's next scan does.
    /// Reference: Libation 368e6952 (`Configuration.ImportPlusTitles`, default true).
    pub import_plus_titles: bool,
}

impl Default for LibrarySyncOptions {
    fn default() -> Self {
        Self { import_plus_titles: true }
    }
}

impl LibraryItem {
    /// Upstream's `Item.IsEpisodes`: has a parent it is an episode of.
    fn is_listed_as_episode(&self) -> bool {
        self.relationships.iter().flatten().any(|r| {
            relation_is(&r.relationship_to_product, "parent")
                && relation_is(&r.relationship_type, "episode")
        })
    }

    /// Upstream's `Item.IsSeriesParent`: has episode children and is not itself in a
    /// season.
    fn is_listed_as_series_parent(&self) -> bool {
        let relationships = || self.relationships.iter().flatten();
        relationships().any(|r| {
            relation_is(&r.relationship_to_product, "child")
                && relation_is(&r.relationship_type, "episode")
        }) && !relationships().any(|r| {
            relation_is(&r.relationship_to_product, "parent")
                && relation_is(&r.relationship_type, "season")
        })
    }
}

impl LibraryItem {
    /// The episodes a podcast parent lists: its `child` relationships of type
    /// `episode`. Seasons are children too, but grouping nodes with no audio, so they
    /// are left out, as upstream fetches only `Child` + `Episode`
    /// (ApiExtended.cs `getItemsAsync`, Libation 8f56046a).
    fn episode_children(&self) -> Vec<&Relationship> {
        self.relationships
            .iter()
            .flatten()
            .filter(|r| {
                relation_is(&r.relationship_to_product, "child")
                    && relation_is(&r.relationship_type, "episode")
                    && !r.asin.is_empty()
            })
            .collect()
    }
}

impl LibraryItem {
    /// The ASINs of the season nodes a podcast parent lists: `child` relationships of
    /// type `season`.
    fn season_children(&self) -> HashSet<String> {
        self.relationships
            .iter()
            .flatten()
            .filter(|r| {
                relation_is(&r.relationship_to_product, "child")
                    && relation_is(&r.relationship_type, "season")
                    && !r.asin.is_empty()
            })
            .map(|r| r.asin.clone())
            .collect()
    }
}

/// Delete the season rows older versions imported as episodes of `parent_asin`, and
/// return their ASINs. Only a row whose ASIN Audible lists as one of this parent's
/// `seasons`, stored as an episode of it, with no length, no download task of any kind,
/// and not marked downloaded (`UserDefinedItems.book_status` = Liberated). Idempotent:
/// once they are gone it finds nothing.
async fn delete_imported_season_rows(
    pool: &sqlx::SqlitePool,
    parent_asin: &str,
    seasons: &HashSet<String>,
) -> Result<Vec<String>> {
    if seasons.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<(i64, String)> = sqlx::query_as(
        r#"
        SELECT b.book_id, b.audible_product_id
        FROM Books b
        WHERE b.origin_asin = ? AND b.content_type = ? AND b.audible_product_id != ?
          AND b.length_in_minutes <= 0
          AND NOT EXISTS (SELECT 1 FROM DownloadTasks t WHERE t.asin = b.audible_product_id)
          AND NOT EXISTS (SELECT 1 FROM UserDefinedItems u
                          WHERE u.book_id = b.book_id AND u.book_status = ?)
        "#,
    )
    .bind(parent_asin)
    .bind(ContentType::Episode as i32)
    .bind(parent_asin)
    .bind(crate::storage::models::LiberatedStatus::Liberated as i32)
    .fetch_all(pool)
    .await?;

    let mut deleted = Vec::new();
    for (book_id, asin) in rows {
        if seasons.contains(&asin) {
            crate::storage::queries::delete_book(pool, book_id).await?;
            deleted.push(asin);
        }
    }
    Ok(deleted)
}

fn season_rows_note(parent_asin: &str, deleted: &[String]) -> String {
    format!(
        "Podcast {parent_asin}: removed {} season node(s) an older version stored as \
         episodes: {}",
        deleted.len(),
        deleted.join(", ")
    )
}

fn relation_is(value: &Option<String>, expected: &str) -> bool {
    value.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(expected))
}

/// Apply [`LibrarySyncOptions`] to one page of items: returns the items to import and
/// how many were skipped. Exactly upstream's rule (`ApiExtended.getItemsAsync`): only
/// books are filtered (not podcast parents or episodes), and only those Audible marks
/// `is_ayce: true`.
pub fn filter_library_items(
    items: Vec<LibraryItem>,
    options: &LibrarySyncOptions,
) -> (Vec<LibraryItem>, usize) {
    if options.import_plus_titles {
        return (items, 0);
    }
    let before = items.len();
    let kept: Vec<LibraryItem> = items
        .into_iter()
        .filter(|item| {
            item.is_listed_as_series_parent()
                || item.is_listed_as_episode()
                || item.is_ayce != Some(true)
        })
        .collect();
    let skipped = before - kept.len();
    (kept, skipped)
}

/// The library's real size from the `Total-Count` response header, which AudibleApi
/// reads (`Api.Library.GetItemsCountAsync`); the body carries no total.
/// AudibleApi `RemoveItemFromLibraryAsync`'s success test: the answer has an
/// `error_code` and it is `null`.
fn removal_confirmed(body: &serde_json::Value) -> bool {
    body.get("error_code").is_some_and(serde_json::Value::is_null)
}

pub(crate) fn total_count_header(headers: &reqwest::header::HeaderMap) -> Option<i32> {
    headers
        .get("total-count")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<i32>().ok())
        .filter(|total| *total >= 0)
}

// ============================================================================
// AUDIO VERSIONS
// ============================================================================

/// Audio metadata is only read when a title is opened. The paged library and
/// background workers only need the much smaller `is_spatial` flag.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct BookAudioVersions {
    pub available_codecs: Option<Json<Vec<CodecInfo>>>,
    pub audio_assets: Option<Json<Vec<AssetDetail>>>,
    pub is_spatial: bool,
    /// Marketplace that supplied this title, used for a catalogue lookup.
    #[serde(skip)]
    locale: String,
}

/// Read the versions reported by the most recent sync of this Audible title.
async fn book_audio_versions(pool: &sqlx::SqlitePool, asin: &str) -> Result<BookAudioVersions> {
    Ok(sqlx::query_as(
        "SELECT available_codecs, audio_assets, is_spatial, locale FROM Books
         WHERE audible_product_id = ? AND COALESCE(source, 'audible') = 'audible'",
    )
    .bind(asin)
    .fetch_one(pool)
    .await?)
}

/// Opening the detail sheet reads only SQLite. A user can also check a title
/// imported before versions were stored, without syncing their entire library.
pub async fn get_book_audio_versions(
    db: &Database,
    asin: &str,
    check_catalog: bool,
) -> Result<BookAudioVersions> {
    let saved = book_audio_versions(db.pool(), asin).await?;
    if !check_catalog {
        return Ok(saved);
    }

    // The public catalogue needs no account credentials. Use the title's own
    // marketplace, including for books imported from an additional store.
    let client = AudibleClient::for_store(Account::new("catalog".into())?, Some(&saved.locale))?
        .single_attempt();
    refresh_audio_versions(&client, db, asin).await
}

async fn refresh_audio_versions(
    client: &AudibleClient,
    db: &Database,
    asin: &str,
) -> Result<BookAudioVersions> {
    #[derive(Deserialize)]
    struct Response {
        product: LibraryItem,
    }

    if asin.is_empty() || !asin.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(LibationError::InvalidInput("Invalid Audible ASIN".into()));
    }
    let path = format!("/1.0/catalog/products/{asin}");
    let groups = [("response_groups", "product_attrs")];
    let response: Response = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client.get_unauthenticated(&path, &groups),
    )
    .await
    .map_err(|_| LibationError::Timeout(10))??;
    let item = response.product;
    if !item.asin.eq_ignore_ascii_case(asin) {
        return Err(LibationError::InvalidApiResponse {
            message: "Audible returned a different title".into(),
            response_body: None,
        });
    }

    // A catalogue result has no ownership information. Never pass it through
    // library import, which would replace account, purchase and download data.
    sqlx::query(
        "UPDATE Books SET available_codecs = COALESCE(?, available_codecs),
                          audio_assets = COALESCE(?, audio_assets),
                          is_spatial = COALESCE(?, is_spatial)
         WHERE audible_product_id = ? AND COALESCE(source, 'audible') = 'audible'",
    )
    .bind(item.audio_codecs())
    .bind(item.audio_assets())
    .bind(item.spatial_availability())
    .bind(asin)
    .execute(db.pool())
    .await?;
    book_audio_versions(db.pool(), asin).await
}

// ============================================================================
// SYNC STATISTICS
// ============================================================================

/// Library sync statistics
/// Reference: ApplicationServices/LibraryCommands.cs:104-149
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SyncStats {
    /// Total items fetched from API in this sync
    pub total_items: i32,

    /// Total books in your Audible library (from API total_results)
    pub total_library_count: i32,

    /// New books added to database
    pub books_added: i32,

    /// Existing books updated
    pub books_updated: i32,

    /// Books marked as absent (removed from library)
    pub books_absent: i32,

    /// Errors encountered during sync (non-fatal): something the store sent did not
    /// fully arrive (a book, an episode list, a contributor link).
    pub errors: Vec<String>,

    /// Things worth reporting that cost nothing: a transient empty page that a retry
    /// filled, podcast episodes kept or marked absent. Never data loss; diagnostics must
    /// not treat these as errors.
    pub notes: Vec<String>,

    /// Items the API returned that could not be parsed or imported. These are the
    /// silent losses: the page succeeded, the book did not arrive.
    pub items_failed: i32,

    /// Whether there are more pages to fetch (for pagination)
    pub has_more: bool,

    /// The Audible marketplace (country code) this sync read, e.g. `"uk"`. Set by
    /// every Audible sync, home store included; `None` from other providers and from
    /// stats saved before multi-marketplace accounts existed.
    pub marketplace: Option<String>,
}

impl SyncStats {
    pub fn new() -> Self {
        Self::default()
    }
}

// ============================================================================
// LIBRARY SYNC IMPLEMENTATION
// ============================================================================

impl AudibleClient {
    /// Synchronize library from Audible API
    ///
    /// This is the main entry point for library sync. It fetches all pages from the
    /// Audible library API, converts items to database models, and upserts to the database.
    ///
    /// # Reference
    /// Based on `ImportAccountAsync()` - ApplicationServices/LibraryCommands.cs:104-181
    ///
    /// # Process
    /// 1. Fetch all library items from Audible API (paginated)
    /// 2. Convert API items to Book models
    /// 3. Upsert books into database
    /// 4. Create LibraryBook records (account ownership)
    /// 5. Link contributors (authors, narrators, publishers)
    /// 6. Link series with order
    /// 7. Link categories
    /// 8. Mark absent books (removed from library since last scan)
    ///
    /// # Arguments
    /// * `db` - Database connection
    /// * `account` - Account to sync for
    ///
    /// # Returns
    /// Sync statistics (total count, new count, errors)
    ///
    /// # Errors
    /// Returns error if:
    /// - API request fails
    /// - Database operations fail
    /// - Validation errors prevent import
    pub async fn sync_library(&mut self, db: &Database, account: &Account) -> Result<SyncStats> {
        self.sync_library_with(db, account, &LibrarySyncOptions::default())
            .await
    }

    /// [`Self::sync_library`] with explicit [`LibrarySyncOptions`].
    pub async fn sync_library_with(
        &mut self,
        db: &Database,
        account: &Account,
        sync_options: &LibrarySyncOptions,
    ) -> Result<SyncStats> {
        let mut stats = SyncStats::new();

        // An account is scanned as a unit across its marketplaces (Libation 14.0.0
        // `scanAccountsAsync`): all of them or none, so a title held under one store is
        // never marked absent because only another was read. The home store comes first,
        // whatever store this client was built for: the order is what the tie-break
        // relies on. This client reads its own store if it is one of them; every other
        // store gets a sibling client (same tokens). Without an identity there is only
        // this client.
        let mut stores: Vec<Option<AudibleClient>> = Vec::new();
        for locale in account.scan_marketplaces() {
            if locale.country_code.eq_ignore_ascii_case(&self.store().country_code) {
                stores.push(None);
            } else {
                stores.push(Some(self.sibling_for_store(&locale).await?));
            }
        }
        if stores.is_empty() {
            stores.push(None);
        }
        stats.marketplace = Some(
            stores[0].as_ref().unwrap_or(&*self).store().country_code.clone(),
        );

        // Fetch every store before importing anything: one failure fails the account.
        let store_count = stores.len();
        let mut fetched: Vec<(Option<String>, Vec<LibraryItem>)> = Vec::new();
        for store in &mut stores {
            let client = match store {
                Some(client) => client,
                None => &mut *self,
            };
            let (items, total_count) =
                client.fetch_all_library_items(LibraryOptions::default()).await?;
            stats.total_items += items.len() as i32;
            stats.total_library_count += total_count;
            if store_count > 1 {
                stats.notes.push(format!(
                    "{}: {} library item(s)",
                    client.store().name,
                    items.len()
                ));
            }
            let (items, plus_skipped) = filter_library_items(items, sync_options);
            if plus_skipped > 0 {
                stats.notes.push(format!(
                    "Skipped {plus_skipped} Audible Plus title(s): importing Plus titles is off"
                ));
            }
            fetched.push((client.link_marketplace(), items));
        }

        let all_items: Vec<LibraryItem> =
            fetched.iter().flat_map(|(_, items)| items.iter().cloned()).collect();
        if all_items.is_empty() {
            return Ok(stats);
        }

        // A title held in two stores is imported once, from the store upstream's
        // `tieBreak` picks: the first (home first) unless it is unavailable there and
        // available in a later one.
        let winners = tie_break_stores(&fetched, Utc::now());

        // A fresh generation, so the per-link tie-break in `upsert_library_book` only
        // compares links this sync wrote, and so absent marking can tell what it saw.
        let generation =
            crate::storage::queries::begin_paged_sync(db.pool(), &account.account_id).await?;

        let mut outcome = ImportOutcome::default();
        for (index, store) in stores.iter().enumerate() {
            let items: Vec<LibraryItem> = fetched[index]
                .1
                .iter()
                .filter(|item| winners.get(item.asin.as_str()) == Some(&index))
                .cloned()
                .collect();
            if items.is_empty() {
                continue;
            }
            let client = store.as_ref().unwrap_or(&*self);
            let store_outcome = client.import_items(db, &items, &account.account_id).await?;
            outcome.new_count += store_outcome.new_count;
            outcome.updated_count += store_outcome.updated_count;
            outcome.failures.extend(store_outcome.failures);
            outcome.errors.extend(store_outcome.errors);
            outcome.notes.extend(store_outcome.notes);
        }
        stats.books_added = outcome.new_count;
        stats.books_updated = outcome.updated_count;
        stats.items_failed = outcome.failures.len() as i32;
        stats.errors = outcome.failures;
        stats.errors.extend(outcome.errors);
        stats.notes.extend(outcome.notes);

        // Mark absent the books no store showed, with the paged sync's guard and rules:
        // only books not already absent are counted, an episode is seen when its parent
        // was, and a sync that lost an item marks nothing (Libation 94cf665b, 240454ef).
        let marking = crate::storage::queries::mark_absent_after_paged_sync(
            db.pool(),
            &account.account_id,
            &crate::storage::queries::PagedSyncReport {
                generation,
                reached_end: true,
                pages_skipped: 0,
                items_failed: stats.items_failed.max(0) as u32,
                items_seen: stats.total_items.max(0) as u32,
            },
        )
        .await?;
        stats.books_absent = marking.marked as i32;
        if let Some(reason) = marking.skipped {
            stats.notes.push(format!("Nothing marked unavailable: {reason}"));
        }

        Ok(stats)
    }

    /// Synchronize a single page of library from Audible API
    ///
    /// This allows for progressive UI updates by syncing page-by-page instead of all at once.
    /// The UI can display progress and update the book list incrementally.
    ///
    /// # Arguments
    /// * `db` - Database connection
    /// * `account` - Account with authentication credentials
    /// * `page` - Page number to fetch (1-indexed)
    ///
    /// # Returns
    /// * `SyncStats` - Statistics for this page, including `has_more` flag
    ///
    /// # Example
    /// ```rust,ignore
    /// let mut page = 1;
    /// loop {
    ///     let stats = client.sync_library_page(&db, &account, page).await?;
    ///     println!("Page {}: {} items", page, stats.total_items);
    ///     if !stats.has_more {
    ///         break;
    ///     }
    ///     page += 1;
    /// }
    /// ```
    pub async fn sync_library_page(
        &mut self,
        db: &Database,
        account: &Account,
        page: i32,
    ) -> Result<SyncStats> {
        self.sync_library_page_with(db, account, page, &LibrarySyncOptions::default())
            .await
    }

    /// [`Self::sync_library_page`] with explicit [`LibrarySyncOptions`].
    pub async fn sync_library_page_with(
        &mut self,
        db: &Database,
        account: &Account,
        page: i32,
        sync_options: &LibrarySyncOptions,
    ) -> Result<SyncStats> {
        let mut stats = SyncStats::new();
        stats.marketplace = Some(self.store().country_code.clone());

        // Fetch single page from API
        let mut options = LibraryOptions::default();
        options.page_number = page;

        // Parse the envelope loosely: one malformed item must cost one book, not the
        // whole page (and, because an empty/failed page ends pagination, not the whole
        // rest of the library).
        let (mut raw, headers): (serde_json::Value, _) =
            self.get_with_headers("/1.0/library", &options).await?;
        let header_total = total_count_header(&headers);
        log::debug!(
            "library page {page}: Total-Count header {}",
            header_total.map_or_else(|| "absent".to_string(), |n| format!("present ({n})"))
        );
        if page == 1 {
            // Until a live run confirms the header, say in the sync report whether it came.
            // Prefixed with the store, so a multi-marketplace account's report says
            // which library each count is for.
            let store = &self.store().name;
            stats.notes.push(match header_total {
                Some(total) => {
                    format!("{store}: Audible reported {total} library items (Total-Count)")
                }
                None => format!("{store}: Audible sent no Total-Count header"),
            });
        }
        let mut raw_items = Self::take_raw_items(&mut raw);

        // An empty page is how this sync knows it has reached the end — Audible's library
        // response carries no total to check against. A transient empty-but-successful
        // response would therefore truncate the library and report success, so confirm it
        // with a second request before believing it.
        if raw_items.is_empty() {
            let mut confirmation: serde_json::Value =
                self.get_with_query("/1.0/library", &options).await?;
            raw_items = Self::take_raw_items(&mut confirmation);
            if !raw_items.is_empty() {
                stats.notes.push(format!(
                    "Page {page} returned no items on the first attempt but {} on retry \
                     — the empty response was transient",
                    raw_items.len()
                ));
            }
        }

        stats.total_items = raw_items.len() as i32;

        // The body carries no `total_results` (verified against captured responses); the
        // real total is the `Total-Count` header. Pagination still ends only on an empty
        // page: the header reports the size, it is not trusted to end the sync.
        if let Some(total) = header_total {
            stats.total_library_count = total;
        } else if let Some(total) = raw.get("total_results").and_then(serde_json::Value::as_i64) {
            stats.total_library_count = total as i32;
        }
        stats.has_more = !raw_items.is_empty();

        if raw_items.is_empty() {
            return Ok(stats);
        }

        // Convert item-by-item; a failure names its ASIN and is counted, never silent.
        let mut items = Vec::with_capacity(raw_items.len());
        for raw_item in raw_items {
            let asin = raw_item
                .get("asin")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("<unknown asin>")
                .to_string();
            match serde_json::from_value::<LibraryItem>(raw_item) {
                Ok(item) => items.push(item),
                Err(e) => {
                    stats.items_failed += 1;
                    stats
                        .errors
                        .push(format!("Page {page}: could not read item '{asin}': {e}"));
                }
            }
        }

        let (items, plus_skipped) = filter_library_items(items, sync_options);
        if plus_skipped > 0 {
            stats.notes.push(format!(
                "Page {page}: skipped {plus_skipped} Audible Plus title(s): importing Plus titles is off"
            ));
        }

        if items.is_empty() {
            // Every item on a non-empty page failed to parse or was filtered out.
            // has_more stays true so the sync keeps going rather than treating this as
            // the end of the library.
            return Ok(stats);
        }

        // Import items into database
        let outcome = self.import_items(db, &items, &account.account_id).await?;

        stats.books_added = outcome.new_count;
        stats.books_updated = outcome.updated_count;
        stats.items_failed += outcome.failures.len() as i32;
        stats.errors.extend(outcome.failures);
        stats.errors.extend(outcome.errors);
        stats.notes.extend(outcome.notes);

        // A page never marks books absent: it can't know what the other pages hold. The
        // caller does that once the whole sync is done, through
        // `storage::queries::mark_absent_after_paged_sync`, which every imported book's
        // `BookAccounts.last_seen_sync` stamp makes possible.

        Ok(stats)
    }

    /// Take the `items` array out of a raw library response, leaving the rest of the
    /// envelope intact. Missing or non-array `items` reads as an empty page.
    fn take_raw_items(raw: &mut serde_json::Value) -> Vec<serde_json::Value> {
        match raw.get_mut("items").map(serde_json::Value::take) {
            Some(serde_json::Value::Array(items)) => items,
            _ => Vec::new(),
        }
    }

    /// Fetch and import one page of episodes for a podcast or periodical parent.
    pub async fn sync_podcast_episodes_page(
        &self,
        db: &Database,
        account: &Account,
        parent_asin: &str,
        offset: i32,
        limit: i32,
    ) -> Result<SyncStats> {
        let mut stats = SyncStats::new();
        let (children, seasons) = self.fetch_podcast_episode_asins(parent_asin).await?;
        let child_asins: Vec<String> = children.iter().map(|(asin, _)| asin.clone()).collect();
        let sorts: HashMap<String, i64> = children
            .iter()
            .filter_map(|(asin, sort)| sort.map(|sort| (asin.clone(), sort)))
            .collect();

        stats.total_library_count = child_asins.len() as i32;

        // On the first page, deal with previously-imported episodes that Audible no
        // longer lists as children. Guarded by a non-empty result so a transient
        // empty/failed response can't touch a podcast's episodes at all.
        if offset <= 0 && !child_asins.is_empty() {
            self.prune_removed_episodes(
                db,
                parent_asin,
                &child_asins,
                &seasons,
                &account.account_id,
                &mut stats.notes,
            )
            .await?;
        }

        if child_asins.is_empty() {
            return Ok(stats);
        }

        let page_offset = offset.max(0) as usize;
        if page_offset >= child_asins.len() {
            return Ok(stats);
        }

        let page_limit = limit.clamp(1, 100) as usize;
        let page_end = (page_offset + page_limit).min(child_asins.len());
        let page_asins = child_asins[page_offset..page_end].to_vec();

        stats.total_items = page_asins.len() as i32;
        stats.has_more = page_end < child_asins.len();

        let episodes = self
            .import_episodes(db, parent_asin, &page_asins, &sorts, &account.account_id)
            .await?;

        stats.books_added = episodes.new_count;
        stats.books_updated = (stats.total_items
            - episodes.new_count
            - episodes.missing.len() as i32
            - episodes.unreadable.len() as i32
            - episodes.seasons.len() as i32)
            .max(0);
        stats.notes.extend(episodes.notes(parent_asin));
        stats.errors.extend(episodes.errors(parent_asin));

        Ok(stats)
    }

    /// Reconcile the episodes stored for `parent_asin` with its current child list.
    ///
    /// Audible's catalogue can answer 200 while omitting items (Libation #1925), so an
    /// episode missing from the list is not proof that it is gone. Upstream never deletes
    /// here at all (it only skips season nodes when importing, ApiExtended.cs
    /// `readAllAsinsAsync`); this deletes only what older versions of this app wrongly
    /// imported:
    /// - a stored row is deleted only when Audible lists it as one of this parent's
    ///   **seasons** (`seasons`), it has no length, it has no download task of any kind,
    ///   and the user hasn't marked it downloaded (`UserDefinedItems.book_status`). Older
    ///   versions imported seasons as fake 0-length episodes; a 0-minute trailer or a
    ///   book a folder scan found is never caught by this;
    /// - any other stale episode is only marked absent for this account, never deleted;
    /// - when more than half of the real episodes would be stale, the list looks partial
    ///   and nothing is marked.
    ///
    /// What happened is reported in `notes`.
    async fn prune_removed_episodes(
        &self,
        db: &Database,
        parent_asin: &str,
        child_asins: &[String],
        seasons: &HashSet<String>,
        account_id: &str,
        notes: &mut Vec<String>,
    ) -> Result<()> {
        let pool = db.pool();

        // (book_id, asin, length, has a download task, marked downloaded)
        let existing: Vec<(i64, String, i32, bool, bool)> = sqlx::query_as(
            r#"
            SELECT b.book_id, b.audible_product_id, b.length_in_minutes,
                   EXISTS (SELECT 1 FROM DownloadTasks t WHERE t.asin = b.audible_product_id),
                   EXISTS (SELECT 1 FROM UserDefinedItems u
                           WHERE u.book_id = b.book_id AND u.book_status = ?)
            FROM Books b
            WHERE b.origin_asin = ? AND b.content_type = ? AND b.audible_product_id != ?
            "#,
        )
        .bind(crate::storage::models::LiberatedStatus::Liberated as i32)
        .bind(parent_asin)
        .bind(ContentType::Episode as i32)
        .bind(parent_asin)
        .fetch_all(pool)
        .await?;

        let keep: HashSet<&str> = child_asins.iter().map(|asin| asin.as_str()).collect();
        let real_episodes = existing
            .iter()
            .filter(|(_, _, length, _, _)| *length > 0)
            .count();

        let removable: HashSet<String> = seasons
            .iter()
            .filter(|asin| !keep.contains(asin.as_str()))
            .cloned()
            .collect();
        let deleted = delete_imported_season_rows(pool, parent_asin, &removable).await?;

        let mut stale = Vec::new();
        for (book_id, asin, _, _, _) in existing {
            if keep.contains(asin.as_str()) || deleted.contains(&asin) {
                continue;
            }
            stale.push((book_id, asin));
        }

        if stale.is_empty() {
            return Ok(());
        }
        if stale.len() * 2 > real_episodes {
            notes.push(format!(
                "Podcast {parent_asin}: Audible's episode list omits {} of {real_episodes} known \
                 episodes, which looks like a partial answer; left them as they are",
                stale.len()
            ));
            return Ok(());
        }

        for (book_id, _) in &stale {
            sqlx::query(
                "UPDATE BookAccounts SET absent_from_last_scan = 1 WHERE book_id = ? AND account = ?",
            )
            .bind(book_id)
            .bind(account_id)
            .execute(pool)
            .await?;
        }
        let asins: Vec<&str> = stale.iter().map(|(_, asin)| asin.as_str()).collect();
        notes.push(format!(
            "Podcast {parent_asin}: no longer lists {} episode(s), marked absent: {}",
            asins.len(),
            asins.join(", ")
        ));

        Ok(())
    }

    /// The parent's child episodes, newest (highest sort) first, with each relationship's
    /// sort when it has one; and the ASINs of its season nodes.
    async fn fetch_podcast_episode_asins(
        &self,
        parent_asin: &str,
    ) -> Result<(Vec<(String, Option<i64>)>, HashSet<String>)> {
        let response_groups = "relationships,product_desc,media,product_extended_attrs";
        let endpoint = format!(
            "/1.0/catalog/products/{}?response_groups={}&image_sizes=500",
            parent_asin,
            urlencoding::encode(response_groups)
        );
        let response: serde_json::Value = self.get(&endpoint).await?;
        Ok((
            podcast_children(&response, parent_asin),
            podcast_seasons(&response),
        ))
    }

    /// Fetch all library items from Audible API with pagination
    ///
    /// # Reference
    /// Based on `scanAccountsAsync()` and `getItemsAsync()` - ApiExtended.cs:84-165
    ///
    /// Audible's library response carries no total (see `sync_library_page`), so this
    /// walks pages until one comes back empty, and confirms an empty page with a second
    /// request before believing it: a transient empty-but-successful answer would
    /// otherwise end the walk early, and absent marking would then flag the rest of
    /// the library. Reference: Libation 240454ef.
    ///
    /// # Errors
    /// Returns error if API requests fail
    async fn fetch_all_library_items(
        &mut self,
        mut options: LibraryOptions,
    ) -> Result<(Vec<LibraryItem>, i32)> {
        let mut all_items = Vec::new();

        // Fetch first page
        options.page_number = 1;
        let (first_response, header_total) = self.fetch_library_page_confirmed(&options).await?;
        let total_results = first_response.total_results;
        all_items.extend(first_response.items);

        // If API provides total_results, use it for pagination
        if let Some(total) = total_results {
            let page_size = options.number_of_results_per_page;
            let total_pages = (total as f32 / page_size as f32).ceil() as i32;

            // Fetch remaining pages
            for page_num in 2..=total_pages {
                options.page_number = page_num;
                let (response, _) = self.fetch_library_page_confirmed(&options).await?;
                all_items.extend(response.items);
            }

            Ok((all_items, total))
        } else {
            // API doesn't provide total - keep fetching until a confirmed empty page
            let mut page_num = 2;

            loop {
                options.page_number = page_num;
                let (response, _) = self.fetch_library_page_confirmed(&options).await?;

                if response.items.is_empty() {
                    break;
                }

                all_items.extend(response.items);
                page_num += 1;

                // Safety limit to prevent infinite loop
                if page_num > 1000 {
                    break;
                }
            }

            // The walk still ends on an empty page; `Total-Count` only reports the size.
            let total = header_total.unwrap_or(all_items.len() as i32);
            Ok((all_items, total))
        }
    }

    /// One library page, with the `Total-Count` header if Audible sent it; an empty page
    /// is requested a second time before it is believed.
    async fn fetch_library_page_confirmed(
        &self,
        options: &LibraryOptions,
    ) -> Result<(LibraryResponse, Option<i32>)> {
        let (response, headers): (LibraryResponse, _) =
            self.get_with_headers("/1.0/library", options).await?;
        let total = total_count_header(&headers);
        if !response.items.is_empty() {
            return Ok((response, total));
        }
        let (response, headers): (LibraryResponse, _) =
            self.get_with_headers("/1.0/library", options).await?;
        Ok((response, total_count_header(&headers).or(total)))
    }

    /// Import library items into database
    ///
    /// # Reference
    /// Based on `importIntoDbAsync()` - ApplicationServices/LibraryCommands.cs:350-366
    /// And `LibraryBookImporter.DoImport()` - DtoImporterService/LibraryBookImporter.cs:22-28
    ///
    /// # Returns
    /// Tuple of (new_count, updated_count, errors). `errors` holds the items that failed
    /// and the other things that did not fully arrive (episode lists, contributor links);
    /// informational notes are left out.
    pub async fn import_items_to_db(
        &self,
        db: &Database,
        items: &[LibraryItem],
        account_id: &str,
    ) -> Result<(i32, i32, Vec<String>)> {
        let outcome = self.import_items(db, items, account_id).await?;
        let mut errors = outcome.failures;
        errors.extend(outcome.errors);
        Ok((outcome.new_count, outcome.updated_count, errors))
    }

    /// Import one batch of library items (one page).
    ///
    /// The database work for the page runs in **one transaction** (Libation f9ac0253): a
    /// 250-item page is thousands of statements, and committing each separately is most
    /// of the import's cost. Each book still runs in its own savepoint, so one failing
    /// book is rolled back and reported while the rest of the page lands, as before.
    /// The transaction starts as a writer ([`WriteTransaction`]), so a download updating
    /// its progress meanwhile can't fail the page with `SQLITE_BUSY_SNAPSHOT`.
    /// Podcast episodes need catalogue requests, so they are imported after the page's
    /// transaction has committed, never with it held open across the network.
    async fn import_items(
        &self,
        db: &Database,
        items: &[LibraryItem],
        account_id: &str,
    ) -> Result<ImportOutcome> {
        let mut outcome = ImportOutcome::default();
        let marketplace = self.link_marketplace();
        let store = self.store().country_code.clone();

        let mut tx = WriteTransaction::begin(db.pool()).await?;
        match import_page(
            &mut tx,
            items,
            account_id,
            marketplace.as_deref(),
            &store,
            Utc::now(),
            &mut outcome,
        )
        .await
        {
            Ok(()) => tx.commit().await?,
            Err(e) => {
                // The page's own error wins over a failed rollback (which closes the
                // connection, and so rolls back anyway).
                let _ = tx.rollback().await;
                return Err(e);
            }
        }

        for item in items {
            if !item.is_podcast_parent() {
                continue;
            }

            // Older versions imported a podcast's season nodes as 0-length episodes,
            // which stay downloadable and can be picked by auto-download. A normal sync
            // removes them here (the podcast-episodes sync's prune does too, but only runs
            // when that screen asks). Only rows Audible lists as this parent's seasons.
            let listed_seasons = item.season_children();
            match delete_imported_season_rows(db.pool(), &item.asin, &listed_seasons).await {
                Ok(deleted) if !deleted.is_empty() => outcome.notes.push(
                    season_rows_note(&item.asin, &deleted),
                ),
                Ok(_) => {}
                Err(e) => outcome.errors.push(format!(
                    "Failed to remove old season rows of '{}': {}",
                    item.asin, e
                )),
            }

            let children = item.episode_children();
            if children.is_empty() {
                continue;
            }

            let child_asins: Vec<String> = children.iter().map(|r| r.asin.clone()).collect();
            let sorts: HashMap<String, i64> = children
                .iter()
                .filter_map(|r| {
                    let sort = r.sort.as_deref().and_then(plausible_integer);
                    let order = relationship_order(sort, r.sequence.as_deref())?;
                    Some((r.asin.clone(), order))
                })
                .collect();

            match self
                .import_episodes(db, &item.asin, &child_asins, &sorts, account_id)
                .await
            {
                Ok(episodes) => {
                    outcome.new_count += episodes.new_count;
                    outcome.notes.extend(episodes.notes(&item.asin));
                    outcome.errors.extend(episodes.errors(&item.asin));
                    // Listed as episodes, but the catalogue says they are seasons.
                    let found: HashSet<String> = episodes.seasons.iter().cloned().collect();
                    match delete_imported_season_rows(db.pool(), &item.asin, &found).await {
                        Ok(deleted) if !deleted.is_empty() => outcome
                            .notes
                            .push(season_rows_note(&item.asin, &deleted)),
                        Ok(_) => {}
                        Err(e) => outcome.errors.push(format!(
                            "Failed to remove old season rows of '{}': {}",
                            item.asin, e
                        )),
                    }
                }
                // The parent itself arrived; its episode list did not.
                Err(e) => outcome.errors.push(format!(
                    "Failed to import episodes for '{}': {}",
                    item.asin, e
                )),
            }
        }

        Ok(outcome)
    }

    /// Fetch `child_asins` from the catalogue and import them as episodes of
    /// `parent_asin`, each in its own transaction.
    ///
    /// Audible's catalogue can answer 200 while omitting products (Libation #1925,
    /// a01fece2), so omitted ones are re-requested one by one. Those still missing are
    /// returned, not logged and forgotten; an earlier copy of one stays in the library and
    /// counts as seen by this sync, since the parent still lists it. A product that
    /// arrived but could not be read is our failure, not Audible's: it is reported as an
    /// error with its ASIN (and not re-requested, which would fail the same way). A
    /// product that turns out to be a season is skipped.
    async fn import_episodes(
        &self,
        db: &Database,
        parent_asin: &str,
        child_asins: &[String],
        sorts_from_parent: &HashMap<String, i64>,
        account_id: &str,
    ) -> Result<EpisodeImport> {
        let pool = db.pool();
        let mut result = EpisodeImport::default();
        let marketplace = self.link_marketplace();
        let store = self.store().country_code.clone();

        for chunk in child_asins.chunks(crate::api::client::BATCH_SIZE) {
            let batch = self.get_catalog_products_batch_reporting(chunk.to_vec()).await?;
            let mut products = batch.products;
            let arrived: HashSet<String> = products
                .iter()
                .map(|product| product.asin.clone())
                .chain(batch.unreadable.iter().filter_map(|failure| {
                    failure.split_once(": ").map(|(asin, _)| asin.to_string())
                }))
                .collect();
            let mut not_imported: Vec<String> = Vec::new();
            for failure in batch.unreadable {
                if let Some((asin, _)) = failure.split_once(": ") {
                    not_imported.push(asin.to_string());
                }
                result.unreadable.push(failure);
            }

            let missing_asins: Vec<String> = chunk
                .iter()
                .filter(|asin| !arrived.contains(*asin))
                .cloned()
                .collect();

            if !missing_asins.is_empty() {
                use futures_util::stream::{self, StreamExt};

                let fallback_products = stream::iter(missing_asins)
                    .map(|asin| async move {
                        let result = self.fetch_catalog_product_json(&asin).await;
                        (asin, result)
                    })
                    .buffer_unordered(8)
                    .collect::<Vec<_>>()
                    .await;

                for (asin, fetched) in fallback_products {
                    match fetched.map(crate::api::content::parse_catalog_product) {
                        Ok(Ok(product)) => products.push(product),
                        Ok(Err(error)) => {
                            result.unreadable.push(format!("{asin}: {error}"));
                            not_imported.push(asin);
                        }
                        Err(error) => {
                            result.missing.push(format!("{asin} ({error})"));
                            not_imported.push(asin);
                        }
                    }
                }
            }

            // Not imported this time, but the parent still lists it: an earlier copy
            // counts as seen.
            for asin in &not_imported {
                sqlx::query(&format!(
                    r#"
                    UPDATE BookAccounts
                    SET last_seen_at = {SEEN_NOW},
                        last_seen_sync = {CURRENT_SYNC_OF_ACCOUNT_2}
                    WHERE account = ?2 AND book_id IN
                        (SELECT book_id FROM Books WHERE audible_product_id = ?1)
                    "#
                ))
                .bind(asin.as_str())
                .bind(account_id)
                .execute(pool)
                .await?;
            }

            for product in &products {
                if product.is_season() {
                    result.seasons.push(product.asin.clone());
                    continue;
                }
                // A writer from the start, for the same reason as the page import.
                let mut tx = WriteTransaction::begin(pool).await?;
                let imported = import_episode(
                    tx.conn(),
                    product,
                    parent_asin,
                    sorts_from_parent.get(&product.asin).copied(),
                    account_id,
                    marketplace.as_deref(),
                    &store,
                )
                .await;
                let is_new = match imported {
                    Ok(is_new) => {
                        tx.commit().await?;
                        is_new
                    }
                    Err(e) => {
                        let _ = tx.rollback().await;
                        return Err(e);
                    }
                };
                if is_new {
                    result.new_count += 1;
                }
            }
        }

        Ok(result)
    }

    /// Remove an Audible Plus title from the account's Audible library, then mark it absent
    /// for that account here. Returns whether Audible removed it.
    ///
    /// This changes the user's Audible account, and the only way back is re-adding the
    /// title on Audible, so before sending anything it refuses unless *this account's*
    /// link says Plus (`BookAccounts.is_ayce = 1`, set per account by every sync).
    /// `Books.is_ayce` is shared by every account holding the book (the last sync to
    /// write it wins), so it can't tell a title account A bought from the same title
    /// account B borrows through Plus. A link no sync has stamped since migration 14 is
    /// NULL, and refused until the next sync.
    ///
    /// The request is exactly AudibleApi's `Api.RemoveItemFromLibraryAsync` (33be801,
    /// used by Libation 1514de54 / c95dccd2): `DELETE /1.0/library/item/{asin}/
    /// default_iphone_loan_id`, authenticated; removed only when the answer is a 2xx JSON
    /// object whose `error_code` is present and `null`. Audible answering with a refusal
    /// (any other 2xx body, or a 4xx other than 401/429) is `Ok(false)`, as upstream's `false`;
    /// a network or sign-in failure is an error. Upstream then deletes the book locally;
    /// we only mark it absent, which the next sync confirms (or clears, if Audible kept it).
    pub async fn remove_plus_title_from_library(
        &self,
        db: &Database,
        account_id: &str,
        asin: &str,
    ) -> Result<bool> {
        let asin = asin.trim();
        if asin.is_empty() {
            return Err(crate::LibationError::InvalidInput("asin is required".into()));
        }

        let held: Option<(i64, bool, String)> = sqlx::query_as(
            r#"
            SELECT b.book_id, COALESCE(ba.is_ayce, 0), COALESCE(b.source, 'audible')
            FROM Books b
            JOIN BookAccounts ba ON ba.book_id = b.book_id AND ba.account = ?1
            WHERE b.audible_product_id = ?2 AND ba.is_deleted = 0
            "#,
        )
        .bind(account_id)
        .bind(asin)
        .fetch_optional(db.pool())
        .await?;
        let Some((book_id, is_ayce, source)) = held else {
            return Err(crate::LibationError::RecordNotFound(format!(
                "'{asin}' is not in the library of account '{}'",
                crate::text::mask_account_id(account_id)
            )));
        };
        if source != "audible" || !is_ayce {
            return Err(crate::LibationError::InvalidInput(format!(
                "'{asin}' is not held through Audible Plus by account '{}'; only Plus titles can be removed from the Audible library (sync first if it is one)",
                crate::text::mask_account_id(account_id)
            )));
        }

        let endpoint = format!("/1.0/library/item/{asin}/default_iphone_loan_id");
        let removed = match self.delete::<serde_json::Value>(&endpoint).await {
            Ok(body) => removal_confirmed(&body),
            // The client turns a 2xx body carrying an `error_code` into this error, and a
            // 4xx is Audible answering no. Both are upstream's `false`.
            Err(crate::LibationError::ApiRequestFailed { status_code: Some(status), .. })
                if (200..300).contains(&status)
                    || ((400..500).contains(&status) && status != 401 && status != 429) =>
            {
                false
            }
            Err(e) => return Err(e),
        };

        if removed {
            sqlx::query(
                "UPDATE BookAccounts SET absent_from_last_scan = 1 WHERE book_id = ? AND account = ?",
            )
            .bind(book_id)
            .bind(account_id)
            .execute(db.pool())
            .await?;
        }
        Ok(removed)
    }

    /// Mark books absent from last scan; returns how many were **newly** flagged.
    ///
    /// `items` must be the account's **complete** library: every book of the account not
    /// in it is flagged. Never call it after a sync that skipped or lost a page. The
    /// syncs themselves use `storage::queries::mark_absent_after_paged_sync`, which is
    /// guarded; this applies the same rules: a book already absent is not counted again,
    /// and an episode is seen when its parent podcast is (its episode list is reconciled
    /// separately), not by its parent's relationship list.
    ///
    /// # Reference
    /// Based on `LibraryBookImporter.upsertLibraryBooks()` - DtoImporterService/LibraryBookImporter.cs:89-94
    pub async fn mark_absent_books(
        &self,
        db: &Database,
        items: &[LibraryItem],
        account_id: &str,
    ) -> Result<i32> {
        let pool = db.pool();

        let current_asins: HashSet<&str> = items.iter().map(|item| item.asin.as_str()).collect();

        // The account's books not already absent.
        let db_books: Vec<(i64, String, i32, Option<String>)> = sqlx::query_as(
            r#"
            SELECT b.book_id, b.audible_product_id, b.content_type, b.origin_asin
            FROM Books b
            INNER JOIN BookAccounts ba ON ba.book_id = b.book_id
            WHERE ba.account = ? AND ba.is_deleted = 0 AND ba.absent_from_last_scan = 0
            "#,
        )
        .bind(account_id)
        .fetch_all(pool)
        .await?;

        let mut absent_count = 0;
        for (book_id, asin, content_type, origin_asin) in db_books {
            let seen = current_asins.contains(asin.as_str())
                || (content_type == ContentType::Episode as i32
                    && origin_asin.as_deref().is_some_and(|parent| current_asins.contains(parent)));
            if !seen {
                sqlx::query("UPDATE BookAccounts SET absent_from_last_scan = 1 WHERE book_id = ? AND account = ?")
                    .bind(book_id)
                    .bind(account_id)
                    .execute(pool)
                    .await?;

                absent_count += 1;
            }
        }

        Ok(absent_count)
    }
}

// ============================================================================
// IMPORT (database side)
// ============================================================================
//
// These take a connection rather than the pool so a page import can run them inside
// one transaction. None of them touches the network.

/// What one page import did.
#[derive(Debug, Default)]
struct ImportOutcome {
    new_count: i32,
    updated_count: i32,
    /// Books that failed to import. Only these count as `SyncStats::items_failed`.
    failures: Vec<String>,
    /// Other things that did not arrive though their book did (a contributor or series
    /// link, a podcast's episode list). Reported as `SyncStats::errors`, not counted.
    errors: Vec<String>,
    /// Things worth reporting that cost nothing (`SyncStats::notes`).
    notes: Vec<String>,
}

const BOOK_SAVEPOINT: &str = "library_book";

/// The database side of a page import, inside the page's write transaction: the page's
/// contributors and series first, then each book in its own savepoint.
async fn import_page(
    tx: &mut WriteTransaction,
    items: &[LibraryItem],
    account_id: &str,
    marketplace: Option<&str>,
    store: &str,
    now: DateTime<Utc>,
    outcome: &mut ImportOutcome,
) -> Result<()> {
    let mut contributor_cache: HashMap<String, i64> = HashMap::new();
    let mut series_cache: HashMap<String, i64> = HashMap::new();

    // Contributors (authors, narrators, publishers). Nameless people were already
    // dropped when the item was read. A failure here costs a link, not a book.
    for item in items {
        let mut names: Vec<(String, Option<String>)> = item
            .authors
            .iter()
            .chain(item.narrators.iter())
            .map(|person| (person.name.clone(), person.asin.clone()))
            .collect();
        if let Some(publisher) = item
            .publisher
            .as_ref()
            .filter(|name| !name.trim().is_empty())
        {
            names.push((publisher.clone(), None));
        }

        for (name, asin) in names {
            if contributor_cache.contains_key(&name) {
                continue;
            }
            match upsert_contributor(tx.conn(), &name, asin.as_deref()).await {
                Ok(id) => {
                    contributor_cache.insert(name, id);
                }
                Err(e) => outcome
                    .errors
                    .push(format!("Failed to import contributor '{}': {}", name, e)),
            }
        }
    }

    // Series (an entry without an id is skipped, as upstream's SeriesImporter does)
    let series: Vec<(String, Option<String>)> = items
        .iter()
        .flat_map(|item| item.series.iter().flatten())
        .filter(|s| !s.series_id.trim().is_empty())
        .map(|s| (s.series_id.clone(), s.title.clone()))
        .collect();
    for (series_id, title) in series {
        if series_cache.contains_key(&series_id) {
            continue;
        }
        match upsert_series(tx.conn(), &series_id, title.as_deref()).await {
            Ok(id) => {
                series_cache.insert(series_id, id);
            }
            Err(e) => outcome
                .errors
                .push(format!("Failed to import series '{}': {}", series_id, e)),
        }
    }

    // Books and their links, one savepoint per book
    for item in items {
        tx.savepoint(BOOK_SAVEPOINT).await?;
        match import_book(
            tx.conn(),
            item,
            account_id,
            marketplace,
            store,
            &contributor_cache,
            &series_cache,
            now,
        )
        .await
        {
            Ok(imported) => {
                tx.release(BOOK_SAVEPOINT).await?;
                match imported {
                    BookImport::New => outcome.new_count += 1,
                    BookImport::Updated => outcome.updated_count += 1,
                    BookImport::LostTieBreak => {}
                }
            }
            Err(e) => {
                tx.rollback_to(BOOK_SAVEPOINT).await?;
                outcome
                    .failures
                    .push(format!("Failed to import book '{}': {}", item.asin, e));
            }
        }
    }

    Ok(())
}

/// What one episode import did.
#[derive(Debug, Default)]
struct EpisodeImport {
    new_count: i32,
    /// Episodes the catalogue would not return even when asked one by one, each as
    /// `"ASIN (error)"`. The request failed or the answer had no product.
    missing: Vec<String>,
    /// Episodes that arrived but could not be read, each as `"ASIN: reason"`: our parse
    /// failure, not Audible's omission.
    unreadable: Vec<String>,
    /// Products listed as episodes that turned out to be season nodes; not imported.
    seasons: Vec<String>,
}

impl EpisodeImport {
    /// What is worth reporting but isn't a failure.
    fn notes(&self, parent_asin: &str) -> Vec<String> {
        let mut notes = Vec::new();
        if !self.missing.is_empty() {
            notes.push(format!(
                "Podcast {parent_asin}: {} episode(s) could not be fetched from the catalogue, \
                 kept as they were: {}",
                self.missing.len(),
                self.missing.join(", ")
            ));
        }
        if !self.seasons.is_empty() {
            notes.push(format!(
                "Podcast {parent_asin}: skipped {} season node(s), which have no audio: {}",
                self.seasons.len(),
                self.seasons.join(", ")
            ));
        }
        notes
    }

    /// Episodes that arrived and failed to import (`SyncStats::errors`).
    fn errors(&self, parent_asin: &str) -> Vec<String> {
        self.unreadable
            .iter()
            .map(|failure| format!("Podcast {parent_asin}: could not read episode {failure}"))
            .collect()
    }
}

/// The SQL expression every sync path uses to stamp `BookAccounts.last_seen_at`.
const SEEN_NOW: &str = "strftime('%Y-%m-%d %H:%M:%f', 'now')";

/// Import one catalogue product as an episode of `parent_asin`; returns whether it is new.
/// `store` is the store the product was read from (`Books.locale`, upstream's
/// `LocaleName`), stored lower-cased.
///
/// A season node is refused (an `InvalidInput` error, nothing written): it has no
/// audio, and as a row it would be offered for download and spend a licence request.
async fn import_episode(
    conn: &mut SqliteConnection,
    product: &crate::api::content::CatalogProduct,
    parent_asin: &str,
    sort_from_parent: Option<i64>,
    account_id: &str,
    marketplace: Option<&str>,
    store: &str,
) -> Result<bool> {
    if product.is_season() {
        return Err(crate::LibationError::InvalidInput(format!(
            "'{}' is a podcast season, not an episode",
            product.asin
        )));
    }
    let existing: Option<(i64,)> =
        sqlx::query_as("SELECT book_id FROM Books WHERE audible_product_id = ?")
            .bind(product.asin.as_str())
            .fetch_optional(&mut *conn)
            .await?;
    let is_new = existing.is_none();

    let title = if product.title.trim().is_empty() {
        blank_title()
    } else {
        product.title.clone()
    };
    let description =
        crate::text::html_to_plain_text(product.publisher_summary.as_deref().unwrap_or(""));
    let episode_number = catalog_episode_number(product, parent_asin, sort_from_parent);
    let is_abridged = product.format_type.eq_ignore_ascii_case("abridged");
    let date_published = product
        .release_date
        .or_else(|| product.publication_datetime.map(|dt| dt.date_naive()));
    let picture = product
        .product_images
        .as_ref()
        .and_then(|images| images.get("500").cloned());
    let rating_overall = product
        .rating
        .as_ref()
        .and_then(|rating| rating.overall_distribution.as_ref())
        .map(|distribution| distribution.average_rating)
        .unwrap_or(0.0);
    let language = normalize_language(Some(product.language.as_str()));

    let book_id = match existing {
        Some((id,)) => {
            // What an episode answer leaves out (summary, picture, date, language) keeps
            // the stored value: the catalogue's "none" can just as well mean "not asked
            // for" (upstream's "don't overwrite with default values").
            sqlx::query(
                r#"
                UPDATE Books
                SET title = ?, subtitle = ?, description = COALESCE(NULLIF(?, ''), description),
                    length_in_minutes = ?, content_type = ?,
                    picture_id = COALESCE(?, picture_id),
                    picture_large = COALESCE(?, picture_large),
                    is_abridged = ?, date_published = COALESCE(?, date_published),
                    language = COALESCE(?, language), rating_overall = ?,
                    is_downloadable = 1, origin_asin = ?, episode_number = ?,
                    content_delivery_type = 'PodcastEpisode', updated_at = datetime('now')
                WHERE book_id = ?
                "#,
            )
            .bind(title.as_str())
            .bind(product.subtitle.as_deref())
            .bind(description.as_str())
            .bind(product.runtime_length_min)
            .bind(ContentType::Episode as i32)
            .bind(picture.as_deref())
            .bind(picture.as_deref())
            .bind(is_abridged)
            .bind(date_published)
            .bind(language.as_deref())
            .bind(rating_overall)
            .bind(parent_asin)
            .bind(episode_number)
            .bind(id)
            .execute(&mut *conn)
            .await?;
            id
        }
        None => {
            let result = sqlx::query(
                r#"
                INSERT INTO Books (
                    audible_product_id, title, subtitle, description, length_in_minutes,
                    content_type, locale, picture_id, picture_large, is_abridged, is_spatial,
                    date_published, language, rating_overall, rating_performance, rating_story,
                    pdf_url, is_finished, is_downloadable, is_ayce, origin_asin, episode_number,
                    content_delivery_type, created_at, updated_at
                )
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, 0, 0, NULL, 0, 1, 0, ?, ?, 'PodcastEpisode', datetime('now'), datetime('now'))
                "#,
            )
            .bind(product.asin.as_str())
            .bind(title.as_str())
            .bind(product.subtitle.as_deref())
            .bind(description.as_str())
            .bind(product.runtime_length_min)
            .bind(ContentType::Episode as i32)
            .bind(store.to_ascii_lowercase())
            .bind(picture.as_deref())
            .bind(picture.as_deref())
            .bind(is_abridged)
            .bind(date_published)
            .bind(language.as_deref())
            .bind(rating_overall)
            .bind(parent_asin)
            .bind(episode_number)
    .execute(&mut *conn)
            .await?;
            result.last_insert_rowid()
        }
    };

    let now = chrono::Utc::now();
    let date_added = product.publication_datetime.unwrap_or(now);
    // An episode not out yet is absent until it is, as a pre-order is (upstream's
    // `isFutureRelease`; the catalogue gives no Plus details to apply the rest of
    // `isUnavailable` to).
    let unreleased = date_published
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .is_some_and(|start| start.and_utc() > now);
    upsert_library_book(conn, book_id, account_id, marketplace, &date_added, unreleased).await?;

    sqlx::query(
        r#"
        INSERT OR IGNORE INTO UserDefinedItems (
            book_id, tags, user_rating_overall, user_rating_performance, user_rating_story,
            book_status, pdf_status, is_finished
        )
        VALUES (?, '', 0, 0, 0, 0, NULL, 0)
        "#,
    )
    .bind(book_id)
    .execute(&mut *conn)
    .await?;

    sqlx::query("DELETE FROM BookContributors WHERE book_id = ?")
        .bind(book_id)
        .execute(&mut *conn)
        .await?;

    // Nameless contributors are skipped (Libation 09e610fe).
    let authors: Vec<_> = product
        .authors
        .iter()
        .filter(|person| !person.name.trim().is_empty())
        .collect();
    let narrators: Vec<_> = product
        .narrators
        .iter()
        .filter(|person| !person.name.trim().is_empty())
        .collect();
    let narrators = if narrators.is_empty() {
        &authors
    } else {
        &narrators
    };

    for (role, people) in [(Role::Author, &authors), (Role::Narrator, narrators)] {
        for (order, person) in people.iter().enumerate() {
            let asin = Some(person.asin.as_str()).filter(|asin| !asin.is_empty());
            let contributor_id = upsert_contributor(conn, &person.name, asin).await?;
            sqlx::query(
                r#"INSERT OR IGNORE INTO BookContributors (book_id, contributor_id, role, "order") VALUES (?, ?, ?, ?)"#,
            )
            .bind(book_id)
            .bind(contributor_id)
            .bind(role as i32)
            .bind(order as i16)
    .execute(&mut *conn)
            .await?;
        }
    }

    Ok(is_new)
}

/// What [`import_book`] did with one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BookImport {
    /// A book new to the database.
    New,
    /// An existing book, updated from this item.
    Updated,
    /// This sync already linked the title from another of the account's stores, and
    /// that copy wins the tie-break: nothing was written.
    LostTieBreak,
}

/// Import a single book into database
///
/// When this account's sync already linked the title from another store and that
/// copy wins upstream's tie-break ([`existing_link_wins`]), the item is dropped before
/// anything is written: the `Books` row, its contributors, series, categories and user
/// state describe the winning store's copy, and a losing copy must not overwrite them.
///
/// # Reference
/// Based on `BookImporter.DoImport()` - DtoImporterService/BookImporter.cs:28-72
/// and `LibraryBookImporter.upsertLibraryBooks()` (IncludedUntil, set every scan).
/// Upstream resolves the tie-break before importing anything (`ToDictionarySafe(...,
/// tieBreak)`); a paged sync meets the copies a page at a time, so it is decided here,
/// per item, before the first write.
async fn import_book(
    conn: &mut SqliteConnection,
    item: &LibraryItem,
    account_id: &str,
    marketplace: Option<&str>,
    store: &str,
    contributor_cache: &HashMap<String, i64>,
    series_cache: &HashMap<String, i64>,
    now: DateTime<Utc>,
) -> Result<BookImport> {
    // Check if book exists
    let existing: Option<(i64,)> =
        sqlx::query_as("SELECT book_id FROM Books WHERE audible_product_id = ?")
            .bind(item.asin.as_str())
            .fetch_optional(&mut *conn)
            .await?;
    let unavailable = item.is_unavailable(now);

    let (book_id, outcome) = match existing {
        Some((id,)) => {
            if existing_link_wins(conn, id, account_id, marketplace, unavailable).await? {
                return Ok(BookImport::LostTieBreak);
            }
            update_book(conn, id, item).await?;
            (id, BookImport::Updated)
        }
        None => (create_book(conn, item, store).await?, BookImport::New),
    };

    // No purchase date (or an unusable one) still deserves a library row; use the
    // moment we first saw the book so ordering by "date added" stays sane.
    let date_added = item.purchase_date.unwrap_or(now);
    upsert_library_book(conn, book_id, account_id, marketplace, &date_added, unavailable).await?;

    // Re-set on every scan: a Plus title's end date moves, and a title bought outright
    // after being borrowed loses it (Libation fcd79c55). Plus status is per account
    // (`LibraryBook.SetIsAudiblePlus`, LibraryBookImporter.cs:90): one account can own
    // the title while another holds it through Plus.
    sqlx::query(
        "UPDATE BookAccounts SET included_until = ?, is_ayce = ? WHERE book_id = ? AND account = ?",
    )
    .bind(item.included_until(now))
    .bind(item.is_ayce == Some(true))
    .bind(book_id)
    .bind(account_id)
    .execute(&mut *conn)
    .await?;

    link_contributors(conn, book_id, item, contributor_cache).await?;
    link_series(conn, book_id, item, series_cache).await?;
    link_categories(conn, book_id, item).await?;
    update_user_defined_item(conn, book_id, item).await?;

    Ok(outcome)
}

/// Link category ladders to a book for the genre filter.
///
/// Each ladder is stored once in CategoryLadders (keyed by its category
/// ids) with `ladder` as a JSON array of category names, then linked via
/// BookCategories.
async fn link_categories(
    conn: &mut SqliteConnection,
    book_id: i64,
    item: &LibraryItem,
) -> Result<()> {
    sqlx::query("DELETE FROM BookCategories WHERE book_id = ?")
        .bind(book_id)
        .execute(&mut *conn)
        .await?;

    for ladder in &item.category_ladders {
        let names: Vec<&str> = ladder
            .ladder
            .iter()
            .filter_map(|node| node.name.as_deref())
            .filter(|name| !name.trim().is_empty())
            .collect();
        if names.is_empty() {
            continue;
        }

        let ids: Vec<&str> = ladder
            .ladder
            .iter()
            .filter_map(|node| node.category_id.as_deref())
            .collect();
        let ladder_key = if ids.is_empty() {
            names.join("|")
        } else {
            ids.join("|")
        };
        let ladder_json = serde_json::to_string(&names).unwrap_or_else(|_| "[]".to_string());

        let ladder_id = crate::storage::queries::upsert_category_ladder(
            &mut *conn,
            &NewCategoryLadder {
                audible_ladder_id: ladder_key,
                ladder: ladder_json,
            },
        )
        .await?;

        crate::storage::queries::add_book_category(&mut *conn, book_id, ladder_id).await?;
    }

    Ok(())
}

/// Create new book record. `store` is the store the item was read from, recorded
/// lower-cased as `Books.locale` (upstream's `ImportItem.LocaleName`), so every reader
/// compares one spelling.
///
/// # Reference
/// Based on `BookImporter.createNewBook()` - DtoImporterService/BookImporter.cs:74-144
async fn create_book(conn: &mut SqliteConnection, item: &LibraryItem, store: &str) -> Result<i64> {
    let content_type = item.get_content_type() as i32;
    let description = item.plain_text_description();
    let length_in_minutes = item.length_in_minutes.unwrap_or(0);
    let is_abridged = item.is_abridged.unwrap_or(false);
    let is_spatial = item.is_spatial();
    let language = normalize_language(item.language.as_deref());
    let date_published = item.get_publication_date();

    let rating = item.rating.as_ref();
    let rating_overall = rating
        .and_then(|r| r.overall_distribution.as_ref())
        .and_then(|d| d.average_rating)
        .unwrap_or(0.0);
    let rating_performance = rating
        .and_then(|r| r.performance_distribution.as_ref())
        .and_then(|d| d.average_rating)
        .unwrap_or(0.0);
    let rating_story = rating
        .and_then(|r| r.story_distribution.as_ref())
        .and_then(|d| d.average_rating)
        .unwrap_or(0.0);

    let picture_id = item.get_picture_id();
    let picture_large = item.get_picture_large();

    let pdf_url = item.pdf_url.as_deref();
    let is_finished = item.is_finished.unwrap_or(false);
    let is_downloadable = if item.is_podcast_parent() {
        false
    } else {
        item.is_downloadable.unwrap_or(true)
    };
    let is_ayce = item.is_ayce.unwrap_or(false);
    let origin_asin = item.origin_asin.as_deref();
    let episode_number = item.usable_episode_number();
    let content_delivery_type = item.content_delivery_type.as_deref();

    let result = sqlx::query(
        r#"
        INSERT INTO Books (
            audible_product_id, title, subtitle, description, length_in_minutes,
            content_type, locale, picture_id, picture_large, is_abridged, is_spatial,
            date_published, language, rating_overall, rating_performance, rating_story,
            pdf_url, is_finished, is_downloadable, is_ayce, origin_asin, episode_number,
            content_delivery_type, copyright, available_codecs, audio_assets, created_at, updated_at
        )
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'), datetime('now'))
        "#,
    )
    .bind(item.asin.as_str())
    .bind(item.title.as_str())
    .bind(item.subtitle.as_deref())
    .bind(description.as_str())
    .bind(length_in_minutes)
    .bind(content_type)
    .bind(store.to_ascii_lowercase())
    .bind(picture_id)
    .bind(picture_large)
    .bind(is_abridged)
    .bind(is_spatial)
    .bind(date_published)
    .bind(language.as_deref())
    .bind(rating_overall)
    .bind(rating_performance)
    .bind(rating_story)
    .bind(pdf_url)
    .bind(is_finished)
    .bind(is_downloadable)
    .bind(is_ayce)
    .bind(origin_asin)
    .bind(episode_number)
    .bind(content_delivery_type)
    .bind(item.copyright.as_deref())
    .bind(item.audio_codecs())
    .bind(item.audio_assets())
    .execute(&mut *conn)
    .await?;

    Ok(result.last_insert_rowid())
}

/// Update existing book record
///
/// Fields a response can simply leave out (description, pictures, date, language, spatial audio,
/// copyright, finished state, supplement) are not overwritten with nothing: "don't
/// overwrite with default values", as upstream's `Book.UpdateBookDetails` puts it. The
/// description is rewritten whenever the response has one, which is also what turns
/// descriptions stored as HTML before flattening into plain text.
///
/// # Reference
/// Based on `BookImporter.updateBook()` - DtoImporterService/BookImporter.cs:146-202
async fn update_book(conn: &mut SqliteConnection, book_id: i64, item: &LibraryItem) -> Result<()> {
    let length_in_minutes = item.length_in_minutes.unwrap_or(0);
    let is_abridged = item.is_abridged.unwrap_or(false);
    let is_spatial = item.spatial_availability();
    let language = normalize_language(item.language.as_deref());
    let date_published = item.get_publication_date();

    let rating = item.rating.as_ref();
    let rating_overall = rating
        .and_then(|r| r.overall_distribution.as_ref())
        .and_then(|d| d.average_rating)
        .unwrap_or(0.0);
    let rating_performance = rating
        .and_then(|r| r.performance_distribution.as_ref())
        .and_then(|d| d.average_rating)
        .unwrap_or(0.0);
    let rating_story = rating
        .and_then(|r| r.story_distribution.as_ref())
        .and_then(|d| d.average_rating)
        .unwrap_or(0.0);

    let picture_id = item.get_picture_id();
    let picture_large = item.get_picture_large();

    let is_downloadable = if item.is_podcast_parent() {
        false
    } else {
        item.is_downloadable.unwrap_or(true)
    };
    let is_ayce = item.is_ayce.unwrap_or(false);
    let origin_asin = item.origin_asin.as_deref();
    let episode_number = item.usable_episode_number();
    let content_delivery_type = item.content_delivery_type.as_deref();
    let description = item.plain_text_description();
    // A missing pdf_url says nothing; only `is_pdf_url_available: false` removes one,
    // and never once the PDF was downloaded (Libation f0d34409 `syncSupplement`; the
    // SQL checks `pdf_status`).
    let drop_pdf = item.pdf_url.is_none() && item.is_pdf_url_available == Some(false);

    sqlx::query(
        r#"
        UPDATE Books
        SET title = ?, subtitle = ?, length_in_minutes = ?, is_abridged = ?,
            is_spatial = COALESCE(?, is_spatial),
            available_codecs = COALESCE(?, available_codecs),
            audio_assets = COALESCE(?, audio_assets),
            date_published = COALESCE(?, date_published),
            language = COALESCE(?, language),
            picture_id = COALESCE(?, picture_id),
            picture_large = COALESCE(?, picture_large),
            rating_overall = ?, rating_performance = ?, rating_story = ?,
            pdf_url = CASE
                WHEN ? AND NOT EXISTS (
                    SELECT 1 FROM UserDefinedItems u
                    WHERE u.book_id = Books.book_id AND u.pdf_status = ?
                ) THEN NULL
                ELSE COALESCE(?, pdf_url) END,
            is_finished = COALESCE(?, is_finished),
            is_downloadable = ?, is_ayce = ?,
            origin_asin = ?, episode_number = ?, content_delivery_type = ?,
            description = COALESCE(NULLIF(?, ''), description),
            copyright = COALESCE(?, copyright),
            updated_at = datetime('now')
        WHERE book_id = ?
        "#,
    )
    .bind(item.title.as_str())
    .bind(item.subtitle.as_deref())
    .bind(length_in_minutes)
    .bind(is_abridged)
    .bind(is_spatial)
    .bind(item.audio_codecs())
    .bind(item.audio_assets())
    .bind(date_published)
    .bind(language.as_deref())
    .bind(picture_id)
    .bind(picture_large)
    .bind(rating_overall)
    .bind(rating_performance)
    .bind(rating_story)
    .bind(drop_pdf)
    .bind(crate::storage::models::LiberatedStatus::Liberated as i32)
    .bind(item.pdf_url.as_deref())
    .bind(item.is_finished)
    .bind(is_downloadable)
    .bind(is_ayce)
    .bind(origin_asin)
    .bind(episode_number)
    .bind(content_delivery_type)
    .bind(description.as_str())
    .bind(item.copyright.as_deref())
    .bind(book_id)
    .execute(&mut *conn)
    .await?;

    Ok(())
}

/// Upsert LibraryBook record (account ownership), stamping it as seen by the account's
/// current sync (`last_seen_at`, `last_seen_sync`).
///
/// `unavailable` is the book's absent flag for this account: a seen book is present
/// unless the account can't use it yet ([`LibraryItem::is_unavailable`]). It is set on
/// every scan, so it clears once the condition ends.
///
/// `marketplace` is the store the book was read from (`None` = the account's home
/// store), recorded on the link (`BookAccounts.marketplace`) so a download later asks
/// that store. When this account's sync has already linked the book from **another**
/// store, upstream's `tieBreak` decides (LibraryBookImporter.cs:134): the earlier copy
/// (home first) stays unless it is unavailable and this one isn't. A link that stays is
/// left untouched and `Ok(false)` returned; otherwise the link is written, `Ok(true)`.
///
/// # Reference
/// Based on `LibraryBookImporter.upsertLibraryBooks()` - DtoImporterService/LibraryBookImporter.cs:30-96
/// (`AbsentFromLastScan = isUnavailable(item)`).
async fn upsert_library_book(
    conn: &mut SqliteConnection,
    book_id: i64,
    account_id: &str,
    marketplace: Option<&str>,
    date_added: &DateTime<Utc>,
    unavailable: bool,
) -> Result<bool> {
    if existing_link_wins(conn, book_id, account_id, marketplace, unavailable).await? {
        return Ok(false);
    }

    sqlx::query(&format!(
        r#"
        INSERT INTO BookAccounts (book_id, account, date_added, is_deleted, absent_from_last_scan,
                                  last_seen_at, last_seen_sync, marketplace)
        VALUES (?1, ?2, ?3, 0, ?4, {SEEN_NOW}, {CURRENT_SYNC_OF_ACCOUNT_2}, ?5)
        ON CONFLICT(book_id, account) DO UPDATE SET
            date_added = excluded.date_added,
            is_deleted = 0,
            absent_from_last_scan = excluded.absent_from_last_scan,
            last_seen_at = excluded.last_seen_at,
            last_seen_sync = excluded.last_seen_sync,
            marketplace = excluded.marketplace
        "#
    ))
    .bind(book_id)
    .bind(account_id)
    .bind(date_added)
    .bind(unavailable)
    .bind(marketplace)
    .execute(&mut *conn)
    .await?;

    // Keep the legacy single-account row alive without replacing ownership.
    let exists: Option<(bool,)> =
        sqlx::query_as("SELECT is_deleted FROM LibraryBooks WHERE book_id = ?")
            .bind(book_id)
            .fetch_optional(&mut *conn)
            .await?;

    if exists.is_some() {
        sqlx::query(
            "UPDATE LibraryBooks SET absent_from_last_scan = 0, is_deleted = 0 WHERE book_id = ?",
        )
        .bind(book_id)
        .execute(&mut *conn)
        .await?;
    } else {
        sqlx::query(
            r#"
            INSERT INTO LibraryBooks (book_id, date_added, account, is_deleted, absent_from_last_scan)
            VALUES (?, ?, ?, 0, 0)
            "#,
        )
        .bind(book_id)
        .bind(date_added)
        .bind(account_id)
    .execute(&mut *conn)
        .await?;
    }

    Ok(true)
}

/// Whether this account's sync already linked `book_id` from **another** store and that
/// link wins upstream's `tieBreak` ([`keeps_existing_link`]) over a copy from
/// `marketplace`. Only links this sync wrote count (`last_seen_sync` is the account's
/// current generation): a link left by an earlier sync is simply rewritten.
async fn existing_link_wins(
    conn: &mut SqliteConnection,
    book_id: i64,
    account_id: &str,
    marketplace: Option<&str>,
    unavailable: bool,
) -> Result<bool> {
    let existing: Option<(Option<String>, bool, Option<i64>, Option<i64>)> =
        sqlx::query_as(&format!(
            r#"
            SELECT marketplace, absent_from_last_scan, last_seen_sync, {CURRENT_SYNC_OF_ACCOUNT_2}
            FROM BookAccounts WHERE book_id = ?1 AND account = ?2
            "#
        ))
        .bind(book_id)
        .bind(account_id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(existing.is_some_and(|(existing_store, existing_unavailable, seen_by, current)| {
        seen_by.is_some()
            && seen_by == current
            && keeps_existing_link(
                existing_store.as_deref(),
                existing_unavailable,
                marketplace,
                unavailable,
            )
    }))
}

/// Upstream's `tieBreak` for one title linked twice in one scan of an account, from
/// two different stores: the existing link (read first; the home store is read first)
/// is kept unless it is unavailable and the new copy isn't. The same store seen again
/// (a page fetched twice) always rewrites the link.
fn keeps_existing_link(
    existing_store: Option<&str>,
    existing_unavailable: bool,
    store: Option<&str>,
    unavailable: bool,
) -> bool {
    let same_store = match (existing_store, store) {
        (None, None) => true,
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    };
    !same_store && !(existing_unavailable && !unavailable)
}

/// The full sync's version of the tie-break, over every store's items at once
/// (upstream's `ToDictionarySafe(importItems, …, tieBreak)`): for each ASIN, the index
/// of the store whose copy is imported.
fn tie_break_stores<'a>(
    stores: &'a [(Option<String>, Vec<LibraryItem>)],
    now: DateTime<Utc>,
) -> HashMap<&'a str, usize> {
    let mut winners: HashMap<&str, usize> = HashMap::new();
    let mut unavailable: HashMap<&str, bool> = HashMap::new();
    for (index, (_, items)) in stores.iter().enumerate() {
        for item in items {
            let asin = item.asin.as_str();
            let this_unavailable = item.is_unavailable(now);
            match winners.get(asin) {
                Some(&winner) if winner != index => {
                    if unavailable[asin] && !this_unavailable {
                        winners.insert(asin, index);
                        unavailable.insert(asin, this_unavailable);
                    }
                }
                _ => {
                    winners.insert(asin, index);
                    unavailable.insert(asin, this_unavailable);
                }
            }
        }
    }
    winners
}

/// Link contributors to book (authors, narrators, publisher)
///
/// # Reference
/// Based on `BookImporter.createNewBook()` - DtoImporterService/BookImporter.cs:85-138
async fn link_contributors(
    conn: &mut SqliteConnection,
    book_id: i64,
    item: &LibraryItem,
    contributor_cache: &HashMap<String, i64>,
) -> Result<()> {
    sqlx::query("DELETE FROM BookContributors WHERE book_id = ?")
        .bind(book_id)
        .execute(&mut *conn)
        .await?;

    // If no narrators, authors are narrators
    let narrators = if item.narrators.is_empty() {
        &item.authors
    } else {
        &item.narrators
    };

    for (role, people) in [(Role::Author, &item.authors), (Role::Narrator, narrators)] {
        for (order, person) in people.iter().enumerate() {
            if let Some(&contributor_id) = contributor_cache.get(&person.name) {
                sqlx::query(
                    r#"
                    INSERT OR IGNORE INTO BookContributors (book_id, contributor_id, role, "order")
                    VALUES (?, ?, ?, ?)
                    "#,
                )
                .bind(book_id)
                .bind(contributor_id)
                .bind(role as i32)
                .bind(order as i16)
                .execute(&mut *conn)
                .await?;
            }
        }
    }

    if let Some(publisher_name) = item.publisher.as_deref().filter(|p| !p.trim().is_empty()) {
        if let Some(&contributor_id) = contributor_cache.get(publisher_name) {
            sqlx::query(
                r#"
                INSERT OR IGNORE INTO BookContributors (book_id, contributor_id, role, "order")
                VALUES (?, ?, ?, 0)
                "#,
            )
            .bind(book_id)
            .bind(contributor_id)
            .bind(Role::Publisher as i32)
            .execute(&mut *conn)
            .await?;
        }
    }

    Ok(())
}

/// Link series to book
///
/// # Reference
/// Based on `BookImporter.updateBook()` - DtoImporterService/BookImporter.cs:179-188
async fn link_series(
    conn: &mut SqliteConnection,
    book_id: i64,
    item: &LibraryItem,
    series_cache: &HashMap<String, i64>,
) -> Result<()> {
    sqlx::query("DELETE FROM SeriesBooks WHERE book_id = ?")
        .bind(book_id)
        .execute(&mut *conn)
        .await?;

    for series_info in item.series.iter().flatten() {
        if let Some(&series_id) = series_cache.get(&series_info.series_id) {
            let sequence = series_info.sequence.as_deref().unwrap_or("0");
            let index = parse_series_index(sequence);

            sqlx::query(
                r#"
                INSERT OR IGNORE INTO SeriesBooks (series_id, book_id, "order", "index")
                VALUES (?, ?, ?, ?)
                "#,
            )
            .bind(series_id)
            .bind(book_id)
            .bind(sequence)
            .bind(index)
            .execute(&mut *conn)
            .await?;
        }
    }

    Ok(())
}

/// Update user-defined item (user-specific metadata) and the book's supplement.
///
/// # Reference
/// Based on `BookImporter.updateBook()` - DtoImporterService/BookImporter.cs:162-177
/// and `BookImporter.syncSupplement()` (f0d34409).
async fn update_user_defined_item(
    conn: &mut SqliteConnection,
    book_id: i64,
    item: &LibraryItem,
) -> Result<()> {
    let exists: Option<(Option<i32>,)> =
        sqlx::query_as("SELECT pdf_status FROM UserDefinedItems WHERE book_id = ?")
            .bind(book_id)
            .fetch_optional(&mut *conn)
            .await?;

    let pdf_liberated = match exists {
        None => {
            sqlx::query(
                r#"
                INSERT INTO UserDefinedItems (
                    book_id, tags, user_rating_overall, user_rating_performance, user_rating_story,
                    book_status, pdf_status, is_finished
                )
                VALUES (?, '', 0, 0, 0, 0, NULL, ?)
                "#,
            )
            .bind(book_id)
            .bind(item.is_finished.unwrap_or(false))
            .execute(&mut *conn)
            .await?;
            false
        }
        Some((pdf_status,)) => {
            // Ratings always follow the store; finished state only when it says so.
            sqlx::query(
                r#"
                UPDATE UserDefinedItems
                SET user_rating_overall = ?, user_rating_performance = ?, user_rating_story = ?,
                    is_finished = COALESCE(?, is_finished)
                WHERE book_id = ?
                "#,
            )
            .bind(item.my_user_rating_overall.unwrap_or(0) as f32)
            .bind(item.my_user_rating_performance.unwrap_or(0) as f32)
            .bind(item.my_user_rating_story.unwrap_or(0) as f32)
            .bind(item.is_finished)
            .bind(book_id)
            .execute(&mut *conn)
            .await?;
            pdf_status == Some(crate::storage::models::LiberatedStatus::Liberated as i32)
        }
    };

    // A supplement is dropped only when Audible says outright that none is available,
    // and never once its PDF was downloaded. The PDF status follows, as upstream's
    // `SetSupplementDownloadUrl` / `RemoveSupplements`: a book that gains a supplement
    // is NotLiberated unless it already had a status (a changed url says nothing about
    // whether the file is downloaded); one that loses it goes back to NULL, "no PDF".
    if let Some(ref pdf_url) = item.pdf_url {
        if upsert_supplement(conn, book_id, pdf_url).await? == SupplementChange::Added {
            sqlx::query(
                "UPDATE UserDefinedItems SET pdf_status = COALESCE(pdf_status, ?) WHERE book_id = ?",
            )
            .bind(crate::storage::models::LiberatedStatus::NotLiberated as i32)
            .bind(book_id)
            .execute(&mut *conn)
            .await?;
        }
    } else if item.is_pdf_url_available == Some(false) && !pdf_liberated {
        let removed = sqlx::query("DELETE FROM Supplements WHERE book_id = ?")
            .bind(book_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        if removed > 0 {
            sqlx::query("UPDATE UserDefinedItems SET pdf_status = NULL WHERE book_id = ?")
                .bind(book_id)
                .execute(&mut *conn)
                .await?;
        }
    }

    Ok(())
}

/// What [`upsert_supplement`] did.
#[derive(Debug, PartialEq, Eq)]
enum SupplementChange {
    /// The book had no supplement and now has one.
    Added,
    /// The url changed, or was already this one.
    Kept,
}

/// Upsert a contributor. `Contributors` is unique on `(name, audible_contributor_id)`, and
/// two people can share a name, so a name alone doesn't identify a row:
///
/// - with an ASIN: the row with this name and ASIN; else an ASIN-less row of this name gets
///   the ASIN filled in (upstream `ContributorImporter.updateContributor`); else a new row;
/// - without one: an ASIN-less row of this name; else the oldest row of this name (a missing
///   ASIN never clears a known one); else a new row.
///
/// Never rewrites a known ASIN: that would either collide with another row of the same
/// name or turn one person into another.
async fn upsert_contributor(
    conn: &mut SqliteConnection,
    name: &str,
    asin: Option<&str>,
) -> Result<i64> {
    let asin: Option<String> = asin
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(String::from);

    if let Some(asin) = asin.as_deref() {
        let exact: Option<i64> = sqlx::query_scalar(
            "SELECT contributor_id FROM Contributors WHERE name = ? AND audible_contributor_id = ?",
        )
        .bind(name)
        .bind(asin)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(id) = exact {
            return Ok(id);
        }
        let unnamed: Option<i64> = sqlx::query_scalar(
            "SELECT contributor_id FROM Contributors \
             WHERE name = ? AND audible_contributor_id IS NULL ORDER BY contributor_id LIMIT 1",
        )
        .bind(name)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(id) = unnamed {
            sqlx::query("UPDATE Contributors SET audible_contributor_id = ? WHERE contributor_id = ?")
                .bind(asin)
                .bind(id)
                .execute(&mut *conn)
                .await?;
            return Ok(id);
        }
    } else {
        let any: Option<i64> = sqlx::query_scalar(
            "SELECT contributor_id FROM Contributors WHERE name = ? \
             ORDER BY audible_contributor_id IS NOT NULL, contributor_id LIMIT 1",
        )
        .bind(name)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(id) = any {
            return Ok(id);
        }
    }

    let result = sqlx::query("INSERT INTO Contributors (name, audible_contributor_id) VALUES (?, ?)")
        .bind(name)
        .bind(asin)
        .execute(&mut *conn)
        .await?;
    Ok(result.last_insert_rowid())
}

/// Upsert series, refreshing its name when the store gives one.
async fn upsert_series(
    conn: &mut SqliteConnection,
    series_id: &str,
    name: Option<&str>,
) -> Result<i64> {
    let existing: Option<(i64,)> =
        sqlx::query_as("SELECT series_id FROM Series WHERE audible_series_id = ?")
            .bind(series_id)
            .fetch_optional(&mut *conn)
            .await?;

    match existing {
        Some((id,)) => {
            if let Some(name) = name {
                sqlx::query("UPDATE Series SET name = ? WHERE series_id = ?")
                    .bind(name)
                    .bind(id)
                    .execute(&mut *conn)
                    .await?;
            }
            Ok(id)
        }
        None => {
            let result = sqlx::query("INSERT INTO Series (audible_series_id, name) VALUES (?, ?)")
                .bind(series_id)
                .bind(name)
                .execute(&mut *conn)
                .await?;

            Ok(result.last_insert_rowid())
        }
    }
}

/// Upsert supplement (PDF)
async fn upsert_supplement(
    conn: &mut SqliteConnection,
    book_id: i64,
    url: &str,
) -> Result<SupplementChange> {
    let existing: Option<(i64,)> =
        sqlx::query_as("SELECT supplement_id FROM Supplements WHERE book_id = ?")
            .bind(book_id)
            .fetch_optional(&mut *conn)
            .await?;

    match existing {
        Some((id,)) => {
            sqlx::query("UPDATE Supplements SET url = ? WHERE supplement_id = ?")
                .bind(url)
                .bind(id)
                .execute(&mut *conn)
                .await?;
            Ok(SupplementChange::Kept)
        }
        None => {
            sqlx::query("INSERT INTO Supplements (book_id, url) VALUES (?, ?)")
                .bind(book_id)
                .bind(url)
                .execute(&mut *conn)
                .await?;
            Ok(SupplementChange::Added)
        }
    }
}

/// The child episodes listed in a catalogue product response, highest sort first, each
/// with its relationship sort when it has a plausible one. Season grouping nodes are
/// skipped: Audible returns them as children, but they carry no audio.
fn podcast_children(response: &serde_json::Value, parent_asin: &str) -> Vec<(String, Option<i64>)> {
    let Some(relationships) = response
        .get("product")
        .and_then(|product| product.get("relationships"))
        .and_then(|relationships| relationships.as_array())
    else {
        return Vec::new();
    };

    let mut seen = HashSet::new();
    let mut children: Vec<(String, Option<i64>)> = Vec::new();

    for relationship in relationships {
        let text = |key: &str| relationship.get(key).and_then(|v| v.as_str()).unwrap_or("");
        let relationship_to_product = text("relationship_to_product");
        let relationship_type = text("relationship_type");

        if relationship_type.eq_ignore_ascii_case("season") {
            continue;
        }
        let is_child = relationship_to_product.eq_ignore_ascii_case("child")
            || relationship_type.eq_ignore_ascii_case("episode");
        if !is_child {
            continue;
        }

        let asin = text("asin");
        if asin.is_empty() || asin == parent_asin || !seen.insert(asin.to_string()) {
            continue;
        }

        let sort = relationship.get("sort").and_then(|value| {
            value.as_i64().or_else(|| {
                value
                    .as_str()
                    .and_then(|text| text.trim().parse::<i64>().ok())
            })
        });
        let order = relationship_order(sort, Some(text("sequence")));
        children.push((asin.to_string(), order));
    }

    children.sort_by(|left, right| right.1.unwrap_or(0).cmp(&left.1.unwrap_or(0)));
    children
}

/// The ASINs of the season grouping nodes a catalogue product response lists as children.
fn podcast_seasons(response: &serde_json::Value) -> HashSet<String> {
    response
        .get("product")
        .and_then(|product| product.get("relationships"))
        .and_then(|relationships| relationships.as_array())
        .into_iter()
        .flatten()
        .filter(|relationship| {
            let text = |key: &str| relationship.get(key).and_then(|v| v.as_str()).unwrap_or("");
            text("relationship_type").eq_ignore_ascii_case("season")
                && text("relationship_to_product").eq_ignore_ascii_case("child")
        })
        .filter_map(|relationship| relationship.get("asin")?.as_str())
        .filter(|asin| !asin.is_empty())
        .map(String::from)
        .collect()
}

// ============================================================================
// HELPER FUNCTIONS
// ============================================================================

/// Parse series index from order string
///
/// The first number in a series order string: "1" → 1, "2.5" → 2.5, "Book 3" → 3,
/// "1-6" → 1 (a range sorts by where it starts; gathering every digit made it 16),
/// "-1" (upstream's series-parent marker) → -1. Falls back to 0.0 when there is none.
///
/// Reference: DataLayer/EfClasses/SeriesBook.cs `Index => StringLib.ExtractFirstNumber(Order)`.
fn parse_series_index(order: &str) -> f64 {
    let bytes = order.as_bytes();
    let Some(start) = bytes.iter().position(u8::is_ascii_digit) else {
        return 0.0;
    };
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end + 1 < bytes.len() && bytes[end] == b'.' && bytes[end + 1].is_ascii_digit() {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
    }
    let negative = start > 0
        && bytes[start - 1] == b'-'
        && (start == 1 || bytes[start - 2].is_ascii_whitespace());
    let value = order[start..end].parse::<f64>().unwrap_or(0.0);
    if negative {
        -value
    } else {
        value
    }
}

#[cfg(test)]
mod tests {

    /// Two rows for one name, one with the ASIN and one without (as real data has): the
    /// import must reuse the matching row, never collide with UNIQUE(name, asin).
    #[tokio::test]
    async fn a_contributor_with_a_known_asin_and_an_asinless_twin_imports_cleanly() {
        let db = Database::new_in_memory().await.unwrap();
        let mut conn = db.pool().acquire().await.unwrap();
        sqlx::query("INSERT INTO Contributors (contributor_id, name, audible_contributor_id) VALUES (4, 'Andy Weir', 'B00G0WYW92'), (334, 'Andy Weir', NULL)")
            .execute(&mut *conn)
            .await
            .unwrap();

        assert_eq!(upsert_contributor(&mut conn, "Andy Weir", Some("B00G0WYW92")).await.unwrap(), 4);
        assert_eq!(upsert_contributor(&mut conn, "Andy Weir", None).await.unwrap(), 334);
        // A different person with the same name gets the ASIN-less row, then a new one.
        assert_eq!(upsert_contributor(&mut conn, "Andy Weir", Some("B0OTHER")).await.unwrap(), 334);
        let fresh = upsert_contributor(&mut conn, "Andy Weir", Some("B0THIRD")).await.unwrap();
        assert!(fresh != 4 && fresh != 334);
        let known: Option<String> =
            sqlx::query_scalar("SELECT audible_contributor_id FROM Contributors WHERE contributor_id = 4")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        assert_eq!(known.as_deref(), Some("B00G0WYW92"), "a known ASIN is never rewritten");
    }

    use super::*;

    #[test]
    fn test_parse_series_index() {
        assert_eq!(parse_series_index("1"), 1.0);
        assert_eq!(parse_series_index("2.5"), 2.5);
        assert_eq!(parse_series_index("Book 3"), 3.0);
        assert_eq!(parse_series_index("10"), 10.0);
        assert_eq!(parse_series_index("invalid"), 0.0);
        // A range sorts by its start; gathering every digit used to make "1-6" book 16.
        assert_eq!(parse_series_index("1-6"), 1.0);
        assert_eq!(parse_series_index("2.1.3"), 2.1);
        assert_eq!(parse_series_index("Book 3, part 2"), 3.0);
        assert_eq!(parse_series_index("-1"), -1.0);
    }

    #[test]
    fn take_raw_items_tolerates_a_missing_or_odd_items_field() {
        let mut with_items = serde_json::json!({"items": [{"asin": "A"}, {"asin": "B"}]});
        assert_eq!(AudibleClient::take_raw_items(&mut with_items).len(), 2);

        let mut empty = serde_json::json!({"items": [], "response_groups": "media"});
        assert!(AudibleClient::take_raw_items(&mut empty).is_empty());

        let mut missing = serde_json::json!({"response_groups": "media"});
        assert!(AudibleClient::take_raw_items(&mut missing).is_empty());

        let mut wrong_type = serde_json::json!({"items": "nope"});
        assert!(AudibleClient::take_raw_items(&mut wrong_type).is_empty());
    }

    #[test]
    fn items_survive_the_shapes_real_accounts_actually_return() {
        // Each of these cost a book (and, before per-item parsing, a whole page) because
        // the field was required. All are shapes Audible has really returned:
        // Libation had to relax the same validations for actual users.
        let cases = [
            // no purchase_date at all
            serde_json::json!({"asin": "A1", "title": "No date"}),
            // beginning-of-time purchase_date (Libation #1378)
            serde_json::json!({"asin": "A2", "title": "Epoch", "purchase_date": "0001-01-01T00:00:00Z"}),
            // a contributor with no name
            serde_json::json!({"asin": "A3", "title": "Nameless author",
                "purchase_date": "2024-01-01T00:00:00Z", "authors": [{"asin": "B1"}]}),
            // a series with no asin
            serde_json::json!({"asin": "A4", "title": "Series without id",
                "purchase_date": "2024-01-01T00:00:00Z", "series": [{"title": "Some series"}]}),
            // a relationship with no asin
            serde_json::json!({"asin": "A5", "title": "Odd relationship",
                "purchase_date": "2024-01-01T00:00:00Z",
                "relationships": [{"relationship_to_product": "child"}]}),
        ];

        for case in cases {
            let asin = case["asin"].as_str().unwrap().to_string();
            let item: LibraryItem = serde_json::from_value(case)
                .unwrap_or_else(|e| panic!("{asin} should still import: {e}"));
            assert_eq!(item.asin, asin);
        }
    }

    #[test]
    fn one_unparseable_item_does_not_cost_its_neighbours() {
        // A page used to be deserialized as a unit, so a single unreadable item took the
        // whole page — and, because an empty/failed page ends pagination, everything
        // after it too. (An unparseable date is the bad item here; a *missing* one is
        // tolerated, see items_survive_the_shapes_real_accounts_actually_return.)
        let mut page = serde_json::json!({"items": [
            {"asin": "GOOD1", "title": "First", "purchase_date": "2024-01-01T00:00:00Z"},
            {"asin": "BAD", "title": "Unreadable date", "purchase_date": "not-a-date"},
            {"asin": "GOOD2", "title": "Second", "purchase_date": "2024-02-01T00:00:00Z"}
        ]});

        let raw_items = AudibleClient::take_raw_items(&mut page);
        assert_eq!(raw_items.len(), 3);

        let mut parsed = Vec::new();
        let mut failed = Vec::new();
        for raw_item in raw_items {
            let asin = raw_item
                .get("asin")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            match serde_json::from_value::<LibraryItem>(raw_item) {
                Ok(item) => parsed.push(item),
                Err(_) => failed.push(asin),
            }
        }

        assert_eq!(parsed.len(), 2);
        assert_eq!(failed, vec!["BAD".to_string()]);
        assert_eq!(parsed[0].asin, "GOOD1");
        assert_eq!(parsed[1].asin, "GOOD2");
    }

    #[test]
    fn test_library_options_default() {
        let options = LibraryOptions::default();
        // Large pages on purpose: fewer requests per sync means fewer chances for a
        // transient failure to truncate the library. Audible allows up to 1000.
        assert_eq!(options.number_of_results_per_page, 250);
        assert!(options.number_of_results_per_page <= 1000);
        assert_eq!(options.page_number, 1);
        assert!(options.response_groups.contains("media"));
        assert!(options
            .response_groups
            .split(',')
            .any(|g| g == "product_attrs"));
        assert!(options.response_groups.contains("contributors"));
    }

    #[test]
    fn test_library_item_null_plans() {
        // API may return "plans": null — must not fail deserialization
        let json = r#"{
            "asin": "B001TEST",
            "title": "Test Book",
            "purchase_date": "2024-01-01T00:00:00Z",
            "plans": null
        }"#;
        let item: LibraryItem = serde_json::from_str(json).unwrap();
        assert_eq!(item.asin, "B001TEST");
        assert!(item.plans.is_none());
    }

    #[test]
    fn test_library_item_missing_plans() {
        // plans field missing entirely should also work
        let json = r#"{
            "asin": "B002TEST",
            "title": "Test Book 2",
            "purchase_date": "2024-01-01T00:00:00Z"
        }"#;
        let item: LibraryItem = serde_json::from_str(json).unwrap();
        assert_eq!(item.asin, "B002TEST");
        assert!(item.plans.is_none());
    }

    #[test]
    fn test_library_item_nullable_collections() {
        let json = r#"{
            "items": [{
                "asin": "B08KBQQD15",
                "title": "Nullable Collections",
                "purchase_date": "2024-01-01T00:00:00Z",
                "available_codecs": null,
                "asset_details": null,
                "authors": null,
                "narrators": null,
                "category_ladders": null,
                "product_images": null
            }]
        }"#;

        let response: LibraryResponse = serde_json::from_str(json).unwrap();
        let item = &response.items[0];
        assert_eq!(item.asin, "B08KBQQD15");
        assert!(item.available_codecs.is_empty());
        assert!(item.asset_details.is_empty());
        assert!(item.authors.is_empty());
        assert!(item.narrators.is_empty());
        assert!(item.category_ladders.is_empty());
        assert!(item.product_images.is_empty());
    }

    #[test]
    fn test_library_item_with_plans() {
        let json = r#"{
            "asin": "B003TEST",
            "title": "Test Book 3",
            "purchase_date": "2024-01-01T00:00:00Z",
            "plans": [{"plan_name": "Premium Plus"}]
        }"#;
        let item: LibraryItem = serde_json::from_str(json).unwrap();
        assert!(item.plans.is_some());
        assert_eq!(item.plans.unwrap().len(), 1);
    }

    // ------------------------------------------------------------------ item reading

    #[test]
    fn contributors_drop_null_entries_and_blank_names() {
        let item: LibraryItem = serde_json::from_value(serde_json::json!({
            "asin": "A1", "title": "T",
            "authors": [null, {"name": "  "}, {"name": "Real Author", "asin": "B1"}, {"asin": "B2"}],
            "narrators": null
        }))
        .unwrap();
        assert_eq!(item.authors.len(), 1);
        assert_eq!(item.authors[0].name, "Real Author");
        assert!(item.narrators.is_empty());
    }

    #[test]
    fn a_missing_or_blank_title_gets_upstreams_placeholder() {
        let missing: LibraryItem =
            serde_json::from_value(serde_json::json!({"asin": "A1"})).unwrap();
        let blank: LibraryItem =
            serde_json::from_value(serde_json::json!({"asin": "A2", "title": " "})).unwrap();
        assert_eq!(missing.title, "[blank title]");
        assert_eq!(blank.title, "[blank title]");
    }

    #[test]
    fn copyright_is_kept_only_when_it_is_a_string() {
        let read = |value: serde_json::Value| -> Option<String> {
            serde_json::from_value::<LibraryItem>(
                serde_json::json!({"asin": "A", "title": "T", "copyright": value}),
            )
            .unwrap()
            .copyright
        };
        assert_eq!(
            read(serde_json::json!(" ©2024 A (P)2025 B ")),
            Some("©2024 A (P)2025 B".into())
        );
        assert_eq!(read(serde_json::json!(null)), None);
        assert_eq!(read(serde_json::json!("  ")), None);
        assert_eq!(read(serde_json::json!({"text": "x"})), None);
    }

    #[test]
    fn a_books_series_position_is_not_an_episode_number() {
        let item: LibraryItem = serde_json::from_value(serde_json::json!({
            "asin": "B1", "title": "The Green Mile", "purchase_date": "2020-01-01T00:00:00Z",
            "relationships": [{"asin": "S1", "relationship_to_product": "parent",
                               "relationship_type": "series", "sort": "2", "sequence": "2"}]
        }))
        .unwrap();
        assert_eq!(item.usable_episode_number(), None);
    }

    #[test]
    fn sentinel_episode_numbers_fall_back_to_the_parent_relationship() {
        let item: LibraryItem = serde_json::from_value(serde_json::json!({
            "asin": "E1", "title": "Episode", "episode_number": 2147483647_i64,
            "relationships": [{"asin": "P1", "relationship_to_product": "parent", "relationship_type": "episode", "sort": "42"}]
        }))
        .unwrap();
        assert_eq!(item.usable_episode_number(), Some(42));

        let timestamp: LibraryItem = serde_json::from_value(serde_json::json!({
            "asin": "E2", "title": "Episode", "episode_number": 1_700_000_000_000_i64
        }))
        .unwrap();
        assert_eq!(
            timestamp.usable_episode_number(),
            None,
            "too big for i32 must not fail the item"
        );

        let negative: LibraryItem = serde_json::from_value(serde_json::json!({
            "asin": "E3", "title": "Episode", "episode_number": -3,
            "relationships": [{"asin": "P1", "relationship_to_product": "parent", "relationship_type": "episode", "sequence": "1-6"}]
        }))
        .unwrap();
        assert_eq!(
            negative.usable_episode_number(),
            None,
            "a range can't be an integer episode number"
        );

        let fine: LibraryItem = serde_json::from_value(serde_json::json!({
            "asin": "E4", "title": "Episode", "episode_number": 7
        }))
        .unwrap();
        assert_eq!(fine.usable_episode_number(), Some(7));
    }

    #[test]
    fn catalog_episodes_fall_back_to_the_parents_sort_then_their_own() {
        let product: crate::api::content::CatalogProduct =
            serde_json::from_value(serde_json::json!({
                "asin": "E1", "title": "Episode", "episode_number": 2147483647_i64,
                "relationships": [{"asin": "P1", "relationship_to_product": "parent", "relationship_type": "episode", "sort": 9}],
                "series": [{"asin": "P1", "title": "Pod", "sequence": "8"}]
            }))
            .unwrap();
        assert_eq!(catalog_episode_number(&product, "P1", Some(12)), Some(12));
        assert_eq!(catalog_episode_number(&product, "P1", None), Some(9));
        assert_eq!(catalog_episode_number(&product, "OTHER", None), None);
    }

    #[test]
    fn included_until_follows_upstreams_rule() {
        let now = "2026-06-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let item = |plans: serde_json::Value| -> LibraryItem {
            serde_json::from_value(serde_json::json!({"asin": "A", "title": "T", "plans": plans}))
                .unwrap()
        };

        let plus = item(serde_json::json!([
            {"plan_name": "SpecialBenefit", "end_date": "2026-07-01T00:00:00Z"},
            {"plan_name": "US Minerva", "end_date": "2026-08-01T00:00:00.000Z"}
        ]));
        assert_eq!(
            plus.included_until(now),
            Some("2026-08-01T00:00:00Z".parse().unwrap())
        );

        // "Never" sentinels, past dates and owned titles have no end.
        let never = item(
            serde_json::json!([{"plan_name": "Free Tier", "end_date": "2099-12-31T00:00:00Z"}]),
        );
        let past = item(
            serde_json::json!([{"plan_name": "Audible-AYCL", "end_date": "2026-01-01T00:00:00Z"}]),
        );
        let odd = item(serde_json::json!([{"plan_name": "US Minerva", "end_date": "soon"}]));
        assert_eq!(never.included_until(now), None);
        assert_eq!(past.included_until(now), None);
        assert_eq!(
            odd.included_until(now),
            None,
            "an unreadable date must not fail the item"
        );
        assert_eq!(item(serde_json::json!(null)).included_until(now), None);
    }

    #[test]
    fn podcast_children_skip_seasons_and_keep_plausible_sorts() {
        let response = serde_json::json!({"product": {"relationships": [
            {"asin": "S1", "relationship_to_product": "child", "relationship_type": "season"},
            {"asin": "E1", "relationship_to_product": "child", "relationship_type": "episode", "sort": "1"},
            {"asin": "E2", "relationship_to_product": "child", "relationship_type": "episode", "sort": 2},
            {"asin": "E3", "relationship_to_product": "child", "relationship_type": "episode", "sort": 2147483647_i64},
            {"asin": "E1", "relationship_to_product": "child", "relationship_type": "episode", "sort": "1"},
            {"asin": "P", "relationship_to_product": "child", "relationship_type": "episode"}
        ]}});
        assert_eq!(
            podcast_children(&response, "P"),
            vec![
                ("E2".to_string(), Some(2)),
                ("E1".to_string(), Some(1)),
                ("E3".to_string(), None)
            ]
        );
        assert_eq!(podcast_seasons(&response), HashSet::from(["S1".to_string()]));
    }

    #[test]
    fn a_null_name_or_id_drops_the_entry_not_the_item() {
        let item: LibraryItem = serde_json::from_value(serde_json::json!({
            "asin": "B1", "title": "Book",
            "authors": [{"name": null, "asin": "X"}, {"name": "Real Author"}],
            "narrators": [{"name": null}],
            "series": [{"asin": null, "title": "No id", "sequence": "1"}],
            "relationships": [{"asin": null, "relationship_to_product": "child"}]
        }))
        .expect("a null name or id must not fail the item");
        assert_eq!(item.authors.len(), 1);
        assert_eq!(item.authors[0].name, "Real Author");
        assert!(item.narrators.is_empty());
        assert_eq!(item.series.as_ref().unwrap()[0].series_id, "");
        assert_eq!(item.relationships.as_ref().unwrap()[0].asin, "");
    }

    // ------------------------------------------------------------------ importing

    fn client() -> AudibleClient {
        AudibleClient::new(Account::new("acct".to_string()).unwrap()).unwrap()
    }

    fn items(values: serde_json::Value) -> Vec<LibraryItem> {
        serde_json::from_value(values).unwrap()
    }

    async fn book_row(
        db: &Database,
        asin: &str,
    ) -> (String, Option<String>, Option<i64>, Option<String>) {
        sqlx::query_as(
            "SELECT description, copyright, episode_number, pdf_url FROM Books WHERE audible_product_id = ?",
        )
        .bind(asin)
        .fetch_one(db.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn import_flattens_html_stores_copyright_and_plan_end() {
        let db = Database::new_in_memory().await.unwrap();
        let page = items(serde_json::json!([{
            "asin": "B1", "title": "Book", "purchase_date": "2024-01-01T00:00:00Z",
            "publisher_summary": "<p><b>Gripping.</b></p><p>Fish &amp; chips.</p>",
            "copyright": "©2024 Someone (P)2025 Pub",
            "episode_number": 2147483647_i64,
            "authors": [{"name": "Ann Author"}, {"name": ""}, null],
            "publisher_name": " ",
            "plans": [{"plan_name": "US Minerva", "end_date": "2999-01-01T00:00:00Z"}]
        }]));

        let outcome = client().import_items(&db, &page, "acct").await.unwrap();
        assert_eq!(
            (outcome.new_count, outcome.failures.len()),
            (1, 0),
            "{:?}",
            outcome.failures
        );

        let (description, copyright, episode_number, _) = book_row(&db, "B1").await;
        assert_eq!(description, "Gripping.\nFish & chips.");
        assert_eq!(copyright.as_deref(), Some("©2024 Someone (P)2025 Pub"));
        assert_eq!(
            episode_number, None,
            "the sentinel is not an episode number"
        );

        let linked: Vec<(String, i32)> = sqlx::query_as(
            "SELECT c.name, bc.role FROM BookContributors bc \
             JOIN Contributors c ON c.contributor_id = bc.contributor_id ORDER BY bc.role",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(
            linked,
            vec![
                ("Ann Author".to_string(), Role::Author as i32),
                ("Ann Author".to_string(), Role::Narrator as i32)
            ],
            "no blank author or publisher is linked; the author narrates"
        );

        let (included_until, last_seen): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT included_until, last_seen_at FROM BookAccounts WHERE account = 'acct'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert!(included_until.unwrap().starts_with("2999-01-01"));
        assert!(
            last_seen.is_some(),
            "every imported book is stamped as seen"
        );
    }

    #[tokio::test]
    async fn a_resync_rewrites_stored_html_and_keeps_what_the_response_omits() {
        let db = Database::new_in_memory().await.unwrap();
        let first = items(serde_json::json!([{
            "asin": "B1", "title": "Book", "pdf_url": "https://example.com/a.pdf",
            "copyright": "©2020 X", "language": "english", "release_date": "2020-01-01"
        }]));
        client().import_items(&db, &first, "acct").await.unwrap();
        // What a pre-flattening import left behind.
        sqlx::query("UPDATE Books SET description = '<p>Old <i>HTML</i></p>'")
            .execute(db.pool())
            .await
            .unwrap();

        let second = items(serde_json::json!([{
            "asin": "B1", "title": "Book", "publisher_summary": "<p>New <i>text</i></p>",
            "plans": [{"plan_name": "US Minerva", "end_date": "2999-01-01T00:00:00Z"}]
        }]));
        client().import_items(&db, &second, "acct").await.unwrap();

        let (description, copyright, _, pdf_url) = book_row(&db, "B1").await;
        assert_eq!(description, "New text");
        assert_eq!(
            copyright.as_deref(),
            Some("©2020 X"),
            "an omitted copyright is kept"
        );
        assert_eq!(
            pdf_url.as_deref(),
            Some("https://example.com/a.pdf"),
            "an omitted pdf_url is kept"
        );
        let (language, date): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT language, date_published FROM Books")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(language.as_deref(), Some("English"), "stored as upstream does");
        assert!(date.is_some());

        // Bought outright later: the end date goes away on the next scan.
        client()
            .import_items(
                &db,
                &items(serde_json::json!([{"asin": "B1", "title": "Book"}])),
                "acct",
            )
            .await
            .unwrap();
        let included_until: Option<String> =
            sqlx::query_scalar("SELECT included_until FROM BookAccounts")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(included_until, None);
    }

    #[tokio::test]
    async fn a_supplement_goes_only_when_audible_says_it_is_unavailable() {
        let db = Database::new_in_memory().await.unwrap();
        let with_pdf = items(
            serde_json::json!([{"asin": "B1", "title": "Book", "pdf_url": "https://e/a.pdf"}]),
        );
        client().import_items(&db, &with_pdf, "acct").await.unwrap();

        let supplements = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM Supplements")
                .fetch_one(db.pool())
                .await
                .unwrap()
        };
        assert_eq!(supplements().await, 1);

        client()
            .import_items(
                &db,
                &items(serde_json::json!([{"asin": "B1", "title": "Book"}])),
                "acct",
            )
            .await
            .unwrap();
        assert_eq!(supplements().await, 1, "silence is not a removal");

        let gone = items(
            serde_json::json!([{"asin": "B1", "title": "Book", "is_pdf_url_available": false}]),
        );
        client().import_items(&db, &gone, "acct").await.unwrap();
        assert_eq!(supplements().await, 0);
        assert_eq!(book_row(&db, "B1").await.3, None);
    }

    #[tokio::test]
    async fn a_renamed_category_updates_the_stored_ladder() {
        let db = Database::new_in_memory().await.unwrap();
        let ladder = |name: &str| {
            items(
                serde_json::json!([{"asin": "B1", "title": "Book", "category_ladders": [
                    {"ladder": [{"id": "1", "name": "Fiction"}, {"id": "2", "name": name}]}
                ]}]),
            )
        };
        client()
            .import_items(&db, &ladder("Sci-Fi"), "acct")
            .await
            .unwrap();
        client()
            .import_items(&db, &ladder("Science Fiction"), "acct")
            .await
            .unwrap();

        let ladders: Vec<String> = sqlx::query_scalar("SELECT ladder FROM CategoryLadders")
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(
            ladders,
            vec![r#"["Fiction","Science Fiction"]"#.to_string()]
        );
    }

    #[tokio::test]
    async fn the_page_import_commits_every_book() {
        let db = Database::new_in_memory().await.unwrap();
        let page: Vec<LibraryItem> = (0..20)
            .map(|i| {
                serde_json::from_value(serde_json::json!({
                    "asin": format!("B{i:03}"), "title": format!("Book {i}"),
                    "authors": [{"name": "Shared Author"}], "narrators": [{"name": "Shared Author"}],
                    "series": [{"asin": "S1", "title": "Saga", "sequence": i.to_string()}, {"title": "no id"}]
                }))
                .unwrap()
            })
            .collect();
        let outcome = client().import_items(&db, &page, "acct").await.unwrap();
        assert_eq!(outcome.new_count, 20);
        assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);

        let (books, links, series): (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM Books), (SELECT COUNT(*) FROM BookAccounts), (SELECT COUNT(*) FROM Series)",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            (books, links, series),
            (20, 20, 1),
            "a series without an id is skipped"
        );

        let again = client().import_items(&db, &page, "acct").await.unwrap();
        assert_eq!((again.new_count, again.updated_count), (0, 20));
    }

    // ------------------------------------------------------------------ absent marking

    async fn insert_book(
        db: &Database,
        asin: &str,
        content_type: i32,
        origin: Option<&str>,
        length: i32,
    ) -> i64 {
        sqlx::query(
            "INSERT INTO Books (audible_product_id, title, description, length_in_minutes, content_type, locale, origin_asin) \
             VALUES (?, ?, '', ?, ?, 'us', ?)",
        )
        .bind(asin)
        .bind(asin)
        .bind(length)
        .bind(content_type)
        .bind(origin)
        .execute(db.pool())
        .await
        .unwrap()
        .last_insert_rowid()
    }

    async fn link(db: &Database, book_id: i64, account: &str, seen_by_sync: Option<i64>) {
        sqlx::query("INSERT INTO BookAccounts (book_id, account, last_seen_sync) VALUES (?, ?, ?)")
            .bind(book_id)
            .bind(account)
            .bind(seen_by_sync)
            .execute(db.pool())
            .await
            .unwrap();
    }

    async fn absent(db: &Database, asin: &str, account: &str) -> bool {
        sqlx::query_scalar(
            "SELECT ba.absent_from_last_scan FROM BookAccounts ba JOIN Books b ON b.book_id = ba.book_id \
             WHERE b.audible_product_id = ? AND ba.account = ?",
        )
        .bind(asin)
        .bind(account)
        .fetch_one(db.pool())
        .await
        .unwrap()
    }

    fn complete_report(generation: i64) -> crate::storage::queries::PagedSyncReport {
        crate::storage::queries::PagedSyncReport {
            generation,
            reached_end: true,
            pages_skipped: 0,
            items_failed: 0,
            items_seen: 3,
        }
    }

    #[tokio::test]
    async fn a_complete_paged_sync_marks_only_what_it_did_not_see() {
        use crate::storage::queries::{begin_paged_sync, mark_absent_after_paged_sync, PagedSyncReport};
        let db = Database::new_in_memory().await.unwrap();
        assert_eq!(begin_paged_sync(db.pool(), "acct").await.unwrap(), 1);
        let generation = begin_paged_sync(db.pool(), "acct").await.unwrap();
        assert_eq!(generation, 2, "each sync gets the next generation");

        let seen = insert_book(&db, "SEEN", 1, None, 60).await;
        let gone = insert_book(&db, "GONE", 1, None, 60).await;
        let never = insert_book(&db, "NEVER_STAMPED", 1, None, 60).await;
        let parent = insert_book(&db, "POD", 3, None, 0).await;
        let episode = insert_book(&db, "EP", 2, Some("POD"), 30).await;
        let other = insert_book(&db, "OTHER_ACCOUNT", 1, None, 60).await;
        link(&db, seen, "acct", Some(generation)).await;
        link(&db, gone, "acct", Some(generation - 1)).await;
        link(&db, never, "acct", None).await;
        link(&db, parent, "acct", Some(generation)).await;
        link(&db, episode, "acct", Some(generation - 1)).await;
        link(&db, other, "someone-else", None).await;

        // Each guard refuses on its own.
        for (report, why) in [
            (PagedSyncReport { reached_end: false, ..complete_report(generation) }, "end"),
            (PagedSyncReport { pages_skipped: 1, ..complete_report(generation) }, "skipped"),
            (PagedSyncReport { items_failed: 2, ..complete_report(generation) }, "item"),
            (PagedSyncReport { items_seen: 0, ..complete_report(generation) }, "no items"),
            (complete_report(0), "no generation"),
            (complete_report(generation + 1), "a generation never begun"),
        ] {
            let result = mark_absent_after_paged_sync(db.pool(), "acct", &report)
                .await
                .unwrap();
            assert_eq!(result.marked, 0, "{why}");
            assert!(result.skipped.is_some(), "{why}");
        }
        let unstamped = mark_absent_after_paged_sync(db.pool(), "someone-else", &complete_report(1))
            .await
            .unwrap();
        assert!(unstamped.skipped.is_some(), "an account that never began a sync");
        assert!(
            !absent(&db, "GONE", "acct").await,
            "a refused run marks nothing"
        );

        // A sync begun later for the same account doesn't invalidate this one: what it
        // stamps is newer, so still counts as seen.
        let later = begin_paged_sync(db.pool(), "acct").await.unwrap();
        sqlx::query("UPDATE BookAccounts SET last_seen_sync = ? WHERE book_id = ?")
            .bind(later)
            .bind(seen)
            .execute(db.pool())
            .await
            .unwrap();

        let result = mark_absent_after_paged_sync(db.pool(), "acct", &complete_report(generation))
            .await
            .unwrap();
        assert_eq!(
            result,
            crate::storage::queries::AbsentMarking {
                marked: 2,
                skipped: None
            }
        );
        assert!(absent(&db, "GONE", "acct").await);
        assert!(absent(&db, "NEVER_STAMPED", "acct").await);
        assert!(!absent(&db, "SEEN", "acct").await);
        assert!(!absent(&db, "POD", "acct").await);
        assert!(
            !absent(&db, "EP", "acct").await,
            "an episode of a seen podcast counts as seen"
        );
        assert!(
            !absent(&db, "OTHER_ACCOUNT", "someone-else").await,
            "other accounts are untouched"
        );

        // Run again: the same books stay absent, and none is counted twice.
        let again = mark_absent_after_paged_sync(db.pool(), "acct", &complete_report(generation))
            .await
            .unwrap();
        assert_eq!(again.marked, 0, "only newly flagged books are counted");
        assert!(absent(&db, "GONE", "acct").await);
    }

    #[tokio::test]
    async fn every_sync_path_stamps_the_current_generation() {
        use crate::storage::queries::{begin_paged_sync, link_book_account};
        let db = Database::new_in_memory().await.unwrap();
        let store_book = insert_book(&db, "STORE", 1, None, 60).await;
        let generation = begin_paged_sync(db.pool(), "acct").await.unwrap();

        client()
            .import_items(
                &db,
                &items(serde_json::json!([{"asin": "B1", "title": "Book", "content_type": "Product"}])),
                "acct",
            )
            .await
            .unwrap();
        link_book_account(db.pool(), store_book, "acct").await.unwrap();

        let stamps: Vec<Option<i64>> = sqlx::query_scalar(
            "SELECT last_seen_sync FROM BookAccounts WHERE account = 'acct' ORDER BY book_id",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(stamps, vec![Some(generation), Some(generation)]);
    }

    #[tokio::test]
    async fn importing_clears_the_absent_flag_and_restamps() {
        let db = Database::new_in_memory().await.unwrap();
        let id = insert_book(&db, "B1", 1, None, 60).await;
        link(&db, id, "acct", None).await;
        sqlx::query("UPDATE BookAccounts SET absent_from_last_scan = 1")
            .execute(db.pool())
            .await
            .unwrap();
        let generation = crate::storage::queries::begin_paged_sync(db.pool(), "acct")
            .await
            .unwrap();

        client()
            .import_items(
                &db,
                &items(serde_json::json!([{"asin": "B1", "title": "Book", "content_type": "Product"}])),
                "acct",
            )
            .await
            .unwrap();
        assert!(!absent(&db, "B1", "acct").await);
        let (stamp, seen_by): (Option<String>, Option<i64>) =
            sqlx::query_as("SELECT last_seen_at, last_seen_sync FROM BookAccounts")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert!(stamp.is_some());
        assert_eq!(seen_by, Some(generation));
    }

    /// Upstream's `isUnavailable`: a pre-order, an Audible Plus title without a Plus
    /// plan, or an item with no content type is absent for that account, and the first
    /// scan after the condition ends clears it.
    #[tokio::test]
    async fn unavailable_titles_are_absent_until_a_scan_finds_them_usable() {
        let db = Database::new_in_memory().await.unwrap();
        let first = items(serde_json::json!([
            {"asin": "PREORDER", "title": "Soon", "content_type": "Product",
             "issue_date": "2999-01-01", "release_date": "2999-01-01"},
            {"asin": "PLUS_LAPSED", "title": "Plus", "content_type": "Product", "is_ayce": true,
             "plans": [{"plan_name": "AccessViaMusic"}]},
            {"asin": "PLUS_ACTIVE", "title": "Plus", "content_type": "Product", "is_ayce": true,
             "plans": [{"plan_name": "US Minerva"}]},
            {"asin": "NO_TYPE", "title": "Odd"},
            {"asin": "OWNED", "title": "Owned", "content_type": "Product",
             "issue_date": "2001-01-01"}
        ]));
        let outcome = client().import_items(&db, &first, "acct").await.unwrap();
        assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);

        assert!(absent(&db, "PREORDER", "acct").await);
        assert!(absent(&db, "PLUS_LAPSED", "acct").await);
        assert!(absent(&db, "NO_TYPE", "acct").await);
        assert!(!absent(&db, "PLUS_ACTIVE", "acct").await);
        assert!(!absent(&db, "OWNED", "acct").await);

        // Per account: the same Plus title held under an active plan elsewhere.
        client()
            .import_items(
                &db,
                &items(serde_json::json!([{"asin": "PLUS_LAPSED", "title": "Plus",
                    "content_type": "Product", "is_ayce": true,
                    "plans": [{"plan_name": "Audible-AYCL"}]}])),
                "second",
            )
            .await
            .unwrap();
        assert!(!absent(&db, "PLUS_LAPSED", "second").await);
        assert!(absent(&db, "PLUS_LAPSED", "acct").await);

        // Released, and the Plus membership is back: the next scan clears both.
        let later = items(serde_json::json!([
            {"asin": "PREORDER", "title": "Out", "content_type": "Product",
             "issue_date": "2001-01-01"},
            {"asin": "PLUS_LAPSED", "title": "Plus", "content_type": "Product", "is_ayce": true,
             "plans": [{"plan_name": "US Minerva"}]}
        ]));
        client().import_items(&db, &later, "acct").await.unwrap();
        assert!(!absent(&db, "PREORDER", "acct").await);
        assert!(!absent(&db, "PLUS_LAPSED", "acct").await);
    }

    #[test]
    fn a_future_release_date_stands_in_for_a_missing_issue_date() {
        let now = Utc::now();
        let item = |value: serde_json::Value| -> LibraryItem { serde_json::from_value(value).unwrap() };
        assert!(item(serde_json::json!({"asin": "A", "content_type": "Product",
            "release_date": "2999-01-01"}))
        .is_unavailable(now));
        assert!(!item(serde_json::json!({"asin": "A", "content_type": "Product",
            "issue_date": "2000-01-01", "release_date": "2999-01-01"}))
        .is_unavailable(now), "issue_date wins, as upstream reads only it");
    }

    // ------------------------------------------------------------------ podcast pruning

    #[tokio::test]
    async fn pruning_never_deletes_real_or_downloaded_episodes() {
        let db = Database::new_in_memory().await.unwrap();
        let kept: Vec<String> = (5..=12).map(|n| format!("E{n}")).collect();
        let mut rows: Vec<(String, i32)> = [
            ("SEASON", 0),
            ("TRAILER", 0),
            ("LIBERATED_SEASON", 0),
            ("TASKED_SEASON", 0),
            ("KEPT", 30),
            ("DROPPED", 30),
            ("DOWNLOADED", 30),
        ]
        .map(|(asin, length)| (asin.to_string(), length))
        .to_vec();
        rows.extend(kept.iter().map(|asin| (asin.clone(), 30)));
        for (asin, length) in &rows {
            let id = insert_book(&db, asin, 2, Some("POD"), *length).await;
            link(&db, id, "acct", None).await;
        }
        for asin in ["DOWNLOADED", "TASKED_SEASON"] {
            crate::storage::queries::set_book_file_path(db.pool(), asin, "x", "/books/x.m4b")
                .await
                .unwrap();
        }
        // Found by a folder scan: marked downloaded, no task.
        sqlx::query(
            "INSERT INTO UserDefinedItems (book_id, tags, book_status) \
             SELECT book_id, '', 1 FROM Books WHERE audible_product_id = 'LIBERATED_SEASON'",
        )
        .execute(db.pool())
        .await
        .unwrap();

        let mut list = vec!["KEPT".to_string()];
        list.extend(kept);
        let seasons: HashSet<String> = ["SEASON", "LIBERATED_SEASON", "TASKED_SEASON"]
            .map(String::from)
            .into();
        let mut notes = Vec::new();
        client()
            .prune_removed_episodes(&db, "POD", &list, &seasons, "acct", &mut notes)
            .await
            .unwrap();

        let remaining: HashSet<String> =
            sqlx::query_scalar("SELECT audible_product_id FROM Books")
                .fetch_all(db.pool())
                .await
                .unwrap()
                .into_iter()
                .collect();
        assert!(!remaining.contains("SEASON"), "the season node goes");
        assert_eq!(remaining.len(), rows.len() - 1, "nothing else goes: {remaining:?}");

        for asin in ["DROPPED", "DOWNLOADED", "TRAILER", "LIBERATED_SEASON", "TASKED_SEASON"] {
            assert!(absent(&db, asin, "acct").await, "{asin} is only marked absent");
        }
        assert!(!absent(&db, "KEPT", "acct").await);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("DROPPED"));
    }

    #[tokio::test]
    async fn pruning_leaves_a_partial_looking_list_alone() {
        let db = Database::new_in_memory().await.unwrap();
        for asin in ["E1", "E2", "E3", "E4"] {
            let id = insert_book(&db, asin, 2, Some("POD"), 30).await;
            link(&db, id, "acct", None).await;
        }
        let mut notes = Vec::new();
        client()
            .prune_removed_episodes(
                &db,
                "POD",
                &["E1".to_string()],
                &HashSet::new(),
                "acct",
                &mut notes,
            )
            .await
            .unwrap();
        for asin in ["E2", "E3", "E4"] {
            assert!(!absent(&db, asin, "acct").await, "{asin}");
        }
        assert!(notes[0].contains("partial"), "{notes:?}");
    }

    /// A normal page import removes the season rows older versions stored as 0-length
    /// episodes, with the prune's guards: only rows the parent lists as seasons, with no
    /// length, no download task and not marked downloaded. Running it again finds nothing.
    #[tokio::test]
    async fn page_import_removes_old_season_rows_and_nothing_else() {
        let db = Database::new_in_memory().await.unwrap();
        for (asin, origin, length) in [
            ("SEASON", "POD", 0),
            ("TASKED_SEASON", "POD", 0),
            ("LIBERATED_SEASON", "POD", 0),
            ("LONG_SEASON", "POD", 30),
            ("TRAILER", "POD", 0),
            ("OTHER_SEASON", "OTHER", 0),
        ] {
            let id = insert_book(&db, asin, 2, Some(origin), length).await;
            link(&db, id, "acct", None).await;
        }
        crate::storage::queries::set_book_file_path(db.pool(), "TASKED_SEASON", "x", "/books/x.m4b")
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO UserDefinedItems (book_id, tags, book_status) \
             SELECT book_id, '', 1 FROM Books WHERE audible_product_id = 'LIBERATED_SEASON'",
        )
        .execute(db.pool())
        .await
        .unwrap();

        let season = |asin: &str| {
            serde_json::json!({"asin": asin, "relationship_to_product": "child", "relationship_type": "season"})
        };
        // Season children only, so no catalogue request is made.
        let page = items(serde_json::json!([{
            "asin": "POD", "title": "Pod", "purchase_date": "2024-01-01T00:00:00Z",
            "content_delivery_type": "PodcastParent",
            "relationships": [season("SEASON"), season("TASKED_SEASON"),
                season("LIBERATED_SEASON"), season("LONG_SEASON"), season("OTHER_SEASON")]
        }]));

        let outcome = client().import_items(&db, &page, "acct").await.unwrap();
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        assert!(
            outcome.notes.iter().any(|n| n.contains("removed 1 season node(s)") && n.contains("SEASON")),
            "{:?}",
            outcome.notes
        );

        let remaining: HashSet<String> =
            sqlx::query_scalar("SELECT audible_product_id FROM Books")
                .fetch_all(db.pool())
                .await
                .unwrap()
                .into_iter()
                .collect();
        assert!(!remaining.contains("SEASON"), "the old season row goes");
        for asin in ["TASKED_SEASON", "LIBERATED_SEASON", "LONG_SEASON", "TRAILER", "OTHER_SEASON", "POD"] {
            assert!(remaining.contains(asin), "{asin} stays: {remaining:?}");
        }

        let again = client().import_items(&db, &page, "acct").await.unwrap();
        assert!(
            !again.notes.iter().any(|n| n.contains("season node(s)")),
            "idempotent: {:?}",
            again.notes
        );
    }

    // ------------------------------------------------------------------ full sync paging

    /// Serve `respond(path_and_query, nth_request_for_it)` on 127.0.0.1; count requests.
    async fn scripted_api(
        respond: fn(&str, usize) -> String,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<HashMap<String, usize>>>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = std::sync::Arc::new(std::sync::Mutex::new(HashMap::<String, usize>::new()));
        let counter = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    if n == 0 || String::from_utf8_lossy(&buf).contains("\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buf).to_string();
                let target = request.split_whitespace().nth(1).unwrap_or("").to_string();
                let nth = {
                    let mut hits = counter.lock().unwrap();
                    let count = hits.entry(target.clone()).or_insert(0);
                    *count += 1;
                    *count
                };
                let body = respond(&target, nth);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (url, hits)
    }

    fn page_of(target: &str) -> u32 {
        target
            .split(['?', '&'])
            .find_map(|pair| pair.strip_prefix("page="))
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn the_full_sync_confirms_an_empty_page_before_ending() {
        fn respond(target: &str, nth: usize) -> String {
            match (page_of(target), nth) {
                (1, _) => r#"{"items":[{"asin":"A1","title":"One"}]}"#.into(),
                // A transient empty answer, then the real page.
                (2, 1) => r#"{"items":[]}"#.into(),
                (2, _) => r#"{"items":[{"asin":"A2","title":"Two"}]}"#.into(),
                _ => r#"{"items":[]}"#.into(),
            }
        }
        let (url, hits) = scripted_api(respond).await;
        let mut client = client().with_base_url(&url);

        let (items, total) = client
            .fetch_all_library_items(LibraryOptions::default())
            .await
            .unwrap();
        assert_eq!(
            items.iter().map(|i| i.asin.as_str()).collect::<Vec<_>>(),
            ["A1", "A2"]
        );
        assert_eq!(total, 2);

        let hits = hits.lock().unwrap();
        let requests_for = |page: u32| -> usize {
            hits.iter()
                .filter(|(t, _)| page_of(t) == page)
                .map(|(_, n)| *n)
                .sum()
        };
        assert_eq!(requests_for(2), 2, "the empty page 2 was asked again");
        assert_eq!(requests_for(3), 2, "the real end was confirmed too");
    }

    // ------------------------------------------------------------------ library listing

    #[tokio::test]
    async fn synced_audio_versions_keep_distinct_encodings_and_skip_non_audio_assets() {
        let db = Database::new_in_memory().await.unwrap();
        let page = items(serde_json::json!([{
            "asin": "B1", "title": "First",
            "available_codecs": [
                {"name": "aax_44_64", "enhanced_codec": "LC_64_44100_stereo"},
                null, {"name": 123}, {}, {"name": " "},
                {"name": "aax_44_128", "enhanced_codec": "LC_128_44100_stereo"},
                {"name": "other", "enhanced_codec": "future_codec"}
            ],
            "asset_details": [
                {"name": "audio-discovery"}, {"name": "AI_SSF_RECAP"},
                null, {"name": "Dolby", "is_spatial": true, "format": {}}
            ]
        }]));
        client().import_items(&db, &page, "acct").await.unwrap();
        let saved = get_book_audio_versions(&db, "B1", false).await.unwrap();
        let json = serde_json::to_value(saved).unwrap();
        assert_eq!(json["available_codecs"].as_array().unwrap().len(), 3);
        assert_eq!(
            json["available_codecs"][1]["enhanced_codec"],
            "LC_128_44100_stereo"
        );
        assert_eq!(json["available_codecs"][2]["name"], "other");
        assert_eq!(json["audio_assets"].as_array().unwrap().len(), 1);
        assert_eq!(json["audio_assets"][0]["name"], "Dolby");
        assert_eq!(json["is_spatial"], true);

        // Empty and unusable results are not evidence that the saved encodings went away.
        let sparse = items(serde_json::json!([{
            "asin": "B1", "available_codecs": [null, {}, {"name": " "}]
        }]));
        client().import_items(&db, &sparse, "acct").await.unwrap();
        let saved = book_audio_versions(db.pool(), "B1").await.unwrap();
        assert_eq!(saved.available_codecs.unwrap().len(), 3);

        let update = items(serde_json::json!([{
            "asin": "B1", "available_codecs": [{"name": "aax"}]
        }]));
        client().import_items(&db, &update, "acct").await.unwrap();
        let saved = book_audio_versions(db.pool(), "B1").await.unwrap();
        assert_eq!(saved.available_codecs.unwrap().len(), 1);
        assert_eq!(
            saved.audio_assets.unwrap()[0].name.as_deref(),
            Some("Dolby")
        );
        assert!(saved.is_spatial);
    }

    #[tokio::test]
    async fn checking_audio_versions_only_updates_the_requested_books_formats() {
        let db = Database::new_in_memory().await.unwrap();
        let page = items(serde_json::json!([{"asin": "B1", "title": "Library title"}]));
        client().import_items(&db, &page, "acct").await.unwrap();
        let (url, seen) = test_support::serve(|_| {
            test_support::json(
                200,
                r#"{"product":{
                "asin":"B1","title":"Catalogue title",
                "available_codecs":[{"name":"aax","format":"Enhanced"}],
                "asset_details":[{"name":"Dolby","is_spatial":true}]
            }}"#,
            )
        })
        .await;
        let refreshed = refresh_audio_versions(&client().with_base_url(&url), &db, "B1")
            .await
            .unwrap();
        assert!(refreshed.is_spatial);
        let saved = get_book_audio_versions(&db, "B1", false).await.unwrap();
        assert_eq!(
            saved.available_codecs.unwrap()[0].name.as_deref(),
            Some("aax")
        );
        let book = crate::storage::queries::find_book_by_asin(db.pool(), "B1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(book.title, "Library title");
        assert!(book.is_spatial);
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            test_support::path(&requests[0]),
            "/1.0/catalog/products/B1?response_groups=product_attrs"
        );
    }

    #[tokio::test]
    async fn checking_the_wrong_product_cannot_replace_saved_audio_versions() {
        let db = Database::new_in_memory().await.unwrap();
        let page = items(serde_json::json!([{
            "asin": "B1", "available_codecs": [{"name": "original"}]
        }]));
        client().import_items(&db, &page, "acct").await.unwrap();
        let (url, _) = test_support::serve(|_| {
            test_support::json(
                200,
                r#"{"product":{"asin":"B2","available_codecs":[{"name":"other"}]}}"#,
            )
        })
        .await;
        let result = refresh_audio_versions(&client().with_base_url(&url), &db, "B1").await;
        assert!(result.is_err());
        let saved = book_audio_versions(db.pool(), "B1").await.unwrap();
        assert_eq!(
            saved.available_codecs.unwrap()[0].name.as_deref(),
            Some("original")
        );
    }

    #[tokio::test]
    async fn spatial_filter_checks_all_assets_before_counting_and_paging() {
        use crate::storage::queries::{
            count_books_with_filters, list_books_with_filters, BookQueryParams,
        };

        let db = Database::new_in_memory().await.unwrap();
        let page = items(serde_json::json!([
            {"asin": "A", "title": "Alpha", "asset_details": [{"is_spatial": false}]},
            {"asin": "B", "title": "Bravo", "asset_details": [
                {"is_spatial": false}, {"is_spatial": true}
            ]},
            {"asin": "C", "title": "Charlie", "asset_details": null},
            {"asin": "D", "title": "Delta", "asset_details": [{"is_spatial": true}]}
        ]));
        client().import_items(&db, &page, "acct").await.unwrap();

        let mut params = BookQueryParams::with_defaults();
        params.limit = 1;
        assert_eq!(
            count_books_with_filters(db.pool(), &params).await.unwrap(),
            4
        );

        params.spatial_only = true;
        assert_eq!(
            count_books_with_filters(db.pool(), &params).await.unwrap(),
            2
        );
        for (offset, asin) in [(0, "B"), (1, "D")] {
            params.offset = offset;
            let books = list_books_with_filters(db.pool(), &params).await.unwrap();
            assert_eq!(books.len(), 1);
            assert_eq!(books[0].audible_product_id, asin);
            assert!(books[0].is_spatial);
        }

        params.offset = 0;
        params.search_query = Some("l".into()); // Alpha, Charlie and Delta
        params.accounts = vec!["acct".into()];
        assert_eq!(
            count_books_with_filters(db.pool(), &params).await.unwrap(),
            1
        );
        let books = list_books_with_filters(db.pool(), &params).await.unwrap();
        assert_eq!(books[0].audible_product_id, "D");
    }

    #[tokio::test]
    async fn spatial_availability_survives_partial_sync_and_tracks_explicit_changes() {
        use crate::storage::queries::{list_books_with_filters, BookQueryParams};

        let db = Database::new_in_memory().await.unwrap();
        let params = BookQueryParams {
            spatial_only: true,
            limit: 10,
            ..BookQueryParams::with_defaults()
        };
        for (assets, expected) in [
            (serde_json::json!([{"is_spatial": true}]), 1),
            (serde_json::json!(null), 1),
            (serde_json::json!([{}]), 1),
            (serde_json::json!([{"is_spatial": false}]), 0),
            (serde_json::json!([{"is_spatial": true}]), 1),
        ] {
            let page = items(serde_json::json!([
                {"asin": "B", "title": "Bravo", "asset_details": assets}
            ]));
            client().import_items(&db, &page, "acct").await.unwrap();
            let books = list_books_with_filters(db.pool(), &params).await.unwrap();
            assert_eq!(books.len(), expected, "asset_details: {assets}");
        }
    }

    #[tokio::test]
    async fn orphaned_episodes_are_listed_and_every_book_keeps_its_publisher() {
        use crate::storage::queries::{list_books_with_filters, BookQueryParams};
        let db = Database::new_in_memory().await.unwrap();
        let page = items(serde_json::json!([
            {"asin": "B1", "title": "First", "publisher_name": "Pub One"},
            {"asin": "B2", "title": "Second", "publisher_name": "Pub Two"}
        ]));
        client().import_items(&db, &page, "acct").await.unwrap();
        insert_book(&db, "POD", 3, None, 0).await;
        insert_book(&db, "CHILD", 2, Some("POD"), 30).await;
        insert_book(&db, "ORPHAN", 2, Some("MISSING_PARENT"), 30).await;

        let mut params = BookQueryParams::with_defaults();
        params.limit = 100;
        let books = list_books_with_filters(db.pool(), &params).await.unwrap();
        let listed: Vec<&str> = books
            .iter()
            .map(|b| b.audible_product_id.as_str())
            .collect();
        assert!(listed.contains(&"ORPHAN"), "{listed:?}");
        assert!(
            !listed.contains(&"CHILD"),
            "an episode with its parent stays under it"
        );

        let publisher = |asin: &str| {
            books
                .iter()
                .find(|b| b.audible_product_id == asin)
                .unwrap()
                .publisher
                .clone()
        };
        assert_eq!(publisher("B1").as_deref(), Some("Pub One"));
        assert_eq!(publisher("B2").as_deref(), Some("Pub Two"));
    }

    #[tokio::test]
    async fn the_book_json_source_carries_copyright_and_the_latest_end_date() {
        use crate::storage::queries::{
            find_book_with_relations_by_asin, list_books_with_filters, BookQueryParams,
        };
        let db = Database::new_in_memory().await.unwrap();
        let plus = items(
            serde_json::json!([{"asin": "B1", "title": "Book", "copyright": "©2024 X",
            "plans": [{"plan_name": "US Minerva", "end_date": "2998-01-01T00:00:00Z"}]}]),
        );
        client().import_items(&db, &plus, "acct").await.unwrap();
        let later = items(serde_json::json!([{"asin": "B1", "title": "Book",
            "plans": [{"plan_name": "US Minerva", "end_date": "2999-01-01T00:00:00Z"}]}]));
        client().import_items(&db, &later, "second").await.unwrap();

        let book = find_book_with_relations_by_asin(db.pool(), "B1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(book.copyright.as_deref(), Some("©2024 X"));
        assert!(book.included_until.unwrap().starts_with("2999"));

        // One account owning it outright means it doesn't expire.
        client()
            .import_items(
                &db,
                &items(serde_json::json!([{"asin": "B1", "title": "Book"}])),
                "third",
            )
            .await
            .unwrap();
        let mut params = BookQueryParams::with_defaults();
        params.limit = 10;
        let listed = list_books_with_filters(db.pool(), &params).await.unwrap();
        assert_eq!(listed[0].included_until, None);
    }

    #[tokio::test]
    async fn an_episode_whose_parent_another_account_holds_is_listed_on_its_own() {
        use crate::storage::queries::{list_books_with_filters, BookQueryParams};
        let db = Database::new_in_memory().await.unwrap();
        let parent = insert_book(&db, "POD", 3, None, 0).await;
        let episode = insert_book(&db, "EP", 2, Some("POD"), 30).await;
        link(&db, parent, "first", None).await;
        link(&db, episode, "second", None).await;

        let listed = |accounts: &[&str]| {
            let mut params = BookQueryParams::with_defaults();
            params.limit = 100;
            params.include_podcasts = true;
            params.accounts = accounts.iter().map(|a| a.to_string()).collect();
            let pool = db.pool().clone();
            async move {
                list_books_with_filters(&pool, &params)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|b| b.audible_product_id)
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(listed(&[]).await, ["POD"], "unfiltered, it sits under its parent");
        assert_eq!(listed(&["second"]).await, ["EP"], "its parent is filtered out");
        assert_eq!(listed(&["first"]).await, ["POD"]);
        assert_eq!(listed(&["first", "second"]).await, ["POD"]);
    }

    #[tokio::test]
    async fn series_positions_keep_every_digit() {
        use crate::storage::queries::{list_books_with_filters, BookQueryParams};
        let db = Database::new_in_memory().await.unwrap();
        let page = items(serde_json::json!([
            {"asin": "B1", "title": "Big", "series": [{"asin": "S1", "title": "Saga", "sequence": "2147483647"}]},
            {"asin": "B2", "title": "Half", "series": [{"asin": "S2", "title": "Other", "sequence": "2.1"}]}
        ]));
        client().import_items(&db, &page, "acct").await.unwrap();
        let mut params = BookQueryParams::with_defaults();
        params.limit = 10;
        let books = list_books_with_filters(db.pool(), &params).await.unwrap();
        let position = |asin: &str| {
            let book = books.iter().find(|b| b.audible_product_id == asin).unwrap();
            (book.series_sequence, book.to_audio_metadata().series.unwrap().position)
        };
        assert_eq!(position("B1"), (Some(2147483647.0), Some("2147483647".to_string())));
        assert_eq!(position("B2"), (Some(2.1), Some("2.1".to_string())));

        // A row an older build stored through f32 reads back as written.
        sqlx::query("UPDATE SeriesBooks SET \"index\" = ? WHERE \"order\" = '2.1'")
            .bind(2.1_f32)
            .execute(db.pool())
            .await
            .unwrap();
        let books = list_books_with_filters(db.pool(), &params).await.unwrap();
        let b2 = books.iter().find(|b| b.audible_product_id == "B2").unwrap();
        assert_eq!(b2.series_sequence, Some(2.1));
    }

    #[tokio::test]
    async fn a_failed_contributor_costs_a_link_not_a_book() {
        let db = Database::new_in_memory().await.unwrap();
        sqlx::query(
            "CREATE TRIGGER refuse_contributor BEFORE INSERT ON Contributors \
             WHEN NEW.name = 'Refused' BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let page = items(serde_json::json!([{"asin": "B1", "title": "Book", "content_type": "Product",
            "authors": [{"name": "Refused"}, {"name": "Accepted"}]}]));

        let outcome = client().import_items(&db, &page, "acct").await.unwrap();
        assert_eq!(outcome.new_count, 1);
        assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);
        assert_eq!(outcome.errors.len(), 1, "{:?}", outcome.errors);
        let authors: Vec<String> = sqlx::query_scalar(
            "SELECT c.name FROM BookContributors bc JOIN Contributors c \
             ON c.contributor_id = bc.contributor_id WHERE bc.role = ?",
        )
        .bind(Role::Author as i32)
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(authors, ["Accepted"]);
    }

    /// Another connection mid-write when the page import starts (a download recording its
    /// progress). A deferred transaction would read first, then fail every write with
    /// SQLITE_BUSY_SNAPSHOT once that writer commits; the import must wait instead.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_page_import_waits_for_another_writer_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let db = Database::new(&path).await.unwrap();
        let other = Database::new(&path).await.unwrap();

        let mut writer = other.pool().acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *writer).await.unwrap();
        sqlx::query("INSERT INTO SyncGenerations (account, generation) VALUES ('other', 1)")
            .execute(&mut *writer)
            .await
            .unwrap();

        let page: Vec<LibraryItem> = (0..20)
            .map(|i| {
                serde_json::from_value(serde_json::json!({
                    "asin": format!("B{i:03}"), "title": format!("Book {i}"),
                    "content_type": "Product", "authors": [{"name": format!("Author {i}")}]
                }))
                .unwrap()
            })
            .collect();
        let import = tokio::spawn(async move {
            let outcome = client().import_items(&db, &page, "acct").await;
            (outcome, db)
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        sqlx::query("COMMIT").execute(&mut *writer).await.unwrap();

        let (outcome, db) = import.await.unwrap();
        let outcome = outcome.unwrap();
        assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        assert_eq!(outcome.new_count, 20);
        let books: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM Books")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(books, 20);
    }

    #[tokio::test]
    async fn a_transient_empty_page_is_a_note_not_an_error() {
        fn respond(target: &str, nth: usize) -> String {
            match (page_of(target), nth) {
                (1, 1) => r#"{"items":[]}"#.into(),
                (1, _) => {
                    r#"{"items":[{"asin":"A1","title":"One","content_type":"Product"}]}"#.into()
                }
                _ => r#"{"items":[]}"#.into(),
            }
        }
        let (url, _) = scripted_api(respond).await;
        let mut client = client().with_base_url(&url);
        let db = Database::new_in_memory().await.unwrap();
        let account = Account::new("acct".to_string()).unwrap();

        let stats = client.sync_library_page(&db, &account, 1).await.unwrap();
        assert_eq!((stats.total_items, stats.books_added), (1, 1));
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        assert_eq!(
            stats.notes.iter().filter(|n| n.contains("transient")).count(),
            1,
            "{:?}",
            stats.notes
        );

        // Older JSON without `notes` still reads.
        let old: SyncStats = serde_json::from_value(serde_json::json!({
            "total_items": 1, "total_library_count": 0, "books_added": 1, "books_updated": 0,
            "books_absent": 0, "errors": [], "items_failed": 0, "has_more": true
        }))
        .unwrap();
        assert!(old.notes.is_empty());
    }

    // ------------------------------------------------------------------ wave 2

    use crate::api::client::test_support;

    /// A raw HTTP 200 JSON answer with extra header lines (each ending in `\r\n`).
    fn json_with_headers(extra_headers: &str, body: &str) -> test_support::Reply {
        test_support::Reply::Raw(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    }

    fn header_of<'a>(request: &'a str, name: &str) -> Option<&'a str> {
        request
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    }

    #[test]
    fn plus_titles_are_skipped_only_when_asked_and_only_books() {
        let page = items(serde_json::json!([
            {"asin": "OWNED", "title": "Owned", "is_ayce": false},
            {"asin": "NO_FLAG", "title": "No flag"},
            {"asin": "PLUS", "title": "Plus", "is_ayce": true},
            // A Plus podcast parent and a Plus episode stay (upstream filters books only).
            {"asin": "PARENT", "title": "Podcast", "is_ayce": true, "relationships": [
                {"asin": "EP1", "relationship_to_product": "child", "relationship_type": "episode"}]},
            {"asin": "EP1", "title": "Episode", "is_ayce": true, "relationships": [
                {"asin": "PARENT", "relationship_to_product": "parent", "relationship_type": "episode"}]},
            // A season inside a series is not a series parent upstream: it is filtered.
            {"asin": "SEASON", "title": "Season", "is_ayce": true, "relationships": [
                {"asin": "EP2", "relationship_to_product": "child", "relationship_type": "episode"},
                {"asin": "SERIES", "relationship_to_product": "parent", "relationship_type": "season"}]},
        ]));
        let asins = |items: &[LibraryItem]| items.iter().map(|i| i.asin.clone()).collect::<Vec<_>>();

        let (kept, skipped) = filter_library_items(page.clone(), &LibrarySyncOptions::default());
        assert_eq!((kept.len(), skipped), (6, 0), "the default imports everything");

        let off = LibrarySyncOptions { import_plus_titles: false };
        let (kept, skipped) = filter_library_items(page, &off);
        assert_eq!(skipped, 2);
        assert_eq!(asins(&kept), ["OWNED", "NO_FLAG", "PARENT", "EP1"]);

        // The option's JSON form defaults to importing.
        let parsed: LibrarySyncOptions = serde_json::from_str("{}").unwrap();
        assert!(parsed.import_plus_titles);
    }

    #[tokio::test]
    async fn a_page_reports_the_total_count_header_and_skips_plus_titles_when_asked() {
        let (url, _) = test_support::serve(|request| {
            if page_of(test_support::path(request)) == 1 {
                json_with_headers(
                    "Total-Count: 1234\r\n",
                    r#"{"items":[
                        {"asin":"OWNED","title":"Owned","content_type":"Product","is_ayce":false},
                        {"asin":"PLUS","title":"Plus","content_type":"Product","is_ayce":true}]}"#,
                )
            } else {
                test_support::json(200, r#"{"items":[]}"#)
            }
        })
        .await;
        let mut client = client().with_base_url(&url);
        let db = Database::new_in_memory().await.unwrap();
        let account = Account::new("acct".to_string()).unwrap();

        let off = LibrarySyncOptions { import_plus_titles: false };
        let stats = client.sync_library_page_with(&db, &account, 1, &off).await.unwrap();
        assert_eq!(stats.total_library_count, 1234);
        assert_eq!(stats.total_items, 2, "the page's raw size still drives paging");
        assert_eq!(stats.books_added, 1);
        assert!(stats.has_more);
        assert!(stats.notes.iter().any(|n| n.contains("1234")), "{:?}", stats.notes);
        assert!(stats.notes.iter().any(|n| n.contains("skipped 1 Audible Plus")), "{:?}", stats.notes);

        let stored: Vec<String> =
            sqlx::query_scalar("SELECT audible_product_id FROM Books ORDER BY 1")
                .fetch_all(db.pool())
                .await
                .unwrap();
        assert_eq!(stored, ["OWNED"]);
    }

    #[tokio::test]
    async fn without_the_header_the_total_stays_unknown_and_the_report_says_so() {
        let (url, _) = test_support::serve(|_| {
            test_support::json(200, r#"{"items":[{"asin":"A1","title":"One","content_type":"Product"}]}"#)
        })
        .await;
        let mut client = client().with_base_url(&url);
        let db = Database::new_in_memory().await.unwrap();
        let account = Account::new("acct".to_string()).unwrap();

        let stats = client.sync_library_page(&db, &account, 1).await.unwrap();
        assert_eq!(stats.total_library_count, 0);
        assert!(stats.notes.iter().any(|n| n.contains("no Total-Count")), "{:?}", stats.notes);

        // Later pages don't repeat the note.
        let stats = client.sync_library_page(&db, &account, 2).await.unwrap();
        assert!(stats.notes.is_empty(), "{:?}", stats.notes);
    }

    #[tokio::test]
    async fn the_full_sync_takes_its_total_from_the_header() {
        let (url, _) = test_support::serve(|request| match page_of(test_support::path(request)) {
            1 => json_with_headers(
                "total-count: 3\r\n",
                r#"{"items":[{"asin":"A1","title":"One","content_type":"Product"}]}"#,
            ),
            _ => test_support::json(200, r#"{"items":[]}"#),
        })
        .await;
        let mut client = client().with_base_url(&url);
        let (items, total) = client
            .fetch_all_library_items(LibraryOptions::default())
            .await
            .unwrap();
        assert_eq!(items.len(), 1, "the walk still ends on an empty page");
        assert_eq!(total, 3);
    }

    async fn plus_book(db: &Database, asin: &str, account: &str, is_ayce: bool) -> i64 {
        let id = insert_book(db, asin, 1, None, 60).await;
        sqlx::query("UPDATE Books SET is_ayce = ? WHERE book_id = ?")
            .bind(is_ayce)
            .bind(id)
            .execute(db.pool())
            .await
            .unwrap();
        link(db, id, account, None).await;
        sqlx::query("UPDATE BookAccounts SET is_ayce = ? WHERE book_id = ? AND account = ?")
            .bind(is_ayce)
            .bind(id)
            .bind(account)
            .execute(db.pool())
            .await
            .unwrap();
        id
    }

    /// One account bought the title, another holds it through Plus: only the Plus
    /// account may remove it, whichever sync wrote `Books.is_ayce` last.
    #[tokio::test]
    async fn a_title_one_account_bought_is_never_removed_for_it() {
        let (url, seen) = test_support::serve(|_| test_support::json(200, r#"{"error_code":null}"#)).await;
        let db = Database::new_in_memory().await.unwrap();
        let mut conn = db.pool().acquire().await.unwrap();
        let item = |is_ayce: bool| -> LibraryItem {
            serde_json::from_value(serde_json::json!({
                "asin": "B0SHARED", "title": "Shared", "content_type": "Product",
                "purchase_date": "2026-01-01T00:00:00Z", "is_ayce": is_ayce
            }))
            .unwrap()
        };
        let empty = HashMap::new();
        let now = Utc::now();
        // The owner syncs first, the Plus account last: the shared flag now says Plus.
        import_book(&mut conn, &item(false), "owner", None, "us", &empty, &empty, now).await.unwrap();
        import_book(&mut conn, &item(true), "plus", None, "us", &empty, &empty, now).await.unwrap();
        drop(conn);
        let shared: bool =
            sqlx::query_scalar("SELECT is_ayce FROM Books WHERE audible_product_id = 'B0SHARED'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert!(shared, "the shared flag is the last writer's");
        let book = crate::storage::queries::find_book_with_relations_by_asin(db.pool(), "B0SHARED")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(book.plus_accounts.as_deref(), Some("plus"));

        let account = test_support::account("remove-shared", "Atna|t", 3600);
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);
        let owner = client.remove_plus_title_from_library(&db, "owner", "B0SHARED").await;
        assert_eq!(owner.unwrap_err().error_code(), "invalid_input");
        assert!(seen.lock().unwrap().is_empty(), "nothing reached Audible for the owner");

        assert!(client.remove_plus_title_from_library(&db, "plus", "B0SHARED").await.unwrap());
        assert_eq!(seen.lock().unwrap().len(), 1);

        // A link no sync has stamped since migration 14 is refused too.
        let legacy = plus_book(&db, "B0LEGACY", "acct", true).await;
        sqlx::query("UPDATE BookAccounts SET is_ayce = NULL WHERE book_id = ?")
            .bind(legacy)
            .execute(db.pool())
            .await
            .unwrap();
        let unstamped = client.remove_plus_title_from_library(&db, "acct", "B0LEGACY").await;
        assert_eq!(unstamped.unwrap_err().error_code(), "invalid_input");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn removing_a_plus_title_sends_upstreams_request_and_marks_it_absent() {
        let (url, seen) = test_support::serve(|_| {
            test_support::json(200, r#"{"error_code":null,"message":"Removed"}"#)
        })
        .await;
        let db = Database::new_in_memory().await.unwrap();
        plus_book(&db, "B0PLUS", "acct", true).await;
        let account = test_support::account("remove-ok", "Atna|token", 3600);
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        let removed = client
            .remove_plus_title_from_library(&db, "acct", "B0PLUS")
            .await
            .unwrap();
        assert!(removed);
        assert!(absent(&db, "B0PLUS", "acct").await);

        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("DELETE /1.0/library/item/B0PLUS/default_iphone_loan_id HTTP/1.1"),
            "{}",
            requests[0]
        );
        // No signing keys on this account: the access token authenticates it.
        assert_eq!(header_of(&requests[0], "x-amz-access-token"), Some("Atna|token"));
    }

    #[tokio::test]
    async fn a_removal_is_signed_when_the_account_can_sign() {
        use rsa::pkcs8::EncodePrivateKey;
        let (url, seen) = test_support::serve(|_| test_support::json(200, r#"{"error_code":null}"#)).await;
        let db = Database::new_in_memory().await.unwrap();
        plus_book(&db, "B0SIGN", "acct", true).await;
        let mut account = test_support::account("remove-signed", "Atna|token", 3600);
        let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 1024).unwrap();
        let identity = account.identity.as_mut().unwrap();
        identity.adp_token = "{enc:adp}".to_string();
        identity.device_private_key =
            key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string();
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        assert!(client.remove_plus_title_from_library(&db, "acct", "B0SIGN").await.unwrap());

        let requests = seen.lock().unwrap();
        assert_eq!(header_of(&requests[0], "x-adp-token"), Some("{enc:adp}"));
        assert_eq!(header_of(&requests[0], "x-adp-alg"), Some("SHA256withRSA:1.0"));
        assert!(header_of(&requests[0], "x-adp-signature").is_some());
        assert_eq!(header_of(&requests[0], "x-amz-access-token"), None);
    }

    #[tokio::test]
    async fn a_removal_audible_does_not_confirm_changes_nothing_here() {
        let replies = [
            test_support::json(200, r#"{"error_code":"000123","message":"No"}"#),
            test_support::json(200, r#"{"message":"no error_code at all"}"#),
            test_support::json(404, r#"{"message":"Not found"}"#),
        ];
        for (n, reply) in replies.into_iter().enumerate() {
            let reply = std::sync::Mutex::new(Some(reply));
            let (url, _) = test_support::serve(move |_| reply.lock().unwrap().take().unwrap()).await;
            let db = Database::new_in_memory().await.unwrap();
            plus_book(&db, "B0PLUS", "acct", true).await;
            let account = test_support::account(&format!("remove-refused-{n}"), "Atna|t", 3600);
            let client = AudibleClient::new(account).unwrap().with_base_url(&url);

            let removed = client
                .remove_plus_title_from_library(&db, "acct", "B0PLUS")
                .await
                .unwrap();
            assert!(!removed, "case {n}");
            assert!(!absent(&db, "B0PLUS", "acct").await, "case {n}");
        }
    }

    #[tokio::test]
    async fn only_a_plus_title_this_account_holds_is_ever_sent() {
        let (url, seen) = test_support::serve(|_| test_support::json(200, r#"{"error_code":null}"#)).await;
        let db = Database::new_in_memory().await.unwrap();
        plus_book(&db, "B0OWNED", "acct", false).await;
        plus_book(&db, "B0OTHER", "someone-else", true).await;
        let account = test_support::account("remove-refuse", "Atna|t", 3600);
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        let owned = client.remove_plus_title_from_library(&db, "acct", "B0OWNED").await;
        assert_eq!(owned.unwrap_err().error_code(), "invalid_input");
        let elsewhere = client.remove_plus_title_from_library(&db, "acct", "B0OTHER").await;
        assert_eq!(elsewhere.unwrap_err().error_code(), "not_found");
        let blank = client.remove_plus_title_from_library(&db, "acct", "  ").await;
        assert_eq!(blank.unwrap_err().error_code(), "invalid_input");
        assert!(seen.lock().unwrap().is_empty(), "nothing reached Audible");
    }

    // ------------------------------------------------------------------ marketplaces

    #[test]
    fn the_tie_break_keeps_the_first_store_unless_only_the_later_one_is_usable() {
        // (existing store, existing unavailable, new store, new unavailable) → keep?
        assert!(keeps_existing_link(None, false, Some("uk"), false), "home first");
        assert!(keeps_existing_link(None, false, Some("uk"), true));
        assert!(keeps_existing_link(None, true, Some("uk"), true), "both unusable: first");
        assert!(!keeps_existing_link(None, true, Some("uk"), false), "only the later is usable");
        assert!(!keeps_existing_link(Some("uk"), false, Some("UK"), true), "same store rewrites");
        assert!(!keeps_existing_link(None, false, None, true), "same (home) store rewrites");
    }

    #[test]
    fn the_full_sync_tie_break_picks_one_store_per_title() {
        let now = Utc::now();
        let home = items(serde_json::json!([
            {"asin": "BOTH", "title": "x", "content_type": "Product"},
            {"asin": "SOON_HOME", "title": "x", "content_type": "Product", "issue_date": "2999-01-01"}
        ]));
        let uk = items(serde_json::json!([
            {"asin": "BOTH", "title": "x", "content_type": "Product"},
            {"asin": "SOON_HOME", "title": "x", "content_type": "Product"},
            {"asin": "UK_ONLY", "title": "x", "content_type": "Product"}
        ]));
        let stores = vec![(None, home), (Some("uk".to_string()), uk)];
        let winners = tie_break_stores(&stores, now);
        assert_eq!(winners["BOTH"], 0);
        assert_eq!(winners["SOON_HOME"], 1);
        assert_eq!(winners["UK_ONLY"], 1);
    }

    /// A store that answers page 1 with `items` (and `Total-Count`) and every later page
    /// with nothing.
    async fn store_server(items: &'static str) -> String {
        let (url, _) = test_support::serve(move |request| {
            if page_of(test_support::path(request)) == 1 {
                json_with_headers("Total-Count: 3\r\n", items)
            } else {
                test_support::json(200, r#"{"items":[]}"#)
            }
        })
        .await;
        url
    }

    const HOME_ITEMS: &str = r#"{"items":[
        {"asin":"BOTH","title":"Both","content_type":"Product"},
        {"asin":"SOON_HOME","title":"Soon","content_type":"Product","issue_date":"2999-01-01"},
        {"asin":"HOME_ONLY","title":"Home","content_type":"Product"}]}"#;
    const UK_ITEMS: &str = r#"{"items":[
        {"asin":"BOTH","title":"Both","content_type":"Product"},
        {"asin":"SOON_HOME","title":"Soon","content_type":"Product","issue_date":"2001-01-01"},
        {"asin":"UK_ONLY","title":"UK","content_type":"Product"}]}"#;

    async fn link_store(db: &Database, asin: &str, account: &str) -> Option<String> {
        sqlx::query_scalar(
            "SELECT ba.marketplace FROM BookAccounts ba JOIN Books b ON b.book_id = ba.book_id \
             WHERE b.audible_product_id = ? AND ba.account = ?",
        )
        .bind(asin)
        .bind(account)
        .fetch_one(db.pool())
        .await
        .unwrap()
    }

    fn multi_store_account(id: &str) -> Account {
        let mut account = test_support::account(id, "Atna|stores", 3600);
        account.additional_marketplaces = vec!["uk".into()];
        account
    }

    #[tokio::test]
    async fn a_paged_sync_of_two_stores_records_each_links_store_with_the_tie_break() {
        let db = Database::new_in_memory().await.unwrap();
        let home_url = store_server(HOME_ITEMS).await;
        let uk_url = store_server(UK_ITEMS).await;
        let account = multi_store_account("amzn1.account.PAGED:us");
        let id = account.account_id.clone();

        for _ in 0..2 {
            // One generation for the account, home first (as Kotlin/TS and the server do).
            crate::storage::queries::begin_paged_sync(db.pool(), &id).await.unwrap();
            let mut home = AudibleClient::for_store(account.clone(), None)
                .unwrap()
                .with_base_url(&home_url);
            let stats = home.sync_library_page(&db, &account, 1).await.unwrap();
            assert_eq!(stats.marketplace.as_deref(), Some("us"));
            assert!(
                stats.notes.iter().any(|n| n.starts_with("United States: Audible reported 3")),
                "{:?}",
                stats.notes
            );

            let mut uk = AudibleClient::for_store(account.clone(), Some("uk"))
                .unwrap()
                .with_base_url(&uk_url);
            let stats = uk.sync_library_page(&db, &account, 1).await.unwrap();
            assert_eq!(stats.marketplace.as_deref(), Some("uk"));
            assert!(
                stats.notes.iter().any(|n| n.starts_with("United Kingdom: Audible reported 3")),
                "{:?}",
                stats.notes
            );

            assert_eq!(link_store(&db, "BOTH", &id).await, None, "home first");
            assert_eq!(link_store(&db, "HOME_ONLY", &id).await, None);
            assert_eq!(
                link_store(&db, "SOON_HOME", &id).await.as_deref(),
                Some("uk"),
                "unavailable at home, available in the UK"
            );
            assert!(!absent(&db, "SOON_HOME", &id).await);
            assert_eq!(link_store(&db, "UK_ONLY", &id).await.as_deref(), Some("uk"));
        }

        // The serialised stats carry the store; stats from before it existed read as none.
        let old: SyncStats = serde_json::from_str(r#"{"total_items":1}"#).unwrap();
        assert_eq!(old.marketplace, None);
    }

    #[tokio::test]
    async fn the_full_sync_scans_every_store_as_one_and_marks_only_what_none_holds() {
        let db = Database::new_in_memory().await.unwrap();
        let home_url = store_server(HOME_ITEMS).await;
        let uk_url = store_server(UK_ITEMS).await;
        test_support::route_store("uk", &uk_url);
        let account = multi_store_account("amzn1.account.FULL:us");
        let id = account.account_id.clone();
        let gone = insert_book(&db, "GONE", 1, None, 60).await;
        link(&db, gone, &id, None).await;

        let mut client = AudibleClient::new(account.clone()).unwrap().with_base_url(&home_url);
        let stats = client.sync_library(&db, &account).await.unwrap();

        assert_eq!(stats.marketplace.as_deref(), Some("us"));
        assert_eq!(stats.total_items, 6, "both stores were read");
        assert_eq!(stats.books_added, 4, "a title in both stores is imported once");
        assert_eq!(stats.books_absent, 1);
        assert!(absent(&db, "GONE", &id).await);
        assert!(!absent(&db, "UK_ONLY", &id).await, "held in an extra store, not absent");
        assert_eq!(link_store(&db, "BOTH", &id).await, None);
        assert_eq!(link_store(&db, "SOON_HOME", &id).await.as_deref(), Some("uk"));
        assert_eq!(link_store(&db, "UK_ONLY", &id).await.as_deref(), Some("uk"));
    }

    /// A full sync started from a client for one of the extras still reads the home
    /// store first, so the tie-break keeps its order.
    #[tokio::test]
    async fn a_full_sync_from_an_extra_stores_client_still_reads_home_first() {
        let db = Database::new_in_memory().await.unwrap();
        let home_url = store_server(HOME_ITEMS).await;
        let uk_url = store_server(UK_ITEMS).await;
        test_support::route_store("us", &home_url);
        test_support::route_store("uk", &uk_url);
        let account = multi_store_account("amzn1.account.FROMUK:us");
        let id = account.account_id.clone();

        let mut client =
            AudibleClient::for_store(account.clone(), Some("uk")).unwrap().with_base_url(&uk_url);
        let stats = client.sync_library(&db, &account).await.unwrap();

        assert_eq!(stats.marketplace.as_deref(), Some("us"), "the account's scan is home-first");
        assert_eq!(stats.total_items, 6, "both stores were read");
        assert_eq!(link_store(&db, "BOTH", &id).await, None, "home won the tie");
        assert_eq!(link_store(&db, "HOME_ONLY", &id).await, None);
        assert_eq!(link_store(&db, "SOON_HOME", &id).await.as_deref(), Some("uk"));
        assert_eq!(link_store(&db, "UK_ONLY", &id).await.as_deref(), Some("uk"));
    }

    /// The copy of a title that loses the tie-break in a paged sync writes nothing: the
    /// shared `Books` row, its contributors and the link keep the winning copy's data.
    #[tokio::test]
    async fn a_losing_paged_copy_leaves_the_book_untouched() {
        let db = Database::new_in_memory().await.unwrap();
        let home_url = store_server(
            r#"{"items":[{"asin":"BOTH","title":"Home Title","content_type":"Product",
                "is_finished":false,"authors":[{"name":"Home Author"}]}]}"#,
        )
        .await;
        let uk_url = store_server(
            r#"{"items":[{"asin":"BOTH","title":"UK Title","content_type":"Product",
                "is_ayce":true,"is_finished":true,"is_downloadable":false,
                "authors":[{"name":"UK Author"}]}]}"#,
        )
        .await;
        let account = multi_store_account("amzn1.account.LOSER:us");
        let id = account.account_id.clone();

        crate::storage::queries::begin_paged_sync(db.pool(), &id).await.unwrap();
        let mut home =
            AudibleClient::for_store(account.clone(), None).unwrap().with_base_url(&home_url);
        assert_eq!(home.sync_library_page(&db, &account, 1).await.unwrap().books_added, 1);
        let mut uk =
            AudibleClient::for_store(account.clone(), Some("uk")).unwrap().with_base_url(&uk_url);
        let stats = uk.sync_library_page(&db, &account, 1).await.unwrap();
        assert_eq!((stats.books_added, stats.books_updated), (0, 0), "the losing copy counts as neither");

        let (title, is_ayce, is_finished, is_downloadable): (String, bool, bool, bool) =
            sqlx::query_as(
                "SELECT title, is_ayce, is_finished, is_downloadable FROM Books \
                 WHERE audible_product_id = 'BOTH'",
            )
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(
            (title.as_str(), is_ayce, is_finished, is_downloadable),
            ("Home Title", false, false, true)
        );
        let authors: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT c.name FROM BookContributors bc \
             JOIN Contributors c ON c.contributor_id = bc.contributor_id \
             JOIN Books b ON b.book_id = bc.book_id WHERE b.audible_product_id = 'BOTH'",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(authors, ["Home Author"]);
        let finished: bool = sqlx::query_scalar(
            "SELECT u.is_finished FROM UserDefinedItems u \
             JOIN Books b ON b.book_id = u.book_id WHERE b.audible_product_id = 'BOTH'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert!(!finished);
        let link_ayce: bool = sqlx::query_scalar(
            "SELECT ba.is_ayce FROM BookAccounts ba JOIN Books b ON b.book_id = ba.book_id \
             WHERE b.audible_product_id = 'BOTH' AND ba.account = ?",
        )
        .bind(&id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert!(!link_ayce);
        assert_eq!(link_store(&db, "BOTH", &id).await, None);
    }

    /// Licence, remove-Plus DELETE and podcast-episode requests about a book go to the
    /// store its link names; a link with no store, or an unknown one, goes home.
    #[tokio::test]
    async fn requests_about_a_book_go_to_the_store_its_link_names() {
        let db = Database::new_in_memory().await.unwrap();
        let serve_store = || {
            test_support::serve(|request| {
                if test_support::path(request).contains("/licenserequest") {
                    // A rate limit: answered at once, with no AAX fallback to chase.
                    test_support::json(429, r#"{"message":"slow down"}"#)
                } else {
                    test_support::json(200, "{}")
                }
            })
        };
        let (home_url, home_seen) = serve_store().await;
        let (uk_url, uk_seen) = serve_store().await;
        test_support::route_store("us", &home_url);
        test_support::route_store("uk", &uk_url);
        let account = multi_store_account("amzn1.account.ROUTE:us");
        let id = account.account_id.clone();

        for (asin, store) in
            [("UKBOOK", Some("uk")), ("UKPOD", Some("uk")), ("HOMEBOOK", None), ("ODD", Some("narnia"))]
        {
            let book = insert_book(&db, asin, 1, None, 60).await;
            sqlx::query(
                "INSERT INTO BookAccounts (book_id, account, marketplace, is_ayce) VALUES (?, ?, ?, 1)",
            )
            .bind(book)
            .bind(&id)
            .bind(store)
            .execute(db.pool())
            .await
            .unwrap();
        }
        let requests = |seen: &std::sync::Arc<std::sync::Mutex<Vec<String>>>| -> Vec<String> {
            seen.lock()
                .unwrap()
                .iter()
                .map(|r| {
                    let method = r.split_whitespace().next().unwrap_or("");
                    format!("{method} {}", test_support::path(r).split('?').next().unwrap_or(""))
                })
                .collect()
        };

        let client = AudibleClient::for_book(db.pool(), account.clone(), "UKBOOK").await.unwrap();
        assert_eq!(client.store().country_code, "uk");
        let _ = client.build_download_license("UKBOOK", crate::api::content::DownloadQuality::High, false).await;
        let _ = client.remove_plus_title_from_library(&db, &id, "UKBOOK").await;
        let client = AudibleClient::for_book(db.pool(), account.clone(), "UKPOD").await.unwrap();
        let _ = client.sync_podcast_episodes_page(&db, &account, "UKPOD", 0, 10).await;

        let uk = requests(&uk_seen);
        assert!(uk.contains(&"POST /1.0/content/UKBOOK/licenserequest".to_string()), "{uk:?}");
        assert!(
            uk.contains(&"DELETE /1.0/library/item/UKBOOK/default_iphone_loan_id".to_string()),
            "{uk:?}"
        );
        assert!(uk.iter().any(|r| r.starts_with("GET /1.0/catalog/products/UKPOD")), "{uk:?}");
        assert!(requests(&home_seen).is_empty(), "nothing about a UK book went home");

        for asin in ["HOMEBOOK", "ODD"] {
            let client = AudibleClient::for_book(db.pool(), account.clone(), asin).await.unwrap();
            assert!(client.is_home_store(), "{asin}");
            let _ = client.build_download_license(asin, crate::api::content::DownloadQuality::High, false).await;
            let home = requests(&home_seen);
            assert!(
                home.contains(&format!("POST /1.0/content/{asin}/licenserequest")),
                "{asin}: {home:?}"
            );
        }
        assert_eq!(uk_seen.lock().unwrap().len(), uk.len(), "no home book reached the UK");
    }

    // ------------------------------------------------------------------ upstream parity audit

    fn catalog(value: serde_json::Value) -> crate::api::content::CatalogProduct {
        serde_json::from_value(value).unwrap()
    }

    async fn import_one_episode(
        db: &Database,
        product: &crate::api::content::CatalogProduct,
        store: &str,
    ) -> Result<bool> {
        let mut tx = WriteTransaction::begin(db.pool()).await.unwrap();
        let result = import_episode(tx.conn(), product, "POD", None, "acct", None, store).await;
        tx.commit().await.unwrap();
        result
    }

    /// #2: a podcast's season children are neither fetched nor imported.
    #[test]
    fn only_episode_children_are_taken_from_a_podcast_parent() {
        let parent: LibraryItem = serde_json::from_value(serde_json::json!({
            "asin": "POD", "title": "Pod", "content_delivery_type": "PodcastParent",
            "relationships": [
                {"asin": "S1", "relationship_to_product": "child", "relationship_type": "season"},
                {"asin": "E1", "relationship_to_product": "child", "relationship_type": "episode"},
                {"asin": "E2", "relationship_to_product": "Child", "relationship_type": "Episode"},
                {"asin": "X1", "relationship_to_product": "child"},
                {"asin": "", "relationship_to_product": "child", "relationship_type": "episode"},
                {"asin": "UP", "relationship_to_product": "parent", "relationship_type": "episode"}
            ]
        }))
        .unwrap();
        let children: Vec<&str> =
            parent.episode_children().iter().map(|r| r.asin.as_str()).collect();
        assert_eq!(children, ["E1", "E2"]);
    }

    #[test]
    fn seasons_are_recognised_and_episodes_are_not() {
        let season_by_type = catalog(serde_json::json!({
            "asin": "S1", "title": "Season 1", "content_delivery_type": "PodcastSeason"
        }));
        let season_by_link = catalog(serde_json::json!({
            "asin": "S2", "title": "Season 2", "relationships": [
                {"asin": "POD", "relationship_to_product": "parent", "relationship_type": "season"},
                {"asin": "E1", "relationship_to_product": "child", "relationship_type": "episode"}
            ]
        }));
        let episode_in_season = catalog(serde_json::json!({
            "asin": "E1", "title": "Ep", "content_delivery_type": "PodcastEpisode", "relationships": [
                {"asin": "S2", "relationship_to_product": "parent", "relationship_type": "season"},
                {"asin": "POD", "relationship_to_product": "parent", "relationship_type": "episode"}
            ]
        }));
        let sparse_episode = catalog(serde_json::json!({"asin": "E2", "title": "Ep"}));
        assert!(season_by_type.is_season());
        assert!(season_by_link.is_season());
        assert!(!episode_in_season.is_season());
        assert!(!sparse_episode.is_season(), "no relationships is not proof of a season");
    }

    #[tokio::test]
    async fn import_episode_refuses_a_season() {
        let db = Database::new_in_memory().await.unwrap();
        let season = catalog(serde_json::json!({
            "asin": "S1", "title": "Season 1", "content_delivery_type": "PodcastSeason"
        }));
        assert!(import_one_episode(&db, &season, "us").await.is_err());
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM Books")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(rows, 0, "nothing written for a season");
    }

    /// #2 end to end: a page with a podcast imports its episode and never asks the
    /// catalogue about, or stores, its season.
    #[tokio::test]
    async fn a_page_import_never_fetches_or_stores_a_season() {
        fn respond(target: &str, _nth: usize) -> String {
            if target.starts_with("/1.0/catalog/products?") {
                assert!(!target.contains("S1"), "the season was requested: {target}");
                r#"{"products":[{"asin":"E1","title":"Episode 1","runtime_length_min":30}]}"#
                    .into()
            } else {
                r#"{"items":[]}"#.into()
            }
        }
        let (url, hits) = scripted_api(respond).await;
        let db = Database::new_in_memory().await.unwrap();
        let page = items(serde_json::json!([{
            "asin": "POD", "title": "Pod", "content_delivery_type": "PodcastParent",
            "relationships": [
                {"asin": "S1", "relationship_to_product": "child", "relationship_type": "season"},
                {"asin": "E1", "relationship_to_product": "child", "relationship_type": "episode"}
            ]
        }]));
        let outcome = client().with_base_url(&url).import_items(&db, &page, "acct").await.unwrap();
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);

        let asins: Vec<String> =
            sqlx::query_scalar("SELECT audible_product_id FROM Books ORDER BY audible_product_id")
                .fetch_all(db.pool())
                .await
                .unwrap();
        assert_eq!(asins, ["E1", "POD"]);
        assert!(hits.lock().unwrap().keys().all(|target| !target.contains("S1")));
    }

    /// #10: what used to fail a catalogue product now has a value; a product that still
    /// can't be read is reported with its ASIN.
    #[test]
    fn catalogue_products_are_read_leniently() {
        let product = catalog(serde_json::json!({
            "asin": "E1", "title": null, "runtime_length_min": null,
            "episode_number": 9_999_999_999_i64, "release_date": "not a date",
            "publication_datetime": "yesterday", "is_episode": null, "is_series_parent": null
        }));
        assert_eq!(product.title, "[blank title]");
        assert_eq!(product.runtime_length_min, 0);
        assert_eq!(product.episode_number, None);
        assert_eq!(product.release_date, None);
        assert_eq!(product.publication_datetime, None);
        assert!(!product.is_episode && !product.is_series_parent);

        let untitled = catalog(serde_json::json!({"asin": "E2"}));
        assert_eq!(untitled.title, "[blank title]");
        let dated = catalog(serde_json::json!({
            "asin": "E3", "title": "T", "release_date": "2024-05-06", "runtime_length_min": "12"
        }));
        assert_eq!(dated.release_date, NaiveDate::from_ymd_opt(2024, 5, 6));
        assert_eq!(dated.runtime_length_min, 12);
    }

    #[tokio::test]
    async fn unreadable_episodes_are_errors_with_their_asin_not_audibles_fault() {
        fn respond(target: &str, _nth: usize) -> String {
            if target.starts_with("/1.0/catalog/products?") {
                // E2's rating is not an object: it arrives, but can't be read.
                r#"{"products":[{"asin":"E1","title":"One"},{"asin":"E2","title":"Two","rating":"bad"}]}"#
                    .into()
            } else if target.starts_with("/1.0/catalog/products/E3") {
                r#"{"error":"not found"}"#.into()
            } else {
                r#"{}"#.into()
            }
        }
        let (url, hits) = scripted_api(respond).await;
        let db = Database::new_in_memory().await.unwrap();
        let page = items(serde_json::json!([{
            "asin": "POD", "title": "Pod", "content_delivery_type": "PodcastParent",
            "relationships": [
                {"asin": "E1", "relationship_to_product": "child", "relationship_type": "episode"},
                {"asin": "E2", "relationship_to_product": "child", "relationship_type": "episode"},
                {"asin": "E3", "relationship_to_product": "child", "relationship_type": "episode"}
            ]
        }]));
        let outcome = client().with_base_url(&url).import_items(&db, &page, "acct").await.unwrap();

        assert_eq!(outcome.errors.len(), 1, "{:?}", outcome.errors);
        assert!(outcome.errors[0].starts_with("Podcast POD: could not read episode E2: "));
        let notes = outcome.notes.join("\n");
        assert!(
            notes.contains("1 episode(s) could not be fetched from the catalogue") && notes.contains("E3"),
            "{notes}"
        );
        assert!(!notes.contains("E2"), "a parse failure is not called a missing episode: {notes}");
        assert!(!notes.contains("Audible did not return"), "{notes}");
        let hits = hits.lock().unwrap();
        assert!(
            !hits.keys().any(|target| target.starts_with("/1.0/catalog/products/E2")),
            "an unreadable product is not re-requested: {hits:?}"
        );
    }

    /// #16: a sort too big for an i32 is unusable, never wrapped, and the relationship's
    /// sequence stands in (ApiExtended.cs `UsableRelationshipOrder`).
    #[test]
    fn sentinel_sorts_do_not_wrap_and_fall_back_to_the_sequence() {
        let product = catalog(serde_json::json!({
            "asin": "E1", "title": "Episode",
            "relationships": [{"asin": "P1", "relationship_to_product": "parent",
                               "sort": 4_294_967_297_i64, "sequence": "5"}]
        }));
        assert_eq!(product.relationships[0].sort, None, "4294967297 must not wrap to 1");
        assert_eq!(catalog_episode_number(&product, "P1", None), Some(5));

        let mixed = catalog(serde_json::json!({
            "asin": "E2", "title": "Episode",
            "relationships": [{"asin": "P1", "relationship_to_product": "parent",
                               "sort": 2_147_483_647_i64, "sequence": "1-6"}]
        }));
        assert_eq!(catalog_episode_number(&mixed, "P1", None), None);

        assert_eq!(relationship_order(Some(3), Some("9")), Some(3));
        assert_eq!(relationship_order(Some(-1), Some("9")), Some(9));
        assert_eq!(relationship_order(None, Some("-1")), None);

        let response = serde_json::json!({"product": {"relationships": [
            {"asin": "E1", "relationship_to_product": "child", "relationship_type": "episode",
             "sort": 4_294_967_297_i64, "sequence": "7"}
        ]}});
        assert_eq!(podcast_children(&response, "P"), vec![("E1".to_string(), Some(7))]);

        let parent: LibraryItem = serde_json::from_value(serde_json::json!({
            "asin": "POD", "title": "Pod",
            "relationships": [{"asin": "E1", "relationship_to_product": "child",
                               "relationship_type": "episode", "sort": "4294967297", "sequence": "4"}]
        }))
        .unwrap();
        let child = parent.episode_children()[0];
        let sort = child.sort.as_deref().and_then(plausible_integer);
        assert_eq!(relationship_order(sort, child.sequence.as_deref()), Some(4));
    }

    async fn pdf_state(db: &Database, asin: &str) -> (Option<String>, Option<i32>, i64) {
        sqlx::query_as(
            "SELECT b.pdf_url, u.pdf_status, (SELECT COUNT(*) FROM Supplements s WHERE s.book_id = b.book_id) \
             FROM Books b JOIN UserDefinedItems u ON u.book_id = b.book_id \
             WHERE b.audible_product_id = ?",
        )
        .bind(asin)
        .fetch_one(db.pool())
        .await
        .unwrap()
    }

    /// #21: the supplement, `Books.pdf_url` and `pdf_status` move together, as upstream's
    /// `SetSupplementDownloadUrl` / `RemoveSupplements`.
    #[tokio::test]
    async fn the_pdf_status_follows_the_supplement() {
        let db = Database::new_in_memory().await.unwrap();
        let with = |url: &str| items(serde_json::json!([{"asin": "B1", "title": "Book", "pdf_url": url}]));
        let gone = items(serde_json::json!([{"asin": "B1", "title": "Book", "is_pdf_url_available": false}]));
        let not_liberated = Some(crate::storage::models::LiberatedStatus::NotLiberated as i32);
        let liberated = Some(crate::storage::models::LiberatedStatus::Liberated as i32);

        client().import_items(&db, &with("https://e/a.pdf"), "acct").await.unwrap();
        assert_eq!(
            pdf_state(&db, "B1").await,
            (Some("https://e/a.pdf".into()), not_liberated, 1),
            "a new supplement is expected, not downloaded"
        );

        client().import_items(&db, &gone, "acct").await.unwrap();
        assert_eq!(pdf_state(&db, "B1").await, (None, None, 0), "no supplement is NULL again");

        client().import_items(&db, &with("https://e/a.pdf"), "acct").await.unwrap();
        sqlx::query("UPDATE UserDefinedItems SET pdf_status = ?")
            .bind(liberated)
            .execute(db.pool())
            .await
            .unwrap();
        client().import_items(&db, &with("https://e/b.pdf"), "acct").await.unwrap();
        assert_eq!(
            pdf_state(&db, "B1").await,
            (Some("https://e/b.pdf".into()), liberated, 1),
            "a changed url keeps the downloaded status"
        );

        client().import_items(&db, &gone, "acct").await.unwrap();
        assert_eq!(
            pdf_state(&db, "B1").await,
            (Some("https://e/b.pdf".into()), liberated, 1),
            "a downloaded PDF keeps its url, supplement and status"
        );
    }

    /// #22: the full sync marks only what is newly absent, with the paged sync's
    /// episode rule, and not at all after losing an item.
    #[tokio::test]
    async fn the_full_sync_marks_only_newly_absent_books_with_the_paged_rules() {
        fn respond(target: &str, _nth: usize) -> String {
            match page_of(target) {
                1 => r#"{"items":[{"asin":"A1","title":"One","content_type":"Product"}]}"#.into(),
                _ => r#"{"items":[]}"#.into(),
            }
        }
        let (url, _) = scripted_api(respond).await;
        let db = Database::new_in_memory().await.unwrap();
        let already = insert_book(&db, "ALREADY", 1, None, 60).await;
        link(&db, already, "acct", None).await;
        sqlx::query("UPDATE BookAccounts SET absent_from_last_scan = 1 WHERE book_id = ?")
            .bind(already)
            .execute(db.pool())
            .await
            .unwrap();
        let gone = insert_book(&db, "GONE", 1, None, 60).await;
        link(&db, gone, "acct", None).await;
        let episode = insert_book(&db, "EP", ContentType::Episode as i32, Some("A1"), 30).await;
        link(&db, episode, "acct", None).await;

        let account = Account::new("acct".to_string()).unwrap();
        let stats = client().with_base_url(&url).sync_library(&db, &account).await.unwrap();

        assert_eq!(stats.books_absent, 1, "only GONE is newly absent: {stats:?}");
        assert!(absent(&db, "GONE", "acct").await);
        assert!(absent(&db, "ALREADY", "acct").await);
        assert!(!absent(&db, "EP", "acct").await, "its parent was seen");
        assert!(!absent(&db, "A1", "acct").await);

        // The public helper follows the same rules.
        let listed = items(serde_json::json!([{"asin": "A1", "title": "One"}]));
        let again = client().mark_absent_books(&db, &listed, "acct").await.unwrap();
        assert_eq!(again, 0, "nothing newly absent the second time");
        assert!(!absent(&db, "EP", "acct").await);
    }

    /// A full sync that loses an item (it arrived but could not be imported) marks
    /// nothing absent, as the paged sync doesn't: the lost item could be any of the books
    /// that would otherwise be flagged.
    #[tokio::test]
    async fn a_full_sync_that_loses_an_item_marks_nothing() {
        fn respond(target: &str, _nth: usize) -> String {
            match page_of(target) {
                1 => r#"{"items":[{"asin":"A1","title":"One","content_type":"Product"},
                    {"asin":"BROKEN","title":"Two","content_type":"Product"}]}"#
                    .into(),
                _ => r#"{"items":[]}"#.into(),
            }
        }
        let (url, _) = scripted_api(respond).await;
        let db = Database::new_in_memory().await.unwrap();
        let gone = insert_book(&db, "GONE", 1, None, 60).await;
        link(&db, gone, "acct", None).await;
        // BROKEN reaches the import and fails there.
        sqlx::query(
            "CREATE TRIGGER refuse_broken BEFORE INSERT ON Books \
             WHEN NEW.audible_product_id = 'BROKEN' BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();

        let account = Account::new("acct".to_string()).unwrap();
        let stats = client().with_base_url(&url).sync_library(&db, &account).await.unwrap();

        assert_eq!(stats.items_failed, 1, "{stats:?}");
        assert_eq!(stats.books_absent, 0, "{stats:?}");
        assert!(!absent(&db, "GONE", "acct").await, "nothing is marked after a loss");
        assert!(
            stats.notes.iter().any(|n| n.starts_with("Nothing marked unavailable")),
            "{:?}",
            stats.notes
        );
    }

    /// #26: `Books.locale` is the store, and the language is stored as upstream does.
    #[tokio::test]
    async fn locale_is_the_store_and_language_is_normalised() {
        let db = Database::new_in_memory().await.unwrap();
        let client = client();
        let store = client.store().country_code.clone();
        let page = items(serde_json::json!([{"asin": "B1", "title": "Book", "language": "  english "}]));
        client.import_items(&db, &page, "acct").await.unwrap();
        let (locale, language): (String, Option<String>) =
            sqlx::query_as("SELECT locale, language FROM Books WHERE audible_product_id = 'B1'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!((locale, language.as_deref()), (store, Some("English")));

        // Stored lower-cased whatever case the store code arrives in.
        let episode = catalog(serde_json::json!({"asin": "E9", "title": "Episode"}));
        assert!(import_one_episode(&db, &episode, "UK").await.unwrap());
        let episode_locale: String =
            sqlx::query_scalar("SELECT locale FROM Books WHERE audible_product_id = 'E9'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(episode_locale, "uk");
        let mut tx = WriteTransaction::begin(db.pool()).await.unwrap();
        let book = items(serde_json::json!([{"asin": "B2", "title": "Book"}]));
        create_book(tx.conn(), &book[0], "DE").await.unwrap();
        tx.commit().await.unwrap();
        let book_locale: String =
            sqlx::query_scalar("SELECT locale FROM Books WHERE audible_product_id = 'B2'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(book_locale, "de");

        assert_eq!(normalize_language(Some("german")), Some("German".into()));
        assert_eq!(normalize_language(Some("   ")), None);
        assert_eq!(normalize_language(Some("ñ")), Some("Ñ".into()));
        assert_eq!(normalize_language(None), None);
    }

    #[tokio::test]
    async fn an_episode_keeps_its_store_language_picture_and_date() {
        let db = Database::new_in_memory().await.unwrap();
        let full = catalog(serde_json::json!({
            "asin": "E1", "title": "Episode", "language": "english",
            "release_date": "2024-01-02", "product_images": {"500": "https://e/pic.jpg"}
        }));
        assert!(import_one_episode(&db, &full, "uk").await.unwrap());

        let sparse = catalog(serde_json::json!({"asin": "E1", "title": "Episode"}));
        assert!(!import_one_episode(&db, &sparse, "uk").await.unwrap());

        let row: (String, Option<String>, Option<String>, Option<String>, Option<NaiveDate>) =
            sqlx::query_as(
                "SELECT locale, language, picture_id, picture_large, date_published \
                 FROM Books WHERE audible_product_id = 'E1'",
            )
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(
            row,
            (
                "uk".to_string(),
                Some("English".to_string()),
                Some("https://e/pic.jpg".to_string()),
                Some("https://e/pic.jpg".to_string()),
                NaiveDate::from_ymd_opt(2024, 1, 2)
            ),
            "the locale is the store, and a sparse answer erases nothing"
        );
    }

    /// #24: an account id in a message about a sync is masked.
    #[tokio::test]
    async fn removal_errors_do_not_name_the_account() {
        let db = Database::new_in_memory().await.unwrap();
        let error = client()
            .remove_plus_title_from_library(&db, "someone@example.com", "B1")
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("someone@example.com"), "{error}");
        assert!(error.contains("s***@e***.com"), "{error}");
    }
}
