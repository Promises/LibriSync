import { useCallback, useState } from 'react';
import type { ServerConnection } from '../../services/server/connection';
import { normalizeServerUrl } from '../../services/server/client';
import { useServer } from '../../services/server/ServerContext';
import { errorText, hostOf } from './serverUi';

export type PairMethod = 'code' | 'apiKey';

/**
 * What the user typed → a server base URL. Adds `https://` when no scheme was typed
 * ("librisync.example.com"); null when it can't be a server address.
 */
export function normaliseServerUrl(input: string): string | null {
  const url = input.trim();
  if (!url) return null;
  return normalizeServerUrl(/^[a-z][a-z0-9+.-]*:\/\//i.test(url) ? url : `https://${url}`);
}

/**
 * Pairing goes through the Rust `librisync` provider, so only its message reaches JS:
 * `API authentication failed: …` for 401 (bad code / wrong API key), `Invalid input: …`
 * for 400 (e.g. a missing code), `API request failed: …` for the rest (429 included),
 * `Network error` / `HTTP client error` when nothing answered. The server's code ends the
 * message in parentheses (`… (too_many_devices)`).
 */
function pairingError(e: unknown, method: PairMethod, url: string): string {
  const message = errorText(e);
  // Refusals the server explains itself (too many API-key devices, a locked-down demo
  // server): show its words, not a generic guess — "too many" would read as rate limiting.
  if (/\((?:too_many_devices|locked_down)\)\s*$/.test(message)) {
    return message
      .replace(/^[\s\S]*?(?:Invalid input|API request failed):\s*/, '')
      .replace(/\s*\((?:too_many_devices|locked_down)\)\s*$/, '');
  }
  if (/authentication failed|unauthori[sz]ed|\b401\b/i.test(message)) {
    return method === 'code'
      ? 'The pairing code was not accepted. A code works once and expires after 10 minutes — get a new one in the server\'s web UI (Settings → Devices).'
      : 'The API key was not accepted. Copy it again from the server\'s web UI (Settings → General).';
  }
  if (/rate.?limit|too many|\b429\b/i.test(message)) {
    return 'Too many attempts. Wait a minute, then try again.';
  }
  if (/invalid input/i.test(message) && method === 'code' && /\bcode\b/i.test(message)) {
    return 'Enter the pairing code shown next to the QR code in the server\'s web UI.';
  }
  if (/network error|http client error|timed? ?out|connect|dns|resolve/i.test(message)) {
    return `Can't reach ${hostOf(url)}. Check the address, and that this phone can reach the server.\n\n${message}`;
  }
  return message;
}

/** Pair with the server through the connection context. */
export function usePairing() {
  const { pair, pairWithApiKey } = useServer();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [connection, setConnection] = useState<ServerConnection | null>(null);

  const run = useCallback(async (method: PairMethod, rawUrl: string, secret: string) => {
    const url = normaliseServerUrl(rawUrl);
    if (!url) {
      setError('Enter the server address, e.g. https://librisync.example.com');
      return;
    }
    if (!secret.trim()) {
      setError(method === 'code' ? 'Enter the pairing code.' : 'Enter the API key.');
      return;
    }
    setBusy(true);
    setError(null);
    try {
      setConnection(method === 'code'
        ? await pair(url, secret.trim())
        : await pairWithApiKey(url, secret.trim()));
    } catch (e) {
      setError(pairingError(e, method, url));
    } finally {
      setBusy(false);
    }
  }, [pair, pairWithApiKey]);

  return { busy, error, setError, connection, run };
}
