# Changelog

All notable user-facing changes to LibriSync. Entries are phrased for the
Google Play "What's new" field. Earlier entries were reconstructed from git
history (no changelog was kept before v0.0.24), so wording is approximate.

## Unreleased

- New: LibriSync can register with Audible as an iPhone or as an Android phone. iPhone stays
  the default. Choosing xHE-AAC or Spatial needs Android, and the app says when that means
  signing in again.
- Improved: if Audible stops accepting a kind of sign-in, LibriSync can switch new sign-ins
  and ask only the affected accounts to sign in again, without an app update.
- New: Settings → Audible Audio Quality. **xHE-AAC** saves the rendition the Audible app
  plays on Android (better speech quality at the same size than the AAC-LC file), and
  **Spatial** saves Dolby E-AC-3/Atmos titles with every channel, where before they were
  downmixed to stereo. Both are kept exactly as Audible encoded them: the book is decrypted
  on your phone through its Widevine DRM and copied into the M4B without re-encoding.
  Needs a phone with hardware-backed Widevine (L1) and the Single file format; otherwise
  the Standard (AAC-LC) download is used, as before.
- Fixed: those xHE-AAC and Spatial downloads now complete. Audible serves their media in
  pieces, and the first piece was taken for the whole file; the rest is now fetched, and
  the device's licence request names the book, where before the licence was refused.
- Improved: xHE-AAC downloads are checked by parsing every audio packet, since the
  bundled FFmpeg can demux but not decode that codec. A truncated or wrongly rebuilt file
  is now caught before it is saved.
- Fixed: converting an xHE-AAC book no longer crashes FFmpegKit after a long-running
  download, and an interrupted conversion reuses the already-decrypted file instead of
  asking for another licence and decrypting the whole book again.
- Fixed: a download folder on RSAF stays usable after an app update. Android kept the
  folder grant but hid the RSAF provider from the updated app, so it looked as though the
  folder had been deleted and had to be chosen again.

## v0.0.39

- Audiobooks.com books are now saved as a real M4B with chapters when Download Format is
  Single file (M4B), as other books are. Until now they stayed MP3, and some players showed
  no chapters, title or cover. The store only offers MP3, so the book is converted on your
  phone: a long one can take an hour, in the background. If you download a book again that
  you have as an MP3, delete the old file first, or you'll have both.
- Fixed: with MP3 per chapter, some players listed every chapter twice. Applies to new
  downloads.
- The QR scanner for connecting to a LibriSync Server no longer uses Google's scanning
  library. LibriSync now contains no Google tracking components, and the app is smaller.
- Cancelling a book that is being converted always stops it.
- The audio library LibriSync uses is now built in the open, from published source code.

## v0.0.38

- New: Audible marketplaces. Audible keeps a separate library for each country, so a title
  bought while your Amazon address was set to another country can be missing. Accounts →
  your Audible account → Check other marketplaces finds them; tick a store to sync it with
  the same sign-in. Its books download from the store they belong to.
- New: Sign In Again on an Audible account replaces its device registration if Audible
  stops accepting it, and keeps your library, downloads and marketplaces.
- New: Settings → Import Audible Plus Titles, to sync only the books you own.
- New: Settings → Daily Auto-Download Limit, so a large backlog doesn't run into Audible's
  download throttle.
- Audible Plus titles show how long they stay available, and titles you can't download
  any more (an expired Plus title, a pre-order) are marked Unavailable instead of failing.
  Plus titles can be removed from your Audible library from the book's menu.
- Books that left your Audible library are noticed after a complete sync.
- Downloads are sturdier: a dropped connection resumes instead of saving a damaged book,
  a stalled download times out, and the download folder and free space are checked before
  a download starts. A full phone stops the queue with one clear message.
- Background sync, token refresh and auto-download now cover every Audible account, not
  just the first, and tell you when an account needs to sign in again.
- A book Audible refuses is retried later instead of on every auto-download run, and
  Audible's download throttle is respected for auto-downloads.
- Downloaded books carry the book's own copyright line, a plain-text description and more
  tags. Very short chapters are merged when splitting into MP3s.
- Fixed: a quote or a slash in a title or author name gave wrong file or folder names.
- Sync reports hide your account name and email, so they're safe to share.

## v0.0.37

- New: Audiobooks.com. Sign in with your Audiobooks.com email and password to sync and
  download the audiobooks you own, with chapters. LibriSync keeps a session, not your
  password. Accounts that use Google, Apple or Amazon sign-in can't be added. Thanks to
  William Tanksley for the first version.
- New: downloaded books now say which store they came from and carry their ID in the
  file, so LibriSync can recognise them even after you rename or move them.
- Scan Download Folder now recognises books by those tags when the file names don't say
  which book it is, including books LibriSync downloaded before this update.
- New: Settings → Update Tags in Downloads adds the store and ID to M4B books you
  downloaded earlier. Only the tags change, never the audio.
- Fixed: books in a series were tagged "Book 1.0" instead of "Book 1".
- Fixed: books copied into Audiobookshelf could show a series named after their store ID.
- Connected to a LibriSync Server: Audiobooks.com books and accounts are labelled
  correctly instead of as Audible.

## v0.0.36

- New: connect the app to your own LibriSync Server, a self-hosted companion that syncs
  your stores and downloads in the background (see the GitHub page). Browse the
  server's library, get books onto the server, download them to your phone, or both in
  one step. Pair by scanning a QR code or with the server's API key. Optional — the app
  works exactly as before without a server.
- New: the app keeps track of your download folder. Books already in it (for example
  downloaded by another app) are recognised, and books whose files you deleted are
  noticed. Settings → Storage → Scan Download Folder shows what was found, with a
  details screen. Nothing is ever deleted by a scan.
- Fixed: choosing a download folder could fail with an error after the app had been in
  the background for a while.
- Audible Plus titles you no longer have access to now say so straight away, instead of
  failing later as a damaged download.
- Buttons are easier to read in both light and dark mode.
- Fewer notification updates while a finished book is copied into your folder.
- LibriSync can now be installed on devices without a portrait screen, such as some
  Chromebooks. Phones still stay in portrait.
- The app's code is now optimised and compacted for release, as Google Play requires.
- Native components are built with newer Android tools, for better compatibility with
  upcoming phones that use 16 KB memory pages.

## v0.0.35

- Fixed Chirp downloads failing with "track … has no audio URL". Chirp changed what
  it requires from apps, and every Chirp download stopped working.
- LibriSync can now adapt to changes like this without an app update: it checks once
  a day for updated store settings and uses them for Chirp, Libro.fm and Audible.
- If a store stops providing download links altogether, the error now says so,
  instead of blaming a single track.

## v0.0.34

- New Downloads screen (Settings → Downloads): every book downloading, with its stage,
  progress and speed, pause and cancel, plus what finished or failed in the past week
  and why.
- Tapping a download notification now opens the Downloads screen.
- Books no longer show as "Downloaded" before they've finished processing, and library
  rows no longer flip between "Downloaded" and the pause/cancel buttons.
- Download speed now shows correctly for books that download in parts (Chirp), instead
  of 0 KB/s.
- Download notifications stay in place instead of swapping positions as they update.
- If there isn't enough storage to finish a book, LibriSync now says so before starting,
  instead of failing later with a "corruption" error.
- Settings → Providers now has a switch for every store, including Libro.fm and Chirp.

## v0.0.33

- Chirp support — sign in with your Chirp email and password, then sync and download
  your library alongside Audible and Libro.fm. Chirp books are DRM-free.
- Chirp books download as one file with a chapter per track, or as MP3s split by
  chapter, following your Download Format setting.
- Chirp accounts that sign in with Google or another social login (no password) aren't
  supported yet.
- Tapping download now tells you what actually happened: started, queued behind
  another download, already in progress, or the reason the store refused it — instead
  of always saying "Download Started".
- The Accounts list shows which store each account belongs to, with an icon for each.
- Cancelling a book that downloads in parts now stops it, instead of moving on to the
  next part.
- A book that downloads in parts no longer shows as "Downloaded" before its last part
  has finished.
- Auto-download no longer asks Audible for books from other stores.
- A book owned by two accounts at the same store now shows under both.

## v0.0.32

- Audible downloads work again for accounts Audible started refusing around 21 October
  ("denied a content license", often only for Audible Plus / membership titles). Audible
  stopped accepting the way older app versions registered; new sign-ins now register
  the way the current Audible app does.
- **Sign out of your Audible account and sign in again** to apply the fix. Affected
  accounts show a warning on the Library and Accounts tabs, even if you dismissed the
  earlier one. Your library, settings and downloaded books are kept.
- When Audible temporarily refuses downloads for an account, LibriSync now actually
  pauses for an hour as intended. Before, retries and auto-download kept asking, which
  can make the refusal last longer.
- Download errors now say which check Audible refused the download on, and why the
  slower fallback download didn't work either, instead of a generic "throttling"
  message.

## v0.0.31

- Audible accounts signed in before v0.0.30 are now flagged. They still download, but
  through Audible's older route, where the files are much larger and slower to fetch.
  A notice on the Library tab and a warning icon on the account in the Accounts tab
  explain the fix: sign out of that account and sign in again.
- GitHub downloads now come as one APK per device type alongside the universal one.
  Most phones want `arm64-v8a`, about a third of the size, so it's far less likely to
  arrive incomplete and be rejected as "package appears to be invalid".
- Download validation now checks the whole book instead of a few spot samples, and is
  faster on long audiobooks. The Full / Quick / Off choice in Settings is replaced by a
  single "Validate Downloads" switch; if you had chosen Quick, validation stays on.

## v0.0.30

- Audible downloads are working normally again. The block Audible put on third-party
  apps on 3 September no longer affects LibriSync — books download through the standard
  path, and it keeps working after Audible retires the temporary fallback route.
- If your Audible downloads have been failing, sign out of your Audible account and sign
  in again — that is what applies the fix.

## v0.0.29

- Audible downloads work again. Audible began refusing download licences to every
  third-party app on 3 September; LibriSync now falls back to Audible's legacy download
  service, which is unaffected, and tells you plainly when it has done so.
- The fallback needs no setup and produces the same audio quality as before — the same
  file the licensed download would have given you.
- Fixed activation-byte retrieval, which had never worked. It is what makes the fallback
  possible.
- A download that is refused no longer reports a confusing file error.

## v0.0.28

- Download Format now applies to every store, not just Libro.fm. Choose one file per
  book, or a folder of MP3s split by chapter.
- Audible books can be saved as MP3s — LibriSync converts them on your device after
  the download, one file per chapter.
- Downloads show a "Converting" stage while MP3s are being written, and can be
  cancelled during it.
- Library sync is far harder to truncate: it fetches bigger pages, retries a page that
  fails instead of giving up on the rest of your library, and double-checks an empty
  response before deciding it has reached the end.
- A book Audible sends in an unexpected shape no longer takes its whole page with it —
  it is skipped and counted, and the rest of the page still syncs.
- Sync now tells you when it lost something, and "Copy Details" puts a page-by-page
  report on the clipboard. It is also available any time from Settings → Diagnostics.
- If the app hits an unrecoverable error it now shows a proper screen with a
  "Copy Crash Details" button instead of a blank one.
- When Audible temporarily throttles downloads, LibriSync now says so plainly instead
  of reporting a confusing file error, and stops asking for an hour rather than
  retrying into the same refusal.
- Fixed the download request itself, which did not match what Audible expects — the
  response it produced was missing the download link.
- Books with odd data from Audible (no purchase date, an unnamed author, a series with
  no id) no longer go missing from your library.
- Account details now load for regions where they previously showed a connection error.

## v0.0.27

- One Accounts tab for every store — Audible and Libro.fm accounts now live in a
  single list instead of behind a separate Providers screen.
- "Add Account" asks which store you want to connect.
- "Sync All Accounts" now syncs every store in one tap, not just one at a time.
- Browse LibriVox moved to a button in the top right of the Accounts screen.

## v0.0.26

- Libro.fm support — sign in and sync your owned library alongside Audible.
- Download Libro.fm books as one packaged M4B or as a folder of MP3 parts,
  your choice in Settings.
- Filter the library by source: Audible, LibriVox, or Libro.fm.
- Libro.fm gets the same multi-account handling as Audible — add several, sync each on its own.
- Each store's accounts are kept separate, so adding one no longer changes the other's screen.
- "Sync All Accounts" now only appears when a store actually has more than one.
- Library rows are less cluttered — the account name chip has been removed.
- Fixed a finished sync reporting a library total of zero.

## v0.0.25

- Auto-download new books after each library sync (optional, off by default, Wi-Fi only).
- Batch mode: select multiple books and download them all at once.
- "Stop All" — cancel every download, or every running process, in one tap.
- Cancel a download at any stage — downloading, decrypting, validating, or saving.
- Retry a failed download straight from its notification.
- Cancelling now cleans up partial files and never un-marks an already-downloaded book.

## v0.0.24

- Download multiple audiobooks at once, or switch to one-at-a-time in Settings.
- Live progress with speed and time-remaining for every stage — downloading,
  decrypting, and saving.
- Queued books are clearly shown and can be removed from the queue.
- Adjustable audio validation (Full / Quick / Off) for faster saves.
- Richer, more reliable download notifications with per-book pause and cancel.
- Various download stability fixes.

## v0.0.23

- Show progress, speed, and estimated time remaining for every download stage.
- Download several audiobooks at the same time.
- Fixed a stuck "Downloading…" notification that could linger after downloads finished.

## v0.0.22

- New library filters: genre, series, and type (audiobooks or podcasts), with multi-select.
- Tap a book for a detail card — narrators, series, length, release date, and full summary.
- "Sync All Accounts" for multi-account libraries, with account badges.
- Export your library to Goodreads / StoryGraph (CSV).
- Back up and restore your database from Settings.
- Security hardening and podcast/download reliability improvements.

## v0.0.21

- Added Demo Mode — explore the full app backed by free LibriVox books, no account needed.

## v0.0.20

- Fixed account registration for amazon.co.uk and other regional domains.

## v0.0.19

- Improved podcast episode handling, "download all", and download-queue reliability.

## v0.0.18

- Repaired Audible podcast downloads.
- Debug builds now install alongside the release app.

## v0.0.17

- More graceful handling of library sync errors.

## v0.0.16

- Require a download folder before downloading; added a "downloaded" sort.
- Automatically link audiobooks already on the device after a library sync.

## v0.0.15

- Unified LibriVox downloads with the main download pipeline.

## v0.0.14

- Added library export options (CSV, JSON, XLSX, TXT, PNG).

## v0.0.13

- Hardened Android library sync; added sort-by-length.

## v0.0.12

- Added LibriVox as a free public-domain audiobook source.

## v0.0.11

- Added an update check for GitHub releases.
- Hardened Android sync and download flows.

## v0.0.1 – v0.0.10

- Early testing and infrastructure releases: initial Audible sync, download and
  decrypt pipeline, FFmpeg-Kit integration, notifications, conversion retry, and
  the CI/release build system.
