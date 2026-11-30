package expo.modules.rustbridge

import android.content.Context

/**
 * Whether the phone is connected to a LibriSync Server ("connected mode",
 * server/CONNECTED_MODE.md), as the native side sees it.
 *
 * Written by JS (`src/services/server/connection.ts` → `setServerConnection`) when the
 * phone pairs or disconnects; read by every phone-side sync / auto-download path, which
 * must stand down while connected — the server owns the store accounts then, and the
 * phone's own copies are *paused* (kept, not synced, not used for downloads).
 *
 * Only the connected account's id is kept here. Its credentials (server URL + device
 * token) live where every provider's do, in the `Accounts` table, and the wants worker
 * reads them from there.
 */
object ServerModeState {
    private const val PREFS_NAME = "server_mode"
    private const val PREF_ACCOUNT_ID = "account_id"

    fun connectedAccountId(context: Context): String? =
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(PREF_ACCOUNT_ID, null)
            ?.takeIf { it.isNotBlank() }

    /** Connected ⇒ the phone's own store accounts are paused. */
    fun isStandalonePaused(context: Context): Boolean = connectedAccountId(context) != null

    fun setConnected(context: Context, accountId: String) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(PREF_ACCOUNT_ID, accountId)
            .apply()
    }

    fun clear(context: Context) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .remove(PREF_ACCOUNT_ID)
            .apply()
    }
}
