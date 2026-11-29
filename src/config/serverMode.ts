/**
 * STUB (UI branch) — the plumbing branch owns the real file; take theirs on merge.
 */
import Constants from 'expo-constants';

/** Build-time flag: `ENABLE_SERVER_MODE` → `extra.enableServerMode` in app.config.js. */
export function isServerModeEnabled(): boolean {
  return Constants.expoConfig?.extra?.enableServerMode === true;
}
