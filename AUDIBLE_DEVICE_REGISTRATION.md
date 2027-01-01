# Audible device registration

LibriSync registers new Audible sign-ins as **Audible for Android**. The app uses
the handset’s build information. The shared Rust core also supports sign-in
without an Android runtime, using a Pixel 6 profile.

## Updating an existing account

Open **Accounts**, select the marked Audible account and tap **Sign In Again**.
Use the same Amazon login and marketplace. LibriSync keeps the account’s library,
downloads, scan settings and other marketplaces. Signing out first removes the
account and its settings.

A refresh renews an existing registration. Changing its stored device type or
serial would leave the keys and tokens bound to a different device. Only a
successful sign-in replaces the registration. The previous device can still
appear in Amazon’s device list.

The reminder checks both the device type and serial format. This includes older
iPhone registrations and the earlier Android registrations with longer serials.
Demo accounts and accounts from other providers are excluded.

## How the app signs in

1. Rust generates a fresh installation serial from ten random bytes, encoded as
   20 lowercase hex characters. This is independent of the phone’s hardware serial.
   The device type is `A10KISP2GWF0E4`. AudibleApi documents the length requirement
   in [PR #84](https://github.com/rmcrackan/AudibleApi/pull/84).
2. [LoginScreen](src/screens/LoginScreen.tsx) mounts an incognito WebView with a
   blank page. Mounting clears the previous account’s session. After that page
   loads, `prepareSignIn` sets `frc` and `map-md` on `/ap` and an empty `sid` on
   `/` for the selected Amazon domain. The cookies stay in native code.
3. The same WebView opens the marketplace’s Amazon sign-in page. For example,
   UK sign-in starts at `https://www.amazon.co.uk/ap/signin` and returns to
   `https://www.audible.co.uk/ap/maplanding`. Only the selected store’s HTTPS
   callback starts an exchange. The verifier stays in memory for that attempt.
4. [The Rust auth module](native/rust-core/src/api/auth.rs) posts the code and
   PKCE verifier to `/auth/register` on the store’s Amazon API host. The client
   ID is the hex encoding of `<serial>#<device_type>`. The URL adds a `device:`
   prefix. Registration sends the bare hex value.
5. The registration and [sign-in cookies](native/rust-core/src/api/signin_cookies.rs)
   describe the same installation and phone. Android supplies the manufacturer,
   model, product, build fingerprint and SDK level. The core supplies the app
   versions. It verifies the device type and serial before returning the account
   credentials.

The [device-code flow](native/rust-core/src/api/device_code.rs) creates a code
pair in Amazon's `Device` domain. Both the code-pair poll and the browser exchange
use `DeviceLegacy` in the Android registration data. This split matches
[audible-rs](https://github.com/mkb79/audible-rs/blob/2a4c4e667533182c1645e78b80faf0ced4ba9de3/src/auth/login/device_code.rs#L32-L36).

Both flows request bearer tokens, MAC-DMS credentials and website cookies.
[Like audible-rs](https://github.com/mkb79/audible-rs/blob/2a4c4e667533182c1645e78b80faf0ced4ba9de3/src/auth/login/mod.rs#L519-L576),
the parser accepts expiry in seconds as a number or a string. Missing optional
profile fields and cookies do not invalidate an otherwise complete registration.
The legacy store cookie is retained if supplied.

The server consumes a pinned version of the Rust core. A separately deployed
server needs to pick up this change before its sign-ins use the new profile.

## Widevine: the Android renditions

Audible delivers xHE-AAC (its Android app's default codec) and spatial audio (Dolby
E-AC-3 JOC, marketed as Atmos) only under Widevine DRM, and only licenses them to an
Android registration. That is what the registration above makes possible. Nothing in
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
