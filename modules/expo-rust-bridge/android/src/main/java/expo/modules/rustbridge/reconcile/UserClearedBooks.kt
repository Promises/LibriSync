package expo.modules.rustbridge.reconcile

import android.content.Context

/**
 * Books the user marked as not downloaded ("Mark as Not Downloaded", "Remove from
 * phone"). Their files may still be in the download folder — "Clear Status Only" leaves
 * them, and "Delete file" removes only the first file of an MP3-per-chapter book — so
 * without this an automatic reconcile would find them and mark them downloaded again,
 * undoing what the user just did.
 *
 * Automatic runs skip these books in discovery. The user's own scan may link them, which
 * removes the mark, as does a new download of the book or linking a file to it by hand.
 */
object UserClearedBooks {
    private const val PREFS_NAME = "download_reconcile"
    private const val KEY = "user_cleared_books"
    private val lock = Any()

    fun all(context: Context): Set<String> = synchronized(lock) {
        prefs(context).getStringSet(KEY, emptySet())?.toSet() ?: emptySet()
    }

    fun add(context: Context, bookId: String) = update(context) { it.add(bookId) }

    fun remove(context: Context, bookId: String) = removeAll(context, listOf(bookId))

    fun removeAll(context: Context, bookIds: Collection<String>) {
        if (bookIds.isEmpty()) return
        update(context) { it.removeAll(bookIds.toSet()) }
    }

    /** Edits a copy: the set a SharedPreferences hands out must not be modified. */
    private fun update(context: Context, change: (MutableSet<String>) -> Boolean) = synchronized(lock) {
        val prefs = prefs(context)
        val ids = (prefs.getStringSet(KEY, emptySet()) ?: emptySet()).toMutableSet()
        if (change(ids)) prefs.edit().putStringSet(KEY, ids).apply()
        Unit
    }

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
}
