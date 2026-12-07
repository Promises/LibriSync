package expo.modules.rustbridge.reconcile

import android.content.Context
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.util.Log
import expo.modules.rustbridge.BookIdentity
import expo.modules.rustbridge.ExpoRustBridgeModule
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Settings → Storage → Update Tags: bring books downloaded before the identity tags
 * existed up to date, so the folder scan (and Audiobookshelf) can recognise them by
 * their tags rather than their names.
 *
 * Only an M4B/M4A's metadata block is rewritten, crash-safely, in place
 * (`rust_core::tags::write_m4b_file`): the audio is never touched or copied, and a file
 * is valid at every moment, so the app being killed part-way is harmless. A run reads
 * each file's tags first and skips the ones already current, which also makes an
 * interrupted run resume where it stopped. MP3 downloads are left alone: their tags sit
 * before the audio, so updating them would mean copying the whole file.
 */
object TagUpdater {
    private const val TAG = "TagUpdater"
    private const val PREFS = "tag_updater"
    private const val KEY_LAST = "last_run"

    /** One run at a time, process-wide: the Settings screen's busy state doesn't survive leaving it. */
    private val running = AtomicBoolean(false)

    data class Summary(
        val ranAt: Long,
        val durationMs: Long,
        /** Recorded downloads looked at. */
        val books: Int,
        val updated: Int,
        val current: Int,
        /** MP3 (or other) downloads, which aren't retagged. */
        val skipped: Int,
        /** Files that couldn't be opened: moved, deleted, or the folder unavailable. */
        val unavailable: Int,
        val failed: Int,
        val errors: List<String>,
    ) {
        fun toJson(): JSONObject = JSONObject()
            .put("ranAt", ranAt).put("durationMs", durationMs).put("books", books)
            .put("updated", updated).put("current", current).put("skipped", skipped)
            .put("unavailable", unavailable).put("failed", failed)
            .put("errors", JSONArray(errors.take(20)))
    }

    fun run(context: Context, dbPath: String): Summary {
        if (!running.compareAndSet(false, true)) {
            throw IllegalStateException("Tags are already being updated")
        }
        try {
            return runOnce(context, dbPath)
        } finally {
            running.set(false)
        }
    }

    private fun runOnce(context: Context, dbPath: String): Summary {
        val started = System.currentTimeMillis()
        val errors = mutableListOf<String>()
        val saved = DownloadReconciler.savedDownloads(dbPath, errors)
            ?: throw IllegalStateException(errors.firstOrNull() ?: "Could not read the downloads")
        var updated = 0
        var current = 0
        var skipped = 0
        var unavailable = 0
        var failed = 0

        for ((bookId, location) in saved) {
            val name = Uri.decode(location).lowercase()
            if (!(name.endsWith(".m4b") || name.endsWith(".m4a"))) {
                skipped++
                continue
            }
            val ids = BookIdentity.of(bookMetadata(dbPath, bookId))
            if (ids == null) {
                skipped++
                continue
            }
            val pfd = open(context, location)
            if (pfd == null) {
                unavailable++
                continue
            }
            val result = pfd.use { fd ->
                val params = JSONObject()
                    .put("fd", fd.fd)
                    .put("source", ids.source)
                    .put("id", ids.id)
                    .put("asin", ids.asin ?: JSONObject.NULL)
                    .put("isbn", ids.isbn ?: JSONObject.NULL)
                runCatching { JSONObject(ExpoRustBridgeModule.nativeRetagFile(params.toString())) }
                    .getOrElse { JSONObject().put("success", false).put("error", it.message) }
            }
            if (!result.optBoolean("success")) {
                failed++
                errors.add("$bookId: ${result.optString("error")}")
                continue
            }
            when (result.optJSONObject("data")?.optString("result")) {
                "updated" -> updated++
                "current" -> current++
                else -> skipped++
            }
        }

        val summary = Summary(
            started, System.currentTimeMillis() - started, saved.size,
            updated, current, skipped, unavailable, failed, errors,
        )
        Log.i(TAG, "Tags: ${summary.toJson()}")
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
            .putString(KEY_LAST, summary.toJson().toString()).apply()
        return summary
    }

    /** The last run's summary as JSON, or null if it never ran. */
    fun lastRunJson(context: Context): String? =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString(KEY_LAST, null)

    /** What [BookIdentity] needs from the book's row: its id, store and ISBN. */
    private fun bookMetadata(dbPath: String, bookId: String): Map<String, Any?>? {
        val params = JSONObject().put("db_path", dbPath).put("asin", bookId)
        val response = runCatching { JSONObject(ExpoRustBridgeModule.nativeGetBookByAsin(params.toString())) }.getOrNull()
        val book = response?.takeIf { it.optBoolean("success") }?.optJSONObject("data") ?: return null
        return mapOf("audible_asin" to bookId, "source" to book.opt("source"), "isbn" to book.opt("isbn"))
    }

    private fun open(context: Context, location: String): ParcelFileDescriptor? = try {
        if (location.startsWith("content:")) {
            context.contentResolver.openFileDescriptor(Uri.parse(location), "rw")
        } else {
            ParcelFileDescriptor.open(File(location.removePrefix("file://")), ParcelFileDescriptor.MODE_READ_WRITE)
        }
    } catch (e: Exception) {
        Log.w(TAG, "Could not open $location to update its tags: ${e.message}")
        null
    }
}
