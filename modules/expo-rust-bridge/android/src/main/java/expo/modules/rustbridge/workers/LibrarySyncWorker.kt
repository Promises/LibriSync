package expo.modules.rustbridge.workers

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.Build
import android.util.Log
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import expo.modules.rustbridge.AppPaths
import expo.modules.rustbridge.AppSettingValues
import expo.modules.rustbridge.ExpoRustBridgeModule
import expo.modules.rustbridge.DownloadDirectorySettings
import expo.modules.rustbridge.reconcile.DownloadReconciler
import expo.modules.rustbridge.ServerModeState
import expo.modules.rustbridge.tasks.BackgroundTaskManager
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

/**
 * WorkManager-based library sync worker
 *
 * Features:
 * - Syncs library from Audible API page-by-page
 * - Refreshes token if expiring before syncing (Rust single-flight refresh)
 * - Respects network constraints (WiFi-only if configured)
 * - Retries transient failures; stops and notifies when the account must sign in again
 * - Marks books the sync didn't see as absent, only after a complete sync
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
        /** Refresh before syncing when the access token has less than this left (30 min). */
        private const val TOKEN_MIN_SECONDS_LEFT = 1_800L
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

            val account = JSONObject(accountJson)
            val accountId = account.optString("account_id")

            // An account with nothing to refresh from can't sync, now or on any retry.
            if (AccountSignIn.lacksCredentials(account)) {
                Log.w(TAG, "Account has no stored credentials; it must sign in before it can sync")
                AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.NEVER_SIGNED_IN)
                return@withContext Result.success()
            }

            // Refresh through Rust's single-flight path, which persists by patching the
            // stored tokens. Never save the account JSON back from here.
            when (val token = AccountSignIn.ensureValidToken(dbPath, accountId, TOKEN_MIN_SECONDS_LEFT)) {
                is AccountSignIn.TokenResult.Valid -> accountJson = token.accountJson
                is AccountSignIn.TokenResult.AuthExpired -> {
                    Log.w(TAG, "Refresh token refused; stopping library sync: ${token.error}")
                    AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.EXPIRED)
                    return@withContext Result.success()
                }
                // Transient: the page call checks the token again, and its failures retry.
                is AccountSignIn.TokenResult.Failed ->
                    Log.w(TAG, "Token check failed, syncing with the stored token: ${token.error}")
            }

            // Initialize database
            val initParams = JSONObject().apply {
                put("db_path", dbPath)
            }
            ExpoRustBridgeModule.nativeInitDatabase(initParams.toString())

            val importPlusTitles = importPlusTitles()

            // Start a sync generation so books this sync doesn't see can be flagged absent
            // at the end. Without one the sync still runs; it just marks nothing.
            val generation = beginPagedSync(dbPath, accountId)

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
            var pagesSynced = 0
            var gaveUp = false

            while (hasMore && page <= MAX_PAGES) {
                Log.d(TAG, "Syncing page $page...")

                val syncParams = JSONObject().apply {
                    put("db_path", dbPath)
                    put("account_json", accountJson)
                    put("page", page)
                    put("import_plus_titles", importPlusTitles)
                }

                var statsObj: JSONObject? = null
                var lastError = "unknown error"
                var authExpired = false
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
                        // A refused credential fails every page and every retry the same way.
                        if (pageResultObj.optString("error_code") == AccountSignIn.AUTH_EXPIRED) {
                            authExpired = true
                            break
                        }
                    }
                    Log.w(TAG, "Page $page attempt $attempt failed: $lastError")
                    if (attempt < PAGE_ATTEMPTS) Thread.sleep(1000L * attempt)
                }

                if (authExpired) {
                    // Upstream 3cdaa09a: an auth failure ends the background sync instead of
                    // retrying. No absent-marking: the sync never reached the end.
                    Log.w(TAG, "Library sync stopped on page $page: sign-in expired ($lastError)")
                    AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.EXPIRED)
                    return@withContext Result.success()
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
                        gaveUp = true
                        break
                    }
                    page++
                    continue
                }

                consecutiveFailures = 0
                pagesSynced++

                val totalItems = statsObj.getInt("total_items")
                val booksAdded = statsObj.getInt("books_added")
                val booksUpdated = statsObj.getInt("books_updated")
                itemsFailed += statsObj.optInt("items_failed", 0)
                hasMore = statsObj.getBoolean("has_more")

                // Update totals (items seen are summed: total_items is per page)
                totalItemsSynced += totalItems
                totalItemsAdded += booksAdded
                totalItemsUpdated += booksUpdated

                Log.d(TAG, "Page $page synced: $totalItems items, $booksAdded added, $booksUpdated updated, ${statsObj.optInt("items_failed", 0)} failed, hasMore=$hasMore")

                page++
            }

            // A page the library API accepted proves the sign-in works, so an earlier sign-in
            // notice is stale, even if later pages failed for other reasons (an auth failure
            // returned above). With no page accepted, nothing about the sign-in is known.
            if (pagesSynced > 0) AccountSignIn.clearSignInRequired(applicationContext, accountId)

            // Only a sync that ended on the library's real last page may mark books absent;
            // Rust also refuses when a page was skipped or an item was lost.
            if (generation != null) {
                markAbsentAfterSync(
                    dbPath = dbPath,
                    accountId = accountId,
                    generation = generation,
                    reachedEnd = !hasMore && !gaveUp,
                    pagesSkipped = pagesFailed,
                    itemsFailed = itemsFailed,
                    itemsSeen = totalItemsSynced,
                )
            } else {
                Log.w(TAG, "No sync generation; books missing from the library are not marked absent")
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
     * The "Import Audible Plus titles" setting (upstream 368e6952). Written by TS as the
     * string "true"/"false"; a missing value means import them.
     */
    private fun importPlusTitles(): Boolean =
        AppSettingValues.importPlusTitles(
            applicationContext.getSharedPreferences(AppSettingValues.PREFS, Context.MODE_PRIVATE)
                .all[AppSettingValues.IMPORT_PLUS_TITLES]
        )

    /** Start a paged sync; returns its generation, or null when it couldn't be started. */
    private fun beginPagedSync(dbPath: String, accountId: String): Long? {
        return try {
            val params = JSONObject().apply {
                put("db_path", dbPath)
                put("account_id", accountId)
            }
            val envelope = JSONObject(ExpoRustBridgeModule.nativeBeginPagedSync(params.toString()))
            if (envelope.optBoolean("success")) {
                envelope.getJSONObject("data").getLong("generation")
            } else {
                Log.w(TAG, "Could not start a sync generation: ${envelope.optString("error")}")
                null
            }
        } catch (e: Exception) {
            Log.w(TAG, "Could not start a sync generation", e)
            null
        }
    }

    /** Flag books this sync didn't see as absent. Best-effort: the sync itself succeeded. */
    private fun markAbsentAfterSync(
        dbPath: String,
        accountId: String,
        generation: Long,
        reachedEnd: Boolean,
        pagesSkipped: Int,
        itemsFailed: Int,
        itemsSeen: Int,
    ) {
        try {
            val params = JSONObject().apply {
                put("db_path", dbPath)
                put("account_id", accountId)
                put("generation", generation)
                put("reached_end", reachedEnd)
                put("pages_skipped", pagesSkipped)
                put("items_failed", itemsFailed)
                put("items_seen", itemsSeen)
            }
            val envelope = JSONObject(ExpoRustBridgeModule.nativeMarkAbsentAfterSync(params.toString()))
            if (!envelope.optBoolean("success")) {
                Log.w(TAG, "Marking absent books failed: ${envelope.optString("error")}")
                return
            }
            val data = envelope.getJSONObject("data")
            if (data.isNull("skipped")) {
                Log.d(TAG, "Marked ${data.optInt("marked")} book(s) absent from the library")
            } else {
                Log.d(TAG, "No books marked absent: ${data.optString("skipped")}")
            }
        } catch (e: Exception) {
            Log.w(TAG, "Marking absent books failed", e)
        }
    }
}
