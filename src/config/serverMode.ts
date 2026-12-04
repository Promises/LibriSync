/**
 * Whether this build includes connected mode (the app as a client of a LibriSync
 * Server; see https://github.com/Promises/librisync-server/blob/main/CONNECTED_MODE.md).
 *
 * A build-time flag: `extra.enableServerMode` in app.config.js, on in every build
 * unless it was built with `ENABLE_SERVER_MODE=false`. With the flag off no
 * connected-mode UI is reachable and nothing in the server services runs.
 */
import Constants from 'expo-constants';

export function isServerModeEnabled(): boolean {
  return Constants.expoConfig?.extra?.enableServerMode ?? true;
}
