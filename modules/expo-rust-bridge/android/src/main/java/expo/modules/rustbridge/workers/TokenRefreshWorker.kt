package expo.modules.rustbridge.workers

import android.content.Context
import android.util.Log
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import expo.modules.rustbridge.AppPaths
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

/**
 * WorkManager-based token refresh worker
 *
 * Features:
 * - Refreshes every Audible account's access token when it has less than 30 minutes left,
 *   one account at a time, each on its own (one account's failure never skips the next)
 * - Runs periodically (recommended: 12 hours)
 * - Refreshes through Rust's single-flight path (`nativeEnsureValidToken`), which
 *   persists by patching the stored tokens. This worker never writes the account JSON
 *   back: a whole-row save from its copy could undo a refresh-token rotation another
 *   refresher had just stored.
 * - Retries transient failures; a refused refresh token asks the user to sign in again
 */
class TokenRefreshWorker(
    context: Context,
    params: WorkerParameters
) : CoroutineWorker(context, params) {

    companion object {
        private const val TAG = "TokenRefreshWorker"
        /** Refresh if less than 30 minutes remain. */
        private const val REFRESH_THRESHOLD_SECONDS = 1_800L
        /** Where the account the last run served last is kept ([AccountRotation]). */
        private const val ROTATION_PREFS = "account_rotation"
        private const val ROTATION_LAST_SERVED = "token_refresh_last_served"
    }

    /** How one account's refresh ended. */
    private enum class Outcome { DONE, RETRY }

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        try {
            Log.d(TAG, "Token refresh worker started")

            // Get database path
            val dbPath = AppPaths.databasePath(applicationContext)

            // Every Audible account. Only Audible tokens refresh; scoped so a store or
            // LibriSync Server account is never handed to Audible's token endpoint.
            val accounts = AccountSignIn.audibleAccounts(dbPath)
            if (accounts == null) {
                Log.w(TAG, "Couldn't read the accounts; retrying later")
                return@withContext Result.retry()
            }
            if (accounts.isEmpty()) {
                Log.d(TAG, "No Audible account in database, skipping token refresh")
                return@withContext Result.success()
            }

            // Starting after the account the last run served last, so a refresh that hangs
            // until WorkManager's time limit doesn't keep the same accounts waiting.
            val rotationPrefs = applicationContext.getSharedPreferences(ROTATION_PREFS, Context.MODE_PRIVATE)
            val ids = accounts.map { runCatching { JSONObject(it).optString("account_id") }.getOrDefault("") }
            val order = AccountRotation.order(ids, rotationPrefs.getString(ROTATION_LAST_SERVED, null))
            val outcomes = order.mapIndexed { position, index ->
                val outcome = try {
                    refresh(dbPath, JSONObject(accounts[index]))
                } catch (e: Exception) {
                    // Not the account id: logs get shared in bug reports.
                    Log.e(TAG, "Token refresh of account ${position + 1}/${accounts.size} failed", e)
                    Outcome.RETRY
                }
                ids[index].takeIf { it.isNotBlank() }?.let {
                    rotationPrefs.edit().putString(ROTATION_LAST_SERVED, it).apply()
                }
                outcome
            }
            // A retry re-checks every account, but one whose token is fresh costs no request.
            val failed = outcomes.count { it == Outcome.RETRY }
            if (failed > 0) {
                Log.w(TAG, "$failed of ${accounts.size} account(s) couldn't refresh; retrying later")
                Result.retry()
            } else {
                Result.success()
            }
        } catch (e: Exception) {
            Log.e(TAG, "Token refresh worker failed", e)
            Result.retry()
        }
    }

    private fun refresh(dbPath: String, account: JSONObject): Outcome {
        if (AccountSignIn.lacksCredentials(account)) {
            Log.w(TAG, "Account has no stored credentials; it must sign in")
            AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.NEVER_SIGNED_IN)
            return Outcome.DONE
        }

        val accountId = account.optString("account_id")
        return when (val token = AccountSignIn.ensureValidToken(dbPath, accountId, REFRESH_THRESHOLD_SECONDS)) {
            is AccountSignIn.TokenResult.Valid -> {
                // A refreshing token doesn't mean Audible accepts the registration again; the
                // library sync clears that notice once a page goes through.
                if (!AccountSignIn.isRejected(applicationContext, accountId)) {
                    AccountSignIn.clearSignInRequired(applicationContext, accountId)
                }
                Log.d(TAG, "Token is valid (refreshed if it was expiring)")
                Outcome.DONE
            }
            is AccountSignIn.TokenResult.AuthExpired -> {
                // Retrying a refused refresh token can't succeed; only a sign-in can.
                Log.w(TAG, "Refresh token refused: ${token.error}")
                AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.EXPIRED)
                Outcome.DONE
            }
            is AccountSignIn.TokenResult.Failed -> {
                Log.e(TAG, "Token refresh failed: ${token.error}")
                Outcome.RETRY
            }
        }
    }
}
