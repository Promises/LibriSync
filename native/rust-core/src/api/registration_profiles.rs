// LibriSync - Audible Library Sync for Mobile
// Copyright (C) 2025 Henning Berge
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

//! The device registrations LibriSync can sign in to Audible with.
//!
//! There are two *families*, Audible for iPhone and Audible for Android. Everything that
//! makes a family what it is (device type, serial format, sign-in surface, domains, the
//! shape of the registration body) is compiled in. A *profile* is one family plus the
//! version values it registers with, under an id, and those can also come from
//! `client-profiles.json` (see [`crate::client_profiles`]).
//!
//! Amazon has blocked each family once: Android registrations with an over-long serial
//! (2026-09) and the previous iPhone profile (2026-10). Keeping both means a blocked one
//! can be replaced by editing that file.
//!
//! A registration is fixed when it is made, so an account carries its profile
//! ([`Identity::registration`]). Token refresh follows that profile even if the
//! default for new sign-ins changes. The API's device headers are still the
//! Android app's for both families (see `api/client.rs`).

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::auth::Identity;
use crate::{LibationError, Result};

/// Which Audible app a registration presents itself as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegistrationFamily {
    Iphone,
    Android,
}

impl RegistrationFamily {
    /// Amazon's device type. Never read from a remote file.
    pub const fn device_type(self) -> &'static str {
        match self {
            Self::Iphone => "A2CZJZGLK2JJVM",
            Self::Android => "A10KISP2GWF0E4",
        }
    }

    pub fn from_device_type(device_type: &str) -> Option<Self> {
        [Self::Iphone, Self::Android]
            .into_iter()
            .find(|family| family.device_type() == device_type)
    }

    /// A fresh installation serial, independent of the phone's hardware serial.
    ///
    /// - iPhone: 40 random ASCII letters and digits (mkb79/Audible `build_device_serial`).
    /// - Android: ten random bytes as hex (AudibleApi #84: ten, not twenty. A serial of the
    ///   wrong length registers fine and is then refused licences).
    fn generate_serial(self) -> String {
        match self {
            Self::Iphone => rand::thread_rng()
                .sample_iter(&rand::distributions::Alphanumeric)
                .take(40)
                .map(char::from)
                .collect(),
            Self::Android => hex::encode(rand::random::<[u8; 10]>()),
        }
    }

    /// The family whose current serial format `serial` has. The lengths never overlap.
    fn of_serial(serial: &str) -> Option<Self> {
        match serial.len() {
            40 if serial.bytes().all(|b| b.is_ascii_alphanumeric()) => Some(Self::Iphone),
            20 if serial.bytes().all(|b| b.is_ascii_hexdigit()) => Some(Self::Android),
            _ => None,
        }
    }
}

/// Audible for iPhone: the values `/auth/register` is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IphoneProfile {
    pub id: String,
    pub app_version: String,
    pub os_version: String,
    pub software_version: String,
}

/// Audible for Android: the app's values. The handset supplies the OS version
/// ([`super::auth::DeviceProfile`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AndroidProfile {
    pub id: String,
    /// The version code, e.g. `2090263407`.
    pub app_version: String,
    /// The version name, e.g. `26.34.07`.
    pub app_version_name: String,
    pub software_version: String,
}

/// A registration family with the version values it registers as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "family", rename_all = "lowercase")]
pub enum RegistrationProfile {
    Iphone(IphoneProfile),
    Android(AndroidProfile),
}

impl RegistrationProfile {
    pub fn family(&self) -> RegistrationFamily {
        match self {
            Self::Iphone(_) => RegistrationFamily::Iphone,
            Self::Android(_) => RegistrationFamily::Android,
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Iphone(p) => &p.id,
            Self::Android(p) => &p.id,
        }
    }

    /// The `app_name` and `app_version` Amazon knows this registration by.
    pub(super) fn app(&self) -> (&'static str, &str) {
        match self {
            Self::Iphone(p) => ("Audible", &p.app_version),
            Self::Android(p) => (ANDROID_APP_NAME, &p.app_version),
        }
    }
}

pub(super) const ANDROID_APP_NAME: &str = "com.audible.application";

// ── The profiles compiled in ────────────────────────────────────────────────────────

// These versions also identify accounts that predate stored profiles. To change a
// default, add a new version here and in check_profile, then select it in compiled().

/// LibriSync v0.0.32–v0.0.39 and the server, 40 alphanumeric characters (mkb79/Audible #910).
fn iphone_4_60() -> IphoneProfile {
    IphoneProfile {
        id: "iphone-4.60".into(),
        app_version: "4.60".into(),
        os_version: "26.2".into(),
        software_version: "46000856".into(),
    }
}

/// The Android fork, 20 hex digits.
fn android_26_34_07() -> AndroidProfile {
    AndroidProfile {
        id: "android-26.34.07".into(),
        app_version: "2090263407".into(),
        app_version_name: "26.34.07".into(),
        software_version: "130050002".into(),
    }
}

/// LibriSync v0.0.30 and v0.0.31, 32 hex serial. Denied licences since 2026-10.
fn iphone_retired() -> IphoneProfile {
    IphoneProfile {
        id: "iphone-3.56.2".into(),
        app_version: "3.56.2".into(),
        os_version: "15.0.0".into(),
        software_version: "35602678".into(),
    }
}

/// LibriSync up to v0.0.29, 32 hex serial. Throttled since 2026-09. Those releases sent
/// two app versions and stored neither, so the id names the serial.
fn android_retired() -> AndroidProfile {
    AndroidProfile { id: "android-serial32".into(), ..android_26_34_07() }
}

/// Which profiles new sign-ins use, and which existing registrations to replace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AudibleRegistration {
    pub default_family: RegistrationFamily,
    pub iphone: IphoneProfile,
    pub android: AndroidProfile,
    /// Ids of the profiles whose accounts are asked to sign in again.
    pub sign_in_again: Vec<String>,
}

impl AudibleRegistration {
    /// The defaults built into this version.
    pub fn compiled() -> Self {
        Self {
            default_family: RegistrationFamily::Iphone,
            iphone: iphone_4_60(),
            android: android_26_34_07(),
            sign_in_again: vec![android_retired().id, iphone_retired().id],
        }
    }

    /// Never silently substitute a different app for an explicit choice. A file
    /// update between showing the picker and tapping a store can retire a profile.
    fn for_new_sign_in(&self, family: RegistrationFamily) -> Result<RegistrationProfile> {
        let profile = self.profile(family);
        if self.is_retired(&profile) {
            return Err(LibationError::InvalidInput(
                "This sign-in is no longer available. Choose the other device.".into(),
            ));
        }
        Ok(profile)
    }

    pub fn options(&self) -> RegistrationOptions {
        RegistrationOptions {
            default_family: self.default_family,
            available: [RegistrationFamily::Iphone, RegistrationFamily::Android]
                .into_iter()
                .filter(|family| !self.is_retired(&self.profile(*family)))
                .collect(),
        }
    }

    fn profile(&self, family: RegistrationFamily) -> RegistrationProfile {
        match family {
            RegistrationFamily::Iphone => RegistrationProfile::Iphone(self.iphone.clone()),
            RegistrationFamily::Android => RegistrationProfile::Android(self.android.clone()),
        }
    }

    fn is_retired(&self, profile: &RegistrationProfile) -> bool {
        self.sign_in_again.iter().any(|id| id == profile.id())
    }

    /// Read the `audible_registration` section of `client-profiles.json`, filling a
    /// missing profile from the compiled one. `Err` says why the section can't be used.
    pub(crate) fn parse(section: &Value) -> std::result::Result<Self, String> {
        // Look at the format before anything else: another one may have any shape.
        if section["format"].as_u64() != Some(SECTION_FORMAT) {
            return Err(format!("format {} is not supported", section["format"]));
        }
        let file = RemoteSection::deserialize(section).map_err(|e| e.to_string())?;

        let compiled = Self::compiled();
        let mut parsed = Self {
            default_family: file.default_family,
            iphone: file.profiles.iphone.unwrap_or(compiled.iphone),
            android: file.profiles.android.unwrap_or(compiled.android),
            // What is known to be refused stays so, whatever the file says.
            sign_in_again: compiled.sign_in_again,
        };
        for id in file.sign_in_again {
            check_id(&id)?;
            if !parsed.sign_in_again.contains(&id) {
                parsed.sign_in_again.push(id);
            }
        }
        check_profile(&parsed.profile(RegistrationFamily::Iphone))?;
        check_profile(&parsed.profile(RegistrationFamily::Android))?;
        let default = parsed.profile(parsed.default_family);
        if parsed.is_retired(&default) {
            // Every new sign-in would be asked to sign in again at once.
            return Err(format!("the default profile `{}` is in sign_in_again", default.id()));
        }
        Ok(parsed)
    }
}

// ── The published section ───────────────────────────────────────────────────────────
//
// Strict where the rest of the file is lenient: an unknown key (a device type, a host) or
// family fails the section. A newer layout gets a new `format` instead.

const SECTION_FORMAT: u64 = 1;
const MAX_ID_LEN: usize = 40;
const MAX_VERSION_LEN: usize = 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteSection {
    #[allow(dead_code)] // Checked by `parse` before the rest is read.
    format: u64,
    default_family: RegistrationFamily,
    #[serde(default)]
    profiles: RemoteProfiles,
    #[serde(default)]
    sign_in_again: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RemoteProfiles {
    iphone: Option<IphoneProfile>,
    android: Option<AndroidProfile>,
}

fn check_id(id: &str) -> std::result::Result<(), String> {
    let ok = id.len() <= MAX_ID_LEN
        && (id.starts_with("iphone-") || id.starts_with("android-"))
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.".contains(&b));
    ok.then_some(()).ok_or_else(|| format!("`{id}` is not a valid profile id"))
}

/// Digits and dots, starting and ending with a digit.
fn check_version(version: &str) -> std::result::Result<(), String> {
    let digit_at = |b: Option<&u8>| b.is_some_and(u8::is_ascii_digit);
    let bytes = version.as_bytes();
    let ok = version.len() <= MAX_VERSION_LEN
        && digit_at(bytes.first())
        && digit_at(bytes.last())
        && bytes.iter().all(|b| b.is_ascii_digit() || *b == b'.');
    ok.then_some(()).ok_or_else(|| format!("`{version}` is not a valid version"))
}

fn check_profile(profile: &RegistrationProfile) -> std::result::Result<(), String> {
    check_id(profile.id())?;
    let (prefix, versions) = match profile {
        RegistrationProfile::Iphone(p) => {
            ("iphone-", [&p.app_version, &p.os_version, &p.software_version])
        }
        RegistrationProfile::Android(p) => {
            ("android-", [&p.app_version, &p.app_version_name, &p.software_version])
        }
    };
    if !profile.id().starts_with(prefix) {
        return Err(format!("`{}` names another family", profile.id()));
    }
    for version in versions {
        check_version(version)?;
    }
    // Accounts are told apart by id, so an id must keep meaning the same values.
    let known = [
        RegistrationProfile::Iphone(iphone_4_60()),
        RegistrationProfile::Iphone(iphone_retired()),
        RegistrationProfile::Android(android_26_34_07()),
        RegistrationProfile::Android(android_retired()),
    ];
    if known.iter().any(|k| k.id() == profile.id() && k != profile) {
        return Err(format!("`{}` is already used for other values", profile.id()));
    }
    Ok(())
}

// ── Sign-ins in progress ────────────────────────────────────────────────────────────

/// Far longer than any sign-in takes (a device code lasts ten minutes).
const SIGN_IN_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// The profile each sign-in started with, by its serial. The serial already identifies a
/// sign-in through every step, on both bridges and the server, so a file fetched halfway
/// can't make the last step disagree with the first.
fn sign_ins() -> MutexGuard<'static, HashMap<String, (Instant, RegistrationProfile)>> {
    static SIGN_INS: OnceLock<Mutex<HashMap<String, (Instant, RegistrationProfile)>>> =
        OnceLock::new();
    let lock = SIGN_INS.get_or_init(Default::default);
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn remember(serial: &str, profile: RegistrationProfile) {
    let mut sign_ins = sign_ins();
    sign_ins.retain(|_, (started, _)| started.elapsed() < SIGN_IN_TTL);
    sign_ins.insert(serial.to_string(), (Instant::now(), profile));
}

/// Choices to display before the user starts a new sign-in.
#[derive(Debug, Serialize)]
pub struct RegistrationOptions {
    pub default_family: RegistrationFamily,
    pub available: Vec<RegistrationFamily>,
}

/// Pin the chosen versions to this sign-in before generating its first request.
pub fn begin_sign_in(family: RegistrationFamily) -> Result<String> {
    let config = crate::client_profiles::current().audible_registration;
    Ok(start(config.for_new_sign_in(family)?))
}

/// The default profile is always available, checked when parsing the file.
pub(super) fn begin_default_sign_in(config: &AudibleRegistration) -> String {
    start(config.profile(config.default_family))
}

fn start(profile: RegistrationProfile) -> String {
    let serial = profile.family().generate_serial();
    remember(&serial, profile);
    serial
}

/// The profile the sign-in using `serial` started with. A serial not handed out by this
/// process starts here, in the family its format belongs to; any other is refused, as it
/// would only produce a registration Audible denies licences to.
pub(super) fn for_sign_in(serial: &str) -> Result<RegistrationProfile> {
    if let Some((_, profile)) = sign_ins().get(serial) {
        return Ok(profile.clone());
    }
    let family = RegistrationFamily::of_serial(serial).ok_or_else(|| {
        LibationError::InvalidInput(
            "A device serial must be 40 letters and digits (iPhone) or 20 hex characters (Android)"
                .to_string(),
        )
    })?;
    let profile = crate::client_profiles::current().audible_registration.for_new_sign_in(family)?;
    remember(serial, profile.clone());
    Ok(profile)
}

// ── Registered accounts ─────────────────────────────────────────────────────────────

/// The profile an account was registered with: the stored one, else worked out from the
/// device type and serial format that each release before it was stored is known to have
/// used. `None` for anything else, including a stored profile this version can't read.
fn registered_profile(
    device_type: &str,
    serial: &str,
    stored: Option<&Value>,
) -> Option<RegistrationProfile> {
    let family = RegistrationFamily::from_device_type(device_type);
    if let Some(stored) = stored.filter(|v| !v.is_null()) {
        return RegistrationProfile::deserialize(stored)
            .ok()
            .filter(|profile| Some(profile.family()) == family);
    }
    // These formats and versions were paired when the accounts were created.
    // Changing the defaults for new sign-ins must never relabel an existing account.
    let hex = || serial.bytes().all(|b| b.is_ascii_hexdigit());
    match (family?, serial.len()) {
        (RegistrationFamily::Iphone, 40) if serial.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            Some(RegistrationProfile::Iphone(iphone_4_60()))
        }
        (RegistrationFamily::Android, 20) if hex() => {
            Some(RegistrationProfile::Android(android_26_34_07()))
        }
        (RegistrationFamily::Iphone, 32) if hex() => {
            Some(RegistrationProfile::Iphone(iphone_retired()))
        }
        (RegistrationFamily::Android, 32) if hex() => {
            Some(RegistrationProfile::Android(android_retired()))
        }
        _ => None,
    }
}

/// Both a stored identity and the bridges' refresh credentials carry these fields.
/// A registration we can't place keeps its family's compiled profile.
pub(super) fn for_account(
    device_type: &str,
    serial: &str,
    stored: Option<&Value>,
) -> RegistrationProfile {
    registered_profile(device_type, serial, stored).unwrap_or_else(|| {
        let compiled = AudibleRegistration::compiled();
        let family =
            RegistrationFamily::from_device_type(device_type).unwrap_or(compiled.default_family);
        compiled.profile(family)
    })
}

impl Identity {
    /// The profile requests for this account must match.
    pub fn registration_profile(&self) -> RegistrationProfile {
        for_account(
            &self.device_type,
            &self.device_serial_number,
            self.registration.as_ref(),
        )
    }
}

/// The profile to refresh with when only the serial is known (the bridges'
/// `refreshAccessToken`).
pub(super) fn for_serial_only(serial: &str) -> RegistrationProfile {
    let compiled = AudibleRegistration::compiled();
    let family = RegistrationFamily::of_serial(serial).unwrap_or(compiled.default_family);
    compiled.profile(family)
}

/// What the app shows about an account's registration.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RegistrationStatus {
    /// `None` when the registration isn't one we know.
    pub profile_id: Option<String>,
    /// Audible refuses this profile: the account should sign in again.
    pub sign_in_again: bool,
    pub family: Option<RegistrationFamily>,
}

/// The oldest identities don't parse as [`Identity`].
pub fn registration_status(identity: &Value) -> RegistrationStatus {
    status_with(&crate::client_profiles::current().audible_registration, identity)
}

fn status_with(current: &AudibleRegistration, identity: &Value) -> RegistrationStatus {
    let text = |key: &str| identity[key].as_str().unwrap_or_default();
    let (device_type, serial) = (text("device_type"), text("device_serial_number"));
    // The oldest accounts kept only a token. The app registered as Android then.
    let token_only =
        device_type.is_empty() && serial.is_empty() && !identity["access_token"].is_null();
    let profile = if token_only {
        Some(RegistrationProfile::Android(android_retired()))
    } else {
        registered_profile(device_type, serial, identity.get("registration"))
    };
    RegistrationStatus {
        sign_in_again: profile.as_ref().is_some_and(|p| current.is_retired(p)),
        family: profile.as_ref().map(RegistrationProfile::family),
        profile_id: profile.map(|p| p.id().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const IPHONE: &str = "A2CZJZGLK2JJVM";
    const ANDROID: &str = "A10KISP2GWF0E4";

    fn newer() -> Value {
        json!({
            "format": 1,
            "default_family": "android",
            "profiles": {
                "iphone": {"id": "iphone-5.0", "app_version": "5.0", "os_version": "27.0",
                           "software_version": "50000000"},
                "android": {"id": "android-27.01.00", "app_version": "2090270100",
                            "app_version_name": "27.01.00", "software_version": "130050003"}
            },
            "sign_in_again": ["iphone-4.60"]
        })
    }

    fn identity(device_type: &str, serial: &str) -> Value {
        json!({"device_type": device_type, "device_serial_number": serial,
               "access_token": {"token": "t"}})
    }

    #[test]
    fn a_section_replaces_profiles_and_adds_to_the_retired_ones() {
        let parsed = AudibleRegistration::parse(&newer()).unwrap();
        assert_eq!(parsed.default_family, RegistrationFamily::Android);
        assert_eq!(parsed.iphone.app_version, "5.0");
        assert_eq!(parsed.android.app_version_name, "27.01.00");
        assert_eq!(parsed.sign_in_again, ["android-serial32", "iphone-3.56.2", "iphone-4.60"]);

        // Profiles and the list are optional.
        let parsed =
            AudibleRegistration::parse(&json!({"format": 1, "default_family": "iphone"})).unwrap();
        assert_eq!(parsed, AudibleRegistration::compiled());
    }

    #[test]
    fn a_section_is_refused_when_anything_in_it_is_off() {
        let with = |pointer: &str, value: Value| {
            let mut section = newer();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            section.pointer_mut(parent).unwrap()[key] = value;
            section
        };
        let bad = [
            json!(null),
            json!("x"),
            json!([]),
            json!({}),
            with("/format", json!(2)),
            with("/format", json!("1")),
            with("/default_family", json!("windows")),
            with("/default_family", json!(null)),
            // Nothing outside the allowlist, wherever it is put.
            with("/host", json!("evil.example")),
            with("/profiles/windows", json!({})),
            with("/profiles/iphone/device_type", json!("A1")),
            with("/profiles/iphone/domain", json!("Device")),
            with("/profiles/android/url", json!("https://evil.example")),
            // A profile is a complete set.
            with("/profiles/iphone", json!({"id": "iphone-5.0", "app_version": "5.0"})),
            with("/profiles/iphone/app_version", json!(5.0)),
            with("/profiles/iphone/app_version", json!("")),
            with("/profiles/iphone/app_version", json!("5.0\r\nX: 1")),
            with("/profiles/iphone/app_version", json!("5.0-beta")),
            with("/profiles/iphone/app_version", json!(".5")),
            with("/profiles/android/software_version", json!("1".repeat(21))),
            with("/profiles/iphone/id", json!("android-5.0")),
            with("/profiles/iphone/id", json!("iphone-5.0 ")),
            with("/profiles/iphone/id", json!(format!("iphone-{}", "1".repeat(40)))),
            // An id that already stands for other values.
            with("/profiles/iphone/id", json!("iphone-4.60")),
            with("/profiles/android/id", json!("android-26.34.07")),
            with("/sign_in_again", json!(["windows-1"])),
            with("/sign_in_again", json!("iphone-4.60")),
            with("/sign_in_again", json!(["android-27.01.00"])),
        ];
        for section in bad {
            assert!(AudibleRegistration::parse(&section).is_err(), "accepted {section}");
        }
    }

    #[test]
    fn explicit_choice_overrides_either_default_but_cannot_use_a_retired_profile() {
        use RegistrationFamily::{Android, Iphone};
        let compiled = AudibleRegistration::compiled();
        assert_eq!(compiled.options().default_family, Iphone);
        let published = AudibleRegistration::parse(&newer()).unwrap();
        assert_eq!(published.options().default_family, Android);
        for config in [compiled, published] {
            assert_eq!(config.options().available, [Iphone, Android]);
            for family in [Iphone, Android] {
                assert_eq!(config.for_new_sign_in(family).unwrap().family(), family);
            }
        }
        let blocked = AudibleRegistration::parse(&json!({
            "format": 1, "default_family": "iphone", "sign_in_again": ["android-26.34.07"]
        })).unwrap();
        assert_eq!(blocked.options().available, [Iphone]);
        assert!(blocked.for_new_sign_in(Android).is_err());
    }

    #[test]
    fn serials_have_their_familys_format() {
        for family in [RegistrationFamily::Iphone, RegistrationFamily::Android] {
            let serials: std::collections::HashSet<_> =
                (0..32).map(|_| family.generate_serial()).collect();
            assert_eq!(serials.len(), 32);
            for serial in serials {
                assert_eq!(RegistrationFamily::of_serial(&serial), Some(family));
            }
        }
        assert_eq!(RegistrationFamily::of_serial(&"A".repeat(32)), None);
    }

    #[test]
    fn a_sign_in_keeps_the_profile_it_started_with() {
        // Started under a published profile that is no longer the one in effect.
        let started = AudibleRegistration::parse(&newer()).unwrap();
        let serial = begin_default_sign_in(&started);
        assert_ne!(
            crate::client_profiles::current().audible_registration.android,
            started.android
        );
        for _ in 0..2 {
            assert_eq!(
                for_sign_in(&serial).unwrap(),
                RegistrationProfile::Android(started.android.clone())
            );
        }
    }

    #[test]
    fn a_serial_from_elsewhere_gets_its_formats_family_and_others_are_refused() {
        assert_eq!(for_sign_in(&"b".repeat(40)).unwrap().family(), RegistrationFamily::Iphone);
        assert_eq!(for_sign_in(&"b".repeat(20)).unwrap().family(), RegistrationFamily::Android);
        for serial in ["", "0123456789abcdefabcg", &"A".repeat(32), &"-".repeat(40)] {
            assert!(for_sign_in(serial).is_err(), "{serial:?}");
        }
    }

    /// Every shape LibriSync, its server and the Android fork have stored.
    #[test]
    fn existing_accounts_are_recognised_by_device_type_and_serial() {
        let current = AudibleRegistration::compiled();
        let alnum40 = "abcdefghijABCDEFGHIJ0123456789abcdefghij";
        let cases = [
            // v0.0.32 to v0.0.39, and the server.
            (identity(IPHONE, alnum40), Some("iphone-4.60"), false),
            // v0.0.30 and v0.0.31.
            (identity(IPHONE, &"0A".repeat(16)), Some("iphone-3.56.2"), true),
            // Up to v0.0.29.
            (identity(ANDROID, &"0A".repeat(16)), Some("android-serial32"), true),
            (json!({"access_token": "t", "username": "u"}), Some("android-serial32"), true),
            // The Android fork.
            (identity(ANDROID, "0123456789abcdefabcd"), Some("android-26.34.07"), false),
            // Not ones we know, so not reported as refused.
            (identity(IPHONE, "0123456789abcdefabcd"), None, false),
            (identity(ANDROID, alnum40), None, false),
            (identity(ANDROID, ""), None, false),
            (identity("A1NEWTYPE", alnum40), None, false),
            (identity("DEMO", &"0".repeat(32)), None, false),
            (identity("", alnum40), None, false),
            (json!({}), None, false),
            (json!(null), None, false),
        ];
        for (account, id, sign_in_again) in cases {
            let status = status_with(&current, &account);
            assert_eq!(status.profile_id.as_deref(), id, "{account}");
            assert_eq!(status.sign_in_again, sign_in_again, "{account}");
        }
    }

    #[test]
    fn retiring_an_original_profile_only_flags_matching_accounts_after_an_upgrade() {
        let iphone = identity(IPHONE, &"a".repeat(40));
        let android = identity(ANDROID, &"b".repeat(20));
        let mut section = newer();
        for (retired, affected, unaffected) in [
            ("iphone-4.60", &iphone, &android),
            ("android-26.34.07", &android, &iphone),
        ] {
            section["sign_in_again"] = json!([retired]);
            let updated = AudibleRegistration::parse(&section).unwrap();
            let status = status_with(&updated, affected);
            assert_eq!(status.profile_id.as_deref(), Some(retired));
            assert!(status.sign_in_again);
            assert!(!status_with(&updated, unaffected).sign_in_again);
        }
    }

    #[test]
    fn a_stored_profile_decides_over_the_serial_format() {
        let parsed = AudibleRegistration::parse(&newer()).unwrap();
        let mut account = identity(IPHONE, &"a".repeat(40));
        assert!(status_with(&parsed, &account).sign_in_again, "iphone-4.60 is retired here");

        account["registration"] = json!(parsed.profile(RegistrationFamily::Iphone));
        assert_eq!(
            status_with(&parsed, &account),
            RegistrationStatus {
                profile_id: Some("iphone-5.0".into()),
                sign_in_again: false,
                family: Some(RegistrationFamily::Iphone)
            }
        );

        // From a newer version, or for another device: not guessed at from the serial.
        for stored in [
            json!({"family": "iphone", "id": "iphone-6", "something": "new"}),
            json!({"family": "windows", "id": "windows-1"}),
            json!(parsed.profile(RegistrationFamily::Android)),
        ] {
            account["registration"] = stored;
            let status = status_with(&parsed, &account);
            assert_eq!((status.profile_id, status.sign_in_again), (None, false));
        }
    }
}
