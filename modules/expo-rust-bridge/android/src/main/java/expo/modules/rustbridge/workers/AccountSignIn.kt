package expo.modules.rustbridge.workers

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import expo.modules.rustbridge.ExpoRustBridgeModule
import org.json.JSONObject
import java.security.MessageDigest

/**
 * Background workers' view of an Audible account's sign-in: keeping its token fresh, and
 * telling the user when it can no longer be refreshed.
 *
 * Ported from Libation's auto-scan auth handling (upstream 3cdaa09a, 712568b1, 0f4cfac3):
 * a background sync that hits an authentication failure stops instead of retrying, and the
 * owner is told which account needs a fresh sign-in, distinguishing "expired" from "never
 * signed in / credentials missing". Upstream pauses its timer until a manual scan succeeds;
 * here the periodic workers keep running (a refused refresh costs one request), but the
 * notification is posted once per set of stored tokens, so a new sign-in re-arms it.
 */
object AccountSignIn {
    private const val TAG = "AccountSignIn"

    /** Error code of a refused credential, from `LibationError::error_code` in Rust. */
    const val AUTH_EXPIRED = "auth_expired"

    private const val CHANNEL_ID = "account_alerts"
    private const val CHANNEL_NAME = "Account alerts"
    private const val PREFS = "sign_in_required"
    /** Per account: background syncs in a row that got nothing but 401s ([SignInRejection]). */
    private const val REJECTED_RUNS_PREFS = "library_sync_rejected_runs"
    /** In [REJECTED_RUNS_PREFS]: the token of the sync run in progress (no account id has a space). */
    private const val CURRENT_RUN_KEY = " current_run"
    /** In [REJECTED_RUNS_PREFS], after an account's key: the run that last counted. */
    private const val RUN_SUFFIX = "|run"

    /**
     * Why an account needs signing in again. REJECTED: the token refreshes, but Audible has
     * answered every library request with 401 for several syncs in a row
     * ([SignInRejection]): the registration itself is refused.
     */
    enum class Cause { EXPIRED, NEVER_SIGNED_IN, REJECTED }

    /**
     * Every Audible account, in creation order, as account JSON; null when the database
     * couldn't be read. Scoped to Audible: the background workers drive Audible-only paths,
     * so a store's or a LibriSync Server's account must never reach them.
     */
    fun audibleAccounts(dbPath: String): List<String>? {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("provider", "audible")
        }
        return try {
            val envelope = JSONObject(ExpoRustBridgeModule.nativeGetAllAccounts(params.toString()))
            if (!envelope.optBoolean("success")) {
                Log.w(TAG, "Couldn't list the Audible accounts: ${envelope.optString("error")}")
                return null
            }
            // `accounts` is a JSON string holding an array of account JSON strings.
            val list = org.json.JSONArray(envelope.getJSONObject("data").optString("accounts", "[]"))
            (0 until list.length()).mapNotNull { i ->
                when (val item = list.opt(i)) {
                    is JSONObject -> item.toString()
                    is String -> item.takeIf { it.isNotBlank() && it != "null" }
                    else -> null
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "Couldn't list the Audible accounts", e)
            null
        }
    }

    /** Outcome of [ensureValidToken]. */
    sealed class TokenResult {
        /** The stored account, refreshed if it was about to expire. */
        data class Valid(val accountJson: String) : TokenResult()
        /** The store refused the refresh token: only a new sign-in helps. */
        data class AuthExpired(val error: String) : TokenResult()
        /** Anything else (network, database). Worth retrying later. */
        data class Failed(val error: String) : TokenResult()
    }

    /**
     * Refresh the account's access token if it has less than [minSecondsLeft] left, through
     * Rust's single-flight refresh, which persists by patching the stored row's tokens. The
     * caller must not save the account JSON back itself: a whole-row write from a stale copy
     * could undo a rotation another refresher just stored.
     */
    fun ensureValidToken(dbPath: String, accountId: String, minSecondsLeft: Long): TokenResult {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("account_id", accountId)
            put("min_seconds_left", minSecondsLeft)
        }
        val envelope = try {
            JSONObject(ExpoRustBridgeModule.nativeEnsureValidToken(params.toString()))
        } catch (e: Exception) {
            return TokenResult.Failed(e.message ?: "token check threw ${e.javaClass.simpleName}")
        }
        if (!envelope.optBoolean("success")) {
            val error = envelope.optString("error", "Token refresh failed")
            return if (envelope.optString("error_code") == AUTH_EXPIRED) {
                TokenResult.AuthExpired(error)
            } else {
                TokenResult.Failed(error)
            }
        }
        val account = envelope.optJSONObject("data")?.optString("account")
        if (account.isNullOrEmpty() || account == "null") {
            return TokenResult.Failed("Token check returned no account")
        }
        return TokenResult.Valid(account)
    }

    /**
     * True when the account has nothing to refresh from: no identity, or no refresh token
     * (upstream `AccountCredentialStatus.LooksLikeMissingCredentials`). Such an account was
     * never fully signed in, or predates stored refresh tokens; retrying can't fix it.
     */
    fun lacksCredentials(account: JSONObject): Boolean {
        val identity = account.optJSONObject("identity") ?: return true
        return identity.optString("refresh_token").isBlank()
    }

    /**
     * Tell the user [account] must sign in again. Posted once per set of stored tokens:
     * later runs that fail with the same tokens stay quiet, and a new sign-in (new refresh
     * token) re-arms it.
     */
    fun notifySignInRequired(context: Context, account: JSONObject, cause: Cause) {
        val accountId = account.optString("account_id")
        val fingerprint = tokenFingerprint(account)
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        if (prefs.getString(prefKey(accountId), null) == fingerprint) {
            Log.d(TAG, "Sign-in already requested for this account's current tokens; not notifying again")
            return
        }

        val name = displayName(account)
        val title = when (cause) {
            Cause.EXPIRED, Cause.REJECTED -> "$name needs to sign in again"
            Cause.NEVER_SIGNED_IN -> "$name needs to sign in"
        }
        val body = when (cause) {
            Cause.EXPIRED ->
                "The stored Audible sign-in for $name expired, so LibriSync can't sync its " +
                    "library or download its books. Open Accounts and sign in again."
            Cause.REJECTED ->
                "Audible keeps refusing LibriSync's requests for $name although its sign-in " +
                    "refreshes, so its library can't sync. Open Accounts, choose the account " +
                    "and tap Sign In Again to register this device afresh."
            Cause.NEVER_SIGNED_IN ->
                "$name has never been signed in, or its stored Audible sign-in is missing, " +
                    "so LibriSync can't sync its library. Open Accounts and sign in."
        }

        if (post(context, notificationId(accountId), title, body, "Sign-in required ($cause)")) {
            prefs.edit().putString(prefKey(accountId), fingerprint).apply()
        }
    }

    /**
     * Tell the user, once per device registration, that Audible is throttling [account]'s
     * licence requests and that a fresh registration ends it (upstream 3e40e0f2 / 74a028ac).
     * Posted when the AAX fallback rescued a throttled download: the book still came, so
     * nothing else would say so, and auto-download now waits out a cooldown after each one.
     */
    fun notifyRegistrationThrottled(context: Context, account: JSONObject) {
        val accountId = account.optString("account_id")
        val fingerprint = registrationFingerprint(account)
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        if (prefs.getString(throttlePrefKey(accountId), null) == fingerprint) return

        val name = displayName(account)
        val title = "Audible is throttling $name"
        val body = "Audible is refusing download licences for $name, so LibriSync is using a " +
            "slower fallback and auto-download pauses for an hour after each book. To end it, " +
            expo.modules.rustbridge.LicenceFailureText.SIGN_IN_AGAIN_STEP
        if (post(context, throttleNotificationId(accountId), title, body, "Registration throttled")) {
            prefs.edit().putString(throttlePrefKey(accountId), fingerprint).apply()
        }
    }

    /**
     * Post one account notification on [CHANNEL_ID]; whether it was posted. Android drops a
     * notification it won't show without a word (13+ without POST_NOTIFICATIONS,
     * notifications or this channel turned off); recording a notice then would silence it
     * for good, so callers record it only when this returns true.
     */
    private fun post(context: Context, id: Int, title: String, body: String, what: String): Boolean {
        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        ensureChannel(manager)
        if (!canPost(context, manager)) {
            Log.w(TAG, "$what, but notifications are off; will try again next time")
            return false
        }
        val notification = NotificationCompat.Builder(context, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_notify_error)
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(body))
            .setPriority(NotificationCompat.PRIORITY_DEFAULT)
            .setCategory(NotificationCompat.CATEGORY_ERROR)
            .setAutoCancel(true)
            .setContentIntent(openAppIntent(context))
            .build()
        try {
            manager.notify(id, notification)
        } catch (e: SecurityException) {
            // The permission was revoked between the check and the post.
            Log.w(TAG, "Couldn't post the notification ($what): ${e.message}")
            return false
        }
        // Not the account name: logs get shared in bug reports.
        Log.w(TAG, "Posted notification: $what")
        return true
    }

    /**
     * The token of the sync run an attempt belongs to ([SignInRejection.runToken]): the
     * same for every retry of one scheduled run of work [workId], new for the next run.
     */
    fun currentRunToken(context: Context, workId: String, attempt: Int): String {
        val prefs = context.getSharedPreferences(REJECTED_RUNS_PREFS, Context.MODE_PRIVATE)
        val stored = prefs.getString(CURRENT_RUN_KEY, null)
        val token = SignInRejection.runToken(workId, attempt, stored, System.currentTimeMillis())
        if (token != stored) prefs.edit().putString(CURRENT_RUN_KEY, token).apply()
        return token
    }

    /**
     * Count a background sync run of [accountId] that got nothing but 401s (once per [run],
     * however many attempts it takes), or (with [rejected] false) reset the count after a
     * sync Audible accepted. Returns the count.
     */
    fun recordRejectedRun(context: Context, accountId: String, rejected: Boolean, run: String = ""): Int {
        val prefs = context.getSharedPreferences(REJECTED_RUNS_PREFS, Context.MODE_PRIVATE)
        val key = accountId.trim().lowercase(java.util.Locale.ROOT)
        val runKey = "$key$RUN_SUFFIX"
        val previous = SignInRejection.Runs(prefs.getInt(key, 0), prefs.getString(runKey, null))
        val next = SignInRejection.record(previous, run, rejected)
        if (next == previous) return next.count
        if (next.count == 0) {
            prefs.edit().remove(key).remove(runKey).apply()
        } else {
            prefs.edit().putInt(key, next.count).putString(runKey, next.lastRun).apply()
        }
        return next.count
    }

    /**
     * Whether Audible is refusing [accountId]'s registration ([Cause.REJECTED]). A token
     * that refreshes says nothing about that, so the token worker leaves such a notice up.
     */
    fun isRejected(context: Context, accountId: String): Boolean =
        SignInRejection.shouldNotify(
            context.getSharedPreferences(REJECTED_RUNS_PREFS, Context.MODE_PRIVATE)
                .getInt(accountId.trim().lowercase(java.util.Locale.ROOT), 0)
        )

    /** The account works again: forget the notice and take its notification down. */
    fun clearSignInRequired(context: Context, accountId: String) {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        if (!prefs.contains(prefKey(accountId))) return
        prefs.edit().remove(prefKey(accountId)).apply()
        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        manager.cancel(notificationId(accountId))
    }

    private fun displayName(account: JSONObject): String {
        val name = account.optString("account_name").trim()
        val id = account.optString("account_id").trim()
        return when {
            name.isNotEmpty() -> name
            id.isNotEmpty() -> id
            else -> "An Audible account"
        }
    }

    /** Changes when the account signs in again; the token itself is never stored. */
    private fun tokenFingerprint(account: JSONObject): String {
        val refreshToken = account.optJSONObject("identity")?.optString("refresh_token").orEmpty()
        val digest = MessageDigest.getInstance("SHA-256").digest(refreshToken.toByteArray())
        return digest.joinToString("") { "%02x".format(it) }
    }

    /**
     * Changes when the account gets a new device registration (a fresh sign-in): its ADP
     * token, or the refresh token for an identity without one. Never stored itself.
     */
    private fun registrationFingerprint(account: JSONObject): String {
        val identity = account.optJSONObject("identity")
        val token = identity?.optString("adp_token")?.takeIf { it.isNotBlank() }
            ?: identity?.optString("refresh_token").orEmpty()
        val digest = MessageDigest.getInstance("SHA-256").digest(token.toByteArray())
        return digest.joinToString("") { "%02x".format(it) }
    }

    private fun prefKey(accountId: String) = "notified_$accountId"

    private fun throttlePrefKey(accountId: String) = "throttle_notified_$accountId"

    /** 3000–3999: clear of downloads (1001, 100000+) and background tasks (2000). */
    private fun notificationId(accountId: String): Int = 3_000 + accountId.hashCode().mod(1_000)

    /** 4000–4999: the throttle hint, beside (not replacing) a sign-in notice. */
    private fun throttleNotificationId(accountId: String): Int = 4_000 + accountId.hashCode().mod(1_000)

    /** Whether a notification on [CHANNEL_ID] would actually be shown. */
    private fun canPost(context: Context, manager: NotificationManager): Boolean {
        // Covers POST_NOTIFICATIONS on Android 13+ and the app-wide switch.
        if (!NotificationManagerCompat.from(context).areNotificationsEnabled()) return false
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channel = manager.getNotificationChannel(CHANNEL_ID)
            if (channel != null && channel.importance == NotificationManager.IMPORTANCE_NONE) return false
        }
        return true
    }

    private fun ensureChannel(manager: NotificationManager) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                CHANNEL_NAME,
                NotificationManager.IMPORTANCE_DEFAULT
            ).apply {
                description = "Tells you when an account must sign in again before it can sync or download"
            }
            manager.createNotificationChannel(channel)
        }
    }

    private fun openAppIntent(context: Context): PendingIntent? {
        val launch = context.packageManager.getLaunchIntentForPackage(context.packageName) ?: return null
        launch.flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
        return PendingIntent.getActivity(
            context,
            0,
            launch,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
    }
}
