/**
 * The folder picker, with a fallback for an expo-file-system failure on Android.
 *
 * `Directory.pickDirectoryAsync` launches through an ActivityResultLauncher registered
 * when the activity was created. If Android recreated the activity while the JS runtime
 * survived, that launcher belongs to the old activity and launching throws
 * `IllegalStateException: Attempting to launch an unregistered ActivityResultLauncher`
 * (seen on a Pixel 10). Only on that error, the native `pickDirectoryNative()` — which
 * starts the picker on the current activity without a pre-registered launcher — is used
 * instead. Any other failure is passed on.
 */
import { Platform } from 'react-native';
import { Directory, Paths } from 'expo-file-system';
import { pickDirectoryNative } from '../../modules/expo-rust-bridge';

const UNREGISTERED_LAUNCHER = /unregistered ActivityResultLauncher/i;

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Let the user pick a folder. Resolves with its URI (on Android a SAF tree URI the app
 * holds a persisted read/write permission for), or null when the user cancels.
 */
export async function pickDirectoryUri(): Promise<string | null> {
  try {
    const directory = await Directory.pickDirectoryAsync(
      Platform.OS === 'android' ? undefined : Paths.document?.uri,
    );
    return directory?.uri ?? null;
  } catch (error) {
    const message = messageOf(error);
    if (Platform.OS === 'android' && UNREGISTERED_LAUNCHER.test(message)) {
      console.warn('[pickDirectory] Expo picker unavailable after activity recreation; using the native picker');
      return pickDirectoryNative();
    }
    if (/cancel/i.test(message)) return null;
    throw error;
  }
}

/** {@link pickDirectoryUri}, as an expo-file-system `Directory`. */
export async function pickDirectory(): Promise<Directory | null> {
  const uri = await pickDirectoryUri();
  return uri ? new Directory(uri) : null;
}
