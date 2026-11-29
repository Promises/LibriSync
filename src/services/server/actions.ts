/**
 * STUB (UI branch) — the plumbing branch owns the real file; take theirs on merge.
 */

function notImplemented(): never {
  throw new Error('server actions: not implemented (UI-branch stub)');
}

/** POST /books/{id}/download — throws ServerApiError `account_cooldown` (409) unless forced. */
export async function getOnServer(_id: string, _force?: boolean): Promise<void> {
  return notImplemented();
}

/** Fetch the device plan and enqueue the download on the phone. */
export async function downloadToPhone(_id: string): Promise<void> {
  return notImplemented();
}

/** Queue on the server and add a want, so the phone pulls it once the server has it. */
export async function serverThenPhone(_id: string): Promise<void> {
  return notImplemented();
}
