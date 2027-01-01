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

//! License and download voucher management
//!
//! # Reference C# Sources
//! - **External: `AudibleApi/Api.cs`** - GetDownloadLicenseAsync(asin, quality, chapterTitles, drmType, requestSpatial, aacCodec, spatialCodec)
//! - **`FileLiberator/AudioDecodable.cs`** - License request and voucher handling
//! - **`FileLiberator/DownloadOptions.cs`** - License information structures (LicenseInfo)
//! - **`FileLiberator/DownloadOptions.Factory.cs`** - ChooseContent() for AAX vs Widevine selection (lines 57-112)
//! - **`AaxDecrypter/AudiobookDownloadBase.cs`** - Download URL resolution
//! - **`AudibleUtilities/Widevine/Cdm.Api.cs`** - Widevine license requests (for AAXC)
//!
//! # License Request Flow
//!
//! ## AAX/AAXC Flow (Audible DRM)
//! 1. Request license with quality tier (Normal, High, Extreme)
//! 2. Receive ContentLicense with:
//!    - Voucher (contains key/IV for AAX or AAXC)
//!    - ContentMetadata (chapter info, codec, content reference)
//!    - ContentUrl (download URL)
//! 3. DRM type detection:
//!    - AAX: Key length is 4 bytes (activation bytes)
//!    - AAXC: Key length is 16 bytes + 16 bytes (key pairs)
//! 4. Use voucher to access CDN download URL
//! 5. Download encrypted file
//!
//! Reference: DownloadOptions.cs:69-76 - DRM type detection based on key length
//!
//! ## Widevine Flow (MPEG-DASH)
//! Reference: DownloadOptions.Factory.cs:68-112
//!
//! 1. Request Widevine license with codec preferences
//! 2. Receive ContentLicense with:
//!    - LicenseResponse (MPEG-DASH manifest URL)
//!    - ContentMetadata
//! 3. Download MPEG-DASH manifest (MPD file)
//! 4. Extract content URI from manifest
//! 5. Generate Widevine license challenge
//! 6. Exchange challenge for license keys via WidevineDrmLicense endpoint
//! 7. Parse license to extract decryption keys
//! 8. Use keys to decrypt DASH segments
//!
//! # API Endpoints
//!
//! ## License Request
//! **POST** `/1.0/content/{asin}/licenserequest`
//!
//! Request body (JSON):
//! ```json
//! {
//!   "quality": "Extreme",
//!   "consumption_type": "Download",
//!   "drm_type": "Mpeg",
//!   "chapter_titles_type": "Tree",
//!   "request_spatial": false,
//!   "aac_codec": "AAC_LC",
//!   "spatial_codec": "EC_3"
//! }
//! ```
//!
//! Response: ContentLicense with voucher/keys
//!
//! ## Widevine License Exchange
//! **POST** `/1.0/content/{asin}/licenseRequest`
//!
//! Request body: Widevine license challenge (binary)
//! Response: Widevine license response (binary)
//!
//! Reference: DownloadOptions.Factory.cs:100 - api.WidevineDrmLicense()

use crate::api::client::AudibleClient;
use crate::api::content::{ChapterTitlesType, ContentMetadata, DownloadQuality, DrmType};
use crate::error::{LibationError, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};

// ============================================================================
// LICENSE REQUEST STRUCTURES
// ============================================================================

/// License request parameters
/// Reference: DownloadOptions.Factory.cs:64-84 - api.GetDownloadLicenseAsync() parameters
///
/// C# method signature:
/// ```csharp
/// Task<ContentLicense> GetDownloadLicenseAsync(
///     string asin,
///     DownloadQuality quality,
///     ChapterTitlesType chapterTitlesType,
///     DrmType drmType,
///     bool requestSpatial,
///     Codecs aacCodecChoice,
///     Codecs spatialCodecChoice
/// )
/// ```
#[derive(Debug, Clone, Serialize)]
pub struct LicenseRequest {
    /// Media features the client can play. Audible expects this nested object; a flat
    /// body is accepted but yields a license without `content_metadata.content_url`.
    /// Reference: AudibleApi/Api.Download.cs:150-160 - GetDownloadLicenseAsync
    #[serde(rename = "supported_media_features")]
    pub supported_media_features: SupportedMediaFeatures,

    /// Request spatial (Dolby Atmos) audio.
    #[serde(rename = "spatial")]
    pub spatial: bool,

    /// Consumption type (Download vs Streaming)
    /// Always "Download" for offline use
    #[serde(rename = "consumption_type")]
    pub consumption_type: ConsumptionType,

    /// Always "Audible".
    #[serde(rename = "tenant_id")]
    pub tenant_id: String,

    /// Download quality (Normal, High, Extreme)
    #[serde(rename = "quality")]
    pub quality: DownloadQuality,

    /// Response groups. `content_reference` and `chapter_info` are what carry the
    /// codec/size and the chapter markers; without them the license comes back thin.
    #[serde(rename = "response_groups")]
    pub response_groups: String,
}

/// The `supported_media_features` object of a license request.
/// Reference: AudibleApi/Api.Download.cs:152-160
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupportedMediaFeatures {
    /// DRM schemes the client accepts, e.g. `["Adrm", "Mpeg"]`. Audible picks one and
    /// reports it back as the license's `drm_type`.
    #[serde(rename = "drm_types")]
    pub drm_types: Vec<DrmType>,

    /// Audio codecs, as the MIME-style names the licence endpoint expects — these are
    /// *not* the names Audible uses when reporting a codec back.
    /// Reference: AudibleApi/Api.Download.cs:25-30 - class Codecs
    #[serde(rename = "codecs")]
    pub codecs: Vec<String>,

    /// Chapter titles type (Flat or Tree)
    #[serde(rename = "chapter_titles_type")]
    pub chapter_titles_type: ChapterTitlesType,

    #[serde(rename = "previews")]
    pub previews: bool,

    #[serde(rename = "catalog_samples")]
    pub catalog_samples: bool,
}

/// Consumption type for license request
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConsumptionType {
    /// Download for offline playback
    #[serde(rename = "Download")]
    Download,

    /// Streaming playback
    #[serde(rename = "Streaming")]
    Streaming,
}

/// Codec identifiers accepted by the license endpoint.
/// Reference: AudibleApi/Api.Download.cs:25-30
pub mod request_codecs {
    pub const AAC_LC: &str = "mp4a.40.2";
    pub const XHE_AAC: &str = "mp4a.40.42";
    pub const EC_3: &str = "ec+3";
    pub const AC_4: &str = "ac-4";
}

impl LicenseRequest {
    /// Response groups Audible needs in order to return the download URL, chapters and
    /// codec details. Reference: AudibleApi/Api.Download.cs:175.
    pub const RESPONSE_GROUPS: &'static str =
        "last_position_heard,pdf_url,content_reference,chapter_info";

    /// A download request for `drm_type`, always offering `Mpeg` as the fallback scheme
    /// the way the reference client does (podcast episodes are plain MP3).
    pub fn download(quality: DownloadQuality, drm_type: DrmType) -> Self {
        Self {
            supported_media_features: SupportedMediaFeatures {
                // Deliberately NOT offering Widevine or xHE-AAC, unlike the official app.
                // The metadata endpoint reports `mp4a.40.2` for these titles, but offering
                // xHE makes Audible answer in xHE/Widevine terms (`M4A_XHE`, a DASH
                // manifest instead of an offline URL) — a shape this client cannot consume.
                // Ask only for what we can actually decrypt.
                drm_types: vec![drm_type, DrmType::Mpeg],
                codecs: vec![request_codecs::AAC_LC.to_string()],
                chapter_titles_type: ChapterTitlesType::Tree,
                previews: false,
                catalog_samples: false,
            },
            spatial: false,
            consumption_type: ConsumptionType::Download,
            tenant_id: "Audible".to_string(),
            quality,
            response_groups: Self::RESPONSE_GROUPS.to_string(),
        }
    }
}

impl Default for LicenseRequest {
    fn default() -> Self {
        Self::download(DownloadQuality::High, DrmType::Adrm)
    }
}

// ============================================================================
// LICENSE RESPONSE STRUCTURES
// ============================================================================

/// Voucher with decryption key and IV
/// Reference: AudibleApi.Common.VoucherDtoV10, DownloadOptions.Factory.cs:53-54
///
/// C# properties:
/// - Key (string) - Base64 encoded decryption key
/// - Iv (string) - Base64 encoded initialization vector
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Voucher {
    /// Decryption key (Base64 encoded)
    /// - AAX: 4 bytes (activation bytes)
    /// - AAXC: 16 bytes (key part 1)
    #[serde(rename = "key")]
    pub key: String,

    /// Initialization vector (Base64 encoded)
    /// - AAX: None
    /// - AAXC: 16 bytes (key part 2)
    #[serde(rename = "iv", skip_serializing_if = "Option::is_none")]
    pub iv: Option<String>,
}

/// Content license response
/// Reference: AudibleApi.Common.ContentLicense, DownloadOptions.Factory.cs:42-55
///
/// C# properties:
/// - DrmType (DrmType) - Actual DRM type returned
/// - ContentMetadata (ContentMetadata) - Chapter info, codec, content reference
/// - Voucher (VoucherDtoV10) - Decryption keys for Adrm
/// - LicenseResponse (string) - MPEG-DASH manifest URL for Widevine
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ContentLicense {
    /// Actual DRM type provided by API
    /// May differ from requested type
    /// Reference: DownloadOptions.Factory.cs:86 - contentLic.DrmType check
    #[serde(rename = "drm_type")]
    pub drm_type: DrmType,

    /// Content metadata with chapters and codec info
    #[serde(rename = "content_metadata")]
    pub content_metadata: ContentMetadata,

    /// Voucher with decryption keys (for Adrm/AAX/AAXC)
    /// Reference: DownloadOptions.Factory.cs:46-50 - ToKeys(license.Voucher)
    #[serde(rename = "voucher", skip_serializing_if = "Option::is_none")]
    pub voucher: Option<Voucher>,

    /// MPEG-DASH manifest URL (for Widevine)
    /// Reference: DownloadOptions.Factory.cs:90 - contentLic.LicenseResponse
    #[serde(rename = "license_response", skip_serializing_if = "Option::is_none")]
    pub license_response: Option<String>,

    /// Where the title's PDF supplement can be fetched, or `None` when Audible says it
    /// has none. Requested by the `pdf_url` response group. A signed link that needs no
    /// auth headers and expires.
    /// Reference: AudibleApi.Common/ContentLicenseDtoV10.generated.cs (`PdfUrl`)
    #[serde(rename = "pdf_url", default, skip_serializing_if = "Option::is_none")]
    pub pdf_url: Option<String>,
}

/// Download license with all necessary information
/// Higher-level structure combining ContentLicense with decryption keys
///
/// Reference: DownloadOptions.Factory.cs:41-55 - LicenseInfo private class
pub struct DownloadLicense {
    /// DRM type
    pub drm_type: DrmType,

    /// Content metadata
    pub content_metadata: ContentMetadata,

    /// Decryption keys (parsed from voucher)
    /// Reference: DownloadOptions.cs:19 - KeyData[]?
    pub decryption_keys: Option<Vec<KeyData>>,

    /// Download URL (extracted from content_metadata or DASH manifest)
    pub download_url: String,

    /// Audible refused the AAXC licence as `CustomerThrottled` and this licence came
    /// from the legacy AAX fallback instead. The licence is usable, but the account is
    /// throttled: anything that paces licence requests must back off as if the request
    /// had been refused.
    pub throttled_fallback: bool,

    /// The licence's `pdf_url`: the title's PDF supplement, from the very licence the
    /// audiobook download uses, so the supplement never costs a second licence request
    /// (Libation e97c6825, `LicenseInfo.PdfUrl`). `None` when the licence names none, and
    /// always for the AAX fallback, which is not a licence.
    pub pdf_url: Option<String>,
}

/// Key data for decryption
/// Reference: AaxDecrypter/KeyData.cs, DownloadOptions.Factory.cs:53-54
///
/// C# constructor:
/// ```csharp
/// new KeyData(voucher.Key, voucher.Iv)
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyData {
    /// Decryption key part 1
    /// - AAX: 4 bytes (activation bytes)
    /// - AAXC: 16 bytes
    #[serde(rename = "key_part_1")]
    pub key_part_1: Vec<u8>,

    /// Decryption key part 2 (optional)
    /// - AAX: None
    /// - AAXC: 16 bytes
    #[serde(rename = "key_part_2", skip_serializing_if = "Option::is_none")]
    pub key_part_2: Option<Vec<u8>>,
}

impl KeyData {
    /// Create KeyData from hex-encoded key and IV
    ///
    /// # Reference
    /// For AAXC files, the decrypted voucher contains hex-encoded keys
    /// Reference: ContentLicenseDtoV10.cs voucher JSON format
    ///
    /// # Arguments
    /// * `key_hex` - Hex-encoded key (32 hex chars = 16 bytes)
    /// * `iv_hex` - Optional hex-encoded IV (32 hex chars = 16 bytes)
    ///
    /// # Returns
    /// KeyData with decoded bytes
    pub fn from_hex(key_hex: &str, iv_hex: Option<&str>) -> Result<Self> {
        let key_bytes = hex::decode(key_hex)
            .map_err(|e| LibationError::InvalidInput(format!("Invalid hex key: {}", e)))?;

        let iv_bytes = if let Some(iv_str) = iv_hex {
            Some(
                hex::decode(iv_str)
                    .map_err(|e| LibationError::InvalidInput(format!("Invalid hex IV: {}", e)))?,
            )
        } else {
            None
        };

        Ok(Self {
            key_part_1: key_bytes,
            key_part_2: iv_bytes,
        })
    }

    /// Create KeyData from Base64 encoded key and IV
    ///
    /// # Reference
    /// C# code: DownloadOptions.Factory.cs:53-54
    /// ```csharp
    /// private static KeyData[]? ToKeys(VoucherDtoV10? voucher)
    ///     => voucher is null ? null : [new KeyData(voucher.Key, voucher.Iv)];
    /// ```
    pub fn from_base64(key: &str, iv: Option<&str>) -> Result<Self> {
        use base64::{engine::general_purpose, Engine as _};

        let key_bytes = general_purpose::STANDARD
            .decode(key)
            .map_err(|e| LibationError::InvalidInput(format!("Invalid base64 key: {}", e)))?;

        let iv_bytes =
            if let Some(iv_str) = iv {
                Some(general_purpose::STANDARD.decode(iv_str).map_err(|e| {
                    LibationError::InvalidInput(format!("Invalid base64 IV: {}", e))
                })?)
            } else {
                None
            };

        Ok(Self {
            key_part_1: key_bytes,
            key_part_2: iv_bytes,
        })
    }

    /// Decrypt license_response to extract voucher with activation bytes
    ///
    /// # Reference
    /// C# code: AudibleApi.Common/ContentLicenseDtoV10.cs:19-47 - DecryptLicenseResponse()
    ///
    /// For AAXC files, the license_response field contains an AES-encrypted voucher.
    /// The decryption key and IV are derived from SHA256 hash of:
    /// - device_type + device_serial + amazon_account_id + asin
    ///
    /// AAXC scheme described in:
    /// https://patchwork.ffmpeg.org/project/ffmpeg/patch/17559601585196510@sas2-2fa759678732.qloud-c.yandex.net/
    ///
    /// # Arguments
    /// * `license_response_b64` - Base64-encoded encrypted license response
    /// * `device_type` - Device type (e.g., "A2CZJZGLK2JJVM")
    /// * `device_serial` - Device serial number
    /// * `account_id` - Amazon account ID
    /// * `asin` - Book ASIN
    ///
    /// # Returns
    /// KeyData with decryption keys (4 bytes for AAX, 16+16 bytes for AAXC)
    ///
    /// # Errors
    /// - `InvalidInput` - Invalid base64 or decryption failed
    pub fn from_license_response(
        license_response_b64: &str,
        device_type: &str,
        device_serial: &str,
        account_id: &str,
        asin: &str,
    ) -> Result<Self> {
        use aes::Aes128;
        use base64::{engine::general_purpose, Engine as _};
        use cbc::{
            cipher::{BlockDecryptMut, KeyIvInit},
            Decryptor,
        };
        use sha2::{Digest, Sha256};

        // Decode base64 ciphertext
        // Reference: ContentLicenseDtoV10.cs:38
        let ciphertext = general_purpose::STANDARD
            .decode(license_response_b64)
            .map_err(|e| {
                LibationError::InvalidInput(format!("Invalid base64 license_response: {}", e))
            })?;

        // Derive key and IV from SHA256 hash
        // Reference: ContentLicenseDtoV10.cs:24-36
        // C# uses 16-byte key + 16-byte IV (AES-128-CBC)
        let key_components = format!("{}{}{}{}", device_type, device_serial, account_id, asin);
        let hash = Sha256::digest(key_components.as_bytes());

        // Key = first 16 bytes, IV = last 16 bytes
        let key: [u8; 16] = hash[0..16].try_into().unwrap();
        let iv: [u8; 16] = hash[16..32].try_into().unwrap();

        // Decrypt using AES-128-CBC (no padding)
        // Reference: ContentLicenseDtoV10.cs:40-43 - uses Aes.Create() with 16-byte key
        type Aes128CbcDec = Decryptor<Aes128>;

        let cipher = Aes128CbcDec::new_from_slices(&key, &iv).map_err(|e| {
            LibationError::InvalidInput(format!("Failed to create cipher: {:?}", e))
        })?;

        // Decrypt in place
        let mut buffer = ciphertext.clone();
        let plaintext = cipher
            .decrypt_padded_mut::<cbc::cipher::block_padding::NoPadding>(&mut buffer)
            .map_err(|e| {
                LibationError::InvalidInput(format!("Failed to decrypt license_response: {:?}", e))
            })?;

        // Remove null bytes and parse as ASCII
        // Reference: ContentLicenseDtoV10.cs:44
        let plaintext_no_nulls: Vec<u8> =
            plaintext.iter().copied().take_while(|&b| b != 0).collect();

        let json_str = String::from_utf8(plaintext_no_nulls).map_err(|e| {
            LibationError::InvalidInput(format!("Decrypted license is not valid UTF-8: {}", e))
        })?;

        // Never log json_str: it contains the AES key/iv for the audiobook.

        // Parse JSON to get Voucher
        // Reference: ContentLicenseDtoV10.cs:46 - VoucherDtoV10.FromJson(plainText)
        let voucher: Voucher = serde_json::from_str(&json_str).map_err(|e| {
            // Do not include json_str in the error: it contains the key/iv.
            LibationError::InvalidInput(format!("Failed to parse decrypted voucher JSON: {}", e))
        })?;

        // Convert voucher to KeyData
        // Check if key is hex (32 chars) or base64 (24 chars)
        if voucher.key.len() == 32 {
            // Hex-encoded (AAXC format from decrypted license_response)
            Self::from_hex(&voucher.key, voucher.iv.as_deref())
        } else {
            // Base64-encoded (from structured voucher field)
            Self::from_base64(&voucher.key, voucher.iv.as_deref())
        }
    }

    /// Determine file type based on key lengths
    ///
    /// # Reference
    /// C# code: DownloadOptions.cs:69-72
    /// ```csharp
    /// InputType
    /// = licInfo.DrmType is AudibleApi.Common.DrmType.Widevine ? AAXClean.FileType.Dash
    /// : licInfo.DrmType is AudibleApi.Common.DrmType.Adrm && licInfo.DecryptionKeys?.Length == 1 && licInfo.DecryptionKeys[0].KeyPart1.Length == 4 && licInfo.DecryptionKeys[0].KeyPart2 is null ? AAXClean.FileType.Aax
    /// : licInfo.DrmType is AudibleApi.Common.DrmType.Adrm && licInfo.DecryptionKeys?.Length == 1 && licInfo.DecryptionKeys[0].KeyPart1.Length == 16 && licInfo.DecryptionKeys[0].KeyPart2?.Length == 16 ? AAXClean.FileType.Aaxc
    /// : null;
    /// ```
    pub fn file_type(&self, drm_type: DrmType) -> FileType {
        match drm_type {
            DrmType::Widevine => FileType::Dash,
            DrmType::Mpeg => FileType::Mp3,
            DrmType::Adrm => {
                // AAX: 4-byte key, no IV
                if self.key_part_1.len() == 4 && self.key_part_2.is_none() {
                    FileType::Aax
                }
                // AAXC: 16-byte key + 16-byte IV
                else if self.key_part_1.len() == 16
                    && self.key_part_2.as_ref().map(|iv| iv.len()) == Some(16)
                {
                    FileType::Aaxc
                } else {
                    FileType::Unknown
                }
            }
            DrmType::None => FileType::Mp3,
        }
    }
}

/// File type based on DRM and key structure
/// Reference: AAXClean.FileType (external library), DownloadOptions.cs:39
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileType {
    /// Legacy AAX format (4-byte activation bytes)
    Aax,

    /// Current AAXC format (16-byte key pairs)
    Aaxc,

    /// MPEG-DASH format (Widevine)
    Dash,

    /// Unencrypted MP3
    Mp3,

    /// Unknown format
    Unknown,
}

// ============================================================================
// API FUNCTIONS
// ============================================================================

impl AudibleClient {
    fn download_license_request(quality: DownloadQuality, drm_type: DrmType) -> LicenseRequest {
        LicenseRequest::download(quality, drm_type)
    }

    fn should_retry_license_as_mpeg(error: &LibationError) -> bool {
        let message = error.to_string();
        message.contains("Sable(AssetInfos)")
            || message.contains("Unable to retrieve asset details")
            || message.contains("non_audio asset")
    }

    /// The Mpeg retry of an ADRM licence request that failed with an asset error
    /// ([`Self::should_retry_license_as_mpeg`]): podcast episodes are plain MP3 assets,
    /// and Audible rejects ADRM for them with a Sable asset-details error, then accepts a
    /// Download+Mpeg request. One more licence request, never the AAX service.
    ///
    /// Which error leads when the retry fails too: the same kind of asset error (a 4xx
    /// that says nothing more than the ADRM one did, usually a misleading "not an MP3")
    /// keeps the ADRM error as the root cause; anything else the retry ran into (a
    /// refusal of any kind, a rejected token, a network or 5xx failure, an unreadable
    /// response) is the real answer and leads with its own classification, so a
    /// transient failure stays retryable. The other reason is kept after it.
    async fn retry_license_as_mpeg(
        &self,
        asin: &str,
        quality: DownloadQuality,
        adrm_error: LibationError,
    ) -> Result<ContentLicense> {
        let mpeg_request = Self::download_license_request(quality, DrmType::Mpeg);
        match self.get_download_license(asin, &mpeg_request).await {
            Ok(license) => Ok(license),
            Err(retry) if Self::should_fall_back_to_aax(&retry) => {
                let primary = if Self::is_asset_unavailable(&adrm_error) {
                    Self::asset_unavailable(adrm_error)
                } else {
                    adrm_error
                };
                Err(Self::with_fallback_failure(primary, "Retrying as an MP3 (Mpeg) licence", &retry))
            }
            Err(retry) => Err(Self::with_fallback_failure(retry, "The ADRM licence request", &adrm_error)),
        }
    }

    /// Request download license for an audiobook
    ///
    /// # Reference
    /// C# method: `Api.GetDownloadLicenseAsync(asin, quality, chapterTitles, drmType, ...)`
    /// Location: DownloadOptions.Factory.cs:57-112 - ChooseContent()
    ///
    /// # Endpoint
    /// `POST /1.0/content/{asin}/licenserequest`
    ///
    /// # Arguments
    /// * `asin` - Audible product ID
    /// * `request` - License request parameters (quality, DRM type, codecs)
    ///
    /// # Returns
    /// Content license with voucher/keys and metadata
    ///
    /// # Errors
    /// - `ApiRequestFailed` - API request failed
    /// - `InvalidApiResponse` - Response parsing failed
    /// - `LicenseDenied` - Audible refused the licence (in a 200, or a 4xx carrying
    ///   `license_denial_reasons`); `throttled` / `not_entitled` say why
    ///
    /// # Example
    /// ```rust,no_run
    /// # use rust_core::api::client::AudibleClient;
    /// # use rust_core::api::auth::Account;
    /// # use rust_core::api::license::LicenseRequest;
    /// # async fn example() -> rust_core::error::Result<()> {
    /// let account = Account::new("user@example.com".to_string())?;
    /// let client = AudibleClient::new(account)?;
    /// let request = LicenseRequest::default();
    /// let license = client.get_download_license("B002V5D7B0", &request).await?;
    /// println!("DRM type: {:?}", license.drm_type);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn get_download_license(
        &self,
        asin: &str,
        request: &LicenseRequest,
    ) -> Result<ContentLicense> {
        self.request_license(asin, request)
            .await
            .map_err(Self::rate_limit_as_throttle)
    }

    /// HTTP 429 from `licenserequest` is Audible rate-limiting the account, the same
    /// thing `CustomerThrottled` says inside a 200. Report it as a throttled refusal so
    /// callers back off (`error_code()` = `license_throttled`) instead of treating it as
    /// a network blip and retrying into it. 5xx stays a transport error.
    fn rate_limit_as_throttle(error: LibationError) -> LibationError {
        if !Self::is_rate_limited(&error) {
            return error;
        }
        LibationError::LicenseDenied {
            reason: "Audible is rate-limiting download licences for this account (HTTP 429). \
                     Wait a while, then try again."
                .to_string(),
            throttled: true,
            not_entitled: false,
        }
    }

    fn is_rate_limited(error: &LibationError) -> bool {
        matches!(
            error,
            LibationError::ApiRequestFailed { status_code: Some(429), .. }
                | LibationError::RateLimitExceeded { .. }
        )
    }

    /// [`Self::get_download_license`] without the 429 mapping, so
    /// [`Self::build_download_license`] can tell an HTTP rate limit (never fall back)
    /// from a `CustomerThrottled` refusal (fall back to AAX).
    pub(crate) async fn request_license(
        &self,
        asin: &str,
        request: &LicenseRequest,
    ) -> Result<ContentLicense> {
        let endpoint = format!("/1.0/content/{}/licenserequest", asin);

        // post_once, not post: a licence request Audible answered must never be retried
        // automatically. Audible counts every one of them, and retrying is how an account
        // gets throttled. post_once re-sends only when the request provably never left
        // (DNS, connect or TLS failure); never after a timeout or any part of an answer.
        let response: serde_json::Value =
            match self.post_once_keeping_error_body(&endpoint, request).await {
                Ok(response) => response,
                Err(failure) => return Err(Self::denial_in_error_status(failure)),
            };

        // The API may wrap in "content_license" or return directly
        let license_json = response.get("content_license").unwrap_or(&response);

        // Audible reports refusals *inside* a 200 response, so the status has to be read
        // before the typed parse. Deserializing straight away turns "your download was
        // denied" into "missing field `content_url`", which is unactionable for a user.
        // Read status_code FIRST: a *granted* licence also carries a `message`
        // ("Ownership: User has Purchase rights"), so a message alone must not be read as
        // a refusal. Reference: AudibleApi/Api.Download.cs:290-317 - GetDownloadLicenseAsync
        match license_json.get("status_code").and_then(|s| s.as_str()) {
            Some(status) if status.eq_ignore_ascii_case("granted") => {}
            Some(status) if status.eq_ignore_ascii_case("denied") => {
                return Err(Self::license_denied_error(license_json));
            }
            Some(status) => {
                return Err(LibationError::InvalidApiResponse {
                    message: format!("Unrecognized license status \"{status}\" for {asin}"),
                    response_body: None,
                });
            }
            None => {
                // No status at all. A bare `message` here is a refusal Audible did not
                // tag with a status (older shape); otherwise report the fields.
                if let Some(message) = license_json.get("message").and_then(|m| m.as_str()) {
                    let denial = Self::license_denied_error(license_json);
                    if let LibationError::LicenseDenied { ref reason, .. } = denial {
                        if reason != "no reason given" {
                            return Err(denial);
                        }
                    }
                    return Err(LibationError::ApiRequestFailed {
                        message: format!(
                            "Audible rejected the license request: {} [fields={}]",
                            Self::redact_customer_id(message),
                            Self::json_keys(license_json)
                        ),
                        status_code: None,
                        endpoint: Some(endpoint),
                    });
                }
                let keys = Self::json_keys(license_json);
                return Err(LibationError::InvalidApiResponse {
                    message: format!(
                        "License response for {asin} has no status_code (fields: {keys})"
                    ),
                    response_body: None,
                });
            }
        }

        serde_json::from_value(license_json.clone()).map_err(|e| {
            LibationError::InvalidApiResponse {
                message: format!(
                    "Failed to parse granted license for {asin}: {e} (fields: {})",
                    Self::json_keys(license_json)
                ),
                response_body: Some(license_json.to_string()),
            }
        })
    }

    /// A licence refusal Audible sent with an HTTP 4xx instead of inside a 200: a JSON
    /// body with `status_code: "Denied"` or `license_denial_reasons`. It is read exactly
    /// as the 200 case is ([`Self::license_denied_error`]), so a throttle stays a throttle
    /// and an entitlement refusal stays one, and [`Self::build_download_license`] treats
    /// them as it treats the 200 ones. Only a 4xx that explains nothing stays an
    /// `ApiRequestFailed` (and goes on to the AAX service). 401 and 429 keep their own
    /// meaning (sign in again; rate limited), whatever the body says.
    fn denial_in_error_status(failure: crate::api::client::OnceFailure) -> LibationError {
        let crate::api::client::OnceFailure { error, error_body } = failure;
        let status = match &error {
            LibationError::ApiRequestFailed { status_code: Some(status), .. }
                if (400..500).contains(status) && !matches!(status, 401 | 429) =>
            {
                *status
            }
            _ => return error,
        };
        let Some(json) = error_body
            .as_deref()
            .and_then(|body| serde_json::from_str::<serde_json::Value>(body).ok())
        else {
            return error;
        };
        let license_json = json.get("content_license").unwrap_or(&json);
        let denied = license_json
            .get("status_code")
            .and_then(|s| s.as_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("denied"))
            || license_json
                .get("license_denial_reasons")
                .and_then(|r| r.as_array())
                .is_some_and(|r| !r.is_empty());
        if !denied {
            return error;
        }
        match Self::license_denied_error(license_json) {
            LibationError::LicenseDenied { reason, throttled, not_entitled } => {
                LibationError::LicenseDenied {
                    reason: format!("{reason} (HTTP {status})"),
                    throttled,
                    not_entitled,
                }
            }
            other => other,
        }
    }

    /// Strip the customer id Audible embeds in denial messages, e.g.
    /// "License not granted to customer [A1TESTCUSTOMER] for asin [B002VA9SWS]".
    /// Upstream does the same before logging. Reference:
    /// AudibleApi/ApiExceptions/ContentLicenseDeniedException.cs:11,33-37
    fn redact_customer_id(message: &str) -> String {
        let mut out = String::with_capacity(message.len());
        let mut rest = message;
        while let Some(open) = rest.find('[') {
            let Some(close_rel) = rest[open..].find(']') else { break };
            let close = open + close_rel;
            let inner = &rest[open + 1..close];
            let looks_like_customer_id = inner.len() >= 11
                && inner.len() <= 21
                && inner.starts_with('A')
                && inner[1..].chars().all(|c| c.is_ascii_alphanumeric());
            out.push_str(&rest[..open]);
            out.push_str(if looks_like_customer_id {
                "[##############]"
            } else {
                &rest[open..=close]
            });
            rest = &rest[close + 1..];
        }
        out.push_str(rest);
        out
    }

    /// Turn a denied license into an error carrying Audible's own reasons.
    /// Reference: AudibleApi/ApiExceptions/ContentLicenseDeniedException.cs
    fn license_denied_error(license_json: &serde_json::Value) -> LibationError {
        let reasons = license_json
            .get("license_denial_reasons")
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default();

        let throttled = reasons.iter().any(|reason| {
            reason
                .get("rejectionReason")
                .and_then(|r| r.as_str())
                .is_some_and(|r| r.eq_ignore_ascii_case("CustomerThrottled"))
        });

        let detail = reasons
            .iter()
            .filter_map(|reason| {
                let validation = reason.get("validationType").and_then(|v| v.as_str());
                let rejection = reason.get("rejectionReason").and_then(|v| v.as_str());
                let message = reason.get("message").and_then(|v| v.as_str());
                match (validation, rejection, message) {
                    (None, None, None) => None,
                    _ => Some(format!(
                        "{}: {}{}",
                        validation.unwrap_or("Unknown"),
                        rejection.unwrap_or("denied"),
                        message
                            .map(|m| format!(" ({})", Self::redact_customer_id(m)))
                            .unwrap_or_default()
                    )),
                }
            })
            .collect::<Vec<_>>()
            .join("; ");

        // Keep every reason, throttled or not: which validator refused (AYCL for podcasts
        // and Plus titles, Ownership for purchases) is what tells the cases apart.
        if throttled {
            return LibationError::LicenseDenied {
                reason: format!(
                    "Audible is temporarily throttling download licences for this account. \
                     Wait a while, then try again. [{detail}]"
                ),
                throttled: true,
                not_entitled: false,
            };
        }

        if Self::is_entitlement_refusal(&reasons) {
            return LibationError::LicenseDenied {
                reason: format!(
                    "Not entitled to this title — Audible Plus catalogue title without an \
                     active membership, or no longer owned. [{detail}]"
                ),
                throttled: false,
                not_entitled: true,
            };
        }

        LibationError::LicenseDenied {
            reason: if detail.is_empty() {
                "no reason given".to_string()
            } else {
                detail
            },
            throttled: false,
            not_entitled: false,
        }
    }

    /// Whether a refusal's reasons say the customer has no right to the title: the
    /// Ownership validator answering `RequesterEligibility` ("No Ownership information
    /// returned by DAOQS"). That is an Audible Plus catalogue title without a
    /// membership, or a title that was returned or removed. The legacy AAX service has
    /// nothing to offer then — it answers with something that isn't audio — so such a
    /// refusal must not fall back.
    ///
    /// Only meaningful for an *unthrottled* refusal: a throttle also lists knock-on
    /// `Membership: RequesterEligibility` reasons, and the caller checks `throttled`
    /// first. Membership alone is not enough either — it appears for owned titles too.
    fn is_entitlement_refusal(reasons: &[serde_json::Value]) -> bool {
        reasons.iter().any(|reason| {
            let field = |name: &str| reason.get(name).and_then(|v| v.as_str()).unwrap_or("");
            field("validationType").eq_ignore_ascii_case("Ownership")
                && field("rejectionReason").eq_ignore_ascii_case("RequesterEligibility")
        })
    }

    /// Add why a fallback (`route`: the legacy AAX service, or the Mpeg retry) failed to
    /// the licence error it was standing in for. The primary error stays the headline and
    /// keeps its classification (`throttled`, `error_code()`), so callers still back off
    /// or defer as they would have; the fallback's reason used to go to stderr, which
    /// Android discards, or replaced the primary outright (AudibleApi d723e27).
    pub(crate) fn with_fallback_failure(
        error: LibationError,
        route: &str,
        fallback: &LibationError,
    ) -> LibationError {
        match error {
            LibationError::LicenseDenied {
                reason,
                throttled,
                not_entitled,
            } => LibationError::LicenseDenied {
                reason: format!("{reason} {route} also failed: {fallback}"),
                throttled,
                not_entitled,
            },
            LibationError::LicenseAssetUnavailable { reason } => {
                LibationError::LicenseAssetUnavailable {
                    reason: format!("{reason} {route} also failed: {fallback}"),
                }
            }
            LibationError::ApiRequestFailed { message, status_code, endpoint } => {
                LibationError::ApiRequestFailed {
                    message: format!("{message}. {route} also failed: {fallback}"),
                    status_code,
                    endpoint,
                }
            }
            LibationError::NetworkError { message, is_transient } => LibationError::NetworkError {
                message: format!("{message}. {route} also failed: {fallback}"),
                is_transient,
            },
            LibationError::AuthenticationFailed { message, account_id } => {
                LibationError::AuthenticationFailed {
                    message: format!("{message}. {route} also failed: {fallback}"),
                    account_id,
                }
            }
            LibationError::InvalidApiResponse { message, response_body } => {
                LibationError::InvalidApiResponse {
                    message: format!("{message}. {route} also failed: {fallback}"),
                    response_body,
                }
            }
            other => other,
        }
    }

    /// Audible has no content reference for the title: a licence error naming
    /// `acr:null` (Sable error 000307 from `licenserequest`). That is an unreleased
    /// pre-order, a title Audible hasn't finished preparing, or a title only delivered
    /// with Widevine. Every error reaching this comes from `licenserequest`, which is
    /// the endpoint upstream requires too.
    /// Reference: Libation `DownloadFailureClassifier.ClassifyApiError`,
    /// `WidevineRecommendation.IsAdrmLicenseUnavailableError` (4bd7796f).
    fn is_asset_unavailable(error: &LibationError) -> bool {
        matches!(error, LibationError::ApiRequestFailed { .. } | LibationError::InvalidApiResponse { .. })
            && error.to_string().contains("acr:null")
    }

    fn asset_unavailable(error: LibationError) -> LibationError {
        LibationError::LicenseAssetUnavailable {
            reason: format!("[{error}]"),
        }
    }

    /// A granted licence without an offline URL. It is an undeliverable asset only when
    /// the licence itself says so: no content reference (`acr` missing or null, as with a
    /// pre-order) or a Widevine licence (whose audio comes from a DASH manifest, which
    /// LibriSync can't use). Anything else is a licence we most likely asked for wrongly,
    /// and must fail loudly (`internal`) rather than be deferred as "not available yet".
    fn no_offline_url(asin: &str, license: &ContentLicense) -> LibationError {
        let has_acr = license
            .content_metadata
            .content_reference
            .as_ref()
            .and_then(|reference| reference.acr.as_deref())
            .map(str::trim)
            .is_some_and(|acr| !acr.is_empty() && !acr.eq_ignore_ascii_case("null"));
        if !has_acr {
            return LibationError::LicenseAssetUnavailable {
                reason: format!(
                    "[Audible granted a {:?} licence for {asin} without a content reference \
                     or an offline download URL]",
                    license.drm_type
                ),
            };
        }
        if license.drm_type == DrmType::Widevine {
            return LibationError::LicenseAssetUnavailable {
                reason: format!(
                    "[Audible granted only a Widevine licence for {asin}, without an offline \
                     download URL]"
                ),
            };
        }
        LibationError::InvalidApiResponse {
            message: format!(
                "Audible granted a {:?} licence for {asin} with a content reference but no \
                 offline download URL (content_metadata fields: {}); the licence request may \
                 be malformed",
                license.drm_type,
                Self::json_keys(
                    &serde_json::to_value(&license.content_metadata).unwrap_or_default()
                )
            ),
            response_body: None,
        }
    }

    /// An HTTP 4xx from `licenserequest` other than a rate limit (429: never retry into
    /// it) or a rejected token (401: the AAX service would get the same token) goes on to
    /// the legacy AAX service, as upstream does for every `ApiErrorException` from the
    /// licence request (AudibleApi `Api.Download.cs` `GetDownloadLicenseAsync`). Throttles
    /// and entitlement refusals arrive as [`LibationError::LicenseDenied`] and are decided
    /// separately; an `acr:null` asset error is decided before this.
    fn should_fall_back_to_aax(error: &LibationError) -> bool {
        matches!(
            error,
            LibationError::ApiRequestFailed { status_code: Some(status), .. }
                if (400..500).contains(status) && !matches!(status, 401 | 429)
        )
    }

    /// Field names of a JSON object, for diagnostics that must not log the values.
    fn json_keys(value: &serde_json::Value) -> String {
        value
            .as_object()
            .map(|obj| obj.keys().cloned().collect::<Vec<_>>().join(","))
            .unwrap_or_else(|| "<not an object>".to_string())
    }

    /// A [`DownloadLicense`] for the legacy AAX path: a CDS download URL plus activation
    /// bytes, in place of an AAXC key/iv pair.
    ///
    /// Activation bytes are 4 bytes (8 hex characters) and are per-account, not per-book,
    /// so FFmpeg takes `-activation_bytes` here rather than `-audible_key`/`-audible_iv`.
    pub async fn aax_download_license(&self, asin: &str) -> Result<DownloadLicense> {
        let download_url = self.aax_workaround_url(asin).await?;

        let (locale, adp_token, private_key, family) = {
            let account_lock = self.account();
            let account = account_lock.lock().await;
            let identity = account.identity.as_ref().ok_or_else(|| {
                LibationError::InvalidState("No identity for AAX fallback".to_string())
            })?;
            (
                identity.locale.clone(),
                identity.adp_token.clone(),
                identity.device_private_key.clone(),
                identity.registration_profile().family(),
            )
        };

        let activation_bytes =
            crate::api::auth::get_activation_bytes(&locale, &adp_token, &private_key, family)
                .await?;

        let key = hex::decode(&activation_bytes).map_err(|e| LibationError::InvalidApiResponse {
            message: format!("Activation bytes are not hex: {e}"),
            response_body: None,
        })?;

        Ok(DownloadLicense {
            drm_type: DrmType::Adrm,
            content_metadata: self.get_content_metadata(asin).await.unwrap_or_default(),
            // 4 bytes marks this as activation bytes; an AAXC key is 16.
            decryption_keys: Some(vec![KeyData { key_part_1: key, key_part_2: None }]),
            download_url,
            throttled_fallback: false,
            pdf_url: None,
        })
    }

    /// Codecs the legacy download service offers, best first.
    /// Reference: AudibleApi/Api.Download.cs:366 (CodecPreferenceOrder).
    const AAX_CODEC_PREFERENCE: [&'static str; 5] = [
        "LC_128_44100_stereo",
        "LC_64_44100_stereo",
        "LC_64_22050_stereo",
        "LC_32_22050_stereo",
        "AAX",
    ];

    /// The "AAX workaround": ask the legacy CDE service for a download URL instead of
    /// asking `licenserequest` for a licence.
    ///
    /// This is a completely separate service from the licence endpoint, authenticated by
    /// ADP signature rather than an access token, and it still serves accounts whose
    /// licence requests are refused with `CustomerThrottled` (verified 2026-09-03: a
    /// throttled account fetched an 806 MB `audio/vnd.audible.aax` asset seconds after
    /// being denied a licence for the same ASIN). The file is classic AAX, decrypted with
    /// activation bytes rather than an AAXC key/iv pair.
    ///
    /// Reference: AudibleApi/Api.Download.cs:334-368 (DownloadAaxWorkaroundAsync).
    pub async fn aax_workaround_url(&self, asin: &str) -> Result<String> {
        // Which encodings does this title actually have?
        let item: serde_json::Value = self
            .get_with_query(
                &format!("/1.0/library/{asin}"),
                &[("response_groups", "product_attrs,relationships")],
            )
            .await?;

        let codecs: Vec<String> = item
            .get("item")
            .unwrap_or(&item)
            .get("available_codecs")
            .and_then(|c| c.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|c| c.get("enhanced_codec").and_then(|e| e.as_str()))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        // Order matters, so walk the preference list rather than intersecting.
        let codec = Self::AAX_CODEC_PREFERENCE
            .iter()
            .find(|preferred| codecs.iter().any(|c| c.eq_ignore_ascii_case(preferred)))
            .map(|c| c.to_string())
            .or_else(|| codecs.first().cloned())
            .ok_or_else(|| LibationError::InvalidApiResponse {
                message: format!("{asin} reports no available codecs; cannot fall back to AAX"),
                response_body: None,
            })?;

        let path = format!(
            "/FionaCDEServiceEngine/FSDownloadContent?type=AUDI&currentTransportMethod=WIFI&key={asin}&codec={codec}"
        );

        let (adp_token, private_key) = {
            let account_lock = self.account();
            let account = account_lock.lock().await;
            let identity = account.identity.as_ref().ok_or_else(|| {
                LibationError::InvalidState("No identity for AAX workaround".to_string())
            })?;
            (
                identity.adp_token.clone(),
                identity.device_private_key.clone(),
            )
        };

        let signature = crate::api::signing::sign_request(
            "GET",
            &path,
            "",
            &adp_token,
            &private_key,
            chrono::Utc::now(),
        )?;

        // The answer is a 302; following it would consume the signed URL here rather
        // than handing it to the downloader.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| LibationError::InternalError(format!("HTTP client: {e}")))?;

        let mut request = client.get(format!("https://cde-ta-g7g.amazon.com{path}"));
        for (name, value) in signature.headers() {
            request = request.header(name, value);
        }

        let response = request.send().await.map_err(|e| LibationError::NetworkError {
            message: format!("AAX workaround request failed: {e}"),
            is_transient: e.is_timeout() || e.is_connect(),
        })?;

        if response.status() != reqwest::StatusCode::FOUND {
            return Err(LibationError::ApiRequestFailed {
                message: format!(
                    "AAX workaround expected a 302 redirect, got HTTP {}",
                    response.status()
                ),
                status_code: Some(response.status().as_u16()),
                endpoint: Some("/FionaCDEServiceEngine/FSDownloadContent".to_string()),
            });
        }

        let url = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|l| l.to_str().ok())
            .ok_or_else(|| LibationError::InvalidApiResponse {
                message: "AAX workaround redirect carried no Location".to_string(),
                response_body: None,
            })?;

        Ok(localize_cds_url(url, &self.store().domain))
    }

    /// Build download license with decryption keys
    ///
    /// # Reference
    /// C# method: DownloadOptions.Factory.cs:57-112 - ChooseContent()
    /// C# class: DownloadOptions.Factory.cs:41-55 - LicenseInfo
    ///
    /// This is a high-level method that:
    /// 1. Requests license from API
    /// 2. Parses voucher to extract keys
    /// 3. Validates download URL is present
    /// 4. Returns structured DownloadLicense
    ///
    /// # Arguments
    /// * `asin` - Audible product ID
    /// * `quality` - Download quality tier
    /// * `prefer_widevine` - Request Widevine DRM if available
    ///
    /// # Returns
    /// Download license ready for use with download/decrypt operations
    ///
    /// # Errors
    /// - `ApiRequestFailed` - License request failed
    /// - `LicenseDenied` - Refused (throttled, not entitled, or plain) and, where it
    ///   applies, the AAX fallback failed too
    /// - `LicenseAssetUnavailable` - No content reference (`acr:null`), or a licence
    ///   without an offline URL that has no content reference or is Widevine-only
    /// - `InvalidApiResponse` - A granted licence with a content reference but no
    ///   offline URL (`internal`: likely a malformed request of ours)
    /// - `InvalidInput` - Invalid voucher data
    pub async fn build_download_license(
        &self,
        asin: &str,
        quality: DownloadQuality,
        prefer_widevine: bool,
    ) -> Result<DownloadLicense> {
        let drm_type = if prefer_widevine {
            DrmType::Widevine
        } else {
            DrmType::Adrm
        };
        let request = Self::download_license_request(quality, drm_type);
        // Podcast episodes are plain MP3 assets. Audible rejects ADRM for them
        // with a Sable asset-details error, then accepts a Download+Mpeg request.
        let mpeg_retry = !prefer_widevine && drm_type == DrmType::Adrm;
        self.request_download_license(asin, quality, &request, mpeg_retry).await
    }

    /// One licence request and every fallback a refused one has: the licence, or the
    /// legacy AAX download that stands in for it.
    ///
    /// Shared by [`Self::build_download_license`] and the Widevine flow
    /// ([`Self::build_download_license_preferring_widevine`](crate::api::widevine::AudibleClient::build_download_license_preferring_widevine)),
    /// so each asks `licenserequest` at most once and every refusal leads to the same
    /// place. `mpeg_retry`: whether a Sable asset error is retried as a Download+Mpeg
    /// request (podcast episodes; only for a request that did not already offer Mpeg).
    async fn request_download_license(
        &self,
        asin: &str,
        quality: DownloadQuality,
        request: &LicenseRequest,
        mpeg_retry: bool,
    ) -> Result<DownloadLicense> {
        let license = match self.request_license(asin, request).await {
            Ok(license) => license,
            // An HTTP rate limit: going on to the AAX service would be retrying into it.
            Err(error) if Self::is_rate_limited(&error) => {
                return Err(Self::rate_limit_as_throttle(error));
            }
            Err(error) if mpeg_retry && Self::should_retry_license_as_mpeg(&error) => {
                self.retry_license_as_mpeg(asin, quality, error).await?
            }
            // Audible refused to licence the download. Since 2026-09-02 it refuses every
            // third-party client with `CustomerThrottled` while serving the official app,
            // and the discriminator is the device registration that issued the token —
            // nothing in the request can change it. The legacy AAX service is unaffected,
            // so take that route rather than failing the download.
            //
            // Upstream has this fallback but only reaches it when `licenserequest`
            // *throws*; a refusal arrives as HTTP 200 with `status_code: "Denied"`, so
            // its escape hatch never fires for the current outage.
            //
            // A throttled refusal stays visible on the result (`throttled_fallback`):
            // the AAX licence is usable, but a caller that paces licence requests must
            // still treat the account as throttled.
            //
            // Except when the customer isn't entitled to the title (an Audible Plus
            // catalogue title without a membership, or no longer owned): the AAX service
            // then answers with something that isn't audio, and the download fails only
            // after it has been fetched. Report the refusal as it is.
            Err(error @ LibationError::LicenseDenied { not_entitled: true, .. }) => {
                log::warn!("Licence for {asin} refused, not entitled: {error}");
                return Err(error);
            }
            Err(error @ LibationError::LicenseDenied { .. }) => {
                return self.recover_license_refusal(asin, error).await;
            }
            // No content reference at all: nothing the AAX service could deliver either.
            Err(error) if Self::is_asset_unavailable(&error) => {
                log::warn!("Licence for {asin}: no downloadable asset ({error})");
                return Err(Self::asset_unavailable(error));
            }
            // Any other 4xx from the licence request: upstream's trigger for the AAX
            // workaround. The primary error survives if that fails too.
            Err(error) if Self::should_fall_back_to_aax(&error) => {
                log::warn!(
                    "Licence request for {asin} failed ({error}); falling back to the AAX service"
                );
                return self.aax_download_license(asin).await.map_err(|fallback| {
                    Self::with_fallback_failure(error, "Legacy AAX download", &fallback)
                });
            }
            Err(error) => return Err(error),
        };
        self.download_license_from(asin, license).await
    }

    /// The answer to a `CustomerThrottled` refusal of a licence request: the legacy AAX
    /// download, marked so licence pacing still backs off; when that fails too, the
    /// refusal, with the AAX failure after it.
    ///
    /// Separated so a request that was not the standard ADRM one — the Widevine request —
    /// meets a throttle with the same route and no second refused request.
    pub(crate) async fn recover_license_refusal(
        &self,
        asin: &str,
        error: LibationError,
    ) -> Result<DownloadLicense> {
        log::warn!("Licence for {asin} refused ({error}); falling back to the AAX service");
        let throttled = matches!(error, LibationError::LicenseDenied { throttled: true, .. });
        self.aax_download_license(asin)
            .await
            .map(|license| DownloadLicense { throttled_fallback: throttled, ..license })
            .map_err(|fallback| Self::with_fallback_failure(error, "Legacy AAX download", &fallback))
    }

    /// A granted licence with decryption keys and its download URL. The granted branch of
    /// [`Self::build_download_license`]: shared with the Widevine flow, which lands here
    /// when Audible answered its request with an ADRM or Mpeg licence.
    pub(crate) async fn download_license_from(
        &self,
        asin: &str,
        license: ContentLicense,
    ) -> Result<DownloadLicense> {
        // Extract download URL
        // Reference: DownloadOptions.cs:61-62
        let download_url = match license
            .content_metadata
            .content_url
            .as_ref()
            .and_then(|url| url.offline_url.clone())
        {
            Some(url) => url,
            None => return Err(Self::no_offline_url(asin, &license)),
        };

        // Parse voucher to keys
        // Reference: DownloadOptions.Factory.cs:46-54 - DecryptionKeys = ToKeys(license.Voucher)
        let decryption_keys = if let Some(ref voucher) = license.voucher {
            // Structured voucher with key/iv fields (already decrypted)
            let key_data = KeyData::from_base64(&voucher.key, voucher.iv.as_deref())?;
            Some(vec![key_data])
        } else if license.drm_type.is_encrypted() {
            if let Some(ref license_response) = license.license_response {
                // For AAXC files, the license_response is AES-encrypted
                // Need device info to decrypt
                // Reference: ContentLicenseDtoV10.cs:13-14, 19-47
                let account_lock = self.account();
                let account = account_lock.lock().await;
                let identity = account.identity.as_ref().ok_or_else(|| {
                    LibationError::InvalidState(
                        "No identity in account - cannot decrypt license_response".to_string(),
                    )
                })?;

                let key_data = KeyData::from_license_response(
                    license_response,
                    &identity.device_type,
                    &identity.device_serial_number,
                    &identity.amazon_account_id,
                    asin,
                )?;
                Some(vec![key_data])
            } else {
                None
            }
        } else {
            None
        };

        Ok(DownloadLicense {
            drm_type: license.drm_type,
            content_metadata: license.content_metadata,
            decryption_keys,
            download_url,
            throttled_fallback: false,
            pdf_url: non_blank(license.pdf_url),
        })
    }

    /// The title's PDF supplement link from a plain download licence, for a book whose
    /// audio is already downloaded (Libation `DownloadOptions.GetSupplementLicenseAsync`,
    /// e97c6825; `DownloadPdf`'s own licence request). One licence request when it is
    /// granted. An MPEG-only title (a podcast) is retried as Mpeg exactly as
    /// [`Self::build_download_license`] does, with the same error precedence; nothing is
    /// ever sent on to the AAX service: that path carries no supplement, and on a refusal
    /// it would be a request for nothing. `Ok(None)` is a granted licence without
    /// `pdf_url`, which is Audible saying the title has no PDF.
    ///
    /// The audiobook download already holds a licence with the link
    /// ([`DownloadLicense::pdf_url`]); use this only when there is no such licence.
    ///
    /// # Errors
    /// As [`Self::build_download_license`] without its AAX fallback: a refusal is
    /// `LicenseDenied` (an HTTP 429 a throttled one), so callers pace it exactly like an
    /// audiobook licence; `acr:null` is `LicenseAssetUnavailable`.
    pub async fn supplement_url(&self, asin: &str) -> Result<Option<String>> {
        let quality = DownloadQuality::High;
        let request = Self::download_license_request(quality, DrmType::Adrm);
        let license = match self.request_license(asin, &request).await {
            Ok(license) => license,
            Err(error) if Self::is_rate_limited(&error) => return Err(Self::rate_limit_as_throttle(error)),
            Err(error) if Self::should_retry_license_as_mpeg(&error) => {
                self.retry_license_as_mpeg(asin, quality, error).await?
            }
            Err(error) if Self::is_asset_unavailable(&error) => return Err(Self::asset_unavailable(error)),
            Err(error) => return Err(error),
        };
        Ok(non_blank(license.pdf_url))
    }

    /// Get download URL for an audiobook
    ///
    /// # Reference
    /// This is a simplified convenience method that combines license request and URL extraction.
    ///
    /// # Arguments
    /// * `asin` - Audible product ID
    /// * `quality` - Download quality tier
    ///
    /// # Returns
    /// Direct CDN download URL (may be temporary/signed)
    ///
    /// # Errors
    /// - As [`Self::build_download_license`]
    ///
    /// # Note
    /// Download URLs may expire after a period (typically 24 hours).
    /// For long-term storage, keep the ASIN and re-request license when needed.
    pub async fn get_download_url(&self, asin: &str, quality: DownloadQuality) -> Result<String> {
        let license = self.build_download_license(asin, quality, false).await?;
        Ok(license.download_url)
    }

    /// Determine DRM type and file format from license
    ///
    /// # Reference
    /// C# code: DownloadOptions.cs:69-76 - InputType detection
    ///
    /// This method inspects the license and decryption keys to determine:
    /// - DRM type (Adrm, Widevine, None)
    /// - File format (AAX, AAXC, DASH, MP3)
    ///
    /// Detection logic:
    /// - Widevine → DASH
    /// - Adrm + 4-byte key, no IV → AAX
    /// - Adrm + 16-byte key + 16-byte IV → AAXC
    /// - None → MP3
    ///
    /// # Arguments
    /// * `license` - Download license to analyze
    ///
    /// # Returns
    /// Detected file type
    pub fn determine_file_type(license: &DownloadLicense) -> FileType {
        if let Some(keys) = &license.decryption_keys {
            if !keys.is_empty() {
                return keys[0].file_type(license.drm_type);
            }
        }

        // No keys - check DRM type
        match license.drm_type {
            DrmType::Widevine => FileType::Dash,
            DrmType::Mpeg => FileType::Mp3,
            DrmType::None => FileType::Mp3,
            _ => FileType::Unknown,
        }
    }

    /// Determine output format based on DRM and configuration
    ///
    /// # Reference
    /// C# code: DownloadOptions.cs:75-79
    /// ```csharp
    /// OutputFormat
    ///     = licInfo.DrmType is not AudibleApi.Common.DrmType.Adrm and not AudibleApi.Common.DrmType.Widevine ||
    ///     (config.AllowLibationFixup && config.DecryptToLossy && licInfo.ContentMetadata.ContentReference.Codec != AudibleApi.Codecs.AC_4)
    ///     ? OutputFormat.Mp3
    ///     : OutputFormat.M4b;
    /// ```
    ///
    /// # Arguments
    /// * `license` - Download license
    /// * `convert_to_mp3` - Whether to convert to lossy MP3 format
    ///
    /// # Returns
    /// Output format (M4b or Mp3)
    pub fn determine_output_format(
        license: &DownloadLicense,
        convert_to_mp3: bool,
    ) -> OutputFormat {
        // Unencrypted content is always MP3
        if !license.drm_type.is_encrypted() {
            return OutputFormat::Mp3;
        }

        // Convert to MP3 if requested, unless it's AC-4 spatial audio
        if convert_to_mp3 {
            if let Some(ref content_ref) = license.content_metadata.content_reference {
                // Audible reports the codec as a free-form string ("aac", "ac-4",
                // "LC_128_44100_stereo", …); only AC-4 spatial audio is worth keeping.
                let is_ac4 = content_ref
                    .codec
                    .as_deref()
                    .is_some_and(|codec| codec.to_ascii_lowercase().contains("ac-4")
                        || codec.to_ascii_lowercase().contains("ac_4"));
                if !is_ac4 {
                    return OutputFormat::Mp3;
                }
            } else {
                // No codec info available, safe to convert to MP3
                return OutputFormat::Mp3;
            }
        }

        // Default to M4B
        OutputFormat::M4b
    }
}

/// Output audio format
/// Reference: AaxDecrypter/OutputFormat.cs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// M4B format (Apple audiobook)
    M4b,

    /// MP3 format (lossy compression)
    Mp3,
}

// ============================================================================
// WIDEVINE LICENSE EXCHANGE (Future Implementation)
// ============================================================================

/// Widevine license challenge and response
///
/// # Reference
/// C# implementation: DownloadOptions.Factory.cs:98-102
/// ```csharp
/// using var session = cdm.OpenSession();
/// var challenge = session.GetLicenseChallenge(dash);
/// var licenseMessage = await api.WidevineDrmLicense(libraryBook.Book.AudibleProductId, challenge);
/// var keys = session.ParseLicense(licenseMessage);
/// ```
///
/// # TODO
/// This requires porting or integrating with a Widevine CDM library.
/// Options:
/// 1. Port Libation's Widevine/Cdm.cs implementation
/// 2. Use existing Rust Widevine library (if available)
/// 3. Interface with Python pywidevine library via FFI
///
/// Key files to port:
/// - AudibleUtilities/Widevine/Cdm.cs
/// - AudibleUtilities/Widevine/Device.cs
/// - AudibleUtilities/Widevine/LicenseProtocol.cs (protobuf definitions)
/// - AudibleUtilities/Widevine/MpegDash.cs (DASH manifest parsing)
impl AudibleClient {
    /// Request Widevine DRM license (exchange challenge for keys)
    ///
    /// # Reference
    /// C# method: `Api.WidevineDrmLicense(asin, challenge)`
    /// Location: DownloadOptions.Factory.cs:100
    ///
    /// # Endpoint
    /// `POST /1.0/content/{asin}/licenseRequest`
    /// Content-Type: application/octet-stream
    ///
    /// # Arguments
    /// * `asin` - Audible product ID
    /// * `challenge` - Widevine license challenge (binary protobuf)
    ///
    /// # Returns
    /// Widevine license response (binary protobuf)
    ///
    /// # Errors
    /// - `NotImplemented` - Widevine support not yet implemented
    /// - `ApiRequestFailed` - License exchange failed
    ///
    /// # Note
    /// This requires Widevine CDM integration which is not yet implemented.
    /// See TODO comments above for implementation options.
    pub async fn widevine_license_exchange(
        &self,
        _asin: &str,
        _challenge: &[u8],
    ) -> Result<Vec<u8>> {
        Err(LibationError::not_implemented(
            "Widevine license exchange requires CDM integration (see license.rs TODO)",
        ))
    }
}

// ============================================================================
// TESTS
// ============================================================================

/// A URL field that is present but blank reads as absent.
fn non_blank(url: Option<String>) -> Option<String> {
    url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty())
}

/// The content belongs to the store it was bought from, not to whichever marketplace
/// the identity happens to be registered with (AudibleApi 05e55be, `Api.Download.cs`:
/// `StoreLocale.TopDomain`). `Locale::domain` is the full store host
/// ("audible.co.uk"), so the whole host is swapped.
fn localize_cds_url(url: &str, store_domain: &str) -> String {
    url.replace("cds.audible.com", &format!("cds.{store_domain}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cds_link_is_rewritten_to_the_store_the_title_is_read_from() {
        let url = "https://cds.audible.com/download?asin=B0X&token=abc";
        assert_eq!(
            localize_cds_url(url, "audible.co.uk"),
            "https://cds.audible.co.uk/download?asin=B0X&token=abc"
        );
        assert_eq!(localize_cds_url(url, "audible.com"), url);

        // The client's store decides, not the identity's marketplace.
        let mut account = crate::api::auth::Account::new("cds".into()).unwrap();
        account.identity = Some(crate::api::auth::Identity::new(
            crate::api::auth::AccessToken {
                token: "Atna|x".into(),
                expires_at: chrono::Utc::now(),
            },
            String::new(),
            String::new(),
            String::new(),
            crate::api::auth::Locale::ca(),
        ));
        let client = AudibleClient::for_store(account, Some("us")).unwrap();
        assert_eq!(client.store().domain, "audible.com");
        assert_eq!(client.base_url(), "https://api.audible.com");
    }

    #[test]
    fn test_key_data_file_type_aax() {
        let key_data = KeyData {
            key_part_1: vec![0x01, 0x02, 0x03, 0x04], // 4 bytes
            key_part_2: None,
        };

        assert_eq!(key_data.file_type(DrmType::Adrm), FileType::Aax);
    }

    #[test]
    fn test_key_data_file_type_aaxc() {
        let key_data = KeyData {
            key_part_1: vec![0; 16],       // 16 bytes
            key_part_2: Some(vec![0; 16]), // 16 bytes
        };

        assert_eq!(key_data.file_type(DrmType::Adrm), FileType::Aaxc);
    }

    #[test]
    fn test_key_data_file_type_widevine() {
        let key_data = KeyData {
            key_part_1: vec![0; 16],
            key_part_2: Some(vec![0; 16]),
        };

        assert_eq!(key_data.file_type(DrmType::Widevine), FileType::Dash);
    }

    #[test]
    fn test_key_data_from_base64() {
        use base64::{engine::general_purpose, Engine as _};

        let key = general_purpose::STANDARD.encode(b"testkey1234567890");
        let iv = general_purpose::STANDARD.encode(b"testiv1234567890");

        let key_data = KeyData::from_base64(&key, Some(&iv)).unwrap();
        assert_eq!(key_data.key_part_1, b"testkey1234567890");
        assert_eq!(key_data.key_part_2, Some(b"testiv1234567890".to_vec()));
    }

    #[test]
    fn denial_messages_do_not_leak_the_customer_id() {
        let raw = "License not granted to customer [A1TESTCUSTOMER] for asin [B002VA9SWS]";
        let clean = AudibleClient::redact_customer_id(raw);
        assert!(!clean.contains("A1TESTCUSTOMER"), "customer id must not survive: {clean}");
        // The ASIN is not personal and stays: it is what makes the error actionable.
        assert!(clean.contains("[B002VA9SWS]"), "asin should be kept: {clean}");
        assert!(clean.contains("[##############]"));

        // Nothing bracketed and harmless should be mangled.
        assert_eq!(AudibleClient::redact_customer_id("no brackets"), "no brackets");
        assert_eq!(AudibleClient::redact_customer_id("[Client] denied"), "[Client] denied");
        // An unclosed bracket must not eat the rest of the message.
        assert_eq!(AudibleClient::redact_customer_id("open [ only"), "open [ only");
    }

    #[test]
    fn test_license_request_default() {
        let request = LicenseRequest::default();
        assert_eq!(request.quality, DownloadQuality::High);
        assert_eq!(request.consumption_type, ConsumptionType::Download);
        assert_eq!(
            request.supported_media_features.chapter_titles_type,
            ChapterTitlesType::Tree
        );

        // The body shape is the contract: Audible returns a license without a
        // content_url for a flat request, which surfaces as an unreadable parse error.
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["tenant_id"], "Audible");
        assert_eq!(json["consumption_type"], "Download");
        assert_eq!(json["spatial"], false);
        assert!(json["response_groups"].as_str().unwrap().contains("chapter_info"));
        let features = &json["supported_media_features"];
        assert_eq!(features["drm_types"][0], "Adrm");
        assert_eq!(features["drm_types"][1], "Mpeg");
        assert_eq!(features["codecs"][0], "mp4a.40.2");
        assert_eq!(features["chapter_titles_type"], "Tree");
        assert_eq!(features["previews"], false);
        assert_eq!(features["catalog_samples"], false);
    }

    // ============================================================================
    // Integration Tests (require real API credentials)
    // ============================================================================

    /// Integration test: Download book B07T2F8VJM using test credentials
    ///
    /// This test demonstrates the complete download flow:
    /// 1. Load authenticated account from test fixture
    /// 2. Request download license for ASIN B07T2F8VJM
    /// 3. Extract download URL from license
    /// 4. Verify URL is valid with HEAD request
    /// 5. Display file size and content type
    ///
    /// # Reference
    /// - C# equivalent: DownloadOptions.Factory.cs:57-112 - ChooseContent()
    /// - C# equivalent: AudiobookDownloadBase.cs:178-216 - OpenNetworkFileStream()
    ///
    /// # Run with
    /// ```bash
    /// cargo test --ignored test_download_book_b07t2f8vjm -- --nocapture
    /// ```
    ///
    /// # Test Book: B07T2F8VJM
    /// Title: "Atomic Habits" by James Clear
    /// This is a popular book chosen for testing as it's widely available
    #[tokio::test]
    #[ignore] // Only run with --ignored flag since it requires real API credentials
    async fn test_download_book_b07t2f8vjm() {
        use crate::api::auth::Account;
        use crate::api::client::AudibleClient;
        use crate::api::registration::RegistrationResponse;

        println!("\n=== Download Book B07T2F8VJM Integration Test ===\n");

        // Step 1: Load test account from fixture
        println!("📦 Loading test account from fixture...");
        const TEST_FIXTURE: &str = include_str!("../../test_fixtures/registration_response.json");

        let reg_response = RegistrationResponse::from_json(TEST_FIXTURE)
            .expect("Failed to parse registration response fixture");

        let locale = crate::api::auth::Locale::us();
        let identity = reg_response
            .to_identity(locale)
            .expect("Failed to convert registration to identity");

        // Create account with identity
        let mut account =
            Account::new(identity.customer_info.user_id.clone()).expect("Failed to create account");
        account.set_account_name(identity.customer_info.name.clone());
        account.set_identity(identity);

        println!("✅ Account loaded: {}", account.masked_log_entry());

        // Step 2: Create API client
        println!("\n🔧 Creating Audible API client...");
        let client = AudibleClient::new(account).expect("Failed to create API client");
        println!("✅ Client created");

        // Step 3: Request download license for B07T2F8VJM
        const TEST_ASIN: &str = "B07T2F8VJM";
        println!("\n📥 Requesting download license for ASIN: {}", TEST_ASIN);
        println!("   Quality: High");

        let license_result = client
            .build_download_license(
                TEST_ASIN,
                DownloadQuality::High,
                false, // Don't prefer Widevine (use AAX/AAXC)
            )
            .await;

        let license = match license_result {
            Ok(lic) => {
                println!("✅ License acquired successfully");
                lic
            }
            Err(e) => {
                eprintln!("❌ Failed to get download license: {:?}", e);
                panic!("License request failed - check credentials and API status");
            }
        };

        // Step 4: Display license information
        println!("\n📋 License Information:");
        println!("   DRM Type: {:?}", license.drm_type);
        println!(
            "   Content URL: {}",
            if license.download_url.len() > 100 {
                format!("{}...", &license.download_url[..100])
            } else {
                license.download_url.clone()
            }
        );

        // Check decryption keys
        if let Some(ref keys) = license.decryption_keys {
            let file_type = AudibleClient::determine_file_type(&license);
            println!("   File Type: {:?}", file_type);
            println!("   Key Count: {}", keys.len());
            if !keys.is_empty() {
                println!("   Key 1 Length: {} bytes", keys[0].key_part_1.len());

                // Display activation bytes/keys as hex
                if keys[0].key_part_1.len() == 4 {
                    // AAX: 4-byte activation bytes
                    let hex_bytes = keys[0]
                        .key_part_1
                        .iter()
                        .map(|b| format!("{:02x}", b))
                        .collect::<String>();
                    println!("   Activation Bytes (AAX): {}", hex_bytes);
                } else if keys[0].key_part_1.len() == 16 {
                    // AAXC: 16-byte key
                    let hex_key = keys[0]
                        .key_part_1
                        .iter()
                        .map(|b| format!("{:02x}", b))
                        .collect::<String>();
                    println!("   Key (AAXC): {}", hex_key);
                }

                if let Some(ref key2) = keys[0].key_part_2 {
                    println!("   Key 2 Length: {} bytes", key2.len());
                    if key2.len() == 16 {
                        let hex_iv = key2
                            .iter()
                            .map(|b| format!("{:02x}", b))
                            .collect::<String>();
                        println!("   IV (AAXC): {}", hex_iv);
                    }
                }
            }
        } else {
            println!("   Decryption Keys: None (unencrypted or Widevine)");
        }

        // Display content metadata
        let metadata = &license.content_metadata;
        println!("\n📊 Content Metadata:");

        if let Some(ref content_ref) = metadata.content_reference {
            println!("   Codec: {:?}", content_ref.codec);
            println!("   ACR: {:?}", content_ref.acr);
            println!("   Version: {:?}", content_ref.version);
        } else {
            println!("   Content Reference: Not available (license response only)");
        }

        if let Some(ref chapter_info) = metadata.chapter_info {
            println!("   Chapter Count: {}", chapter_info.chapters.len());
            println!("   Brand Intro: {}ms", chapter_info.brand_intro_duration_ms);
            println!("   Brand Outro: {}ms", chapter_info.brand_outro_duration_ms);
            println!("   Runtime: {}ms", chapter_info.runtime_length_ms);

            // Display first few chapters
            if !chapter_info.chapters.is_empty() {
                println!("\n   First Chapters:");
                for (i, chapter) in chapter_info.chapters.iter().take(3).enumerate() {
                    println!(
                        "     {}. {} ({}ms - {}ms)",
                        i + 1,
                        chapter.title,
                        chapter.start_offset_ms,
                        chapter.start_offset_ms + chapter.length_ms
                    );
                }
                if chapter_info.chapters.len() > 3 {
                    println!(
                        "     ... and {} more chapters",
                        chapter_info.chapters.len() - 3
                    );
                }
            }
        } else {
            println!("   Chapter Info: Not available (call get_content_metadata separately)");
        }

        // Step 5: Verify download URL with HEAD request
        println!("\n🌐 Verifying download URL...");
        let head_result = reqwest::Client::new()
            .head(&license.download_url)
            .send()
            .await;

        match head_result {
            Ok(response) => {
                println!("✅ URL is accessible");
                println!("   Status: {}", response.status());

                // Get file size from Content-Length header
                if let Some(content_length) = response.headers().get("content-length") {
                    if let Ok(size_str) = content_length.to_str() {
                        if let Ok(size) = size_str.parse::<u64>() {
                            let size_mb = size as f64 / (1024.0 * 1024.0);
                            println!("   File Size: {:.2} MB ({} bytes)", size_mb, size);
                        }
                    }
                }

                // Get content type
                if let Some(content_type) = response.headers().get("content-type") {
                    if let Ok(ct) = content_type.to_str() {
                        println!("   Content Type: {}", ct);
                    }
                }

                // Get other useful headers
                if let Some(server) = response.headers().get("server") {
                    if let Ok(s) = server.to_str() {
                        println!("   Server: {}", s);
                    }
                }

                if let Some(last_modified) = response.headers().get("last-modified") {
                    if let Ok(lm) = last_modified.to_str() {
                        println!("   Last Modified: {}", lm);
                    }
                }
            }
            Err(e) => {
                eprintln!("❌ Failed to verify URL: {:?}", e);
                panic!("URL verification failed - download URL may be invalid");
            }
        }

        // Step 6: Save license info to test fixture for future use
        println!("\n💾 Saving license info...");
        let mut license_json = serde_json::json!({
            "asin": TEST_ASIN,
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "drm_type": format!("{:?}", license.drm_type),
            "download_url": license.download_url,
            "file_type": format!("{:?}", AudibleClient::determine_file_type(&license)),
            "has_decryption_keys": license.decryption_keys.is_some(),
        });

        // Add optional fields if available
        if let Some(ref content_ref) = metadata.content_reference {
            license_json["codec"] = serde_json::json!(format!("{:?}", content_ref.codec));
            license_json["acr"] = serde_json::json!(&content_ref.acr);
            license_json["version"] = serde_json::json!(&content_ref.version);
        }

        if let Some(ref chapter_info) = metadata.chapter_info {
            license_json["chapter_count"] = serde_json::json!(chapter_info.chapters.len());
            license_json["runtime_ms"] = serde_json::json!(chapter_info.runtime_length_ms);
        }

        // Save activation bytes hex if available
        if let Some(ref keys) = license.decryption_keys {
            if !keys.is_empty() && keys[0].key_part_1.len() == 4 {
                let hex = keys[0]
                    .key_part_1
                    .iter()
                    .map(|b| format!("{:02x}", b))
                    .collect::<String>();
                license_json["activation_bytes_hex"] = serde_json::json!(hex);
            }
        }

        // Try to save to multiple possible locations
        let cache_paths = [
            "test_fixtures/download_license_b07t2f8vjm.json",
            "/tmp/librisync_download_license_b07t2f8vjm.json",
        ];

        let license_json_str = serde_json::to_string_pretty(&license_json).unwrap();
        for path in &cache_paths {
            if let Ok(_) = std::fs::write(path, &license_json_str) {
                println!("   ✅ Saved to: {}", path);
                break;
            }
        }

        println!("\n✅ Test Complete!");
        println!("\n📝 Summary:");
        println!("   • License acquired successfully");
        println!("   • Download URL verified and accessible");
        println!("   • Ready for download and decryption");
        println!("\n💡 Next steps:");
        println!("   • Use download URL to fetch the audiobook file");
        println!("   • Use decryption keys to decrypt AAX/AAXC file");
        println!("   • Convert to M4B using FFmpeg");
    }

    // ------------------------------------------------------------------------
    // Licence refusals: what reaches the user and the log.
    // Shape from a real refusal (mkb79/Audible#909, 2026-10).
    // ------------------------------------------------------------------------

    const THROTTLED_DENIAL: &str = r#"{"content_license":{"status_code":"Denied","message":"License not granted to customer [A1TESTCUSTOMER] for asin [B0HHYMGNRW]","license_denial_reasons":[{"validationType":"Membership","rejectionReason":"RequesterEligibility","message":"Customer is not part of any plans"},{"validationType":"AYCL","rejectionReason":"CustomerThrottled","message":"Customer id [A1TESTCUSTOMER] being throttled"}]}}"#;

    #[test]
    fn throttled_denial_keeps_every_reason() {
        let json: serde_json::Value = serde_json::from_str(THROTTLED_DENIAL).unwrap();
        match AudibleClient::license_denied_error(&json["content_license"]) {
            LibationError::LicenseDenied {
                reason,
                throttled,
                not_entitled,
            } => {
                assert!(throttled);
                assert!(!not_entitled, "a throttle is not an entitlement refusal");
                assert!(reason.contains("throttling"), "{reason}");
                assert!(reason.contains("AYCL: CustomerThrottled"), "{reason}");
                assert!(reason.contains("Membership: RequesterEligibility"), "{reason}");
                assert!(!reason.contains("A1TESTCUSTOMER"), "customer id leaked: {reason}");
            }
            other => panic!("expected LicenseDenied, got {other:?}"),
        }
    }

    /// An Audible Plus catalogue title in the library of a customer without a
    /// membership (seen 2026-11-26 on the server: 8 of 286 books). Shape and reasons as
    /// Audible returned them; ids replaced.
    const NOT_ENTITLED_DENIAL: &str = r#"{"content_license":{"status_code":"Denied","message":"License not granted to customer [A1TESTCUSTOMER] for asin [B0PLUSTITL]","license_denial_reasons":[{"validationType":"Membership","rejectionReason":"RequesterEligibility","message":"Customer is not part of any plans"},{"validationType":"Ownership","rejectionReason":"RequesterEligibility","message":"No Ownership information returned by DAOQS for customer [A1TESTCUSTOMER] and asin [B0PLUSTITL]"},{"validationType":"Client","rejectionReason":"RequesterEligibility","message":"Client [A2CZJZGLK2JJVM] does not has access to asin [B0PLUSTITL]"}]}}"#;

    fn denial_reasons(json: &str) -> Vec<serde_json::Value> {
        let json: serde_json::Value = serde_json::from_str(json).unwrap();
        json["content_license"]["license_denial_reasons"]
            .as_array()
            .cloned()
            .unwrap()
    }

    #[test]
    fn ownership_refusal_is_an_entitlement_refusal() {
        assert!(AudibleClient::is_entitlement_refusal(&denial_reasons(NOT_ENTITLED_DENIAL)));
        // A throttle's knock-on Membership reason is not one.
        assert!(!AudibleClient::is_entitlement_refusal(&denial_reasons(THROTTLED_DENIAL)));
        // Neither is Membership alone, which owned titles can show too.
        let membership_only = serde_json::json!([
            {"validationType": "Membership", "rejectionReason": "RequesterEligibility"}
        ]);
        assert!(!AudibleClient::is_entitlement_refusal(
            membership_only.as_array().unwrap()
        ));
        // Ownership refusing for another reason is not either.
        let ownership_other = serde_json::json!([
            {"validationType": "Ownership", "rejectionReason": "SomethingElse"}
        ]);
        assert!(!AudibleClient::is_entitlement_refusal(
            ownership_other.as_array().unwrap()
        ));
    }

    #[test]
    fn not_entitled_denial_is_a_plain_denial_with_a_clear_message() {
        let json: serde_json::Value = serde_json::from_str(NOT_ENTITLED_DENIAL).unwrap();
        let error = AudibleClient::license_denied_error(&json["content_license"]);
        assert_eq!(error.error_code(), "license_denied");
        match error {
            LibationError::LicenseDenied {
                reason,
                throttled,
                not_entitled,
            } => {
                assert!(!throttled);
                assert!(not_entitled);
                assert!(reason.starts_with("Not entitled to this title"), "{reason}");
                assert!(reason.contains("Audible Plus"), "{reason}");
                assert!(reason.contains("Ownership: RequesterEligibility"), "{reason}");
                assert!(!reason.contains("A1TESTCUSTOMER"), "customer id leaked: {reason}");
            }
            other => panic!("expected LicenseDenied, got {other:?}"),
        }
    }

    /// A throttle that also names Ownership must stay a throttle (and keep falling back).
    #[test]
    fn throttle_listing_ownership_stays_a_throttle() {
        let json = serde_json::json!({
            "status_code": "Denied",
            "license_denial_reasons": [
                {"validationType": "Ownership", "rejectionReason": "RequesterEligibility"},
                {"validationType": "AYCL", "rejectionReason": "CustomerThrottled"}
            ]
        });
        assert!(matches!(
            AudibleClient::license_denied_error(&json),
            LibationError::LicenseDenied {
                throttled: true,
                not_entitled: false,
                ..
            }
        ));
    }

    #[test]
    fn failed_aax_fallback_is_reported_with_the_refusal() {
        let refusal = LibationError::LicenseDenied {
            reason: "throttled".to_string(),
            throttled: true,
            not_entitled: false,
        };
        let fallback = LibationError::InvalidApiResponse {
            message: "B0HHYMGNRW reports no available codecs".to_string(),
            response_body: None,
        };
        match AudibleClient::with_fallback_failure(refusal, "Legacy AAX download", &fallback) {
            LibationError::LicenseDenied { reason, throttled, .. } => {
                // Still throttled, so the Kotlin side still starts its cooldown.
                assert!(throttled);
                assert!(reason.starts_with("throttled"), "{reason}");
                assert!(reason.contains("reports no available codecs"), "{reason}");
            }
            other => panic!("expected LicenseDenied, got {other:?}"),
        }
    }

    /// Serve canned JSON on 127.0.0.1 by path prefix; record every raw request.
    async fn mock_api(
        routes: &'static [(&'static str, u16, &'static str)],
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let body_len = text[..end]
                            .lines()
                            .filter_map(|l| l.split_once(':'))
                            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                            .map(|(_, v)| v.trim().parse::<usize>().unwrap())
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + body_len {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&buf).to_string();
                let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                let (status, body) = routes
                    .iter()
                    .find(|(prefix, _, _)| path.starts_with(prefix))
                    .map(|(_, status, body)| (*status, *body))
                    .unwrap_or((404, "{}"));
                log.lock().unwrap().push(request);
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (url, seen)
    }

    fn signed_in_client(base_url: &str) -> AudibleClient {
        use crate::api::auth::{AccessToken, Account, CustomerInfo, Identity, Locale};
        let identity = Identity {
            access_token: AccessToken {
                token: "Atna|test".to_string(),
                expires_at: Utc::now() + chrono::Duration::hours(1),
            },
            refresh_token: "Atnr|test".to_string(),
            device_private_key: String::new(),
            adp_token: String::new(),
            cookies: std::collections::HashMap::new(),
            device_serial_number: "a".repeat(40),
            device_type: "A2CZJZGLK2JJVM".to_string(),
            device_name: "test".to_string(),
            amazon_account_id: "amzn1.account.TEST".to_string(),
            store_authentication_cookie: String::new(),
            locale: Locale::us(),
            customer_info: CustomerInfo::default(),
            registration: None,
        };
        let account = Account {
            account_id: "test".to_string(),
            account_name: "Test".to_string(),
            library_scan: true,
            decrypt_key: String::new(),
            identity: Some(identity),
            additional_marketplaces: Vec::new(),
        };
        AudibleClient::new(account).unwrap().with_base_url(base_url)
    }

    /// The whole refusal path a podcast episode took on 2026-10-28: one licence request,
    /// refused as throttled, then the AAX fallback, which has nothing to offer.
    #[tokio::test]
    async fn throttled_podcast_refusal_reports_both_failures_after_one_request() {
        static ROUTES: &[(&str, u16, &str)] = &[
            ("/1.0/content/B0HHYMGNRW/licenserequest", 200, THROTTLED_DENIAL),
            ("/1.0/library/B0HHYMGNRW", 200, r#"{"item":{"asin":"B0HHYMGNRW","available_codecs":[]}}"#),
        ];
        let (url, seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);

        let error = match client
            .build_download_license("B0HHYMGNRW", DownloadQuality::High, false)
            .await
        {
            Ok(_) => panic!("a refused licence must not succeed"),
            Err(error) => error,
        };

        match &error {
            LibationError::LicenseDenied { reason, throttled, .. } => {
                assert!(*throttled);
                assert!(reason.contains("AYCL: CustomerThrottled"), "{reason}");
                assert!(reason.contains("reports no available codecs"), "{reason}");
            }
            other => panic!("expected LicenseDenied, got {other:?}"),
        }

        let requests = seen.lock().unwrap().clone();
        let licence_requests: Vec<_> = requests
            .iter()
            .filter(|r| r.starts_with("POST /1.0/content/B0HHYMGNRW/licenserequest"))
            .collect();
        assert_eq!(licence_requests.len(), 1, "a licence request must never be retried");
        assert!(
            licence_requests[0].contains(r#""drm_types":["Adrm","Mpeg"]"#),
            "podcast episodes need Mpeg offered: {}",
            licence_requests[0]
        );
    }

    /// The Audible Plus case from 2026-11-26: refused for entitlement, the AAX service
    /// used to be tried next and returned something that wasn't audio, which only failed
    /// in validation — and was then retried with a fresh licence each time. Now: one
    /// licence request, nothing else, and a `license_denied`.
    #[tokio::test]
    async fn not_entitled_refusal_does_not_fall_back_to_aax() {
        static ROUTES: &[(&str, u16, &str)] = &[
            ("/1.0/content/B0PLUSTITL/licenserequest", 200, NOT_ENTITLED_DENIAL),
            ("/1.0/library/B0PLUSTITL", 200, r#"{"item":{"asin":"B0PLUSTITL","available_codecs":[{"enhanced_codec":"LC_64_44100_stereo"}]}}"#),
        ];
        let (url, seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);

        let error = match client
            .build_download_license("B0PLUSTITL", DownloadQuality::High, false)
            .await
        {
            Ok(_) => panic!("a refused licence must not succeed"),
            Err(error) => error,
        };
        assert_eq!(error.error_code(), "license_denied");
        assert!(error.to_string().contains("Not entitled"), "{error}");
        assert!(!error.to_string().contains("Legacy AAX"), "{error}");

        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 1, "only the licence request may be sent: {requests:?}");
        assert!(requests[0].starts_with("POST /1.0/content/B0PLUSTITL/licenserequest"));
    }

    /// HTTP 429 from the licence endpoint is a throttle, not a network blip, and must not
    /// go on to the AAX service: that would be retrying into the rate limit.
    #[tokio::test]
    async fn rate_limited_licence_request_is_throttled_without_fallback() {
        static ROUTES: &[(&str, u16, &str)] = &[
            ("/1.0/content/B0RATELIMT/licenserequest", 429, r#"{"message":"Too many requests"}"#),
            ("/1.0/library/B0RATELIMT", 200, r#"{"item":{"asin":"B0RATELIMT","available_codecs":[{"enhanced_codec":"LC_64_44100_stereo"}]}}"#),
        ];
        let (url, seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);

        let error = match client
            .build_download_license("B0RATELIMT", DownloadQuality::High, false)
            .await
        {
            Ok(_) => panic!("a rate-limited licence must not succeed"),
            Err(error) => error,
        };
        assert!(
            matches!(error, LibationError::LicenseDenied { throttled: true, .. }),
            "{error:?}"
        );
        assert_eq!(error.error_code(), "license_throttled");

        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 1, "only the licence request may be sent: {requests:?}");
        assert!(requests[0].starts_with("POST /1.0/content/B0RATELIMT/licenserequest"));

        // The lower-level call classifies it the same way.
        let direct = client
            .get_download_license("B0RATELIMT", &LicenseRequest::default())
            .await
            .err()
            .expect("429 must be an error");
        assert_eq!(direct.error_code(), "license_throttled");
    }

    /// A 5xx from the licence endpoint stays a transport error.
    #[tokio::test]
    async fn server_error_from_licence_endpoint_stays_network() {
        static ROUTES: &[(&str, u16, &str)] =
            &[("/1.0/content/B0SERVERER/licenserequest", 503, r#"{"message":"unavailable"}"#)];
        let (url, _seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);
        let error = client
            .get_download_license("B0SERVERER", &LicenseRequest::default())
            .await
            .err()
            .expect("503 must be an error");
        assert_eq!(error.error_code(), "network");
    }

    /// A granted podcast licence is plain MP3: `drm_type` Mpeg, an offline URL, and no
    /// voucher or key. It must come back as a keyless download, not an error.
    #[tokio::test]
    async fn granted_podcast_licence_is_a_keyless_mp3_download() {
        static ROUTES: &[(&str, u16, &str)] = &[(
            "/1.0/content/B0HHYMGNRW/licenserequest",
            200,
            r#"{"content_license":{"asin":"B0HHYMGNRW","status_code":"Granted","message":"Ownership: User has Purchase rights","drm_type":"Mpeg","granted_right":"Download","content_metadata":{"content_reference":{"acr":"CR!TEST","asin":"B0HHYMGNRW","codec":"mp42_32_22050_mono","content_format":"MPEG","content_size_in_bytes":28147302},"content_url":{"offline_url":"https://example.invalid/episode.mp3"}}}}"#,
        )];
        let (url, seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);

        let license = match client
            .build_download_license("B0HHYMGNRW", DownloadQuality::High, false)
            .await
        {
            Ok(license) => license,
            Err(error) => panic!("granted podcast licence failed: {error}"),
        };

        assert_eq!(license.drm_type, DrmType::Mpeg);
        assert_eq!(license.download_url, "https://example.invalid/episode.mp3");
        assert!(license.decryption_keys.is_none());
        assert_eq!(seen.lock().unwrap().len(), 1, "one request, no fallback");
    }

    /// The licence's `pdf_url` survives into the [`DownloadLicense`] (Libation e97c6825:
    /// `LicenseInfo` dropped it, so the PDF step asked for an identical licence again),
    /// and the supplement-only request is one plain licence request with no fallback.
    #[tokio::test]
    async fn the_licence_pdf_url_is_kept_and_costs_no_second_request() {
        static ROUTES: &[(&str, u16, &str)] = &[
            (
                "/1.0/content/B0PDFTITLE/licenserequest",
                200,
                r#"{"content_license":{"asin":"B0PDFTITLE","status_code":"Granted","drm_type":"Mpeg","pdf_url":"https://cds.example.invalid/companion.pdf?sig=1","content_metadata":{"content_reference":{"acr":"CR!TEST","asin":"B0PDFTITLE","content_format":"MPEG"},"content_url":{"offline_url":"https://example.invalid/book.mp3"}}}}"#,
            ),
            (
                "/1.0/content/B0NOPDFTTL/licenserequest",
                200,
                r#"{"content_license":{"asin":"B0NOPDFTTL","status_code":"Granted","drm_type":"Mpeg","pdf_url":" ","content_metadata":{"content_reference":{"acr":"CR!TEST","asin":"B0NOPDFTTL","content_format":"MPEG"},"content_url":{"offline_url":"https://example.invalid/book.mp3"}}}}"#,
            ),
            (
                "/1.0/content/B0REFUSEDD/licenserequest",
                200,
                r#"{"content_license":{"asin":"B0REFUSEDD","status_code":"Denied","message":"Throttled","license_denial_reasons":[{"rejectionReason":"CustomerThrottled","validationType":"Throttle"}]}}"#,
            ),
        ];
        let (url, seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);

        let license = client
            .build_download_license("B0PDFTITLE", DownloadQuality::High, false)
            .await
            .unwrap_or_else(|e| panic!("granted licence failed: {e}"));
        assert_eq!(license.pdf_url.as_deref(), Some("https://cds.example.invalid/companion.pdf?sig=1"));
        assert_eq!(seen.lock().unwrap().len(), 1, "one licence request carries both");

        assert_eq!(
            client.supplement_url("B0PDFTITLE").await.unwrap().as_deref(),
            Some("https://cds.example.invalid/companion.pdf?sig=1")
        );
        assert_eq!(client.supplement_url("B0NOPDFTTL").await.unwrap(), None, "blank reads as none");
        let refused = client.supplement_url("B0REFUSEDD").await.expect_err("a refusal is an error");
        assert_eq!(refused.error_code(), "license_throttled");
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 4, "one request per call, no AAX fallback: {requests:?}");
        assert!(requests.iter().all(|r| r.starts_with("POST /1.0/content/")), "{requests:?}");
    }

    /// Upstream's sample (WidevineRecommendationTests): ADRM refused with Sable 000307 and
    /// `acr:null`. The Mpeg retry fails too; the ADRM error must survive, classified as
    /// an undeliverable asset, and the AAX service must not be asked.
    #[tokio::test]
    async fn acr_null_keeps_the_primary_error_and_is_asset_unavailable() {
        static ROUTES: &[(&str, u16, &str)] = &[(
            "/1.0/content/B08XDZCH78/licenserequest",
            404,
            r#"{"error_code":"000307","message":"Unable to retrieve asset details from Sable(AssetInfos), for marketplaceId:AF2M0KC94RCEA, asin:B08XDZCH78, acr:null, skuLite:BK_ACX0_239890, version:LATEST"}"#,
        )];
        let (url, seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);

        let error = match client
            .build_download_license("B08XDZCH78", DownloadQuality::High, false)
            .await
        {
            Ok(_) => panic!("an acr:null title must not succeed"),
            Err(error) => error,
        };
        assert_eq!(error.error_code(), "license_asset_unavailable", "{error:?}");
        let text = error.to_string();
        assert!(text.contains("not in a format LibriSync can download yet"), "{text}");
        assert!(text.contains("acr:null"), "the primary error must survive: {text}");
        assert!(text.contains("Retrying as an MP3 (Mpeg) licence also failed"), "{text}");

        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "ADRM then Mpeg, no AAX: {requests:?}");
        assert!(requests.iter().all(|r| r.starts_with("POST /1.0/content/B08XDZCH78/licenserequest")));
    }

    /// A granted licence without an offline URL, but with a content reference: nothing in
    /// the licence says the title is undeliverable, so it must fail loudly as `internal`
    /// (likely a malformed request of ours), not be deferred as an unavailable asset.
    #[tokio::test]
    async fn granted_licence_with_a_content_reference_but_no_offline_url_is_internal() {
        static ROUTES: &[(&str, u16, &str)] = &[(
            "/1.0/content/B0NOOFFLIN/licenserequest",
            200,
            r#"{"content_license":{"asin":"B0NOOFFLIN","status_code":"Granted","drm_type":"Adrm","content_metadata":{"content_reference":{"acr":"CR!X","asin":"B0NOOFFLIN"}}}}"#,
        )];
        let (url, _seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);
        let error = client
            .build_download_license("B0NOOFFLIN", DownloadQuality::High, false)
            .await
            .err()
            .expect("no offline URL must be an error");
        assert_eq!(error.error_code(), "internal", "{error:?}");
        assert!(error.to_string().contains("no offline download URL"), "{error}");
    }

    /// No offline URL and no content reference (or a null `acr`): the licence itself says
    /// there is nothing to download, so the title is an undeliverable asset.
    #[tokio::test]
    async fn granted_licence_without_a_content_reference_or_offline_url_is_asset_unavailable() {
        static ROUTES: &[(&str, u16, &str)] = &[
            (
                "/1.0/content/B0NOREFERE/licenserequest",
                200,
                r#"{"content_license":{"asin":"B0NOREFERE","status_code":"Granted","drm_type":"Adrm","content_metadata":{}}}"#,
            ),
            (
                "/1.0/content/B0NULLACRR/licenserequest",
                200,
                r#"{"content_license":{"asin":"B0NULLACRR","status_code":"Granted","drm_type":"Adrm","content_metadata":{"content_reference":{"acr":null,"asin":"B0NULLACRR"}}}}"#,
            ),
            (
                "/1.0/content/B0WIDEVINE/licenserequest",
                200,
                r#"{"content_license":{"asin":"B0WIDEVINE","status_code":"Granted","drm_type":"Widevine","content_metadata":{"content_reference":{"acr":"CR!W","asin":"B0WIDEVINE"}}}}"#,
            ),
        ];
        let (url, _seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);
        for asin in ["B0NOREFERE", "B0NULLACRR", "B0WIDEVINE"] {
            let error = client
                .build_download_license(asin, DownloadQuality::High, false)
                .await
                .err()
                .expect("no offline URL must be an error");
            assert_eq!(error.error_code(), "license_asset_unavailable", "{asin}: {error:?}");
        }
    }

    /// The Mpeg retry's body, told apart from the ADRM request's by its DRM list.
    fn is_mpeg_retry(request: &str) -> bool {
        request.contains(r#""drm_types":["Mpeg","Mpeg"]"#)
    }

    const SABLE_ASSET_ERROR: &str = r#"{"error_code":"000307","message":"Unable to retrieve asset details from Sable(AssetInfos), for marketplaceId:AF2M0KC94RCEA, asin:B0PODCASTE, acr:null, version:LATEST"}"#;

    /// For a podcast the ADRM refusal is normal; when the Mpeg retry is refused for
    /// entitlement, that refusal is the answer and keeps its classification.
    #[tokio::test]
    async fn an_entitlement_refusal_of_the_mpeg_retry_leads() {
        use crate::api::client::test_support::{json, serve};
        let (url, seen) = serve(|request| {
            if is_mpeg_retry(request) {
                json(200, NOT_ENTITLED_DENIAL)
            } else {
                json(404, SABLE_ASSET_ERROR)
            }
        })
        .await;
        let client = signed_in_client(&url);
        let error = client
            .build_download_license("B0PODCASTE", DownloadQuality::High, false)
            .await
            .err()
            .expect("refused");
        assert!(
            matches!(error, LibationError::LicenseDenied { not_entitled: true, throttled: false, .. }),
            "{error:?}"
        );
        assert_eq!(error.error_code(), "license_denied");
        let text = error.to_string();
        assert!(text.contains("Not entitled"), "{text}");
        assert!(text.contains("The ADRM licence request also failed"), "{text}");
        assert!(text.contains("Sable(AssetInfos)"), "the ADRM reason is kept: {text}");
        assert_eq!(seen.lock().unwrap().len(), 2, "ADRM then Mpeg, nothing else");
    }

    /// A transient failure of the Mpeg retry must stay retryable (`network`), never turn
    /// into `license_asset_unavailable` because the ADRM error named `acr:null`.
    #[tokio::test]
    async fn a_network_failure_of_the_mpeg_retry_stays_network() {
        use crate::api::client::test_support::{json, serve, Reply};
        let (url, seen) = serve(|request| {
            if is_mpeg_retry(request) {
                Reply::Drop
            } else {
                json(404, SABLE_ASSET_ERROR)
            }
        })
        .await;
        let client = signed_in_client(&url);
        let error = client
            .build_download_license("B0PODCASTE", DownloadQuality::High, false)
            .await
            .err()
            .expect("the retry failed");
        assert_eq!(error.error_code(), "network", "{error:?}");
        assert!(error.to_string().contains("acr:null"), "the ADRM reason is kept: {error}");
        assert_eq!(seen.lock().unwrap().len(), 2, "the retry is not re-sent: {:?}", seen);
    }

    /// A 5xx on the Mpeg retry is transient too.
    #[tokio::test]
    async fn a_server_error_on_the_mpeg_retry_stays_network() {
        use crate::api::client::test_support::{json, serve};
        let (url, _seen) = serve(|request| {
            if is_mpeg_retry(request) {
                json(503, r#"{"message":"unavailable"}"#)
            } else {
                json(404, SABLE_ASSET_ERROR)
            }
        })
        .await;
        let client = signed_in_client(&url);
        let error = client
            .build_download_license("B0PODCASTE", DownloadQuality::High, false)
            .await
            .err()
            .expect("the retry failed");
        assert_eq!(error.error_code(), "network", "{error:?}");
    }

    /// A supplement-only request for an MPEG-only title (a podcast) is retried as Mpeg,
    /// as the audiobook licence is: ADRM then Mpeg, and the Mpeg licence's `pdf_url`.
    #[tokio::test]
    async fn the_supplement_request_retries_a_podcast_as_mpeg() {
        use crate::api::client::test_support::{json, serve};
        let (url, seen) = serve(|request| {
            if is_mpeg_retry(request) {
                json(
                    200,
                    r#"{"content_license":{"asin":"B0PODCASTE","status_code":"Granted","drm_type":"Mpeg","pdf_url":"https://cds.example.invalid/pod.pdf","content_metadata":{"content_reference":{"acr":"CR!P","asin":"B0PODCASTE"},"content_url":{"offline_url":"https://example.invalid/ep.mp3"}}}}"#,
                )
            } else {
                json(404, SABLE_ASSET_ERROR)
            }
        })
        .await;
        let client = signed_in_client(&url);
        assert_eq!(
            client.supplement_url("B0PODCASTE").await.unwrap().as_deref(),
            Some("https://cds.example.invalid/pod.pdf")
        );
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "ADRM then Mpeg: {requests:?}");
        assert!(is_mpeg_retry(&requests[1]), "{requests:?}");
    }

    /// When the supplement's Mpeg retry fails the same way, the ADRM error leads (an
    /// undeliverable asset), and the AAX service is never asked.
    #[tokio::test]
    async fn the_supplement_request_keeps_the_licence_error_precedence() {
        use crate::api::client::test_support::{json, serve, Reply};
        // Both requests get the asset error.
        let (url, seen) = serve(|_| json(404, SABLE_ASSET_ERROR)).await;
        let client = signed_in_client(&url);
        let error = client.supplement_url("B0PODCASTE").await.expect_err("refused");
        assert_eq!(error.error_code(), "license_asset_unavailable", "{error:?}");
        assert!(error.to_string().contains("Retrying as an MP3 (Mpeg) licence also failed"), "{error}");
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "ADRM then Mpeg, no AAX: {requests:?}");
        assert!(requests.iter().all(|r| r.starts_with("POST /1.0/content/B0PODCASTE/licenserequest")));

        // A transient failure of the retry stays retryable.
        let (url, _seen) = serve(|request| if is_mpeg_retry(request) { Reply::Drop } else { json(404, SABLE_ASSET_ERROR) }).await;
        let error = signed_in_client(&url).supplement_url("B0PODCASTE").await.expect_err("failed");
        assert_eq!(error.error_code(), "network", "{error:?}");
    }

    /// A throttle sent as a 403 with the 200's denial body is a throttle, exactly as in a
    /// 200: classified `license_throttled`, and treated as the 200 one is (the AAX route
    /// may rescue it, and the result still says throttled). It never takes the
    /// unexplained-4xx route, which would report it as a plain 403.
    #[tokio::test]
    async fn a_403_carrying_a_throttle_is_a_throttle() {
        static ROUTES: &[(&str, u16, &str)] = &[
            ("/1.0/content/B0THROTTLE/licenserequest", 403, THROTTLED_DENIAL),
            ("/1.0/library/B0THROTTLE", 200, r#"{"item":{"asin":"B0THROTTLE","available_codecs":[]}}"#),
        ];
        let (url, seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);

        let direct = client
            .get_download_license("B0THROTTLE", &LicenseRequest::default())
            .await
            .err()
            .expect("refused");
        assert_eq!(direct.error_code(), "license_throttled", "{direct:?}");
        assert!(direct.to_string().contains("(HTTP 403)"), "{direct}");

        let error = client
            .build_download_license("B0THROTTLE", DownloadQuality::High, false)
            .await
            .err()
            .expect("refused, and the AAX route has nothing");
        assert!(
            matches!(error, LibationError::LicenseDenied { throttled: true, .. }),
            "{error:?}"
        );
        assert!(error.to_string().contains("AYCL: CustomerThrottled"), "{error}");
        let licence = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains("/licenserequest"))
            .count();
        assert_eq!(licence, 2, "one licence request per call, never repeated");
    }

    /// An entitlement refusal sent as a 403 is classified as on a 200 and, as there,
    /// never goes on to the AAX service.
    #[tokio::test]
    async fn a_403_carrying_an_entitlement_refusal_does_not_fall_back() {
        static ROUTES: &[(&str, u16, &str)] = &[
            ("/1.0/content/B0PLUSTITL/licenserequest", 403, NOT_ENTITLED_DENIAL),
            ("/1.0/library/B0PLUSTITL", 200, r#"{"item":{"asin":"B0PLUSTITL","available_codecs":[{"enhanced_codec":"LC_64_44100_stereo"}]}}"#),
        ];
        let (url, seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);
        let error = client
            .build_download_license("B0PLUSTITL", DownloadQuality::High, false)
            .await
            .err()
            .expect("refused");
        assert!(
            matches!(error, LibationError::LicenseDenied { not_entitled: true, throttled: false, .. }),
            "{error:?}"
        );
        assert_eq!(error.error_code(), "license_denied");
        assert!(!error.to_string().contains("Legacy AAX"), "{error}");
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 1, "only the licence request may be sent: {requests:?}");
    }

    /// Upstream falls back to the AAX workaround when `licenserequest` fails with an HTTP
    /// error; a non-429 4xx now does too, and when that fails the licence error leads.
    #[tokio::test]
    async fn a_4xx_licence_error_falls_back_to_aax_and_keeps_the_primary_error() {
        static ROUTES: &[(&str, u16, &str)] = &[
            ("/1.0/content/B0BADREQST/licenserequest", 400, r#"{"message":"Invalid request for this title"}"#),
            ("/1.0/library/B0BADREQST", 200, r#"{"item":{"asin":"B0BADREQST","available_codecs":[]}}"#),
        ];
        let (url, seen) = mock_api(ROUTES).await;
        let client = signed_in_client(&url);
        let error = client
            .build_download_license("B0BADREQST", DownloadQuality::High, false)
            .await
            .err()
            .expect("both routes fail");
        let text = error.to_string();
        assert!(text.contains("Invalid request for this title"), "{text}");
        assert!(text.contains("Legacy AAX download also failed"), "{text}");
        assert!(text.contains("reports no available codecs"), "{text}");
        assert!(matches!(error, LibationError::ApiRequestFailed { status_code: Some(400), .. }));

        let requests = seen.lock().unwrap().clone();
        let licence = requests.iter().filter(|r| r.contains("/licenserequest")).count();
        assert_eq!(licence, 1, "the licence request is never repeated: {requests:?}");
        assert!(requests.iter().any(|r| r.starts_with("GET /1.0/library/B0BADREQST")));
    }

    #[test]
    fn aax_fallback_trigger_excludes_throttles_auth_and_server_errors() {
        let api = |status| LibationError::ApiRequestFailed {
            message: "x".into(),
            status_code: Some(status),
            endpoint: None,
        };
        assert!(AudibleClient::should_fall_back_to_aax(&api(400)));
        assert!(AudibleClient::should_fall_back_to_aax(&api(403)));
        assert!(AudibleClient::should_fall_back_to_aax(&api(404)));
        assert!(!AudibleClient::should_fall_back_to_aax(&api(401)));
        assert!(!AudibleClient::should_fall_back_to_aax(&api(429)));
        assert!(!AudibleClient::should_fall_back_to_aax(&api(503)));
        // Throttles and entitlement refusals are LicenseDenied, decided elsewhere.
        assert!(!AudibleClient::should_fall_back_to_aax(&LibationError::LicenseDenied {
            reason: "x".into(),
            throttled: true,
            not_entitled: false,
        }));
    }
}
