import { useCallback, useState } from 'react';
import { pair, pairWithApiKey } from '../../services/server/connection';
import type { ServerConnection } from '../../services/server/connection';
import { useServer } from '../../services/server/ServerContext';
import { errorText, hostOf, isServerApiError } from './serverUi';

export type PairMethod = 'code' | 'apiKey';

/**
 * "librisync.example.com" → "https://librisync.example.com"; trims a trailing slash.
 * Null when it can't be a server address.
 */
export function normaliseServerUrl(input: string): string | null {
  let url = input.trim();
  if (!url) return null;
  if (!/^[a-z][a-z0-9+.-]*:\/\//i.test(url)) url = `https://${url}`;
  if (!/^https?:\/\/[^/\s?#]+/i.test(url)) return null;
  return url.replace(/\/+$/, '');
}

function pairingError(e: unknown, method: PairMethod, url: string): string {
  if (isServerApiError(e)) {
    if (e.status === 401 || e.status === 403 || (e.status === 400 && method === 'code')) {
      return method === 'code'
        ? 'The pairing code was not accepted. A code works once and expires after 10 minutes — get a new one in the web UI.'
        : 'The API key was not accepted. Copy it again from the web UI (Settings → General).';
    }
    if (e.status === 429) return 'Too many attempts. Wait a minute and try again.';
    return errorText(e);
  }
  return `Can't reach ${hostOf(url)}. Check the address, and that this phone can reach the server (${errorText(e)}).`;
}

/** Pair with the server, then reload the connection context. */
export function usePairing() {
  const { refresh } = useServer();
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
      const result = method === 'code'
        ? await pair(url, secret.trim())
        : await pairWithApiKey(url, secret.trim());
      await refresh();
      setConnection(result);
    } catch (e) {
      setError(pairingError(e, method, url));
    } finally {
      setBusy(false);
    }
  }, [refresh]);

  return { busy, error, setError, connection, run };
}
