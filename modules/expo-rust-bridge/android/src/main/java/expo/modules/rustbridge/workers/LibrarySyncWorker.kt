package expo.modules.rustbridge.workers

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.Build
import android.util.Log
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import androidx.work.Data
import expo.modules.rustbridge.AppPaths
import expo.modules.rustbridge.AppSettingValues
import expo.modules.rustbridge.ExpoRustBridgeModule
import expo.modules.rustbridge.DownloadDirectorySettings
import expo.modules.rustbridge.MarketplaceScan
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
 * - Syncs every Audible account in turn, each on its own (one account's failure never
 *   stops the next), starting after the account the last run served last
 *   ([AccountRotation])
 * - Syncs each library page-by-page, in the home store and any extra marketplaces the
 *   account scans (one generation, absent-marking only if all completed)
 * - Refreshes token if expiring before syncing (Rust single-flight refresh)
 * - Respects network constraints (WiFi-only if configured)
 * - Retries transient failures; stops and notifies when the account must sign in again,
 *   including after several runs of nothing but 401s ([SignInRejection])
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
        /** The stored sync report src/services/diagnostics.ts reads (REPORT_FILE_NAME there). */
        private const val SYNC_REPORT_FILE_NAME = "last-sync-report.txt"
        /** Where the account the last run served last is kept ([AccountRotation]). */
        private const val ROTATION_PREFS = "account_rotation"
        private const val ROTATION_LAST_SERVED = "library_sync_last_served"
        /** The result's data: how many accounts there were, and how each run ended for them. */
        const val OUTPUT_ACCOUNTS = "accounts"
        const val OUTPUT_SYNCED = "accounts_synced"
        const val OUTPUT_FAILED = "accounts_failed"
        const val OUTPUT_STOPPED = "accounts_stopped"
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

            // Every Audible account, not just the first (upstream auto-scans each account
            // with LibraryScan on). Scoped to Audible: this worker syncs through the
            // Audible-only nativeSyncLibraryPage, so another provider's account (or the
            // LibriSync Server's) must never reach it.
            val accounts = AccountSignIn.audibleAccounts(dbPath)
            if (accounts == null) {
                Log.w(TAG, "Couldn't read the accounts; retrying the library sync later")
                return@withContext Result.retry()
            }
            if (accounts.isEmpty()) {
                Log.d(TAG, "No Audible account in database, skipping library sync")
                return@withContext Result.failure()
            }

            // Initialize database
            val initParams = JSONObject().apply {
                put("db_path", dbPath)
            }
            ExpoRustBridgeModule.nativeInitDatabase(initParams.toString())

            val importPlusTitles = importPlusTitles()
            // Which scheduled run this attempt belongs to: a run Audible rejects counts once
            // towards the sign-in notice, however many attempts WorkManager makes at it.
            val runToken = AccountSignIn.currentRunToken(applicationContext, id.toString(), runAttemptCount)

            // One account at a time (they share the device, the database and Audible's
            // patience), each on its own: one account's failure never stops the next. Each
            // run starts after the account the last one served last, so a run cut short by
            // WorkManager's time limit doesn't leave the same accounts unsynced every time.
            val rotationPrefs = applicationContext.getSharedPreferences(ROTATION_PREFS, Context.MODE_PRIVATE)
            val ids = accounts.map { runCatching { JSONObject(it).optString("account_id") }.getOrDefault("") }
            val order = AccountRotation.order(ids, rotationPrefs.getString(ROTATION_LAST_SERVED, null))
            var synced = 0
            var wantsRetry = 0
            var rejected = 0
            var stopped = 0
            var totalItemsSynced = 0
            var totalItemsAdded = 0
            var totalItemsUpdated = 0
            for ((position, index) in order.withIndex()) {
                val outcome = try {
                    syncAccount(dbPath, accounts[index], importPlusTitles, runToken)
                } catch (e: Exception) {
                    // Not the account id: logs get shared in bug reports.
                    Log.e(TAG, "Library sync of account ${position + 1}/${accounts.size} failed", e)
                    AccountOutcome.Retry
                }
                when (outcome) {
                    is AccountOutcome.Synced -> {
                        synced++
                        totalItemsSynced += outcome.itemsSeen
                        totalItemsAdded += outcome.itemsAdded
                        totalItemsUpdated += outcome.itemsUpdated
                    }
                    AccountOutcome.Retry -> wantsRetry++
                    AccountOutcome.Rejected -> rejected++
                    AccountOutcome.Stopped -> stopped++
                }
                ids[index].takeIf { it.isNotBlank() }?.let {
                    rotationPrefs.edit().putString(ROTATION_LAST_SERVED, it).apply()
                }
            }
            val summary = Data.Builder()
                .putInt(OUTPUT_ACCOUNTS, accounts.size)
                .putInt(OUTPUT_SYNCED, synced)
                .putInt(OUTPUT_FAILED, wantsRetry + rejected)
                .putInt(OUTPUT_STOPPED, stopped)
                .build()

            // Nothing synced and something worth retrying: let WorkManager try again later.
            // Once any account synced, the run counts: a retry would sync it (and trigger
            // auto-download) again, and the failed one is tried on the next periodic run.
            // The failures are logged and returned in the result's data, not hidden behind a
            // plain success.
            if (synced == 0) {
                if (wantsRetry > 0) {
                    Log.w(TAG, "No account synced ($wantsRetry failed, $rejected refused, $stopped need the user); retrying later")
                    return@withContext Result.retry()
                }
                Log.w(TAG, "No account synced ($rejected refused, $stopped need the user)")
                return@withContext Result.success(summary)
            }
            if (wantsRetry + rejected > 0) {
                Log.w(TAG, "${wantsRetry + rejected} of ${accounts.size} account(s) didn't sync; they are tried again on the next run")
            }

            Log.d(TAG, "Library sync complete: $totalItemsSynced items ($totalItemsAdded added, $totalItemsUpdated updated) across $synced account(s)")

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

            return@withContext Result.success(summary)

        } catch (e: Exception) {
            Log.e(TAG, "Library sync worker failed", e)
            return@withContext Result.retry()
        }
    }

    /** How one account's sync ended. */
    private sealed class AccountOutcome {
        /** Its library was read (in part, at least). */
        class Synced(val itemsSeen: Int, val itemsAdded: Int, val itemsUpdated: Int) : AccountOutcome()
        /** Nothing imported for a reason a later attempt may not have. */
        object Retry : AccountOutcome()
        /**
         * Nothing but 401s although the token refreshes ([SignInRejection]). Not retried
         * within the run: the run ends, so the next scheduled run is the next one counted
         * (a run retried until it succeeds would never reach the notice).
         */
        object Rejected : AccountOutcome()
        /** It can't sync until the user signs in; the user has been told. */
        object Stopped : AccountOutcome()
    }

    /**
     * Sync one account: refresh its token, scan its home store and extra marketplaces in
     * one generation, and mark books absent only after a complete scan. [runToken] names
     * the scheduled run this attempt belongs to ([SignInRejection.runToken]).
     */
    private fun syncAccount(
        dbPath: String,
        storedJson: String,
        importPlusTitles: Boolean,
        runToken: String,
    ): AccountOutcome {
        var accountJson = storedJson
        val account = JSONObject(accountJson)
        val accountId = account.optString("account_id")

        // An account with nothing to refresh from can't sync, now or on any retry.
        if (AccountSignIn.lacksCredentials(account)) {
            Log.w(TAG, "Account has no stored credentials; it must sign in before it can sync")
            AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.NEVER_SIGNED_IN)
            return AccountOutcome.Stopped
        }

        // Refresh through Rust's single-flight path, which persists by patching the
        // stored tokens. Never save the account JSON back from here.
        when (val token = AccountSignIn.ensureValidToken(dbPath, accountId, TOKEN_MIN_SECONDS_LEFT)) {
            is AccountSignIn.TokenResult.Valid -> accountJson = token.accountJson
            is AccountSignIn.TokenResult.AuthExpired -> {
                Log.w(TAG, "Refresh token refused; stopping this account's library sync: ${token.error}")
                AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.EXPIRED)
                return AccountOutcome.Stopped
            }
            // Transient: the page call checks the token again, and its failures retry.
            is AccountSignIn.TokenResult.Failed ->
                Log.w(TAG, "Token check failed, syncing with the stored token: ${token.error}")
        }

        // The stores to scan: the home store, then any extra marketplaces the account
        // was set up to scan (upstream 14.0.0 #1983). Same sign-in for all of them.
        val stores = MarketplaceScan.storesOf(JSONObject(accountJson))

        // One sync generation for the whole account, so books no store saw can be
        // flagged absent at the end. Without one the sync still runs; it marks nothing.
        val generation = beginPagedSync(dbPath, accountId)

        val results = mutableListOf<MarketplaceScan.StoreResult>()
        for (store in stores) {
            when (val outcome = syncStore(dbPath, accountJson, store, importPlusTitles)) {
                is StoreOutcome.Done -> results += outcome.result
                is StoreOutcome.AuthExpired -> {
                    // Upstream 3cdaa09a: an auth failure ends the background sync instead
                    // of retrying, for every store (they share the sign-in). No
                    // absent-marking: the scan never reached the end.
                    Log.w(TAG, "Library sync stopped in ${storeName(store)}: sign-in expired (${outcome.error})")
                    AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.EXPIRED)
                    return AccountOutcome.Stopped
                }
                is StoreOutcome.Rejected -> {
                    if (results.none { it.pagesSynced > 0 }) {
                        // Nothing but 401s from this account this run (upstream 4a70c41f).
                        return rejectedRun(account, accountId, outcome.error, runToken)
                    }
                    // Another store accepted the sign-in, so this one store refuses it
                    // (an extra marketplace, say): a failed store, not a refused sign-in.
                    Log.w(TAG, "${storeName(store)} refused the requests (${outcome.error}); skipping it")
                    results += MarketplaceScan.StoreResult(
                        marketplace = store, reachedEnd = false, gaveUp = true, pagesSynced = 0,
                        pagesSkipped = 1, itemsFailed = 0, itemsSeen = 0, itemsAdded = 0, itemsUpdated = 0,
                    )
                }
            }
        }

        val scan = MarketplaceScan.combine(results, stores.size)
        val homeCode = homeCountryCode(account)

        // A page the library API accepted proves the sign-in works, so an earlier sign-in
        // notice is stale, even if later pages failed for other reasons (an auth failure
        // returned above). With no page accepted, nothing about the sign-in is known.
        if (scan.pagesSynced > 0) {
            AccountSignIn.clearSignInRequired(applicationContext, accountId)
            AccountSignIn.recordRejectedRun(applicationContext, accountId, rejected = false)
        }

        // Only a scan in which every store ended on its real last page may mark books
        // absent: a store that failed would make its books look removed. Rust also
        // refuses when a page was skipped or an item was lost.
        val storeSkipReason = MarketplaceScan.absentSkipReason(results, stores, homeCode)
        if (storeSkipReason != null) {
            Log.w(TAG, "Not marking books absent: $storeSkipReason")
        }
        val rustSkipReason = if (generation != null) {
            markAbsentAfterSync(
                dbPath = dbPath,
                accountId = accountId,
                generation = generation,
                reachedEnd = scan.reachedEnd,
                pagesSkipped = scan.pagesSkipped,
                itemsFailed = scan.itemsFailed,
                itemsSeen = scan.itemsSeen,
            )
        } else {
            Log.w(TAG, "No sync generation; books missing from the library are not marked absent")
            "no sync generation could be started"
        }

        // A store that didn't finish is invisible from the counts alone, so leave the
        // sync report Settings → Diagnostics shows, as a sync the user runs does.
        if (storeSkipReason != null) {
            storeSyncReport(
                MarketplaceScan.report(
                    appLine = appLine(),
                    whenIso = isoNow(),
                    accountLabel = account.optString("account_name").ifBlank { accountId },
                    results = results,
                    stores = stores,
                    homeCode = homeCode,
                    absentSkipped = storeSkipReason,
                )
            )
        } else if (rustSkipReason != null) {
            Log.d(TAG, "Books not marked absent: $rustSkipReason")
        }

        // The home store gave up without importing anything: the account's own library
        // couldn't be read, so this is no clean run for reconcile or auto-download even
        // if an extra store worked. Let WorkManager try again later.
        if (MarketplaceScan.shouldRetry(results)) {
            Log.e(TAG, "Library sync imported nothing from ${MarketplaceScan.storeLabel(null, homeCode)}; retrying later")
            return AccountOutcome.Retry
        }

        if (scan.pagesSkipped > 0 || scan.itemsFailed > 0) {
            Log.w(TAG, "Library sync finished with ${scan.pagesSkipped} skipped page(s) and ${scan.itemsFailed} unreadable item(s)")
        }
        return AccountOutcome.Synced(scan.itemsSeen, scan.itemsAdded, scan.itemsUpdated)
    }

    /**
     * A run in which the account's library answered nothing but 401s although its token
     * refreshes. After [SignInRejection.RUNS_BEFORE_NOTICE] such runs in a row, ask the user
     * to sign in again: retrying alone has stopped being able to fix it. Counted once per
     * scheduled run ([runToken]), not per WorkManager attempt at it.
     */
    private fun rejectedRun(account: JSONObject, accountId: String, error: String, runToken: String): AccountOutcome {
        val count = AccountSignIn.recordRejectedRun(applicationContext, accountId, rejected = true, run = runToken)
        Log.w(TAG, "Library requests refused with 401 after a token refresh ($count run(s) in a row): $error")
        if (SignInRejection.shouldNotify(count)) {
            AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.REJECTED)
        }
        return AccountOutcome.Rejected
    }

    /** How one store's page loop ended. */
    private sealed class StoreOutcome {
        class Done(val result: MarketplaceScan.StoreResult) : StoreOutcome()
        /** The sign-in was refused: every store would fail the same way. */
        class AuthExpired(val error: String) : StoreOutcome()
        /**
         * Nothing synced, and a page's every attempt came back 401 although the token
         * refreshes ([SignInRejection]). The rest of the store would answer the same.
         */
        class Rejected(val error: String) : StoreOutcome()
    }

    private fun storeName(store: String?): String = store?.let { "the $it store" } ?: "the home store"

    /**
     * Sync every page of one store ([store] null = the account's home store).
     *
     * A page that fails must not cost the rest of the library. Retry it, then skip it and
     * continue: returning Result.retry() here restarted the whole sync from page 1, so a
     * page that failed every time meant the library never completed.
     */
    private fun syncStore(
        dbPath: String,
        accountJson: String,
        store: String?,
        importPlusTitles: Boolean,
    ): StoreOutcome {
        // Audible API page numbers are 1-based.
        var page = 1
        var hasMore = true
        var itemsSeen = 0
        var itemsAdded = 0
        var itemsUpdated = 0
        var consecutiveFailures = 0
        var pagesFailed = 0
        var itemsFailed = 0
        var pagesSynced = 0
        var gaveUp = false
        val where = storeName(store)

        while (hasMore && page <= MAX_PAGES) {
            Log.d(TAG, "Syncing page $page of $where...")

            val syncParams = JSONObject().apply {
                put("db_path", dbPath)
                put("account_json", accountJson)
                put("page", page)
                put("import_plus_titles", importPlusTitles)
                if (store != null) put("marketplace", store)
            }

            var statsObj: JSONObject? = null
            var lastError = "unknown error"
            // Every failed attempt at this page was a 401 that survived a token refresh.
            var allUnauthorized = true
            for (attempt in 1..PAGE_ATTEMPTS) {
                val pageResultObj = try {
                    JSONObject(ExpoRustBridgeModule.nativeSyncLibraryPage(syncParams.toString()))
                } catch (e: Exception) {
                    lastError = e.message ?: "sync threw ${e.javaClass.simpleName}"
                    Log.w(TAG, "Page $page of $where attempt $attempt threw: $lastError")
                    null
                }

                if (pageResultObj != null && pageResultObj.optBoolean("success")) {
                    statsObj = pageResultObj.getJSONObject("data")
                    break
                }
                if (pageResultObj != null) {
                    lastError = pageResultObj.optString("error", "Sync failed")
                    val errorCode = pageResultObj.optString("error_code").takeIf { it.isNotEmpty() }
                    // A refused credential fails every page and every retry the same way.
                    if (errorCode == AccountSignIn.AUTH_EXPIRED) {
                        return StoreOutcome.AuthExpired(lastError)
                    }
                    // The HTTP status, when the envelope carries one (newer cores do).
                    val httpStatus = if (pageResultObj.has("http_status") && !pageResultObj.isNull("http_status")) {
                        pageResultObj.optInt("http_status", -1).takeIf { it > 0 }
                    } else {
                        null
                    }
                    if (!SignInRejection.isUnauthorized(errorCode, lastError, httpStatus)) allUnauthorized = false
                } else {
                    allUnauthorized = false
                }
                Log.w(TAG, "Page $page of $where attempt $attempt failed: $lastError")
                if (attempt < PAGE_ATTEMPTS) Thread.sleep(1000L * attempt)
            }

            // 401s before any page of this store synced: the next pages would get the same.
            if (statsObj == null && allUnauthorized && pagesSynced == 0) {
                return StoreOutcome.Rejected(lastError)
            }

            if (statsObj == null) {
                consecutiveFailures++
                pagesFailed++
                Log.e(TAG, "Library sync skipping page $page of $where after $PAGE_ATTEMPTS attempts: $lastError")
                if (consecutiveFailures >= MAX_CONSECUTIVE_PAGE_FAILURES) {
                    Log.e(TAG, "Giving up on $where after $consecutiveFailures consecutive failed pages")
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

            // Items seen are summed: total_items is per page.
            itemsSeen += totalItems
            itemsAdded += booksAdded
            itemsUpdated += booksUpdated

            Log.d(TAG, "Page $page of $where synced: $totalItems items, $booksAdded added, $booksUpdated updated, ${statsObj.optInt("items_failed", 0)} failed, hasMore=$hasMore")

            page++
        }

        return StoreOutcome.Done(
            MarketplaceScan.StoreResult(
                marketplace = store,
                reachedEnd = !hasMore && !gaveUp,
                gaveUp = gaveUp,
                pagesSynced = pagesSynced,
                pagesSkipped = pagesFailed,
                itemsFailed = itemsFailed,
                itemsSeen = itemsSeen,
                itemsAdded = itemsAdded,
                itemsUpdated = itemsUpdated,
            )
        )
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

    /** The account's home (registered) store's country code, or null when it isn't recorded. */
    private fun homeCountryCode(account: JSONObject): String? =
        account.optJSONObject("identity")?.optJSONObject("locale")
            ?.optString("country_code")?.takeIf { it.isNotBlank() }

    /** Now as an ISO-8601 UTC timestamp, like the TS report's `toISOString()` (java.time needs API 26). */
    private fun isoNow(): String =
        java.text.SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSS'Z'", java.util.Locale.US)
            .apply { timeZone = java.util.TimeZone.getTimeZone("UTC") }
            .format(java.util.Date())

    /** The report's version line, as diagnostics.ts writes it. */
    private fun appLine(): String {
        val version = try {
            applicationContext.packageManager
                .getPackageInfo(applicationContext.packageName, 0).versionName
        } catch (e: Exception) {
            null
        } ?: "unknown"
        return "LibriSync $version (android ${Build.VERSION.SDK_INT})"
    }

    /**
     * Replace the stored sync report (`last-sync-report.txt` in the documents directory,
     * which is `filesDir` on Android) that diagnostics.ts reads for Settings → Diagnostics.
     * Best-effort: diagnostics must never fail a sync.
     */
    private fun storeSyncReport(report: String) {
        try {
            java.io.File(applicationContext.filesDir, SYNC_REPORT_FILE_NAME).writeText(report)
        } catch (e: Exception) {
            Log.w(TAG, "Couldn't store the sync report", e)
        }
    }

    /**
     * Flag books this sync didn't see as absent. Best-effort: the sync itself succeeded.
     * Returns why nothing was marked (Rust's guard, or a failed call), or null when it ran.
     */
    private fun markAbsentAfterSync(
        dbPath: String,
        accountId: String,
        generation: Long,
        reachedEnd: Boolean,
        pagesSkipped: Int,
        itemsFailed: Int,
        itemsSeen: Int,
    ): String? {
        return try {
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
                return "marking failed: ${envelope.optString("error")}"
            }
            val data = envelope.getJSONObject("data")
            if (data.isNull("skipped")) {
                Log.d(TAG, "Marked ${data.optInt("marked")} book(s) absent from the library")
                null
            } else {
                data.optString("skipped")
            }
        } catch (e: Exception) {
            Log.w(TAG, "Marking absent books failed", e)
            "marking failed: ${e.message}"
        }
    }
}
