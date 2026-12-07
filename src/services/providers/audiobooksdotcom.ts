/**
 * Audiobooks.com account behaviour. The store is DRM-free; the Rust provider signs in
 * through the store's app API and keeps only the session token, which has no refresh
 * grant, so expiry means signing in again. See `storeAccount.ts` for the shared parts.
 */
import { storeSignOut } from './storeAccount';

export const SELECTED_AUDIOBOOKSDOTCOM_ACCOUNT_KEY = 'selected_audiobooksdotcom_account_id';

export const signOutAudiobooksdotcom = storeSignOut(SELECTED_AUDIOBOOKSDOTCOM_ACCOUNT_KEY);
