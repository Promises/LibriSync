package expo.modules.rustbridge.workers

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.Build
import android.util.Log
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import expo.modules.rustbridge.AppPaths
import expo.modules.rustbridge.ExpoRustBridgeModule
import expo.modules.rustbridge.DownloadDirectorySettings
import expo.modules.rustbridge.reconcile.DownloadReconciler
import expo.modules.rustbridge.ServerModeState
import expo.modules.rustbridge.tasks.BackgroundTaskManager
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.util.Date

/**
 * WorkManager-based library sync worker
 *
 * Features:
 * - Syncs library from Audible API page-by-page
 * - Refreshes token if expired before syncing
 * - Respects network constraints (WiFi-only if configured)
 * - Handles errors gracefully with retry logic
 */
class LibrarySyncWorker(
    context: Context,
    params: WorkerParameters
) : CoroutineWorker(context, params) {

    companion object {
        private const val TAG = "LibrarySyncWorker"
        /** Attempts per page before it is skipped. */
        private const val PAGE_ATTEMPTS = 3
        /** Consecutive skipped pages that mean the API/connection is gone, not one bad page. */
        private const val MAX_CONSECUTIVE_PAGE_FAILURES = 3
        /** Runaway guard: pagination ends on an empty page, so bound it regardless. */
        private const val MAX_PAGES = 500

        /**
         * Parse date from multiple possible formats
         */
        private fun parseDate(dateStr: String): Date? {
            // Try ISO 8601 format first (e.g., "2025-10-24T00:09:28.000Z")
            try {
                return java.text.SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSS'Z'", java.util.Locale.US).apply {
                    timeZone = java.util.TimeZone.getTimeZone("UTC")
                }.parse(dateStr)
            } catch (e: Exception) {
                // Ignore, try next format
            }

            // Try Java toString() format (e.g., "Fri Oct 24 00:09:28 GMT+02:00 2025")
            try {
                return java.text.SimpleDateFormat("EEE MMM dd HH:mm:ss zzz yyyy", java.util.Locale.US).parse(dateStr)
            } catch (e: Exception) {
                // Ignore, try next format
            }

            // Try ISO 8601 without milliseconds (e.g., "2025-10-24T00:09:28Z")
            try {
                return java.text.SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss'Z'", java.util.Locale.US).apply {
                    timeZone = java.util.TimeZone.getTimeZone("UTC")
                }.parse(dateStr)
            } catch (e: Exception) {
                // Ignore
            }

            return null
        }
    }

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        try {
            Log.d(TAG, "Library sync worker started")

            // Connected to a LibriSync Server: the server syncs the store accounts and the
            // phone's own copies are paused. Success, not failure — nothing is wrong, and
            // the periodic schedule should simply carry on for after a disconnect.
            if (ServerModeState.isStandalonePaused(applicationContext)) {
                Log.d(TAG, "Connected to a LibriSync Server; phone library sync is paused")
                return@withContext Result.success()
            }

            // Get database path
            val dbPath = AppPaths.databasePath(applicationContext)

            // Load account from SQLite database. Scoped to Audible: this worker syncs
            // through the Audible-only nativeSyncLibraryPage, so another provider's
            // account (or the LibriSync Server's) must never reach it.
            val getAccountParams = JSONObject().apply {
                put("db_path", dbPath)
                put("provider", "audible")
            }
            val accountResultJson = ExpoRustBridgeModule.nativeGetPrimaryAccount(getAccountParams.toString())
            val accountResultObj = JSONObject(accountResultJson)

            if (!accountResultObj.getBoolean("success")) {
                Log.d(TAG, "No account found, skipping library sync")
                return@withContext Result.failure()
            }

            var accountJson = accountResultObj.getJSONObject("data").optString("account")
            if (accountJson.isNullOrEmpty() || accountJson == "null") {
                Log.d(TAG, "No account in database, skipping library sync")
                return@withContext Result.failure()
            }

            var account = JSONObject(accountJson)

            // Check if token is expired or expiring soon, and refresh if needed
            val refreshedAccount = checkAndRefreshTokenIfNeeded(account, dbPath)
            if (refreshedAccount != null) {
                account = refreshedAccount
                accountJson = account.toString()
                Log.d(TAG, "Token refreshed before starting sync")
            }

            // Initialize database
            val initParams = JSONObject().apply {
                put("db_path", dbPath)
            }
            ExpoRustBridgeModule.nativeInitDatabase(initParams.toString())

            // Sync library page-by-page (Audible API uses 1-based page numbers)
            var page = 1
            var hasMore = true
            var totalItemsSynced = 0
            var totalItemsAdded = 0
            var totalItemsUpdated = 0

            // A page that fails must not cost the rest of the library. Retry it, then skip
            // it and continue — returning Result.retry() here restarted the whole sync from
            // page 1, so a page that failed every time meant the library never completed.
            var consecutiveFailures = 0
            var pagesFailed = 0
            var itemsFailed = 0

            while (hasMore && page <= MAX_PAGES) {
                Log.d(TAG, "Syncing page $page...")

                val syncParams = JSONObject().apply {
                    put("db_path", dbPath)
                    put("account_json", accountJson)
                    put("page", page)
                }

                var statsObj: JSONObject? = null
                var lastError = "unknown error"
                for (attempt in 1..PAGE_ATTEMPTS) {
                    val pageResultObj = try {
                        JSONObject(ExpoRustBridgeModule.nativeSyncLibraryPage(syncParams.toString()))
                    } catch (e: Exception) {
                        lastError = e.message ?: "sync threw ${e.javaClass.simpleName}"
                        Log.w(TAG, "Page $page attempt $attempt threw: $lastError")
                        null
                    }

                    if (pageResultObj != null && pageResultObj.optBoolean("success")) {
                        statsObj = pageResultObj.getJSONObject("data")
                        break
                    }
                    if (pageResultObj != null) {
                        lastError = pageResultObj.optString("error", "Sync failed")
                    }
                    Log.w(TAG, "Page $page attempt $attempt failed: $lastError")
                    if (attempt < PAGE_ATTEMPTS) Thread.sleep(1000L * attempt)
                }

                if (statsObj == null) {
                    consecutiveFailures++
                    pagesFailed++
                    Log.e(TAG, "Library sync skipping page $page after $PAGE_ATTEMPTS attempts: $lastError")
                    if (consecutiveFailures >= MAX_CONSECUTIVE_PAGE_FAILURES) {
                        Log.e(TAG, "Giving up after $consecutiveFailures consecutive failed pages")
                        // Nothing was importable at all: let WorkManager try again later.
                        if (totalItemsAdded == 0 && totalItemsUpdated == 0) {
                            return@withContext Result.retry()
                        }
                        break
                    }
                    page++
                    continue
                }

                consecutiveFailures = 0

                val totalItems = statsObj.getInt("total_items")
                val booksAdded = statsObj.getInt("books_added")
                val booksUpdated = statsObj.getInt("books_updated")
                itemsFailed += statsObj.optInt("items_failed", 0)
                hasMore = statsObj.getBoolean("has_more")

                // Update totals
                totalItemsSynced = totalItems
                totalItemsAdded += booksAdded
                totalItemsUpdated += booksUpdated

                Log.d(TAG, "Page $page synced: $totalItems items, $booksAdded added, $booksUpdated updated, ${statsObj.optInt("items_failed", 0)} failed, hasMore=$hasMore")

                page++
            }

            if (pagesFailed > 0 || itemsFailed > 0) {
                Log.w(TAG, "Library sync finished with $pagesFailed skipped page(s) and $itemsFailed unreadable item(s)")
            }

            Log.d(TAG, "Library sync complete: $totalItemsSynced items ($totalItemsAdded added, $totalItemsUpdated updated)")

            // Reconcile the download folder against the freshly synced library: link files
            // already there, report ones deleted. An automatic run never marks books not
            // downloaded (auto-download below would fetch them all again); only the user's
            // own scan does. Changes nothing if the folder is unreadable.
            if (DownloadDirectorySettings.get(applicationContext) != null) {
                try {
                    val result = DownloadReconciler.reconcile(applicationContext, dbPath, null, null)
                    Log.d(TAG, "Download folder reconcile after sync: ${result.summary()}")
                } catch (e: Exception) {
                    Log.w(TAG, "Download folder reconcile failed after successful library sync", e)
                }
            } else {
                Log.d(TAG, "No download directory configured; skipping download folder reconcile")
            }

            // Let auto-download react to the freshly synced library. This is the WorkManager
            // sync path (debug "Start Library Sync" and scheduled auto-sync); it goes through
            // nativeSyncLibraryPage directly, so it must notify the manager itself — no-op
            // unless auto-download is enabled. Runs after the existing-download scan so books
            // already present on disk are linked (and thus skipped) first.
            try {
                BackgroundTaskManager.getInstance(applicationContext)
                    .notifyLibrarySyncComplete(totalItemsSynced, totalItemsAdded, totalItemsUpdated)
            } catch (e: Exception) {
                Log.w(TAG, "Failed to notify auto-download after library sync", e)
            }

            return@withContext Result.success()

        } catch (e: Exception) {
            Log.e(TAG, "Library sync worker failed", e)
            return@withContext Result.retry()
        }
    }

    /**
     * Check if token needs refresh and refresh it if needed
     * Returns updated account JSON if token was refreshed, null otherwise
     */
    private suspend fun checkAndRefreshTokenIfNeeded(account: JSONObject, dbPath: String): JSONObject? = withContext(Dispatchers.IO) {
        try {
            val identity = account.optJSONObject("identity") ?: return@withContext null

            // Get token expiry
            val accessTokenObj = identity.opt("access_token")
            val expiresAtStr = when (accessTokenObj) {
                is JSONObject -> accessTokenObj.optString("expires_at")
                else -> null
            } ?: return@withContext null

            // Parse expiry date (supports multiple formats)
            val expiresAt = parseDate(expiresAtStr)
            if (expiresAt == null) {
                Log.e(TAG, "Invalid expiry date: $expiresAtStr")
                return@withContext null
            }

            val now = Date()
            val timeRemaining = expiresAt.time - now.time

            Log.d(TAG, "Token check: expires at $expiresAt (${timeRemaining / 1000 / 60} minutes remaining)")

            // Refresh if expired or expiring within 5 minutes
            if (timeRemaining <= 0 || timeRemaining < 300_000) {
                Log.d(TAG, "Token expired or expiring soon - refreshing before sync")

                val countryCode = account.getJSONObject("locale").getString("country_code")
                val refreshToken = identity.getString("refresh_token")
                val deviceSerial = identity.getString("device_serial_number")

                // Call token refresh
                val params = JSONObject().apply {
                    put("locale_code", countryCode)
                    put("refresh_token", refreshToken)
                    put("device_serial", deviceSerial)
                }
                val resultJson = ExpoRustBridgeModule.nativeRefreshAccessToken(params.toString())
                val resultObj = JSONObject(resultJson)

                if (!resultObj.getBoolean("success")) {
                    throw Exception("Token refresh failed: ${resultObj.optString("error")}")
                }

                // Update account with new token
                val dataObj = resultObj.getJSONObject("data")
                val newAccessToken = dataObj.getString("access_token")
                val expiresIn = dataObj.optString("expires_in", "3600").toLongOrNull() ?: 3600L
                val newExpiry = Date(System.currentTimeMillis() + (expiresIn * 1000))

                identity.put("access_token", JSONObject().apply {
                    put("token", newAccessToken)
                    put("expires_at", java.text.SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSS'Z'", java.util.Locale.US).apply {
                        timeZone = java.util.TimeZone.getTimeZone("UTC")
                    }.format(newExpiry))
                })

                // Only update refresh token if Amazon actually returned a new one
                if (dataObj.has("refresh_token") && !dataObj.isNull("refresh_token")) {
                    val newRefreshToken = dataObj.getString("refresh_token")
                    if (newRefreshToken.isNotEmpty()) {
                        identity.put("refresh_token", newRefreshToken)
                        Log.d(TAG, "Updated refresh_token from Amazon response")
                    } else {
                        Log.d(TAG, "Amazon returned empty refresh_token, keeping existing one")
                    }
                } else {
                    Log.d(TAG, "Amazon didn't return refresh_token, keeping existing one")
                }

                // Save updated account to database
                val saveParams = JSONObject().apply {
                    put("db_path", dbPath)
                    put("account_json", account.toString())
                }
                val saveResult = ExpoRustBridgeModule.nativeSaveAccount(saveParams.toString())
                val saveResultObj = JSONObject(saveResult)

                if (!saveResultObj.getBoolean("success")) {
                    Log.e(TAG, "Failed to save refreshed token: ${saveResultObj.optString("error")}")
                }

                Log.d(TAG, "Token refreshed successfully. New expiry: $newExpiry")
                return@withContext account
            }

            return@withContext null
        } catch (e: Exception) {
            Log.e(TAG, "Error checking/refreshing token", e)
            // Don't throw - allow sync to proceed and fail naturally if token is invalid
            return@withContext null
        }
    }
}
