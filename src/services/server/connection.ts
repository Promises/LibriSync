/**
 * STUB (UI branch) — the plumbing branch owns the real file; take theirs on merge.
 */

/** What the app keeps about the server it is paired with (URL + token in SecureStore). */
export type ServerConnection = {
  /** Base URL, e.g. https://librisync.example.com */
  url: string;
  deviceId: string;
  /** Device token, sent as `Authorization: Bearer <token>`. */
  token: string;
  /** The name this phone registered under. */
  deviceName: string;
  /** `Settings.general.instanceName`, when known. */
  serverName: string | null;
  serverVersion: string | null;
};

function notImplemented(): never {
  throw new Error('server connection: not implemented (UI-branch stub)');
}

/** Exchange a one-time pairing code for a device token and store the connection. */
export async function pair(_url: string, _code: string): Promise<ServerConnection> {
  return notImplemented();
}

/** Exchange the server's API key (used once, never stored) for a device token. */
export async function pairWithApiKey(_url: string, _apiKey: string): Promise<ServerConnection> {
  return notImplemented();
}

/** Forget the server; paused phone accounts resume. */
export async function disconnect(): Promise<void> {
  return notImplemented();
}

export async function getConnection(): Promise<ServerConnection | null> {
  return null;
}

/** `librisync://pair?url=…&code=…` → its parts, or null if it isn't a pairing link. */
export function parsePairLink(_link: string): { url: string; code: string } | null {
  return null;
}
