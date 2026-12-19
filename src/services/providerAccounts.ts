/**
 * Provider-agnostic account sync.
 *
 * Every account-management screen syncs through here rather than calling a
 * provider's bridge function directly. Adding a provider means one arm in
 * {@link syncProviderAccount} — the per-account loop, the aggregation and the
 * "sync all" reporting are already shared.
 */
import * as SecureStore from 'expo-secure-store';
import {
  accountProvider,
  ensureValidToken,
  isStoreAccount,
  providerSyncLibrary,
  RustBridgeError,
  syncLibrary,
} from '../../modules/expo-rust-bridge';
import type { Account, ProviderId, SyncStats } from '../../modules/expo-rust-bridge';
import { isStandalonePaused } from './server/connection';
import { maskAccountName } from './diagnostics';

/**
 * Thrown by a phone-side sync while the phone is connected to a LibriSync Server: the
 * server owns the store accounts then, and the phone's copies are paused.
 */
export class StandalonePausedError extends Error {
  constructor() {
    super('Connected to a LibriSync Server: the server syncs your store accounts. Disconnect in Settings to sync them on this phone.');
    this.name = 'StandalonePausedError';
  }
}

function assertNotPaused(): void {
  if (isStandalonePaused()) throw new StandalonePausedError();
}

/** Per-page progress, so a screen can show counts climbing during a sync. */
export type SyncProgress = (stats: SyncStats, page: number, aggregated: SyncStats) => void;

export interface SyncAllResult {
  /** Accounts that synced without throwing. */
  succeeded: number;
  /** Display names of accounts that failed, for the summary alert. */
  failed: string[];
  /**
   * Full stats across every account, so the sync report covers a multi-account run.
   * Lines are tagged with the masked account name ({@link maskAccountName}): this is
   * what users paste into bug reports.
   */
  totals: SyncStats;
}

/**
 * Seconds of life an Audible access token must have left before an API call made from
 * here (a sync, a download); below it the token is refreshed first.
 */
export const TOKEN_MIN_SECONDS_LEFT = 5 * 60;

/**
 * Asking for this much life always refreshes: Audible access tokens live an hour.
 * Kept well inside what Rust's chrono `Duration` accepts.
 */
const FORCE_REFRESH_SECONDS = 24 * 60 * 60;

/**
 * Mint a new access token for an account, unconditionally.
 *
 * Exported for the Accounts screen's "Refresh Token" button. Goes through Rust's
 * single-flight refresh, which persists only the new tokens on the stored row — so it
 * can't race a background refresh, or save back a stale copy of the account.
 */
export async function refreshAccountToken(dbPath: string, account: Account): Promise<Account> {
  return ensureToken(dbPath, account, FORCE_REFRESH_SECONDS);
}

/**
 * Audible access tokens are short-lived, so make sure one has a few minutes left
 * before an API call. Returns the account to use — the stored one, refreshed if it
 * needed it. Other providers' accounts are returned unchanged: only Audible has
 * refreshable tokens today (Libro.fm's bearer token doesn't expire on a schedule we can
 * see, and its provider's `refresh` is a no-op).
 */
export async function withFreshToken(dbPath: string, account: Account): Promise<Account> {
  if (accountProvider(account) !== 'audible') return account;
  return ensureToken(dbPath, account, TOKEN_MIN_SECONDS_LEFT);
}

/** {@link ensureValidToken}, with Amazon's refusal turned into what the user must do. */
async function ensureToken(dbPath: string, account: Account, minSecondsLeft: number): Promise<Account> {
  try {
    return await ensureValidToken(dbPath, account.account_id, minSecondsLeft);
  } catch (error) {
    throw explainAuthExpired(account, error);
  }
}

/**
 * The error to show for a failed call on `account`: when the store refused its saved
 * credential (`auth_expired`), one that says which account must sign in again; any other
 * error unchanged. Every caller that talks to a store on an account's behalf uses it, so
 * the user sees the same advice whichever action ran into the refusal.
 */
export function explainAuthExpired(account: Account, error: unknown): unknown {
  if (error instanceof RustBridgeError && error.code === 'auth_expired') {
    return new Error(
      `The store no longer accepts the sign-in for ${account.account_name}. Sign in to this account again.`,
    );
  }
  return error;
}

/**
 * Sync one account's owned library, dispatching on its provider.
 *
 * Returns both the stats and the (possibly token-refreshed) account, so callers
 * that hold the account in UI state can keep it current.
 */
export async function syncProviderAccount(
  dbPath: string,
  account: Account,
  onProgress?: SyncProgress,
): Promise<{ stats: SyncStats; account: Account }> {
  assertNotPaused();
  const provider: ProviderId = accountProvider(account);
  if (!isStoreAccount(account)) {
    throw new Error('A LibriSync Server connection has no library to sync.');
  }
  const synced = await withFreshToken(dbPath, account);

  let stats: SyncStats;
  try {
    stats = provider === 'audible'
      ? await syncLibrary(dbPath, synced, onProgress)
      : await providerSyncLibrary(provider, dbPath, synced, onProgress);
  } catch (error) {
    throw explainAuthExpired(synced, error);
  }

  return { stats, account: synced };
}

/**
 * Sync several accounts in sequence, collecting per-account failures rather than
 * aborting the run. Sequential on purpose: concurrent syncs would interleave
 * writes to the same SQLite file and make progress reporting meaningless.
 */
export async function syncAllProviderAccounts(
  dbPath: string,
  accounts: Account[],
  formatName: (account: Account) => string,
  onProgress?: SyncProgress,
): Promise<SyncAllResult> {
  assertNotPaused();
  const totals: SyncStats = {
    total_items: 0,
    total_library_count: 0,
    books_added: 0,
    books_updated: 0,
    books_absent: 0,
    errors: [],
    notes: [],
    items_failed: 0,
    has_more: false,
    pages: [],
  };
  const failed: string[] = [];
  // Why an account's absent check didn't run, so the combined report still says so.
  const skippedChecks: string[] = [];

  const stores = accounts.filter(isStoreAccount);
  for (const account of stores) {
    const name = formatName(account);
    const reportName = maskAccountName(name, account.account_id);
    try {
      const { stats } = await syncProviderAccount(dbPath, account, onProgress);
      totals.total_items += stats.total_items;
      totals.total_library_count += stats.total_library_count;
      totals.books_added += stats.books_added;
      totals.books_updated += stats.books_updated;
      totals.books_absent += stats.books_absent;
      totals.items_failed += stats.items_failed ?? 0;
      // Tag each line with its account: a mixed report is unreadable otherwise.
      totals.errors.push(...stats.errors.map((error) => `${reportName}: ${error}`));
      totals.notes!.push(...(stats.notes ?? []).map((note) => `${reportName}: ${note}`));
      // Each account's pages restart at 1 (per marketplace, for Audible): tag them so
      // the report keeps two accounts' trails apart.
      totals.pages!.push(...(stats.pages ?? []).map((page) => ({ ...page, account: reportName })));
      if (stats.absent_skipped) skippedChecks.push(`${reportName}: ${stats.absent_skipped}`);
    } catch (error) {
      console.error(`[providerAccounts] Sync failed for ${reportName}:`, error);
      failed.push(name);
      totals.errors.push(`${reportName}: sync failed: ${(error as any)?.message ?? String(error)}`);
    }
  }

  if (skippedChecks.length > 0) totals.absent_skipped = skippedChecks.join('; ');
  return { succeeded: stores.length - failed.length, failed, totals };
}

/** Record the moment of the last successful sync, shown as "Last synced …". */
export async function recordSyncTime(): Promise<Date> {
  const now = new Date();
  await SecureStore.setItemAsync('last_sync_date', now.toISOString());
  return now;
}
