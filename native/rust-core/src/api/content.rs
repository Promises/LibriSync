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

//! Content metadata and catalog queries
//!
//! # Reference C# Sources
//! - **External: `AudibleApi/Api.cs`** - GetCatalogProductAsync(asin, responseGroups), GetCatalogProductsAsync(asins)
//! - **External: `AudibleApi/Common/ContentMetadata.cs`** - ContentMetadata, ChapterInfo, Chapter structures
//! - **External: `AudibleApi/Common/Item.cs`** - CatalogProduct (richer than LibraryItem)
//! - **`FileLiberator/AudioDecodable.cs`** - Content URL resolution
//! - **`AaxDecrypter/AudiobookDownloadBase.cs`** - Content metadata for downloads
//! - **`AudibleUtilities/ApiExtended.cs`** - GetCatalogProductsAsync batch query (lines 200-223)
//!
//! # Key Functionality
//! - Fetch detailed product information by ASIN
//! - Get chapter/section information with timestamps
//! - Query available quality tiers and codecs
//! - Get content URLs (download, streaming)
//! - Batch product queries for episodes/series
//!
//! # Catalog API Endpoints
//!
//! ## Single Product Query
//! **GET** `/1.0/catalog/products/{asin}`
//!
//! Query parameters:
//! - `response_groups` - Comma-separated list:
//!   - `product_desc` - Description, publisher, release date
//!   - `product_attrs` - Runtime, language, ASIN
//!   - `media` - Available formats and URLs
//!   - `relationships` - Series, episodes, parent/child
//!   - `rating` - Customer ratings and review count
//!   - `contributors` - Authors, narrators
//!   - `series` - Series information
//!   - `product_extended_attrs` - Extended attributes
//!   - `product_plans` - Subscription plan availability
//!   - `provided_review` - User's own review
//! - `image_sizes` - Comma-separated sizes (e.g., "500,1024")
//!
//! ## Batch Product Query
//! **GET** `/1.0/catalog/products`
//!
//! Query parameters:
//! - `asin` - Comma-separated list of ASINs (max 50 per request)
//! - `response_groups` - Same as single product
//! - `image_sizes` - Same as single product
//!
//! Reference: ApiExtended.cs:206 - Uses CatalogOptions.ResponseGroupOptions for batch queries
//!
//! # Content Metadata Endpoint
//! **GET** `/1.0/content/{asin}/metadata`
//!
//! Returns:
//! - Chapter information (title, start offset, duration)
//! - Content reference (ACR, SKU, version, codec)
//! - Brand intro/outro durations (Audible branding audio)
//! - Runtime length
//!
//! Reference: DownloadOptions.Factory.cs:33 - api.GetContentMetadataAsync()

use crate::api::client::AudibleClient;
use crate::error::{LibationError, Result};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

fn default_on_null<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// A contributor list, cleaned: a `null` list and `null` entries are dropped, and so are
/// people without a name (Libation 09e610fe `ContributorSanitizer`; the library side does
/// the same in `api/library.rs::people`). One `null` used to fail the whole product.
fn contributors<'de, D>(deserializer: D) -> std::result::Result<Vec<Contributor>, D::Error>
where
    D: Deserializer<'de>,
{
    let list = Option::<Vec<Option<Contributor>>>::deserialize(deserializer)?.unwrap_or_default();
    Ok(list
        .into_iter()
        .flatten()
        .filter(|person| !person.name.trim().is_empty())
        .collect())
}

fn optional_i32_from_string_or_number<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<i32>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(value) = value else {
        return Ok(None);
    };

    // A number that doesn't fit is `None`, never wrapped: `as i32` turned a sentinel
    // such as 4294967297 into a plausible-looking 1 (Libation 67b476ea). Anything too
    // big for an i32 is past `MaxPlausibleSeriesOrder` anyway.
    match value {
        serde_json::Value::Number(number) => {
            Ok(number.as_i64().and_then(|value| i32::try_from(value).ok()))
        }
        serde_json::Value::String(value) => Ok(value.trim().parse::<i32>().ok()),
        _ => Ok(None),
    }
}

/// An `i32` that may be missing, `null`, a numeric string or out of range: all but a
/// usable number read as 0, rather than failing the product.
fn i32_or_zero<'de, D>(deserializer: D) -> std::result::Result<i32, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(optional_i32_from_string_or_number(deserializer)?.unwrap_or(0))
}

/// `false` for a missing, `null` or non-boolean value, rather than a failed product.
fn bool_or_false<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(matches!(
        Option::<serde_json::Value>::deserialize(deserializer)?,
        Some(serde_json::Value::Bool(true))
    ))
}

/// A product title, with the library import's `[blank title]` stand-in for a missing,
/// `null` or blank one (Libation's `BookValidator` placeholder). A strict `String` used
/// to drop the whole episode instead.
fn catalog_title<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let title = optional_string_from_any(deserializer)?.unwrap_or_default();
    Ok(if title.trim().is_empty() { crate::api::library::blank_title() } else { title })
}

fn blank_catalog_title() -> String {
    crate::api::library::blank_title()
}

/// A `YYYY-MM-DD` date (anything after the date is ignored); `None` for anything else.
fn lenient_date<'de, D>(deserializer: D) -> std::result::Result<Option<NaiveDate>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(optional_string_from_any(deserializer)?.and_then(|text| {
        let text = text.trim();
        NaiveDate::parse_from_str(text.get(..10).unwrap_or(text), "%Y-%m-%d").ok()
    }))
}

/// An RFC 3339 timestamp; `None` for anything else.
fn lenient_datetime<'de, D>(deserializer: D) -> std::result::Result<Option<DateTime<Utc>>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(optional_string_from_any(deserializer)?.and_then(|text| {
        DateTime::parse_from_rfc3339(text.trim()).ok().map(|dt| dt.with_timezone(&Utc))
    }))
}

fn optional_i64_from_string_or_number<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<serde_json::Value>::deserialize(deserializer)? {
        Some(serde_json::Value::Number(number)) => Ok(number.as_i64()),
        Some(serde_json::Value::String(value)) => Ok(value.trim().parse::<i64>().ok()),
        _ => Ok(None),
    }
}

fn optional_string_from_any<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(value) = value else {
        return Ok(None);
    };

    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(value) => Ok(Some(value)),
        serde_json::Value::Number(value) => Ok(Some(value.to_string())),
        serde_json::Value::Bool(value) => Ok(Some(value.to_string())),
        _ => Ok(None),
    }
}

// ============================================================================
// CORE TYPES - DRM and Codecs
// ============================================================================

/// DRM type for audiobook content
/// Reference: AudibleApi.Common.DrmType, DownloadOptions.cs:40, DownloadOptions.cs:69-76
///
/// C# enum values:
/// - `Adrm` - Audible DRM (AAX and AAXC formats)
/// - `Widevine` - Widevine DRM (MPEG-DASH format)
/// - `Mpeg` and other values indicate unencrypted content
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DrmType {
    /// Audible DRM (AAX/AAXC format)
    /// - AAX: Legacy format with 4-byte activation bytes
    /// - AAXC: Current format with 16-byte key pairs
    #[serde(rename = "Adrm")]
    Adrm,

    /// Widevine DRM (MPEG-DASH format)
    /// Requires Widevine CDM for decryption
    #[serde(rename = "Widevine")]
    Widevine,

    /// Plain MPEG audio, used by podcast episodes
    #[serde(rename = "Mpeg")]
    Mpeg,

    /// No DRM (unencrypted MP3 or M4B)
    /// Some older audiobooks or podcasts
    #[serde(rename = "None")]
    None,
}

impl DrmType {
    /// Check if content is encrypted
    pub fn is_encrypted(&self) -> bool {
        matches!(self, DrmType::Adrm | DrmType::Widevine)
    }

    /// Check if content requires activation bytes (AAX)
    pub fn requires_activation_bytes(&self) -> bool {
        matches!(self, DrmType::Adrm)
    }

    /// Check if content uses Widevine CDM
    pub fn is_widevine(&self) -> bool {
        matches!(self, DrmType::Widevine)
    }

    /// The name Audible uses for this DRM type in query strings and JSON (the
    /// reference formats the enum by name: `drm_type={drmType.Value}`).
    pub fn api_name(&self) -> &'static str {
        match self {
            DrmType::Adrm => "Adrm",
            DrmType::Widevine => "Widevine",
            DrmType::Mpeg => "Mpeg",
            DrmType::None => "None",
        }
    }
}

/// Which recording of a title to ask the content-metadata endpoint about: the one a
/// licence was granted for. Without it the endpoint describes Audible's default
/// version, whose chapters may not fit the file actually downloaded.
/// Reference: AudibleApi/ApiUnauthenticated.Content.cs:14-28 (`drmType` and `acr` must
/// be given together, which this type enforces).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentVersion<'a> {
    pub drm_type: DrmType,
    pub acr: &'a str,
    /// Sent as 0 when the licence gave none: Libation passes the reference's
    /// `FileVersion`, a non-nullable `long`, so its request always carries one.
    pub file_version: Option<i64>,
}

impl<'a> ContentVersion<'a> {
    /// The version a licence was granted for, when its content reference names one.
    pub fn of(drm_type: DrmType, reference: Option<&'a ContentReference>) -> Option<Self> {
        let reference = reference?;
        let acr = reference.acr.as_deref().map(str::trim).filter(|a| !a.is_empty())?;
        Some(Self { drm_type, acr, file_version: reference.file_version })
    }
}

/// Path and query of the content-metadata request for `asin`, optionally for one
/// version. Reference: AudibleApi/ApiUnauthenticated.Content.cs:14-28 (6d315bb, same at
/// master), as Libation calls it: `acr`, `drm_type` and `file_version` together, the
/// `acr` unencoded.
pub fn content_metadata_path(asin: &str, version: Option<ContentVersion<'_>>) -> String {
    // Without response_groups this endpoint returns a bare envelope — no chapters, no
    // content reference — and the caller silently gets nothing.
    let mut path = format!(
        "/1.0/content/{}/metadata?response_groups=chapter_info,content_reference&chapter_titles_type=Tree",
        asin.trim().to_ascii_uppercase()
    );
    if let Some(version) = version {
        path.push_str("&acr=");
        path.push_str(&query_value(version.acr));
        path.push_str("&drm_type=");
        path.push_str(version.drm_type.api_name());
        path.push_str(&format!("&file_version={}", version.file_version.unwrap_or(0)));
    }
    path
}

/// `value` as the reference interpolates it — unencoded — for every character a real
/// ACR uses (`CR!` and alphanumerics). Anything that would end or split the query
/// (`&`, `#`, `=`, space, …) is percent-encoded instead of being sent raw.
fn query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~' | '!') {
            out.push(c);
        } else {
            out.push_str(&urlencoding::encode(c.encode_utf8(&mut [0u8; 4])));
        }
    }
    out
}

/// Audio codec types
/// Reference: AudibleApi.Codecs, DownloadOptions.Factory.cs:72-74
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    /// AAC Low Complexity (standard AAC)
    #[serde(rename = "AAC_LC")]
    AacLc,

    /// Extended HE-AAC (high efficiency)
    #[serde(rename = "xHE_AAC")]
    XHeAac,

    /// Enhanced AC-3 (spatial audio)
    #[serde(rename = "EC_3")]
    Ec3,

    /// AC-4 (advanced spatial audio)
    /// Reference: DownloadOptions.Factory.cs:77 - AC_4 check for lossy conversion
    #[serde(rename = "AC_4")]
    Ac4,

    /// MP3 (legacy format)
    #[serde(rename = "MP3")]
    Mp3,
}

/// Download quality tiers
/// Reference: ApiExtended.cs batch query, DownloadOptions.Factory.cs:59
///
/// C# enum: DownloadQuality (Normal, High, Extreme)
/// API values: "Normal", "High", "Extreme"
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadQuality {
    /// Low quality (~32 kbps AAC)
    #[serde(rename = "Low")]
    Low,

    /// Normal quality (~64 kbps AAC)
    #[serde(rename = "Normal")]
    Normal,

    /// High quality (~128 kbps AAC)
    #[serde(rename = "High")]
    High,

    /// Extreme quality (highest available)
    /// May include spatial audio formats
    #[serde(rename = "Extreme")]
    Extreme,
}

/// Chapter title nesting type
/// Reference: DownloadOptions.Factory.cs:80 - ChapterTitlesType.Tree
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChapterTitlesType {
    /// Flat chapter list (no nesting)
    #[serde(rename = "Flat")]
    Flat,

    /// Tree structure (chapters can have sub-chapters)
    /// Reference: DownloadOptions.Factory.cs:182-289 - flattenChapters() function
    #[serde(rename = "Tree")]
    Tree,
}

// ============================================================================
// CONTENT STRUCTURES
// ============================================================================

/// Chapter information with timing
/// Reference: AudibleApi.Common.Chapter, DownloadOptions.Factory.cs:257-289
///
/// C# properties:
/// - Title (string)
/// - StartOffsetMs (long)
/// - StartOffsetSec (int)
/// - LengthMs (long)
/// - Chapters (List<Chapter>?) - For hierarchical chapters
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chapter {
    /// Chapter title
    #[serde(default)]
    pub title: String,

    /// Start offset in milliseconds from beginning of audiobook
    #[serde(rename = "start_offset_ms", default)]
    pub start_offset_ms: i64,

    /// Start offset in seconds (convenience field)
    #[serde(rename = "start_offset_sec", default)]
    pub start_offset_sec: i32,

    /// Chapter duration in milliseconds
    #[serde(rename = "length_ms", default)]
    pub length_ms: i64,

    /// Nested chapters (for hierarchical structure)
    /// Reference: DownloadOptions.Factory.cs:182-289 - flattenChapters handles nesting
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapters: Option<Vec<Chapter>>,
}

/// Chapter information container
/// Reference: AudibleApi.Common.ChapterInfo, DownloadOptions.cs:22
///
/// C# properties:
/// - BrandIntroDurationMs (int)
/// - BrandOutroDurationMs (int)
/// - Chapters (List<Chapter>)
/// - IsAccurate (bool)
/// - RuntimeLengthMs (long)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterInfo {
    /// Audible brand intro duration (in milliseconds)
    /// Can be stripped if configured
    #[serde(rename = "brandIntroDurationMs", default)]
    pub brand_intro_duration_ms: i32,

    /// Audible brand outro duration (in milliseconds)
    /// Can be stripped if configured
    #[serde(rename = "brandOutroDurationMs", default)]
    pub brand_outro_duration_ms: i32,

    /// List of chapters
    #[serde(rename = "chapters", default)]
    pub chapters: Vec<Chapter>,

    /// Whether chapter timing is accurate
    /// Sometimes Audible provides inaccurate chapter metadata
    /// Reference: DownloadOptions.Factory.cs:29-35 - metadata comparison
    ///
    /// Audible is genuinely inconsistent here: the brand-duration fields are camelCase
    /// while these two are snake_case (`AudibleApi.Common/MetadataDtoV10.generated.cs:33-40`).
    /// Accept either spelling rather than betting on one — a present-but-unparseable
    /// `chapter_info` fails the whole licence, not just the chapters.
    #[serde(rename = "is_accurate", alias = "isAccurate", default)]
    pub is_accurate: bool,

    /// Total runtime in milliseconds
    #[serde(rename = "runtime_length_ms", alias = "runtimeLengthMs", default)]
    pub runtime_length_ms: i64,

    /// Total runtime in seconds, as sent alongside the millisecond value.
    #[serde(rename = "runtime_length_sec", alias = "runtimeLengthSec", default)]
    pub runtime_length_sec: i64,
}

/// Content reference with DRM information
/// Reference: AudibleApi.Common.ContentReference, DownloadOptions.cs:41
///
/// C# properties:
/// - Acr (string) - Audible Content Reference
/// - Sku (string) - Stock Keeping Unit
/// - Version (string) - Content version
/// - Codec (Codec) - Audio codec
///
/// Every field is optional and lenient: Audible omits parts of this block for some
/// titles, and a missing `sku` — or a number where a string was expected — must not
/// fail the whole licence (every download would break). Strings accept numbers and
/// booleans as their text; numbers accept numeric strings. The reference DTO types
/// them as strings too (`AudibleApi.Common/MetadataDtoV10.generated.cs:61-86`), including `codec` as a
/// plain string — its values ("LC_128_44100_stereo", "aac", …) do not match the codec
/// names used when *requesting* a license.
///
/// Equality compares every field, as the reference's `record ContentReference` does:
/// it is how a licence and a content-metadata response are recognised as the same
/// recording (`FileLiberator/DownloadOptions.Factory.cs`, `GetDownloadLicenseAsync`).
/// So every field the reference declares is declared here, even ones nothing reads.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ContentReference {
    /// Audible Content Reference (unique content identifier)
    #[serde(rename = "acr", default, deserialize_with = "optional_string_from_any")]
    pub acr: Option<String>,

    /// The title's ASIN.
    #[serde(rename = "asin", default, deserialize_with = "optional_string_from_any")]
    pub asin: Option<String>,

    /// Container/DRM format, e.g. `AAX_44_128`, `MPEG`.
    #[serde(rename = "content_format", default, deserialize_with = "optional_string_from_any")]
    pub content_format: Option<String>,

    /// Version of this recording's file. Audible sends it as a string; the reference
    /// parses it into a number, so `"3"` and `3` compare equal here too.
    #[serde(
        rename = "file_version",
        default,
        deserialize_with = "optional_i64_from_string_or_number"
    )]
    pub file_version: Option<i64>,

    /// Playback tempo of the recording (`"1.0"`).
    #[serde(rename = "tempo", default, deserialize_with = "optional_string_from_any")]
    pub tempo: Option<String>,

    /// Stock Keeping Unit
    #[serde(rename = "sku", default, deserialize_with = "optional_string_from_any")]
    pub sku: Option<String>,

    /// Content version (for tracking updates)
    #[serde(rename = "version", default, deserialize_with = "optional_string_from_any")]
    pub version: Option<String>,

    /// Audio codec, as reported by Audible.
    #[serde(rename = "codec", default, deserialize_with = "optional_string_from_any")]
    pub codec: Option<String>,

    /// Size of the encrypted asset, when reported.
    #[serde(
        rename = "content_size_in_bytes",
        default,
        deserialize_with = "optional_i64_from_string_or_number"
    )]
    pub content_size_in_bytes: Option<i64>,

    /// Marketplace the content is served from.
    #[serde(rename = "marketplace", default, deserialize_with = "optional_string_from_any")]
    pub marketplace: Option<String>,
}

/// Content URL information
/// Reference: DownloadOptions.cs:61-62 - ContentMetadata.ContentUrl.OfflineUrl
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentUrl {
    /// URL for offline download
    /// This is the CDN URL for downloading the encrypted audiobook file
    #[serde(rename = "offline_url")]
    pub offline_url: Option<String>,

    /// URL for streaming playback
    #[serde(rename = "streaming_url")]
    pub streaming_url: Option<String>,
}

/// Complete content metadata
/// Reference: AudibleApi.Common.ContentMetadata, DownloadOptions.cs:41
///
/// C# properties:
/// - ChapterInfo (ChapterInfo)
/// - ContentReference (ContentReference)
/// - ContentUrl (ContentUrl)
///
/// Note: Different API endpoints return different subsets:
/// - /1.0/content/{asin}/metadata - Returns all fields
/// - /1.0/content/{asin}/licenserequest - Returns only content_url
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContentMetadata {
    /// Chapter information with timing
    /// Only present in full metadata endpoint, not in license response
    #[serde(rename = "chapter_info", skip_serializing_if = "Option::is_none")]
    pub chapter_info: Option<ChapterInfo>,

    /// Content reference with codec/version info
    /// Only present in full metadata endpoint, not in license response
    #[serde(rename = "content_reference", skip_serializing_if = "Option::is_none")]
    pub content_reference: Option<ContentReference>,

    /// Download and streaming URLs. Absent on a denied or partial license — the
    /// reference DTO types it nullable too (`ContentMetadata.ContentUrl`).
    #[serde(rename = "content_url", default)]
    pub content_url: Option<ContentUrl>,
}

// ============================================================================
// CATALOG PRODUCT (Richer than LibraryItem)
// ============================================================================

/// Contributor information (author, narrator, etc.)
/// Reference: AudibleApi.Common.Contributor
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Contributor {
    /// Contributor's unique ID
    #[serde(rename = "asin", default, deserialize_with = "default_on_null")]
    pub asin: String,

    /// Display name
    #[serde(rename = "name", default, deserialize_with = "default_on_null")]
    pub name: String,

    /// Role (author, narrator, etc.)
    #[serde(rename = "role", default, deserialize_with = "default_on_null")]
    pub role: String,
}

/// Product rating information
/// Reference: AudibleApi.Common.Rating
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rating {
    /// Overall rating (0.0 - 5.0)
    #[serde(rename = "overall_distribution")]
    pub overall_distribution: Option<RatingDistribution>,

    /// Number of reviews
    #[serde(rename = "num_reviews", default, deserialize_with = "default_on_null")]
    pub num_reviews: i32,
}

/// Rating distribution details
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RatingDistribution {
    /// Average rating
    #[serde(
        rename = "average_rating",
        default,
        deserialize_with = "default_on_null"
    )]
    pub average_rating: f32,

    /// Display stars (formatted string like "4.5 out of 5 stars")
    #[serde(
        rename = "display_stars",
        default,
        deserialize_with = "optional_string_from_any"
    )]
    pub display_stars: Option<String>,
}

/// Series information
/// Reference: AudibleApi.Common.Series
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Series {
    /// Series ASIN
    #[serde(rename = "asin", default, deserialize_with = "default_on_null")]
    pub asin: String,

    /// Series title
    #[serde(rename = "title", default, deserialize_with = "default_on_null")]
    pub title: String,

    /// Book's position in series (e.g., "1", "2.5")
    #[serde(
        rename = "sequence",
        default,
        deserialize_with = "optional_string_from_any"
    )]
    pub sequence: Option<String>,
}

/// Relationship to other products (series, episodes)
/// Reference: AudibleApi.Common.Relationship, ApiExtended.cs:106-116
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Relationship {
    /// Related product ASIN
    #[serde(rename = "asin", default, deserialize_with = "default_on_null")]
    pub asin: String,

    /// Relationship type (e.g., "episode", "season", "series")
    /// Reference: ApiExtended.cs:112 - RelationshipType.Episode
    #[serde(
        rename = "relationship_type",
        default,
        deserialize_with = "default_on_null"
    )]
    pub relationship_type: String,

    /// Relationship to product (e.g., "parent", "child")
    /// Reference: ApiExtended.cs:107, 111 - RelationshipToProduct enum
    #[serde(
        rename = "relationship_to_product",
        default,
        deserialize_with = "default_on_null"
    )]
    pub relationship_to_product: String,

    /// Sort order for episodes. `None` when missing or too big for an `i32` (a sentinel).
    /// Reference: ApiExtended.cs:259 - parent.Relationships[].Sort
    #[serde(
        rename = "sort",
        default,
        deserialize_with = "optional_i32_from_string_or_number"
    )]
    pub sort: Option<i32>,

    /// Position as text ("3", "1-6"), the fallback when `sort` is unusable.
    /// Reference: ApiExtended.cs `UsableRelationshipOrder` (Relationship.Sequence).
    #[serde(rename = "sequence", default, deserialize_with = "optional_string_from_any")]
    pub sequence: Option<String>,
}

/// Detailed product information from catalog
/// Reference: AudibleApi.Common.Item (CatalogProduct), ApiExtended.cs:206-210
///
/// This is richer than LibraryItem and includes:
/// - Full product description
/// - Publisher information
/// - Detailed ratings
/// - Editorial reviews
/// - Series relationships
/// - Episode information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogProduct {
    /// Audible product ID (ASIN)
    #[serde(rename = "asin")]
    pub asin: String,

    /// Product title; `[blank title]` when Audible sent none.
    #[serde(rename = "title", default = "blank_catalog_title", deserialize_with = "catalog_title")]
    pub title: String,

    /// Subtitle (if any)
    #[serde(
        rename = "subtitle",
        default,
        deserialize_with = "optional_string_from_any"
    )]
    pub subtitle: Option<String>,

    /// Full product description/summary
    #[serde(
        rename = "publisher_summary",
        default,
        deserialize_with = "optional_string_from_any"
    )]
    pub publisher_summary: Option<String>,

    /// Publisher name
    #[serde(
        rename = "publisher_name",
        default,
        deserialize_with = "optional_string_from_any"
    )]
    pub publisher_name: Option<String>,

    /// Release date
    #[serde(rename = "release_date", default, deserialize_with = "lenient_date")]
    pub release_date: Option<NaiveDate>,

    /// Runtime in minutes (0 when missing or `null`, as upstream's `LengthInMinutes`)
    #[serde(rename = "runtime_length_min", default, deserialize_with = "i32_or_zero")]
    pub runtime_length_min: i32,

    /// Content language (e.g., "english", "spanish")
    #[serde(rename = "language", default, deserialize_with = "default_on_null")]
    pub language: String,

    /// Format type (e.g., "unabridged", "abridged")
    #[serde(rename = "format_type", default, deserialize_with = "default_on_null")]
    pub format_type: String,

    /// Authors, narrators, etc.
    #[serde(rename = "authors", default, deserialize_with = "contributors")]
    pub authors: Vec<Contributor>,

    /// Narrators
    #[serde(rename = "narrators", default, deserialize_with = "contributors")]
    pub narrators: Vec<Contributor>,

    /// Customer ratings
    #[serde(rename = "rating")]
    pub rating: Option<Rating>,

    /// Series information
    #[serde(rename = "series", default, deserialize_with = "default_on_null")]
    pub series: Vec<Series>,

    /// Relationships to other products
    /// Used for episodes/series parent-child relationships
    /// Reference: ApiExtended.cs:106-116 - Episode and parent ASIN extraction
    #[serde(
        rename = "relationships",
        default,
        deserialize_with = "default_on_null"
    )]
    pub relationships: Vec<Relationship>,

    /// Product URL (cover image)
    #[serde(rename = "product_images")]
    pub product_images: Option<HashMap<String, String>>,

    /// Episode number (for podcast episodes)
    /// Reference: ApiExtended.cs:257 - child.EpisodeNumber
    /// `None` when missing, not a number, or too big for an `i32` (a sentinel).
    #[serde(
        rename = "episode_number",
        default,
        deserialize_with = "optional_i32_from_string_or_number"
    )]
    pub episode_number: Option<i32>,

    /// Publication date (for podcasts/episodes)
    /// Reference: ApiExtended.cs:253 - OrderBy(i => i.PublicationDateTime)
    #[serde(rename = "publication_datetime", default, deserialize_with = "lenient_datetime")]
    pub publication_datetime: Option<DateTime<Utc>>,

    /// Whether this is a series parent
    /// Reference: ApiExtended.cs:103, 145 - i.IsSeriesParent
    #[serde(rename = "is_series_parent", default, deserialize_with = "bool_or_false")]
    pub is_series_parent: bool,

    /// Whether this is an episode (podcast episode or series child)
    /// Reference: ApiExtended.cs:102, 147 - i.IsEpisodes
    #[serde(rename = "is_episode", default, deserialize_with = "bool_or_false")]
    pub is_episode: bool,

    /// Audible's delivery type ("PodcastEpisode", "PodcastSeason", "PodcastParent", ...).
    #[serde(
        rename = "content_delivery_type",
        default,
        deserialize_with = "optional_string_from_any"
    )]
    pub content_delivery_type: Option<String>,
}

impl CatalogProduct {
    /// A podcast **season**: a grouping node with no audio of its own. Audible lists
    /// seasons as children of a podcast next to its episodes; upstream keeps only
    /// `IsSeriesParent || IsEpisodes` products, which excludes them
    /// (ApiExtended.cs `readAllAsinsAsync`). Recognised by its delivery type, or by a
    /// season link to its parent without an episode link (AudibleApi `Item.IsEpisodes` /
    /// `IsSeriesParent`). A product with no relationships at all is not called a season:
    /// a sparse episode answer looks like that too.
    pub fn is_season(&self) -> bool {
        if self
            .content_delivery_type
            .as_deref()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("PodcastSeason"))
        {
            return true;
        }
        let parent_link = |kind: &str| {
            self.relationships.iter().any(|r| {
                r.relationship_to_product.eq_ignore_ascii_case("parent")
                    && r.relationship_type.eq_ignore_ascii_case(kind)
            })
        };
        parent_link("season") && !parent_link("episode")
    }
}

/// One answer of the batch catalogue request: the products that could be read, and
/// those that arrived but could not, each as `"ASIN: reason"`.
#[derive(Debug, Default)]
pub struct CatalogBatch {
    pub products: Vec<CatalogProduct>,
    pub unreadable: Vec<String>,
}

/// Read one catalogue product (the `product` object of a single-product answer).
pub(crate) fn parse_catalog_product(product_json: serde_json::Value) -> Result<CatalogProduct> {
    serde_json::from_value(product_json.clone()).map_err(|e| LibationError::InvalidApiResponse {
        message: format!("Failed to parse catalog product: {}", e),
        response_body: Some(product_json.to_string()),
    })
}

/// Read each product of a batch answer on its own: one unreadable product is reported
/// with its ASIN and costs only itself.
fn parse_catalog_products(products_json: &[serde_json::Value]) -> CatalogBatch {
    let mut batch = CatalogBatch {
        products: Vec::with_capacity(products_json.len()),
        unreadable: Vec::new(),
    };
    for product_value in products_json {
        match serde_json::from_value(product_value.clone()) {
            Ok(product) => batch.products.push(product),
            Err(e) => {
                let asin = product_value
                    .get("asin")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("<unknown asin>");
                batch.unreadable.push(format!("{asin}: {e}"));
            }
        }
    }
    batch
}

// ============================================================================
// API FUNCTIONS
// ============================================================================

impl AudibleClient {
    /// Get detailed product information by ASIN
    ///
    /// # Reference
    /// C# method: `Api.GetCatalogProductAsync(asin, responseGroups)`
    /// Location: AudibleApi/Api.cs (external package)
    ///
    /// # Endpoint
    /// `GET /1.0/catalog/products/{asin}`
    ///
    /// # Arguments
    /// * `asin` - Audible product ID
    ///
    /// # Returns
    /// Detailed catalog product information
    ///
    /// # Errors
    /// - `ApiRequestFailed` - API request failed (network, 4xx, 5xx errors)
    /// - `InvalidApiResponse` - Response parsing failed
    /// - `RecordNotFound` - Product not found (404)
    ///
    /// # Example
    /// ```rust,no_run
    /// # use rust_core::api::client::AudibleClient;
    /// # use rust_core::api::auth::Account;
    /// # async fn example() -> rust_core::error::Result<()> {
    /// let account = Account::new("user@example.com".to_string())?;
    /// let client = AudibleClient::new(account)?;
    /// let product = client.get_catalog_product("B002V5D7B0").await?;
    /// println!("Title: {}", product.title);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn get_catalog_product(&self, asin: &str) -> Result<CatalogProduct> {
        let product_json = self.fetch_catalog_product_json(asin).await?;
        parse_catalog_product(product_json)
    }

    /// The `product` object of a single-product catalogue answer, unparsed, so a caller
    /// can tell "Audible did not return it" (an error here) from "it arrived but could
    /// not be read" ([`parse_catalog_product`] failing).
    pub(crate) async fn fetch_catalog_product_json(&self, asin: &str) -> Result<serde_json::Value> {
        let endpoint = format!("/1.0/catalog/products/{}", asin);

        // Include all response groups for complete product information
        // Reference: ApiExtended.cs:206-210 - CatalogOptions.ResponseGroupOptions
        let response_groups = vec![
            "rating",
            "media",
            "relationships",
            "product_desc",
            "contributors",
            "provided_review",
            "product_plans",
            "series",
            "category_ladders",
            "product_extended_attrs",
        ]
        .join(",");

        let params = vec![
            ("response_groups", response_groups),
            ("image_sizes", "500".to_string()),
        ];

        // Build query string
        let query_string = params
            .iter()
            .map(|(k, v)| format!("{}={}", k, urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&");

        let url = format!("{}?{}", endpoint, query_string);

        // Make request using client's retry logic
        let response: serde_json::Value = self.get(&url).await?;

        // Parse response
        // The API wraps the product in a "product" field
        match response {
            serde_json::Value::Object(mut fields) if fields.contains_key("product") => {
                Ok(fields.remove("product").unwrap_or_default())
            }
            other => Err(LibationError::InvalidApiResponse {
                message: "Missing 'product' field in response".to_string(),
                response_body: Some(other.to_string()),
            }),
        }
    }

    /// Get multiple products in a single batch request
    ///
    /// # Reference
    /// C# method: `Api.GetCatalogProductsAsync(asins, responseGroups)`
    /// Location: ApiExtended.cs:200-223 - getProductsAsync() for episode batching
    ///
    /// # Endpoint
    /// `GET /1.0/catalog/products?asins=A,B,C`
    ///
    /// # Arguments
    /// * `asins` - List of Audible product IDs (max 50 per request)
    ///
    /// # Returns
    /// Vector of catalog products (may be fewer than requested if some ASINs are invalid)
    ///
    /// # Errors
    /// - `ApiRequestFailed` - API request failed
    /// - `InvalidApiResponse` - Response parsing failed
    /// - `InvalidInput` - Too many ASINs (>50)
    ///
    /// # Example
    /// ```rust,no_run
    /// # use rust_core::api::client::AudibleClient;
    /// # use rust_core::api::auth::Account;
    /// # async fn example() -> rust_core::error::Result<()> {
    /// let account = Account::new("user@example.com".to_string())?;
    /// let client = AudibleClient::new(account)?;
    /// let asins = vec!["B002V5D7B0".to_string(), "B002V1O97Y".to_string()];
    /// let products = client.get_catalog_products_batch(asins).await?;
    /// println!("Retrieved {} products", products.len());
    /// # Ok(())
    /// # }
    /// ```
    pub async fn get_catalog_products_batch(
        &self,
        asins: Vec<String>,
    ) -> Result<Vec<CatalogProduct>> {
        let batch = self.get_catalog_products_batch_reporting(asins).await?;
        for failure in &batch.unreadable {
            log::warn!("catalogue product could not be read: {failure}");
        }
        Ok(batch.products)
    }

    /// [`Self::get_catalog_products_batch`], also returning the products that arrived
    /// but could not be read (with their ASIN), so a sync can report them instead of
    /// losing them silently.
    pub async fn get_catalog_products_batch_reporting(
        &self,
        asins: Vec<String>,
    ) -> Result<CatalogBatch> {
        // Validate batch size (max 50 per request)
        // Reference: ApiExtended.cs:24 - BatchSize = 50
        if asins.len() > crate::api::client::BATCH_SIZE {
            return Err(LibationError::invalid_input(format!(
                "Too many ASINs in batch: {} (max {})",
                asins.len(),
                crate::api::client::BATCH_SIZE
            )));
        }

        if asins.is_empty() {
            return Ok(CatalogBatch::default());
        }

        let endpoint = "/1.0/catalog/products";

        // Response groups for batch query
        // Reference: ApiExtended.cs:206-210
        let response_groups = vec![
            "rating",
            "media",
            "relationships",
            "product_desc",
            "contributors",
            "provided_review",
            "product_plans",
            "series",
            "category_ladders",
            "product_extended_attrs",
        ]
        .join(",");

        // Build query with comma-separated ASINs.
        let asin_param = asins.join(",");
        let params = vec![
            ("asins", asin_param),
            ("response_groups", response_groups),
            ("image_sizes", "500".to_string()),
        ];

        let query_string = params
            .iter()
            .map(|(k, v)| format!("{}={}", k, urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&");

        let url = format!("{}?{}", endpoint, query_string);

        let response: serde_json::Value = self.get(&url).await?;

        // Parse products array
        let products_json = response
            .get("products")
            .and_then(|p| p.as_array())
            .ok_or_else(|| LibationError::InvalidApiResponse {
                message: "Missing or invalid 'products' array in response".to_string(),
                response_body: Some(response.to_string()),
            })?;

        Ok(parse_catalog_products(products_json))
    }

    /// Get content metadata including chapter information
    ///
    /// # Reference
    /// C# method: `Api.GetContentMetadataAsync(asin)`
    /// Location: DownloadOptions.Factory.cs:33 - metadata endpoint for accurate chapters
    ///
    /// # Endpoint
    /// `GET /1.0/content/{asin}/metadata`
    ///
    /// # Arguments
    /// * `asin` - Audible product ID
    ///
    /// # Returns
    /// Content metadata with chapter timing and codec information
    ///
    /// # Errors
    /// - `ApiRequestFailed` - API request failed
    /// - `InvalidApiResponse` - Response parsing failed
    /// - `RecordNotFound` - Content metadata not found
    ///
    /// # Note
    /// This endpoint provides more accurate chapter information than the license request.
    /// Reference: DownloadOptions.Factory.cs:29-35 - Compares RuntimeLengthMs to verify accuracy
    ///
    /// # Example
    /// ```rust,no_run
    /// # use rust_core::api::client::AudibleClient;
    /// # use rust_core::api::auth::Account;
    /// # async fn example() -> rust_core::error::Result<()> {
    /// let account = Account::new("user@example.com".to_string())?;
    /// let client = AudibleClient::new(account)?;
    /// let metadata = client.get_content_metadata("B002V5D7B0").await?;
    /// if let Some(chapter_info) = metadata.chapter_info {
    ///     println!("Runtime: {} minutes", chapter_info.runtime_length_ms / 60000);
    ///     println!("Chapters: {}", chapter_info.chapters.len());
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn get_content_metadata(&self, asin: &str) -> Result<ContentMetadata> {
        self.get_content_metadata_for(asin, None).await
    }

    /// Content metadata for one version of a title (see [`ContentVersion`]), or for
    /// Audible's default version when `version` is `None`.
    /// Reference: AudibleApi/ApiUnauthenticated.Content.cs:14-28 (AudibleApi 6d315bb).
    pub async fn get_content_metadata_for(
        &self,
        asin: &str,
        version: Option<ContentVersion<'_>>,
    ) -> Result<ContentMetadata> {
        let endpoint = content_metadata_path(asin, version);

        // Sent without credentials, like upstream's
        // `ApiUnauthenticated.AdHocNonAuthenticatedGetAsync`: the endpoint is public, so it
        // neither counts against the account nor needs a token refresh. The query is
        // already in `endpoint`.
        const NO_QUERY: [(&str, &str); 0] = [];
        let response: serde_json::Value = self
            .get_unauthenticated(&endpoint, &NO_QUERY)
            .await?;

        // Parse metadata
        // The API may wrap in a "content_metadata" field or return directly
        let metadata_json = response.get("content_metadata").unwrap_or(&response);

        serde_json::from_value(metadata_json.clone()).map_err(|e| {
            LibationError::InvalidApiResponse {
                message: format!("Failed to parse content metadata: {}", e),
                response_body: Some(metadata_json.to_string()),
            }
        })
    }
}

// ============================================================================
// HELPER FUNCTIONS
// ============================================================================

/// Flatten hierarchical chapters into a flat list
///
/// # Reference
/// C# method: `DownloadOptions.flattenChapters(chapters, titleConcat)`
/// Location: DownloadOptions.Factory.cs:257-289
///
/// This function ports Libation's chapter flattening logic which combines nested
/// chapters (like "Book 1" -> "Part 1" -> "Chapter 1") into a flat list with
/// concatenated titles (e.g., "Book 1: Part 1: Chapter 1").
///
/// # Arguments
/// * `chapters` - Hierarchical chapter list
/// * `title_separator` - Separator for concatenating titles (e.g., ": ")
///                       If None, preserves hierarchy as separate chapters
///
/// # Returns
/// Flattened chapter list with concatenated titles
///
/// # Example
/// ```rust,ignore
/// let chapters = vec![/* nested chapters */];
/// let flat = flatten_chapters(chapters, Some(": "));
/// ```
pub fn flatten_chapters(chapters: Vec<Chapter>, title_separator: Option<&str>) -> Vec<Chapter> {
    let mut result = Vec::new();

    for chapter in chapters {
        if chapter.chapters.is_none() {
            // Leaf chapter - add directly
            result.push(chapter);
        } else if let Some(sep) = title_separator {
            // Has children and should concatenate titles
            let mut children = chapter.chapters.unwrap_or_default();

            // If parent chapter is short (<10 seconds), merge with first child
            // Reference: DownloadOptions.Factory.cs:272-278
            if chapter.length_ms < 10000 && !children.is_empty() {
                children[0].start_offset_ms = chapter.start_offset_ms;
                children[0].start_offset_sec = chapter.start_offset_sec;
                children[0].length_ms += chapter.length_ms;
            } else {
                // Parent is long enough - keep as separate chapter
                result.push(Chapter {
                    title: chapter.title.clone(),
                    start_offset_ms: chapter.start_offset_ms,
                    start_offset_sec: chapter.start_offset_sec,
                    length_ms: chapter.length_ms,
                    chapters: None,
                });
            }

            // Recursively flatten children and prepend parent title
            let flattened_children = flatten_chapters(children, Some(sep));
            for mut child in flattened_children {
                child.title = format!("{}{}{}", chapter.title, sep, child.title);
                result.push(child);
            }
        } else {
            // No separator - keep hierarchy
            result.push(chapter.clone());
            if let Some(children) = chapter.chapters {
                result.extend(flatten_chapters(children, None));
            }
        }
    }

    result
}

/// Combine opening and ending credits chapters
///
/// # Reference
/// C# method: `DownloadOptions.combineCredits(chapters)`
/// Location: DownloadOptions.Factory.cs:292-306
///
/// Merges "Opening Credits" and "End Credits" chapters into adjacent chapters
/// to avoid very short chapters that are just branding.
///
/// # Arguments
/// * `chapters` - Mutable chapter list
///
/// # Example
/// ```rust,ignore
/// let mut chapters = vec![/* chapters with credits */];
/// combine_credits(&mut chapters);
/// ```
pub fn combine_credits(chapters: &mut Vec<Chapter>) {
    // Combine "Opening Credits" with next chapter
    if chapters.len() > 1 && chapters[0].title == "Opening Credits" {
        chapters[1].start_offset_ms = chapters[0].start_offset_ms;
        chapters[1].start_offset_sec = chapters[0].start_offset_sec;
        chapters[1].length_ms += chapters[0].length_ms;
        chapters.remove(0);
    }

    // Combine "End Credits" with previous chapter
    if chapters.len() > 1 {
        let last_idx = chapters.len() - 1;
        if chapters[last_idx].title == "End Credits" {
            chapters[last_idx - 1].length_ms += chapters[last_idx].length_ms;
            chapters.remove(last_idx);
        }
    }
}

// ============================================================================
// TESTS
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_info_parses_the_field_names_audible_actually_sends() {
        // Audible mixes conventions in one object: camelCase brand durations, snake_case
        // runtime and accuracy (AudibleApi.Common/MetadataDtoV10.generated.cs:24-40).
        // Getting this wrong fails the *entire* licence, because a present-but-unparseable
        // chapter_info is an error, not a None.
        let live = serde_json::json!({
            "brandIntroDurationMs": 2043,
            "brandOutroDurationMs": 5061,
            "is_accurate": true,
            "runtime_length_ms": 21086000,
            "runtime_length_sec": 21086,
            "chapters": [
                {"title": "Opening Credits", "start_offset_ms": 0, "start_offset_sec": 0, "length_ms": 14379}
            ]
        });
        let info: ChapterInfo = serde_json::from_value(live).expect("live shape must parse");
        assert!(info.is_accurate);
        assert_eq!(info.runtime_length_ms, 21086000);
        assert_eq!(info.chapters.len(), 1);
        assert_eq!(info.chapters[0].title, "Opening Credits");

        // The camelCase spelling we used to require still parses, and a sparse object
        // must not fail either.
        let legacy = serde_json::json!({"isAccurate": false, "runtimeLengthMs": 42});
        let info: ChapterInfo = serde_json::from_value(legacy).expect("camelCase must parse");
        assert_eq!(info.runtime_length_ms, 42);

        let sparse = serde_json::json!({});
        serde_json::from_value::<ChapterInfo>(sparse).expect("a sparse object must not fail");
    }


    #[test]
    fn content_metadata_path_names_the_licensed_version() {
        let base = "/1.0/content/B0TEST/metadata?response_groups=chapter_info,content_reference&chapter_titles_type=Tree";
        assert_eq!(content_metadata_path(" b0test ", None), base);

        let reference = ContentReference {
            acr: Some("CR!ABC123".into()),
            file_version: Some(7),
            ..Default::default()
        };
        let version = ContentVersion::of(DrmType::Adrm, Some(&reference)).unwrap();
        assert_eq!(
            content_metadata_path("B0TEST", Some(version)),
            format!("{base}&acr=CR!ABC123&drm_type=Adrm&file_version=7")
        );

        // Like the reference (a non-nullable `long`), a missing file version is sent as 0.
        let no_file_version = ContentReference { file_version: None, ..reference.clone() };
        let version = ContentVersion::of(DrmType::Mpeg, Some(&no_file_version)).unwrap();
        assert_eq!(
            content_metadata_path("B0TEST", Some(version)),
            format!("{base}&acr=CR!ABC123&drm_type=Mpeg&file_version=0")
        );

        // The acr goes unencoded, as the reference sends it, unless a character would
        // break the query.
        let odd = ContentReference { acr: Some("CR!A&b=c #d".into()), ..reference.clone() };
        let version = ContentVersion::of(DrmType::Adrm, Some(&odd)).unwrap();
        assert_eq!(
            content_metadata_path("B0TEST", Some(version)),
            format!("{base}&acr=CR!A%26b%3Dc%20%23d&drm_type=Adrm&file_version=7")
        );

        // drm_type and acr go together: no acr, no version.
        let no_acr = ContentReference { acr: Some("  ".into()), ..reference };
        assert!(ContentVersion::of(DrmType::Adrm, Some(&no_acr)).is_none());
        assert!(ContentVersion::of(DrmType::Adrm, None).is_none());
    }

    #[test]
    fn content_reference_parses_every_field_and_compares_them_all() {
        let json = serde_json::json!({
            "acr": "CR!A", "asin": "B0TEST", "codec": "mp4a.40.2", "content_format": "AAX_44_128",
            "content_size_in_bytes": 123, "file_version": "3", "marketplace": "AF2M0KC94RCEA",
            "sku": "BK_1", "tempo": "1.0", "version": "2"
        });
        let a: ContentReference = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(a.file_version, Some(3));
        assert_eq!(a.content_format.as_deref(), Some("AAX_44_128"));
        assert_eq!(a.tempo.as_deref(), Some("1.0"));

        let mut numeric = json.clone();
        numeric["file_version"] = serde_json::json!(3);
        assert_eq!(serde_json::from_value::<ContentReference>(numeric).unwrap(), a);

        let mut other_tempo = json;
        other_tempo["tempo"] = serde_json::json!("1.5");
        assert_ne!(serde_json::from_value::<ContentReference>(other_tempo).unwrap(), a);

        // A sparse reference (the AAX fallback's) still parses.
        serde_json::from_value::<ContentReference>(serde_json::json!({"acr": "CR!A"})).unwrap();
    }

    /// A granted `licenserequest` answer, shaped as `AudibleApi.Common`'s
    /// `ContentLicenseDtoV10` and `MetadataDtoV10` describe it (the request asks for
    /// `last_position_heard,pdf_url,content_reference,chapter_info`).
    const GRANTED_LICENCE: &str = include_str!("../../test_fixtures/audible_license_granted.json");

    fn granted_licence_json() -> serde_json::Value {
        serde_json::from_str(GRANTED_LICENCE).unwrap()
    }

    fn parse_licence(json: &serde_json::Value) -> crate::api::license::ContentLicense {
        serde_json::from_value(json["content_license"].clone()).expect("the licence must parse")
    }

    #[test]
    fn a_granted_licence_parses_with_its_content_reference_and_chapters() {
        let licence = parse_licence(&granted_licence_json());
        assert_eq!(licence.drm_type, DrmType::Adrm);
        let metadata = &licence.content_metadata;
        let reference = metadata.content_reference.as_ref().unwrap();
        assert_eq!(reference.acr.as_deref(), Some("CR!0A1B2C3D4E5F60718293A4B5C6D7E8F9"));
        assert_eq!(reference.asin.as_deref(), Some("B0TESTASIN"));
        assert_eq!(reference.content_format.as_deref(), Some("AAX_44_128"));
        assert_eq!(reference.file_version, Some(3));
        assert_eq!(reference.content_size_in_bytes, Some(47_816_210));
        assert_eq!(reference.tempo.as_deref(), Some("1.0"));
        assert_eq!(reference.version.as_deref(), Some("2"));
        assert_eq!(reference.sku.as_deref(), Some("BK_TEST_000001"));

        let info = metadata.chapter_info.as_ref().unwrap();
        assert_eq!(info.brand_intro_duration_ms, 2043);
        assert_eq!(info.chapters.len(), 3);
        assert_eq!(info.chapters[1].chapters.as_ref().map(Vec::len), Some(2));
        assert!(metadata.content_url.as_ref().unwrap().offline_url.is_some());

        // The versioned metadata request built from it names exactly this recording.
        let version = ContentVersion::of(licence.drm_type, Some(reference)).unwrap();
        assert!(content_metadata_path("B0TESTASIN", Some(version)).ends_with(
            "&acr=CR!0A1B2C3D4E5F60718293A4B5C6D7E8F9&drm_type=Adrm&file_version=3"
        ));
    }

    #[test]
    fn numbers_where_the_reference_has_strings_do_not_fail_the_licence() {
        let strings = parse_licence(&granted_licence_json());
        let strings = strings.content_metadata.content_reference.unwrap();

        let mut json = granted_licence_json();
        let reference = &mut json["content_license"]["content_metadata"]["content_reference"];
        reference["version"] = serde_json::json!(2);
        reference["tempo"] = serde_json::json!(1.0);
        reference["file_version"] = serde_json::json!(3);
        reference["content_size_in_bytes"] = serde_json::json!("47816210");
        reference["sku"] = serde_json::json!(12345);
        reference["asin"] = serde_json::json!(42);
        reference["content_format"] = serde_json::json!(128);
        reference["acr"] = serde_json::json!(7);
        reference["codec"] = serde_json::json!(true);
        reference["marketplace"] = serde_json::json!(null);
        let licence = parse_licence(&json);
        let numbers = licence.content_metadata.content_reference.unwrap();
        assert_eq!(numbers.version.as_deref(), Some("2"));
        assert_eq!(numbers.tempo.as_deref(), Some("1.0"));
        assert_eq!(numbers.file_version, Some(3));
        assert_eq!(numbers.content_size_in_bytes, Some(47_816_210));
        assert_eq!(numbers.sku.as_deref(), Some("12345"));
        assert_eq!(numbers.asin.as_deref(), Some("42"));
        assert_eq!(numbers.content_format.as_deref(), Some("128"));
        assert_eq!(numbers.acr.as_deref(), Some("7"));
        assert_eq!(numbers.codec.as_deref(), Some("true"));
        assert_eq!(numbers.marketplace, None);

        // A number and its string form are the same recording: equality still holds.
        let mut same = granted_licence_json();
        let reference = &mut same["content_license"]["content_metadata"]["content_reference"];
        reference["version"] = serde_json::json!(2);
        reference["content_size_in_bytes"] = serde_json::json!("47816210");
        assert_eq!(parse_licence(&same).content_metadata.content_reference.unwrap(), strings);

        // A shape nothing can read (an object) is dropped, not fatal.
        let mut object = granted_licence_json();
        object["content_license"]["content_metadata"]["content_reference"]["tempo"] =
            serde_json::json!({"value": "1.0"});
        assert_eq!(parse_licence(&object).content_metadata.content_reference.unwrap().tempo, None);
    }

    #[test]
    fn test_drm_type_checks() {
        assert!(DrmType::Adrm.is_encrypted());
        assert!(DrmType::Widevine.is_encrypted());
        assert!(!DrmType::Mpeg.is_encrypted());
        assert!(!DrmType::None.is_encrypted());

        assert!(DrmType::Adrm.requires_activation_bytes());
        assert!(!DrmType::Widevine.requires_activation_bytes());

        assert!(DrmType::Widevine.is_widevine());
        assert!(!DrmType::Mpeg.is_widevine());
        assert!(!DrmType::Adrm.is_widevine());
    }

    #[test]
    fn test_flatten_chapters_simple() {
        let chapters = vec![
            Chapter {
                title: "Chapter 1".to_string(),
                start_offset_ms: 0,
                start_offset_sec: 0,
                length_ms: 60000,
                chapters: None,
            },
            Chapter {
                title: "Chapter 2".to_string(),
                start_offset_ms: 60000,
                start_offset_sec: 60,
                length_ms: 60000,
                chapters: None,
            },
        ];

        let flattened = flatten_chapters(chapters.clone(), Some(": "));
        assert_eq!(flattened.len(), 2);
        assert_eq!(flattened[0].title, "Chapter 1");
    }

    #[test]
    fn test_combine_credits() {
        let mut chapters = vec![
            Chapter {
                title: "Opening Credits".to_string(),
                start_offset_ms: 0,
                start_offset_sec: 0,
                length_ms: 5000,
                chapters: None,
            },
            Chapter {
                title: "Chapter 1".to_string(),
                start_offset_ms: 5000,
                start_offset_sec: 5,
                length_ms: 60000,
                chapters: None,
            },
            Chapter {
                title: "End Credits".to_string(),
                start_offset_ms: 65000,
                start_offset_sec: 65,
                length_ms: 5000,
                chapters: None,
            },
        ];

        combine_credits(&mut chapters);
        assert_eq!(chapters.len(), 1);
        assert_eq!(chapters[0].title, "Chapter 1");
        assert_eq!(chapters[0].start_offset_ms, 0);
        assert_eq!(chapters[0].length_ms, 70000);
    }

    #[test]
    fn a_null_contributor_costs_the_entry_not_the_product() {
        let product: CatalogProduct = serde_json::from_value(serde_json::json!({
            "asin": "B0NULL",
            "title": "Nulls",
            "authors": [null, {"asin": "A1", "name": "Author"}, {"name": "  "}],
            "narrators": [{"name": null}, null, {"name": "Narrator"}],
        }))
        .expect("a null entry must not fail the product");
        assert_eq!(
            product.authors.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["Author"]
        );
        assert_eq!(
            product.narrators.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(),
            ["Narrator"]
        );

        let bare: CatalogProduct = serde_json::from_value(serde_json::json!({
            "asin": "B0BARE", "title": "Bare", "authors": null
        }))
        .unwrap();
        assert!(bare.authors.is_empty() && bare.narrators.is_empty());
    }

    #[tokio::test]
    async fn content_metadata_is_requested_without_credentials() {
        use crate::api::client::test_support;
        let (url, seen) = test_support::serve(|_| {
            test_support::json(
                200,
                r#"{"content_metadata":{"chapter_info":{"chapters":[],"runtime_length_ms":1000}}}"#,
            )
        })
        .await;
        let account = test_support::account("metadata-anon", "Atna|secret", 3600);
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        client.get_content_metadata("b0anon").await.unwrap();

        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let request = requests[0].to_ascii_lowercase();
        assert!(
            test_support::path(&requests[0]).starts_with(
                "/1.0/content/B0ANON/metadata?response_groups=chapter_info,content_reference&chapter_titles_type=Tree"
            ),
            "{}",
            requests[0]
        );
        for header in ["x-amz-access-token", "authorization", "x-adp-token", "x-device-type-id"] {
            assert!(!request.contains(&format!("\r\n{header}:")), "sent {header}: {}", requests[0]);
        }
    }
}
