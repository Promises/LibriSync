package expo.modules.rustbridge.workers

import java.util.Locale

/**
 * The order a background job works through several accounts in. Always starting with the
 * first account starves the last ones whenever a run is cut short (WorkManager's time limit,
 * a process kill) or shares a budget (auto-download's per-run cap): they would wait forever
 * behind an account with a long library or a long backlog. So each run starts with the
 * account after the one the previous run served last.
 *
 * Pure, so it is unit-tested without Android.
 */
object AccountRotation {
    /**
     * Indices of [ids] in the order to serve them: starting after [lastServed], wrapping
     * round. In the stored order when [lastServed] is null or no longer one of them (ids are
     * compared trimmed and case-insensitively, as the database does).
     */
    fun order(ids: List<String>, lastServed: String?): List<Int> {
        val last = lastServed?.let(::normalise)
        val at = if (last == null) -1 else ids.indexOfFirst { normalise(it) == last }
        val start = if (at < 0) 0 else (at + 1) % ids.size
        return ids.indices.map { (start + it) % ids.size }
    }

    private fun normalise(id: String): String = id.trim().lowercase(Locale.ROOT)
}
