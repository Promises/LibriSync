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

    /** Why an account needs signing in again. */
    enum class Cause { EXPIRED, NEVER_SIGNED_IN }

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
            Cause.EXPIRED -> "$name needs to sign in again"
            Cause.NEVER_SIGNED_IN -> "$name needs to sign in"
        }
        val body = when (cause) {
            Cause.EXPIRED ->
                "The stored Audible sign-in for $name expired, so LibriSync can't sync its " +
                    "library or download its books. Open Accounts and sign in again."
            Cause.NEVER_SIGNED_IN ->
                "$name has never been signed in, or its stored Audible sign-in is missing, " +
                    "so LibriSync can't sync its library. Open Accounts and sign in."
        }

        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        ensureChannel(manager)
        // Android drops a notification it won't show without a word (13+ without
        // POST_NOTIFICATIONS, notifications or this channel turned off). Recording the notice
        // then would silence it for these tokens for good, so the next run tries again.
        if (!canPost(context, manager)) {
            Log.w(TAG, "Sign-in required ($cause), but notifications are off; will try again next run")
            return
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
            manager.notify(notificationId(accountId), notification)
        } catch (e: SecurityException) {
            // The permission was revoked between the check and the post.
            Log.w(TAG, "Couldn't post the sign-in notification: ${e.message}")
            return
        }
        prefs.edit().putString(prefKey(accountId), fingerprint).apply()
        // Not the account name: logs get shared in bug reports.
        Log.w(TAG, "Posted sign-in-required notification ($cause)")
    }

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

    private fun prefKey(accountId: String) = "notified_$accountId"

    /** 3000–3999: clear of downloads (1001, 100000+) and background tasks (2000). */
    private fun notificationId(accountId: String): Int = 3_000 + accountId.hashCode().mod(1_000)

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
