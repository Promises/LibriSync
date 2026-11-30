# LibriSync Server — HTTP API (v1)

The contract between `server/src` (backend) and `server/web` (UI). JSON in and out,
`camelCase` keys, timestamps are RFC 3339 UTC strings, ids are strings unless noted.

**URL base.** With `LIBRISYNC_URL_BASE` set (e.g. `/librisync`), every path below — the
web UI, `/api/v1/*`, the event stream and `/ping` — is served under it
(`/librisync/api/v1/books`, `/librisync/ping`), and anything outside it is `404`. The
paths in this document are relative to the base.

**Auth.** Every `/api/v1/*` route except those marked *anon* requires a session cookie
(`librisync_session`, set by `auth/login`), the API key (`X-Api-Key` header or `?apikey=`
query), or a paired device's token (`Authorization: Bearer <token>`, see
[Devices](#devices-connected-mode); device tokens can't do everything).
Unauthenticated → `401 {"error":"unauthorized"}`.
Cookie-authenticated requests other than GET/HEAD must come from the UI's own origin
(CSRF): `Sec-Fetch-Site` must be `same-origin` or `none`, or, without that header, `Origin`
must match `Host` (or `X-Forwarded-Host` from a trusted proxy); otherwise `403 {"error":"forbidden"}`. API-key
and device-token requests are exempt. A request body must be sent as `Content-Type: application/json`,
and may be at most 1 MiB (`413`, `invalid_input`).

**Failed credentials are limited** per client address (an IPv6 client counts as its /64),
separately for sign-in, API keys, device tokens, pairing codes and the setup code: after
5 failures within an hour each further attempt must wait 1 s, 2 s, 4 s … up to 60 s after
the previous failure, and 20 failures within the hour lock that address out of that kind
of credential for 15 minutes. While limited, a request is refused before its credential is
looked at → `429 rate_limited` with `Retry-After` (seconds), even if the credential is
right. A successful sign-in clears the address's sign-in failures. Sign-in is also limited
per user name: once a name has 10 failures within the hour from any mix of addresses, each
address that has itself failed for it may try it only once per 15 minutes; addresses with
no failures for the name are unaffected (so an attacker can't lock the admin out). Wrong
pairing codes are additionally capped at 100 per 10 minutes server-wide. The client address
is the TCP peer, or — only when the peer is in `LIBRISYNC_TRUSTED_PROXIES` — the
right-most `X-Forwarded-For` entry that isn't a trusted proxy (else `X-Real-IP`).

**Errors.** Any non-2xx carries `{"error": "<machine_code>", "message": "<human text>"}`,
plus `"field": "<dotted.path>"` on `400 invalid_input` when one field is at fault
(e.g. `"audible.dailyLicenceCap"`, `"currentPassword"`).
Machine codes include `unauthorized`, `locked_down` (403, see Lockdown), `device_revoked` (401: a bearer token of a device that was revoked — not counted towards the failure limit, unlike an unknown token), `forbidden`, `not_found`, `invalid_input`, `conflict`,
`setup_required`, `license_throttled`, `account_cooldown`, `provider_error`, `rate_limited`
(429, with `Retry-After`), `not_on_server`, `internal`.

**Pagination.** List endpoints that page take `page` (1-based, default 1) and `pageSize`
(default 50, max 500) and return `{"total": n, "page": p, "pageSize": s, "items": [...]}`.

---

## Health and system

| Method | Path | Notes |
|---|---|---|
| GET/HEAD | `/ping` | *anon*. `{"status":"OK"}` — Docker HEALTHCHECK (`librisync-server healthcheck` calls `<base>/ping`) |
| GET | `/api/v1/system/status` | `SystemStatus` |
| GET | `/api/v1/health` | `HealthItem[]` |
| GET | `/api/v1/system/tasks` | `ScheduledTask[]` |
| POST | `/api/v1/system/tasks/{name}/run` | run now → `204` |
| GET | `/api/v1/log?lines=500&level=info` | `{ "lines": LogLine[] }`, newest last; `level` = that level and above |
| GET | `/api/v1/events` | Server-Sent Events, see below |

```ts
type SystemStatus = {
  version: string; startTime: string; configDir: string; libraryDir: string;
  ffmpegVersion: string | null; isDocker: boolean; os: string;
  accounts: number; books: number; downloaded: number; queued: number;
  lockdown: boolean;   // LIBRISYNC_LOCKDOWN — see "Lockdown" below
};
type HealthItem = { source: string; type: 'ok' | 'notice' | 'warning' | 'error'; message: string };
// source: 'ffmpeg' | 'libraryDir' | 'disk' | 'downloads' (the queue is paused: "Downloads paused: …")
//         | 'account:<id>' | 'notifications' | 'database'
type ScheduledTask = {
  name: 'sync' | 'backfill' | 'clientProfiles' | 'housekeeping';
  displayName: string; intervalMinutes: number;
  lastRun: string | null; nextRun: string | null; running: boolean;
};
type LogLine = { time: string; level: 'trace'|'debug'|'info'|'warn'|'error'; target: string; message: string };
```

Health sources the backend reports: `ffmpeg` (missing/too old), `libraryDir` (missing /
not writable), `disk` (< 2 GB free), `account:<id>` (auth expired, cooldown active, last
sync failed), `notifications` (last delivery failed).

**SSE `/api/v1/events`** (cookie or `?apikey=`). Event names and `data` payloads:

- `queue` — `QueueItem` (on every state/progress change; progress at most 1/s per item)
- `queueRemoved` — `{ "id": string }`
- `history` — `HistoryItem`
- `account` — `AccountView` (sent on every change, including sync start/finish and each
  completed download, so counts and `syncing` stay live)
- `health` — `HealthItem[]`
- `task` — `ScheduledTask`
- `device` — `DeviceView` (a device paired)
- `deviceRemoved` — `{ "id": string }` (a device was revoked)
- `deviceWant` — `{ "deviceId": string, "bookId": string }`: a book a device wants has just
  been downloaded (the want is now `ready`)
- `wantChanged` — `{ "deviceId": string, "bookId": string }`: a want was added or removed

## Lockdown (demo / review instances)

With `LIBRISYNC_LOCKDOWN=true`, only a signed-in admin (web UI session) may change
anything. The API key and paired devices may still: read the library, books, covers,
accounts, queue, history, status and events; fetch book files and device plans; get a
book onto the server (`POST /books/{id}/download`, `POST /books/download`); manage the
device's own wants; pair (`POST /devices/pair` with the API key); and get a pairing QR image (`GET /devices/pairing/qr`, API key only). Everything else —
sign-ins and account changes, sync, the LibriVox shelf, settings, API-key regeneration,
notifications, tasks, queue edits, skip/forget, device administration, pairing codes, and
reading the logs or device list — is refused with
`403 {"error":"locked_down","message":"This server is in read-only demo mode: …"}`.

Also for the API key and devices under lockdown:
- `force: true` on `POST /books/{id}/download` or `POST /devices/me/wants` → `403 locked_down`
  ("Forcing past a cooldown is disabled on this demo server"); without `force` they work.
- `POST /books/download` takes at most 20 ids → `403 locked_down` above that.
- Other devices are hidden: `BookView.wantedBy` lists only the caller's own device (nothing
  for the API key), and the event stream leaves out `device`, `deviceRemoved`,
  `wantChanged` and `deviceWant` events about any other device.

(A paired device's own allow-list applies first, so it gets `403 forbidden` for what devices
may never do and `403 locked_down` for what only lockdown refuses.)

## Auth

| Method | Path | Body → Response |
|---|---|---|
| GET | `/api/v1/auth/state` | *anon* → `{ "setupRequired": bool, "authenticated": bool, "username": string\|null }`. `username` only for a signed-in session; `null` for the API key, a device token and anonymous callers |
| POST | `/api/v1/auth/setup` | *anon, only while setupRequired* `{username, password, setupCode}` → `204` + session cookie. `setupCode` is the one-time code the server prints to its log at start-up while no user exists (16 characters from the pairing alphabet, shown as `ABCD-EFGH-JKMN-PQRS`; case, dashes and spaces ignored; a new one on every start). Missing or wrong → `400 invalid_input` with `field: "setupCode"`; already set up → `409 conflict` |
| POST | `/api/v1/auth/login` | *anon* `{username, password}` → `204` + session cookie; `401` on bad credentials; `429 rate_limited` (see above) |
| POST | `/api/v1/auth/logout` | → `204`, clears cookie |
| POST | `/api/v1/auth/password` | `{currentPassword, newPassword}` → `204`; wrong current password → `400 invalid_input` with `field: "currentPassword"` |

Passwords: minimum 8 characters. A wrong `currentPassword` counts as a failed sign-in.

The session cookie is `librisync_session`, `HttpOnly`, `SameSite=Lax`, `Path=<URL base>` (or
`/`), and `Secure` when the request arrived over HTTPS (`X-Forwarded-Proto: https` from a
trusted proxy).

## Providers

`GET /api/v1/providers` → `ProviderInfo[]`

```ts
type ProviderId = 'audible' | 'librofm' | 'chirp' | 'librivox';
type ProviderInfo = {
  id: ProviderId; name: string;
  // 'none': no sign-in (LibriVox; add it with POST /login/librivox)
  loginMethods: ('deviceCode' | 'externalBrowser' | 'credentials' | 'none')[];
  locales: { code: string; name: string }[];   // Audible only; empty otherwise
  formats: ('m4b' | 'mp3')[];
};
```

## Accounts

```ts
type AccountView = {
  id: string;                  // Accounts.account_id
  provider: ProviderId;
  name: string;                // display name
  locale: string | null;       // Audible country code
  enabled: boolean;            // included in scheduled sync
  autoDownloadNew: boolean;
  backfill: boolean;
  syncing: boolean;            // a sync is running now
  lastSync: string | null; nextSync: string | null;
  lastSyncResult: { ok: boolean; added: number; updated: number; total: number; message: string | null } | null;
  bookCount: number; downloadedCount: number;
  cooldownUntil: string | null;    // Audible licence cooldown
  cooldownReason: string | null;
  licencesLast24h: number; dailyLicenceCap: number | null;   // null for DRM-free providers
  authStatus: 'ok' | 'expired' | 'unknown';
};
```

| Method | Path | Body → Response |
|---|---|---|
| GET | `/api/v1/accounts` | → `AccountView[]` |
| GET | `/api/v1/accounts/{id}` | → `AccountView` |
| PATCH | `/api/v1/accounts/{id}` | `{enabled?, autoDownloadNew?, backfill?}` → `AccountView` |
| DELETE | `/api/v1/accounts/{id}` | `?deregister=true` also deregisters the Audible device → `204`. Books stay on disk. |
| POST | `/api/v1/accounts/{id}/sync` | start a sync now → `202` |
| POST | `/api/v1/accounts/{id}/clear-cooldown` | → `AccountView` |

`{id}` is URL-encoded (Audible ids contain `:`).

### Sign-in flows

All login sessions live in memory for 15 minutes.

| Method | Path | Body → Response |
|---|---|---|
| POST | `/api/v1/login/audible/device-code` | `{locale}` → `DeviceCodeSession` |
| GET | `/api/v1/login/audible/device-code/{sessionId}` | → `DeviceCodeSession` (poll every 3–5 s) |
| DELETE | `/api/v1/login/audible/device-code/{sessionId}` | cancel → `204` |
| POST | `/api/v1/login/audible/external` | `{locale}` → `{ sessionId, url }` |
| POST | `/api/v1/login/audible/external/{sessionId}` | `{ responseUrl }` → `AccountView` |
| POST | `/api/v1/login/credentials` | `{provider: 'librofm'\|'chirp', email, password}` → `AccountView` |
| POST | `/api/v1/login/librivox` | no body → `AccountView` of the LibriVox shelf (id `librivox`, name "LibriVox"); creates it if missing, idempotent |

```ts
type DeviceCodeSession = {
  sessionId: string;
  status: 'pending' | 'registered' | 'expired' | 'error';
  publicCode: string;            // show big: "ABC12"
  verificationUrl: string;       // https://www.amazon.{tld}/code
  expiresAt: string;
  account: AccountView | null;   // when registered
  message: string | null;        // when error
};
```

A new account triggers an immediate first sync (its baseline). The LibriVox shelf is the
exception: it has no purchase library, so it starts with its baseline set and never syncs
anything (a sync of it succeeds with no changes and records no history).

**Re-authentication.** Signing in again to an account that already exists (same
`account_id`) replaces its credentials in place and keeps its settings, history and
download records; the response is the updated `AccountView`. That is how an account with
`authStatus: 'expired'` is repaired — the UI offers "Sign in again" with the same flow.

## Books

```ts
type BookStatus = 'downloaded' | 'queued' | 'downloading' | 'wanted' | 'excluded' | 'cooldown' | 'failed' | 'skipped';
// 'excluded': an Audible Plus catalogue title that would otherwise be 'wanted', while
// audible.includePlusCatalog is off. Never picked by back-fill or new-purchase downloads.
type BookView = {
  id: string;                 // Books.audible_product_id (asin / chirp_<id> / librivox_<id> / isbn)
  provider: ProviderId;
  accounts: string[];         // owning account ids
  title: string; subtitle: string | null;
  authors: string[]; narrators: string[];
  series: string | null; seriesSequence: string | null;
  coverUrl: string | null;
  lengthMinutes: number;
  releaseDate: string | null; purchaseDate: string | null; addedAt: string;
  status: BookStatus;
  plusCatalog: boolean;       // Audible Plus catalogue title (Books.is_ayce)
  outputPath: string | null;  // relative to libraryDir
  format: 'm4b' | 'mp3' | null;
  downloadedAt: string | null;
  lastError: string | null;
  backoffUntil: string | null;
  wantedBy: { deviceId: string; name: string }[];   // paired devices that want it (connected mode)
};
```

| Method | Path | Notes |
|---|---|---|
| GET | `/api/v1/books` | paged; filters `search`, `provider`, `account`, `status` (comma list); `sort` = `title`\|`author`\|`added`\|`purchased`\|`released` with `dir` = `asc`\|`desc` (default `added desc`) |
| GET | `/api/v1/books/{id}` | → `BookView` + `{ description: string, history: HistoryItem[] }` |
| POST | `/api/v1/books/{id}/download` | `{force?: boolean}` → `QueueItem` (manual priority). `409 account_cooldown` if the account is cooling down and not forced |
| POST | `/api/v1/books/download` | `{ids: string[]}` → `{ queued: number, skipped: { id, reason }[] }`, manual priority |

Manual items skip the Audible spacing and title backoff but **still count against and
wait for the daily licence cap** — otherwise a bulk "download selected" would walk straight
into the throttle. `force: true` (single book only) bypasses the cap and an account
cooldown. To fetch a whole backlog, enable back-fill.
| POST | `/api/v1/books/{id}/skip` | mark as not wanted (excluded from back-fill) → `BookView` |
| POST | `/api/v1/books/{id}/unskip` | → `BookView` |
| POST | `/api/v1/books/{id}/forget` | forget the download record (files untouched) → `BookView` |
| GET | `/api/v1/books/{id}/cover` | proxies + caches the cover image (so the UI works offline from the store CDN) |

`GET /api/v1/wanted` = `/books?status=wanted` with the same paging, plus
`{ "estimate": { "perDay": number, "daysRemaining": number | null } }` at top level for
the Audible back-fill. While `audible.includePlusCatalog` is off, Audible Plus titles are
`excluded`, so neither the list nor the estimate counts them.

A manual download (`POST /books/{id}/download`, `/books/download`) of an `excluded` Plus
title is allowed; automatic downloads never queue one.

## LibriVox shelf

LibriVox books are public domain and free, so there is no sign-in and no purchase library.
The `librivox` account is a shelf: books are put on it here (or seeded at start-up with
`LIBRISYNC_LIBRIVOX_SEED`, see the README) and are then ordinary library books
(`provider: 'librivox'`, id `librivox_<LibriVox id>`). Books on the shelf are `wanted`: they
download in the background while the account's `backfill` switch and the global back-fill
are on, unless skipped (`POST /books/{id}/skip`). At most **one** LibriVox download runs at
a time, whatever `downloads.concurrency` says (archive.org is volunteer-run); the others wait
with `waitingReason` "Waiting for the LibriVox download in progress (one at a time)". There
is no licence pacing; the ordinary retry policy applies.

```ts
type LibrivoxBookView = {
  id: string;               // the LibriVox id, "817"
  bookId: string;           // its library id, "librivox_817"
  title: string; authors: string[];
  readers: string[];        // every reader of any section
  description: string;      // plain text
  language: string;         // "English"
  lengthMinutes: number;
  sections: number;         // audio files (chapters); 0 = not recorded yet, can't be added
  coverUrl: string | null;  // archive.org item image
  librivoxUrl: string | null;
  inLibrary: boolean;       // already on the shelf
};
type LibrivoxRefResult = {
  ref: string;                                        // as sent
  status: 'added' | 'alreadyInLibrary' | 'failed';
  bookId: string | null; title: string | null;
  message: string | null;                             // why it failed
  queued: boolean;                                    // queued by this request (download: true)
};
```

| Method | Path | Body → Response |
|---|---|---|
| GET | `/api/v1/librivox/search?q=&limit=` | → `LibrivoxBookView[]`. `q` (required, ≤ 200 chars) matches the start of a title (a leading "The"/"A"/"An" is ignored, as LibriVox drops it), then an author's last name (the query's last word). `limit` 1–50, default 20. `502 provider_error` if LibriVox can't be reached. |
| POST | `/api/v1/librivox/books` | `{ refs: string[], download?: boolean }` → `{ added: BookView[], alreadyInLibrary: string[], failed: { ref, message }[], results: LibrivoxRefResult[] }`. Creates the shelf account if missing. At most 200 refs; each is handled on its own (one bad line fails alone). `download: true` queues each added or already-shelved book that isn't downloaded yet at `manual` priority. |
| POST | `/api/v1/librivox/books/{id}/remove` | `{id}` = `librivox_<id>`. Takes the book off the shelf: unlinks it from the account, cancels or drops its queue item and forgets its download record, so it leaves the library view. **Files on disk are untouched.** Adding it again restores it. → `204`, or `404` if it isn't a LibriVox book on the shelf. |

A **ref** is any of: a LibriVox id (`817`) or library id (`librivox_817`); a feed or API
link carrying the id (`https://librivox.org/rss/817`, `…/api/feed/audiobooks/?id=817`); a
book page (`https://librivox.org/the-time-machine-by-hg-wells/`, `http`/`www.`/trailing
slash optional), resolved by reading the feed link on the page, falling back to a title
search built from the slug; or an archive.org item
(`https://archive.org/details/time_machine_0805_librivox`), resolved through the item's
metadata (`call_number`). A resolved page or item is confirmed against the book's own
`url_librivox` / `url_iarchive` before it is used. A book LibriVox has no audio files for
yet fails with a message saying so. `alreadyInLibrary` and `failed[].ref` hold the refs as
sent; `results` has one entry per ref, in order.

## Devices (connected mode)

The LibriSync app can connect to this server as its client (design: `CONNECTED_MODE.md`).
Each phone pairs once and gets its own **device token**, sent as
`Authorization: Bearer <token>`.

```ts
type DeviceView = { id: string; name: string; platform: string; createdAt: string; lastSeen: string | null };
type PairingCode = { code: string; expiresAt: string; url: string | null };
type DeviceWant = { bookId: string; addedAt: string; ready: boolean; serverStatus: BookStatus | null };
type FilesView = { format: 'm4b' | 'mp3'; files: { name: string; size: number }[] };
type DevicePlanView = { plan: DownloadPlan; book: BookView };   // DownloadPlan: rust_core::providers, snake_case
```

| Method | Path | Auth | Notes |
|---|---|---|---|
| POST | `/api/v1/devices/pairing` | admin | → `PairingCode`. 8 characters from `ABCDEFGHJKMNPQRSTUVWXYZ23456789` (no 0/O, 1/I/L), valid 10 minutes, one use. `url` is the external URL (`LIBRISYNC_APPLICATION_URL`, else `general.externalUrl`) when set, else `null` (the UI then uses its own origin plus the URL base). The UI shows a QR code of `librisync://pair?url=<server url>&code=<code>` |
| GET | `/api/v1/devices/pairing/qr` | admin (session or API key — the API key also under lockdown; never a device) | An SVG QR code (`image/svg+xml`, `Cache-Control: no-store`) of `librisync://pair?url=<public address>&code=<fresh code>`. Each request issues a new single-use code (10 min). With `?apikey=` it works as a plain link: open it in a browser, scan it with the app. The public address is the external URL when set (`LIBRISYNC_APPLICATION_URL`, else `general.externalUrl`); otherwise `X-Forwarded-Proto` (http/https) and `X-Forwarded-Host` (+ `X-Forwarded-Port`) from a trusted proxy, else `http://` and the request's `Host`; followed by the URL base |
| POST | `/api/v1/devices/pair` | *anon* (the code is the credential) **or** the API key | `{ code, name, platform? }` → `{ deviceId, token }`; or with `X-Api-Key` / `?apikey=` and `{ name, platform? }` (no code). See below |
| GET | `/api/v1/devices` | admin | → `DeviceView[]` (revoked devices are not listed) |
| DELETE | `/api/v1/devices/{id}` | admin | revoke → `204`; its token stops working at once (`401`) and its wants are deleted. `404` if unknown or already revoked |
| GET | `/api/v1/devices/me` | device | → `DeviceView` (lets the app verify its token) |
| GET | `/api/v1/devices/me/wants` | device | → `DeviceWant[]`, oldest first |
| POST | `/api/v1/devices/me/wants` | device | `{ bookId, queueOnServer?: boolean, force?: boolean }` → `DeviceWant` |
| DELETE | `/api/v1/devices/me/wants/{bookId}` | device | → `204` (also when there was no such want) |

**Pairing** (`POST /devices/pair`):
- The code is compared case-insensitively, ignoring spaces and dashes (`abcd-efgh` =
  `ABCDEFGH`). An unknown, used or expired code → `401 unauthorized`; no code (and no API
  key) → `400 invalid_input` with `field: "code"`. `name` is required (≤ 100 characters,
  `field: "name"`); `platform` defaults to `"unknown"` (≤ 32). A bad body never spends the
  code.
- **API-key pairing:** with `X-Api-Key` or `?apikey=` the code is not needed; a wrong key →
  `401 unauthorized`. A session cookie does **not** count: a cookie-only request needs a
  code like an anonymous one. The app exchanges the key once and does not keep it. Refused
  with `409 too_many_devices` once 50 devices are paired (revoked ones don't count): revoke
  some, or pair with a code, which is not capped.
- **Rate limit:** wrong codes and wrong API keys count against the client address as
  described under *Failed credentials are limited* above (codes and keys separately, plus
  the server-wide cap on wrong codes) → `429 rate_limited` with `Retry-After` (seconds).
- The token is 256 random bits (64 hex characters), returned once; only its SHA-256 is
  stored. A paired device starts with `lastSeen: null`; it is updated at most once a
  minute while the token is used.

**What a device token may do** — an allow-list of what the app uses; everything else →
`403 forbidden`:
- read: `GET /books`, `/books/{id}`, `/books/{id}/cover`, `/books/{id}/files`,
  `/books/{id}/files/{name}`, `/books/{id}/archive.zip`, `/books/{id}/device-plan`, `/wanted`,
  `/accounts`, `/accounts/{id}`, `/providers`, `/system/status`, `/health`, `/queue`,
  `/history`, `/events`, `/devices/me`, `/devices/me/wants` (and `HEAD` of each);
- `POST /books/{id}/download`, `POST /books/download`; `POST /devices/me/wants`,
  `DELETE /devices/me/wants/{bookId}`;
- store accounts: `PATCH`/`DELETE /accounts/{id}`, `POST /accounts/{id}/sync`,
  `POST /accounts/{id}/clear-cooldown`, and the sign-in flows `POST /login/audible/device-code`
  (+ `GET`/`DELETE …/{session}`), `POST /login/audible/external` (+ `…/{session}`),
  `POST /login/credentials`.

Not for devices: settings (also reading them), the API key, the password, logout,
notifications, the log, tasks, device administration and pairing codes (`/devices`,
`/devices/pairing…`, `/devices/{id}`), the LibriVox shelf and `/login/librivox`, queue edits,
skip / unskip / forget. Bearer requests are not CSRF-checked (no cookies). Device-only
endpoints (`/devices/me…`, `/books/{id}/device-plan`) answer `403 forbidden` to the admin.
An unknown or revoked token → `401 unauthorized`, even if a valid session cookie comes with it.

**Wants** ("server + phone"): `ready` is true once the server has the book downloaded;
`serverStatus` is its `BookView.status`, or `null` if the book has left the server's library.
`POST` is idempotent (an existing want keeps its `addedAt`). With `queueOnServer` the book
is queued at manual priority exactly like `POST /books/{id}/download` (same `404`, `409
conflict`, `409 account_cooldown` unless `force`), and nothing is recorded when that is
refused; a book the server already has is not queued again. The want is `ready`
immediately in that case. `404` if the book isn't in the library.

### Files for the phone

| Method | Path | Notes |
|---|---|---|
| GET | `/api/v1/books/{id}/files` | → `FilesView`: the audio files of a downloaded book, in playback order (by name). `404` if the server has no download of it, or its folder is gone |
| GET/HEAD | `/api/v1/books/{id}/files/{name}` | one file of the book's folder (audio, or a sidecar such as `cover.jpg`) |
| GET/HEAD | `/api/v1/books/{id}/archive.zip` | a stored (uncompressed) ZIP of the audio files, in playback order, plus `cover.jpg` |
| GET | `/api/v1/books/{id}/device-plan` | device only → `DevicePlanView` |

Any authenticated caller may fetch files; the phone uses its device token.

- **Ranges.** Both downloads answer `Accept-Ranges: bytes`, `Content-Length`, a strong
  `ETag` and `Last-Modified`. One `Range: bytes=…` (`a-b`, `a-`, `-n`) → `206` with
  `Content-Range`; a start past the end → `416` with `Content-Range: bytes */<size>`;
  several ranges or another unit → the whole file (`200`). `If-Range` honours only the
  current strong ETag; any other value — a different ETag, or a date, even the current
  `Last-Modified` (one-second resolution is too coarse to resume on) → the whole file.
  `If-None-Match` → `304`. Never gzip-encoded.
- **Only the book's folder.** `{name}` must be a single file name inside the folder
  recorded for the book (no `/`, `\`, `..`, NUL or leading `.`); symlinks are followed only
  if they stay in that folder; a recorded folder outside the library serves nothing.
  Anything else → `404`.
- **The archive** is streamed, never held in memory, with its exact `Content-Length`. Every
  local header carries the CRC-32 and sizes (no data descriptors, so `java.util.zip.ZipInputStream`
  reads it); names are bare file names, UTF-8 flagged when not ASCII; ZIP64 records only when
  a size or offset passes 4 GiB. Its `ETag` changes when any file's name, size or time does.
- **Device plan.** One `plain` part (`url` = `/api/v1/books/{id}/files/{name}`, `filename` =
  the name) for a single-file book, one `zip` part (`url` = `/api/v1/books/{id}/archive.zip`)
  for several. The URLs are **server-relative** — relative to the server URL the phone
  paired with, URL base included (a phone paired with `https://host/librisync` fetches
  `https://host/librisync/api/v1/…`) — and the parts carry **no headers**: the phone adds
  its own `Authorization: Bearer` for URLs under its server URL and nowhere else. So the
  token never follows a misconfigured external URL or proxy header to another address, and
  a phone paired over the LAN fetches over the LAN. `embed_metadata`, `join_parts` and
  `licence_throttled` are false and `chapters` empty: the server's files are final. The JSON
  is serde's form of `rust_core::providers::DownloadPlan`:
  ```json
  { "plan": { "parts": [{ "kind": "plain", "url": "/api/v1/books/B0X/files/Title.m4b",
                          "headers": {}, "filename": "Title.m4b" }],
              "embed_metadata": false, "chapters": [], "join_parts": false, "licence_throttled": false },
    "book": { "id": "B0X", "status": "downloaded", … } }
  ```
  `404` if the book isn't in the library; `409 not_on_server` if the server hasn't downloaded
  it, or its files are missing on disk.

## Queue (Activity)

```ts
type QueueState = 'queued' | 'waiting' | 'planning' | 'running' | 'completed' | 'failed' | 'cancelled';
type QueueItem = {
  id: string; bookId: string; accountId: string; provider: ProviderId;
  title: string; authors: string[];
  priority: 'manual' | 'new' | 'backfill';
  state: QueueState;
  waitingReason: string | null;   // "Licence budget: next slot 14:20", "Account cooldown until …"
  notBefore: string | null;
  stage: 'downloading' | 'decrypting' | 'extracting' | 'joining' | 'validating' | 'encoding' | 'finalizing' | null;
  part: number | null; parts: number | null;
  bytesDone: number | null; bytesTotal: number | null; bytesPerSec: number | null;
  progress: number | null;        // 0..1 overall estimate
  attempts: number;
  error: string | null;
  createdAt: string; startedAt: string | null; finishedAt: string | null;
};
```

| Method | Path | Notes |
|---|---|---|
| GET | `/api/v1/queue` | active items (not completed/cancelled), ordered as the worker would take them |
| DELETE | `/api/v1/queue/{id}` | cancel (running items stop; partial files kept for a retry) → `204` |
| POST | `/api/v1/queue/{id}/retry` | failed/cancelled → queued → `QueueItem` |
| POST | `/api/v1/queue/{id}/move` | `{priority}` → `QueueItem` |

## History

```ts
type HistoryEvent = 'bookAdded' | 'grab' | 'download' | 'downloadFailed' | 'licenceDenied'
  | 'licenceThrottled' | 'syncCompleted' | 'syncFailed' | 'accountAdded' | 'accountRemoved' | 'authExpired';
type HistoryItem = {
  id: number; time: string; event: HistoryEvent;
  accountId: string | null; bookId: string | null; title: string | null;
  message: string; data: Record<string, unknown> | null;
};
```

`GET /api/v1/history` — paged, filters `event` (comma list), `account`, `book`. Newest first.

## Settings

`GET /api/v1/settings` → `Settings`; `PUT /api/v1/settings` with the full object →
`Settings` (validated; `400 invalid_input` names the field).

```ts
type Settings = {
  general: {
    instanceName: string; apiKey: string /* read-only */; logLevel: 'debug'|'info'|'warn';
    // The address phones and links use to reach this server ("https://example.com/librisync"):
    // absolute http(s), no credentials, query or fragment; a trailing slash is trimmed; null
    // = work it out per request. Used for device-plan file URLs, the pairing `url` and the
    // webhook `applicationUrl`. Missing from older settings = null.
    externalUrl: string | null;
    // Read-only: LIBRISYNC_APPLICATION_URL is set. It then overrides externalUrl, which reads
    // back as the environment's value; a PUT keeps the stored value.
    externalUrlFromEnv: boolean;
  };
  media: {
    libraryDir: string;                 // read-only (env)
    folderTemplate: string;             // "{author}/{series}/{seriesSequence} - {title}"
    noSeriesFolderTemplate: string;     // "{author}/{title}"
    format: 'm4b' | 'mp3';
    writeSidecars: boolean;
  };
  sync: { intervalHours: number /* 1..168 */; autoDownloadNew: boolean };
  backfill: {
    enabled: boolean;
    order: 'newest_first' | 'oldest_first';
    windowStart: string | null; windowEnd: string | null;   // "HH:MM" local, both or neither
  };
  audible: {
    dailyLicenceCap: number;            // 1..200
    spacingMinMinutes: number; spacingMaxMinutes: number;
    throttleCooldownHours: number;      // base, doubles; default 24
    includePlusCatalog: boolean;        // default false; see BookStatus 'excluded'
  };
  downloads: { concurrency: number /* 1..4 */ };
};
```

`POST /api/v1/settings/api-key/regenerate` → `{ apiKey }`.

## Notifications (Connect)

```ts
type NotificationKind = 'webhook' | 'apprise' | 'audiobookshelf';
type Notification = {
  id: number; kind: NotificationKind; name: string; enabled: boolean;
  events: NotificationEvent[] | null;   // null for audiobookshelf (fires on 'download')
  config: WebhookConfig | AppriseConfig | AbsConfig;
  lastResult: { ok: boolean; time: string; message: string | null } | null;
};
type NotificationEvent = HistoryEvent | 'health' | 'healthRestored';   // 'test' is sent only by the test endpoint
type WebhookConfig = { url: string; method: 'POST' | 'PUT'; headers: { key: string; value: string }[]; username?: string; password?: string };
type AppriseConfig = { serverUrl: string; configKey?: string; statelessUrls?: string; tags?: string };
type AbsConfig = { url: string; apiKey: string; libraryId: string; pathPrefix?: string };
```

| Method | Path | Notes |
|---|---|---|
| GET | `/api/v1/notifications` | → `Notification[]` (secrets returned masked as `"********"`: webhook `url`, `password` and secret headers; Apprise `configKey` and `statelessUrls`; Audiobookshelf `apiKey`. Sending the mask back keeps the stored value while the address's scheme, host and port are unchanged; otherwise `400 invalid_input` with the secret's `field`) |
| POST | `/api/v1/notifications` | create → `Notification` |
| PUT | `/api/v1/notifications/{id}` | → `Notification` |
| DELETE | `/api/v1/notifications/{id}` | → `204` |
| POST | `/api/v1/notifications/test` | body = a `Notification` (unsaved allowed) → `{ ok, message }` |
| POST | `/api/v1/notifications/abs/libraries` | `{url, apiKey, id?}` → `{ id, name, folders: string[] }[]`. With `id` of a saved Audiobookshelf connection, a masked `apiKey` (`"********"`) means "use the stored key" (only for the same server as the stored `url`) |

Webhook payload (`applicationUrl` = the external URL, or `""`): `{ eventType, instanceName, applicationUrl, time, account?: {id, provider, name}, book?: {id, title, authors, series, seriesSequence, outputPath}, message }`.
