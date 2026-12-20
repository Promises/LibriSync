/**
 * The phone's connection to a LibriSync Server (connected mode,
 * server/CONNECTED_MODE.md): pairing, disconnecting, and the one predicate every
 * phone-side sync path consults, {@link isStandalonePaused}.
 *
 * Where the connection lives:
 *  - SecureStore: the server URL and device token (the credentials), and the
 *    connection's non-secret details (device id/name, server version);
 *  - the `Accounts` table: a `librisync` pseudo-account holding the same credentials,
 *    so `enqueueProviderDownload('librisync', …)` and the native wants worker find them
 *    the way they find every provider's. It is hidden from store lists
 *    (`isStoreAccount`);
 *  - native SharedPreferences (`setServerConnection`): which account is connected, so
 *    the native sync / auto-download workers stand down and the wants worker runs.
 *
 * Pairing with the server's API key uses the key for that one request: it is passed to
 * the Rust provider and never stored, logged or kept in the account.
 */
import { Platform } from 'react-native';
import * as SecureStore from 'expo-secure-store';
import {
  getAccount,
  getServerConnectionAccountId,
  initializeDatabase,
  providerLogin,
  saveAccount,
  setServerConnection,
} from '../../../modules/expo-rust-bridge';
import type { Account } from '../../../modules/expo-rust-bridge';
import { getDatabasePath } from '../../utils/appPaths';
import { isServerModeEnabled } from '../../config/serverMode';
import { ServerClient, normalizeServerUrl } from './client';

const SERVER_URL_KEY = 'librisync_server_url';
const DEVICE_TOKEN_KEY = 'librisync_device_token';
const CONNECTION_KEY = 'librisync_connection';

export interface ServerConnection {
  /** Normalised base URL, no trailing slash. */
  serverUrl: string;
  /** The server's id for this phone. */
  deviceId: string;
  /** The pseudo-account's `Accounts.account_id`: `librisync:<deviceId>`. */
  accountId: string;
  /** The name this phone paired under. */
  deviceName: string;
  /** From `/system/status` at pairing time; null if it couldn't be read. */
  serverVersion: string | null;
  connectedAt: string;
}

/** What a `librisync://pair?url=…&code=…` link carries. */
export interface PairingLink {
  serverUrl: string;
  code: string;
}

export interface PairOptions {
  /** Shown on the server's device list. Defaults to the phone's model name. */
  deviceName?: string;
}

/** Fields stored with the connection (everything but the token). */
type StoredConnection = Omit<ServerConnection, 'serverUrl'>;

let cached: { connection: ServerConnection | null; token: string | null } | undefined;
const listeners = new Set<(connection: ServerConnection | null) => void>();

function notify(connection: ServerConnection | null) {
  for (const listener of listeners) listener(connection);
}

/** Be told when the phone connects or disconnects. Returns the unsubscribe function. */
export function subscribeToConnection(
  listener: (connection: ServerConnection | null) => void,
): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** The phone's model ("Pixel 6"), the default device name. */
export function defaultDeviceName(): string {
  const constants = Platform.constants as { Model?: string; Brand?: string };
  return constants.Model?.trim() || constants.Brand?.trim() || 'Android phone';
}

/**
 * Parse a pairing link (the server's QR code): `librisync://pair?url=<server url>&code=<code>`.
 * The URL may carry a path (a server behind a reverse proxy at `https://host/librisync`).
 * Returns null for anything else, or when the URL inside isn't usable.
 */
export function parsePairingLink(link: string): PairingLink | null {
  const match = /^librisync:\/\/pair\/?\?(.*)$/i.exec(link.trim());
  if (!match) return null;

  const params = new Map<string, string>();
  for (const pair of match[1].split('&')) {
    const [key, ...rest] = pair.split('=');
    if (!key) continue;
    try {
      params.set(decodeURIComponent(key), decodeURIComponent(rest.join('=').replace(/\+/g, ' ')));
    } catch {
      return null;
    }
  }

  const serverUrl = normalizeServerUrl(params.get('url') ?? '');
  const code = params.get('code')?.trim();
  return serverUrl && code ? { serverUrl, code } : null;
}

async function load(): Promise<{ connection: ServerConnection | null; token: string | null }> {
  if (cached) return cached;
  const [serverUrl, token, stored] = await Promise.all([
    SecureStore.getItemAsync(SERVER_URL_KEY),
    SecureStore.getItemAsync(DEVICE_TOKEN_KEY),
    SecureStore.getItemAsync(CONNECTION_KEY),
  ]);

  let connection: ServerConnection | null = null;
  if (serverUrl && token && stored) {
    try {
      connection = { serverUrl, ...(JSON.parse(stored) as StoredConnection) };
    } catch {
      connection = null;
    }
  }
  cached = { connection, token: connection ? token : null };
  return cached;
}

/** The current connection, or null in standalone mode (always null with the flag off). */
export async function getConnection(): Promise<ServerConnection | null> {
  if (!isServerModeEnabled()) return null;
  return (await load()).connection;
}

/** A client for the connected server, or null in standalone mode. */
export async function getServerClient(): Promise<ServerClient | null> {
  if (!isServerModeEnabled()) return null;
  const { connection, token } = await load();
  return connection && token ? new ServerClient(connection.serverUrl, token) : null;
}

/** The connected server's pseudo-account, as `enqueueProviderDownload` wants it. */
export async function getServerAccount(): Promise<Account | null> {
  const connection = await getConnection();
  if (!connection) return null;
  const dbPath = getDatabasePath();
  initializeDatabase(dbPath);
  return getAccount(dbPath, connection.accountId);
}

/**
 * Whether the phone's own store accounts are paused: true while connected to a server.
 * Every phone-side sync / auto-download path checks this (the native workers check the
 * same state through `ServerModeState`). Synchronous, so it can guard anything.
 */
export function isStandalonePaused(): boolean {
  if (!isServerModeEnabled()) return false;
  try {
    return getServerConnectionAccountId() !== null;
  } catch {
    return false;
  }
}

/** Pair with a one-time code (the server's QR code, or typed in). */
export function pair(serverUrl: string, code: string, options: PairOptions = {}): Promise<ServerConnection> {
  return connect(serverUrl, { code: code.trim() }, options);
}

/**
 * Pair with the server's API key instead of a code. The key is exchanged once for this
 * phone's own device token and is not kept anywhere.
 */
export function pairWithApiKey(
  serverUrl: string,
  apiKey: string,
  options: PairOptions = {},
): Promise<ServerConnection> {
  return connect(serverUrl, { api_key: apiKey.trim() }, options);
}

async function connect(
  rawUrl: string,
  secret: { code: string } | { api_key: string },
  options: PairOptions,
): Promise<ServerConnection> {
  if (!isServerModeEnabled()) {
    throw new Error('This build of LibriSync does not include connected mode.');
  }
  const serverUrl = normalizeServerUrl(rawUrl);
  if (!serverUrl) {
    throw new Error('Enter the server address, starting with http:// or https://.');
  }
  const deviceName = options.deviceName?.trim() || defaultDeviceName();

  // The Rust provider makes the pairing request; the credential blob it returns holds
  // the server URL and device token only.
  const creds = await providerLogin('librisync', {
    server_url: serverUrl,
    ...secret,
    name: deviceName,
    platform: Platform.OS,
  });
  const deviceId = String(creds.device_id ?? '');
  const accountId = String(creds.account_id ?? '');
  const token = String(creds.device_token ?? '');
  if (!deviceId || !accountId || !token) {
    throw new Error('The server did not return a device token.');
  }

  // Replacing a previous connection: make its pseudo-account unusable first.
  const previous = (await load()).connection;
  if (previous && previous.accountId !== accountId) {
    await retireAccount(previous.accountId);
  }

  const dbPath = getDatabasePath();
  initializeDatabase(dbPath);
  const account: Account = {
    account_id: accountId,
    account_name: deviceName,
    provider: 'librisync',
    identity: creds as unknown as Account['identity'],
  };
  await saveAccount(dbPath, account, { fromSignIn: true });

  let serverVersion: string | null = null;
  try {
    serverVersion = (await new ServerClient(serverUrl, token).systemStatus()).version;
  } catch {
    // Paired fine; the version is informational and the status poll fills it in later.
  }

  const connection: ServerConnection = {
    serverUrl,
    deviceId,
    accountId,
    deviceName,
    serverVersion,
    connectedAt: new Date().toISOString(),
  };
  const { serverUrl: _url, ...stored } = connection;
  await Promise.all([
    SecureStore.setItemAsync(SERVER_URL_KEY, serverUrl),
    SecureStore.setItemAsync(DEVICE_TOKEN_KEY, token),
    SecureStore.setItemAsync(CONNECTION_KEY, JSON.stringify(stored)),
  ]);
  cached = { connection, token };

  // Pauses the phone's own sync / auto-download and starts the wants worker.
  setServerConnection(accountId);
  notify(connection);
  return connection;
}

/** Keep a server's pseudo-account (books downloaded through it stay linked) but drop its token. */
async function retireAccount(accountId: string): Promise<void> {
  const dbPath = getDatabasePath();
  initializeDatabase(dbPath);
  const account = await getAccount(dbPath, accountId);
  if (!account) return;
  const identity = { ...((account.identity ?? {}) as unknown as Record<string, unknown>) };
  delete identity.device_token;
  await saveAccount(dbPath, { ...account, identity: identity as unknown as Account['identity'] });
}

/**
 * Return to standalone mode. Revokes nothing on the server (the owner revokes the
 * device there); removes the phone's copy of the credentials and resumes the paused
 * phone accounts. Books already on the phone stay.
 */
export async function disconnect(): Promise<void> {
  const { connection } = await load();
  if (connection) await retireAccount(connection.accountId);

  await Promise.all([
    SecureStore.deleteItemAsync(SERVER_URL_KEY),
    SecureStore.deleteItemAsync(DEVICE_TOKEN_KEY),
    SecureStore.deleteItemAsync(CONNECTION_KEY),
  ]);
  cached = { connection: null, token: null };
  setServerConnection(null);
  notify(null);
}

/** Record a newer server version seen by the status poll. */
export async function updateServerVersion(version: string): Promise<void> {
  const { connection } = await load();
  if (!connection || connection.serverVersion === version) return;
  const next = { ...connection, serverVersion: version };
  const { serverUrl: _url, ...stored } = next;
  await SecureStore.setItemAsync(CONNECTION_KEY, JSON.stringify(stored));
  cached = { connection: next, token: cached?.token ?? null };
  notify(next);
}

/**
 * Bring the native state in line with this build and the stored connection, once at
 * startup:
 *  - a build without connected mode that inherited one (e.g. installed over a build
 *    that had it) disconnects, so the phone's accounts aren't left paused for good;
 *  - a stored connection the native side doesn't know about (cleared app data, a
 *    reinstall restoring SecureStore) is re-announced, so the workers see it.
 */
export async function reconcileServerMode(): Promise<void> {
  if (!isServerModeEnabled()) {
    let nativeAccount: string | null = null;
    try {
      nativeAccount = getServerConnectionAccountId();
    } catch {
      return;
    }
    if (nativeAccount !== null || (await load()).connection) await disconnect();
    return;
  }

  const { connection } = await load();
  const nativeAccount = getServerConnectionAccountId();
  if (connection && nativeAccount !== connection.accountId) {
    setServerConnection(connection.accountId);
  } else if (!connection && nativeAccount !== null) {
    setServerConnection(null);
  }
}
