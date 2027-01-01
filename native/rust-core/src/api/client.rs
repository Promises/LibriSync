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

//! HTTP client for Audible API
//!
//! This module provides a robust HTTP client wrapper for the Audible API with features including:
//! - Automatic token refresh on 401 responses
//! - Retry logic with exponential backoff
//! - Rate limiting support
//! - Cookie management
//! - Request signing for authenticated endpoints
//!
//! # Reference C# Sources
//!
//! ## Primary Sources
//! - **`AudibleUtilities/ApiExtended.cs`** - Main API client wrapper with:
//!   - Retry policy using Polly library (2 retries = 3 total attempts)
//!   - Concurrency control (MaxConcurrency = 10)
//!   - Batch processing (BatchSize = 50)
//!   - Channel-based async processing for episodes
//!   - Library validation and scanning
//!
//! - **`AudibleUtilities/Widevine/Cdm.Api.cs`** - HTTP client usage patterns:
//!   - Line 46: `new HttpClient()` - Basic client creation
//!   - Line 65: `client.PostAsync(uri, content)` - POST with body
//!   - Line 106: `client.GetStringAsync()` - Simple GET request
//!   - Line 127: TLD domain list for Audible regions
//!   - Line 147-166: Request header setup and validation
//!
//! - **`AaxDecrypter/NetworkFileStream.cs`** - Download implementation:
//!   - Line 169: HttpClient for downloads
//!   - Line 87-96: Request headers dictionary
//!   - Line 96: RequestHeaders property for custom headers
//!   - Resumable downloads with byte range support
//!   - Progress tracking and throttling
//!
//! ## External Dependencies (AudibleApi NuGet Package)
//! - `AudibleApi/Api.cs` - Core API client (external dependency)
//! - `AudibleApi/Authorization/Identity.cs` - OAuth token management
//! - `AudibleApi/EzApiCreator.cs` - Factory for API client creation
//!
//! # Architecture
//!
//! ## Client Structure
//! The `AudibleClient` wraps `reqwest::Client` and provides:
//! - Base URL management per Audible domain (.com, .co.uk, .de, etc.)
//! - Cookie jar for session persistence
//! - Custom headers (User-Agent, Accept, Authorization)
//! - Timeout and connection pooling configuration
//!
//! ## Retry Strategy (Ported from Polly - ApiExtended.cs:70-73)
//! ```csharp
//! // C# Reference: ApiExtended.cs
//! private static AsyncRetryPolicy policy { get; }
//!     = Policy.Handle<Exception>()
//!     .RetryAsync(2);  // 2 retries == 3 total attempts
//! ```
//!
//! Rust implementation:
//! - Maximum 3 attempts (1 initial + 2 retries)
//! - Exponential backoff: 1s, 2s, 4s between retries
//! - Retry on: network errors, 5xx errors, rate limiting (429)
//! - No retry on: 4xx client errors (except 429), auth failures
//!
//! ## Concurrency (ApiExtended.cs:23-24)
//! ```csharp
//! private const int MaxConcurrency = 10;
//! private const int BatchSize = 50;
//! ```
//! - Implement via tokio::sync::Semaphore for rate limiting
//! - Process API requests in batches
//!
//! # Audible API Domains (Cdm.Api.cs:127)
//! ```csharp
//! static readonly string[] TLDs = ["com", "co.uk", "com.au", "com.br",
//!                                   "ca", "fr", "de", "in", "it", "co.jp", "es"];
//! ```

use crate::api::auth::{Account, Locale};
use crate::api::registration_profiles::RegistrationProfile;
use crate::error::{LibationError, Result};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, USER_AGENT};
use reqwest::{Client, Method, Response, StatusCode};
use serde::Serialize;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::sleep;

/// Maximum number of concurrent requests to the Audible API
/// Reference: ApiExtended.cs:23
pub const MAX_CONCURRENCY: usize = 10;

/// Batch size for catalog product requests
/// Reference: ApiExtended.cs:24
pub const BATCH_SIZE: usize = 50;

/// Maximum retry attempts (1 initial + 2 retries = 3 total)
/// Reference: ApiExtended.cs:70-73 (Polly retry policy)
const MAX_RETRY_ATTEMPTS: u32 = 3;

/// Initial retry delay in seconds (exponential backoff: 1s, 2s, 4s)
const INITIAL_RETRY_DELAY_SECS: u64 = 1;

/// Default request timeout in seconds
/// Reference: NetworkFileStream.cs uses HttpClient default (100 seconds)
const DEFAULT_TIMEOUT_SECS: u64 = 30;

/// Supported Audible API domains
/// Reference: Cdm.Api.cs:127
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudibleDomain {
    /// United States - audible.com
    Us,
    /// United Kingdom - audible.co.uk
    Uk,
    /// Australia - audible.com.au
    Au,
    /// Brazil - audible.com.br
    Br,
    /// Canada - audible.ca
    Ca,
    /// France - audible.fr
    Fr,
    /// Germany - audible.de
    De,
    /// India - audible.in
    In,
    /// Italy - audible.it
    It,
    /// Japan - audible.co.jp
    Jp,
    /// Spain - audible.es
    Es,
}

impl AudibleDomain {
    /// Get the domain string for API requests
    /// Reference: Cdm.Api.cs:127
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Us => "audible.com",
            Self::Uk => "audible.co.uk",
            Self::Au => "audible.com.au",
            Self::Br => "audible.com.br",
            Self::Ca => "audible.ca",
            Self::Fr => "audible.fr",
            Self::De => "audible.de",
            Self::In => "audible.in",
            Self::It => "audible.it",
            Self::Jp => "audible.co.jp",
            Self::Es => "audible.es",
        }
    }

    /// Get the TLD component
    pub fn tld(&self) -> &'static str {
        match self {
            Self::Us => "com",
            Self::Uk => "co.uk",
            Self::Au => "com.au",
            Self::Br => "com.br",
            Self::Ca => "ca",
            Self::Fr => "fr",
            Self::De => "de",
            Self::In => "in",
            Self::It => "it",
            Self::Jp => "co.jp",
            Self::Es => "es",
        }
    }

    /// Parse domain from string
    pub fn from_str(domain: &str) -> Option<Self> {
        match domain {
            "audible.com" | "com" => Some(Self::Us),
            "audible.co.uk" | "co.uk" => Some(Self::Uk),
            "audible.com.au" | "com.au" => Some(Self::Au),
            "audible.com.br" | "com.br" => Some(Self::Br),
            "audible.ca" | "ca" => Some(Self::Ca),
            "audible.fr" | "fr" => Some(Self::Fr),
            "audible.de" | "de" => Some(Self::De),
            "audible.in" | "in" => Some(Self::In),
            "audible.it" | "it" => Some(Self::It),
            "audible.co.jp" | "co.jp" => Some(Self::Jp),
            "audible.es" | "es" => Some(Self::Es),
            _ => None,
        }
    }

    /// Get API base URL (https://api.{domain})
    /// Reference: Cdm.Api.cs:141
    pub fn api_url(&self) -> String {
        format!("https://api.{}", self.as_str())
    }
}

/// Configuration for AudibleClient
/// Provides a builder pattern for client customization
#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub domain: AudibleDomain,
    pub timeout: Duration,
    pub max_retries: u32,
    pub user_agent: String,
    pub enable_cookies: bool,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            domain: AudibleDomain::Us,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            max_retries: MAX_RETRY_ATTEMPTS,
            // How we identify to `api.audible.com` (`client_profiles`, so it can change
            // without a release). The compiled value is a capture of the official
            // Android app (com.audible.application 26.34.07) on 2026-09-03. The licence
            // response carries `vary: User-Agent`, so Audible does vary behaviour on it —
            // announcing ourselves as "Libation/… (rust-core)" was, at best, unwise
            // while Libation users were being throttled.
            user_agent: crate::client_profiles::current().audible_api_user_agent,
            // The official app sends no cookies on any api.audible.com request
            // (verified by capture), and a cookie jar is one more way to look unlike it.
            enable_cookies: false,
        }
    }
}

impl ClientConfig {
    /// The default configuration, identifying as the app `account` is registered as.
    fn for_account(account: &Account) -> Self {
        let mut config = Self::default();
        if let Some(identity) = &account.identity {
            config.user_agent = crate::client_profiles::current()
                .audible_user_agent(identity.registration_profile().family());
        }
        config
    }

    pub fn builder() -> ClientConfigBuilder {
        ClientConfigBuilder::new()
    }
}

/// Builder for ClientConfig
#[derive(Debug)]
pub struct ClientConfigBuilder {
    config: ClientConfig,
}

impl ClientConfigBuilder {
    pub fn new() -> Self {
        Self {
            config: ClientConfig::default(),
        }
    }

    pub fn domain(mut self, domain: AudibleDomain) -> Self {
        self.config.domain = domain;
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.config.timeout = timeout;
        self
    }

    pub fn max_retries(mut self, max_retries: u32) -> Self {
        self.config.max_retries = max_retries;
        self
    }

    pub fn user_agent<S: Into<String>>(mut self, user_agent: S) -> Self {
        self.config.user_agent = user_agent.into();
        self
    }

    pub fn enable_cookies(mut self, enable: bool) -> Self {
        self.config.enable_cookies = enable;
        self
    }

    pub fn build(self) -> ClientConfig {
        self.config
    }
}

/// Main HTTP client for Audible API
///
/// This client handles:
/// - Authentication via OAuth tokens (access_token, refresh_token)
/// - Automatic token refresh on 401 responses
/// - Retry logic with exponential backoff
/// - Rate limiting and concurrency control
/// - Cookie management for session persistence
///
/// # Reference Implementation
/// Based on C# `ApiExtended` class from AudibleUtilities/ApiExtended.cs
///
/// # Example
/// ```rust,no_run
/// use rust_core::api::client::{AudibleClient, AudibleDomain};
/// use rust_core::api::auth::Account;
///
/// # async fn example() -> rust_core::error::Result<()> {
/// let account = Account::new("user@example.com".to_string())?;
/// let client = AudibleClient::new(account)?;
///
/// // GET request
/// let response: serde_json::Value = client.get("/1.0/library").await?;
///
/// // POST request with JSON body
/// let body = serde_json::json!({ "key": "value" });
/// let response: serde_json::Value = client.post("/1.0/endpoint", body).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct AudibleClient {
    /// Underlying HTTP client
    client: Client,
    /// Account information with authentication tokens
    account: Arc<Mutex<Account>>,
    /// API base URL of the store this client reads (e.g., https://api.audible.co.uk):
    /// library, catalogue, content metadata, licences, DELETE. The identity's own
    /// marketplace unless built with [`AudibleClient::for_store`].
    base_url: String,
    /// The marketplace `base_url` belongs to.
    store: Locale,
    /// API base URL of the marketplace that registered the identity. Requests that
    /// prove who the caller is go here whatever the store (AudibleApi 05e55be:
    /// `Locale` vs `StoreLocale`): signed customer information. Token refresh and
    /// registration use the identity's Amazon host (`auth.rs`), activation bytes
    /// `www.audible.com`; none of them goes through `base_url`.
    identity_base_url: String,
    /// `store` is the identity's own marketplace.
    at_home: bool,
    /// Client configuration
    config: ClientConfig,
    /// Semaphore for concurrency control
    /// Reference: ApiExtended.cs:23 (MaxConcurrency = 10)
    semaphore: Arc<Semaphore>,
    /// Where a token refreshed after a 401 is saved. `None` keeps it in memory only
    /// (read it back through [`AudibleClient::account`]).
    token_store: Option<SqlitePool>,
    /// Whether a 401 on a bearer request refreshes the token and retries once. Off for
    /// [`AudibleClient::single_attempt`] clients.
    refresh_on_401: bool,
}

/// How a request authenticates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthMode {
    /// `x-amz-access-token`. A 401 refreshes the token once.
    Bearer,
    /// ADP signature; the access token is neither sent nor required, and refreshing it
    /// can't fix a 401.
    Signed,
    /// No credentials and no device headers at all (AudibleApi
    /// `AdHocNonAuthenticatedGetAsync`). A 401 is returned as is.
    Anonymous,
}

/// Retries of a licence request that provably never reached Audible (Libation 3c99a914:
/// `LicenseRequestMaxRetries`).
const LICENCE_TRANSPORT_RETRIES: u32 = 2;

/// A 401 on a token this process minted less than this long ago is not fixed by
/// minting another; the request is reported as refused instead.
///
/// How such a 401 is classified (and a 401 that persists after a successful refresh):
/// `ApiRequestFailed { status_code: 401 }`, i.e. `error_code()` = `internal`, not
/// `auth_expired`. Amazon has just issued a working token for this refresh token, so
/// the credential is alive and "sign in again" (which the app, Kotlin and the server
/// all take `auth_expired` to mean, and the server acts on by parking the account)
/// would not fix it; what is refused is this request or endpoint. A credential that
/// really is dead never gets this far: its refresh token is refused at `/auth/token`,
/// and that is `AuthenticationFailed` (`auth_expired`), as is a missing access token.
const FRESH_TOKEN_GRACE_SECS: i64 = 60;

/// The ADP signature headers of a signed request. A value that isn't a valid header (an
/// ADP token with a control character, say) is an error: dropped silently, the request
/// would go out unsigned and unauthenticated, and fail as a confusing sign-in error.
fn signature_header_map(signature: &crate::api::signing::AdpSignature) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (name, value) in signature.headers() {
        let value = HeaderValue::from_str(&value).map_err(|e| {
            LibationError::InvalidState(format!("Invalid {name} header value for signing: {e}"))
        })?;
        map.insert(name, value);
    }
    Ok(map)
}

impl AudibleClient {
    /// Create a new AudibleClient with default configuration
    ///
    /// # Reference
    /// Based on `ApiExtended.CreateAsync()` - ApiExtended.cs:29-68
    ///
    /// # Arguments
    /// * `account` - Account with valid authentication tokens
    ///
    /// # Errors
    /// Returns error if:
    /// - Account is missing required fields (account_id, locale)
    /// - HTTP client cannot be built
    /// - Authentication tokens are invalid or expired
    pub fn new(account: Account) -> Result<Self> {
        let config = ClientConfig::for_account(&account);
        Self::with_config(account, config)
    }

    /// Create a new AudibleClient with custom configuration
    ///
    /// # Arguments
    /// * `account` - Account with valid authentication tokens
    /// * `config` - Client configuration (timeout, retries, domain, etc.)
    ///
    /// # Errors
    /// Returns error if HTTP client cannot be built
    pub fn with_config(account: Account, config: ClientConfig) -> Result<Self> {
        // Validate account fields
        // Reference: ApiExtended.cs:31-33 (ArgumentValidator checks)
        if account.account_id.is_empty() {
            return Err(LibationError::MissingRequiredField(
                "account_id".to_string(),
            ));
        }

        // Build HTTP client with configuration
        // Reference: Cdm.Api.cs:46, NetworkFileStream.cs:169
        let mut headers = HeaderMap::new();
        headers.insert(
            USER_AGENT,
            HeaderValue::from_str(&config.user_agent)
                .map_err(|e| LibationError::InvalidInput(format!("Invalid user agent: {}", e)))?,
        );
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

        let mut client_builder = Client::builder()
            .timeout(config.timeout)
            .default_headers(headers)
            .pool_max_idle_per_host(10) // Connection pooling
            .pool_idle_timeout(Duration::from_secs(90));

        // Enable cookie store if configured
        // Reference: NetworkFileStream.cs:29 (RequestHeaders for cookies)
        if config.enable_cookies {
            client_builder = client_builder.cookie_store(true);
        }

        let client = client_builder.build()?;

        // Determine base URL from account locale or config domain
        // Reference: Cdm.Api.cs:141 (api.audible.{tld})
        let (store, base_url) = if let Some(ref identity) = account.identity {
            (
                identity.locale.clone(),
                format!("https://api.{}", identity.locale.domain),
            )
        } else {
            let locale = Locale::all()
                .into_iter()
                .find(|l| l.domain == config.domain.as_str())
                .unwrap_or_else(Locale::us);
            (locale, config.domain.api_url())
        };

        let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENCY));

        Ok(Self {
            client,
            account: Arc::new(Mutex::new(account)),
            identity_base_url: base_url.clone(),
            base_url,
            store,
            at_home: true,
            config,
            semaphore,
            token_store: None,
            refresh_on_401: true,
        })
    }

    /// A client that reads `store`'s marketplace with this account's tokens.
    ///
    /// `store` is a marketplace name or country code ([`Locale::canonical_code`]);
    /// `None`, or the account's own marketplace, is exactly [`AudibleClient::new`].
    /// Otherwise library, catalogue, content metadata, licence and DELETE requests go
    /// to the store's API host, while everything that proves identity stays on the
    /// marketplace that registered it: token refresh and signed customer information
    /// (registration, `/user/profile` and activation bytes never use this client).
    /// The `session-id` cookie belongs to the home marketplace's session and is sent
    /// only there.
    ///
    /// Port of `Api(identityMaintainer, storeLocale)` (AudibleApi 05e55be) and
    /// `ApiExtended.CreateAsync(..., storeLocale)` (Libation 14.0.0 #1983).
    pub fn for_store(account: Account, store: Option<&str>) -> Result<Self> {
        let home = account
            .locale()
            .and_then(|locale| Locale::canonical_code(&locale.country_code));
        Self::new(account)?.at_store(home, store)
    }

    /// The client for requests about one of the account's books (licence, content
    /// metadata, remove-from-library, podcast episodes): its store is the one the book
    /// was scanned from (`BookAccounts.marketplace`, [`book_link_store`]); a link with
    /// no store, or no link, means the identity's home store. Tokens refreshed after a
    /// 401 are saved to `pool`.
    ///
    /// [`book_link_store`]: crate::storage::queries::book_link_store
    pub async fn for_book(pool: &SqlitePool, account: Account, asin: &str) -> Result<Self> {
        let store =
            crate::storage::queries::book_link_store(pool, &account.account_id, asin).await?;
        #[allow(unused_mut)]
        let mut client = Self::for_link_store(account, store.as_deref())?;
        #[cfg(test)]
        if let Some(url) = test_support::store_url(&client.store.country_code) {
            client = client.with_base_url(&url);
        }
        Ok(client.with_token_store(pool.clone()))
    }

    /// [`Self::for_store`] for a store read back from the database: one that is no
    /// known marketplace (a corrupt or hand-edited row) falls back to the home store
    /// with a warning rather than failing every request about the book.
    pub fn for_link_store(account: Account, store: Option<&str>) -> Result<Self> {
        if let Some(name) = store.filter(|name| Locale::canonical_code(name.trim()).is_none()) {
            log::warn!(
                "Unknown Audible marketplace '{name}' recorded for account {}; using its home store",
                account.account_id
            );
            return Self::new(account);
        }
        Self::for_store(account, store)
    }

    /// Re-target a freshly built (home) client at `store`; see [`Self::for_store`].
    fn at_store(mut self, home: Option<&'static str>, store: Option<&str>) -> Result<Self> {
        let Some(name) = store.map(str::trim).filter(|name| !name.is_empty()) else {
            return Ok(self);
        };
        let code = Locale::canonical_code(name).ok_or_else(|| {
            LibationError::InvalidInput(format!("Unknown Audible marketplace '{name}'"))
        })?;
        if home == Some(code) {
            return Ok(self);
        }
        let locale = Locale::from_country_code(code).ok_or_else(|| {
            LibationError::InternalError(format!("No locale for marketplace '{code}'"))
        })?;
        self.base_url = locale.api_url();
        self.store = locale;
        self.at_home = false;
        Ok(self)
    }

    /// The marketplace this client reads.
    pub fn store(&self) -> &Locale {
        &self.store
    }

    /// Whether this client reads the identity's own marketplace.
    pub fn is_home_store(&self) -> bool {
        self.at_home
    }

    /// What a library link records as its store (`BookAccounts.marketplace`): `None`
    /// for the account's home marketplace, else the store's country code.
    pub fn link_marketplace(&self) -> Option<String> {
        (!self.at_home).then(|| self.store.country_code.clone())
    }

    /// Another client for the same account (its current tokens), configuration and
    /// token store, reading `store`.
    pub(crate) async fn sibling_for_store(&self, store: &Locale) -> Result<Self> {
        let account = self.account.lock().await.clone();
        let home = account
            .locale()
            .and_then(|locale| Locale::canonical_code(&locale.country_code));
        let mut client = Self::with_config(account, self.config.clone())?
            .at_store(home, Some(&store.country_code))?;
        client.token_store = self.token_store.clone();
        client.refresh_on_401 = self.refresh_on_401;
        #[cfg(test)]
        {
            if let Some(url) = test_support::store_url(&store.country_code) {
                client.base_url = url;
                client.identity_base_url = self.identity_base_url.clone();
            } else if client.at_home && self.at_home {
                client.base_url = self.base_url.clone();
                client.identity_base_url = self.identity_base_url.clone();
            }
        }
        Ok(client)
    }

    /// Send every request exactly once: no retry after a 5xx or a network error, and no
    /// token refresh after a 401 (the 401 is returned as an error). For requests that
    /// only ask a question, such as the marketplace probe, where a store that refuses
    /// should cost one request and say nothing about the token.
    pub fn single_attempt(mut self) -> Self {
        self.config.max_retries = 1;
        self.refresh_on_401 = false;
        self
    }

    /// Save tokens refreshed after a 401 to this database (only the account row's tokens
    /// change). Without it, a refresh lives only as long as this client, and the caller
    /// must save [`AudibleClient::account`] itself or the next client refreshes again.
    pub fn with_token_store(mut self, pool: SqlitePool) -> Self {
        self.token_store = Some(pool);
        self
    }

    /// Create a builder for custom client configuration
    pub fn builder() -> ClientConfigBuilder {
        ClientConfig::builder()
    }

    /// Get the API base URL
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Point the client's store at another host, e.g. a local test server. A home
    /// client's identity host moves with it, as both are the same host there.
    #[cfg(test)]
    pub(crate) fn with_base_url(mut self, base_url: &str) -> Self {
        self.base_url = base_url.to_string();
        if self.at_home {
            self.identity_base_url = base_url.to_string();
        }
        self
    }

    /// Point the identity host (signed customer information) at a test server.
    #[cfg(test)]
    pub(crate) fn with_identity_base_url(mut self, base_url: &str) -> Self {
        self.identity_base_url = base_url.to_string();
        self
    }

    /// Perform a GET request
    ///
    /// # Arguments
    /// * `endpoint` - API endpoint path (e.g., "/1.0/library")
    ///
    /// # Returns
    /// Deserialized JSON response of type `T`
    ///
    /// # Errors
    /// Returns error if request fails or response cannot be deserialized
    pub async fn get<T>(&self, endpoint: &str) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
    {
        self.request(Method::GET, endpoint, None::<&()>).await
    }

    /// Perform a GET request with query parameters
    ///
    /// # Arguments
    /// * `endpoint` - API endpoint path
    /// * `query` - Query parameters as key-value pairs
    ///
    /// # Returns
    /// Deserialized JSON response of type `T`
    pub async fn get_with_query<T, Q>(&self, endpoint: &str, query: &Q) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
        Q: Serialize,
    {
        let url = format!("{}{}", self.base_url, endpoint);
        self.request_with_retry(|client, headers| client.get(&url).query(query).headers(headers))
            .await
    }

    /// GET with query parameters, also returning the response headers (e.g.
    /// `Total-Count` on `/1.0/library`, AudibleApi `Api.Library.GetItemsCountAsync`).
    /// Same authentication, retries and error handling as [`Self::get_with_query`].
    pub async fn get_with_headers<T, Q>(&self, endpoint: &str, query: &Q) -> Result<(T, HeaderMap)>
    where
        T: serde::de::DeserializeOwned,
        Q: Serialize,
    {
        let url = format!("{}{}", self.base_url, endpoint);
        self.request_with_retry_full(AuthMode::Bearer, |client, headers| {
            client.get(&url).query(query).headers(headers)
        })
        .await
    }

    /// GET with no credentials: no access token, no signature, no device or session
    /// headers. For public endpoints such as `/1.0/content/{asin}/metadata`, which
    /// upstream reads with `AdHocNonAuthenticatedGetAsync` (AudibleApi
    /// `ApiUnauthenticated.Content.cs`). Retries like [`Self::get_with_query`]; a 401
    /// is returned as is (there is no token to refresh).
    pub async fn get_unauthenticated<T, Q>(&self, endpoint: &str, query: &Q) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
        Q: Serialize,
    {
        let url = format!("{}{}", self.base_url, endpoint);
        self.request_with_retry_as(AuthMode::Anonymous, |client, headers| {
            client.get(&url).query(query).headers(headers)
        })
        .await
    }

    /// GET an endpoint that will not accept the bearer token, signing the request with
    /// the device key instead.
    ///
    /// `/1.0/customer/information` and `/license/token` answer a bearer token with
    /// `{"message":"Request could not be authenticated"}`; the reference client signs
    /// every request this way. See [`crate::api::signing`].
    ///
    /// Sent to the identity's own marketplace whatever the store: what it asks is who
    /// the caller is, not what a store holds.
    pub async fn get_signed<T, Q>(&self, endpoint: &str, query: &Q) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
        Q: Serialize,
    {
        let url = format!("{}{}", self.identity_base_url, endpoint);

        // Sign exactly what the server will see: path plus the encoded query string.
        let query_string = serde_urlencoded::to_string(query).map_err(|e| {
            LibationError::InvalidInput(format!("Could not encode query for signing: {e}"))
        })?;
        let signed_path = if query_string.is_empty() {
            endpoint.to_string()
        } else {
            format!("{endpoint}?{query_string}")
        };

        let (adp_token, private_key) = {
            let account = self.account.lock().await;
            let identity = account.identity.as_ref().ok_or_else(|| {
                LibationError::InvalidInput("Account is not signed in".to_string())
            })?;
            (
                identity.adp_token.clone(),
                identity.device_private_key.clone(),
            )
        };

        let signature = crate::api::signing::sign_request(
            "GET",
            &signed_path,
            "",
            &adp_token,
            &private_key,
            chrono::Utc::now(),
        )?;
        let signature_headers = signature_header_map(&signature)?;

        self.request_with_retry_as(AuthMode::Signed, move |client, mut headers| {
            // A signed request authenticates by signature; leaving the access token on it
            // is what the reference deliberately does not do.
            headers.remove(AUTHORIZATION);
            headers.remove("x-amz-access-token");
            headers.extend(signature_headers.clone());
            client.get(&url).query(query).headers(headers)
        })
        .await
    }

    /// DELETE `endpoint` (path only, no query), authenticated as AudibleApi's
    /// `AdHocAuthenticatedRequestAsync` does: ADP-signed (`DELETE\n{path}\n{date}\n\n{adp}`)
    /// when the account has its device key and ADP token, otherwise with the access token
    /// (accounts added before those were stored can't sign). Retries like the GETs; a
    /// DELETE is idempotent.
    pub async fn delete<T>(&self, endpoint: &str) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
    {
        let url = format!("{}{}", self.base_url, endpoint);
        let signing_keys = {
            let account = self.account.lock().await;
            account
                .identity
                .as_ref()
                .filter(|i| !i.adp_token.trim().is_empty() && !i.device_private_key.trim().is_empty())
                .map(|i| (i.adp_token.clone(), i.device_private_key.clone()))
        };

        let Some((adp_token, private_key)) = signing_keys else {
            return self
                .request_with_retry(|client, headers| client.delete(&url).headers(headers))
                .await;
        };

        let signature = crate::api::signing::sign_request(
            "DELETE",
            endpoint,
            "",
            &adp_token,
            &private_key,
            chrono::Utc::now(),
        )?;
        let signature_headers = signature_header_map(&signature)?;
        self.request_with_retry_as(AuthMode::Signed, move |client, mut headers| {
            headers.remove(AUTHORIZATION);
            headers.remove("x-amz-access-token");
            headers.extend(signature_headers.clone());
            client.delete(&url).headers(headers)
        })
        .await
    }

    /// Perform a POST request with JSON body
    ///
    /// # Reference
    /// Based on Cdm.Api.cs:65 (`client.PostAsync()`)
    ///
    /// # Arguments
    /// * `endpoint` - API endpoint path
    /// * `body` - Request body to serialize as JSON
    ///
    /// # Returns
    /// Deserialized JSON response of type `T`
    pub async fn post<T, B>(&self, endpoint: &str, body: B) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
        B: Serialize,
    {
        self.request(Method::POST, endpoint, Some(body)).await
    }

    /// POST once, with no retry.
    ///
    /// `request_with_retry` re-sends on 5xx and on a 401-after-refresh, which is right
    /// for idempotent reads and wrong for a download licence: one tap became up to three
    /// licence requests, and Audible throttles an account that asks too often. Use this
    /// for anything Audible counts.
    ///
    /// The one exception (Libation 3c99a914): when the request provably never reached
    /// Audible — DNS, TCP connect or TLS handshake failed — it is sent again, at most
    /// [`LICENCE_TRANSPORT_RETRIES`] times after a short pause. Nothing else is re-sent:
    /// - a timeout, or a connection that broke after the request was written, may
    ///   fire after Audible counted the request (upstream doesn't retry timeouts
    ///   either: .NET raises them as `TaskCanceledException`, which it excludes);
    /// - once a status line arrived Audible has answered, so any HTTP status (429 and
    ///   5xx included) and any answer (granted, denied, throttled) is returned as is,
    ///   and a body that breaks off after a 2xx is a transient network error, not a
    ///   reason to ask for another licence.
    pub async fn post_once<T, B>(&self, endpoint: &str, body: B) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
        B: Serialize,
    {
        self.post_once_keeping_error_body(endpoint, body)
            .await
            .map_err(|failure| failure.error)
    }

    /// [`Self::post_once`], also handing back the body of an HTTP error status, for a
    /// caller that reads structure from it (the licence request: a 4xx can carry the same
    /// `license_denial_reasons` a 200 does).
    pub(crate) async fn post_once_keeping_error_body<T, B>(
        &self,
        endpoint: &str,
        body: B,
    ) -> std::result::Result<T, OnceFailure>
    where
        T: serde::de::DeserializeOwned,
        B: Serialize,
    {
        let url = format!("{}{}", self.base_url, endpoint);
        let headers = self.build_auth_headers(AuthMode::Bearer).await?;
        let _permit = self.semaphore.acquire().await.map_err(|e| {
            LibationError::InternalError(format!("Semaphore acquire failed: {}", e))
        })?;

        let mut attempt = 0;
        loop {
            let transport_failure = match self
                .client
                .post(&url)
                .json(&body)
                .headers(headers.clone())
                .send()
                .await
            {
                Ok(response) if !response.status().is_success() => {
                    let (error, error_body) = self.error_and_body(response).await;
                    return Err(OnceFailure { error, error_body: Some(error_body) });
                }
                Ok(response) => {
                    let status = response.status().as_u16();
                    return match response.text().await {
                        Ok(text) => Ok(parse_json_body(&text, status, endpoint, false)?),
                        Err(e) => Err(LibationError::NetworkError {
                            message: format!(
                                "Audible answered {endpoint} (HTTP {status}) but the response broke off: {e}. \
                                 Not sent again: Audible has already counted the request."
                            ),
                            is_transient: true,
                        }
                        .into()),
                    };
                }
                Err(e) if request_never_left(&e) => e.to_string(),
                Err(e) => {
                    // A timeout or a connection lost mid-request: Audible may have
                    // received it. Transient for the caller, but never re-sent here.
                    return Err(LibationError::NetworkError {
                        message: format!("Request to {endpoint} failed: {e}"),
                        is_transient: e.is_timeout() || e.is_request() || e.is_body(),
                    }
                    .into());
                }
            };

            if attempt >= LICENCE_TRANSPORT_RETRIES {
                return Err(LibationError::NetworkError {
                    message: format!(
                        "Request to {endpoint} failed after {} attempts: {transport_failure}",
                        attempt + 1
                    ),
                    is_transient: true,
                }
                .into());
            }
            attempt += 1;
            eprintln!(
                "Request to {endpoint} could not be sent ({transport_failure}); retry {attempt}/{LICENCE_TRANSPORT_RETRIES}"
            );
            // Libation: 250 ms × attempt.
            sleep(Duration::from_millis(250 * u64::from(attempt))).await;
        }
    }

    /// Perform a POST request with form data
    ///
    /// # Arguments
    /// * `endpoint` - API endpoint path
    /// * `form` - Form data as key-value pairs
    ///
    /// # Returns
    /// Deserialized JSON response of type `T`
    pub async fn post_form<T>(&self, endpoint: &str, form: &HashMap<String, String>) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
    {
        let url = format!("{}{}", self.base_url, endpoint);
        self.request_with_retry(|client, headers| client.post(&url).headers(headers).form(form))
            .await
    }

    /// Generic HTTP request with automatic token refresh and retry logic
    ///
    /// # Reference
    /// - Retry policy: ApiExtended.cs:70-73 (Polly library)
    /// - Token refresh: Need to implement in auth.rs
    ///
    /// # Arguments
    /// * `method` - HTTP method (GET, POST, etc.)
    /// * `endpoint` - API endpoint path
    /// * `body` - Optional request body
    ///
    /// # Returns
    /// Deserialized JSON response of type `T`
    ///
    /// # Errors
    /// Returns error if all retry attempts fail
    async fn request<T, B>(&self, method: Method, endpoint: &str, body: Option<B>) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
        B: Serialize,
    {
        let url = format!("{}{}", self.base_url, endpoint);

        self.request_with_retry(|client, headers| {
            let mut req_builder = client.request(method.clone(), &url).headers(headers);

            if let Some(ref b) = body {
                req_builder = req_builder.json(b);
            }

            req_builder
        })
        .await
    }

    /// Execute request with retry logic and exponential backoff
    ///
    /// # Reference
    /// Based on ApiExtended.cs:70-73 (Polly retry policy - 2 retries = 3 total)
    ///
    /// Retry strategy:
    /// - Attempt 1: Immediate
    /// - Attempt 2: After 1 second
    /// - Attempt 3: After 2 seconds (total 3 seconds)
    /// - Max attempts: 3
    ///
    /// Retries on:
    /// - Network errors (connection timeout, DNS failure)
    /// - 5xx server errors (temporary server issues)
    /// - 429 Rate Limiting (with respect to Retry-After header)
    /// - 401 Unauthorized (attempt token refresh once)
    ///
    /// No retry on:
    /// - 4xx client errors (except 401, 429)
    /// - Successful responses (2xx)
    async fn request_with_retry<T, F>(&self, request_builder: F) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
        F: Fn(&Client, HeaderMap) -> reqwest::RequestBuilder,
    {
        self.request_with_retry_as(AuthMode::Bearer, request_builder)
            .await
    }

    async fn request_with_retry_as<T, F>(&self, mode: AuthMode, request_builder: F) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
        F: Fn(&Client, HeaderMap) -> reqwest::RequestBuilder,
    {
        self.request_with_retry_full(mode, request_builder)
            .await
            .map(|(body, _headers)| body)
    }

    /// The retry loop; returns the parsed body and the successful response's headers.
    async fn request_with_retry_full<T, F>(
        &self,
        mode: AuthMode,
        request_builder: F,
    ) -> Result<(T, HeaderMap)>
    where
        T: serde::de::DeserializeOwned,
        F: Fn(&Client, HeaderMap) -> reqwest::RequestBuilder,
    {
        let mut attempts = 0;
        let mut last_error = None;

        // Acquire semaphore permit for concurrency control
        // Reference: ApiExtended.cs:91 (semaphore.WaitAsync())
        let _permit = self.semaphore.acquire().await.map_err(|e| {
            LibationError::InternalError(format!("Semaphore acquire failed: {}", e))
        })?;

        while attempts < self.config.max_retries {
            attempts += 1;

            // Get fresh headers with current auth token
            let headers = match self.build_auth_headers(mode).await {
                Ok(h) => h,
                Err(e) => {
                    last_error = Some(e);
                    break; // Auth error - don't retry
                }
            };
            let sent_token = headers
                .get("x-amz-access-token")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);

            // Build and send request
            let request = request_builder(&self.client, headers).build()?;

            match self.client.execute(request).await {
                Ok(response) => {
                    let status = response.status();

                    match status {
                        // Success - parse and return response
                        s if s.is_success() => {
                            return self.handle_success_response(response).await;
                        }

                        // 401 Unauthorized - try token refresh once. A refresh failure
                        // keeps its own classification: an unreachable token endpoint
                        // is transient, only a refused refresh token means "sign in".
                        // A 401 that refreshing can't fix (or that survives the retry)
                        // is ApiRequestFailed{401}: see FRESH_TOKEN_GRACE_SECS.
                        StatusCode::UNAUTHORIZED
                            if attempts == 1 && mode == AuthMode::Bearer && self.refresh_on_401 =>
                        {
                            let Some(sent_token) = sent_token.as_deref() else {
                                return self.handle_error_response(response).await;
                            };
                            if self.refresh_tokens(sent_token).await? {
                                continue; // Retry with the new token
                            }
                            return self.handle_error_response(response).await;
                        }

                        // 429 Rate Limiting - respect Retry-After header
                        StatusCode::TOO_MANY_REQUESTS => {
                            let retry_after = self.extract_retry_after(&response);
                            return Err(LibationError::RateLimitExceeded {
                                retry_after_seconds: retry_after,
                                endpoint: self.extract_endpoint_from_url(response.url().as_str()),
                            });
                        }

                        // 5xx Server Error - retry with backoff
                        s if s.is_server_error() && attempts < self.config.max_retries => {
                            let endpoint = self.extract_endpoint_from_url(response.url().as_str());
                            let error_body = response.text().await.unwrap_or_default();
                            last_error = Some(LibationError::api_failed(
                                format!("Server error: {}", body_summary(&error_body)),
                                Some(status.as_u16()),
                                Some(endpoint),
                            ));

                            // Exponential backoff: 1s, 2s, 4s...
                            let delay = Duration::from_secs(
                                INITIAL_RETRY_DELAY_SECS * 2_u64.pow(attempts - 1),
                            );
                            sleep(delay).await;
                            continue;
                        }

                        // Other errors - don't retry
                        _ => {
                            return self.handle_error_response(response).await;
                        }
                    }
                }

                // Network error - retry with backoff
                Err(e)
                    if attempts < self.config.max_retries
                        && self.is_retryable_network_error(&e) =>
                {
                    last_error = Some(LibationError::network_error(
                        format!("Network request failed: {}", e),
                        true,
                    ));

                    let delay =
                        Duration::from_secs(INITIAL_RETRY_DELAY_SECS * 2_u64.pow(attempts - 1));
                    sleep(delay).await;
                    continue;
                }

                // Non-retryable network error
                Err(e) => {
                    return Err(LibationError::network_error(
                        format!("Network request failed: {}", e),
                        false,
                    ));
                }
            }
        }

        // All retries exhausted
        Err(
            last_error.unwrap_or_else(|| LibationError::ApiRequestFailed {
                message: format!("Request failed after {} attempts", attempts),
                status_code: None,
                endpoint: None,
            }),
        )
    }

    /// Build authentication headers from account tokens
    ///
    /// # Reference
    /// Based on Cdm.Api.cs:162-163 (Add headers to request)
    async fn build_auth_headers(&self, mode: AuthMode) -> Result<HeaderMap> {
        let account = self.account.lock().await;
        let mut headers = HeaderMap::new();
        if mode == AuthMode::Anonymous {
            return Ok(headers);
        }

        if let Some(ref identity) = account.identity {
            if mode == AuthMode::Bearer {
                // AudibleApi da6f39f: never present an empty token. An empty or bare
                // "Atna|" token is what a half-written identity holds, and sending it
                // only earns a 401 that no refresh can fix without a refresh token.
                if !has_usable_access_token(&identity.access_token.token) {
                    return Err(LibationError::auth_failed(
                        "No access token is stored for this account. Sign in again.",
                        Some(account.account_id.clone()),
                    ));
                }

                // `x-amz-access-token`, not `Authorization: Bearer`. The official app
                // sends only this header (30/30 requests in the capture; zero
                // Authorization headers), and the licence endpoint's only observed
                // working form is this one. Bearer has worked historically and may
                // still, but there is no reason to keep presenting a shape no real
                // client sends.
                headers.insert(
                    "x-amz-access-token",
                    HeaderValue::from_str(&identity.access_token.token).map_err(|e| {
                        LibationError::InvalidInput(format!("Invalid auth token: {}", e))
                    })?,
                );
            }

            // Device identity, as the app this account is registered as presents it. The
            // iPhone app's requests carry neither header (mkb79/Audible).
            if let profile @ RegistrationProfile::Android(app) = &identity.registration_profile() {
                headers.insert(
                    "x-device-type-id",
                    HeaderValue::from_static(profile.family().device_type()),
                );
                headers.insert(
                    "x-adp-sw",
                    HeaderValue::from_str(&app.app_version).map_err(|e| {
                        LibationError::InvalidInput(format!("Invalid app version: {}", e))
                    })?,
                );
            }

            // `session-id` ties the request to the Amazon session the account was
            // registered through. The official app sends it on every API call; we are
            // handed one in `website_cookies` at registration and have never used it.
            // That session is the home marketplace's, so another store never gets it.
            if self.at_home {
                if let Some(session_id) = identity.cookies.get("session-id") {
                    if let Ok(value) = HeaderValue::from_str(session_id) {
                        headers.insert("session-id", value);
                    }
                }
            }
        }

        Ok(headers)
    }

    /// Handle successful HTTP response: its parsed body and its headers.
    async fn handle_success_response<T>(&self, response: Response) -> Result<(T, HeaderMap)>
    where
        T: serde::de::DeserializeOwned,
    {
        let status = response.status();
        let url = response.url().clone();
        let headers = response.headers().clone();

        // Get response text first so we can log it on parse error. A body that breaks
        // off is the network's doing, not a malformed answer.
        let response_text = response.text().await.map_err(|e| LibationError::NetworkError {
            message: format!(
                "The response from {} (HTTP {}) broke off: {}",
                url.path(),
                status.as_u16(),
                e
            ),
            is_transient: true,
        })?;

        parse_json_body(&response_text, status.as_u16(), url.path(), true)
            .map(|body| (body, headers))
    }

    /// Handle error HTTP response
    async fn handle_error_response<T>(&self, response: Response) -> Result<T> {
        Err(self.error_and_body(response).await.0)
    }

    /// The error for an HTTP error status, and the body it came with.
    async fn error_and_body(&self, response: Response) -> (LibationError, String) {
        let status = response.status().as_u16();
        let url = response.url().clone();
        let error_body = response.text().await.unwrap_or_default();
        let endpoint = self.extract_endpoint_from_url(url.as_str());

        // 401 and 429 carry their meaning in the status (callers map them to "sign in
        // again" and "throttled"), so a web page there only improves the message.
        if !matches!(status, 401 | 429) {
            if let Some(page) = html_page_error(&error_body, status, url.path()) {
                return (page, error_body);
            }
        }

        let error = LibationError::api_failed(
            format!("API request failed: {}", body_summary(&error_body)),
            Some(status),
            Some(endpoint),
        );
        (error, error_body)
    }

    /// Check if a network error is retryable
    ///
    /// Reference: ApiExtended.cs:70 (Policy.Handle<Exception>() - retries all exceptions)
    fn is_retryable_network_error(&self, error: &reqwest::Error) -> bool {
        error.is_timeout() || error.is_connect() || error.is_request()
    }

    /// Extract retry-after delay from response headers (in seconds)
    fn extract_retry_after(&self, response: &Response) -> u64 {
        response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(60) // Default to 60 seconds
    }

    /// Extract endpoint path from full URL
    fn extract_endpoint_from_url(&self, url: &str) -> String {
        url.strip_prefix(&self.base_url)
            .or_else(|| url.strip_prefix(&self.identity_base_url))
            .unwrap_or(url)
            .to_string()
    }

    /// Refresh the access token after `rejected_token` drew a 401.
    ///
    /// Returns `Ok(true)` when a different token is now in place (retry the request),
    /// `Ok(false)` when refreshing can't help: the rejected token was minted moments ago,
    /// so the 401 is about the request, not the token. Single-flight per account (see
    /// `auth::refresh_identity_single_flight`): if another task already replaced the
    /// rejected token, that token is used and `/auth/token` is not called.
    ///
    /// The new tokens go into this client's account; with a token store they are also
    /// saved to the account row. Errors keep their classification: a refused refresh
    /// token is `AuthenticationFailed` (`auth_expired`), an unreachable or overloaded
    /// token endpoint stays transient (`network`).
    async fn refresh_tokens(&self, rejected_token: &str) -> Result<bool> {
        let (account_id, mut identity) = {
            let account = self.account.lock().await;
            let identity = account.identity.clone().ok_or_else(|| {
                LibationError::auth_failed(
                    "Account is not signed in",
                    Some(account.account_id.clone()),
                )
            })?;
            (account.account_id.clone(), identity)
        };

        if let Some(minted) = crate::api::auth::refreshed_at(
            &account_id,
            &identity.device_serial_number,
            rejected_token,
        ) {
            if chrono::Utc::now() - minted < chrono::Duration::seconds(FRESH_TOKEN_GRACE_SECS) {
                return Ok(false);
            }
        }

        crate::api::auth::refresh_identity_single_flight(&account_id, &mut identity, |current| {
            current.token == rejected_token
        })
        .await?;

        if identity.access_token.token == rejected_token {
            return Ok(false);
        }

        let account_json = {
            let mut account = self.account.lock().await;
            if let Some(current) = account.identity.as_mut() {
                current.access_token = identity.access_token.clone();
                current.refresh_token = identity.refresh_token.clone();
            }
            serde_json::to_string(&*account)?
        };

        if let Some(pool) = &self.token_store {
            // The request can go ahead on the new token even if saving it fails; the
            // next client then refreshes again, which is wasteful but not wrong.
            if let Err(e) = crate::api::auth::persist_refreshed_tokens(
                pool,
                &account_id,
                &identity,
                &account_json,
            )
            .await
            {
                eprintln!(
                    "Could not save refreshed tokens for '{}': {e}",
                    crate::text::mask_account_id(&account_id)
                );
            }
        }

        Ok(true)
    }

    /// Download file with progress callback
    ///
    /// # Reference
    /// Based on NetworkFileStream.cs:154-180 (BeginDownloadingAsync)
    ///
    /// # Arguments
    /// * `url` - URL to download from
    /// * `progress_callback` - Optional callback for progress updates (bytes_downloaded, total_bytes)
    ///
    /// # Returns
    /// Downloaded file content as bytes
    ///
    /// # Errors
    /// Returns error if download fails
    pub async fn download<F>(&self, url: &str, mut progress_callback: Option<F>) -> Result<Vec<u8>>
    where
        F: FnMut(u64, u64),
    {
        let _permit = self.semaphore.acquire().await.map_err(|e| {
            LibationError::InternalError(format!("Semaphore acquire failed: {}", e))
        })?;

        let headers = self.build_auth_headers(AuthMode::Bearer).await?;
        let response = self.client.get(url).headers(headers).send().await?;

        if !response.status().is_success() {
            return Err(LibationError::DownloadFailed(format!(
                "Download failed with status: {}",
                response.status()
            )));
        }

        let total_size = response.content_length().unwrap_or(0);
        let mut downloaded: u64 = 0;
        let mut buffer = Vec::with_capacity(total_size as usize);

        let mut stream = response.bytes_stream();
        use futures_util::StreamExt; // For stream.next()

        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            buffer.extend_from_slice(&chunk);
            downloaded += chunk.len() as u64;

            if let Some(ref mut callback) = progress_callback {
                callback(downloaded, total_size);
            }
        }

        Ok(buffer)
    }

    /// GET a resource the API named by absolute URL, with this account's API credentials,
    /// and return its body as text. For what the API points at rather than serves under
    /// its own path — the DASH manifest of a Widevine licence — fetched as upstream
    /// fetches it (`api.Client.GetAsync(contentLic.LicenseResponse)`). `user_agent`
    /// replaces the API User-Agent: the DASH endpoints expect the player's.
    pub(crate) async fn get_absolute_text(&self, url: &str, user_agent: &str) -> Result<String> {
        let headers = self.build_auth_headers(AuthMode::Bearer).await?;
        let _permit = self.semaphore.acquire().await.map_err(|e| {
            LibationError::InternalError(format!("Semaphore acquire failed: {}", e))
        })?;

        let response = self
            .client
            .get(url)
            .headers(headers)
            .header(reqwest::header::USER_AGENT, user_agent)
            .send()
            .await
            .map_err(|e| LibationError::NetworkError {
                message: format!("Request for {} failed: {e}", Self::path_of(url)),
                is_transient: e.is_timeout() || e.is_connect(),
            })?;

        let status = response.status();
        if !status.is_success() {
            return Err(LibationError::ApiRequestFailed {
                message: format!(
                    "GET {} answered HTTP {}: {}",
                    Self::path_of(url),
                    status,
                    body_summary(&response.text().await.unwrap_or_default())
                ),
                status_code: Some(status.as_u16()),
                endpoint: None,
            });
        }

        response.text().await.map_err(|e| LibationError::NetworkError {
            message: format!("The response from {} (HTTP {}) broke off: {e}", Self::path_of(url), status),
            is_transient: true,
        })
    }

    /// Path and query of an absolute URL, for a message that must not repeat a signed
    /// URL's secrets. Anything unparseable is shown as `<url>`.
    fn path_of(url: &str) -> String {
        url::Url::parse(url)
            .ok()
            .map(|u| {
                let mut s = u.path().to_string();
                if u.query().is_some() {
                    s.push('?');
                }
                s
            })
            .unwrap_or_else(|| "<url>".to_string())
    }

    /// Get account reference (for reading account info)
    pub fn account(&self) -> Arc<Mutex<Account>> {
        Arc::clone(&self.account)
    }
}

// ===== RESPONSE HELPERS =====

/// Parse a successful response body as JSON, reporting a web page or an error message
/// as what it is. `check_error_fields`: see [`error_in_success_body`].
fn parse_json_body<T>(text: &str, status: u16, endpoint: &str, check_error_fields: bool) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    if let Some(page) = html_page_error(text, status, endpoint) {
        return Err(page);
    }
    if let Some(error) = error_in_success_body(text, status, endpoint, check_error_fields) {
        return Err(error);
    }
    serde_json::from_str::<T>(text).map_err(|e| {
        // Do not echo the response body into the error message; a
        // partial API response can contain token or account data.
        LibationError::InvalidApiResponse {
            message: format!("Parse error: {} at line {} col {}", e, e.line(), e.column()),
            // Body kept out of the message; this field is not displayed.
            response_body: Some(text.to_string()),
        }
    })
}

/// A failed [`AudibleClient::post_once_keeping_error_body`]: the error `post_once`
/// returns, plus the response body when the failure was an HTTP error status.
pub(crate) struct OnceFailure {
    pub(crate) error: LibationError,
    pub(crate) error_body: Option<String>,
}

impl From<LibationError> for OnceFailure {
    fn from(error: LibationError) -> Self {
        OnceFailure { error, error_body: None }
    }
}

/// The top-level fields Audible's JSON error messages carry. Everything else in the body
/// is skipped without being built.
#[derive(serde::Deserialize)]
struct ErrorEnvelope {
    #[serde(default)]
    message: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<serde_json::Value>,
    #[serde(default)]
    error_code: Option<serde_json::Value>,
}

/// An error Audible reported inside a success status. Port of AudibleApi
/// `RestMessageValidator.ThrowStrongExceptionsIfInvalid`:
/// - a top-level `message` containing "could not be authenticated" (how endpoints that
///   refuse the bearer token answer) is always an error;
/// - with `check_error_fields`, so is a non-null top-level `error` or `error_code`.
///   Off for the licence request, whose denials (throttle included) are read from the
///   body by `license.rs` and must keep that classification.
///
/// Without this, an error object in a 200 deserialises into a typed response with
/// every optional field empty; for the library that is an empty page, which ends a
/// sync early and silently.
fn error_in_success_body(
    text: &str,
    status: u16,
    endpoint: &str,
    check_error_fields: bool,
) -> Option<LibationError> {
    if !text.trim_start().starts_with('{') {
        return None;
    }
    let envelope: ErrorEnvelope = serde_json::from_str(text).ok()?;
    let as_text = |value: &serde_json::Value| match value {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let message = envelope.message.as_ref().map(as_text);

    let not_authenticated = message
        .as_deref()
        .is_some_and(|m| m.to_ascii_lowercase().contains("could not be authenticated"));
    let reported = if not_authenticated {
        Some(format!(
            "Audible did not accept this request's credentials: {}",
            message.as_deref().unwrap_or_default()
        ))
    } else if check_error_fields {
        envelope
            .error
            .as_ref()
            .or(envelope.error_code.as_ref())
            .map(as_text)
            .map(|error| match &message {
                Some(message) => format!("Audible returned an error: {error}: {message}"),
                None => format!("Audible returned an error: {error}"),
            })
    } else {
        None
    };

    reported.map(|message| LibationError::ApiRequestFailed {
        // Error bodies can echo request data: never more than 300 characters.
        message: message.chars().take(300).collect(),
        status_code: Some(status),
        endpoint: Some(endpoint.to_string()),
    })
}

/// A send error from before the request left this device (DNS, TCP connect, TLS
/// handshake), so sending it again cannot make Audible count it twice. A timeout is
/// not one even when it fires while connecting: reqwest's whole-request timeout can't
/// say how far the request got.
fn request_never_left(error: &reqwest::Error) -> bool {
    error.is_connect() && !error.is_timeout()
}

/// Upstream's `AccessToken.IsEmpty`: blank, or nothing after the `Atna|` prefix.
fn has_usable_access_token(token: &str) -> bool {
    let token = token.trim();
    !token.is_empty() && token != "Atna|"
}

/// How much of a body is searched for HTML markers and a title.
const HTML_SCAN_LIMIT: usize = 64 * 1024;

/// Longest title quoted back in an error.
const HTML_TITLE_MAX_CHARS: usize = 120;

/// `HtmlResponse` for a body that is an HTML document, `None` otherwise.
///
/// Reference: AudibleApi.Common/ResponseBodyInspector.cs (IsHtmlResponse,
/// TryGetHtmlTitle) and NonJsonResponseException.cs.
pub(crate) fn html_page_error(body: &str, status: u16, endpoint: &str) -> Option<LibationError> {
    is_html_document(body).then(|| LibationError::HtmlResponse {
        title: html_title(body),
        status,
        endpoint: endpoint.to_string(),
    })
}

/// True when `body` looks like an HTML document (error page, sign-in page, captcha), not
/// JSON or a bare fragment: it starts with `<` and has a document marker.
pub(crate) fn is_html_document(body: &str) -> bool {
    let trimmed = body.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if !trimmed.starts_with('<') {
        return false;
    }
    let head = prefix(trimmed, HTML_SCAN_LIMIT).to_ascii_lowercase();
    ["<html", "<!doctype", "<title", "<head", "<body"]
        .iter()
        .any(|marker| head.contains(marker))
}

/// The text of the page's `<title>`, whitespace collapsed, if it has a non-empty one.
pub(crate) fn html_title(body: &str) -> Option<String> {
    let body = prefix(body, HTML_SCAN_LIMIT);
    // ASCII lowercasing keeps every byte offset, so indices found here slice `body`.
    let lower = body.to_ascii_lowercase();
    let tag = lower.find("<title")?;
    let text_start = tag + lower[tag..].find('>')? + 1;
    let text_end = text_start + lower[text_start..].find("</title")?;
    let title = body[text_start..text_end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("&amp;", "&")
        .replace("&#39;", "'")
        .replace("&quot;", "\"");
    if title.is_empty() {
        return None;
    }
    Some(title.chars().take(HTML_TITLE_MAX_CHARS).collect())
}

/// A short, safe description of an error body: the page title for HTML, otherwise the
/// first 300 characters (error responses can echo request data, so never more).
fn body_summary(body: &str) -> String {
    if is_html_document(body) {
        return match html_title(body) {
            Some(title) => format!("web page \"{title}\""),
            None => "web page".to_string(),
        };
    }
    body.chars().take(300).collect()
}

/// At most `max` bytes of `s`, cut on a character boundary.
fn prefix(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

// ===== TESTS =====

/// A local HTTP server for tests, answering each request from a handler.
#[cfg(test)]
pub(crate) mod test_support {
    use crate::api::auth::{AccessToken, Account, CustomerInfo, Identity, Locale};
    use std::sync::{Arc, Mutex};

    pub(crate) enum Reply {
        /// Answer with this status, content type and body.
        Respond(u16, &'static str, String),
        /// Close the connection without answering (no HTTP response at all).
        Drop,
        /// Say nothing for this long, then close.
        Hang(std::time::Duration),
        /// Write these bytes as the whole response, then close.
        Raw(String),
    }

    pub(crate) fn json(status: u16, body: &str) -> Reply {
        Reply::Respond(status, "application/json", body.to_string())
    }

    pub(crate) fn html(status: u16, body: &str) -> Reply {
        Reply::Respond(status, "text/html; charset=utf-8", body.to_string())
    }

    /// Serve `handler` on 127.0.0.1. Returns the base URL and every raw request seen.
    pub(crate) async fn serve(
        handler: impl Fn(&str) -> Reply + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let log = log.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    loop {
                        let Ok(n) = socket.read(&mut chunk).await else { return };
                        if n == 0 {
                            return;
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
                    log.lock().unwrap().push(request.clone());
                    match handler(&request) {
                        Reply::Drop => drop(socket),
                        Reply::Hang(duration) => {
                            tokio::time::sleep(duration).await;
                            drop(socket);
                        }
                        Reply::Raw(response) => {
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        Reply::Respond(status, content_type, body) => {
                            let response = format!(
                                "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                    }
                });
            }
        });
        (url, seen)
    }

    /// Request line path of a raw request.
    pub(crate) fn path(request: &str) -> &str {
        request.split_whitespace().nth(1).unwrap_or("")
    }

    pub(crate) fn count(seen: &Arc<Mutex<Vec<String>>>, path_prefix: &str) -> usize {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|r| path(r).starts_with(path_prefix))
            .count()
    }

    /// A signed-in account with its own id and device serial, so the process-wide
    /// refresh lock and token cache of one test never meet another's.
    pub(crate) fn account(id: &str, token: &str, expires_in_secs: i64) -> Account {
        Account {
            account_id: id.to_string(),
            account_name: "Test".to_string(),
            library_scan: true,
            decrypt_key: String::new(),
            identity: Some(Identity {
                access_token: AccessToken {
                    token: token.to_string(),
                    expires_at: chrono::Utc::now() + chrono::Duration::seconds(expires_in_secs),
                },
                refresh_token: "Atnr|refresh".to_string(),
                device_private_key: String::new(),
                adp_token: String::new(),
                cookies: std::collections::HashMap::new(),
                device_serial_number: format!("serial-{id}"),
                device_type: "A2CZJZGLK2JJVM".to_string(),
                device_name: "test".to_string(),
                amazon_account_id: "amzn1.account.TEST".to_string(),
                store_authentication_cookie: String::new(),
                locale: Locale::us(),
                customer_info: CustomerInfo::default(),
                registration: None,
            }),
            additional_marketplaces: Vec::new(),
        }
    }

    thread_local! {
        static STORE_URLS: std::cell::RefCell<std::collections::HashMap<String, String>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }

    /// Send requests of clients that `sibling_for_store` makes for `country_code` to
    /// `base_url` (this thread only, so concurrent tests never meet).
    pub(crate) fn route_store(country_code: &str, base_url: &str) {
        STORE_URLS.with(|urls| {
            urls.borrow_mut()
                .insert(country_code.to_string(), base_url.to_string())
        });
    }

    pub(crate) fn store_url(country_code: &str) -> Option<String> {
        STORE_URLS.with(|urls| urls.borrow().get(country_code).cloned())
    }

    /// Send this account's token refreshes to `base_url`.
    pub(crate) fn route_refreshes(account: &Account, base_url: &str) {
        let serial = &account.identity.as_ref().unwrap().device_serial_number;
        crate::api::auth::test_token_url::set(serial, &format!("{base_url}/auth/token"));
    }

    pub(crate) fn token_reply(token: &str) -> Reply {
        json(
            200,
            &format!(r#"{{"access_token":"{token}","expires_in":7200,"token_type":"bearer"}}"#),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unusable_signature_header_is_an_error_not_dropped() {
        let signature = |adp_token: &str| crate::api::signing::AdpSignature {
            adp_token: adp_token.to_string(),
            alg: crate::api::signing::ADP_ALG,
            signature: "c2ln:2026-01-01T00:00:00Z".to_string(),
        };
        let headers = signature_header_map(&signature("{enc:adp}")).unwrap();
        assert_eq!(headers.len(), 3);
        assert_eq!(headers["x-adp-token"], "{enc:adp}");

        let err = signature_header_map(&signature("{enc:\nadp}")).unwrap_err();
        assert!(err.to_string().contains("x-adp-token"), "{err}");
    }

    #[test]
    fn test_audible_domain_from_str() {
        assert_eq!(
            AudibleDomain::from_str("audible.com"),
            Some(AudibleDomain::Us)
        );
        assert_eq!(AudibleDomain::from_str("com"), Some(AudibleDomain::Us));
        assert_eq!(
            AudibleDomain::from_str("audible.co.uk"),
            Some(AudibleDomain::Uk)
        );
        assert_eq!(AudibleDomain::from_str("co.uk"), Some(AudibleDomain::Uk));
        assert_eq!(
            AudibleDomain::from_str("audible.de"),
            Some(AudibleDomain::De)
        );
        assert_eq!(AudibleDomain::from_str("invalid"), None);
    }

    #[test]
    fn test_audible_domain_api_url() {
        assert_eq!(AudibleDomain::Us.api_url(), "https://api.audible.com");
        assert_eq!(AudibleDomain::Uk.api_url(), "https://api.audible.co.uk");
        assert_eq!(AudibleDomain::De.api_url(), "https://api.audible.de");
    }

    #[test]
    fn test_client_config_builder() {
        let config = ClientConfig::builder()
            .domain(AudibleDomain::Uk)
            .timeout(Duration::from_secs(60))
            .max_retries(5)
            .user_agent("TestAgent/1.0")
            .enable_cookies(false)
            .build();

        assert_eq!(config.domain, AudibleDomain::Uk);
        assert_eq!(config.timeout, Duration::from_secs(60));
        assert_eq!(config.max_retries, 5);
        assert_eq!(config.user_agent, "TestAgent/1.0");
        assert_eq!(config.enable_cookies, false);
    }

    #[tokio::test]
    async fn test_client_creation_requires_account_id() {
        let account = Account {
            account_id: "".to_string(),
            account_name: "Test".to_string(),
            library_scan: true,
            decrypt_key: "".to_string(),
            identity: None,
            additional_marketplaces: Vec::new(),
        };

        let result = AudibleClient::new(account);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            LibationError::MissingRequiredField(_)
        ));
    }

    // ----- HTML pages instead of JSON -----

    const CAPTCHA_PAGE: &str = "<!DOCTYPE html>\n<html><head>\n  <title>\n   Robot   Check\n  </title></head><body>Type the characters</body></html>";

    #[test]
    fn html_documents_are_recognised_and_json_is_not() {
        assert!(is_html_document(CAPTCHA_PAGE));
        assert!(is_html_document("\u{feff}  <html><body>x</body></html>"));
        assert!(!is_html_document(r#"{"items":[]}"#));
        assert!(!is_html_document("[]"));
        assert!(!is_html_document(""));
        // A bare fragment is not a document (upstream ResponseBodyInspector).
        assert!(!is_html_document("<div>partial</div>"));
    }

    #[test]
    fn html_title_is_extracted_and_tidied() {
        assert_eq!(html_title(CAPTCHA_PAGE).as_deref(), Some("Robot Check"));
        assert_eq!(
            html_title("<html><TITLE lang=en>Amazon.com: Sign-In &amp; more</TITLE></html>")
                .as_deref(),
            Some("Amazon.com: Sign-In & more")
        );
        assert_eq!(html_title("<html><title>  </title></html>"), None);
        assert_eq!(html_title("<html><body>no title</body></html>"), None);
        // Multi-byte text before and inside the title doesn't break the byte slicing.
        assert_eq!(
            html_title("<html><head><!-- é --><title>Accès refusé</title>").as_deref(),
            Some("Accès refusé")
        );
    }

    #[tokio::test]
    async fn html_page_in_a_200_is_reported_by_its_title() {
        let (url, _) = test_support::serve(|_| test_support::html(200, CAPTCHA_PAGE)).await;
        let account = test_support::account("html-200", "Atna|token", 3600);
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        let error = client.get::<serde_json::Value>("/1.0/library").await.unwrap_err();
        match &error {
            LibationError::HtmlResponse { title, status, endpoint } => {
                assert_eq!(title.as_deref(), Some("Robot Check"));
                assert_eq!(*status, 200);
                assert_eq!(endpoint, "/1.0/library");
            }
            other => panic!("expected HtmlResponse, got {other:?}"),
        }
        let message = error.to_string();
        assert!(message.contains("Robot Check"), "{message}");
        assert!(message.contains("VPN"), "{message}");
        assert!(!message.contains("line 1"), "{message}");
        // Not `network`: a captcha in a 200 is not fixed by asking again.
        assert_eq!(error.error_code(), "internal");
        assert!(!error.is_retryable());
    }

    #[tokio::test]
    async fn html_error_page_is_reported_by_its_title() {
        let (url, _) = test_support::serve(|_| test_support::html(403, CAPTCHA_PAGE)).await;
        let account = test_support::account("html-403", "Atna|token", 3600);
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        let error = client.get::<serde_json::Value>("/1.0/library").await.unwrap_err();
        assert!(
            matches!(&error, LibationError::HtmlResponse { status: 403, .. }),
            "{error:?}"
        );
    }

    // ----- Each account's own app -----

    #[tokio::test]
    async fn requests_identify_the_app_the_account_registered_as() {
        let (url, seen) = test_support::serve(|_| test_support::json(200, "{}")).await;
        for device_type in ["A2CZJZGLK2JJVM", "A10KISP2GWF0E4"] {
            let mut account = test_support::account("own-app", "Atna|token", 3600);
            account.identity.as_mut().unwrap().device_type = device_type.to_string();
            let client = AudibleClient::new(account).unwrap().with_base_url(&url);
            client.get::<serde_json::Value>("/1.0/library").await.unwrap();
        }

        let requests = seen.lock().unwrap();
        let profiles = crate::client_profiles::current();
        let iphone = &requests[0];
        assert!(iphone.contains(&format!("user-agent: {}\r\n", profiles.audible_iphone_api_user_agent)));
        assert!(!iphone.contains("x-device-type-id") && !iphone.contains("x-adp-sw"), "{iphone}");
        let android = &requests[1];
        assert!(android.contains(&format!("user-agent: {}\r\n", profiles.audible_api_user_agent)));
        assert!(android.contains("x-device-type-id: A10KISP2GWF0E4\r\n"), "{android}");
        assert!(android.contains("x-adp-sw: 2090263407\r\n"), "{android}");
    }

    // ----- Empty access token (AudibleApi da6f39f) -----

    #[tokio::test]
    async fn an_empty_access_token_is_never_sent() {
        let (url, seen) = test_support::serve(|_| test_support::json(200, "{}")).await;
        for token in ["", "  ", "Atna|"] {
            let account = test_support::account("empty-token", token, 3600);
            let client = AudibleClient::new(account).unwrap().with_base_url(&url);
            let error = client.get::<serde_json::Value>("/1.0/library").await.unwrap_err();
            assert_eq!(error.error_code(), "auth_expired", "{token:?}: {error:?}");
            assert!(error.to_string().contains("Sign in again"), "{error}");

            let error = client
                .post_once::<serde_json::Value, _>("/1.0/content/X/licenserequest", "{}")
                .await
                .unwrap_err();
            assert_eq!(error.error_code(), "auth_expired");
        }
        assert!(seen.lock().unwrap().is_empty(), "nothing may be sent");
    }

    // ----- 401 → refresh -----

    /// The library answers the new token and refuses anything else.
    fn library_wants(token: &'static str) -> impl Fn(&str) -> test_support::Reply {
        move |request| match test_support::path(request) {
            p if p.starts_with("/auth/token") => test_support::token_reply(token),
            _ if request.contains(token) => test_support::json(200, r#"{"items":[]}"#),
            _ => test_support::json(401, r#"{"message":"Unauthorized"}"#),
        }
    }

    #[tokio::test]
    async fn a_401_refreshes_the_token_once_retries_and_saves_it() {
        use crate::storage::Database;
        let (url, seen) = test_support::serve(library_wants("Atna|fresh-401")).await;
        let account = test_support::account("refresh-401", "Atna|stale", 3600);
        test_support::route_refreshes(&account, &url);

        // The stored row knows the decrypt key; the client's copy doesn't. Only the
        // tokens may change in the row.
        let db = Database::new_in_memory().await.unwrap();
        let mut stored = account.clone();
        stored.decrypt_key = "cafebabe".to_string();
        crate::storage::accounts::save_account(
            db.pool(),
            &stored.account_id,
            &serde_json::to_string(&stored).unwrap(),
        )
        .await
        .unwrap();

        let client = AudibleClient::new(account)
            .unwrap()
            .with_base_url(&url)
            .with_token_store(db.pool().clone());

        let body: serde_json::Value = client.get("/1.0/library").await.unwrap();
        assert_eq!(body["items"], serde_json::json!([]));
        assert_eq!(test_support::count(&seen, "/auth/token"), 1);
        assert_eq!(test_support::count(&seen, "/1.0/library"), 2);

        let in_memory = client.account().lock().await.clone();
        assert_eq!(in_memory.identity.unwrap().access_token.token, "Atna|fresh-401");

        let row = crate::storage::accounts::get_account(db.pool(), "refresh-401")
            .await
            .unwrap()
            .unwrap();
        let row: Account = serde_json::from_str(&row).unwrap();
        assert_eq!(row.identity.unwrap().access_token.token, "Atna|fresh-401");
        assert_eq!(row.decrypt_key, "cafebabe");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_401s_share_one_refresh() {
        let (url, seen) = test_support::serve(library_wants("Atna|fresh-shared")).await;
        let account = test_support::account("refresh-shared", "Atna|stale", 3600);
        test_support::route_refreshes(&account, &url);
        let client = Arc::new(AudibleClient::new(account).unwrap().with_base_url(&url));

        let tasks: Vec<_> = (0..6)
            .map(|_| {
                let client = client.clone();
                tokio::spawn(async move { client.get::<serde_json::Value>("/1.0/library").await })
            })
            .collect();
        for task in tasks {
            task.await.unwrap().unwrap();
        }
        assert_eq!(test_support::count(&seen, "/auth/token"), 1);
    }

    #[tokio::test]
    async fn a_refused_refresh_is_an_auth_error_naming_the_account() {
        let (url, _) = test_support::serve(|request| match test_support::path(request) {
            p if p.starts_with("/auth/token") => {
                test_support::json(400, r#"{"error":"invalid_grant"}"#)
            }
            _ => test_support::json(401, r#"{"message":"Unauthorized"}"#),
        })
        .await;
        let account = test_support::account("refresh-refused", "Atna|stale", 3600);
        test_support::route_refreshes(&account, &url);
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        let error = client.get::<serde_json::Value>("/1.0/library").await.unwrap_err();
        assert_eq!(error.error_code(), "auth_expired");
        assert!(
            matches!(
                &error,
                LibationError::AuthenticationFailed { account_id: Some(id), .. } if id == "refresh-refused"
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn an_unreachable_token_endpoint_stays_transient() {
        let (url, _) = test_support::serve(|request| match test_support::path(request) {
            p if p.starts_with("/auth/token") => test_support::json(503, r#"{"message":"busy"}"#),
            _ => test_support::json(401, r#"{"message":"Unauthorized"}"#),
        })
        .await;
        let account = test_support::account("refresh-503", "Atna|stale", 3600);
        test_support::route_refreshes(&account, &url);
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        let error = client.get::<serde_json::Value>("/1.0/library").await.unwrap_err();
        assert_eq!(error.error_code(), "network", "{error:?}");
        assert!(!error.is_auth_error());
    }

    /// An endpoint that refuses even a token minted a moment ago must not set off a
    /// refresh per request.
    #[tokio::test]
    async fn a_401_on_a_just_minted_token_does_not_refresh_again() {
        let (url, seen) = test_support::serve(|request| match test_support::path(request) {
            p if p.starts_with("/auth/token") => test_support::token_reply("Atna|fresh-grace"),
            _ => test_support::json(401, r#"{"message":"Unauthorized"}"#),
        })
        .await;
        let account = test_support::account("refresh-grace", "Atna|stale", 3600);
        test_support::route_refreshes(&account, &url);
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        for _ in 0..3 {
            let error = client.get::<serde_json::Value>("/1.0/library").await.unwrap_err();
            assert!(
                matches!(error, LibationError::ApiRequestFailed { status_code: Some(401), .. }),
                "{error:?}"
            );
            // The credential is alive (Amazon just refreshed it): not "sign in again".
            assert_eq!(error.error_code(), "internal", "{error:?}");
        }
        assert_eq!(test_support::count(&seen, "/auth/token"), 1);
    }

    /// A 401 that survives a successful refresh is about the request, not the
    /// credential, and the request is not tried a third time.
    #[tokio::test]
    async fn a_401_after_a_successful_refresh_is_not_auth_expired() {
        let (url, seen) = test_support::serve(|request| match test_support::path(request) {
            p if p.starts_with("/auth/token") => test_support::token_reply("Atna|fresh-still-401"),
            _ => test_support::json(401, r#"{"message":"Unauthorized"}"#),
        })
        .await;
        let account = test_support::account("refresh-still-401", "Atna|stale", 3600);
        test_support::route_refreshes(&account, &url);
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        let error = client.get::<serde_json::Value>("/1.0/library").await.unwrap_err();
        assert!(
            matches!(error, LibationError::ApiRequestFailed { status_code: Some(401), .. }),
            "{error:?}"
        );
        assert_eq!(error.error_code(), "internal");
        assert_eq!(test_support::count(&seen, "/auth/token"), 1);
        assert_eq!(test_support::count(&seen, "/1.0/library"), 2);
    }

    // ----- Errors inside a success status (AudibleApi RestMessageValidator) -----

    #[tokio::test]
    async fn an_error_object_in_a_200_is_an_error_not_an_empty_page() {
        let (url, _) = test_support::serve(|request| match test_support::path(request) {
            p if p.starts_with("/1.0/library") => test_support::json(
                200,
                r#"{"error":"InvalidValue","message":"Invalid value for page"}"#,
            ),
            p if p.starts_with("/1.0/catalog") => {
                test_support::json(200, r#"{"error_code":"000123","message":"Whoops"}"#)
            }
            _ => test_support::json(
                200,
                r#"{"message":"Request could not be authenticated","items":[]}"#,
            ),
        })
        .await;
        let client = AudibleClient::new(test_support::account("envelope", "Atna|t", 3600))
            .unwrap()
            .with_base_url(&url);

        for (endpoint, needle) in [
            ("/1.0/library", "InvalidValue"),
            ("/1.0/catalog/products", "000123"),
            ("/1.0/customer/information", "could not be authenticated"),
        ] {
            let error = client.get::<serde_json::Value>(endpoint).await.unwrap_err();
            assert!(
                matches!(&error, LibationError::ApiRequestFailed { status_code: Some(200), .. }),
                "{endpoint}: {error:?}"
            );
            assert!(error.to_string().contains(needle), "{endpoint}: {error}");
            assert_eq!(error.error_code(), "internal");
        }
    }

    #[tokio::test]
    async fn ordinary_bodies_pass_the_error_check() {
        let (url, _) = test_support::serve(|_| {
            test_support::json(
                200,
                r#"{"items":[{"asin":"B0X","message":"hi"}],"error":null,"error_code":null,"message":"ok"}"#,
            )
        })
        .await;
        let client = AudibleClient::new(test_support::account("envelope-ok", "Atna|t", 3600))
            .unwrap()
            .with_base_url(&url);
        let body: serde_json::Value = client.get("/1.0/library").await.unwrap();
        assert_eq!(body["items"][0]["asin"], "B0X");
    }

    /// The licence parser reads denials (throttle included) from the body itself, so
    /// the licence POST only rejects the unambiguous "could not be authenticated".
    #[tokio::test]
    async fn the_licence_post_leaves_error_fields_to_the_licence_parser() {
        let (url, _) = test_support::serve(|_| {
            test_support::json(200, r#"{"status_code":"Denied","error_code":"x","message":"no"}"#)
        })
        .await;
        let client = AudibleClient::new(test_support::account("envelope-licence", "Atna|t", 3600))
            .unwrap()
            .with_base_url(&url);
        let body: serde_json::Value = client
            .post_once("/1.0/content/B0X/licenserequest", serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(body["status_code"], "Denied");
    }

    // ----- Unauthenticated GET, and GET with headers -----

    #[tokio::test]
    async fn an_unauthenticated_get_sends_no_credentials() {
        let (url, seen) = test_support::serve(|_| {
            test_support::json(200, r#"{"content_metadata":{"chapter_info":{}}}"#)
        })
        .await;
        let mut account = test_support::account("anonymous", "Atna|secret-token", 3600);
        account
            .identity
            .as_mut()
            .unwrap()
            .cookies
            .insert("session-id".into(), "123-4567".into());
        let client = AudibleClient::new(account).unwrap().with_base_url(&url);

        let body: serde_json::Value = client
            .get_unauthenticated(
                "/1.0/content/B0X/metadata",
                &[("response_groups", "chapter_info,content_reference")],
            )
            .await
            .unwrap();
        assert!(body["content_metadata"].is_object());

        let request = seen.lock().unwrap()[0].to_ascii_lowercase();
        assert!(test_support::path(&request).contains("response_groups=chapter_info"));
        for header in ["x-amz-access-token", "authorization", "session-id", "x-device-type-id", "x-adp"] {
            assert!(!request.contains(header), "{header} sent: {request}");
        }
        assert!(!request.contains("secret-token"));
    }

    // ----- store vs identity host (AudibleApi 05e55be) -----

    #[tokio::test]
    async fn a_store_client_reads_the_store_and_proves_identity_at_home() {
        use rsa::pkcs8::EncodePrivateKey;
        let (store_url, store_seen) = test_support::serve(|request| {
            match test_support::path(request) {
                p if p.starts_with("/1.0/library") && !request.contains("Atna|fresh-store") => {
                    test_support::json(401, r#"{"message":"Unauthorized"}"#)
                }
                p if p.starts_with("/1.0/library") => test_support::json(200, r#"{"items":[]}"#),
                p if p.starts_with("/1.0/content/") => test_support::json(200, "{}"),
                _ => test_support::json(404, r#"{"message":"Not found"}"#),
            }
        })
        .await;
        let (home_url, home_seen) = test_support::serve(|request| {
            match test_support::path(request) {
                p if p.starts_with("/auth/token") => test_support::token_reply("Atna|fresh-store"),
                p if p.starts_with("/1.0/customer/information") => {
                    test_support::json(200, r#"{"name":"Home"}"#)
                }
                _ => test_support::json(404, r#"{"message":"Not found"}"#),
            }
        })
        .await;

        let mut account = test_support::account("store-routing", "Atna|stale-store", 3600);
        {
            let identity = account.identity.as_mut().unwrap();
            identity.cookies.insert("session-id".into(), "home-session".into());
            identity.adp_token = "{enc:adp}".into();
            let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 1024).unwrap();
            identity.device_private_key =
                key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string();
        }
        test_support::route_refreshes(&account, &home_url);

        let client = AudibleClient::for_store(account, Some("uk"))
            .unwrap()
            .with_base_url(&store_url)
            .with_identity_base_url(&home_url);
        assert_eq!(client.store().country_code, "uk");
        assert!(!client.is_home_store());
        assert_eq!(client.link_marketplace().as_deref(), Some("uk"));

        // A 401 at the store refreshes at home, then the store is asked again.
        let _: serde_json::Value = client.get("/1.0/library").await.unwrap();
        let _: serde_json::Value = client
            .post_once("/1.0/content/B0X/licenserequest", serde_json::json!({}))
            .await
            .unwrap();
        let _: serde_json::Value = client.get("/1.0/content/B0X/metadata").await.unwrap();
        let info = client.get_customer_information().await.unwrap();
        assert_eq!(info.name.as_deref(), Some("Home"));

        assert_eq!(test_support::count(&store_seen, "/1.0/library"), 2);
        assert_eq!(test_support::count(&store_seen, "/1.0/content/B0X/licenserequest"), 1);
        assert_eq!(test_support::count(&store_seen, "/1.0/content/B0X/metadata"), 1);
        assert_eq!(test_support::count(&store_seen, "/auth/token"), 0);
        assert_eq!(test_support::count(&store_seen, "/1.0/customer"), 0);
        assert_eq!(test_support::count(&home_seen, "/auth/token"), 1);
        assert_eq!(test_support::count(&home_seen, "/1.0/customer/information"), 1);
        assert_eq!(test_support::count(&home_seen, "/1.0/library"), 0);
        for request in store_seen.lock().unwrap().iter() {
            assert!(!request.contains("home-session"), "the home session went to the store");
        }
        let signed = home_seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| test_support::path(r).starts_with("/1.0/customer"))
            .cloned()
            .unwrap();
        assert!(signed.contains("x-adp-signature: "), "{signed}");
    }

    #[tokio::test]
    async fn the_home_store_is_the_plain_client_and_keeps_the_session() {
        let mut account = test_support::account("store-home", "Atna|home", 3600);
        account
            .identity
            .as_mut()
            .unwrap()
            .cookies
            .insert("session-id".into(), "home-session".into());

        for store in [None, Some(""), Some("us"), Some(" US "), Some("United States")] {
            let client = AudibleClient::for_store(account.clone(), store).unwrap();
            assert!(client.is_home_store(), "{store:?}");
            assert_eq!(client.base_url(), "https://api.audible.com", "{store:?}");
            assert_eq!(client.link_marketplace(), None);
        }
        let uk = AudibleClient::for_store(account.clone(), Some("gb")).unwrap();
        assert_eq!(uk.base_url(), "https://api.audible.co.uk");
        assert_eq!(uk.store().name, "United Kingdom");
        let error = AudibleClient::for_store(account.clone(), Some("narnia")).unwrap_err();
        assert!(error.to_string().contains("narnia"), "{error}");

        let (url, seen) = test_support::serve(|_| test_support::json(200, r#"{"items":[]}"#)).await;
        let client = AudibleClient::for_store(account, None).unwrap().with_base_url(&url);
        let _: serde_json::Value = client.get("/1.0/library").await.unwrap();
        assert!(seen.lock().unwrap()[0].contains("session-id: home-session"));
    }

    #[tokio::test]
    async fn get_with_headers_returns_the_response_headers() {
        let (url, _) = test_support::serve(|_| {
            let body = r#"{"items":[]}"#;
            test_support::Reply::Raw(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTotal-Count: 1234\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ))
        })
        .await;
        let client = AudibleClient::new(test_support::account("headers", "Atna|t", 3600))
            .unwrap()
            .with_base_url(&url);

        let (body, headers): (serde_json::Value, HeaderMap) = client
            .get_with_headers("/1.0/library", &[("num_results", "1")])
            .await
            .unwrap();
        assert_eq!(body["items"], serde_json::json!([]));
        assert_eq!(headers.get("total-count").unwrap(), "1234");
    }

    // ----- Licence POST: re-sent only if it never left (Libation 3c99a914) -----

    const LICENCE: &str = "/1.0/content/B0X/licenserequest";

    async fn licence_post(client: &AudibleClient) -> Result<serde_json::Value> {
        client.post_once(LICENCE, serde_json::json!({})).await
    }

    #[tokio::test]
    async fn post_once_resends_when_the_request_never_left() {
        // Nothing listens on this port: every attempt fails to connect.
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let client = AudibleClient::new(test_support::account("transport-down", "Atna|t", 3600))
            .unwrap()
            .with_base_url(&format!("http://127.0.0.1:{port}"));

        let error = licence_post(&client).await.unwrap_err();
        assert!(
            matches!(&error, LibationError::NetworkError { is_transient: true, message }
                if message.contains("after 3 attempts")),
            "{error:?}"
        );
        assert_eq!(error.error_code(), "network");
    }

    /// The server read the request and then the connection died: Audible may have
    /// counted it, so it is not asked again.
    #[tokio::test]
    async fn post_once_does_not_resend_a_request_that_was_delivered() {
        let (url, seen) = test_support::serve(|_| test_support::Reply::Drop).await;
        let client = AudibleClient::new(test_support::account("transport-dropped", "Atna|t", 3600))
            .unwrap()
            .with_base_url(&url);

        let error = licence_post(&client).await.unwrap_err();
        assert!(
            matches!(error, LibationError::NetworkError { is_transient: true, .. }),
            "{error:?}"
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// A timeout can fire after Audible counted the request.
    #[tokio::test]
    async fn post_once_does_not_resend_after_a_timeout() {
        let (url, seen) =
            test_support::serve(|_| test_support::Reply::Hang(Duration::from_secs(3))).await;
        let config = ClientConfig::builder()
            .timeout(Duration::from_millis(300))
            .build();
        let client = AudibleClient::with_config(
            test_support::account("transport-timeout", "Atna|t", 3600),
            config,
        )
        .unwrap()
        .with_base_url(&url);

        let error = licence_post(&client).await.unwrap_err();
        assert!(
            matches!(error, LibationError::NetworkError { is_transient: true, .. }),
            "{error:?}"
        );
        assert_eq!(error.error_code(), "network");
        assert_eq!(seen.lock().unwrap().len(), 1, "a timed-out licence request was re-sent");
    }

    /// Audible answered 200 (and counted the licence); only the body broke off.
    #[tokio::test]
    async fn post_once_does_not_resend_when_the_body_breaks_off_after_a_200() {
        let (url, seen) = test_support::serve(|_| {
            test_support::Reply::Raw(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 500\r\nConnection: close\r\n\r\n{\"content_license\":{\"status".to_string(),
            )
        })
        .await;
        let client = AudibleClient::new(test_support::account("transport-body", "Atna|t", 3600))
            .unwrap()
            .with_base_url(&url);

        let error = licence_post(&client).await.unwrap_err();
        match &error {
            LibationError::NetworkError { is_transient: true, message } => {
                assert!(message.contains("HTTP 200"), "{message}");
            }
            other => panic!("expected a transient network error, got {other:?}"),
        }
        assert_eq!(seen.lock().unwrap().len(), 1, "a granted licence request was re-sent");
    }

    #[tokio::test]
    async fn post_once_never_resends_on_an_http_status() {
        for status in [429u16, 500, 503, 401, 400] {
            let (url, seen) = test_support::serve(move |_| {
                test_support::json(status, r#"{"message":"no"}"#)
            })
            .await;
            let client =
                AudibleClient::new(test_support::account("transport-status", "Atna|t", 3600))
                    .unwrap()
                    .with_base_url(&url);
            let error = client
                .post_once::<serde_json::Value, _>(
                    "/1.0/content/B0X/licenserequest",
                    serde_json::json!({}),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(error, LibationError::ApiRequestFailed { status_code: Some(s), .. } if s == status),
                "{status}: {error:?}"
            );
            assert_eq!(seen.lock().unwrap().len(), 1, "HTTP {status} must not be resent");
        }
    }
}
