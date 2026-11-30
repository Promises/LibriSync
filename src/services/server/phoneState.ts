/**
 * The "phone state" half of a connected-mode book row (server/CONNECTED_MODE.md):
 * whether a server book is on this phone, on its way, or waiting for the server.
 *
 * Derived entirely on the phone, matched by product id (a server book's `id` *is* its
 * store product id), with the same rules the standalone Library uses
 * (`downloadTasks.ts`): a completed task **with** an output path ⇒ on the phone;
 * an in-flight task, or a book the download service is working on ⇒ downloading.
 * It doesn't matter whether the book was downloaded in standalone or connected mode.
 *
 * The file itself is not checked here (an SAF lookup per row would be slow); the
 * download folder reconcile (`services/reconcile.ts`) clears the record of a file deleted
 * outside the app, after which the book reads as not on the phone.
 */
import {
  getStageProgress,
  initializeDatabase,
  listDownloadTasks,
} from '../../../modules/expo-rust-bridge';
import type { DownloadTask, StageProgress } from '../../../modules/expo-rust-bridge';
import { getDatabasePath } from '../../utils/appPaths';
import { isActiveTask, isBetweenParts, isSavedTask, taskPerBook } from '../downloadTasks';
import type { DeviceWant } from './types';

export type PhoneState =
  /** Saved on the phone. */
  | 'on_phone'
  /** Being downloaded to the phone now. */
  | 'downloading'
  /** This phone wants it ("server + phone"); it is pulled once the server has it. */
  | 'waiting_for_server'
  | 'not_on_phone';

export interface PhoneBookState {
  state: PhoneState;
  /** The local task that represents the book, if any (for progress / errors). */
  task?: DownloadTask;
  /** Live stage progress while the download service works on it. */
  stage?: StageProgress;
  /** This device has a want for the book (independent of `state`). */
  wanted: boolean;
  /** The saved file's location, when `on_phone`. */
  outputPath?: string;
}

/**
 * Phone state for each of `productIds`, from already-loaded inputs. Pure, so a screen
 * that polls tasks itself can reuse its data.
 */
export function derivePhoneStates(
  productIds: string[],
  tasks: DownloadTask[],
  stages: Record<string, StageProgress>,
  wants: Pick<DeviceWant, 'bookId'>[] = [],
): Map<string, PhoneBookState> {
  const byBook = taskPerBook(tasks);
  const wanted = new Set(wants.map((want) => want.bookId));
  const result = new Map<string, PhoneBookState>();

  for (const id of productIds) {
    const task = byBook.get(id);
    const stage = stages[id];
    const isWanted = wanted.has(id);

    let state: PhoneState;
    if (isSavedTask(task)) state = 'on_phone';
    else if ((task && isActiveTask(task)) || isBetweenParts(task, stage) || stage) state = 'downloading';
    else if (isWanted) state = 'waiting_for_server';
    else state = 'not_on_phone';

    result.set(id, {
      state,
      task,
      stage,
      wanted: isWanted,
      outputPath: state === 'on_phone' ? task?.output_path : undefined,
    });
  }
  return result;
}

/**
 * Phone state for each of `productIds`, reading the local download tasks and the
 * service's stage store. Pass the device's wants (`client.getWants()`) to have
 * "waiting for server" reported; without them no book is.
 */
export function getPhoneStates(
  productIds: string[],
  wants: Pick<DeviceWant, 'bookId'>[] = [],
): Map<string, PhoneBookState> {
  const dbPath = getDatabasePath();
  initializeDatabase(dbPath);
  const tasks = listDownloadTasks(dbPath);
  return derivePhoneStates(productIds, tasks, getStageProgress(), wants);
}
