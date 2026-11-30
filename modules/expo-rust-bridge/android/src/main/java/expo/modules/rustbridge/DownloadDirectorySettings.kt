package expo.modules.rustbridge

import android.content.Context

/**
 * The native copy of the user's download folder (`app_settings/download_directory`).
 *
 * JS owns the setting (SecureStore `download_path`) and mirrors it here through
 * `setDownloadDirectory`, so the background workers — sync, auto-download, wants,
 * download folder reconcile — can find the folder without JS.
 */
object DownloadDirectorySettings {
  private const val PREFS_NAME = "app_settings"
  private const val PREF_DOWNLOAD_DIRECTORY = "download_directory"

  fun save(context: Context, directory: String) {
    context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
      .edit()
      .putString(PREF_DOWNLOAD_DIRECTORY, directory)
      .apply()
  }

  fun get(context: Context): String? =
    context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
      .getString(PREF_DOWNLOAD_DIRECTORY, null)
      ?.takeIf { it.isNotBlank() }
}
