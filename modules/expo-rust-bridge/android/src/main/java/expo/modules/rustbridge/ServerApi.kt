package expo.modules.rustbridge

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder

/**
 * The few LibriSync Server calls the native workers make without JS (connected mode,
 * server/CONNECTED_MODE.md), authenticated as this device.
 *
 * Built from the connected `librisync` pseudo-account's credentials, where every
 * provider's live ([ServerModeState] names the account). [connect] returns null when the
 * phone isn't connected or the account has no usable credentials.
 */
class ServerApi private constructor(
    val accountId: String,
    /** The pseudo-account's JSON, as the provider download path wants it. */
    val accountJson: String,
    private val serverUrl: String,
    private val token: String,
) {
    class HttpStatusException(val status: Int, message: String) : IOException(message)

    companion object {
        private const val TIMEOUT_MS = 15_000
        /** The server's maximum page size for `GET /books`. */
        private const val BOOKS_PAGE_SIZE = 500

        fun connect(context: Context): ServerApi? {
            val accountId = ServerModeState.connectedAccountId(context) ?: return null
            val accountJson = loadAccount(AppPaths.databasePath(context), accountId) ?: return null
            val identity = JSONObject(accountJson).optJSONObject("identity") ?: return null
            val serverUrl = identity.optString("server_url").trimEnd('/')
            val token = identity.optString("device_token")
            if (serverUrl.isEmpty() || token.isEmpty()) return null
            return ServerApi(accountId, accountJson, serverUrl, token)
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

        fun encode(value: String): String = URLEncoder.encode(value, "UTF-8").replace("+", "%20")
    }

    fun get(path: String): String = request("GET", path)

    fun delete(path: String): String = request("DELETE", path)

    /** One book (`BookView`). */
    fun book(id: String): JSONObject = JSONObject(get("/books/${encode(id)}"))

    /** `{format, files: [{name, size}]}` for a book the server has; throws 404 otherwise. */
    fun bookFiles(id: String): JSONObject = JSONObject(get("/books/${encode(id)}/files"))

    fun removeWant(bookId: String) {
        delete("/devices/me/wants/${encode(bookId)}")
    }

    /** Every book in the server's library, paging through `GET /books`. */
    fun allBooks(): List<JSONObject> {
        val books = mutableListOf<JSONObject>()
        var page = 1
        while (true) {
            val body = JSONObject(get("/books?page=$page&pageSize=$BOOKS_PAGE_SIZE&sort=title&dir=asc"))
            val items = body.optJSONArray("items") ?: JSONArray()
            for (i in 0 until items.length()) items.optJSONObject(i)?.let(books::add)
            val total = body.optInt("total", 0)
            if (items.length() == 0 || books.size >= total) break
            page++
        }
        return books
    }

    private fun request(method: String, path: String): String {
        val url = "$serverUrl/api/v1$path"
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
                throw HttpStatusException(status, "$method $path → $status ${error.take(200)}")
            }
            return connection.inputStream.bufferedReader().use { it.readText() }
        } finally {
            connection.disconnect()
        }
    }
}
