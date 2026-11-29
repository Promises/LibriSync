/**
 * Which per-book actions apply, from the book's server state and phone state.
 * Shared by the library row's quick action and the book sheet so they never disagree.
 */
import type { PhoneState } from '../../services/server/phoneState';
import type { AccountView, BookView } from '../../services/server/types';

export type BookAction = 'server' | 'force' | 'phone' | 'both' | 'forceBoth' | 'remove' | 'stopWaiting';

/** The owning account that is in a licence cooldown right now, if any. */
export function coolingAccount(book: BookView, accounts: AccountView[], now: number): AccountView | undefined {
  return accounts.find(
    (a) => book.accounts.includes(a.id)
      && a.cooldownUntil !== null
      && new Date(a.cooldownUntil).getTime() > now,
  );
}

export function availableActions(
  book: BookView,
  phone: PhoneState,
  cooling: boolean,
): BookAction[] {
  const inFlight = book.status === 'queued' || book.status === 'downloading';
  const onServer = book.status === 'downloaded';
  const canQueue = !inFlight && !onServer;
  const actions: BookAction[] = [];

  if (onServer && phone === 'not_on_phone') actions.push('phone');
  if (canQueue && phone === 'not_on_phone') actions.push(cooling ? 'forceBoth' : 'both');
  if (canQueue) actions.push(cooling ? 'force' : 'server');
  if (phone === 'waiting_for_server') actions.push('stopWaiting');
  if (phone === 'on_phone') actions.push('remove');
  return actions;
}

export const ACTION_LABELS: Record<BookAction, string> = {
  server: 'Get on server',
  force: 'Download anyway',
  phone: 'Download to phone',
  both: 'Server + phone',
  forceBoth: 'Download anyway, then to phone',
  remove: 'Remove from phone',
  stopWaiting: 'Stop waiting for server',
};

export const ACTION_ICONS: Record<BookAction, string> = {
  server: 'cloud-download-outline',
  force: 'snow-outline',
  phone: 'download-outline',
  both: 'phone-portrait-outline',
  forceBoth: 'snow-outline',
  remove: 'trash-outline',
  stopWaiting: 'close-circle-outline',
};

/** The one action worth a button on the row itself, if any. */
export function quickAction(actions: BookAction[]): BookAction | null {
  if (actions.includes('phone')) return 'phone';
  if (actions.includes('server')) return 'server';
  return null;
}
