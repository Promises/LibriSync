/**
 * Download folder reconcile: keep the phone's record of downloaded books in step with
 * what is actually in the download folder (`DownloadReconciler.kt` does the work).
 *
 *  - **Verify:** a recorded download whose file was deleted is reported. Only the
 *    user's own scan (`manual`) marks it not downloaded (nothing is deleted); automatic
 *    runs leave it as it is, since auto-download would fetch every cleared book again
 *    (for Audible, a licence burst is what gets an account throttled).
 *  - **Discover:** audio files in the folder are matched to books and linked —
 *    standalone against the phone's library, connected against the server's (books
 *    linked this way are recorded in the phone DB and this device's want for them is
 *    dropped). If the server can't be reached, the run only verifies. Books the user
 *    marked not downloaded are linked only by the user's own scan.
 *
 * Safety lives natively: an unreadable folder aborts with nothing changed, and a manual
 * run that would mark more than a quarter of the recorded downloads (and at least five)
 * as gone aborts with `mass_missing` until the user confirms. Runs never overlap.
 *
 * Triggers: choosing a download folder (Settings), connecting to a server, the app
 * coming to the foreground (at most every 6 h), after an Audible library sync, the
 * daily WorkManager job, and Settings → Storage → "Scan download folder".
 */
import { AppState, Platform } from 'react-native';
import * as SecureStore from 'expo-secure-store';
import {
  getDownloadDirectory,
  getDownloadReconcileLastRun,
  getLastDownloadScan,
  getLastDownloadScanSummary,
  initializeDatabase,
  reconcileDownloads,
  scheduleDownloadReconcile,
} from '../../modules/expo-rust-bridge';
import type {
  DownloadScan,
  DownloadScanSummary,
  ReconcileCandidate,
  ReconcileResult,
} from '../../modules/expo-rust-bridge';
import { getDatabasePath } from '../utils/appPaths';
import { getConnection, getServerClient, subscribeToConnection } from './server/connection';
import type { ServerClient } from './server/client';
import type { BookView } from './server/types';

/** The SecureStore key Settings saves the download folder under. */
const DOWNLOAD_PATH_KEY = 'download_path';
/** Coming to the foreground runs a reconcile at most this often. */
const FOREGROUND_INTERVAL_MS = 6 * 60 * 60 * 1000;
/** The server's maximum `GET /books` page. */
const SERVER_PAGE_SIZE = 500;

export type ReconcileTrigger =
  | 'manual'
  | 'folder_chosen'
  | 'server_connected'
  | 'foreground'
  | 'library_sync';

let inFlight: Promise<ReconcileResult | null> | null = null;
const listeners = new Set<(result: ReconcileResult) => void>();

/**
 * Be told after a run that linked or cleared something, so a library screen can refresh
 * those books (`linkedIds`, and `missingIds` when `missingCleared`). Returns the
 * unsubscribe function.
 */
export function subscribeToReconcile(listener: (result: ReconcileResult) => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

async function fetchServerBooks(client: ServerClient): Promise<BookView[]> {
  const books: BookView[] = [];
  for (let page = 1; ; page++) {
    const result = await client.listBooks({ page, pageSize: SERVER_PAGE_SIZE, sort: 'title', dir: 'asc' });
    books.push(...result.items);
    if (result.items.length === 0 || books.length >= result.total) return books;
  }
}

function toCandidate(book: BookView): ReconcileCandidate {
  return {
    id: book.id,
    title: book.title,
    subtitle: book.subtitle,
    authors: book.authors,
    series: book.series,
    seriesSequence: book.seriesSequence,
    provider: book.provider,
    narrators: book.narrators,
    coverUrl: book.coverUrl,
    lengthMinutes: book.lengthMinutes,
    releaseDate: book.releaseDate,
  };
}

async function reconcileNow(trigger: ReconcileTrigger, confirmMassMissing: boolean): Promise<ReconcileResult> {
  // Only the user's own scan may mark books not downloaded or re-link books they cleared.
  const manual = trigger === 'manual';
  const dbPath = getDatabasePath();
  initializeDatabase(dbPath);
  const directory = (await SecureStore.getItemAsync(DOWNLOAD_PATH_KEY)) ?? getDownloadDirectory();

  // Connected: the server's library is what files are matched against. Unreachable →
  // still check the recorded downloads, but link nothing.
  const client = await getServerClient();
  let candidates: ReconcileCandidate[] | null = null;
  let verifyOnly = false;
  if (client) {
    try {
      candidates = (await fetchServerBooks(client)).map(toCandidate);
    } catch (error) {
      console.warn('[reconcile] Server library unavailable; verifying only:', error);
      candidates = [];
      verifyOnly = true;
    }
  }

  const result = await reconcileDownloads(dbPath, directory, candidates, {
    clearMissing: manual,
    confirmMassMissing: manual && confirmMassMissing,
    relinkUserCleared: manual,
    verifyOnly,
  });
  console.log(
    `[reconcile] ${trigger}: ${result.aborted ? `aborted (${result.aborted})` : 'done'} — ` +
      `${result.filesScanned} files, ${result.alreadyLinked} present, ${result.linked} linked, ` +
      `${result.missing} missing (${result.missingCleared ? 'cleared' : 'reported'}), ` +
      `${result.ambiguous} ambiguous, ${result.duplicates} duplicates, ` +
      `${result.durationMs} ms`,
  );

  // The phone has these books now: the server needn't hold them for it any longer.
  if (client && result.linkedIds.length > 0) {
    await Promise.all(result.linkedIds.map((id) => client.removeWant(id).catch(() => undefined)));
  }
  if (result.changed) {
    for (const listener of listeners) listener(result);
  }
  return result;
}

/**
 * Run a reconcile now. An automatic trigger joins a run already in progress (from this
 * JS side); the user's own (`manual`, `folder_chosen`) waits for it and then runs, since
 * the folder or the confirmation may have changed. Only `manual` — Settings → Scan
 * Download Folder — marks missing books not downloaded; choosing a folder reports them
 * like the automatic triggers do. A run started by the background
 * worker makes this resolve with `aborted: 'busy'`. Resolves null where there is
 * nothing to reconcile (iOS).
 */
export function runReconcile(
  trigger: ReconcileTrigger,
  options: { confirmMassMissing?: boolean } = {},
): Promise<ReconcileResult | null> {
  if (Platform.OS !== 'android') return Promise.resolve(null);
  if (inFlight) {
    if (trigger !== 'manual' && trigger !== 'folder_chosen') return inFlight;
    return inFlight.catch(() => null).then(() => runReconcile(trigger, options));
  }
  inFlight = reconcileNow(trigger, options.confirmMassMissing ?? false).finally(() => {
    inFlight = null;
  });
  return inFlight;
}

/** Run a reconcile if none has run for 6 hours. */
async function runIfDue(): Promise<void> {
  try {
    if (Date.now() - getDownloadReconcileLastRun() < FOREGROUND_INTERVAL_MS) return;
    await runReconcile('foreground');
  } catch (error) {
    console.warn('[reconcile] Foreground run failed:', error);
  }
}

/**
 * Wire up the automatic triggers, once, from App: the daily worker, foreground runs
 * (at most every 6 h) and a run whenever the phone connects to a server. Returns the
 * cleanup function.
 */
export function startReconcileTriggers(): () => void {
  if (Platform.OS !== 'android') return () => undefined;

  try {
    scheduleDownloadReconcile();
  } catch (error) {
    console.warn('[reconcile] Could not schedule the daily run:', error);
  }

  runIfDue();
  const appState = AppState.addEventListener('change', (state) => {
    if (state === 'active') runIfDue();
  });

  // A new connection (not the one restored at startup) gets its own run right away.
  let connectedAccount: string | null | undefined;
  getConnection()
    .then((connection) => {
      if (connectedAccount === undefined) connectedAccount = connection?.accountId ?? null;
    })
    .catch(() => undefined);
  const unsubscribe = subscribeToConnection((connection) => {
    const accountId = connection?.accountId ?? null;
    const isNew = accountId !== null && connectedAccount !== undefined && accountId !== connectedAccount;
    connectedAccount = accountId;
    if (isNew) {
      runReconcile('server_connected').catch((error) =>
        console.warn('[reconcile] Run after connecting failed:', error),
      );
    }
  });

  return () => {
    appState.remove();
    unsubscribe();
  };
}

/** A short, human summary of a finished (not aborted) run, for an alert. */
export function describeReconcile(result: ReconcileResult): string {
  const lines = [`Checked ${result.filesScanned} audio ${result.filesScanned === 1 ? 'file' : 'files'}.`];
  const plural = (n: number) => (n === 1 ? 'book' : 'books');
  lines.push(`• ${result.alreadyLinked} downloaded ${plural(result.alreadyLinked)} still in place`);
  if (result.linked > 0) lines.push(`• ${result.linked} ${plural(result.linked)} found and marked downloaded`);
  if (result.missing > 0) {
    lines.push(
      result.missingCleared
        ? `• ${result.missing} ${plural(result.missing)} no longer found, marked not downloaded`
        : `• ${result.missing} ${plural(result.missing)} no longer found — not changed; run Scan Download Folder to update`,
    );
  }
  if (result.unverifiable > 0) {
    lines.push(`• ${result.unverifiable} ${plural(result.unverifiable)} on storage that couldn't be checked (left as they are)`);
  }
  if (result.ambiguous > 0) {
    lines.push(`• ${result.ambiguous} unclear ${result.ambiguous === 1 ? 'match' : 'matches'}, not linked`);
  }
  if (result.duplicates > 0) {
    lines.push(`• ${result.duplicates} ${plural(result.duplicates)} found in more than one place`);
  }
  if (result.unmatchedFiles > 0) {
    lines.push(`• ${result.unmatchedFiles} ${result.unmatchedFiles === 1 ? 'file' : 'files'} didn't match a book`);
  }
  if (!result.discovery) {
    lines.push('', 'The server could not be reached, so only existing downloads were checked.');
  }
  if (result.errors.length > 0) {
    lines.push('', `${result.errors.length} ${result.errors.length === 1 ? 'problem' : 'problems'}: ${result.errors[0]}`);
  }
  return lines.join('\n');
}

/** Why an aborted run changed nothing, in words (not for `mass_missing`, which asks). */
export function describeAbort(reason: NonNullable<ReconcileResult['aborted']>): string {
  switch (reason) {
    case 'busy':
      return 'A scan of the download folder is already running. Try again in a moment.';
    case 'no_directory':
      return 'Choose a download folder first.';
    case 'no_permission':
      return 'LibriSync no longer has access to the download folder. Choose it again in Settings → Storage.';
    case 'not_accessible':
      return "The download folder can't be read right now (is its storage removed?). Nothing was changed.";
    case 'mass_missing':
      return 'Many downloaded books are missing from the folder. Nothing was changed.';
  }
}

/** The last scan with everything it found (Settings → Download folder scan); null if none yet. */
export async function loadLastScan(): Promise<DownloadScan | null> {
  if (Platform.OS !== 'android') return null;
  return getLastDownloadScan();
}

/** The last scan's time, mode and counts, without its lists; null if none yet. */
export async function loadLastScanSummary(): Promise<DownloadScanSummary | null> {
  if (Platform.OS !== 'android') return null;
  return getLastDownloadScanSummary();
}

/** One line for the Settings row: "2 found · 1 unclear", or why it stopped. */
export function summarizeScan(scan: DownloadScanSummary): string {
  switch (scan.aborted) {
    case 'no_directory':
      return 'no download folder chosen';
    case 'no_permission':
      return 'no access to the folder';
    case 'not_accessible':
      return "the folder couldn't be read";
    case 'mass_missing':
      return `${scan.counts.missing} books not found — needs your OK`;
    case 'busy':
      return 'another scan was running';
  }
  const { counts } = scan;
  const parts = [
    counts.linked > 0 ? `${counts.linked} found` : null,
    counts.missing > 0
      ? `${counts.missing} no longer found${scan.missingCleared === false ? ' (not changed)' : ''}`
      : null,
    counts.ambiguous > 0 ? `${counts.ambiguous} unclear` : null,
    counts.duplicates > 0 ? `${counts.duplicates} found twice` : null,
    counts.unverifiable > 0 ? `${counts.unverifiable} couldn't be checked` : null,
  ].filter(Boolean);
  if (parts.length > 0) return parts.join(' · ');
  return `${counts.present} in place, nothing changed`;
}
