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

//! Widevine licensing of Audible's DASH deliveries (the Android app's xHE-AAC and
//! spatial renditions).
//!
//! Audible delivers xHE-AAC and E-AC-3 (spatial) audio only under Widevine DRM, and only
//! to Android registrations — which is why LibriSync can register as Android. Nothing
//! here decrypts. A Widevine content key is unwrapped inside the device's Content
//! Decryption Module (CDM) and is never handed to the app; what this module does is the
//! ordinary HTTPS half of the protocol, and it leaves the CDM half to the Android engine
//! (`modules/expo-rust-bridge/.../WidevineL1.kt`):
//!
//! 1. [`AudibleClient::build_download_license_preferring_widevine`] asks `licenserequest`
//!    for a Widevine licence. Granted, its `license_response` is the URL of an MPEG-DASH
//!    manifest rather than an offline file. (Ref: Libation
//!    `FileLiberator/DownloadOptions.Factory.cs` `ChooseContent`, AudibleApi
//!    `Api.Download.cs` `GetDownloadLicenseAsync`.)
//! 2. [`DashManifest`] is that manifest: the media file's `BaseURL`, and the Widevine
//!    `pssh` box (`cenc:pssh`) that seeds the CDM session.
//! 3. The Android engine opens a `MediaDrm` session and gets a licence challenge for that
//!    PSSH; [`AudibleClient::widevine_drm_license`] posts it to `/drmlicense` and returns
//!    the licence for the CDM (Ref: AudibleApi `Api.Download.cs` `WidevineDrmLicense`).
//! 4. The engine feeds the downloaded CENC file through the CDM a chunk at a time, and
//!    `crypto::widevine` rebuilds the decrypted samples into a clear MP4 (Ref:
//!    audible-cli `spatial-l1-adb`, `_l1/dash.py` and `_l1/mp4.py`).
//!
//! The content key never leaves the device's trusted execution environment. The
//! decrypted samples are the original compressed audio (xHE-AAC or E-AC-3 frames), so the
//! M4B keeps the exact bits Audible serves, with every channel.

use base64::{engine::general_purpose, Engine as _};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::api::client::AudibleClient;
use crate::api::content::{ChapterTitlesType, DownloadQuality};
use crate::api::license::{request_codecs, ContentLicense, DownloadLicense, LicenseRequest};
use crate::api::registration_profiles::RegistrationFamily;
use crate::error::{LibationError, Result};
use crate::providers::Headers;

/// Which Widevine-protected rendition of a title to ask Audible for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidevineRendition {
    /// xHE-AAC, the Android app's default codec: speech at a third of AAC-LC's bitrate.
    /// AAC-LC is offered alongside it, so a title without an xHE-AAC rendition still
    /// comes under Widevine (Libation's request shape).
    Xhe,
    /// Spatial audio: Dolby E-AC-3 JOC (Atmos). Asked for by name, since listing AC-4
    /// makes Audible serve AC-4 instead (audible-cli `_l1/dash.py`).
    Spatial,
}

impl WidevineRendition {
    /// The setting value naming this rendition: `xhe` or `spatial`. Anything else is
    /// `None`, so an unknown or older setting falls back rather than failing.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "xhe" | "xhe_aac" | "xhe-aac" => Some(Self::Xhe),
            "spatial" => Some(Self::Spatial),
            _ => None,
        }
    }

    /// The setting value naming this rendition.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Xhe => "xhe",
            Self::Spatial => "spatial",
        }
    }
}

impl LicenseRequest {
    /// A download licence request for the Widevine rendition `rendition` of a title.
    ///
    /// Widevine content is only delivered to Android registrations, which is the device
    /// type LibriSync registers as (see `AUDIBLE_DEVICE_REGISTRATION.md`). The request
    /// shapes are the two clients known to be answered with Widevine:
    ///
    /// - xHE-AAC: Libation asks for `drm_types: [Widevine, Mpeg]` with codecs
    ///   `[mp4a.40.42, mp4a.40.2]` (`ChooseContent`, `Codecs.xHE_AAC` + `AAC_LC`).
    /// - spatial: audible-cli asks for `drm_types: [Widevine, Adrm, Mpeg]` with the one
    ///   codec `ec+3` and `spatial: true` (`_l1/dash.py`).
    ///
    /// Both carry the response groups of a download licence, so the chapters, content
    /// reference and PDF link arrive with it exactly as with an ADRM licence.
    pub fn widevine_download(quality: DownloadQuality, rendition: WidevineRendition) -> Self {
        use crate::api::content::DrmType;
        let (drm_types, codecs, spatial) = match rendition {
            WidevineRendition::Xhe => (
                vec![DrmType::Widevine, DrmType::Mpeg],
                vec![request_codecs::XHE_AAC.to_string(), request_codecs::AAC_LC.to_string()],
                false,
            ),
            WidevineRendition::Spatial => (
                vec![DrmType::Widevine, DrmType::Adrm, DrmType::Mpeg],
                vec![request_codecs::EC_3.to_string()],
                true,
            ),
        };
        Self {
            supported_media_features: crate::api::license::SupportedMediaFeatures {
                drm_types,
                codecs,
                chapter_titles_type: ChapterTitlesType::Tree,
                previews: false,
                catalog_samples: false,
            },
            spatial,
            consumption_type: crate::api::license::ConsumptionType::Download,
            tenant_id: "Audible".to_string(),
            quality,
            response_groups: Self::RESPONSE_GROUPS.to_string(),
        }
    }
}

/// The MPEG-DASH manifest (MPD) a Widevine licence points at.
///
/// Audible's manifest describes one audio representation served as a single
/// CENC-encrypted file (`segment-base`), not as segments.
#[derive(Debug, Clone, PartialEq)]
pub struct DashManifest {
    /// Absolute URL of the encrypted media file, the manifest's first `BaseURL` resolved
    /// against the manifest's own URL.
    pub media_url: String,
    /// The Widevine `pssh` box as the manifest carries it: base64 of the whole box,
    /// which is the init data Android's `MediaDrm` takes as it is.
    pub pssh: String,
    /// `mediaPresentationDuration`, in seconds. 0 when absent.
    pub duration_s: f64,
    /// The representation's `codecs` attribute, e.g. `mp4a.40.42` or `ec-3`.
    pub codec: String,
    /// The representation's `audioSamplingRate`, 0 when absent.
    pub sample_rate: u32,
    /// Channels from `AudioChannelConfiguration@value` (6 = 5.1 …), `None` when the
    /// manifest says nothing this understands.
    pub channels: Option<u32>,
}

/// The `schemeIdUri` naming the Widevine system in a `ContentProtection` element.
pub const WIDEVINE_SCHEME: &str = "urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed";

const DASH_NS: &str = "urn:mpeg:dash:schema:mpd:2011";
const CENC_NS: &str = "urn:mpeg:cenc:2013";

impl DashManifest {
    /// Parse the manifest `xml` served at `manifest_url` (its address resolves the
    /// media `BaseURL`).
    ///
    /// # Errors
    /// - `InvalidApiResponse` — not XML, or without a `BaseURL`, a Widevine `pssh`, or a
    ///   `Representation`
    /// - `InvalidInput` — the manifest URL or the resolved media URL is not a URL
    pub fn parse(xml: &str, manifest_url: &str) -> Result<Self> {
        let invalid = |message: String| LibationError::InvalidApiResponse { message, response_body: None };

        let doc = roxmltree::Document::parse(xml)
            .map_err(|e| invalid(format!("The DASH manifest is not XML: {e}")))?;
        let root = doc.root_element();
        if !root.has_tag_name((DASH_NS, "MPD")) {
            return Err(invalid(format!(
                "The DASH manifest's root element is <{}>, not an MPD",
                root.tag_name().name()
            )));
        }

        let first_text = |tag: &str| {
            root.descendants()
                .find(|n| n.has_tag_name((DASH_NS, tag)))
                .and_then(|n| n.text())
                .map(str::trim)
                .filter(|t| !t.is_empty())
        };

        let base = first_text("BaseURL")
            .ok_or_else(|| invalid("The DASH manifest has no BaseURL".to_string()))?;
        let media_url = join_url(manifest_url, base)?;

        let pssh = widevine_pssh(root)
            .ok_or_else(|| invalid("The DASH manifest has no Widevine pssh".to_string()))?;

        let duration_s = root
            .attribute("mediaPresentationDuration")
            .and_then(parse_iso8601_duration)
            .unwrap_or(0.0);

        let representation = root
            .descendants()
            .find(|n| n.has_tag_name((DASH_NS, "Representation")))
            .ok_or_else(|| invalid("The DASH manifest has no Representation".to_string()))?;
        let codec = representation.attribute("codecs").unwrap_or_default().to_string();
        let sample_rate = representation
            .attribute("audioSamplingRate")
            .and_then(|r| r.trim().parse::<u32>().ok())
            .unwrap_or(0);

        let channels = root
            .descendants()
            .filter(|n| n.has_tag_name((DASH_NS, "AudioChannelConfiguration")))
            .find_map(|n| n.attribute("value"))
            .and_then(dash_channels);

        Ok(Self { media_url, pssh, duration_s, codec, sample_rate, channels })
    }

    /// The Widevine `pssh` box as a CDM takes it as init data: base64 of the box's
    /// bytes. The manifest carries it as base64 text, which this decodes and encodes
    /// again, so line breaks or another alphabet in the manifest cannot reach the device.
    /// The text itself must not be handed over as the box: a CDM given it finds no
    /// PSSH, and the challenge it then makes names no content.
    ///
    /// # Errors
    /// `InvalidApiResponse` when the manifest's `cenc:pssh` is not base64.
    pub fn pssh_base64(&self) -> Result<String> {
        let text: Vec<u8> = self
            .pssh
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        general_purpose::STANDARD
            .decode(&text)
            .map(|bytes| general_purpose::STANDARD.encode(bytes))
            .map_err(|e| LibationError::InvalidApiResponse {
                message: format!("The DASH manifest's Widevine pssh is not base64: {e}"),
                response_body: None,
            })
    }
}

/// The base64 `cenc:pssh` under the Widevine `ContentProtection` scheme. A manifest
/// that labels its protection elements but has no Widevine one yields `None`: the CDM
/// would have no Widevine init data to challenge with. Unlabelled ones are accepted as
/// Widevine (Audible's manifests carry only Widevine).
fn widevine_pssh(root: roxmltree::Node) -> Option<String> {
    fn is_widevine(node: roxmltree::Node) -> Option<bool> {
        let scheme = node.parent()?.attribute("schemeIdUri")?;
        Some(scheme.eq_ignore_ascii_case(WIDEVINE_SCHEME))
    }
    fn value(node: roxmltree::Node) -> Option<String> {
        node.text().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
    }
    let mut unlabelled = None;
    for node in root.descendants().filter(|n| n.has_tag_name((CENC_NS, "pssh"))) {
        match is_widevine(node) {
            Some(true) => return value(node),
            None => unlabelled = unlabelled.or_else(|| value(node)),
            Some(false) => {}
        }
    }
    unlabelled
}

/// Channels for a DASH `AudioChannelConfiguration@value`: the `channelConfiguration`
/// number of ISO/IEC 23009-1 Table 8 (or a URI ending in it). Only the values whose
/// layout is unambiguous are mapped; `None` for anything else, so a caller never shows
/// a made-up count.
fn dash_channels(value: &str) -> Option<u32> {
    match value.rsplit(':').next()?.trim() {
        "1" => Some(1), // 1/0: centre
        "2" => Some(2), // 2/0: stereo
        "6" => Some(6), // 3/2 + LFE: 5.1
        "7" => Some(8), // 3/4 + LFE: 7.1
        _ => None,
    }
}

/// Resolve a manifest's relative `BaseURL` against the manifest's own URL.
fn join_url(manifest_url: &str, base: &str) -> Result<String> {
    let url = |s: &str| {
        Url::parse(s).map_err(|e| {
            LibationError::InvalidInput(format!("The DASH manifest's URL is not a URL: {e}"))
        })
    };
    url(base)
        .or_else(|_| url(manifest_url)?.join(base).map_err(|e| {
            LibationError::InvalidInput(format!("The DASH manifest's BaseURL is not a URL: {e}"))
        }))
        .map(|u| u.to_string())
}

/// `P[nD][T[nH][nM][n[.f]S]]`, the form a DASH `mediaPresentationDuration` takes
/// (e.g. `PT53M52.672S`). `None` for anything else.
pub fn parse_iso8601_duration(text: &str) -> Option<f64> {
    let re = regex::Regex::new(
        r"^P(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:([\d.]+)S)?)?$",
    )
    .ok()?;
    let groups = re.captures(text.trim())?;
    let number = |i: usize| groups.get(i).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
    let seconds = number(1) * 86_400.0 + number(2) * 3_600.0 + number(3) * 60.0 + number(4);
    (seconds > 0.0).then_some(seconds)
}

/// A granted Widevine licence and the manifest it points at.
#[derive(Debug, Clone)]
pub struct WidevineDownload {
    /// The licence itself: chapters, content reference, PDF link.
    pub license: ContentLicense,
    /// Where the encrypted media is, and the PSSH to licence it with.
    pub manifest: DashManifest,
}

/// The licence a download was granted: an offline AAXC/AAX/MP3 file, or a Widevine
/// delivery whose decryption happens on the device.
pub enum LicensedDownload {
    Standard(DownloadLicense),
    Widevine(WidevineDownload),
}

impl LicensedDownload {
    /// The licence's metadata: chapters, content reference, PDF link.
    pub fn content_metadata(&self) -> &crate::api::content::ContentMetadata {
        match self {
            Self::Standard(license) => &license.content_metadata,
            Self::Widevine(download) => &download.license.content_metadata,
        }
    }

    /// The licence's `pdf_url`, when it names a supplement.
    pub fn pdf_url(&self) -> Option<&str> {
        match self {
            Self::Standard(license) => license.pdf_url.as_deref(),
            Self::Widevine(download) => download.license.pdf_url.as_deref(),
        }
    }
}

/// Headers for fetching a Widevine delivery's manifest and media from Audible's DASH
/// endpoints: the player SDK's User-Agent, which they expect (audible-cli `_l1/dash.py`
/// `PLAYER_UA`); the media URL is signed and needs no credentials.
pub fn player_headers() -> Headers {
    Headers::from([(
        "User-Agent".to_string(),
        crate::client_profiles::current().audible_widevine_player_user_agent,
    )])
}

impl AudibleClient {
    /// The licence for `asin`, asking first for its Widevine rendition `rendition`.
    ///
    /// Audible grants those to Android registrations only, so for any other account this
    /// is [`Self::build_download_license`], without a request bound to be refused.
    ///
    /// One Widevine licence request; when Audible answers with another scheme or the
    /// manifest is unusable, the standard path may add its own request:
    ///
    /// - granted as Widevine: the manifest is fetched and this is
    ///   [`LicensedDownload::Widevine`];
    /// - granted as ADRM or Mpeg instead (Audible chose another scheme it was offered):
    ///   that licence is used as [`Self::build_download_license`] would have used it;
    /// - refused as throttled or as not entitled: the answer [`Self::build_download_license`]
    ///   gives to the same refusal — the legacy AAX download, or the refusal itself —
    ///   without asking `licenserequest` again;
    /// - any other failure (the title has no such rendition, the manifest is unusable):
    ///   the standard ADRM licence, through [`Self::build_download_license`] and its
    ///   fallbacks.
    ///
    /// # Errors
    /// As [`Self::build_download_license`], plus `InvalidApiResponse` for a granted
    /// Widevine licence whose manifest can't be read.
    pub async fn build_download_license_preferring_widevine(
        &self,
        asin: &str,
        quality: DownloadQuality,
        rendition: WidevineRendition,
    ) -> Result<LicensedDownload> {
        let android = {
            let account = self.account();
            let account = account.lock().await;
            account.identity.as_ref().is_some_and(|identity| {
                identity.registration_profile().family() == RegistrationFamily::Android
            })
        };
        if !android {
            log::info!("audible: {rendition:?} needs an Android registration; asking for the standard licence for {asin}");
            return self
                .build_download_license(asin, quality, false)
                .await
                .map(LicensedDownload::Standard);
        }

        let request = LicenseRequest::widevine_download(quality, rendition);
        let license = match self.request_license(asin, &request).await {
            Ok(license) => license,
            Err(error @ LibationError::LicenseDenied { throttled: true, .. })
            | Err(error @ LibationError::LicenseDenied { not_entitled: true, .. }) => {
                log::warn!("audible: {rendition:?} licence for {asin} refused ({error})");
                return self.recover_license_refusal(asin, error).await.map(LicensedDownload::Standard);
            }
            Err(error) => {
                log::warn!("audible: no {rendition:?} licence for {asin} ({error}); asking for the standard licence");
                return self
                    .build_download_license(asin, quality, false)
                    .await
                    .map(LicensedDownload::Standard);
            }
        };

        if license.drm_type != crate::api::content::DrmType::Widevine {
            log::info!("audible: {asin} licensed as {:?} rather than Widevine", license.drm_type);
            return self.download_license_from(asin, license).await.map(LicensedDownload::Standard);
        }

        let Some(manifest_url) = license
            .license_response
            .as_deref()
            .map(str::trim)
            .filter(|url| url.starts_with("http"))
        else {
            log::warn!("audible: the Widevine licence for {asin} names no manifest; asking for the standard licence");
            return self
                .build_download_license(asin, quality, false)
                .await
                .map(LicensedDownload::Standard)
                .map_err(|fallback| {
                    Self::with_fallback_failure(
                        LibationError::InvalidApiResponse {
                            message: format!(
                                "Audible granted a Widevine licence for {asin} without a DASH manifest URL"
                            ),
                            response_body: None,
                        },
                        "The standard licence",
                        &fallback,
                    )
                });
        };
        let manifest = match self.fetch_dash_manifest(manifest_url).await {
            Ok(manifest) => manifest,
            Err(error) => {
                log::warn!(
                    "audible: the Widevine manifest for {asin} is unusable ({error}); asking for the standard licence"
                );
                return self
                    .build_download_license(asin, quality, false)
                    .await
                    .map(LicensedDownload::Standard)
                    .map_err(|fallback| Self::with_fallback_failure(error, "The standard licence", &fallback));
            }
        };
        log::info!(
            "audible: {asin} licensed as Widevine {} ({} ch, {} Hz, {:.0} s)",
            manifest.codec,
            manifest.channels.map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
            manifest.sample_rate,
            manifest.duration_s
        );
        Ok(LicensedDownload::Widevine(WidevineDownload { license, manifest }))
    }

    /// Fetch and parse the DASH manifest a Widevine licence points at.
    pub async fn fetch_dash_manifest(&self, url: &str) -> Result<DashManifest> {
        let user_agent = crate::client_profiles::current().audible_widevine_player_user_agent;
        let xml = self.get_absolute_text(url, &user_agent).await?;
        DashManifest::parse(&xml, url)
    }

    /// Exchange a CDM's licence challenge for the title's Widevine licence.
    ///
    /// `POST /1.0/content/{asin}/drmlicense` with the challenge as
    /// base64 `licenseChallenge` (AudibleApi `Api.Download.cs` `WidevineDrmLicense`).
    /// Sent once: like a licence request, Audible counts it. The licence comes back as
    /// base64 `license`; the decoded bytes go to `MediaDrm.provideKeyResponse`.
    ///
    /// # Errors
    /// - `InvalidApiResponse` — a `message`/`reason` instead of a licence, no `license`
    ///   field, or one that is not base64
    /// - `ApiRequestFailed`, `NetworkError` — as for any API request
    pub async fn widevine_drm_license(&self, asin: &str, challenge: &[u8]) -> Result<Vec<u8>> {
        let endpoint = format!("/1.0/content/{asin}/drmlicense");
        let body = serde_json::json!({
            "consumption_type": "Download",
            "drm_type": "Widevine",
            "tenant_id": "Audible",
            "licenseChallenge": general_purpose::STANDARD.encode(challenge),
        });
        let response: serde_json::Value = self.post_once(&endpoint, &body).await?;

        let text = |name: &str| {
            response
                .get(name)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("null"))
        };
        if let Some(message) = text("message") {
            return Err(LibationError::InvalidApiResponse {
                message: match text("reason") {
                    Some(reason) => format!("Audible refused the Widevine licence for {asin}: {message} ({reason})"),
                    None => format!("Audible refused the Widevine licence for {asin}: {message}"),
                },
                response_body: None,
            });
        }
        let license = text("license").ok_or_else(|| LibationError::InvalidApiResponse {
            message: format!(
                "Audible's Widevine licence for {asin} has no license (fields: {})",
                response.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(",")).unwrap_or_default()
            ),
            response_body: None,
        })?;
        general_purpose::STANDARD.decode(license).map_err(|e| {
            LibationError::InvalidApiResponse {
                message: format!("Audible's Widevine licence for {asin} is not base64: {e}"),
                response_body: None,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An MPD of the shape Audible serves: one adaptation set, one representation,
    /// a segment-base URL and a Widevine PSSH.
    const MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" xmlns:cenc="urn:mpeg:cenc:2013"
     profiles="urn:mpeg:dash:profile:isoff-on-demand:2011" type="static"
     mediaPresentationDuration="PT10H1M2.500S" minBufferTime="PT2S">
  <Period id="0" start="PT0S">
    <AdaptationSet id="0" contentType="audio" mimeType="audio/mp4" lang="en" startWithSAP="1">
      <Accessibility id="1" schemeIdUri="urn:mpeg:dash:audioChannelConfiguration:2011" value="6"/>
      <Role id="0" value="main"/>
      <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc" cenc:default_KID="01234567-89ab-cdef-0123-456789abcdef"/>
      <ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed">
        <cenc:pssh>AAAAWnBzc2gAAAAA7e+LqXnWSs6g7Icn3NUh4QAAAEdhUkEACkc3T2hUM1VqUWZB</cenc:pssh>
      </ContentProtection>
      <AudioChannelConfiguration id="0" schemeIdUri="urn:mpeg:dash:audioChannelConfiguration:2011" value="6"/>
      <Representation id="0" codecs="ec-3" audioSamplingRate="48000" bandwidth="704000">
        <BaseURL>https://dash.example.invalid/media/B0BOOK?sig=x</BaseURL>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>
"#;

    #[test]
    fn a_manifest_yields_the_media_url_pssh_and_format() {
        let m = DashManifest::parse(MANIFEST, "https://www.audible.com/dash/B0BOOK.mpd?token=t").unwrap();
        assert_eq!(m.media_url, "https://dash.example.invalid/media/B0BOOK?sig=x");
        assert_eq!(m.pssh, "AAAAWnBzc2gAAAAA7e+LqXnWSs6g7Icn3NUh4QAAAEdhUkEACkc3T2hUM1VqUWZB");
        assert!((m.duration_s - 36_062.5).abs() < 1e-6, "{}", m.duration_s);
        assert_eq!(m.codec, "ec-3");
        assert_eq!(m.sample_rate, 48_000);
        assert_eq!(m.channels, Some(6));
    }

    #[test]
    fn a_relative_media_url_is_resolved_against_the_manifest() {
        let m = DashManifest::parse(MANIFEST.replace("https://dash.example.invalid/media/", "media/").as_str(),
            "https://www.audible.com/dash/B0BOOK.mpd?token=t").unwrap();
        assert_eq!(m.media_url, "https://www.audible.com/dash/media/B0BOOK?sig=x");

        let root = DashManifest::parse(MANIFEST, "https://www.audible.com/dash/").unwrap();
        assert_eq!(root.media_url, "https://dash.example.invalid/media/B0BOOK?sig=x");

        // An absolute BaseURL needs no manifest URL; a relative one does.
        DashManifest::parse(MANIFEST, "not a url").unwrap();
        let relative = MANIFEST.replace("https://dash.example.invalid/media/", "media/");
        let error = DashManifest::parse(&relative, "not a url").unwrap_err();
        assert!(matches!(error, LibationError::InvalidInput(_)), "{error:?}");
    }

    #[test]
    fn a_manifest_without_a_widevine_pssh_or_a_base_url_is_refused() {
        let no_pssh = MANIFEST.replace("<cenc:pssh>", "<cenc:x>").replace("</cenc:pssh>", "</cenc:x>");
        let error = DashManifest::parse(&no_pssh, "https://a/b.mpd").unwrap_err().to_string();
        assert!(error.contains("no Widevine pssh"), "{error}");

        // Another scheme's PSSH is not Widevine init data.
        let other = MANIFEST.replace("urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed", "urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95");
        assert!(DashManifest::parse(&other, "https://a/b.mpd").unwrap_err().to_string().contains("no Widevine pssh"));

        // Unlabelled protection is accepted as Widevine.
        let unlabelled = MANIFEST.replace(" schemeIdUri=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"", "");
        assert!(DashManifest::parse(&unlabelled, "https://a/b.mpd").is_ok());

        let no_base = MANIFEST.replace("<BaseURL>https://dash.example.invalid/media/B0BOOK?sig=x</BaseURL>", "");
        assert!(DashManifest::parse(&no_base, "https://a/b.mpd").unwrap_err().to_string().contains("no BaseURL"));

        // A sign-in page in the manifest's place is well-formed XML, but not an MPD.
        let page = DashManifest::parse("<html><body>Sign in</body></html>", "https://a/b.mpd").unwrap_err();
        assert!(matches!(page, LibationError::InvalidApiResponse { .. }), "{page:?}");
        assert!(page.to_string().contains("root element is <html>"), "{page}");

        let broken = DashManifest::parse("<MPD><Period></MPD>", "https://a/b.mpd").unwrap_err();
        assert!(broken.to_string().contains("not XML"), "{broken}");
    }

    #[test]
    fn the_pssh_reaches_the_device_as_the_box_in_base64() {
        const URL: &str = "https://dash.example.invalid/dash/B0BOOK.mpd";
        let parse = |xml: &str| DashManifest::parse(xml, URL).unwrap();

        // Clean base64 comes back as it is, and decodes to the PSSH box itself.
        let pssh = parse(MANIFEST).pssh_base64().unwrap();
        assert_eq!(pssh, parse(MANIFEST).pssh);
        let bytes = general_purpose::STANDARD.decode(&pssh).unwrap();
        assert_eq!(&bytes[4..8], b"pssh");

        // Line breaks in the manifest's text are not bytes of the box.
        let wrapped = format!("{}\n  {}", &pssh[..20], &pssh[20..]);
        let text = MANIFEST.replace(&pssh, &wrapped);
        assert_ne!(text, MANIFEST);
        assert_eq!(parse(&text).pssh_base64().unwrap(), pssh);

        // Text that is not base64 is refused rather than handed to a CDM.
        let text = MANIFEST.replace(&pssh, "not base64!");
        let error = parse(&text).pssh_base64().unwrap_err();
        assert!(
            matches!(error, LibationError::InvalidApiResponse { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn iso8601_durations_parse_and_anything_else_is_none() {
        assert_eq!(parse_iso8601_duration("PT53M52.672S"), Some(53.0 * 60.0 + 52.672));
        assert_eq!(parse_iso8601_duration("P1DT2H"), Some(86_400.0 + 7_200.0));
        assert_eq!(parse_iso8601_duration("PT0S"), None);
        assert_eq!(parse_iso8601_duration("10:00"), None);
        assert_eq!(parse_iso8601_duration("PT"), None);
    }

    #[test]
    fn the_licence_request_has_the_shape_each_reference_client_sends() {
        let xhe = LicenseRequest::widevine_download(DownloadQuality::High, WidevineRendition::Xhe);
        let json = serde_json::to_value(&xhe).unwrap();
        assert_eq!(json["supported_media_features"]["drm_types"], serde_json::json!(["Widevine", "Mpeg"]));
        assert_eq!(json["supported_media_features"]["codecs"], serde_json::json!(["mp4a.40.42", "mp4a.40.2"]));
        assert_eq!(json["supported_media_features"]["chapter_titles_type"], "Tree");
        assert_eq!(json["spatial"], false);
        assert_eq!(json["consumption_type"], "Download");
        assert_eq!(json["tenant_id"], "Audible");
        assert_eq!(json["quality"], "High");
        assert_eq!(json["response_groups"], LicenseRequest::RESPONSE_GROUPS);

        let spatial = LicenseRequest::widevine_download(DownloadQuality::Normal, WidevineRendition::Spatial);
        let json = serde_json::to_value(&spatial).unwrap();
        assert_eq!(json["supported_media_features"]["drm_types"], serde_json::json!(["Widevine", "Adrm", "Mpeg"]));
        assert_eq!(json["supported_media_features"]["codecs"], serde_json::json!(["ec+3"]));
        assert_eq!(json["spatial"], true);
        assert_eq!(json["quality"], "Normal");
        assert_eq!(json["supported_media_features"]["previews"], false);
        assert_eq!(json["supported_media_features"]["catalog_samples"], false);
    }

    #[test]
    fn rendition_names_round_trip_and_unknown_names_are_none() {
        for rendition in [WidevineRendition::Xhe, WidevineRendition::Spatial] {
            assert_eq!(WidevineRendition::parse(rendition.as_str()), Some(rendition));
            assert_eq!(serde_json::to_value(rendition).unwrap(), rendition.as_str());
        }
        assert_eq!(WidevineRendition::parse(" XHE_AAC "), Some(WidevineRendition::Xhe));
        assert_eq!(WidevineRendition::parse("xhe-aac"), Some(WidevineRendition::Xhe));
        assert_eq!(WidevineRendition::parse("standard"), None);
        assert_eq!(WidevineRendition::parse(""), None);
    }

    #[test]
    fn player_headers_carry_the_player_user_agent_only() {
        let headers = player_headers();
        assert_eq!(headers.len(), 1);
        assert_eq!(
            headers.get("User-Agent"),
            Some(&crate::client_profiles::current().audible_widevine_player_user_agent)
        );
    }

    #[test]
    fn dash_channel_values_map_to_channel_counts() {
        assert_eq!(dash_channels("6"), Some(6));
        assert_eq!(dash_channels("2"), Some(2));
        assert_eq!(dash_channels("urn:mpeg:dash:audioChannelConfiguration:2011"), None);
        assert_eq!(dash_channels("urn:example:cfg:7"), Some(8));
        assert_eq!(dash_channels("14"), None);
        assert_eq!(dash_channels(""), None);
    }

    // ----- the licence flow against a local server -----

    use crate::api::client::test_support::{self, Reply};

    fn client(url: &str) -> AudibleClient {
        client_registered_as(RegistrationFamily::Android, url)
    }

    fn client_registered_as(family: RegistrationFamily, url: &str) -> AudibleClient {
        let mut account = test_support::account("widevine-plan", "Atna|token", 3600);
        account.identity.as_mut().unwrap().device_type = family.device_type().to_string();
        AudibleClient::new(account).unwrap().with_base_url(url)
    }

    /// A granted Widevine licence for B0WV whose manifest is at `manifest_url`.
    fn widevine_licence(manifest_url: &str) -> String {
        format!(
            r#"{{"content_license":{{"asin":"B0WV","status_code":"Granted","drm_type":"Widevine","license_response":"{manifest_url}","pdf_url":"https://cds.example.invalid/companion.pdf?sig=1","content_metadata":{{"chapter_info":{{"runtime_length_ms":1000,"chapters":[{{"title":"One","start_offset_ms":0,"length_ms":1000}}]}},"content_reference":{{"acr":"CR!WV","asin":"B0WV","codec":"ec-3","content_size_in_bytes":123456,"file_version":"3","marketplace":"AF2M0KC94RCEA","sku":"BK_1","tempo":"1.0","version":"2"}}}}}}}}"#
        )
    }

    fn adrm_licence() -> &'static str {
        r#"{"content_license":{"asin":"B0WV","status_code":"Granted","drm_type":"Adrm","content_metadata":{"content_url":{"offline_url":"https://cds.example.invalid/bk.aaxc?voucherId=cdn:T"},"content_reference":{"acr":"CR!A","asin":"B0WV","codec":"mp4a.40.2","file_version":"3"}},"voucher":{"key":"AAECAwQFBgcICQoLDA0ODw==","iv":"AAECAwQFBgcICQoLDA0ODw=="}}}"#
    }

    #[tokio::test]
    async fn a_widevine_licence_brings_its_manifest_and_keeps_the_licences_metadata() {
        // The licence names the manifest by absolute URL, which is this server's own
        // address: known only once it is listening, so passed to the handler afterwards.
        static SERVER: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        let (url, seen) = test_support::serve(|request| {
            if request.starts_with("GET /dash/B0WV.mpd") {
                return Reply::Respond(200, "application/dash+xml", MANIFEST.to_string());
            }
            if request.starts_with("POST /1.0/content/B0WV/licenserequest") {
                let manifest = format!("{}/dash/B0WV.mpd?token=t", SERVER.lock().unwrap());
                return test_support::json(200, &widevine_licence(&manifest));
            }
            test_support::json(404, "{}")
        })
        .await;
        *SERVER.lock().unwrap() = url.clone();

        let licensed = client(&url)
            .build_download_license_preferring_widevine("B0WV", DownloadQuality::High, WidevineRendition::Spatial)
            .await
            .unwrap();
        let LicensedDownload::Widevine(widevine) = &licensed else {
            panic!("expected a Widevine licence")
        };
        assert_eq!(widevine.manifest.media_url, "https://dash.example.invalid/media/B0BOOK?sig=x");
        assert_eq!(widevine.manifest.codec, "ec-3");
        assert_eq!(licensed.pdf_url(), Some("https://cds.example.invalid/companion.pdf?sig=1"));
        let info = widevine.license.content_metadata.content_reference.as_ref().unwrap();
        assert_eq!(info.acr.as_deref(), Some("CR!WV"));
        assert_eq!(info.content_size_in_bytes, Some(123_456));
        assert_eq!(widevine.license.content_metadata.chapter_info.as_ref().unwrap().chapters.len(), 1);

        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "one licence request, one manifest fetch: {requests:?}");
        let licence_request = requests.iter().find(|r| r.contains("/licenserequest")).unwrap();
        let body: serde_json::Value =
            serde_json::from_str(licence_request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["supported_media_features"]["drm_types"], serde_json::json!(["Widevine", "Adrm", "Mpeg"]));
        assert_eq!(body["supported_media_features"]["codecs"], serde_json::json!(["ec+3"]));
        assert_eq!(body["spatial"], true);
        let manifest_request = requests.iter().find(|r| r.starts_with("GET /dash/")).unwrap();
        assert!(manifest_request.to_ascii_lowercase().contains("x-amz-access-token: atna|token"), "{manifest_request}");
        assert!(
            manifest_request.contains(&format!("user-agent: {}", crate::client_profiles::current().audible_widevine_player_user_agent)),
            "{manifest_request}"
        );
    }

    #[tokio::test]
    async fn an_adrm_answer_to_the_widevine_request_is_used_without_asking_again() {
        let (url, seen) = test_support::serve(|request| {
            if request.starts_with("POST /1.0/content/B0WV/licenserequest") {
                test_support::json(200, adrm_licence())
            } else {
                test_support::json(404, "{}")
            }
        })
        .await;
        let licensed = client(&url)
            .build_download_license_preferring_widevine("B0WV", DownloadQuality::High, WidevineRendition::Xhe)
            .await
            .unwrap();
        let LicensedDownload::Standard(license) = &licensed else {
            panic!("expected the standard licence, got a Widevine one")
        };
        assert_eq!(license.download_url, "https://cds.example.invalid/bk.aaxc?voucherId=cdn:T");
        assert_eq!(license.decryption_keys.as_ref().unwrap()[0].key_part_1.len(), 16);
        assert_eq!(seen.lock().unwrap().len(), 1, "no second licence request");
    }

    #[tokio::test]
    async fn an_iphone_registration_is_only_ever_asked_the_standard_licence() {
        let (url, seen) = test_support::serve(|_| test_support::json(200, adrm_licence())).await;
        let licensed = client_registered_as(RegistrationFamily::Iphone, &url)
            .build_download_license_preferring_widevine("B0WV", DownloadQuality::High, WidevineRendition::Xhe)
            .await
            .unwrap();
        assert!(matches!(licensed, LicensedDownload::Standard(_)));
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].contains("Widevine"), "{}", requests[0]);
    }

    #[tokio::test]
    async fn a_manifest_that_cannot_be_read_falls_back_to_the_standard_licence() {
        let (url, seen) = test_support::serve(|request| {
            if request.starts_with("POST /1.0/content/B0WV/licenserequest") {
                let n = REQUESTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // The Widevine request, then the standard one.
                if n == 0 {
                    // A manifest URL nothing answers.
                    return test_support::json(200, &widevine_licence("http://127.0.0.1:1/dash/B0WV.mpd"));
                }
                return test_support::json(200, adrm_licence());
            }
            test_support::json(404, "{}")
        })
        .await;
        static REQUESTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        REQUESTS.store(0, std::sync::atomic::Ordering::SeqCst);
        let licensed = client(&url)
            .build_download_license_preferring_widevine("B0WV", DownloadQuality::High, WidevineRendition::Xhe)
            .await
            .unwrap();
        assert!(matches!(licensed, LicensedDownload::Standard(_)));
        assert_eq!(seen.lock().unwrap().iter().filter(|r| r.contains("/licenserequest")).count(), 2);
    }

    #[tokio::test]
    async fn the_challenge_is_exchanged_for_the_licences_bytes() {
        const LICENSE: &[u8] = &[0u8, 8, 15, 242, 255, 7];
        let (url, seen) = test_support::serve(|request| {
            assert!(request.starts_with("POST /1.0/content/B0WV/drmlicense"), "{request}");
            test_support::json(
                200,
                &format!(r#"{{"license":"{}","message":null,"reason":null}}"#, general_purpose::STANDARD.encode(LICENSE)),
            )
        })
        .await;
        let got = client(&url).widevine_drm_license("B0WV", b"challenge-bytes").await.unwrap();
        assert_eq!(got, LICENSE);
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 1, "never retried");
        let body: serde_json::Value =
            serde_json::from_str(requests[0].split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body, serde_json::json!({
            "consumption_type": "Download", "drm_type": "Widevine", "tenant_id": "Audible",
            "licenseChallenge": general_purpose::STANDARD.encode(b"challenge-bytes")
        }));
    }

    #[tokio::test]
    async fn a_refused_challenge_and_a_licence_without_content_are_errors() {
        let (url, _) = test_support::serve(|_| {
            test_support::json(200, r#"{"license":null,"message":"License not granted","reason":"Denied"}"#)
        })
        .await;
        let error = client(&url).widevine_drm_license("B0WV", b"c").await.unwrap_err();
        assert!(error.to_string().contains("License not granted (Denied)"), "{error}");

        let (url, _) = test_support::serve(|_| test_support::json(200, r#"{"foo":1}"#)).await;
        let error = client(&url).widevine_drm_license("B0WV", b"c").await.unwrap_err();
        assert!(error.to_string().contains("has no license (fields: foo)"), "{error}");

        let (url, _) = test_support::serve(|_| test_support::json(200, r#"{"license":"not base64!!"}"#)).await;
        assert!(client(&url).widevine_drm_license("B0WV", b"c").await.unwrap_err().to_string().contains("not base64"));

        let (url, seen) = test_support::serve(|_| test_support::json(503, "{}")).await;
        assert!(client(&url).widevine_drm_license("B0WV", b"c").await.is_err());
        assert_eq!(seen.lock().unwrap().len(), 1, "a 5xx is not retried either");
    }
}
