package expo.modules.rustbridge.tasks

import android.content.Context
import android.content.SharedPreferences
import android.util.Log
import expo.modules.rustbridge.DailyDownloadCap
import expo.modules.rustbridge.DownloadOrchestrator
import expo.modules.rustbridge.DownloadsInFlight
import expo.modules.rustbridge.ExpoRustBridgeModule
import expo.modules.rustbridge.ServerModeState
import expo.modules.rustbridge.StageProgressStore
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.filter
import org.json.JSONObject

/**
 * Worker for automatic downloads
 *
 * Features:
 * - Listens for LibrarySyncComplete events
 * - Finds books matching download criteria
 * - Enqueues downloads automatically
 * - Respects WiFi-only and storage limits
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

            // Scoped to Audible: books here go through the Audible licence path.
            val accountJson = getAccountJson()
            val accountId = DownloadOrchestrator.accountIdOf(accountJson)
            if (accountJson == null || accountId == null) {
                finishWithoutDownloads(task, "No Audible account to auto-download with")
                return@withContext
            }

            // Audible is refusing this account's licences: every request this run would be
            // refused too, and asking is what prolongs the throttle.
            val cooldownMs = DownloadOrchestrator.licenseCooldownRemainingMs(context, accountId)
            if (cooldownMs > 0) {
                val minutes = (cooldownMs + 59_999) / 60_000
                finishWithoutDownloads(
                    task,
                    "Audible is throttling downloads for this account. Auto-download resumes in about $minutes minute${if (minutes == 1L) "" else "s"}."
                )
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

            // Find books to download
            val booksToDownload = findBooksToDownload(accountId, budget, now)

            if (booksToDownload.isEmpty()) {
                Log.d(TAG, "No books match auto-download criteria")
                task.status = TaskStatus.COMPLETED
                task.completedAt = java.util.Date()
                manager.emitEvent(TaskEvent.AutoDownloadComplete(task.id, 0))
                manager.emitEvent(TaskEvent.TaskCompleted(task))
                manager.unregisterActiveTask(task.id)
                return@withContext
            }

            Log.d(TAG, "Found ${booksToDownload.size} books to auto-download")
            manager.emitEvent(TaskEvent.AutoDownloadStarted(task.id, booksToDownload.size))

            // Enqueue downloads.
            //
            // Paced and capped on purpose. Every book here costs at least one Audible
            // licence request, and Audible throttles an account that asks too often
            // (rejectionReason "CustomerThrottled") — an unpaced loop over a 278-book
            // library is exactly how that happens. The licence itself is requested in the
            // download service, so a refusal can't be seen here: a throttle stops the run
            // at the cooldown check between books, and a per-title refusal is recorded by
            // the orchestrator and keeps that title out of the next runs (LicenceBackoff).
            var downloadedCount = 0
            for (book in booksToDownload) {
                if (downloadedCount > 0) {
                    delay(ENQUEUE_SPACING_MS)
                    if (DownloadOrchestrator.licenseCooldownRemainingMs(context, accountId) > 0) {
                        Log.w(TAG, "Audible is throttling licences; stopping this auto-download run")
                        task.metadata[STOP_REASON] = "Audible is throttling downloads for this account."
                        break
                    }
                }
                try {
                    enqueueDownload(book, accountJson)
                    downloadedCount++
                } catch (e: Exception) {
                    Log.e(TAG, "Failed to enqueue download for ${book["asin"]}", e)
                }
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
    ) = withContext(Dispatchers.IO) {
        try {
            val asin = book["asin"] as? String ?: throw Exception("No ASIN")
            val title = book["title"] as? String ?: throw Exception("No title")

            val outputDir = getOutputDirectory() ?: throw Exception("No output directory")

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
     * Get account JSON from SQLite database
     */
    private fun getAccountJson(): String? {
        return try {
            // Scoped to Audible: books here go through the Audible licence path
            // (DownloadService.enqueueBook), so no other provider's account may reach it.
            val getAccountParams = org.json.JSONObject().apply {
                put("db_path", manager.getDbPath())
                put("provider", "audible")
            }
            val accountResultJson = ExpoRustBridgeModule.nativeGetPrimaryAccount(getAccountParams.toString())
            val accountResultObj = org.json.JSONObject(accountResultJson)

            if (!accountResultObj.getBoolean("success")) {
                android.util.Log.d(TAG, "Failed to get account from database")
                null
            } else {
                val accountJson = accountResultObj.getJSONObject("data").optString("account")
                if (accountJson.isNullOrEmpty() || accountJson == "null") null else accountJson
            }
        } catch (e: Exception) {
            android.util.Log.e(TAG, "Error getting account from database", e)
            null
        }
    }

    /**
     * Get output directory from preferences
     */
    private fun getOutputDirectory(): String? {
        // TODO: Get from user settings
        // For now, return a default path
        val defaultDir = context.getExternalFilesDir(null)?.absolutePath
        return defaultDir?.let { "file://$it/audiobooks" }
    }
}
