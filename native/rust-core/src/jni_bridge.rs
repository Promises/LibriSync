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

//! JNI bridge for Android - Exposes Rust core functionality to React Native
//!
//! This module provides JNI wrapper functions that expose the Rust core
//! functionality to the Kotlin Expo module, which is then accessible from
//! React Native JavaScript code.
//!
//! # Architecture
//! JavaScript (React Native) → Kotlin (ExpoRustBridgeModule) → JNI → Rust
//!
//! # Design Patterns
//! 1. **JSON Communication**: All complex data is serialized to JSON for FFI crossing
//! 2. **Error Handling**: All errors are caught and returned as JSON error responses
//! 3. **Async Runtime**: Tokio runtime is used to execute async Rust functions
//! 4. **No Panics**: All panics are caught to prevent crashes across FFI boundary
//!
//! # Response Format
//! All functions return JSON strings with this structure:
//! ```json
//! {
//!   "success": true,
//!   "data": { ... }
//! }
//! ```
//! Or on error:
//! ```json
//! {
//!   "success": false,
//!   "error": "Error message"
//! }
//! ```

use jni::objects::{JClass, JString};
use jni::sys::jstring;
use jni::JNIEnv;
use serde::{Deserialize, Serialize};
use std::panic::{self, AssertUnwindSafe};

use std::collections::HashMap;
use std::sync::Mutex;

/// Rust's `log` output goes to logcat, under the tag `rust_core`, from the moment the
/// library is loaded. The core reports what it decided at `info` and what went wrong at
/// `warn!` (a licence Audible granted as another scheme, a download that ended short);
/// without a logger installed those lines are dropped, and the app shows only the
/// consequence.
#[no_mangle]
pub extern "system" fn JNI_OnLoad(
    _vm: jni::JavaVM,
    _reserved: *mut core::ffi::c_void,
) -> jni::sys::jint {
    android_logger::init_once(
        android_logger::Config::default()
            .with_tag("rust_core")
            .with_max_level(log::LevelFilter::Info),
    );
    jni::sys::JNI_VERSION_1_6
}

// Lazy static tokio runtime for async operations
lazy_static::lazy_static! {
    static ref RUNTIME: tokio::runtime::Runtime =
        tokio::runtime::Runtime::new().expect("Failed to create Tokio runtime");

    // Global download manager cache (db_path -> manager instance)
    static ref DOWNLOAD_MANAGERS: Mutex<HashMap<String, std::sync::Arc<crate::download::PersistentDownloadManager>>> =
        Mutex::new(HashMap::new());
}

/// Get or create a download manager for the given database path
async fn get_or_create_manager(
    db_path: &str,
) -> crate::Result<std::sync::Arc<crate::download::PersistentDownloadManager>> {
    let mut managers = DOWNLOAD_MANAGERS.lock().unwrap();

    if let Some(manager) = managers.get(db_path) {
        return Ok(std::sync::Arc::clone(manager));
    }

    // Create new manager
    let db = crate::storage::Database::new(db_path).await?;
    let manager = crate::download::PersistentDownloadManager::new(
        std::sync::Arc::new(db.pool().clone()),
        3, // max concurrent downloads
    )
    .await?;

    // On fresh process start, mark stuck conversion tasks as failed
    manager.resume_all_pending().await?;

    let manager_arc = std::sync::Arc::new(manager);
    managers.insert(db_path.to_string(), std::sync::Arc::clone(&manager_arc));

    Ok(manager_arc)
}

// ============================================================================
// HELPER FUNCTIONS
// ============================================================================

/// Convert JString to Rust String
fn jstring_to_string(env: &mut JNIEnv, jstr: JString) -> crate::Result<String> {
    env.get_string(&jstr).map(|s| s.into()).map_err(|e| {
        crate::LibationError::InvalidInput(format!("JNI string conversion failed: {}", e))
    })
}

/// Convert Rust result to JSON response string
fn result_to_json<T: Serialize>(result: crate::Result<T>) -> String {
    match result {
        Ok(data) => serde_json::json!({
            "success": true,
            "data": data
        })
        .to_string(),
        Err(e) => serde_json::json!({
            "success": false,
            "error": e.to_string()
        })
        .to_string(),
    }
}

/// Relative path of a podcast episode's MP3: `<podcast>/<episode>/<episode>.mp3`, or
/// `<podcast>/<episode>.mp3` for the flat patterns. Each part is one sanitised component
/// with the same length caps as book paths (a long episode title would otherwise exceed
/// the file system's 255-byte name limit).
fn podcast_episode_path(podcast_title: &str, episode_name: &str, pattern: &str) -> String {
    use crate::file::paths::sanitize_relative_components;
    match pattern {
        "podcast_flat_file" | "flat_file" => {
            sanitize_relative_components(&[podcast_title], episode_name, "mp3")
        }
        _ => sanitize_relative_components(&[podcast_title, episode_name], episode_name, "mp3"),
    }
}

/// Create success response JSON
fn success_response<T: Serialize>(data: T) -> String {
    serde_json::json!({
        "success": true,
        "data": data
    })
    .to_string()
}

/// Create error response JSON
fn error_response(error: &str) -> String {
    serde_json::json!({
        "success": false,
        "error": error
    })
    .to_string()
}

/// Error envelope carrying a stable machine-readable code alongside the message, so the
/// Kotlin side can act on a failure instead of matching on prose. The codes come from
/// [`crate::LibationError::error_code`], shared with the server.
///
/// A licence refusal also carries its two flags, `throttled` and `not_entitled`, so the
/// caller can tell "Audible is rate-limiting the account" from "this account doesn't own
/// the title" (a Plus title without membership) without matching on the message.
///
/// An error that came from an HTTP response also carries `http_status` (a number), so the
/// caller can recognise a 401 without matching on the message. The field is only added,
/// never required: older readers ignore it, and it is absent when there is no status.
fn error_response_coded(error: &crate::LibationError) -> String {
    let mut envelope = serde_json::json!({
        "success": false,
        "error": error.to_string(),
        "error_code": error.error_code(),
    });
    if let crate::LibationError::LicenseDenied { throttled, not_entitled, .. } = error {
        envelope["throttled"] = serde_json::Value::Bool(*throttled);
        envelope["not_entitled"] = serde_json::Value::Bool(*not_entitled);
    }
    if let Some(status) = error.http_status() {
        envelope["http_status"] = serde_json::Value::from(status);
    }
    envelope.to_string()
}

/// The client for requests about one of the account's books: its store is the one the
/// book was scanned from (`BookAccounts.marketplace`; none recorded = the identity's home
/// store). Same tokens either way: one device registration covers every marketplace.
/// See `AudibleClient::for_book`.
async fn book_store_client(
    db: &crate::storage::Database,
    account: crate::api::auth::Account,
    asin: &str,
) -> crate::Result<crate::api::client::AudibleClient> {
    crate::api::client::AudibleClient::for_book(db.pool(), account, asin).await
}

/// Wrap a function call with panic catching
fn catch_panic<F>(f: F) -> String
where
    F: FnOnce() -> String,
{
    match panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(panic_err) => {
            let panic_msg = if let Some(s) = panic_err.downcast_ref::<String>() {
                s.clone()
            } else if let Some(s) = panic_err.downcast_ref::<&str>() {
                s.to_string()
            } else {
                "Unknown panic occurred".to_string()
            };
            error_response(&format!("Rust panic: {}", panic_msg))
        }
    }
}

// ============================================================================
// EXISTING TEST FUNCTION (DO NOT MODIFY)
// ============================================================================

#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeLogFromRust(
    mut env: JNIEnv,
    _class: JClass,
    message: JString,
) -> jstring {
    let input: String = env
        .get_string(&message)
        .expect("Couldn't get java string!")
        .into();

    let result = crate::log_from_rust(input);

    let output = env
        .new_string(result)
        .expect("Couldn't create java string!");

    output.into_raw()
}

// ============================================================================
// AUTHENTICATION FUNCTIONS
// ============================================================================

/// Generate OAuth authorization URL with PKCE
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "locale_code": "us",
///   "device_serial": "0123456789abcdefabcd"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "authorization_url": "https://...",
///     "redirect_uri": "https://www.amazon.com/ap/maplanding",
///     "pkce_verifier": "...",
///     "device_serial": "0123456789abcdefabcd",
///     "state": "..."
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGenerateOAuthUrl(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    // Convert JString to String before entering closures (to avoid borrow issues)
    let params_str = match jstring_to_string(&mut env, params_json) {
        Ok(s) => s,
        Err(e) => {
            return env
                .new_string(error_response(&e.to_string()))
                .expect("Failed to create Java string")
                .into_raw();
        }
    };

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            locale_code: String,
            /// Empty asks Rust to generate one; the serial used is returned.
            #[serde(default)]
            device_serial: String,
            /// The user's Audible audio quality, which decides what to register as.
            #[serde(default)]
            audible_quality: String,
        }

        match (move || -> crate::Result<String> {
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;
            let device_serial = if params.device_serial.trim().is_empty() {
                crate::api::registration_profiles::begin_sign_in(&params.audible_quality)
            } else {
                params.device_serial
            };

            // Get locale
            let locale = crate::api::auth::Locale::from_country_code(&params.locale_code)
                .ok_or_else(|| {
                    crate::LibationError::InvalidInput(format!(
                        "Invalid locale: {}",
                        params.locale_code
                    ))
                })?;

            // Generate PKCE and state
            let pkce = crate::api::auth::PkceChallenge::generate()?;
            let state = crate::api::auth::OAuthState::generate();

            // Generate authorization URL
            let auth_url = crate::api::auth::generate_authorization_url(
                &locale,
                &device_serial,
                &pkce,
                &state,
            )?;

            let response = serde_json::json!({
                "authorization_url": auth_url,
                "redirect_uri": crate::api::auth::sign_in_redirect_uri(&locale, &device_serial)?,
                "pkce_verifier": pkce.verifier,
                "state": state.value,
                "device_serial": device_serial,
            });

            Ok(success_response(response))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// What an Audible account is registered as, and whether it should sign in again
/// (`registration_profiles::RegistrationStatus`).
///
/// # Arguments (JSON string)
/// ```json
/// { "identity": { ...the account's stored identity... }, "audible_quality": "standard" }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeAudibleRegistrationStatus(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    #[derive(Deserialize)]
    struct Params {
        identity: serde_json::Value,
        audible_quality: String,
    }

    let params = jstring_to_string(&mut env, params_json);
    let response = catch_panic(move || {
        result_to_json(params.and_then(|json| {
            let params: Params = serde_json::from_str(&json)?;
            Ok(crate::api::registration_profiles::registration_status(
                &params.identity,
                &params.audible_quality,
            ))
        }))
    });
    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Build the cookies for this WebView session, or null when the sign-in uses none
/// (iPhone). Kotlin installs them on the returned domain without ever passing their
/// values through JavaScript.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeSignInCookies(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    #[derive(Deserialize)]
    struct Params {
        locale_code: String,
        device_serial: String,
        device_profile: crate::api::auth::DeviceProfile,
    }

    let params = jstring_to_string(&mut env, params_json);
    let response = catch_panic(move || {
        result_to_json(params.and_then(|json| {
            let params: Params = serde_json::from_str(&json)?;
            let locale = crate::api::auth::Locale::from_country_code(&params.locale_code)
                .ok_or_else(|| crate::LibationError::InvalidInput("Invalid locale".into()))?;
            crate::api::signin_cookies::build(
                &locale,
                &params.device_serial,
                &params.device_profile,
            )
        }))
    });
    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Parse OAuth callback URL to extract authorization code
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "callback_url": "https://localhost/callback?code=..."
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "authorization_code": "ABC123..."
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeParseOAuthCallback(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            callback_url: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let auth_code = crate::api::auth::parse_authorization_callback(&params.callback_url)?;

            let response = serde_json::json!({
                "authorization_code": auth_code,
            });

            Ok(success_response(response))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Exchange authorization code for complete registration response
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "locale_code": "us",
///   "authorization_code": "ABC123...",
///   "device_serial": "0123456789abcdefabcd",
///   "pkce_verifier": "..."
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "bearer": {
///       "access_token": "...",
///       "refresh_token": "...",
///       "expires_in": "3600"
///     },
///     "mac_dms": {
///       "device_private_key": "...",
///       "adp_token": "..."
///     },
///     "website_cookies": [...],
///     "store_authentication_cookie": { "cookie": "..." },
///     "device_info": { ... },
///     "customer_info": { ... }
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeExchangeAuthCode(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            locale_code: String,
            authorization_code: String,
            device_serial: String,
            pkce_verifier: String,
            /// Handset details from `android.os.Build`, also used for sign-in cookies.
            /// Older callers may omit them and use the default handset.
            #[serde(default)]
            device_profile: Option<crate::api::auth::DeviceProfile>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let locale = crate::api::auth::Locale::from_country_code(&params.locale_code)
                .ok_or_else(|| {
                    crate::LibationError::InvalidInput(format!(
                        "Invalid locale: {}",
                        params.locale_code
                    ))
                })?;

            let pkce = crate::api::auth::PkceChallenge {
                verifier: params.pkce_verifier,
                challenge: String::new(), // Not needed for exchange
                method: "S256".to_string(),
            };

            let profile = params.device_profile.unwrap_or_default();
            let result = RUNTIME.block_on(async {
                crate::api::auth::exchange_authorization_code_as(
                    &locale,
                    &params.authorization_code,
                    &params.device_serial,
                    &pkce,
                    &profile,
                )
                .await
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Refresh access token using refresh token
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "locale_code": "us",
///   "refresh_token": "...",
///   "device_serial": "0123456789abcdefabcd"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "access_token": "...",
///     "refresh_token": "...",
///     "expires_in": 3600,
///     "token_type": "Bearer"
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeRefreshAccessToken(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            locale_code: String,
            refresh_token: String,
            device_serial: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let locale = crate::api::auth::Locale::from_country_code(&params.locale_code)
                .ok_or_else(|| {
                    crate::LibationError::InvalidInput(format!(
                        "Invalid locale: {}",
                        params.locale_code
                    ))
                })?;

            // Single-flight with the sync path and the client's 401 refresh: a token
            // another caller just minted for this device is returned instead of asking
            // Amazon again, so the account the caller saves carries the newest token.
            let result = RUNTIME.block_on(async {
                crate::api::auth::refresh_access_token_shared(
                    &locale,
                    &params.refresh_token,
                    &params.device_serial,
                )
                .await
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Make a stored Audible account's access token good for at least `min_seconds_left`
/// more seconds, refreshing through the single-flight path only if needed.
///
/// The refreshed tokens are saved by patching the stored row's tokens (never by
/// overwriting the whole account JSON), and the account is returned as it is stored
/// afterwards. Callers use the returned account and save nothing themselves.
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "account_id": "amzn1.account...:us",   // matched regardless of case
///   "min_seconds_left": 1800               // optional, default 1800
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// { "success": true, "data": { "account": { ...stored account JSON object... } } }
/// ```
/// Errors carry `error_code`: `auth_expired` when Amazon refuses the refresh token (sign
/// in again), `network` when the token endpoint can't be reached, `not_found` for an
/// unknown account, `invalid_input` for a non-Audible account.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeEnsureValidToken(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_id: String,
            #[serde(default = "default_min_seconds_left")]
            min_seconds_left: i64,
        }

        fn default_min_seconds_left() -> i64 {
            30 * 60
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let account_json = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                crate::api::auth::ensure_stored_account_token(
                    db.pool(),
                    &params.account_id,
                    params.min_seconds_left,
                )
                .await
            })?;
            let account: serde_json::Value = serde_json::from_str(&account_json)?;

            Ok(success_response(serde_json::json!({ "account": account })))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get activation bytes for DRM decryption
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "locale_code": "us",
///   "access_token": "..."
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "activation_bytes": "1CEB00DA"
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetActivationBytes(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        // Takes the whole account: this endpoint is signed with the device key from
        // registration, not authenticated with the access token.
        #[derive(Deserialize)]
        struct Params {
            locale_code: String,
            account_json: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let locale = crate::api::auth::Locale::from_country_code(&params.locale_code)
                .ok_or_else(|| {
                    crate::LibationError::InvalidInput(format!(
                        "Invalid locale: {}",
                        params.locale_code
                    ))
                })?;

            let account: crate::api::auth::Account = serde_json::from_str(&params.account_json)
                .map_err(|e| {
                    crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
                })?;
            let identity = account.identity.as_ref().ok_or_else(|| {
                crate::LibationError::InvalidInput("Account is not signed in".to_string())
            })?;

            let result = RUNTIME.block_on(async {
                crate::api::auth::get_activation_bytes(
                    &locale,
                    &identity.adp_token,
                    &identity.device_private_key,
                    identity.registration_profile().family(),
                )
                .await
            })?;

            let response = serde_json::json!({
                "activation_bytes": result,
            });

            Ok(success_response(response))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// LIBRARY FUNCTIONS
// ============================================================================

// Database functions - UnwindSafe issues fixed with AssertUnwindSafe

/// Synchronize library from Audible API
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "account_json": "{...}" // serialized Account object
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "total_items": 150,
///     "books_added": 10,
///     "books_updated": 140,
///     "books_absent": 0,
///     "errors": []
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeSyncLibrary(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_json: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let account: crate::api::auth::Account = serde_json::from_str(&params.account_json)
                .map_err(|e| {
                    crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
                })?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;

                let mut client = crate::api::client::AudibleClient::new(account.clone())?
                    .with_token_store(db.pool().clone());

                client.sync_library(&db, &account).await
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Synchronize a single page of library from Audible API
///
/// This allows for progressive UI updates by fetching one page at a time.
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "account_json": "{...}", // serialized Account object
///   "page": 1, // page number (1-indexed)
///   "import_plus_titles": true, // optional, default true (Libation 368e6952)
///   "marketplace": "uk" // optional: another store of the account; absent = home store
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "total_items": 50,
///     "total_library_count": 150, // Audible's Total-Count header when sent
///     "books_added": 10,
///     "books_updated": 40,
///     "books_absent": 0,
///     "errors": [],
///     "notes": [],
///     "has_more": true
///   }
/// }
/// ```
/// Errors carry `error_code` (`auth_expired`, `network`, ...): a worker stops on
/// `auth_expired` instead of retrying every page.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeSyncLibraryPage(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_json: String,
            page: i32,
            #[serde(default = "default_true")]
            import_plus_titles: bool,
            /// The store to scan, as a country code (`"uk"`); absent = the home store.
            #[serde(default)]
            marketplace: Option<String>,
        }
        fn default_true() -> bool {
            true
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;

                // Ensure token is valid before making API calls
                let account_json = crate::api::auth::ensure_valid_token(
                    db.pool(),
                    &params.account_json,
                    30, // Refresh if expiring within 30 minutes
                )
                .await?;

                let account: crate::api::auth::Account = serde_json::from_str(&account_json)
                    .map_err(|e| {
                        crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
                    })?;

                // One device registration covers every marketplace: the same tokens, sent
                // to the requested store's host.
                let mut client =
                    crate::api::client::AudibleClient::for_store(account.clone(), params.marketplace.as_deref())?
                        .with_token_store(db.pool().clone());

                let options = crate::api::library::LibrarySyncOptions {
                    import_plus_titles: params.import_plus_titles,
                };
                client
                    .sync_library_page_with(&db, &account, params.page, &options)
                    .await
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// MULTI-PROVIDER FUNCTIONS (generic, provider-parameterized)
// ============================================================================
// These dispatch to the provider registry (crate::providers) by `provider` id,
// so a new provider needs no new native functions. See providers/mod.rs.

/// Log in to a provider with credential fields (password providers).
/// Params: `{ "provider": "librofm", "fields": { "username": .., "password": .. } }`
/// Returns the opaque credential blob to persist. (Audible uses its OAuth flow.)
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeProviderLogin(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            provider: String,
            fields: serde_json::Value,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let id = crate::providers::ProviderId::from_str(&params.provider)?;
            let provider = crate::providers::AnyProvider::get(id)?;

            let creds = RUNTIME
                .block_on(async { provider.as_provider().login(params.fields).await })?;

            Ok(success_response(creds))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Check for newer client profiles (store User-Agents etc.; see `client_profiles`).
/// Params: `{ "db_path": .. }`. Fetches at most daily; returns a `RefreshOutcome`.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeRefreshClientProfiles(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
        }

        match (move || -> crate::Result<String> {
            let params: Params = serde_json::from_str(&params_str_result?)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;
            let outcome = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                crate::client_profiles::refresh(&db, crate::client_profiles::DAILY).await
            })?;
            Ok(success_response(outcome))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Read a file's identity tags (`tags::read_identity`) for the folder scan.
/// Params: `{ "fd": <open file descriptor> }`. The descriptor stays the caller's: it is
/// duplicated here and the duplicate closed when done. Returns the `FileIdentity` plus
/// `ids`, its candidate product ids.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeReadFileIdentity(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            fd: i32,
        }
        #[derive(Serialize)]
        struct Out {
            #[serde(flatten)]
            identity: crate::tags::FileIdentity,
            ids: Vec<String>,
        }

        match (move || -> crate::Result<String> {
            use std::os::fd::BorrowedFd;
            let params: Params = serde_json::from_str(&params_str_result?)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;
            if params.fd < 0 {
                return Err(crate::LibationError::InvalidInput("fd must be an open descriptor".into()));
            }
            // SAFETY: the caller keeps `fd` open for the duration of this call; we only
            // borrow it long enough to duplicate it, and own and close the duplicate.
            let owned = unsafe { BorrowedFd::borrow_raw(params.fd) }
                .try_clone_to_owned()
                .map_err(|e| crate::LibationError::InvalidInput(format!("fd: {e}")))?;
            let mut file = std::fs::File::from(owned);
            let identity = crate::tags::read_identity(&mut file)
                .map_err(|e| crate::LibationError::InvalidInput(format!("read: {e}")))?;
            let ids = identity.candidate_ids();
            Ok(success_response(Out { identity, ids }))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Write identity tags (`tags::write_m4b`) into an M4B/M4A the app just produced, before
/// it is copied to the user's folder. Params: `{ "path", "source", "id", "asin"?, "isbn"? }`.
/// Rewrites only the `moov` box (compactly: the file is still in the app's cache), and
/// drops a `©grp` holding the product id, which older builds wrote there.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeWriteFileIdentity(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            path: String,
            source: String,
            id: String,
            #[serde(default)]
            asin: Option<String>,
            #[serde(default)]
            isbn: Option<String>,
            /// "rewrite": a checked copy renamed over the file, keeping its layout (a
            /// store's faststart M4B); otherwise compact, for the app's own conversion.
            #[serde(default)]
            mode: Option<String>,
        }

        match (move || -> crate::Result<String> {
            let p: Params = serde_json::from_str(&params_str_result?)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;
            let tags = crate::tags::IdentityTags { source: p.source, id: p.id, asin: p.asin, isbn: p.isbn };
            let path = std::path::Path::new(&p.path);
            let fail = |e: std::io::Error| crate::LibationError::InvalidInput(format!("tags: {e}"));
            if p.mode.as_deref() == Some("rewrite") {
                crate::tags::rewrite_m4b(path, &tags, true).map_err(fail)?;
                return Ok(success_response(serde_json::json!({ "in_place": false })));
            }
            let written = crate::tags::write_m4b(path, &tags, crate::tags::Placement::Compact, true).map_err(fail)?;
            Ok(success_response(serde_json::json!({ "in_place": written == crate::tags::Written::InPlace })))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Bring one already-downloaded file up to the current identity tags, in place.
/// Params: `{ "fd": <descriptor open for read+write>, "source", "id", "asin"?, "isbn"? }`.
/// Returns `{ "result": "updated" | "current" | "unsupported" }`. M4B/M4A only, written
/// crash-safely (`Placement::CrashSafe`): the file stays valid if the app is killed
/// mid-write, and a later run finishes the job. The descriptor stays the caller's.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeRetagFile(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            fd: i32,
            source: String,
            id: String,
            #[serde(default)]
            asin: Option<String>,
            #[serde(default)]
            isbn: Option<String>,
        }

        match (move || -> crate::Result<String> {
            use std::io::{Read, Seek, SeekFrom};
            use std::os::fd::BorrowedFd;
            let p: Params = serde_json::from_str(&params_str_result?)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;
            if p.fd < 0 {
                return Err(crate::LibationError::InvalidInput("fd must be an open descriptor".into()));
            }
            let io = |e: std::io::Error| crate::LibationError::InvalidInput(format!("retag: {e}"));
            // SAFETY: as in nativeReadFileIdentity — the caller keeps `fd` open for the
            // call; we own and close only our duplicate.
            let owned = unsafe { BorrowedFd::borrow_raw(p.fd) }.try_clone_to_owned().map_err(io)?;
            let mut file = std::fs::File::from(owned);
            let tags = crate::tags::IdentityTags { source: p.source, id: p.id, asin: p.asin, isbn: p.isbn };

            let mut head = [0u8; 8];
            file.seek(SeekFrom::Start(0)).map_err(io)?;
            let is_mp4 = file.read(&mut head).map_err(io)? == 8 && &head[4..8] == b"ftyp";
            let result = if !is_mp4 {
                "unsupported"
            } else if crate::tags::is_current(&crate::tags::read_identity(&mut file).map_err(io)?, &tags) {
                "current"
            } else {
                crate::tags::write_m4b_file(&mut file, &tags, crate::tags::Placement::CrashSafe, true).map_err(io)?;
                "updated"
            };
            Ok(success_response(serde_json::json!({ "result": result })))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Sync one page of a provider's owned library into the DB.
/// Params: `{ "provider": .., "db_path": .., "account_json": .., "page": 1 }`
/// Returns `SyncStats` (carries `has_more`). Generalizes nativeSyncLibraryPage.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeProviderSyncLibraryPage(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            provider: String,
            db_path: String,
            account_json: String,
            page: i32,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let id = crate::providers::ProviderId::from_str(&params.provider)?;
            let provider = crate::providers::AnyProvider::get(id)?;
            let creds: crate::providers::CredentialBlob =
                serde_json::from_str(&params.account_json).map_err(|e| {
                    crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
                })?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                provider
                    .as_provider()
                    .sync_library_page(&db, &creds, params.page)
                    .await
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Start a paged library sync whose end will mark unseen books absent. Call it before
/// requesting page 1, and pass the returned generation to `nativeMarkAbsentAfterSync`.
///
/// Call sequence, per account:
/// 1. `nativeBeginPagedSync({db_path, account_id})` → `{ "generation": n }`;
/// 2. every page through `nativeSyncLibraryPage` / `nativeProviderSyncLibraryPage`,
///    summing `total_items` and `items_failed` and counting pages given up on;
/// 3. `nativeMarkAbsentAfterSync({.., generation: n, ..})`.
///
/// Params: `{ "db_path": .., "account_id": .. }`. Returns `{ "generation": n }`.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeBeginPagedSync(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_id: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let generation = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                // The stored spelling, which the sync stamps books with.
                let account_id =
                    crate::storage::accounts::resolve_account_id(db.pool(), &params.account_id)
                        .await?
                        .unwrap_or(params.account_id);
                crate::storage::queries::begin_paged_sync(db.pool(), &account_id).await
            })?;

            Ok(success_response(serde_json::json!({ "generation": generation })))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// After a paged sync has finished, flag the account's books that it did not see as
/// absent (`BookAccounts.absent_from_last_scan`). Provider-agnostic; nothing is deleted.
/// See `nativeBeginPagedSync` for the call sequence.
///
/// Params: `{ "db_path": .., "account_id": .., "generation": <from nativeBeginPagedSync>,
/// "reached_end": <last page had has_more == false>, "pages_skipped": n,
/// "items_failed": <sum of items_failed>, "items_seen": <sum of total_items> }`.
/// Returns `{ "marked": n, "skipped": null | "<why nothing was marked>" }`. Marks nothing
/// unless the sync reached the end with no skipped page and no failed item.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeMarkAbsentAfterSync(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_id: String,
            #[serde(flatten)]
            report: crate::storage::queries::PagedSyncReport,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let account_id =
                    crate::storage::accounts::resolve_account_id(db.pool(), &params.account_id)
                        .await?
                        .unwrap_or(params.account_id);
                crate::storage::queries::mark_absent_after_paged_sync(
                    db.pool(),
                    &account_id,
                    &params.report,
                )
                .await
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Remove an Audible Plus title from the user's Audible library, then mark it absent here
/// for that account. Refuses (`invalid_input`) a book that isn't a Plus title, and
/// (`not_found`) one the account doesn't hold, before sending anything: this writes to
/// the user's Audible account. Upstream: Libation 1514de54 / c95dccd2, AudibleApi
/// `RemoveItemFromLibraryAsync` (`DELETE /1.0/library/item/{asin}/default_iphone_loan_id`).
///
/// Params: `{ "db_path": .., "account_id": .., "asin": .. }`.
/// Returns `{ "removed": bool }`: false when Audible answered but did not confirm the
/// removal. Errors carry `error_code` (`auth_expired`, `network`, ...).
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeRemoveFromAudibleLibrary(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_id: String,
            asin: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let removed = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                // A fresh token first: the removal is one request the user asked for, and
                // a 401 on it would otherwise cost a refresh mid-request.
                let account_json = crate::api::auth::ensure_stored_account_token(
                    db.pool(),
                    &params.account_id,
                    5 * 60,
                )
                .await?;
                let account: crate::api::auth::Account = serde_json::from_str(&account_json)
                    .map_err(|e| {
                        crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
                    })?;
                let account_id = account.account_id.clone();
                // The DELETE goes to the store the title was scanned from.
                let client = book_store_client(&db, account, &params.asin).await?;
                client
                    .remove_plus_title_from_library(&db, &account_id, &params.asin)
                    .await
            })?;

            Ok(success_response(serde_json::json!({ "removed": removed })))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Ask every other store of the account's kind whether it holds titles for this login
/// (upstream `MarketplaceProbe.cs`): one store at a time, only when the user asks.
///
/// Params: `{ "db_path": .., "account_id": .. }`.
/// Returns `{ "marketplaces": [MarketplaceProbeResult] }`, each with `country_code`, `name`,
/// `outcome` (`already_scanned` | `scanned_by_another_account` | `titles_found` | `empty` |
/// `failed`), `title_count`, `claimed_by`, `error`. Errors carry `error_code`. The licence
/// cooldown isn't visible here; the Kotlin binding refuses during it.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeProbeMarketplaces(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_id: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let marketplaces = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                // The stored account (it carries the extras already ticked), with a token
                // that lasts the whole probe: a 401 halfway would fail every later store.
                let account_json = crate::api::auth::ensure_stored_account_token(
                    db.pool(),
                    &params.account_id,
                    5 * 60,
                )
                .await?;
                let account: crate::api::auth::Account = serde_json::from_str(&account_json)
                    .map_err(|e| {
                        crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
                    })?;
                crate::api::marketplaces::probe(&db, &account).await
            })?;

            Ok(success_response(serde_json::json!({ "marketplaces": marketplaces })))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Set the extra stores an account's library scan covers (replacing the current list).
///
/// Params: `{ "db_path": .., "account_id": .., "marketplaces": ["uk", "de"] }` (country
/// codes; the home store and unknown codes are dropped). Returns
/// `{ "additional_marketplaces": [..] }`, the canonical list saved. A store another account
/// of the same login already scans fails with `error_code` `marketplace_claimed`.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeSetAccountMarketplaces(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_id: String,
            #[serde(default)]
            marketplaces: Vec<String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let saved = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                crate::storage::accounts::set_additional_marketplaces(
                    db.pool(),
                    &params.account_id,
                    &params.marketplaces,
                )
                .await
            })?;

            Ok(success_response(serde_json::json!({ "additional_marketplaces": saved })))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Produce the typed download plan for one book.
/// Params: `{ "provider": .., "db_path": .., "account_json": .., "item_ref": <asin/isbn>,
///            "options": { .. } }` — `options` carries provider-specific download
/// settings (e.g. Libro.fm `{"format":"parts"|"m4b"}`) and may be omitted.
/// Returns a `DownloadPlan` (parts: plain/aaxc/zip) for the download engine.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeProviderGetDownloadPlan(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            provider: String,
            db_path: String,
            account_json: String,
            item_ref: String,
            #[serde(default)]
            options: crate::providers::PlanOptions,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let id = crate::providers::ProviderId::from_str(&params.provider)?;
            let provider = crate::providers::AnyProvider::get(id)?;
            let creds: crate::providers::CredentialBlob =
                serde_json::from_str(&params.account_json).map_err(|e| {
                    crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
                })?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                provider
                    .as_provider()
                    .download_plan(&db, &creds, &params.item_ref, &params.options)
                    .await
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Synchronize one page of episodes for a podcast or periodical parent.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeSyncPodcastEpisodes(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_json: String,
            parent_asin: String,
            offset: i32,
            limit: i32,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;

                let account_json =
                    crate::api::auth::ensure_valid_token(db.pool(), &params.account_json, 30)
                        .await?;

                let account: crate::api::auth::Account = serde_json::from_str(&account_json)
                    .map_err(|e| {
                        crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
                    })?;

                // Episodes live in the store the parent was scanned from.
                let client = book_store_client(&db, account.clone(), &params.parent_asin).await?;

                client
                    .sync_podcast_episodes_page(
                        &db,
                        &account,
                        &params.parent_asin,
                        params.offset,
                        params.limit,
                    )
                    .await
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get books from database with pagination
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "offset": 0,
///   "limit": 50
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "books": [...],
///     "total_count": 150
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetBooks(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            offset: i64,
            limit: i64,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let books = crate::storage::queries::list_books_with_relations(
                    db.pool(),
                    params.limit,
                    params.offset,
                )
                .await?;
                let total_count = crate::storage::queries::count_books(db.pool()).await?;
                let file_paths =
                    crate::storage::queries::get_completed_download_paths(db.pool()).await?;

                // Convert BookWithRelations to JSON with arrays for authors/narrators
                let books_json: Vec<serde_json::Value> = books.iter().map(|book| {
                    serde_json::json!({
                        "id": book.book_id,
                        "audible_product_id": book.audible_product_id,
                        "source": book.source,
                        "isbn": book.isbn,
                        "copyright": book.copyright,
                        "included_until": book.included_until,
                        "absent": book.absent,
                        "plus_accounts": book.plus_accounts.as_deref()
                            .map(|a| a.split(',').filter(|s| !s.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "absent_accounts": book.absent_accounts.as_deref()
                            .map(|a| a.split(',').filter(|s| !s.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "title": book.title,
                        "subtitle": book.subtitle,
                        "description": book.description,
                        "duration_seconds": book.length_in_minutes * 60,
                        "language": book.language,
                        "rating": book.rating_overall,
                        "cover_url": book.picture_large,
                        "release_date": book.date_published,
                        "purchase_date": book.purchase_date,
                        "created_at": book.created_at,
                        "updated_at": book.updated_at,
                        "authors": book.authors_str.as_ref()
                            .map(|s| s.split(", ").filter(|a| !a.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "narrators": book.narrators_str.as_ref()
                            .map(|s| s.split(", ").filter(|n| !n.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "publisher": book.publisher,
                        "series_name": book.series_name,
                        "series_sequence": book.series_sequence,
                        "file_path": file_paths.get(&book.audible_product_id).cloned(),
                        "pdf_url": book.pdf_url,
                        "is_finished": book.is_finished,
                        "is_downloadable": book.is_downloadable,
                        "is_ayce": book.is_ayce,
                        "origin_asin": book.origin_asin,
                        "episode_number": book.episode_number,
                        "content_delivery_type": book.content_delivery_type,
                        "is_abridged": book.is_abridged,
                        "is_spatial": book.is_spatial,
                        "source": book.source.as_deref().unwrap_or("audible"),
                    })
                }).collect();

                let response = serde_json::json!({
                    "books": books_json,
                    "total_count": total_count,
                });

                Ok::<_, crate::LibationError>(response)
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get a single book by exact ASIN with all relations
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "asin": "B07T2F8VJM"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": { book object with all fields }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetBookByAsin(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            asin: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let book = crate::storage::queries::find_book_with_relations_by_asin(
                    db.pool(),
                    &params.asin,
                )
                .await?;

                if let Some(book) = book {
                    let file_path = crate::storage::queries::get_book_file_path(
                        db.pool(),
                        &book.audible_product_id,
                    )
                    .await?;

                    let book_json = serde_json::json!({
                        "id": book.book_id,
                        "audible_product_id": book.audible_product_id,
                        "source": book.source,
                        "isbn": book.isbn,
                        "copyright": book.copyright,
                        "included_until": book.included_until,
                        "absent": book.absent,
                        "plus_accounts": book.plus_accounts.as_deref()
                            .map(|a| a.split(',').filter(|s| !s.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "absent_accounts": book.absent_accounts.as_deref()
                            .map(|a| a.split(',').filter(|s| !s.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "title": book.title,
                        "subtitle": book.subtitle,
                        "description": book.description,
                        "duration_seconds": book.length_in_minutes * 60,
                        "language": book.language,
                        "rating": book.rating_overall,
                        "cover_url": book.picture_large,
                        "release_date": book.date_published,
                        "purchase_date": book.purchase_date,
                        "created_at": book.created_at,
                        "updated_at": book.updated_at,
                        "authors": book.authors_str.as_ref()
                            .map(|s| s.split(", ").filter(|a| !a.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "narrators": book.narrators_str.as_ref()
                            .map(|s| s.split(", ").filter(|n| !n.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "publisher": book.publisher,
                        "series_name": book.series_name,
                        "series_sequence": book.series_sequence,
                        "file_path": file_path,
                        "pdf_url": book.pdf_url,
                        "is_finished": book.is_finished,
                        "is_downloadable": book.is_downloadable,
                        "is_ayce": book.is_ayce,
                        "origin_asin": book.origin_asin,
                        "episode_number": book.episode_number,
                        "content_delivery_type": book.content_delivery_type,
                        "is_abridged": book.is_abridged,
                        "is_spatial": book.is_spatial,
                        "source": book.source.as_deref().unwrap_or("audible"),
                    });
                    Ok::<_, crate::LibationError>(book_json)
                } else {
                    Err(crate::LibationError::not_found(format!(
                        "Book not found: {}",
                        params.asin
                    )))
                }
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Read an Audible title's synced audio versions or check its catalogue on request.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetBookAudioVersions(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    #[derive(Deserialize)]
    struct Params {
        db_path: String,
        asin: String,
        #[serde(default)]
        check_catalog: bool,
    }

    let params = jstring_to_string(&mut env, params_json);
    let response = catch_panic(move || {
        result_to_json(params.and_then(|json| {
            let params: Params = serde_json::from_str(&json)?;
            RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                crate::api::library::get_book_audio_versions(
                    &db,
                    &params.asin,
                    params.check_catalog,
                )
                .await
            })
        }))
    });
    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Search books by title
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "query": "harry potter",
///   "limit": 20
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "books": [...]
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeSearchBooks(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            query: String,
            limit: i64,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let books = crate::storage::queries::search_books_by_title(
                    db.pool(),
                    &params.query,
                    params.limit,
                )
                .await?;

                let response = serde_json::json!({
                    "books": books,
                });

                Ok::<_, crate::LibationError>(response)
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get books with search, filter, and sort parameters
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "offset": 0,
///   "limit": 100,
///   "search_query": "harry potter",  // optional
///   "series_name": "Harry Potter",   // optional
///   "category": "Fantasy",           // optional
///   "spatial_only": true,            // optional, defaults to false
///   "sort_field": "title",           // "title" | "release_date" | "date_added" | "series" | "length" | "downloaded"
///   "sort_direction": "asc",         // "asc" | "desc"
///   "downloaded_group_sort_field": "title",
///   "downloaded_group_sort_direction": "asc"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "books": [...],
///     "total_count": 123
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetBooksWithFilters(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            offset: i64,
            limit: i64,
            search_query: Option<String>,
            series_name: Option<String>,
            category: Option<String>,
            sort_field: Option<String>,
            sort_direction: Option<String>,
            downloaded_group_sort_field: Option<String>,
            downloaded_group_sort_direction: Option<String>,
            source: Option<String>,
            account: Option<String>,
            origin_asin: Option<String>,
            include_podcasts: Option<bool>,
            #[serde(default)]
            podcasts_only: bool,
            #[serde(default)]
            spatial_only: bool,
            // Multi-select filters; the single-value fields above are kept
            // for backward compatibility and merged in.
            #[serde(default)]
            series_names: Vec<String>,
            #[serde(default)]
            categories: Vec<String>,
            #[serde(default)]
            accounts: Vec<String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;

                // Build query parameters
                let mut query_params = crate::storage::BookQueryParams::with_defaults();
                query_params.search_query = params.search_query;
                query_params.series_names = params.series_names;
                if let Some(series) = params.series_name {
                    query_params.series_names.push(series);
                }
                query_params.categories = params.categories;
                if let Some(category) = params.category {
                    query_params.categories.push(category);
                }
                query_params.source = params.source;
                query_params.accounts = params.accounts;
                if let Some(account) = params.account {
                    query_params.accounts.push(account);
                }
                query_params.origin_asin = params.origin_asin;
                query_params.include_podcasts = params.include_podcasts.unwrap_or(true);
                query_params.podcasts_only = params.podcasts_only;
                query_params.spatial_only = params.spatial_only;
                query_params.limit = params.limit;
                query_params.offset = params.offset;

                // Parse sort field
                if let Some(field) = params.sort_field {
                    query_params.sort_field = match field.as_str() {
                        "title" => Some(crate::storage::SortField::Title),
                        "release_date" => Some(crate::storage::SortField::ReleaseDate),
                        "date_added" => Some(crate::storage::SortField::DateAdded),
                        "series" => Some(crate::storage::SortField::Series),
                        "length" => Some(crate::storage::SortField::Length),
                        "downloaded" => Some(crate::storage::SortField::Downloaded),
                        _ => None,
                    };
                }

                if let Some(field) = params.downloaded_group_sort_field {
                    query_params.downloaded_group_sort_field = match field.as_str() {
                        "title" => Some(crate::storage::SortField::Title),
                        "release_date" => Some(crate::storage::SortField::ReleaseDate),
                        "date_added" => Some(crate::storage::SortField::DateAdded),
                        "series" => Some(crate::storage::SortField::Series),
                        "length" => Some(crate::storage::SortField::Length),
                        _ => None,
                    };
                }

                // Parse sort direction
                if let Some(dir) = params.sort_direction {
                    query_params.sort_direction = match dir.as_str() {
                        "asc" => Some(crate::storage::SortDirection::Asc),
                        "desc" => Some(crate::storage::SortDirection::Desc),
                        _ => None,
                    };
                }

                if let Some(dir) = params.downloaded_group_sort_direction {
                    query_params.downloaded_group_sort_direction = match dir.as_str() {
                        "asc" => Some(crate::storage::SortDirection::Asc),
                        "desc" => Some(crate::storage::SortDirection::Desc),
                        _ => None,
                    };
                }

                let books =
                    crate::storage::queries::list_books_with_filters(db.pool(), &query_params)
                        .await?;
                let total_count =
                    crate::storage::queries::count_books_with_filters(db.pool(), &query_params)
                        .await?;
                let file_paths =
                    crate::storage::queries::get_completed_download_paths(db.pool()).await?;

                // Convert BookWithRelations to JSON with arrays for authors/narrators
                let books_json: Vec<serde_json::Value> = books.iter().map(|book| {
                    serde_json::json!({
                        "id": book.book_id,
                        "audible_product_id": book.audible_product_id,
                        "source": book.source,
                        "isbn": book.isbn,
                        "copyright": book.copyright,
                        "included_until": book.included_until,
                        "absent": book.absent,
                        "plus_accounts": book.plus_accounts.as_deref()
                            .map(|a| a.split(',').filter(|s| !s.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "absent_accounts": book.absent_accounts.as_deref()
                            .map(|a| a.split(',').filter(|s| !s.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "title": book.title,
                        "subtitle": book.subtitle,
                        "description": book.description,
                        "duration_seconds": book.length_in_minutes * 60,
                        "content_type": book.content_type,
                        "language": book.language,
                        "rating": book.rating_overall,
                        "cover_url": book.picture_large,
                        "release_date": book.date_published,
                        "purchase_date": book.purchase_date,
                        "created_at": book.created_at,
                        "updated_at": book.updated_at,
                        "authors": book.authors_str.as_ref()
                            .map(|s| s.split(", ").filter(|a| !a.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "narrators": book.narrators_str.as_ref()
                            .map(|s| s.split(", ").filter(|n| !n.is_empty()).collect::<Vec<_>>())
                            .unwrap_or_default(),
                        "publisher": book.publisher,
                        "series_name": book.series_name,
                        "series_sequence": book.series_sequence,
                        "file_path": file_paths.get(&book.audible_product_id).cloned(),
                        "pdf_url": book.pdf_url,
                        "is_finished": book.is_finished,
                        "is_downloadable": book.is_downloadable,
                        "is_ayce": book.is_ayce,
                        "origin_asin": book.origin_asin,
                        "episode_number": book.episode_number,
                        "content_delivery_type": book.content_delivery_type,
                        "is_abridged": book.is_abridged,
                        "is_spatial": book.is_spatial,
                        "source": book.source.as_deref().unwrap_or("audible"),
                        "account": book.account,
                    })
                }).collect();

                let response = serde_json::json!({
                    "books": books_json,
                    "total_count": total_count,
                });

                Ok::<_, crate::LibationError>(response)
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get all unique series names from library
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "series": ["Harry Potter", "Lord of the Rings", ...]
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetAllSeries(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let series = crate::storage::queries::list_all_series(db.pool()).await?;

                let response = serde_json::json!({
                    "series": series,
                });

                Ok::<_, crate::LibationError>(response)
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Export the database to a single consistent file via VACUUM INTO
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeExportDatabase(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            dest_path: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            // VACUUM INTO refuses to overwrite an existing file
            let _ = std::fs::remove_file(&params.dest_path);

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                sqlx::query("VACUUM INTO ?")
                    .bind(&params.dest_path)
                    .execute(db.pool())
                    .await?;

                let response = serde_json::json!({
                    "dest_path": params.dest_path,
                });

                Ok::<_, crate::LibationError>(response)
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get all unique categories/genres from library
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "categories": ["Fantasy", "Science Fiction", ...]
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetAllCategories(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let categories = crate::storage::queries::list_all_categories(db.pool()).await?;

                let response = serde_json::json!({
                    "categories": categories,
                });

                Ok::<_, crate::LibationError>(response)
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// DOWNLOAD FUNCTIONS
// ============================================================================

/// Download audiobook file
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "asin": "B012345678",
///   "access_token": "...",
///   "locale_code": "us",
///   "output_path": "/storage/emulated/0/Download/book.aax"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "bytes_downloaded": 123456789,
///     "output_path": "/storage/emulated/0/Download/book.aax"
///   }
/// }
/// ```

// ============================================================================
// DECRYPTION FUNCTIONS
// ============================================================================

/// Decrypt AAX file to M4B using activation bytes
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "input_path": "/storage/emulated/0/Download/book.aax",
///   "output_path": "/storage/emulated/0/Download/book.m4b",
///   "activation_bytes": "1CEB00DA"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "output_path": "/storage/emulated/0/Download/book.m4b",
///     "file_size": 123456789
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeDecryptAAX(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            input_path: String,
            output_path: String,
            activation_bytes: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let activation_bytes =
                crate::crypto::activation::ActivationBytes::from_hex(&params.activation_bytes)?;

            let result = RUNTIME.block_on(async {
                let decrypter = crate::crypto::aax::AaxDecrypter::new(activation_bytes);

                let input_path = std::path::Path::new(&params.input_path);
                let output_path = std::path::Path::new(&params.output_path);

                decrypter.decrypt_file(input_path, output_path).await?;

                let file_size = tokio::fs::metadata(output_path)
                    .await
                    .map(|m| m.len())
                    .unwrap_or(0);

                let response = serde_json::json!({
                    "output_path": params.output_path,
                    "file_size": file_size,
                });

                Ok::<_, crate::LibationError>(response)
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// DATABASE FUNCTIONS
// ============================================================================

/// Initialize database at specified path
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "initialized": true
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeInitDatabase(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let _db = crate::storage::Database::new(&params.db_path).await?;

                let response = serde_json::json!({
                    "initialized": true,
                });

                Ok::<_, crate::LibationError>(response)
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// UTILITY FUNCTIONS
// ============================================================================

/// Validate activation bytes format
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "activation_bytes": "1CEB00DA"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "valid": true
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeValidateActivationBytes(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            activation_bytes: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let valid =
                crate::crypto::activation::ActivationBytes::from_hex(&params.activation_bytes)
                    .is_ok();

            let response = serde_json::json!({
                "valid": valid,
            });

            Ok(success_response(response))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get list of supported locales
///
/// # Arguments (JSON string)
/// ```json
/// {}
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "locales": [
///       {"country_code": "us", "name": "United States", "domain": "audible.com"},
///       ...
///     ]
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetSupportedLocales(
    mut env: JNIEnv,
    _class: JClass,
    _params_json: JString,
) -> jstring {
    let response = catch_panic(move || {
        let locales = crate::api::auth::Locale::all();

        let response = serde_json::json!({
            "locales": locales,
        });

        success_response(response)
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Build file path using naming pattern
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "asin": "B07T2F8VJM",
///   "naming_pattern": "author_series_book"  // or "flat_file", "author_book_folder"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "file_path": "Dennis E. Taylor/Bobiverse 3 - All These Worlds/Bobiverse 3 - All These Worlds.m4b"
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeBuildFilePath(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            asin: String,
            naming_pattern: String,
            #[serde(default)]
            podcast_naming_pattern: Option<String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                // Get book metadata
                let db = crate::storage::Database::new(&params.db_path).await?;
                let book = crate::storage::queries::find_book_with_relations_by_asin(
                    db.pool(),
                    &params.asin,
                )
                .await?
                .ok_or_else(|| {
                    crate::LibationError::not_found(format!("Book not found: {}", params.asin))
                })?;

                // Parse naming pattern
                let pattern =
                    crate::file::paths::NamingPattern::from_string(&params.naming_pattern)
                        .unwrap_or(crate::file::paths::NamingPattern::AuthorSeriesBook);

                let delivery_type = book
                    .content_delivery_type
                    .as_deref()
                    .unwrap_or_default()
                    .to_lowercase();
                let has_origin_asin = book
                    .origin_asin
                    .as_deref()
                    .map(|asin| !asin.trim().is_empty())
                    .unwrap_or(false);
                let parent_book = if let Some(parent_asin) = book
                    .origin_asin
                    .as_deref()
                    .filter(|asin| !asin.trim().is_empty())
                {
                    crate::storage::queries::find_book_with_relations_by_asin(
                        db.pool(),
                        parent_asin,
                    )
                    .await?
                } else {
                    None
                };
                let parent_delivery_type = parent_book
                    .as_ref()
                    .and_then(|parent| parent.content_delivery_type.as_deref())
                    .unwrap_or_default()
                    .to_lowercase();
                let has_podcast_parent = parent_delivery_type.contains("podcast")
                    || parent_delivery_type.contains("periodical");
                let is_podcast_episode = delivery_type.contains("podcastepisode")
                    || (has_podcast_parent && has_origin_asin)
                    || (has_origin_asin && book.episode_number.is_some());

                let file_path = if is_podcast_episode {
                    let parent_title = parent_book
                        .as_ref()
                        .map(|parent| parent.title.clone())
                        .unwrap_or_else(|| "Podcasts".to_string());

                    let date_prefix = book
                        .date_published
                        .as_deref()
                        .map(|date| date.chars().take(10).collect::<String>())
                        .filter(|date| !date.trim().is_empty())
                        .unwrap_or_else(|| "0000-00-00".to_string());
                    let episode_name = format!("{} - {}", date_prefix, book.title);
                    let podcast_pattern = params
                        .podcast_naming_pattern
                        .as_deref()
                        .unwrap_or("podcast_episode_folder");
                    podcast_episode_path(&parent_title, &episode_name, podcast_pattern)
                } else {
                    // Convert to AudioMetadata
                    let metadata = book.to_audio_metadata();

                    // Build path
                    crate::file::paths::build_file_path(&metadata, pattern, "m4b")?
                };

                Ok::<_, crate::LibationError>(serde_json::json!({
                    "file_path": file_path,
                }))
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get customer information from Audible API
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "locale_code": "us",
///   "access_token": "Atna|..."
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "name": "John Doe",
///     "given_name": "John",
///     "email": "john@example.com"
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetCustomerInformation(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        // Takes the whole account: /1.0/customer/information is an ADP-signed request, so
        // a synthesised identity with empty device credentials can never authenticate.
        struct Params {
            locale_code: String,
            #[serde(default)]
            account_json: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                // Get locale
                let locale = match params.locale_code.as_str() {
                    "us" => crate::api::auth::Locale::us(),
                    "uk" => crate::api::auth::Locale::uk(),
                    "de" => crate::api::auth::Locale::de(),
                    "fr" => crate::api::auth::Locale::fr(),
                    "ca" => crate::api::auth::Locale::ca(),
                    "au" => crate::api::auth::Locale::au(),
                    "it" => crate::api::auth::Locale::it(),
                    "es" => crate::api::auth::Locale::es(),
                    "in" => crate::api::auth::Locale::in_(),
                    "jp" => crate::api::auth::Locale::jp(),
                    _ => {
                        return Err(crate::LibationError::InvalidInput(format!(
                            "Unknown locale: {}",
                            params.locale_code
                        )))
                    }
                };

                // The stored account carries the ADP token and device key the signature
                // needs; anything less cannot reach this endpoint.
                let mut account: crate::api::auth::Account =
                    serde_json::from_str(&params.account_json).map_err(|e| {
                        crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
                    })?;

                match account.identity.as_mut() {
                    Some(identity) => identity.locale = locale.clone(),
                    None => {
                        return Err(crate::LibationError::InvalidInput(
                            "Account is not signed in".to_string(),
                        ))
                    }
                }

                let client = crate::api::client::AudibleClient::new(account)?;
                let customer_info = client.get_customer_information().await?;

                Ok::<_, crate::LibationError>(customer_info)
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// The Audible client a licence request is made with.
///
/// With the app database: the token is refreshed first if it expires within 30 minutes
/// (the licence POST is sent once and never refreshes on a 401), and any refresh — this
/// one, or the client's after a 401 on another request — is saved to the account row.
/// Without it, the account is used as given and a refresh lives only in this client.
///
/// The request goes to the book's store: with the database, the marketplace the book was
/// scanned from (see [`book_store_client`]); without it, the account's home store.
async fn licence_client(
    account_json: &str,
    db_path: Option<&str>,
    asin: &str,
) -> crate::Result<crate::api::client::AudibleClient> {
    let parse = |json: &str| -> crate::Result<crate::api::auth::Account> {
        serde_json::from_str(json).map_err(|e| {
            crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
        })
    };
    let Some(db_path) = db_path else {
        return crate::api::client::AudibleClient::new(parse(account_json)?);
    };
    let db = crate::storage::Database::new(db_path).await?;
    let account_json = crate::api::auth::ensure_valid_token(db.pool(), account_json, 30).await?;
    book_store_client(&db, parse(&account_json)?, asin).await
}

/// Download and decrypt an audiobook
///
/// # Parameters
/// JSON string with:
/// ```json
/// {
///   "accountJson": "{ ... }",  // Complete account JSON with identity
///   "asin": "B07T2F8VJM",
///   "outputDirectory": "/path/to/save",
///   "quality": "High"  // "Low", "Normal", "High", "Extreme"
/// }
/// ```
///
/// # Returns
/// JSON response:
/// ```json
/// {
///   "success": true,
///   "data": {
///     "outputPath": "/path/to/file.m4b",
///     "fileSize": 148080000,
///     "duration": 9783.3
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeDownloadBook(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            #[serde(rename = "accountJson")]
            account_json: String,
            asin: String,
            #[serde(rename = "outputDirectory")]
            output_directory: String,
            quality: String,
            #[serde(rename = "dbPath")]
            db_path: Option<String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                // Parse quality
                let quality = match params.quality.as_str() {
                    "Low" => crate::api::content::DownloadQuality::Low,
                    "Normal" => crate::api::content::DownloadQuality::Normal,
                    "High" => crate::api::content::DownloadQuality::High,
                    "Extreme" => crate::api::content::DownloadQuality::Extreme,
                    _ => crate::api::content::DownloadQuality::High,
                };

                // Create client (token refreshed and saved when db_path is given)
                let client =
                    licence_client(&params.account_json, params.db_path.as_deref(), &params.asin)
                        .await?;

                // Get download license
                let license = client
                    .build_download_license(&params.asin, quality, false)
                    .await?;

                // A 4-byte key is activation bytes, i.e. the legacy AAX fallback path
                // (FFmpeg takes -activation_bytes); 16 bytes is an AAXC key + IV pair.
                let activation_bytes = license
                    .decryption_keys
                    .as_ref()
                    .and_then(|keys| keys.first())
                    .filter(|k| k.key_part_1.len() == 4)
                    .map(|k| k.key_part_1.iter().map(|b| format!("{:02x}", b)).collect::<String>())
                    .unwrap_or_default();

                let file_type = if !activation_bytes.is_empty() {
                    "aax".to_string()
                } else if license.drm_type.is_encrypted() {
                    "aaxc".to_string()
                } else {
                    "mp3".to_string()
                };
                let default_extension = if file_type == "mp3" { "mp3" } else { "aax" };
                let file_extension = license
                    .download_url
                    .split('?')
                    .next()
                    .and_then(|path| path.rsplit('/').next())
                    .and_then(|name| name.rsplit_once('.').map(|(_, ext)| ext))
                    .filter(|ext| ext.chars().all(|ch| ch.is_ascii_alphanumeric()))
                    .unwrap_or(default_extension)
                    .to_ascii_lowercase();

                // Extract AAXC keys. Plain podcast MP3 downloads have no voucher.
                let (key_hex, iv_hex) = if !activation_bytes.is_empty() {
                    // AAX: the activation bytes stand in for both.
                    (String::new(), String::new())
                } else if let Some(ref keys) = license.decryption_keys {
                    if !keys.is_empty() && keys[0].key_part_1.len() == 16 {
                        let key = keys[0]
                            .key_part_1
                            .iter()
                            .map(|b| format!("{:02x}", b))
                            .collect::<String>();
                        let iv = if let Some(ref iv_bytes) = keys[0].key_part_2 {
                            iv_bytes
                                .iter()
                                .map(|b| format!("{:02x}", b))
                                .collect::<String>()
                        } else {
                            return Err(crate::LibationError::InvalidInput(
                                "No IV in AAXC keys".to_string(),
                            ));
                        };
                        (key, iv)
                    } else {
                        return Err(crate::LibationError::InvalidInput(
                            "Unsupported key format (only AAXC supported)".to_string(),
                        ));
                    }
                } else if !license.drm_type.is_encrypted() {
                    (String::new(), String::new())
                } else {
                    return Err(crate::LibationError::InvalidInput(
                        "No decryption keys in license".to_string(),
                    ));
                };

                // Download encrypted file to cache directory
                // (TypeScript layer will copy to user's chosen directory after decryption)
                let cache_dir = std::env::var("TMPDIR")
                    .or_else(|_| std::env::var("TEMP"))
                    .unwrap_or_else(|_| "/data/local/tmp".to_string());

                // Create audiobooks subdirectory in cache
                let audiobooks_cache = format!("{}/audiobooks", cache_dir.trim_end_matches('/'));
                let _ = std::fs::create_dir_all(&audiobooks_cache);

                let encrypted_path =
                    format!("{}/{}.{}", audiobooks_cache, params.asin, file_extension);
                let decrypted_path = if file_type == "mp3" {
                    encrypted_path.clone()
                } else {
                    format!("{}/{}.m4b", audiobooks_cache, params.asin)
                };

                // Download with reqwest
                let user_agent = crate::client_profiles::current().audible_download_user_agent;
                let http_client = reqwest::Client::new();
                let response = http_client
                    .get(&license.download_url)
                    .header("User-Agent", user_agent)
                    .send()
                    .await
                    .map_err(|e| crate::LibationError::NetworkError {
                        message: format!("Download request failed: {}", e),
                        is_transient: true,
                    })?;

                if !response.status().is_success() {
                    return Err(crate::LibationError::NetworkError {
                        message: format!("HTTP {}", response.status()),
                        is_transient: false,
                    });
                }

                use futures_util::StreamExt;
                use tokio::io::AsyncWriteExt;

                let mut file = tokio::fs::File::create(&encrypted_path)
                    .await
                    .map_err(|e| {
                        crate::LibationError::internal(format!(
                            "Failed to create file {}: {}",
                            encrypted_path, e
                        ))
                    })?;

                let mut stream = response.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| crate::LibationError::NetworkError {
                        message: format!("Stream error: {}", e),
                        is_transient: true,
                    })?;
                    file.write_all(&chunk).await.map_err(|e| {
                        crate::LibationError::internal(format!("Write failed: {}", e))
                    })?;
                }
                file.flush()
                    .await
                    .map_err(|e| crate::LibationError::internal(format!("Flush failed: {}", e)))?;

                // Return encrypted file path and decryption keys
                // The TypeScript/Kotlin layer will use FFmpeg-Kit to decrypt
                let file_metadata = tokio::fs::metadata(&encrypted_path).await.map_err(|e| {
                    crate::LibationError::not_found(format!(
                        "Downloaded file not found: {}",
                        encrypted_path
                    ))
                })?;

                // Fetch book metadata from database if db_path provided
                let book_metadata = if let Some(ref db_path) = params.db_path {
                    let db = crate::storage::Database::new(db_path).await?;
                    crate::storage::queries::find_book_with_relations_by_asin(
                        db.pool(),
                        &params.asin,
                    )
                    .await?
                } else {
                    None
                };

                // Return decryption info and metadata for FFmpeg-Kit to use
                #[derive(Serialize)]
                struct BookMetadata {
                    title: String,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    subtitle: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    authors: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    narrators: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    publisher: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    series_name: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    series_sequence: Option<f64>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    description: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    date_published: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    language: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    picture_large: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    picture_id: Option<String>,
                    /// The publisher's copyright line, when Audible gave one.
                    #[serde(skip_serializing_if = "Option::is_none")]
                    copyright: Option<String>,
                    audible_asin: String,
                }

                #[derive(Serialize)]
                struct DownloadResultWithKeys {
                    #[serde(rename = "encryptedPath")]
                    encrypted_path: String,
                    #[serde(rename = "outputPath")]
                    output_path: String,
                    #[serde(rename = "fileSize")]
                    file_size: u64,
                    #[serde(rename = "aaxcKey")]
                    aaxc_key: String,
                    #[serde(rename = "aaxcIv")]
                    aaxc_iv: String,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    metadata: Option<BookMetadata>,
                    /// See `nativeGetDownloadLicense`'s `throttled_fallback`.
                    #[serde(rename = "throttledFallback")]
                    throttled_fallback: bool,
                }

                let metadata = book_metadata.map(|b| BookMetadata {
                    title: b.title,
                    subtitle: b.subtitle,
                    authors: b.authors_str,
                    narrators: b.narrators_str,
                    publisher: b.publisher,
                    series_name: b.series_name,
                    series_sequence: b.series_sequence,
                    description: Some(b.description),
                    date_published: b.date_published,
                    language: b.language,
                    picture_large: b.picture_large,
                    picture_id: b.picture_id,
                    copyright: b.copyright,
                    audible_asin: params.asin.clone(),
                });

                Ok::<_, crate::LibationError>(DownloadResultWithKeys {
                    encrypted_path,
                    output_path: decrypted_path,
                    file_size: file_metadata.len(),
                    aaxc_key: key_hex,
                    aaxc_iv: iv_hex,
                    metadata,
                    throttled_fallback: license.throttled_fallback,
                })
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// LICENSE FUNCTIONS
// ============================================================================

/// What `nativeGetDownloadLicense` hands Kotlin (`DownloadOrchestrator`).
#[derive(Serialize)]
struct LicenseInfo {
    download_url: String,
    total_bytes: u64,
    drm_type: String,
    file_type: String,
    file_extension: String,
    aaxc_key: String,
    aaxc_iv: String,
    /// Set only for the legacy AAX fallback; 8 hex chars, per account.
    activation_bytes: String,
    request_headers: std::collections::HashMap<String, String>,
    /// Audible refused the AAXC licence as `CustomerThrottled` and this licence came
    /// from the AAX fallback: usable, but the account is throttled, so licence pacing
    /// must back off as if it had been refused (`DownloadLicense::throttled_fallback`).
    throttled_fallback: bool,
}

/// Get download license without downloading
///
/// This allows getting the license info (URL, keys, size) to enqueue in download manager
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "accountJson": "{ ... }",
///   "asin": "B07T2F8VJM",
///   "quality": "High"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "download_url": "https://...",
///     "total_bytes": 72000000,
///     "aaxc_key": "...",
///     "aaxc_iv": "...",
///     "request_headers": {"User-Agent": "..."},
///     "throttled_fallback": false
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetDownloadLicense(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            #[serde(rename = "accountJson")]
            account_json: String,
            asin: String,
            quality: String,
            /// Optional: with it the token is refreshed before the licence request and
            /// any refresh is saved (see `licence_client`).
            #[serde(rename = "dbPath", alias = "db_path", default)]
            db_path: Option<String>,
            /// Optional: `"xhe"` or `"spatial"`, the Widevine rendition to ask for first
            /// (`api::widevine::WidevineRendition`). A licence granted as Widevine comes
            /// back with `file_type: "widevine"` and the PSSH to licence it with; any
            /// other answer is the ordinary licence. Unset, or a name this build does
            /// not know, asks for the standard ADRM licence.
            #[serde(default)]
            widevine: Option<String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            // The licence data as JSON: a Widevine licence has a different shape from the
            // standard one, so the block yields JSON rather than one struct for both.
            let result: serde_json::Value = RUNTIME.block_on(async {
                let quality = match params.quality.as_str() {
                    "Low" => crate::api::content::DownloadQuality::Low,
                    "Normal" => crate::api::content::DownloadQuality::Normal,
                    "High" => crate::api::content::DownloadQuality::High,
                    "Extreme" => crate::api::content::DownloadQuality::Extreme,
                    _ => crate::api::content::DownloadQuality::High,
                };

                let client =
                    licence_client(&params.account_json, params.db_path.as_deref(), &params.asin)
                        .await?;
                let rendition = params
                    .widevine
                    .as_deref()
                    .and_then(crate::api::widevine::WidevineRendition::parse);
                let license = match rendition {
                    Some(rendition) => {
                        match client
                            .build_download_license_preferring_widevine(&params.asin, quality, rendition)
                            .await?
                        {
                            crate::api::widevine::LicensedDownload::Widevine(widevine) => {
                                // The licence data for the Widevine path; the standard
                                // licence's fields below do not apply to it.
                                return widevine_license_info(widevine).await;
                            }
                            crate::api::widevine::LicensedDownload::Standard(license) => license,
                        }
                    }
                    None => client.build_download_license(&params.asin, quality, false).await?,
                };

                // A 4-byte key is activation bytes, i.e. the legacy AAX fallback path
                // (FFmpeg takes -activation_bytes); 16 bytes is an AAXC key + IV pair.
                let activation_bytes = license
                    .decryption_keys
                    .as_ref()
                    .and_then(|keys| keys.first())
                    .filter(|k| k.key_part_1.len() == 4)
                    .map(|k| k.key_part_1.iter().map(|b| format!("{:02x}", b)).collect::<String>())
                    .unwrap_or_default();

                let file_type = if !activation_bytes.is_empty() {
                    "aax".to_string()
                } else if license.drm_type.is_encrypted() {
                    "aaxc".to_string()
                } else {
                    "mp3".to_string()
                };
                let default_extension = if file_type == "mp3" { "mp3" } else { "aax" };
                let file_extension = license
                    .download_url
                    .split('?')
                    .next()
                    .and_then(|path| path.rsplit('/').next())
                    .and_then(|name| name.rsplit_once('.').map(|(_, ext)| ext))
                    .filter(|ext| ext.chars().all(|ch| ch.is_ascii_alphanumeric()))
                    .unwrap_or(default_extension)
                    .to_ascii_lowercase();

                // Extract AAXC keys. Plain podcast MP3 downloads have no voucher.
                let (key_hex, iv_hex) = if !activation_bytes.is_empty() {
                    // AAX: the activation bytes stand in for both.
                    (String::new(), String::new())
                } else if let Some(ref keys) = license.decryption_keys {
                    if !keys.is_empty() && keys[0].key_part_1.len() == 16 {
                        let key = keys[0]
                            .key_part_1
                            .iter()
                            .map(|b| format!("{:02x}", b))
                            .collect::<String>();
                        let iv = if let Some(ref iv_bytes) = keys[0].key_part_2 {
                            iv_bytes
                                .iter()
                                .map(|b| format!("{:02x}", b))
                                .collect::<String>()
                        } else {
                            return Err(crate::LibationError::InvalidInput(
                                "No IV in AAXC keys".to_string(),
                            ));
                        };
                        (key, iv)
                    } else {
                        return Err(crate::LibationError::InvalidInput(
                            "Unsupported key format (only AAXC supported)".to_string(),
                        ));
                    }
                } else if !license.drm_type.is_encrypted() {
                    (String::new(), String::new())
                } else {
                    return Err(crate::LibationError::InvalidInput(
                        "No decryption keys in license".to_string(),
                    ));
                };

                // Build request headers
                let download_user_agent =
                    crate::client_profiles::current().audible_download_user_agent;
                let mut request_headers = std::collections::HashMap::new();
                request_headers.insert("User-Agent".to_string(), download_user_agent.clone());

                // Get file size from HTTP HEAD request
                let http_client = reqwest::Client::new();
                let head_response = http_client
                    .head(&license.download_url)
                    .header("User-Agent", &download_user_agent)
                    .send()
                    .await;

                let total_bytes = match head_response {
                    Ok(response) if response.status().is_success() => response
                        .headers()
                        .get("content-length")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(0),
                    Ok(response) => {
                        eprintln!("HEAD request returned HTTP {}", response.status());
                        0
                    }
                    Err(error) => {
                        eprintln!("HEAD request failed: {}", error);
                        0
                    }
                };

                let license = LicenseInfo {
                    download_url: license.download_url,
                    total_bytes,
                    drm_type: format!("{:?}", license.drm_type),
                    file_type,
                    file_extension,
                    aaxc_key: key_hex,
                    aaxc_iv: iv_hex,
                    activation_bytes,
                    request_headers,
                    throttled_fallback: license.throttled_fallback,
                };
                serde_json::to_value(license).map_err(|e| {
                    crate::LibationError::InternalError(format!("Could not serialize the licence: {e}"))
                })
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// The stored credentials of the Audible account that owns `asin` (`BookAccounts`), for a
/// request made long after the download was enqueued, when only the book is known. The
/// first account found owning it; `None` when none does.
async fn account_for_book(db: &crate::storage::Database, asin: &str) -> crate::Result<Option<String>> {
    let account_id: Option<String> = sqlx::query_scalar(
        "SELECT ba.account FROM BookAccounts ba
         JOIN Books b ON b.book_id = ba.book_id
         WHERE b.audible_product_id = ? AND ba.is_deleted = 0
         LIMIT 1",
    )
    .bind(asin)
    .fetch_optional(db.pool())
    .await?;
    match account_id {
        Some(id) => crate::storage::accounts::get_account(db.pool(), &id).await,
        None => Ok(None),
    }
}

/// The licence data for a Widevine delivery: what the Android engine needs to download
/// the encrypted media and licence it on the device. The same keys as `LicenseInfo`
/// (so one reader handles both), with `file_type` `widevine`, plus:
///
/// - `pssh`: the manifest's Widevine `pssh` box, base64 — the CDM session's init data
/// - `codec`, `channels`, `sample_rate`, `duration_s`: the manifest's description
///
/// `aaxc_key`, `aaxc_iv` and `activation_bytes` are empty: there is no key to give out.
/// The media size comes from the licence, else from a HEAD request (a DASH URL answers
/// it with `Content-Range`'s total rather than `Content-Length`).
async fn widevine_license_info(
    widevine: crate::api::widevine::WidevineDownload,
) -> crate::Result<serde_json::Value> {
    use base64::{engine::general_purpose, Engine as _};

    let manifest = &widevine.manifest;
    let headers = crate::api::widevine::player_headers();
    let user_agent = headers.get("User-Agent").cloned().unwrap_or_default();

    // The size, for the download's progress; 0 when the server does not say.
    let announced = match reqwest::Client::new()
        .head(&manifest.media_url)
        .header("User-Agent", &user_agent)
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit('/').next())
            .and_then(|t| t.trim().parse::<u64>().ok())
            .or_else(|| {
                response
                    .headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
            })
            .unwrap_or(0),
        _ => 0,
    };
    // The licence's own figure is the better one when it has one.
    let total_bytes = widevine
        .license
        .content_metadata
        .content_reference
        .as_ref()
        .and_then(|r| r.content_size_in_bytes)
        .and_then(|size| u64::try_from(size).ok())
        .filter(|&size| size > 0)
        .unwrap_or(announced);

    Ok(serde_json::json!({
        "download_url": manifest.media_url,
        "total_bytes": total_bytes,
        "drm_type": "Widevine",
        "file_type": "widevine",
        "file_extension": "mp4",
        "aaxc_key": "",
        "aaxc_iv": "",
        "activation_bytes": "",
        "request_headers": headers,
        "throttled_fallback": false,
        "pssh": manifest.pssh_base64()?,
        "codec": manifest.codec,
        "channels": manifest.channels,
        "sample_rate": manifest.sample_rate,
        "duration_s": manifest.duration_s,
    }))
}

/// Exchange the device CDM's Widevine licence challenge for the title's licence.
///
/// Params: `{ "db_path": .., "asin": .., "challenge": <base64>, "account_json"?: .. }`.
/// Returns `{ "license": <base64> }`: the bytes for `MediaDrm.provideKeyResponse`.
/// One request, never retried: Audible counts it like a licence request. The account is
/// the one given, or the one in the library that owns the book; its token is refreshed
/// first, as for the licence itself.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeWidevineDrmLicense(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            /// The owning account, when the caller has it. Without it the account is
            /// looked up by the book (`account_for_book`), which needs `db_path`.
            #[serde(rename = "accountJson", alias = "account_json", default)]
            account_json: Option<String>,
            asin: String,
            /// The CDM's challenge, base64 (`MediaDrm.KeyRequest.getData()`).
            challenge: String,
            #[serde(rename = "dbPath", alias = "db_path", default)]
            db_path: Option<String>,
        }

        match (move || -> crate::Result<String> {
            use base64::{engine::general_purpose, Engine as _};
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;
            let challenge = general_purpose::STANDARD
                .decode(params.challenge.as_bytes())
                .map_err(|e| crate::LibationError::InvalidInput(format!("The licence challenge is not base64: {e}")))?;

            let license = RUNTIME.block_on(async {
                let account_json = match params.account_json {
                    Some(json) => json,
                    None => {
                        let db_path = params.db_path.as_deref().ok_or_else(|| {
                            crate::LibationError::InvalidInput(
                                "A licence challenge needs the account, or the database to find it by".to_string(),
                            )
                        })?;
                        let db = crate::storage::Database::new(db_path).await?;
                        account_for_book(&db, &params.asin).await?.ok_or_else(|| {
                            crate::LibationError::InvalidState(
                                format!("No Audible account in the library owns {asin}", asin = params.asin),
                            )
                        })?
                    }
                };
                let client =
                    licence_client(&account_json, params.db_path.as_deref(), &params.asin).await?;
                client.widevine_drm_license(&params.asin, &challenge).await
            })?;

            Ok(success_response(serde_json::json!({
                "license": general_purpose::STANDARD.encode(license)
            })))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Read the sample table of a downloaded CENC file and write the decrypt plan the
/// Android engine follows (`crypto::widevine::DecryptPlan`).
///
/// Params: `{ "path": <encrypted file>, "plan_path": <where to write the plan> }`.
/// Returns `{ key_id, iv_size, format, samples, bytes, runs }`. The plan file is
/// rewritten only on success. A file that is not whole-sample CENC is an error.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeWidevinePlan(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            path: String,
            plan_path: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            use std::io::Write;
            let mut file = std::fs::File::open(&params.path)
                .map_err(|e| crate::LibationError::FileIoError(format!("Cannot open {}: {e}", params.path)))?;
            let table = crate::crypto::widevine::CencMp4::parse(&mut file)?;
            let plan = crate::crypto::widevine::DecryptPlan::of(&table);

            // Written beside its target and renamed into place, so a plan is never
            // half-written where the engine looks for it.
            let partial = format!("{}.part", params.plan_path);
            let written = (|| -> std::io::Result<()> {
                let mut out = std::io::BufWriter::new(std::fs::File::create(&partial)?);
                plan.write_to(&mut out)?;
                out.flush()?;
                std::fs::rename(&partial, &params.plan_path)
            })();
            if let Err(e) = written {
                let _ = std::fs::remove_file(&partial);
                return Err(crate::LibationError::FileIoError(format!(
                    "Cannot write the decrypt plan {}: {e}",
                    params.plan_path
                )));
            }

            Ok(success_response(serde_json::json!({
                "key_id": hex::encode(plan.key_id),
                "iv_size": plan.iv_size,
                "format": String::from_utf8_lossy(&plan.format).trim().to_string(),
                "samples": plan.samples,
                "bytes": plan.bytes,
                "runs": plan.runs.len(),
            })))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Rebuild the clear MP4 from the encrypted file and its decrypted samples.
///
/// Params: `{ "encrypted": .., "plaintext": .., "output": .. }`, where `plaintext`
/// holds the samples decrypted in order (`crypto::widevine::rebuild_clear`). Returns
/// the `Rebuilt` summary: sizes, the format, and for E-AC-3 the frames that failed
/// the syncword check, which must be 0.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeWidevineRemux(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            encrypted: String,
            plaintext: String,
            output: String,
        }

        match (move || -> crate::Result<String> {
            use crate::crypto::widevine::rebuild_clear;
            use std::io::Write;
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;
            let open = |path: &str| {
                std::fs::File::open(path)
                    .map_err(|e| crate::LibationError::FileIoError(format!("Cannot open {path}: {e}")))
            };

            let mut input = open(&params.encrypted)?;
            let table = crate::crypto::widevine::CencMp4::parse(&mut input)?;
            let mut plaintext = open(&params.plaintext)?;
            let partial = format!("{}.part", params.output);
            let written = (|| -> crate::Result<crate::crypto::widevine::Rebuilt> {
                let mut output = std::io::BufWriter::new(std::fs::File::create(&partial).map_err(
                    |e| crate::LibationError::FileIoError(format!("Cannot create {}: {e}", params.output)),
                )?);
                let rebuilt = rebuild_clear(&mut input, &table, &mut plaintext, &mut output)?;
                output
                    .flush()
                    .map_err(|e| crate::LibationError::FileIoError(format!("Cannot write the clear file: {e}")))?;
                std::fs::rename(&partial, &params.output).map_err(|e| {
                    crate::LibationError::FileIoError(format!("Cannot place {}: {e}", params.output))
                })?;
                Ok(rebuilt)
            })();
            if written.is_err() {
                let _ = std::fs::remove_file(&partial);
            }
            let rebuilt = written?;

            Ok(success_response(rebuilt))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// DOWNLOAD MANAGER FUNCTIONS
// ============================================================================

/// Enqueue a download in the persistent download manager
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "asin": "B001",
///   "title": "Book Title",
///   "download_url": "https://...",
///   "total_bytes": 10000000,
///   "download_path": "/cache/B001.aax",
///   "output_path": "/output/B001.m4b",
///   "request_headers": {"User-Agent": "..."}
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "task_id": "uuid-string"
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeEnqueueDownload(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            asin: String,
            title: String,
            download_url: String,
            total_bytes: u64,
            download_path: String,
            output_path: String,
            request_headers: std::collections::HashMap<String, String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let task_id = RUNTIME.block_on(async {
                let manager = get_or_create_manager(&params.db_path).await?;

                manager
                    .enqueue_download(
                        params.asin,
                        params.title,
                        params.download_url,
                        params.total_bytes,
                        params.download_path,
                        params.output_path,
                        params.request_headers,
                    )
                    .await
            })?;

            let response = serde_json::json!({
                "task_id": task_id,
            });

            Ok(success_response(response))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get download task status
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "task_id": "uuid-string"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "task_id": "...",
///     "asin": "B001",
///     "title": "Book Title",
///     "status": "downloading",
///     "bytes_downloaded": 5000000,
///     "total_bytes": 10000000,
///     ...
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetDownloadTask(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            task_id: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let task = RUNTIME.block_on(async {
                let manager = get_or_create_manager(&params.db_path).await?;
                manager.get_task(&params.task_id).await
            })?;

            Ok(success_response(task))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Start any queued downloads that fit within the concurrency limit.
///
/// Called after a download reaches a terminal state to keep the queue moving,
/// since download workers cannot start the next task themselves.
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db"
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeStartPendingDownloads(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let manager = get_or_create_manager(&params.db_path).await?;
                manager.start_pending_downloads().await
            })?;

            Ok(success_response(serde_json::json!({ "started": true })))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// List download tasks with optional filter
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "filter": "downloading"  // optional: "queued", "downloading", "completed", "failed", etc.
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "tasks": [...]
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeListDownloadTasks(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            filter: Option<String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let tasks = RUNTIME.block_on(async {
                let manager = get_or_create_manager(&params.db_path).await?;

                let filter = if let Some(ref f) = params.filter {
                    Some(crate::download::TaskStatus::from_str(f)?)
                } else {
                    None
                };

                manager.list_tasks(filter).await
            })?;

            let response = serde_json::json!({
                "tasks": tasks,
            });

            Ok(success_response(response))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Pause a download
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "task_id": "uuid-string"
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativePauseDownload(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            task_id: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let manager = get_or_create_manager(&params.db_path).await?;
                manager.pause_download(&params.task_id).await
            })?;

            Ok(success_response(serde_json::json!({"success": true})))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Resume a paused download
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "task_id": "uuid-string"
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeResumeDownload(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            task_id: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let manager = get_or_create_manager(&params.db_path).await?;
                manager.resume_download(&params.task_id).await
            })?;

            Ok(success_response(serde_json::json!({"success": true})))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Cancel a download
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../libation.db",
///   "task_id": "uuid-string"
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeCancelDownload(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            task_id: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let manager = get_or_create_manager(&params.db_path).await?;
                manager.cancel_download(&params.task_id).await
            })?;

            Ok(success_response(serde_json::json!({"success": true})))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// DOWNLOAD TASK STATUS UPDATE FUNCTIONS
// ============================================================================

/// Update download task status from Kotlin (for post-download conversion stages)
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "task_id": "uuid-string",
///   "status": "decrypting",
///   "error": null,
///   "output_path": "content://..."
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeUpdateDownloadTaskStatus(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            task_id: String,
            status: String,
            error: Option<String>,
            output_path: Option<String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let status = crate::download::TaskStatus::from_str(&params.status)?;

            RUNTIME.block_on(async {
                let manager = get_or_create_manager(&params.db_path).await?;
                manager
                    .update_task_status_with_details(
                        &params.task_id,
                        status,
                        params.error.as_deref(),
                        params.output_path.as_deref(),
                    )
                    .await
            })?;

            Ok(success_response(serde_json::json!({"success": true})))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Store conversion keys and output directory for a download task
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "task_id": "uuid-string",
///   "aaxc_key": "hex-key",
///   "aaxc_iv": "hex-iv",
///   "output_directory": "content://..."
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeStoreConversionKeys(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            task_id: String,
            aaxc_key: String,
            aaxc_iv: String,
            output_directory: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let manager = get_or_create_manager(&params.db_path).await?;
                manager
                    .store_conversion_keys(
                        &params.task_id,
                        &params.aaxc_key,
                        &params.aaxc_iv,
                        &params.output_directory,
                    )
                    .await
            })?;

            Ok(success_response(serde_json::json!({"success": true})))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Re-point a paused download task at a fresh URL and headers, keeping its partial file
/// when a resume can verify it (see `PersistentDownloadManager::update_task_source`).
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "task_id": "uuid-string",
///   "download_url": "https://...",
///   "request_headers": { "User-Agent": "..." },
///   "expected_total_bytes": 123456789   // optional: the new source's size, if known
/// }
/// ```
///
/// # Returns
/// `{ "updated": bool, "restarted": bool }`. `updated` is false when the task isn't
/// paused (queued, running or finished) and so was left alone. `restarted` is true when
/// the partial couldn't be checked against the new source (no ETag/Last-Modified in its
/// sidecar, or `expected_total_bytes` differs from the task's total): it was deleted and
/// the download starts again from zero. An unknown task id is an error.
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeUpdateDownloadTaskSource(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            task_id: String,
            download_url: String,
            #[serde(default)]
            request_headers: std::collections::HashMap<String, String>,
            #[serde(default)]
            expected_total_bytes: Option<u64>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let update = RUNTIME.block_on(async {
                let manager = get_or_create_manager(&params.db_path).await?;
                manager
                    .update_task_source(
                        &params.task_id,
                        &params.download_url,
                        &params.request_headers,
                        params.expected_total_bytes,
                    )
                    .await
            })?;

            Ok(success_response(serde_json::json!({
                "updated": update.updated,
                "restarted": update.restarted,
            })))
        })() {
            Ok(result) => result,
            Err(e) => error_response_coded(&e),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// ACCOUNT FUNCTIONS
// ============================================================================

/// Save account to database
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "account_json": "{ ... }",  // Complete account JSON
///   "from_sign_in": true        // optional, default false: may replace the registration
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": { "saved": true }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeSaveAccount(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_json: String,
            /// The user has just signed in to this account (see `save_account_from_sign_in`).
            #[serde(default)]
            from_sign_in: bool,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;

                // Extract account_id from JSON
                let account: serde_json::Value = serde_json::from_str(&params.account_json)
                    .map_err(|e| {
                        crate::LibationError::InvalidInput(format!("Invalid account JSON: {}", e))
                    })?;

                let account_id = account["account_id"].as_str().ok_or_else(|| {
                    crate::LibationError::InvalidInput("Missing account_id".to_string())
                })?;

                // Only a sign-in may replace the stored registration. Any other save is
                // of a copy someone held (the workers save theirs after
                // `refreshAccessToken`), which must not undo a later Sign In Again or
                // put an older token over a concurrent refresh's.
                if params.from_sign_in {
                    crate::storage::accounts::save_account_from_sign_in(
                        db.pool(),
                        account_id,
                        &params.account_json,
                    )
                    .await?;
                } else {
                    crate::storage::accounts::save_account_keeping_newer_tokens(
                        db.pool(),
                        account_id,
                        &params.account_json,
                    )
                    .await?;
                }

                Ok(success_response(serde_json::json!({"saved": true})))
            })
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get primary account from database
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "provider": "audible"  // optional; omit for the first account of any provider
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": {
///     "account": "{ ... }"  // Complete account JSON or null if none
///   }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetPrimaryAccount(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            /// Scope to one provider ("audible", "librofm", ...). Omit for any.
            #[serde(default)]
            provider: Option<String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let account_json = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                crate::storage::accounts::get_primary_account(db.pool(), params.provider.as_deref())
                    .await
            })?;

            let response = serde_json::json!({
                "account": account_json,
            });

            Ok(success_response(response))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get a specific account from database
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetAccount(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_id: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let account_json = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                crate::storage::accounts::get_account(db.pool(), &params.account_id).await
            })?;

            Ok(success_response(serde_json::json!({
                "account": account_json,
            })))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get all accounts from database
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetAllAccounts(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            /// Scope to one provider ("audible", "librofm", …). Omit for all.
            #[serde(default)]
            provider: Option<String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let accounts = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                crate::storage::accounts::get_all_accounts(db.pool(), params.provider.as_deref())
                    .await
            })?;

            Ok(success_response(serde_json::json!({
                "accounts": serde_json::to_string(&accounts)?,
            })))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Delete account from database
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "account_id": "account-id"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": { "deleted": true }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeDeleteAccount(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_id: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                crate::storage::accounts::delete_account(db.pool(), &params.account_id).await?;

                Ok(success_response(serde_json::json!({"deleted": true})))
            })
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Clear download state for all books
///
/// Resets download status but keeps all book metadata.
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": { "books_updated": 123 }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeClearDownloadState(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let books_updated =
                    crate::storage::queries::clear_download_state(db.pool()).await?;
                Ok(success_response(
                    serde_json::json!({"books_updated": books_updated}),
                ))
            })
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Get the downloaded file path for a book by ASIN
///
/// Returns the file path if a completed download exists.
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "asin": "B07NP9L44Y"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": { "file_path": "/storage/path/to/book.m4b" }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeGetBookFilePath(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            asin: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let file_path =
                    crate::storage::queries::get_book_file_path(db.pool(), &params.asin).await?;
                Ok(success_response(
                    serde_json::json!({"file_path": file_path}),
                ))
            })
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Clear download state for a single book by ASIN
///
/// This resets the download status for a specific book, clearing book_status,
/// last_downloaded, and related fields in UserDefinedItems table.
/// Also deletes any download tasks for the book to reset to default state.
/// Optionally deletes the downloaded file from disk.
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "asin": "B07NP9L44Y",
///   "delete_file": false
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": { "cleared": true, "file_deleted": false, "deleted_path": null }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeClearBookDownloadState(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            asin: String,
            #[serde(default)]
            delete_file: bool,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let deleted_path = crate::storage::queries::clear_book_download_state(
                    db.pool(),
                    &params.asin,
                    params.delete_file,
                )
                .await?;

                Ok(success_response(serde_json::json!({
                    "cleared": true,
                    "file_deleted": deleted_path.is_some(),
                    "deleted_path": deleted_path
                })))
            })
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Set the file path for a book manually
///
/// Allows users to mark a book as downloaded by associating it with an
/// existing audio file on disk. Creates a download task with status "completed".
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "asin": "B07NP9L44Y",
///   "title": "Book Title",
///   "file_path": "/storage/emulated/0/Download/book.m4b"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": { "task_id": "uuid-string" }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeSetBookFilePath(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            asin: String,
            title: String,
            file_path: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let task_id = crate::storage::queries::set_book_file_path(
                    db.pool(),
                    &params.asin,
                    &params.title,
                    &params.file_path,
                )
                .await?;

                Ok(success_response(serde_json::json!({"task_id": task_id})))
            })
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Record a LibriSync Server book in the phone DB, as a download through the
/// `librisync` provider would (connected mode's download folder reconcile, which links
/// files already on the phone to server books).
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db",
///   "account_id": "librisync:<deviceId>",
///   "book": { "id": "B07NP9L44Y", "title": "…", "authors": ["…"], "provider": "audible" }
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// { "success": true, "data": { "recorded": true } }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeRecordServerBook(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            account_id: String,
            book: serde_json::Value,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                crate::providers::librisync::record_server_book(
                    &db,
                    params.book,
                    &params.account_id,
                )
                .await?;
                Ok(success_response(serde_json::json!({"recorded": true})))
            })
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

/// Clear all library data (for testing)
///
/// # Arguments (JSON string)
/// ```json
/// {
///   "db_path": "/data/data/.../audible.db"
/// }
/// ```
///
/// # Returns (JSON)
/// ```json
/// {
///   "success": true,
///   "data": { "deleted": true }
/// }
/// ```
#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeClearLibrary(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                crate::storage::queries::clear_library(db.pool()).await?;
                Ok(success_response(serde_json::json!({"deleted": true})))
            })
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// LIBRIVOX
// ============================================================================

#[no_mangle]
pub extern "C" fn Java_expo_modules_rustbridge_ExpoRustBridgeModule_nativeInsertLibrivoxBook(
    mut env: JNIEnv,
    _class: JClass,
    params_json: JString,
) -> jstring {
    let params_str_result = jstring_to_string(&mut env, params_json);

    let response = catch_panic(move || {
        #[derive(Deserialize)]
        struct Params {
            db_path: String,
            librivox_id: String,
            title: String,
            authors: Vec<String>,
            narrators: Vec<String>,
            description: Option<String>,
            length_in_minutes: i32,
            language: String,
            cover_url: Option<String>,
        }

        match (move || -> crate::Result<String> {
            let params_str = params_str_result?;
            let params: Params = serde_json::from_str(&params_str)
                .map_err(|e| crate::LibationError::InvalidInput(format!("Invalid JSON: {}", e)))?;

            let result = RUNTIME.block_on(async {
                let db = crate::storage::Database::new(&params.db_path).await?;
                let book_id = crate::storage::queries::insert_librivox_book(
                    db.pool(),
                    &params.librivox_id,
                    &params.title,
                    &params.authors,
                    &params.narrators,
                    params.description.as_deref().unwrap_or(""),
                    params.length_in_minutes,
                    &params.language,
                    params.cover_url.as_deref(),
                )
                .await?;

                Ok::<_, crate::LibationError>(serde_json::json!({"book_id": book_id}))
            })?;

            Ok(success_response(result))
        })() {
            Ok(result) => result,
            Err(e) => error_response(&e.to_string()),
        }
    });

    env.new_string(response)
        .expect("Failed to create Java string")
        .into_raw()
}

// ============================================================================
// TESTS
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_success_response() {
        let response = success_response(serde_json::json!({"test": "data"}));
        assert!(response.contains("\"success\":true"));
        assert!(response.contains("\"test\":\"data\""));
    }

    #[test]
    fn test_error_response() {
        let response = error_response("Test error");
        assert!(response.contains("\"success\":false"));
        assert!(response.contains("Test error"));
    }

    #[test]
    fn a_licence_refusal_envelope_carries_its_flags() {
        let denied = crate::LibationError::LicenseDenied {
            reason: "Ownership: RequesterEligibility".to_string(),
            throttled: false,
            not_entitled: true,
        };
        let envelope: serde_json::Value =
            serde_json::from_str(&error_response_coded(&denied)).unwrap();
        assert_eq!(envelope["error_code"], "license_denied");
        assert_eq!(envelope["not_entitled"], true);
        assert_eq!(envelope["throttled"], false);

        // Other errors keep the plain coded shape.
        let other: serde_json::Value = serde_json::from_str(&error_response_coded(
            &crate::LibationError::AuthenticationFailed { message: "x".into(), account_id: None },
        ))
        .unwrap();
        assert_eq!(other["error_code"], "auth_expired");
        assert!(other.get("not_entitled").is_none() && other.get("throttled").is_none());
        assert!(other.get("http_status").is_none(), "no status, no field");
    }

    #[test]
    fn an_http_error_envelope_carries_its_status() {
        let unauthorised: serde_json::Value = serde_json::from_str(&error_response_coded(
            &crate::LibationError::ApiRequestFailed {
                message: "Unauthorized".into(),
                status_code: Some(401),
                endpoint: Some("/1.0/library".into()),
            },
        ))
        .unwrap();
        assert_eq!(unauthorised["http_status"], 401);
        assert_eq!(unauthorised["success"], false);
        assert!(unauthorised["error"].is_string() && unauthorised["error_code"].is_string());
    }

    #[test]
    fn podcast_episode_paths_are_capped_and_keep_slashes_out() {
        let long_title = format!("2026-01-02 - {}", "Episode about everything ".repeat(30));
        for pattern in ["podcast_episode_folder", "flat_file"] {
            let path = podcast_episode_path("Show / Name", &long_title, pattern);
            let components: Vec<&str> = path.split('/').collect();
            let expected = if pattern == "flat_file" { 2 } else { 3 };
            assert_eq!(components.len(), expected, "a title's slash is no separator: {path}");
            assert!(components.iter().all(|c| !c.is_empty() && c.len() <= 255), "{path}");
            assert!(path.ends_with(".mp3"), "{path}");
        }
        assert_eq!(
            podcast_episode_path("Show", "2026-01-02 - Pilot", "podcast_episode_folder"),
            "Show/2026-01-02 - Pilot/2026-01-02 - Pilot.mp3"
        );
    }

    #[test]
    fn the_licence_envelope_carries_a_rescued_throttle() {
        let info = LicenseInfo {
            download_url: "https://cds.example/x.aax".into(),
            total_bytes: 0,
            drm_type: "Adrm".into(),
            file_type: "aax".into(),
            file_extension: "aax".into(),
            aaxc_key: String::new(),
            aaxc_iv: String::new(),
            activation_bytes: "1a2b3c4d".into(),
            request_headers: Default::default(),
            throttled_fallback: true,
        };
        let envelope: serde_json::Value = serde_json::from_str(&success_response(info)).unwrap();
        assert_eq!(envelope["data"]["throttled_fallback"], true, "{envelope}");
    }

    #[test]
    fn an_undeliverable_asset_envelope_has_its_code() {
        let envelope: serde_json::Value = serde_json::from_str(&error_response_coded(
            &crate::LibationError::LicenseAssetUnavailable { reason: "acr:null".into() },
        ))
        .unwrap();
        assert_eq!(envelope["error_code"], "license_asset_unavailable");
    }

    #[test]
    fn test_result_to_json_success() {
        let result: crate::Result<String> = Ok("test".to_string());
        let json = result_to_json(result);
        assert!(json.contains("\"success\":true"));
        assert!(json.contains("test"));
    }

    #[test]
    fn test_result_to_json_error() {
        let result: crate::Result<String> =
            Err(crate::LibationError::InvalidInput("test error".to_string()));
        let json = result_to_json(result);
        assert!(json.contains("\"success\":false"));
        assert!(json.contains("test error"));
    }

    #[test]
    fn test_catch_panic_normal() {
        let result = catch_panic(|| "normal result".to_string());
        assert_eq!(result, "normal result");
    }

    #[test]
    fn test_catch_panic_with_panic() {
        let result = catch_panic(|| {
            panic!("test panic");
        });
        assert!(result.contains("\"success\":false"));
        assert!(result.contains("test panic"));
    }
}
