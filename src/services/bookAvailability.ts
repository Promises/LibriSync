/**
 * Whether a library book can be downloaded right now, and for how long — the two
 * things Audible Plus titles and absent books add to a row.
 */
import { accountProvider } from '../../modules/expo-rust-bridge';
import type { Account, Book } from '../../modules/expo-rust-bridge';

/** Why an absent book can't be downloaded, for the detail view and a refused download. */
export const UNAVAILABLE_EXPLANATION =
  "Your last full sync didn't list this book for your account, or the account can't use it " +
  'right now: a pre-order not released yet, or an Audible Plus title without an active ' +
  'membership. With "Import Audible Plus Titles" turned off in Settings, Plus titles also ' +
  'become unavailable after the next sync. Sync your library to check again.';

/** Absent books stay listed (a downloaded copy is still yours) but can't be downloaded. */
export function isUnavailable(book: Book): boolean {
  return book.absent === true;
}

/** Whether the last complete sync of this account didn't list the book. */
export function isAbsentFor(book: Book, accountId: string): boolean {
  return (book.absent_accounts ?? []).includes(accountId);
}

/** Whether this account holds the book through Audible Plus rather than owning it. */
export function isPlusFor(book: Book, accountId: string): boolean {
  return (book.plus_accounts ?? []).includes(accountId);
}

/**
 * An Audible Plus catalogue title for at least one linked account: borrowed with a
 * membership, not owned. Falls back to the title-wide `is_ayce` only when the per-account
 * list is missing altogether — this is a label, never a permission.
 */
export function isPlusTitle(book: Book): boolean {
  if ((book.source ?? 'audible') !== 'audible') return false;
  return book.plus_accounts ? book.plus_accounts.length > 0 : book.is_ayce === true;
}

/**
 * The account a download (or a podcast's episode sync) acts through: among the owners
 * that still have the book, the one the library is filtered to, else the first. When no
 * owner has it any more, the same choice among all owners — callers refuse absent books
 * separately, and a podcast parent's episodes can outlive it. With no owners at all, the
 * filtered account, if any.
 */
export function downloadAccountIdFor(
  book: Book,
  ownerIds: string[],
  filteredAccountId: string | null,
): string | null {
  const pick = (ids: string[]): string | undefined =>
    filteredAccountId && ids.includes(filteredAccountId) ? filteredAccountId : ids[0];
  const holding = ownerIds.filter((accountId) => !isAbsentFor(book, accountId));
  return pick(holding) ?? pick(ownerIds) ?? filteredAccountId ?? null;
}

/**
 * When a Plus title leaves the library, or null when it doesn't expire (or the stored
 * date is unreadable). Rust stores an ISO date-time; SQLite's space-separated form is
 * accepted too. A bare date is a calendar day, so it is read as local midnight: parsed
 * as UTC (what `new Date` does with one), it would show a day early west of UTC.
 */
export function plusAvailableUntil(book: Book): Date | null {
  const value = book.included_until?.trim();
  if (!value) return null;
  const dateOnly = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  const date = dateOnly
    ? new Date(Number(dateOnly[1]), Number(dateOnly[2]) - 1, Number(dateOnly[3]))
    : new Date(value.replace(' ', 'T'));
  return Number.isNaN(date.getTime()) ? null : date;
}

export function formatAvailableUntil(date: Date): string {
  return date.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
}

/**
 * The Plus label for a row (`row`) or the detail view (`detail`). `accountNames` names
 * the accounts holding the book through Plus; pass it when the book is linked to more
 * than one account, so a title one account owns and another borrows isn't read as
 * borrowed by both.
 */
export function plusLabel(book: Book, variant: 'row' | 'detail', accountNames?: string[]): string {
  const until = plusAvailableUntil(book);
  const whose = accountNames && accountNames.length > 0 ? accountNames.join(', ') : null;
  if (variant === 'row') {
    const plus = whose ? `Audible Plus (${whose})` : 'Audible Plus';
    return until ? `${plus} · until ${formatAvailableUntil(until)}` : plus;
  }
  const title = whose ? `Audible Plus title for ${whose}` : 'Audible Plus title';
  return until
    ? `${title}, available until ${formatAvailableUntil(until)}`
    : `${title}, available while your membership lasts`;
}

export type RemovalTarget =
  | { account: Account }
  /** No signed-in Audible account holds the book through Plus and still has it. */
  | { reason: 'no_owner' }
  /** Several accounts hold it through Plus and the library isn't filtered to one of them. */
  | { reason: 'several_owners' };

/**
 * The Audible account a "Remove from Audible library" acts on: the one the library is
 * filtered to, else the book's only Plus holder. Only accounts whose link is Plus count —
 * an owned copy is never offered for removal, even when another account borrows the same
 * title — and an account whose last sync no longer listed the book has nothing to remove.
 * Never guesses between several.
 */
export function removalTargetFor(
  book: Book,
  ownerIds: string[],
  accounts: Account[],
  filteredAccountId: string | null,
): RemovalTarget {
  const holders = accounts.filter(
    (account) => accountProvider(account) === 'audible'
      && ownerIds.includes(account.account_id)
      && isPlusFor(book, account.account_id)
      && !isAbsentFor(book, account.account_id),
  );
  const chosen = filteredAccountId
    ? holders.find((account) => account.account_id === filteredAccountId)
    : holders.length === 1 ? holders[0] : undefined;
  if (chosen) return { account: chosen };
  return { reason: !filteredAccountId && holders.length > 1 ? 'several_owners' : 'no_owner' };
}
