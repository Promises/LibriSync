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

//! Authentication and account management for Audible API
//!
//! This module implements the authentication flow and account management for the Audible API,
//! ported from the C# Libation implementation. It handles OAuth-based authentication,
//! token management, device registration, and activation bytes retrieval.
//!
//! # Reference C# Sources
//!
//! This implementation is based on the following C# classes from Libation:
//!
//! ## Core Account Management
//! - `AudibleUtilities/Account.cs` - Main Account class with:
//!   - AccountId (immutable email/phone identifier)
//!   - AccountName (user-friendly display name)
//!   - DecryptKey (activation bytes for DRM removal)
//!   - IdentityTokens (OAuth credentials)
//!   - Locale (market/region)
//!   - LibraryScan (whether to include in scans)
//!
//! - `AudibleUtilities/AccountsSettings.cs` - Collection management:
//!   - List of accounts
//!   - Add/remove/upsert operations
//!   - Validation (no duplicate accountId + locale)
//!   - JSON serialization
//!
//! - `AudibleUtilities/AudibleApiStorage.cs` - Persistence:
//!   - AccountsSettings.json file location
//!   - JSONPath queries for identity tokens
//!   - File I/O operations
//!
//! ## Authentication & OAuth
//! - `AudibleUtilities/Mkb79Auth.cs` - External authentication data:
//!   - OAuth tokens (access_token, refresh_token, expires)
//!   - Device info (device_serial_number, device_type, device_name)
//!   - Customer info (user_id, name, home_region)
//!   - Website cookies
//!   - Store authentication cookie
//!   - Activation bytes
//!   - Conversion to/from Account objects
//!
//! ## OAuth Flow (from AudibleApi NuGet package)
//! The C# implementation uses the AudibleApi package which provides:
//! - `AudibleApi.Authorization.Identity` - Token container with:
//!   - AccessToken (with expiration)
//!   - RefreshToken
//!   - PrivateKey (device private key)
//!   - AdpToken (Amazon Device Protocol token)
//!   - Cookies (website session cookies)
//!   - Device info (serial number, type, name)
//!   - Amazon account ID
//! - `AudibleApi.Authorization.Authorize` - OAuth flow:
//!   - RefreshAccessTokenAsync() - Refresh expired tokens
//! - `AudibleApi.Localization.Locale` - Market/region info:
//!   - CountryCode (e.g., "us", "uk", "de")
//!   - Domain (e.g., "audible.com", "audible.co.uk")
//!   - Name (display name)
//!   - WithUsername (email vs phone authentication)
//!
//! # Authentication Flow
//!
//! 1. **Sign-in**, as the app [`registration_profiles`] picks
//!    - Generate a fresh installation serial and PKCE challenge.
//!    - For Android, prepare the regional Amazon cookies in the app's WebView.
//!    - Open the sign-in page and capture the selected store's redirect.
//!
//! 2. **Device registration**
//!    - Exchange the code and verifier using the same serial and handset profile.
//!    - Store the returned tokens, device keys and identity together.
//!    - The alternative [device-code flow](super::device_code) shares this profile.
//!
//! 3. **Token refresh**
//!    - Use [`ensure_valid_token`] to refresh an expiring access token.
//!    - Refreshing preserves the account's existing device registration.
//!
//! 4. **Activation Bytes Retrieval**:
//!    - Make authenticated API call to get activation bytes
//!    - Store in Account.DecryptKey field
//!    - Used for DRM removal (AAX decryption)
//!
//! # Security Considerations
//!
//! - **Never log sensitive data**: Access tokens, refresh tokens, activation bytes,
//!   device private keys, and cookies must not appear in logs
//! - **Masked logging**: Use `MaskedLogEntry` pattern from Account.cs for safe logging
//! - **Token expiration**: Always check token expiry before API calls
//! - **Secure storage**: Consider encrypting tokens at rest (future enhancement)
//! - **HTTPS only**: All API calls must use HTTPS
//!
//! # Usage Example
//!
//! ```rust,no_run
//! # use rust_core::api::auth::*;
//! # use rust_core::error::Result;
//! # async fn example(account: &mut Account) -> Result<()> {
//! // Use the account saved after registration.
//!
//! // Check if tokens need refresh
//! if account.needs_token_refresh() {
//!     account.refresh_tokens().await?;
//! }
//!
//! // Get activation bytes for DRM
//! let activation_bytes = account.get_activation_bytes().await?;
//! # Ok(())
//! # }
//! ```

use crate::error::{LibationError, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::collections::HashMap;

// ============================================================================
// Core Account Structure
// ============================================================================

/// Represents an Audible account with authentication credentials
///
/// Maps to C# `AudibleUtilities.Account` class (Account.cs)
///
/// # Fields from C# Account class:
/// - AccountId (string) → account_id (String)
/// - AccountName (string) → account_name (String)
/// - DecryptKey (string) → decrypt_key (String) - activation bytes
/// - IdentityTokens (Identity) → identity (Option<Identity>)
/// - LibraryScan (bool) → library_scan (bool)
/// - Locale (Locale) → accessed via identity.locale
///
/// # Notes:
/// - AccountId is immutable (email or phone number)
/// - AccountName is user-friendly and mutable
/// - DecryptKey stores the activation bytes (4-byte hex string)
/// - LibraryScan controls whether this account is included in library scans
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    /// Canonical, immutable account identifier (email or phone number)
    /// Maps to C# Account.AccountId
    pub account_id: String,

    /// User-friendly, mutable display name
    /// Maps to C# Account.AccountName
    pub account_name: String,

    /// Whether to include this account when scanning libraries
    /// Maps to C# Account.LibraryScan
    /// Default: true
    pub library_scan: bool,

    /// Activation bytes for DRM removal (4-byte hex string)
    /// Maps to C# Account.DecryptKey
    /// Also called "activation bytes" in Audible terminology
    pub decrypt_key: String,

    /// OAuth identity tokens and credentials
    /// Maps to C# Account.IdentityTokens (type: Identity)
    /// None if account hasn't been authenticated yet
    pub identity: Option<Identity>,

    /// Further marketplaces (country codes) this same login holds a library in, beyond
    /// the registered one. Maps to C# `Account.AdditionalLocaleNames` (Libation 14.0.0).
    ///
    /// A title bought while an Amazon address was briefly set to another country stays
    /// in that country's library, and only a scan of that marketplace sees it. One
    /// device registration is honoured by every marketplace, so these are read with the
    /// very tokens the home marketplace issued; no credentials live here. Omitted from
    /// the JSON when empty, so an account with one marketplace serialises exactly as
    /// before. Read it through [`Account::scan_marketplaces`], which canonicalises.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_marketplaces: Vec<String>,
}

// ============================================================================
// OAuth Identity and Tokens
// ============================================================================

/// OAuth identity containing access tokens, refresh tokens, and device info
///
/// Maps to C# `AudibleApi.Authorization.Identity` class (from AudibleApi package)
/// and `AudibleUtilities.Mkb79Auth` class (Mkb79Auth.cs)
///
/// # C# Identity Fields Mapping:
/// - AccessToken (AccessToken) → access_token (AccessToken struct)
/// - RefreshToken (RefreshToken) → refresh_token (String)
/// - PrivateKey (PrivateKey) → device_private_key (String)
/// - AdpToken (AdpToken) → adp_token (String)
/// - Cookies (IEnumerable<KeyValuePair>) → cookies (HashMap)
/// - DeviceSerialNumber (string) → device_serial_number (String)
/// - DeviceType (string) → device_type (String)
/// - DeviceName (string) → device_name (String)
/// - AmazonAccountId (string) → amazon_account_id (String)
/// - StoreAuthenticationCookie (string) → store_authentication_cookie (String)
/// - Locale (Locale) → locale (Locale)
///
/// # C# Mkb79Auth Additional Fields:
/// - website_cookies (JObject) → website_cookies (HashMap)
/// - customer_info (CustomerInfo) → customer_info (CustomerInfo)
/// - device_info (DeviceInfo) → device_info (DeviceInfo)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    /// OAuth access token with expiration
    /// Maps to C# Identity.AccessToken and Mkb79Auth.AccessToken
    pub access_token: AccessToken,

    /// OAuth refresh token (used to get new access tokens)
    /// Maps to C# Identity.RefreshToken and Mkb79Auth.RefreshToken
    pub refresh_token: String,

    /// Device private key for cryptographic operations
    /// Maps to C# Identity.PrivateKey and Mkb79Auth.DevicePrivateKey
    pub device_private_key: String,

    /// Amazon Device Protocol token
    /// Maps to C# Identity.AdpToken and Mkb79Auth.AdpToken
    pub adp_token: String,

    /// Website session cookies
    /// Maps to C# Identity.Cookies and Mkb79Auth.WebsiteCookies
    pub cookies: HashMap<String, String>,

    /// Device serial number
    /// Maps to C# Identity.DeviceSerialNumber and Mkb79Auth.DeviceInfo.DeviceSerialNumber
    pub device_serial_number: String,

    /// Device type (e.g., "A10KISP2GWF0E4" for Android)
    /// Maps to C# Identity.DeviceType and Mkb79Auth.DeviceInfo.DeviceType
    pub device_type: String,

    /// User-friendly device name
    /// Maps to C# Identity.DeviceName and Mkb79Auth.DeviceInfo.DeviceName
    pub device_name: String,

    /// Amazon account user ID
    /// Maps to C# Identity.AmazonAccountId and Mkb79Auth.CustomerInfo.UserId
    pub amazon_account_id: String,

    /// Store authentication cookie
    /// Maps to C# Identity.StoreAuthenticationCookie and Mkb79Auth.StoreAuthenticationCookie
    pub store_authentication_cookie: String,

    /// Audible market/region
    /// Maps to C# Identity.Locale and Mkb79Auth.Locale
    pub locale: Locale,

    /// Customer information from Audible
    /// Maps to C# Mkb79Auth.CustomerInfo
    pub customer_info: CustomerInfo,

    /// The [`RegistrationProfile`] this device was registered with. Absent on accounts
    /// from before it was stored. Kept as JSON so a profile this version can't read
    /// doesn't make the account unreadable. Read it with
    /// [`Identity::registration_profile`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration: Option<serde_json::Value>,
}

/// OAuth access token with expiration time
///
/// Maps to C# `AudibleApi.Authorization.AccessToken` class
///
/// # C# AccessToken Fields:
/// - TokenValue (string) → token (String)
/// - Expires (DateTime) → expires_at (DateTime<Utc>)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessToken {
    /// The actual token string
    /// Maps to C# AccessToken.TokenValue
    pub token: String,

    /// When this token expires
    /// Maps to C# AccessToken.Expires
    pub expires_at: DateTime<Utc>,
}

/// Customer information from Audible account
///
/// Maps to C# `AudibleUtilities.CustomerInfo` class in Mkb79Auth.cs
///
/// # C# CustomerInfo Fields:
/// - AccountPool (string) → account_pool (String)
/// - UserId (string) → user_id (String)
/// - HomeRegion (string) → home_region (String)
/// - Name (string) → name (String)
/// - GivenName (string) → given_name (String)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomerInfo {
    /// Account pool (typically "Amazon")
    /// Maps to C# CustomerInfo.AccountPool
    pub account_pool: String,

    /// Audible user ID
    /// Maps to C# CustomerInfo.UserId
    pub user_id: String,

    /// Home region (e.g., "NA" for North America)
    /// Maps to C# CustomerInfo.HomeRegion
    pub home_region: String,

    /// Full name
    /// Maps to C# CustomerInfo.Name
    pub name: String,

    /// Given (first) name
    /// Maps to C# CustomerInfo.GivenName
    pub given_name: String,
}

// ============================================================================
// Locale and Region Configuration
// ============================================================================

/// Audible market/region configuration
///
/// Maps to C# `AudibleApi.Localization.Locale` class (from AudibleApi package)
///
/// # C# Locale Fields:
/// - CountryCode (string) → country_code (String) - e.g., "us", "uk"
/// - Domain (string) → domain (String) - e.g., "audible.com"
/// - Name (string) → name (String) - display name
/// - WithUsername (bool) → with_username (bool) - email vs phone auth
///
/// # Supported Locales in Libation:
/// - US: audible.com (with_username: true)
/// - UK: audible.co.uk (with_username: true)
/// - DE: audible.de (with_username: true)
/// - FR: audible.fr (with_username: true)
/// - CA: audible.ca (with_username: true)
/// - AU: audible.com.au (with_username: true)
/// - IT: audible.it (with_username: true)
/// - ES: audible.es (with_username: true)
/// - IN: audible.in (with_username: true)
/// - JP: audible.co.jp (with_username: false)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Locale {
    /// ISO country code (lowercase)
    /// Maps to C# Locale.CountryCode
    pub country_code: String,

    /// Audible domain for this market
    /// Maps to C# Locale.Domain
    pub domain: String,

    /// Human-readable name
    /// Maps to C# Locale.Name
    pub name: String,

    /// Whether this locale uses email (true) or phone (false) authentication
    /// Maps to C# Locale.WithUsername
    pub with_username: bool,
}

// ============================================================================
// OAuth Flow Data Structures
// ============================================================================

/// OAuth credentials for Audible API
///
/// These are the OAuth client credentials needed to authenticate with Audible.
/// In the C# implementation, these are typically hardcoded or configured.
///
/// Note: The actual values must be obtained from Audible's OAuth configuration
/// or reverse-engineered from the official Audible apps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthCredentials {
    /// OAuth client ID
    pub client_id: String,

    /// OAuth client secret
    pub client_secret: String,

    /// Redirect URI for OAuth callback
    pub redirect_uri: String,
}

/// Device registration information
///
/// Maps to C# `AudibleUtilities.DeviceInfo` class in Mkb79Auth.cs
///
/// # C# DeviceInfo Fields:
/// - DeviceName (string) → device_name (String)
/// - DeviceSerialNumber (string) → device_serial_number (String)
/// - DeviceType (string) → device_type (String)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRegistration {
    /// User-friendly device name
    /// Maps to C# DeviceInfo.DeviceName
    pub device_name: String,

    /// Unique device serial number
    /// Maps to C# DeviceInfo.DeviceSerialNumber
    pub device_serial_number: String,

    /// Device type identifier (e.g., "A10KISP2GWF0E4" for Android)
    /// Maps to C# DeviceInfo.DeviceType
    pub device_type: String,
}

/// Token pair from OAuth flow
///
/// Temporary structure used during authentication
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenPair {
    /// Access token string
    pub access_token: String,

    /// Refresh token string
    pub refresh_token: String,

    /// Expires in seconds
    pub expires_in: i64,
}

// ============================================================================
// Account Implementation
// ============================================================================

impl Account {
    /// Create a new account with the given account ID (email or phone)
    ///
    /// Maps to C# `Account(string accountId)` constructor in Account.cs
    ///
    /// # Arguments
    /// - `account_id` - Email address or phone number (will be trimmed)
    ///
    /// # C# Reference:
    /// ```csharp
    /// public Account(string accountId)
    /// {
    ///     AccountId = ArgumentValidator.EnsureNotNullOrWhiteSpace(accountId, nameof(accountId)).Trim();
    /// }
    /// ```
    pub fn new(account_id: String) -> Result<Self> {
        let trimmed = account_id.trim();
        if trimmed.is_empty() {
            return Err(LibationError::InvalidData(
                "Account ID cannot be empty".to_string(),
            ));
        }

        Ok(Self {
            account_id: trimmed.to_string(),
            account_name: trimmed.to_string(), // Default to account_id
            library_scan: true,
            decrypt_key: String::new(),
            identity: None,
            additional_marketplaces: Vec::new(),
        })
    }

    /// Set the user-friendly account name
    ///
    /// Maps to C# `Account.AccountName` setter in Account.cs
    ///
    /// # C# Reference:
    /// ```csharp
    /// set
    /// {
    ///     if (string.IsNullOrWhiteSpace(value))
    ///         return;
    ///     var v = value.Trim();
    ///     if (v == _accountName)
    ///         return;
    ///     _accountName = v;
    ///     update();
    /// }
    /// ```
    pub fn set_account_name(&mut self, name: String) {
        let trimmed = name.trim();
        if !trimmed.is_empty() && trimmed != self.account_name {
            self.account_name = trimmed.to_string();
        }
    }

    /// Set the activation bytes (decrypt key)
    ///
    /// Maps to C# `Account.DecryptKey` setter in Account.cs
    ///
    /// # Arguments
    /// - `key` - 4-byte activation bytes as hex string (e.g., "1a2b3c4d")
    ///
    /// # C# Reference:
    /// ```csharp
    /// set
    /// {
    ///     var v = (value ?? "").Trim();
    ///     if (v == _decryptKey)
    ///         return;
    ///     _decryptKey = v;
    ///     update();
    /// }
    /// ```
    pub fn set_decrypt_key(&mut self, key: String) {
        let trimmed = key.trim();
        if trimmed != self.decrypt_key {
            self.decrypt_key = trimmed.to_string();
        }
    }

    /// Set the OAuth identity tokens
    ///
    /// Maps to C# `Account.IdentityTokens` setter in Account.cs
    pub fn set_identity(&mut self, identity: Identity) {
        self.identity = Some(identity);
    }

    /// Get the locale from the identity tokens
    ///
    /// Maps to C# `Account.Locale` property in Account.cs
    ///
    /// # C# Reference:
    /// ```csharp
    /// [JsonIgnore]
    /// public Locale Locale => IdentityTokens?.Locale;
    /// ```
    pub fn locale(&self) -> Option<&Locale> {
        self.identity.as_ref().map(|i| &i.locale)
    }

    /// Every marketplace a scan of this account reads: its own first, then each extra.
    /// Extras are canonicalised; unknown codes, duplicates and the home marketplace are
    /// dropped (a stored list naming the home store must not scan it twice). An account
    /// is scanned as a unit across these, so a title found in one marketplace is never
    /// counted absent because another was scanned.
    ///
    /// Port of `Account.ScanLocales` / `AdditionalLocales` (Libation 14.0.0 #1983).
    pub fn scan_marketplaces(&self) -> Vec<Locale> {
        let home = self.locale();
        let home_code = home.and_then(|l| Locale::canonical_code(&l.country_code));
        let mut codes: Vec<&'static str> = Vec::new();
        for code in self
            .additional_marketplaces
            .iter()
            .filter_map(|name| Locale::canonical_code(name))
        {
            if Some(code) != home_code && !codes.contains(&code) {
                codes.push(code);
            }
        }
        home.cloned()
            .into_iter()
            .chain(codes.into_iter().filter_map(Locale::from_country_code))
            .collect()
    }

    /// Whether `name` is this account's own marketplace or one of its extras
    /// (`Account.HasMarketplace`).
    pub fn has_marketplace(&self, name: &str) -> bool {
        let Some(code) = Locale::canonical_code(name) else {
            return false;
        };
        self.scan_marketplaces()
            .iter()
            .any(|l| Locale::canonical_code(&l.country_code) == Some(code))
    }

    /// Check if access token needs refresh
    ///
    /// Returns true if there's no identity, or if the access token is expired
    /// or will expire within the next 5 minutes.
    ///
    /// Related to C# token refresh logic in ApiExtended.cs and Authorize class
    pub fn needs_token_refresh(&self) -> bool {
        match &self.identity {
            None => true,
            Some(identity) => {
                let now = Utc::now();
                // Refresh if expired or expiring within 5 minutes
                let buffer = chrono::Duration::minutes(5);
                identity.access_token.expires_at <= now + buffer
            }
        }
    }

    /// Generate a masked log entry for safe logging
    ///
    /// Maps to C# `Account.MaskedLogEntry` property in Account.cs
    ///
    /// # C# Reference:
    /// ```csharp
    /// public string MaskedLogEntry => @$"AccountId={mask(AccountId)}|AccountName={mask(AccountName)}|Locale={Locale?.Name ?? "[empty]"}";
    /// private static string mask(string str)
    ///     => str is null ? "[null]"
    ///     : str == string.Empty ? "[empty]"
    ///     : str.ToMask();
    /// ```
    pub fn masked_log_entry(&self) -> String {
        format!(
            "AccountId={}|AccountName={}|Locale={}",
            Self::mask(&self.account_id),
            Self::mask(&self.account_name),
            self.locale().map(|l| l.name.as_str()).unwrap_or("[empty]")
        )
    }

    /// Mask a string for safe logging
    ///
    /// Shows first 2 and last 2 characters, replaces middle with asterisks
    fn mask(s: &str) -> String {
        if s.is_empty() {
            "[empty]".to_string()
        } else if s.len() <= 4 {
            "****".to_string()
        } else {
            let chars: Vec<char> = s.chars().collect();
            let first_two: String = chars.iter().take(2).collect();
            let last_two: String = chars.iter().skip(chars.len() - 2).collect();
            let middle_len = chars.len() - 4;
            format!("{}{}{}", first_two, "*".repeat(middle_len), last_two)
        }
    }

    /// Refresh the access token using the refresh token
    ///
    /// Maps to C# `Authorize.RefreshAccessTokenAsync()` logic in AudibleApi
    /// See also: Mkb79Auth.ToAccountAsync() in Mkb79Auth.cs lines 128-159
    ///
    /// # Errors
    /// Returns error if no identity exists or refresh fails
    ///
    /// # C# Reference (Mkb79Auth.cs):
    /// ```csharp
    /// var refreshToken = new RefreshToken(RefreshToken);
    /// var authorize = new Authorize(Locale);
    /// var newToken = await authorize.RefreshAccessTokenAsync(refreshToken);
    /// AccessToken = newToken.TokenValue;
    /// AccessTokenExpires = newToken.Expires;
    /// ```
    pub async fn refresh_tokens(&mut self) -> Result<()> {
        let identity =
            self.identity
                .as_mut()
                .ok_or_else(|| LibationError::AuthenticationFailed {
                    message: "No identity tokens to refresh".to_string(),
                    account_id: Some(self.account_id.clone()),
                })?;

        // Single-flight: if another task refreshed this account while we waited for the
        // lock, its token is adopted instead of asking Amazon again.
        let before = identity.access_token.token.clone();
        refresh_identity_single_flight(&self.account_id, identity, |current| {
            current.token == before
        })
        .await?;

        Ok(())
    }

    /// Retrieve activation bytes for DRM decryption
    ///
    /// This calls the Audible API to get the activation bytes for this account.
    /// The activation bytes are stored in the `decrypt_key` field.
    ///
    /// # Errors
    /// Returns error if authentication fails or API call fails
    ///
    /// # Note
    /// This requires authenticated API access. The exact endpoint is part of
    /// the Audible private API and must be reverse-engineered or documented.
    pub async fn get_activation_bytes(&mut self) -> Result<String> {
        let identity =
            self.identity
                .as_ref()
                .ok_or_else(|| LibationError::AuthenticationFailed {
                    message: "No identity tokens for activation bytes retrieval".to_string(),
                    account_id: Some(self.account_id.clone()),
                })?;

        // Call the get_activation_bytes function
        let activation_bytes = get_activation_bytes(
            &identity.locale,
            &identity.adp_token,
            &identity.device_private_key,
        )
        .await?;

        // Store in decrypt_key field
        self.decrypt_key = activation_bytes.clone();

        Ok(activation_bytes)
    }
}

// ============================================================================
// Identity Implementation
// ============================================================================

impl Identity {
    /// Create a new Identity from OAuth tokens and device info
    pub fn new(
        access_token: AccessToken,
        refresh_token: String,
        device_private_key: String,
        adp_token: String,
        locale: Locale,
    ) -> Self {
        Self {
            access_token,
            refresh_token,
            device_private_key,
            adp_token,
            cookies: HashMap::new(),
            device_serial_number: String::new(),
            device_type: String::new(),
            device_name: String::new(),
            amazon_account_id: String::new(),
            store_authentication_cookie: String::new(),
            locale,
            customer_info: CustomerInfo::default(),
            registration: None,
        }
    }

    /// Check if the access token is expired
    pub fn is_expired(&self) -> bool {
        Utc::now() >= self.access_token.expires_at
    }

    /// Get time until token expiration
    pub fn time_until_expiry(&self) -> chrono::Duration {
        self.access_token.expires_at - Utc::now()
    }
}

// ============================================================================
// Locale Implementation
// ============================================================================

impl Locale {
    /// Create a new locale
    pub fn new(country_code: String, domain: String, name: String, with_username: bool) -> Self {
        Self {
            country_code,
            domain,
            name,
            with_username,
        }
    }

    /// Get the US locale (audible.com)
    ///
    /// Maps to Localization.Locales in C# AudibleApi
    pub fn us() -> Self {
        Self {
            country_code: "us".to_string(),
            domain: "audible.com".to_string(),
            name: "United States".to_string(),
            with_username: true,
        }
    }

    /// Get the UK locale (audible.co.uk)
    pub fn uk() -> Self {
        Self {
            country_code: "uk".to_string(),
            domain: "audible.co.uk".to_string(),
            name: "United Kingdom".to_string(),
            with_username: true,
        }
    }

    /// Get the DE locale (audible.de)
    pub fn de() -> Self {
        Self {
            country_code: "de".to_string(),
            domain: "audible.de".to_string(),
            name: "Germany".to_string(),
            with_username: false,
        }
    }

    /// Get the FR locale (audible.fr)
    pub fn fr() -> Self {
        Self {
            country_code: "fr".to_string(),
            domain: "audible.fr".to_string(),
            name: "France".to_string(),
            with_username: true,
        }
    }

    /// Get the CA locale (audible.ca)
    pub fn ca() -> Self {
        Self {
            country_code: "ca".to_string(),
            domain: "audible.ca".to_string(),
            name: "Canada".to_string(),
            with_username: true,
        }
    }

    /// Get the AU locale (audible.com.au)
    pub fn au() -> Self {
        Self {
            country_code: "au".to_string(),
            domain: "audible.com.au".to_string(),
            name: "Australia".to_string(),
            with_username: true,
        }
    }

    /// Get the IT locale (audible.it)
    pub fn it() -> Self {
        Self {
            country_code: "it".to_string(),
            domain: "audible.it".to_string(),
            name: "Italy".to_string(),
            with_username: true,
        }
    }

    /// Get the ES locale (audible.es)
    pub fn es() -> Self {
        Self {
            country_code: "es".to_string(),
            domain: "audible.es".to_string(),
            name: "Spain".to_string(),
            with_username: true,
        }
    }

    /// Get the IN locale (audible.in)
    pub fn in_() -> Self {
        Self {
            country_code: "in".to_string(),
            domain: "audible.in".to_string(),
            name: "India".to_string(),
            with_username: true,
        }
    }

    /// Get the JP locale (audible.co.jp)
    /// Note: Japan uses phone authentication instead of email
    pub fn jp() -> Self {
        Self {
            country_code: "jp".to_string(),
            domain: "audible.co.jp".to_string(),
            name: "Japan".to_string(),
            with_username: false,
        }
    }

    /// Get the BR locale (audible.com.br)
    pub fn br() -> Self {
        Self {
            country_code: "br".to_string(),
            domain: "audible.com.br".to_string(),
            name: "Brazil".to_string(),
            with_username: false,
        }
    }

    /// Get all supported locales
    pub fn all() -> Vec<Self> {
        vec![
            Self::us(),
            Self::uk(),
            Self::de(),
            Self::fr(),
            Self::ca(),
            Self::au(),
            Self::it(),
            Self::es(),
            Self::in_(),
            Self::jp(),
            Self::br(),
        ]
    }

    /// The canonical country code for a marketplace name, so that a country code
    /// (`"de"`), upstream's internal name (`"germany"`) and the display name
    /// (`"Germany"`) can never be stored as three marketplaces. Case and surrounding
    /// space are ignored; `"gb"` is taken as `"uk"`. `None` for anything unknown.
    ///
    /// Counterpart of `Account.canonicalize` (Libation), which stores the locale's
    /// canonical name; LibriSync stores country codes.
    pub fn canonical_code(name: &str) -> Option<&'static str> {
        const CODES: [(&str, &str, &str); 11] = [
            ("us", "us", "united states"),
            ("uk", "uk", "united kingdom"),
            ("de", "germany", "germany"),
            ("fr", "france", "france"),
            ("ca", "canada", "canada"),
            ("au", "australia", "australia"),
            ("it", "italy", "italy"),
            ("es", "spain", "spain"),
            ("in", "india", "india"),
            ("jp", "japan", "japan"),
            ("br", "brazil", "brazil"),
        ];
        let key = name.trim().to_ascii_lowercase();
        if key == "gb" {
            return Some("uk");
        }
        CODES
            .iter()
            .find(|(code, internal, display)| key == *code || key == *internal || key == *display)
            .map(|(code, _, _)| *code)
    }

    /// Find a locale by country code
    pub fn from_country_code(code: &str) -> Option<Self> {
        Self::all()
            .into_iter()
            .find(|l| l.country_code.eq_ignore_ascii_case(code))
    }

    /// Get the API base URL for this locale
    pub fn api_url(&self) -> String {
        format!("https://api.{}", self.domain)
    }

    /// The Amazon domain this marketplace signs in and registers against, e.g.
    /// `amazon.co.uk` for `uk`. Sign-in (`www.`), registration and token refresh
    /// (`api.`) all live on it. The country code is read through [`Locale::canonical_code`]
    /// (any case, `gb`, the marketplace's name).
    ///
    /// Fails closed: an unknown marketplace is an error, never the US store's domain
    /// (AudibleApi 1f3e1f8). Sending a non-US account's credentials to amazon.com
    /// registers or refreshes against the wrong identity domain.
    ///
    /// Reference: mkb79/Audible `localization.py` (`LOCALE_TEMPLATES[...]["domain"]`).
    pub fn amazon_domain(&self) -> Result<&'static str> {
        Ok(match self.canonical()? {
            "us" => "amazon.com",
            "uk" => "amazon.co.uk",
            "de" => "amazon.de",
            "fr" => "amazon.fr",
            "ca" => "amazon.ca",
            "au" => "amazon.com.au",
            "it" => "amazon.it",
            "es" => "amazon.es",
            "in" => "amazon.in",
            "jp" => "amazon.co.jp",
            "br" => "amazon.com.br",
            other => unreachable!("canonical_code returned {other:?}, which has no Amazon domain"),
        })
    }

    /// The Amazon marketplace id sign-in asks for (`marketPlaceId`). Fails closed like
    /// [`Locale::amazon_domain`].
    pub fn amazon_marketplace_id(&self) -> Result<&'static str> {
        Ok(match self.canonical()? {
            "us" => "AF2M0KC94RCEA",
            "uk" => "A2I9A3Q2GNFNGQ",
            "de" => "AN7V1F1VY261K",
            "fr" => "A2728XDNODOQ8T",
            "ca" => "A2CQZ5RBY40XE",
            "au" => "AN7EY7DTAW63G",
            "it" => "A2N7FU2W2BU2ZC",
            "es" => "ALMIKO4SZCSAR",
            "in" => "AJO3FBRUE6J4S",
            "jp" => "A1QAP3MOU4173J",
            "br" => "A10J1VAYUDTYRN",
            other => unreachable!("canonical_code returned {other:?}, which has no marketplace id"),
        })
    }

    /// Language tag used by Audible for the marketplace's sign-in page.
    pub(super) fn sign_in_language(&self) -> Result<&'static str> {
        Ok(match self.canonical()? {
            "us" => "en-US",
            "uk" => "en-GB",
            "de" => "de-DE",
            "fr" => "fr-FR",
            "ca" => "en-CA",
            "au" => "en-AU",
            "it" => "it-IT",
            "es" => "es-ES",
            "in" => "en-IN",
            "jp" => "ja-JP",
            "br" => "pt-BR",
            other => unreachable!("canonical_code returned {other:?}, which has no language tag"),
        })
    }

    /// This locale's canonical country code, or an error naming the unknown one.
    fn canonical(&self) -> Result<&'static str> {
        Self::canonical_code(&self.country_code).ok_or_else(|| {
            LibationError::InvalidInput(format!(
                "Unknown Audible marketplace {:?}; refusing to fall back to the US store",
                self.country_code
            ))
        })
    }

    /// Base sign-in URL for this locale. An unrecognized marketplace has no URL.
    /// Use [`generate_authorization_url`] for a complete sign-in request.
    pub fn oauth_url(&self) -> String {
        self.amazon_domain()
            .map(|domain| format!("https://www.{domain}/ap/signin"))
            .unwrap_or_default()
    }
}

// ============================================================================
// Default Implementations
// ============================================================================

impl Default for CustomerInfo {
    fn default() -> Self {
        Self {
            account_pool: "Amazon".to_string(),
            user_id: String::new(),
            home_region: String::new(),
            name: String::new(),
            given_name: String::new(),
        }
    }
}

// ============================================================================
// OAuth Flow Functions
// ============================================================================

use base64::{engine::general_purpose, Engine as _};
use rand::Rng;
use rsa::{pkcs8::EncodePrivateKey, RsaPrivateKey};
use sha2::{Digest, Sha256};
use std::collections::HashMap as StdHashMap;
use url::Url;
use uuid::Uuid;

use super::registration_profiles::{
    self, AndroidProfile, IphoneProfile, RegistrationFamily, RegistrationProfile, ANDROID_APP_NAME,
};

/// OAuth settings for a registration family's Audible app.
pub struct OAuthConfig {
    /// Client ID before encoding the serial and device type as hex.
    pub client_id_format: &'static str,

    /// US redirect URI. Sign-in uses the selected marketplace's host, see
    /// [`sign_in_redirect_uri`].
    pub redirect_uri: &'static str,

    /// OAuth response type
    pub response_type: &'static str,

    /// OAuth scope
    pub scope: &'static str,

    /// PKCE code challenge method
    pub code_challenge_method: &'static str,

    /// Amazon device type of the app.
    pub device_type: &'static str,
}

impl Default for OAuthConfig {
    fn default() -> Self {
        Self::for_family(crate::client_profiles::current().audible_registration.default_family)
    }
}

impl OAuthConfig {
    pub fn for_family(family: RegistrationFamily) -> Self {
        let (client_id_format, redirect_uri) = match family {
            RegistrationFamily::Iphone => (
                "device:{}#A2CZJZGLK2JJVM",
                "https://www.amazon.com/ap/maplanding",
            ),
            RegistrationFamily::Android => (
                "device:{}#A10KISP2GWF0E4",
                "https://www.audible.com/ap/maplanding",
            ),
        };
        Self {
            client_id_format,
            redirect_uri,
            response_type: "code",
            scope: "device_auth_access",
            code_challenge_method: "S256",
            device_type: family.device_type(),
        }
    }
}

/// Start a sign-in with the default registration profile and return its device serial.
///
/// The serial stands for the profile in every later step, so a client-profiles file
/// fetched meanwhile doesn't change a sign-in under way. For an explicit choice
/// use [`registration_profiles::begin_sign_in`].
pub fn generate_device_serial() -> String {
    registration_profiles::begin_default_sign_in(&crate::client_profiles::current().audible_registration)
}

// The browser adds a literal "device:" prefix. /auth/register sends just the hex.
fn client_id_hex(serial: &str, family: RegistrationFamily) -> String {
    hex::encode(format!("{serial}#{}", family.device_type()))
}

/// PKCE code verifier and challenge pair
///
/// PKCE (Proof Key for Code Exchange) is used to prevent authorization code
/// interception attacks in OAuth flows.
///
/// Reference: RFC 7636 - https://tools.ietf.org/html/rfc7636
#[derive(Debug, Clone)]
pub struct PkceChallenge {
    /// Code verifier (32 random bytes encoded as 43 base64url characters)
    /// Kept secret, sent during token exchange
    pub verifier: String,

    /// Code challenge (SHA256 hash of verifier, base64-url encoded)
    /// Sent during authorization request
    pub challenge: String,

    /// Challenge method (always "S256" for SHA-256)
    pub method: String,
}

impl PkceChallenge {
    /// Generate a new PKCE challenge with SHA-256 (S256 method)
    ///
    /// # Reference
    /// Based on mkb79 Python library login.py:
    /// - Generates 32-byte random verifier
    /// - Creates SHA-256 hash as challenge
    /// - Uses base64-url encoding
    ///
    /// # Returns
    /// New PkceChallenge with verifier and challenge
    pub fn generate() -> Result<Self> {
        // Generate 32 random bytes for verifier
        let mut rng = rand::thread_rng();
        let verifier_bytes: Vec<u8> = (0..32).map(|_| rng.gen::<u8>()).collect();

        // Base64-url encode the verifier (without padding)
        let verifier = general_purpose::URL_SAFE_NO_PAD.encode(&verifier_bytes);

        // Create SHA-256 hash of verifier
        let mut hasher = Sha256::new();
        hasher.update(verifier.as_bytes());
        let challenge_bytes = hasher.finalize();

        // Base64-url encode the challenge (without padding)
        let challenge = general_purpose::URL_SAFE_NO_PAD.encode(challenge_bytes);

        Ok(Self {
            verifier,
            challenge,
            method: "S256".to_string(),
        })
    }
}

/// Random value retained for bridge compatibility. The Amazon OpenID flow does
/// not echo an OAuth state parameter. The code is bound to the PKCE verifier.
#[derive(Debug, Clone)]
pub struct OAuthState {
    /// Random state value
    pub value: String,
}

impl OAuthState {
    /// Generate a new random state value
    pub fn generate() -> Self {
        Self {
            value: Uuid::new_v4().to_string(),
        }
    }
}

/// Build the OAuth URL with PKCE for an Amazon account, as the app `device_serial`
/// started signing in with.
///
/// Sign in on the marketplace's Amazon host, returning to [`sign_in_redirect_uri`].
/// Keep the same serial and PKCE verifier for [`exchange_authorization_code`].
///
/// Reference: AudibleApi `Authorization/RegistrationOptions.cs` (`OAuthUrl`).
///
/// # Example
/// ```rust,no_run
/// # use rust_core::api::auth::*;
/// # fn example() -> rust_core::error::Result<()> {
/// let locale = Locale::us();
/// let device_serial = generate_device_serial();
/// let pkce = PkceChallenge::generate()?;
/// let state = OAuthState::generate();
///
/// let auth_url = generate_authorization_url(&locale, &device_serial, &pkce, &state)?;
/// let cookies = rust_core::api::signin_cookies::build(&locale, &device_serial, &DeviceProfile::default())?;
/// // Install the cookies, if any, then navigate the same WebView to auth_url.
/// # Ok(())
/// # }
/// ```
pub fn generate_authorization_url(
    locale: &Locale,
    device_serial: &str,
    pkce: &PkceChallenge,
    _state: &OAuthState,
) -> Result<String> {
    let family = registration_profiles::for_sign_in(device_serial)?.family();
    let config = OAuthConfig::for_family(family);
    let country = locale.canonical()?;
    let (assoc_handle, page_id, layout) = match family {
        RegistrationFamily::Iphone => (
            format!("amzn_audible_ios_{country}"),
            "amzn_audible_ios".to_string(),
            ("forceMobileLayout", "true"),
        ),
        RegistrationFamily::Android => (
            format!("amzn_audible_android_aui_{country}"),
            format!("amzn_audible_android_aui_v2_dark_{country}"),
            ("disableLoginPrepopulate", "1"),
        ),
    };

    // Build authorization URL
    let mut url = Url::parse(&locale.oauth_url())
        .map_err(|e| LibationError::InvalidInput(format!("Invalid URL: {}", e)))?;

    {
        let mut query = url.query_pairs_mut();

        // OAuth 2.0 parameters (first for Libation compatibility)
        query.append_pair("openid.oa2.response_type", config.response_type);
        query.append_pair("openid.oa2.code_challenge_method", &pkce.method);
        query.append_pair("openid.oa2.code_challenge", &pkce.challenge);

        // OpenID parameters
        query.append_pair("openid.return_to", &sign_in_redirect_uri(locale, device_serial)?);
        query.append_pair("openid.assoc_handle", &assoc_handle);
        query.append_pair(
            "openid.identity",
            "http://specs.openid.net/auth/2.0/identifier_select",
        );
        query.append_pair("pageId", &page_id);
        query.append_pair("accountStatusPolicy", "P1");
        query.append_pair(
            "openid.claimed_id",
            "http://specs.openid.net/auth/2.0/identifier_select",
        );
        query.append_pair("openid.mode", "checkid_setup");

        // Namespace declarations (CRITICAL - must match Libation)
        query.append_pair("openid.ns.oa2", "http://www.amazon.com/ap/ext/oauth/2");

        // OAuth client ID (device: prefix + hex-encoded serial#type, matching Libation exactly)
        query.append_pair(
            "openid.oa2.client_id",
            &format!("device:{}", client_id_hex(device_serial, family)),
        );

        // PAPE namespace and parameters
        query.append_pair(
            "openid.ns.pape",
            "http://specs.openid.net/extensions/pape/1.0",
        );

        // Marketplace ID (locale-specific; an unknown locale already failed above, at
        // amazon_domain)
        query.append_pair("marketPlaceId", locale.amazon_marketplace_id()?);

        // OAuth scope and the app's sign-in layout
        query.append_pair("openid.oa2.scope", config.scope);
        query.append_pair(layout.0, layout.1);

        // Main OpenID namespace (must come after extensions)
        query.append_pair("openid.ns", "http://specs.openid.net/auth/2.0");

        // PAPE max auth age
        query.append_pair("openid.pape.max_auth_age", "0");
    }

    Ok(url.to_string())
}

/// Where Amazon sends the browser after this sign-in: `/ap/maplanding` on the store's
/// Amazon host for iPhone, on its Audible host for Android.
pub fn sign_in_redirect_uri(locale: &Locale, device_serial: &str) -> Result<String> {
    // Derived from the same allowlisted marketplace as the sign-in host, even for a
    // locale deserialised from an older account.
    let amazon_domain = locale.amazon_domain()?;
    let domain = match registration_profiles::for_sign_in(device_serial)?.family() {
        RegistrationFamily::Iphone => amazon_domain.to_string(),
        RegistrationFamily::Android => amazon_domain.replacen("amazon.", "audible.", 1),
    };
    Ok(format!("https://www.{domain}/ap/maplanding"))
}

/// Parse OAuth callback URL to extract authorization code
///
/// After the user authenticates in the browser, Audible redirects to the
/// callback URL with the authorization code as a query parameter. This
/// function extracts and validates that code.
///
/// # Arguments
/// * `callback_url` - The redirect URL. The caller checks it against
///   [`sign_in_redirect_uri`] before handing it to this parser.
///
/// # Returns
/// Authorization code that can be exchanged for tokens
///
/// # Errors
/// Returns error if:
/// - URL cannot be parsed
/// - Authorization code is missing
/// - OAuth error is present (error, error_description)
///
/// # Example
/// ```rust,no_run
/// # use rust_core::api::auth::*;
/// # fn example() -> rust_core::error::Result<()> {
/// let callback_url = "https://www.audible.com/ap/maplanding?openid.oa2.authorization_code=ABC123";
/// let code = parse_authorization_callback(callback_url)?;
/// # Ok(())
/// # }
/// ```
pub fn parse_authorization_callback(callback_url: &str) -> Result<String> {
    let url = Url::parse(callback_url)
        .map_err(|e| LibationError::InvalidInput(format!("Invalid callback URL: {}", e)))?;

    let params: StdHashMap<String, String> = url
        .query_pairs()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();

    // Check for OAuth errors
    if let Some(error) = params.get("error") {
        let error_desc = params
            .get("error_description")
            .map(|s| s.as_str())
            .unwrap_or("No description");
        return Err(LibationError::AuthenticationFailed {
            message: format!("OAuth error: {} - {}", error, error_desc),
            account_id: None,
        });
    }

    // Extract authorization code
    // The code might be in different parameters depending on OAuth mode
    let code = params
        .get("openid.oa2.authorization_code")
        .or_else(|| params.get("code"))
        .filter(|code| !code.trim().is_empty())
        .ok_or_else(|| LibationError::AuthenticationFailed {
            message: "Missing authorization code in callback".to_string(),
            account_id: None,
        })?;

    Ok(code.clone())
}

/// Token response from Audible OAuth
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(deserialize_with = "deserialize_token_lifetime")]
    pub expires_in: i64, // Seconds until expiration
    pub token_type: String,
}

/// Registration and refresh can each return seconds as a number or a decimal string.
fn token_lifetime(value: &serde_json::Value) -> Option<u32> {
    match value {
        serde_json::Value::String(s) => s.trim().parse::<u32>().ok(),
        serde_json::Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        _ => None,
    }
    .filter(|seconds| *seconds > 0)
}

fn deserialize_token_lifetime<'de, D>(deserializer: D) -> std::result::Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    token_lifetime(&value)
        .map(i64::from)
        .ok_or_else(|| serde::de::Error::custom("invalid expires_in"))
}

/// Full registration response from /auth/register endpoint
/// Contains all tokens, cookies, and device/customer information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistrationResponse {
    /// Bearer access/refresh tokens
    pub bearer: BearerTokenInfo,
    /// MAC-DMS tokens (device private key, ADP token)
    pub mac_dms: MacDmsTokenInfo,
    /// Website cookies for session management
    pub website_cookies: Vec<Cookie>,
    /// Store authentication cookie
    pub store_authentication_cookie: StoreAuthCookie,
    /// Device information
    pub device_info: DeviceInfo,
    /// Customer information
    pub customer_info: CustomerInfo,
    /// What the device was registered as, to store with the account. Not from Amazon.
    pub registration: RegistrationProfile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BearerTokenInfo {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: String, // Normalize numbers and numeric strings for the mobile bridge.
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MacDmsTokenInfo {
    pub device_private_key: String,
    pub adp_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cookie {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Value")]
    pub value: String,
    #[serde(rename = "Domain")]
    pub domain: String,
    #[serde(rename = "Path")]
    pub path: String,
    #[serde(rename = "Expires")]
    pub expires: String,
    #[serde(rename = "Secure")]
    pub secure: String,
    #[serde(rename = "HttpOnly")]
    pub http_only: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreAuthCookie {
    pub cookie: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub device_name: String,
    #[serde(default)]
    pub device_serial_number: String,
    pub device_type: String,
}

/// The handset an Android registration describes, in both its sign-in cookies and its
/// registration body. Android supplies the build fields. Other callers use a consistent
/// Pixel 6 profile. An iPhone registration doesn't use it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceProfile {
    /// `Build.MANUFACTURER`, e.g. "Google".
    pub manufacturer: String,
    /// `Build.MODEL`, e.g. "Pixel 6".
    pub model: String,
    /// `Build.PRODUCT`, e.g. "oriole".
    pub product: String,
    /// `Build.FINGERPRINT` — the full OS version string Amazon records.
    pub os_version: String,
    /// `Build.VERSION.SDK_INT` as a string, e.g. "36".
    pub os_version_number: String,
}

impl Default for DeviceProfile {
    fn default() -> Self {
        // A current, real handset profile. Prefer values passed in from the platform.
        Self {
            manufacturer: "Google".to_string(),
            model: "Pixel 6".to_string(),
            product: "oriole".to_string(),
            os_version: "google/oriole/oriole:16/BP4A.251205.006/13750045:user/release-keys"
                .to_string(),
            os_version_number: "36".to_string(),
        }
    }
}

/// Exchange the sign-in code for tokens. An Android registration describes the default
/// phone.
pub async fn exchange_authorization_code(
    locale: &Locale,
    authorization_code: &str,
    device_serial: &str,
    pkce: &PkceChallenge,
) -> Result<RegistrationResponse> {
    exchange_authorization_code_as(
        locale,
        authorization_code,
        device_serial,
        pkce,
        &DeviceProfile::default(),
    )
    .await
}

/// As [`exchange_authorization_code`], but an Android registration describes `handset`.
pub async fn exchange_authorization_code_as(
    locale: &Locale,
    authorization_code: &str,
    device_serial: &str,
    pkce: &PkceChallenge,
    handset: &DeviceProfile,
) -> Result<RegistrationResponse> {
    let api_base = format!("https://api.{}", locale.amazon_domain()?);
    let auth = RegistrationAuth::AuthorizationCode {
        authorization_code,
        code_verifier: &pkce.verifier,
    };
    register_authorization_code_at(&api_base, locale, device_serial, handset, &auth).await
}

async fn register_authorization_code_at(
    api_base: &str,
    locale: &Locale,
    device_serial: &str,
    handset: &DeviceProfile,
    auth: &RegistrationAuth<'_>,
) -> Result<RegistrationResponse> {
    let profile = registration_profiles::for_sign_in(device_serial)?;
    let request_body = registration_request_body(locale, device_serial, &profile, handset, auth)?;

    // Never log the request body: it contains the authorization code and
    // PKCE verifier, and stderr is readable via logcat on Android.

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(TOKEN_REFRESH_TIMEOUT_SECS))
        .build()
        .map_err(|e| LibationError::InternalError(format!("HTTP client: {e}")))?;
    let mut request = client.post(format!("{api_base}/auth/register"));
    if profile.family() == RegistrationFamily::Android {
        request = request.header(
            "x-amzn-identity-auth-domain",
            format!("api.{}", locale.amazon_domain()?),
        );
    }
    let response = request
        .json(&request_body)
        .send()
        .await
        .map_err(|e| LibationError::NetworkError {
            message: format!("Token exchange request failed: {}", e),
            is_transient: true,
        })?;

    if !response.status().is_success() {
        let status = response.status();
        // A rejected request can echo credentials. Only report the status.
        return Err(LibationError::AuthenticationFailed {
            message: format!("Token exchange failed (status {})", status),
            account_id: None,
        });
    }

    let response_text = response
        .text()
        .await
        .map_err(|e| LibationError::NetworkError {
            message: format!("Could not read the registration response: {e}"),
            is_transient: true,
        })?;
    parse_registration_response(&response_text, device_serial, &profile)
}

/// How the device proves that the user signed in, in an `/auth/register` request.
///
/// Reference: mkb79's device-code gist (`registration_body`, `CODE_PAIR_TOKEN_TYPES`,
/// `AUTHORIZATION_CODE_TOKEN_TYPES`), https://gist.github.com/mkb79/d3ca499c2a7516933199914be3039d2d
pub(crate) enum RegistrationAuth<'a> {
    /// The browser/PKCE flow: an authorization code from `/ap/maplanding`.
    AuthorizationCode {
        authorization_code: &'a str,
        code_verifier: &'a str,
    },
    /// The device-code flow: a code pair from `/auth/create/codepair`.
    CodePair {
        public_code: &'a str,
        private_code: &'a str,
    },
}

impl RegistrationAuth<'_> {
    fn auth_data(&self, device_serial: &str, family: RegistrationFamily) -> serde_json::Value {
        match self {
            RegistrationAuth::AuthorizationCode {
                authorization_code,
                code_verifier,
            } => {
                let mut data = serde_json::json!({
                    "client_id": client_id_hex(device_serial, family),
                    "authorization_code": authorization_code,
                    "code_verifier": code_verifier,
                    "code_algorithm": "SHA-256",
                    "client_domain": "DeviceLegacy"
                });
                if family == RegistrationFamily::Android {
                    data["use_global_authentication"] = "true".into();
                }
                data
            }
            RegistrationAuth::CodePair {
                public_code,
                private_code,
            } => serde_json::json!({
                "code_pair": {
                    "public_code": public_code,
                    "private_code": private_code
                },
                "use_global_authentication": "true"
            }),
        }
    }
}

/// The `/auth/register` body for `profile`, shared by the browser and device-code flows.
pub(crate) fn registration_request_body(
    locale: &Locale,
    device_serial: &str,
    profile: &RegistrationProfile,
    handset: &DeviceProfile,
    auth: &RegistrationAuth<'_>,
) -> Result<serde_json::Value> {
    match profile {
        RegistrationProfile::Iphone(app) => iphone_registration(locale, device_serial, app, auth),
        RegistrationProfile::Android(app) => {
            android_registration(locale, device_serial, app, handset, auth)
        }
    }
}

/// Reference: mkb79/audible register.py (`register()`) and the device-code gist's
/// `registration_body`. Sends no `device_metadata` and no sign-in context.
fn iphone_registration(
    locale: &Locale,
    device_serial: &str,
    app: &IphoneProfile,
    auth: &RegistrationAuth<'_>,
) -> Result<serde_json::Value> {
    // The reference asks for a store cookie in the browser flow only.
    let requested_token_type: &[&str] = match auth {
        RegistrationAuth::AuthorizationCode { .. } => {
            &["bearer", "mac_dms", "website_cookies", "store_authentication_cookie"]
        }
        RegistrationAuth::CodePair { .. } => &["bearer", "mac_dms", "website_cookies"],
    };
    Ok(serde_json::json!({
        "requested_token_type": requested_token_type,
        "cookies": {
            "website_cookies": [],
            // The full Amazon domain. With an invalid one Amazon answers 200 but leaves
            // the cookies out.
            "domain": format!(".{}", locale.amazon_domain()?)
        },
        "registration_data": {
            "domain": "Device",
            "app_version": app.app_version,
            "device_serial": device_serial,
            "device_type": RegistrationFamily::Iphone.device_type(),
            "device_name":
                "%FIRST_NAME%%FIRST_NAME_POSSESSIVE_STRING%%DUPE_STRATEGY_1ST%Audible for iPhone",
            "os_version": app.os_version,
            "software_version": app.software_version,
            "device_model": "iPhone",
            "app_name": "Audible"
        },
        "auth_data": auth.auth_data(device_serial, RegistrationFamily::Iphone),
        "requested_extensions": ["device_info", "customer_info"]
    }))
}

/// Reference: AudibleApi `Authorization/OAuth2.cs` (`GetRegistrationBody`).
fn android_registration(
    locale: &Locale,
    device_serial: &str,
    app: &AndroidProfile,
    handset: &DeviceProfile,
    auth: &RegistrationAuth<'_>,
) -> Result<serde_json::Value> {
    let amazon_domain = locale.amazon_domain()?;
    let frc = super::signin_cookies::frc(locale, device_serial, app, handset)?;
    let device_type = RegistrationFamily::Android.device_type();
    Ok(serde_json::json!({
        // Like audible-rs, request only the tokens used by the Android app.
        "requested_token_type": ["bearer", "mac_dms", "website_cookies"],
        "cookies": {
            "website_cookies": [],
            "domain": format!("www.{amazon_domain}")
        },
        "user_context_map": { "frc": frc },
        "registration_data": {
            "domain": "DeviceLegacy",
            "app_name": ANDROID_APP_NAME,
            "app_version": app.app_version,
            "device_serial": device_serial,
            "device_type": device_type,
            "device_name":
                "%FIRST_NAME%%FIRST_NAME_POSSESSIVE_STRING%%DUPE_STRATEGY_1ST%Audible for Android",
            "os_version": handset.os_version,
            "software_version": app.software_version,
            "device_model": handset.model
        },
        "device_metadata": {
            "device_os_family": "android",
            "device_type": device_type,
            "device_serial": device_serial,
            "manufacturer": handset.manufacturer,
            "model": handset.model,
            "os_version": handset.os_version_number,
            "product": handset.product
        },
        "auth_data": auth.auth_data(device_serial, RegistrationFamily::Android),
        "requested_extensions": ["device_info", "customer_info"]
    }))
}

/// Parse the credentials common to both registration flows, for a device registered as
/// `profile`.
///
/// Amazon may omit website cookies and customer display fields and can return
/// token lifetimes as numbers or strings. Keep the stable bridge representation
/// even when these details vary. See audible-rs `auth/login::build_authenticator`.
pub(crate) fn parse_registration_response(
    response_text: &str,
    device_serial: &str,
    profile: &RegistrationProfile,
) -> Result<RegistrationResponse> {
    use serde_json::Value;

    // Only name fields from our schema. Serde errors and raw server responses
    // can include customer data, tokens and keys.
    fn invalid(field: &'static str) -> LibationError {
        LibationError::InvalidApiResponse {
            message: format!("Missing or invalid registration field {field}"),
            response_body: None,
        }
    }

    fn required(value: &Value, field: &'static str) -> Result<String> {
        value[field]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| invalid(field))
    }

    let envelope: Value = serde_json::from_str(response_text).map_err(|_| invalid("response"))?;
    let success = envelope
        .pointer("/response/success")
        .ok_or_else(|| invalid("response.success"))?;
    let tokens = &success["tokens"];
    let bearer = &tokens["bearer"];
    let mac_dms = &tokens["mac_dms"];
    let extensions = &success["extensions"];
    let device = &extensions["device_info"];
    let customer = &extensions["customer_info"];

    let device_type = required(device, "device_type")?;
    let serial = match &device["device_serial_number"] {
        Value::Null => device_serial,
        Value::String(s) if s.is_empty() => device_serial,
        Value::String(s) => s,
        _ => return Err(invalid("device_serial_number")),
    };
    if device_type != profile.family().device_type() || serial != device_serial {
        return Err(LibationError::AuthenticationFailed {
            message: "The registration belongs to another device".to_string(),
            account_id: None,
        });
    }

    let expires_in = token_lifetime(&bearer["expires_in"]).ok_or_else(|| invalid("expires_in"))?;

    Ok(RegistrationResponse {
        bearer: BearerTokenInfo {
            access_token: required(bearer, "access_token")?,
            refresh_token: required(bearer, "refresh_token")?,
            expires_in: expires_in.to_string(),
        },
        mac_dms: MacDmsTokenInfo {
            device_private_key: required(mac_dms, "device_private_key")?,
            adp_token: required(mac_dms, "adp_token")?,
        },
        website_cookies: tokens["website_cookies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(registration_cookie)
            .collect(),
        // Preserve the legacy field for stored accounts and bridge consumers.
        store_authentication_cookie: StoreAuthCookie {
            cookie: tokens["store_authentication_cookie"]["cookie"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        },
        device_info: DeviceInfo {
            device_type,
            device_serial_number: serial.to_owned(),
            device_name: device["device_name"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        },
        customer_info: CustomerInfo {
            user_id: required(customer, "user_id")?,
            account_pool: customer["account_pool"]
                .as_str()
                .unwrap_or("Amazon")
                .to_owned(),
            home_region: customer["home_region"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            name: customer["name"].as_str().unwrap_or_default().to_owned(),
            given_name: customer["given_name"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        },
        registration: profile.clone(),
    })
}

/// Only the name and value are needed to persist a website cookie. Optional
/// attributes can be omitted or sent as JSON booleans or numbers.
fn registration_cookie(cookie: &serde_json::Value) -> Option<Cookie> {
    use serde_json::Value;

    let attribute = |name: &str| match &cookie[name] {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    Some(Cookie {
        name: cookie["Name"]
            .as_str()
            .filter(|name| !name.is_empty())?
            .to_owned(),
        value: cookie["Value"].as_str()?.to_owned(),
        domain: attribute("Domain"),
        path: attribute("Path"),
        expires: attribute("Expires"),
        secure: attribute("Secure"),
        http_only: attribute("HttpOnly"),
    })
}

/// Refresh access token using refresh token
///
/// Access tokens expire after a certain time. This function uses the
/// refresh token to obtain a new access token without requiring the
/// user to log in again.
///
/// This is the bare network call: it does not take the per-account refresh lock. Code
/// that refreshes a stored account should go through [`ensure_valid_token`] (or the
/// client's 401 path), which are single-flight per account.
///
/// # Reference
/// AudibleApi `Authorization/Authorize.cs` (`RefreshAccessTokenAsync`) exchanges
/// a refresh token for an access token using the registered app's name and version.
/// The serial says which app; code that holds the account's [`Identity`] uses its stored
/// profile instead.
///
/// # Arguments
/// * `locale` - The Audible market/region
/// * `refresh_token` - The refresh token from original authentication
/// * `device_serial` - Device serial number
///
/// # Returns
/// TokenResponse with new access_token (refresh_token may be same or new)
///
/// # Errors
/// - `AuthenticationFailed` only when Amazon refuses the refresh token (4xx): the user
///   has to sign in again.
/// - `ApiRequestFailed` (429/5xx) or `NetworkError` when the token endpoint is
///   unreachable or overloaded: transient, says nothing about the credential.
/// - `HtmlResponse` when a web page comes back instead of JSON (VPN, proxy, captcha).
pub async fn refresh_access_token(
    locale: &Locale,
    refresh_token: &str,
    device_serial: &str,
) -> Result<TokenResponse> {
    let profile = registration_profiles::for_serial_only(device_serial);
    refresh_access_token_as(locale, refresh_token, device_serial, &profile).await
}

async fn refresh_access_token_as(
    locale: &Locale,
    refresh_token: &str,
    device_serial: &str,
    profile: &RegistrationProfile,
) -> Result<TokenResponse> {
    if refresh_token.trim().is_empty() {
        return Err(LibationError::AuthenticationFailed {
            message: "No refresh token is stored for this account. Sign in again.".to_string(),
            account_id: None,
        });
    }

    let token_url = token_refresh_url(locale, device_serial)?;
    let auth_domain = locale.amazon_domain()?;

    let (app_name, app_version) = profile.app();
    let form_data = [
        ("app_name", app_name),
        ("app_version", app_version),
        ("source_token", refresh_token),
        ("source_token_type", "refresh_token"),
        ("requested_token_type", "access_token"),
    ];

    // A bounded wait: `Client::new()` has no timeout, so a stalled token endpoint used to
    // hold the per-account refresh lock (and everything queued behind it) indefinitely.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(TOKEN_REFRESH_TIMEOUT_SECS))
        .build()
        .map_err(|e| LibationError::InternalError(format!("HTTP client: {e}")))?;
    let response = client
        .post(&token_url)
        // AudibleApi Authorize.cs:137 names the identity domain the token belongs to:
        // the registration host, which is the host this request goes to.
        .header(
            "x-amzn-identity-auth-domain",
            format!("api.{auth_domain}"),
        )
        .form(&form_data)
        .send()
        .await
        .map_err(|e| LibationError::NetworkError {
            message: format!("Token refresh request failed: {}", e),
            is_transient: true,
        })?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| LibationError::NetworkError {
            message: format!("Token refresh response could not be read: {}", e),
            is_transient: true,
        })?;

    // A captcha or proxy page is neither a refusal of the credential nor a parse bug.
    if let Some(page) = crate::api::client::html_page_error(&body, status.as_u16(), "/auth/token")
    {
        return Err(page);
    }

    if !status.is_success() {
        // The token endpoint can echo its input, including the refresh token.
        let message = format!("Token refresh failed (status {status})");
        // An overloaded or failing token endpoint says nothing about the refresh token;
        // only a 4xx means the stored credential itself was refused (expired, revoked,
        // device deregistered). Keeping them apart stops a transient outage from being
        // reported as "sign in again" (see `LibationError::error_code`).
        if status.as_u16() == 429 || status.is_server_error() {
            return Err(LibationError::ApiRequestFailed {
                message,
                status_code: Some(status.as_u16()),
                endpoint: Some("/auth/token".to_string()),
            });
        }
        return Err(LibationError::AuthenticationFailed {
            message,
            account_id: None,
        });
    }

    let token_response: TokenResponse =
        serde_json::from_str(&body).map_err(|e| LibationError::InvalidApiResponse {
            message: format!(
                "Invalid token refresh response at line {}, column {}",
                e.line(),
                e.column()
            ),
            response_body: None,
        })?;

    if token_response.access_token.trim().is_empty() {
        return Err(LibationError::InvalidApiResponse {
            message: "Token refresh returned an empty access token".to_string(),
            response_body: None,
        });
    }

    Ok(token_response)
}

/// How long one `/auth/token` request may take.
const TOKEN_REFRESH_TIMEOUT_SECS: u64 = 30;

/// `https://api.amazon.{tld}/auth/token` for this marketplace.
fn token_refresh_url(locale: &Locale, device_serial: &str) -> Result<String> {
    #[cfg(test)]
    if let Some(url) = test_token_url::get(device_serial) {
        return Ok(url);
    }
    let _ = device_serial;
    Ok(format!("https://api.{}/auth/token", locale.amazon_domain()?))
}

/// Tests point one device serial's token refreshes at a local server. Keyed by serial so
/// tests running in parallel can't see each other's override.
#[cfg(test)]
pub(crate) mod test_token_url {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    fn map() -> &'static Mutex<HashMap<String, String>> {
        static MAP: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
        MAP.get_or_init(Default::default)
    }

    pub(crate) fn set(device_serial: &str, url: &str) {
        map()
            .lock()
            .unwrap()
            .insert(device_serial.to_string(), url.to_string());
    }

    pub(crate) fn get(device_serial: &str) -> Option<String> {
        map().lock().unwrap().get(device_serial).cloned()
    }
}

// ============================================================================
// Single-flight token refresh
// ============================================================================
//
// Port of AudibleApi a17c263 (`IdentityMaintainer._refreshLock`): concurrent refreshes of
// one account must not each hit `/auth/token`. A library sync, an auto-download and the
// UI can all find the same token expiring at once; Amazon then sees a burst of refreshes
// for one device, and every caller but the last saves a token that is already replaced.

/// Tokens a refresh in this process produced, so that callers which queued behind it for
/// the same device registration adopt them instead of asking Amazon again.
#[derive(Clone)]
struct RefreshedTokens {
    /// The refresh token the request was made with.
    source_refresh_token: String,
    device_serial: String,
    access_token: AccessToken,
    refresh_token: String,
    refreshed_at: DateTime<Utc>,
}

/// What a refresh is single-flight over: the device registration (its serial), which is
/// what Amazon sees refreshing and the one thing every caller has. The bridges'
/// `refreshAccessToken` (TokenRefreshWorker, LibrarySyncWorker, the app's
/// `refreshAccountToken`) pass only locale, refresh token and serial, so keying by
/// account id would leave them outside the flight. A legacy identity without a serial
/// falls back to its account id.
fn flight_key(account_id: Option<&str>, device_serial: &str) -> Option<String> {
    if !device_serial.trim().is_empty() {
        return Some(format!("device:{device_serial}"));
    }
    account_id.map(|id| format!("account:{id}"))
}

fn refresh_lock(key: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<
        std::sync::Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    > = std::sync::OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.entry(key.to_string()).or_default().clone()
}

fn recent_refreshes() -> std::sync::MutexGuard<'static, HashMap<String, RefreshedTokens>> {
    static RECENT: std::sync::OnceLock<std::sync::Mutex<HashMap<String, RefreshedTokens>>> =
        std::sync::OnceLock::new();
    RECENT
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The tokens being refreshed: what a caller holds, updated in place.
struct HeldTokens<'a> {
    access_token: &'a mut AccessToken,
    refresh_token: &'a mut String,
}

/// Take the tokens another caller refreshed under this key, if they belong to the same
/// device and refresh-token lineage (a re-sign-in in between makes them someone else's)
/// and are newer than ours.
fn adopt_recent_refresh(key: &str, device_serial: &str, held: &mut HeldTokens<'_>) {
    let recent = recent_refreshes();
    let Some(entry) = recent.get(key) else {
        return;
    };
    let same_lineage = entry.device_serial == device_serial
        && (*held.refresh_token == entry.source_refresh_token
            || *held.refresh_token == entry.refresh_token);
    if same_lineage && entry.access_token.expires_at > held.access_token.expires_at {
        *held.access_token = entry.access_token.clone();
        *held.refresh_token = entry.refresh_token.clone();
    }
}

/// When this process minted `access_token` for the account's device, if it did.
pub(crate) fn refreshed_at(
    account_id: &str,
    device_serial: &str,
    access_token: &str,
) -> Option<DateTime<Utc>> {
    let key = flight_key(Some(account_id), device_serial)?;
    recent_refreshes()
        .get(&key)
        .filter(|entry| entry.access_token.token == access_token)
        .map(|entry| entry.refreshed_at)
}

/// Refresh `identity`'s access token at most once across concurrent callers for the same
/// device registration (see [`flight_key`]).
///
/// Takes a process-wide lock for the registration, adopts whatever a caller ahead of us
/// obtained, then asks `needs_refresh` again: only if it still says yes does this call
/// `/auth/token`. Errors keep [`refresh_access_token`]'s classification (429/5xx/network
/// stay transient, only a refusal is `AuthenticationFailed`), with the account id filled
/// in. Nothing is deregistered on failure (a17c263: that destroyed credentials over a
/// transient error).
///
/// Persisting the new tokens is the caller's job.
pub(crate) async fn refresh_identity_single_flight(
    account_id: &str,
    identity: &mut Identity,
    needs_refresh: impl Fn(&AccessToken) -> bool,
) -> Result<()> {
    let profile = identity.registration_profile();
    let Identity {
        access_token,
        refresh_token,
        device_serial_number,
        locale,
        ..
    } = identity;
    refresh_single_flight(
        Some(account_id),
        locale,
        device_serial_number,
        &profile,
        HeldTokens {
            access_token,
            refresh_token,
        },
        needs_refresh,
    )
    .await
}

async fn refresh_single_flight(
    account_id: Option<&str>,
    locale: &Locale,
    device_serial: &str,
    profile: &RegistrationProfile,
    mut held: HeldTokens<'_>,
    needs_refresh: impl Fn(&AccessToken) -> bool,
) -> Result<()> {
    let key = flight_key(account_id, device_serial);
    let lock = key.as_deref().map(refresh_lock);
    let _guard = match &lock {
        Some(lock) => Some(lock.lock().await),
        None => None,
    };

    if let Some(key) = key.as_deref() {
        adopt_recent_refresh(key, device_serial, &mut held);
    }
    if !needs_refresh(held.access_token) {
        return Ok(());
    }

    let source_refresh_token = held.refresh_token.clone();
    let response = refresh_access_token_as(locale, held.refresh_token, device_serial, profile)
        .await
        .map_err(|error| match (error, account_id) {
            (
                LibationError::AuthenticationFailed {
                    message,
                    account_id: None,
                },
                Some(id),
            ) => LibationError::AuthenticationFailed {
                message,
                account_id: Some(id.to_string()),
            },
            (other, _) => other,
        })?;

    let now = Utc::now();
    *held.access_token = AccessToken {
        token: response.access_token,
        expires_at: now + chrono::Duration::seconds(response.expires_in),
    };
    if let Some(new_refresh_token) = response.refresh_token.filter(|t| !t.is_empty()) {
        *held.refresh_token = new_refresh_token;
    }

    if let Some(key) = key {
        recent_refreshes().insert(
            key,
            RefreshedTokens {
                source_refresh_token,
                device_serial: device_serial.to_string(),
                access_token: held.access_token.clone(),
                refresh_token: held.refresh_token.clone(),
                refreshed_at: now,
            },
        );
    }
    Ok(())
}

/// A token another caller refreshed is handed out instead of a new one only while it
/// has at least this long left (the token workers refresh at 30 minutes left).
const SHARED_TOKEN_MIN_REMAINING_MINUTES: i64 = 30;

/// Token refresh for callers that hold only the refresh credentials: the bridges'
/// `refreshAccessToken` and `rust_refresh_access_token`. For a stored account, use
/// [`ensure_valid_token`] so the refresh uses its exact registration profile.
///
/// Single-flight with every other refresh of the same device registration (sync, the
/// client's 401 path, [`ensure_valid_token`]): if one of them minted a token for this
/// refresh token that still has [`SHARED_TOKEN_MIN_REMAINING_MINUTES`] to run, that token
/// is returned and `/auth/token` is not called; otherwise this call refreshes and records
/// its result for the others. The caller gets the newest token this process holds, so
/// saving it can't put an older token over a row a concurrent refresh just patched.
///
/// `expires_in` counts from now (a shared token is part-used); `refresh_token` is always
/// set: the new one if Amazon rotated it, otherwise the one passed in.
pub async fn refresh_access_token_shared(
    locale: &Locale,
    refresh_token: &str,
    device_serial: &str,
) -> Result<TokenResponse> {
    let profile = registration_profiles::for_serial_only(device_serial);
    refresh_access_token_shared_as(locale, refresh_token, device_serial, &profile).await
}

/// Refresh from the credentials the Android and iOS bridges hold. The device type
/// identifies older registrations, including the two families that shared a serial
/// format. Only callers of the original three-argument API have just the serial.
#[cfg(any(target_os = "android", target_os = "ios", test))]
pub(crate) async fn refresh_account_token(params_json: &str) -> Result<TokenResponse> {
    #[derive(Deserialize)]
    struct Params {
        locale_code: String,
        refresh_token: String,
        device_serial: String,
        device_type: Option<String>,
        registration: Option<serde_json::Value>,
    }

    let params: Params = serde_json::from_str(params_json)?;
    let locale = Locale::from_country_code(&params.locale_code).ok_or_else(|| {
        LibationError::InvalidInput(format!("Invalid locale: {}", params.locale_code))
    })?;
    let Some(device_type) = params.device_type else {
        return refresh_access_token_shared(&locale, &params.refresh_token, &params.device_serial)
            .await;
    };
    let profile = registration_profiles::for_account(
        &device_type,
        &params.device_serial,
        params.registration.as_ref(),
    );
    refresh_access_token_shared_as(
        &locale,
        &params.refresh_token,
        &params.device_serial,
        &profile,
    )
    .await
}

async fn refresh_access_token_shared_as(
    locale: &Locale,
    refresh_token: &str,
    device_serial: &str,
    profile: &RegistrationProfile,
) -> Result<TokenResponse> {
    let mut access_token = AccessToken {
        token: String::new(),
        expires_at: DateTime::<Utc>::MIN_UTC,
    };
    let mut current_refresh_token = refresh_token.to_string();
    let min_remaining = chrono::Duration::minutes(SHARED_TOKEN_MIN_REMAINING_MINUTES);
    refresh_single_flight(
        None,
        locale,
        device_serial,
        profile,
        HeldTokens {
            access_token: &mut access_token,
            refresh_token: &mut current_refresh_token,
        },
        |held| held.expires_at <= Utc::now() + min_remaining,
    )
    .await?;

    Ok(TokenResponse {
        expires_in: (access_token.expires_at - Utc::now()).num_seconds().max(0),
        access_token: access_token.token,
        refresh_token: Some(current_refresh_token),
        token_type: "bearer".to_string(),
    })
}

/// Write refreshed tokens into the stored account row, changing nothing else.
///
/// Read-modify-write of the stored row rather than saving the caller's JSON: the
/// caller's copy may be older than the row (decrypt key, name), and a row from a later
/// sign-in (another device serial) must not get this device's tokens. With no stored row,
/// `fallback_json` is saved, as before.
pub(crate) async fn persist_refreshed_tokens(
    pool: &SqlitePool,
    account_id: &str,
    identity: &Identity,
    fallback_json: &str,
) -> Result<()> {
    use crate::storage::accounts::{get_account, save_account};

    let (row_id, json) = match get_account(pool, account_id).await? {
        Some(stored) => {
            let mut stored: serde_json::Value = serde_json::from_str(&stored)?;
            let stored_serial = stored["identity"]["device_serial_number"].as_str();
            if stored_serial != Some(identity.device_serial_number.as_str()) {
                eprintln!(
                    "Not saving refreshed tokens for '{}': the stored account was signed in again on another device",
                    crate::text::mask_account_id(account_id)
                );
                return Ok(());
            }
            patch_identity_tokens(&mut stored, identity)?;
            // The row's own spelling of the id (lookups ignore case; a save keeps the
            // stored spelling either way, this just names the row we read).
            let row_id = stored["account_id"].as_str().unwrap_or(account_id).to_string();
            (row_id, stored.to_string())
        }
        None => (account_id.to_string(), fallback_json.to_string()),
    };
    match save_account(pool, &row_id, &json).await {
        // No row to write the tokens to, and adding one would scan a store another
        // account of this login already scans. The refresh itself succeeded; the tokens
        // live on in the caller's account.
        Err(e @ LibationError::MarketplaceClaimed { .. }) => {
            log::warn!("Refreshed tokens for '{}' not saved: {e}", crate::text::mask_account_id(account_id));
            Ok(())
        }
        result => result,
    }
}

/// Set `identity.access_token` and `identity.refresh_token` inside an account JSON value,
/// leaving every other field (including ones `Account` doesn't model) as it was.
fn patch_identity_tokens(account: &mut serde_json::Value, identity: &Identity) -> Result<()> {
    let target = account
        .get_mut("identity")
        .and_then(|i| i.as_object_mut())
        .ok_or_else(|| LibationError::InvalidState("Account JSON has no identity".to_string()))?;
    target.insert(
        "access_token".to_string(),
        serde_json::to_value(&identity.access_token)?,
    );
    target.insert(
        "refresh_token".to_string(),
        serde_json::Value::String(identity.refresh_token.clone()),
    );
    Ok(())
}

/// Ensure access token is valid, refreshing if expired or expiring soon
///
/// This is a just-in-time token refresh function that should be called before
/// making any Audible API requests. It checks if the access token is expired
/// or expiring within the threshold, and automatically refreshes it if needed.
///
/// Single-flight per account: concurrent calls for one account make one `/auth/token`
/// request between them; the others adopt its result.
///
/// # Arguments
/// * `pool` - Database connection pool for saving updated tokens
/// * `account_json` - Complete account JSON string
/// * `refresh_threshold_minutes` - Minutes before expiry to trigger refresh (default: 30)
///
/// # Returns
/// Account JSON string (either original or with updated tokens). Fields `Account` does
/// not model (`provider`, top-level `locale`) are kept.
///
/// # Errors
/// Returns error if:
/// - Account JSON is invalid
/// - Token is expired and refresh fails (`auth_expired` only if Amazon refused the
///   refresh token; an unreachable or overloaded token endpoint stays `network`)
/// - Database update fails
///
/// # Example
/// ```rust,no_run
/// # use rust_core::api::auth::ensure_valid_token;
/// # use sqlx::SqlitePool;
/// # async fn example(pool: &SqlitePool, account_json: &str) -> rust_core::error::Result<()> {
/// // Before making API calls, ensure token is valid
/// let account_json = ensure_valid_token(pool, account_json, 30).await?;
///
/// // Now safe to use account_json for API calls
/// # Ok(())
/// # }
/// ```
pub async fn ensure_valid_token(
    pool: &SqlitePool,
    account_json: &str,
    refresh_threshold_minutes: i64,
) -> Result<String> {
    ensure_valid_token_within(
        pool,
        account_json,
        chrono::Duration::minutes(refresh_threshold_minutes),
    )
    .await
}

/// The stored account `account_id`, with an access token good for at least
/// `min_seconds_left` more seconds.
///
/// Reads the row (the id matches regardless of case), refreshes through the single-flight
/// path only if needed, saves by patching just the row's tokens (never a whole-JSON
/// overwrite), and returns the row as it is stored afterwards. This is what the bridges'
/// `ensureValidToken` calls; callers no longer refresh and save themselves.
///
/// # Errors
/// - `AccountNotFound` when there is no such account;
/// - `InvalidInput` for an account of another provider (only Audible tokens refresh);
/// - `AuthenticationFailed` (`auth_expired`) when Amazon refuses the refresh token;
///   an unreachable or overloaded token endpoint stays `network`.
pub async fn ensure_stored_account_token(
    pool: &SqlitePool,
    account_id: &str,
    min_seconds_left: i64,
) -> Result<String> {
    use crate::storage::accounts::get_account;

    let stored = get_account(pool, account_id)
        .await?
        .ok_or_else(|| LibationError::AccountNotFound(crate::text::mask_account_id(account_id)))?;
    let value: serde_json::Value = serde_json::from_str(&stored)?;
    let provider = value["provider"].as_str().unwrap_or("audible");
    if provider != "audible" {
        return Err(LibationError::InvalidInput(format!(
            "Account '{}' is a {provider} account; only Audible tokens are refreshed here",
            crate::text::mask_account_id(account_id)
        )));
    }

    ensure_valid_token_within(
        pool,
        &stored,
        chrono::Duration::seconds(min_seconds_left.max(0)),
    )
    .await?;

    // Whatever is stored now: the refresh's tokens, or a newer sign-in's that the
    // refresh correctly left alone.
    let row_id = value["account_id"].as_str().unwrap_or(account_id);
    get_account(pool, row_id)
        .await?
        .ok_or_else(|| LibationError::AccountNotFound(crate::text::mask_account_id(account_id)))
}

async fn ensure_valid_token_within(
    pool: &SqlitePool,
    account_json: &str,
    threshold: chrono::Duration,
) -> Result<String> {
    let mut account_value: serde_json::Value = serde_json::from_str(account_json)
        .map_err(|e| LibationError::InvalidInput(format!("Invalid account JSON: {}", e)))?;
    let account: Account = serde_json::from_value(account_value.clone())
        .map_err(|e| LibationError::InvalidInput(format!("Invalid account JSON: {}", e)))?;

    let mut identity = account.identity.ok_or_else(|| {
        LibationError::InvalidState(
            "Account has no identity - cannot check token expiry".to_string(),
        )
    })?;

    let expiring = |token: &AccessToken| Utc::now() >= token.expires_at - threshold;

    if !expiring(&identity.access_token) {
        eprintln!(
            "✓ Access token for account '{}' is still valid (expires in {} minutes)",
            crate::text::mask_account_id(&account.account_id),
            (identity.access_token.expires_at - Utc::now()).num_minutes()
        );
        return Ok(account_json.to_string());
    }

    eprintln!(
        "🔄 Access token for account '{}' is expiring soon (expires: {}). Refreshing...",
        crate::text::mask_account_id(&account.account_id),
        identity.access_token.expires_at.to_rfc3339(),
    );

    refresh_identity_single_flight(&account.account_id, &mut identity, expiring).await?;

    patch_identity_tokens(&mut account_value, &identity)?;
    let updated_json = serde_json::to_string(&account_value).map_err(|e| {
        LibationError::InvalidState(format!("Failed to serialize account: {}", e))
    })?;

    persist_refreshed_tokens(pool, &account.account_id, &identity, &updated_json).await?;

    eprintln!(
        "✅ Access token refreshed for account '{}'. New expiry: {}",
        crate::text::mask_account_id(&account.account_id),
        identity.access_token.expires_at.to_rfc3339()
    );

    Ok(updated_json)
}

/// Register a new device with Audible
///
/// Device registration generates a private key and registers the device
/// with Audible's API. This is required before making authenticated API calls.
///
/// # Arguments
/// * `locale` - The Audible market to register with
/// * `device_name` - User-friendly name for this device
/// * `access_token` - Valid OAuth access token
///
/// # Returns
/// DeviceRegistration with serial number, type, and private key
///
/// # Errors
/// Returns error if device registration fails
///
/// # Note
/// This generates an RSA-2048 private key which is used for request signing.
/// The private key must be securely stored and never logged.
pub async fn register_device(
    locale: &Locale,
    device_name: String,
    access_token: &str,
) -> Result<DeviceRegistration> {
    // Generate RSA-2048 private key
    let mut rng = rand::thread_rng();
    let private_key = RsaPrivateKey::new(&mut rng, 2048)
        .map_err(|e| LibationError::InternalError(format!("Failed to generate RSA key: {}", e)))?;

    // Convert private key to PEM format
    let private_key_pem = private_key
        .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
        .map_err(|e| {
            LibationError::InternalError(format!("Failed to encode private key: {}", e))
        })?;

    let device_serial = generate_device_serial();

    // In a full implementation, this would POST to the device registration endpoint
    // For now, return the generated device info
    // TODO: Implement actual device registration API call

    Ok(DeviceRegistration {
        device_name,
        device_type: registration_profiles::for_sign_in(&device_serial)?
            .family()
            .device_type()
            .to_string(),
        device_serial_number: device_serial,
    })
}

/// Retrieve activation bytes for DRM decryption
///
/// Activation bytes are required to decrypt AAX audiobook files.
/// This makes an ADP-signed request to the Audible *login* host (not the API host).
///
/// # Reference
/// AudibleApi/Api.Activation.cs (GetActivationBytesAsync). Since 09af399 the host is
/// always `https://www.audible.com`, whatever the account's marketplace (Libation#1468):
/// the localized hosts don't answer this request correctly. `player_manuf` stays
/// `Audible,iPhone` because we register as the iPhone app (upstream moved to Android with
/// its Android registration in 99f00d3).
///
/// # Arguments
/// * `_locale` - Unused since 09af399; kept so callers don't change
/// * `adp_token` / `device_private_key` - from the identity, to sign the request
///
/// # Returns
/// Activation bytes as 4-byte hex string (e.g., "1a2b3c4d")
///
/// # Errors
/// Returns error if API call fails or activation bytes not found
pub async fn get_activation_bytes(
    _locale: &Locale,
    adp_token: &str,
    device_private_key: &str,
) -> Result<String> {
    let api_url = format!("{}{}", activation_host(), ACTIVATION_PATH);

    // Signed, not bearer: this endpoint rejects the access token outright.
    // Reference: AudibleApi/Api.Activation.cs:21 (AdHocAuthenticatedGetAsync).
    let signature = crate::api::signing::sign_request(
        "GET",
        ACTIVATION_PATH,
        "",
        adp_token,
        device_private_key,
        chrono::Utc::now(),
    )?;

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(TOKEN_REFRESH_TIMEOUT_SECS))
        .build()
        .map_err(|e| LibationError::InternalError(format!("HTTP client: {e}")))?;
    let mut request = client.get(&api_url);
    for (name, value) in signature.headers() {
        request = request.header(name, value);
    }
    let response = request
        .send()
        .await
        .map_err(|e| LibationError::NetworkError {
            message: format!("Activation bytes request failed: {}", e),
            is_transient: true,
        })?;

    let status = response.status().as_u16();
    if !response.status().is_success() {
        let error_body = response.text().await.unwrap_or_default();
        if let Some(page) = crate::api::client::html_page_error(&error_body, status, "/license/token") {
            return Err(page);
        }
        let snippet: String = error_body.chars().take(300).collect();
        return Err(LibationError::ApiRequestFailed {
            message: format!(
                "Failed to retrieve activation bytes (status {}): {}",
                status, snippet
            ),
            status_code: Some(status),
            endpoint: Some("/license/token".to_string()),
        });
    }

    // Response is a binary blob (activation blob)
    let device_license = response
        .bytes()
        .await
        .map_err(|e| LibationError::NetworkError {
            message: format!("Failed to read activation blob: {}", e),
            is_transient: true,
        })?;

    activation_bytes_from_blob(&device_license, status)
}

/// The activation request, signed as-is (path plus query).
const ACTIVATION_PATH: &str =
    "/license/token?action=register&player_manuf=Audible,iPhone&player_model=iPhone";

/// Size of the activation blob at the end of the device licence.
const ACTIVATION_BLOB_SZ: usize = 0x238;

/// Always the US login host: see [`get_activation_bytes`].
fn activation_host() -> &'static str {
    "https://www.audible.com"
}

/// Pull the activation bytes out of a device licence.
///
/// The bytes are the first four (little-endian) of the trailing activation blob. A body
/// shorter than the blob is an error that says what came back (status and length, as
/// upstream 99f00d3 logs), and a web page is reported as one: an HTML page is longer than
/// the blob and would otherwise yield four bytes of markup as "activation bytes".
fn activation_bytes_from_blob(device_license: &[u8], status: u16) -> Result<String> {
    if let Ok(text) = std::str::from_utf8(device_license) {
        if let Some(page) = crate::api::client::html_page_error(text, status, "/license/token") {
            return Err(page);
        }
    }

    if device_license.len() < ACTIVATION_BLOB_SZ {
        return Err(LibationError::InvalidApiResponse {
            message: format!(
                "Unexpected activation response: HTTP {} with {} bytes (expected at least {})",
                status,
                device_license.len(),
                ACTIVATION_BLOB_SZ
            ),
            response_body: None,
        });
    }

    let offset = device_license.len() - ACTIVATION_BLOB_SZ;
    let act_bytes = u32::from_le_bytes([
        device_license[offset],
        device_license[offset + 1],
        device_license[offset + 2],
        device_license[offset + 3],
    ]);

    // Return as 8-character lowercase hex string
    Ok(format!("{:08x}", act_bytes))
}

/// Deregister this account's device registration (the one its access token belongs to)
/// from the Amazon account, so it stops counting as a registered device.
///
/// `POST https://api.amazon.{tld}/auth/deregister` with the access token as bearer, the
/// identity's cookies, and `x-amzn-identity-auth-domain` naming the registration host.
/// Port of AudibleApi `Authorize.DeregisterAsync` / `buildDeregisterRequest`
/// (`Authorization/Authorize.cs:91-95`), with one deliberate difference: the body sends
/// `deregister_all_existing_accounts: false`. Upstream sends `true`, which signs out
/// **every** device on the Amazon account (the user's phones and Kindles included);
/// LibriSync only ever means to drop its own registration.
///
/// **Best-effort, and unverified live:** the request shape follows the reference, but
/// this endpoint has not been exercised against Amazon with `false` yet (2026-12-11).
/// The previous implementation (`DELETE https://api.audible.{tld}/1.0/devices/{serial}`)
/// was used by no reference client. Sign-out must not depend on it: a failure here
/// leaves the registration on the Amazon account, nothing worse.
///
/// It sends the access token exactly as stored and never refreshes it, so an expired
/// token is simply refused. A caller that wants it to succeed should refresh the token
/// first (`ensure_stored_account_token` / `ensure_valid_token`).
///
/// # Errors
/// `AuthenticationFailed` without an identity; `InvalidInput` for an unknown
/// marketplace; `NetworkError` when Amazon can't be reached; `ApiRequestFailed` when it
/// answers anything but 200 (the reference treats only 200 as success).
pub async fn deregister_device(account: &Account) -> Result<()> {
    let locale = &account
        .identity
        .as_ref()
        .ok_or_else(|| LibationError::AuthenticationFailed {
            message: "No identity tokens for deregistration".to_string(),
            account_id: Some(account.account_id.clone()),
        })?
        .locale;
    let base = format!("https://api.{}", locale.amazon_domain()?);
    deregister_device_at(&base, account).await
}

/// [`deregister_device`] against `api_base` (tests point it at a local server).
async fn deregister_device_at(api_base: &str, account: &Account) -> Result<()> {
    let identity =
        account
            .identity
            .as_ref()
            .ok_or_else(|| LibationError::AuthenticationFailed {
                message: "No identity tokens for deregistration".to_string(),
                account_id: Some(account.account_id.clone()),
            })?;
    let auth_domain = format!("api.{}", identity.locale.amazon_domain()?);

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(TOKEN_REFRESH_TIMEOUT_SECS))
        .build()
        .map_err(|e| LibationError::InternalError(format!("HTTP client: {e}")))?;
    let mut request = client
        .post(format!("{api_base}/auth/deregister"))
        .header("Accept", "application/json")
        .header("Accept-Charset", "utf-8")
        .header("Accept-Language", "en_US")
        .header("x-amzn-identity-auth-domain", &auth_domain)
        .header(
            "User-Agent",
            crate::client_profiles::current().audible_api_user_agent,
        )
        .header(
            "Authorization",
            format!("Bearer {}", identity.access_token.token),
        )
        .json(&serde_json::json!({ "deregister_all_existing_accounts": false }));
    if !identity.cookies.is_empty() {
        let mut cookies: Vec<_> = identity.cookies.iter().collect();
        cookies.sort();
        let header = cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        request = request.header("Cookie", header);
    }

    let response = request
        .send()
        .await
        .map_err(|e| LibationError::NetworkError {
            message: format!("Device deregistration request failed: {}", e.without_url()),
            is_transient: true,
        })?;

    let status = response.status();
    if status != reqwest::StatusCode::OK {
        let error_body = response.text().await.unwrap_or_default();
        return Err(LibationError::ApiRequestFailed {
            message: format!(
                "Device deregistration failed (HTTP {}): {}",
                status,
                error_body.chars().take(300).collect::<String>()
            ),
            status_code: Some(status.as_u16()),
            endpoint: Some("/auth/deregister".to_string()),
        });
    }

    Ok(())
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ========== Account Tests ==========

    #[test]
    fn test_account_creation() {
        let account = Account::new("test@example.com".to_string()).unwrap();
        assert_eq!(account.account_id, "test@example.com");
        assert_eq!(account.account_name, "test@example.com");
        assert!(account.library_scan);
        assert!(account.decrypt_key.is_empty());
        assert!(account.identity.is_none());
    }

    #[test]
    fn test_account_creation_trims_whitespace() {
        let account = Account::new("  test@example.com  ".to_string()).unwrap();
        assert_eq!(account.account_id, "test@example.com");
    }

    #[test]
    fn test_account_creation_empty_fails() {
        let result = Account::new("   ".to_string());
        assert!(result.is_err());
    }

    #[test]
    fn test_set_account_name() {
        let mut account = Account::new("test@example.com".to_string()).unwrap();
        account.set_account_name("My Account".to_string());
        assert_eq!(account.account_name, "My Account");
    }

    #[test]
    fn test_set_decrypt_key() {
        let mut account = Account::new("test@example.com".to_string()).unwrap();
        account.set_decrypt_key("1a2b3c4d".to_string());
        assert_eq!(account.decrypt_key, "1a2b3c4d");
    }

    #[test]
    fn test_masked_log_entry() {
        let account = Account::new("test@example.com".to_string()).unwrap();
        let masked = account.masked_log_entry();
        println!("Masked output: {}", masked);
        // The mask function shows first 2 and last 2 chars with asterisks in between
        // "test@example.com" (16 chars) -> "te" + 12 asterisks + "om"
        assert!(masked.contains("AccountId="));
        assert!(masked.contains("AccountName="));
        assert!(masked.contains("Locale=[empty]"));
    }

    #[test]
    fn test_needs_token_refresh_no_identity() {
        let account = Account::new("test@example.com".to_string()).unwrap();
        assert!(account.needs_token_refresh());
    }

    #[test]
    fn test_needs_token_refresh_expired() {
        let mut account = Account::new("test@example.com".to_string()).unwrap();
        let expired_token = AccessToken {
            token: "test_token".to_string(),
            expires_at: Utc::now() - chrono::Duration::hours(1),
        };
        let identity = Identity::new(
            expired_token,
            "refresh_token".to_string(),
            "private_key".to_string(),
            "adp_token".to_string(),
            Locale::us(),
        );
        account.set_identity(identity);
        assert!(account.needs_token_refresh());
    }

    // ========== Locale Tests ==========

    #[test]
    fn test_locale_us() {
        let locale = Locale::us();
        assert_eq!(locale.country_code, "us");
        assert_eq!(locale.domain, "audible.com");
        assert_eq!(locale.name, "United States");
        assert!(locale.with_username);
    }

    #[test]
    fn test_locale_from_country_code() {
        let locale = Locale::from_country_code("uk").unwrap();
        assert_eq!(locale.country_code, "uk");
        assert_eq!(locale.domain, "audible.co.uk");
    }

    #[test]
    fn a_marketplace_has_one_canonical_code_whatever_it_is_called() {
        for name in ["de", " DE ", "germany", "Germany"] {
            assert_eq!(Locale::canonical_code(name), Some("de"), "{name:?}");
        }
        assert_eq!(Locale::canonical_code("United Kingdom"), Some("uk"));
        assert_eq!(Locale::canonical_code("gb"), Some("uk"));
        assert_eq!(Locale::canonical_code("australia"), Some("au"));
        for unknown in ["", "xx", "narnia", "audible.de"] {
            assert_eq!(Locale::canonical_code(unknown), None, "{unknown:?}");
        }
        for locale in Locale::all() {
            assert_eq!(Locale::canonical_code(&locale.country_code), Some(locale.country_code.as_str()));
            assert_eq!(Locale::canonical_code(&locale.name), Some(locale.country_code.as_str()));
        }
    }

    #[test]
    fn scan_marketplaces_lead_with_home_and_drop_repeats_unknowns_and_home() {
        let mut account = Account::new("amzn1.account.X:us".into()).unwrap();
        account.identity = Some(Identity::new(
            AccessToken { token: "Atna|x".into(), expires_at: Utc::now() },
            String::new(),
            String::new(),
            String::new(),
            Locale::us(),
        ));
        account.additional_marketplaces =
            ["UK", "united kingdom", "us", "narnia", "germany"].map(String::from).to_vec();
        let codes: Vec<String> =
            account.scan_marketplaces().into_iter().map(|l| l.country_code).collect();
        assert_eq!(codes, ["us", "uk", "de"]);
        assert!(account.has_marketplace("US"));
        assert!(account.has_marketplace("Germany"));
        assert!(!account.has_marketplace("fr"));
        assert!(!account.has_marketplace("narnia"));
    }

    #[test]
    fn extra_marketplaces_are_left_out_of_the_json_when_there_are_none() {
        let account = Account::new("someone".into()).unwrap();
        let json = serde_json::to_value(&account).unwrap();
        assert!(json.get("additional_marketplaces").is_none(), "{json}");

        // Older stored accounts lack the key.
        let back: Account = serde_json::from_value(json).unwrap();
        assert!(back.additional_marketplaces.is_empty());

        let mut extra = account.clone();
        extra.additional_marketplaces = vec!["uk".into()];
        let json = serde_json::to_value(&extra).unwrap();
        assert_eq!(json["additional_marketplaces"], serde_json::json!(["uk"]));
    }

    #[test]
    fn test_locale_api_url() {
        let locale = Locale::us();
        assert_eq!(locale.api_url(), "https://api.audible.com");
    }

    #[test]
    fn test_all_locales_have_api_urls() {
        for locale in Locale::all() {
            let api_url = locale.api_url();
            assert!(api_url.starts_with("https://api."));
            assert!(api_url.contains(&locale.domain));
        }
    }

    // ========== Identity Tests ==========

    #[test]
    fn test_identity_is_expired() {
        let expired_token = AccessToken {
            token: "test".to_string(),
            expires_at: Utc::now() - chrono::Duration::hours(1),
        };
        let identity = Identity::new(
            expired_token,
            "refresh".to_string(),
            "key".to_string(),
            "adp".to_string(),
            Locale::us(),
        );
        assert!(identity.is_expired());
    }

    #[test]
    fn test_identity_not_expired() {
        let valid_token = AccessToken {
            token: "test".to_string(),
            expires_at: Utc::now() + chrono::Duration::hours(1),
        };
        let identity = Identity::new(
            valid_token,
            "refresh".to_string(),
            "key".to_string(),
            "adp".to_string(),
            Locale::us(),
        );
        assert!(!identity.is_expired());
    }

    // ========== PKCE Tests ==========

    #[test]
    fn test_pkce_challenge_generate() {
        let pkce = PkceChallenge::generate().unwrap();

        // Verify verifier is not empty
        assert!(!pkce.verifier.is_empty());

        // Verify challenge is not empty
        assert!(!pkce.challenge.is_empty());

        // Verify method is S256
        assert_eq!(pkce.method, "S256");

        // Verify verifier and challenge are different
        assert_ne!(pkce.verifier, pkce.challenge);

        // Verify challenge is base64-url encoded (no padding, url-safe chars)
        assert!(!pkce.challenge.contains('='));
        assert!(!pkce.challenge.contains('+'));
        assert!(!pkce.challenge.contains('/'));
    }

    #[test]
    fn test_pkce_challenge_is_deterministic() {
        // Same verifier should produce same challenge
        let pkce1 = PkceChallenge::generate().unwrap();

        // Manually verify the challenge matches SHA-256(verifier)
        let mut hasher = Sha256::new();
        hasher.update(pkce1.verifier.as_bytes());
        let expected_challenge = general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize());

        assert_eq!(pkce1.challenge, expected_challenge);
    }

    #[test]
    fn test_pkce_challenge_uniqueness() {
        // Each generation should produce unique values
        let pkce1 = PkceChallenge::generate().unwrap();
        let pkce2 = PkceChallenge::generate().unwrap();

        assert_ne!(pkce1.verifier, pkce2.verifier);
        assert_ne!(pkce1.challenge, pkce2.challenge);
    }

    #[test]
    fn a_serial_from_the_library_starts_a_sign_in_as_the_default_family() {
        let serial = generate_device_serial();
        let profile = registration_profiles::for_sign_in(&serial).unwrap();
        assert_eq!(profile.family(), RegistrationFamily::Iphone);
    }

    // ========== OAuth State Tests ==========

    #[test]
    fn test_oauth_state_generate() {
        let state = OAuthState::generate();

        // Verify state value is not empty
        assert!(!state.value.is_empty());

        // Verify it looks like a UUID (contains hyphens)
        assert!(state.value.contains('-'));
    }

    #[test]
    fn test_oauth_state_uniqueness() {
        let state1 = OAuthState::generate();
        let state2 = OAuthState::generate();

        assert_ne!(state1.value, state2.value);
    }

    // ========== OAuth Authorization URL Tests ==========

    const SERIAL: &str = "0123456789abcdefabcd";
    const IPHONE_SERIAL: &str = "abcdefghijABCDEFGHIJ0123456789abcdefghij";

    #[test]
    fn new_registrations_refuse_legacy_or_malformed_serials() {
        let locale = Locale::us();
        let pkce = PkceChallenge::generate().unwrap();
        let state = OAuthState::generate();
        for serial in ["", "0123456789abcdefabcg", &"A".repeat(32), &"f".repeat(39)] {
            assert!(generate_authorization_url(&locale, serial, &pkce, &state).is_err());
            assert!(crate::api::signin_cookies::build(&locale, serial, &DeviceProfile::default())
                .is_err());
        }
    }

    /// Exactly what v0.0.39 opens for this serial and challenge.
    #[test]
    fn iphone_sign_in_url_is_the_released_one() {
        let pkce = PkceChallenge {
            verifier: "v".into(),
            challenge: "challenge".into(),
            method: "S256".into(),
        };
        let locale = Locale::uk();
        let url =
            generate_authorization_url(&locale, IPHONE_SERIAL, &pkce, &OAuthState::generate())
                .unwrap();
        assert_eq!(
            url,
            "https://www.amazon.co.uk/ap/signin?openid.oa2.response_type=code&openid.oa2.code_challenge_method=S256&openid.oa2.code_challenge=challenge&openid.return_to=https%3A%2F%2Fwww.amazon.co.uk%2Fap%2Fmaplanding&openid.assoc_handle=amzn_audible_ios_uk&openid.identity=http%3A%2F%2Fspecs.openid.net%2Fauth%2F2.0%2Fidentifier_select&pageId=amzn_audible_ios&accountStatusPolicy=P1&openid.claimed_id=http%3A%2F%2Fspecs.openid.net%2Fauth%2F2.0%2Fidentifier_select&openid.mode=checkid_setup&openid.ns.oa2=http%3A%2F%2Fwww.amazon.com%2Fap%2Fext%2Foauth%2F2&openid.oa2.client_id=device%3A6162636465666768696a4142434445464748494a303132333435363738396162636465666768696a234132435a4a5a474c4b324a4a564d&openid.ns.pape=http%3A%2F%2Fspecs.openid.net%2Fextensions%2Fpape%2F1.0&marketPlaceId=A2I9A3Q2GNFNGQ&openid.oa2.scope=device_auth_access&forceMobileLayout=true&openid.ns=http%3A%2F%2Fspecs.openid.net%2Fauth%2F2.0&openid.pape.max_auth_age=0"
        );
        assert_eq!(
            sign_in_redirect_uri(&locale, IPHONE_SERIAL).unwrap(),
            "https://www.amazon.co.uk/ap/maplanding"
        );
        assert_eq!(
            sign_in_redirect_uri(&locale, SERIAL).unwrap(),
            "https://www.audible.co.uk/ap/maplanding"
        );
    }

    /// The whole iPhone browser registration, as v0.0.39 sends it.
    #[tokio::test]
    async fn iphone_registration_is_the_released_one() {
        let locale = Locale::au();
        let auth = RegistrationAuth::AuthorizationCode {
            authorization_code: "auth-code",
            code_verifier: "verifier",
        };
        let response = include_str!("../../test_fixtures/registration_response.json");
        let mut response: serde_json::Value = serde_json::from_str(response).unwrap();
        let device = &mut response["response"]["success"]["extensions"]["device_info"];
        device["device_serial_number"] = IPHONE_SERIAL.into();
        device["device_type"] = "A2CZJZGLK2JJVM".into();
        let (base, seen) =
            test_support::serve(move |_| test_support::json(200, &response.to_string())).await;
        let handset = DeviceProfile::default();
        let registration =
            register_authorization_code_at(&base, &locale, IPHONE_SERIAL, &handset, &auth)
                .await
                .unwrap();
        assert_eq!(registration.registration.id(), "iphone-4.60");

        let requests = seen.lock().unwrap();
        let (headers, payload) = requests[0].split_once("\r\n\r\n").unwrap();
        assert!(!headers.to_ascii_lowercase().contains("x-amzn-identity-auth-domain"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(payload).unwrap(),
            serde_json::json!({
                "requested_token_type": [
                    "bearer", "mac_dms", "website_cookies", "store_authentication_cookie"
                ],
                "cookies": {"website_cookies": [], "domain": ".amazon.com.au"},
                "registration_data": {
                    "domain": "Device",
                    "app_version": "4.60",
                    "device_serial": IPHONE_SERIAL,
                    "device_type": "A2CZJZGLK2JJVM",
                    "device_name": "%FIRST_NAME%%FIRST_NAME_POSSESSIVE_STRING%%DUPE_STRATEGY_1ST%Audible for iPhone",
                    "os_version": "26.2",
                    "software_version": "46000856",
                    "device_model": "iPhone",
                    "app_name": "Audible"
                },
                "auth_data": {
                    "client_id": hex::encode(format!("{IPHONE_SERIAL}#A2CZJZGLK2JJVM")),
                    "authorization_code": "auth-code",
                    "code_verifier": "verifier",
                    "code_algorithm": "SHA-256",
                    "client_domain": "DeviceLegacy"
                },
                "requested_extensions": ["device_info", "customer_info"]
            })
        );
    }

    /// A profile published while a sign-in is under way changes none of its steps.
    #[test]
    fn a_sign_in_uses_its_first_profile_to_the_end() {
        let published = registration_profiles::AudibleRegistration::parse(&serde_json::json!({
            "format": 1,
            "default_family": "iphone",
            "profiles": {"iphone": {
                "id": "iphone-4.61", "app_version": "4.61", "os_version": "26.3",
                "software_version": "46100000"
            }}
        }))
        .unwrap();
        let serial = registration_profiles::begin_default_sign_in(&published);
        // `current()` is the compiled profile throughout, standing in for the later file.
        let locale = Locale::us();
        let pkce = PkceChallenge::generate().unwrap();
        generate_authorization_url(&locale, &serial, &pkce, &OAuthState::generate()).unwrap();
        let profile = registration_profiles::for_sign_in(&serial).unwrap();
        let auth = RegistrationAuth::CodePair { public_code: "P", private_code: "S" };
        let body = registration_request_body(
            &locale,
            &serial,
            &profile,
            &DeviceProfile::default(),
            &auth,
        )
        .unwrap();
        assert_eq!(body["registration_data"]["app_version"], "4.61");
        assert_eq!(body["registration_data"]["os_version"], "26.3");
        assert_eq!(body["registration_data"]["software_version"], "46100000");
    }

    #[test]
    fn android_sign_in_uses_the_selected_marketplace() {
        for locale in Locale::all() {
            let pkce = PkceChallenge::generate().unwrap();
            let url = generate_authorization_url(&locale, SERIAL, &pkce, &OAuthState::generate())
                .unwrap();
            let url = Url::parse(&url).unwrap();
            assert_eq!(url.scheme(), "https");
            assert_eq!(
                url.host_str().unwrap(),
                format!("www.{}", locale.amazon_domain().unwrap())
            );
            assert_eq!(url.path(), "/ap/signin");
            assert_eq!(&url[..url::Position::AfterPath], locale.oauth_url());
            let params: HashMap<_, _> = url.query_pairs().collect();
            let country = &locale.country_code;
            assert_eq!(
                params["openid.assoc_handle"],
                format!("amzn_audible_android_aui_{country}")
            );
            assert_eq!(
                params["pageId"],
                format!("amzn_audible_android_aui_v2_dark_{country}")
            );
            assert_eq!(
                params["openid.return_to"],
                format!("https://www.{}/ap/maplanding", locale.domain)
            );
            assert_eq!(
                params["marketPlaceId"],
                locale.amazon_marketplace_id().unwrap()
            );
            assert_eq!(params["disableLoginPrepopulate"], "1");
            assert!(!params.contains_key("forceMobileLayout"));
            assert_eq!(params["openid.mode"], "checkid_setup");
            assert_eq!(params["openid.oa2.scope"], "device_auth_access");
            assert_eq!(params["openid.oa2.response_type"], "code");
            assert_eq!(params["openid.oa2.code_challenge_method"], "S256");
            assert_eq!(params["openid.oa2.code_challenge"], pkce.challenge);
            let encoded = params["openid.oa2.client_id"]
                .strip_prefix("device:")
                .unwrap();
            assert_eq!(
                hex::decode(encoded).unwrap(),
                format!("{SERIAL}#A10KISP2GWF0E4").as_bytes()
            );
            assert_eq!(locale.sign_in_language().unwrap().len(), 5);
        }
    }

    #[test]
    fn test_locale_de_no_username() {
        let locale = Locale::de();
        assert_eq!(locale.country_code, "de");
        assert_eq!(locale.domain, "audible.de");
        assert!(
            !locale.with_username,
            "DE locale should not use username-based auth"
        );
    }

    #[test]
    fn test_locale_br() {
        let locale = Locale::br();
        assert_eq!(locale.country_code, "br");
        assert_eq!(locale.domain, "audible.com.br");
        assert_eq!(locale.name, "Brazil");
        assert!(!locale.with_username);
    }

    #[test]
    fn amazon_domain_covers_every_locale() {
        let domains: Vec<_> = Locale::all().iter().map(|l| l.amazon_domain().unwrap()).collect();
        assert_eq!(
            domains,
            [
                "amazon.com",
                "amazon.co.uk",
                "amazon.de",
                "amazon.fr",
                "amazon.ca",
                "amazon.com.au",
                "amazon.it",
                "amazon.es",
                "amazon.in",
                "amazon.co.jp",
                "amazon.com.br"
            ]
        );
        // Fail closed: an unknown marketplace is an error, never the US store.
        let unknown = Locale::new("xx".into(), "audible.xx".into(), "X".into(), true);
        assert!(unknown.amazon_domain().is_err());
        assert!(unknown.oauth_url().is_empty());
        assert!(generate_authorization_url(
            &unknown,
            SERIAL,
            &PkceChallenge::generate().unwrap(),
            &OAuthState::generate()
        )
        .is_err());
        assert!(unknown.amazon_marketplace_id().is_err());
    }

    /// Accounts stored with an upper-case code, the marketplace's name or `gb` still
    /// resolve — they used to fall to the US store (lower-case match only).
    #[test]
    fn stored_locales_in_any_spelling_resolve_to_their_own_store() {
        let spelled = |code: &str| Locale::new(code.into(), "audible.co.uk".into(), "UK".into(), true);
        for code in ["uk", "UK", "gb", "United Kingdom", " uk "] {
            assert_eq!(spelled(code).amazon_domain().unwrap(), "amazon.co.uk", "{code:?}");
            assert_eq!(spelled(code).amazon_marketplace_id().unwrap(), "A2I9A3Q2GNFNGQ", "{code:?}");
        }
        for locale in Locale::all() {
            assert!(locale.amazon_marketplace_id().is_ok(), "{}", locale.country_code);
        }
        assert_eq!(Locale::us().amazon_marketplace_id().unwrap(), "AF2M0KC94RCEA");
    }

    #[tokio::test]
    async fn token_refresh_for_an_unknown_marketplace_sends_nothing() {
        let unknown = Locale::new("xx".into(), "audible.xx".into(), "X".into(), true);
        let error = refresh_access_token(&unknown, "Atnr|x", "serial-unknown-locale")
            .await
            .unwrap_err();
        assert_eq!(error.error_code(), "invalid_input", "{error:?}");
    }

    /// Exercise the browser flow over HTTP with a synthetic Amazon response.
    #[tokio::test]
    async fn android_registration_matches_the_browser_and_the_handset() {
        let locale = Locale::au();
        let profile = DeviceProfile {
            manufacturer: "samsung".into(),
            model: "SM-G960U1".into(),
            product: "starqlteue".into(),
            os_version: "samsung/starqlteue/starqlte:10/test".into(),
            os_version_number: "29".into(),
            ..DeviceProfile::default()
        };
        let pkce = PkceChallenge::generate().unwrap();
        let url =
            generate_authorization_url(&locale, SERIAL, &pkce, &OAuthState::generate()).unwrap();
        let parsed = Url::parse(&url).unwrap();
        let params: HashMap<_, _> = parsed.query_pairs().collect();
        let auth = RegistrationAuth::AuthorizationCode {
            authorization_code: "auth-code",
            code_verifier: &pkce.verifier,
        };
        let mut response: serde_json::Value = serde_json::from_str(include_str!(
            "../../test_fixtures/registration_response.json"
        ))
        .unwrap();
        response["response"]["success"]["extensions"]["device_info"]["device_serial_number"] =
            SERIAL.into();
        let (base, seen) =
            test_support::serve(move |_| test_support::json(200, &response.to_string())).await;
        let registration = register_authorization_code_at(&base, &locale, SERIAL, &profile, &auth)
            .await
            .unwrap();
        assert_eq!(registration.device_info.device_type, "A10KISP2GWF0E4");
        assert_eq!(registration.device_info.device_serial_number, SERIAL);
        assert_eq!(registration.registration.id(), "android-26.34.07");

        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let (headers, payload) = requests[0].split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("POST /auth/register "));
        assert!(headers
            .to_ascii_lowercase()
            .contains("x-amzn-identity-auth-domain: api.amazon.com.au"));
        let body: serde_json::Value = serde_json::from_str(payload).unwrap();
        let client_id = params["openid.oa2.client_id"]
            .strip_prefix("device:")
            .unwrap();
        assert_eq!(
            body["auth_data"],
            serde_json::json!({
                "client_id": client_id,
                "authorization_code": "auth-code",
                "code_verifier": pkce.verifier,
                "code_algorithm": "SHA-256",
                "client_domain": "DeviceLegacy",
                "use_global_authentication": "true"
            })
        );
        assert_eq!(
            body["registration_data"],
            serde_json::json!({
                "domain": "DeviceLegacy",
                "app_name": "com.audible.application",
                "app_version": "2090263407",
                "device_serial": SERIAL,
                "device_type": "A10KISP2GWF0E4",
                "device_name": "%FIRST_NAME%%FIRST_NAME_POSSESSIVE_STRING%%DUPE_STRATEGY_1ST%Audible for Android",
                "os_version": profile.os_version,
                "software_version": "130050002",
                "device_model": "SM-G960U1"
            })
        );
        assert_eq!(
            body["device_metadata"],
            serde_json::json!({
                "device_os_family": "android",
                "device_type": "A10KISP2GWF0E4",
                "device_serial": SERIAL,
                "manufacturer": "samsung",
                "model": "SM-G960U1",
                "os_version": "29",
                "product": "starqlteue"
            })
        );
        assert!(body["user_context_map"]["frc"].is_string());
        assert_eq!(
            body["cookies"],
            serde_json::json!({
                "website_cookies": [], "domain": "www.amazon.com.au"
            })
        );
        assert_eq!(
            body["requested_token_type"],
            serde_json::json!(["bearer", "mac_dms", "website_cookies"])
        );
        assert_eq!(
            body["requested_extensions"],
            serde_json::json!(["device_info", "customer_info"])
        );
    }

    #[tokio::test]
    async fn token_refresh_identifies_the_app_the_account_registered_as() {
        let hex32 = "0A".repeat(16);
        for (family, serial, stored, name, version) in [
            (RegistrationFamily::Iphone, IPHONE_SERIAL, None, "Audible", "4.60"),
            (RegistrationFamily::Iphone, &*hex32, None, "Audible", "3.56.2"),
            (
                RegistrationFamily::Iphone,
                "0123456789ABCDEFGHIJ0123456789ABCDEFGHIJ",
                Some(serde_json::json!({
                    "family": "iphone", "id": "iphone-4.61", "app_version": "4.61",
                    "os_version": "26.3", "software_version": "46100000"
                })),
                "Audible",
                "4.61",
            ),
            (
                RegistrationFamily::Android,
                "abcdef0123456789abcd",
                None,
                "com.audible.application",
                "2090263407",
            ),
        ] {
            let (base, seen) = test_support::serve(|_| test_support::token_reply("fresh")).await;
            test_token_url::set(serial, &format!("{base}/auth/token"));
            let mut identity = test_support::account(serial, "old", 0).identity.unwrap();
            identity.device_type = family.device_type().into();
            identity.device_serial_number = serial.into();
            identity.registration = stored;
            refresh_identity_single_flight(serial, &mut identity, |_| true).await.unwrap();
            let requests = seen.lock().unwrap();
            let (_, body) = requests[0].split_once("\r\n\r\n").unwrap();
            let fields: HashMap<String, String> = serde_urlencoded::from_str(body).unwrap();
            assert_eq!((fields["app_name"].as_str(), fields["app_version"].as_str()), (name, version));
        }
    }

    #[tokio::test]
    async fn bridge_refresh_uses_the_stored_registration_even_after_versions_change() {
        let (base, seen) = test_support::serve(|_| test_support::token_reply("fresh")).await;
        for (serial, device_type, registration, app, version) in [
            (
                "i".repeat(40),
                Some(RegistrationFamily::Iphone.device_type()),
                serde_json::json!({
                    "family": "iphone", "id": "iphone-4.61", "app_version": "4.61",
                    "os_version": "26.3", "software_version": "46100000"
                }),
                "Audible",
                "4.61",
            ),
            (
                "d".repeat(20),
                Some(RegistrationFamily::Android.device_type()),
                serde_json::json!({
                    "family": "android", "id": "android-27.01.00", "app_version": "2090270100",
                    "app_version_name": "27.01.00", "software_version": "130050003"
                }),
                ANDROID_APP_NAME,
                "2090270100",
            ),
            // Before profiles were stored, and before the bridge passed a device type.
            (
                "e".repeat(32),
                Some(RegistrationFamily::Iphone.device_type()),
                serde_json::Value::Null,
                "Audible",
                "3.56.2",
            ),
            (
                "f".repeat(20),
                None,
                serde_json::Value::Null,
                ANDROID_APP_NAME,
                "2090263407",
            ),
        ] {
            test_token_url::set(&serial, &format!("{base}/auth/token"));
            let mut params = serde_json::json!({
                "locale_code": "us", "refresh_token": "refresh", "device_serial": serial,
            });
            if let Some(device_type) = device_type {
                params["device_type"] = device_type.into();
                params["registration"] = registration;
            }
            let result = refresh_account_token(&params.to_string()).await.unwrap();
            assert_eq!(result.access_token, "fresh");
            let requests = seen.lock().unwrap();
            let (_, body) = requests.last().unwrap().split_once("\r\n\r\n").unwrap();
            let fields: HashMap<String, String> = serde_urlencoded::from_str(body).unwrap();
            assert_eq!(fields["app_name"], app);
            assert_eq!(fields["app_version"], version);
        }
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn token_refresh_identifies_the_android_app() {
        let (base, seen) = test_support::serve(|_| test_support::token_reply("fresh")).await;
        let serial = registration_profiles::begin_sign_in(RegistrationFamily::Android).unwrap();
        test_token_url::set(&serial, &format!("{base}/auth/token"));
        refresh_access_token(&Locale::jp(), "refresh", &serial)
            .await
            .unwrap();
        let requests = seen.lock().unwrap();
        let (headers, body) = requests[0].split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("POST /auth/token "));
        assert!(headers
            .to_ascii_lowercase()
            .contains("x-amzn-identity-auth-domain: api.amazon.co.jp"));
        let fields: HashMap<String, String> = serde_urlencoded::from_str(body).unwrap();
        assert_eq!(fields["app_name"], "com.audible.application");
        assert_eq!(fields["app_version"], "2090263407");
        assert_eq!(fields["source_token"], "refresh");
        assert_eq!(fields["source_token_type"], "refresh_token");
        assert_eq!(fields["requested_token_type"], "access_token");
    }

    #[test]
    fn refresh_and_registration_accept_only_positive_lifetimes_in_seconds() {
        for seconds in [serde_json::json!(3600), serde_json::json!("3600")] {
            let reply = serde_json::json!({
                "access_token": "test", "expires_in": seconds, "token_type": "bearer"
            });
            let token: TokenResponse = serde_json::from_value(reply).unwrap();
            assert_eq!(token.expires_in, 3600);
        }
        for seconds in ["null", "0", "-1", "1.5", "4294967296", r#""bad""#] {
            let value = serde_json::from_str(seconds).unwrap();
            assert!(token_lifetime(&value).is_none(), "{seconds}");
        }
    }

    #[tokio::test]
    async fn a_rejected_android_registration_or_refresh_does_not_expose_the_response() {
        let (base, _) = test_support::serve(|_| {
            test_support::json(400, r#"{"error":"invalid_grant","detail":"private-value"}"#)
        })
        .await;
        let serial = generate_device_serial();
        test_token_url::set(&serial, &format!("{base}/auth/token"));
        let locale = Locale::us();
        let auth = RegistrationAuth::AuthorizationCode {
            authorization_code: "test",
            code_verifier: "test",
        };
        let failure = register_authorization_code_at(
            &base,
            &locale,
            &serial,
            &DeviceProfile::default(),
            &auth,
        )
        .await
        .unwrap_err();
        let refresh = refresh_access_token(&locale, "test", &serial)
            .await
            .unwrap_err();
        for error in [failure, refresh] {
            assert_eq!(error.error_code(), "auth_expired");
            assert!(!format!("{error:?}").contains("private-value"));
            assert!(error.to_string().contains("400"));
        }
    }

    #[test]
    fn test_locale_br_in_all() {
        let all = Locale::all();
        assert!(
            all.iter().any(|l| l.country_code == "br"),
            "BR locale should be in Locale::all()"
        );
    }

    #[test]
    fn test_locale_br_from_country_code() {
        let locale = Locale::from_country_code("br").unwrap();
        assert_eq!(locale.domain, "audible.com.br");
    }

    #[test]
    fn callback_host_and_android_parameters_are_derived_from_the_canonical_marketplace() {
        let locale = Locale::new("gb".into(), "wrong.invalid".into(), "UK".into(), true);
        let pkce = PkceChallenge::generate().unwrap();
        let url =
            generate_authorization_url(&locale, SERIAL, &pkce, &OAuthState::generate()).unwrap();
        let parsed = Url::parse(&url).unwrap();
        let params: HashMap<_, _> = parsed.query_pairs().collect();
        assert_eq!(
            params["openid.return_to"],
            "https://www.audible.co.uk/ap/maplanding"
        );
        assert_eq!(params["openid.assoc_handle"], "amzn_audible_android_aui_uk");
        assert_eq!(params["pageId"], "amzn_audible_android_aui_v2_dark_uk");
        assert_eq!(
            Locale::de().amazon_marketplace_id().unwrap(),
            "AN7V1F1VY261K"
        );
        assert_eq!(
            Locale::br().amazon_marketplace_id().unwrap(),
            "A10J1VAYUDTYRN"
        );
    }

    // ========== OAuth Callback Parsing Tests ==========

    #[test]
    fn test_parse_authorization_callback_success() {
        let url = "https://www.audible.co.uk/ap/maplanding?openid.oa2.authorization_code=ABC%2B123";
        assert_eq!(parse_authorization_callback(url).unwrap(), "ABC+123");
    }

    #[test]
    fn test_parse_authorization_callback_code_param() {
        let url = "https://www.audible.com/ap/maplanding?code=XYZ789";
        assert_eq!(parse_authorization_callback(url).unwrap(), "XYZ789");
    }

    #[test]
    fn test_parse_authorization_callback_missing_code() {
        for query in [
            "openid.mode=cancel",
            "code=",
            "openid.oa2.authorization_code=%20",
        ] {
            let url = format!("https://www.audible.com/ap/maplanding?{query}");
            let error = parse_authorization_callback(&url).unwrap_err();
            assert!(matches!(error, LibationError::AuthenticationFailed { .. }));
            assert!(error.to_string().contains("Missing authorization code"));
        }
    }

    #[test]
    fn test_parse_authorization_callback_oauth_error() {
        let url = "https://www.audible.com/ap/maplanding?error=access_denied&error_description=User+cancelled";
        let error = parse_authorization_callback(url).unwrap_err();
        assert!(matches!(error, LibationError::AuthenticationFailed { .. }));
        assert!(error.to_string().contains("access_denied"));
        assert!(error.to_string().contains("User cancelled"));
    }

    #[test]
    fn test_parse_authorization_callback_invalid_url() {
        assert!(parse_authorization_callback("not-a-valid-url").is_err());
    }

    // ========== OAuth Config Tests ==========

    #[test]
    fn test_oauth_config_per_family() {
        for (family, device_type, redirect_uri) in [
            (
                RegistrationFamily::Iphone,
                "A2CZJZGLK2JJVM",
                "https://www.amazon.com/ap/maplanding",
            ),
            (
                RegistrationFamily::Android,
                "A10KISP2GWF0E4",
                "https://www.audible.com/ap/maplanding",
            ),
        ] {
            let config = OAuthConfig::for_family(family);
            assert_eq!(config.device_type, device_type);
            assert_eq!(config.client_id_format, format!("device:{{}}#{device_type}"));
            assert_eq!(config.redirect_uri, redirect_uri);
            assert_eq!(config.response_type, "code");
            assert_eq!(config.scope, "device_auth_access");
            assert_eq!(config.code_challenge_method, "S256");
        }
    }

    /// Interactive OAuth flow test - requires manual login
    ///
    /// Run with: cargo test test_interactive_oauth_flow -- --ignored --nocapture
    ///
    /// This test will:
    /// 1. Generate an authorization URL
    /// 2. Print it to console
    /// 3. Wait for you to paste the callback URL
    /// 4. Exchange code for tokens
    /// 5. Get activation bytes
    #[tokio::test]
    #[ignore] // Only run manually with --ignored flag
    async fn test_interactive_oauth_flow() {
        use std::io::{self, Write};

        println!("\n=== Interactive OAuth Flow Test ===\n");

        // Step 1: Generate authorization URL
        let locale = Locale::us();

        let device_serial = generate_device_serial();
        let pkce = PkceChallenge::generate().unwrap();
        let state = OAuthState::generate();

        println!("📱 Device serial generated");
        println!("🔐 PKCE verifier generated");
        println!("🎲 OAuth state generated\n");

        let auth_url = generate_authorization_url(&locale, &device_serial, &pkce, &state).unwrap();

        // Step 2: Print URL for user
        println!("🔗 Authorization URL:");
        println!("{}\n", auth_url);
        println!("📋 Instructions:");
        println!("1. Copy the URL above");
        println!("2. Open it in your browser");
        println!("3. Log in to your Audible account");
        println!("4. After redirect, copy the ENTIRE callback URL");
        println!("5. Paste it below and press Enter\n");

        // Step 3: Wait for callback URL
        print!("🔙 Paste callback URL: ");
        io::stdout().flush().unwrap();

        let mut callback_url = String::new();
        io::stdin().read_line(&mut callback_url).unwrap();
        let callback_url = callback_url.trim();

        println!("\n⚙️  Processing callback...\n");

        // Step 4: Parse callback
        match parse_authorization_callback(callback_url) {
            Ok(authorization_code) => {
                println!("✅ Authorization code received");

                // Step 5: Exchange code for tokens
                println!("🔄 Exchanging code for tokens...\n");

                match exchange_authorization_code(
                    &locale,
                    &authorization_code,
                    &device_serial,
                    &pkce,
                )
                .await
                {
                    Ok(token_response) => {
                        println!("✅ Token Exchange Successful!");
                        println!("   Access Token: received");
                        println!("   Refresh Token: received");
                        println!(
                            "   Expires In: {} seconds",
                            token_response.bearer.expires_in
                        );

                        // Step 6: Get activation bytes
                        println!("🔓 Retrieving activation bytes...\n");

                        // Signed with the device key from this registration, not the
                        // access token.
                        match get_activation_bytes(
                            &locale,
                            &token_response.mac_dms.adp_token,
                            &token_response.mac_dms.device_private_key,
                        )
                        .await
                        {
                            Ok(_) => {
                                println!("✅ Activation Bytes Retrieved!");
                                println!("   Activation Bytes: received\n");

                                println!("🎉 OAuth Flow Complete!");
                                println!("\n📊 Summary:");
                                println!("   ✅ Authorization URL generated");
                                println!("   ✅ User authentication successful");
                                println!("   ✅ Callback parsed");
                                println!("   ✅ Tokens exchanged");
                                println!("   ✅ Activation bytes retrieved");
                                println!("\n💾 You can now use these credentials to:");
                                println!("   • Sync your library");
                                println!("   • Download audiobooks");
                                println!("   • Decrypt AAX files");
                            }
                            Err(e) => {
                                println!("❌ Failed to get activation bytes: {:?}", e);
                                println!("\n⚠️  This might be okay - activation bytes retrieval");
                                println!("    can fail if the API endpoint changes. But token");
                                println!("    exchange worked, which is the main OAuth flow!");
                            }
                        }
                    }
                    Err(e) => {
                        println!("❌ Token Exchange Failed: {:?}\n", e);
                        panic!(
                            "Token exchange failed - check authorization code and PKCE verifier"
                        );
                    }
                }
            }
            Err(e) => {
                println!("❌ Callback Parsing Failed: {:?}\n", e);
                println!("Expected callback format:");
                println!("  https://localhost/callback?openid.oa2.authorization_code=ABC123&openid.oa2.state=XYZ789");
                println!("Or:");
                println!("  librisync://callback?code=ABC123&state=XYZ789");
                panic!("Callback parsing failed - check the URL format");
            }
        }
    }

    /// Test ensure_valid_token with a token that doesn't need refresh
    #[tokio::test]
    async fn test_ensure_valid_token_not_expired() {
        use crate::storage::Database;

        // Create in-memory database
        let db = Database::new_in_memory().await.unwrap();

        // Create account with token expiring in 2 hours (well beyond 30 min threshold)
        let expires_at = chrono::Utc::now() + chrono::Duration::hours(2);
        let account = Account {
            account_id: "test@example.com".to_string(),
            account_name: "Test Account".to_string(),
            library_scan: true,
            decrypt_key: String::new(),
            identity: Some(Identity {
                access_token: AccessToken {
                    token: "test_token".to_string(),
                    expires_at,
                },
                refresh_token: "test_refresh".to_string(),
                device_private_key: "test_key".to_string(),
                adp_token: "test_adp".to_string(),
                cookies: HashMap::new(),
                device_serial_number: "test_serial".to_string(),
                device_type: "test_type".to_string(),
                device_name: "test_device".to_string(),
                amazon_account_id: "test_amazon_id".to_string(),
                store_authentication_cookie: "test_cookie".to_string(),
                locale: Locale::us(),
                customer_info: CustomerInfo {
                    account_pool: "test_pool".to_string(),
                    user_id: "test_user".to_string(),
                    home_region: "NA".to_string(),
                    name: "Test User".to_string(),
                    given_name: "Test".to_string(),
                },
                registration: None,
            }),
            additional_marketplaces: Vec::new(),
        };

        let mut account_json_value: serde_json::Value = serde_json::to_value(&account).unwrap();
        // Add locale at top level for save_account
        account_json_value["locale"] = serde_json::json!({"country_code": "us"});
        let account_json = serde_json::to_string(&account_json_value).unwrap();

        // Save account to DB
        crate::storage::accounts::save_account(db.pool(), &account.account_id, &account_json)
            .await
            .unwrap();

        // Ensure token is valid (should not refresh)
        let result = ensure_valid_token(db.pool(), &account_json, 30)
            .await
            .unwrap();

        // Parse result
        let result_account: Account = serde_json::from_str(&result).unwrap();

        // Token should be unchanged
        assert_eq!(
            result_account.identity.unwrap().access_token.token,
            "test_token"
        );
    }

    /// Test ensure_valid_token with a token that is expiring soon
    #[tokio::test]
    #[ignore] // Requires real API credentials to test refresh
    async fn test_ensure_valid_token_expiring_soon() {
        use crate::storage::Database;

        // Create in-memory database
        let db = Database::new_in_memory().await.unwrap();

        // Create account with token expiring in 10 minutes (within 30 min threshold)
        let expires_at = chrono::Utc::now() + chrono::Duration::minutes(10);
        let account = Account {
            account_id: "test@example.com".to_string(),
            account_name: "Test Account".to_string(),
            library_scan: true,
            decrypt_key: String::new(),
            identity: Some(Identity {
                access_token: AccessToken {
                    token: "old_token".to_string(),
                    expires_at,
                },
                refresh_token: "valid_refresh_token".to_string(), // Would need real token
                device_private_key: "test_key".to_string(),
                adp_token: "test_adp".to_string(),
                cookies: HashMap::new(),
                device_serial_number: "test_serial".to_string(),
                device_type: "test_type".to_string(),
                device_name: "test_device".to_string(),
                amazon_account_id: "test_amazon_id".to_string(),
                store_authentication_cookie: "test_cookie".to_string(),
                locale: Locale::us(),
                customer_info: CustomerInfo {
                    account_pool: "test_pool".to_string(),
                    user_id: "test_user".to_string(),
                    home_region: "NA".to_string(),
                    name: "Test User".to_string(),
                    given_name: "Test".to_string(),
                },
                registration: None,
            }),
            additional_marketplaces: Vec::new(),
        };

        let mut account_json_value: serde_json::Value = serde_json::to_value(&account).unwrap();
        // Add locale at top level for save_account
        account_json_value["locale"] = serde_json::json!({"country_code": "us"});
        let account_json = serde_json::to_string(&account_json_value).unwrap();

        // Save account to DB
        crate::storage::accounts::save_account(db.pool(), &account.account_id, &account_json)
            .await
            .unwrap();

        // This would refresh the token if we had valid credentials
        // For now, we just verify the function signature works
        let result = ensure_valid_token(db.pool(), &account_json, 30).await;

        // Would fail with invalid credentials, which is expected
        assert!(result.is_err());
    }

    // ----- Single-flight refresh (AudibleApi a17c263) -----

    use crate::api::client::test_support;

    #[tokio::test]
    async fn iphone_and_android_accounts_refresh_with_their_own_saved_profiles() {
        use crate::storage::{accounts::save_account_from_sign_in, Database};
        use RegistrationFamily::{Android, Iphone};

        let db = Database::new_in_memory().await.unwrap();
        let (url, seen) = test_support::serve(|_| test_support::token_reply("fresh")).await;
        let accounts = [
            ("first:us", Iphone, "Audible", "4.61"),
            ("second:us", Android, ANDROID_APP_NAME, "2090270100"),
        ];
        for (id, family, _, version) in accounts {
            let mut account = test_support::account(id, "expired", -60);
            let identity = account.identity.as_mut().unwrap();
            identity.device_serial_number = registration_profiles::begin_sign_in(family).unwrap();
            identity.device_type = family.device_type().into();
            // Simulate registrations made under an earlier published set of versions.
            let mut profile = serde_json::json!(identity.registration_profile());
            profile["id"] = format!("{}-test", profile["family"].as_str().unwrap()).into();
            profile["app_version"] = version.into();
            identity.registration = Some(profile);
            test_support::route_refreshes(&account, &url);
            save_account_from_sign_in(db.pool(), id, &serde_json::to_string(&account).unwrap())
                .await
                .unwrap();
        }

        for (id, family, app, version) in accounts {
            let row = ensure_stored_account_token(db.pool(), id, 60).await.unwrap();
            let identity = serde_json::from_str::<Account>(&row).unwrap().identity.unwrap();
            assert_eq!(identity.access_token.token, "fresh");
            assert_eq!(identity.registration_profile().family(), family);
            assert_eq!(identity.registration_profile().app(), (app, version));
            let requests = seen.lock().unwrap();
            let (_, body) = requests.last().unwrap().split_once("\r\n\r\n").unwrap();
            let fields: HashMap<String, String> = serde_urlencoded::from_str(body).unwrap();
            assert_eq!(fields["app_name"], app);
            assert_eq!(fields["app_version"], version);
        }
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    /// An expired account as the app stores it: with `provider` and a top-level `locale`,
    /// which `Account` doesn't model, and saved with a decrypt key the caller's copy lacks.
    async fn stored_expired_account(
        db: &crate::storage::Database,
        id: &str,
        base_url: &str,
    ) -> String {
        let account = test_support::account(id, "Atna|expired", -60);
        test_support::route_refreshes(&account, base_url);

        let mut stored = account.clone();
        stored.decrypt_key = "cafebabe".to_string();
        crate::storage::accounts::save_account(
            db.pool(),
            id,
            &serde_json::to_string(&stored).unwrap(),
        )
        .await
        .unwrap();

        let mut caller = serde_json::to_value(&account).unwrap();
        caller["provider"] = serde_json::json!("audible");
        caller["locale"] = serde_json::json!({"country_code": "us"});
        caller.to_string()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_refreshes_of_one_account_make_one_request() {
        let db = crate::storage::Database::new_in_memory().await.unwrap();
        let (url, seen) = test_support::serve(|request| {
            // Slow enough that every caller is waiting while the first one refreshes.
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(test_support::path(request).starts_with("/auth/token"));
            test_support::token_reply("Atna|fresh-flight")
        })
        .await;
        let json = stored_expired_account(&db, "flight", &url).await;

        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let pool = db.pool().clone();
                let json = json.clone();
                tokio::spawn(async move { ensure_valid_token(&pool, &json, 30).await })
            })
            .collect();
        for task in tasks {
            let refreshed: serde_json::Value =
                serde_json::from_str(&task.await.unwrap().unwrap()).unwrap();
            assert_eq!(refreshed["identity"]["access_token"]["token"], "Atna|fresh-flight");
            // Fields `Account` doesn't model survive.
            assert_eq!(refreshed["provider"], "audible");
            assert_eq!(refreshed["locale"]["country_code"], "us");
        }
        assert_eq!(seen.lock().unwrap().len(), 1, "one /auth/token request in all");

        // The row got the tokens and kept the decrypt key the caller didn't have.
        let row = crate::storage::accounts::get_account(db.pool(), "flight")
            .await
            .unwrap()
            .unwrap();
        let row: Account = serde_json::from_str(&row).unwrap();
        assert_eq!(row.identity.unwrap().access_token.token, "Atna|fresh-flight");
        assert_eq!(row.decrypt_key, "cafebabe");

        // A stale copy handed in later adopts the refreshed token instead of refreshing.
        let again = ensure_valid_token(db.pool(), &json, 30).await.unwrap();
        assert!(again.contains("Atna|fresh-flight"));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn refresh_failures_keep_their_classification() {
        let cases: [(&str, test_support::Reply, &str); 4] = [
            ("cls-refused", test_support::json(400, r#"{"error":"invalid_grant"}"#), "auth_expired"),
            ("cls-busy", test_support::json(503, r#"{"message":"busy"}"#), "network"),
            ("cls-limited", test_support::json(429, r#"{"message":"slow down"}"#), "network"),
            // A captcha is neither a refused credential nor fixed by retrying.
            (
                "cls-captcha",
                test_support::html(200, "<html><head><title>Robot Check</title></head></html>"),
                "internal",
            ),
        ];
        for (id, reply, expected) in cases {
            let db = crate::storage::Database::new_in_memory().await.unwrap();
            let reply = std::sync::Mutex::new(Some(reply));
            let (url, _) = test_support::serve(move |_| {
                reply.lock().unwrap().take().expect("one request only")
            })
            .await;
            let json = stored_expired_account(&db, id, &url).await;

            let error = ensure_valid_token(db.pool(), &json, 30).await.unwrap_err();
            assert_eq!(error.error_code(), expected, "{id}: {error:?}");
            if expected == "auth_expired" {
                assert!(
                    matches!(&error, LibationError::AuthenticationFailed { account_id: Some(a), .. } if a == id),
                    "{error:?}"
                );
            }
            if id == "cls-captcha" {
                assert!(error.to_string().contains("Robot Check"), "{error}");
            }
        }
    }

    #[tokio::test]
    async fn a_row_signed_in_again_elsewhere_keeps_its_own_tokens() {
        let db = crate::storage::Database::new_in_memory().await.unwrap();
        let (url, _) = test_support::serve(|_| test_support::token_reply("Atna|old-device")).await;
        let json = stored_expired_account(&db, "resigned", &url).await;

        // Meanwhile the user signed in again: a new device, new tokens.
        let mut newer = test_support::account("resigned", "Atna|new-device", 3600);
        newer.identity.as_mut().unwrap().device_serial_number = "serial-new".to_string();
        crate::storage::accounts::save_account(
            db.pool(),
            "resigned",
            &serde_json::to_string(&newer).unwrap(),
        )
        .await
        .unwrap();

        ensure_valid_token(db.pool(), &json, 30).await.unwrap();

        let row = crate::storage::accounts::get_account(db.pool(), "resigned")
            .await
            .unwrap()
            .unwrap();
        let row: Account = serde_json::from_str(&row).unwrap();
        assert_eq!(row.identity.unwrap().access_token.token, "Atna|new-device");
    }

    /// The bridges' `refreshAccessToken` (token worker, sync worker, the app) and the
    /// sync path's `ensure_valid_token` refreshing one device at once: one request.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn bridge_refreshes_share_the_flight_with_everything_else() {
        let db = crate::storage::Database::new_in_memory().await.unwrap();
        let (url, seen) = test_support::serve(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            test_support::token_reply("Atna|fresh-bridge")
        })
        .await;
        let json = stored_expired_account(&db, "bridge-flight", &url).await;
        let serial = "serial-bridge-flight";

        let mut tasks = Vec::new();
        for _ in 0..4 {
            tasks.push(tokio::spawn(async move {
                refresh_access_token_shared(&Locale::us(), "Atnr|refresh", serial)
                    .await
                    .map(|t| t.access_token)
            }));
        }
        let pool = db.pool().clone();
        let sync_json = json.clone();
        tasks.push(tokio::spawn(async move {
            let json = ensure_valid_token(&pool, &sync_json, 30).await?;
            let account: Account = serde_json::from_str(&json).unwrap();
            Ok(account.identity.unwrap().access_token.token)
        }));
        for task in tasks {
            assert_eq!(task.await.unwrap().unwrap(), "Atna|fresh-bridge");
        }
        assert_eq!(seen.lock().unwrap().len(), 1, "one /auth/token request in all");

        let request = seen.lock().unwrap()[0].to_ascii_lowercase();
        assert!(
            request.contains("x-amzn-identity-auth-domain: api.amazon.com"),
            "{request}"
        );

        // A later bridge call gets the shared token, part-used, and the refresh token.
        let shared = refresh_access_token_shared(&Locale::us(), "Atnr|refresh", serial)
            .await
            .unwrap();
        assert_eq!(shared.access_token, "Atna|fresh-bridge");
        assert_eq!(shared.refresh_token.as_deref(), Some("Atnr|refresh"));
        assert!((7000..=7200).contains(&shared.expires_in), "{}", shared.expires_in);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// A shared token about to run out is not handed out again: the caller asked
    /// because its token was nearly spent.
    #[tokio::test]
    async fn a_bridge_refresh_does_not_reuse_a_nearly_spent_token() {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let (url, seen) = test_support::serve(move |_| {
            let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // The first token lives 10 minutes, under the 30-minute reuse floor.
            let expires_in = if n == 0 { 600 } else { 3600 };
            test_support::json(
                200,
                &format!(r#"{{"access_token":"Atna|bridge-{n}","expires_in":{expires_in},"token_type":"bearer"}}"#),
            )
        })
        .await;
        let account = test_support::account("bridge-short", "Atna|old", -60);
        test_support::route_refreshes(&account, &url);
        let serial = "serial-bridge-short";

        let first = refresh_access_token_shared(&Locale::us(), "Atnr|refresh", serial)
            .await
            .unwrap();
        assert_eq!(first.access_token, "Atna|bridge-0");
        let second = refresh_access_token_shared(&Locale::us(), "Atnr|refresh", serial)
            .await
            .unwrap();
        assert_eq!(second.access_token, "Atna|bridge-1");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn an_empty_refresh_token_is_refused_without_a_request() {
        let error = refresh_access_token(&Locale::us(), "  ", "serial-none")
            .await
            .unwrap_err();
        assert_eq!(error.error_code(), "auth_expired");
    }

    // ----- Activation bytes (AudibleApi 09af399, 99f00d3) -----

    #[test]
    fn activation_bytes_always_use_the_us_login_host() {
        assert_eq!(activation_host(), "https://www.audible.com");
        assert!(ACTIVATION_PATH.contains("player_manuf=Audible,iPhone"));
    }

    #[test]
    fn activation_bytes_come_from_the_start_of_the_trailing_blob() {
        let mut licence = vec![0xAAu8; 16];
        let mut blob = vec![0u8; ACTIVATION_BLOB_SZ];
        blob[..4].copy_from_slice(&0x1a2b3c4du32.to_le_bytes());
        licence.extend(blob);
        assert_eq!(activation_bytes_from_blob(&licence, 200).unwrap(), "1a2b3c4d");
    }

    #[test]
    fn a_short_activation_response_says_what_came_back() {
        let error = activation_bytes_from_blob(b"not a licence", 200).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("HTTP 200"), "{message}");
        assert!(message.contains("13 bytes"), "{message}");
    }

    #[test]
    fn a_web_page_is_not_read_as_activation_bytes() {
        let page = format!(
            "<!DOCTYPE html><html><head><title>Amazon Sign-In</title></head><body>{}</body></html>",
            "x".repeat(ACTIVATION_BLOB_SZ)
        );
        let error = activation_bytes_from_blob(page.as_bytes(), 200).unwrap_err();
        assert!(
            matches!(&error, LibationError::HtmlResponse { title: Some(t), .. } if t == "Amazon Sign-In"),
            "{error:?}"
        );
    }

    // ----- ensure_stored_account_token (bridges' ensureValidToken) -----

    #[tokio::test]
    async fn the_stored_account_is_refreshed_patched_and_returned() {
        let db = crate::storage::Database::new_in_memory().await.unwrap();
        let (url, seen) = test_support::serve(|_| test_support::token_reply("Atna|stored-fresh")).await;
        stored_expired_account(&db, "Stored-Ensure", &url).await;

        // Any case of the id finds the row.
        let json = ensure_stored_account_token(db.pool(), "stored-ensure", 300).await.unwrap();
        let account: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(account["account_id"], "Stored-Ensure", "the row keeps its spelling");
        assert_eq!(account["identity"]["access_token"]["token"], "Atna|stored-fresh");
        assert_eq!(account["decrypt_key"], "cafebabe", "the rest of the row is untouched");
        assert_eq!(seen.lock().unwrap().len(), 1);

        // Fresh enough now: no second request, same stored account.
        let again = ensure_stored_account_token(db.pool(), "Stored-Ensure", 300).await.unwrap();
        assert!(again.contains("Atna|stored-fresh"));
        assert_eq!(seen.lock().unwrap().len(), 1);
        let ids: Vec<String> = sqlx::query_scalar("SELECT account_id FROM Accounts")
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(ids, ["Stored-Ensure"]);
    }

    #[tokio::test]
    async fn a_token_with_enough_time_left_is_not_refreshed() {
        let db = crate::storage::Database::new_in_memory().await.unwrap();
        let (url, seen) = test_support::serve(|_| test_support::token_reply("Atna|never")).await;
        let account = test_support::account("stored-valid", "Atna|valid", 3600);
        test_support::route_refreshes(&account, &url);
        crate::storage::accounts::save_account(
            db.pool(),
            "stored-valid",
            &serde_json::to_string(&account).unwrap(),
        )
        .await
        .unwrap();

        let json = ensure_stored_account_token(db.pool(), "stored-valid", 600).await.unwrap();
        assert!(json.contains("Atna|valid"));
        assert!(seen.lock().unwrap().is_empty());

        // Asking for more than the token has left refreshes.
        let json = ensure_stored_account_token(db.pool(), "stored-valid", 7200).await.unwrap();
        assert!(json.contains("Atna|never"));
    }

    #[tokio::test]
    async fn ensuring_an_unknown_or_non_audible_account_is_refused() {
        let db = crate::storage::Database::new_in_memory().await.unwrap();
        let missing = ensure_stored_account_token(db.pool(), "nobody", 60).await.unwrap_err();
        assert_eq!(missing.error_code(), "not_found");

        crate::storage::accounts::save_account(
            db.pool(),
            "l@example.com",
            r#"{"account_id":"l@example.com","provider":"librofm","identity":{"access_token":"t"}}"#,
        )
        .await
        .unwrap();
        let other = ensure_stored_account_token(db.pool(), "l@example.com", 60).await.unwrap_err();
        assert_eq!(other.error_code(), "invalid_input");
        assert!(!other.to_string().contains("l@example.com"), "{other}");
        let unknown = ensure_stored_account_token(db.pool(), "nobody@example.com", 60)
            .await
            .unwrap_err();
        assert!(!unknown.to_string().contains("nobody@example.com"), "{unknown}");
    }

    #[tokio::test]
    async fn a_refused_refresh_of_the_stored_account_is_auth_expired() {
        let db = crate::storage::Database::new_in_memory().await.unwrap();
        let (url, _) =
            test_support::serve(|_| test_support::json(400, r#"{"error":"invalid_grant"}"#)).await;
        stored_expired_account(&db, "stored-refused", &url).await;
        let error = ensure_stored_account_token(db.pool(), "stored-refused", 60).await.unwrap_err();
        assert_eq!(error.error_code(), "auth_expired");
    }

    #[test]
    fn logged_account_ids_do_not_show_the_email() {
        let masked = crate::text::mask_account_id("someone@example.com");
        assert!(!masked.contains("someone") && !masked.contains("example"), "{masked}");
        assert_eq!(masked, "s***@e***.com");
        assert_eq!(crate::text::mask_account_id(""), "[empty]");
    }

    /// The reference's request (`Authorize.buildDeregisterRequest`), except that only
    /// this registration is dropped: `deregister_all_existing_accounts` is false.
    #[tokio::test]
    async fn deregister_posts_the_reference_request_for_this_device_only() {
        use crate::api::client::test_support::{account, json, path, serve};
        let (url, seen) = serve(|_| json(200, "{}")).await;
        let mut acct = account("dereg", "Atna|dereg", 3600);
        acct.identity
            .as_mut()
            .unwrap()
            .cookies
            .insert("session-id".into(), "123".into());

        deregister_device_at(&url, &acct).await.unwrap();

        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(request.starts_with("POST "), "{request}");
        assert_eq!(path(request), "/auth/deregister");
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer atna|dereg"), "{request}");
        assert!(lower.contains("x-amzn-identity-auth-domain: api.amazon.com"), "{request}");
        assert!(lower.contains("cookie: session-id=123"), "{request}");
        let body = &request[request.find("\r\n\r\n").unwrap() + 4..];
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(body, serde_json::json!({ "deregister_all_existing_accounts": false }));
    }

    #[tokio::test]
    async fn deregister_fails_on_anything_but_200() {
        use crate::api::client::test_support::{account, json, serve};
        let (url, _seen) = serve(|_| json(204, "")).await;
        let error = deregister_device_at(&url, &account("dereg-204", "Atna|x", 3600))
            .await
            .unwrap_err();
        assert!(
            matches!(error, LibationError::ApiRequestFailed { status_code: Some(204), .. }),
            "{error:?}"
        );
    }
}
