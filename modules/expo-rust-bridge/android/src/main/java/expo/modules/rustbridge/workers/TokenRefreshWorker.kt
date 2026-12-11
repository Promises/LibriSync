package expo.modules.rustbridge.workers

import android.content.Context
import android.util.Log
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import expo.modules.rustbridge.AppPaths
import expo.modules.rustbridge.ExpoRustBridgeModule
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

/**
 * WorkManager-based token refresh worker
 *
 * Features:
 * - Refreshes the Audible access token when it has less than 30 minutes left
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
    }

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        try {
            Log.d(TAG, "Token refresh worker started")

            // Get database path
            val dbPath = AppPaths.databasePath(applicationContext)

            // Load account from SQLite database. Only Audible tokens refresh; scoped so a
            // store or LibriSync Server account is never handed to Audible's token endpoint.
            val getAccountParams = JSONObject().apply {
                put("db_path", dbPath)
                put("provider", "audible")
            }
            val accountResultJson = ExpoRustBridgeModule.nativeGetPrimaryAccount(getAccountParams.toString())
            val accountResultObj = JSONObject(accountResultJson)

            if (!accountResultObj.getBoolean("success")) {
                Log.d(TAG, "No account found, skipping token refresh")
                return@withContext Result.success()
            }

            val accountJson = accountResultObj.getJSONObject("data").optString("account")
            if (accountJson.isNullOrEmpty() || accountJson == "null") {
                Log.d(TAG, "No account in database, skipping token refresh")
                return@withContext Result.success()
            }

            val account = JSONObject(accountJson)
            if (AccountSignIn.lacksCredentials(account)) {
                Log.w(TAG, "Account has no stored credentials; it must sign in")
                AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.NEVER_SIGNED_IN)
                return@withContext Result.success()
            }

            val accountId = account.optString("account_id")
            return@withContext when (
                val token = AccountSignIn.ensureValidToken(dbPath, accountId, REFRESH_THRESHOLD_SECONDS)
            ) {
                is AccountSignIn.TokenResult.Valid -> {
                    AccountSignIn.clearSignInRequired(applicationContext, accountId)
                    Log.d(TAG, "Token is valid (refreshed if it was expiring)")
                    Result.success()
                }
                is AccountSignIn.TokenResult.AuthExpired -> {
                    // Retrying a refused refresh token can't succeed; only a sign-in can.
                    Log.w(TAG, "Refresh token refused: ${token.error}")
                    AccountSignIn.notifySignInRequired(applicationContext, account, AccountSignIn.Cause.EXPIRED)
                    Result.success()
                }
                is AccountSignIn.TokenResult.Failed -> {
                    Log.e(TAG, "Token refresh failed: ${token.error}")
                    Result.retry()
                }
            }

        } catch (e: Exception) {
            Log.e(TAG, "Token refresh worker failed", e)
            return@withContext Result.retry()
        }
    }
}
