//! Client identity strings that stores gate on, updatable without an app release.
//!
//! Stores check how a client presents itself. Chirp started withholding every audio URL
//! from anything whose User-Agent isn't shaped like its own app (2026-11); fixing that
//! took a release, a Play review and users updating, while the fix was one string.
//! These strings now live in `client-profiles.json` at the root of the public repo,
//! which the app fetches at most daily and stores in the `ClientProfiles` table.
//!
//! **Scope is deliberately narrow:** identity *values* only (headers, plus the public
//! API key a store's own app ships with), from an allowlist, each printable ASCII under
//! a length cap. The file can never name a URL, a host, a domain or a device type, so
//! the worst a bad file can do is make requests fail, never send credentials somewhere.
//! It is not signed: whoever can push to the repo can already publish a release the
//! in-app updater installs, so a signature would guard nothing that the allowlist doesn't.
//!
//! **Audible registration** (`audible_registration`) used to be off limits altogether,
//! because a registration is fixed at sign-in and new values would make an existing
//! account's requests disagree with it. Now each account stores the profile it registered
//! with and its requests follow that (see [`crate::api::registration_profiles`]), so the
//! file only affects sign-ins that haven't started. It may choose between the two
//! compiled-in families (iPhone, Android), set the app and OS *version* values each
//! registers with, and list profile ids whose accounts are asked to sign in again. What
//! decides where credentials go and how they are bound (device types, domains, serial
//! formats, the shape of the requests) stays in the code. The worst a bad section can do
//! is get new sign-ins refused, or ask people to sign in when they needn't.
//!
//! That section stands alone: it has its own `format` number, and one that is unknown or
//! invalid falls back to the compiled registration without rejecting the rest of the
//! file. The file's `schema` stays 1, as released apps ignore the whole file otherwise.
//!
//! Precedence: the file's values apply only when its `issued` date is on or after
//! [`COMPILED_ISSUED`], so an app update carrying newer strings is never overridden by
//! an older file. **Bump `COMPILED_ISSUED` whenever you change a compiled default**,
//! and keep `client-profiles.json` in step.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::api::registration_profiles::AudibleRegistration;
use crate::storage::Database;
use crate::{LibationError, Result};

/// Where the profiles are published. Raw file on the default branch of the public repo.
pub const PROFILES_URL: &str =
    "https://raw.githubusercontent.com/Promises/LibriSync/main/client-profiles.json";

/// The file format this build understands. A file with a higher schema is ignored.
const SCHEMA: u32 = 1;

/// The date the compiled defaults below were last checked against the stores.
pub const COMPILED_ISSUED: &str = "2027-01-02";

/// How often the app checks for a new file in normal use.
pub const DAILY: chrono::Duration = chrono::Duration::hours(24);

/// How often a store's rejection symptom may trigger a check: often enough to pick up a
/// fix quickly, rarely enough that a batch download doesn't fetch once per book.
pub const ON_REJECTION: chrono::Duration = chrono::Duration::minutes(10);

const MAX_VALUE_LEN: usize = 200;
const MAX_FILE_BYTES: usize = 64 * 1024;

/// The effective identity strings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ClientProfiles {
    /// The `issued` date of whichever source these came from.
    pub issued: String,
    /// `true` when these came from the published file rather than the compiled defaults.
    pub remote: bool,
    /// Chirp GraphQL. Must have the app's `Chirp/<platform>/<version>` shape, or every
    /// `mediaUrl` comes back null.
    pub chirp_user_agent: String,
    /// Libro.fm API. Its edge 401s anything that doesn't look like the mobile app.
    pub librofm_user_agent: String,
    /// Libro.fm `X-LibroFm-AppVer`.
    pub librofm_app_version: String,
    /// Audible API requests (`api/client.rs`), whichever registration an account has.
    pub audible_api_user_agent: String,
    /// Audible content downloads (the CDN fetch of the licensed file).
    pub audible_download_user_agent: String,
    /// Audiobooks.com API. The app sends a fixed string; not gated as of 2026-12-07.
    pub audiobooksdotcom_user_agent: String,
    /// Audiobooks.com `apiKey`, sent in every API request body. It is the key the
    /// store's Android app ships with; without it every call fails with `(E:AD)`.
    pub audiobooksdotcom_api_key: String,
    /// Audiobooks.com `appVersion`, sent at sign-in.
    pub audiobooksdotcom_app_version: String,
    /// What Audible sign-ins register as, and which registrations to replace.
    pub audible_registration: AudibleRegistration,
}

impl ClientProfiles {
    /// The defaults built into this app version.
    pub fn compiled() -> Self {
        Self {
            issued: COMPILED_ISSUED.to_string(),
            remote: false,
            chirp_user_agent: "Chirp/android/5.23.2".into(),
            librofm_user_agent: "okhttp/5.3.2".into(),
            librofm_app_version: "7.34.8".into(),
            audible_api_user_agent:
                "Dalvik/2.1.0 (Linux; U; Android 14) com.audible.application 26.34.07 b:2090263407"
                    .into(),
            audible_download_user_agent: "Audible/671 CFNetwork/1240.0.4 Darwin/20.6.0".into(),
            audiobooksdotcom_user_agent: "Audiobooks.com Android App".into(),
            audiobooksdotcom_api_key: "345c61ff334b5b699649c2c60bb85371".into(),
            audiobooksdotcom_app_version: "14.0.0".into(),
            audible_registration: AudibleRegistration::compiled(),
        }
    }
}

// ── The published file ──────────────────────────────────────────────────────────────
//
// Unknown keys are ignored, so a newer file can add a store without breaking older apps.
// Every listed key is optional; a missing one keeps the compiled default.

#[derive(Deserialize)]
struct RemoteFile {
    schema: u32,
    issued: String,
    #[serde(default)]
    chirp: RemoteChirp,
    #[serde(default)]
    librofm: RemoteLibrofm,
    #[serde(default)]
    audible: RemoteAudible,
    #[serde(default)]
    audiobooksdotcom: RemoteAudiobooksdotcom,
    /// Read separately, so that nothing in it can fail the file.
    #[serde(default)]
    audible_registration: Option<serde_json::Value>,
}

#[derive(Deserialize, Default)]
struct RemoteChirp {
    user_agent: Option<String>,
}

#[derive(Deserialize, Default)]
struct RemoteLibrofm {
    user_agent: Option<String>,
    app_version: Option<String>,
}

#[derive(Deserialize, Default)]
struct RemoteAudible {
    api_user_agent: Option<String>,
    download_user_agent: Option<String>,
}

#[derive(Deserialize, Default)]
struct RemoteAudiobooksdotcom {
    user_agent: Option<String>,
    api_key: Option<String>,
    app_version: Option<String>,
}

/// A header value we are willing to send: printable ASCII, no control characters.
fn checked(field: &str, value: Option<String>, default: String) -> Result<String> {
    let Some(value) = value else {
        return Ok(default);
    };
    let ok = !value.is_empty()
        && value.len() <= MAX_VALUE_LEN
        && value.chars().all(|c| (' '..='~').contains(&c));
    if ok {
        Ok(value)
    } else {
        Err(LibationError::InvalidInput(format!(
            "client profiles: `{field}` is not a valid header value"
        )))
    }
}

/// Parse and validate a published file, filling gaps from the compiled defaults.
///
/// One bad value rejects the whole file: a half-applied file is harder to reason about
/// than a rejected one, and a bad value means the file is wrong anyway. The exception is
/// `audible_registration`, which is used or ignored by itself (see the module docs).
pub fn parse(body: &str) -> Result<ClientProfiles> {
    let file: RemoteFile = serde_json::from_str(body)
        .map_err(|e| LibationError::InvalidInput(format!("client profiles: {e}")))?;
    if file.schema != SCHEMA {
        return Err(LibationError::InvalidInput(format!(
            "client profiles: schema {} is not supported (this app reads {SCHEMA})",
            file.schema
        )));
    }
    NaiveDate::parse_from_str(&file.issued, "%Y-%m-%d").map_err(|_| {
        LibationError::InvalidInput(format!(
            "client profiles: issued `{}` is not YYYY-MM-DD",
            file.issued
        ))
    })?;

    let d = ClientProfiles::compiled();
    let audible_registration = match file.audible_registration {
        Some(section) => AudibleRegistration::parse(&section).unwrap_or_else(|e| {
            log::warn!("client profiles: audible_registration ignored: {e}");
            d.audible_registration
        }),
        None => d.audible_registration,
    };
    Ok(ClientProfiles {
        issued: file.issued,
        remote: true,
        chirp_user_agent: checked("chirp.user_agent", file.chirp.user_agent, d.chirp_user_agent)?,
        librofm_user_agent: checked(
            "librofm.user_agent",
            file.librofm.user_agent,
            d.librofm_user_agent,
        )?,
        librofm_app_version: checked(
            "librofm.app_version",
            file.librofm.app_version,
            d.librofm_app_version,
        )?,
        audible_api_user_agent: checked(
            "audible.api_user_agent",
            file.audible.api_user_agent,
            d.audible_api_user_agent,
        )?,
        audible_download_user_agent: checked(
            "audible.download_user_agent",
            file.audible.download_user_agent,
            d.audible_download_user_agent,
        )?,
        audiobooksdotcom_user_agent: checked(
            "audiobooksdotcom.user_agent",
            file.audiobooksdotcom.user_agent,
            d.audiobooksdotcom_user_agent,
        )?,
        audiobooksdotcom_api_key: checked(
            "audiobooksdotcom.api_key",
            file.audiobooksdotcom.api_key,
            d.audiobooksdotcom_api_key,
        )?,
        audiobooksdotcom_app_version: checked(
            "audiobooksdotcom.app_version",
            file.audiobooksdotcom.app_version,
            d.audiobooksdotcom_app_version,
        )?,
        audible_registration,
    })
}

/// The published profiles if they are at least as new as the compiled ones, else the
/// compiled ones. ISO dates compare correctly as strings.
fn effective(published: Option<ClientProfiles>) -> ClientProfiles {
    match published {
        Some(p) if p.issued.as_str() >= COMPILED_ISSUED => p,
        _ => ClientProfiles::compiled(),
    }
}

// ── Process-wide current value ──────────────────────────────────────────────────────

fn cell() -> &'static RwLock<ClientProfiles> {
    static CURRENT: OnceLock<RwLock<ClientProfiles>> = OnceLock::new();
    CURRENT.get_or_init(|| RwLock::new(ClientProfiles::compiled()))
}

static LOADED: AtomicBool = AtomicBool::new(false);

/// The profiles every client should use right now.
pub fn current() -> ClientProfiles {
    cell().read().map(|p| p.clone()).unwrap_or_else(|_| ClientProfiles::compiled())
}

fn set_current(profiles: ClientProfiles) {
    if let Ok(mut guard) = cell().write() {
        *guard = profiles;
    }
}

// ── Storage ─────────────────────────────────────────────────────────────────────────

/// The stored file body and when it was fetched.
async fn read_stored(db: &Database) -> Result<Option<(String, DateTime<Utc>)>> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT body, fetched_at FROM ClientProfiles WHERE id = 1")
            .fetch_optional(db.pool())
            .await?;
    Ok(row.and_then(|(body, at)| {
        DateTime::parse_from_rfc3339(&at)
            .ok()
            .map(|at| (body, at.with_timezone(&Utc)))
    }))
}

async fn store(db: &Database, body: &str, fetched_at: DateTime<Utc>) -> Result<()> {
    sqlx::query(
        "INSERT INTO ClientProfiles (id, body, fetched_at) VALUES (1, ?, ?)
         ON CONFLICT(id) DO UPDATE SET body = excluded.body, fetched_at = excluded.fetched_at",
    )
    .bind(body)
    .bind(fetched_at.to_rfc3339())
    .execute(db.pool())
    .await?;
    Ok(())
}

/// Adopt the stored profiles, once per process. Called when a database is opened, so
/// background workers that never run JS still use them. Failures leave the compiled
/// defaults in place: a missing or unreadable copy must never break a request.
pub async fn load_once(db: &Database) {
    if LOADED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(Some((body, _))) = read_stored(db).await {
        if let Ok(published) = parse(&body) {
            set_current(effective(Some(published)));
        }
    }
}

/// What [`refresh`] did, for the bridge and logs.
#[derive(Debug, Serialize)]
pub struct RefreshOutcome {
    /// Whether the file was downloaded this time (false = the stored copy was fresh).
    pub fetched: bool,
    /// Whether the effective profiles changed.
    pub changed: bool,
    pub profiles: ClientProfiles,
}

/// Fetch the published file if the stored copy is older than `max_age` ([`DAILY`] or
/// [`ON_REJECTION`]), store it, and adopt it. A failed fetch keeps whatever is in use
/// and returns the error.
pub async fn refresh(db: &Database, max_age: chrono::Duration) -> Result<RefreshOutcome> {
    load_once(db).await;
    let before = current();

    if let Some((_, fetched_at)) = read_stored(db).await? {
        if Utc::now() - fetched_at < max_age {
            return Ok(RefreshOutcome { fetched: false, changed: false, profiles: before });
        }
    }

    let body = fetch().await?;
    let published = parse(&body)?;
    store(db, &body, Utc::now()).await?;
    let after = effective(Some(published));
    set_current(after.clone());
    Ok(RefreshOutcome { fetched: true, changed: after != before, profiles: after })
}

async fn fetch() -> Result<String> {
    let failed = |message: String| LibationError::ApiRequestFailed {
        message,
        status_code: None,
        endpoint: Some(PROFILES_URL.into()),
    };
    let client = reqwest::Client::builder()
        .user_agent("LibriSync")
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| failed(format!("client profiles: {e}")))?;
    let response = client
        .get(PROFILES_URL)
        .send()
        .await
        .map_err(|e| failed(format!("client profiles: {e}")))?;
    if !response.status().is_success() {
        return Err(failed(format!("client profiles: HTTP {}", response.status())));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| failed(format!("client profiles: {e}")))?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(failed("client profiles: file too large".into()));
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| failed("client profiles: not UTF-8".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::registration_profiles::RegistrationFamily;

    // The app tolerates invalid registration settings by falling back to its defaults.
    // Check the raw section here so that fallback can't hide a publishing mistake.
    fn expected_published_profiles(body: &str) -> std::result::Result<ClientProfiles, String> {
        let file: RemoteFile = serde_json::from_str(body).map_err(|e| e.to_string())?;
        let section = file.audible_registration.ok_or("missing audible_registration")?;
        Ok(ClientProfiles {
            issued: file.issued,
            remote: true,
            audible_registration: AudibleRegistration::parse(&section)?,
            // Other store settings still track the compiled defaults.
            ..ClientProfiles::compiled()
        })
    }

    #[test]
    fn the_published_file_applies_its_registration_settings_and_matches_other_defaults() {
        let body = include_str!("../../../client-profiles.json");
        let expected =
            expected_published_profiles(body).expect("invalid published audible_registration");
        let published = parse(body).expect("client-profiles.json is valid");
        assert!(published.issued.as_str() >= COMPILED_ISSUED, "file is older than the build");
        assert_eq!(published, expected);
    }

    #[test]
    fn a_published_switch_to_android_can_retire_the_builtin_iphone_profile() {
        let mut file = serde_json::json!({
            "schema": 1, "issued": "2099-01-01",
            "audible_registration": {
                "format": 1, "default_family": "android",
                "sign_in_again": [AudibleRegistration::compiled().iphone.id]
            }
        });
        let body = file.to_string();
        let expected = expected_published_profiles(&body).unwrap();
        let options = expected.audible_registration.options();
        assert_eq!(options.default_family, RegistrationFamily::Android);
        assert_eq!(options.available, [RegistrationFamily::Android]);
        assert_eq!(parse(&body).unwrap(), expected);

        // Selecting the retired profile as the default would strand new sign-ins.
        file["audible_registration"]["default_family"] = "iphone".into();
        assert!(expected_published_profiles(&file.to_string()).is_err());
    }

    #[test]
    fn a_publication_must_not_rely_on_the_apps_registration_fallback() {
        for body in [
            r#"{"schema":1,"issued":"2099-01-01"}"#,
            r#"{"schema":1,"issued":"2099-01-01","audible_registration":null}"#,
            r#"{"schema":1,"issued":"2099-01-01","audible_registration":{
                "format":1,"default_family":"andriod"
            }}"#,
        ] {
            assert!(expected_published_profiles(body).is_err(), "accepted {body}");
            assert_eq!(parse(body).unwrap().audible_registration, AudibleRegistration::compiled());
        }
    }

    #[test]
    fn missing_keys_keep_the_defaults_and_unknown_keys_are_ignored() {
        let p = parse(
            r#"{"schema":1,"issued":"2099-01-01",
                "chirp":{"user_agent":"Chirp/android/9.9.9"},
                "newstore":{"user_agent":"x"}}"#,
        )
        .unwrap();
        assert_eq!(p.chirp_user_agent, "Chirp/android/9.9.9");
        assert_eq!(p.librofm_user_agent, ClientProfiles::compiled().librofm_user_agent);
        assert!(p.remote);
    }

    #[test]
    fn a_bad_value_rejects_the_whole_file() {
        for bad in ["", "a\r\nX-Injected: 1", "caf\u{e9}", &"x".repeat(MAX_VALUE_LEN + 1)] {
            let body = serde_json::json!({
                "schema": 1, "issued": "2099-01-01",
                "chirp": {"user_agent": "Chirp/android/9.9.9"},
                "librofm": {"app_version": bad},
            })
            .to_string();
            assert!(parse(&body).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn a_bad_registration_section_falls_back_alone() {
        let parse_with = |section: serde_json::Value| {
            parse(
                &serde_json::json!({
                    "schema": 1, "issued": "2099-01-01",
                    "chirp": {"user_agent": "Chirp/android/9.9.9"},
                    "audible_registration": section,
                })
                .to_string(),
            )
            .unwrap()
        };
        for bad in [
            serde_json::json!({"format": 2, "anything": [1, 2]}),
            serde_json::json!({"format": 1, "default_family": "windows"}),
            serde_json::json!({"format": 1, "default_family": "android", "host": "x"}),
            serde_json::json!("garbage"),
            serde_json::json!(null),
        ] {
            let p = parse_with(bad);
            assert_eq!(p.audible_registration, AudibleRegistration::compiled());
            assert_eq!(p.chirp_user_agent, "Chirp/android/9.9.9", "the rest still applies");
        }

        let p = parse_with(serde_json::json!({"format": 1, "default_family": "android"}));
        assert_eq!(p.audible_registration.default_family, RegistrationFamily::Android);
    }

    #[test]
    fn an_unknown_schema_or_bad_date_is_refused() {
        assert!(parse(r#"{"schema":2,"issued":"2099-01-01"}"#).is_err());
        assert!(parse(r#"{"schema":1,"issued":"yesterday"}"#).is_err());
        assert!(parse(r#"{"issued":"2099-01-01"}"#).is_err());
    }

    #[test]
    fn an_older_file_never_overrides_newer_compiled_defaults() {
        let old = parse(r#"{"schema":1,"issued":"2020-01-01","chirp":{"user_agent":"old"}}"#)
            .unwrap();
        assert_eq!(effective(Some(old)), ClientProfiles::compiled());

        let new = parse(r#"{"schema":1,"issued":"2099-01-01","chirp":{"user_agent":"new"}}"#)
            .unwrap();
        assert_eq!(effective(Some(new)).chirp_user_agent, "new");
        assert_eq!(effective(None), ClientProfiles::compiled());
    }

    #[tokio::test]
    async fn the_stored_copy_round_trips() {
        let db = Database::new_in_memory().await.unwrap();
        assert!(read_stored(&db).await.unwrap().is_none());
        let at = Utc::now();
        store(&db, "{\"a\":1}", at).await.unwrap();
        store(&db, "{\"a\":2}", at).await.unwrap();
        let (body, fetched_at) = read_stored(&db).await.unwrap().unwrap();
        assert_eq!(body, "{\"a\":2}");
        assert_eq!(fetched_at.timestamp(), at.timestamp());
    }
}
