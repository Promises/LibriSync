//! Apps already installed must keep accepting `client-profiles.json`: they reject a file
//! they can't parse as a whole, and with it every other store's values.
//!
//! `released` is the parser of tag v0.0.39, copied unchanged from
//! `native/rust-core/src/client_profiles.rs` (everything from the schema number to
//! `parse`). Don't update it with the current one.

mod released {
    use chrono::NaiveDate;
    use rust_core::{LibationError, Result};
    use serde::{Deserialize, Serialize};

    /// The file format this build understands. A file with a higher schema is ignored.
    const SCHEMA: u32 = 1;

    /// The date the compiled defaults below were last checked against the stores.
    pub const COMPILED_ISSUED: &str = "2026-12-07";

    const MAX_VALUE_LEN: usize = 200;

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
        /// Audible API requests (`api/client.rs`).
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
    /// than a rejected one, and a bad value means the file is wrong anyway.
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
        })
    }
}

const PUBLISHED: &str = include_str!("../../../client-profiles.json");

#[test]
fn v0_0_39_accepts_the_published_file_and_reads_the_same_values() {
    let old = released::parse(PUBLISHED).expect("v0.0.39 accepts the file");
    assert!(old.issued.as_str() >= released::COMPILED_ISSUED, "v0.0.39 would ignore it as old");

    let new = rust_core::client_profiles::parse(PUBLISHED).unwrap();
    let old = serde_json::to_value(old).unwrap();
    let new = serde_json::to_value(new).unwrap();
    for (key, value) in old.as_object().unwrap() {
        assert_eq!(value, &new[key], "{key}");
    }
}

#[test]
fn v0_0_39_ignores_whatever_the_registration_section_holds() {
    let expected = released::parse(PUBLISHED).unwrap();
    for section in [
        serde_json::json!({"format": 99, "anything": [1, {"a": null}]}),
        serde_json::json!("text"),
        serde_json::json!(null),
    ] {
        let mut file: serde_json::Value = serde_json::from_str(PUBLISHED).unwrap();
        file["audible_registration"] = section;
        assert_eq!(released::parse(&file.to_string()).unwrap(), expected);
    }
}
