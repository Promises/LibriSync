/**
 * Types for the LibriSync Server HTTP API (v1), as the app sees it in connected mode.
 *
 * Mirrored from `server/API.md` and `server/CONNECTED_MODE.md` — those are the
 * contract; keep these in step with them. JSON keys are camelCase, timestamps are
 * RFC 3339 UTC strings, ids are strings.
 */

/** The stores a server can hold accounts for (`librivox` is the server's shelf of free books). */
export type ServerProviderId = 'audible' | 'librofm' | 'chirp' | 'audiobooksdotcom' | 'librivox';

/** `{ total, page, pageSize, items }` — every paged list endpoint. `page` is 1-based. */
export interface Page<T> {
  total: number;
  page: number;
  pageSize: number;
  items: T[];
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/**
 * Machine codes the server sends in `{"error": …}`, plus two the client produces itself:
 * `network` (no response: offline, DNS, refused, TLS) and `timeout`.
 */
export type ServerErrorCode =
  | 'unauthorized'
  | 'forbidden'
  | 'not_found'
  | 'invalid_input'
  | 'conflict'
  | 'setup_required'
  | 'license_throttled'
  | 'account_cooldown'
  | 'provider_error'
  | 'not_on_server'
  /** `409` on API-key pairing: the server's limit of key-paired devices is reached. */
  | 'too_many_devices'
  /** `403` on a locked-down (demo) server: forcing, big batches and changes are refused. */
  | 'locked_down'
  | 'internal'
  | 'network'
  | 'timeout'
  | (string & {});

// ---------------------------------------------------------------------------
// Devices and pairing
// ---------------------------------------------------------------------------

export interface DeviceView {
  id: string;
  name: string;
  platform: string;
  createdAt: string;
  lastSeen: string | null;
}

/** `POST /devices/pair` → the device token, returned once. */
export interface PairResponse {
  deviceId: string;
  token: string;
}

/** One "server + phone" request from this device (`GET /devices/me/wants`). */
export interface DeviceWant {
  bookId: string;
  addedAt: string;
  /** The server has the book: the phone can pull it. */
  ready: boolean;
  /** The book's `BookView.status`; null once it has left the server's library. */
  serverStatus: BookStatus | null;
}

// ---------------------------------------------------------------------------
// Health and system
// ---------------------------------------------------------------------------

export interface SystemStatus {
  version: string;
  startTime: string;
  configDir: string;
  libraryDir: string;
  ffmpegVersion: string | null;
  isDocker: boolean;
  os: string;
  accounts: number;
  books: number;
  downloaded: number;
  queued: number;
  /** LIBRISYNC_LOCKDOWN: changes need the web UI admin; this key/device is limited. */
  lockdown?: boolean;
}

export type HealthLevel = 'ok' | 'notice' | 'warning' | 'error';

/**
 * `source`: `'ffmpeg' | 'libraryDir' | 'disk' | 'downloads' | 'account:<id>' |
 * 'notifications' | 'database'`.
 */
export interface HealthItem {
  source: string;
  type: HealthLevel;
  message: string;
}

// ---------------------------------------------------------------------------
// Providers and accounts
// ---------------------------------------------------------------------------

/** `none`: no sign-in (LibriVox). */
export type LoginMethod = 'deviceCode' | 'externalBrowser' | 'credentials' | 'none';

export interface ProviderInfo {
  id: ServerProviderId;
  name: string;
  loginMethods: LoginMethod[];
  /** Audible only; empty otherwise. */
  locales: { code: string; name: string }[];
  formats: ('m4b' | 'mp3')[];
}

export interface SyncResult {
  ok: boolean;
  added: number;
  updated: number;
  total: number;
  message: string | null;
}

export interface AccountView {
  /** `Accounts.account_id`. URL-encode it in paths (Audible ids contain `:`). */
  id: string;
  provider: ServerProviderId;
  name: string;
  /** Audible country code. */
  locale: string | null;
  /** Included in scheduled sync. */
  enabled: boolean;
  autoDownloadNew: boolean;
  backfill: boolean;
  /** A sync is running now. */
  syncing: boolean;
  lastSync: string | null;
  nextSync: string | null;
  lastSyncResult: SyncResult | null;
  bookCount: number;
  downloadedCount: number;
  /** Audible licence cooldown. */
  cooldownUntil: string | null;
  cooldownReason: string | null;
  licencesLast24h: number;
  /** null for DRM-free providers. */
  dailyLicenceCap: number | null;
  authStatus: 'ok' | 'expired' | 'unknown';
}

export interface AccountPatch {
  enabled?: boolean;
  autoDownloadNew?: boolean;
  backfill?: boolean;
}

export interface DeviceCodeSession {
  sessionId: string;
  status: 'pending' | 'registered' | 'expired' | 'error';
  /** Show big: "ABC12". */
  publicCode: string;
  /** `https://www.amazon.{tld}/code`. */
  verificationUrl: string;
  expiresAt: string;
  /** Set once `registered`. */
  account: AccountView | null;
  /** Set on `error`. */
  message: string | null;
}

export interface ExternalLoginSession {
  sessionId: string;
  url: string;
}

// ---------------------------------------------------------------------------
// Books
// ---------------------------------------------------------------------------

/**
 * `excluded`: an Audible Plus catalogue title that would otherwise be `wanted`, while
 * the server's `audible.includePlusCatalog` is off.
 */
export type BookStatus =
  | 'downloaded'
  | 'queued'
  | 'downloading'
  | 'wanted'
  | 'excluded'
  | 'cooldown'
  | 'failed'
  | 'skipped';

export interface BookView {
  /** `Books.audible_product_id` (asin / `chirp_<id>` / `librivox_<id>` / isbn) — the phone's product id too. */
  id: string;
  provider: ServerProviderId;
  /** Owning (server) account ids. */
  accounts: string[];
  title: string;
  subtitle: string | null;
  authors: string[];
  narrators: string[];
  series: string | null;
  seriesSequence: string | null;
  coverUrl: string | null;
  lengthMinutes: number;
  releaseDate: string | null;
  purchaseDate: string | null;
  addedAt: string;
  status: BookStatus;
  /** Audible Plus catalogue title. */
  plusCatalog: boolean;
  /** Relative to the server's library dir. */
  outputPath: string | null;
  format: 'm4b' | 'mp3' | null;
  downloadedAt: string | null;
  lastError: string | null;
  backoffUntil: string | null;
  /** Paired devices that want it on their phone ("server + phone"). */
  wantedBy: { deviceId: string; name: string }[];
}

export type HistoryEvent =
  | 'bookAdded'
  | 'grab'
  | 'download'
  | 'downloadFailed'
  | 'licenceDenied'
  | 'licenceThrottled'
  | 'syncCompleted'
  | 'syncFailed'
  | 'accountAdded'
  | 'accountRemoved'
  | 'authExpired';

export interface HistoryItem {
  id: number;
  time: string;
  event: HistoryEvent;
  accountId: string | null;
  bookId: string | null;
  title: string | null;
  message: string;
  data: Record<string, unknown> | null;
}

/** `GET /books/{id}`. */
export interface BookDetail extends BookView {
  description: string;
  history: HistoryItem[];
}

export type BookSort = 'title' | 'author' | 'added' | 'purchased' | 'released';
export type SortDirection = 'asc' | 'desc';

/** Query for `GET /books`. Omitted fields take the server's defaults (`added desc`). */
export interface BookQuery {
  /** 1-based. */
  page?: number;
  /** Default 50, max 500. */
  pageSize?: number;
  search?: string;
  provider?: ServerProviderId;
  /** A server account id. */
  account?: string;
  /** Sent as a comma list. */
  status?: BookStatus[];
  sort?: BookSort;
  dir?: SortDirection;
}

/** `POST /books/download`. */
export interface BulkDownloadResult {
  queued: number;
  skipped: { id: string; reason: string }[];
}

/** `GET /books/{id}/files`. */
export interface BookFiles {
  format: 'm4b' | 'mp3';
  files: { name: string; size: number }[];
}

// ---------------------------------------------------------------------------
// Queue
// ---------------------------------------------------------------------------

export type QueueState =
  | 'queued'
  | 'waiting'
  | 'planning'
  | 'running'
  | 'completed'
  | 'failed'
  | 'cancelled';

export interface QueueItem {
  id: string;
  bookId: string;
  accountId: string;
  provider: ServerProviderId;
  title: string;
  authors: string[];
  priority: 'manual' | 'new' | 'backfill';
  state: QueueState;
  /** "Licence budget: next slot 14:20", "Account cooldown until …". */
  waitingReason: string | null;
  notBefore: string | null;
  stage:
    | 'downloading'
    | 'decrypting'
    | 'extracting'
    | 'joining'
    | 'validating'
    | 'encoding'
    | 'finalizing'
    | null;
  part: number | null;
  parts: number | null;
  bytesDone: number | null;
  bytesTotal: number | null;
  bytesPerSec: number | null;
  /** 0..1 overall estimate. */
  progress: number | null;
  attempts: number;
  error: string | null;
  createdAt: string;
  startedAt: string | null;
  finishedAt: string | null;
}
