/**
 * Typed HTTP client for a LibriSync Server, authenticated as this device
 * (`Authorization: Bearer <device token>`).
 *
 * One instance per connection — get it from `useServer().client` or
 * `getServerClient()` (connection.ts) rather than building one with a token by hand.
 * Every failure surfaces as a {@link ServerApiError}, including transport failures
 * (`error: 'network'`, `status: 0`) and timeouts (`error: 'timeout'`).
 */
import type {
  AccountPatch,
  AccountView,
  BookDetail,
  BookFiles,
  BookQuery,
  BookView,
  BulkDownloadResult,
  DeviceCodeSession,
  DeviceView,
  DeviceWant,
  ExternalLoginSession,
  HealthItem,
  Page,
  ProviderInfo,
  QueueItem,
  ServerErrorCode,
  ServerProviderId,
  SystemStatus,
} from './types';

const DEFAULT_TIMEOUT_MS = 15_000;

/** A non-2xx answer from the server, or no answer at all. */
export class ServerApiError extends Error {
  /** HTTP status; 0 when no response arrived (network failure or timeout). */
  readonly status: number;
  /** The server's machine code (`unauthorized`, `not_on_server`, …), or `network` / `timeout`. */
  readonly error: ServerErrorCode;
  /** On `400 invalid_input`, the dotted path of the field at fault. */
  readonly field?: string;

  constructor(status: number, error: ServerErrorCode, message: string, field?: string) {
    super(message);
    this.name = 'ServerApiError';
    this.status = status;
    this.error = error;
    this.field = field;
  }

  /** The device token was refused: the device was revoked on the server. */
  get isAuthError(): boolean {
    return this.status === 401;
  }

  /** No response — the server is unreachable from here, or too slow. */
  get isNetworkError(): boolean {
    return this.status === 0;
  }
}

interface RequestOptions {
  query?: Record<string, string | number | boolean | undefined>;
  body?: unknown;
  timeoutMs?: number;
}

function queryString(query: RequestOptions['query']): string {
  if (!query) return '';
  const parts = Object.entries(query)
    .filter(([, value]) => value !== undefined && value !== '')
    .map(([key, value]) => `${encodeURIComponent(key)}=${encodeURIComponent(String(value))}`);
  return parts.length > 0 ? `?${parts.join('&')}` : '';
}

const segment = encodeURIComponent;

/**
 * Normalise a server URL the way the Rust provider does: trimmed, http(s) only, path
 * kept (`https://host/librisync` behind a reverse proxy), no query or fragment, no
 * trailing slash. Returns null for anything that isn't a usable base URL.
 */
export function normalizeServerUrl(raw: string): string | null {
  const trimmed = raw.trim().replace(/\/+$/, '');
  if (!/^https?:\/\/[^/?#\s]+/i.test(trimmed)) return null;
  return trimmed.replace(/[?#].*$/, '').replace(/\/+$/, '');
}

/** `fetch` with a timeout, mapping transport failures to {@link ServerApiError}. */
async function fetchWithTimeout(url: string, init: RequestInit, timeoutMs: number): Promise<Response> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    return await fetch(url, { ...init, signal: controller.signal });
  } catch (error) {
    if (controller.signal.aborted) {
      throw new ServerApiError(0, 'timeout', 'The LibriSync Server took too long to answer.');
    }
    const detail = error instanceof Error ? error.message : String(error);
    throw new ServerApiError(0, 'network', `Couldn't reach the LibriSync Server (${detail}).`);
  } finally {
    clearTimeout(timer);
  }
}

async function errorFrom(response: Response): Promise<ServerApiError> {
  let body: { error?: string; message?: string; field?: string } = {};
  try {
    body = await response.json();
  } catch {
    // A proxy's HTML error page, or no body at all.
  }
  const code = body.error || (response.status === 401 ? 'unauthorized' : 'internal');
  const message = body.message || `The LibriSync Server answered ${response.status}.`;
  return new ServerApiError(response.status, code, message, body.field);
}

/**
 * `GET /ping` without credentials — whether a LibriSync Server answers at `serverUrl`.
 * For the pairing screen's "check this URL" step.
 */
export async function pingServer(serverUrl: string, timeoutMs = 5_000): Promise<boolean> {
  const base = normalizeServerUrl(serverUrl);
  if (!base) return false;
  try {
    const response = await fetchWithTimeout(`${base}/ping`, { method: 'GET' }, timeoutMs);
    return response.ok;
  } catch {
    return false;
  }
}

export class ServerClient {
  readonly baseUrl: string;
  private readonly token: string;

  constructor(baseUrl: string, token: string) {
    const normalized = normalizeServerUrl(baseUrl);
    if (!normalized) throw new ServerApiError(0, 'invalid_input', `Not a server URL: ${baseUrl}`);
    this.baseUrl = normalized;
    this.token = token;
  }

  /** Headers for an authenticated request made outside this client (e.g. `<Image>`). */
  get authHeaders(): Record<string, string> {
    return { Authorization: `Bearer ${this.token}` };
  }

  private async request<T>(method: string, path: string, options: RequestOptions = {}): Promise<T> {
    const headers: Record<string, string> = { ...this.authHeaders, Accept: 'application/json' };
    let body: string | undefined;
    if (options.body !== undefined) {
      headers['Content-Type'] = 'application/json';
      body = JSON.stringify(options.body);
    }

    const response = await fetchWithTimeout(
      `${this.baseUrl}/api/v1${path}${queryString(options.query)}`,
      { method, headers, body },
      options.timeoutMs ?? DEFAULT_TIMEOUT_MS,
    );
    if (!response.ok) throw await errorFrom(response);
    if (response.status === 204) return undefined as T;

    const text = await response.text();
    return (text ? JSON.parse(text) : undefined) as T;
  }

  // --- Devices --------------------------------------------------------------

  /** This device, as the server knows it — verifies the token. */
  me(): Promise<DeviceView> {
    return this.request('GET', '/devices/me');
  }

  getWants(): Promise<DeviceWant[]> {
    return this.request('GET', '/devices/me/wants');
  }

  /**
   * Want a book on this phone; with `queueOnServer`, also queue it on the server. A
   * refused queueing (`409 account_cooldown` unless `force`) records no want.
   */
  addWant(bookId: string, queueOnServer: boolean, force = false): Promise<DeviceWant> {
    return this.request('POST', '/devices/me/wants', {
      body: force ? { bookId, queueOnServer, force } : { bookId, queueOnServer },
    });
  }

  removeWant(bookId: string): Promise<void> {
    return this.request('DELETE', `/devices/me/wants/${segment(bookId)}`);
  }

  // --- System ---------------------------------------------------------------

  systemStatus(): Promise<SystemStatus> {
    return this.request('GET', '/system/status');
  }

  health(): Promise<HealthItem[]> {
    return this.request('GET', '/health');
  }

  providers(): Promise<ProviderInfo[]> {
    return this.request('GET', '/providers');
  }

  /** Active queue items, in the order the server will take them. */
  queue(): Promise<QueueItem[]> {
    return this.request('GET', '/queue');
  }

  // --- Books ----------------------------------------------------------------

  listBooks(query: BookQuery = {}): Promise<Page<BookView>> {
    return this.request('GET', '/books', {
      query: {
        page: query.page,
        pageSize: query.pageSize,
        search: query.search,
        provider: query.provider,
        account: query.account,
        status: query.status && query.status.length > 0 ? query.status.join(',') : undefined,
        sort: query.sort,
        dir: query.dir,
      },
    });
  }

  getBook(id: string): Promise<BookDetail> {
    return this.request('GET', `/books/${segment(id)}`);
  }

  /**
   * Queue one book on the server at manual priority. `force` bypasses the daily licence
   * cap and an account cooldown; without it a cooling-down account answers
   * `409 account_cooldown`.
   */
  downloadBook(id: string, force = false): Promise<QueueItem> {
    return this.request('POST', `/books/${segment(id)}/download`, { body: force ? { force } : {} });
  }

  downloadBooks(ids: string[]): Promise<BulkDownloadResult> {
    return this.request('POST', '/books/download', { body: { ids } });
  }

  /** The audio files of a book the server has; `404` if it doesn't. */
  bookFiles(id: string): Promise<BookFiles> {
    return this.request('GET', `/books/${segment(id)}/files`);
  }

  /** An `<Image source>` for the server's cached cover. */
  coverSource(id: string): { uri: string; headers: Record<string, string> } {
    return { uri: `${this.baseUrl}/api/v1/books/${segment(id)}/cover`, headers: this.authHeaders };
  }

  // --- Accounts -------------------------------------------------------------

  listAccounts(): Promise<AccountView[]> {
    return this.request('GET', '/accounts');
  }

  getAccount(id: string): Promise<AccountView> {
    return this.request('GET', `/accounts/${segment(id)}`);
  }

  updateAccount(id: string, patch: AccountPatch): Promise<AccountView> {
    return this.request('PATCH', `/accounts/${segment(id)}`, { body: patch });
  }

  /** Remove an account from the server; `deregister` also deregisters the Audible device. */
  deleteAccount(id: string, deregister = false): Promise<void> {
    return this.request('DELETE', `/accounts/${segment(id)}`, {
      query: deregister ? { deregister: true } : undefined,
    });
  }

  /** Start a sync now (`202`). */
  syncAccount(id: string): Promise<void> {
    return this.request('POST', `/accounts/${segment(id)}/sync`);
  }

  clearCooldown(id: string): Promise<AccountView> {
    return this.request('POST', `/accounts/${segment(id)}/clear-cooldown`);
  }

  // --- Sign-in flows (sessions live 15 min on the server) -------------------

  /** Audible device-code sign-in: show `publicCode`, open `verificationUrl`, then poll. */
  startDeviceCodeLogin(locale: string): Promise<DeviceCodeSession> {
    return this.request('POST', '/login/audible/device-code', { body: { locale } });
  }

  /** Poll every 3–5 s until `status` leaves `pending`. */
  pollDeviceCodeLogin(sessionId: string): Promise<DeviceCodeSession> {
    return this.request('GET', `/login/audible/device-code/${segment(sessionId)}`);
  }

  cancelDeviceCodeLogin(sessionId: string): Promise<void> {
    return this.request('DELETE', `/login/audible/device-code/${segment(sessionId)}`);
  }

  /** Audible external-browser sign-in (fallback): open `url`, then submit where it ended up. */
  startExternalLogin(locale: string): Promise<ExternalLoginSession> {
    return this.request('POST', '/login/audible/external', { body: { locale } });
  }

  submitExternalLogin(sessionId: string, responseUrl: string): Promise<AccountView> {
    return this.request('POST', `/login/audible/external/${segment(sessionId)}`, {
      body: { responseUrl },
      // The server registers the device with Amazon before answering.
      timeoutMs: 60_000,
    });
  }

  /** Email + password stores (Libro.fm, Chirp, Audiobooks.com). */
  credentialsLogin(
    provider: Extract<ServerProviderId, 'librofm' | 'chirp' | 'audiobooksdotcom'>,
    email: string,
    password: string,
  ): Promise<AccountView> {
    return this.request('POST', '/login/credentials', {
      body: { provider, email, password },
      timeoutMs: 60_000,
    });
  }
}
