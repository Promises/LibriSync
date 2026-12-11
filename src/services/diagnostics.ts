/**
 * Diagnostics you can get out of a user's phone.
 *
 * Audible's library response carries no total (verified against captured responses:
 * `items` and `response_groups`, nothing else), so a sync that stops early looks
 * identical to one that finished — the counts agree with themselves. The page trail
 * recorded here is the only evidence of where a sync stopped and why, which makes it
 * the difference between "some books are missing" and an actionable bug report.
 *
 * Reports are held in memory and mirrored to a file so they survive a crash or restart,
 * and are rendered as plain text for the clipboard.
 */
import { File, Paths } from 'expo-file-system';
import Constants from 'expo-constants';
import { Platform } from 'react-native';
import type { SyncPageReport, SyncStats } from '../../modules/expo-rust-bridge';

const REPORT_FILE_NAME = 'last-sync-report.txt';
/** Keep the clipboard payload sane: the head of a long error or note list is enough. */
const MAX_ERRORS_IN_REPORT = 40;

let lastReport: string | null = null;

function appVersion(): string {
  // A local build without APP_VERSION set reports app.config.js's "0.0.4" fallback, so
  // say plainly when a report came from a dev build rather than a released one.
  const version = Constants.expoConfig?.version ?? 'unknown';
  const build = __DEV__ ? ', dev build' : '';
  return `LibriSync ${version} (${Platform.OS} ${Platform.Version}${build})`;
}

/** First and last character around `***`; only the first when 4 characters or fewer. */
function maskPart(text: string): string {
  const chars = Array.from(text);
  if (chars.length === 0) return '***';
  if (chars.length > 4) return `${chars[0]}***${chars[chars.length - 1]}`;
  return `${chars[0]}***`;
}

/** The first character and `***`. */
function maskFirst(text: string): string {
  const first = Array.from(text)[0];
  return first ? `${first}***` : '***';
}

/**
 * The core's `text::mask_account_id`, so the app's reports and the core's logs mask an
 * account the same way:
 * - an email keeps the first character of its local part and of its domain, and the
 *   top-level domain: `john.doe@example.com` → `j***@e***.com`;
 * - a `provider:` namespace is kept and the rest masked: `chirp:12345678` → `chirp:1***8`;
 * - anything else keeps its first and last character: `amzn1.account.XYZ` → `a***Z`
 *   (only the first, for 4 characters or fewer);
 * - an empty or blank value is `[empty]`.
 */
export function maskAccountId(accountId: string): string {
  const id = accountId.trim();
  if (!id) return '[empty]';
  const at = id.lastIndexOf('@');
  if (at >= 0) {
    const local = id.slice(0, at);
    const domain = id.slice(at + 1);
    const dot = domain.lastIndexOf('.');
    const host = dot >= 0 ? domain.slice(0, dot) : '';
    const tld = dot >= 0 ? domain.slice(dot + 1) : '';
    return host && tld
      ? `${maskFirst(local)}@${maskFirst(host)}.${tld}`
      : `${maskFirst(local)}@${maskFirst(domain)}`;
  }
  const colon = id.indexOf(':');
  if (colon >= 0) {
    const namespace = id.slice(0, colon);
    const rest = id.slice(colon + 1);
    if (/^[A-Za-z0-9_-]+$/.test(namespace) && rest) return `${namespace}:${maskPart(rest)}`;
  }
  return maskPart(id);
}

/**
 * Four hex digits of FNV-1a over `text`: the same account always gets the same tag, so
 * two accounts that mask alike (`j***@e***.com`) stay apart in a report, while 16 bits
 * say next to nothing about the value.
 */
function shortTag(text: string): string {
  let hash = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return (hash >>> 16).toString(16).padStart(4, '0');
}

/**
 * An account's display name as it may appear in a report users paste into public bug
 * reports: masked like the core masks account ids ({@link maskAccountId}), a trailing
 * region such as ` (US)` (Audible account names carry one) kept as is, and a short
 * stable tag of `accountId` so accounts that mask alike stay distinguishable:
 * `John Doe (US)` → `J***e (US) #3fa2`.
 */
export function maskAccountName(name: string, accountId: string): string {
  const trimmed = name.trim();
  const [, base, region = ''] = /^(.*?)(\s\([A-Za-z]{2,3}\))?$/.exec(trimmed) ?? [trimmed, trimmed];
  return `${maskAccountId(base)}${region} #${shortTag(accountId.trim().toLowerCase())}`;
}

function reportFile(): File {
  return new File(Paths.document, REPORT_FILE_NAME);
}

/**
 * Render a finished sync as copyable text. `label` names what was synced (an account
 * or provider), so a multi-account report stays readable; pass an account's name
 * through {@link maskAccountName}, as reports end up in public bug reports.
 */
export function formatSyncReport(label: string, stats: SyncStats): string {
  const lines: string[] = [];

  lines.push('=== LibriSync sync report ===');
  lines.push(appVersion());
  lines.push(`When: ${new Date().toISOString()}`);
  lines.push(`Account: ${label}`);
  lines.push('');
  lines.push(`Items fetched:      ${stats.total_items}`);
  lines.push(`Books added:        ${stats.books_added}`);
  lines.push(`Books updated:      ${stats.books_updated}`);
  lines.push(`Unreadable:         ${stats.items_failed}`);
  lines.push(`Marked unavailable: ${stats.books_absent}`);
  if (stats.absent_skipped) {
    lines.push(`Unavailable check:  skipped (${stats.absent_skipped})`);
  }

  const pages = stats.pages ?? [];
  if (pages.length > 0) {
    const skipped = pages.filter((p) => p.error);
    lines.push(`Pages fetched:      ${pages.length}${skipped.length ? ` (${skipped.length} skipped)` : ''}`);

    // An Audible account that scans several marketplaces reads each one's pages from 1,
    // and so does every account in a Sync All, so the trail is split per account and
    // store: one summary line each, and a store column.
    const stores = storesOf(pages);
    const multiStore = stores.length > 1 || stores.some((store) => !!store.code);
    const storeWidth = Math.max('Store'.length, ...stores.map((store) => storeLabel(store).length)) + 2;
    if (multiStore) {
      lines.push('');
      lines.push(`${'Store'.padEnd(storeWidth)}Pages  Items  Added  Updated  Skipped`);
      for (const store of stores) {
        lines.push(
          storeLabel(store).padEnd(storeWidth) +
          String(store.pages.length).padEnd(7) +
          String(sum(store.pages, (p) => p.items)).padEnd(7) +
          String(sum(store.pages, (p) => p.added)).padEnd(7) +
          String(sum(store.pages, (p) => p.updated)).padEnd(9) +
          String(store.pages.filter((p) => p.error).length)
        );
      }
    }

    lines.push('');
    lines.push(`${multiStore ? 'Store'.padEnd(storeWidth) : ''}Page  Items  Added  Updated  Failed  Tries  Time`);
    for (const page of pages) {
      const row =
        (multiStore ? storeLabel({ account: page.account, code: page.marketplace }).padEnd(storeWidth) : '') +
        String(page.page).padEnd(6) +
        String(page.items).padEnd(7) +
        String(page.added).padEnd(7) +
        String(page.updated).padEnd(9) +
        String(page.failedItems).padEnd(8) +
        String(page.attempts).padEnd(7) +
        `${Math.round(page.durationMs)}ms`;
      lines.push(page.error ? `${row}  SKIPPED: ${page.error}` : row);
    }

    // The shape of the page trail is the diagnosis: a short page followed by the end of
    // pagination is what a truncated library looks like from the inside. Each store
    // paginates on its own, so each is judged on its own pages.
    for (const store of stores) {
      if (lastPageWasFull(store.pages)) {
        lines.push('');
        lines.push(
          `NOTE: the last page${multiStore ? ` of ${storeLabel(store)}` : ''} was full, so ` +
          'pagination may have stopped early rather than at the end of the library.'
        );
      }
    }
  }

  appendNumberedList(lines, 'Errors', stats.errors);
  // Notes are informational (e.g. Plus titles left out by a setting), never a loss.
  appendNumberedList(lines, 'Notes', stats.notes ?? []);

  return lines.join('\n');
}

interface StoreKey {
  /** The account, when the report spans several (Sync All). */
  account?: string;
  /** The marketplace, for an Audible account that scans more than one. */
  code?: string;
}

interface StorePages extends StoreKey {
  pages: SyncPageReport[];
}

/**
 * The page trail grouped by account and store, in the order they were read. Keyed on
 * both, so two accounts' "US" in one Sync All stay apart.
 */
function storesOf(pages: SyncPageReport[]): StorePages[] {
  const stores: StorePages[] = [];
  for (const page of pages) {
    let store = stores.find(
      (candidate) => candidate.account === page.account && candidate.code === page.marketplace,
    );
    if (!store) {
      store = { account: page.account, code: page.marketplace, pages: [] };
      stores.push(store);
    }
    store.pages.push(page);
  }
  return stores;
}

function storeLabel({ account, code }: StoreKey): string {
  const parts = [account, code?.toUpperCase()].filter((part): part is string => !!part);
  return parts.length > 0 ? parts.join(' ') : '-';
}

function sum(pages: SyncPageReport[], value: (page: SyncPageReport) => number): number {
  return pages.reduce((total, page) => total + value(page), 0);
}

function lastPageWasFull(pages: SyncPageReport[]): boolean {
  const last = pages[pages.length - 1];
  const full = pages.filter((p) => !p.error && p.items > 0);
  const pageSize = full.length > 0 ? Math.max(...full.map((p) => p.items)) : 0;
  return !!last && !last.error && last.items > 0 && pageSize > 0 && last.items === pageSize;
}

function appendNumberedList(lines: string[], heading: string, items: string[]): void {
  if (items.length === 0) return;
  lines.push('');
  lines.push(`${heading} (${items.length}):`);
  const shown = items.slice(0, MAX_ERRORS_IN_REPORT);
  shown.forEach((item, index) => lines.push(`${index + 1}. ${item}`));
  if (items.length > shown.length) {
    lines.push(`... and ${items.length - shown.length} more`);
  }
}

/**
 * True when the sync lost something — the case worth showing the user. Only errors,
 * skipped pages and unreadable items count: `notes` are informational, and a skipped
 * absent check loses nothing (books just aren't flagged this time).
 */
export function syncHadProblems(stats: SyncStats): boolean {
  return stats.items_failed > 0 || stats.errors.length > 0
    || (stats.pages ?? []).some((page) => !!page.error);
}

/** Remember a report for later retrieval from Settings, and across a restart. */
export function storeSyncReport(report: string): void {
  lastReport = report;
  try {
    const file = reportFile();
    if (file.exists) file.delete();
    file.create();
    file.write(report, { encoding: 'utf8' });
  } catch (error) {
    // Persistence is a convenience; the in-memory copy still serves this session.
    console.warn('[diagnostics] Failed to persist sync report:', error);
  }
}

/** The most recent report, from this session or a previous one. */
export function getLastSyncReport(): string | null {
  if (lastReport !== null) return lastReport;
  try {
    const file = reportFile();
    if (file.exists) {
      lastReport = file.textSync();
      return lastReport;
    }
  } catch (error) {
    console.warn('[diagnostics] Failed to read stored sync report:', error);
  }
  return null;
}

/**
 * Render a crash as copyable text, with the last sync report appended when there is
 * one — a crash during or after a sync is usually about what the sync just hit.
 */
export function formatCrashReport(error: Error, componentStack?: string): string {
  const lines: string[] = [];

  lines.push('=== LibriSync crash report ===');
  lines.push(appVersion());
  lines.push(`When: ${new Date().toISOString()}`);
  lines.push('');
  lines.push(`Error: ${error?.name ?? 'Error'}: ${error?.message ?? String(error)}`);

  if (error?.stack) {
    lines.push('');
    lines.push('Stack:');
    lines.push(error.stack);
  }

  if (componentStack) {
    lines.push('');
    lines.push('Component stack:');
    lines.push(componentStack.trim());
  }

  const sync = getLastSyncReport();
  if (sync) {
    lines.push('');
    lines.push('--- last sync report ---');
    lines.push(sync);
  }

  return lines.join('\n');
}
