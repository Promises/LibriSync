/**
 * Which phone store accounts the user moved to the server during the connect flow
 * (signed the same store in on the server). These are the accounts that are paused
 * on the phone while connected and resume on disconnect.
 *
 * Only the ids are kept; the accounts themselves stay in the phone DB untouched.
 */
import * as SecureStore from 'expo-secure-store';

const MOVED_ACCOUNTS_KEY = 'server_moved_account_ids';

export async function getMovedAccountIds(): Promise<string[]> {
  try {
    const raw = await SecureStore.getItemAsync(MOVED_ACCOUNTS_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : [];
    return Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === 'string') : [];
  } catch (error) {
    console.warn('[movedAccounts] Could not read moved accounts:', error);
    return [];
  }
}

export async function markAccountMoved(accountId: string): Promise<void> {
  const ids = await getMovedAccountIds();
  if (ids.includes(accountId)) return;
  await SecureStore.setItemAsync(MOVED_ACCOUNTS_KEY, JSON.stringify([...ids, accountId]));
}

/** On disconnect: every moved account resumes on the phone. */
export async function clearMovedAccounts(): Promise<void> {
  await SecureStore.deleteItemAsync(MOVED_ACCOUNTS_KEY);
}
