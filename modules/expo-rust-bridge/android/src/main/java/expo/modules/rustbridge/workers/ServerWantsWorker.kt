package expo.modules.rustbridge.workers

import android.content.Context
import android.util.Log
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import expo.modules.rustbridge.AppPaths
import expo.modules.rustbridge.DownloadService
import expo.modules.rustbridge.ExistingDownloadScanner
import expo.modules.rustbridge.ExpoRustBridgeModule
import expo.modules.rustbridge.ServerModeState
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder

/**
 * Connected mode's "server + phone": pulls the books this device wants onto the phone
 * once the LibriSync Server has them (server/CONNECTED_MODE.md, "Device wants").
 *
 * Each run:
 *  1. `GET /api/v1/devices/me/wants`;
 *  2. a want whose book is already saved on the phone (a completed local task **with**
 *     an output path — the rule the Library uses) is done: `DELETE` it;
 *  3. a `ready` want is enqueued through the generic provider path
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
        private const val TIMEOUT_MS = 15_000
    }

    private class HttpStatusException(val status: Int, message: String) : IOException(message)

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val accountId = ServerModeState.connectedAccountId(applicationContext)
        if (accountId == null) {
            Log.d(TAG, "Not connected to a LibriSync Server; nothing to do")
            return@withContext Result.success()
        }

        val dbPath = AppPaths.databasePath(applicationContext)
        val accountJson = loadAccount(dbPath, accountId)
        if (accountJson == null) {
            Log.w(TAG, "Connected account $accountId not found; skipping")
            return@withContext Result.success()
        }
        val identity = JSONObject(accountJson).optJSONObject("identity")
        val serverUrl = identity?.optString("server_url").orEmpty().trimEnd('/')
        val token = identity?.optString("device_token").orEmpty()
        if (serverUrl.isEmpty() || token.isEmpty()) {
            Log.w(TAG, "Connected account has no server URL or token; skipping")
            return@withContext Result.success()
        }

        val wants = try {
            parseWants(request("GET", "$serverUrl/api/v1/devices/me/wants", token))
        } catch (e: HttpStatusException) {
            // 401: the device was revoked. Nothing to retry until the user reconnects.
            Log.w(TAG, "Fetching wants failed: ${e.message}")
            return@withContext if (e.status == 401) Result.success() else Result.retry()
        } catch (e: Exception) {
            Log.w(TAG, "Fetching wants failed", e)
            return@withContext Result.retry()
        }
        if (wants.isEmpty()) return@withContext Result.success()

        val outputDirectory = ExistingDownloadScanner.getSavedDownloadDirectory(applicationContext)
        var enqueued = 0
        var completed = 0

        for (want in wants) {
            val bookId = want.optString("bookId")
            if (bookId.isBlank()) continue
            try {
                if (isSavedOnPhone(dbPath, bookId)) {
                    request("DELETE", "$serverUrl/api/v1/devices/me/wants/${encode(bookId)}", token)
                    completed++
                    continue
                }
                if (!want.optBoolean("ready")) continue
                if (outputDirectory.isNullOrBlank()) {
                    Log.w(TAG, "No download directory chosen; can't pull $bookId")
                    continue
                }

                val book = JSONObject(request("GET", "$serverUrl/api/v1/books/${encode(bookId)}", token))
                DownloadService.enqueueProviderBook(
                    context = applicationContext,
                    provider = PROVIDER,
                    accountJson = accountJson,
                    itemRef = bookId,
                    title = book.optString("title").ifBlank { bookId },
                    author = joinStrings(book.optJSONArray("authors")),
                    outputDirectory = outputDirectory,
                    optionsJson = "{}"
                )
                enqueued++
            } catch (e: Exception) {
                // One book's failure (or a refused service start) must not cost the rest.
                Log.w(TAG, "Want $bookId not processed this run: ${e.message}")
            }
        }

        Log.d(TAG, "Wants: ${wants.size} total, $enqueued enqueued, $completed done and removed")
        Result.success()
    }

    private fun loadAccount(dbPath: String, accountId: String): String? {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("account_id", accountId)
        }
        val result = JSONObject(ExpoRustBridgeModule.nativeGetAccount(params.toString()))
        if (!result.optBoolean("success")) return null
        val data = result.optJSONObject("data") ?: return null
        if (data.isNull("account")) return null
        return data.optString("account").takeIf { it.isNotBlank() && it != "null" }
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

    private fun request(method: String, url: String, token: String): String {
        val connection = (URL(url).openConnection() as HttpURLConnection).apply {
            requestMethod = method
            connectTimeout = TIMEOUT_MS
            readTimeout = TIMEOUT_MS
            setRequestProperty("Authorization", "Bearer $token")
            setRequestProperty("Accept", "application/json")
        }
        try {
            val status = connection.responseCode
            if (status !in 200..299) {
                val error = connection.errorStream?.bufferedReader()?.use { it.readText() }.orEmpty()
                throw HttpStatusException(status, "$method $url → $status ${error.take(200)}")
            }
            return connection.inputStream.bufferedReader().use { it.readText() }
        } finally {
            connection.disconnect()
        }
    }

    private fun encode(value: String): String =
        URLEncoder.encode(value, "UTF-8").replace("+", "%20")

    private fun joinStrings(array: JSONArray?): String {
        if (array == null) return ""
        return (0 until array.length())
            .mapNotNull { array.optString(it).takeIf { s -> s.isNotBlank() } }
            .joinToString(", ")
    }
}
