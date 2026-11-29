/**
 * STUB (UI branch) — the plumbing branch owns the real file; take theirs on merge.
 */
import React, { createContext, useContext } from 'react';
import type { ServerConnection } from './connection';
import type { HealthItem, SystemStatus } from './types';

export type ServerContextValue = {
  connected: boolean;
  connection: ServerConnection | null;
  status: SystemStatus | null;
  health: HealthItem[];
  refresh: () => Promise<void>;
};

const ServerContext = createContext<ServerContextValue>({
  connected: false,
  connection: null,
  status: null,
  health: [],
  refresh: async () => {},
});

export function ServerProvider({ children }: { children: React.ReactNode }) {
  return <>{children}</>;
}

export function useServer(): ServerContextValue {
  return useContext(ServerContext);
}
