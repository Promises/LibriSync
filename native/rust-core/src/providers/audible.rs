//! Audible provider — a thin adapter over the existing `AudibleClient` / license
//! pipeline. All AAXC/OAuth/Widevine specifics stay in `api::*`; this only maps
//! them onto the [`Provider`] abstraction. Nothing calls it until the generic
//! bridge (Phase 2) routes Audible through the registry.

use async_trait::async_trait;

use crate::api::auth::Account;
use crate::api::client::AudibleClient;
use crate::api::content::{
    flatten_chapters, ChapterInfo, ContentMetadata, ContentVersion, DownloadQuality,
};
use crate::api::library::SyncStats;
use crate::api::license::DownloadLicense;
use crate::storage::Database;
use crate::{LibationError, Result};

use super::{
    ChaptersFrom, CredentialBlob, DownloadPart, DownloadPlan, Headers, LoginInput, PlanChapter, PlanOptions,
    PlanSupplement, Provider, ProviderId, SUPPLEMENT_ONLY_OPTION,
};

/// Headers for fetching an Audible download (AAXC, AAX or plain MP3) from its CDN.
fn download_headers() -> Headers {
    Headers::from([(
        "User-Agent".to_string(),
        crate::client_profiles::current().audible_download_user_agent,
    )])
}

/// Audible provider. Stateless — it rebuilds an [`AudibleClient`] from the stored
/// credential blob per call, exactly as the current JNI entry points do.
pub struct AudibleProvider;

impl AudibleProvider {
    /// Refresh the access token if it's expired/expiring, then return the account.
    /// Threshold 30 min — same as the previous inline JNI behaviour.
    async fn valid_account(db: &Database, creds: &CredentialBlob) -> Result<Account> {
        let account_json = serde_json::to_string(creds)
            .map_err(|e| LibationError::InvalidInput(format!("Invalid Audible account: {e}")))?;
        let refreshed = crate::api::auth::ensure_valid_token(db.pool(), &account_json, 30).await?;
        serde_json::from_str(&refreshed)
            .map_err(|e| LibationError::InvalidInput(format!("Invalid Audible account: {e}")))
    }

    /// Chapter markers for the plan, and where they came from. Chapters from the
    /// licence or the licensed version's metadata are timed for the downloaded file, so
    /// the engine writes them into the M4B in place of the file's own markers (as
    /// Libation does), and splits by them for per-chapter output. Chapters are
    /// optional — a book without them still downloads as one file.
    ///
    /// Port of the chapter correction in `GetDownloadLicenseAsync`
    /// (Libation `FileLiberator/DownloadOptions.Factory.cs`, 0fa5c4eb): the licence's
    /// chapters are sometimes wrong where the content-metadata endpoint's are right, so
    /// metadata is always fetched for the licensed version (`acr`, `drm_type`,
    /// `file_version`) and its chapters win when its content reference equals the
    /// licence's. Otherwise the licence's chapters stand, and only a licence without
    /// any falls back to the metadata for Audible's default version.
    ///
    /// The AAX fallback is not a licence: its content metadata already *is* the
    /// default-version metadata (`aax_download_license` fetched it), and its reference
    /// describes that version, not the AAX file. Asking again would add a request on an
    /// account that may be throttled and could never be matched to the file, so no
    /// request is made; the AAX file's own markers win over these chapters.
    async fn plan_chapters(
        client: &AudibleClient,
        asin: &str,
        license: &DownloadLicense,
    ) -> (Vec<PlanChapter>, ChaptersFrom) {
        let licensed = &license.content_metadata;
        if is_aax_fallback(license) {
            let chapters = licensed.chapter_info.clone().map(plan_chapters_from).unwrap_or_default();
            return with_origin(chapters, ChaptersFrom::DefaultVersionMetadata);
        }

        let versioned = match ContentVersion::of(license.drm_type, licensed.content_reference.as_ref()) {
            Some(version) => match client.get_content_metadata_for(asin, Some(version)).await {
                Ok(metadata) => Some(metadata),
                Err(e) => {
                    log::warn!("audible: no content metadata for {asin} ({version:?}): {e}");
                    None
                }
            },
            None => None,
        };

        let chosen = match chapter_info_for_licence(licensed, versioned) {
            Some(chosen) => Some(chosen),
            None => client
                .get_content_metadata(asin)
                .await
                .ok()
                .and_then(|m| m.chapter_info)
                .map(|info| (info, ChaptersFrom::DefaultVersionMetadata)),
        };

        match chosen {
            Some((info, from)) => with_origin(plan_chapters_from(info), from),
            None => (Vec::new(), ChaptersFrom::Unspecified),
        }
    }

    /// Map a granted licence onto a [`DownloadPlan`]. Pure, so the mapping (and the
    /// throttle flag in particular) can be tested without Audible.
    fn plan_from_license(
        item_ref: &str,
        license: DownloadLicense,
        (chapters, chapters_from): (Vec<PlanChapter>, ChaptersFrom),
    ) -> Result<DownloadPlan> {
        let licence_throttled = license.throttled_fallback;
        let supplement = license.pdf_url.clone().map(supplement_from);
        // The licence's content reference describes the file it grants — except on the
        // AAX fallback, whose metadata is Audible's default version, not the AAX file.
        let reference = (!is_aax_fallback(&license))
            .then(|| license.content_metadata.content_reference.as_ref())
            .flatten();
        let acr = reference
            .and_then(|r| r.acr.as_deref())
            .map(str::trim)
            .filter(|acr| !acr.is_empty())
            .map(str::to_string);
        let content_size = reference
            .and_then(|r| r.content_size_in_bytes)
            .and_then(|size| u64::try_from(size).ok())
            .filter(|&size| size > 0);

        // Filename extension from the URL, falling back by DRM type (mirrors the
        // logic in the existing nativeGetDownloadLicense).
        let default_ext = if license.drm_type.is_encrypted() {
            "aaxc"
        } else {
            "mp3"
        };
        let ext = license
            .download_url
            .split('?')
            .next()
            .and_then(|p| p.rsplit('/').next())
            .and_then(|n| n.rsplit_once('.').map(|(_, e)| e))
            .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or(default_ext)
            .to_ascii_lowercase();
        let filename = format!("{item_ref}.{ext}");

        // Audible's CDN gets the same User-Agent the Android download path sends
        // (jni_bridge.rs nativeDownloadBook / nativeGetDownloadLicense).
        let headers = download_headers();

        let part = if license.drm_type.is_encrypted() {
            let keys = license
                .decryption_keys
                .as_ref()
                .filter(|k| !k.is_empty())
                .ok_or_else(|| {
                    LibationError::InvalidInput("No decryption keys in Audible license".into())
                })?;
            let kd = &keys[0];
            // 4 bytes = activation bytes from the legacy AAX fallback (no IV); 16 = AAXC.
            if kd.key_part_1.len() == 4 {
                DownloadPart::Aax {
                    url: license.download_url,
                    headers,
                    activation_bytes: hex::encode(&kd.key_part_1),
                    filename: format!("{item_ref}.aax"),
                }
            } else {
                if kd.key_part_1.len() != 16 {
                    return Err(LibationError::InvalidInput(
                        "Unsupported Audible key format (expected AAXC key or activation bytes)"
                            .into(),
                    ));
                }
                let iv = kd.key_part_2.as_ref().ok_or_else(|| {
                    LibationError::InvalidInput("No IV in Audible AAXC keys".into())
                })?;
                DownloadPart::Aaxc {
                    url: license.download_url,
                    headers,
                    key: hex::encode(&kd.key_part_1),
                    iv: hex::encode(iv),
                    filename,
                    content_size,
                }
            }
        } else {
            DownloadPart::Plain {
                url: license.download_url,
                headers,
                filename,
            }
        };

        Ok(DownloadPlan {
            parts: vec![part],
            embed_metadata: true,
            chapters,
            chapters_from,
            join_parts: false,
            licence_throttled,
            acr,
            // Set by the caller, which knows the store the licence came from.
            locale: None,
            supplement,
        })
    }
}

/// The chapters to use for a licence, given the content metadata fetched for the
/// licensed version (if that request succeeded). The metadata's chapters win only when
/// its content reference equals the licence's, field for field — the reference's
/// guard against a different encoding of the title, whose chapters would be timed for
/// another file (`metadata.ContentReference != contentMetadata.ContentReference`).
fn chapter_info_for_licence(
    licensed: &ContentMetadata,
    versioned: Option<ContentMetadata>,
) -> Option<(ChapterInfo, ChaptersFrom)> {
    if let Some(metadata) = versioned {
        let same_recording = metadata.content_reference.is_some()
            && metadata.content_reference == licensed.content_reference;
        match (same_recording, metadata.chapter_info) {
            (true, Some(info)) => return Some((info, ChaptersFrom::LicensedVersionMetadata)),
            (true, None) => {}
            (false, _) => log::warn!(
                "audible: content metadata is for another recording ({:?}, licence {:?}); keeping the licence's chapters",
                metadata.content_reference,
                licensed.content_reference
            ),
        }
    }
    licensed.chapter_info.clone().map(|info| (info, ChaptersFrom::Licence))
}

/// The supplement a licence's `pdf_url` points at. Fetched with no headers, as Libation
/// does (`DownloadPdf.downloadPdfAsync`: a bare `HttpClient`): the link is signed.
fn supplement_from(url: String) -> PlanSupplement {
    PlanSupplement { url, headers: Headers::new() }
}

/// `{"supplement_only": true}` in the plan options.
fn wants_supplement_only(options: &PlanOptions) -> bool {
    options.get(SUPPLEMENT_ONLY_OPTION).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// The licence came from the legacy AAX fallback (activation bytes, 4 bytes, instead of
/// an AAXC key), throttled or not.
fn is_aax_fallback(license: &DownloadLicense) -> bool {
    license.throttled_fallback
        || license
            .decryption_keys
            .as_ref()
            .and_then(|keys| keys.first())
            .is_some_and(|key| key.key_part_1.len() == 4)
}

/// No chapters, no origin: an empty list never replaces anything.
fn with_origin(chapters: Vec<PlanChapter>, from: ChaptersFrom) -> (Vec<PlanChapter>, ChaptersFrom) {
    let from = if chapters.is_empty() { ChaptersFrom::Unspecified } else { from };
    (chapters, from)
}

/// Flatten Audible's chapter tree (nested titles joined with ": ") and order it by
/// start, as `BuildDownloadOptions` does; empty chapters are dropped.
fn plan_chapters_from(info: ChapterInfo) -> Vec<PlanChapter> {
    let mut chapters: Vec<PlanChapter> = flatten_chapters(info.chapters, Some(": "))
        .into_iter()
        .filter(|c| c.length_ms > 0)
        .map(|c| {
            let start = c.start_offset_ms.max(0);
            PlanChapter {
                title: c.title,
                start_ms: start as u64,
                end_ms: (start + c.length_ms) as u64,
            }
        })
        .collect();
    chapters.sort_by_key(|c| c.start_ms);
    chapters
}

#[async_trait]
impl Provider for AudibleProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Audible
    }

    async fn login(&self, _input: LoginInput) -> Result<CredentialBlob> {
        // Audible authenticates via the dedicated OAuth WebView flow, not the
        // generic credential login. Explicit error so the generic path never
        // silently mishandles Audible.
        Err(LibationError::InvalidInput(
            "Audible uses the OAuth sign-in flow, not generic login".to_string(),
        ))
    }

    async fn refresh(&self, _creds: &CredentialBlob) -> Result<Option<CredentialBlob>> {
        // Token refresh is handled inside the sync/download client today; no
        // separate provider-layer refresh needed yet.
        Ok(None)
    }

    async fn sync_library_page(
        &self,
        db: &Database,
        creds: &CredentialBlob,
        page: i32,
    ) -> Result<SyncStats> {
        self.sync_library_page_in(db, creds, None, page).await
    }

    /// The home marketplace, then each extra the account was given
    /// (`Account.ScanLocales`).
    fn scan_stores(&self, creds: &CredentialBlob) -> Vec<Option<String>> {
        let account = match serde_json::from_value::<Account>(creds.clone()) {
            Ok(account) => account,
            Err(e) => {
                // The sync itself will fail on the same credentials and say why; here
                // the extras would otherwise vanish from the scan without a word.
                log::warn!("Audible credentials don't parse ({e}); scanning the home store only");
                return vec![None];
            }
        };
        let home = account.locale().map(|locale| locale.country_code.to_ascii_lowercase());
        std::iter::once(None)
            .chain(
                account
                    .scan_marketplaces()
                    .into_iter()
                    .map(|locale| locale.country_code)
                    .filter(|code| Some(code.to_ascii_lowercase()) != home)
                    .map(Some),
            )
            .collect()
    }

    async fn sync_library_page_in(
        &self,
        db: &Database,
        creds: &CredentialBlob,
        store: Option<&str>,
        page: i32,
    ) -> Result<SyncStats> {
        // Just-in-time token refresh before the API call (matches the behaviour
        // the JNI sync path had inline).
        let account = Self::valid_account(db, creds).await?;
        // The token store persists a token refreshed after a 401, so it survives
        // the process instead of being refreshed again next time.
        let mut client =
            AudibleClient::for_store(account.clone(), store)?.with_token_store(db.pool().clone());
        // Default options, so `import_plus_titles` is always on here: the generic provider
        // path (the LibriSync Server's sync) imports Plus titles unconditionally. Only the
        // app's JNI sync honours the setting (`sync_library_page_with`).
        client.sync_library_page(db, &account, page).await
    }

    async fn download_plan(
        &self,
        db: &Database,
        creds: &CredentialBlob,
        item_ref: &str,
        options: &PlanOptions,
    ) -> Result<DownloadPlan> {
        let account = Self::valid_account(db, creds).await?;
        // The licence comes from the store the book was scanned in: a title bought in
        // another marketplace is unknown to the home store's licence endpoint. No store
        // on the link means the identity's home.
        let client = AudibleClient::for_book(db.pool(), account, item_ref).await?;

        // A book whose audio is already downloaded and only needs its PDF: one plain
        // licence request for the link, nothing else (Libation `DownloadPdf`, e97c6825).
        if wants_supplement_only(options) {
            let supplement = client.supplement_url(item_ref).await?.map(supplement_from);
            return Ok(DownloadPlan {
                supplement,
                locale: Some(client.store().country_code.to_ascii_lowercase()),
                ..DownloadPlan::default()
            });
        }

        let license = client
            .build_download_license(item_ref, DownloadQuality::High, false)
            .await?;

        // Only encrypted (AAXC/AAX) downloads become one big M4B that the engine may
        // need to split; a plain MP3 asset (podcast episode) is already one file.
        let chapters = if license.drm_type.is_encrypted() {
            Self::plan_chapters(&client, item_ref, &license).await
        } else {
            (Vec::new(), ChaptersFrom::Unspecified)
        };
        let mut plan = Self::plan_from_license(item_ref, license, chapters)?;
        plan.locale = Some(client.store().country_code.to_ascii_lowercase());
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_scans_its_home_store_then_its_extras() {
        let mut account =
            crate::api::client::test_support::account("amzn1.account.S:us", "Atna|x", 3600);
        let creds = serde_json::to_value(&account).unwrap();
        assert_eq!(AudibleProvider.scan_stores(&creds), vec![None]);

        account.additional_marketplaces = vec!["United Kingdom".into(), "US".into(), "xx".into()];
        let creds = serde_json::to_value(&account).unwrap();
        assert_eq!(AudibleProvider.scan_stores(&creds), vec![None, Some("uk".to_string())]);

        // Other providers keep the default: one store.
        let librofm = super::super::AnyProvider::get(ProviderId::Librofm).unwrap();
        assert_eq!(librofm.as_provider().scan_stores(&creds), vec![None]);
    }

    #[test]
    fn download_parts_carry_the_audible_download_user_agent() {
        let headers = download_headers();
        assert_eq!(headers.len(), 1);
        assert_eq!(
            headers.get("User-Agent"),
            Some(&crate::client_profiles::current().audible_download_user_agent)
        );
    }

    fn licence(
        key_part_1: Vec<u8>,
        key_part_2: Option<Vec<u8>>,
        throttled: bool,
    ) -> DownloadLicense {
        use crate::api::content::{ContentMetadata, DrmType};
        use crate::api::license::KeyData;
        DownloadLicense {
            drm_type: DrmType::Adrm,
            content_metadata: ContentMetadata::default(),
            decryption_keys: Some(vec![KeyData {
                key_part_1,
                key_part_2,
            }]),
            download_url: "https://cds.example.invalid/book.aax?sig=x".to_string(),
            throttled_fallback: throttled,
            pdf_url: None,
        }
    }

    #[test]
    fn throttled_aax_fallback_marks_the_plan_throttled() {
        let plan = AudibleProvider::plan_from_license(
            "B0TEST",
            licence(vec![1, 2, 3, 4], None, true),
            (Vec::new(), ChaptersFrom::Unspecified),
        )
        .unwrap();
        assert!(plan.licence_throttled);
        assert!(matches!(
            &plan.parts[..],
            [DownloadPart::Aax { activation_bytes, .. }] if activation_bytes == "01020304"
        ));
        let json = serde_json::to_value(&plan).unwrap();
        assert_eq!(json["licence_throttled"], true);
    }

    /// The PDF supplement rides on the licence the audiobook already has (Libation
    /// e97c6825): the plan carries its `pdf_url`, with no headers (the link is signed).
    #[test]
    fn the_licence_pdf_link_becomes_the_plan_supplement() {
        let with_pdf = DownloadLicense {
            pdf_url: Some("https://cds.example.invalid/companion.pdf?sig=1".into()),
            ..licence(vec![0; 16], Some(vec![0; 16]), false)
        };
        let plan = AudibleProvider::plan_from_license("B0TEST", with_pdf, (Vec::new(), ChaptersFrom::Unspecified))
            .unwrap();
        assert_eq!(
            plan.supplement,
            Some(PlanSupplement { url: "https://cds.example.invalid/companion.pdf?sig=1".into(), headers: Headers::new() })
        );

        let without = AudibleProvider::plan_from_license(
            "B0TEST",
            licence(vec![1, 2, 3, 4], None, true),
            (Vec::new(), ChaptersFrom::Unspecified),
        )
        .unwrap();
        assert_eq!(without.supplement, None, "the AAX fallback has no licence, so no supplement");
        assert!(without.is_aax_fallback() && !plan.is_aax_fallback());
        assert!(wants_supplement_only(&serde_json::json!({ "supplement_only": true })));
        assert!(!wants_supplement_only(&serde_json::json!({ "format": "m4b" })));
    }

    #[test]
    fn granted_aaxc_licence_is_not_throttled() {
        let plan = AudibleProvider::plan_from_license(
            "B0TEST",
            licence(vec![0; 16], Some(vec![0; 16]), false),
            (Vec::new(), ChaptersFrom::Unspecified),
        )
        .unwrap();
        assert!(!plan.licence_throttled);
        assert!(matches!(&plan.parts[..], [DownloadPart::Aaxc { .. }]));
    }

    #[test]
    fn an_aaxc_plan_carries_the_licences_acr_and_size_but_the_aax_fallback_does_not() {
        let mut granted = licence(vec![0; 16], Some(vec![0; 16]), false);
        granted.content_metadata = metadata("CR!GRANTED", 3, "One");
        let plan = AudibleProvider::plan_from_license(
            "B0TEST",
            granted,
            (Vec::new(), ChaptersFrom::Unspecified),
        )
        .unwrap();
        assert_eq!(plan.acr.as_deref(), Some("CR!GRANTED"));
        assert!(matches!(&plan.parts[..], [DownloadPart::Aaxc { content_size: Some(1000), .. }]));

        // The AAX fallback's metadata is the default version, not the AAX file.
        let mut fallback = licence(vec![1, 2, 3, 4], None, true);
        fallback.content_metadata = metadata("CR!DEFAULT", 3, "One");
        let plan = AudibleProvider::plan_from_license(
            "B0TEST",
            fallback,
            (Vec::new(), ChaptersFrom::Unspecified),
        )
        .unwrap();
        assert_eq!(plan.acr, None);
    }

    fn metadata(acr: &str, file_version: i64, chapter_title: &str) -> ContentMetadata {
        serde_json::from_value(serde_json::json!({
            "chapter_info": {
                "chapters": [
                    {"title": chapter_title, "start_offset_ms": 0, "length_ms": 60_000}
                ]
            },
            "content_reference": {
                "acr": acr, "asin": "B0TEST", "codec": "mp4a.40.2",
                "content_format": "AAX_44_128", "content_size_in_bytes": 1000,
                "file_version": file_version.to_string(), "marketplace": "AF2M0KC94RCEA",
                "sku": "BK_TEST_000001", "tempo": "1.0", "version": "2"
            }
        }))
        .unwrap()
    }

    fn title_of(chosen: Option<(ChapterInfo, ChaptersFrom)>) -> Option<String> {
        chosen.map(|(i, _)| i.chapters[0].title.clone())
    }

    #[test]
    fn versioned_metadata_chapters_win_when_the_recording_matches() {
        let licensed = metadata("CR!ONE", 3, "Licence");
        let versioned = metadata("CR!ONE", 3, "Metadata");
        assert_eq!(
            title_of(chapter_info_for_licence(&licensed, Some(versioned))),
            Some("Metadata".into())
        );
    }

    #[test]
    fn any_differing_reference_field_keeps_the_licence_chapters() {
        let licensed = metadata("CR!ONE", 3, "Licence");
        for versioned in [metadata("CR!TWO", 3, "Metadata"), metadata("CR!ONE", 4, "Metadata")] {
            assert_eq!(
                title_of(chapter_info_for_licence(&licensed, Some(versioned))),
                Some("Licence".into())
            );
        }
        let mut other_size = metadata("CR!ONE", 3, "Metadata");
        other_size.content_reference.as_mut().unwrap().content_size_in_bytes = Some(999);
        assert_eq!(
            title_of(chapter_info_for_licence(&licensed, Some(other_size))),
            Some("Licence".into())
        );
    }

    #[test]
    fn without_versioned_metadata_the_licence_chapters_stand() {
        let licensed = metadata("CR!ONE", 3, "Licence");
        assert_eq!(title_of(chapter_info_for_licence(&licensed, None)), Some("Licence".into()));

        // Matching metadata without chapters doesn't erase the licence's.
        let mut empty = metadata("CR!ONE", 3, "Metadata");
        empty.chapter_info = None;
        assert_eq!(
            title_of(chapter_info_for_licence(&licensed, Some(empty))),
            Some("Licence".into())
        );

        // Neither has a reference: not provably the same recording.
        let mut bare_licence = metadata("CR!ONE", 3, "Licence");
        bare_licence.content_reference = None;
        let mut bare_metadata = metadata("CR!ONE", 3, "Metadata");
        bare_metadata.content_reference = None;
        assert_eq!(
            title_of(chapter_info_for_licence(&bare_licence, Some(bare_metadata))),
            Some("Licence".into())
        );
    }

    #[test]
    fn plan_chapters_are_flattened_and_ordered_by_start() {
        let info: ChapterInfo = serde_json::from_value(serde_json::json!({
            "chapters": [
                {"title": "Two", "start_offset_ms": 60_000, "length_ms": 60_000},
                {"title": "Empty", "start_offset_ms": 60_000, "length_ms": 0},
                {"title": "Book", "start_offset_ms": 0, "length_ms": 2_000, "chapters": [
                    {"title": "One", "start_offset_ms": 2_000, "length_ms": 58_000}
                ]}
            ]
        }))
        .unwrap();
        let chapters = plan_chapters_from(info);
        let summary: Vec<(&str, u64, u64)> =
            chapters.iter().map(|c| (c.title.as_str(), c.start_ms, c.end_ms)).collect();
        assert_eq!(summary, vec![("Book: One", 0, 60_000), ("Two", 60_000, 120_000)]);
    }

    #[test]
    fn plans_without_the_flag_deserialize_unthrottled() {
        let plan: DownloadPlan = serde_json::from_str(r#"{"parts":[]}"#).unwrap();
        assert!(!plan.licence_throttled);
        // Older plans (and older servers) don't say where their chapters came from.
        assert_eq!(plan.chapters_from, ChaptersFrom::Unspecified);
    }

    #[test]
    fn the_plan_says_where_its_chapters_came_from() {
        let chapters = vec![PlanChapter { title: "One".into(), start_ms: 0, end_ms: 1_000 }];
        let plan = AudibleProvider::plan_from_license(
            "B0TEST",
            licence(vec![0; 16], Some(vec![0; 16]), false),
            (chapters, ChaptersFrom::LicensedVersionMetadata),
        )
        .unwrap();
        let json = serde_json::to_value(&plan).unwrap();
        assert_eq!(json["chapters_from"], "licensed_version_metadata");
        let back: DownloadPlan = serde_json::from_value(json).unwrap();
        assert!(back.chapters_from.replaces_embedded());
        assert!(ChaptersFrom::Licence.replaces_embedded());
        assert!(!ChaptersFrom::DefaultVersionMetadata.replaces_embedded());
        assert!(!ChaptersFrom::Unspecified.replaces_embedded());
    }

    // ----- plan_chapters against a local server -----

    use crate::api::client::test_support;

    /// A licence for an AAXC file whose content reference is `CR!ONE` version 3.
    fn aaxc_licence(chapter_title: &str) -> DownloadLicense {
        DownloadLicense {
            content_metadata: metadata("CR!ONE", 3, chapter_title),
            ..licence(vec![0; 16], Some(vec![0; 16]), false)
        }
    }

    /// Serve `metadata` as the content-metadata endpoint's answer for B0TEST.
    async fn metadata_server(
        metadata: Option<ContentMetadata>,
    ) -> (AudibleClient, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let body = metadata.map(|m| serde_json::json!({ "content_metadata": m }).to_string());
        let (url, seen) = test_support::serve(move |request| {
            match (&body, test_support::path(request).starts_with("/1.0/content/B0TEST/metadata")) {
                (Some(body), true) => test_support::json(200, body),
                _ => test_support::json(404, r#"{"message":"Not found"}"#),
            }
        })
        .await;
        let account = test_support::account("audible-plan-chapters", "Atna|token", 3600);
        (AudibleClient::new(account).unwrap().with_base_url(&url), seen)
    }

    fn requests(seen: &std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> Vec<String> {
        seen.lock().unwrap().iter().map(|r| test_support::path(r).to_string()).collect()
    }

    #[tokio::test]
    async fn the_licensed_version_is_asked_for_and_its_matching_chapters_win() {
        let (client, seen) = metadata_server(Some(metadata("CR!ONE", 3, "Metadata"))).await;
        let (chapters, from) =
            AudibleProvider::plan_chapters(&client, "B0TEST", &aaxc_licence("Licence")).await;

        assert_eq!(from, ChaptersFrom::LicensedVersionMetadata);
        assert_eq!(chapters[0].title, "Metadata");
        let requests = requests(&seen);
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(
            requests[0].ends_with("&acr=CR!ONE&drm_type=Adrm&file_version=3"),
            "{}",
            requests[0]
        );
    }

    #[tokio::test]
    async fn metadata_for_another_recording_or_none_at_all_leaves_the_licence_chapters() {
        let (client, _) = metadata_server(Some(metadata("CR!TWO", 3, "Metadata"))).await;
        let (chapters, from) =
            AudibleProvider::plan_chapters(&client, "B0TEST", &aaxc_licence("Licence")).await;
        assert_eq!((chapters[0].title.as_str(), from), ("Licence", ChaptersFrom::Licence));

        let (client, seen) = metadata_server(None).await;
        let (chapters, from) =
            AudibleProvider::plan_chapters(&client, "B0TEST", &aaxc_licence("Licence")).await;
        assert_eq!((chapters[0].title.as_str(), from), ("Licence", ChaptersFrom::Licence));
        assert_eq!(requests(&seen).len(), 1, "a failed versioned request isn't retried");
    }

    #[tokio::test]
    async fn the_aax_fallback_asks_for_no_metadata() {
        for throttled in [true, false] {
            let (client, seen) = metadata_server(Some(metadata("CR!ONE", 3, "Metadata"))).await;
            let license = DownloadLicense {
                content_metadata: metadata("CR!ONE", 3, "Default version"),
                ..licence(vec![1, 2, 3, 4], None, throttled)
            };
            let (chapters, from) = AudibleProvider::plan_chapters(&client, "B0TEST", &license).await;
            assert!(requests(&seen).is_empty(), "throttled={throttled}: {:?}", requests(&seen));
            assert_eq!(chapters[0].title, "Default version");
            // Timed for Audible's default version, not the AAX file: they don't replace
            // the AAX file's own markers.
            assert_eq!(from, ChaptersFrom::DefaultVersionMetadata);
        }
    }
}
