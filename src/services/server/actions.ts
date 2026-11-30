/**
 * The per-book actions of the connected Library (server/CONNECTED_MODE.md):
 *
 * | Action             | Does                                                          |
 * |--------------------|---------------------------------------------------------------|
 * | `getOnServer`      | queue the book on the server (manual priority)                |
 * | `downloadToPhone`  | the server has it: fetch its device plan and enqueue it here  |
 * | `serverThenPhone`  | queue on the server and want it here; pulled once it's ready  |
 * | `removeFromPhone`  | delete the local file; the server copy is untouched           |
 *
 * Failures the UI should explain are thrown as {@link ServerActionError} (no connection,
 * no download directory, no notification permission). Server refusals come through as
 * the client's `ServerApiError` (e.g. `409 account_cooldown` from `getOnServer`).
 */
import { Platform } from 'react-native';
import * as SecureStore from 'expo-secure-store';
import {
  clearBookDownloadState,
  enqueueProviderDownload,
  initializeDatabase,
  linkIfAlreadyPresent,
  listDownloadTasks,
  recordServerBook,
  requestNotificationPermission,
  runServerWantsNow,
} from '../../../modules/expo-rust-bridge';
import type { Account, EnqueueStatus } from '../../../modules/expo-rust-bridge';
import { getDatabasePath } from '../../utils/appPaths';
import { isActiveTask, taskPerBook } from '../downloadTasks';
import { getServerAccount, getServerClient } from './connection';
import type { ServerClient } from './client';
import type { BookView, DeviceWant, QueueItem } from './types';

/** The same key the Settings screen saves the download directory under. */
const DOWNLOAD_PATH_KEY = 'download_path';

export type ServerActionErrorCode = 'not_connected' | 'no_download_directory' | 'notification_permission';

export class ServerActionError extends Error {
  readonly code: ServerActionErrorCode;
  constructor(code: ServerActionErrorCode, message: string) {
    super(message);
    this.name = 'ServerActionError';
    this.code = code;
  }
}

async function requireClient(): Promise<ServerClient> {
  const client = await getServerClient();
  if (!client) {
    throw new ServerActionError('not_connected', 'Not connected to a LibriSync Server.');
  }
  return client;
}

/** Queue the book on the server. `force` bypasses the daily licence cap and a cooldown. */
export async function getOnServer(id: string, force = false): Promise<QueueItem> {
  return (await requireClient()).downloadBook(id, force);
}

/**
 * How "Download to phone" ended: enqueued (the service's status), or `linked_existing`
 * when the book's files were already in the download folder and were linked instead.
 */
export type PhoneDownloadOutcome = EnqueueStatus | 'linked_existing';

/**
 * The cheap check before downloading a book to the phone: are its files already where a
 * download would put them (the naming pattern's folder), e.g. from before a reinstall or
 * from standalone mode? Then link them rather than download them again. Needs the
 * book in the phone DB to build the path, so it is recorded first, as a download would.
 * Any doubt or failure answers false, and the caller downloads.
 */
async function linkFilesAlreadyOnPhone(
  client: ServerClient,
  account: Account,
  dbPath: string,
  downloadDir: string,
  book: BookView,
): Promise<boolean> {
  if (Platform.OS !== 'android') return false;
  try {
    await recordServerBook(dbPath, account.account_id, book);
    const files = await client.bookFiles(book.id);
    const linked = await linkIfAlreadyPresent(dbPath, downloadDir, book.id, book.title, files.files);
    if (!linked) return false;
    // The phone has it now; a "server + phone" want for it is done.
    await client.removeWant(book.id).catch(() => undefined);
    return true;
  } catch (error) {
    console.warn('[server/actions] Existing-file check skipped:', error);
    return false;
  }
}

/**
 * Download a book the server already has onto this phone, through the generic provider
 * path: the Rust `librisync` provider fetches the device plan and records the book, the
 * Kotlin engine executes it (notification, Downloads screen, Library state as for any
 * provider). Pass the `BookView` when you have it, to save a request for title/author.
 *
 * If the book's files are already in the download folder (where a download would put
 * them), they are linked instead and nothing is downloaded (`linked_existing`).
 *
 * The server answering `409 not_on_server` surfaces as a rejected enqueue with that
 * message — call this only for books whose server status is `downloaded`.
 */
export async function downloadToPhone(id: string, book?: BookView): Promise<PhoneDownloadOutcome> {
  const client = await requireClient();
  const account = await getServerAccount();
  if (!account) {
    throw new ServerActionError('not_connected', 'Not connected to a LibriSync Server.');
  }

  const downloadDir = await SecureStore.getItemAsync(DOWNLOAD_PATH_KEY);
  if (!downloadDir) {
    throw new ServerActionError(
      'no_download_directory',
      'Choose a download folder in Settings first.',
    );
  }

  const details = book ?? (await client.getBook(id));

  // A failed or cancelled earlier attempt would otherwise be what the Library shows.
  const dbPath = getDatabasePath();
  initializeDatabase(dbPath);
  const existing = taskPerBook(listDownloadTasks(dbPath)).get(id);
  if (existing && !isActiveTask(existing) && existing.status !== 'completed') {
    await clearBookDownloadState(dbPath, id, false);
  }

  if (await linkFilesAlreadyOnPhone(client, account, dbPath, downloadDir, details)) {
    return 'linked_existing';
  }

  if (!(await requestNotificationPermission())) {
    throw new ServerActionError(
      'notification_permission',
      'Allow notifications to see download progress.',
    );
  }

  return enqueueProviderDownload(
    'librisync',
    account,
    id,
    details.title,
    details.authors.length > 0 ? details.authors.join(', ') : null,
    downloadDir,
  );
}

/**
 * "Server + phone": queue the book on the server and add it to this device's wants. The
 * wants worker pulls it onto the phone once the server has it; it is nudged now, so a
 * book the server already has starts right away.
 */
export async function serverThenPhone(id: string, force = false): Promise<DeviceWant> {
  // Throws `409 account_cooldown` (and records no want) unless forced, like getOnServer.
  const want = await (await requireClient()).addWant(id, true, force);
  try {
    runServerWantsNow();
  } catch (error) {
    // The periodic run picks it up instead.
    console.warn('[server/actions] Could not start the wants worker now:', error);
  }
  return want;
}

/** Stop wanting a book on this phone (the server copy and queue are untouched). */
export async function cancelWant(id: string): Promise<void> {
  await (await requireClient()).removeWant(id);
}

/**
 * Delete the book's file from the phone and forget its local download. Also drops this
 * device's want for it, or the wants worker would download it straight back.
 *
 * Inherits a limitation of `clearBookDownloadState`: for an MP3-per-chapter book only
 * the first file is deleted.
 */
export async function removeFromPhone(id: string): Promise<{ fileDeleted: boolean }> {
  const dbPath = getDatabasePath();
  initializeDatabase(dbPath);
  // byUser: an automatic folder scan must not link the remaining chapter files back.
  const result = await clearBookDownloadState(dbPath, id, true, { byUser: true });

  const client = await getServerClient();
  if (client) {
    try {
      await client.removeWant(id);
    } catch {
      // No want for this book, or the server is unreachable: nothing more to undo.
    }
  }
  return { fileDeleted: result.file_deleted };
}
