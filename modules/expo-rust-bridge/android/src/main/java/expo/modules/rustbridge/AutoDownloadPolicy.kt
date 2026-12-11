package expo.modules.rustbridge

/**
 * Why Audible refused a licence, as far as the wait before asking again is concerned.
 * Port of Libation's `DownloadFailureKind` (824ff10d, 854cb280).
 */
enum class RefusalKind {
    /** An eligibility refusal: changes only when the account or the catalogue does. */
    LICENSE_DENIED,

    /** No audio to deliver yet: an unreleased preorder looks like this. */
    ASSET_UNAVAILABLE,

    /** Audible declined to say why, which in practice means an outage. */
    SERVICE_INTERRUPTION,
}

/**
 * How long to leave a title alone after Audible refused its licence, so auto-download stops
 * asking for the same licence every run. Port of Libation's `DownloadRetryBackoff` and
 * `DownloadFailureClassifier`.
 *
 * The wait doubles with each refusal in a row, up to a cap, and every kind has a finite cap:
 * Audible never distinguishes "never" from "not now", so nothing here is permanent.
 */
object LicenceBackoff {
    private const val HOUR_MS = 60 * 60 * 1000L
    private const val DAY_MS = 24 * HOUR_MS

    /** (first wait, cap) per kind, as upstream. */
    private val schedule = mapOf(
        RefusalKind.LICENSE_DENIED to (DAY_MS to 30 * DAY_MS),
        RefusalKind.ASSET_UNAVAILABLE to (6 * HOUR_MS to 7 * DAY_MS),
        RefusalKind.SERVICE_INTERRUPTION to (HOUR_MS to 12 * HOUR_MS),
    )

    /** The longest [kind] is ever held back for. */
    fun maxWaitMs(kind: RefusalKind): Long = schedule.getValue(kind).second

    /** How long to wait after the [consecutiveFailures]th refusal in a row (≤ 0 counts as 1). */
    fun waitMs(kind: RefusalKind, consecutiveFailures: Int): Long {
        val (first, max) = schedule.getValue(kind)
        // Doubled a step at a time and stopped at the cap, so an absurd count can't overflow.
        var wait = first
        var doublings = (consecutiveFailures - 1).coerceAtLeast(0)
        while (doublings > 0 && wait < max) {
            wait += wait
            doublings--
        }
        return minOf(wait, max)
    }

    /**
     * The kind of refusal a failed licence request was, or null when it isn't one worth
     * waiting on: a dropped connection, an expired sign-in or a full disk keeps being retried
     * on the next run, because nothing says the next attempt fails the same way.
     *
     * A throttle (`license_throttled`) is null too: it is about the account, not the title,
     * and the account-wide cooldown already holds every title back.
     */
    fun classify(errorCode: String?, error: String?): RefusalKind? {
        val message = error.orEmpty()
        return when {
            errorCode == "license_throttled" -> null
            // Nothing to deliver yet: `acr:null`, a granted licence with no offline URL, or a
            // Widevine-only title (upstream 824ff10d). Rust classifies these itself.
            errorCode == "license_asset_unavailable" -> RefusalKind.ASSET_UNAVAILABLE
            // The same refusal from a core that predates that code: the text is Rust's
            // `LibationError::MissingOfflineUrl`.
            message.contains("doesn't contain an offline URL", ignoreCase = true) ->
                RefusalKind.ASSET_UNAVAILABLE
            errorCode == "license_denied" ->
                // GenericError is Audible declining to say why; a refusal with no stated
                // reason at all is not a settled one either.
                if (message.contains("GenericError", ignoreCase = true) ||
                    message.contains("no reason given", ignoreCase = true)
                ) RefusalKind.SERVICE_INTERRUPTION else RefusalKind.LICENSE_DENIED
            else -> null
        }
    }

    /** One title's refusal record. Times are epoch milliseconds. */
    data class Entry(
        val kind: RefusalKind,
        val consecutiveFailures: Int,
        val failedAtMs: Long,
        val retryAfterMs: Long,
    ) {
        fun encode(): String = "${kind.name}|$consecutiveFailures|$failedAtMs|$retryAfterMs"
    }

    /** Parse [Entry.encode]'s output; null for anything malformed (treated as no record). */
    fun decode(value: String?): Entry? {
        val parts = value?.split('|') ?: return null
        if (parts.size != 4) return null
        val kind = runCatching { RefusalKind.valueOf(parts[0]) }.getOrNull() ?: return null
        val failures = parts[1].toIntOrNull() ?: return null
        val failedAt = parts[2].toLongOrNull() ?: return null
        val retryAfter = parts[3].toLongOrNull() ?: return null
        return Entry(kind, failures, failedAt, retryAfter)
    }

    /**
     * The record after one more refusal. A refusal of a different kind than last time restarts
     * the count: Audible changed its mind about why, so the previous wait no longer applies.
     */
    fun next(previous: Entry?, kind: RefusalKind, nowMs: Long): Entry {
        val failures = if (previous == null || previous.kind != kind) 1 else previous.consecutiveFailures + 1
        return Entry(kind, failures, nowMs, nowMs + waitMs(kind, failures))
    }

    /**
     * [entry] with its retry time no further off than its kind's cap from [nowMs] (and its
     * failure time not in the future); [entry] itself when it is already sane. A record
     * written while the clock ran ahead (and was then set back) would otherwise hold the
     * title back longer than any refusal can. The caller must store a clamped entry: clamped
     * only when read, the limit would move with the clock and never be reached.
     */
    fun clamped(entry: Entry, nowMs: Long): Entry {
        val latest = nowMs + maxWaitMs(entry.kind)
        if (entry.retryAfterMs <= latest && entry.failedAtMs <= nowMs) return entry
        return entry.copy(failedAtMs = minOf(entry.failedAtMs, nowMs), retryAfterMs = minOf(entry.retryAfterMs, latest))
    }

    /** Whether [entry] still holds its title back at [nowMs]. */
    fun isDeferred(entry: Entry?, nowMs: Long): Boolean = entry != null && entry.retryAfterMs > nowMs
}

/**
 * The opt-in daily cap on auto-download licence requests: at most `limit` in any rolling
 * 24 hours (not a calendar day; capacity returns 24 h after each request). Port of the book
 * count mode of Libation's `DailyDownloadLimit` (818510d1). Pure: callers pass the clock.
 */
object DailyDownloadCap {
    const val WINDOW_MS = 24 * 60 * 60 * 1000L

    /**
     * @param limited the cap is on at all
     * @param used requests inside the window
     * @param remaining requests left in the window, or null when the cap is off
     * @param nextCapacityAtMs when the next request frees up; null unless the cap is reached
     */
    data class Allowance(
        val limited: Boolean,
        val used: Int,
        val remaining: Int?,
        val nextCapacityAtMs: Long?,
    ) {
        val allowsAnother: Boolean get() = remaining == null || remaining > 0
    }

    /**
     * Requests still inside the window, oldest first. One stamped a little in the future (the
     * clock was set back) still counts: erring towards fewer requests is the point of the
     * cap. One more than a whole window ahead is dropped: kept, it would hold the cap shut
     * for longer than the window the cap is about.
     */
    fun inWindow(requests: List<Long>, nowMs: Long): List<Long> =
        requests.filter { it > nowMs - WINDOW_MS && it <= nowMs + WINDOW_MS }.sorted()

    fun evaluate(limit: Int, requests: List<Long>, nowMs: Long): Allowance {
        val recent = inWindow(requests, nowMs)
        if (limit <= 0) return Allowance(false, recent.size, null, null)
        val remaining = (limit - recent.size).coerceAtLeast(0)
        // Blocked: the next slot frees up when enough of the oldest requests age out that one
        // more fits, i.e. when request number (used - limit) (0-based) is 24 h old.
        val nextAt = if (remaining > 0) null else recent[recent.size - limit] + WINDOW_MS
        return Allowance(true, recent.size, remaining, nextAt)
    }

    /** The stored requests after one more at [nowMs], aged-out (and bogus) stamps dropped. */
    fun record(requests: List<Long>, nowMs: Long): List<Long> = inWindow(requests, nowMs) + nowMs

    /**
     * How many books one auto-download run may start: at most [perRun], and no more than the
     * cap has left once the [held] books already handed to the download service (which ask
     * for their licences later, and only then count) have had theirs.
     */
    fun runBudget(allowance: Allowance, perRun: Int, held: Int): Int {
        val remaining = allowance.remaining ?: return perRun
        return minOf(perRun, (remaining - held).coerceAtLeast(0))
    }

    /** What to tell the user when the cap holds auto-download back. */
    fun limitMessage(allowance: Allowance, limit: Int, nowMs: Long): String {
        val resume = allowance.nextCapacityAtMs?.let {
            val minutes = ((it - nowMs + 59_999) / 60_000).coerceAtLeast(1)
            val hours = minutes / 60
            if (hours >= 1) " Auto-download resumes in about $hours hour${if (hours == 1L) "" else "s"}."
            else " Auto-download resumes in about $minutes minute${if (minutes == 1L) "" else "s"}."
        }.orEmpty()
        return "Daily download limit reached: $limit book${if (limit == 1) "" else "s"} per 24 hours, " +
            "${allowance.used} requested in the last 24 hours.$resume"
    }

    fun encode(requests: List<Long>): String = requests.joinToString(",")

    fun decode(value: String?): List<Long> =
        value?.split(',')?.mapNotNull { it.trim().toLongOrNull() } ?: emptyList()
}

/**
 * Readers for `app_settings` values that more than one writer has stored. TS writes strings
 * ("true", "25"); a Boolean or an Int is accepted too, since `getString` on either throws
 * and a setting that can't be read must fall back to its default rather than fail the sync
 * or download that asked for it.
 */
object AppSettingValues {
    const val PREFS = "app_settings"
    const val IMPORT_PLUS_TITLES = "import_plus_titles"
    const val DAILY_DOWNLOAD_LIMIT = "daily_download_limit"

    /** `import_plus_titles`: off only when stored as false ("false", false or 0); else on. */
    fun importPlusTitles(stored: Any?): Boolean = when (stored) {
        is Boolean -> stored
        is String -> !stored.trim().equals("false", ignoreCase = true)
        is Number -> stored.toLong() != 0L
        else -> true
    }

    /** `daily_download_limit` as a limit: 0 (off) for missing, blank, junk, a Boolean or ≤ 0. */
    fun dailyDownloadLimit(stored: Any?): Int {
        val value = when (stored) {
            is Number -> stored.toLong()
            is String -> stored.trim().toLongOrNull()
            else -> null
        } ?: return 0
        return value.coerceIn(0L, Int.MAX_VALUE.toLong()).toInt()
    }
}

/**
 * Which books are already on their way, so auto-download doesn't ask for their licences a
 * second time. Pure: callers pass the download tasks and the books the service holds.
 */
object DownloadsInFlight {
    /** One `DownloadTasks` row, as far as this is concerned. */
    data class TaskRow(val asin: String, val status: String, val outputPath: String?)

    /** Every status a task passes through before it ends or its book is saved. */
    val ACTIVE_STATUSES = setOf(
        "queued", "downloading", "paused", "joining", "decrypting", "validating", "copying", "encoding",
    )

    /**
     * Books with a task in an active status, plus every book the download service holds
     * ([serviceBooks]: started, or waiting for a slot in sequential mode before it has any
     * task). A `completed` task without an output path is a finished part of a book still
     * being put together while the service holds the book, and an interrupted one otherwise
     * (see CLAUDE.md, Multi-Provider Architecture): counted only in the first case, or a book
     * whose app died between two parts would never be auto-downloaded again.
     */
    fun asins(tasks: List<TaskRow>, serviceBooks: Set<String>): Set<String> {
        val fromTasks = tasks.filter { task ->
            task.asin.isNotBlank() && (
                task.status in ACTIVE_STATUSES ||
                    (task.status == "completed" && task.outputPath.isNullOrBlank() && task.asin in serviceBooks)
                )
        }.map { it.asin }
        return fromTasks.toSet() + serviceBooks
    }
}

/**
 * What a download request does with a task that already exists for the same book (or the
 * same file). Automatic requests never resume or replace a task: a paused download was
 * paused by the user or by the Wi-Fi rule, and only the user (or Wi-Fi returning) undoes it.
 */
object DuplicateRequest {
    enum class Action {
        /** No task: go ahead and ask for the licence (or plan). */
        PROCEED,
        /** Already watched and on its way (or paused, for an automatic request): leave it. */
        ALREADY_ACTIVE,
        /** Watched but paused, asked for by the user: resume it, no licence needed. */
        RESUME,
        /** Not watched (left from before a restart): watch it as it is. */
        ADOPT,
        /**
         * Not watched and paused, asked for by the user: its URL may have expired, so it is
         * re-pointed at the fresh licence's URL, headers and keys and resumed, keeping the
         * partial download (a fresh task replaces it only if it can't be re-pointed).
         */
        REPLACE,
    }

    /** Before any licence or plan is requested: only the cases that need neither. */
    fun beforeLicence(status: String?, monitored: Boolean, automatic: Boolean): Action = when {
        status == null || !monitored -> Action.PROCEED
        status == "paused" && !automatic -> Action.RESUME
        else -> Action.ALREADY_ACTIVE
    }

    /** With a fresh licence or plan in hand, for a task already writing the same file. */
    fun withFreshSource(status: String, monitored: Boolean, automatic: Boolean): Action = when {
        monitored && status == "paused" && !automatic -> Action.RESUME
        monitored -> Action.ALREADY_ACTIVE
        status == "paused" && !automatic -> Action.REPLACE
        else -> Action.ADOPT
    }

    /** A request the user made clears the title's refusal backoff; an automatic one keeps it. */
    fun clearsRefusalBackoff(automatic: Boolean): Boolean = !automatic

    /** Only an automatic request counts against the daily cap. */
    fun countsAgainstDailyCap(automatic: Boolean): Boolean = automatic
}
