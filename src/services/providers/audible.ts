/**
 * Audible-specific account behaviour, extracted from the old SimpleAccountScreen
 * so the unified Accounts screen can stay provider-agnostic.
 *
 * Anything here exists because Audible needs it and the other providers don't:
 * a region, an expiring token, background workers, and a download directory that
 * must be picked before a sync can write anything.
 */
import { Alert, Platform } from 'react-native';
import * as SecureStore from 'expo-secure-store';
import {
  accountProvider,
  cancelAllBackgroundTasks,
  clearLicenseThrottle,
  deleteAccount,
  getAudibleRegistrationStatus,
  saveAccount,
  scheduleLibrarySync,
  scheduleTokenRefresh,
  setDownloadDirectory,
} from '../../../modules/expo-rust-bridge';
import type { Account, AudibleRegistrationStatus } from '../../../modules/expo-rust-bridge';
import { isDemoAccount } from '../demo/demoMode';
import { runReconcile } from '../reconcile';
import { pickDirectoryUri } from '../../utils/pickDirectory';

/** Judged by the Rust core (`registration_profiles.rs`), which knows every profile. */
function registrationStatus(account: Account): AudibleRegistrationStatus | null {
  if (accountProvider(account) !== 'audible' || isDemoAccount(account)) return null;
  return getAudibleRegistrationStatus(account);
}

/**
 * Whether Audible refuses downloads to this account's registration, so that it should
 * sign in again. A sign-in replaces the device registration. Never relabel a stored
 * identity in place, as its keys and tokens belong to the original device.
 */
export function isLegacyAudibleRegistration(account: Account): boolean {
  return registrationStatus(account)?.sign_in_again ?? false;
}

/** The refused registration profiles among these accounts, by id. */
export function legacyAudibleProfiles(accounts: Account[]): string[] {
  const ids = accounts
    .map(registrationStatus)
    .filter((status) => status?.sign_in_again)
    .map((status) => status?.profile_id ?? '');
  return [...new Set(ids)];
}

/**
 * Whether the chosen audio quality (xHE-AAC or Spatial) needs this account to sign in
 * again as Android. Until it does, its downloads are Standard.
 */
export function needsAndroidRegistration(account: Account): boolean {
  return registrationStatus(account)?.needs_android ?? false;
}

/**
 * Which Audible account the app last had selected.
 *
 * LibraryScreen reads this key directly (for demo-mode detection and its default
 * account filter), so it must keep being written even though the Accounts screen
 * now tracks selection across every provider.
 */
export const SELECTED_AUDIBLE_ACCOUNT_KEY = 'selected_audible_account_id';

const DOWNLOAD_PATH_KEY = 'download_path';

/** Audible accounts carry their region on the account, older ones on the identity. */
function getAccountLocale(account: Account | null) {
  return account?.locale || account?.identity?.locale || null;
}

export function getLocaleCode(account: Account | null): string {
  return getAccountLocale(account)?.country_code || '';
}

/**
 * Where the user can see and remove the device registrations on the account's Amazon
 * login: "amazon.co.uk → Devices" for an audible.co.uk account. Each sign-in registers a
 * device, and nothing in the app deregisters the previous one.
 */
export function amazonDevicesLocation(account: Account | null): string {
  const domain = getAccountLocale(account)?.domain ?? '';
  const site = domain.startsWith('audible.')
    ? `amazon.${domain.slice('audible.'.length)}`
    : 'your Amazon account';
  return `${site} → Devices`;
}

/**
 * What a Sign In Again leaves on Amazon. The app never deregisters (unverified against
 * the live API), so each sign-in's device registration stays on the Amazon login:
 * `replaced` after the account took the new sign-in (the old registration remains),
 * `refused` after a sign-in to a different account was not saved (its new one remains).
 */
export const audibleRegistrationsLeftBehind = {
  replaced: (existing: Account) =>
    'The previous device registration stays listed on the Amazon account; you can '
    + `remove it at ${amazonDevicesLocation(existing)}.`,
  refused: (fresh: Account) =>
    'That sign-in still registered a device on the Amazon account you used, and it '
    + `stays listed there; you can remove it at ${amazonDevicesLocation(fresh)}.`,
};

/**
 * The other marketplaces an Audible account's library sync also reads (lowercase
 * country codes), without its own.
 */
export function getAdditionalMarketplaces(account: Account | null): string[] {
  const home = getLocaleCode(account).toLowerCase();
  return (account?.additional_marketplaces ?? [])
    .map((code) => code.toLowerCase())
    .filter((code, index, all) => !!code && code !== home && all.indexOf(code) === index);
}

/**
 * The account's region: "United States (US)", or every marketplace its sync reads as
 * codes, home first ("US + UK"), when it scans more than its own.
 */
export function formatAudibleAccountRegion(account: Account): string {
  const locale = getAccountLocale(account);
  const countryCode = locale?.country_code || '';
  const extras = getAdditionalMarketplaces(account);
  if (extras.length > 0) {
    return [countryCode || '?', ...extras].map((code) => code.toUpperCase()).join(' + ');
  }
  const countrySuffix = countryCode ? ` (${countryCode.toUpperCase()})` : '';

  return `${locale?.name || countryCode.toUpperCase() || 'Unknown Region'}${countrySuffix}`;
}

/**
 * Prefer the name the user saved, but ignore a saved name that is nothing but the
 * bare region — that is what an unnamed account ends up with, and the customer
 * name from the API reads better.
 */
export function formatAudibleAccountName(account: Account): string {
  const countryCode = getLocaleCode(account).toUpperCase();
  const bareRegionName = countryCode ? `(${countryCode})` : '';
  const savedName = account.account_name?.trim();

  if (savedName && savedName !== bareRegionName) {
    return savedName;
  }

  const customerName = account.identity?.customer_info?.name?.trim()
    || account.identity?.customer_info?.given_name?.trim();
  const regionSuffix = countryCode ? ` (${countryCode})` : '';

  return `${customerName || 'Audible Account'}${regionSuffix}`;
}

function promptForDownloadDirectory(): Promise<boolean> {
  return new Promise(resolve => {
    let settled = false;
    const finish = (value: boolean) => {
      if (!settled) {
        settled = true;
        resolve(value);
      }
    };

    Alert.alert(
      'Download Directory Required',
      'Choose a download directory before syncing your library.',
      [
        { text: 'Cancel', style: 'cancel', onPress: () => finish(false) },
        { text: 'Choose', onPress: () => finish(true) },
      ],
      { cancelable: true, onDismiss: () => finish(false) }
    );
  });
}

/**
 * Resolve the download directory, asking the user to pick one the first time.
 *
 * Returns null when the user backs out, which callers treat as "abort the sync"
 * rather than an error.
 */
export async function ensureDownloadDirectory(): Promise<string | null> {
  try {
    const savedPath = await SecureStore.getItemAsync(DOWNLOAD_PATH_KEY);
    if (savedPath) {
      if (Platform.OS === 'android') {
        setDownloadDirectory(savedPath);
      }
      return savedPath;
    }

    const shouldChoose = await promptForDownloadDirectory();
    if (!shouldChoose) return null;

    const selectedUri = await pickDirectoryUri();
    if (!selectedUri) return null;

    await SecureStore.setItemAsync(DOWNLOAD_PATH_KEY, selectedUri);
    if (Platform.OS === 'android') {
      setDownloadDirectory(selectedUri);
    }

    return selectedUri;
  } catch (error: any) {
    console.error('[providers/audible] Directory picker error:', error);
    Alert.alert('Download Directory Required', error.message || 'Failed to select directory');
    return null;
  }
}

/**
 * Reconcile the download folder against the freshly synced library: link files already
 * there (so a reinstall doesn't present the whole library as un-downloaded) and notice
 * deleted ones. See `services/reconcile.ts`.
 *
 * Android-only; returns the number of books linked, or null when nothing ran.
 */
export async function linkExistingDownloads(downloadDir: string | null): Promise<number | null> {
  if (Platform.OS !== 'android' || !downloadDir) return null;

  try {
    const result = await runReconcile('library_sync');
    if (!result || result.aborted) return null;
    if (result.errors.length > 0) {
      console.warn('[providers/audible] Download folder reconcile warnings:', result.errors);
    }
    return result.linked;
  } catch (error) {
    console.warn('[providers/audible] Download folder reconcile failed:', error);
    return null;
  }
}

/** Start the background sync/token workers the user has configured in Settings. */
export async function scheduleWorkersFromSettings(): Promise<void> {
  try {
    const syncFrequency = await SecureStore.getItemAsync('sync_frequency');
    const syncWifiOnly = await SecureStore.getItemAsync('sync_wifi_only');
    const autoTokenRefresh = await SecureStore.getItemAsync('auto_token_refresh');

    if (syncFrequency && syncFrequency !== 'manual') {
      const hours = parseInt(syncFrequency.replace('h', ''), 10);
      scheduleLibrarySync(hours, syncWifiOnly !== 'false');
      console.log(`[providers/audible] Library sync scheduled: every ${hours} hours`);
    }

    // Backup only — a just-in-time refresh already runs before each API call.
    if (autoTokenRefresh !== 'false') {
      scheduleTokenRefresh(24);
      console.log('[providers/audible] Token refresh scheduled: every 24 hours (backup mode)');
    }
  } catch (error) {
    console.error('[providers/audible] Failed to schedule workers:', error);
  }
}

/**
 * Persist a freshly logged-in Audible account.
 *
 * The demo account is deliberately never written to SQLite — it only ever lives
 * in memory and in the selected-account key.
 *
 * Signing in again also lifts the account's licence-throttle cooldown (upstream
 * fb8b53cf): it is a new registration, and the user re-authenticating is the clearest
 * sign they want to try again rather than wait out the hour.
 *
 * Saved as a sign-in: this is the one save allowed to replace the stored device
 * registration (Sign In Again); every other save keeps it.
 */
export async function persistAudibleAccount(dbPath: string, account: Account): Promise<void> {
  if (isDemoAccount(account)) return;

  await saveAccount(dbPath, account, { fromSignIn: true });
  await clearLicenseThrottle(account.account_id);
  const expiresAt = account.identity?.access_token?.expires_at;
  if (expiresAt) {
    await SecureStore.setItemAsync('token_expires_at', expiresAt);
  }
  await scheduleWorkersFromSettings();
}

/** The Amazon user id an Audible account belongs to. */
function audibleUserId(account: Account): string {
  return (
    account.identity?.amazon_account_id
    || account.identity?.customer_info?.user_id
    // Ids are `${user_id}:${country_code}`; accounts from before 2026-06 are the bare id.
    || account.account_id.split(':')[0]
  ).toLowerCase();
}

/**
 * The account to save after signing an existing Audible account in again, or null
 * when the fresh sign-in is a different account (another Amazon login or store).
 *
 * The result keeps the existing `account_id`, so saving it updates the existing row in
 * place: the new registration replaces the old one, while the stored marketplaces and
 * library-scan flag are kept (`saveAccount` never writes either). They are copied here
 * too only so the screen's in-memory copy matches the row. Matching on user and store
 * rather than on the id also covers accounts from before 2026-06, whose id is the bare
 * user id where a fresh login builds `${user_id}:${country_code}`. Activation bytes
 * belong to the Amazon account, not the device, so the stored ones stay valid.
 */
export function mergeAudibleSignInAgain(existing: Account, fresh: Account): Account | null {
  const sameUser = audibleUserId(fresh) === audibleUserId(existing);
  // An account saved without a region can't be checked; the fresh login supplies one.
  const existingStore = getLocaleCode(existing).toLowerCase();
  const sameStore = !existingStore || getLocaleCode(fresh).toLowerCase() === existingStore;
  if (!sameUser || !sameStore) return null;
  return {
    ...fresh,
    account_id: existing.account_id,
    decrypt_key: existing.decrypt_key || fresh.decrypt_key,
    library_scan: existing.library_scan ?? fresh.library_scan,
    additional_marketplaces: existing.additional_marketplaces,
  };
}

/**
 * Remove an Audible account and the loose SecureStore state that predates
 * accounts living in SQLite.
 *
 * Note `cancelAllBackgroundTasks()` is not Audible-scoped — it stops every
 * provider's workers. That is pre-existing behaviour, kept as-is here.
 */
export async function signOutAudible(dbPath: string, account: Account): Promise<void> {
  try {
    cancelAllBackgroundTasks();
  } catch (error) {
    console.error('[providers/audible] Failed to cancel background tasks:', error);
  }

  // Delete from SQLite first; otherwise a restart or focus reload restores the login.
  if (account.account_id && !isDemoAccount(account)) {
    await deleteAccount(dbPath, account.account_id);
  }

  await Promise.all([
    // Clearing this also leaves demo mode, which LibraryScreen detects from it.
    SecureStore.deleteItemAsync(SELECTED_AUDIBLE_ACCOUNT_KEY),
    SecureStore.deleteItemAsync('audible_account'),
    SecureStore.deleteItemAsync('token_expires_at'),
    SecureStore.deleteItemAsync('last_sync_date'),
    SecureStore.deleteItemAsync('audible_access_token'),
    SecureStore.deleteItemAsync('audible_refresh_token'),
    SecureStore.deleteItemAsync('audible_token_expires_at'),
    SecureStore.deleteItemAsync('audible_device_serial'),
    SecureStore.deleteItemAsync('audible_locale_code'),
  ]);
}
