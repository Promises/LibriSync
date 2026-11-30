# Connected mode — the app as a client of LibriSync Server

**Status: design, approved direction 2026-11-29.** The Android app can connect to a
LibriSync Server and become its client and remote: the server owns the store accounts,
licences, pacing and decryption; the phone browses the server's library, asks the server
to fetch books, and pulls finished books onto the phone.

## Decisions

| Question | Decision |
|---|---|
| On/off | Build-time flag `ENABLE_SERVER_MODE` → `extra.enableServerMode` in `app.config.js`. **On in every build (GitHub and Play) since 2026-11-30**; a build can leave it out with `ENABLE_SERVER_MODE=false`, which also drops the camera permission and cleartext HTTP from the manifest. |
| Phone's own store accounts | When connecting, the app **offers to move** each one: the user signs that store in again **on the server** (tokens are never copied off the phone), then the phone copy is **paused**. Paused accounts are kept, not synced, not used for downloads, and resume on disconnect. |
| Library source | **Live from the server** (`GET /api/v1/books`). Not mirrored into the phone DB. The phone only records what it has downloaded. |
| Auth | **Per-device token** obtained by **QR pairing**; manual URL + code entry as fallback; **or URL + the server's API key** as an alternative. With the API key the app exchanges it once for a device token (`POST /devices/pair` authenticated with `X-Api-Key`, no code) and **does not store the key**. Every phone ends up with its own revocable device token either way. |
| Transport | HTTPS (the owner's reverse proxy) is the normal path. Plain HTTP is allowed **only in flag-on builds** (cleartext enabled by a config plugin keyed to the flag). |

## Modes

- **Standalone** (today's app, the only mode when the flag is off).
- **Connected** to one server. Library, Accounts and the per-book actions talk to the
  server; Settings shows the server and Disconnect. LibriVox browsing, the Downloads screen
  and playback-folder settings work as before (LibriVox stays phone-side).

Disconnecting returns to standalone: paused phone accounts resume; books already on the
phone stay.

## Per-book state and actions (connected Library)

Every book shows two independent states:

| Server state | from `BookView.status`: downloaded · queued · downloading · wanted · excluded · failed · skipped · cooldown |
|---|---|
| **Phone state** | on phone · downloading to phone · waiting for server (wanted on phone) · not on phone |

Actions:

| Action | Does |
|---|---|
| **Get on server** | `POST /api/v1/books/{id}/download` (manual priority, server pacing applies) |
| **Download to phone** | only when the server has it: fetch the device plan, enqueue on the phone |
| **Server + phone** | queue on the server **and** add it to this device's wants; the phone pulls it automatically once the server has it |
| Remove from phone | delete the local file (server copy untouched) |

"Phone state" is derived on the phone: a completed local download task **with** an output
path whose file exists ⇒ on phone (the same rule `LibraryScreen` uses today), matched by
product id, regardless of whether it was downloaded in standalone or connected mode.

## Server additions (all under `/api/v1`, documented in `API.md`)

### Devices and pairing

```ts
type DeviceView = { id: string; name: string; platform: string; createdAt: string; lastSeen: string | null };
```

| Method | Path | Auth | Notes |
|---|---|---|---|
| POST | `/devices/pairing` | admin (session or API key) | → `{ code, expiresAt }`. One-time code, 10 min, 8 chars from an unambiguous alphabet. The **web UI** renders the QR from its own address: `librisync://pair?url=<origin + URL base>&code=<code>` (the UI knows the URL the user actually reaches the server on, e.g. through the reverse proxy); the external URL (Settings → General, or `LIBRISYNC_APPLICATION_URL`) is used if set. The panel shows the encoded address and warns when it is plain http on a public host or differs from the browser's. The server URL may carry a path (`https://host/librisync`); the app keeps it for every call, resolves relative part URLs under it, and sends the token only to URLs under it. |
| POST | `/devices/pair` | **anon** with a code, **or** the admin API key | `{ code, name, platform }` → `{ deviceId, token }`; or with header `X-Api-Key` and body `{ name, platform }` (no code). Code is single-use; rate-limited (failed API keys count too); token (256-bit) is returned once and stored only as a SHA-256 hash. A session cookie does not count as the API-key path. API-key pairing stops at 50 paired devices (`409 too_many_devices`). |
| GET | `/devices` | admin | `DeviceView[]` |
| DELETE | `/devices/{id}` | admin | revoke |
| GET | `/devices/me` | device | `DeviceView` (lets the app verify its token) |

Device auth: `Authorization: Bearer <token>`. Device tokens may use only what the app
uses (an allow-list, API.md "What a device token may do"): the library, covers, files and
device plans; getting books onto the server; their own wants; the store accounts and
their sign-in flows; providers, status, health, queue, history, wanted and events.
Settings, notifications, logs, tasks, device administration, the LibriVox shelf, queue
edits and skip/forget are `403`. CSRF rules don't apply (no cookies). `lastSeen` updates at most
once a minute.

### Files for the phone

| Method | Path | Notes |
|---|---|---|
| GET | `/books/{id}/files` | `{ format, files: { name, size }[] }` for a downloaded book (audio files only, in playback order), `404` if the server doesn't have it |
| GET | `/books/{id}/files/{name}` | streams one file; **Range** support (resumable phone downloads); only names in the book's recorded output folder; no path traversal |
| GET | `/books/{id}/archive.zip` | streams a stored (uncompressed) zip of the audio files + `cover.jpg`, for multi-file books (MP3 per chapter) |
| GET | `/books/{id}/device-plan` | a `rust_core::providers::DownloadPlan` the phone executes: one `Plain` part (single file) or one `Zip` part (multi-file), with **server-relative** URLs (`/api/v1/books/{id}/files/{name}`, `/api/v1/books/{id}/archive.zip`) and **no headers**. The phone resolves them under the server URL it paired with (URL base included) and adds its own `Authorization: Bearer` only to URLs under it, so a misconfigured external URL or proxy can't send the token elsewhere, and a LAN-paired phone fetches over the LAN. Plus `book` (`BookView`) so the phone can record metadata. `409 not_on_server` if the server doesn't have it yet. |

### Device wants ("server + phone")

| Method | Path | Notes |
|---|---|---|
| GET | `/devices/me/wants` | `{ bookId, addedAt, ready: boolean, serverStatus }[]` — `ready` once the server has the book |
| POST | `/devices/me/wants` | `{ bookId, queueOnServer: boolean }` — adds the want; with `queueOnServer` also enqueues at manual priority (same as `POST /books/{id}/download`) |
| DELETE | `/devices/me/wants/{bookId}` | the phone calls this after it has the book (or the user cancels) |

The web UI shows, per book, which devices want it (small "→ Pixel 6" chip), and a
**Devices** section under Settings with pairing (QR + code) and revoke.

## App side

### Build flag and transport
- `app.config.js`: `extra.enableServerMode` from `ENABLE_SERVER_MODE`, on unless it is
  `false` (GitHub and Play builds alike).
- A config plugin (`plugins/withServerModeCleartext.js`) adds
  `android:usesCleartextTraffic="true"` **only when the flag is on**, and the camera
  permission (QR pairing) follows the same flag.
- Deep link `librisync://pair?url=…&code=…` (scheme already exists) opens the pairing
  screen pre-filled; plus an in-app QR scanner (`expo-camera`) and manual entry.

### Connection state
- Server URL + device token in **SecureStore**; mode + server name/version in app settings.
- `src/services/server/` — typed client for the endpoints above (fetch with Bearer),
  connection context (`ServerContext`), and the move/pause logic for phone accounts.
- Paused phone accounts: every phone-side sync/auto-download path (TS `providerAccounts`,
  `LibrarySyncWorker`, `AutoDownloadWorker`) skips while connected.

### Downloads to the phone
- A Rust provider **`ProviderId::Librisync`** (`providers/librisync.rs`) whose credential
  blob is `{ server_url, device_token }`. Its `download_plan` calls
  `GET /books/{id}/device-plan`, upserts the book's metadata into the phone DB
  (`queries::insert_store_book`, so the Kotlin path builder has author/series/title for the
  file name), and returns the plan. `sync_library_page` returns an error (library is live).
  `login` exchanges a pairing code for a token. This reuses `enqueueProviderDownload` and
  the Kotlin engine **unchanged** (Plain/Zip shapes already supported).
- The phone's server "account" is stored like other provider accounts (`provider =
  'librisync'`) but is **never shown** in store account lists or the provider picker.
- **Wants worker:** a WorkManager job (Wi-Fi only by default, same constraint as
  auto-download) polls `/devices/me/wants`, enqueues ready books, and deletes each want
  once its local download completes. Also runs when the app comes to the foreground.

### Screens (connected mode)
- **Library** → `ServerLibraryScreen` (new; `LibraryScreen` stays the standalone screen):
  server paging/search/filters/sort, both states per book, the actions above,
  multi-select for "Get on server" / "Server + phone".
- **Accounts** → server accounts (`AccountView`): sync now, enable/back-fill toggles,
  remove, add account via the server's sign-in flows — Audible **device code** (open
  amazon.{tld}/code on the same phone), Libro.fm/Chirp email + password, Audible
  external-browser as fallback. Cooldown and licence usage visible.
- **Settings** → "LibriSync Server": connected server, device name, server status
  (queue length, next licence slot, health issues), Disconnect.
- **Connect flow** (Settings → Connect to LibriSync Server): scan QR / enter URL + code →
  pair → offer to move phone accounts (per account: "Sign in on server" or "Skip") → pause
  the moved ones → done.

## Download folder reconcile

Keeps "on phone" honest in both modes: the phone's record of downloaded books (a
completed task **with** an output path) is checked against the download folder, and
audio files already in the folder are adopted. Native: `reconcile/DownloadReconciler.kt`
(matching and policy, JVM-tested, in `reconcile/DownloadMatching.kt`); JS:
`src/services/reconcile.ts`.

- **Verify.** Each recorded download's output path is looked up in one tree walk
  (SAF `DocumentsContract` child queries with a projection), else queried directly (it
  may predate a folder change). For a multi-file book (MP3 per chapter, a store zip) the
  output path is its **first** file, and that is what is checked. Gone → **reported**.
  Only a **manual** scan (Settings → Storage → Scan Download Folder, or "Scan again")
  clears its download state, like "Mark as not downloaded", **without deleting anything**.
  Automatic runs never clear (`Options.clearMissing` is false for them): clearing a book
  makes auto-download fetch it again, so a user deleting listened books would otherwise
  set off a burst of Audible licence requests. A file on storage that can't be checked
  (lost permission, card removed) is left alone.
- **Discover.** Audio files no download points at are matched (title / author / series /
  product id in the path; indexed, fine for thousands of files and books) against
  **standalone:** the phone's library, or **connected:** the server's library (JS pages
  `GET /books` at 500 and passes `{id, title, subtitle, authors, series, seriesSequence,
  provider, …}`). A confident unique match is linked; in connected mode the server book is
  first recorded in the phone DB as the `librisync` provider does (`nativeRecordServerBook`,
  source = its store) and this device's want for it is removed. A file that could be two
  books (the same title in two stores), or a book found in two folders, is **reported,
  never guessed**. Files beside a linked book's file (its other chapters) aren't given to
  another book unless they match it strongly. Books being downloaded are skipped.
  **Books the user cleared** ("Mark as not downloaded", "Remove from phone") are recorded
  (`reconcile/UserClearedBooks.kt`) and skipped by automatic discovery; a manual scan may
  relink them (`Options.relinkUserCleared`), and a new download or a hand-picked file
  removes the record. Before applying anything the run re-reads the download tasks and
  skips books that started downloading or changed since its snapshot.
- **Safety.** Never deletes or moves files. An inaccessible folder (no persisted
  permission, missing, partly unlistable) aborts with nothing changed. If more than 25 %
  of recorded downloads (and ≥ 5) would be marked missing in one run, it aborts with
  `mass_missing` unless confirmed; missing books found again elsewhere in the folder are
  relinked, not counted. One run at a time (a native lock; the JS service also joins its
  own in-flight run).
- **Triggers.** Choosing a download folder (Settings); connecting to a server; the app
  coming to the foreground, at most every 6 h (native `last_run_at`); after an Audible
  library sync (JS and `LibrarySyncWorker`); a daily WorkManager job (battery not low;
  connected with the server unreachable → verify only); **Settings → Storage → Scan
  Download Folder**, which shows the summary and, on `mass_missing`, asks "N books no
  longer found — mark them as not downloaded?" and reruns confirmed. Automatic runs
  (including choosing a folder) only report. The Library patches the affected rows in
  place after a run that changed something; it doesn't reload or lose its scroll position.
- **Details.** Every run except a refused `busy` one (app or daily worker) overwrites
  `files/last-download-scan.json` (`reconcile/DownloadScanReport.kt`): when, mode
  (`standalone` / `server` / `verifyOnly`), folder, abort reason, counts, and lists of
  linked / missing / ambiguous (each candidate with its matcher score) / unmatched /
  duplicates / present / unverifiable (with reason), each capped at 2000 with a
  `truncated` flag. `last-download-scan-summary.json` holds the same without lists for
  the Settings row. Bridge: `getLastDownloadScan()` / `getLastDownloadScanSummary()`.
  **Duplicates** are report-only: a book whose recorded file plus confident matches (or
  confident matches alone — then it isn't linked) lie in more than one folder; files of
  one book in one folder are one copy, so two copies loose in the folder root aren't told
  apart. Shown by **Settings → Storage → Scan Download Folder → View details**
  (`DownloadScanScreen`), also reachable from the scan result alert's "Details".
- **No re-download over existing files.** "Download to phone" and the wants worker first
  record the book and look in the folder the naming pattern would use: the server's files
  by name **and size** (all of them for a multi-file book) → linked instead of
  downloaded. Anything less certain downloads as before.

Also: Android's `Directory.pickDirectoryAsync` can throw "Attempting to launch an
unregistered ActivityResultLauncher" after the activity was recreated under a surviving
JS runtime. `src/utils/pickDirectory.ts` then falls back to the module's
`pickDirectoryNative()` (`ACTION_OPEN_DOCUMENT_TREE` via `OnActivityResult`, persisted
read/write permission); cancelling either picker is not an error.

## Out of scope (first version)
Listening progress sync; multiple servers at once; iOS; server-side LibriVox; push
notifications (polling only); offline browsing of the server library.
