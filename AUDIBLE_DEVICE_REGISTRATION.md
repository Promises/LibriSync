# Audible device registration

LibriSync can register an Audible sign-in as **Audible for iPhone** or **Audible for
Android**, and keeps both working because Amazon has blocked each once: Android
registrations with an over-long serial (2026-09) and the previous iPhone profile
(2026-10, [mkb79/Audible PR #910](https://github.com/mkb79/Audible/pull/910)).

New sign-ins use iPhone. They use Android when **Settings → Audible Audio Quality** is
xHE-AAC or Spatial, which Audible only licenses to Android registrations.
`for_new_sign_in` in
[`registration_profiles.rs`](native/rust-core/src/api/registration_profiles.rs) is the
one place that decides.

| | iPhone | Android |
|---|---|---|
| Device type | `A2CZJZGLK2JJVM` | `A10KISP2GWF0E4` |
| Serial | 40 letters and digits | 10 random bytes, as 20 hex characters |
| Sign-in page returns to | `www.amazon.*` | `www.audible.*` |
| Sign-in cookies | none | `frc`, `map-md`, `sid` |
| Registration domain | `Device` | `DeviceLegacy` |
| Current profile | `iphone-4.60` | `android-26.34.07` |
| Codecs | AAC-LC | AAC-LC, xHE-AAC, spatial |

Serial format and versions belong together. A wrong combination registers fine and is
then refused licences, so change them as a set.

An Android registration describes the handset it runs on. Without an Android runtime the
shared Rust core describes a Pixel 6.

## Profiles

A *profile* is a family with the version values it registers as, under an id. The
account stores the one it was registered with (`identity.registration`), and its token
refreshes, activation request and Widevine requests follow that, not what
new sign-ins use. The API's device headers
name the Android app for both, as licences are known to be granted that way. For accounts from before it was stored, the device type and serial
format say which one it was:

| Device type | Serial | Profile | |
|---|---|---|---|
| iPhone | 40 letters and digits | `iphone-4.60` | v0.0.32 and later, and the server |
| iPhone | 32 hex | `iphone-3.56.2` | v0.0.30 and v0.0.31, refused since 2026-10 |
| Android | 20 hex | `android-26.34.07` | |
| Android | 32 hex | `android-serial32` | up to v0.0.29, refused since 2026-09 |
| none stored | none stored | `android-serial32` | the oldest accounts, which kept only a token |

Anything else is left alone: it is not reported as refused.

### Changing profiles without a release

`audible_registration` in [`client-profiles.json`](client-profiles.json) can set the
default family, the version values of each family and the profiles to replace:

```json
"audible_registration": {
  "format": 1,
  "default_family": "iphone",
  "profiles": {
    "iphone": { "id": "iphone-4.60", "app_version": "4.60", "os_version": "26.2", "software_version": "46000856" },
    "android": { "id": "android-26.34.07", "app_version": "2090263407", "app_version_name": "26.34.07", "software_version": "130050002" }
  },
  "sign_in_again": ["android-serial32", "iphone-3.56.2"]
}
```

- **New values need a new id.** Accounts are told apart by it, and a known id with other
  values is refused.
- `sign_in_again` marks the accounts registered with those profiles in the app. The ones
  built into the app are always included. The default family's profile can't be listed.
- To move people off a blocked family that has no replacement yet, list its profile and
  make the other family the default. Nobody is then signed in with the listed one.
- A missing profile keeps the compiled one. An unknown `format`, or anything invalid or
  unexpected in the section, ignores the whole section and nothing else in the file.
- Device types, domains, serial formats and request shapes are not in the file. A change
  to those needs a release.
- Keep the file's own `schema` at 1. Released apps ignore the whole file on any other.

A sign-in uses the profile it started with to the end, even if the file is refreshed
meanwhile.

## Updating an existing account

Open **Accounts**, select the marked Audible account and tap **Sign In Again**.
Use the same Amazon login and marketplace. LibriSync keeps the account’s library,
downloads, scan settings and other marketplaces. Signing out first removes the
account and its settings.

A refresh renews an existing registration. Changing its stored device type or
serial would leave the keys and tokens bound to a different device. Only a
successful sign-in replaces the registration. The previous device can still
appear in Amazon’s device list.

Accounts are marked when their profile is one Audible refuses. A current iPhone
registration is not. Choosing xHE-AAC or Spatial with one explains that it needs
signing in again, which then registers as Android. Until then its books download in
Standard quality. Demo accounts and accounts from other providers are never marked.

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
[Like audible-rs](https://github.com/mkb79/audible-rs/blob/2a4c4e667533182c1645e78b80faf0ced4ba9de3/src/auth/login/mod.rs#L519-L576),
the parser accepts expiry in seconds as a number or a string. Missing optional
profile fields and cookies do not invalidate an otherwise complete registration.
The legacy store cookie is retained if supplied.

The server consumes a pinned version of the Rust core. A separately deployed
server needs to pick up this change before it reads `audible_registration`.

## Widevine: the Android renditions

Audible delivers xHE-AAC (its Android app's default codec) and spatial audio (Dolby
E-AC-3 JOC, marketed as Atmos) only under Widevine DRM, and only licenses them to an
Android registration, so the core doesn't ask for them on an iPhone one. Nothing in
LibriSync holds a Widevine key: the content key is unwrapped inside the phone's Content
Decryption Module (CDM) and never leaves it, so the path is built around that.

1. [The Rust core](native/rust-core/src/api/widevine.rs) asks `licenserequest` for the
   rendition ([Settings → Audible Audio Quality](src/screens/SettingsScreen.tsx)). A
   granted licence names an MPEG-DASH manifest rather than an offline file; the manifest
   names the one encrypted media file and carries the Widevine `pssh` box. Audible
   answering with another scheme, refusing the request, or a manifest that cannot be read
   falls back to the standard ADRM licence, and a refusal as throttled to the legacy AAX
   route, as for any download.
2. The encrypted file downloads like any other part. The Rust core then reads its sample
   table ([`crypto/widevine.rs`](native/rust-core/src/crypto/widevine.rs)): every frame's
   offset, size and AES-CTR counter, grouped into runs the device can hand to the CDM in
   one piece.
   The media endpoint answers a request for the whole file with a `206` holding only its
   first piece (the header before the first media fragment), and names the whole length in
   `Content-Range`; the downloader treats that piece as a piece and asks for the rest by
   range, as it does for any server that serves in blocks.
3. On the phone ([`WidevineL1.kt`](modules/expo-rust-bridge/android/src/main/java/expo/modules/rustbridge/WidevineL1.kt)),
   a `MediaDrm` session produces a licence challenge for the `pssh`; the core exchanges it
   with Audible (`/drmlicense`) and the licence goes back into the session. The samples
   are then fed through the CDM a chunk at a time with `MediaCrypto` and `MediaCodec`, the
   normal playback path, except that the component receiving the plaintext is the AOSP
   passthrough decoder `OMX.google.raw.decoder` (`audio/raw`), which copies its input to
   its output undecoded. What comes back is the decrypted compressed bitstream itself.
4. The core rebuilds those frames into a clear MP4 with the original structure, and FFmpeg
   copies the stream into the book's M4B without re-encoding (E-AC-3 through the `mp4`
   muxer, which has the `ec-3` entry; the `ipod` muxer the `.m4b` name selects does not).
   The file holds exactly the frames Audible served, with every channel.

The device must report Widevine security level L1 and have the passthrough component;
`getWidevineCapabilities` says whether it does, and why not. A device that cannot, the
MP3 output format (a re-encode the rendition would not survive), or any failure before
the download keeps the Standard (AAC-LC) download. The decrypt step is checked: E-AC-3
frames must carry their syncword, and an xHE-AAC file, which the bundled FFmpeg cannot
decode, is checked against the length its licence announced and by parsing every audio
packet.

Port of the technique in audible-cli's `spatial-l1-adb` branch, which does the same
through adb for a desktop client.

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
