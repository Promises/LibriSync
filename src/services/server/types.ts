/**
 * STUB (UI branch) — the plumbing branch owns the real file; take theirs on merge.
 *
 * Types mirrored from server/API.md and server/CONNECTED_MODE.md.
 */

export type ServerProviderId = 'audible' | 'librofm' | 'chirp';

export type Paged<T> = { total: number; page: number; pageSize: number; items: T[] };

export type SystemStatus = {
  version: string; startTime: string; configDir: string; libraryDir: string;
  ffmpegVersion: string | null; isDocker: boolean; os: string;
  accounts: number; books: number; downloaded: number; queued: number;
};

export type HealthItem = { source: string; type: 'ok' | 'notice' | 'warning' | 'error'; message: string };

export type ProviderInfo = {
  id: ServerProviderId;
  name: string;
  loginMethods: ('deviceCode' | 'externalBrowser' | 'credentials')[];
  locales: { code: string; name: string }[];
  formats: ('m4b' | 'mp3')[];
};

export type AccountView = {
  id: string;
  provider: ServerProviderId;
  name: string;
  locale: string | null;
  enabled: boolean;
  autoDownloadNew: boolean;
  backfill: boolean;
  syncing: boolean;
  lastSync: string | null; nextSync: string | null;
  lastSyncResult: { ok: boolean; added: number; updated: number; total: number; message: string | null } | null;
  bookCount: number; downloadedCount: number;
  cooldownUntil: string | null;
  cooldownReason: string | null;
  licencesLast24h: number; dailyLicenceCap: number | null;
  authStatus: 'ok' | 'expired' | 'unknown';
};

export type AccountPatch = { enabled?: boolean; autoDownloadNew?: boolean; backfill?: boolean };

export type DeviceCodeSession = {
  sessionId: string;
  status: 'pending' | 'registered' | 'expired' | 'error';
  publicCode: string;
  verificationUrl: string;
  expiresAt: string;
  account: AccountView | null;
  message: string | null;
};

export type BookStatus =
  | 'downloaded' | 'queued' | 'downloading' | 'wanted' | 'excluded' | 'cooldown' | 'failed' | 'skipped';

export type BookView = {
  id: string;
  provider: ServerProviderId;
  accounts: string[];
  title: string; subtitle: string | null;
  authors: string[]; narrators: string[];
  series: string | null; seriesSequence: string | null;
  coverUrl: string | null;
  lengthMinutes: number;
  releaseDate: string | null; purchaseDate: string | null; addedAt: string;
  status: BookStatus;
  plusCatalog: boolean;
  outputPath: string | null;
  format: 'm4b' | 'mp3' | null;
  downloadedAt: string | null;
  lastError: string | null;
  backoffUntil: string | null;
};

export type HistoryItem = {
  id: number; time: string; event: string;
  accountId: string | null; bookId: string | null; title: string | null;
  message: string; data: Record<string, unknown> | null;
};

export type BookDetail = BookView & { description: string; history: HistoryItem[] };

export type BookSort = 'title' | 'author' | 'added' | 'purchased' | 'released';

export type BookQuery = {
  page?: number;
  pageSize?: number;
  search?: string;
  provider?: ServerProviderId;
  account?: string;
  status?: BookStatus[];
  sort?: BookSort;
  dir?: 'asc' | 'desc';
};

export type QueueItem = {
  id: string; bookId: string; accountId: string; provider: ServerProviderId;
  title: string; authors: string[];
  priority: 'manual' | 'new' | 'backfill';
  state: 'queued' | 'waiting' | 'planning' | 'running' | 'completed' | 'failed' | 'cancelled';
  waitingReason: string | null;
  notBefore: string | null;
  stage: string | null;
  part: number | null; parts: number | null;
  bytesDone: number | null; bytesTotal: number | null; bytesPerSec: number | null;
  progress: number | null;
  attempts: number;
  error: string | null;
  createdAt: string; startedAt: string | null; finishedAt: string | null;
};

export type BulkDownloadResult = { queued: number; skipped: { id: string; reason: string }[] };

export type DeviceView = { id: string; name: string; platform: string; createdAt: string; lastSeen: string | null };

export type Want = { bookId: string; addedAt: string; ready: boolean; serverStatus: BookStatus };

/** Any non-2xx from the server: `{ error, message, field? }` plus the HTTP status. */
export class ServerApiError extends Error {
  constructor(
    public status: number,
    public error: string,
    message: string,
    public field?: string,
  ) {
    super(message);
    this.name = 'ServerApiError';
  }
}
