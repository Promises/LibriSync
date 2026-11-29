/**
 * STUB (UI branch) — the plumbing branch owns the real file; take theirs on merge.
 *
 * Typed client for the LibriSync Server endpoints the app uses (server/API.md,
 * server/CONNECTED_MODE.md). Every method here only exists so the screens type-check.
 */
import type {
  AccountPatch,
  AccountView,
  BookDetail,
  BookQuery,
  BookView,
  BulkDownloadResult,
  DeviceCodeSession,
  DeviceView,
  HealthItem,
  Paged,
  ProviderInfo,
  QueueItem,
  SystemStatus,
  Want,
} from './types';

function notImplemented(): never {
  throw new Error('server client: not implemented (UI-branch stub)');
}

export const serverClient = {
  listBooks: async (_query: BookQuery): Promise<Paged<BookView>> => notImplemented(),
  getBook: async (_id: string): Promise<BookDetail> => notImplemented(),
  downloadBook: async (_id: string, _force?: boolean): Promise<QueueItem> => notImplemented(),
  downloadBooks: async (_ids: string[]): Promise<BulkDownloadResult> => notImplemented(),

  listAccounts: async (): Promise<AccountView[]> => notImplemented(),
  patchAccount: async (_id: string, _patch: AccountPatch): Promise<AccountView> => notImplemented(),
  deleteAccount: async (_id: string, _deregister: boolean): Promise<void> => notImplemented(),
  syncAccount: async (_id: string): Promise<void> => notImplemented(),

  startDeviceCode: async (_locale: string): Promise<DeviceCodeSession> => notImplemented(),
  pollDeviceCode: async (_sessionId: string): Promise<DeviceCodeSession> => notImplemented(),
  cancelDeviceCode: async (_sessionId: string): Promise<void> => notImplemented(),
  startExternal: async (_locale: string): Promise<{ sessionId: string; url: string }> => notImplemented(),
  finishExternal: async (_sessionId: string, _responseUrl: string): Promise<AccountView> => notImplemented(),
  credentialsLogin: async (_body: {
    provider: 'librofm' | 'chirp';
    email: string;
    password: string;
  }): Promise<AccountView> => notImplemented(),

  getWants: async (): Promise<Want[]> => notImplemented(),
  addWant: async (_bookId: string, _queueOnServer: boolean): Promise<void> => notImplemented(),
  deleteWant: async (_bookId: string): Promise<void> => notImplemented(),

  me: async (): Promise<DeviceView> => notImplemented(),
  systemStatus: async (): Promise<SystemStatus> => notImplemented(),
  health: async (): Promise<HealthItem[]> => notImplemented(),
  providers: async (): Promise<ProviderInfo[]> => notImplemented(),
};
