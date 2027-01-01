package expo.modules.rustbridge

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.SharedPreferences
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.util.Log
import kotlinx.coroutines.*
import org.json.JSONObject
import java.io.File
import androidx.documentfile.provider.DocumentFile
import android.net.Uri
import expo.modules.rustbridge.reconcile.DownloadFolder
import expo.modules.rustbridge.reconcile.UserClearedBooks

/**
 * Download Orchestrator - Manages the complete download → conversion pipeline
 *
 * Responsibilities:
 * - Manages download queue via Rust PersistentDownloadManager
 * - Monitors download completion and triggers conversions
 * - Manages WiFi-only mode (pauses downloads when WiFi lost)
 * - Handles FFmpeg-Kit decryption with metadata and cover art
 * - Handles final file copying to user's SAF directory
 * - Provides progress callbacks to UI
 */
class DownloadOrchestrator(
    private val context: Context,
    private val dbPath: String
) {
    companion object {
        private const val TAG = "DownloadOrchestrator"
        private const val PREFS_NAME = "download_orchestrator_prefs"
        private const val PREF_WIFI_ONLY = "wifi_only_mode"
        private const val PREF_MANUALLY_PAUSED = "manually_paused_asins"
        // Output format, shared by every provider. "m4b" = one file per book,
        // "mp3" = one MP3 per chapter/part. Stored by the Settings screen.
        private const val FORMAT_M4B = "m4b"
        private const val FORMAT_MP3 = "mp3"
        // Audible audio quality (`audible_quality` in the app settings): the standard
        // ADRM licence (AAC-LC), or the xHE-AAC or spatial rendition through Widevine.
        const val AUDIBLE_QUALITY_KEY = "audible_quality"
        const val AUDIBLE_QUALITY_STANDARD = "standard"
        // How a Widevine part's licence facts are kept in a task's key slot, for a retry.
        private const val WIDEVINE_KEY_PREFIX = "widevine:"
        // Audible refuses licences for a while once it decides an account is asking too
        // often ("CustomerThrottled"). Retrying into that refusal is what prolongs it, so
        // record the refusal and stop asking until this much time has passed.
        private const val LICENSE_THROTTLE_COOLDOWN_MS = 60 * 60 * 1000L
        // Headroom on top of a book's own size before decrypting or joining it.
        private const val STORAGE_HEADROOM_BYTES = StoragePreflight.HEADROOM
        // Smaller than any real audiobook file or archive: a download this small is empty,
        // cut off almost at once, or an error page saved in the book's place.
        private const val MIN_DOWNLOAD_BYTES = 64 * 1024L

        // Per-title licence refusals (see LicenceBackoff), keyed by account and ASIN, and the
        // epoch-ms stamps of auto-download's licence requests (DailyDownloadCap).
        private const val BACKOFF_PREFS_NAME = "licence_backoff_prefs"
        private const val REFUSAL_KEY_PREFIX = "refusal|"
        private const val PREF_AUTO_LICENCE_REQUESTS = "auto_licence_requests"
        // The cap's check and its stamp are one step, or two parallel downloads could both
        // take the last request of the day.
        private val dailyCapLock = Any()

        private fun backoffPrefs(context: Context): SharedPreferences =
            context.getSharedPreferences(BACKOFF_PREFS_NAME, Context.MODE_PRIVATE)

        private fun refusalKey(accountId: String, asin: String) = "$REFUSAL_KEY_PREFIX$accountId|$asin"

        /** The account id inside an account JSON, or null when it has none. */
        fun accountIdOf(accountJson: String?): String? = accountJson?.let {
            runCatching { JSONObject(it).optString("account_id").takeIf(String::isNotBlank) }.getOrNull()
        }

        /**
         * Remaining licence cooldown for [accountId] in ms after Audible throttled it, or 0.
         * Read by AutoDownloadWorker so a throttled account doesn't start a run at all.
         *
         * [automatic]: the request is auto-download's, which also waits out the cooldown a
         * throttle rescued by the AAX fallback leaves ([LicenceThrottleKey.autoOnlyOf]); the
         * user's own requests don't.
         */
        fun licenseCooldownRemainingMs(
            context: Context,
            accountId: String?,
            automatic: Boolean = false,
            provider: String? = LicenceThrottleKey.AUDIBLE,
        ): Long {
            val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            val until = maxOf(
                throttledUntil(prefs, accountId, provider),
                if (automatic) autoThrottledUntil(prefs, accountId, provider) else 0L,
            )
            return (until - System.currentTimeMillis()).coerceAtLeast(0L)
        }

        /** The provider inside an account JSON; legacy rows without one are Audible's. */
        fun accountProviderOf(accountJson: String?): String = accountJson?.let {
            runCatching { JSONObject(it).optString("provider").takeIf(String::isNotBlank) }.getOrNull()
        } ?: LicenceThrottleKey.AUDIBLE

        /** Whole minutes left of a cooldown, rounded up, for messages. */
        fun cooldownMinutes(remainingMs: Long): Long =
            ((remainingMs + 59_999) / 60_000).coerceAtLeast(1)

        /** The message shown while a cooldown is in effect. */
        private fun throttleMessage(remainingMs: Long): String {
            val minutes = cooldownMinutes(remainingMs)
            return "Audible is throttling downloads for this account. Try again in about $minutes minute${if (minutes == 1L) "" else "s"}."
        }

        /**
         * Forget [accountId]'s throttle cooldown and its titles' licence denials. Called when
         * the account signs in again (upstream fb8b53cf; LibationScaffolding clears
         * LicenseDenied records on re-registration too): the refusals belonged to the old
         * registration. Returns whether a cooldown was in effect.
         */
        fun clearLicenseThrottle(context: Context, accountId: String): Boolean {
            val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            // A blank id is the shared key a cooldown falls back to without an account id.
            val id = accountId.takeIf { it.isNotBlank() }
            val hadCooldown = throttledUntil(prefs, id, LicenceThrottleKey.AUDIBLE) > System.currentTimeMillis()
            removeThrottle(prefs, id, LicenceThrottleKey.AUDIBLE)
            // The rescued-throttle cooldown belonged to the old registration too.
            removeAutoThrottle(prefs, id, LicenceThrottleKey.AUDIBLE)
            if (accountId.isBlank()) return hadCooldown

            val backoff = backoffPrefs(context)
            val prefix = "$REFUSAL_KEY_PREFIX$accountId|"
            val denied = backoff.all.filter { (k, v) ->
                k.startsWith(prefix) &&
                    LicenceBackoff.decode(v as? String)?.kind == RefusalKind.LICENSE_DENIED
            }.keys
            if (denied.isNotEmpty()) {
                val editor = backoff.edit()
                denied.forEach { editor.remove(it) }
                editor.apply()
                Log.d(TAG, "Cleared ${denied.size} licence denial(s) for a re-signed-in account")
            }
            return hadCooldown
        }

        /**
         * When [asin] may next be auto-downloaded for [accountId] (epoch ms), or null when it
         * is not held back. Unreadable records count as none: bookkeeping must never be why a
         * book doesn't download.
         */
        fun refusalRetryAfter(context: Context, accountId: String, asin: String, nowMs: Long): Long? {
            val prefs = backoffPrefs(context)
            val key = refusalKey(accountId, asin)
            val stored = LicenceBackoff.decode(prefs.getString(key, null)) ?: return null
            // A record from a clock that ran ahead is cut back to the cap, and stored so, or
            // the cap would move along with the clock.
            val entry = LicenceBackoff.clamped(stored, nowMs)
            if (entry != stored) prefs.edit().putString(key, entry.encode()).apply()
            return entry.takeIf { LicenceBackoff.isDeferred(it, nowMs) }?.retryAfterMs
        }

        /** `app_settings/daily_download_limit`: auto-download licence requests per 24 h, 0 = off. */
        fun dailyDownloadLimit(context: Context): Int =
            AppSettingValues.dailyDownloadLimit(
                context.getSharedPreferences(AppSettingValues.PREFS, Context.MODE_PRIVATE)
                    .all[AppSettingValues.DAILY_DOWNLOAD_LIMIT]
            )

        /** The daily cap as it stands at [nowMs]. */
        fun dailyCapAllowance(context: Context, nowMs: Long): DailyDownloadCap.Allowance =
            DailyDownloadCap.evaluate(dailyDownloadLimit(context), autoLicenceRequests(context), nowMs)

        private fun autoLicenceRequests(context: Context): List<Long> =
            DailyDownloadCap.decode(backoffPrefs(context).getString(PREF_AUTO_LICENCE_REQUESTS, null))

        /**
         * Take one of the day's auto-download licence requests, just before asking Audible:
         * null when taken (and stamped), or the allowance that refused it. Counted here rather
         * than when the book is queued, because a queued book may never ask (a duplicate, a
         * cancel, a book held for hours in sequential mode) and only a request costs anything.
         */
        fun claimAutoLicenceRequest(context: Context, nowMs: Long): DailyDownloadCap.Allowance? =
            synchronized(dailyCapLock) {
                val requests = autoLicenceRequests(context)
                val allowance = DailyDownloadCap.evaluate(dailyDownloadLimit(context), requests, nowMs)
                if (!allowance.allowsAnother) return@synchronized allowance
                backoffPrefs(context).edit()
                    .putString(PREF_AUTO_LICENCE_REQUESTS, DailyDownloadCap.encode(DailyDownloadCap.record(requests, nowMs)))
                    .apply()
                null
            }

        /** When [accountId]'s licence cooldown ends (epoch ms), 0 when none was recorded. */
        private fun throttledUntil(prefs: SharedPreferences, accountId: String?, provider: String?): Long =
            LicenceThrottleKey.candidates(accountId, provider).maxOf { prefs.getLong(it, 0L) }

        /** When [accountId]'s auto-download-only cooldown ends (epoch ms), 0 when none. */
        private fun autoThrottledUntil(prefs: SharedPreferences, accountId: String?, provider: String?): Long =
            LicenceThrottleKey.autoOnlyCandidates(accountId, provider).maxOf { prefs.getLong(it, 0L) }

        /** Forget [accountId]'s cooldown under every key it may be stored under. */
        private fun removeThrottle(prefs: SharedPreferences, accountId: String?, provider: String?) =
            removeKeys(prefs, LicenceThrottleKey.candidates(accountId, provider))

        /** Forget [accountId]'s auto-download-only cooldown under every key it may be stored under. */
        private fun removeAutoThrottle(prefs: SharedPreferences, accountId: String?, provider: String?) =
            removeKeys(prefs, LicenceThrottleKey.autoOnlyCandidates(accountId, provider))

        private fun removeKeys(prefs: SharedPreferences, candidates: List<String>) {
            val keys = candidates.filter(prefs::contains)
            if (keys.isEmpty()) return
            val editor = prefs.edit()
            keys.forEach { editor.remove(it) }
            editor.apply()
        }
    }

    private val prefs: SharedPreferences = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    private val scope = CoroutineScope(Dispatchers.IO + SupervisorJob())

    // Network monitoring
    private val connectivityManager = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var isWifiAvailable = false

    // Active download monitoring jobs
    private val monitoringJobs = mutableMapOf<String, Job>()
    // Cancellation of an in-flight conversion (decrypt / validate / copy), keyed by ASIN.
    private val cancelledConversions = java.util.concurrent.ConcurrentHashMap.newKeySet<String>()
    // Running FFmpeg session id per ASIN, so a specific decrypt can be cancelled without
    // FFmpegKit.cancel() (which would kill every parallel conversion).
    private val activeFfmpegSessions = java.util.concurrent.ConcurrentHashMap<String, Long>()
    // Chapter markers from the provider's plan, kept until the book is finalized so the
    // per-chapter MP3 step knows where to cut. Empty for providers that supply none; the
    // encoder then falls back to the chapters embedded in the decrypted file.
    private val planChapters = java.util.concurrent.ConcurrentHashMap<String, List<PlanChapter>>()

    // Callbacks
    private var progressCallback: ((String, String, Double, Long, Long, Long) -> Unit)? = null // (asin, stage, percentage, bytesDownloaded, totalBytes, etaSeconds)
    private var completionCallback: ((String, String, String) -> Unit)? = null // (asin, title, outputPath)
    private var errorCallback: ((String, String, String) -> Unit)? = null // (asin, title, error)

    init {
        setupNetworkMonitoring()
        resumePendingTasks()
    }

    /**
     * Get WiFi-only mode setting
     */
    fun isWifiOnlyMode(): Boolean {
        return prefs.getBoolean(PREF_WIFI_ONLY, false)
    }

    /**
     * Set WiFi-only mode
     */
    fun setWifiOnlyMode(enabled: Boolean) {
        prefs.edit().putBoolean(PREF_WIFI_ONLY, enabled).apply()
        Log.d(TAG, "WiFi-only mode: $enabled")

        scope.launch {
            if (enabled && !isWifiAvailable) {
                // Pause all active downloads
                pauseAllActiveDownloads()
            } else if (!enabled || isWifiAvailable) {
                // Resume paused downloads
                resumeAllPausedDownloads()
            }
        }
    }

    /**
     * Execute a typed [DownloadPlan] — the single, provider-agnostic download entry point.
     *
     * Enqueues the Rust download task for the plan's part and starts the shared monitoring
     * loop; the part's kind decides the finalize step (AAXC decrypt vs plain/zip copy), which
     * [startMonitoringDownload] already dispatches via its `plainAudio` flag. Audible and
     * LibriVox both build a single-part plan and route here; Libro.fm (Phase 4) supplies its
     * plan from the Rust provider. Multi-part plans (Libro.fm parts-folder) are added in Phase 4.
     *
     * [folderChecked]: the caller has just run [requireUsableDownloadFolder] itself (before
     * its own network work), so the SAF queries aren't repeated.
     *
     * [automatic]: a background request (auto-download, server wants); it never resumes or
     * replaces a paused task of the same book ([DuplicateRequest]).
     */
    suspend fun enqueuePlan(
        asin: String,
        title: String,
        plan: DownloadPlan,
        outputDirectory: String,
        folderChecked: Boolean = false,
        automatic: Boolean = false,
        // The size the licence announced for a single-part plan, 0 when unknown. Lets a
        // re-pointed paused task prove its partial file is still the same object.
        expectedTotalBytes: Long = 0L,
    ): String {
        if (plan.parts.isEmpty()) throw Exception("Empty download plan for $asin")
        if (plan.joinParts && plan.parts.any { it !is DownloadPart.PlainPart }) {
            throw Exception("A joined download plan must contain only plain parts ($asin)")
        }
        // The id and the file names become cache paths.
        PlanSafety.requireSafe(asin, plan)
        if (!folderChecked) requireUsableDownloadFolder(outputDirectory)
        // Room for the download, and for whatever copies the finalize step makes next to it.
        // With the size the licence (or the plan) announced, the whole book is checked
        // before its download starts (less what a paused download of it already holds);
        // without one, a floor: an average decrypted book's for a book to be decrypted, a
        // small one for a DRM-free book, which is written once.
        val decrypts = plan.parts.any { it is DownloadPart.AaxcPart || it is DownloadPart.AaxPart }
        // A Widevine book is decrypted undecoded into one file, rebuilt into a clear one
        // and only then muxed: three copies of it are in the cache at once (the decrypted
        // samples are gone before the M4B is written).
        val widevine = plan.parts.any { it is DownloadPart.WidevinePart }
        val knownSize = if (expectedTotalBytes > 0) expectedTotalBytes else plan.contentBytes
        val singleSize = if (plan.parts.size == 1) knownSize else 0L
        requireCacheSpace(
            expectedBytes = knownSize,
            writtenTwice = plan.joinParts || decrypts || widevine,
            alreadyHave = if (singleSize > 0) singlePartCacheFile(asin, plan).length() else 0L,
            // Only a decrypted book is cut into MP3s beside both of its copies (a join
            // deletes its parts first; a plain file is copied as it is).
            mp3Split = decrypts && downloadFormat() == FORMAT_MP3,
            unknownFloor = if (decrypts || widevine) StoragePreflight.MIN_FREE_BEFORE_REQUEST else StoragePreflight.MIN_FREE_UNKNOWN_SIZE,
            extraCopies = if (widevine) 1 else 0,
        )
        // Downloading it again: no longer a book the user marked not downloaded.
        UserClearedBooks.remove(context, asin)
        if (plan.chapters.isNotEmpty()) planChapters[asin] = plan.chapters
        val firstPartBytes = singleSize
        return enqueuePlanPart(asin, title, plan, 0, outputDirectory, automatic, firstPartBytes)
    }

    /**
     * Cache paths for every part of a joined plan, in order. Deterministic, so each part's
     * enqueue derives the same list and the final part can hand all of them to the join.
     */
    private fun joinedPartPaths(asin: String, plan: DownloadPlan, audiobooksDir: File): List<String> =
        plan.parts.mapIndexed { i, part ->
            val ext = (part as DownloadPart.PlainPart).filename.substringAfterLast('.', "m4a")
            File(audiobooksDir, "$asin-part${i + 1}.$ext").absolutePath
        }

    /**
     * The cache file a one-part plan downloads into: the name [enqueuePlanPart] derives for
     * it (no part prefix for a single part). A paused download's partial bytes live there.
     */
    private fun singlePartCacheFile(asin: String, plan: DownloadPlan): File {
        val audiobooksDir = File(context.cacheDir, "audiobooks")
        if (plan.joinParts) return File(joinedPartPaths(asin, plan, audiobooksDir).first())
        return when (val part = plan.parts.first()) {
            is DownloadPart.AaxcPart -> File(audiobooksDir, part.filename)
            is DownloadPart.AaxPart -> File(audiobooksDir, part.filename)
            is DownloadPart.PlainPart -> File(audiobooksDir, part.filename)
            is DownloadPart.WidevinePart -> File(audiobooksDir, part.filename)
            is DownloadPart.ZipPart -> File(audiobooksDir, "$asin.zip")
        }
    }

    /**
     * Thrown by a free-space check made before anything is written (the pre-flight, or the
     * check before a decrypt or join): the device lacks room to finish a book. Nothing ran
     * out, so it never halts the queue. Its message is user-facing.
     */
    private class InsufficientStorageException(message: String) : Exception(message)

    /**
     * Auto-download's request was refused by a licence cooldown already reported once. The
     * caller ends the book without a notification of its own.
     */
    class QuietSkipException(message: String) : Exception(message)

    /** A book the download service holds back (sequential mode) and hasn't started yet. */
    data class HeldBook(val asin: String, val automatic: Boolean, val accountJson: String?, val provider: String?)

    /** An FFmpeg run (decrypt, join, chapter encode) failed; FFmpeg only ever writes to the cache. */
    private class FfmpegException(message: String) : Exception(message)

    /**
     * Fail early, with a message the user can act on, if [dir]'s volume can't hold another
     * [bytes] (plus headroom).
     */
    private fun requireFreeSpace(dir: File, bytes: Long) {
        val needed = bytes + STORAGE_HEADROOM_BYTES
        val free = dir.usableSpace
        if (free < needed) {
            throw InsufficientStorageException(
                StoragePreflight.notEnoughMessage(needed, free, StoragePreflight.CACHE_VOLUME)
            )
        }
    }

    /**
     * The pre-flight before a download costs anything (upstream 77f518f8): the cache must
     * hold a book of [expectedBytes] (≤ 0 = not known yet: [unknownFloor]), written twice
     * when [writtenTwice] (decrypted or joined next to its source), and a third time when
     * [mp3Split]. Run before the licence or plan request, so a full phone doesn't spend a
     * licence on a book it can't keep, and again once the plan says what the book is.
     */
    private fun requireCacheSpace(
        expectedBytes: Long = 0L,
        writtenTwice: Boolean = true,
        alreadyHave: Long = 0L,
        mp3Split: Boolean = false,
        unknownFloor: Long = StoragePreflight.MIN_FREE_BEFORE_REQUEST,
        extraCopies: Int = 0,
    ) {
        val needed = StoragePreflight.requiredBytes(expectedBytes, writtenTwice, alreadyHave, mp3Split, unknownFloor, extraCopies)
        val free = context.cacheDir.usableSpace
        if (free < needed) {
            Log.w(TAG, "Not starting a download: ${formatMb(free)} free in the cache, ${formatMb(needed)} needed")
            throw InsufficientStorageException(
                StoragePreflight.notEnoughMessage(needed, free, StoragePreflight.CACHE_VOLUME)
            )
        }
    }

    private fun formatMb(bytes: Long): String = StoragePreflight.formatMb(bytes)

    /** Which volume a failed write was on: the app's cache, or the download folder's. */
    private enum class Volume { CACHE, TARGET }

    /**
     * Free bytes on the volume holding [outputDirectory], or null when it can't be told: a
     * SAF tree from a provider other than Android's own external storage, or a volume whose
     * mount point we can't stat. Upstream f8c5f0da reports the drive that actually failed.
     */
    private fun targetFreeBytes(outputDirectory: String): Long? {
        return try {
            val root: File? = if (outputDirectory.startsWith("content://")) {
                val uri = Uri.parse(outputDirectory)
                if (uri.authority != "com.android.externalstorage.documents") return null
                val volumeId = android.provider.DocumentsContract.getTreeDocumentId(uri).substringBefore(':')
                if (volumeId.equals("primary", ignoreCase = true)) {
                    android.os.Environment.getExternalStorageDirectory()
                } else {
                    File("/storage/$volumeId")
                }
            } else {
                // The folder may not exist yet; its nearest existing parent is on the same volume.
                generateSequence(File(outputDirectory.removePrefix("file://"))) { it.parentFile }
                    .firstOrNull { it.exists() }
            }
            // usableSpace is 0 for a path that can't be stat'ed: unknown, not full.
            root?.usableSpace?.takeIf { it > 0 }
        } catch (e: Exception) {
            null
        }
    }

    /**
     * Set by the download service: drop the books it holds back (sequential mode) that the
     * filter accepts, quietly, and return how many.
     */
    private var dropHeldCallback: (((HeldBook) -> Boolean) -> Int)? = null

    /** Drop the held books [filter] accepts through the service; 0 when it can't. */
    private fun dropHeld(what: String, filter: (HeldBook) -> Boolean): Int = try {
        dropHeldCallback?.invoke(filter) ?: 0
    } catch (e: Exception) {
        Log.e(TAG, "Couldn't drop the held downloads ($what)", e)
        0
    }

    /**
     * A full disk stops the queue (upstream ad590326 / e9e56182: DiskFull cancels the rest,
     * with one message), so the next book doesn't spend a licence and a download running
     * into the same full disk. Every other book's running download is paused, and marked as
     * the user's pause so regaining Wi-Fi doesn't resume it; the service drops the books it
     * holds for sequential mode. Only for a write that actually failed: a pre-flight refusal
     * never pauses anything. Returns the note for the one notification that reports it. Must
     * run before [errorCallback], which is what starts the service's next book.
     */
    private fun haltQueueForFullDisk(failedAsin: String): String {
        val paused = try {
            val params = JSONObject().apply { put("db_path", dbPath) }
            val tasks = JSONObject(ExpoRustBridgeModule.nativeListDownloadTasks(params.toString()))
                .optJSONObject("data")?.optJSONArray("tasks")
            // Only downloads this process is running: a "downloading" row left behind by a
            // killed process isn't moving, and pausing it (as the user's pause) would only
            // keep it from resuming later, and count it in the note as if it were stopped.
            val toPause = if (tasks == null) emptyList() else (0 until tasks.length())
                .mapNotNull { tasks.optJSONObject(it) }
                .filter {
                    val asin = it.optString("asin")
                    asin != failedAsin && it.optString("status") in setOf("queued", "downloading") &&
                        monitoringJobs[asin]?.isActive == true
                }
            toPause.count { task ->
                val pauseParams = JSONObject().apply {
                    put("db_path", dbPath)
                    put("task_id", task.optString("task_id"))
                }
                val ok = parseJsonResponse(ExpoRustBridgeModule.nativePauseDownload(pauseParams.toString()))["success"] == true
                if (ok) markAsManuallyPaused(task.optString("asin"))
                ok
            }
        } catch (e: Exception) {
            Log.e(TAG, "Couldn't pause the download queue after running out of storage", e)
            0
        }
        val dropped = dropHeld("out of storage") { true }
        Log.w(TAG, "Out of storage: paused $paused download(s), dropped $dropped held book(s)")
        return StoragePreflight.haltNote(paused, dropped)
    }

    /**
     * Report a failed book, in its own notification (the only one posted for it).
     *
     * A write that ran out of space ([message] reads as a full disk, and [e] isn't a
     * pre-flight refusal) stops the rest of the queue first ([haltQueueForFullDisk]) and
     * says so in that notification. A free-space check that refused the book before writing
     * anything ([InsufficientStorageException]) stops nothing that is running: it refuses
     * this book only, and drops the held books just when the cache is below what any book
     * needs ([StoragePreflight.nothingFits]), since each would be refused in turn. Returns
     * the message reported.
     */
    private fun reportFailure(asin: String, title: String, message: String, e: Exception? = null): String {
        val full = when {
            e is InsufficientStorageException -> {
                if (StoragePreflight.nothingFits(context.cacheDir.usableSpace)) {
                    message + StoragePreflight.haltNote(0, dropHeld("no room for any book") { true })
                } else {
                    message
                }
            }
            StoragePreflight.indicatesDiskFull(message) -> message + haltQueueForFullDisk(asin)
            else -> message
        }
        errorCallback?.invoke(asin, title, full)
        return full
    }

    /** Thrown when the download folder can't take a book; its message is user-facing. */
    private class DownloadFolderException(message: String) : Exception(message)

    /**
     * Fail before any network work, with a message naming the problem, if [outputDirectory]
     * can't take a book right now: deleted, its permission revoked, its storage removed, or
     * read-only to us. The finalize step's own check only ran after the whole download and
     * decrypt. Readability is the folder scan's check ([DownloadFolder.open]); saving also
     * needs write access, which the read-only scan doesn't ask for.
     */
    private fun requireUsableDownloadFolder(outputDirectory: String) {
        val (_, problem) = DownloadFolder.open(context, outputDirectory)
        val name by lazy { DownloadFolder.displayNameOf(outputDirectory) }
        val message = when (problem) {
            DownloadFolder.Problem.NOT_SET ->
                "No download folder is set. Choose one in Settings → Storage."
            DownloadFolder.Problem.NO_PERMISSION ->
                "LibriSync no longer has access to the download folder \"$name\". " +
                    "Choose it again in Settings → Storage."
            DownloadFolder.Problem.NOT_ACCESSIBLE ->
                "The download folder \"$name\" can't be read. It may have been deleted, or " +
                    "its storage removed. Reconnect the storage, or choose the folder again " +
                    "in Settings → Storage."
            null -> if (canWriteTo(outputDirectory)) null else
                "LibriSync can't save to the download folder \"$name\". " +
                    "Choose it again in Settings → Storage."
        } ?: return
        Log.w(TAG, "Download folder not usable ($outputDirectory): $message")
        throw DownloadFolderException(message)
    }

    /** Whether a book can be written into [directory] (a SAF tree or a plain path). */
    private fun canWriteTo(directory: String): Boolean =
        if (directory.startsWith("content://")) {
            runCatching { DocumentFile.fromTreeUri(context, Uri.parse(directory))?.canWrite() == true }
                .getOrDefault(false)
        } else {
            File(directory.removePrefix("file://")).canWrite()
        }

    /**
     * The message to show for a failed step. Storage problems arrive as raw I/O errors —
     * ENOSPC, or ENOENT when Android cleared the app's cache to free space mid-book — or as
     * a half-written file that fails validation; say what actually happened instead.
     *
     * [failedOn] is the volume the failing step was writing to: the cache (download,
     * decrypt, join, encode) or the download folder's ([outputDirectory]; the final copy).
     * The free space quoted is that volume's (upstream f8c5f0da): an SD card or USB folder
     * that filled up used to be reported with the internal cache's free space. An FFmpeg
     * failure, or an error naming a cache path, is the cache's whatever the step.
     */
    private fun explainFailure(
        e: Exception,
        fallback: String,
        failedOn: Volume = Volume.CACHE,
        outputDirectory: String? = null,
    ): String {
        val raw = e.message ?: fallback
        // Already say what happened. A cut-off download isn't a storage symptom: a failed
        // write fails the download task instead of completing it.
        if (e is InsufficientStorageException || e is IncompleteDownloadException) return raw
        val cachePath = context.cacheDir.absolutePath
        val cacheFree = context.cacheDir.usableSpace
        val onTarget = failedOn == Volume.TARGET && outputDirectory != null &&
            e !is FfmpegException && !raw.contains(cachePath)
        val volume = if (onTarget) StoragePreflight.TARGET_VOLUME else StoragePreflight.CACHE_VOLUME
        val free = if (onTarget) targetFreeBytes(outputDirectory!!) else cacheFree
        return when {
            StoragePreflight.indicatesDiskFull(raw) -> StoragePreflight.ranOutMessage(free, volume)
            raw.contains("ENOENT") && raw.contains(cachePath) ->
                "A temporary file was deleted before the book was finished. Android clears " +
                    "app cache when storage runs low (${formatMb(cacheFree)} free now). " +
                    "Free up some space and download again."
            free != null && free < STORAGE_HEADROOM_BYTES ->
                "$raw. Storage is nearly full (${formatMb(free)} free on $volume), which is the likely cause."
            else -> raw
        }
    }

    /**
     * The message for a failed licence request (see [LicenceFailureText]). [notEntitled] is
     * the envelope's `not_entitled` flag (LicenseDenied { not_entitled } in Rust), so this
     * doesn't depend on the refusal's wording.
     */
    private fun explainLicenceFailure(
        asin: String,
        errorCode: String?,
        notEntitled: Boolean,
        error: String,
    ): String = LicenceFailureText.explain(
        error = error,
        errorCode = errorCode,
        notEntitled = notEntitled,
        plusTitle = notEntitled && isAudiblePlusTitle(asin),
    )

    /** Whether [asin] is an Audible Plus catalogue title (`Books.is_ayce`); false when unknown. */
    private fun isAudiblePlusTitle(asin: String): Boolean = try {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("asin", asin)
        }
        val envelope = JSONObject(ExpoRustBridgeModule.nativeGetBookByAsin(params.toString()))
        envelope.optBoolean("success") && envelope.optJSONObject("data")?.optBoolean("is_ayce") == true
    } catch (e: Exception) {
        false
    }

    /** The FFmpeg side files a join reads: the concat list and the chapter markers. */
    private class JoinFiles(val listFile: File, val chaptersFile: File?) {
        fun delete() {
            listFile.delete()
            chaptersFile?.delete()
        }
    }

    /**
     * Write the concat demuxer's input list and, when the plan has chapters, an
     * FFMETADATA file carrying them. Chapter times are absolute milliseconds from the
     * start of the book, which is what the provider plan already gives.
     */
    private fun writeJoinFiles(asin: String, parts: List<String>, chapters: List<PlanChapter>): JoinFiles {
        val dir = File(context.cacheDir, "audiobooks")
        // The concat list quotes each path; a quote inside one is closed, escaped, reopened.
        val listFile = File(dir, "$asin-join.txt").apply {
            writeText(parts.joinToString("\n") { "file '${it.replace("'", "'\\''")}'" } + "\n")
        }
        val chaptersFile = chapters.takeIf { it.isNotEmpty() }?.let {
            File(dir, "$asin-chapters.ffmeta").apply {
                writeText(buildString {
                    append(";FFMETADATA1\n")
                    for (chapter in it) {
                        append("[CHAPTER]\nTIMEBASE=1/1000\n")
                        append("START=${chapter.startMs}\nEND=${chapter.endMs}\n")
                        append("title=${escapeFfmetadata(chapter.title)}\n")
                    }
                })
            }
        }
        return JoinFiles(listFile, chaptersFile)
    }

    /** FFMETADATA treats `=`, `;`, `#`, `\` and newlines as syntax; escape them in a value. */
    private fun escapeFfmetadata(value: String): String =
        value.replace(Regex("[=;#\\\\\n]")) { "\\${it.value}" }

    /**
     * Enqueue part [index] of a plan. Multi-part plans (Libro.fm parts-folder) run
     * **sequentially**: each part chains the next once it has been extracted into the
     * book folder, so one book stays one in-flight download from the queue's, the
     * notification's and the user's point of view.
     */
    private suspend fun enqueuePlanPart(
        asin: String,
        title: String,
        plan: DownloadPlan,
        index: Int,
        outputDirectory: String,
        automatic: Boolean = false,
        expectedTotalBytes: Long = 0L,
    ): String = withContext(Dispatchers.IO) {
        val part = plan.parts[index]
        val isLastPart = index == plan.parts.lastIndex
        // Distinct cache names so a paused/failed part can't collide with its siblings.
        val partPrefix = if (plan.parts.size > 1) "part${index + 1}-" else ""

        val audiobooksDir = File(context.cacheDir, "audiobooks").apply { mkdirs() }
        // A joined plan keeps every part in the cache until the last one lands.
        val joinedParts = if (plan.joinParts) joinedPartPaths(asin, plan, audiobooksDir) else null

        // Resolve cache paths + finalize mode from the part kind.
        val encryptedPath: String
        val decryptedCachePath: String
        val plainAudio: Boolean
        val aaxcKey: String
        val aaxcIv: String
        when (part) {
            is DownloadPart.AaxcPart -> {
                encryptedPath = File(audiobooksDir, part.filename).absolutePath
                decryptedCachePath = File(audiobooksDir, "$asin.m4b").absolutePath
                plainAudio = false
                aaxcKey = part.key
                aaxcIv = part.iv
            }
            is DownloadPart.AaxPart -> {
                encryptedPath = File(audiobooksDir, part.filename).absolutePath
                decryptedCachePath = File(audiobooksDir, "$asin.m4b").absolutePath
                plainAudio = false
                // Activation bytes ride in the key slot with an empty IV; see decrypt.
                aaxcKey = part.activationBytes
                aaxcIv = ""
            }
            is DownloadPart.WidevinePart -> {
                encryptedPath = File(audiobooksDir, part.filename).absolutePath
                decryptedCachePath = File(audiobooksDir, "$asin.m4b").absolutePath
                plainAudio = false
                // The key slot holds what a retry needs to license the cached file again
                // — the PSSH, the codec and the length — marked as Widevine, since the
                // key itself never leaves the device's CDM.
                aaxcKey = widevineKeySlot(WidevineBook(part.pssh, part.codec, part.durationSec))
                aaxcIv = ""
            }
            is DownloadPart.PlainPart -> if (joinedParts != null) {
                encryptedPath = joinedParts[index]
                // Not known yet: the join picks its container from the output format, which
                // the user may change while the parts download.
                decryptedCachePath = encryptedPath
                plainAudio = true
                aaxcKey = ""
                aaxcIv = ""
            } else {
                encryptedPath = File(audiobooksDir, "$partPrefix${part.filename}").absolutePath
                decryptedCachePath = encryptedPath
                plainAudio = true
                aaxcKey = ""
                aaxcIv = ""
            }
            is DownloadPart.ZipPart -> {
                // Cache with a .zip name so copyPlainAudioToFinalDestination extracts it.
                encryptedPath = File(audiobooksDir, "$partPrefix$asin.zip").absolutePath
                decryptedCachePath = encryptedPath
                plainAudio = true
                aaxcKey = ""
                aaxcIv = ""
            }
        }

        // One writer per file. A second task for a file an active task is still fetching
        // would, once it ran, truncate the finished book from under the first; the Rust
        // manager only keeps the two from writing at the same time. Reuse the existing one.
        var existing = findActiveTaskForFile(encryptedPath)
        var existingId = existing?.optString("task_id")?.takeIf { it.isNotEmpty() }
        // A stale paused task re-pointed at this request's URL, headers and keys.
        var repointed = false
        // Rust discarded the re-pointed task's partial file: it starts again from byte 0.
        var restarted = false
        if (existing != null && existingId != null) {
            val status = existing.optString("status")
            val action = DuplicateRequest.withFreshSource(status, monitoringJobs[asin]?.isActive == true, automatic)
            Log.w(TAG, "$asin already has an active download of ${File(encryptedPath).name} " +
                "(task $existingId, $status): $action")
            when (action) {
                // Watched already: the request that started it set up monitoring and any
                // following parts, so there is nothing to add.
                DuplicateRequest.Action.ALREADY_ACTIVE -> return@withContext existingId
                DuplicateRequest.Action.RESUME -> {
                    manuallyResumeDownload(asin, existingId)
                    return@withContext existingId
                }
                DuplicateRequest.Action.REPLACE -> {
                    // A paused task from before a restart: its URL may have expired since,
                    // and resuming it would fail where this request's fresh one works.
                    // Re-point it at this request's URL and headers, and store this licence's
                    // keys. Rust keeps the partial file only when it can prove it is the same
                    // object, and otherwise discards it so the task restarts from byte 0.
                    val repoint = repointStaleTask(existingId, part.url, part.headers, expectedTotalBytes)
                    if (repoint.updated &&
                        storeConversionKeysInDb(existingId, aaxcKey, aaxcIv, outputDirectory)
                    ) {
                        repointed = true
                        restarted = repoint.restarted
                    } else {
                        // It started or finished in the meantime, or this licence's keys
                        // couldn't be stored: a task fetching the new URL's bytes with the
                        // old keys would decrypt to garbage. Fall back to a fresh task.
                        if (repoint.updated) {
                            Log.w(TAG, "Re-pointed task $existingId of $asin but couldn't store the " +
                                "new licence's keys; replacing it so bytes and keys can't disagree")
                        }
                        replaceStaleTask(asin, existingId)
                        existing = null
                        existingId = null
                    }
                }
                DuplicateRequest.Action.ADOPT, DuplicateRequest.Action.PROCEED -> Unit
            }
        }

        val widevineBook = (part as? DownloadPart.WidevinePart)?.let {
            WidevineBook(it.pssh, it.codec, it.durationSec)
        }

        // Decrypt with the keys stored for the bytes the task holds. For an adopted task
        // those came with its own licence, not this request's; a re-pointed task now holds
        // this request's.
        val storedKey = existing?.optString("aaxc_key")?.takeIf { it.isNotEmpty() && it != "null" }
        val adoptKeys = !repointed && existingId != null && storedKey != null
        val keyForTask = if (adoptKeys) storedKey.orEmpty() else aaxcKey
        val ivForTask = if (adoptKeys) {
            existing?.optString("aaxc_iv")?.takeIf { it != "null" }.orEmpty()
        } else aaxcIv

        val taskId = existingId ?: run {
            // Enqueue the download in the Rust manager.
            val enqueueParams = JSONObject().apply {
                put("db_path", dbPath)
                put("asin", asin)
                put("title", title)
                put("download_url", part.url)
                put("total_bytes", 0)
                put("download_path", encryptedPath)
                // A completed task with an output path is what marks a book downloaded, and
                // the raw download isn't the book: it still has to be joined/decrypted,
                // validated and copied. Rust marks the task completed as soon as the bytes
                // are in, so a cache path here showed the book as downloaded before any of
                // that ran (and left it linked to a cache file if the app died). The
                // finalize step writes the real path when the book is actually done.
                put("output_path", "")
                put("request_headers", JSONObject(part.headers))
            }
            val parsedEnqueue = parseJsonResponse(ExpoRustBridgeModule.nativeEnqueueDownload(enqueueParams.toString()))
            if (parsedEnqueue["success"] != true) {
                throw Exception("Failed to enqueue: ${parsedEnqueue["error"]}")
            }
            val newId = (parsedEnqueue["data"] as? Map<*, *>)?.get("task_id") as? String
                ?: throw Exception("No task ID")

            // Persist keys (AAXC) + output dir for the finalize/retry steps. A failure is
            // logged there; this session still decrypts with the keys it holds in memory.
            storeConversionKeysInDb(newId, aaxcKey, aaxcIv, outputDirectory)
            newId
        }

        // The re-pointed task is still paused; the user asked for the book, so carry on.
        // Before monitoring starts, so it doesn't open on a paused task. A failed resume
        // leaves it paused and watched: Resume in the notification tries again.
        if (repointed && !manuallyResumeDownload(asin, taskId)) {
            Log.w(TAG, "Re-pointed task $taskId of $asin did not resume; it stays paused")
        }

        // A new task, or an active one nothing is watching (left from before a restart).
        startMonitoringDownload(
            taskId = taskId,
            asin = asin,
            title = title,
            encryptedPath = encryptedPath,
            decryptedCachePath = decryptedCachePath,
            outputDirectory = outputDirectory,
            aaxcKey = keyForTask,
            aaxcIv = ivForTask,
            // A restarted task's recorded size belonged to the discarded partial.
            totalBytes = if (restarted) expectedTotalBytes else existing?.optLong("total_bytes", 0L) ?: 0L,
            plainAudio = plainAudio,
            isFinalPart = isLastPart,
            joinedParts = joinedParts,
            partIndex = index,
            partCount = plan.parts.size,
            widevineBook = widevineBook,
        )

        // Multi-part: once this part has landed, start the next. The wait runs in its own
        // coroutine rather than inline, so enqueuing a book returns as soon as its first
        // part is under way — inline, the caller (and the "Download Started" reply) waited
        // for every part but the last to finish downloading. It stays outside the
        // monitoring job so a part can't cancel the very job it is running on.
        if (!isLastPart) {
            val partJob = monitoringJobs[asin]
            scope.launch {
                partJob?.join()
                // Only a part that actually completed may chain the next. A cancelled or
                // failed part used to fall through too, so Cancel on a multi-part book just
                // skipped to the next part.
                val status = taskStatus(taskId)
                if (status != "completed") {
                    Log.d(TAG, "Stopping plan for $asin after part ${index + 1}/${plan.parts.size}: $status")
                    // The parts already fetched can't be used without the rest.
                    joinedParts?.forEach { File(it).delete() }
                    planChapters.remove(asin)
                    return@launch
                }
                try {
                    enqueuePlanPart(asin, title, plan, index + 1, outputDirectory, automatic)
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    Log.e(TAG, "Failed to enqueue part ${index + 2}/${plan.parts.size} of $asin", e)
                    joinedParts?.forEach { File(it).delete() }
                    planChapters.remove(asin)
                    reportFailure(asin, title, e.message ?: "Failed to start the next part", e)
                }
            }
        }
        taskId
    }

    /**
     * The queued, downloading or paused task writing [downloadPath], newest first, or null.
     * A failed read is null: the Rust manager still refuses two concurrent writers.
     */
    private fun findActiveTaskForFile(downloadPath: String): JSONObject? =
        newestDownloadingTask("download of $downloadPath") { it.optString("download_path") == downloadPath }

    /** The queued, downloading or paused task of [asin] (any part), newest first, or null. */
    private fun findActiveTaskForBook(asin: String): JSONObject? =
        newestDownloadingTask("download of $asin") { it.optString("asin") == asin }

    private fun newestDownloadingTask(what: String, matches: (JSONObject) -> Boolean): JSONObject? = try {
        val params = JSONObject().apply { put("db_path", dbPath) }
        val envelope = JSONObject(ExpoRustBridgeModule.nativeListDownloadTasks(params.toString()))
        val tasks = envelope.optJSONObject("data")?.optJSONArray("tasks")
        if (!envelope.optBoolean("success") || tasks == null) null
        else (0 until tasks.length())
            .mapNotNull { tasks.optJSONObject(it) }
            .filter { matches(it) && it.optString("status") in setOf("queued", "downloading", "paused") }
            .maxByOrNull { it.optString("created_at") }
    } catch (e: Exception) {
        Log.w(TAG, "Couldn't check for an active $what: ${e.message}")
        null
    }

    /** What [repointStaleTask] did: whether the task took the new source, and whether its partial was discarded. */
    private data class Repoint(val updated: Boolean, val restarted: Boolean)

    /**
     * Point a stale paused task at a fresh [url] and [headers]. Rust keeps the partial file
     * only when it can prove it is the same object ([expectedTotalBytes], the licence's
     * size, 0 when unknown, is part of that proof) and otherwise discards it, so the task
     * restarts from byte 0. Not updated when the task is no longer paused (or the call
     * failed), so the caller falls back to [replaceStaleTask].
     */
    private fun repointStaleTask(
        taskId: String,
        url: String,
        headers: Map<String, String>,
        expectedTotalBytes: Long,
    ): Repoint = try {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("task_id", taskId)
            put("download_url", url)
            put("request_headers", JSONObject(headers))
            if (expectedTotalBytes > 0) put("expected_total_bytes", expectedTotalBytes)
        }
        val parsed = parseJsonResponse(ExpoRustBridgeModule.nativeUpdateDownloadTaskSource(params.toString()))
        val data = parsed["data"] as? Map<*, *>
        val updated = parsed["success"] == true && data?.get("updated") == true
        val restarted = updated && data?.get("restarted") == true
        when {
            restarted -> Log.w(TAG, "Re-pointed paused task $taskId at a fresh download URL; its partial " +
                "file couldn't be proven to be the same object, so it restarts from 0")
            updated -> Log.d(TAG, "Re-pointed paused task $taskId at a fresh download URL; keeping its partial file")
            else -> Log.w(TAG, "Couldn't re-point task $taskId: ${parsed["error"] ?: "no longer paused"}")
        }
        Repoint(updated, restarted)
    } catch (e: Exception) {
        Log.w(TAG, "Couldn't re-point task $taskId: ${e.message}")
        Repoint(updated = false, restarted = false)
    }

    /**
     * Remove a stale task (and its partial file) so a fresh one can take its file. Throws
     * when it can't be removed: two tasks for one file is what [findActiveTaskForFile]
     * exists to prevent. Used only when [repointStaleTask] can't keep the task.
     */
    private fun replaceStaleTask(asin: String, taskId: String) {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("task_id", taskId)
        }
        val parsed = parseJsonResponse(ExpoRustBridgeModule.nativeCancelDownload(params.toString()))
        if (parsed["success"] != true) {
            throw Exception("Couldn't replace the paused download of $asin: ${parsed["error"]}")
        }
        clearManuallyPaused(asin)
        Log.d(TAG, "Replaced paused task $taskId of $asin with one for a fresh download URL")
    }

    /**
     * Resume [asin]'s paused download, as the notification's Resume does. Used when the user
     * asks to download a book that is paused: true when a paused task was resumed. Only a
     * watched task: one nothing monitors would download and never be decrypted or saved.
     */
    suspend fun resumeIfPaused(asin: String): Boolean {
        if (monitoringJobs[asin]?.isActive != true) return false
        val task = findActiveTaskForBook(asin) ?: return false
        if (task.optString("status") != "paused") return false
        val taskId = task.optString("task_id").takeIf { it.isNotEmpty() } ?: return false
        return manuallyResumeDownload(asin, taskId)
    }

    /** The Rust task's current status, or null if it can't be read. */
    private fun taskStatus(taskId: String): String? {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("task_id", taskId)
        }
        val parsed = parseJsonResponse(ExpoRustBridgeModule.nativeGetDownloadTask(params.toString()))
        if (parsed["success"] != true) return null
        return (parsed["data"] as? Map<*, *>)?.get("status") as? String
    }

    /**
     * Enqueue a book from any provider in the Rust registry: ask the provider for its
     * typed plan, then execute it. This is the generic path — a new DRM-free provider
     * needs no Kotlin changes at all, only a `providers/` module on the Rust side.
     *
     * `optionsJson` carries provider-specific download settings (Libro.fm's
     * `{"format":"parts"|"m4b"}`); pass `"{}"` when the provider has none.
     */
    suspend fun enqueueProviderBook(
        provider: String,
        accountJson: String,
        itemRef: String,
        title: String,
        outputDirectory: String,
        optionsJson: String = "{}",
        automatic: Boolean = false,
    ): String = withContext(Dispatchers.IO) {
        Log.d(TAG, "Enqueueing $provider book: $itemRef - $title")

        // Settled without a plan request when the book is already on its way, as for Audible.
        findActiveTaskForBook(itemRef)?.let { existing ->
            val existingId = existing.optString("task_id").takeIf { it.isNotEmpty() } ?: return@let
            when (DuplicateRequest.beforeLicence(existing.optString("status"), monitoringJobs[itemRef]?.isActive == true, automatic)) {
                DuplicateRequest.Action.ALREADY_ACTIVE -> return@withContext existingId
                DuplicateRequest.Action.RESUME ->
                    if (manuallyResumeDownload(itemRef, existingId)) return@withContext existingId
                else -> Unit
            }
        }

        refuseDuringCooldown(accountJson, provider, itemRef, title, automatic)

        try {
            // Before the plan request, which is network work (a licence, for some stores).
            // Only an Audible plan carries a licence for a book decrypted next to itself, so
            // only it needs the average such book's room before asking; a DRM-free store's
            // plan is checked against its real shape once it is known (enqueuePlan).
            requireUsableDownloadFolder(outputDirectory)
            requireCacheSpace(
                unknownFloor = if (LicenceThrottleKey.isAudible(provider)) {
                    StoragePreflight.MIN_FREE_BEFORE_REQUEST
                } else {
                    StoragePreflight.MIN_FREE_UNKNOWN_SIZE
                },
            )
            val params = JSONObject().apply {
                put("provider", provider)
                put("db_path", dbPath)
                put("account_json", accountJson)
                put("item_ref", itemRef)
                put("options", JSONObject(optionsJson))
            }
            // Parse the envelope directly rather than via parseJsonResponse: the plan model
            // consumes JSON, and round-tripping through nested Maps would lose the shape.
            val envelope = JSONObject(ExpoRustBridgeModule.nativeProviderGetDownloadPlan(params.toString()))
            if (!envelope.optBoolean("success")) {
                if (envelope.optString("error_code") == "license_throttled") {
                    recordLicenseThrottled(accountJson, provider)
                }
                throw Exception("Download plan failed: ${envelope.optString("error")}")
            }
            val planJson = envelope.optJSONObject("data")
                ?: throw Exception("No download plan returned for $itemRef")
            // An Audible plan the AAX fallback rescued from a throttled refusal (the
            // provider's `licence_throttled`), handled as enqueueBook handles the licence's.
            if (planJson.optBoolean("licence_throttled", false)) {
                onRescuedThrottle(accountJson, provider, itemRef)
            } else {
                clearLicenseThrottled(accountJson, provider)
            }
            enqueuePlan(
                itemRef, title, DownloadPlan.fromJson(planJson), outputDirectory,
                folderChecked = true, automatic = automatic,
            )
        } catch (e: Exception) {
            Log.e(TAG, "Failed to enqueue $provider book", e)
            val message = reportFailure(itemRef, title, e.message ?: "Unknown error", e)
            throw if (message == e.message) e else Exception(message, e)
        }
    }

    /**
     * Enqueue a book for download and conversion.
     *
     * [automatic]: auto-download asked, not the user. Carried from the request itself (the
     * download service's intent), so it can't go stale or be mistaken for another request.
     * An automatic request keeps the title's refusal backoff, counts against the daily cap,
     * and never resumes a paused download; one the user made clears the backoff first, as
     * upstream does for an explicit request.
     */
    suspend fun enqueueBook(
        accountJson: String,
        asin: String,
        title: String,
        outputDirectory: String,
        quality: String = "High",
        automatic: Boolean = false,
    ): String = withContext(Dispatchers.IO) {
        Log.d(TAG, "Enqueueing book: $asin - $title${if (automatic) " (auto-download)" else ""}")

        // A book already on its way needs no licence: every licence request counts towards
        // Audible's throttle, so settle what can be settled before asking for one.
        val existing = findActiveTaskForBook(asin)
        val existingId = existing?.optString("task_id")?.takeIf { it.isNotEmpty() }
        if (existingId != null) {
            val action = DuplicateRequest.beforeLicence(
                existing.optString("status"), monitoringJobs[asin]?.isActive == true, automatic
            )
            when (action) {
                DuplicateRequest.Action.ALREADY_ACTIVE -> {
                    Log.d(TAG, "$asin is already downloading (task $existingId); not requesting a licence")
                    return@withContext existingId
                }
                DuplicateRequest.Action.RESUME -> {
                    Log.d(TAG, "$asin is paused (task $existingId); resuming it instead of requesting a licence")
                    if (manuallyResumeDownload(asin, existingId)) return@withContext existingId
                    // Couldn't resume: fall through to a fresh licence, which replaces it.
                }
                else -> Unit
            }
        }

        val accountId = accountIdOf(accountJson)
        if (accountId != null && DuplicateRequest.clearsRefusalBackoff(automatic)) clearRefusal(accountId, asin)

        // Don't ask for a licence Audible is currently refusing: auto-download would
        // otherwise retry every book in the library into the same refusal.
        // Auto-download also waits out the cooldown a rescued throttle left (see below).
        refuseDuringCooldown(accountJson, LicenceThrottleKey.AUDIBLE, asin, title, automatic)

        try {
            // Before the licence request: a licence spent on a book that can't be saved
            // still counts towards Audible's throttle. The size isn't known until the
            // licence says it, so the floor an average decrypted book needs.
            requireUsableDownloadFolder(outputDirectory)
            requireCacheSpace(unknownFloor = StoragePreflight.MIN_FREE_BEFORE_REQUEST)

            // Step 1: Get download license
            val licenseParams = JSONObject().apply {
                put("accountJson", accountJson)
                put("asin", asin)
                put("quality", quality)
                // With it, Rust refreshes the access token before the licence request (and
                // saves the refresh) instead of sending an expired one.
                put("dbPath", dbPath)
                // The user's Audible audio quality: the xHE-AAC or spatial rendition is
                // had through Widevine, decrypted on this device. Only for single-file
                // output (an MP3 is a re-encode, which the rendition would not survive)
                // and only where the device can do it; otherwise the standard licence.
                widevineRendition()?.let { put("widevine", it) }
            }

            // The daily cap counts licence requests, so it is checked and stamped here, as
            // the last thing before the request, and only for auto-download's.
            if (DuplicateRequest.countsAgainstDailyCap(automatic)) {
                val now = System.currentTimeMillis()
                claimAutoLicenceRequest(context, now)?.let { refused ->
                    throw Exception(DailyDownloadCap.limitMessage(refused, dailyDownloadLimit(context), now))
                }
            }

            val licenseResult = ExpoRustBridgeModule.nativeGetDownloadLicense(licenseParams.toString())
            val parsedLicense = parseJsonResponse(licenseResult)

            if (parsedLicense["success"] != true) {
                val errorCode = parsedLicense["error_code"] as? String
                val error = parsedLicense["error"]?.toString().orEmpty()
                if (errorCode == "license_throttled") {
                    recordLicenseThrottled(accountJson, LicenceThrottleKey.AUDIBLE)
                }
                if (accountId != null) {
                    LicenceBackoff.classify(errorCode, error)?.let { recordRefusal(accountId, asin, it, error) }
                }
                throw Exception(
                    explainLicenceFailure(asin, errorCode, parsedLicense["not_entitled"] == true, error)
                )
            }
            if (accountId != null) clearRefusal(accountId, asin)

            val licenseData = parsedLicense["data"] as? Map<*, *> ?: throw Exception("No license data")
            // Audible refused the licence as throttled and the legacy AAX service rescued the
            // download (Rust's `throttled_fallback`). The registration is still throttled, so
            // the cooldown must not be cleared as for a granted licence.
            if (licenseData["throttled_fallback"] == true) {
                onRescuedThrottle(accountJson, LicenceThrottleKey.AUDIBLE, asin)
            } else {
                clearLicenseThrottled(accountJson, LicenceThrottleKey.AUDIBLE)
            }
            val downloadUrl = licenseData["download_url"] as? String ?: throw Exception("No download URL")
            val totalBytes = (licenseData["total_bytes"] as? Number)?.toLong() ?: 0L
            val fileType = ((licenseData["file_type"] as? String) ?: "aaxc").lowercase()
            val fileExtension = ((licenseData["file_extension"] as? String)?.takeIf { it.isNotBlank() }
                ?: if (fileType == "mp3") "mp3" else "aax").lowercase()
            val isPlainAudio = fileType == "mp3"
            val aaxcKey = licenseData["aaxc_key"] as? String
            val aaxcIv = licenseData["aaxc_iv"] as? String
            // Present only when Rust fell back to the legacy AAX service because Audible
            // refused to license the download.
            val activationBytes = (licenseData["activation_bytes"] as? String).orEmpty()
            val isAax = fileType == "aax" && activationBytes.isNotEmpty()
            // A Widevine licence: no key exists outside the device's CDM; the PSSH is
            // what the engine licenses the download with after it has landed.
            val widevinePssh = (licenseData["pssh"] as? String).takeIf { fileType == "widevine" }
            if (fileType == "widevine" && widevinePssh.isNullOrEmpty()) {
                throw Exception("The Widevine licence names no PSSH")
            }
            if (!isPlainAudio && !isAax && widevinePssh == null && (aaxcKey.isNullOrEmpty() || aaxcIv.isNullOrEmpty())) {
                throw Exception("No AAXC key")
            }
            if (isAax) {
                Log.w(TAG, "Licence refused for $asin; using the legacy AAX download instead")
            }
            @Suppress("UNCHECKED_CAST")
            val requestHeaders = licenseData["request_headers"] as? Map<String, String>
                ?: mapOf("User-Agent" to "Audible/671 CFNetwork/1240.0.4 Darwin/20.6.0")

            Log.d(TAG, "License obtained. Type: $fileType, size: ${totalBytes / 1024 / 1024} MB")

            // Step 2: Build a single-part plan from the license and route through the
            // unified plan engine (AAXC -> decrypt; plain MP3 -> copy).
            val filename = "$asin.$fileExtension"
            val part = when {
                isPlainAudio -> DownloadPart.PlainPart(downloadUrl, requestHeaders, filename)
                isAax -> DownloadPart.AaxPart(downloadUrl, requestHeaders, activationBytes, filename)
                widevinePssh != null -> DownloadPart.WidevinePart(
                    downloadUrl, requestHeaders, filename, widevinePssh,
                    (licenseData["codec"] as? String).orEmpty(),
                    (licenseData["duration_s"] as? Number)?.toDouble() ?: 0.0,
                )
                else -> DownloadPart.AaxcPart(
                    downloadUrl, requestHeaders, aaxcKey.orEmpty(), aaxcIv.orEmpty(), filename
                )
            }
            enqueuePlan(
                asin, title, DownloadPlan(listOf(part), embedMetadata = true), outputDirectory,
                folderChecked = true, automatic = automatic, expectedTotalBytes = totalBytes,
            )
        } catch (e: Exception) {
            Log.e(TAG, "Failed to enqueue book", e)
            val message = reportFailure(asin, title, e.message ?: "Unknown error", e)
            throw if (message == e.message) e else Exception(message, e)
        }
    }

    /**
     * Enqueue a LibriVox book for download (no license, no decryption)
     *
     * Uses the same Rust PersistentDownloadManager and monitoring pipeline as Audible,
     * but skips license fetching, decryption, and audio validation since LibriVox
     * files are plain MP3s.
     */
    suspend fun enqueueLibrivoxBook(
        librivoxId: String,
        title: String,
        author: String,
        downloadUrl: String,
        outputDirectory: String
    ): String = withContext(Dispatchers.IO) {
        val asin = "librivox_$librivoxId"
        Log.d(TAG, "Enqueueing LibriVox book: $asin - $title")

        try {
            // Detect extension from URL - check query params (archive.org uses &file=) and path.
            // The cache filename's extension drives finalize: a .zip is extracted, else copied.
            val parsedUrl = Uri.parse(downloadUrl)
            val fileParam = parsedUrl.getQueryParameter("file")
            val urlForExt = fileParam ?: parsedUrl.lastPathSegment ?: downloadUrl
            val extension = urlForExt.substringAfterLast('.', "mp3").substringBefore('?').lowercase()

            // DRM-free single-part plan (no license, no special headers) → unified engine.
            val part = DownloadPart.PlainPart(downloadUrl, emptyMap(), "$asin.$extension")
            enqueuePlan(asin, title, DownloadPlan(listOf(part)), outputDirectory)
        } catch (e: Exception) {
            Log.e(TAG, "Failed to enqueue LibriVox book", e)
            val message = reportFailure(asin, title, e.message ?: "Unknown error", e)
            throw if (message == e.message) e else Exception(message, e)
        }
    }

    /**
     * Copy or extract a DRM-free download to the user's SAF directory — the finalize step
     * for [DownloadPart.PlainPart] and [DownloadPart.ZipPart], whatever provider produced it.
     * A zip is extracted into Author/Title/; anything else is copied as a single file.
     */
    private suspend fun copyPlainAudioToFinalDestination(
        asin: String,
        title: String,
        downloadPath: String,
        outputDirectory: String
    ): String = withContext(Dispatchers.IO) {
        val cachedFile = File(downloadPath)

        // Build directory path using naming pattern (Author/Title/)
        val target = resolveBookTarget(asin, outputDirectory)

        val extension = cachedFile.extension.lowercase()

        val finalPath = if (extension == "zip") {
            extractZipToDirectory(cachedFile, target.safDir, target.regularPath, asin)
        } else {
            copySingleFileToDirectory(cachedFile, extension, target.fileName, target.safDir, target.regularPath, asin)
        }

        cachedFile.delete()
        Log.d(TAG, "Saved to: $finalPath")
        finalPath
    }

    /**
     * Extract a zip file's audio contents into the target SAF directory.
     */
    private fun extractZipToDirectory(
        zipFile: File,
        safDir: DocumentFile?,
        regularDirPath: String?,
        asin: String
    ): String {
        val audioExts = listOf("mp3", "m4a", "m4b", "ogg", "flac", "opus", "wav")
        // Pre-count audio entries (reads the zip's central directory) so extraction
        // can report progress + ETA per file.
        val totalAudio = try {
            java.util.zip.ZipFile(zipFile).use { zf ->
                zf.entries().asSequence().count {
                    !it.isDirectory &&
                        File(it.name).name.substringAfterLast('.', "").lowercase() in audioExts
                }
            }
        } catch (e: Exception) {
            0
        }

        var extractedCount = 0
        var firstPath: String? = null
        val speedEta = SpeedEta()

        java.util.zip.ZipInputStream(zipFile.inputStream().buffered()).use { zis ->
            var entry = zis.nextEntry
            while (entry != null) {
                if (!entry.isDirectory) {
                    val entryName = File(entry.name).name // strip any directory prefix
                    val entryExt = entryName.substringAfterLast('.', "").lowercase()

                    // Only extract audio files
                    if (entryExt in listOf("mp3", "m4a", "m4b", "ogg", "flac", "opus", "wav")) {
                        if (safDir != null) {
                            // SAF path
                            safDir.findFile(entryName)?.delete()
                            val mimeType = when (entryExt) {
                                "mp3" -> "audio/mpeg"
                                "m4a", "m4b" -> "audio/mp4"
                                "ogg" -> "audio/ogg"
                                "flac" -> "audio/flac"
                                "opus" -> "audio/opus"
                                "wav" -> "audio/wav"
                                else -> "audio/*"
                            }
                            val outputFile = createAudioFileNamed(safDir, mimeType, entryName)
                                ?: throw Exception("Failed to create file: $entryName")
                            context.contentResolver.openOutputStream(outputFile.uri)?.use { out ->
                                zis.copyTo(out)
                            } ?: throw Exception("Failed to write: $entryName")
                            if (firstPath == null) firstPath = outputFile.uri.toString()
                        } else {
                            // Regular file path
                            val outputFile = File(regularDirPath!!, entryName)
                            outputFile.outputStream().use { out ->
                                zis.copyTo(out)
                            }
                            if (firstPath == null) firstPath = outputFile.absolutePath
                        }
                        extractedCount++
                        if (totalAudio > 0) {
                            speedEta.update(extractedCount.toLong(), totalAudio.toLong())
                            val pct = (extractedCount * 100.0 / totalAudio).coerceIn(0.0, 100.0)
                            progressCallback?.invoke(asin, "copying", pct, 0, 0, speedEta.etaSeconds)
                        }
                    }
                }
                zis.closeEntry()
                entry = zis.nextEntry
            }
        }

        Log.d(TAG, "Extracted $extractedCount audio files from zip")
        if (extractedCount == 0) throw Exception("No audio files found in zip")
        return firstPath!!
    }

    /** Remaining cooldown in ms after Audible throttled this account's licences, or 0. */
    private fun licenseCooldownRemainingMs(accountJson: String?, provider: String, automatic: Boolean): Long =
        licenseCooldownRemainingMs(context, accountIdOf(accountJson), automatic, provider)

    /**
     * Refuse a request during [accountJson]'s licence cooldown. The user's own request is
     * reported like any failure. Auto-download's is refused quietly ([QuietSkipException]):
     * a throttle that holds a queue of automatic books back would otherwise post one
     * notification per book, and the throttle itself has already been reported once (the
     * book that hit it, or the registration-throttled notice).
     */
    private fun refuseDuringCooldown(
        accountJson: String,
        provider: String,
        itemRef: String,
        title: String,
        automatic: Boolean,
    ) {
        val cooldown = licenseCooldownRemainingMs(accountJson, provider, automatic)
        if (cooldown <= 0) return
        val message = throttleMessage(cooldown)
        Log.w(TAG, "Skipping $itemRef: $message")
        if (automatic) throw QuietSkipException(message)
        errorCallback?.invoke(itemRef, title, message)
        throw Exception(message)
    }

    /**
     * Audible refused [asin]'s licence as throttled and the AAX fallback rescued it (upstream
     * 3e40e0f2 / 74a028ac). Downloads still work, so the user's requests stay allowed; but
     * every further auto-download would spend a refused `licenserequest` plus the fallback's
     * requests on a registration Audible is throttling, so auto-download waits out the usual
     * cooldown. The user is told, once per registration, that a fresh sign-in ends it.
     *
     * When this starts the cooldown, the automatic books the service holds for the same
     * customer are dropped quietly: each would otherwise start, be refused by the cooldown,
     * and post a notification of its own.
     */
    private fun onRescuedThrottle(accountJson: String?, provider: String, asin: String) {
        val accountId = accountIdOf(accountJson)
        val alreadyCooling = autoThrottledUntil(prefs, accountId, provider) > System.currentTimeMillis()
        val until = System.currentTimeMillis() + LICENSE_THROTTLE_COOLDOWN_MS
        // Under the customer's key only, so an older per-account entry can't outlive it.
        removeAutoThrottle(prefs, accountId, provider)
        prefs.edit().putLong(LicenceThrottleKey.autoOnlyOf(accountId, provider), until).apply()
        Log.w(TAG, "Licence for $asin was throttled; the AAX fallback rescued it. Auto-download " +
            "pauses for ${LICENSE_THROTTLE_COOLDOWN_MS / 60000} minutes")
        if (!alreadyCooling) dropHeldAutomaticBooks(accountJson, provider)
        val account = accountJson?.let { runCatching { JSONObject(it) }.getOrNull() } ?: return
        // The one notification about it (once per registration).
        expo.modules.rustbridge.workers.AccountSignIn.notifyRegistrationThrottled(context, account)
    }

    /** Record that Audible just throttled this account, starting the cooldown. */
    private fun recordLicenseThrottled(accountJson: String?, provider: String) {
        val until = System.currentTimeMillis() + LICENSE_THROTTLE_COOLDOWN_MS
        val accountId = accountIdOf(accountJson)
        val alreadyCooling = throttledUntil(prefs, accountId, provider) > System.currentTimeMillis()
        // Under the customer's key only, so an older per-account entry can't outlive it.
        removeThrottle(prefs, accountId, provider)
        prefs.edit().putLong(LicenceThrottleKey.of(accountId, provider), until).apply()
        Log.w(TAG, "Audible throttled licences; pausing download requests for ${LICENSE_THROTTLE_COOLDOWN_MS / 60000} minutes")
        if (!alreadyCooling) dropHeldAutomaticBooks(accountJson, provider)
    }

    /**
     * Quietly drop the automatic books the service holds (sequential mode) for the customer
     * whose cooldown just started; the user's own requests stay queued and are told.
     */
    private fun dropHeldAutomaticBooks(accountJson: String?, provider: String) {
        val key = LicenceThrottleKey.of(accountIdOf(accountJson), provider)
        val dropped = dropHeld("licence cooldown") { held ->
            held.automatic &&
                LicenceThrottleKey.of(
                    accountIdOf(held.accountJson), held.provider ?: accountProviderOf(held.accountJson)
                ) == key
        }
        if (dropped > 0) Log.w(TAG, "Throttled: dropped $dropped held auto-download(s); the next run picks them up")
    }

    /** A cleared throttle: a licence was granted outright, so stop holding books back. */
    private fun clearLicenseThrottled(accountJson: String?, provider: String) {
        val accountId = accountIdOf(accountJson)
        removeThrottle(prefs, accountId, provider)
        removeAutoThrottle(prefs, accountId, provider)
    }

    /** Hold [asin] back from auto-download after a refusal of [kind], doubling the wait. */
    private fun recordRefusal(accountId: String, asin: String, kind: RefusalKind, reason: String) {
        try {
            val prefs = backoffPrefs(context)
            val key = refusalKey(accountId, asin)
            val entry = LicenceBackoff.next(
                LicenceBackoff.decode(prefs.getString(key, null)), kind, System.currentTimeMillis()
            )
            prefs.edit().putString(key, entry.encode()).apply()
            val hours = (entry.retryAfterMs - entry.failedAtMs) / (60 * 60 * 1000L)
            Log.w(TAG, "Not auto-downloading $asin again for $hours h ($kind, refusal ${entry.consecutiveFailures} in a row): $reason")
        } catch (e: Exception) {
            // Bookkeeping only: it must never be the reason a download fails.
            Log.e(TAG, "Failed to record the licence refusal for $asin", e)
        }
    }

    /** Forget [asin]'s refusal record: its licence was granted, or the user asked for it. */
    private fun clearRefusal(accountId: String, asin: String) {
        val prefs = backoffPrefs(context)
        val key = refusalKey(accountId, asin)
        if (prefs.contains(key)) {
            prefs.edit().remove(key).apply()
            Log.d(TAG, "Cleared the licence refusal record for $asin")
        }
    }

    /**
     * The folder a book's files belong in, plus the file name the naming pattern chose.
     * SAF and plain-filesystem destinations are resolved the same way; exactly one of
     * [safDir] / [regularPath] is non-null.
     */
    private data class BookTarget(
        val safDir: DocumentFile?,
        val regularPath: String?,
        val fileName: String,
    )

    /**
     * Resolve (and create) the destination folder for [asin] from the naming pattern.
     */
    private fun resolveBookTarget(asin: String, outputDirectory: String): BookTarget {
        val docDir = if (outputDirectory.startsWith("content://")) {
            DocumentFile.fromTreeUri(context, Uri.parse(outputDirectory))
                ?: throw Exception("Invalid SAF URI")
        } else null

        if (docDir != null && !docDir.canWrite()) {
            throw Exception("No write permission for SAF directory")
        }

        val filePath = buildFilePathForBook(asin)
        Log.d(TAG, "Using file path: $filePath")

        val pathParts = filePath.split('/')
        val directories = pathParts.dropLast(1)

        return if (docDir != null) {
            var currentDir: DocumentFile = docDir
            for (dirName in directories) {
                val existing = currentDir.findFile(dirName)
                currentDir = if (existing != null && existing.isDirectory) {
                    existing
                } else {
                    currentDir.createDirectory(dirName)
                        ?: throw Exception("Failed to create directory: $dirName")
                }
            }
            BookTarget(currentDir, null, pathParts.last())
        } else {
            val dir = File(outputDirectory, directories.joinToString("/"))
            dir.mkdirs()
            BookTarget(null, dir.absolutePath, pathParts.last())
        }
    }

    private fun widevineKeySlot(book: WidevineBook): String =
        WIDEVINE_KEY_PREFIX + JSONObject()
            .put("pssh", book.pssh)
            .put("codec", book.codec)
            .put("duration_s", book.durationSec)
            .toString()

    /** The Widevine facts in a task's key slot, when it is a Widevine task's. */
    fun widevineBookOf(storedKey: String?): WidevineBook? {
        val text = storedKey?.takeIf { it.startsWith(WIDEVINE_KEY_PREFIX) }
            ?.removePrefix(WIDEVINE_KEY_PREFIX) ?: return null
        return try {
            val json = JSONObject(text)
            WidevineBook(json.getString("pssh"), json.optString("codec"), json.optDouble("duration_s", 0.0))
        } catch (e: Exception) {
            null
        }
    }

    /**
     * The Widevine rendition to ask Audible for, or null for the standard licence: the
     * user's "Audible audio quality" setting (`xhe` or `spatial`), when the output is one
     * file and this device's Widevine can decrypt undecoded. Read for every download, so
     * a setting change or a device that loses the capability applies at once.
     */
    private fun widevineRendition(): String? {
        val rendition = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
            .getString(AUDIBLE_QUALITY_KEY, AUDIBLE_QUALITY_STANDARD)
        if (rendition != "xhe" && rendition != "spatial") return null
        if (downloadFormat() != FORMAT_M4B) {
            Log.i(TAG, "Audible quality $rendition needs single-file output; using the standard licence")
            return null
        }
        val capabilities = WidevineL1.capabilities()
        if (!capabilities.usable) {
            Log.i(TAG, "Audible quality $rendition is not available here: ${capabilities.unavailableReason}")
            return null
        }
        return rendition
    }

    /**
     * The user's output format, shared by every provider: one file per book, or one
     * MP3 per chapter/part. `parts` is the pre-0.0.28 Libro.fm-only value for MP3.
     */
    private fun downloadFormat(): String {
        val settings = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        val stored = settings.getString("download_format", null)
            ?: settings.getString("librofm_format", null)
            ?: FORMAT_M4B
        return if (stored == FORMAT_MP3 || stored == "parts") FORMAT_MP3 else FORMAT_M4B
    }

    /**
     * Copy a single audio file into the target directory.
     */
    private fun copySingleFileToDirectory(
        sourceFile: File,
        extension: String,
        fileName: String,
        safDir: DocumentFile?,
        regularDirPath: String?,
        asin: String
    ): String {
        // Replace extension in filename
        val targetName = fileName.replaceAfterLast('.', extension)
        val mimeType = when (extension) {
            "mp3" -> "audio/mpeg"
            "m4a", "m4b" -> "audio/mp4"
            else -> "audio/*"
        }
        val totalBytes = sourceFile.length()
        val onCopyProgress: (Int, Int) -> Unit = { pct, eta ->
            progressCallback?.invoke(asin, "copying", pct.toDouble(), 0, 0, eta.toLong())
        }

        return if (safDir != null) {
            safDir.findFile(targetName)?.delete()
            val outputFile = createAudioFileNamed(safDir, mimeType, targetName)
                ?: throw Exception("Failed to create file: $targetName")
            context.contentResolver.openOutputStream(outputFile.uri)?.use { out ->
                sourceFile.inputStream().use { inp -> copyStreamWithProgress(inp, out, totalBytes, { asin in cancelledConversions }, onCopyProgress) }
            } ?: throw Exception("Failed to write: $targetName")
            outputFile.uri.toString()
        } else {
            val outputFile = File(regularDirPath!!, targetName)
            outputFile.outputStream().use { out ->
                sourceFile.inputStream().use { inp -> copyStreamWithProgress(inp, out, totalBytes, { asin in cancelledConversions }, onCopyProgress) }
            }
            outputFile.absolutePath
        }
    }

    /**
     * Start monitoring a download for completion
     */
    private fun startMonitoringDownload(
        taskId: String,
        asin: String,
        title: String,
        encryptedPath: String,
        decryptedCachePath: String,
        outputDirectory: String,
        aaxcKey: String,
        aaxcIv: String,
        totalBytes: Long,
        plainAudio: Boolean = false,
        isFinalPart: Boolean = true,
        // Set for a joined plan: every part's cache path, handed to the join after the last.
        joinedParts: List<String>? = null,
        partIndex: Int = 0,
        partCount: Int = 1,
        // Set for a Widevine part: what its cached file is licensed and decrypted with.
        widevineBook: WidevineBook? = null,
    ) {
        // Cancel any existing monitoring for this ASIN
        monitoringJobs[asin]?.cancel()

        // A joined book is one download to the user, so report progress across all of its
        // parts rather than restarting at 0% per track. Per-part byte counts would then
        // contradict that percentage, so they're left out of the notification.
        val overall = joinedParts != null && partCount > 1
        fun overallPct(partPct: Double) = (partIndex * 100.0 + partPct) / partCount
        // Bytes are reported for the whole book too, so download speed is measured across
        // parts. Per part, a short track finished between two 2 s polls: every report was
        // a fresh part at 0 bytes, and the notification showed 0 KB/s throughout.
        val bytesBefore = if (overall) {
            joinedParts!!.take(partIndex).sumOf { File(it).length() }
        } else 0L

        // Send initial progress notification
        progressCallback?.invoke(
            asin, "downloading", if (overall) overallPct(0.0) else 0.0,
            bytesBefore, if (overall) 0 else totalBytes, 0L
        )

        val job = scope.launch {
            try {
                val speedEta = SpeedEta()
                while (isActive) {
                    delay(2000) // Poll every 2 seconds

                    // Check download status
                    val statusParams = JSONObject().apply {
                        put("db_path", dbPath)
                        put("task_id", taskId)
                    }

                    val statusResult = ExpoRustBridgeModule.nativeGetDownloadTask(statusParams.toString())
                    val parsedStatus = parseJsonResponse(statusResult)

                    if (parsedStatus["success"] == true) {
                        val taskData = parsedStatus["data"] as? Map<*, *>
                        val status = taskData?.get("status") as? String
                        val bytesDownloaded = (taskData?.get("bytes_downloaded") as? Number)?.toLong() ?: 0L
                        val taskTotalBytes = (taskData?.get("total_bytes") as? Number)?.toLong() ?: totalBytes
                        val percentage = if (taskTotalBytes > 0) {
                            (bytesDownloaded.toDouble() / taskTotalBytes) * 100.0
                        } else {
                            0.0
                        }

                        Log.d(TAG, "Download $asin: $status ($percentage%)")

                        when (status) {
                            "downloading" -> {
                                // Send progress notification only while downloading
                                speedEta.update(bytesDownloaded, taskTotalBytes)
                                if (overall) {
                                    // Book-wide bytes feed the speed readout; with no book
                                    // total there's no byte count or ETA to show.
                                    progressCallback?.invoke(asin, "downloading", overallPct(percentage), bytesBefore + bytesDownloaded, 0, 0L)
                                } else {
                                    progressCallback?.invoke(asin, "downloading", percentage, bytesDownloaded, taskTotalBytes, speedEta.etaSeconds)
                                }
                            }
                            "paused" -> {
                                Log.d(TAG, "Download paused for $asin - will resume monitoring when unpaused")
                                // Continue monitoring but don't send progress notifications
                                // This allows detection of resume events
                            }
                            "completed" -> {
                                Log.d(TAG, "Download completed! Finalizing $asin")

                                // The Rust download slot is now free; start the next
                                // queued download (workers can't advance the queue).
                                kickDownloadQueue()

                                // Trigger conversion or plain MP3 copy (cancellable via coroutine scope)
                                try {
                                    if (joinedParts != null) {
                                        if (isFinalPart) {
                                            val join = JoinOutput.of(joinedParts, downloadFormat() == FORMAT_MP3)
                                            val joinedPath = File(File(encryptedPath).parentFile, "$asin.${join.extension}")
                                            triggerConversion(
                                                asin, title, encryptedPath, joinedPath.absolutePath,
                                                outputDirectory, "", "", taskId,
                                                joinInputs = joinedParts, joinOutput = join
                                            )
                                        } else {
                                            // Stays in the cache for the join; the book isn't
                                            // done, so no output path and no completion.
                                            updateTaskStatusInDb(taskId, "completed")
                                        }
                                    } else if (plainAudio) {
                                        triggerPlainAudioCopy(asin, title, encryptedPath, outputDirectory, taskId, isFinalPart)
                                    } else if (widevineBook != null) {
                                        triggerWidevineConversion(
                                            asin, title, encryptedPath, decryptedCachePath, outputDirectory,
                                            widevineBook, taskId,
                                        )
                                    } else {
                                        triggerConversion(
                                            asin, title, encryptedPath, decryptedCachePath,
                                            outputDirectory, aaxcKey, aaxcIv, taskId
                                        )
                                    }
                                } catch (e: CancellationException) {
                                    Log.d(TAG, "Finalization cancelled for $asin")
                                    throw e // Re-throw to exit the monitoring loop
                                }

                                // Stop monitoring
                                break
                            }
                            "failed" -> {
                                val error = taskData?.get("error") as? String ?: "Unknown error"
                                Log.e(TAG, "Download failed for $asin: $error")
                                // The download writes to the cache.
                                val message = explainFailure(Exception(error), error, Volume.CACHE)
                                reportFailure(asin, title, message)
                                // The slot is free, but not for the next book when the disk
                                // is full: it would only run into the same wall.
                                if (!StoragePreflight.indicatesDiskFull(message)) kickDownloadQueue()
                                break
                            }
                            "cancelled" -> {
                                Log.d(TAG, "Download cancelled for $asin")
                                kickDownloadQueue()
                                break
                            }
                        }
                    } else {
                        Log.e(TAG, "Failed to check status: ${parsedStatus["error"]}")
                        break
                    }
                }
            } catch (e: CancellationException) {
                // Normal path: the download/conversion was cancelled or the coroutine scope was
                // torn down. Not an error — log quietly and rethrow to respect structured
                // concurrency (previously this was logged at ERROR, spamming the log on cancel).
                Log.d(TAG, "Monitoring cancelled for $asin")
                throw e
            } catch (e: Exception) {
                Log.e(TAG, "Error monitoring download $asin", e)
            } finally {
                monitoringJobs.remove(asin)
            }
        }

        monitoringJobs[asin] = job
    }

    /**
     * Ask the Rust manager to start any queued downloads that now fit within the
     * concurrency limit. Download workers can't advance the queue themselves, so
     * we kick it whenever a download reaches a terminal state.
     */
    fun kickDownloadQueue() {
        try {
            val params = JSONObject().apply { put("db_path", dbPath) }
            ExpoRustBridgeModule.nativeStartPendingDownloads(params.toString())
        } catch (e: Exception) {
            Log.e(TAG, "Failed to start pending downloads", e)
        }
    }

    /**
     * Copy (or extract) a completed DRM-free download to the final destination.
     *
     * A non-final part of a multi-part plan ([isFinalPart] = false) has already put its
     * files in the book folder, but the book isn't done: its task row is left without an
     * output path and no completion is reported, so the library keeps showing the book as
     * in progress until the last part lands.
     */
    private suspend fun triggerPlainAudioCopy(
        asin: String,
        title: String,
        downloadPath: String,
        outputDirectory: String,
        taskId: String,
        isFinalPart: Boolean = true
    ) = withContext(Dispatchers.IO) {
        // Fresh finalize: clear any stale cancel flag from a previous attempt.
        cancelledConversions.remove(asin)
        // The volume the current step writes to, for the failure message.
        var writingTo = Volume.CACHE
        try {
            requireCompleteDownload(asin, downloadPath, taskId)

            updateTaskStatusInDb(taskId, "copying")
            progressCallback?.invoke(asin, "copying", 0.0, 0, 0, 0L)

            // A store's file delivered as it is still gets the identity tags (BookIdentity),
            // its own tags kept. M4B/M4A only: an MP3's tags sit before its audio, so it
            // would have to be copied whole; it keeps the store's tags.
            if (downloadPath.endsWith(".m4b", ignoreCase = true) || downloadPath.endsWith(".m4a", ignoreCase = true)) {
                BookIdentity.writeInto(downloadPath, fetchBookMetadata(asin), rewrite = true)
            }

            writingTo = Volume.TARGET
            val finalPath = copyPlainAudioToFinalDestination(asin, title, downloadPath, outputDirectory)

            // Remove the cache file once copied (matches the old LibriVox copy path).
            File(downloadPath).delete()

            if (!isFinalPart) {
                updateTaskStatusInDb(taskId, "completed")
                return@withContext
            }

            updateTaskStatusInDb(taskId, "completed", finalPath)
            clearManuallyPaused(asin)
            completionCallback?.invoke(asin, title, finalPath)
        } catch (e: Exception) {
            if (e is CancellationException || asin in cancelledConversions) {
                // User cancelled while validating or copying: not a failure, no error UI.
                Log.d(TAG, "Plain audio finalize cancelled for $asin")
                runCatching { File(downloadPath).delete() }
                updateTaskStatusInDb(taskId, "cancelled")
                throw CancellationException("Finalize cancelled")
            }
            Log.e(TAG, "Plain audio copy failed for $asin", e)
            // An incomplete or damaged download can't be saved by retrying; it has to be
            // downloaded again, so don't keep it in the cache.
            if (e is IncompleteDownloadException) runCatching { File(downloadPath).delete() }
            val message = explainFailure(e, "Copy failed", writingTo, outputDirectory)
            updateTaskStatusWithError(taskId, "failed", message)
            reportFailure(asin, title, message, e)
        } finally {
            cancelledConversions.remove(asin)
        }
    }

    /** Thrown when a finished download isn't a whole book; its message is user-facing. */
    private class IncompleteDownloadException(message: String) : Exception(message)

    /**
     * Refuse a DRM-free download that isn't whole, before it is saved and marked downloaded.
     * The download task reaches "completed" whenever its stream ends, including a stream that
     * ended early, and a plain file has no decrypt step to trip over the damage (the decrypt
     * and join paths validate their output). Libation #2105 is the same bug.
     *
     * - Every file, zip included: at least [MIN_DOWNLOAD_BYTES], and no shorter than the
     *   size the server announced (the task's `total_bytes`, from Content-Length; 0 when it
     *   sent none, and then this check is skipped). This is the check that catches a cut
     *   MP3, which decodes cleanly up to wherever it stops.
     * - An MP3: only probed, to be sure it is audio at all (an error page saved as the book
     *   is not). It is not decoded: MP3 is a stream of self-contained frames, so a cut one
     *   decodes cleanly up to the cut and the size check above is what catches it, while
     *   real, playable MP3s routinely make FFmpeg log errors ("Header missing", "invalid
     *   new backstep", junk before the first frame). Failing those deleted a good file, and
     *   the identical re-download failed the same way, forever.
     * - Any other single audio file (M4B, M4A): decoded end to end by [validateAudioFile],
     *   as a decrypted book is, so it honours the validation setting. A cut M4B fails here:
     *   no `moov` if that sits at the end, a read past the end of the file if it sits first.
     *   Zips are left to the extractor, which fails on a damaged archive.
     */
    private suspend fun requireCompleteDownload(asin: String, downloadPath: String, taskId: String) {
        val file = File(downloadPath)
        val actual = if (file.exists()) file.length() else 0L
        if (actual < MIN_DOWNLOAD_BYTES) {
            Log.e(TAG, "Download of $asin is $actual bytes; not saving it")
            throw IncompleteDownloadException(
                "Download incomplete: the file received is only ${actual / 1024} KB. " +
                    "Download the book again."
            )
        }
        val expected = taskTotalBytes(taskId)
        if (expected > 0 && actual < expected) {
            Log.e(TAG, "Download of $asin ended early: $actual of $expected bytes")
            throw IncompleteDownloadException(
                "Download incomplete: received ${formatMb(actual)} of ${formatMb(expected)}. " +
                    "Download the book again."
            )
        }
        if (file.extension.equals("zip", ignoreCase = true)) return
        if (file.extension.equals("mp3", ignoreCase = true)) {
            val duration = runCatching {
                com.arthenica.ffmpegkit.FFprobeKit.getMediaInformation(downloadPath)
                    .mediaInformation?.duration?.toDoubleOrNull()
            }.getOrNull() ?: 0.0
            if (duration <= 0) {
                Log.e(TAG, "Download of $asin is not readable as MP3 audio")
                throw IncompleteDownloadException(
                    "The downloaded file isn't playable audio. Download the book again."
                )
            }
            Log.d(TAG, "MP3 download of $asin probed (${duration}s); not decoded")
            return
        }

        updateTaskStatusInDb(taskId, "validating")
        progressCallback?.invoke(asin, "validating", 0.0, 0, 0, 0L)
        val result = validateAudioFile(
            context,
            downloadPath,
            isCancelled = { asin in cancelledConversions }
        ) { pct, eta -> progressCallback?.invoke(asin, "validating", pct.toDouble(), 0, 0, eta.toLong()) }
        if (!result.isValid) {
            Log.e(TAG, "Audio validation FAILED for $asin: ${result.errorMessage} (${result.errorCount} errors)")
            // errorCount > 0: the decode pass ran and FFmpeg reported errors, which is the
            // check the setting controls. Otherwise the file couldn't be read at all, and
            // turning validation off wouldn't help.
            val message = if (result.errorCount > 0) {
                "The downloaded file failed validation (${result.errorCount} decode errors), so " +
                    "it wasn't saved. Download the book again. If it keeps failing, the book " +
                    "may play anyway: turn off Validate Downloads in Settings → Storage and " +
                    "download it again."
            } else {
                "The downloaded file is damaged or incomplete (${result.errorMessage}). " +
                    "Download the book again."
            }
            throw IncompleteDownloadException(message)
        }
        Log.d(TAG, "Audio validation passed for $asin (${result.duration}s)")
    }

    /** The size the server announced for a task's download, or 0 when unknown. */
    private fun taskTotalBytes(taskId: String): Long {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("task_id", taskId)
        }
        val parsed = parseJsonResponse(ExpoRustBridgeModule.nativeGetDownloadTask(params.toString()))
        if (parsed["success"] != true) return 0L
        return ((parsed["data"] as? Map<*, *>)?.get("total_bytes") as? Number)?.toLong() ?: 0L
    }

    /**
     * Licence and decrypt a Widevine download on this device, then finish it like any
     * Audible book.
     *
     * The content key never leaves the device's CDM ([WidevineL1]). The cached file is
     * licensed on its PSSH, its samples are decrypted undecoded, and Rust rebuilds them
     * into a clear MP4, which [triggerConversion] then muxes without re-encoding: the M4B
     * holds the very frames Audible served (xHE-AAC, or E-AC-3 with every channel). The
     * decrypted samples are deleted before that, so the cache holds at most three copies
     * of the book at once.
     */
    private suspend fun triggerWidevineConversion(
        asin: String,
        title: String,
        encryptedPath: String,
        decryptedCachePath: String,
        outputDirectory: String,
        book: WidevineBook,
        taskId: String? = null,
    ) = withContext(Dispatchers.IO) {
        val resolvedTaskId = taskId ?: findTaskIdForAsin(asin)
        val cacheDir = File(context.cacheDir, "audiobooks")
        val plaintextPath = File(cacheDir, "$asin.wv-plain").absolutePath
        val planPath = File(cacheDir, "$asin.wv-plan").absolutePath
        val clearPath = File(cacheDir, "$asin.clear.mp4").absolutePath
        val clearMarkerPath = File(cacheDir, "$asin.clear.ok").absolutePath
        var lastReportedPct = -1

        // Fresh conversion: clear any stale cancel flag from a previous attempt.
        cancelledConversions.remove(asin)

        try {
            Log.d(TAG, "Widevine conversion of $asin...")
            val encFile = File(encryptedPath)
            if (!encFile.exists() || encFile.length() < MIN_DOWNLOAD_BYTES) {
                val len = if (encFile.exists()) encFile.length() else -1L
                Log.e(TAG, "Widevine source missing/too small for $asin ($len bytes); resetting for re-download")
                resolvedTaskId?.let { updateTaskStatusInDb(it, "cancelled") }
                errorCallback?.invoke(asin, title, "Download incomplete — please download again")
                return@withContext
            }

            // A previous attempt can leave the rebuilt clear file behind when the process
            // dies during muxing or validation (for example, an FFmpegKit JNI failure). The
            // expensive part — the CDM decrypt — is already complete, so convert that file
            // instead of licensing and decrypting the whole book again. The marker proves
            // the clear file is whole and belongs to this exact licence, so changing the
            // audio quality or the title's edition cannot reuse the wrong rendition.
            val clearFile = File(clearPath)
            val clearMarker = File(clearMarkerPath)
            val reusable = runCatching {
                val marker = JSONObject(clearMarker.readText())
                clearFile.length() > MIN_DOWNLOAD_BYTES &&
                    marker.optString("pssh") == book.pssh &&
                    marker.optString("codec") == book.codec &&
                    kotlin.math.abs(marker.optDouble("duration_s", 0.0) - book.durationSec) < 1.0 &&
                    marker.optLong("bytes") == clearFile.length()
            }.getOrDefault(false)
            if (reusable) {
                Log.d(TAG, "Reusing rebuilt Widevine file for $asin (${clearFile.length()} bytes)")
                requireFreeSpace(clearFile.parentFile ?: context.cacheDir, clearFile.length())
                triggerConversion(
                    asin, title, clearPath, decryptedCachePath, outputDirectory, "", "", resolvedTaskId,
                    clearInput = true,
                    forceMp4Muxer = book.codec.equals("ec-3", ignoreCase = true),
                    decodeValidation = !book.undecodableHere,
                    expectedDurationSec = book.durationSec.takeIf { it > 0 },
                )
                File(encryptedPath).delete()
                clearFile.delete()
                clearMarker.delete()
                return@withContext
            }
            clearFile.delete()
            clearMarker.delete()

            // The decrypted samples and the clear file are written beside the encrypted one.
            // Before the remux the encrypted file, its decrypted samples and the clear file
            // all exist at once, so this needs three copies, not two.
            requireFreeSpace(encFile.parentFile ?: context.cacheDir, encFile.length() * 3)
            File(plaintextPath).delete()
            File(clearPath).delete()
            clearMarker.delete()

            resolvedTaskId?.let { updateTaskStatusInDb(it, "decrypting") }
            progressCallback?.invoke(asin, "decrypting", 0.0, 0, 0, 0L)

            // The sample table, as the plan this device follows.
            val planResult = JSONObject(ExpoRustBridgeModule.nativeWidevinePlan(
                JSONObject().apply {
                    put("path", encryptedPath)
                    put("plan_path", planPath)
                }.toString()
            ))
            if (!planResult.optBoolean("success")) {
                throw Exception(
                    "This download is not in the Widevine layout LibriSync can read: ${planResult.optString("error")}"
                )
            }
            val planData = planResult.getJSONObject("data")
            val format = planData.optString("format")
            Log.d(TAG, "Widevine $asin: ${format}, ${planData.optLong("samples")} samples, " +
                "${planData.optLong("runs")} runs, ${planData.optLong("bytes")} bytes")

            WidevineL1.Plan(File(planPath)).use { plan ->
                WidevineL1.Session().use { session ->
                    // The licence: the CDM's challenge goes up through Rust, the licence comes back down.
                    val challenge = session.challenge(book.pssh)
                    val licenseResult = JSONObject(ExpoRustBridgeModule.nativeWidevineDrmLicense(
                        JSONObject().apply {
                            put("db_path", dbPath)
                            put("asin", asin)
                            put("challenge", challenge)
                        }.toString()
                    ))
                    if (!licenseResult.optBoolean("success")) {
                        throw Exception("Audible refused the Widevine licence: ${licenseResult.optString("error")}")
                    }
                    session.provide(licenseResult.getJSONObject("data").getString("license"))

                    // The decryption, chunk by chunk through the CDM.
                    session.decrypt(
                        plan,
                        encFile,
                        File(plaintextPath),
                        onProgress = { done, total ->
                            val pct = if (total > 0) ((done * 100) / total).toInt() else 0
                            if (pct != lastReportedPct) {
                                lastReportedPct = pct
                                progressCallback?.invoke(asin, "decrypting", pct.toDouble(), 0, 0, 0L)
                            }
                        },
                        isCancelled = { asin in cancelledConversions },
                    )
                }
            }

            if (asin in cancelledConversions) {
                throw kotlinx.coroutines.CancellationException("Decrypt cancelled by user")
            }

            // The clear container: the decrypted samples where the file's index says.
            val remuxResult = JSONObject(ExpoRustBridgeModule.nativeWidevineRemux(
                JSONObject().apply {
                    put("encrypted", encryptedPath)
                    put("plaintext", plaintextPath)
                    put("output", clearPath)
                }.toString()
            ))
            if (!remuxResult.optBoolean("success")) {
                throw Exception("Could not rebuild the decrypted audio: ${remuxResult.optString("error")}")
            }
            val rebuilt = remuxResult.getJSONObject("data")
            val badFrames = rebuilt.optLong("bad_sync_frames", 0)
            if (badFrames > 0) {
                // E-AC-3 frames have a syncword; one that is missing means the CDM did not
                // decrypt what it was asked to (or not with this licence).
                throw Exception("$badFrames of ${rebuilt.optLong("samples")} audio frames did not decrypt correctly")
            }
            Log.d(TAG, "Widevine $asin decrypted and rebuilt (${rebuilt.optLong("bytes")} bytes)")
            runCatching {
                clearMarker.writeText(
                    JSONObject().put("pssh", book.pssh).put("codec", book.codec)
                        .put("duration_s", book.durationSec).put("bytes", clearFile.length())
                        .toString()
                )
            }.onFailure { Log.w(TAG, "Could not record the rebuilt Widevine file for $asin", it) }

            // From here on the decrypted samples are not needed.
            File(plaintextPath).delete()
            File(planPath).delete()

            // The clear file is muxed, tagged, validated and copied as any book's.
            // E-AC-3 needs the mp4 muxer; xHE-AAC cannot be decoded by this FFmpeg, so its
            // file is checked against the licence's length and parsed packet by packet.
            triggerConversion(
                asin, title, clearPath, decryptedCachePath, outputDirectory, "", "", resolvedTaskId,
                clearInput = true,
                forceMp4Muxer = format.equals("ec-3", ignoreCase = true),
                decodeValidation = !book.undecodableHere,
                expectedDurationSec = book.durationSec.takeIf { it > 0 },
            )
            // The book is finished: the encrypted delivery has nothing more to give.
            // (A cancelled or failed conversion keeps it, for a retry from the cache.)
            File(encryptedPath).delete()
            File(clearPath).delete()
            File(clearMarkerPath).delete()
        } catch (e: Exception) {
            if (e is kotlinx.coroutines.CancellationException || asin in cancelledConversions) {
                Log.d(TAG, "Widevine conversion cancelled for $asin")
                resolvedTaskId?.let { updateTaskStatusInDb(it, "cancelled") }
                throw kotlinx.coroutines.CancellationException("Conversion cancelled")
            }
            Log.e(TAG, "Widevine conversion failed for $asin", e)
            // A clear file that could not be converted or validated may be a partial
            // leftover; drop it so the next attempt decrypts a whole one.
            runCatching { File(clearPath).delete() }
            runCatching { File(clearMarkerPath).delete() }
            // Every step here writes to the cache; the copy to the download folder is
            // `triggerConversion`'s, and reports its own volume.
            val message = explainFailure(e, "Conversion failed", Volume.CACHE, outputDirectory)
            resolvedTaskId?.let { updateTaskStatusWithError(it, "failed", message) }
            reportFailure(asin, title, message, e)
        } finally {
            cancelledConversions.remove(asin)
            File(plaintextPath).delete()
            File(planPath).delete()
        }
    }

    /** What a Widevine download needs once it has landed, all known from its licence. */
    data class WidevineBook(
        /** The manifest's Widevine `pssh` box, base64: the CDM session's init data. */
        val pssh: String,
        /** The manifest's `codecs` name, e.g. `mp4a.40.42` (xHE-AAC), `mp4a.40.2` (AAC-LC), `ec-3`. */
        val codec: String,
        /** The manifest's media presentation duration, in seconds (0 when unknown). */
        val durationSec: Double,
    ) {
        /** AAC in a flavour the bundled FFmpeg (6.x) has no decoder for: USAC, xHE-AAC. */
        val undecodableHere: Boolean get() = codec.contains("40.42") || codec.contains("40.29")
    }

    /**
     * Trigger conversion after download completes
     */
    private suspend fun triggerConversion(
        asin: String,
        title: String,
        encryptedPath: String,
        decryptedCachePath: String,
        outputDirectory: String,
        aaxcKey: String,
        aaxcIv: String,
        taskId: String? = null,
        // A joined plan's parts, in order. Set, the "decrypt" step instead joins them into
        // one file with the plan's chapters as markers, copying or encoding the audio as
        // [joinOutput] says; the metadata, cover, validation and output-format steps that
        // follow are the same as for Audible.
        joinInputs: List<String>? = null,
        // The default is what a decrypted book is: a copied M4B, cut if the setting says so.
        joinOutput: JoinOutput = JoinOutput.COPY_TO_M4B,

        // The input is already clear audio in an MP4 container (a Widevine book's rebuilt
        // file): nothing to decrypt, only to mux, tag and copy.
        clearInput: Boolean = false,
        // Use the `mp4` muxer rather than the one the output's `.m4b` name selects
        // (ipod), which has no tag for E-AC-3 and refuses the stream.
        forceMp4Muxer: Boolean = false,
        // Validate the finished file by decoding all of it. Off for a codec FFmpeg here
        // has no decoder for (xHE-AAC): the file is then held to its announced length and
        // every audio packet is demuxed.
        decodeValidation: Boolean = true,
        // The length the licence announced for the audio, to hold a file that cannot be
        // decoded to.
        expectedDurationSec: Double? = null,
    ) = withContext(Dispatchers.IO) {
        // Resolve task ID outside try so it's available in catch
        val resolvedTaskId = taskId ?: findTaskIdForAsin(asin)
        val stage = if (joinInputs != null) joinOutput.stage else "decrypting"
        var joinFiles: JoinFiles? = null
        // The cover's temp file, removed however the conversion ends.
        var coverArtPath: String? = null
        // The volume the current step writes to, for the failure message.
        var writingTo = Volume.CACHE

        // Fresh conversion: clear any stale cancel flag from a previous attempt.
        cancelledConversions.remove(asin)
        fun stopIfCancelled() {
            if (asin in cancelledConversions) {
                throw kotlinx.coroutines.CancellationException("Conversion cancelled by user")
            }
        }

        try {
            Log.d(TAG, "Starting ${if (joinInputs != null) "join of ${joinInputs.size} parts" else "conversion"} for $asin...")

            if (joinInputs != null) {
                val missing = joinInputs.filter { File(it).length() <= 0L }
                if (missing.isNotEmpty()) {
                    Log.e(TAG, "Join of $asin is missing ${missing.size} part(s): $missing")
                    resolvedTaskId?.let { updateTaskStatusInDb(it, "cancelled") }
                    errorCallback?.invoke(asin, title, "Download incomplete — please download again")
                    return@withContext
                }
            }

            // Encoding needs to know the parts: their bitrate sets the output's, their length
            // its size and the progress. A copy keeps the audio as it is.
            val encodeInputs = joinInputs?.takeIf { joinOutput.encodesAac }?.map(::probeSource)
            if (encodeInputs != null && encodeInputs.any { !it.hasAudio }) {
                Log.e(TAG, "A part of $asin is not readable as MP3 audio")
                throw IncompleteDownloadException(
                    "The downloaded file isn't playable audio. Download the book again."
                )
            }
            val partDurations = encodeInputs?.map { it.durationMs }
            val encodeDurationMs = partDurations?.let(JoinOutput::totalDurationMs)
            val aacKbps = JoinOutput.aacKbps(encodeInputs.orEmpty().map { it.bitrateBps })
            if (joinInputs != null) {
                val plan = planChapters[asin].orEmpty()
                joinFiles = writeJoinFiles(
                    asin, joinInputs, partDurations?.let { JoinOutput.chapters(plan, it) } ?: plan
                )
            }

            // Guard: a stale "completed" download task (its cache deleted by an earlier failed
            // convert) or a 0-byte download (e.g. an auth-failed response) leaves the encrypted
            // source empty or missing. Decrypting it yields a misleading "activation bytes wrong"
            // error. Detect it up front, reset the task to "cancelled" so the library offers a
            // fresh download, and report an honest message. Audiobooks are always far larger than
            // this floor, so it only trips on empty/truncated files.
            val encFile = File(encryptedPath)
            if (joinInputs == null && (!encFile.exists() || encFile.length() < MIN_DOWNLOAD_BYTES)) {
                val len = if (encFile.exists()) encFile.length() else -1L
                Log.e(TAG, "Encrypted source missing/too small for $asin ($len bytes) — download incomplete; resetting for re-download")
                resolvedTaskId?.let { updateTaskStatusInDb(it, "cancelled") }
                errorCallback?.invoke(asin, title, "Download incomplete — please download again")
                return@withContext
            }

            // The joined/decrypted book is written next to its source (the parts, or the
            // encrypted file), so it needs about the source's size free again. Checked up
            // front: a full disk otherwise surfaced as a half-written file that "failed
            // validation", or as a cache file Android had already deleted to free space.
            // An encoded book's size follows from its bitrate instead.
            val sourceBytes = joinInputs?.sumOf { File(it).length() } ?: encFile.length()
            val outputBytes = if (encodeInputs != null) {
                JoinOutput.encodedBytes(encodeDurationMs, aacKbps, sourceBytes)
            } else sourceBytes
            requireFreeSpace(File(decryptedCachePath).parentFile ?: context.cacheDir, outputBytes)

            // Before reporting progress: that would put a book cancelled during the probe
            // back on the Downloads screen.
            stopIfCancelled()

            // Persist the decrypt/join stage to DB
            resolvedTaskId?.let { updateTaskStatusInDb(it, stage) }
            progressCallback?.invoke(asin, stage, 0.0, 0, 0, 0L)

            // Fetch metadata from database
            val metadata = fetchBookMetadata(asin)

            // Download cover art if available; none rather than one FFmpeg can't read.
            coverArtPath = (metadata?.get("picture_large") as? String)
                ?.takeIf { it.isNotEmpty() }
                ?.let { fetchCover(asin, it) }

            // The copyright line: the source file's own wins, the catalogue's is the fallback,
            // normalised; none at all when neither has one (upstream 178b7ee1). A joined book
            // starts with empty tags (-map_metadata below), so only the catalogue's applies.
            val copyright = CopyrightTag.choose(
                // A Widevine clear file has already been rebuilt; probing its tags with
                // FFprobe is what crashes FFmpegKit's JNI table on xHE-AAC. The catalogue's
                // copyright line is used instead.
                source = if (joinInputs == null && !clearInput) sourceTag(encryptedPath, "copyright") else null,
                book = metadata?.get("copyright"),
            )

            // Decrypt using FFmpeg-Kit with metadata and cover art
            // Input 0 is the audio; a joined book adds its chapter markers as the next input,
            // so the cover's index depends on both.
            val join = joinFiles
            val chapterInput = if (join?.chaptersFile != null) 1 else null
            val coverInput = (chapterInput ?: 0) + 1
            val command = buildList {
                add("-y")
                if (join != null) {
                    add("-f")
                    add("concat")
                    add("-safe")
                    add("0")
                    add("-i")
                    add(join.listFile.absolutePath)
                    join.chaptersFile?.let {
                        add("-i")
                        add(it.absolutePath)
                    }
                } else if (clearInput) {
                    add("-i")
                    add(encryptedPath)
                } else {
                    // Legacy AAX carries per-account activation bytes and no IV; AAXC carries
                    // a per-book key/iv pair. An empty IV is what tells them apart.
                    if (aaxcIv.isBlank()) {
                        add("-activation_bytes")
                        add(aaxcKey)
                    } else {
                        add("-audible_key")
                        add(aaxcKey)
                        add("-audible_iv")
                        add(aaxcIv)
                    }
                    add("-i")
                    add(encryptedPath)
                }

                // Add cover art input if available
                if (coverArtPath != null) {
                    add("-i")
                    add(coverArtPath)
                }

                // A joined book's global tags start empty (the first part's would otherwise
                // leak through) and its chapters come from the plan, one per part.
                if (join != null) {
                    add("-map_metadata")
                    add(chapterInput?.toString() ?: "-1")
                    chapterInput?.let {
                        add("-map_chapters")
                        add(it.toString())
                    }
                }

                // Add metadata tags if available
                if (metadata != null) {
                    // Title
                    metadata["title"]?.let {
                        add("-metadata")
                        add("title=${escapeMetadata(it.toString())}")
                    }

                    // Subtitle (append to description/comment)
                    metadata["subtitle"]?.let { subtitle ->
                        val description = metadata["description"]?.toString() ?: ""
                        val fullDesc = if (description.isNotEmpty()) {
                            "$description\n\nSubtitle: $subtitle"
                        } else {
                            "Subtitle: $subtitle"
                        }
                        add("-metadata")
                        add("comment=${escapeMetadata(fullDesc)}")
                    } ?: metadata["description"]?.let {
                        add("-metadata")
                        add("comment=${escapeMetadata(it.toString())}")
                    }

                    // Authors (artist tag)
                    metadata["authors"]?.let {
                        add("-metadata")
                        add("artist=${escapeMetadata(it.toString())}")
                        add("-metadata")
                        add("album_artist=${escapeMetadata(it.toString())}")
                    }

                    // Narrators (composer tag - standard for audiobooks)
                    metadata["narrators"]?.let {
                        add("-metadata")
                        add("composer=${escapeMetadata(it.toString())}")
                    }

                    // Publisher
                    metadata["publisher"]?.let { publisher ->
                        add("-metadata")
                        add("publisher=${escapeMetadata(publisher.toString())}")
                    }

                    // Series information (album tag)
                    SeriesTag.album(metadata["series_name"], metadata["series_sequence"])?.let { albumTag ->
                        add("-metadata")
                        add("album=${escapeMetadata(albumTag)}")
                    }

                    // Release date (year tag)
                    metadata["date_published"]?.toString()?.let { dateStr ->
                        // Extract year from date (format: YYYY-MM-DD or YYYY)
                        val year = dateStr.take(4)
                        add("-metadata")
                        add("date=${escapeMetadata(year)}")
                    }

                    // Language
                    metadata["language"]?.let {
                        add("-metadata")
                        add("language=${escapeMetadata(it.toString())}")
                    }

                    // Identity tags (BookIdentity): TXXX frames in MP3 output. M4B output
                    // gets them after conversion; `grouping`, where they used to go, is
                    // read by Audiobookshelf as the series.
                    addAll(BookIdentity.ffmpegArgs(metadata))

                    // Genre (always Audiobook)
                    add("-metadata")
                    add("genre=Audiobook")
                }

                // Set even without book metadata: the source's own line gets normalised.
                copyright?.let {
                    add("-metadata")
                    add("copyright=${escapeMetadata(it)}")
                }

                // Map streams explicitly (audio + optional cover art)
                add("-map")
                add("0:a")  // Audio from encrypted file

                if (coverArtPath != null) {
                    add("-map")
                    add(coverInput.toString())    // Cover art from image file
                    add("-disposition:v:0")
                    add("attached_pic")
                    add("-c:v")
                    add("mjpeg")  // Encode cover as MJPEG
                } else {
                    // Skip all video streams (no cover art)
                    add("-vn")
                }

                // Copied as it is, except MP3 tracks going into an M4B
                addAll(joinOutput.audioArgs(aacKbps))
                if (forceMp4Muxer) {
                    add("-f")
                    add("mp4")
                }
                add(decryptedCachePath)
            }.joinToString(" ")

            // Probe total duration from the encrypted input's (unencrypted) container
            // metadata so decrypt can report real progress + ETA. 0 = unknown -> indeterminate.
            // A joined book's length is the end of its last chapter (probing one part would
            // only give that part's).
            val totalDurationSec = if (encodeDurationMs != null) {
                encodeDurationMs / 1000.0
            } else if (joinInputs != null) {
                (planChapters[asin]?.maxOfOrNull { it.endMs } ?: 0L) / 1000.0
            } else if (clearInput && expectedDurationSec != null && expectedDurationSec > 0) {
                // The clear file's length is already known from its licence. Probing it with
                // FFprobe here is what crashed a long-lived process on xHE-AAC; avoid the
                // extra JNI session and use the announced length for progress.
                expectedDurationSec
            } else {
                com.arthenica.ffmpegkit.FFprobeKit
                    .getMediaInformation(encryptedPath)
                    .mediaInformation?.duration?.toDoubleOrNull() ?: 0.0
            }

            // FFmpeg statistics stream: time = ms of media processed, speed = realtime multiplier.
            // Throttle to whole-percent steps to avoid hammering the notification.
            var lastReportedPct = -1
            val statsCallback = com.arthenica.ffmpegkit.StatisticsCallback { stat ->
                if (totalDurationSec > 0.0 && asin !in cancelledConversions) {
                    val processedSec = stat.time.toDouble() / 1000.0
                    val pct = ((processedSec / totalDurationSec).coerceIn(0.0, 1.0) * 100.0).toInt()
                    if (pct > lastReportedPct) {
                        lastReportedPct = pct
                        val speed = stat.speed
                        val etaSec = if (speed > 0.0)
                            ((totalDurationSec - processedSec) / speed).toLong().coerceAtLeast(0L)
                        else 0L
                        progressCallback?.invoke(asin, stage, pct.toDouble(), 0, 0, etaSec)
                    }
                }
            }

            // Cancelled while fetching the cover: don't start minutes of work.
            stopIfCancelled()

            // executeAsync exposes the session id up front so this specific decrypt can be
            // cancelled; a blocking execute() would give no handle to cancel just this one.
            val ffmpegLatch = java.util.concurrent.CountDownLatch(1)
            val session = com.arthenica.ffmpegkit.FFmpegKit.executeAsync(
                command,
                { _ -> ffmpegLatch.countDown() },
                { _ -> },
                statsCallback
            )
            activeFfmpegSessions[asin] = session.sessionId
            try {
                // abortConversion cancels the session itself, but FFmpeg-Kit ignores a cancel
                // that lands before the session is running, and an encode would then go on
                // for minutes after the user stopped it. So keep asking.
                while (!ffmpegLatch.await(300, java.util.concurrent.TimeUnit.MILLISECONDS)) {
                    if (asin in cancelledConversions) {
                        com.arthenica.ffmpegkit.FFmpegKit.cancel(session.sessionId)
                    }
                }
            } finally {
                activeFfmpegSessions.remove(asin)
            }

            stopIfCancelled()

            if (!com.arthenica.ffmpegkit.ReturnCode.isSuccess(session.returnCode)) {
                val ffmpegOutput = session.allLogsAsString
                Log.e(TAG, "FFmpeg failed with return code: ${session.returnCode}")
                Log.e(TAG, "FFmpeg output: $ffmpegOutput")
                throw FfmpegException(ffmpegFailureMessage(ffmpegOutput))
            }

            Log.d(TAG, "Conversion complete for $asin (with metadata + cover art)")
            if (decryptedCachePath.endsWith(".m4b", ignoreCase = true) || decryptedCachePath.endsWith(".m4a", ignoreCase = true)) {
                BookIdentity.writeInto(decryptedCachePath, metadata)
            }

            // The parts are the joined book now; free their space before validating and
            // copying, rather than holding two copies of the book until the very end.
            joinInputs?.forEach { File(it).delete() }

            // CRITICAL: Validate audio file for corruption
            Log.d(TAG, "Validating audio file integrity for $asin...")
            resolvedTaskId?.let { updateTaskStatusInDb(it, "validating") }
            progressCallback?.invoke(asin, "validating", 0.0, 0, 0, 0L)

            val validationResult = validateAudioFile(
                context,
                decryptedCachePath,
                isCancelled = { asin in cancelledConversions },
                onProgress = { pct, eta -> progressCallback?.invoke(asin, "validating", pct.toDouble(), 0, 0, eta.toLong()) },
                decode = decodeValidation,
                expectedDurationSec = expectedDurationSec,
            )

            if (!validationResult.isValid) {
                Log.e(TAG, "Audio validation FAILED for $asin:")
                Log.e(TAG, "  Error count: ${validationResult.errorCount}")
                Log.e(TAG, "  Duration: ${validationResult.duration}s")
                Log.e(TAG, "  Message: ${validationResult.errorMessage}")

                // Delete corrupt files
                File(decryptedCachePath).delete()
                File(encryptedPath).delete()

                throw Exception("Audio file validation failed: Corruption detected. ${validationResult.errorMessage}")
            }

            Log.d(TAG, "✓ Audio validation PASSED for $asin (${validationResult.duration}s, 0 errors)")

            // MP3 output: split the decrypted M4B into one MP3 per chapter rather than
            // saving the single file. Books without usable chapter markers fall back to
            // the single-file copy inside encodeChaptersToMp3.
            // From here on files go to the download folder (an FFmpeg chapter encode, which
            // writes to the cache, says so by its exception type).
            writingTo = Volume.TARGET
            val finalPath = if (joinOutput.splitsToMp3(downloadFormat() == FORMAT_MP3)) {
                encodeChaptersToMp3(asin, title, decryptedCachePath, outputDirectory, coverArtPath, resolvedTaskId)
            } else {
                // Notify copying stage
                resolvedTaskId?.let { updateTaskStatusInDb(it, "copying") }
                progressCallback?.invoke(asin, "copying", 0.0, 0, 0, 0L)

                // Copy to final destination
                copyToFinalDestination(asin, title, decryptedCachePath, outputDirectory, coverArtPath)
            }

            // Cleanup encrypted file
            File(encryptedPath).delete()

            // Mark as completed in DB with the final SAF/file path
            resolvedTaskId?.let { updateTaskStatusInDb(it, "completed", finalPath) }
            planChapters.remove(asin)

        } catch (e: Exception) {
            if (e is kotlinx.coroutines.CancellationException || asin in cancelledConversions) {
                // User cancelled mid-conversion: clean up partial output, no error UI.
                // Rethrow as cancellation so the monitor coroutine ignores it (no error
                // notification); the finally clears the per-book cancel state.
                Log.d(TAG, "Conversion cancelled for $asin")
                runCatching { File(decryptedCachePath).delete() }
                resolvedTaskId?.let { updateTaskStatusInDb(it, "cancelled") }
                throw kotlinx.coroutines.CancellationException("Conversion cancelled")
            }
            Log.e(TAG, "Conversion failed for $asin", e)
            // A failed join can't be retried from the cache (the retry path re-decrypts a
            // single source), so drop its half-made output; the user downloads again.
            if (joinInputs != null) runCatching { File(decryptedCachePath).delete() }
            // Mark as failed in DB with error
            val message = explainFailure(e, "Conversion failed", writingTo, outputDirectory)
            resolvedTaskId?.let { updateTaskStatusWithError(it, "failed", message) }
            reportFailure(asin, title, message, e)
        } finally {
            cancelledConversions.remove(asin)
            activeFfmpegSessions.remove(asin)
            // The parts have either become the joined book or are useless on their own.
            joinInputs?.forEach { File(it).delete() }
            joinFiles?.delete()
            // A retry fetches the cover again.
            coverArtPath?.let { runCatching { File(it).delete() } }
        }
    }

    /**
     * Create the audio file called [name] in [directory], whatever the storage provider
     * would have called it. A provider that serves an rclone remote (RSAF) makes the
     * extension match the MIME type's own, `audio/mp4` being `m4a`, which turns
     * "Book.m4b" into "Book.m4b.m4a". The name is the file's, so the still-empty document
     * is renamed back to it. A provider that refuses keeps its name, and the audio is
     * written under that one. Null when the provider creates nothing, as this type or as
     * a generic audio type.
     */
    private fun createAudioFileNamed(directory: DocumentFile, mimeType: String, name: String): DocumentFile? {
        val created = directory.createFile(mimeType, name)
            ?: directory.createFile("audio/*", name)
            ?: return null
        val createdName = created.name
        if (createdName != null && createdName != name && !created.renameTo(name)) {
            Log.w(TAG, "The folder's provider named the file \"$createdName\" instead of \"$name\" and would not rename it")
        }
        return created
    }

    /**
     * Copy decrypted file to user's chosen directory
     */
    private suspend fun copyToFinalDestination(
        asin: String,
        title: String,
        decryptedCachePath: String,
        outputDirectory: String,
        coverArtPath: String?
    ): String = withContext(Dispatchers.IO) {
        val cachedFile = File(decryptedCachePath)
        var finalPath = decryptedCachePath

        if (outputDirectory.startsWith("content://")) {
            // SAF URI - use DocumentFile
            val treeUri = Uri.parse(outputDirectory)
            val docDir = DocumentFile.fromTreeUri(context, treeUri)
                ?: throw Exception("Invalid SAF URI")

            if (!docDir.canWrite()) {
                throw Exception("No write permission for SAF directory")
            }

            // Build proper file path using naming pattern
            val filePath = buildFilePathForBook(asin)
            Log.d(TAG, "Using file path: $filePath")

            // Split path into directories and filename
            val pathParts = filePath.split('/')
            val fileName = pathParts.last()
            val directories = pathParts.dropLast(1)
            val sourceExtension = cachedFile.extension.lowercase().ifBlank { "m4b" }
            val targetFileName = if (fileName.contains('.')) {
                fileName.replaceAfterLast('.', sourceExtension)
            } else {
                "$fileName.$sourceExtension"
            }
            val mimeType = when (sourceExtension) {
                "mp3" -> "audio/mpeg"
                "m4a", "m4b", "mp4" -> "audio/mp4"
                else -> "audio/*"
            }

            // Navigate/create subdirectories, remembering which ones we created so a
            // cancelled copy can remove them (but never a pre-existing folder).
            val createdDirs = mutableListOf<DocumentFile>()
            var currentDir = docDir
            for (dirName in directories) {
                val existing = currentDir.findFile(dirName)
                currentDir = if (existing != null && existing.isDirectory) {
                    existing
                } else {
                    (currentDir.createDirectory(dirName)
                        ?: throw Exception("Failed to create directory: $dirName"))
                        .also { createdDirs.add(it) }
                }
            }

            // Delete existing file
            currentDir.findFile(targetFileName)?.delete()

            // Create new file
            val outputFile = createAudioFileNamed(currentDir, mimeType, targetFileName)
                ?: throw Exception("Failed to create file in SAF directory")

            Log.d(TAG, "Copying to SAF: ${outputFile.uri}")

            // Copy (with progress + ETA — large M4B over SAF is slow)
            val totalBytes = cachedFile.length()
            try {
                context.contentResolver.openOutputStream(outputFile.uri)?.use { outputStream ->
                    cachedFile.inputStream().use { inputStream ->
                        copyStreamWithProgress(inputStream, outputStream, totalBytes, { asin in cancelledConversions }) { pct, eta ->
                            progressCallback?.invoke(asin, "copying", pct.toDouble(), 0, 0, eta.toLong())
                        }
                    }
                } ?: throw Exception("Failed to open output stream")
            } catch (e: Exception) {
                // Cancel or failure mid-copy: remove the partial file and any folders we
                // created for it, so it isn't found + relinked by a later library scan.
                runCatching { outputFile.delete() }
                createdDirs.asReversed().forEach { dir ->
                    runCatching { if (dir.listFiles().isEmpty()) dir.delete() }
                }
                throw e
            }

            finalPath = outputFile.uri.toString()

            // Delete cache file
            cachedFile.delete()

            // Save Smart Audiobook Player cover if enabled
            if (coverArtPath != null) {
                try {
                    val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
                    val smartPlayerCoverEnabled = prefs.getString("smart_player_cover_enabled", "false") == "true"

                    if (smartPlayerCoverEnabled) {
                        Log.d(TAG, "Creating Smart Audiobook Player cover (EmbeddedCover.jpg)")
                        saveSmartPlayerCover(coverArtPath, currentDir)
                    }
                } catch (e: Exception) {
                    Log.w(TAG, "Failed to save Smart Audiobook Player cover: ${e.message}")
                }
            }
        }

        Log.d(TAG, "Complete! Final path: $finalPath")

        // Clear manual pause marker on completion
        clearManuallyPaused(asin)

        completionCallback?.invoke(asin, title, finalPath)

        finalPath
    }

    /** What a probe of an audio file tells us: its own chapters, its bitrate and its length. */
    private data class SourceInfo(
        val chapters: List<PlanChapter>,
        val bitrateK: Int,
        /** The source's own bitrate in bits/s, or null when the probe couldn't tell. */
        val bitrateBps: Long? = null,
        /** Whether the file has an audio stream at all. */
        val hasAudio: Boolean = false,
        /** The audio's length in ms, or null when the probe couldn't tell. */
        val durationMs: Long? = null,
    )

    /**
     * Probe the decrypted file (or a part to be joined) for embedded chapters and audio
     * bitrate. Both are best-effort: chapters are only a fallback for providers that
     * supply none, and an unreadable bitrate just means encoding at the spoken-word default.
     */
    private fun probeSource(path: String): SourceInfo {
        return try {
            val session = com.arthenica.ffmpegkit.FFprobeKit.executeWithArguments(
                arrayOf(
                    "-v", "quiet", "-print_format", "json",
                    "-show_chapters", "-show_streams", "-show_format", "-i", path
                )
            )
            val json = JSONObject(session.output ?: "{}")

            val chapterArray = json.optJSONArray("chapters") ?: org.json.JSONArray()
            val chapters = ArrayList<PlanChapter>(chapterArray.length())
            for (i in 0 until chapterArray.length()) {
                val c = chapterArray.optJSONObject(i) ?: continue
                // Rounded as the server rounds them, so both split a book identically.
                val start = ChapterSplit.secondsToMs(c.optString("start_time").toDoubleOrNull() ?: continue)
                val end = ChapterSplit.secondsToMs(c.optString("end_time").toDoubleOrNull() ?: continue)
                if (end <= start) continue
                val chapterTitle = c.optJSONObject("tags")?.optString("title").orEmpty()
                chapters.add(PlanChapter(chapterTitle, start, end))
            }

            // Prefer the audio stream's bitrate; some containers only report it per-file.
            val streams = json.optJSONArray("streams") ?: org.json.JSONArray()
            var bitrate: Long? = null
            var hasAudio = false
            for (i in 0 until streams.length()) {
                val stream = streams.optJSONObject(i) ?: continue
                if (stream.optString("codec_type") == "audio") {
                    hasAudio = true
                    bitrate = stream.optString("bit_rate").toLongOrNull()
                    break
                }
            }
            if (bitrate == null) {
                bitrate = json.optJSONObject("format")?.optString("bit_rate")?.toLongOrNull()
            }
            // Audiobooks are typically 64 kbps mono; keep the source rate but never encode
            // absurdly high (pointless re-encode bloat) or low (audible damage).
            val bitrateK = ((bitrate ?: 0L) / 1000L).toInt().coerceIn(48, 128)
            val durationMs = json.optJSONObject("format")?.optString("duration")?.toDoubleOrNull()
                ?.takeIf { it > 0 }?.let(ChapterSplit::secondsToMs)

            SourceInfo(chapters, bitrateK, bitrate, hasAudio, durationMs)
        } catch (e: Exception) {
            Log.w(TAG, "Probe failed for $path: ${e.message}")
            SourceInfo(emptyList(), 64)
        }
    }

    /** Strip characters that are illegal (or merely painful) in file names. */
    private fun sanitizeFileName(name: String): String {
        val cleaned = name.replace(Regex("[/\\\\:*?\"<>|\\x00-\\x1f]"), " ")
            .replace(Regex("\\s+"), " ")
            .trim()
            .trimEnd('.')
        return if (cleaned.isEmpty()) "Chapter" else cleaned.take(80)
    }

    /** Delete a file we wrote, whether it landed in SAF or on the plain filesystem. */
    private fun deleteWrittenFile(path: String) {
        if (path.startsWith("content://")) {
            DocumentFile.fromSingleUri(context, Uri.parse(path))?.delete()
        } else {
            File(path).delete()
        }
    }

    /**
     * Encode one chapter of [source] to [output] as MP3.
     *
     * Registers the FFmpeg session so a cancel from the notification stops this chapter
     * rather than every parallel conversion.
     */
    private fun encodeChapter(
        asin: String,
        source: File,
        output: File,
        chapter: PlanChapter,
        coverArtPath: String?,
        bitrateK: Int,
        chapterTitle: String,
        album: String,
        artist: String?,
        number: Int,
        total: Int,
        identity: List<String>,
    ) {
        output.delete()
        val startSec = chapter.startMs / 1000.0
        val durationSec = (chapter.endMs - chapter.startMs) / 1000.0

        // executeWithArguments (not a joined command string): chapter titles and folder
        // names contain spaces and quotes, and an argument array needs no escaping.
        val args = buildList {
            add("-nostdin")
            add("-y")
            add("-ss")
            add(String.format(java.util.Locale.US, "%.3f", startSec))
            add("-i")
            add(source.absolutePath)
            if (coverArtPath != null) {
                add("-i")
                add(coverArtPath)
            }
            add("-t")
            add(String.format(java.util.Locale.US, "%.3f", durationSec))
            // FFmpeg would copy the book's markers that touch this cut (this chapter and
            // the edges of its neighbours), so players listed every chapter twice.
            add("-map_chapters")
            add("-1")
            add("-map")
            add("0:a:0")
            if (coverArtPath != null) {
                add("-map")
                add("1:v:0")
                add("-c:v")
                add("mjpeg")
                add("-disposition:v:0")
                add("attached_pic")
            }
            add("-c:a")
            add("libmp3lame")
            add("-b:a")
            add("${bitrateK}k")
            add("-id3v2_version")
            add("3")
            add("-metadata")
            add("title=$chapterTitle")
            add("-metadata")
            add("album=$album")
            if (artist != null) {
                add("-metadata")
                add("artist=$artist")
                add("-metadata")
                add("album_artist=$artist")
            }
            add("-metadata")
            add("track=$number/$total")
            add("-metadata")
            add("genre=Audiobook")
            addAll(identity)
            add(output.absolutePath)
        }.toTypedArray()

        val latch = java.util.concurrent.CountDownLatch(1)
        val session = com.arthenica.ffmpegkit.FFmpegKit.executeWithArgumentsAsync(
            args,
            { _ -> latch.countDown() },
            { _ -> },
            { _ -> }
        )
        activeFfmpegSessions[asin] = session.sessionId
        try {
            latch.await()
        } finally {
            activeFfmpegSessions.remove(asin)
        }

        if (asin in cancelledConversions) {
            output.delete()
            throw kotlinx.coroutines.CancellationException("Encode cancelled by user")
        }

        if (!com.arthenica.ffmpegkit.ReturnCode.isSuccess(session.returnCode)) {
            val logs = session.allLogsAsString
            Log.e(TAG, "Chapter $number/$total encode failed for $asin: $logs")
            output.delete()
            throw FfmpegException(ffmpegFailureMessage(logs))
        }
    }

    /**
     * Split the decrypted book into one MP3 per chapter and save them in the book folder.
     *
     * Chapter markers come from the provider's plan (Audible's license `chapter_info`);
     * if the provider supplied none, the file's own markers are probed. A book with
     * neither is saved as a single file rather than as one giant "chapter".
     *
     * Returns the first file written, which becomes the task's output path.
     */
    private suspend fun encodeChaptersToMp3(
        asin: String,
        title: String,
        decryptedCachePath: String,
        outputDirectory: String,
        coverArtPath: String?,
        taskId: String?,
    ): String = withContext(Dispatchers.IO) {
        val source = File(decryptedCachePath)
        val probe = probeSource(decryptedCachePath)
        val fromPlan = planChapters[asin]?.takeIf { it.isNotEmpty() }
        val chapterSource = if (fromPlan != null) "provider plan" else "embedded markers"
        // Chapters under 3 s merged into the next, the last one running to the end of the
        // audio: the same list the server splits by (pipeline/chapters.rs).
        val chapters = ChapterSplit.forSplit(fromPlan ?: probe.chapters, probe.durationMs)

        if (chapters.isEmpty()) {
            Log.w(TAG, "No chapter markers for $asin — saving as a single file instead")
            taskId?.let { updateTaskStatusInDb(it, "copying") }
            progressCallback?.invoke(asin, "copying", 0.0, 0, 0, 0L)
            return@withContext copyToFinalDestination(
                asin, title, decryptedCachePath, outputDirectory, coverArtPath
            )
        }

        Log.d(TAG, "Encoding $asin as ${chapters.size} MP3 chapters at ${probe.bitrateK} kbps (chapters from $chapterSource)")
        taskId?.let { updateTaskStatusInDb(it, "encoding") }
        progressCallback?.invoke(asin, "encoding", 0.0, 0, 0, 0L)

        val target = resolveBookTarget(asin, outputDirectory)
        val metadata = fetchBookMetadata(asin)
        val identityArgs = BookIdentity.ffmpegArgs(metadata)
        val album = metadata?.get("title")?.toString() ?: title
        val artist = metadata?.get("authors")?.toString()
        val workDir = File(context.cacheDir, "audiobooks").apply { mkdirs() }
        val written = mutableListOf<String>()

        try {
            chapters.forEachIndexed { index, chapter ->
                if (asin in cancelledConversions) {
                    throw kotlinx.coroutines.CancellationException("Encode cancelled by user")
                }

                val number = index + 1
                val chapterTitle = chapter.title.ifBlank { "Chapter $number" }
                // Encode to a space-free cache name; the display name is applied on copy.
                val cacheFile = File(workDir, "$asin-chapter-$number.mp3")

                encodeChapter(
                    asin, source, cacheFile, chapter, coverArtPath, probe.bitrateK,
                    chapterTitle, album, artist, number, chapters.size, identityArgs
                )

                val fileName = String.format(
                    java.util.Locale.US, "%02d - %s.mp3", number, sanitizeFileName(chapterTitle)
                )
                written.add(
                    copySingleFileToDirectory(
                        cacheFile, "mp3", fileName, target.safDir, target.regularPath, asin
                    )
                )
                cacheFile.delete()

                progressCallback?.invoke(
                    asin, "encoding", number * 100.0 / chapters.size, 0, 0, 0L
                )
            }
        } catch (e: Exception) {
            // Remove the half-written set: a partial book must not be left behind for the
            // existing-download scanner to link as if it were complete.
            written.forEach { path -> runCatching { deleteWrittenFile(path) } }
            throw e
        }

        source.delete()

        // Smart Audiobook Player cover, same as the single-file path.
        if (coverArtPath != null && target.safDir != null) {
            try {
                val settings = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
                if (settings.getString("smart_player_cover_enabled", "false") == "true") {
                    saveSmartPlayerCover(coverArtPath, target.safDir)
                }
            } catch (e: Exception) {
                Log.w(TAG, "Failed to save Smart Audiobook Player cover: ${e.message}")
            }
        }

        Log.d(TAG, "Wrote ${written.size} MP3 chapters for $asin")
        clearManuallyPaused(asin)
        completionCallback?.invoke(asin, title, written.first())
        written.first()
    }

    /**
     * Save cover art as EmbeddedCover.jpg (500x500) for Smart Audiobook Player
     */
    private fun saveSmartPlayerCover(coverArtPath: String, targetDir: DocumentFile) {
        try {
            // Load cover image
            val coverFile = File(coverArtPath)
            val originalBitmap = android.graphics.BitmapFactory.decodeFile(coverArtPath)
                ?: throw Exception("Failed to decode cover image")

            // Resize to 500x500
            val resizedBitmap = android.graphics.Bitmap.createScaledBitmap(
                originalBitmap,
                500,
                500,
                true
            )

            // Delete existing EmbeddedCover.jpg if present
            targetDir.findFile("EmbeddedCover.jpg")?.delete()

            // Create new file
            val embeddedCover = targetDir.createFile("image/jpeg", "EmbeddedCover.jpg")
                ?: throw Exception("Failed to create EmbeddedCover.jpg")

            // Write JPEG
            context.contentResolver.openOutputStream(embeddedCover.uri)?.use { outputStream ->
                resizedBitmap.compress(android.graphics.Bitmap.CompressFormat.JPEG, 90, outputStream)
            } ?: throw Exception("Failed to open output stream for EmbeddedCover.jpg")

            // Cleanup
            originalBitmap.recycle()
            resizedBitmap.recycle()

            Log.d(TAG, "Saved EmbeddedCover.jpg (500x500) to ${embeddedCover.uri}")
        } catch (e: Exception) {
            Log.w(TAG, "Error saving Smart Player cover: ${e.message}")
        }
    }

    /**
     * Setup network monitoring for WiFi-only mode
     */
    private fun setupNetworkMonitoring() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            val networkRequest = NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .build()

            networkCallback = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    Log.d(TAG, "WiFi available")
                    isWifiAvailable = true

                    if (isWifiOnlyMode()) {
                        // Resume paused downloads
                        scope.launch {
                            resumeAllPausedDownloads()
                        }
                    }
                }

                override fun onLost(network: Network) {
                    Log.d(TAG, "WiFi lost")
                    isWifiAvailable = false

                    if (isWifiOnlyMode()) {
                        // Pause all active downloads
                        scope.launch {
                            pauseAllActiveDownloads()
                        }
                    }
                }
            }

            connectivityManager.registerNetworkCallback(networkRequest, networkCallback!!)

            // Check initial WiFi state
            val network = connectivityManager.activeNetwork
            val capabilities = connectivityManager.getNetworkCapabilities(network)
            isWifiAvailable = capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        }
    }

    /**
     * Pause all active downloads
     */
    private suspend fun pauseAllActiveDownloads() = withContext(Dispatchers.IO) {
        try {
            val listParams = JSONObject().apply {
                put("db_path", dbPath)
                put("filter", "downloading")
            }

            val listResult = ExpoRustBridgeModule.nativeListDownloadTasks(listParams.toString())
            val parsed = parseJsonResponse(listResult)

            if (parsed["success"] == true) {
                val data = parsed["data"] as? Map<*, *>
                @Suppress("UNCHECKED_CAST")
                val tasks = data?.get("tasks") as? List<Map<*, *>> ?: emptyList()

                tasks.forEach { task ->
                    val taskId = task["task_id"] as? String ?: return@forEach

                    val pauseParams = JSONObject().apply {
                        put("db_path", dbPath)
                        put("task_id", taskId)
                    }

                    ExpoRustBridgeModule.nativePauseDownload(pauseParams.toString())
                    Log.d(TAG, "Paused download: $taskId (WiFi lost)")
                }
            }
        } catch (e: Exception) {
            Log.e(TAG, "Error pausing downloads", e)
        }
    }

    /**
     * Pause downloads before the OS removes foreground execution time.
     */
    suspend fun pauseActiveDownloadsForServiceTimeout() {
        pauseAllActiveDownloads()
    }

    /**
     * Resume all paused downloads (except manually paused ones)
     */
    private suspend fun resumeAllPausedDownloads() = withContext(Dispatchers.IO) {
        try {
            val listParams = JSONObject().apply {
                put("db_path", dbPath)
                put("filter", "paused")
            }

            val listResult = ExpoRustBridgeModule.nativeListDownloadTasks(listParams.toString())
            val parsed = parseJsonResponse(listResult)

            if (parsed["success"] == true) {
                val data = parsed["data"] as? Map<*, *>
                @Suppress("UNCHECKED_CAST")
                val tasks = data?.get("tasks") as? List<Map<*, *>> ?: emptyList()

                // Get list of manually paused downloads
                val manuallyPaused = getManuallyPausedAsins()

                tasks.forEach { task ->
                    val asin = task["asin"] as? String ?: return@forEach
                    val taskId = task["task_id"] as? String ?: return@forEach

                    // Skip manually paused downloads
                    if (manuallyPaused.contains(asin)) {
                        Log.d(TAG, "Skipping auto-resume for manually paused download: $asin")
                        return@forEach
                    }

                    val resumeParams = JSONObject().apply {
                        put("db_path", dbPath)
                        put("task_id", taskId)
                    }

                    ExpoRustBridgeModule.nativeResumeDownload(resumeParams.toString())
                    Log.d(TAG, "Resumed download: $taskId (WiFi available)")
                }
            }
        } catch (e: Exception) {
            Log.e(TAG, "Error resuming downloads", e)
        }
    }

    /**
     * Mark an ASIN as manually paused
     */
    private fun markAsManuallyPaused(asin: String) {
        val manuallyPaused = getManuallyPausedAsins().toMutableSet()
        manuallyPaused.add(asin)
        prefs.edit().putStringSet(PREF_MANUALLY_PAUSED, manuallyPaused).apply()
        Log.d(TAG, "Marked $asin as manually paused")
    }

    /**
     * Remove manual pause marker (when user manually resumes or download completes)
     */
    private fun clearManuallyPaused(asin: String) {
        val manuallyPaused = getManuallyPausedAsins().toMutableSet()
        if (manuallyPaused.remove(asin)) {
            prefs.edit().putStringSet(PREF_MANUALLY_PAUSED, manuallyPaused).apply()
            Log.d(TAG, "Cleared manual pause marker for $asin")
        }
    }

    /**
     * Get set of manually paused ASINs
     */
    private fun getManuallyPausedAsins(): Set<String> {
        return prefs.getStringSet(PREF_MANUALLY_PAUSED, emptySet()) ?: emptySet()
    }

    /**
     * Resume pending tasks on app restart
     */
    private fun resumePendingTasks() {
        scope.launch {
            try {
                // List all incomplete downloads
                val listParams = JSONObject().apply {
                    put("db_path", dbPath)
                }

                val listResult = ExpoRustBridgeModule.nativeListDownloadTasks(listParams.toString())
                val parsed = parseJsonResponse(listResult)

                if (parsed["success"] == true) {
                    val data = parsed["data"] as? Map<*, *>
                    @Suppress("UNCHECKED_CAST")
                    val tasks = data?.get("tasks") as? List<Map<*, *>> ?: emptyList()

                    tasks.forEach { task ->
                        val status = task["status"] as? String
                        val asin = task["asin"] as? String ?: return@forEach
                        val taskId = task["task_id"] as? String ?: return@forEach

                        // Resume monitoring for incomplete downloads
                        if (status in listOf("queued", "downloading", "paused")) {
                            Log.d(TAG, "Resuming monitoring for $asin (status: $status)")
                            // Start monitoring (will need task details - simplified for now)
                            // TODO: Store task metadata in database or SharedPreferences
                        }
                    }
                }

            } catch (e: Exception) {
                Log.e(TAG, "Error resuming pending tasks", e)
            }
        }
    }

    /**
     * Set progress callback
     * Parameters: (asin, stage, percentage, bytesDownloaded, totalBytes, etaSeconds)
     * Stage can be: "downloading", "decrypting", "copying"
     * etaSeconds is 0 when unknown (only "decrypting" currently reports it)
     */
    fun setProgressCallback(callback: (String, String, Double, Long, Long, Long) -> Unit) {
        this.progressCallback = callback
    }

    /**
     * Set completion callback
     */
    fun setCompletionCallback(callback: (String, String, String) -> Unit) {
        this.completionCallback = callback
    }

    /**
     * Set error callback
     */
    fun setErrorCallback(callback: (String, String, String) -> Unit) {
        this.errorCallback = callback
    }

    /**
     * Set how the caller drops books it holds back (sequential mode): quietly, every held
     * book the filter accepts, returning how many. Used when the disk is full (all of them,
     * before the failing book's error callback) and when a licence cooldown starts (that
     * customer's automatic ones).
     */
    fun setDropHeldCallback(callback: ((HeldBook) -> Boolean) -> Int) {
        this.dropHeldCallback = callback
    }

    /**
     * Manually pause a download (will not auto-resume on WiFi)
     */
    suspend fun manuallyPauseDownload(asin: String, taskId: String): Boolean = withContext(Dispatchers.IO) {
        try {
            val pauseParams = JSONObject().apply {
                put("db_path", dbPath)
                put("task_id", taskId)
            }

            val result = ExpoRustBridgeModule.nativePauseDownload(pauseParams.toString())
            val parsed = parseJsonResponse(result)

            if (parsed["success"] == true) {
                markAsManuallyPaused(asin)
                Log.d(TAG, "Manually paused download: $asin")
                true
            } else {
                Log.e(TAG, "Failed to pause: ${parsed["error"]}")
                false
            }
        } catch (e: Exception) {
            Log.e(TAG, "Error pausing download", e)
            false
        }
    }

    /**
     * Manually resume a download (clears manual pause marker)
     */
    suspend fun manuallyResumeDownload(asin: String, taskId: String): Boolean = withContext(Dispatchers.IO) {
        try {
            val resumeParams = JSONObject().apply {
                put("db_path", dbPath)
                put("task_id", taskId)
            }

            val result = ExpoRustBridgeModule.nativeResumeDownload(resumeParams.toString())
            val parsed = parseJsonResponse(result)

            if (parsed["success"] == true) {
                clearManuallyPaused(asin)
                Log.d(TAG, "Manually resumed download: $asin")
                true
            } else {
                Log.e(TAG, "Failed to resume: ${parsed["error"]}")
                false
            }
        } catch (e: Exception) {
            Log.e(TAG, "Error resuming download", e)
            false
        }
    }

    /**
     * Stop all monitoring and conversion for an ASIN
     */
    fun stopMonitoring(asin: String) {
        monitoringJobs[asin]?.cancel()
        monitoringJobs.remove(asin)
        Log.d(TAG, "Stopped monitoring for $asin")
    }

    /**
     * Abort an in-flight conversion (decrypt / validate / copy) for a book. Marks it
     * cancelled (checked by the copy loop and between validation samples) and cancels
     * its running FFmpeg session so a long decrypt stops promptly. Safe to call when no
     * conversion is running.
     */
    fun abortConversion(asin: String) {
        cancelledConversions.add(asin)
        activeFfmpegSessions[asin]?.let {
            com.arthenica.ffmpegkit.FFmpegKit.cancel(it)
            Log.d(TAG, "Cancelled FFmpeg session $it for $asin")
        }
    }

    /**
     * Abort every in-flight conversion and stop every monitoring loop. Used by the master
     * "stop all" control. The Rust download tasks are cancelled separately (by the caller) so
     * this only tears down the Kotlin-side work.
     */
    fun cancelAll() {
        val asins = monitoringJobs.keys.toList()
        Log.d(TAG, "cancelAll: aborting ${asins.size} monitored downloads/conversions")
        asins.forEach { abortConversion(it) }
        monitoringJobs.values.forEach { runCatching { it.cancel() } }
        monitoringJobs.clear()
    }

    /**
     * Shutdown orchestrator
     */
    fun shutdown() {
        // Cancel network monitoring
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            networkCallback?.let {
                connectivityManager.unregisterNetworkCallback(it)
            }
        }

        // Cancel all monitoring jobs
        monitoringJobs.values.forEach { it.cancel() }
        monitoringJobs.clear()

        // Cleanup
        scope.cancel()
    }

    // ========================================================================
    // Helper Methods
    // ========================================================================

    /**
     * Build file path for book using naming pattern from settings.
     * Defaults to author_series_book pattern.
     */
    private fun buildFilePathForBook(asin: String): String {
        return try {
            // Get naming pattern from SharedPreferences (default to author_series_book)
            val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
            val namingPattern = prefs.getString("naming_pattern", "author_series_book") ?: "author_series_book"
            val podcastNamingPattern = prefs.getString("podcast_naming_pattern", "podcast_episode_folder")
                ?: "podcast_episode_folder"

            val params = JSONObject().apply {
                put("db_path", dbPath)
                put("asin", asin)
                put("naming_pattern", namingPattern)
                put("podcast_naming_pattern", podcastNamingPattern)
            }

            val result = ExpoRustBridgeModule.nativeBuildFilePath(params.toString())
            val parsed = parseJsonResponse(result)

            if (parsed["success"] == true) {
                val data = parsed["data"] as? Map<*, *>
                data?.get("file_path") as? String ?: "$asin.m4b"
            } else {
                Log.w(TAG, "Failed to build file path for $asin: ${parsed["error"]}, using fallback")
                "$asin.m4b"
            }
        } catch (e: Exception) {
            Log.e(TAG, "Error building file path for $asin", e)
            "$asin.m4b"  // Fallback to ASIN
        }
    }

    /**
     * Escape metadata value for FFmpeg command line.
     * Wraps in double quotes and escapes special characters.
     */
    private fun escapeMetadata(value: String): String {
        val escaped = value
            .replace("\\", "\\\\")  // Escape backslashes
            .replace("\"", "\\\"")  // Escape double quotes
        return "\"$escaped\""  // Wrap in double quotes
    }

    /**
     * Download [asin]'s cover to a temp file in the cache, or null. Checked as the pipeline
     * checks it (upstream 9f255a3b, `pipeline/sidecars.rs`): a 2xx answer, at most
     * [CoverImage.MAX_BYTES], and a JPEG, PNG or WebP by its magic bytes. Anything else (an
     * empty body, an HTML error page) would fail the whole decrypt as FFmpeg's cover input,
     * so the book is saved without a cover instead. Nothing is left behind on failure.
     */
    private fun fetchCover(asin: String, url: String): String? {
        var conn: java.net.HttpURLConnection? = null
        return try {
            // Timeouts: a hung cover fetch must not stall the whole pipeline.
            conn = (java.net.URL(url).openConnection() as java.net.HttpURLConnection).apply {
                connectTimeout = 10_000
                readTimeout = 15_000
            }
            val status = conn.responseCode
            if (status !in 200..299) {
                Log.w(TAG, "Cover for $asin: HTTP $status; saving without one")
                return null
            }
            val bytes = conn.inputStream.use { input ->
                val buffer = java.io.ByteArrayOutputStream()
                val chunk = ByteArray(64 * 1024)
                while (true) {
                    val n = input.read(chunk)
                    if (n < 0) break
                    if (buffer.size() + n > CoverImage.MAX_BYTES) {
                        Log.w(TAG, "Cover for $asin is larger than ${CoverImage.MAX_BYTES / (1024 * 1024)} MB; saving without one")
                        return null
                    }
                    buffer.write(chunk, 0, n)
                }
                buffer.toByteArray()
            }
            val extension = CoverImage.sniff(bytes) ?: run {
                Log.w(TAG, "Cover for $asin is not a JPEG, PNG or WebP image (${bytes.size} bytes); saving without one")
                return null
            }
            // Written only once it passed, so a failed fetch leaves no temp file.
            val file = File.createTempFile("cover_", ".$extension", context.cacheDir)
            try {
                file.writeBytes(bytes)
            } catch (e: Exception) {
                file.delete()
                throw e
            }
            Log.d(TAG, "Downloaded cover art for $asin (${bytes.size} bytes, $extension)")
            file.absolutePath
        } catch (e: Exception) {
            Log.w(TAG, "Failed to download cover art for $asin: ${e.message}")
            null
        } finally {
            conn?.disconnect()
        }
    }

    /** A format-level tag of the source file (case-insensitive key), or null. Never throws. */
    private fun sourceTag(path: String, key: String): String? = try {
        val tags = com.arthenica.ffmpegkit.FFprobeKit.getMediaInformation(path).mediaInformation?.tags
        tags?.keys()?.asSequence()
            ?.firstOrNull { it.equals(key, ignoreCase = true) }
            ?.let { tags.optString(it) }
            ?.takeIf { it.isNotBlank() }
    } catch (e: Exception) {
        null
    }

    /**
     * Fetch book metadata from database by ASIN
     */
    private fun fetchBookMetadata(asin: String): Map<String, Any?>? {
        return try {
            val params = JSONObject().apply {
                put("db_path", dbPath)
                put("asin", asin)
            }

            val result = ExpoRustBridgeModule.nativeGetBookByAsin(params.toString())
            val parsed = parseJsonResponse(result)

            if (parsed["success"] == true) {
                val book = parsed["data"] as? Map<*, *>

                if (book != null) {
                    // Helper to convert JSONArray to comma-separated string
                    fun jsonArrayToString(value: Any?): String? {
                        return when (value) {
                            is org.json.JSONArray -> {
                                (0 until value.length())
                                    .mapNotNull { value.optString(it, null) }
                                    .filter { it.isNotEmpty() }
                                    .joinToString(", ")
                                    .takeIf { it.isNotEmpty() }
                            }
                            is List<*> -> value.mapNotNull { it?.toString() }.joinToString(", ").takeIf { it.isNotEmpty() }
                            is String -> value.takeIf { it.isNotEmpty() }
                            else -> null
                        }
                    }

                    // Return metadata map with proper field names
                    mapOf(
                        "title" to book["title"],
                        "subtitle" to book["subtitle"],
                        "description" to book["description"],
                        "authors" to jsonArrayToString(book["authors"]),
                        "narrators" to jsonArrayToString(book["narrators"]),
                        "publisher" to book["publisher"],
                        // The store's own line (`Books.copyright`); never made up.
                        "copyright" to book["copyright"],
                        "series_name" to book["series_name"],
                        "series_sequence" to book["series_sequence"],
                        "source" to book["source"],
                        "isbn" to book["isbn"],
                        "date_published" to book["release_date"],
                        "language" to book["language"],
                        "picture_large" to book["cover_url"],
                        "audible_asin" to asin
                    )
                } else {
                    Log.w(TAG, "No book metadata found for ASIN: $asin")
                    null
                }
            } else {
                Log.w(TAG, "Book not found in database: $asin (${parsed["error"]})")
                null
            }
        } catch (e: Exception) {
            Log.e(TAG, "Error fetching metadata for $asin", e)
            null
        }
    }


    /**
     * Retry conversion for a failed download that has cached .aax file and stored keys
     */
    suspend fun retryConversion(asin: String): Boolean = withContext(Dispatchers.IO) {
        try {
            // Find the task for this ASIN by parsing the raw JSON response
            val listParams = JSONObject().apply {
                put("db_path", dbPath)
            }
            val listResult = ExpoRustBridgeModule.nativeListDownloadTasks(listParams.toString())
            val json = JSONObject(listResult)

            if (!json.getBoolean("success")) {
                Log.e(TAG, "Failed to list tasks for retry: ${json.optString("error")}")
                return@withContext false
            }

            val dataObj = json.getJSONObject("data")
            val tasksArray = dataObj.getJSONArray("tasks")

            // Find the failed task for this ASIN
            var taskObj: JSONObject? = null
            for (i in 0 until tasksArray.length()) {
                val t = tasksArray.getJSONObject(i)
                if (t.getString("asin") == asin && t.getString("status") == "failed") {
                    taskObj = t
                    break
                }
            }

            if (taskObj == null) {
                Log.e(TAG, "No failed task found for ASIN: $asin")
                return@withContext false
            }

            val taskId = taskObj.getString("task_id")
            val title = taskObj.optString("title", asin)
            val aaxcKey = taskObj.optString("aaxc_key", null)
            val aaxcIv = taskObj.optString("aaxc_iv", null)
            val outputDirectory = taskObj.optString("output_directory", null)

            if (aaxcKey == null || aaxcIv == null || outputDirectory == null) {
                Log.e(TAG, "Missing conversion keys for retry: key=$aaxcKey, iv=$aaxcIv, dir=$outputDirectory")
                return@withContext false
            }

            // Check if the encrypted file still exists. The extension varies — AAXC
            // downloads are ".aaxc", legacy AAX is ".aax", a Widevine delivery is ".mp4" —
            // so accept whichever is present (the previous hard-coded ".aax" meant AAXC
            // retries always failed).
            val cacheDir = context.cacheDir
            val audiobooksDir = File(cacheDir, "audiobooks")
            val decryptedCachePath = File(audiobooksDir, "$asin.m4b").absolutePath
            val encryptedFile = listOf("aaxc", "aax", "aa", "mp4")
                .map { File(audiobooksDir, "$asin.$it") }
                .firstOrNull { it.exists() }

            if (encryptedFile == null) {
                // No cached source left (validation failure deletes it): a retry can never
                // succeed. Mark cancelled instead of failed so the library shows the
                // download button again — failed + stored keys would keep showing a retry
                // button that loops forever.
                Log.e(TAG, "Encrypted file not found for retry: $asin (aaxc/aax) - resetting for re-download")
                updateTaskStatusInDb(taskId, "cancelled")
                return@withContext false
            }
            val encryptedPath = encryptedFile.absolutePath

            // Only a whole download may be decrypted. A task that failed mid-download keeps
            // its partial for a resume, and decrypting that would save a cut-off book.
            // Unknown size (0) counts as incomplete: nothing shows the file is whole.
            val totalBytes = taskObj.optLong("total_bytes", 0L)
            val bytesDownloaded = taskObj.optLong("bytes_downloaded", 0L)
            if (totalBytes <= 0L || bytesDownloaded != totalBytes || encryptedFile.length() < totalBytes) {
                // A conversion retry can't fix this, so reset the task as for a missing file
                // above: the library offers a fresh download instead of a retry that loops.
                Log.e(
                    TAG,
                    "Not converting $asin: download incomplete " +
                        "($bytesDownloaded of $totalBytes bytes recorded, ${encryptedFile.length()} on disk) " +
                        "- resetting for re-download"
                )
                updateTaskStatusInDb(taskId, "cancelled")
                return@withContext false
            }

            // Delete any corrupt decrypted file from previous attempt
            File(decryptedCachePath).delete()

            Log.d(TAG, "Retrying conversion for $asin (taskId=$taskId)")

            // A Widevine book is licensed and decrypted again (the key never left the
            // device's CDM); any other is decrypted with the keys it was stored with.
            val widevineBook = widevineBookOf(aaxcKey)
            if (widevineBook != null) {
                triggerWidevineConversion(
                    asin, title, encryptedPath, decryptedCachePath, outputDirectory, widevineBook, taskId
                )
            } else {
                triggerConversion(
                    asin, title, encryptedPath, decryptedCachePath,
                    outputDirectory, aaxcKey, aaxcIv, taskId
                )
            }

            true
        } catch (e: Exception) {
            Log.e(TAG, "Error retrying conversion for $asin", e)
            false
        }
    }

    /**
     * Update task status in the database via JNI
     */
    private fun updateTaskStatusInDb(taskId: String, status: String, outputPath: String? = null) {
        try {
            val params = JSONObject().apply {
                put("db_path", dbPath)
                put("task_id", taskId)
                put("status", status)
                outputPath?.let { put("output_path", it) }
            }
            ExpoRustBridgeModule.nativeUpdateDownloadTaskStatus(params.toString())
            Log.d(TAG, "Updated task $taskId status to $status in DB")
        } catch (e: Exception) {
            Log.e(TAG, "Failed to update task status in DB: ${e.message}")
        }
    }

    /**
     * Update task status with error message in the database via JNI
     */
    private fun updateTaskStatusWithError(taskId: String, status: String, error: String) {
        try {
            val params = JSONObject().apply {
                put("db_path", dbPath)
                put("task_id", taskId)
                put("status", status)
                put("error", error)
            }
            ExpoRustBridgeModule.nativeUpdateDownloadTaskStatus(params.toString())
            Log.d(TAG, "Updated task $taskId status to $status with error in DB")
        } catch (e: Exception) {
            Log.e(TAG, "Failed to update task status with error in DB: ${e.message}")
        }
    }

    /**
     * Store conversion keys (and the output folder) on [taskId] for the finalize and retry
     * steps. True when Rust stored them; a refusal or a failed call is logged and false.
     */
    private fun storeConversionKeysInDb(taskId: String, aaxcKey: String, aaxcIv: String, outputDirectory: String): Boolean =
        try {
            val params = JSONObject().apply {
                put("db_path", dbPath)
                put("task_id", taskId)
                put("aaxc_key", aaxcKey)
                put("aaxc_iv", aaxcIv)
                put("output_directory", outputDirectory)
            }
            val envelope = JSONObject(ExpoRustBridgeModule.nativeStoreConversionKeys(params.toString()))
            if (envelope.optBoolean("success")) {
                Log.d(TAG, "Stored conversion keys for task $taskId")
                true
            } else {
                Log.e(TAG, "Failed to store conversion keys for task $taskId: ${envelope.optString("error")}")
                false
            }
        } catch (e: Exception) {
            Log.e(TAG, "Failed to store conversion keys for task $taskId: ${e.message}")
            false
        }

    /**
     * Find the task ID for an ASIN from the database
     */
    private fun findTaskIdForAsin(asin: String): String? {
        return try {
            val listParams = JSONObject().apply {
                put("db_path", dbPath)
            }
            val listResult = ExpoRustBridgeModule.nativeListDownloadTasks(listParams.toString())
            val parsed = parseJsonResponse(listResult)

            if (parsed["success"] == true) {
                val data = parsed["data"] as? Map<*, *>
                @Suppress("UNCHECKED_CAST")
                val tasks = data?.get("tasks") as? List<Map<*, *>> ?: emptyList()
                tasks.find { it["asin"] == asin }?.get("task_id") as? String
            } else {
                null
            }
        } catch (e: Exception) {
            Log.e(TAG, "Error finding task ID for $asin", e)
            null
        }
    }

    private fun parseJsonResponse(jsonString: String): Map<String, Any?> {
        return try {
            val json = JSONObject(jsonString)
            val success = json.getBoolean("success")

            if (success) {
                val dataObj = json.getJSONObject("data")
                val dataMap = mutableMapOf<String, Any?>()

                dataObj.keys().forEach { key ->
                    val value = dataObj.get(key)
                    dataMap[key] = if (value == JSONObject.NULL) null else value
                }

                mapOf("success" to true, "data" to dataMap)
            } else {
                // The classification Rust attaches: `error_code`, and on a licence refusal its
                // `not_entitled` / `throttled` flags (jni_bridge `error_response_coded`).
                mapOf(
                    "success" to false,
                    "error" to json.getString("error"),
                    "error_code" to json.opt("error_code").takeIf { it != JSONObject.NULL },
                    "not_entitled" to json.optBoolean("not_entitled", false),
                    "throttled" to json.optBoolean("throttled", false),
                )
            }
        } catch (e: Exception) {
            mapOf("success" to false, "error" to "Parse error: ${e.message}")
        }
    }
}
