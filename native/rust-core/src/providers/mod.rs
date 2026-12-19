//! Multi-provider abstraction.
//!
//! LibriSync supports several audiobook sources (Audible, LibriVox, Libro.fm, Chirp, …).
//! Rather than branching on the provider throughout the codebase, each provider
//! implements the [`Provider`] trait and is reached through the [`AnyProvider`]
//! enum-dispatch registry keyed by [`ProviderId`].
//!
//! The keystone output is a typed [`DownloadPlan`]: the core produces a plan of
//! typed [`DownloadPart`]s per book, and the (Kotlin) download engine executes it
//! without knowing which provider it came from. Adding a DRM-free provider then
//! needs no engine changes — see the plan in `greedy-orbiting-cerf.md`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::api::library::SyncStats;
use crate::storage::Database;
use crate::{LibationError, Result};

pub mod audible;
pub mod audiobooksdotcom;
pub mod chirp;
pub mod http;
pub mod librisync;
pub mod librivox;
pub mod librofm;

/// Stable identifier for a provider. Serializes to a lowercase string that also
/// doubles as the `Books.source` / `Accounts.provider` column value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderId {
    Audible,
    Librivox,
    Librofm,
    Chirp,
    Audiobooksdotcom,
    /// A LibriSync Server the phone is connected to (connected mode). Not a store:
    /// its "account" is hidden from store lists and its library is read live.
    Librisync,
}

impl ProviderId {
    /// The canonical string form, matching the DB `source`/`provider` values.
    pub fn as_str(&self) -> &'static str {
        match self {
            ProviderId::Audible => "audible",
            ProviderId::Librivox => "librivox",
            ProviderId::Librofm => "librofm",
            ProviderId::Chirp => "chirp",
            ProviderId::Audiobooksdotcom => "audiobooksdotcom",
            ProviderId::Librisync => "librisync",
        }
    }

    /// The store's name as people know it ("Libro.fm"), for tags and sidecars.
    pub fn display_name(&self) -> &'static str {
        match self {
            ProviderId::Audible => "Audible",
            ProviderId::Librivox => "LibriVox",
            ProviderId::Librofm => "Libro.fm",
            ProviderId::Chirp => "Chirp",
            ProviderId::Audiobooksdotcom => "Audiobooks.com",
            ProviderId::Librisync => "LibriSync Server",
        }
    }

    /// Parse a provider id from its string form. Unknown ids are an error
    /// (callers default to `audible` at the DB layer, not here).
    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "audible" => Ok(ProviderId::Audible),
            "librivox" => Ok(ProviderId::Librivox),
            "librofm" => Ok(ProviderId::Librofm),
            "chirp" => Ok(ProviderId::Chirp),
            "audiobooksdotcom" => Ok(ProviderId::Audiobooksdotcom),
            "librisync" => Ok(ProviderId::Librisync),
            other => Err(LibationError::InvalidInput(format!(
                "Unknown provider id: {other}"
            ))),
        }
    }
}

/// HTTP headers to send when fetching a download part (auth, user-agent, …).
pub type Headers = BTreeMap<String, String>;

/// Opaque, per-provider credential blob persisted in `Accounts.identity_json`.
/// Audible = the existing `Identity`/`Account` JSON; Libro.fm = `{access_token,…}`;
/// LibriVox = `{account_id: "librivox"}` (no sign-in; it only names the shelf).
pub type CredentialBlob = serde_json::Value;

/// Raw login fields collected by the UI (e.g. `{username, password}`), passed
/// opaquely to a provider's [`Provider::login`].
pub type LoginInput = serde_json::Value;

/// Per-download options from the caller, e.g. the Libro.fm "download format"
/// setting (`{"format":"parts"|"m4b"}`). Opaque JSON like [`LoginInput`] so a new
/// provider can take its own settings without touching the bridge.
pub type PlanOptions = serde_json::Value;

/// One chapter marker for a downloaded book (used when the source supplies them,
/// e.g. Libro.fm `tracks[]`). Times are milliseconds from the start.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanChapter {
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// A single downloadable unit and how to turn it into a finished audio file.
/// The download engine dispatches on `kind`; a new DRM-free provider only ever
/// produces `Plain`/`Zip`, so it needs no engine changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DownloadPart {
    /// A plain audio file — download and copy as-is (LibriVox mp3, Libro.fm
    /// packaged m4b).
    Plain {
        url: String,
        #[serde(default)]
        headers: Headers,
        filename: String,
    },
    /// An AAXC-encrypted file — download, then FFmpeg-decrypt with `key`/`iv`
    /// (Audible). `key`/`iv` are hex strings.
    Aaxc {
        url: String,
        #[serde(default)]
        headers: Headers,
        key: String,
        iv: String,
        filename: String,
        /// The file's size as the licence states it (`content_size_in_bytes`). Only
        /// consulted when the CDN announces no length of its own (a `200` without
        /// `Content-Length`, a `Content-Range` total of `*`): the download then counts
        /// as complete only at exactly this size. Absent in older plans.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_size: Option<u64>,
    },
    /// Legacy AAX — download, then FFmpeg-decrypt with per-account `activation_bytes`
    /// (no IV). Produced by the CDE fallback when Audible refuses a download licence.
    Aax {
        url: String,
        #[serde(default)]
        headers: Headers,
        activation_bytes: String,
        filename: String,
    },
    /// A ZIP archive of audio files — download and extract into the book folder
    /// (LibriVox zip, Libro.fm manifest parts).
    Zip {
        url: String,
        #[serde(default)]
        headers: Headers,
    },
}

/// Where a plan's [`DownloadPlan::chapters`] came from. It decides whether they replace
/// the chapter markers the downloaded file already carries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChaptersFrom {
    /// Not stated: plans from before this field existed, and stores whose chapters only
    /// stand in for a file that has none. The file's own markers win.
    #[default]
    Unspecified,
    /// Audible's download licence: timed for exactly the file it grants.
    Licence,
    /// Audible's content metadata for the licensed version (`acr`, `drm_type`,
    /// `file_version`), whose content reference matched the licence's. It corrects a
    /// licence whose chapters are wrong.
    LicensedVersionMetadata,
    /// Audible's content metadata for its default version, which need not be the file
    /// downloaded (the AAX fallback, or a licence without chapters).
    DefaultVersionMetadata,
}

impl ChaptersFrom {
    /// The chapters are timed for the very file downloaded, so an M4B gets them in place
    /// of its own markers. Libation writes its (corrected) `ChapterInfo` into every
    /// output the same way (`AaxcDownloadSingleConverter.decryptAsync`, fixup on).
    pub fn replaces_embedded(self) -> bool {
        matches!(self, ChaptersFrom::Licence | ChaptersFrom::LicensedVersionMetadata)
    }
}

/// A companion file a store delivers with a book: Audible's PDF supplement (the
/// licence's `pdf_url`). Not part of the audio: the pipeline fetches it only when the
/// job asks for it ([`crate::pipeline::SupplementOptions`]), saves it beside the book as
/// `<file stem>.pdf`, and never fails the book over it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSupplement {
    /// A signed link that expires (Audible's lasts at least as long as the licence's
    /// download link). Fetched as-is: Libation sends no auth headers for it.
    pub url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: Headers,
}

/// A provider-agnostic download plan for one book. The engine downloads each
/// part, applies its per-`kind` post-processing (decrypt/unzip), then copies to
/// the user's chosen directory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownloadPlan {
    pub parts: Vec<DownloadPart>,
    /// Whether to embed metadata/cover during conversion (Audible = true;
    /// DRM-free providers usually false — files already carry tags).
    #[serde(default)]
    pub embed_metadata: bool,
    /// Chapter markers, when the provider supplies them.
    #[serde(default)]
    pub chapters: Vec<PlanChapter>,
    /// Where `chapters` came from (see [`ChaptersFrom`]). Plans without it read as
    /// [`ChaptersFrom::Unspecified`] and behave as before.
    #[serde(default)]
    pub chapters_from: ChaptersFrom,
    /// The parts are consecutive slices of one recording (Chirp's per-track files), not
    /// independent files. The engine downloads all of them, then joins them into a
    /// single book before applying the user's output format, using `chapters` as the
    /// joined file's markers. Every part must then be [`DownloadPart::Plain`].
    #[serde(default)]
    pub join_parts: bool,
    /// Audible refused the AAXC licence as CustomerThrottled and this plan came from the
    /// legacy AAX fallback; callers that pace licence requests must treat the account as
    /// throttled even though this plan is usable.
    #[serde(default)]
    pub licence_throttled: bool,
    /// Audible's content reference id (`acr`) of the recording the licence grants,
    /// written into the files as `AUDIBLE_ACR` (Libation 7dfdc068). With one account
    /// spanning several stores, it and [`DownloadPlan::locale`] are what tell which
    /// recording and store a file came from. `None` for other providers and the AAX
    /// fallback (whose metadata describes Audible's default version, not the file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acr: Option<String>,
    /// Country code of the Audible store that granted the licence (`us`, `uk`, …),
    /// written as `AUDIBLE_LOCALE`. `None` for other providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// The title's PDF supplement, taken from the licence this plan was made from (never
    /// a second licence request; Libation e97c6825). `None` when the licence names none,
    /// for the AAX fallback (no licence) and for every other provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supplement: Option<PlanSupplement>,
}

impl DownloadPlan {
    /// The plan came from Audible's legacy AAX fallback (an [`DownloadPart::Aax`] part,
    /// which nothing else produces): the licence was refused and the audio rescued
    /// without one, so the plan says nothing about a supplement either way.
    pub fn is_aax_fallback(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, DownloadPart::Aax { .. }))
    }
}

/// The plan option ([`PlanOptions`]) that asks Audible for a plan of the PDF supplement
/// alone, for a book whose audio is already downloaded: `{"supplement_only": true}`. The
/// plan then has no parts, only [`DownloadPlan::supplement`] (or none), and costs one
/// plain licence request with no AAX fallback and no metadata requests. Other providers
/// ignore it.
pub const SUPPLEMENT_ONLY_OPTION: &str = "supplement_only";

/// The behaviour every audiobook provider implements. Not object-safe (async
/// methods) — dispatched through [`AnyProvider`], not `dyn Provider`.
#[async_trait]
pub trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;

    /// Turn raw login fields into a persisted [`CredentialBlob`]. Providers that
    /// authenticate through a dedicated flow (Audible OAuth) return an error here.
    async fn login(&self, input: LoginInput) -> Result<CredentialBlob>;

    /// Refresh an expiring credential. `Ok(None)` = nothing to refresh.
    async fn refresh(&self, creds: &CredentialBlob) -> Result<Option<CredentialBlob>>;

    /// Sync one page of the owned library into the DB (books tagged with this
    /// provider's `source`). Reuses the existing [`SyncStats`] (carries `has_more`).
    async fn sync_library_page(
        &self,
        db: &Database,
        creds: &CredentialBlob,
        page: i32,
    ) -> Result<SyncStats>;

    /// Produce the typed [`DownloadPlan`] for one owned book (`item_ref` = the
    /// provider's item id: asin / isbn / librivox id). `options` carries any
    /// provider-specific download settings; providers without any ignore it.
    async fn download_plan(
        &self,
        db: &Database,
        creds: &CredentialBlob,
        item_ref: &str,
        options: &PlanOptions,
    ) -> Result<DownloadPlan>;

    /// The stores one sync of this account reads, in order: `None` is the account's
    /// own store, `Some(code)` another one it holds a library in (Audible's extra
    /// marketplaces, Libation 14.0.0). An account is synced as a unit across them: one
    /// `begin_paged_sync` generation, every store's pages through
    /// [`Provider::sync_library_page_in`], then one `mark_absent_after_paged_sync`
    /// with the numbers summed, and only if every store reached its end.
    fn scan_stores(&self, _creds: &CredentialBlob) -> Vec<Option<String>> {
        vec![None]
    }

    /// [`Provider::sync_library_page`] for one of [`Provider::scan_stores`]. Providers
    /// with one store per account ignore `store`.
    async fn sync_library_page_in(
        &self,
        db: &Database,
        creds: &CredentialBlob,
        _store: Option<&str>,
        page: i32,
    ) -> Result<SyncStats> {
        self.sync_library_page(db, creds, page).await
    }
}

/// Enum-dispatch registry over the compile-time set of providers. This is the
/// single place that maps a [`ProviderId`] to a concrete implementation.
pub enum AnyProvider {
    Audible(audible::AudibleProvider),
    Librofm(librofm::LibrofmProvider),
    Chirp(chirp::ChirpProvider),
    Audiobooksdotcom(audiobooksdotcom::AudiobooksdotcomProvider),
    Librisync(librisync::LibrisyncProvider),
    Librivox(librivox::LibrivoxProvider),
}

impl AnyProvider {
    /// Resolve a provider by id. Every [`ProviderId`] is wired today; the `Result`
    /// stays so a provider can be declared before it is implemented.
    pub fn get(id: ProviderId) -> Result<Self> {
        match id {
            ProviderId::Audible => Ok(AnyProvider::Audible(audible::AudibleProvider)),
            ProviderId::Librofm => Ok(AnyProvider::Librofm(librofm::LibrofmProvider)),
            ProviderId::Chirp => Ok(AnyProvider::Chirp(chirp::ChirpProvider)),
            ProviderId::Audiobooksdotcom => {
                Ok(AnyProvider::Audiobooksdotcom(audiobooksdotcom::AudiobooksdotcomProvider))
            }
            ProviderId::Librisync => Ok(AnyProvider::Librisync(librisync::LibrisyncProvider)),
            ProviderId::Librivox => Ok(AnyProvider::Librivox(librivox::LibrivoxProvider)),
        }
    }

    /// Borrow the inner provider as the trait, so callers can invoke trait
    /// methods without matching on the variant.
    pub fn as_provider(&self) -> &dyn Provider {
        match self {
            AnyProvider::Audible(p) => p,
            AnyProvider::Librofm(p) => p,
            AnyProvider::Chirp(p) => p,
            AnyProvider::Audiobooksdotcom(p) => p,
            AnyProvider::Librisync(p) => p,
            AnyProvider::Librivox(p) => p,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_id_string_roundtrip() {
        for id in [
            ProviderId::Audible,
            ProviderId::Librivox,
            ProviderId::Librofm,
            ProviderId::Chirp,
            ProviderId::Audiobooksdotcom,
            ProviderId::Librisync,
        ] {
            assert_eq!(ProviderId::from_str(id.as_str()).unwrap(), id);
        }
        assert!(ProviderId::from_str("nope").is_err());
    }

    #[test]
    fn provider_id_serializes_snake_case() {
        assert_eq!(
            serde_json::to_string(&ProviderId::Librofm).unwrap(),
            "\"librofm\""
        );
    }

    #[test]
    fn download_part_tagged_serde() {
        let part = DownloadPart::Aaxc {
            url: "https://x/y.aaxc".into(),
            headers: Headers::new(),
            key: "abcd".into(),
            iv: "ef01".into(),
            filename: "B01.aaxc".into(),
            content_size: None,
        };
        let json = serde_json::to_value(&part).unwrap();
        assert_eq!(json["kind"], "aaxc");
        assert!(json.get("content_size").is_none(), "absent stays absent: {json}");
        let round: DownloadPart = serde_json::from_value(json).unwrap();
        assert!(matches!(round, DownloadPart::Aaxc { content_size: None, .. }));

        // A plan from before the size existed reads as unknown; one with it keeps it.
        let sized: DownloadPart = serde_json::from_value(serde_json::json!({
            "kind": "aaxc", "url": "u", "key": "k", "iv": "i", "filename": "f",
            "content_size": 47816210u64
        }))
        .unwrap();
        assert!(matches!(sized, DownloadPart::Aaxc { content_size: Some(47_816_210), .. }));
    }

    #[test]
    fn plans_without_recording_fields_still_parse() {
        let plan: DownloadPlan = serde_json::from_value(serde_json::json!({ "parts": [] })).unwrap();
        assert_eq!((&plan.acr, &plan.locale), (&None, &None));
        let json = serde_json::to_value(&plan).unwrap();
        assert!(json.get("acr").is_none() && json.get("locale").is_none(), "{json}");
        assert!(plan.supplement.is_none() && json.get("supplement").is_none(), "{json}");
    }

    #[test]
    fn a_plan_carries_its_supplement_through_json() {
        let plan = DownloadPlan {
            supplement: Some(PlanSupplement { url: "https://x/companion.pdf?sig=1".into(), headers: Headers::new() }),
            ..DownloadPlan::default()
        };
        let json = serde_json::to_value(&plan).unwrap();
        assert_eq!(json["supplement"], serde_json::json!({ "url": "https://x/companion.pdf?sig=1" }));
        let round: DownloadPlan = serde_json::from_value(json).unwrap();
        assert_eq!(round.supplement, plan.supplement);
    }

    #[test]
    fn registry_resolves_every_provider() {
        assert!(AnyProvider::get(ProviderId::Audible).is_ok());
        assert!(AnyProvider::get(ProviderId::Librofm).is_ok());
        assert!(AnyProvider::get(ProviderId::Chirp).is_ok());
        assert!(AnyProvider::get(ProviderId::Audiobooksdotcom).is_ok());
        assert!(AnyProvider::get(ProviderId::Librisync).is_ok());
        assert_eq!(
            AnyProvider::get(ProviderId::Librivox).unwrap().as_provider().id(),
            ProviderId::Librivox
        );
        assert_eq!(
            AnyProvider::get(ProviderId::Librofm)
                .unwrap()
                .as_provider()
                .id(),
            ProviderId::Librofm
        );
    }
}
