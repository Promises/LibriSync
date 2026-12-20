package expo.modules.rustbridge.workers

/**
 * A library request Audible keeps answering with 401 even though the token refreshes
 * (upstream 4a70c41f / 3e40e0f2: "requires re-registration").
 *
 * Rust classifies that 401 as `internal`, not `auth_expired` (see `FRESH_TOKEN_GRACE_SECS`
 * in api/client.rs): Amazon has just issued a working token, so one 401 says nothing about
 * the sign-in. Several background syncs in a row in which nothing but 401s came back do: the
 * registration itself is refused, and only a new sign-in fixes it. This counts those runs.
 *
 * A run is one scheduled sync, not one attempt at it: WorkManager re-runs a sync that asked
 * for a retry, and those attempts must not count again, or a single bad hour would look like
 * several bad days. Each run gets a token ([runToken]) and is counted once ([record]).
 *
 * Pure, so it is unit-tested without Android.
 */
object SignInRejection {
    /** Consecutive rejected syncs before the user is asked to sign in again. */
    const val RUNS_BEFORE_NOTICE = 3

    private const val AUTH_EXPIRED = "auth_expired"

    private val UNAUTHORIZED_BODY = Regex("\"message\"\\s*:\\s*\"Unauthorized\"", RegexOption.IGNORE_CASE)

    /**
     * Whether a failed page was a 401 that refreshing didn't fix. The envelope's
     * `http_status` says so directly ([httpStatus]); envelopes from before it carried one are
     * recognised by Rust's wording instead: `ApiRequestFailed { 401 }` (`internal`) with
     * Audible's 401 body, or "did not accept this request's credentials" for the same refusal
     * inside a 200. A refused refresh (`auth_expired`) is already handled as an expired
     * sign-in and is not counted here.
     */
    fun isUnauthorized(errorCode: String?, error: String?, httpStatus: Int? = null): Boolean {
        if (errorCode == AUTH_EXPIRED) return false
        if (httpStatus != null) return httpStatus == 401
        if (errorCode != null && errorCode != "internal") return false
        val text = error ?: return false
        return UNAUTHORIZED_BODY.containsMatchIn(text) ||
            text.contains("could not be authenticated", ignoreCase = true) ||
            text.contains("did not accept this request's credentials", ignoreCase = true)
    }

    /**
     * The token naming the run an attempt belongs to. WorkManager numbers a run's attempts
     * from 0 ([attempt]) under one work id ([workId]); a periodic work's next run starts from
     * 0 again. The first attempt starts a new run at [nowMs]; later ones keep the [stored]
     * token, unless it belongs to other work (or there is none), when they start one too.
     */
    fun runToken(workId: String, attempt: Int, stored: String?, nowMs: Long): String =
        if (attempt > 0 && stored != null && stored.startsWith("$workId@")) stored else "$workId@$nowMs"

    /** An account's consecutive rejected runs, and the run that last counted. */
    data class Runs(val count: Int, val lastRun: String?)

    /**
     * The runs after one more attempt in [run]: a rejected run counts once, however many
     * attempts it takes; an accepted one resets the count.
     */
    fun record(previous: Runs, run: String, rejected: Boolean): Runs = when {
        !rejected -> Runs(0, null)
        previous.lastRun == run -> previous
        else -> Runs(previous.count.coerceAtLeast(0) + 1, run)
    }

    /** Whether [count] rejected runs in a row warrant the sign-in notification. */
    fun shouldNotify(count: Int): Boolean = count >= RUNS_BEFORE_NOTICE
}
