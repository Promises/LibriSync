/**
 * Whether this build includes connected mode (the app as a client of a LibriSync
 * Server; see server/CONNECTED_MODE.md).
 *
 * A build-time flag: `ENABLE_SERVER_MODE=true` → `extra.enableServerMode` in
 * app.config.js. GitHub release builds and dev builds have it; Play builds don't.
 * With the flag off no connected-mode UI is reachable and nothing in the server
 * services runs.
 */
import Constants from 'expo-constants';

export function isServerModeEnabled(): boolean {
  return Constants.expoConfig?.extra?.enableServerMode ?? __DEV__;
}
