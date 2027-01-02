# Audible device registration

## Choose a device for an account

In **Accounts → Add Account → Audible**, choose **iPhone** or **Android** and then
your Audible store. iPhone is the built-in default. You can use an iPhone registration
for one account and an Android registration for another on the same phone.

Open an account under **Accounts** to see which device it uses. To change it, choose
**Sign In Again**, pick the other device and use the same Amazon login. LibriSync
keeps the account's library, downloads and additional marketplaces. Each Amazon user
and home store has one active registration in LibriSync. The previous device can
still appear under **Devices** on Amazon.

| | iPhone | Android |
|---|---|---|
| Device type | `A2CZJZGLK2JJVM` | `A10KISP2GWF0E4` |
| Serial | 40 letters and digits | 10 random bytes, as 20 hex characters |
| Sign-in page returns to | `www.amazon.*` | `www.audible.*` |
| Sign-in cookies | none | `frc`, `map-md`, `sid` |
| Registration domain | `Device` | `DeviceLegacy` |
| Current profile | `iphone-4.60` | `android-26.34.07` |

## Profiles

A profile is a device family and its version values under an id. The account
stores the one it was registered with (`identity.registration`). Token refresh
uses those saved values even when the default for new sign-ins changes.
For older accounts, Rust uses the device type and serial format to identify
the original registration.

| Device type | Serial | Profile | |
|---|---|---|---|
| iPhone | 40 letters and digits | `iphone-4.60` | v0.0.32 to v0.0.39, and the server |
| iPhone | 32 hex | `iphone-3.56.2` | v0.0.30 and v0.0.31, refused since 2026-10 |
| Android | 20 hex | `android-26.34.07` | |
| Android | 32 hex | `android-serial32` | up to v0.0.29, refused since 2026-09 |
| none stored | none stored | `android-serial32` | the oldest accounts, which kept only a token |

An unrecognised registration is left alone. Only a successful sign-in replaces
the registration. Changing its stored device type or serial would leave the keys
and tokens bound to a different device.

## Updating registration profiles

The app reads [client-profiles.json](client-profiles.json) from the upstream main
branch through its existing client profile update check. The `audible_registration`
section uses format 1. The file's top-level schema stays at 1 so older apps can
continue to use it.

- Set `default_family` to `iphone` or `android` to preselect a device for new sign-ins.
- When changing version fields in `profiles`, give the profile a new ID that starts
  with its family name and a hyphen. Existing registrations keep their original values.
- Add a refused profile ID to `sign_in_again` to prompt only accounts using that ID.
  A retired profile is hidden from the picker. Keep the default profile available.
- Update `issued` when publishing changes. If the built-in profiles change, also update
  `COMPILED_ISSUED` in [client_profiles.rs](native/rust-core/src/client_profiles.rs).

The device picker updates after the startup check. A sign-in
already in progress keeps the profile it started with, including its versions.

Before publishing, run `cargo test --locked --lib client_profiles::tests` from
`native/rust-core`. The test checks the registration section directly, so a typo
fails the check even when the app could fall back to its built-in settings. The
published default, versions and list of retired profiles may differ from the build.

The registration section cannot change hosts, device types, serial formats or request
layouts. An unsupported or invalid section falls back to the built-in profiles and
leaves the other stores' settings usable. See
[registration_profiles.rs](native/rust-core/src/api/registration_profiles.rs) for
the supported fields, known older registrations and validation tests.

## How the app signs in

1. Rust picks the profile and generates a fresh installation serial in its family's
   format, independent of the phone’s hardware serial. The serial stands for that
   profile in every later step. AudibleApi documents the Android length requirement in
   [PR #84](https://github.com/rmcrackan/AudibleApi/pull/84).
2. [LoginScreen](src/screens/LoginScreen.tsx) mounts an incognito WebView with a
   blank page. Mounting clears the previous account’s session. After that page
   loads, `prepareSignIn` sets `frc` and `map-md` on `/ap` and an empty `sid` on
   `/` for the selected Amazon domain, if the sign-in is an Android one. The cookies
   stay in native code.
3. The same WebView opens the marketplace’s Amazon sign-in page. For example,
   UK sign-in starts at `https://www.amazon.co.uk/ap/signin` and an Android one returns
   to `https://www.audible.co.uk/ap/maplanding`, an iPhone one to
   `https://www.amazon.co.uk/ap/maplanding`. Only that exact address starts an exchange. The verifier stays in memory for that attempt.
4. [The Rust auth module](native/rust-core/src/api/auth.rs) posts the code and
   PKCE verifier to `/auth/register` on the store’s Amazon API host. The client
   ID is the hex encoding of `<serial>#<device_type>`. The URL adds a `device:`
   prefix. Registration sends the bare hex value.
5. An Android registration and its [sign-in cookies](native/rust-core/src/api/signin_cookies.rs)
   describe the same installation and phone. Android supplies the manufacturer,
   model, product, build fingerprint and SDK level. The core supplies the app
   versions. For both families it verifies the device type and serial before returning
   the account credentials.

The [device-code flow](native/rust-core/src/api/device_code.rs) creates a code
pair in Amazon's `Device` domain for both families. Both the code-pair poll and the
browser exchange use `DeviceLegacy` in the Android registration data. This split matches
[audible-rs](https://github.com/mkb79/audible-rs/blob/2a4c4e667533182c1645e78b80faf0ced4ba9de3/src/auth/login/device_code.rs#L32-L36).

Both flows request bearer tokens, MAC-DMS credentials and website cookies. The iPhone
browser flow also asks for the store cookie.

## Development checks

Run these commands from `native/rust-core`.

```sh
cargo test --locked
# Optional network check. Creates an unused code and checks one pending poll.
cargo test --locked --test live_api_test android_device_code_pending -- --ignored --exact
```

After rebuilding the native module, open a marketplace, go back, and open a
second one. Each should start with a fresh sign-in form. For an end-to-end
check, sign in privately and verify the connection in Accounts. Avoid logging
callback URLs, codes, verifiers, cookies or token responses.

The upstream references are AudibleApi’s
[profile](https://github.com/rmcrackan/AudibleApi/blob/dcb56bd1b4ecb40ba44ff89fba192aa545b65910/AudibleApi/DeviceRegistrationProfile.cs),
[sign-in parameters](https://github.com/rmcrackan/AudibleApi/blob/dcb56bd1b4ecb40ba44ff89fba192aa545b65910/AudibleApi/Authorization/RegistrationOptions.cs)
and [registration body](https://github.com/rmcrackan/AudibleApi/blob/dcb56bd1b4ecb40ba44ff89fba192aa545b65910/AudibleApi/Authorization/OAuth2.cs).
