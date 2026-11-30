/**
 * Connected-mode state for the UI: the connection, a client for it, and the server's
 * status — polled every 30 s while connected and the app is in the foreground.
 *
 * Mounted in App.tsx only when the build has connected mode (`isServerModeEnabled()`).
 * Without the provider, `useServer()` returns a standalone value (`enabled: false`,
 * no connection) whose actions throw, so screens can call it unconditionally.
 *
 * Coming to the foreground also runs the wants worker once, so books this phone wants
 * ("server + phone") that became ready while it was away start downloading.
 */
import React, { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { AppState } from 'react-native';
import { runServerWantsNow } from '../../../modules/expo-rust-bridge';
import { ServerApiError, ServerClient } from './client';
import {
  disconnect as disconnectServer,
  getConnection,
  getServerClient,
  pair as pairServer,
  pairWithApiKey as pairServerWithApiKey,
  subscribeToConnection,
  updateServerVersion,
  type PairOptions,
  type ServerConnection,
} from './connection';
import type { HealthItem, SystemStatus } from './types';

const STATUS_POLL_MS = 30_000;

export interface ServerContextValue {
  /** This build has connected mode. */
  enabled: boolean;
  /** The stored connection is still being read. */
  loading: boolean;
  /** Null in standalone mode. */
  connection: ServerConnection | null;
  /** A client for the connected server; null in standalone mode. */
  client: ServerClient | null;
  /** Last successful `/system/status`. */
  status: SystemStatus | null;
  /** Last successful `/health`. */
  health: HealthItem[];
  /** Whether the last poll reached the server; null before the first poll. */
  reachable: boolean | null;
  /** The server refused this device's token: it was revoked. Disconnect and pair again. */
  revoked: boolean;
  /** The last poll's failure, if it failed. */
  lastError: ServerApiError | null;
  pair: (serverUrl: string, code: string, options?: PairOptions) => Promise<ServerConnection>;
  pairWithApiKey: (serverUrl: string, apiKey: string, options?: PairOptions) => Promise<ServerConnection>;
  disconnect: () => Promise<void>;
  /** Poll status and health now. */
  refreshStatus: () => Promise<void>;
}

const notAvailable = () => Promise.reject(new Error('Connected mode is not available in this build.'));

const STANDALONE: ServerContextValue = {
  enabled: false,
  loading: false,
  connection: null,
  client: null,
  status: null,
  health: [],
  reachable: null,
  revoked: false,
  lastError: null,
  pair: notAvailable,
  pairWithApiKey: notAvailable,
  disconnect: notAvailable,
  refreshStatus: () => Promise.resolve(),
};

const ServerContext = createContext<ServerContextValue>(STANDALONE);

export function ServerProvider({ children }: { children: React.ReactNode }) {
  const [loading, setLoading] = useState(true);
  const [connection, setConnection] = useState<ServerConnection | null>(null);
  const [client, setClient] = useState<ServerClient | null>(null);
  const [status, setStatus] = useState<SystemStatus | null>(null);
  const [health, setHealth] = useState<HealthItem[]>([]);
  const [reachable, setReachable] = useState<boolean | null>(null);
  const [revoked, setRevoked] = useState(false);
  const [lastError, setLastError] = useState<ServerApiError | null>(null);
  const clientRef = useRef<ServerClient | null>(null);

  const adopt = useCallback(async (next: ServerConnection | null) => {
    const nextClient = next ? await getServerClient() : null;
    clientRef.current = nextClient;
    setConnection(next);
    setClient(nextClient);
    setStatus(null);
    setHealth([]);
    setReachable(null);
    setRevoked(false);
    setLastError(null);
  }, []);

  useEffect(() => {
    let active = true;
    getConnection()
      .then((stored) => (active ? adopt(stored) : undefined))
      .catch((error) => console.warn('[ServerContext] Reading the connection failed:', error))
      .finally(() => active && setLoading(false));
    const unsubscribe = subscribeToConnection((next) => {
      adopt(next).catch((error) => console.warn('[ServerContext] Connection update failed:', error));
    });
    return () => {
      active = false;
      unsubscribe();
    };
  }, [adopt]);

  const refreshStatus = useCallback(async () => {
    const current = clientRef.current;
    if (!current) return;
    try {
      const [nextStatus, nextHealth] = await Promise.all([current.systemStatus(), current.health()]);
      if (clientRef.current !== current) return;
      setStatus(nextStatus);
      setHealth(nextHealth);
      setReachable(true);
      setRevoked(false);
      setLastError(null);
      updateServerVersion(nextStatus.version).catch(() => undefined);
    } catch (error) {
      if (clientRef.current !== current) return;
      const apiError =
        error instanceof ServerApiError
          ? error
          : new ServerApiError(0, 'network', error instanceof Error ? error.message : String(error));
      setLastError(apiError);
      setReachable(!apiError.isNetworkError);
      setRevoked(apiError.isAuthError);
    }
  }, []);

  // Poll while connected and in the foreground; run the wants worker on each return.
  // Not once the server has refused this device's token: nothing will succeed until the
  // phone is paired again, and a revoked phone shouldn't keep knocking every 30 s.
  // Settings' Refresh still checks on demand.
  useEffect(() => {
    if (!client || revoked) return;
    let timer: ReturnType<typeof setInterval> | null = null;

    const start = () => {
      if (timer) return;
      refreshStatus();
      timer = setInterval(refreshStatus, STATUS_POLL_MS);
    };
    const stop = () => {
      if (timer) clearInterval(timer);
      timer = null;
    };
    const pullWants = () => {
      try {
        runServerWantsNow();
      } catch (error) {
        console.warn('[ServerContext] Could not run the wants worker:', error);
      }
    };

    if (AppState.currentState === 'active') {
      start();
      pullWants();
    }
    const subscription = AppState.addEventListener('change', (state) => {
      if (state === 'active') {
        start();
        pullWants();
      } else {
        stop();
      }
    });
    return () => {
      stop();
      subscription.remove();
    };
  }, [client, revoked, refreshStatus]);

  const value = useMemo<ServerContextValue>(
    () => ({
      enabled: true,
      loading,
      connection,
      client,
      status,
      health,
      reachable,
      revoked,
      lastError,
      pair: pairServer,
      pairWithApiKey: pairServerWithApiKey,
      disconnect: disconnectServer,
      refreshStatus,
    }),
    [loading, connection, client, status, health, reachable, revoked, lastError, refreshStatus],
  );

  return <ServerContext.Provider value={value}>{children}</ServerContext.Provider>;
}

/** Connected-mode state; a standalone value when the build lacks connected mode. */
export function useServer(): ServerContextValue {
  return useContext(ServerContext);
}
