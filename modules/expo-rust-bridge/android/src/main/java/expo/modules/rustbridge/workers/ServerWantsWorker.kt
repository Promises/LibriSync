package expo.modules.rustbridge.workers

import android.content.Context
import android.util.Log
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import expo.modules.rustbridge.AppPaths
import expo.modules.rustbridge.DownloadDirectorySettings
import expo.modules.rustbridge.DownloadService
import expo.modules.rustbridge.ExpoRustBridgeModule
import expo.modules.rustbridge.ServerApi
import expo.modules.rustbridge.StageProgressStore
import expo.modules.rustbridge.reconcile.DownloadReconciler
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

/**
 * Connected mode's "server + phone": pulls the books this device wants onto the phone
 * once the LibriSync Server has them (server/CONNECTED_MODE.md, "Device wants").
 *
 * Each run:
 *  1. `GET /api/v1/devices/me/wants`;
 *  2. a want whose book is already saved on the phone (a completed local task **with**
 *     an output path — the rule the Library uses) is done: `DELETE` it;
 *  3. a `ready` want whose files are already in the download folder, where a download
 *     would put them (`DownloadReconciler.linkIfAlreadyPresent`), is linked instead of
 *     downloaded, and its want deleted;
 *  4. any other `ready` want is enqueued through the generic provider path
 *     (`DownloadService.enqueueProviderBook("librisync", …)`), whose plan comes from the
 *     Rust `librisync` provider. The service ignores a book it is already working on, so
 *     a run that overlaps an earlier one's download doesn't duplicate it.
 *
 * The want is deleted on the run *after* the download finishes, not when it is enqueued,
 * so a download that fails or is cancelled stays wanted and is retried.
 *
 * Runs periodically (WorkManager, ≥ 15 min, Wi-Fi only unless auto-download's Wi-Fi
 * setting says otherwise) and once on demand when the app comes to the foreground
 * (`WorkerScheduler.runServerWantsNow`). A no-op when the phone isn't connected.
 *
 * Starting the download service from the background is not always allowed (Android 12+
 * restricts foreground-service starts). A refused start leaves the want in place; the
 * next foreground run picks it up.
 */
class ServerWantsWorker(
    context: Context,
    params: WorkerParameters
) : CoroutineWorker(context, params) {

    companion object {
        private const val TAG = "ServerWantsWorker"
        private const val PROVIDER = "librisync"
    }

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val server = ServerApi.connect(applicationContext)
        if (server == null) {
            Log.d(TAG, "Not connected to a LibriSync Server (or no credentials); nothing to do")
            return@withContext Result.success()
        }
        val dbPath = AppPaths.databasePath(applicationContext)

        val wants = try {
            parseWants(server.get("/devices/me/wants"))
        } catch (e: ServerApi.HttpStatusException) {
            // 401: the device was revoked. Nothing to retry until the user reconnects.
            Log.w(TAG, "Fetching wants failed: ${e.message}")
            return@withContext if (e.status == 401) Result.success() else Result.retry()
        } catch (e: Exception) {
            Log.w(TAG, "Fetching wants failed", e)
            return@withContext Result.retry()
        }
        if (wants.isEmpty()) return@withContext Result.success()

        val outputDirectory = DownloadDirectorySettings.get(applicationContext)
        var enqueued = 0
        var completed = 0
        var adopted = 0

        for (want in wants) {
            val bookId = want.optString("bookId")
            if (bookId.isBlank()) continue
            try {
                if (isSavedOnPhone(dbPath, bookId)) {
                    server.removeWant(bookId)
                    completed++
                    continue
                }
                if (!want.optBoolean("ready")) continue
                if (outputDirectory == null) {
                    Log.w(TAG, "No download directory chosen; can't pull $bookId")
                    continue
                }

                val book = server.book(bookId)
                val title = book.optString("title").ifBlank { bookId }
                val downloading = bookId in StageProgressStore.activeIds()
                if (!downloading && linkExisting(server, dbPath, outputDirectory, bookId, title, book)) {
                    server.removeWant(bookId)
                    adopted++
                    continue
                }

                DownloadService.enqueueProviderBook(
                    context = applicationContext,
                    provider = PROVIDER,
                    accountJson = server.accountJson,
                    itemRef = bookId,
                    title = title,
                    author = joinStrings(book.optJSONArray("authors")),
                    outputDirectory = outputDirectory,
                    optionsJson = "{}",
                    // Not the user's tap: never resumes a download the user paused.
                    automatic = true,
                )
                enqueued++
            } catch (e: Exception) {
                // One book's failure (or a refused service start) must not cost the rest.
                Log.w(TAG, "Want $bookId not processed this run: ${e.message}")
            }
        }

        Log.d(TAG, "Wants: ${wants.size} total, $enqueued enqueued, $adopted already on the phone, $completed done and removed")
        Result.success()
    }

    /**
     * The book's files are already where a download would put them: link them instead of
     * downloading again. Any doubt (or failure) answers false and the book downloads.
     */
    private fun linkExisting(
        server: ServerApi,
        dbPath: String,
        outputDirectory: String,
        bookId: String,
        title: String,
        book: JSONObject,
    ): Boolean = try {
        // The expected path is built from the book's metadata, so record it first, as a
        // download would.
        val record = JSONObject().apply {
            put("db_path", dbPath)
            put("account_id", server.accountId)
            put("book", book)
        }
        val recorded = JSONObject(ExpoRustBridgeModule.nativeRecordServerBook(record.toString()))
        if (!recorded.optBoolean("success")) {
            false
        } else {
            val files = server.bookFiles(bookId).optJSONArray("files") ?: JSONArray()
            val expected = (0 until files.length()).mapNotNull { i ->
                files.optJSONObject(i)?.let { it.optString("name") to it.optLong("size", -1L) }
            }.filter { it.first.isNotBlank() }
            DownloadReconciler.linkIfAlreadyPresent(
                applicationContext, dbPath, outputDirectory, bookId, title, expected.ifEmpty { null },
            ) != null
        }
    } catch (e: Exception) {
        Log.d(TAG, "Existing-file check for $bookId skipped: ${e.message}")
        false
    }

    /** The book's latest completed task has an output path: the finalize step wrote it. */
    private fun isSavedOnPhone(dbPath: String, bookId: String): Boolean {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("asin", bookId)
        }
        val result = JSONObject(ExpoRustBridgeModule.nativeGetBookFilePath(params.toString()))
        if (!result.optBoolean("success")) return false
        val data = result.optJSONObject("data") ?: return false
        return !data.isNull("file_path") && data.optString("file_path").isNotBlank()
    }

    /** `[{bookId, addedAt, ready, serverStatus}]`; a paged `{items:[…]}` is accepted too. */
    private fun parseWants(body: String): List<JSONObject> {
        val trimmed = body.trim()
        val array = if (trimmed.startsWith("[")) JSONArray(trimmed)
        else JSONObject(trimmed).optJSONArray("items") ?: JSONArray()
        return (0 until array.length()).mapNotNull { array.optJSONObject(it) }
    }

    private fun joinStrings(array: JSONArray?): String {
        if (array == null) return ""
        return (0 until array.length())
            .mapNotNull { array.optString(it).takeIf { s -> s.isNotBlank() } }
            .joinToString(", ")
    }
}
