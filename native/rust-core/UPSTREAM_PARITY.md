# Upstream parity ledger

Every upstream commit since our port's baseline, triaged against this repo (rust-core, the
Android Kotlin engine, the TS app) and, where noted, the server's `pipeline`.

| | Baseline (ported from) | Triaged through |
|---|---|---|
| Libation (`references/Libation`) | `2c882e8` v12.5.4, 2025-09-30 | **`449fcc0a`** v14.3.0-rc.3 (+version bump), 2026-12-04 |
| AudibleApi (`references/AudibleApi`) | `7789bd4`, 2025-08-20 | **`33be801`** v14.1.4, 2026-12-04 |

Triaged 2026-12-11 at `92f7543`; status re-verified 2026-12-11 at `931f95d`, and again
2026-12-11 at **`c88f112`** after an independent audit and the three commits that fixed
what it found (every disputed row and every row those commits touch re-checked against the
code; see *Independent audit*). **Triaged is not the same as at parity**: the
MISSING/PARTIAL rows are open work (see *Remaining*). **The app and rust-core are not the
running server**: the server's committed `main` still pins rust-core `1b27c56`; rows that
say "server: pending pin bump" are done here and on the server's uncommitted branch
`feat/core-parity-14x`, not in any released server.

Next time: `git -C references/Libation log --no-merges 449fcc0a..origin/master` (and the
same from `33be801` in AudibleApi) is the new range. Triage only that.

**Later change** — The registration entries below describe the December 11 audit.
The core now supports [iPhone and Android registration](../../AUDIBLE_DEVICE_REGISTRATION.md)
for both browser and device-code sign-in.

## Status meanings

- **N/A** — doesn't apply to our architecture: desktop UI, .NET/EF/Serilog plumbing,
  installers, upgrader, docs site, CI, CLI-only, Lucene search, token-at-rest encryption of
  desktop files, parallel process queue, the desktop's PDF menus and CLI PDF verbs,
  Widevine (deferred).
- **HAVE** — we do the equivalent (evidence cited).
- **MISSING** / **PARTIAL** — applies to us; open port work.
- **DIVERGED** — deliberately different. The big ones: iPhone 4.60 registration instead of
  upstream's Android default; fixed naming presets (app) and a `{token}` template (server)
  instead of Libation's naming-template language; our own `LIBRISYNC_*` identity tags;
  server-side Audiobookshelf hand-off instead of ABS upload; sequential Android downloads;
  the bundled SQLite 3.44 (no sqlx bump); PDF supplements in rust-core's pipeline and the
  server only, not the Android app (owner decision 2026-12-18).
- **SUPERSEDED** — replaced later in the range; judged by what's in the target commit.

## Totals

| Batch | Commits | N/A | HAVE | MISSING | PARTIAL | DIVERGED | SUPERSEDED |
|---|---|---|---|---|---|---|---|
| AudibleUtilities | 82 | 55 | 23 | 0 | 1 | 3 | 0 |
| AudibleApi | 81 | 64 | 10 | 0 | 0 | 6 | 1 |
| AaxDecrypter / FileLiberator | 71 | 35 | 18 | 0 | 1 | 17 | 0 |
| DtoImporter / DataLayer / ApplicationServices | 64 | 51 | 10 | 0 | 1 | 2 | 0 |
| FileManager / LibationFileManager | 125 | 98 | 9 | 0 | 0 | 17 | 1 |
| AppScaffolding / LibationCli / repo infra | 171 | 168 | 2 | 0 | 0 | 1 | 0 |
| Desktop UI / tests / docs paths only | 366 | 351 | 9 | 0 | 0 | 4 | 2 |
| **Total** | **960** | **822** | **81** | **0** | **3** | **50** | **4** |

At `92f7543` the totals were 840 / 20 / 24 / 30 / 42 / 4; at `931f95d` 835 / 75 / 1 / 2 /
43 / 4. Counted mechanically from the per-commit tables against the batch lists; every sha
in the range appears exactly once. HAVE means app + rust-core; for the server see the
header note.

Eight rows changed status at `c88f112`, all from the audit and its fixes: 8f56046a
(N/A→HAVE, season import), e9e56182 (N/A→HAVE) and ad590326 (DIVERGED→HAVE, disk-full
queue halt), 742e58d2 (N/A→HAVE, masked ids), 178b7ee1 (PARTIAL→HAVE, copyright),
4bd7796f (MISSING→HAVE, asset-unavailable classification), 7dfdc068 (DIVERGED→PARTIAL,
`AUDIBLE_ACR`/`AUDIBLE_LOCALE` in the pipeline only), a6d637c7 (N/A→PARTIAL, server ABS URL
on the branch). About 50 more kept their status with new evidence (server caveats, the PDF
reason, current lines).

Batches were assigned by the first matching directory in the order above, so each commit
appears exactly once. The "UI only" batch was still read for behaviour (process-queue logic,
tests that document core fixes).

Nine N/A rows became DIVERGED on 2026-12-18 when PDF supplements were ported to rust-core's
pipeline and the server only (owner decision; the Android app stays without): 54485c08,
537f53d8, e97c6825, a922cfdf, 8fd3b918, cd8f3df9, 870b596d (FileLiberator / CLI),
fa30c104 (DataLayer), a60299ef (UI). Each row says what the core and server do.

Five N/A rows changed on re-check, all because of later owner decisions, not triage errors:
6ca78b04 (case-insensitive ids), 336a01db, d926b8b9, 9c51b695 (multi-marketplace) are now
HAVE, and 4a138bb4 (SQLite CVE bump) is DIVERGED.

## Independent audit (2026-12-11)

An independent, read-only audit ([`.claude/upstream-audit.md`](../../.claude/upstream-audit.md),
a local file, git-ignored and not in the repo) re-triaged the same range (Libation
`2c882e8..449fcc0a`, AudibleApi `7789bd4..33be801`, 960 non-merge commits) from scratch at
`931f95d` and the server's `main` (`a7e8858`, pinning rust-core `1b27c56`). It bucketed
every commit by the directories it touches, had six parallel auditors give each sha a
verdict with file:line evidence against Android Kotlin, rust-core, the pipeline and the
server's `src/`, read each bucket's whole-range diff to catch behaviour that came in
through merges, and re-read the code behind every Medium-or-higher finding; the ledger
was read only after its findings were settled. Nothing was run live. It reported **27
findings** (9 Medium, 4 Low–Medium, 14 Low; none Critical/High at app HEAD, finding 1 High
for server users) and disputed 20-odd ledger rows. `b2af6a2` (rust-core), `ff7c527`
(Android) and `c88f112` (app) fixed them; the server's share is on its uncommitted branch.

| # | Finding (severity) | Status now |
|---|---|---|
| 1 | Server lags the core on nearly every ported fix; no absent marking or absent filter in sync/back-fill; `BookMeta.copyright` missing (Medium; High for server users) | **Server branch** `feat/core-parity-14x`, uncommitted: `scan_stores` + `begin_paged_sync`/`mark_absent_after_paged_sync` (`src/sync.rs:331-421`), absent and not-downloadable filters (`src/backfill.rs:34-36`, `src/sync.rs:625-626`), `copyright` (`src/books.rs:465`), migration-13 re-point (`src/db.rs`, `repoint_merged_accounts`), Marketplaces API. Core fixes reach it only at the pin bump. **Open until merged and released** |
| 2 | Podcast season nodes imported as downloadable episodes (Medium) | Fixed `b2af6a2` |
| 3 | Android: a throttle rescued by the AAX fallback is invisible (Medium) | Fixed `b2af6a2` (JNI carries `throttled_fallback`) + `ff7c527` (auto-download-only cooldown, one sign-in-again hint, cooldowns per Amazon customer). Activation bytes still not cached per account: **open** (Low) |
| 4 | Android: full disk not caught before the licence, and doesn't stop the queue (Medium) | Fixed `ff7c527` |
| 5 | Copyright invented and overriding the file's own (Medium) | Fixed `b2af6a2` (pipeline) + `ff7c527` (Android) |
| 6 | Server: signing in again doesn't clear denials or the cooldown (Medium) | **Server branch** (`forget_licence_refusals`, `src/accounts.rs:455`, `src/login.rs:164`) |
| 7 | `deregister_device` calls an endpoint no reference client uses (Medium) | Fixed `b2af6a2` (`POST /auth/deregister`, `deregister_all_existing_accounts: false`, `api/auth.rs:2641-2684`); **unverified live**; reaches the server at the pin bump |
| 8 | Background workers serve only the first Audible account (Medium) | Fixed `ff7c527` |
| 9 | Sable / `acr:null`: primary error lost, no deferral, no explanation (Medium-Low) | Fixed `b2af6a2` + `ff7c527`. Server: the branch's `classify` (`src/executor.rs:63-70`) maps `license_asset_unavailable` to `Other`, so no title backoff there: **open** |
| 10 | Strict catalogue parsing drops episodes and blames Audible (Low–Medium) | Fixed `b2af6a2` |
| 11 | PDF supplements never downloaded (Low–Medium) | Ported 2026-12-18 to rust-core's pipeline + the server branch (opt-in; licence `pdf_url` carried on `DownloadPlan.supplement`, `%PDF` check, PDF back-fill). Android app: not wired by owner decision. **Unverified live** |
| 12 | Re-registering loses extra marketplaces; UI contradicts itself (Low–Medium) | Fixed `c88f112` (in-place Sign In Again; banner and licence text agree) |
| 13 | No re-registration state for a 401 that survives a refresh (Low–Medium) | Fixed `ff7c527` (three runs in a row, by `http_status`) + `b2af6a2` (`http_status` in JNI envelopes) |
| 14 | Short 206 costs a backoff; missing total accepted (Low) | Fixed `b2af6a2` (missing total still accepted when no size is known anywhere, i.e. non-Audible stores) |
| 15 | Android cover file unchecked (Low) | Fixed `ff7c527` |
| 16 | Sentinel episode numbers can wrap; no `sequence` fallback (Low) | Fixed `b2af6a2` |
| 17 | Single-line / escaped PEM fails (Low) | Fixed `b2af6a2` |
| 18 | Locale fail-closed incomplete (Low) | Fixed `b2af6a2` |
| 19 | AAX fallback only on a 200 "Denied" (Low) | Fixed `b2af6a2` |
| 20 | No `AUDIBLE_ACR` / `AUDIBLE_LOCALE` tags; MP3 lacks subtitle/language (Low) | Pipeline fixed `b2af6a2`; Android's Kotlin Audible path: **open** (closes with the `enqueueProviderBook` move) |
| 21 | Supplement state drifts from f0d34409 (Low) | Fixed `b2af6a2` |
| 22 | Full-sync `mark_absent_books` over-counts (Low) | Fixed `b2af6a2` |
| 23 | Server ABS URL handling (Low) | **Server branch** (`normalize_abs_url`, `src/notify.rs:667`) |
| 24 | Account ids and emails in logs and reports (Low) | Fixed `b2af6a2` (core logs) + `c88f112` (app sync report); **server branch** (`src/logging.rs:219`) |
| 25 | Podcast file names have no length cap (Low) | Fixed `b2af6a2` |
| 26 | Language / locale handling (Low) | Fixed `b2af6a2` (`Books.locale` is the store, language normalised, episode update keeps picture/date) |
| 27 | Dead code with known-bad behaviour (Low) | Fixed: `file/scanner.rs`, `api/signin_cookies.rs`, `download/stream.rs` deleted (`b2af6a2`); `tasks/DownloadWorker.kt`, `prepareSignIn` deleted (`ff7c527`) |

The audit's advice not to port AudibleApi's `getAllCodecsAsync` change from 9b89092 (at
`33be801` it throws or never returns the codecs, so upstream's own AAX workaround is dead
code) stands: our `aax_workaround_url` is unchanged.

## Port list

### Done in this round

`20cd5a6` and `1e1740f` are the ledger commit's (`92f7543`) parents, made the same minute,
but the ledger's evidence described the code *before* them; they are counted here.

- **Android download engine** (`20cd5a6`): both engines share
  `pipeline::download::fetch_resumable`. A `200` to a ranged resume restarts from zero
  (44cae690); a short download fails and keeps its partial (a606a552, 8cc9da4f);
  reconnect with backoff on stream errors, early EOF and short `206`s, with stall and
  connect timeouts (e165d300, 0debb98d, 5503a9d7, 4cd78478); pause/cancel is never reported
  as completion; DRM-free files are size-checked/validated before saving; the SAF folder is
  checked before any network work (1839eebb).
- **Auth and accounts** (`1e1740f`, `20b876e`, `4b310a3`, `8ebb3d3`): `refresh_tokens`
  implemented and single-flight per device (a17c263); activation bytes from
  `www.audible.com` with status and length in the short-blob error (09af399, 99f00d3); no
  empty token sent (da6f39f); `LibrarySyncWorker` stops on `auth_expired` and notifies
  "<account> needs to sign in again" (3cdaa09a, 712568b1, 0f4cfac3); sign-in clears the
  throttle cooldown (fb8b53cf); incognito sign-in WebView (04827f81); case-insensitive
  account ids, migration 13 merging duplicates (6ca78b04, 958a31a3).
- **Licences and errors** (`1e1740f`, `4b310a3`): HTML error pages reported by `<title>`
  (2c2ae2c8, 3df222d); licence POST re-sent only when it provably never left (3c99a914,
  deliberately narrower); per-title refusal backoff in auto-download (824ff10d, 854cb280);
  disk quota counts as disk full (b9490966); Plus refusals explained (b694e319).
- **Metadata and tags** (`1e1740f`, `4b310a3`): descriptions flattened from HTML at import
  (bc72aad3, 272241be); `product_details` + `Books.copyright` (178b7ee1; the file's own
  line wins, both engines since `b2af6a2`/`ff7c527`); version-matched content metadata and
  its chapters in the plan (0fa5c4eb, 6d315bb; core plan only, not Android); chapters under
  3 s merged before the MP3 split, both engines (068f3731).
- **After the independent audit** (`b2af6a2`, `ff7c527`, `c88f112`): see the findings
  table under *Independent audit*.
- **Library sync and data** (`1e1740f`, `20b876e`, `8ebb3d3`): paged-sync absent marking by
  sync generation, only after a complete sync (94cf665b, 240454ef), plus the absent rule for
  future releases and Plus titles without an active plan; `IncludedUntil` as
  `BookAccounts.included_until` (fa8f7617, b07e61e6, ba988209, fcd79c55, 07e51f21); import
  hygiene (09e610fe, 67b476ea, a01fece2); orphaned episodes listed (4e6bba54); category
  renames (b8616a6d); `pdf_url` kept when omitted (f0d34409); one transaction per page;
  `Total-Count` read and reported.
- **Optional features, all chosen** (`20b876e`, `4b310a3`, `8ebb3d3`, `1dee710`, `ec89d17`,
  `931f95d`): Android daily auto-download cap (818510d1, 59066b71, ac19e9e8; 492d2e9a
  DIVERGED: books aren't parked at the limit); Import Audible Plus Titles setting
  (368e6952); Remove Plus title from the Audible library with confirmation (1514de54,
  c95dccd2); multi-marketplace accounts with licences from the book's store (72927943,
  5b2c620b, 5268e0c3, 05e55be, 336a01db, d926b8b9, 9c51b695).
- **Decided DIVERGED:** SQLite/sqlx bump (4a138bb4); naming-template language (e477c298 and
  the template rows); iPhone 4.60 registration (b8679eb, f4dee947, 97c94c1, dcb57e8, 70cc032).

### Remaining

- **Android version-matched chapters and provenance tags** (0fa5c4eb, 7dfdc068): Android's
  Audible download builds its own AaxcPart in Kotlin (`DownloadOrchestrator.enqueueBook`),
  so it never fetches the licensed version's content metadata (keeps the file's embedded
  chapters) and writes no `AUDIBLE_ACR` / `AUDIBLE_LOCALE`. Both close when Audible moves
  onto `enqueueProviderBook` and the core plan.
- **PDF supplements, live check** (audit #11): ported to the pipeline and the server
  (rows above, DIVERGED: no Android). Not yet seen against a real Audible title: that the
  granted licence's `pdf_url` is fetchable without headers and starts with `%PDF`, how long
  it stays valid after a long decrypt, and that Audiobookshelf shows it with the book.
- **The running server has none of this round** (audit #1): see *Known follow-ups* for the
  pin-bump steps. Rows marked "server: pending pin bump" stay open for server users until
  that release.
- **Server: `license_asset_unavailable` isn't backed off** (4bd7796f, 824ff10d): the
  branch's `classify` (`librisync-server/src/executor.rs:63-70`) maps it to `Other`, so an
  `acr:null` title is retried at the ordinary pace. Map it to a title backoff (6 h → 7 d)
  before the pin bump lands.
- **Server ABS URL normalisation** (a6d637c7): on the branch only.

### Known follow-ups not from upstream

- **Server pin bump** (branch `feat/core-parity-14x` in
  `~/Documents/projects/librisync-server`, all uncommitted). The branch already has the
  struct fields (`BookMeta.copyright`), the migration-13 re-point of `server.db`
  (`repoint_merged_accounts`, `src/db.rs`), the multi-store sync loop bracketed by
  `begin_paged_sync` / `mark_absent_after_paged_sync`, the absent and not-downloadable
  filters in back-fill and new-book download, clearing refusals on re-registration,
  the Marketplaces API and UI, masked log ids and ABS URL normalisation. Steps:
  1. Commit and push this repo's core (`c88f112` or later) to `main`.
  2. In the server, set the `rust-core` `rev` in `Cargo.toml` to that commit and **delete
     the temporary `[patch."https://github.com/Promises/LibriSync"]` path override**.
  3. `cargo update -p rust-core`, `cargo test`, web build; fix `classify` (above).
  4. Commit the branch, PR, merge, tag `vX.Y.Z` there (never here).
  5. Upgrade the deployments (back up `config/*.db` first: migrations 10–15 and the
     case-merge run on first start).
- **iOS:** `ios_bridge.rs` has no mirrors for any of the new functions (`ensureValidToken`,
  `beginPagedSync`, `markAbsentAfterSync`, `removeFromAudibleLibrary`,
  `probeMarketplaces`, `setAccountMarketplaces`, `throttled_fallback`, …).
- **Live verification still needed:** `POST /auth/deregister` (audit #7; no caller in the
  app, the server's remove/re-login paths use it); whether Audible sends `Total-Count`;
  cross-store requests (library, licence) from the iPhone registration; the Remove-Plus
  `DELETE`; and on a device: Sign In Again, the storage pre-flight and disk-full queue halt,
  the rescued-throttle cooldown and hint, the three-runs 401 notice, multi-account worker
  rotation, the cover checks and the copyright choice.
- **Activation bytes are not cached per account** (audit #3, Low): every AAX fallback
  fetches them again. Bounded now that a rescued throttle stops auto-download.
- **Android Audible downloads** still build their own `AaxcPart` in Kotlin instead of going
  through `AnyProvider`'s plan, which is why the Android gaps under *Remaining* exist.

### Deferred: Widevine (decided 2026-12-11 — not now, revisit later)
Audible's third DRM scheme (DASH + Google Widevine), alongside AAX and AAXC. Upstream uses
it for Dolby Atmos/spatial and higher-quality encodings (xHE-AAC, "scan for higher quality"),
and for the few titles Audible offers *only* as Widevine. We request only `Adrm`/`Mpeg` with
`spatial: false` (`api/license.rs`), so we always get AAXC/AAX; `crypto/widevine.rs` is a stub.
Every Widevine commit in the range is marked N/A on that basis.

What it would take: a user-supplied CDM (private key + client id extracted from an Android
device; Google revokes leaked ones), an Android device registration (upstream: "the iPhone
profile cannot use Widevine" — ours is iPhone), and a port of
`AudibleUtilities/Widevine/` (Cdm, Device, LicenseProtocol, MpegDash). It is also a heavier
kind of DRM removal than AAXC, so it's a Play-policy / Amazon-ToS decision before an
engineering one.

The cheap first step is done (`b2af6a2`/`ff7c527`, 4bd7796f): Widevine-only and other
`acr: null` titles are `license_asset_unavailable`, explained in the app and backed off
6 h → 7 d by auto-download (server: not yet, see *Remaining*).

### G. Found while checking (pre-existing, not from an upstream commit in range)
- FIXED (1e1740f): `prune_removed_episodes` (`api/library.rs:1375`) used to delete `Books`
  rows, downloaded ones included, when the catalogue's episode list omitted them. It now
  deletes only 0-length fake "season" rows with no download task and not marked
  downloaded; other stale episodes are marked absent for the account, and nothing is
  marked when more than half would be.
- FIXED (20b876e): the `Total-Count` response header is read (`api/library.rs:912-920`) and
  reported as the library total; pagination still ends only on a confirmed empty page.
  Whether Audible actually sends it is unverified (page 1 of a sync notes it either way).
- FIXED (1e1740f): real curly quotes U+201C/U+201D (`file/paths.rs:474-478`).
- FIXED (1e1740f): replacement works on a `Vec<char>` (`file/paths.rs:439-449`), so
  non-ASCII titles index correctly and in one pass.
- FIXED (1e1740f): `/` inside a value ("AC/DC") becomes `∕`; only the template's own `/`
  separates folders (`file/paths.rs:121-127`).
- MOSTLY FIXED: the local, git-ignored CLAUDE.md now says the client sends
  `x-amz-access-token`, but its "Library sync" section still says "we never read headers"
  and "consequences of having no total so far", which 20b876e made stale.
- FIXED (`b2af6a2`, `ff7c527`): the pre-existing gaps the independent audit found outside
  any upstream commit: `deregister_device` used an endpoint no reference client uses (#7),
  background workers served only the primary Audible account (#8), language/locale
  handling (#26), and dead code carrying already-fixed upstream bugs (#27). The
  `client.rs` comment that called `A10KISP2GWF0E4` our registration type is corrected
  (`api/client.rs:226`).

## Per-commit ledger

Evidence paths are relative to `native/rust-core/src/` unless they start with `src/` (TS)
or `modules/`; inside a "server" / "branch" clause, `src/…` is the librisync-server repo. Kotlin files live under
`modules/expo-rust-bridge/android/src/main/java/expo/modules/rustbridge/`.


### AudibleUtilities (Libation)

| sha | date | subject | status | evidence / what to port |
|---|---|---|---|---|
| f98adef9 | 2025-11-03 | Update Dependencies | N/A | NuGet version bumps only |
| 7507044b | 2025-11-04 | Improve detection and logging of download capabilities | N/A | Checks Widevine support before use, plus Serilog logging. Our Widevine is a stub (`crypto/widevine.rs`, 210 lines, no CDM path) |
| 0fa5c4eb | 2025-11-04 | Request metadata for the audiobook version being downloaded (#1261) | PARTIAL | Core HAVE (1e1740f): the plan asks for the licensed version's metadata (`providers/audible.rs:76`; `ContentVersion`, `api/content.rs:286`) and uses its chapters only when `content_reference` matches (`providers/audible.rs:216-217`). Android MISSING: its Audible path builds its own AaxcPart in Kotlin and keeps the file's embedded chapters (see *Remaining*). server: pending pin bump (branch feat/core-parity-14x) |
| e8c911e6 | 2025-11-16 | Improve management and validation of Libation settings | N/A | Desktop settings/LibationFiles plumbing |
| fde78f41 | 2025-11-20 | Update to .NET 10 | N/A | Framework/solution bump |
| dfbc5ec9 | 2025-11-21 | Use the new `field` keyword where appropriate. | N/A | C# refactor, no behaviour change |
| 04827f81 | 2025-11-23 | Tweak in-app web browser login | HAVE | Private session ported (8ebb3d3): the sign-in `<WebView>` is `incognito` (`src/screens/LoginScreen.tsx:258`). The pre-seeded sign-in cookies stay DIVERGED (Android frc; we register as iPhone) |
| c34b1e75 | 2025-12-01 | Update dependencies | N/A | Version bump |
| 368e6952 | 2025-12-02 | Allow users to shoose whether Libation imports Audible Plus titles. | HAVE | 20b876e/4b310a3/8ebb3d3: `import_plus_titles` sync option, default on (`api/library.rs:848-905`); Settings → Import Audible Plus Titles; `LibrarySyncWorker.kt:118,285` and `runPagedSync` pass it |
| 0303db15 | 2025-12-06 | update audibleapi | N/A | AudibleApi version bump (AudibleApi changes are triaged in their own batch) |
| e850465e | 2025-12-29 | Add more null safety | N/A | Nullable annotations, no behaviour change |
| 09e610fe | 2025-12-31 | Sanitize contributor names (#1518) | HAVE | 1e1740f: null entries and blank-named people are dropped before import (`api/library.rs:91`, `:343-347`). App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) |
| 804bac5c | 2026-01-07 | Add LibraryBook.IsAudiblePlus property | HAVE | `Books.is_ayce` written on create and update (`api/library.rs:2406`, `:2442`) and per account (`BookAccounts.is_ayce`, migration 14, `:2296-2299`) |
| 6f7cd4d5 | 2026-01-08 | Fix narrators with null ASINs not importing (#1545 ) | HAVE | `Person.asin` is `Option` (`api/library.rs:695`), and contributors are keyed by name |
| 79e2bca8 | 2026-01-12 | Update dependencies | N/A | Version bump |
| c1298e9f | 2026-01-13 | Update dependencies | N/A | Version bump |
| 3ef0bce9 | 2026-01-19 | No reason to restrict CDM type to Android or Level to L3 | N/A | Widevine CDM file parsing; we have no CDM (`crypto/widevine.rs` stub) |
| d6769235 | 2026-02-05 | Enable project-wide nullable reference types | N/A | Refactor, no behaviour change (checked the ApiExtended/Account diff with `-w`) |
| 3ab1edc0 | 2026-02-05 | Code Cleanup | N/A | Refactor, no behaviour change |
| a218ed5e | 2026-02-28 | update AudibleApi | N/A | Version bump |
| ad2101ab | 2026-03-30 | fix bug with importing mkb79 auth with website_cookies: null vs empty | N/A | Importing audible-cli auth files is a desktop/CLI feature we don't offer (sign-in is the WebView or device code) |
| a5912efa | 2026-04-15 | upgrade nuget | N/A | Version bump |
| 6d326eba | 2026-04-18 | #1732 add CLI auth options ... | N/A | CLI-only: mkb79 import and external-browser login |
| df531de2 | 2026-05-04 | Update Avalonia to v12 | N/A | Desktop UI framework |
| 505c6142 | 2026-05-04 | Code Cleanup | N/A | Refactor |
| 0cc2ef77 | 2026-05-05 | Default Scan library to on for new accounts ... | HAVE | `library_scan` defaults to true (`storage/migrations.rs:686`, `api/auth.rs:465`). The CLI and GUI parts are N/A |
| 2c2ae2c8 | 2026-06-02 | #1845 - improve error message for common VPN blocking errors | HAVE | 1e1740f: an HTML body (VPN, proxy, captcha) is reported by its `<title>` with VPN/proxy guidance instead of a parse error (`api/client.rs:1551` `html_title`; test `:1888`) |
| 1ad458fe | 2026-06-10 | CSPRNG-safe | N/A | Random numbers in the Widevine CDM, which we don't have. Our device serial already uses `rand::thread_rng` (a CSPRNG), `api/auth.rs:983` |
| 4345971e | 2026-06-10 | escape string to avoid accidental json injection | N/A | JSONPath into the desktop AccountsSettings.json; our accounts are SQLite rows |
| 3cdaa09a | 2026-07-07 | Pause auto-scan on auth failure instead of spamming login dialogs | HAVE | 4b310a3: `LibrarySyncWorker.kt:94-137` stops on `auth_expired` instead of retrying, and notifies once per sign-in (`workers/AccountSignIn.kt:97-109`); TS `runPagedSync` stops at once (`modules/expo-rust-bridge/index.ts:1925`) |
| a9e6f754 | 2026-07-25 | update dependencies | N/A | Version bump |
| bb18e9ad | 2026-07-25 | Add TokenStorageMethod preference and AudibleApi token-storage wiring | N/A | Desktop token-at-rest encryption |
| 20150cc4 | 2026-07-25 | update dependencies | N/A | Version bump |
| 79b6521a | 2026-08-01 | surfaced encrypted-token decrypt failure for Docker and CLI | N/A | Token-at-rest encryption, Docker/CLI |
| 5f4a75aa | 2026-08-01 | Detect identity decrypt failures by exception type | N/A | Token-at-rest encryption |
| 785ec7bf | 2026-08-01 | Resolve portable master key from file or env before OS store | N/A | Token-at-rest encryption |
| 7d9882c5 | 2026-08-01 | Add LibationCli export-master-key for portable encryption keys | N/A | Token encryption, CLI |
| 2b4cde62 | 2026-08-01 | Document portable master-key export for Docker and CLI | N/A | Docs plus an encryption message |
| 712568b1 | 2026-08-02 | Surface real CLI/Docker auth failures and fix login-external locales | HAVE | Same fix as 3cdaa09a: the worker acts on `auth_expired` (with the account id) instead of swallowing it. The login-external locale part is CLI-only |
| 134f895c | 2026-08-03 | Add last-resort portable master key when OS secret store is unavailable | N/A | Token-at-rest encryption |
| fcefc27a | 2026-08-03 | Warn loudly when auto-creating a last-resort portable master key | N/A | Token-at-rest encryption |
| e0d49b57 | 2026-08-05 | Encrypt-fail plaintext fallback | N/A | Token-at-rest encryption, docs |
| 065118cf | 2026-08-07 | Fail fast on invalid Settings.json enums and broken Serilog structure ... | N/A | Desktop settings and Serilog |
| a01fece2 | 2026-08-10 | bugfix #1925: stop library scans from silently dropping titles | HAVE | b2af6a2: catalogue parsing lenient (`[blank title]` placeholder `api/content.rs:734-736`, lenient `runtime_length_min` `:767`); unreadable episodes reported with their ASIN (`api/library.rs:1838-1872`), omitted ASINs still re-requested one by one; all in `SyncStats`, not `eprintln!` |
| 8f56046a | 2026-08-10 | test: cover episode-to-series linking and the drop it performs | HAVE | b2af6a2 (was N/A; audit #2): only `child` + `episode` relationships are imported (`episode_children`, `api/library.rs:905-915`); `import_episode` refuses a season (`:2259`); season rows older versions stored are deleted by the page import (`:1750-1753`, `delete_imported_season_rows` `:940`) |
| 4e6bba54 | 2026-08-10 | bugfix #1925: show orphaned episodes as standalone rows | HAVE | 1e1740f: an episode whose parent isn't in Books is listed as a top-level row (`storage/queries.rs:681-684`) |
| 90856b29 | 2026-08-12 | Add single-instance guard and make SQLite WAL/SHM cleanup data-safe | N/A | Desktop single instance and WAL deletion. The account-id case fix is in 6ca78b04 |
| 6ca78b04 | 2026-08-12 | Use Dinah.Core EqualsInsensitive for account id comparison | HAVE | Ported by owner decision (20b876e; was N/A): account lookups compare `COLLATE NOCASE` (`storage/accounts.rs:31`, `:170`, `:393`, `:529`), saves keep the stored spelling, migration 13 merges existing case-duplicates per provider. Matters for email-keyed stores (Libro.fm) |
| 0f4cfac3 | 2026-08-16 | Name the account and the real cause when auto-scan pauses for a login | HAVE | `workers/AccountSignIn.kt:97-109` names the account and the cause: "needs to sign in again" (expired) vs "needs to sign in" (no credentials) |
| 9afcb098 | 2026-08-16 | Keep account addresses out of the auto-scan pause log line | N/A | Masking in desktop log files; our ids are Amazon user ids, not emails |
| 337cb316 | 2026-08-17 | Adopt Dinah.Core 10.2.2.1 and AudibleApi 11.0.0.1 | N/A | .NET SecretString adoption, version bump |
| 625c0f23 | 2026-08-17 | Keep the account out of the failure that reports it | N/A | Serilog exception-destructuring leak, .NET-specific; the masking itself is 742e58d2's row |
| 742e58d2 | 2026-08-17 | Mask the account on the paths that do not go through an exception | HAVE | b2af6a2/c88f112 (was N/A; audit #24): account ids masked in core logs (`text.rs:79` `mask_account_id`) and in the app's sync report (`src/services/diagnostics.ts:56`, same scheme plus a short tag). App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) (branch: `src/logging.rs:219` `mask_id`) |
| 9ea66dda | 2026-08-17 | Point at AudibleApi 11.0.2.1 | N/A | Version bump |
| e6e8ba73 | 2026-08-17 | Upgrade to Dinah.Core 10.2.4.1 and AudibleApi 11.0.3.1 | N/A | Version bump |
| fc973d4f | 2026-08-18 | Keep MaskedLogEntry out of AccountsSettings.json | N/A | Desktop settings-file serialization |
| 71e8d8ee | 2026-08-19 | Adopt Dinah.Core 10.2.5.1 and AudibleApi 11.0.4.1 | N/A | Version bump |
| 178b7ee1 | 2026-08-26 | feat(metadata): carry the publisher's copyright line from the API to the tag | HAVE | Was PARTIAL. Core (b2af6a2): the source file's own `cprt` wins, the store line (`Books.copyright`, `product_details` `api/library.rs:220`) only fills a gap, normalised, never synthesised (`pipeline/args.rs:101-107`). Android (ff7c527): same rule in `CopyrightTag.choose` (`CopyrightTag.kt:17`, used at `DownloadOrchestrator.kt:2011`); no more `"2024"`. App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) (branch fills `BookMeta.copyright`, `src/books.rs:465`) |
| bc72aad3 | 2026-08-26 | refactor(metadata): flatten Audible's HTML at the API boundary, not on read | HAVE | 1e1740f: `text::html_to_plain_text` (`text.rs:32`) at import (`api/library.rs:553-560`, used at `:2372` and `:2496`; store books `storage/queries.rs:1846`), so both engines and the UI get plain text. Existing rows are rewritten by the next sync |
| 0c0b72cd | 2026-08-26 | Update AudibleApi to 11.0.5.1 and Dinah.Core.WindowsDesktop to 10.2.6.1 | N/A | Version bump |
| 72927943 | 2026-08-26 | Let one account scan more than one marketplace | HAVE | 1dee710/ec89d17/931f95d: `Accounts.additional_marketplaces` (migration 15); a sync scans the home store plus ticked stores as one unit (`providers/mod.rs:270` `scan_stores`, `MarketplaceScan.kt`); background workers serve every Audible account, rotating the start (ff7c527, `workers/AccountRotation.kt:20`; `LibrarySyncWorker.kt:111`, `TokenRefreshWorker.kt:65`, `tasks/AutoDownloadWorker.kt:210`). App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) (branch: `src/sync.rs:331`, Marketplaces API) |
| 5b2c620b | 2026-08-26 | Add the marketplaces dialog to the accounts grid | HAVE | 931f95d: `src/components/MarketplacesCard.tsx` (probe on request, tick list, warning) in the Audible account details (`AudibleAccountDetails.tsx:190`). The mkb79 part is N/A |
| 5268e0c3 | 2026-08-26 | Drop the registered marketplace from the extras on the way out too | HAVE | `canonical_extras` (`storage/accounts.rs:463`) keeps canonical country codes and drops the home store on every write |
| 7538491f | 2026-08-26 | update dependencies | N/A | Version bump |
| 19a86748 | 2026-08-30 | Update dependencies | N/A | Version bump |
| 09be09bd | 2026-08-30 | Cull dead code. Simplify | N/A | Refactor (HtmlText switches from HtmlAgilityPack to regex, same output). It is covered by the bc72aad3 port |
| 74a028ac | 2026-09-02 | Show a dialog when Audible throttles a download license. | HAVE | `license_throttled` (`error.rs:489`) gets a user message and a 1-hour cooldown (`DownloadOrchestrator.kt:49`, `:1391`); a throttle the AAX fallback rescued now posts one sign-in-again notice (ff7c527, `DownloadOrchestrator.kt:1418`, `AccountSignIn.notifyRegistrationThrottled`) |
| 67b476ea | 2026-09-03 | Do not use Audible's sentinel episode numbers as podcast series order. | HAVE | 1e1740f + b2af6a2: `usable_episode_number` (`api/library.rs:567`) nulls sentinels, no `as i32` wrap (`api/content.rs:122` `i32::try_from`), falls back to the relationship's `sequence` (`api/library.rs:586`, `plausible_integer` `:602`). App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) |
| f4dee947 | 2026-09-04 | Add an experimental device-registration setting ... | DIVERGED | We register as iPhone with no switch (CLAUDE.md "Known Audible inconsistency"; verified earlier: iPhone 4.60, 40-char serial) |
| 70909a40 | 2026-09-05 | Update Dependencies | N/A | Version bump plus desktop UI |
| aa829df2 | 2026-09-08 | log accounts changes | N/A | Serilog lines on account add/remove |
| d1477a76 | 2026-09-12 | Remove PrivateAssets, PublicAssets from protobuf ref | N/A | csproj |
| 74836114 | 2026-10-26 | Improve import/export from/to mkb79/Audible | N/A | audible-cli file import/export, not offered |
| 12307cdb | 2026-10-26 | Increment Version | N/A | Version bump |
| 3e40e0f2 | 2026-11-12 | feat: first-class account re-registration lifecycle with automatic throttling recovery | DIVERGED | No switch to Android + Widevine on a throttle: the iPhone 4.60 profile and the cooldown are deliberate. The rest of the lifecycle is ported: in-place Sign In Again keeps the account row, library, downloads and extra marketplaces (c88f112, `src/screens/AccountsScreen.tsx:231-232`, `src/services/providers/audible.ts:281`); a throttle rescued by the AAX fallback sets an auto-download-only cooldown and one sign-in-again hint (ff7c527, `DownloadOrchestrator.kt:1186`, `:1418`, `LicenceThrottleKey.kt:52`); legacy registrations flagged (`src/services/providers/audible.ts:58`) |
| 4a70c41f | 2026-11-12 | feat(auth): upgrade AudibleApi to 14.1.3 and support Bearer tokens with graceful legacy fallback | DIVERGED | We send the access token (`x-amz-access-token`, `api/client.rs:1193`) and sign only the 2 endpoints that need it, by design (CLAUDE.md "Audible auth"). Legacy accounts detected (`src/services/providers/audible.ts:58`). A 401 that survives a refresh three background runs in a row posts the sign-in notice (ff7c527, `workers/SignInRejection.kt:67`, `LibrarySyncWorker.kt:210`) |
| b88d7998 | 2026-11-15 | fix(auth): re-check disk state in InteractiveLoginGate and sync tokens | N/A | Concurrency of desktop interactive-login dialogs over a shared settings file |
| e5236c71 | 2026-11-16 | fix(auth): sync IdentityTokens before clearing RequiresReRegistration | N/A | Same desktop login-gate state sync |
| 3eb22065 | 2026-11-16 | refactor(auth): use AudibleApiStorage.GetAccountsSettingsPersister by default ... | N/A | Refactor |
| fb8b53cf | 2026-11-18 | fix: clear LicenseDenied deferrals on account re-registration ... | HAVE | 8ebb3d3: an Audible sign-in clears the account's cooldown and its titles' denials (`src/services/providers/audible.ts:287` → `DownloadOrchestrator.kt:118`); cooldowns keyed per Amazon customer (ff7c527, `LicenceThrottleKey.kt:41`). App HAVE; server: pending pin bump (branch feat/core-parity-14x) (branch: `forget_licence_refusals`, `src/accounts.rs:455`, called from `src/login.rs:164`) |
| f61c1ecd | 2026-11-18 | test: cover manual re-registration and throttled device recovery deferral clearing | N/A | Tests plus an internal hook for fb8b53cf |
| 614342a9 | 2026-12-04 | Update dependencies | N/A | Version bump |

### AudibleApi

| sha | date | subject | status | evidence / what to port |
|---|---|---|---|---|
| b8679eb | 2025-10-23 | Update Android device details | DIVERGED | Android OAuth params, map-md cookie, 20-byte serial. We register as iPhone app 4.60 on the iOS login surface (`api/auth.rs:1214-1220` `amzn_audible_ios_*`, `:1636-1668`). Serial size later changed by dcb57e8 |
| 6d315bb | 2025-11-04 | Add support to specify file versions for content metadata | HAVE | 1e1740f: `get_content_metadata_for(asin, Some(ContentVersion))` sends `acr`/`drm_type`/`file_version` (`api/content.rs:286`). Its use (chapters) is tracked on 0fa5c4eb. Core HAVE; server: pending pin bump (branch feat/core-parity-14x) |
| 7166e40 | 2025-11-04 | Update DevOps | N/A | CI/nuspec |
| 55f0056 | 2025-11-04 | incr ver | N/A | version bump |
| 27eaf12 | 2025-11-20 | Update to .NET 10 | N/A | framework bump |
| ffb65a4 | 2025-11-20 | incr ver: 10.0.0.1 | N/A | version bump |
| aa19d9e | 2025-11-22 | Make OAuth return_to domain always www.audible.tld. | DIVERGED | At master this applies only to the Android surface (RegistrationOptions.cs:50). The iOS surface keeps `www.amazon.tld/ap/maplanding` (RegistrationOptions.cs:42), which ours matches (`api/auth.rs:1208`) |
| 90f776a | 2025-11-23 | Add initial sign-in cookies | N/A | By design: WebView sign-in sets no frc/map-md cookies. The unused port (`api/signin_cookies.rs`, `nativeSignInCookies`, `prepareSignIn`) was deleted in b2af6a2/ff7c527 |
| 361a14f | 2025-11-23 | * Incr ver * dotnet sln migrate | N/A | sln→slnx |
| ed49f69 | 2025-11-30 | Add better http request error loggging | N/A | .NET exception-to-JSON logging |
| 99f00d3 | 2025-11-30 | Improve error logging in GetActivationBytesAsync | HAVE | 1e1740f: the short-blob error carries the HTTP status and length (`api/auth.rs:2558-2562`). `player_manuf` stays `Audible,iPhone` (`:2546`), matching our iPhone registration (that part DIVERGED) |
| 0cf06df | 2025-11-30 | incr ver | N/A | version bump |
| 09af399 | 2025-12-05 | Fix GetActivationBytesAsync incorrectly localized | HAVE | 1e1740f: activation bytes always from `https://www.audible.com` (`api/auth.rs:2467`, `:2553`) |
| b7e6a6d | 2025-12-05 | incr ver | N/A | version bump |
| 9b89092 | 2026-02-03 | Enable project-wide nullable | N/A | Nullable annotations and file-scoped namespaces only |
| 8f2f01d | 2026-02-03 | Create ModuleInitializer.cs | N/A | tests |
| 2caf188 | 2026-02-04 | Tweak nullables for compatibility with Libation | N/A | Nullable annotations |
| 9b2643d | 2026-02-05 | incr ver | N/A | version bump |
| 707f320 | 2026-02-28 | Address Libation NREs | N/A | C# NRE in a concurrent page iterator. Our sync is a sequential page loop |
| 01760f5 | 2026-04-15 | #66 - fix languages | N/A | `Locale.Language` is used only for the wishlist `locale=` and the Android sign-in cookie `DeviceLanguage`. We have neither, and our `Locale` has no language field (auth.rs:343-365) |
| b4c3244 | 2026-04-15 | incr ver | N/A | version bump |
| 3c97d1e | 2026-05-13 | add verbose logging to debug a ticket | N/A | Serilog verbose logging |
| 3df222d | 2026-06-02 | Better handling of rare non-json/html responses | HAVE | 1e1740f: HTML bodies reported by `<title>` (`api/client.rs:1599` `html_title`); 2xx error bodies treated as failures as RestMessageValidator does, except licence denials. App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) |
| 73af6a9 | 2026-07-24 | use NuGet trusted publishing instead of API key | N/A | CI |
| 034d144 | 2026-07-25 | Add characterization tests for legacy plaintext Identity serialization | N/A | tests |
| 016846c | 2026-07-25 | Add encrypted Identity token persistence with legacy and hybrid support | N/A | Desktop token-at-rest encryption |
| 3ead474 | 2026-07-25 | Add all-or-nothing Identity token storage conversion with safe file replace | N/A | Desktop token-at-rest encryption |
| d1b3d5d | 2026-07-25 | incr ver | N/A | version bump |
| 0eec9f2 | 2026-07-25 | Use System.Threading.Lock | N/A | .NET |
| 898996a | 2026-07-25 | Allow null Identity JSON | N/A | Desktop identity file |
| 34a738b | 2026-08-01 | Redact identity token ToString output | N/A | .NET ToString redaction. Note: our Account, Identity and AccessToken `#[derive(Debug)]` without redaction (auth.rs:164,216,274), but no call site logs them |
| 1dbd719 | 2026-08-01 | Throw typed exceptions for identity token encrypt/decrypt failures | N/A | Desktop token-at-rest encryption |
| 2af7bcd | 2026-08-01 | incr ver | N/A | version bump |
| 1f3e1f8 | 2026-08-02 | Resolve locales by country code; fail closed on unknown values | HAVE | `Locale::canonical_code` matches case-insensitively (`api/auth.rs:897`); b2af6a2 (audit #18): `amazon_domain` and the auth URL's marketplace id derive from it and return an error on an unknown code instead of falling back to the US (`api/auth.rs:943`, `:981`) |
| 808a0ea | 2026-08-05 | On identity encrypt failure, fall back to plaintext save | N/A | Desktop token-at-rest encryption |
| 9bae728 | 2026-08-05 | Keep Encrypted conversion fail-closed when Protect is unavailable | N/A | Desktop token-at-rest encryption |
| 50ac4cf | 2026-08-05 | update dependencies | N/A | deps |
| bd2f3ea | 2026-08-06 | Preserve access-token refresh failure when EnsureState recovery fails | SUPERSEDED | by a17c263 (deregister/register recovery removed) |
| efc2f12 | 2026-08-06 | Retrigger CI / NuGet publish for 10.3.5.1 | N/A | empty commit |
| 9a5aa5f | 2026-08-07 | Retrigger CI / NuGet publish for 10.3.5.1 again | N/A | empty commit |
| 27eb48b | 2026-08-17 | Update Dinah.Core to 10.2.2.1 | N/A | deps |
| f0bd51b | 2026-08-17 | Redact the token types through SecretString | N/A | .NET log redaction |
| 3a99d1a | 2026-08-17 | Hold token and key values in a SecretString | N/A | .NET log redaction |
| f9a1fa3 | 2026-08-17 | Hold cookie values in a SecretString | N/A | .NET log redaction |
| b876a1b | 2026-08-17 | Version AudibleApi at 11.0.0.1 | N/A | version bump |
| 530134a | 2026-08-17 | Update Dinah.Core to 10.2.3.1 | N/A | deps |
| dd1762a | 2026-08-17 | Version AudibleApi at 11.0.0.2 | N/A | version bump |
| 71e1813 | 2026-08-17 | Version AudibleApi at 11.0.1.1 instead | N/A | version bump |
| 1af4d02 | 2026-08-17 | Declare the Dinah.Core floor the code actually needs | N/A | nuspec |
| ce7110b | 2026-08-17 | Test that the nuspec declares what the code builds against | N/A | tests |
| 65c1c17 | 2026-08-17 | Update Dinah.Core to 10.2.4.1 | N/A | deps |
| 6aad464 | 2026-08-17 | Version AudibleApi at 11.0.3.1 | N/A | version bump |
| c8cd177 | 2026-08-19 | Run the tests on Microsoft.Testing.Platform | N/A | tests |
| c850e6b | 2026-08-19 | Update Dinah.Core to 10.2.5.1 | N/A | deps |
| 837f599 | 2026-08-19 | Version AudibleApi at 11.0.4.1 | N/A | version bump |
| ffe87f7 | 2026-08-26 | Update Dinah.Core to 10.2.6.1 | N/A | deps |
| 1162255 | 2026-08-26 | Retrigger CI: Dinah.Core 10.2.6.1 is now on nuget.org | N/A | empty commit |
| 0847314 | 2026-08-26 | Version AudibleApi at 11.0.5.1 | N/A | version bump |
| 05e55be | 2026-08-26 | Let an Api read a marketplace its identity is not registered with | HAVE | 1dee710: `AudibleClient::for_store` / `for_book` (`api/client.rs:516`, `:530`): library, catalogue, content, licence and CDS calls go to the book's store; refresh, registration and signed calls stay on the identity's home. App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) |
| 2202b7a | 2026-08-26 | incr ver | N/A | version bump |
| a2048c3 | 2026-08-30 | Remove huge, fragile, complex login flow | N/A | We never ported the scraped credentials/captcha/MFA flow. Sign-in is WebView OAuth plus device_code.rs |
| f9b6466 | 2026-08-30 | Remove obsolete tests and demo | N/A | tests/demo |
| 5552dba | 2026-08-30 | update dependencies | N/A | deps |
| 7704205 | 2026-08-30 | fix nuspec | N/A | nuspec |
| 7ab7bd5 | 2026-09-02 | Catch `CustomerThrottled` rejection reason | HAVE | `api/license.rs:752` (`CustomerThrottled` → throttled LicenseDenied, `:302`), cooldown in `DownloadOrchestrator.kt:1180` |
| 97c94c1 | 2026-09-04 | Add device registration profiles and stop naming the Amazon device Libation. | DIVERGED | We have one fixed iPhone profile. Device name is `Audible for iPhone` (`api/auth.rs:1668`), matching upstream's Mkb79IPhone `AmazonDeviceName`, so the "not Libation" part is in effect |
| dcb57e8 | 2026-09-05 | Fix Android device registration | DIVERGED | 10-byte Android serial. Ours is a 40-char iPhone serial (already verified) |
| 70cc032 | 2026-09-05 | Add Frc data to registration block | DIVERGED | Android `user_context_map.frc`, which upstream itself calls "unnecessary". Our iPhone registration sends no Frc (already verified) |
| 098b4ec | 2026-09-05 | Remove "Android Retail" device profile. | N/A | Removes a profile we never had |
| 798a10c | 2026-09-05 | Increment to version 14.1 | N/A | version bump |
| ecce4e5 | 2026-09-06 | comment about device registration | N/A | comment only |
| 9329242 | 2026-09-07 | incr ver to 14.1.1.0 | N/A | version bump |
| 9443976 | 2026-09-11 | Improve private key parsing | HAVE | `api/signing.rs:102` `parse_private_key` (PKCS#1/PKCS#8, armoured or bare); b2af6a2 (audit #17): escaped `\n` is un-escaped first (`:106`), then markers stripped by pattern, so single-line PEM parses (tests `:241-264`) |
| 28352b5 | 2026-09-11 | Remove finalizer | N/A | .NET finalizer |
| f6e8afe | 2026-09-11 | incr ver | N/A | version bump |
| 95e1989 | 2026-09-12 | incl nuspec in slnx | N/A | solution file |
| d723e27 | 2026-10-28 | Rethrow primary ApiErrorException when AAX download workaround fails | HAVE | `with_fallback_failure` (`api/license.rs:886`) keeps the primary error when AAX fails too; b2af6a2 (audit #9/#19): the Mpeg retry keeps the meaningful error (`:1229-1260`), and a non-429 4xx without denial reasons also falls back to AAX (`:1300-1308`); an entitlement refusal never does (`:1281`) |
| da6f39f | 2026-11-08 | feat: support Bearer access token alongside ADP request signing | DIVERGED | We send `x-amz-access-token` and sign only `/1.0/customer/information` and `/license/token`. Upstream's empty/`Atna\|` placeholder-token guard is ported (`api/client.rs:1193`, `:1561`, 1e1740f). App/core HAVE the guard; server: pending pin bump (branch feat/core-parity-14x) |
| 51b1e04 | 2026-11-12 | increment version | N/A | version bump |
| a17c263 | 2026-11-25 | fix(auth): preserve identity and serialize refresh on access token refresh failure | HAVE | 1e1740f: `refresh_tokens` single-flight per device registration, re-checked under the lock (`refresh_lock`, `api/auth.rs:2019`, `:2119`); nothing deregisters on failure and the cause is kept. App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) |
| 33be801 | 2026-12-04 | Increment Version | N/A | version bump |

### AaxDecrypter / FileLiberator (Libation)

| sha | date | subject | status | evidence / what to port |
|---|---|---|---|---|
| 27a23a16 | 2025-11-10 | Update AAXClean | N/A | NuGet bump; we decrypt with ffmpeg, not AAXClean |
| 1daf07b8 | 2025-11-10 | Improve logging | N/A | Log-level/text only; the "metadata chapters only if ContentReference matches" rule predates the range |
| 717dfcd9 | 2025-11-11 | Fix trying to cancel disposed cancellation token source | N/A | .NET NetworkFileStream dispose race; no equivalent object in our engines |
| ce2b8103 | 2025-11-17 | Add license and settings overrides to LibationCli | N/A | CLI get-license / licence-from-stdin / settings overrides |
| a55da5f1 | 2025-11-20 | Refactor DbContext access and disposal | N/A | EF Core context lifetime plumbing |
| b0a40e12 | 2025-11-21 | Create some extension members | N/A | .NET 10 extension-member refactor, no behaviour change |
| 805f42b1 | 2025-11-22 | Add warnings for inaccessable InProgress directory (#1446) | N/A | Desktop configurable InProgress dir; we use app cache (Android) / job work dir (pipeline) |
| 74afbbf5 | 2025-11-23 | Add more liberation logging | N/A | Verbose logging only |
| af85ea92 | 2025-11-25 | Fix exception being throw in Dispose() | N/A | .NET Dispose() awaiting a faulted task; no equivalent |
| d8104a4d | 2025-11-25 | Check is stream is disposed before reading position. | N/A | .NET disposed-stream race; no equivalent |
| 4c5fdf05 | 2025-12-01 | Add "Download split by chapters" context menu item (#1436) | N/A | Desktop per-book menu override; our MP3-per-chapter is the global `download_format` setting |
| 9c3881c6 | 2025-12-02 | Fix LibationCli reusing content licenses (#1473) | N/A | Fixes a bug introduced by ce2b8103's CLI licence override; we fetch a licence per download |
| 1615c6ef | 2025-12-16 | Update AAXClean | N/A | NuGet bump |
| 1087ffb1 | 2025-12-18 | Add support for converting AC-4 files to mp3 | N/A | We never request spatial audio (`spatial: false`, codec `mp4a.40.2`, api/license.rs:213), so no AC-4 |
| c6c36c74 | 2025-12-27 | Allow converting already downloaded AC-4 to mp3 | N/A | Same as 1087ffb1; no AC-4 files and no "convert existing to MP3" feature |
| 7dfdc068 | 2025-12-27 | Add some more useful tags | PARTIAL | Was DIVERGED (audit #20). Pipeline (b2af6a2) writes `AUDIBLE_ACR` / `AUDIBLE_LOCALE` from the licence beside our `LIBRISYNC_*` set (M4B `org.libation` atoms `pipeline/args.rs:180-181`, MP3 TXXX `:273-276`); `AUDIBLE_DRM_TYPE` not written (the output is DRM-free). Android's Kotlin Audible path writes neither (closes with the `enqueueProviderBook` move). server: pending pin bump (branch feat/core-parity-14x) |
| bb8b4358 | 2025-12-30 | Improve Find Better Quality Audiobooks scanner | N/A | Desktop "find better quality" dialog; we have no such feature |
| 6e562974 | 2026-01-05 | LogFriendly | N/A | Logging |
| 54485ae1 | 2026-01-05 | LogFriendly | N/A | Logging |
| 11d9cdef | 2026-01-05 | typo | N/A | Typo |
| 3fa805d5 | 2026-01-07 | Verify correct Serilog parameters used (#1536 ) | N/A | Serilog template fixes |
| 068f3731 | 2026-01-08 | Add option to adjust minimum file duration | HAVE | 1e1740f/4b310a3: chapters under 3 s merged into the next before the MP3 split, both engines (`pipeline/chapters.rs:76-83` `combine_short`; `ChapterSplit.kt:13-26`) |
| 3948e25c | 2026-01-12 | Add file move progress | N/A | Desktop move-to-Books progress bar |
| d498c094 | 2026-01-21 | Update AAXClean | N/A | NuGet bump |
| 471fd1e7 | 2026-01-22 | Remove unwanted meta box from dash files | N/A | Widevine/DASH only; we request Adrm/Mpeg only (license.rs:199-219) |
| dc1919f4 | 2026-01-30 | Update AAXClean to 3.0.2 and fix deprecation warnings | N/A | API rename (AppleTags -> MetadataItems), no behaviour change |
| 7dd55a25 | 2026-03-11 | Refactorings | N/A | Naming-template engine refactor |
| e477c298 | 2026-03-22 | New tags <minutes>, <tag> and <if abridged->...<-if abridged> | DIVERGED | Owner decision: fixed naming presets in the app (`file/paths.rs:652` `NamingPattern`) and a `{token}` template on the server, not Libation's template language |
| 14d8bb22 | 2026-03-25 | As stated in the "Naming Templates" documentation, support custom formatters on numbers. Only trim spaces on tags where they are disruptive. | DIVERGED | Template-language formatter; see e477c298 |
| fc92c633 | 2026-03-26 | No made up format for minutes as .NET already knows how to format them. User documentation needs to follow. | DIVERGED | Template-language formatter; see e477c298 |
| a7c7bd99 | 2026-04-05 | #1716 - fix NAS bug | N/A | Guards setting file creation/write times from metadata; we never set file times |
| 0ef73464 | 2026-04-09 | Extend <language> and <locale> tags to allow different outputs like ISO-codes or names in different languages | DIVERGED | Template-language tag; see e477c298 |
| b4f48cb5 | 2026-04-09 | Extend <language> and <locale> tags to allow different outputs like ISO-codes or names in different languages | DIVERGED | Duplicate of 0ef73464 (same change on another branch) |
| a4bc39ee | 2026-04-15 | switched from RegionInfo to AudibleApi.Locale | DIVERGED | Template-language <locale> formatter; see e477c298 |
| f610ccdf | 2026-04-27 | #1744 Make Explorer folder icons reliable by running them after other post-download work, retrying briefly when the 300×300 cover or ICO write fails, and logging clear, actionable messages when it still cannot succeed. | N/A | Windows Explorer folder icons |
| 849f5f50 | 2026-05-01 | trying again to fix the intermittent cover image issue | N/A | Windows folder icon follow-up |
| 4d1b78f7 | 2026-06-12 | #1865 - Add in-dialog "Apply to all" and "Remember in Settings" for bad-book errors. Also a testing section when run in debug (ie: from visual studio) | N/A | Desktop bad-book dialog |
| b654a8b5 | 2026-06-12 | #1867 - Fix duplicate-ASIN crashes. New Hangover recovery | HAVE | Duplicate Books rows impossible: `audible_product_id TEXT NOT NULL UNIQUE` (`storage/migrations.rs:143`); Hangover repair tool N/A |
| 4bd7796f | 2026-06-16 | #1872 : Suggest Widevine when ADRM licenserequest fails with Sable acr:null | HAVE | Was MISSING. b2af6a2/ff7c527 (audit #9): `acr:null` / no downloadable asset is `LicenseAssetUnavailable` → `license_asset_unavailable` (`error.rs:241`, `:508`; `api/license.rs:1295`); Android says so and backs the title off 6 h → 7 d (`LicenceFailureText.kt:51`, `AutoDownloadPolicy.kt:33`, `:67`). The Widevine suggestion itself is N/A (deferred). App/core HAVE; server: pending pin bump (branch feat/core-parity-14x), and the branch's `classify` (`src/executor.rs:63-70`) still maps the new code to `Other`, so no title backoff there |
| ad61618c | 2026-07-26 | Add Audiobookshelf auto-upload integration | DIVERGED | Server hands off by writing into the ABS library folder + ABS sidecars (pipeline/sidecars.rs) and triggering a scan (server: notify.rs:567-690), not multipart upload |
| b5e87847 | 2026-07-26 | fix: Address review feedback - UI parity, soft-fail, token encryption, pagination, CLI wiring | DIVERGED | Follow-up to ad61618c's upload client; see ad61618c |
| 0dfee1ff | 2026-07-31 | Update AAXClean.Codecs to 3.1.0 | N/A | xHE-AAC stss / edit-list fixes; we never request xHE-AAC (codec mp4a.40.2) and split via ffmpeg |
| 4a5c81b5 | 2026-08-08 | Add CLI 'upload' verb to send already-liberated books to Audiobookshelf | DIVERGED | CLI backfill upload; our ABS hand-off is folder-based, so existing books are already in the library dir |
| 9ac1f640 | 2026-08-10 | Fix Audiobookshelf CLI upload follow-ups | N/A | CLI upload follow-up |
| 818510d1 | 2026-08-14 | feat(limit): add opt-in daily download limit core, history store and enforcement | HAVE | Server: rolling 24 h licence cap (server: pacing.rs:13,116). Android (4b310a3): opt-in rolling 24 h cap on auto-download licence requests (`AutoDownloadPolicy.kt:128-220`, checked at the request, `DownloadOrchestrator.kt:956-962`). Manual downloads don't count, by choice |
| 824ff10d | 2026-08-16 | fix(download): stop asking Audible for a license it just refused | HAVE | Server: `pacing.rs`, `executor.rs`. Android (4b310a3): per-title `LicenceBackoff` (`AutoDownloadPolicy.kt:26-35`): denied 1 d→30 d, asset unavailable 6 h→7 d (now actually classified, ff7c527, `:67`), service interruption 1 h→12 h; a manual request clears it |
| 854cb280 | 2026-08-16 | test: cover the retry backoff, the store and the failure classifier | HAVE | Android backoff doubles a step at a time up to its cap, overflow-safe (`AutoDownloadPolicy.kt:40-45`), tested in `AutoDownloadPolicyTest.kt`; server pacing.rs:376-381 |
| 17871549 | 2026-08-16 | refactor: keep the deferral gating and its messaging in one place each | N/A | Refactor of 824ff10d, no behaviour change |
| 54485c08 | 2026-08-16 | fix(pdf): save a PDF with its book instead of loose in the Books directory | DIVERGED | Pipeline: `<file stem>.pdf` in the book's own folder (`pipeline/supplement.rs:67`); server back-fill saves into the folder `downloads` records, named after the audio file on disk (`librisync-server/src/queue/worker.rs` `stem_on_disk`). Android app: not wired (owner decision 2026-12-18: server only) |
| 8fd3b918 | 2026-08-16 | fix(cli): do not fetch the PDF of a title Audible just refused | DIVERGED | Server: PDF back-fill skips titles in backoff (`librisync-server/src/backfill.rs:101`, `queue::enqueue_supplement`), a PDF-only refusal backs the title off like a book's; a folder that is gone fails before any licence. The empty-folder cleanup is moot: the folder is never created for a PDF (`pipeline/supplement.rs:159`). Android app: not wired (owner decision 2026-12-18: server only) |
| 6a6e1ce3 | 2026-08-16 | fix(metadata): keep a title's metadata when Audible's catalog has none | DIVERGED | We don't fetch the catalog product at download time; sidecars are built from the DB (pipeline/sidecars.rs, exec.rs:887-897) |
| 537f53d8 | 2026-08-16 | fix(pdf): do not save a non-PDF response as a title's PDF | DIVERGED | Pipeline: only a body starting `%PDF` (after a BOM) is kept, checked before anything is written; an HTML/JSON body fails the PDF only as `FailureKind::NotPdf`, which the server doesn't retry (`pipeline/supplement.rs:225`). Stricter than upstream: a non-PDF supplement (ZIP) is not saved either, and the fetch is capped (256 MB, 10 min). Android app: not wired (owner decision 2026-12-18: server only) |
| e97c6825 | 2026-08-19 | fix(pdf): fetch a supplement from the license the audiobook download already has | DIVERGED | `DownloadLicense.pdf_url` (`api/license.rs:319`, from `ContentLicense.pdf_url` `:288`) → `DownloadPlan.supplement` (`providers/audible.rs:111`): no second licence. A PDF-only plan (`{"supplement_only":true}`, `providers/audible.rs:370`, `AudibleClient::supplement_url` `api/license.rs:1401`) is one plain licence request (retried as Mpeg for an MPEG-only title, as the book licence is), no AAX fallback. No licence (AAX fallback) → `SupplementOutcome::NoLicence`, nothing recorded (server). Diverged: no retry with a fresh licence when the carried link fails (recorded `failed`; server back-fill fetches it later). Android app: not wired (owner decision 2026-12-18: server only) |
| f870612f | 2026-08-24 | Rename the 'Not Downloaded' status label to 'Download Pending' | N/A | UI label |
| 272241be | 2026-08-26 | fix(metadata): flatten Audible's HTML description before writing it to a tag | HAVE | Descriptions are plain text from import (bc72aad3 row), so both engines' `description`/`comment` tags, `desc.txt` and the OPF get text |
| 5ff1a4f8 | 2026-08-26 | fix(metadata): replace Audible's placeholder 01-Jan-2000 release date | HAVE | Both engines write the catalogue year when known: `pipeline/args.rs:150`, `:191`; `DownloadOrchestrator.kt:1849-1853` (year only, not rldt) |
| 5503a9d7 | 2026-08-30 | Allow the download to resume from the last flushed position when TLS corruption occurs, just like it already does for premature connection closures. | HAVE | 20cd5a6: both engines share `pipeline::download::fetch_resumable` (Android: `download/persistent_manager.rs:691`); any stream error reconnects with a new `Range` (`pipeline/download.rs:335`) |
| 4cd78478 | 2026-08-30 | avoid infinite retry loops | HAVE | Shared `RetryPolicy` (`pipeline/download.rs:64`): gives up after `max_attempts` with no bytes gained, backoff capped; both engines since 20cd5a6. App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) (the running server's pin 1b27c56 still has the infinite retry) |
| 336a01db | 2026-09-02 | Request download licenses from the marketplace the book was scanned from, not only the account's home store. | HAVE | 1dee710: `BookAccounts.marketplace` (migration 15) and `AudibleClient::for_book` (`api/client.rs:530`; `providers/audible.rs:353`) request the licence from the book's store. App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) |
| 82fb235d | 2026-09-02 | Drop the ApiExtendedFunc test hook. Pass the book's marketplace straight to CreateAsync. | N/A | Refactor of 336a01db |
| a922cfdf | 2026-09-05 | Add option to overwrite existing files in DownloadPdf | DIVERGED | `SupplementOptions.overwrite` (`pipeline/mod.rs:158`). Off keeps a valid PDF already there and fetches nothing, where upstream writes a numbered copy (one book per folder here; a copy would show twice in Audiobookshelf). The server never overwrites. Android app: not wired (owner decision 2026-12-18: server only) |
| 44cae690 | 2026-09-14 | Experiment: RequestNextByteRangeAsync expects `PartialContent`. One user ( #2047 ) is getting `OK`. Attempting to support it | HAVE | 20cd5a6: a `200` to a ranged resume restarts from zero in both engines. b2af6a2 (audit #14): a response with no total is accepted only when the licence's `content_size_in_bytes` matches (`pipeline/download.rs:354`, `:633`, test `:821`); with no size anywhere (non-Audible stores) it is still accepted |
| cd8f3df9 | 2026-09-14 | #2044: Add optional PDF inclusion in ABS uploads | DIVERGED | No upload (server-side ABS hand-off): the PDF lands in the scanned book folder, and a newly back-filled PDF triggers the ABS scan (`librisync-server/src/notify.rs:616`). Included whenever PDFs are on, not a separate switch. App N/A (no ABS) |
| 83b87e64 | 2026-09-17 | bug fix #2071 -- better metadata serialization | DIVERGED | No .metadata.json catalog dump; our sidecars are staged and committed by rename (`pipeline/exec.rs:936-937`), so a failed write can't clobber the old file |
| b3933e0b | 2026-10-08 | Surface download failure cause so disk-full detection fires | HAVE | Pipeline: ENOSPC/EDQUOT → `FailureKind::DiskFull` (`pipeline/fsutil.rs:77-91`). Android: `explainFailure` / `indicatesDiskFull` (`DownloadOrchestrator.kt:357`, `:380-385`) and `requireFreeSpace` (`:298`) |
| 452b0ebf | 2026-11-12 | refactor(recovery): remove defensive AAX fallback workaround (#2083) (#2147) | HAVE | Underlying AudibleApi fix (keep the primary refusal when the AAX fallback fails) is `api/license.rs:886` `with_fallback_failure`, now also on the Mpeg retry (`:1229-1260`, b2af6a2); Widevine-hint part N/A |
| ec140d8a | 2026-11-12 | Update Dependencied and tweak new pre-release setting (#2152) | N/A | Dependency bumps + desktop pre-release setting |
| a606a552 | 2026-11-13 | Fail an unencrypted download that ends early | HAVE | 20cd5a6: a body shorter than the total fails and keeps the partial in both engines (`pipeline/download.rs:576`); Android also size-checks/validates plain files before saving (`DownloadOrchestrator.kt` `requireCompleteDownload`, ~`:1577`) |
| e165d300 | 2026-11-19 | fix(download): log and resume when CDN stream ends early at EOF | HAVE | 20cd5a6: early EOF → reconnect with `Range` in both engines (`pipeline/download.rs:335`, `:576`; Android `download/persistent_manager.rs:691`) |
| 0debb98d | 2026-11-23 | fix(download): request next byte range after valid short 206 block (#2185) | HAVE | 20cd5a6 + b2af6a2: total from `Content-Range`; a contiguous short `206` of at least 64 KiB re-requests the next range at once, no backoff (`pipeline/download.rs:59`, `:627-629`), both engines |
| 3c99a914 | 2026-11-27 | fix(download): retry transient transport/TLS errors during license acquisition | HAVE | 1e1740f: licence POST re-sent up to 2 times (`LICENCE_TRANSPORT_RETRIES`, `api/client.rs:384`) only when the request provably never left (DNS/connect/TLS); narrower than upstream on purpose. App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) |

### DtoImporter / DataLayer / ApplicationServices (Libation)

| sha | date | subject | status | evidence / what to port |
|---|---|---|---|---|
| fa8f7617 | 2025-10-17 | Added IncludedUntil Date | HAVE | 1e1740f: `Plan.end_date` (`api/library.rs:776`) and `LibraryItem::included_until` (`:511-520`) |
| b07e61e6 | 2025-10-17 | fix UntilDate | HAVE | Years 2099/9999 and past end dates excluded (`api/library.rs:520`) |
| ba988209 | 2025-10-18 | move code to LibraryBook | HAVE | Per account: `BookAccounts.included_until` (migration 11, `storage/migrations.rs:821-833`) |
| fcd79c55 | 2025-10-20 | InludedUntil fixes by Mbucari | HAVE | Re-set on every scan for existing links (`api/library.rs:2296`); shown as "Audible Plus · until <date>" (`src/components/PlusAvailability.tsx`). IsAudiblePlus refresh HAVE |
| 07e51f21 | 2025-10-20 | IncludedUntil migration | HAVE | Migration 11 adds `BookAccounts.included_until` (`storage/migrations.rs:832-833`) |
| f7cd2b10 | 2025-10-20 | fix migration files | N/A | Renames EF migration files only. |
| afffeb95 | 2025-10-22 | Enforce sequential access to DbContext. | N/A | EF DbContext threading (InstanceQueue); sqlx pool has no equivalent issue. |
| 1b5db9b2 | 2025-10-27 | Add support for postgres | N/A | Postgres/EF split + CLI copydb; we (and the server) are SQLite-only. |
| a2b1f136 | 2025-11-02 | remove migration calls | N/A | EF migration plumbing. |
| 0c512162 | 2025-11-03 | Reverting migration notes from #1402 | N/A | Dev docs / csproj. |
| 47207793 | 2025-11-03 | Bug fix. DesignTimeDbContextFactoryBase used to call context.Database.Migrate() . Must now do so ourselves | N/A | EF migrate call; ours runs migrations in `Database::new` (storage/database.rs). |
| 9533f80e | 2025-11-03 | Replace NPOI excel workbook library with ClosedXML | N/A | XLSX export. |
| 69a8eaad | 2025-11-05 | Add mock LibraryBook and Configuration capabilities | N/A | Design-time mocks for desktop UI. |
| f9ac0253 | 2025-11-20 | Improve import performance on large batches | N/A | EF load-whole-library optimisation; we do per-item indexed lookups. The related per-page transaction now exists (`api/library.rs:1937` `import_page`, one transaction with per-book savepoints; 1e1740f). |
| b9a17092 | 2025-11-22 | Use release version of EntityFrameworkCore.PostgreSQL | N/A | Package version. |
| ffbb3c35 | 2025-11-25 | Make namespace name match assembly name | N/A | Namespace rename. |
| b577ef71 | 2025-11-25 | Improve SetBeckupCounts | N/A | Desktop backup-count UI. |
| fa30c104 | 2025-12-01 | Fix PDF validation error (#1470 ) | DIVERGED | Server: only `downloads.pdf_status = 'saved'` counts as having the PDF; `none`/`failed` don't (`librisync-server/migrations/0007_supplements.sql`). Android app: not wired (owner decision 2026-12-18: server only) |
| 31087c08 | 2025-12-28 | Add feature to scan library for higher quality books | N/A | Desktop dialog comparing licence codec/bitrate (xHE-AAC/EC-3/AC-4) to last download; we have no Widevine/quality-upgrade path. |
| 32979b59 | 2026-01-02 | Bug fix #1524 - Fix export columns | N/A | Library export. |
| 7b68415b | 2026-01-08 | Add more properties to search engine and library export | N/A | Lucene + export fields. |
| 659f793e | 2026-01-09 | Improve TrashBinDialog functionality | N/A | Trash UI + temp Lucene index. |
| 94cf665b | 2026-01-11 | Fix books not being marked absent on large imports | HAVE | Paged syncs mark absent per account after a complete sync, keyed by a sync generation (`storage/queries.rs:2047` `begin_paged_sync`, `:2114` `mark_absent_after_paged_sync`); the full sync's `mark_absent_books` now skips rows already absent (b2af6a2, `api/library.rs:2028-2045`). App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) (branch: `src/sync.rs:337`, `:370`; back-fill and new-book queries skip absent and not-downloadable, `src/backfill.rs:34-36`, `src/sync.rs:625-626`) |
| f026d415 | 2026-01-13 | Fix library export #1552 | N/A | Export csproj packaging. |
| f54a789a | 2026-01-19 | Improve querying UnLiberated books | HAVE | AutoDownloadWorker skips non-downloadable books (`AutoDownloadWorker.kt:393`; parents are non-downloadable) and books absent for the account (`:399`) |
| 29501bdd | 2026-01-22 | Clean up queries | N/A | Query refactor, no behaviour change. |
| 054f7437 | 2026-02-02 | Fix importer NRE | N/A | EF null navigation; our absent query is an INNER JOIN on Books (library.rs:2163). |
| e3e55a30 | 2026-02-28 | Bug fix #1628 , #1636 : Address lucene search engine corruption | N/A | Lucene. |
| 0b0f5184 | 2026-03-12 | Validate essential files early | N/A | Desktop startup file validation. |
| b0e79faa | 2026-04-07 | #1719 - add defensive code to recover from a corrupt search engine | N/A | Lucene. |
| 78e6d7c5 | 2026-04-08 | Better handling of sqlite readonly | N/A | Desktop read-only DB detection; app DB is app-private. |
| ccef50d6 | 2026-04-08 | move new check into datalayer | N/A | Same as above, relocated. |
| 26946e8a | 2026-04-09 | Log initial db state, esp to capture books in trash | N/A | Desktop startup logging; our diagnostics is the sync report. |
| cfe47703 | 2026-04-15 | Attempt to recover from corrupt search engine | N/A | Lucene. |
| b8616a6d | 2026-04-27 | Re-add Category Name Column to database | HAVE | 1e1740f: `upsert_category_ladder` updates a ladder whose names changed (`storage/queries.rs:1387-1389`) |
| 13bdebbe | 2026-04-30 | #1776. better messages to users. improve all exception display | N/A | Desktop exception display. |
| dd059a0c | 2026-05-01 | #1776 - Make Linux Snap SQLite startup failures easier to understand ... | N/A | Snap/desktop startup + docs. |
| 63325b9c | 2026-06-06 | Skip EF migration lock when no migrations are pending (#1729) | N/A | EF `__EFMigrationsLock` row; our custom migrations take no persisted lock. |
| b5485f77 | 2026-07-25 | update dependencies | N/A | Package versions. |
| a7f6075a | 2026-07-28 | fix: ABS duplicate detection, Connect button toggle, token encryption edge cases | N/A | Desktop ABS upload API client; core only writes ABS sidecars (pipeline/sidecars.rs). Server's ABS hand-off is in the other repo. |
| a6d637c7 | 2026-07-31 | Harden Audiobookshelf Server URL handling and connection errors | PARTIAL | App N/A (no ABS). Server (audit #23): `normalize_abs_url` (`/api`, browser URLs, bare `host:port`) on branch feat/core-parity-14x (`src/notify.rs:667`), uncommitted; the running server only trims a trailing `/` |
| 1c5119e2 | 2026-07-31 | Share Audiobookshelf connect orchestration across Classic and Chardonnay | N/A | Desktop ABS UI refactor. |
| 252decb3 | 2026-08-16 | test(logging): prove the log actually rolls on size | N/A | Serilog tests + deferred-retry wording. |
| 79bdbe6d | 2026-08-16 | Tell the user how to delete the search index when repair fails | N/A | Lucene recovery UI. |
| c813d6ee | 2026-08-17 | Drop AsScalar; SecretString reports its own shape now | N/A | Logging/package. |
| 2b3325ed | 2026-08-17 | Point at Dinah.Core 10.2.3.1 | N/A | Package version. |
| 240454ef | 2026-08-18 | bugfix: don't offer to remove books based on a scan that failed | HAVE | `fetch_all_library_items` confirms an empty page before ending; paged absent marking runs only after a sync with no skipped pages or failed items, and with several stores only when every store completed (1dee710). App/core HAVE; server: pending pin bump (branch feat/core-parity-14x) |
| 4df08d38 | 2026-08-18 | Show when the trash is not empty | N/A | Desktop status bar. |
| 12cbc7e0 | 2026-08-18 | Name the caller in the book and PDF count logs | N/A | Logging. |
| 6288bc54 | 2026-08-18 | Log trash changes, and reveal a searched-for book that is in the trash | N/A | Trash logging + desktop filter hint. |
| 4a138bb4 | 2026-08-19 | Move the .NET 10 package references to 10.0.11 | DIVERGED | Owner decision (was N/A): we still bundle SQLite 3.44 via libsqlite3-sys 0.27 (`Cargo.lock:1284`). Not exploitable without attacker SQL; the sqlx bump must be joint with the server and isn't planned |
| f0d34409 | 2026-08-19 | fix(scan): keep a book's supplement in step with what the last scan says | HAVE | 1e1740f + b2af6a2 (audit #21): a missing `pdf_url` leaves the stored one; only `is_pdf_url_available: false` removes it, never once its PDF is liberated, and `pdf_status` follows (NotLiberated on gain, NULL on loss) (`api/library.rs:2695-2698`, `:3070-3090`) |
| d4b5a48b | 2026-08-19 | test: cover the supplement download's license, status and selection rules | N/A | Tests; `syncSupplement` made internal. |
| 5ce147ef | 2026-08-19 | test: keep the supplement sync tests out of a project of their own | N/A | Test project layout. |
| a0ef5c3d | 2026-08-24 | fix: repair a search index that is missing books | N/A | Lucene completeness check. |
| a0045156 | 2026-08-24 | docs: drop Neil Gaiman from the examples | N/A | Docs + a comment in Contributor.cs. |
| 23ecdf56 | 2026-08-26 | test(metadata): cover both shapes of file Audible delivers | N/A | Tests; MockLibraryBook copyright knob (copyright itself: 178b7ee1 row). |
| 5c5d1bd9 | 2026-08-26 | Replace CsvHelper with a minimal internal CSV writer | N/A | CSV export. |
| 1c32149c | 2026-08-26 | Update Dinah.Core to 10.2.6.1 | N/A | Package version. |
| 77cb6bf7 | 2026-08-26 | chore: keep the two Dinah package references adjacent | N/A | csproj ordering. |
| 31ad21f6 | 2026-08-26 | Update Dinah.EntityFrameworkCore to 10.2.6.1 | N/A | Package version. |
| fd459af0 | 2026-09-12 | update dependencies | N/A | Package versions. |
| 84c55a69 | 2026-09-16 | Fix crash reporting and handle library operation failures | N/A | EF tracked-entity fix for trash/restore/delete + desktop crash log. |
| 09a97a8a | 2026-11-12 | Add support for semantic versions and pre-releases (#2151) | N/A | Libation's own version type (LastDownloadedVersion as NuGetVersion), installers, updater. |

### FileManager / LibationFileManager (Libation)

| sha | date | subject | status | evidence / what to port |
|---|---|---|---|---|
| fa238a09 | 2025-11-03 | Use xplat webview control for Audible login | N/A | Desktop Avalonia webview login; app uses RN WebView OAuth / server device-code |
| 19efa8c9 | 2025-11-03 | Improve error messages for Chardonnay | N/A | Desktop crash-time message box + LogFileFilter |
| e98e4f10 | 2025-11-04 | Ensure FileSystemWatcher is disposed | N/A | FileSystemWatcher disposal (desktop Books file cache) |
| 5634fee2 | 2025-11-05 | Add Account column #1398 | N/A | Grid "Account" column + persisted column setting (desktop UI) |
| 0cbffc3f | 2025-11-05 | Only allow mocking settings while debugging | N/A | Debug-only settings mocking (desktop Configuration) |
| d4139861 | 2025-11-06 | Only allow mocking lobby bugging | N/A | Follow-up to 0cbffc3f, debug mocking |
| bfee5797 | 2025-11-06 | Fix DirectoryOrCustomSelectControl | N/A | Desktop directory picker control |
| def0b1f6 | 2025-11-06 | Prevent crash if watched RootDirectory is deleted | N/A | FileSystemWatcher on deleted root (desktop file cache) |
| c878b9fe | 2025-11-10 | Detect webview crash and disable webview login | N/A | Webview crash detection setting (desktop login) |
| d6b232f3 | 2025-11-13 | Update Logging and Error Handling | N/A | Serilog/InteropFactory error handling (desktop) |
| e05dcd6f | 2025-11-14 | Don't overwrite LibationFiles setting in appsettings.json | N/A | appsettings.json LibationFiles plumbing |
| 59f66ff4 | 2025-11-14 | Fix subdirectory create failing on root drive (#1432) | N/A | .NET DirectoryInfo.CreateSubdirectory bug on Windows drive roots |
| 65d24ce2 | 2025-11-17 | Fix NRE in FileSystemTest when Books dir is invalid (#1435) | N/A | FileSystemTest NRE (desktop settings validation) |
| 050a4867 | 2025-11-24 | Fix database lock from -wal and -whm files | N/A | Deletes EF -wal/-shm at startup; desktop EF lock workaround (deleting WAL would lose our recent writes) |
| cdb91ae2 | 2025-12-01 | Add dark mode to winforms | N/A | WinForms dark mode / theme setting |
| a230605e | 2025-12-02 | Improve GetCounts performance. | N/A | AudibleFileStorage.GetCounts perf (desktop file cache) |
| a7e9479e | 2025-12-06 | Fix file utility modifying file extension using replacement character | HAVE | Extension kept out of sanitising: `file/paths.rs` sanitises the stem then appends the extension; pipeline `exec.rs` sanitises `file_stem` only. Podcast episode paths now go through the same capped sanitiser (b2af6a2, `api/library.rs:128-135`) |
| fd64d394 | 2026-01-13 | Remove spatial audio options #1553 | N/A | Spatial-audio settings removal (desktop settings UI) |
| 647eb8b9 | 2026-01-13 | Use MemoryPool | N/A | MoveWithProgress MemoryPool (desktop move) |
| ce92e79c | 2026-01-21 | Fix SaferEnumerateFiles creating too manu open file handles (#1565) | N/A | SaferEnumerateFiles handle leak (desktop file cache). Our dead `file/scanner.rs`, which had this bug, was deleted in b2af6a2 |
| b2eef182 | 2026-01-31 | Fix typos | N/A | Typo in settings description |
| d637068f | 2026-03-04 | AutoScan defaultValue: false | N/A | AutoScan setting default |
| 5cf71075 | 2026-03-11 | Bug fix #1664 - WebView breaks catastrophically under Linux Snap -- segfault with no logged errors | N/A | Linux Snap webview setting |
| 56720124 | 2026-03-12 | Add info in walkthrough for screen-reader users | N/A | Screen-reader walkthrough text |
| 14e4ea45 | 2026-03-12 | Resolve to an absolute path when reading | N/A | LibationFiles appsettings path resolution (desktop) |
| 24d82560 | 2026-03-12 | * Reads relative paths from appsettings and resolves them to absolute once. * Writes only absolute paths fo... | N/A | LibationFiles absolute-path persistence (desktop) |
| 0a576069 | 2026-03-12 | clean up essential file validation | N/A | Essential-file validation at desktop startup |
| a6aa14c7 | 2026-03-11 | Collect formatters into CommonFormatters | DIVERGED | Libation template-engine formatters; we have no Libation template language (owner decision: server `{token}` template, app presets `file/paths.rs:652`) |
| d161bdfa | 2026-03-12 | Introduce culture parameter for formatting. | DIVERGED | Culture parameter for template formatting; series seq is a raw string in our templates (server template.rs:63; app `file/paths.rs:652` presets) |
| 812e0c3b | 2026-03-12 | Format details on fields specified in format. Introduce by colon. | DIVERGED | Template field-format sub-specifiers/list sorting; not in our token templates |
| 10fc5837 | 2026-03-13 | Allow sorting in reverse order by specifying the sort key with lowercase | DIVERGED | Reverse-order list sorting in templates; not in our token templates |
| db3a810f | 2026-03-13 | Regular Expressions with capture names on coments | DIVERGED | Regex capture names in conditional tags; not in our token templates |
| 1d6d4ff9 | 2026-03-13 | GetTagExpression uses Dictionary for capture names from Regexes | N/A | Internal refactor of template regex capture lookup (engine not ported) |
| d8ce7cc9 | 2026-03-14 | Formats are now escapable and the evaluation of HasValue has been transformed into a configuration parameter. | DIVERGED | Escapable formats / HasValue config in template engine; not ported |
| cd9a0707 | 2026-03-21 | Allow two step formatting to get checkable values and not only single stringa | DIVERGED | <is-> conditional tag, two-step formatting; not in our token templates |
| a8621699 | 2026-03-21 | Add numerical checks for conditional tag. - numbers are compared with their value - strings are compared by... | DIVERGED | Numeric checks in conditional tags; not in our token templates |
| 32f3e6a8 | 2026-03-22 | Introduces the slice() format directive | DIVERGED | slice() list directive in templates; not in our token templates |
| 7ecd5713 | 2026-03-22 | Corrections to documentation and comments. | N/A | Template docs/comments |
| 02b9b4fa | 2026-03-22 | QS updates: - fixed documentation - regexp-checks running with timeout and culture-invariant matching - cha... | N/A | Template engine QA (regex timeout, tests) — engine not ported |
| dbd5af8a | 2026-03-22 | QS second part: Made Evaluate() more resilient. Added tests to CommonFormatters. | N/A | NamingTemplate.Evaluate resilience + tests — engine not ported |
| fb277cff | 2026-03-23 | Faulty regex patterns will throw InvalidOperationException during evaluation. | N/A | Faulty template regex throws — engine not ported |
| 6d2b0b95 | 2026-03-24 | - Inspect exception on regexp timeout - special tests for checks with whitespace - Escaping allows whitespa... | N/A | Template regex timeout/whitespace escaping — engine not ported |
| 6b26280a | 2026-03-25 | Get formats for properties in given form to the formatters by no unescaping them in advance. | N/A | Template format unescaping internals — engine not ported |
| 3c71cb10 | 2026-03-26 | some minor fixes | N/A | Template engine minor fixes/tests |
| b694e319 | 2026-03-31 | Give better feedback to user when they're getting persistent 'license denied' errors which are likely cause... | HAVE | 4b310a3: `LicenceFailureText.kt:16-50`: a `not_entitled` refusal of a Plus title (`Books.is_ayce`) says to check the membership and that heavy Plus use can be refused for a day or two |
| 3e3da229 | 2026-04-03 | Add `<first tag[...]>` | DIVERGED | <first tag[...]> template tag; server tokens omit tags/genres (template.rs:12) |
| a010da52 | 2026-04-13 | #1714 Convert the evaluation of the 'is' tag into two-parameter logic | DIVERGED | Two-operand 'is' tag; not in our token templates |
| 810ea907 | 2026-04-14 | introduce cmp tag as check with two operands | DIVERGED | <cmp> conditional tag; not in our token templates |
| 56c15d31 | 2026-04-14 | add checks on lists | DIVERGED | List checks in conditional tags; not in our token templates |
| c1b8cc89 | 2026-04-14 | add mathematical symbols | DIVERGED | Math comparison symbols in conditional tags; not ported |
| 5fd8ac48 | 2026-04-14 | review fixes | N/A | Template DTO (Culture/RegionInfo) review fixes + docs |
| c72e5a35 | 2026-04-14 | fixed matching of first property | N/A | Conditional-tag first-property matching fix — engine not ported |
| d5258b7e | 2026-04-17 | fixed merge collision | N/A | Merge-collision fix in template engine |
| 6d7af0a8 | 2026-04-17 | Some optimizations after last update to AudibleApi | N/A | LocaleDto template DTO simplification |
| 9f255a3b | 2026-04-17 | #1744 - attempt to harded code for cover image/folder image | HAVE | Pipeline: cover fetch size cap and checks (`pipeline/sidecars.rs`). Android (ff7c527, audit #15): status, size cap and JPEG/PNG/WebP magic checked before FFmpeg, saved without a cover otherwise (`CoverImage.kt:15`, `DownloadOrchestrator.kt:3148-3180`). Windows/macOS folder-icon part N/A |
| 87e8c6a3 | 2026-04-17 | fixed pr remarks | N/A | LocaleDto PR remark |
| ccc74cef | 2026-04-20 | #1748: In-app upgrades now wait for the real installer and treat failures as failures. | N/A | Desktop in-app upgrader |
| 962a5055 | 2026-04-20 | Fixed PR comments | N/A | Conditional-tag PR fixes — engine not ported |
| c1e9911a | 2026-04-20 | Small fixes on auto checks | N/A | Conditional-tag auto-check fixes — engine not ported |
| 30809fb3 | 2026-04-20 | fixed quoting errors in format-strings | N/A | Template format-string quoting fixes — engine not ported |
| e3508b29 | 2026-04-20 | rebased and small fixes | N/A | Template engine rebase fixes |
| fa64be7a | 2026-04-20 | fixed typoo ;-) | N/A | Typo in CommonFormatters |
| 417e6547 | 2026-04-20 | #1754 Conditional output on format templates | DIVERGED | Conditional output inside format templates; not in our token templates |
| 727c869b | 2026-05-08 | #1711 : Linux/Docker: the default in-progress download/decrypt folder is now per-user (/tmp/Libation-<usern... | N/A | Per-user /tmp/Libation-<user> 0700: app uses private app cache; server work dir is under its single-tenant /config volume |
| 0a644695 | 2026-05-09 | #1762 extract comparison to separate reusable class | N/A | Refactor: CompareCondition class extracted |
| 7ef10b1e | 2026-05-09 | #1762 add unique() and count() to list properties | DIVERGED | unique()/count() list template functions; not ported |
| 6996fb1b | 2026-05-10 | When formatting ContributorDto, retain the IFormatProvider even if the format is empty | N/A | ContributorDto IFormatProvider retention — engine not ported |
| 4ffcbeb1 | 2026-05-10 | Fix typos | N/A | Comment typos in ReplacementCharacters.cs |
| 50fde66a | 2026-05-12 | #1804 - Fix Windows folder picker crash on custom paths. Normalize stored paths before opening the OS folde... | N/A | Windows folder-picker crash |
| a21bb817 | 2026-05-14 | #1762 introduce CommonFormatters.TryGetLiteral | N/A | CommonFormatters.TryGetLiteral refactor |
| f1940321 | 2026-05-14 | #1762 add filter() to list properties | DIVERGED | filter() list template function; not ported |
| c2c7b04a | 2026-05-14 | minor fixes and comment corrections | N/A | Template comments/docs |
| 4be0361e | 2026-05-14 | fixing typos and naming of test method | N/A | Template typos/test names |
| 74b18c17 | 2026-05-18 | #1822 - Fix the startup crash after auto-upgrade by loading the library only after InteropFactory assembly ... | N/A | Desktop post-upgrade assembly bootstrap |
| 77f518f8 | 2026-05-18 | #1823 - Address full disk better. Fail clearly and early when possible, fail safely when space cannot be qu... | HAVE | Pipeline: `pipeline/fsutil.rs` + `FailureKind::DiskFull`. Android (ff7c527, audit #4): free-space pre-flight before the licence in every enqueue path (450 MB before an Audible licence, else the plan's known size: `StoragePreflight.kt:16`, `DownloadOrchestrator.kt:1048`, `:1143`; `tasks/AutoDownloadWorker.kt:552`) |
| b9490966 | 2026-05-18 | * Multi-step backup: PDF and later steps now run in the same awaited chain, so disk full on PDF stops the q... | HAVE | 1e1740f/4b310a3: the ffmpeg stderr classifier matches quota text (`pipeline/tools.rs`); Kotlin `indicatesDiskFull` matches EDQUOT / "disk quota" (`StoragePreflight.kt:96`) |
| f8c5f0da | 2026-05-25 | #1836 - Fix misleading "Not enough disk space" warnings when Books and In progress are on different drives | HAVE | Pipeline: each step checks the filesystem it writes to (`pipeline/exec.rs`). Android (ff7c527): the message names the volume whose write failed, cache or download folder (`DownloadOrchestrator.kt:590`, `StoragePreflight.kt:33-36`), not always the cache |
| 6bd1ea7c | 2026-05-25 | fix unit tests for windows-only logic | N/A | Windows-only DiskSpaceHelper tests |
| 3cf5d0b3 | 2026-05-25 | unit test bug fix: culture info | N/A | CultureInfoDto unit-test fix |
| e6c17053 | 2026-06-02 | #1844 - add lock to avoid race/NRE | N/A | AudibleFileStorage lock (desktop file cache) |
| b7ce96e9 | 2026-06-08 | Finish windows installers, phase 1 | N/A | Windows installer |
| d955cb76 | 2026-06-16 | #1873 , #1876 - Handle Windows Application Control blocking after in-app upgrades | N/A | Windows Application Control after upgrade |
| 82d4001f | 2026-06-17 | #1878 : Detect incomplete in-app upgrades, roll back install files, and show clear recovery messages | N/A | Desktop upgrade rollback |
| d30086e5 | 2026-06-17 | bugfix | N/A | Fix for 82d4001f |
| abea874d | 2026-07-25 | Add Important settings UI for encrypted token storage | N/A | Encrypted token storage settings UI (desktop) |
| 4513a800 | 2026-08-03 | Quiet Docker ConfigApp.dll noise and document login-external via /config | N/A | Docker ConfigApp.dll log noise |
| 16e6a6f6 | 2026-08-09 | bugfix #1919: resolve Unix mount points for disk-space preflight | HAVE | statvfs() on the target dir itself resolves mounts/symlinks (`pipeline/fsutil.rs:27-46`); no GetPathRoot("/") trap |
| da23a7dd | 2026-08-09 | fix: use '/' in Unix mount prefix matching (Windows CI) | N/A | Windows CI separator in mount matching |
| a5b1df0d | 2026-08-12 | Centralize best-effort file deletion in FileUtility | N/A | FileUtility best-effort delete refactor (desktop) |
| 31292215 | 2026-08-14 | docs(limit): document the daily download limit and add a history seeding script | N/A | Daily-limit docs + seeding script |
| 562b5634 | 2026-08-14 | feat(cli): stop a liberate run at a per-run download limit | N/A | CLI --limit-books/--limit-mb; server paces via its own licence budget (DESIGN.md "Audible licence pacing") |
| 4d807592 | 2026-08-16 | fix(logging): roll the log on size, not only on the calendar month | N/A | Serilog size-based rolling |
| d93d3259 | 2026-06-16 | Added Multi Threading for downloads and Auto Scroll to view current downloads | SUPERSEDED | MultiThreadEnabled + ProcessorCount default replaced by 2db63a8e |
| 2db63a8e | 2026-08-14 | Review #1885: one concurrency setting with a safe default and a numeric control | HAVE | Single concurrency setting, 1 = serial: server downloads.concurrency default 1 (DESIGN.md queue section) |
| 986dda5e | 2026-08-14 | Review #1885: Avalonia parity, and cap concurrency by processor count | N/A | Avalonia concurrency control parity, processor-count cap (desktop UI) |
| 325af3a4 | 2026-08-16 | Address the remaining review points on concurrent processing | N/A | Desktop process-queue concurrency review (faulted tasks, bad-book dialog) |
| 4187712c | 2026-08-16 | Add HasSubtitle and TitleHasColon search fields | N/A | Search fields for <title short> colon collisions; we never shorten titles (server template.rs:58, paths.rs:155) |
| d0cf4594 | 2026-08-17 | fix(config): serialize PersistentDictionary cache and file access | N/A | Settings.json PersistentDictionary locking (we use SQLite/SharedPreferences) |
| 4ac94d1f | 2026-08-17 | Say AsScalar instead of restating ToString | N/A | Serilog SecretString destructuring |
| f472334f | 2026-08-17 | fix(config): replace Settings.json atomically instead of truncating it | N/A | Atomic Settings.json replace |
| bbb401ef | 2026-08-17 | fix(config): outlast a brief lock on Settings.json, and scope the reader test to unix | N/A | Settings.json lock retry |
| d27445a1 | 2026-08-17 | Stop a disposing file watcher from crashing the process | N/A | FileSystemWatcher dispose crash (desktop) |
| 6fa65238 | 2026-08-18 | Apply the same Smart App Control correction to the in-app dialog | N/A | Smart App Control dialog text |
| d240ab12 | 2026-08-18 | Present waiting for signed builds as an option now that signing is in motion | N/A | Signed-builds dialog text |
| a0ca5749 | 2026-08-18 | Detect Application Control enforcement and stop upgrading into a broken install | N/A | Windows Application Control detection |
| 099b01af | 2026-08-18 | Ask Windows which folders are synced instead of guessing from OneDrive variables | N/A | Windows Cloud Files sync-root detection |
| 1d9b41c2 | 2026-08-19 | Fix QuickFilters not loading from disk after restart (#1979) | N/A | QuickFilters persistence (desktop) |
| 49e8164b | 2026-08-19 | Use System.Threading.Lock for the QuickFilters locker | N/A | QuickFilters lock type |
| 10c1cc2a | 2026-08-19 | Restore MaxSampleRate clamping lost with migrate_to_v11_6_5 | N/A | MaxSampleRate setting clamp; we have no sample-rate setting (MP3 encode uses source rate, bitrate clamp only) |
| 7cb58c79 | 2026-08-19 | fix: one unreadable path no longer stops the file cache tracking anything | N/A | File cache tracking on unreadable path (desktop); dead `file/scanner.rs` deleted in b2af6a2 |
| 29a9cb38 | 2026-08-21 | Fix the sidebar entry, a test race, and comments left pointing at deleted members | N/A | Docs sidebar, test race, comments |
| 5ef3f3e1 | 2026-08-24 | fix: a directory that stops being readable no longer throws at whoever lists it | N/A | SaferEnumerateFiles lazy I/O errors (desktop); dead `file/scanner.rs` deleted in b2af6a2 |
| cc40d5e4 | 2026-08-24 | fix: an unreadable Books folder no longer poisons AudibleFileStorage | N/A | AudibleFileStorage static init failure (desktop) |
| c2f9392f | 2026-08-25 | Let users turn off the startup update check | N/A | Startup update-check toggle (desktop; app updater is separate) |
| e4dde1e6 | 2026-08-25 | Point the update-check copy at Settings > About, not Help > About | N/A | Help text menu path |
| 1729f84d | 2026-08-26 | Log startup recovery without Serilog so a broken install cannot silence it | N/A | Serilog-free startup log |
| c4b4fa69 | 2026-08-26 | Recognise any install-folder assembly failure, and let the rollback finish | N/A | Install-folder assembly failure recovery |
| 06356f24 | 2026-08-26 | Share one crash log between both UIs, and stop after a rollback | N/A | Shared crash log between desktop UIs |
| bfaab98e | 2026-08-26 | Fit a longer startup message in the crash dialog | N/A | Crash dialog layout |
| 47980e1f | 2026-08-26 | Check the rollback's own work, and offer a restart when it went well | N/A | Upgrade rollback verification |
| 3ab22a97 | 2026-08-26 | Report the crash log path without the Windows long-path prefix | N/A | Windows long-path prefix in crash log path |
| 8050e11a | 2026-09-06 | Revert SkiaSharp to 3.119.4, matching Avalonia | N/A | SkiaSharp version |
| b0bb60b7 | 2026-09-16 | Improve throttling recovery guidance in apps and docs | HAVE | Re-register guidance: `src/components/LegacyAccountBanner.tsx` tells legacy-registration accounts to sign out/in; licence-denied text says the same (`LicenceFailureText.kt:21-43`); throttle cooldown `DownloadOrchestrator.kt:49`, `:1180`; root cause fixed (40-char serial) |
| 9bd43fae | 2026-09-17 | Fix annoying incorrect 'cloud folder' status in logs | N/A | Windows cloud-folder log status |
| 503904e6 | 2026-11-09 | Fix Linux WebView blank window on Wayland (#2129) (#2130) | N/A | Linux Wayland WebView |

### AppScaffolding / LibationCli / repo infra (Libation)

| sha | date | subject | status | evidence / what to port |
|---|---|---|---|---|
| b4cfd189 | 2025-10-20 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 71552f24 | 2025-10-23 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| f4e7cf34 | 2025-11-01 | Bugfix #1403 : Trash bin actions result in app crashes | N/A | Only bumps AppScaffolding.csproj version (fix itself lives in another commit/batch) |
| 365ac816 | 2025-11-03 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| ba15eb1a | 2025-11-06 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| d47a2595 | 2025-11-10 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 7fe170ac | 2025-11-20 | Fix CLI help tex being squashed to a single column | N/A | CLI help formatting |
| 8a84a083 | 2025-11-23 | Fix removed field | N/A | CLI console progress bar field rename |
| b72e5039 | 2025-11-24 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 9fc5a7d8 | 2025-11-24 | Add liberate option `--license` to use license file. | N/A | CLI `liberate --license <file\|->` debug path (feed get-license output back in). Our pipeline already takes a pre-resolved DownloadPlan (licence and execution separable); no user-facing need in app/server |
| 2bf6f7a4 | 2025-11-24 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| cf571148 | 2025-11-25 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 7852067b | 2025-11-29 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| ad5a9874 | 2025-12-02 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 986dbd67 | 2025-12-03 | Don't throw exceptions from failure to delete db-wal and db-shm files (#1478) | N/A | Desktop startup deletes stale -wal/-shm; we never delete WAL (CLAUDE.md: WAL is live data), nothing to port |
| 5fe6f931 | 2025-12-04 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| bdae155a | 2025-12-11 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| a59c73ca | 2025-12-22 | Add win-arm64 release identfier | N/A | Desktop release identifier (win-arm64) for upgrader |
| 4f44c26b | 2025-12-23 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 2b1ca132 | 2025-12-31 | Prevent migrations from running more than once | N/A | Guard against running desktop post-migration scaffolding twice |
| e3ad4a2c | 2026-01-02 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 042f2e13 | 2026-01-06 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| dc58a101 | 2026-01-08 | Add cli export option to specify Asins | N/A | CLI export --asin filter; we have no library export feature |
| 6df47d4d | 2026-01-12 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| db9c810c | 2026-01-13 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| a43f25db | 2026-01-22 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 946d4779 | 2026-01-28 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| b39e2c3e | 2026-01-30 | Remove progress bar in non interactive mode (#1481) | N/A | CLI progress bar in non-interactive mode |
| 443d1f64 | 2026-01-31 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| eed7f181 | 2026-01-31 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| c7e844a5 | 2026-02-03 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 9fec47e8 | 2026-03-01 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 41e0aa0d | 2026-03-02 | Upgrade checks to include: yes, no, don't know | N/A | Desktop upgrader tri-state version check; our updater is src/utils/versionCheck.ts against GitHub releases |
| 2b0b1ac7 | 2026-03-02 | comment | N/A | Log message wording in version check |
| db4ef4b3 | 2026-03-03 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 73712196 | 2026-03-05 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| bf1e90c3 | 2026-03-05 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 58095f29 | 2026-03-07 | When displaying upgrade notes, exclude <!-- NO-APP --> blocks | N/A | Upgrader release-notes rendering |
| ddef3b64 | 2026-03-11 | Fix naming template links | N/A | Desktop naming-template help links |
| 20c7d721 | 2026-03-12 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 3144506a | 2026-03-17 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 338715d5 | 2026-03-17 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| f159bcdb | 2026-03-26 | 2nd attempt | N/A | Avalonia grid context menu + version bump |
| 0da8af3b | 2026-03-26 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 6efc64b9 | 2026-04-16 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 9d6f0f77 | 2026-04-20 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| d934511c | 2026-05-01 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 5b898dcd | 2026-05-04 | #1732 - fix: `--help`, `-h`, `/?`, `/h`, `/help` | N/A | CLI help-flag parsing |
| 673ff153 | 2026-05-04 | #1732 - new CLI list accounts option | N/A | CLI list-accounts verb (we list accounts in AccountsScreen) |
| 7b1dd649 | 2026-05-04 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 78371e35 | 2026-05-05 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| f330d8be | 2026-05-05 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| bb4a5298 | 2026-05-19 | #1827 - CLI option to liberate single book | N/A | CLI `--id` / targeted run always re-downloads; CLI semantics. App download button on a row is already an explicit per-book request |
| ca52ed4b | 2026-05-19 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 9ee59738 | 2026-05-21 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 0c22b821 | 2026-05-25 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 66233008 | 2026-06-05 | Update AppScaffolding.csproj | N/A | Version bump |
| b2c5ae3c | 2026-06-08 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| d03955a2 | 2026-06-08 | Add Windows installers to release build | N/A | Windows installer build |
| 1547e6be | 2026-06-08 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| a85179f5 | 2026-06-12 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 9ff15a07 | 2026-06-17 | #1881 - Fix Linux in-app upgrades on RHEL/Fedora by selecting .rpm packages instead of .deb when dnf is the native package manager. | N/A | Linux in-app upgrader rpm/deb selection |
| 07c2f2b2 | 2026-07-17 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| e372bae1 | 2026-07-25 | Add donate link to 'About' form | N/A | Donate link in About dialog |
| 2c52513e | 2026-07-25 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| a079752c | 2026-07-28 | incr ver. add contributor @Demoniskk | N/A | Version bump + contributor list |
| f12f5d42 | 2026-08-01 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 680e4863 | 2026-08-01 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 8a61e4d7 | 2026-08-02 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| 3872c10c | 2026-08-02 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| a40e9e7c | 2026-08-09 | release: bump version to 13.7.7 | N/A | Version bump (AppScaffolding.csproj only) |
| f8bd2cee | 2026-08-12 | Log advisory when CLI runs alongside GUI | N/A | CLI warns when GUI running concurrently (desktop single-machine concern) |
| 198d3998 | 2026-08-12 | feat: add CLI command group router | N/A | CLI command-group router |
| a0d1c592 | 2026-08-12 | feat: add ABS command group help | N/A | CLI `abs` group help |
| 5b8e6eae | 2026-08-12 | feat: route ABS upload command | N/A | CLI `abs upload` routing (upload logic is UploadToAudiobookshelf in another batch; server does ABS hand-off itself) |
| fde3c98b | 2026-08-12 | test: cover ABS command dispatch | N/A | CLI dispatch tests |
| 2257cdbb | 2026-08-12 | feat: complete nested CLI help routing | N/A | CLI nested help |
| a9af8a71 | 2026-08-13 | fix(cli): finalize nested command group review | N/A | CLI nested command review fixes |
| 8240d29e | 2026-08-13 | feat(cli): remove legacy abs-upload alias | N/A | CLI alias removal |
| edc73629 | 2026-08-13 | fix(cli): match nested commands case-insensitively | N/A | CLI case-insensitive verbs |
| 80e88cb3 | 2026-08-13 | fix(cli): polish abs group help discoverability and branding | N/A | CLI help branding |
| 031627d4 | 2026-08-14 | refactor(cli): pin the stop message and rename the run loop's helper | N/A | Rename of run-loop helper + test string pin, no behaviour change (per-run limit itself is 562b5634, other batch) |
| cf5903e5 | 2026-08-14 | Bump version to 13.7.8 | N/A | Version bump (AppScaffolding.csproj only) |
| 0aa9cb00 | 2026-08-16 | Heal a search index Lucene cannot open, instead of retrying it as a lock conflict | N/A | Heals corrupt Lucene search index; we have no Lucene index (search is SQL over SQLite) |
| 870b596d | 2026-08-16 | fix(cli): download the PDFs of titles whose audio is already downloaded | DIVERGED | Server: opt-in `backfill.supplements`; an Audible account with no books left to back-fill uses its back-fill slot for one missing PDF at a time (`librisync-server/src/backfill.rs:277`), queue items of kind `supplement` under that account and the normal licence pacing; a PDF already in the folder costs no request. Failed ones retried ≤3 times a day apart; `none` never. Android app: not wired (owner decision 2026-12-18: server only) |
| 209fd3aa | 2026-08-16 | Bump version to 13.7.9 | N/A | Version bump (AppScaffolding.csproj only) |
| 294608d9 | 2026-08-17 | Bump version to 13.7.10 | N/A | Version bump (AppScaffolding.csproj only) |
| 7e89a96f | 2026-08-19 | fix(cli): count only the absent titles a run would have attempted | N/A | CLI reporting: count of absent-from-scan titles skipped; reporting only (the skip rule is d4b5a48b/e97c6825, other batch) |
| 04a7103a | 2026-08-24 | Bump version to 13.7.11 | N/A | Version bump (AppScaffolding.csproj only) |
| e0c780c9 | 2026-08-25 | Make --download-pending the CLI flag, with --not-downloaded as a legacy alias | N/A | CLI flag rename --download-pending |
| c7f68150 | 2026-08-26 | Add marketplaces to Classic and to list-accounts | N/A | Marketplaces UI (WinForms) + list-accounts CLI. Our marketplaces UI is `src/components/MarketplacesCard.tsx` (72927943 row) |
| eca013e7 | 2026-08-26 | Bump version to 14.0.0 | N/A | Version bump (AppScaffolding.csproj only) |
| 635780a4 | 2026-09-02 | Bump version to 14.0.1 | N/A | Version bump (AppScaffolding.csproj only) |
| 014beaf7 | 2026-09-02 | incr ver | N/A | Version bump (AppScaffolding.csproj only) |
| af7a1e8f | 2026-09-06 | Increment version to 14.2 | N/A | Version bump (AppScaffolding.csproj only) |
| f3fe4aa6 | 2026-09-12 | incr ver to 14.2.1 | N/A | Version bump + Mac release notes |
| d926b8b9 | 2026-09-16 | Preserve additional marketplaces in registration recovery guidance | HAVE | c88f112: Sign In Again re-registers in place and keeps the account's extra marketplaces (`src/screens/AccountsScreen.tsx:231-232`); recovery text says so (`LicenceFailureText.kt:8-18`, `src/components/LegacyAccountBanner.tsx:27-38`) and warns that signing out would lose them |
| 9c51b695 | 2026-09-16 | Show additional marketplace recovery advice only when applicable | HAVE | ec89d17 (was N/A): that note only when the account has extra marketplaces (`hasAdditionalMarketplaces`, `LicenceFailureText.kt:33-43`) |
| 2f5b91e5 | 2026-09-16 | incr ver to 14.2.2 | N/A | Version bump (AppScaffolding.csproj only) |
| c99edae0 | 2026-10-26 | Fix liberater pdf command marking book as unliberated (#2088) | N/A | CLI (`liberate --pdf`). Server PDFs: see e97c6825 |
| b2ef92f2 | 2026-10-26 | Update project version to 14.2.4 | N/A | Version bump (AppScaffolding.csproj only) |
| 8003ae6f | 2026-10-27 | Increment Version | N/A | Version bump (AppScaffolding.csproj only) |
| 4d354deb | 2026-11-12 | inc ver alpha1 | N/A | Version bump (AppScaffolding.csproj only) |
| 98a96ae2 | 2026-11-12 | inv ver rc.1 | N/A | Version bump (AppScaffolding.csproj only) |
| 49fdb380 | 2026-11-13 | inc ver | N/A | Version bump (AppScaffolding.csproj only) |
| cc12b394 | 2026-11-18 | fix(cli): add missing ApplicationServices and DataLayer usings in LoginExternalOptions | N/A | Missing `using` build fix in LoginExternalOptions |
| 678e2354 | 2026-11-18 | inc ver | N/A | Version bump (AppScaffolding.csproj only) |
| 449fcc0a | 2026-12-04 | increment version | N/A | Version bump (AppScaffolding.csproj only) |
| f29c19be | 2025-11-13 | Update .gitignore | N/A | Libation repo infra only (.gitignore): docs site/deps/Docker/release index/build |
| 2213f5c8 | 2025-11-13 | Change msaOS updater to get DMGs | N/A | Libation repo infra only (.releaseindex.json): docs site/deps/Docker/release index/build |
| 98d3f855 | 2025-12-15 | install vitepress and configure | N/A | Libation repo infra only (.vitepress package-lock.json package.json): docs site/deps/Docker/release index/build |
| b70f9739 | 2025-12-15 | update .gitignore for vitepress | N/A | Libation repo infra only (.gitignore): docs site/deps/Docker/release index/build |
| 90bb4d91 | 2025-12-15 | fix favicon and logo not visible | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 348ec224 | 2025-12-15 | update package-lock.json | N/A | Libation repo infra only (package-lock.json): docs site/deps/Docker/release index/build |
| 3df8a974 | 2025-12-15 | configure config for clean urls | N/A | Libation repo infra only (.vitepress package-lock.json): docs site/deps/Docker/release index/build |
| 6fa69b60 | 2025-12-15 | rename files | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| d60ec070 | 2025-12-16 | update nav and homepage buttons | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 6961bd72 | 2025-12-16 | rename 'report issues' button to 'issues & requests' and simple installation routes | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 2b6b5d08 | 2025-12-18 | fix nav link increase website width in tablet view | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| f620234e | 2025-12-18 | add docs overview in homepage and in nav bar links | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 03ed8e6b | 2025-12-21 | Migrate from VSTest to MTP | N/A | Libation repo infra only (Directory.Build.props global.json): docs site/deps/Docker/release index/build |
| cf932bd6 | 2025-12-23 | redirect old doc links to new doc links | N/A | Libation repo infra only (.vitepress package-lock.json package.json): docs site/deps/Docker/release index/build |
| 87c2cb6e | 2025-12-24 | add separete section for development related | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 4d47ab3e | 2025-12-25 | update old docs links | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| a29da731 | 2025-12-27 | remove routex packgage | N/A | Libation repo infra only (.vitepress package-lock.json package.json): docs site/deps/Docker/release index/build |
| af1b1a70 | 2026-01-07 | Bump preact from 10.28.0 to 10.28.2 | N/A | Libation repo infra only (package-lock.json): docs site/deps/Docker/release index/build |
| d58f5abe | 2026-01-27 | Add Troubleshooting link to Advanced topics | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| f00951d6 | 2026-02-03 | Update config.js | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 3343ef26 | 2026-02-18 | Update config.js | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 60c532a3 | 2026-02-27 | Bump rollup from 4.53.4 to 4.59.0 | N/A | Libation repo infra only (package-lock.json): docs site/deps/Docker/release index/build |
| ae157a15 | 2026-03-02 | Update .releaseindex.json | N/A | Libation repo infra only (.releaseindex.json): docs site/deps/Docker/release index/build |
| c248bc0a | 2026-03-03 | Break out CLI into its own page | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| ee929881 | 2026-03-05 | #1652: add a homepage widget: download version suggester | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| f9e2af69 | 2026-03-05 | Fix vitepress publish | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 4edc77aa | 2026-03-05 | #1652 - edit widget styling | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 5ff3dc75 | 2026-03-05 | #1652 - widget eidts | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| c983513f | 2026-03-11 | attempt to fix build failures | N/A | Libation repo infra only (global.json): docs site/deps/Docker/release index/build |
| 4eec61a6 | 2026-03-11 | another build fix attempt | N/A | Libation repo infra only (global.json): docs site/deps/Docker/release index/build |
| e8d2ac5c | 2026-04-11 | #1729 added resilience when creating the link to the database file | N/A | Libation Docker DB symlink resilience; not our image |
| 4c212e75 | 2026-04-11 | some refinements | N/A | Libation repo infra only (Docker): docs site/deps/Docker/release index/build |
| 197d645e | 2026-04-13 | #1729 minor docker tweak | N/A | Libation repo infra only (Docker): docs site/deps/Docker/release index/build |
| db1566a3 | 2026-04-22 | This font is too clever with rendering things like `<-` as arrows. Let's just make this page monospace | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 01487690 | 2026-04-23 | Improve mac troubleshooting docs per discoveries in #1694 | N/A | Libation repo infra only (.editorconfig): docs site/deps/Docker/release index/build |
| f6b0765d | 2026-04-27 | Bump postcss from 8.5.6 to 8.5.12 | N/A | Libation repo infra only (package-lock.json): docs site/deps/Docker/release index/build |
| 1e3daa40 | 2026-05-19 | Pin vite 6.4.2 for docs site to resolve Dependabot alert. | N/A | Libation repo infra only (package-lock.json package.json): docs site/deps/Docker/release index/build |
| 721f09a6 | 2026-06-02 | new page for spacial audio info | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 9ef5e958 | 2026-06-03 | Clean up docs | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 60965902 | 2026-06-08 | update backwards compat releaseindex in prep for future changes | N/A | Libation repo infra only (.releaseindex.json): docs site/deps/Docker/release index/build |
| 34805669 | 2026-06-14 | Fix esbuild GHSA-gv7w-rqvm-qjhr by pinning 0.28.1 : Override transitive esbuild to the patched release and add a VitePress esbuild compatibility setting so docs builds keep working with 0.28.x. | N/A | Libation repo infra only (.vitepress package-lock.json package.json): docs site/deps/Docker/release index/build |
| 46dc400b | 2026-06-16 | fix vite vulnerability | N/A | Libation repo infra only (package-lock.json package.json): docs site/deps/Docker/release index/build |
| 15838fb2 | 2026-07-25 | Create CNAME | N/A | Libation repo infra only (CNAME): docs site/deps/Docker/release index/build |
| 123da3c6 | 2026-07-25 | new donate page | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| fd03c1bd | 2026-07-25 | point to new donate page | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 27098534 | 2026-07-25 | add icon to external links on main `/docs/` | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 14937773 | 2026-07-26 | Bump postcss from 8.5.12 to 8.5.23 | N/A | Libation repo infra only (package-lock.json): docs site/deps/Docker/release index/build |
| 43216b29 | 2026-07-28 | Update docs for new Audiobookshelf feature | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| cb1074e7 | 2026-08-02 | Create a symlink to LibationCli to not require the full path for commands | N/A | Libation repo infra only (Dockerfile): docs site/deps/Docker/release index/build |
| c5a88de8 | 2026-08-02 | Use entrypoint instead of cmd to allow the user to supply their own cmd | N/A | Libation repo infra only (Dockerfile): docs site/deps/Docker/release index/build |
| 40b75185 | 2026-08-02 | Support user specified cmd by not entering the loop and running the cmd while still setting up the environment. Also expand documentation and example for the interactive shell. | N/A | Libation repo infra only (Docker): docs site/deps/Docker/release index/build |
| ccc814ce | 2026-08-02 | Ensure .sh files are unix style | N/A | Libation repo infra only (.gitattributes): docs site/deps/Docker/release index/build |
| 2e4c0a10 | 2026-08-02 | Setup libation-master.key when not set via variable | N/A | Libation repo infra only (Docker): docs site/deps/Docker/release index/build |
| 739f1a27 | 2026-08-13 | Document how to test changes in the developer docs | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 69c4f9f0 | 2026-08-16 | docs: document waiting before retrying a refused download | N/A | Docs only for refused-download wait/retry; feature in other batch. Ours: 1 h per-account cooldown, DownloadOrchestrator.kt:48,434 |
| cc50f183 | 2026-08-18 | docs: document the trash bin | N/A | Libation repo infra only (.vitepress): docs site/deps/Docker/release index/build |
| 0cecaad6 | 2026-08-19 | Generate real source links for the built assemblies | N/A | Libation repo infra only (Directory.Build.props): docs site/deps/Docker/release index/build |
| 36207bba | 2026-09-04 | Document experimental device registration and the License Denied workaround. | N/A | Docs only: device-registration profiles + audible-cli import as License Denied workaround. Features triaged in their code batches; we already register as iPhone (CLAUDE.md "Known Audible inconsistency") |
| 53d70d6c | 2026-09-12 | build mac | N/A | Libation repo infra only (Mac release.txt): docs site/deps/Docker/release index/build |
| 24fc8200 | 2026-09-12 | typo | N/A | Libation repo infra only (Mac release.txt): docs site/deps/Docker/release index/build |
| 33ac7b3a | 2026-10-26 | Bump source-map-js from 1.2.1 to 1.2.2 (#2107) | N/A | Libation repo infra only (package-lock.json): docs site/deps/Docker/release index/build |
| 9ab93437 | 2026-10-26 | Update packages | N/A | Libation repo infra only (package-lock.json package.json): docs site/deps/Docker/release index/build |
| 4e1037a8 | 2026-11-12 | Docker: exit promptly on SIGTERM instead of waiting to be killed | N/A | Libation Docker/liberate.sh SIGTERM handling; our server image lives in librisync-server repo |

### Desktop UI / tests / docs paths only (Libation)

| sha | date | subject | status | evidence / what to port |
|---|---|---|---|---|
| 39e9f675 | 2025-08-26 | Fix possible race error on startup with autoscan | N/A | desktop UI |
| fd95ac7a | 2025-10-20 | changes per Mbucari | N/A | desktop UI |
| e8fa3f14 | 2025-10-27 | Bump actions/download-artifact from 5 to 6 | N/A | CI |
| bfbad988 | 2025-10-27 | Bump actions/upload-artifact from 4 to 5 | N/A | CI |
| 8492a7ea | 2025-10-31 | Properly disposed of LibationContext (#1403) | N/A | desktop UI |
| d85e5a0f | 2025-11-03 | Update Advanced.md | N/A | docs |
| a34efb5e | 2025-11-03 | Add multiple image sizes in windows folder icons | N/A | desktop OS packaging |
| dcc5c1c6 | 2025-11-03 | Fix quotes in Libation.desktop Exec command | N/A | desktop OS packaging |
| 017902ab | 2025-11-04 | Click to open libation log file | N/A | desktop UI |
| 683c9842 | 2025-11-04 | Modify script which populates username in webview | N/A | desktop UI |
| ec32ff77 | 2025-11-04 | Fix theme not being applied when changed by the system (#1368) | N/A | desktop UI |
| 01b5c18b | 2025-11-05 | Improve Column Context Menu CheckBox display | N/A | desktop UI |
| f815c5fd | 2025-11-05 | Define context menu in XAML, remove need for reflection | N/A | desktop UI |
| 5f093b06 | 2025-11-05 | Improve Chardonnay setup reliability. | N/A | desktop UI |
| bb0dea3f | 2025-11-06 | Improve EditReplacementChars dialog usability | N/A | desktop UI |
| e2fd88d0 | 2025-11-06 | Improve ScanAccountsDialog usability | N/A | desktop UI |
| 46be5327 | 2025-11-06 | Improve SearchSyntaxDialog | N/A | desktop UI |
| 23d39148 | 2025-11-07 | Update AboutDialog and add recent contributors | N/A | contributor list |
| 8e073800 | 2025-11-10 | Fix BookDetailsDialog crash when changing error status | N/A | desktop UI |
| c2093157 | 2025-11-10 | Add dolby atmos logo for spatial audiobooks | N/A | desktop UI (Atmos logo) |
| 0a171222 | 2025-11-10 | Update Dependency | N/A | dependency bump |
| c61bfb41 | 2025-11-10 | Fix EditQuickFilters not displaying with no filters | N/A | desktop UI |
| e5043dcf | 2025-11-10 | Move button styling to App.xaml | N/A | Avalonia styling |
| 5d2513ec | 2025-11-10 | Improve button display size uniformity. | N/A | desktop UI |
| d16eeea5 | 2025-11-10 | Improve detection of NativeWebDialog crash | N/A | desktop UI |
| a3d181b2 | 2025-11-11 | Fix Primary Screen NRE (#1420) | N/A | desktop UI |
| 9f6d08fc | 2025-11-12 | Update Workflows | N/A | desktop OS packaging |
| d1ce9d5a | 2025-11-14 | Update Mac Workflow | N/A | build/dev scripts |
| c0898a28 | 2025-11-20 | Additional LibationCli documentation | N/A | docs |
| 913019cd | 2025-11-20 | Revert hack workaround for DataGridView error | N/A | desktop UI |
| 75aa17df | 2025-11-20 | Fix winforms STAThread on main | N/A | desktop UI |
| 0f1fc0f1 | 2025-11-21 | Bump apple-actions/import-codesign-certs from 3 to 5 | N/A | CI |
| 85ee0bcd | 2025-11-21 | Bump actions/checkout from 5 to 6 | N/A | CI |
| 022a6e97 | 2025-11-24 | Add error handling for cookies | N/A | desktop UI |
| 2a6cf386 | 2025-11-25 | Fix book details dialog not saving | N/A | desktop UI |
| 530aca4f | 2025-11-29 | Fix MessageBox launch error on macOS | N/A | desktop UI |
| 4bd491f5 | 2025-12-01 | Make winforms book details and search syntax dialogs nonmodal | N/A | desktop UI |
| d48ce397 | 2025-12-02 | Move LibraryCommands.GetCounts() to background thread. | N/A | desktop UI |
| c893bbe5 | 2025-12-03 | Bump apple-actions/import-codesign-certs from 5 to 6 | N/A | CI |
| ea3716f4 | 2025-12-03 | Fix books dialog not saving or updating properly (#1477) | N/A | desktop UI |
| d339dbc9 | 2025-12-05 | Update macOS install instructions. | N/A | docs |
| 9545b3a8 | 2025-12-06 | Invoke MessageBox on UI thread | N/A | desktop UI |
| 01fc7f3f | 2025-12-15 | rename documentation files for simple routing paths and reorganise for better navigation | N/A | docs |
| 7944154e | 2025-12-15 | add icons | N/A | docs |
| b567c38a | 2025-12-15 | update syntax, adjust heading levels, reformat tables, and apply minor text and capitalization fixes across documentation. | N/A | docs |
| c1bd1d98 | 2025-12-15 | make documentation development section in readme concise | N/A | docs |
| e1d45338 | 2025-12-15 | use github syntax for admonitions in homepage | N/A | docs |
| 5e1458cf | 2025-12-15 | Bump actions/download-artifact from 6 to 7 | N/A | CI |
| d5021e4f | 2025-12-15 | Bump actions/upload-artifact from 5 to 6 | N/A | CI |
| 1c55c853 | 2025-12-16 | improve docs | N/A | docs |
| 68846a90 | 2025-12-16 | fix dead links | N/A | docs |
| cbbc45c3 | 2025-12-17 | Add Windows arm64 build | N/A | CI |
| 770adf33 | 2025-12-19 | add gitHub actions workflow for vitePress deployment to gitHub pages. | N/A | CI |
| 442a688b | 2025-12-22 | Update README.md | N/A | docs |
| 1299d91d | 2025-12-22 | Restrict workflow runs to specific paths | N/A | CI |
| b3ce0e0a | 2025-12-22 | Update docker.md | N/A | docs |
| 4dd4a149 | 2025-12-22 | Update docker.md | N/A | docs |
| 200a334f | 2025-12-23 | Bump actions/upload-pages-artifact from 3 to 4 | N/A | CI |
| 6e78145a | 2025-12-23 | Bump actions/configure-pages from 4 to 5 | N/A | CI |
| 315d76e0 | 2025-12-23 | Bump actions/checkout from 5 to 6 | N/A | CI |
| e58e5165 | 2025-12-24 | update readme | N/A | docs |
| a5787773 | 2025-12-24 | fix broken links | N/A | docs |
| c243b9c9 | 2025-12-26 | Add CFBundleShortVersionString to Info.plist | N/A | desktop OS packaging |
| 802ccf25 | 2025-12-26 | Add recent contributors | N/A | contributor list |
| 678c3e6b | 2025-12-27 | add Documentation folder with old pages but with only link to new docs | N/A | docs |
| 29a5c943 | 2025-12-29 | Auto-scroll process queue | N/A | queue auto-scroll UI |
| 7d30a303 | 2025-12-30 | Move viewmodel into UiBase | N/A | better-quality tool refactor |
| e50d8c74 | 2025-12-31 | Add UseWindowsForms to csproj | N/A | dependency bump |
| f6b96fc2 | 2025-12-31 | Add feature to scan for better quality audiobooks | N/A | Widevine/xHE-AAC upgrade tool; Widevine is a stub here |
| 396d2c8a | 2026-01-02 | Address rmcrackan comments and refactor | N/A | better-quality tool refactor |
| cfda0652 | 2026-01-04 | Doc re-directs to include pointers to github sources | N/A | docs |
| 4bd641ee | 2026-01-05 | Improve LocateAudiobooksDialog | N/A | desktop UI |
| af2e89dd | 2026-01-05 | Remove UpgradeNotificationDialog form positioning | N/A | desktop UI |
| 319d547a | 2026-01-06 | Document Pacstall for program installation on Linux | N/A | docs |
| 90e8d035 | 2026-01-06 | add github doc contributor | N/A | contributor list |
| 1514de54 | 2026-01-08 | Add menu option to remove Plus books from Audible | HAVE | 20b876e/8ebb3d3: `remove_plus_title_from_library` (`api/library.rs:1773-1814`, AudibleApi `RemoveItemFromLibraryAsync`), refused unless this account holds the title through Plus; Library → "Remove from Audible Library". Not yet verified live |
| c95dccd2 | 2026-01-11 | Add confirmation dialog when removing books from Audible | HAVE | 8ebb3d3: confirmation alert before the request (`src/screens/LibraryScreen.tsx:1592`) |
| 413da72b | 2026-01-19 | logging typo | N/A | log template typo |
| e9016ace | 2026-01-21 | Make IncludedUntil and LastDownload nulls always sort to bottom | N/A | desktop UI |
| bf0d380d | 2026-01-23 | Add AppImage installation instructions | N/A | docs |
| c6c3b39e | 2026-01-27 | Bug #1578 Adding null checks to the line that's logged with NRE. This bit of code has been untouched for years and is run hundreds of tim... | N/A | desktop UI |
| 807bb56c | 2026-01-27 | Refactor Chardonnay startup to prevent loading library twice. | N/A | desktop UI |
| cb159336 | 2026-01-27 | Enable NTRs on main form and fix resulting warnings. | N/A | desktop nullability cleanup |
| d957d6d5 | 2026-01-27 | Update troubleshooting guide with Hangover app details | N/A | docs |
| e620d0be | 2026-01-28 | remove unneeded coalesce | N/A | desktop UI |
| 5c56e1d3 | 2026-01-30 | Correct small spelling mistake | N/A | desktop UI |
| c43e88d2 | 2026-01-31 | verbose null checking to debug #1578 | N/A | desktop UI |
| 28327efd | 2026-02-18 | Create lucene.md | N/A | docs |
| e6b12914 | 2026-02-18 | Update searching-and-filtering.md | N/A | docs |
| c34342ec | 2026-02-18 | Update index.md | N/A | docs |
| 002bdde4 | 2026-02-18 | Update searching-and-filtering.md | N/A | docs |
| 44fe5b95 | 2026-02-22 | Update lucene.md | N/A | docs |
| a77fe731 | 2026-02-27 | Bump actions/download-artifact from 7 to 8 | N/A | CI |
| a6a9b33d | 2026-02-27 | Bump actions/upload-artifact from 6 to 7 | N/A | CI |
| da3d0573 | 2026-03-02 | Lucene search engine retries to use exponential backoff | N/A | Lucene search engine |
| 5bf1438e | 2026-03-02 | exp bak comments | N/A | Lucene search engine |
| 8dad1041 | 2026-03-02 | fix file encoding | N/A | Lucene search engine |
| 1b12dd04 | 2026-03-03 | document CLI progress bar option | N/A | docs |
| 4e830647 | 2026-03-04 | Bump docker/login-action from 3 to 4 | N/A | CI |
| 72edd1c8 | 2026-03-04 | Bump docker/setup-qemu-action from 3 to 4 | N/A | CI |
| 89ae5709 | 2026-03-05 | Bump docker/setup-buildx-action from 3 to 4 | N/A | CI |
| 70ef1c52 | 2026-03-05 | Bug fix #1657 - error in saving templates | N/A | desktop UI |
| c30a79d9 | 2026-03-05 | Fix release workflow YAML: quote body to avoid < parse error | N/A | CI |
| 07d9fff2 | 2026-03-06 | Bump docker/metadata-action from 5 to 6 | N/A | CI |
| 76d4a440 | 2026-03-06 | Bump docker/build-push-action from 6 to 7 | N/A | CI |
| 28680397 | 2026-03-07 | Add documentation on how to customize replacement characters on CLI | N/A | docs |
| 64c5807d | 2026-03-07 | Update command-line-interface.md | N/A | docs |
| fd35b6dd | 2026-03-07 | Update command-line-interface.md | N/A | docs |
| 6c602286 | 2026-03-10 | First first 2 items in #1668 -- accessibility bugs | N/A | desktop UI |
| 0172c7b8 | 2026-03-11 | add 'linux' to wording | N/A | desktop UI |
| a79da66b | 2026-03-12 | Bug fix #1625 -- fix mac key bindings | N/A | desktop UI |
| 80823bf1 | 2026-03-17 | don't set cookies without values. Attempting to solve #1682 | N/A | desktop UI |
| b5ecff7e | 2026-03-17 | attempt to fix Bundle_MacOS | N/A | build/dev scripts |
| 3f716cd1 | 2026-03-18 | - **Fix:** When `xcrun notarytool submit` failed (e.g. Apple TOS / "sign agreement" required), the job failed immediately and the real er... | N/A | CI |
| 508ea103 | 2026-03-13 | Tests are using empty values for various fields | N/A | test-only, no core change |
| 0960edea | 2026-03-24 | Add contributor: Jo-Be-Co | N/A | contributor list |
| 9e739e48 | 2026-03-25 | #1532 -- issue cleanup. Close stale tickets. Thanks @HenraL ! | N/A | CI |
| 38138d82 | 2026-03-26 | Bump actions/checkout from 4 to 6 | N/A | CI |
| 477d0088 | 2026-03-26 | Bump actions/deploy-pages from 4 to 5 | N/A | CI |
| 1d193673 | 2026-03-27 | Test hardening. Ensure tests check error and warning output to confirm assertions are correctly formulated. | N/A | test-only, no core change |
| dd2bc7c4 | 2026-03-27 | Documentation for TimeSpan. | N/A | docs |
| 2daf2da3 | 2026-03-27 | Test fixes | N/A | test-only, no core change |
| 1def16a1 | 2026-03-27 | Update naming-templates.md | N/A | docs |
| b3a781de | 2026-03-27 | fix tags in templates doc | N/A | docs |
| 1f217b39 | 2026-03-30 | fix escaped html tags | N/A | docs |
| d64fd564 | 2026-03-30 | Bump actions/configure-pages from 5 to 6 | N/A | CI |
| 5c1153e1 | 2026-03-30 | better error messages when webview is the problem. shouldn't appear like a scan error | N/A | desktop UI |
| e4282f01 | 2026-03-31 | remove close issues search link | N/A | licence-denied dialog copy |
| 82135214 | 2026-04-09 | copilot fix to vulnerable nuget pkg | N/A | dependency bump |
| 54765fc1 | 2026-04-10 | Fixed cross-platform problems on region tests | N/A | test-only, no core change |
| f4e61d04 | 2026-04-10 | hardend an commented unit tests for region output | N/A | test-only, no core change |
| 5a0d6268 | 2026-04-10 | Bump actions/github-script from 8 to 9 | N/A | CI |
| 6c552623 | 2026-04-11 | Adding documentation for region and language tags | N/A | docs |
| 550a99ac | 2026-04-13 | Bump softprops/action-gh-release from 2 to 3 | N/A | CI |
| 8bad7d90 | 2026-04-14 | List os and ui tag in documentation | N/A | docs |
| be1eac56 | 2026-04-14 | Bump actions/upload-pages-artifact from 4 to 5 | N/A | CI |
| 65623e8e | 2026-04-15 | Catch WebKit load failures on account login. Wrap the code path that opens NativeWebDialog / WebView for Audible login in a try/catch for... | N/A | desktop UI |
| 63e7f0f4 | 2026-04-15 | Automatic fallback when WebKit is missing. If embedded WebView cannot load, route the same “add account” flow to non-WebView login, so Ar... | N/A | desktop UI |
| af1029f4 | 2026-04-15 | Honor "don't use WebView" for this path | N/A | desktop UI |
| 9ef8dca4 | 2026-04-15 | Document Linux runtime dependency | N/A | docs |
| 475f20b3 | 2026-04-17 | unit tests added for new list operations | N/A | test-only, no core change |
| 650b9c7f | 2026-04-17 | added docs for cmp tag | N/A | docs |
| 4a30acf0 | 2026-04-20 | #1751 - text should always be readable. Allow for user-resizing when it's not the case. | N/A | desktop UI |
| ea33d893 | 2026-04-20 | test added with colons in tag comparison | N/A | test-only, no core change |
| 2b25ced6 | 2026-04-21 | documentation for format-templates | N/A | docs |
| dd8bba95 | 2026-04-21 | fix vitepress/vue syntax | N/A | docs |
| aed2aec3 | 2026-04-21 | Bump apple-actions/import-codesign-certs from 6 to 7 | N/A | CI |
| ca48767c | 2026-04-22 | syntax fixes | N/A | docs |
| 7fb6ea47 | 2026-04-22 | fix `{{` literal | N/A | docs |
| f0c61ec7 | 2026-04-23 | typo | N/A | docs |
| 0c838a48 | 2026-05-04 | Add to linux troubleshooting, per solution in #1199 | N/A | docs |
| ecee08aa | 2026-05-04 | troubleshooting: if UI too small then AVALONIA_GLOBAL_SCALE_FACTOR | N/A | docs |
| 0891fcf2 | 2026-05-04 | Bug fix #1783 : X to clear filter in Chardonnay | N/A | desktop UI |
| 220c9162 | 2026-05-04 | #1786 : win 10+ only | N/A | docs |
| e4daa5b8 | 2026-05-04 | Fix macos bundle build failure | N/A | build/dev scripts |
| 591a6d15 | 2026-05-12 | Account 'export' should be disabled when the account has no keys/tokens | N/A | desktop UI |
| ebce0c07 | 2026-05-15 | Fix Tag_culture_test platform dependency on de-CH NumberGroupSeparator | N/A | test-only, no core change |
| eb4ab597 | 2026-05-15 | Add @CryptoJones to contributor list | N/A | contributor list |
| 1b8840c3 | 2026-05-15 | Avoid default git context refs/pull/*/merge (breaks after PR merge or on some re-runs) | N/A | CI |
| 55b45ae4 | 2026-05-15 | #1811 - fix UI threading | N/A | desktop UI |
| c85c11b2 | 2026-05-18 | #1819 - Better NTFS invalid character note | N/A | docs |
| 0b0d1afc | 2026-05-18 | Fix build failures on non-windows | N/A | desktop build fix, reverted |
| 49e9b0c9 | 2026-05-18 | oops, wrong branch. revert | N/A | revert |
| d1114b41 | 2026-05-18 | sync/async bug fixes | N/A | desktop async/UI-thread fixes |
| d63fabd7 | 2026-05-21 | Download works but queue goes red with Download PDF | N/A | Desktop queue. Our PDF never fails the book (`SupplementOutcome::Failed`, server records it per book) |
| a3f272a4 | 2026-05-22 | #1835 - add log file guidance to FAQ | N/A | build/dev scripts |
| 9ed98cbf | 2026-05-25 | unit test fix: this is always going be a weird test. it's trying to balance machine speed vs long running process -- and test 'unreasonab... | N/A | test-only, no core change |
| b31e7cb8 | 2026-06-02 | better atmos docs | N/A | docs |
| 869917e0 | 2026-06-04 | #1851 - threading bug | N/A | desktop UI-thread marshalling |
| f1a7a837 | 2026-06-04 | CI bug. try upgrading | N/A | dependency bump |
| da000694 | 2026-06-04 | upgrade dependency | N/A | dependency bump |
| c285522a | 2026-06-07 | Add contributor from PR #1854 | N/A | contributor list |
| 9058c736 | 2026-06-08 | yaml bug fix | N/A | CI |
| 74e9cf24 | 2026-06-08 | Fix arm64 Windows zip artifact name in CI matrix | N/A | CI |
| f39cfacc | 2026-06-08 | Fix release artifact pattern for Libation-Classic assets | N/A | CI |
| 20a99c6e | 2026-06-08 | Exclude Docker cache blobs from release artifact download | N/A | CI |
| a25fd35f | 2026-06-08 | Fix release upload path for merge-multiple artifact download | N/A | CI |
| 51fbe73e | 2026-06-08 | make vitepress happy | N/A | docs |
| e3cfe3a8 | 2026-06-08 | Only elevate upgrader when necessary | N/A | desktop OS packaging |
| 81175e54 | 2026-06-08 | The edit targets two problems in the macOS bundle script. | N/A | build/dev scripts |
| 88981745 | 2026-06-17 | updtae troubleshooting doc | N/A | docs |
| fb419550 | 2026-06-19 | Bump actions/checkout from 6 to 7 | N/A | CI |
| 6e4acd80 | 2026-07-14 | Bump actions/setup-node from 6 to 7 | N/A | CI |
| f180430a | 2026-07-16 | Bump actions/setup-dotnet from 5 to 6 | N/A | CI |
| 353a5b88 | 2026-07-17 | Mark macOS app bundle as APPL so Gatekeeper and Homebrew cask audits accept it. Thanks, @m-j-r ! | N/A | contributor list |
| 1117eb37 | 2026-07-25 | edit homepage | N/A | docs |
| 89155e0b | 2026-07-25 | don't live-link localhost | N/A | docs |
| 5c67351a | 2026-07-25 | Document pre-Amazon Audible username login in docs and guided walk-through | N/A | desktop UI |
| e1bede5a | 2026-07-25 | Centralize walkthrough copy/text | N/A | desktop UI |
| b4f7cf42 | 2026-07-25 | Shared walkthrough helpers and constants | N/A | desktop UI |
| 936b307d | 2026-07-25 | Add characterization tests for legacy plaintext AccountsSettings tokens | N/A | test-only, desktop token storage |
| 3e03fad4 | 2026-07-25 | 'welcome to libation' box should appear in windows taskbar | N/A | desktop UI |
| 6268fb03 | 2026-07-28 | Bump actions/stale from 10 to 11 | N/A | CI |
| 6bc82f7c | 2026-07-28 | missing entries in index.md | N/A | docs |
| 31258c79 | 2026-07-31 | Bump docker/login-action from 4 to 4.5.2 | N/A | CI |
| f35530d1 | 2026-08-01 | warn that Windows-encrypted tokens fail in Docker | N/A | docs |
| 961ee337 | 2026-08-01 | Harden docker CI against GHA cache write failures | N/A | CI |
| 636b85f8 | 2026-08-01 | UI: add Settings export for the portable encryption master key | N/A | desktop token master-key export |
| 12875993 | 2026-08-02 | Add missing LOG_LEVEL variable to the env variables table. | N/A | docs |
| a438dfd8 | 2026-08-02 | Offer occational support for docker problems ;:) | N/A | docs |
| 28ce71c1 | 2026-08-02 | Document on how to access or redirect log files from within docker. | N/A | docs |
| 98f657a4 | 2026-08-02 | Correct log file name and remove superfluous spaces. | N/A | docs |
| 00fdd903 | 2026-08-02 | Add @oxivanisher to contributors | N/A | contributor list |
| 5334827c | 2026-08-03 | Bump docker/login-action from 4.5.2 to 4.6.0 | N/A | CI |
| f64824e2 | 2026-08-03 | Document last-resort portable master key as a Docker fallback | N/A | docs |
| c144c20c | 2026-08-06 | bugfix #1914 : fix race when linking podcast episodes under series parents | N/A | desktop grid race |
| e859af02 | 2026-08-09 | docs: add AGENTS.md with Cursor Cloud dev environment instructions | N/A | docs |
| befd1a4c | 2026-08-09 | docs: correct AGENTS.md — AudibleUtilities hang was GNOME Keyring, not network | N/A | docs |
| 5664551b | 2026-08-10 | test: verify orphaned episodes enter the grid | N/A | test-only, grid |
| 3a61cae1 | 2026-08-10 | test: provide grid synchronization context | N/A | test-only, grid |
| 91c00d09 | 2026-08-10 | style: prefer var for local declarations | N/A | test-only, no core change |
| fdb259eb | 2026-08-10 | test: stop unit tests from blocking on the OS secret store | N/A | test-only, no core change |
| 2fb48bfd | 2026-08-10 | docs: correct AGENTS.md guidance on the blocking OS secret store | N/A | docs |
| dc556d61 | 2026-08-11 | Add a color picker which reports its flyout state | N/A | desktop UI |
| cba29d94 | 2026-08-11 | Defer fluent theme reloads while a color picker is open | N/A | desktop UI |
| 44db619c | 2026-08-11 | Add single-book download to context menu and clarify stoplight tooltip | N/A | desktop context menu; app has per-book download |
| f36e302c | 2026-08-12 | docs: fix missing -> in <has series#-> example | N/A | desktop UI |
| 31eb9b5e | 2026-08-12 | test: use platform-safe separator in new template tests | N/A | test-only, no core change |
| 813b5eeb | 2026-08-12 | Guard BackgroundWorker e.Result behind e.Error/e.Cancelled to prevent startup crashes | N/A | desktop UI |
| ac30cb04 | 2026-08-12 | Degrade to an empty, recoverable grid on library load/bind failure | N/A | desktop UI |
| 958a31a3 | 2026-08-12 | test: cover case-insensitive account lookup and single-instance guard | HAVE | Case-insensitive account lookup ported (6ca78b04 row; `storage/accounts.rs:31`). Single-instance guard N/A |
| a5a20dc2 | 2026-08-12 | test: cover repeatable CLI IDs | N/A | test-only, no core change |
| 26e603d9 | 2026-08-13 | docs: document nested Audiobookshelf CLI command | N/A | docs |
| 877912e6 | 2026-08-13 | test: normalize Windows Audiobookshelf scan paths | N/A | test-only, no core change |
| c04b24f7 | 2026-08-13 | Add shared Liberate icon generator to LibationUiBase | N/A | desktop UI |
| 7b0bd603 | 2026-08-13 | Draw WinForms Liberate icons from the shared generator | N/A | desktop UI |
| dcaa42d2 | 2026-08-13 | Draw Avalonia Liberate icons from the shared generator | N/A | desktop UI |
| f278b331 | 2026-08-13 | Test the shared Liberate icon renderings | N/A | test-only, no core change |
| ac4186ac | 2026-08-13 | Show a plus on collapsed series rows, not on expanded ones | N/A | desktop UI |
| 6e4f4bb6 | 2026-08-13 | Add a script that seeds a demo library for manual icon testing | N/A | build/dev scripts |
| 7c21fc6d | 2026-08-13 | Remove the demo library seeding script | N/A | build/dev scripts |
| 99b52103 | 2026-08-13 | Badge Audible Plus titles on the Liberate stoplight icon | N/A | desktop UI |
| c09a08b7 | 2026-08-13 | Test the Audible Plus badge and widen the WinForms Liberate column | N/A | desktop UI |
| 69ab7f1c | 2026-08-13 | Mention Plus in the icon descriptor's cache-key remarks | N/A | desktop UI |
| ee94c6f3 | 2026-08-13 | Separate the Plus badge from the stoplight with a knocked-out rim | N/A | Plus badge icon |
| c5b7f836 | 2026-08-13 | Remove demo library files committed by mistake | N/A | removed stray demo files |
| 71e2cbb2 | 2026-08-13 | Add a script that seeds a demo library for manual icon testing | N/A | build/dev scripts |
| 2eb12a26 | 2026-08-13 | Let the Plus badge overlap the PDF instead of displacing it | N/A | Plus badge icon |
| 3c35e63b | 2026-08-13 | Remove demo library files committed by mistake | N/A | removed stray demo files |
| 325be98b | 2026-08-13 | Fix the solution filename in the dev getting-started guide | N/A | docs |
| b6e0f4b6 | 2026-08-13 | Correct the claim that solution-level dotnet test fails on Linux | N/A | docs |
| 12d499a9 | 2026-08-13 | Seed books absent from the last scan for unavailable-row testing | N/A | build/dev scripts |
| 1652f637 | 2026-08-13 | test(cli): replace obsolete DataTestMethod with TestMethod | N/A | test-only, no core change |
| 59066b71 | 2026-08-14 | feat(limit): add settings UI in both dialogs, throttling suggestion and tests | HAVE | Settings → Daily Auto-Download Limit (`src/screens/SettingsScreen.tsx:71-101`). Not ported: the heuristic "turn the limit on" hint on a denial; we detect `CustomerThrottled` explicitly and cool down (`DownloadOrchestrator.kt:91`, `:1180`) |
| b35276c7 | 2026-08-14 | fix(limit): let newly queued books withdraw a pending Cancel All | SUPERSEDED | Queue-wide cancelAllRequested flag tweak; flag removed entirely by 492d2e9a. |
| f806af96 | 2026-08-14 | fix(queue): explain a multi-book download that queues nothing | N/A | desktop skip-reason messaging |
| d52037c3 | 2026-08-14 | test(queue): cover backup requests that queue nothing | N/A | test-only, queue messaging |
| 28e5ed3b | 2026-08-14 | test(cli): cover the per-run download limit | N/A | test-only, CLI run limit |
| fe927370 | 2026-08-14 | docs: document the per-run download limit | N/A | docs |
| 219abe01 | 2026-08-14 | fix(queue): let Liberate All Episodes report why it queued nothing | N/A | desktop skip-reason messaging |
| 41de40e6 | 2026-08-14 | fix(queue): put the count before the guidance in the skip breakdown | N/A | desktop skip-reason messaging |
| 2cceabb1 | 2026-08-14 | refactor(queue): trim the skip-reason breakdown | N/A | skip-reason refactor |
| 5d2aad04 | 2026-08-16 | docs(faq): add entry about Audible Standard | N/A | docs |
| bc69d6fc | 2026-08-16 | docs(faq): clarify Audible Standard after subscription ends | N/A | docs |
| 4a200c68 | 2026-08-16 | chore: add tippfehlr to the contributors list | N/A | contributor list |
| cacff3c7 | 2026-08-16 | Cover a garbled segments.gen in the search index recovery tests | N/A | Lucene index tests |
| 87e2ea0a | 2026-08-16 | docs: cover both PDF fixes and the cost of dropping <id> from a template | N/A | docs |
| b212c47c | 2026-08-16 | docs: correct how the wait applies to a title's PDF | N/A | docs |
| 4409fb68 | 2026-08-16 | Make the lock conflict test deterministic on Windows | N/A | Lucene index tests |
| 77bbc1b0 | 2026-08-16 | Treat a Windows sharing violation on write.lock as a lock conflict | N/A | Lucene index lock |
| d7a6ef03 | 2026-08-16 | test(pdf): compare paths the way Libation produces them | N/A | test-only, no core change |
| bb55fb40 | 2026-08-16 | Stop the filter box looping on dialogs when the search index is at fault | N/A | Lucene index recovery |
| 6daaf33d | 2026-08-16 | docs: the PDF and log fixes ship in 13.7.10, not 13.7.9 | N/A | docs/test, reverted |
| a297715b | 2026-08-16 | Revert "docs: the PDF and log fixes ship in 13.7.10, not 13.7.9" | N/A | revert of docs/test |
| e90850f1 | 2026-06-21 | Fix thread-safety crash in setLiberatedVisibleMenuItem during parallel downloads | N/A | WinForms thread safety |
| e11186da | 2026-08-12 | Review #1885: keep the machine-specific installer change out of the PR | N/A | build/dev scripts |
| ad590326 | 2026-08-14 | Review #1885: cancel in-flight downloads on abort and disk full | HAVE | Was DIVERGED (audit #4). ff7c527: a write that actually ran out of space pauses every other running download and drops held books, with one notification (`haltQueueForFullDisk`, `DownloadOrchestrator.kt:465`, `:518`), and does not start the next book (`:1725`); a pre-flight refusal refuses only that book. User abort stays per book (sequential engine) |
| 5ca43895 | 2026-08-14 | Fix overlapping controls in the WinForms process queue panel | N/A | desktop UI |
| 9383a045 | 2026-08-14 | Fill available slots when books are queued after the loop starts | N/A | parallel queue dispatch; sequential here |
| e49f4105 | 2026-08-16 | Fix TrackedQueue notification and enumeration under concurrency | N/A | TrackedQueue concurrency; sequential here |
| ac19e9e8 | 2026-08-16 | Make the daily download limit work with a concurrent queue | HAVE | The cap is checked and stamped as each book's licence is requested, reading the limit then (`DownloadOrchestrator.kt:956-962`, `claimAutoLicenceRequest` `:161`). Concurrency parts N/A (Android is sequential) |
| 2b7214e3 | 2026-08-16 | Take a copy of the active books before applying the speed limit | N/A | parallel queue speed limit |
| 524e1ced | 2026-08-16 | Credit SirBiggin and dmatlock171 as contributors | N/A | contributor list |
| d7a794e5 | 2026-08-16 | Pin down TrackedQueue ordering and notifications under concurrency | N/A | test-only, TrackedQueue |
| 381cf307 | 2026-08-16 | Stop the spinner's bound from overwriting the stored concurrency | N/A | concurrency spinner UI |
| 14ec4804 | 2026-08-16 | feat(grid): set a title's PDF status without touching its audiobook | N/A | Desktop grid menu. Server shows the PDF state on the book page (`BookView.pdfStatus`) |
| 383d768f | 2026-08-16 | Lay the queue settings out so they stop colliding | N/A | desktop UI |
| 63778135 | 2026-08-16 | Stack Chardonnay's queue settings so Clear Finished fits | N/A | desktop UI |
| e8d215e5 | 2026-08-17 | Point at Dinah.Core.WindowsDesktop 10.2.3.1 | N/A | dependency bump |
| c11268c6 | 2026-08-17 | fix(test): clear CA1416 platform warnings on the unix file mode calls | N/A | test-only, no core change |
| 1e2c9450 | 2026-08-17 | docs: name the PDF-only control that already existed | N/A | PDF menu doc comment |
| 5beaad04 | 2026-08-17 | Run FileLiberator's tests serially | N/A | test-only, no core change |
| b9aa51cd | 2026-08-17 | Widen the guard so it can see every exception it should | N/A | test-only, log-safety guard |
| 2e49f0dd | 2026-08-17 | docs(faq): use ## for audible standard question | N/A | docs |
| c827b9bb | 2026-08-18 | docs: correct the Smart App Control guidance | N/A | docs |
| cc90740d | 2026-08-18 | docs: fix a garbled sentence in the cloud-sync section | N/A | docs |
| 0efe50b5 | 2026-08-18 | Give Classic a one-line reason that fits its dialog | N/A | desktop upgrader copy |
| bf9b8533 | 2026-08-18 | Seed books in the trash for manual testing | N/A | build/dev scripts |
| b959d878 | 2026-08-18 | Offer a way forward when the library is empty | N/A | desktop empty-library UI |
| bc297330 | 2026-08-18 | Add a script that seeds fake Audible accounts | N/A | build/dev scripts |
| 2aa6d8c0 | 2026-08-18 | Record why demo accounts are identified by id, not a flag | N/A | build/dev scripts |
| cb01b9b3 | 2026-08-18 | Keep pointing at the trash when the library itself is empty | N/A | desktop UI |
| 955c5ca9 | 2026-08-19 | bugfix: show the trash line the first time the library goes empty | N/A | desktop UI |
| d23b87d2 | 2026-08-19 | docs: AGENTS.md was wrong that WinForms cannot build on Linux | N/A | docs |
| 0ca01c33 | 2026-08-19 | theme the new empty-state links and the status bar trash count | N/A | desktop UI |
| 88243825 | 2026-08-19 | seed script: drop the search index so filters find the seeded books | N/A | build/dev scripts |
| afd970c6 | 2026-08-19 | Update MSTest to 4.3.3 | N/A | test-only, no core change |
| a60299ef | 2026-08-19 | fix(queue): wait on a title that needs only its PDF, like any other | DIVERGED | Server: a PDF-only item goes through the same dispatcher gates (cap, spacing, cooldown, hold, window) and title backoff as a book. Android app: not wired (owner decision 2026-12-18: server only) |
| cb8c1b3a | 2026-08-19 | docs: a PDF is the same license request as the audiobook | N/A | docs |
| e9e56182 | 2026-08-20 | Stop abort and disk full from killing the queue loop | HAVE | Was N/A (audit #4): its disk-full half applies. A full disk halts the Android queue once and the engine stays usable for the next manual download (`DownloadOrchestrator.kt:465`, `:1725`); the bad-book dialog part is desktop UI |
| b38e298d | 2026-08-20 | Deliver TrackedQueue notifications in mutation order | N/A | TrackedQueue notification order |
| 0c66a2ed | 2026-08-20 | Drive TrackedQueue ordering through the posted path in tests | N/A | test-only, TrackedQueue |
| 059b817b | 2026-08-20 | Give Chardonnay's queue spinners a row of their own | N/A | desktop UI |
| 5d0ed3af | 2026-08-20 | Make auto-scroll mean the same thing in both UIs | N/A | queue auto-scroll UI |
| d36369b3 | 2026-08-20 | Make Abort mean the run, and stop it taking the queue loop with it | N/A | desktop Abort semantics, parallel |
| 84c6f6fe | 2026-08-20 | Scope cancelAllRequested to the run rather than to the drain | SUPERSEDED | Scope of cancelAllRequested; flag removed entirely by 492d2e9a. |
| 1eddccbe | 2026-08-20 | Bound concurrency by the hard limit and say what the machine will do | DIVERGED | Parallel-download concurrency bound/hint. Android is sequential by design (verified); nothing to port. |
| f816ccf3 | 2026-08-20 | Clear the review nits | N/A | queue review nits |
| 8b166312 | 2026-08-20 | Pin down the dispatch loop with tests | N/A | test-only, dispatch loop |
| 1f38ba8a | 2026-08-20 | Document parallel downloads | N/A | docs |
| b6875591 | 2026-08-21 | Stop the dispatch tests measuring the CI runner instead of the loop | N/A | test-only, dispatch loop |
| 492d2e9a | 2026-08-21 | Cancel the book, not the queue, at the daily download limit | DIVERGED | No book waits at the limit: an auto-download over the cap is refused with a message just before its licence request (`DownloadOrchestrator.kt:958-961`) and a later run takes it, so there is no parked book to cancel and no queue-wide flag |
| 03dab182 | 2026-08-24 | test fix: give the anchored evil-regex row an input that cannot beat the timeout | N/A | test-only, no core change |
| 75f1d753 | 2026-08-24 | fix: counting the visible books can no longer close Libation | N/A | desktop UI |
| 1839eebb | 2026-08-24 | feat: say so when the Books folder is there but cannot be read | HAVE | 20cd5a6: `requireUsableDownloadFolder` (`DownloadOrchestrator.kt:321`, built on `reconcile/DownloadFolder.kt` `open()`) runs before any network work (`:273`, `:856`) |
| edf0d325 | 2026-08-24 | docs: troubleshooting entry for a Books folder that returns I/O errors | N/A | docs |
| df970299 | 2026-08-24 | test: stop asserting on path spelling, which differs on Windows | N/A | test-only, no core change |
| c376af9a | 2026-08-24 | Stop two queue tests racing the notification they assert on | N/A | test-only, dispatch loop |
| 326e48c6 | 2026-08-24 | Deliver queue notifications outside the lock a handler can block behind | N/A | TrackedQueue locking |
| 5e1ac3f9 | 2026-08-24 | Keep the concurrency hint inside the width it has | N/A | concurrency hint UI |
| 76e036fb | 2026-08-24 | Report the abort on the book the user answered for | N/A | desktop bad-book dialog, parallel |
| bb593fe8 | 2026-08-24 | docs(queue): say what auto-scroll actually waits for | N/A | docs |
| aecffc45 | 2026-08-24 | refactor(queue): name the pending helpers, and log a stray completion outside the lock | N/A | TrackedQueue refactor |
| d4248200 | 2026-08-24 | fix(queue): report the books an enqueue added, and where they start | N/A | TrackedQueue Add event |
| 7aecda42 | 2026-08-24 | revert: drop the searching-and-filtering note added with the index repair | N/A | docs |
| 0489be03 | 2026-08-24 | fix: searching a field for a word that names another field | N/A | Lucene query sanitizer |
| 0e6523e0 | 2026-08-24 | fix: a number is only zero-padded when the field it is compared against is | N/A | Lucene query sanitizer |
| cad813e2 | 2026-08-24 | test: cover a book found through Hours, not just LengthInMinutes | N/A | Lucene tests |
| 5c61ebd7 | 2026-08-24 | docs: how to tell a search keyword from the word, and a number from a title | N/A | Lucene docs |
| 59ab3163 | 2026-08-24 | docs: rewrite the Lucene syntax guide around Libation's own fields | N/A | Lucene docs/tests |
| bf017ac2 | 2026-08-24 | fix: restore the LibationWinForms build | N/A | desktop UI |
| b1452dab | 2026-08-24 | ci: fail the Windows build when a publish fails | N/A | CI |
| 1431fd73 | 2026-08-24 | test: cover a title made of digits and punctuation | N/A | Lucene tests |
| 612ec05b | 2026-08-25 | Stop a download-only upgrade notice from starting an install | N/A | desktop upgrader |
| 1ab18f5f | 2026-08-26 | Cover the startup paths that issue #2001 showed were untested | N/A | test-only, no core change |
| c22efa2c | 2026-08-26 | Retrigger CI: Dinah.Core and Dinah.EntityFrameworkCore 10.2.6.1 are now on nuget.org | N/A | empty CI retrigger |
| ebb1d9ff | 2026-08-26 | Retrigger CI: transient corrupted ref assembly on the macOS x64 runner | N/A | empty CI retrigger |
| e1449c9b | 2026-08-26 | Document marketplaces in the docs and the tour | N/A | desktop UI |
| 5f814a55 | 2026-08-26 | Update README.md | N/A | docs |
| 129486ce | 2026-08-31 | Warn if accounts dialog is dirty when user attempts to close it. This includes editing items from the Marketplaces child-dialog | N/A | desktop UI |
| a5a28c9d | 2026-09-05 | Replace ImageSharp dependency with SkiaSharp | N/A | desktop OS packaging |
| bdf55009 | 2026-09-06 | Fix tests and warnings from new deps | N/A | test/dependency fixes |
| cbbd8b79 | 2026-09-06 | Update docs per @MBurari 's fixes | N/A | docs |
| e84a0a12 | 2026-09-06 | "Import library" | N/A | docs |
| 331c07a0 | 2026-09-12 | incl CreativeMetrics contrib from #2039 | N/A | contributor list |
| f5463bb0 | 2026-09-14 | fix unit tests | N/A | test-only, no core change |
| 49082756 | 2026-09-14 | comment | N/A | test-only, no core change |
| cc819b4b | 2026-09-14 | Fix Audiobookshelf PDF upload test setup | N/A | test-only, no core change |
| 2b5d439d | 2026-09-16 | Address trash recovery and regression coverage review follow-ups | N/A | desktop trash UI |
| 13014119 | 2026-09-29 | Update frequently-asked-questions.md (#2085) | N/A | docs |
| e1c52d91 | 2026-10-26 | Bump docker/login-action from 4.6.0 to 4.7.0 (#2113) | N/A | CI |
| f61bbe5b | 2026-10-26 | Fix Linux WebView login hang and User-Agent failure (#2106) (#2108) | N/A | Linux desktop WebView |
| 4ff37cde | 2026-10-26 | Update tests | N/A | test-only, no core change |
| ed9c2cc4 | 2026-10-26 | Fix macOS launch crash from SkiaSharp mismatch and harden crash handler (#2115) (#2116) | N/A | desktop UI |
| f2bdd081 | 2026-10-27 | Add test to pin SkiaSharp version to 3.x | N/A | test-only, no core change |
| 7f37f3a6 | 2026-10-27 | Lock SkiaSharp version range to [3.119.4, 4.0.0) and document CI compatibility test (#2115) (#2122) | N/A | desktop UI |
| 2bf94052 | 2026-11-12 | Bump docker/login-action from 4.7.0 to 4.8.0 (#2142) | N/A | CI |
| 61e6db59 | 2026-11-12 | CI: use pull_request_target in exempt-creators workflow so fork PRs can be labeled | N/A | CI |
| 8cc9da4f | 2026-11-13 | Test unencrypted downloads against a truncating local server | HAVE | 20cd5a6: the shared `fetch_resumable` fails a short body ("connection closed early", `pipeline/download.rs:576`) and keeps the partial, in both engines; Android also checks a plain file's size before saving (`requireCompleteDownload`) |
| d66e4475 | 2026-11-13 | Docs: document pre-release downgrade LastDownloadedVersion fix in troubleshoot.md | N/A | docs |
| cc75b348 | 2026-11-14 | Docker: don't move latest to pre-release images | N/A | CI |
| e36ed857 | 2026-11-17 | fix(avalonia): pass bool x:True instead of string for NTFS preset CommandParameter (#2095) | N/A | desktop UI |
| deb83d13 | 2026-11-18 | Explain audible:// sign-in links instead of ignoring them | DIVERGED | audible:// 'sign in with Audible username' link in Android sign-in page. We register as iPhone and have no pre-amazon (username) locales (grep pre-amazon/pre_amazon in rust-core: none); `LoginScreen.tsx` has no prefill script. Nothing to port unless username accounts are supported. |
| 8ce9833c | 2026-11-18 | fix(ci): prevent Windows installer from bundling the release zip | N/A | build/dev scripts |
| 4f7b7099 | 2026-12-02 | Keep '-' in Linux prerelease .deb/.rpm filenames (#2199) | N/A | build/dev scripts |
| ff5cb375 | 2026-12-03 | CI: switch exempt-creators back to pull_request and skip fork PRs | N/A | CI |
