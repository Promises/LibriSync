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

## How sign-in works

Rust generates a fresh serial for each attempt and keeps its profile fixed through
the authorization URL, WebView preparation and code exchange. Both flows use PKCE.

| Profile | Serial | Regional callback host |
| --- | --- | --- |
| iPhone | 40 ASCII letters and digits | Amazon |
| Android | 10 random bytes encoded as 20 hex digits | Audible |

The login screen first mounts an incognito WebView on a blank page. Android
registrations need sign-in cookies, which the native bridge sets after the WebView
clears the previous session. The iPhone flow needs no sign-in cookies. The screen
only accepts a callback at the expected store's HTTPS redirect URL.

Each new identity stores its profile ID, family and versions alongside the serial.
Token refresh uses those saved values. For accounts that predate stored profiles,
Rust uses the device type and serial format to identify the original registration.
LibriSync v0.0.32 through v0.0.39 used iPhone 4.60, v0.0.30 and v0.0.31 used
iPhone 3.56.2, and earlier releases used Android. Changing the built-in defaults
leaves those mappings intact.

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

Before publishing, run `cargo test --locked --lib client_profiles::tests` from
`native/rust-core`. The test checks the registration section directly, so a typo
fails the check even when the app could fall back to its built-in settings. The
published default, versions and list of retired profiles may differ from the build.

The registration section cannot change hosts, device types, serial formats or request
layouts. An unsupported or invalid section falls back to the built-in profiles and
leaves the other stores' settings usable. See
[registration_profiles.rs](native/rust-core/src/api/registration_profiles.rs) for
the supported fields, known older registrations and validation tests.
