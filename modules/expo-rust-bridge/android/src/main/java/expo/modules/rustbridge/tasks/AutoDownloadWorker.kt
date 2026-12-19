package expo.modules.rustbridge.tasks

import android.content.Context
import android.content.SharedPreferences
import android.util.Log
import expo.modules.rustbridge.DailyDownloadCap
import expo.modules.rustbridge.DownloadDirectorySettings
import expo.modules.rustbridge.DownloadOrchestrator
import expo.modules.rustbridge.DownloadsInFlight
import expo.modules.rustbridge.ExpoRustBridgeModule
import expo.modules.rustbridge.ServerModeState
import expo.modules.rustbridge.StageProgressStore
import expo.modules.rustbridge.StoragePreflight
import expo.modules.rustbridge.workers.AccountRotation
import expo.modules.rustbridge.workers.AccountSignIn
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.filter
import org.json.JSONObject

/**
 * Worker for automatic downloads
 *
 * Features:
 * - Listens for LibrarySyncComplete events
 * - Finds books matching download criteria, for every Audible account in turn
 * - Enqueues downloads automatically, into the user's download folder
 * - Respects WiFi-only, each account's licence cooldown, the daily and per-run caps, and
 *   free storage: a run doesn't start when the cache lacks room for a book
 *   ([StoragePreflight]; the orchestrator checks again before each licence)
 * - Configurable download criteria (wishlist, series, etc.)
 */
class AutoDownloadWorker(
    private val context: Context,
    private val manager: BackgroundTaskManager
) {
    companion object {
        private const val TAG = "AutoDownloadWorker"
        /** Books enqueued per run. The rest wait for the next sync rather than asking
         *  Audible for a hundred licences in a row. */
        private const val MAX_BOOKS_PER_RUN = 10
        /** Gap between licence requests within a run. */
        private const val ENQUEUE_SPACING_MS = 3_000L
        private const val PREFS_NAME = "auto_download_prefs"
        private const val PREF_ENABLED = "enabled"
        private const val PREF_WIFI_ONLY = "wifi_only"
        private const val PREF_MAX_DOWNLOADS = "max_downloads"
        private const val PREF_CRITERIA = "criteria"
        /** The account the last run served last ([AccountRotation]). */
        private const val PREF_LAST_SERVED_ACCOUNT = "last_served_account"
        private const val PAGE_SIZE = 200
        /** Task metadata: why a run stopped before downloading everything it found. */
        const val STOP_REASON = "stop_reason"
    }

    private val scope = CoroutineScope(Dispatchers.IO + SupervisorJob())
    private val prefs: SharedPreferences = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    private var eventListenerJob: Job? = null

    /**
     * Enable automatic downloads
     */
    fun enable() {
        Log.d(TAG, "Enabling auto-download")
        prefs.edit().putBoolean(PREF_ENABLED, true).apply()
        // Only arm the listener: auto-download runs after the NEXT library sync, not
        // immediately on enable (enabling should not suddenly start a batch of downloads).
        startEventListener()
    }

    /**
     * Re-arm the sync listener after a cold start if auto-download was left enabled in a
     * previous session. Does NOT scan immediately — only a sync should trigger downloads on
     * launch — this just ensures the listener exists (enable() is otherwise only called from
     * the UI, so a relaunch would leave nothing listening for LibrarySyncComplete).
     */
    fun resumeIfEnabled() {
        if (isEnabled()) {
            Log.d(TAG, "Auto-download was enabled previously; re-arming sync listener")
            startEventListener()
        }
    }

    /** Build and run one auto-download check (scan library, enqueue matches). */
    private suspend fun runCheck() {
        execute(
            Task(
                id = "auto_download_${System.currentTimeMillis()}",
                type = TaskType.AUTO_DOWNLOAD,
                priority = TaskPriority.MEDIUM,
                status = TaskStatus.PENDING
            )
        )
    }

    /**
     * Disable automatic downloads
     */
    fun disable() {
        Log.d(TAG, "Disabling auto-download")
        prefs.edit().putBoolean(PREF_ENABLED, false).apply()
        stopEventListener()
    }

    /**
     * Check if auto-download is enabled
     */
    fun isEnabled(): Boolean = prefs.getBoolean(PREF_ENABLED, false)

    /**
     * Execute an auto-download task
     */
    suspend fun execute(task: Task) = withContext(Dispatchers.IO) {
        try {
            Log.d(TAG, "Executing auto-download task")

            // Check if enabled
            if (!isEnabled()) {
                Log.d(TAG, "Auto-download is disabled, skipping")
                task.status = TaskStatus.CANCELLED
                task.completedAt = java.util.Date()
                manager.emitEvent(TaskEvent.TaskCancelled(task))
                manager.unregisterActiveTask(task.id)
                return@withContext
            }

            // Connected to a LibriSync Server: the server downloads for the store accounts
            // and the phone's copies are paused, so they must not ask for licences.
            if (ServerModeState.isStandalonePaused(context)) {
                Log.d(TAG, "Connected to a LibriSync Server; phone auto-download is paused")
                task.status = TaskStatus.CANCELLED
                task.completedAt = java.util.Date()
                manager.emitEvent(TaskEvent.TaskCancelled(task))
                manager.unregisterActiveTask(task.id)
                return@withContext
            }

            // Check WiFi if required
            val wifiOnly = prefs.getBoolean(PREF_WIFI_ONLY, true)
            if (wifiOnly && !manager.isWifiAvailable()) {
                Log.d(TAG, "WiFi required but not available, skipping")
                task.status = TaskStatus.CANCELLED
                task.completedAt = java.util.Date()
                manager.emitEvent(TaskEvent.TaskCancelled(task))
                manager.unregisterActiveTask(task.id)
                return@withContext
            }

            // Every Audible account, in creation order (upstream auto-downloads for each
            // account it scans). Scoped to Audible: books here go through the Audible
            // licence path.
            val accounts = audibleAccounts()
            if (accounts.isEmpty()) {
                finishWithoutDownloads(task, "No Audible account to auto-download with")
                return@withContext
            }

            val outputDir = DownloadDirectorySettings.get(context)
            if (outputDir == null) {
                finishWithoutDownloads(task, "No download folder is set. Choose one in Settings → Storage.")
                return@withContext
            }

            // A phone without room for a book would spend each licence on a download that
            // can't be kept (upstream 77f518f8's pre-flight).
            storageShortfall()?.let { reason ->
                finishWithoutDownloads(task, reason)
                return@withContext
            }

            // The opt-in daily cap on auto-download licence requests. The orchestrator
            // enforces it at each request (and stamps it there); this only keeps a run from
            // queueing books the cap will refuse. Books the service already holds haven't
            // asked yet, so their requests are set aside first (manual ones too: erring
            // towards fewer requests is the point of the cap).
            val now = System.currentTimeMillis()
            val dailyLimit = DownloadOrchestrator.dailyDownloadLimit(context)
            val allowance = DownloadOrchestrator.dailyCapAllowance(context, now)
            if (!allowance.allowsAnother) {
                finishWithoutDownloads(task, DailyDownloadCap.limitMessage(allowance, dailyLimit, now))
                return@withContext
            }
            val budget = DailyDownloadCap.runBudget(allowance, MAX_BOOKS_PER_RUN, booksAwaitingSlot())
            if (budget <= 0) {
                finishWithoutDownloads(
                    task,
                    "Daily download limit reached: the books already waiting to download use the " +
                        "rest of the $dailyLimit allowed per 24 hours."
                )
                return@withContext
            }

            // Enqueue downloads, one account after another, sharing the run's budget.
            //
            // Paced and capped on purpose. Every book here costs at least one Audible
            // licence request, and Audible throttles an account that asks too often
            // (rejectionReason "CustomerThrottled") — an unpaced loop over a 278-book
            // library is exactly how that happens. The licence itself is requested in the
            // download service, so a refusal can't be seen here: a throttle stops that
            // account's part of the run at the cooldown check between books, and a
            // per-title refusal is recorded by the orchestrator and keeps that title out of
            // the next runs (LicenceBackoff). The cooldown and the refusals are per account;
            // the daily cap and the per-run cap are the device's.
            var downloadedCount = 0
            var announced = false
            val enqueued = mutableSetOf<String>()
            val stopReasons = mutableListOf<String>()
            // The run's budget is shared, so the first account could take all of it every
            // time: each run starts after the account the previous run served last.
            val ids = accounts.map { DownloadOrchestrator.accountIdOf(it).orEmpty() }
            val order = AccountRotation.order(ids, prefs.getString(PREF_LAST_SERVED_ACCOUNT, null))
            for ((index, accountIndex) in order.withIndex()) {
                if (downloadedCount >= budget) break
                val accountJson = accounts[accountIndex]
                val accountId = DownloadOrchestrator.accountIdOf(accountJson) ?: continue
                prefs.edit().putString(PREF_LAST_SERVED_ACCOUNT, accountId).apply()
                val label = accountLabel(accountJson, accounts.size)
                try {
                    // Audible is refusing this account's licences (or rescued its last one
                    // through the fallback): every request would be refused too, and asking
                    // is what prolongs the throttle.
                    val cooldownMs = DownloadOrchestrator.licenseCooldownRemainingMs(context, accountId, automatic = true)
                    if (cooldownMs > 0) {
                        val minutes = DownloadOrchestrator.cooldownMinutes(cooldownMs)
                        stopReasons += "Audible is throttling downloads for $label. Auto-download " +
                            "resumes in about $minutes minute${if (minutes == 1L) "" else "s"}."
                        continue
                    }

                    // A book two accounts own is downloaded once.
                    val books = findBooksToDownload(accountId, budget - downloadedCount, now)
                        .filter { it["asin"] !in enqueued }
                    if (books.isEmpty()) continue
                    Log.d(TAG, "Found ${books.size} book(s) to auto-download for account ${index + 1}/${accounts.size}")
                    if (!announced) {
                        manager.emitEvent(TaskEvent.AutoDownloadStarted(task.id, books.size))
                        announced = true
                    }

                    for (book in books) {
                        if (downloadedCount >= budget) break
                        if (downloadedCount > 0) {
                            delay(ENQUEUE_SPACING_MS)
                            if (DownloadOrchestrator.licenseCooldownRemainingMs(context, accountId, automatic = true) > 0) {
                                Log.w(TAG, "Audible is throttling licences; stopping this account's auto-downloads")
                                stopReasons += "Audible is throttling downloads for $label."
                                break
                            }
                            // No free-space check here: a queued book has written nothing
                            // yet, so the space seen between books is the space seen at the
                            // start of the run. The orchestrator checks each book before its
                            // licence, and a download that still runs out halts the queue.
                        }
                        try {
                            enqueueDownload(book, accountJson, outputDir)
                            downloadedCount++
                            enqueued += book["asin"] as String
                        } catch (e: Exception) {
                            Log.e(TAG, "Failed to enqueue download for ${book["asin"]}", e)
                        }
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    // One account's failure never costs the others their downloads.
                    Log.e(TAG, "Auto-download for account ${index + 1}/${accounts.size} failed", e)
                }
            }
            if (stopReasons.isNotEmpty()) {
                val reason = stopReasons.distinct().joinToString(" ")
                Log.w(TAG, "Auto-download stopped early: $reason")
                task.metadata[STOP_REASON] = reason
            } else if (downloadedCount == 0) {
                Log.d(TAG, "No books match auto-download criteria")
            }

            if (allowance.limited && downloadedCount >= budget && budget < MAX_BOOKS_PER_RUN) {
                // This run queued the last of the day's requests; the rest wait for capacity.
                val message = "Daily download limit reached: $dailyLimit book${if (dailyLimit == 1) "" else "s"} " +
                    "per 24 hours. Any others follow once capacity returns."
                Log.w(TAG, message)
                if (STOP_REASON !in task.metadata) task.metadata[STOP_REASON] = message
            } else if (downloadedCount == MAX_BOOKS_PER_RUN) {
                Log.d(TAG, "Capped at $MAX_BOOKS_PER_RUN books; any others follow on the next run")
            }

            // Mark as completed
            task.status = TaskStatus.COMPLETED
            task.completedAt = java.util.Date()
            manager.emitEvent(TaskEvent.AutoDownloadComplete(task.id, downloadedCount))
            manager.emitEvent(TaskEvent.TaskCompleted(task))
            manager.unregisterActiveTask(task.id)

            Log.d(TAG, "Auto-download complete: $downloadedCount downloads enqueued")

        } catch (e: Exception) {
            Log.e(TAG, "Auto-download failed", e)
            task.status = TaskStatus.FAILED
            task.error = e.message
            task.completedAt = java.util.Date()
            manager.emitEvent(TaskEvent.TaskFailed(task, e.message ?: "Auto-download failed"))
            manager.unregisterActiveTask(task.id)
        }
    }

    /**
     * Start listening for library sync completion
     */
    private fun startEventListener() {
        if (eventListenerJob?.isActive == true) {
            Log.w(TAG, "Event listener already running")
            return
        }

        Log.d(TAG, "Starting event listener for library sync completion")

        // The shared event flow replays buffered events to new collectors, so without this
        // cutoff, enabling auto-download after a sync already ran this session would replay
        // that old LibrarySyncComplete and start downloads immediately — exactly the
        // "downloads on enable" behavior this listener-only design avoids.
        val armedAt = System.currentTimeMillis()
        eventListenerJob = scope.launch {
            manager.eventFlow
                .filter { it is TaskEvent.LibrarySyncComplete && it.emittedAt >= armedAt }
                .collect { event ->
                    Log.d(TAG, "Library sync completed, triggering auto-download check")
                    runCheck()
                }
        }
    }

    /**
     * Stop event listener
     */
    private fun stopEventListener() {
        Log.d(TAG, "Stopping event listener")
        eventListenerJob?.cancel()
        eventListenerJob = null
    }

    /**
     * End a run that won't download anything, saying why. Logged like the throttle cooldown,
     * and kept on the task (`stop_reason`) for anything that shows the run.
     */
    private suspend fun finishWithoutDownloads(task: Task, reason: String) {
        Log.w(TAG, "Auto-download stopped: $reason")
        task.metadata[STOP_REASON] = reason
        task.status = TaskStatus.COMPLETED
        task.completedAt = java.util.Date()
        manager.emitEvent(TaskEvent.AutoDownloadComplete(task.id, 0))
        manager.emitEvent(TaskEvent.TaskCompleted(task))
        manager.unregisterActiveTask(task.id)
    }

    /**
     * Books the download service holds in its sequential queue: handed over, not yet started,
     * so their licence requests (and daily-cap stamps) are still to come.
     */
    private fun booksAwaitingSlot(): Int =
        StageProgressStore.snapshot().count { (_, entry) -> entry.stage == StageProgressStore.STAGE_QUEUED }

    /**
     * Books already on their way ([DownloadsInFlight]): a task in any active status, or held
     * by the download service (including books waiting for a slot, which have no task yet).
     * The service's books are counted even when the task list can't be read.
     */
    private fun asinsInFlight(dbPath: String): Set<String> {
        val serviceBooks = StageProgressStore.activeIds()
        val rows = try {
            val params = JSONObject().apply { put("db_path", dbPath) }
            val tasks = JSONObject(ExpoRustBridgeModule.nativeListDownloadTasks(params.toString()))
                .optJSONObject("data")?.optJSONArray("tasks")
            if (tasks == null) emptyList() else (0 until tasks.length())
                .mapNotNull { tasks.optJSONObject(it) }
                .map {
                    DownloadsInFlight.TaskRow(
                        asin = it.optString("asin"),
                        status = it.optString("status"),
                        outputPath = if (it.isNull("output_path")) null else it.optString("output_path"),
                    )
                }
        } catch (e: Exception) {
            Log.w(TAG, "Couldn't read the download tasks: ${e.message}")
            emptyList()
        }
        return DownloadsInFlight.asins(rows, serviceBooks)
    }

    /**
     * Find up to [limit] books that match the auto-download criteria for [accountId].
     *
     * Skipped: books absent from the account's last library scan (removed, an unavailable
     * Plus title, a future release), books already on their way, and titles whose licence
     * Audible refused recently ([LicenceBackoff]). Skipping them here, rather than counting
     * them, lets the next eligible books fill the run.
     */
    private suspend fun findBooksToDownload(
        accountId: String,
        limit: Int,
        nowMs: Long,
    ): List<Map<String, Any>> = withContext(Dispatchers.IO) {
        try {
            val dbPath = manager.getDbPath()
            val maxDownloads = minOf(prefs.getInt(PREF_MAX_DOWNLOADS, 10), limit)
            if (maxDownloads <= 0) return@withContext emptyList()
            val inFlight = asinsInFlight(dbPath)
            val candidates = mutableListOf<Map<String, Any>>()
            var deferred = 0
            var offset = 0

            // Page through the library exactly like the download folder reconcile. The `file_path`
            // (the "already downloaded" signal) is only populated by the filtered query, and
            // books expose `audible_product_id`/`authors[]`, not `asin`/`author` — the plain
            // getBooks call and the old `download_status` field never carried this data.
            while (candidates.size < maxDownloads) {
                val params = JSONObject().apply {
                    put("db_path", dbPath)
                    put("offset", offset)
                    put("limit", PAGE_SIZE)
                    put("sort_field", "title")
                    put("sort_direction", "asc")
                    // Auto-download enqueues through the Audible licence path with the
                    // Audible account, so it must only ever see Audible books. Unscoped, it
                    // asked Audible for licences on Libro.fm ISBNs and Chirp ids too.
                    put("source", "audible")
                    // And only that account's books: another account's title would be
                    // requested with the wrong account. Also selects whose `absent` it is.
                    put("account", accountId)
                }
                val resultObj = JSONObject(ExpoRustBridgeModule.nativeGetBooksWithFilters(params.toString()))
                if (!resultObj.optBoolean("success")) {
                    // Error, not warning: a failure on the first page means auto-download is
                    // effectively dead this round while the task still ends "completed".
                    Log.e(TAG, "Failed to get books (offset=$offset): ${resultObj.optString("error")}")
                    break
                }

                val data = resultObj.optJSONObject("data") ?: break
                val booksArray = data.optJSONArray("books") ?: break
                if (booksArray.length() == 0) break

                for (i in 0 until booksArray.length()) {
                    val book = booksArray.optJSONObject(i) ?: continue
                    // Skip books that can't be downloaded or are already downloaded (have a file).
                    if (!book.optBoolean("is_downloadable", false)) continue
                    val filePath = if (book.isNull("file_path")) "" else book.optString("file_path")
                    if (filePath.isNotBlank()) continue

                    // Not in the account's library at its last scan: Audible won't license it.
                    // `absent` per the contract; the column name is accepted too.
                    if (book.optBoolean("absent", false) || book.optBoolean("absent_from_last_scan", false)) continue

                    val asin = book.optString("audible_product_id")
                    val title = book.optString("title")
                    if (asin.isBlank() || title.isBlank()) continue
                    if (asin in inFlight) continue
                    if (DownloadOrchestrator.refusalRetryAfter(context, accountId, asin, nowMs) != null) {
                        deferred++
                        continue
                    }

                    candidates.add(
                        mapOf(
                            "asin" to asin,
                            "title" to title,
                            "author" to joinStrings(book.optJSONArray("authors"))
                        )
                    )
                    if (candidates.size >= maxDownloads) break
                }

                offset += booksArray.length()
            }

            if (deferred > 0) {
                Log.d(TAG, "Skipped $deferred title(s) whose licence Audible refused recently")
            }
            candidates

        } catch (e: Exception) {
            Log.e(TAG, "Error finding books to download", e)
            emptyList()
        }
    }

    /** Join a JSON string array (e.g. authors) into a display string. */
    private fun joinStrings(arr: org.json.JSONArray?): String {
        if (arr == null) return ""
        return (0 until arr.length())
            .mapNotNull { arr.optString(it).takeIf { s -> s.isNotBlank() } }
            .joinToString(", ")
    }

    /**
     * Enqueue a download for a book
     */
    private suspend fun enqueueDownload(
        book: Map<String, Any>,
        accountJson: String,
        outputDir: String,
    ) = withContext(Dispatchers.IO) {
        try {
            val asin = book["asin"] as? String ?: throw Exception("No ASIN")
            val title = book["title"] as? String ?: throw Exception("No title")

            Log.d(TAG, "Enqueueing auto-download via the foreground download pipeline: $asin - $title")

            // One engine: route auto-downloads through the same DownloadService/DownloadOrchestrator
            // that manual downloads use, so they get identical stage controls, per-stage cancel,
            // cleanup, per-book notifications and ASIN de-duplication — no second pipeline to keep
            // in sync (the two-engine split is what caused the stuck tasks and cross-cancel bugs).
            expo.modules.rustbridge.DownloadService.enqueueBook(
                context,
                manager.getDbPath(),
                accountJson,
                asin,
                title,
                outputDir,
                "High",
                // Automatic: the orchestrator keeps the title's refusal backoff and counts
                // the licence request against the daily cap when (and if) it is made.
                automatic = true,
            )

        } catch (e: Exception) {
            Log.e(TAG, "Failed to enqueue download", e)
            throw e
        }
    }

    /**
     * Every Audible account's JSON, in creation order; empty when there is none or the
     * accounts can't be read. Scoped to Audible: books here go through the Audible licence
     * path (DownloadService.enqueueBook), so no other provider's account may reach it.
     */
    private fun audibleAccounts(): List<String> =
        AccountSignIn.audibleAccounts(manager.getDbPath()).orEmpty()

    /** How a stop reason names an account: "this account" when there is only one. */
    private fun accountLabel(accountJson: String, accountCount: Int): String {
        if (accountCount <= 1) return "this account"
        val name = runCatching { JSONObject(accountJson).optString("account_name").trim() }.getOrDefault("")
        return name.ifEmpty { "one of your Audible accounts" }
    }

    /**
     * Why the cache can't take another book, or null when it can: the floor any book needs
     * before its licence is requested ([StoragePreflight]), the same check the orchestrator
     * makes. Checked here too so a run stops instead of queueing books that will be refused.
     */
    private fun storageShortfall(): String? {
        val free = context.cacheDir.usableSpace
        val needed = StoragePreflight.requiredBytes(0, writtenTwice = true)
        return if (free >= needed) null
        else StoragePreflight.notEnoughMessage(needed, free, StoragePreflight.CACHE_VOLUME)
    }
}
