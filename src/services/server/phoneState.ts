/**
 * STUB (UI branch) — the plumbing branch owns the real file; take theirs on merge.
 */

export type PhoneState = 'onPhone' | 'downloading' | 'waitingForServer' | 'notOnPhone';

/** The phone-side state of each book, by product id. */
export async function getPhoneStates(_productIds: string[]): Promise<Record<string, PhoneState>> {
  return {};
}
