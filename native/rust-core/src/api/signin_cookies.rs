// LibriSync - Audible Library Sync for Mobile
// Copyright (C) 2025 Henning Berge
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

//! Android sign-in cookies and the device information sent to `/auth/register`.
//!
//! Adapted from LibriSync's original Android cookie encoder (0eebd71).
//! Reference: AudibleApi `Authorization/RegistrationOptions.cs` and
//! `Cryptography/FrcEncoder.cs`.

use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use flate2::write::GzEncoder;
use flate2::Compression;
use hmac::{Hmac, Mac};
use std::io::Write;

use super::auth::{DeviceProfile, Locale};
use super::registration_profiles::{
    for_sign_in, AndroidProfile, RegistrationProfile, ANDROID_APP_NAME,
};
use crate::{LibationError, Result};

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;

/// PBKDF2 salt for the AES key. Reference: FrcEncoder.cs:86.
const AES_SALT: &[u8] = b"AES/CBC/PKCS7Padding";
/// PBKDF2 salt for the HMAC key. Reference: FrcEncoder.cs:87.
const HMAC_SALT: &[u8] = b"HmacSHA256";
/// Iterations and key length are fixed by Amazon's scheme. Reference: FrcEncoder.cs:93.
const PBKDF2_ROUNDS: u32 = 1000;
const KEY_LEN: usize = 16;

/// MAP library version the Android app reports. Reference: Resources.cs:33.
const MAP_VERSION: &str = "MAPAndroidLib-1.3.57073.0";

/// Session cookies to install on the regional Amazon host before loading sign-in.
#[derive(serde::Serialize)]
pub struct SignInCookies {
    /// Allowlisted Amazon domain without the www prefix.
    pub domain: &'static str,
    /// Encrypted device fingerprint, set on `/ap`.
    pub frc: String,
    /// Base64 app identity blob, set on `/ap`.
    pub map_md: String,
    /// Always empty, set on `/`. Amazon just expects it to exist.
    pub sid: &'static str,
}

/// The cookies for the sign-in `device_serial` started, or `None` when it is an iPhone
/// one, which sends none. Use the same handset and serial here and at registration. Like
/// AudibleApi, each request gets a freshly encoded `frc` with its own IV.
pub fn build(
    locale: &Locale,
    device_serial: &str,
    handset: &DeviceProfile,
) -> Result<Option<SignInCookies>> {
    let RegistrationProfile::Android(app) = for_sign_in(device_serial)? else {
        return Ok(None);
    };
    Ok(Some(SignInCookies {
        domain: locale.amazon_domain()?,
        frc: frc(locale, device_serial, &app, handset)?,
        map_md: map_md(&app),
        sid: "",
    }))
}

/// Registration carries just this part of the sign-in context.
pub(super) fn frc(
    locale: &Locale,
    device_serial: &str,
    app: &AndroidProfile,
    handset: &DeviceProfile,
) -> Result<String> {
    let offset = chrono::Local::now().format("%:z").to_string();
    let device_info = serde_json::json!({
        "ApplicationName": ANDROID_APP_NAME,
        "ApplicationVersion": app.app_version,
        "DeviceOSVersion": handset.os_version,
        "DeviceName": format!("{}/{}/{}", handset.product, handset.manufacturer, handset.model),
        "ScreenWidthPixels": "1080",
        "ThirdPartyDeviceId": device_serial,
        "FirstPartyDeviceId": device_serial,
        "ScreenHeightPixels": "2400",
        "DeviceLanguage": locale.sign_in_language()?,
        "TimeZone": offset.trim_start_matches('+'),
        // No network or telephony permissions are needed for sign-in.
        "Carrier": "",
        "IpAddress": "0.0.0.0",
    });
    encode_frc(device_serial, &device_info.to_string())
}

/// `base64([0x00] || hmac_sig[..8] || iv[16] || aes_cbc(gzip(json)))`.
/// Reference: FrcEncoder.cs:15-29.
fn encode_frc(device_serial: &str, json: &str) -> Result<String> {
    let mut gzip = GzEncoder::new(Vec::new(), Compression::best());
    gzip.write_all(json.as_bytes())
        .map_err(|e| LibationError::InternalError(format!("frc gzip failed: {e}")))?;
    let compressed = gzip
        .finish()
        .map_err(|e| LibationError::InternalError(format!("frc gzip failed: {e}")))?;

    let iv: [u8; 16] = rand::random();
    let aes_key = derive_key(device_serial, AES_SALT);
    let ciphertext =
        Aes128CbcEnc::new(&aes_key.into(), &iv.into()).encrypt_padded_vec_mut::<Pkcs7>(&compressed);

    let signature = sign(device_serial, &iv, &ciphertext);

    // Leading byte is a version marker and stays zero.
    let mut out = Vec::with_capacity(1 + signature.len() + iv.len() + ciphertext.len());
    out.push(0);
    out.extend_from_slice(&signature);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ciphertext);

    Ok(BASE64.encode(out))
}

/// First 8 bytes of HMAC-SHA256 over `iv || ciphertext`. Reference: FrcEncoder.cs:72-79.
fn sign(device_serial: &str, iv: &[u8], ciphertext: &[u8]) -> [u8; 8] {
    let key = derive_key(device_serial, HMAC_SALT);
    let mut mac =
        <Hmac<sha2::Sha256> as Mac>::new_from_slice(&key).expect("HMAC accepts keys of any length");
    mac.update(iv);
    mac.update(ciphertext);
    let full = mac.finalize().into_bytes();
    let mut out = [0u8; 8];
    out.copy_from_slice(&full[..8]);
    out
}

/// PBKDF2-SHA1 of the serial. Reference: FrcEncoder.cs:93.
fn derive_key(device_serial: &str, salt: &[u8]) -> [u8; KEY_LEN] {
    let mut key = [0u8; KEY_LEN];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(device_serial.as_bytes(), salt, PBKDF2_ROUNDS, &mut key);
    key
}

/// Base64 of the app identity blob. Reference: RegistrationOptions.cs:116-146.
///
/// `SHA-256` is the APK signing-certificate digest; upstream sends null and so do we —
/// asserting the official app's certificate digest would be a claim we cannot make.
fn map_md(app: &AndroidProfile) -> String {
    let map_md = serde_json::json!({
        "device_registration_data": { "software_version": app.software_version },
        "app_identifier": {
            "package": ANDROID_APP_NAME,
            "SHA-256": serde_json::Value::Null,
            "app_version": app.app_version,
            "app_version_name": app.app_version_name,
            "app_sms_hash": serde_json::Value::Null,
            "map_version": MAP_VERSION,
        },
        "app_info": {
            "auto_pv": 0,
            "auto_pv_with_smsretriever": 1,
            "smartlock_supported": 0,
            "permission_runtime_grant": 2,
        }
    });
    BASE64.encode(map_md.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockDecryptMut;
    use flate2::read::GzDecoder;
    use std::io::Read;

    type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

    /// Decode our own cookie the way upstream's `FrcEncoder.Decode` would, which is the
    /// only way to prove the layout without a sample from Amazon.
    fn decode_frc(device_serial: &str, encoded: &str) -> String {
        let bytes = BASE64.decode(encoded).expect("valid base64");
        let (signature, rest) = (&bytes[1..9], &bytes[9..]);
        let (iv, ciphertext) = rest.split_at(16);

        assert_eq!(
            signature,
            sign(device_serial, iv, ciphertext),
            "signature must verify"
        );

        let key = derive_key(device_serial, AES_SALT);
        let compressed = Aes128CbcDec::new(&key.into(), iv.into())
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .expect("padding must be valid");

        let mut json = String::new();
        GzDecoder::new(&compressed[..])
            .read_to_string(&mut json)
            .expect("payload must be gzip");
        json
    }

    const SERIAL: &str = "0123456789abcdefabcd";

    #[test]
    fn cookies_and_registration_describe_the_same_handset() {
        use crate::api::auth::{registration_request_body, RegistrationAuth};

        // The Android bridge supplies hardware details, with app versions left to Rust.
        let profile: DeviceProfile = serde_json::from_value(serde_json::json!({
            "manufacturer": "samsung", "model": "SM-G960U1", "product": "starqlteue",
            "os_version": "samsung/starqlteue/starqlte:10/test", "os_version_number": "29"
        }))
        .unwrap();
        let locale = Locale::uk();
        let cookies = build(&locale, SERIAL, &profile).unwrap().unwrap();
        let auth = RegistrationAuth::AuthorizationCode {
            authorization_code: "code",
            code_verifier: "verifier",
        };
        let body = registration_request_body(&locale, SERIAL, &for_sign_in(SERIAL).unwrap(), &profile, &auth)
            .unwrap();
        let registration_frc = body["user_context_map"]["frc"].as_str().unwrap();
        assert_ne!(cookies.frc, registration_frc);
        for value in [cookies.frc.as_str(), registration_frc] {
            let json: serde_json::Value = serde_json::from_str(&decode_frc(SERIAL, value)).unwrap();
            assert_eq!(json["ThirdPartyDeviceId"], SERIAL);
            assert_eq!(json["FirstPartyDeviceId"], SERIAL);
            assert_eq!(
                json["ApplicationName"],
                body["registration_data"]["app_name"]
            );
            assert_eq!(
                json["ApplicationVersion"],
                body["registration_data"]["app_version"]
            );
            assert_eq!(json["DeviceName"], "starqlteue/samsung/SM-G960U1");
            assert_eq!(json["DeviceOSVersion"], profile.os_version);
            assert_eq!(json["DeviceLanguage"], "en-GB");
            assert!(json["TimeZone"].as_str().unwrap().contains(':'));
        }
        assert_eq!(cookies.domain, "amazon.co.uk");
        assert!(cookies.sid.is_empty());
    }

    #[test]
    fn an_iphone_sign_in_has_no_cookies() {
        let cookies = build(&Locale::uk(), &"a".repeat(40), &DeviceProfile::default()).unwrap();
        assert!(cookies.is_none());
    }

    #[test]
    fn map_md_carries_the_android_app_versions() {
        let cookies = build(&Locale::br(), SERIAL, &DeviceProfile::default()).unwrap().unwrap();
        assert_eq!(cookies.domain, "amazon.com.br");
        let decoded = BASE64.decode(&cookies.map_md).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
        let app = &json["app_identifier"];
        assert_eq!(app["package"], "com.audible.application");
        assert!(app["SHA-256"].is_null());
        assert_eq!(app["map_version"], "MAPAndroidLib-1.3.57073.0");
        assert_eq!(app["app_version"], "2090263407");
        assert_eq!(app["app_version_name"], "26.34.07");
        assert_eq!(json["app_info"]["permission_runtime_grant"], 2);
        assert_eq!(
            json["device_registration_data"]["software_version"],
            "130050002"
        );
    }
}
