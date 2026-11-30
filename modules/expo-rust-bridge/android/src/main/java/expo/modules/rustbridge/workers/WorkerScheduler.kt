package expo.modules.rustbridge.workers

import android.content.Context
import android.util.Log
import androidx.work.*
import java.util.concurrent.TimeUnit

/**
 * Utility object for scheduling WorkManager background tasks
 *
 * This replaces the custom coroutine-based workers with proper WorkManager
 * periodic workers that integrate with Android's system-level job scheduling.
 *
 * Features:
 * - Token refresh: Periodic backup check (just-in-time refresh happens before each API call)
 * - Library sync: Periodic library synchronization with optional WiFi-only constraint
 * - Proper cancellation and rescheduling
 * - System-managed execution (survives reboots, respects battery optimization)
 */
object WorkerScheduler {
    private const val TAG = "WorkerScheduler"
    private const val TOKEN_REFRESH_WORK = "token_refresh_periodic"
    private const val LIBRARY_SYNC_WORK = "library_sync_periodic"
    private const val LIBRARY_SYNC_NOW_WORK = "library_sync_now"
    private const val SERVER_WANTS_WORK = "server_wants_periodic"
    private const val SERVER_WANTS_NOW_WORK = "server_wants_now"
    private const val DOWNLOAD_RECONCILE_WORK = "download_reconcile_daily"
    // AutoDownloadWorker's preferences; the wants worker shares its Wi-Fi rule.
    private const val AUTO_DOWNLOAD_PREFS = "auto_download_prefs"
    private const val AUTO_DOWNLOAD_WIFI_ONLY = "wifi_only"

    /**
     * Schedule periodic token refresh worker
     *
     * @param context Application context
     * @param intervalHours How often to check for token expiry (default: 24 hours)
     *                      This is a backup check - just-in-time refresh happens before each API call
     *                      Note: WorkManager enforces minimum 15 minute interval
     *                      Use 0 for testing mode (15 minutes)
     */
    fun scheduleTokenRefresh(context: Context, intervalHours: Long = 24) {
        try {
            // WorkManager enforces minimum 15 minute interval
            // intervalHours = 0 means test mode (15 minutes)
            val interval = when {
                intervalHours == 0L -> 15L  // Test mode: 15 minutes
                intervalHours < 1 -> 15L    // Less than 1 hour: use minimum 15 minutes
                else -> intervalHours * 60  // Convert hours to minutes
            }
            val unit = TimeUnit.MINUTES

            val workRequest = PeriodicWorkRequestBuilder<TokenRefreshWorker>(
                interval,
                unit
            )
                .setInitialDelay(1, TimeUnit.MINUTES) // Run soon after app start
                .build()

            WorkManager.getInstance(context).enqueueUniquePeriodicWork(
                TOKEN_REFRESH_WORK,
                ExistingPeriodicWorkPolicy.UPDATE,
                workRequest
            )

            val displayInterval = if (intervalHours == 0L) "15 minutes (test mode)" else "${intervalHours}h"
            Log.d(TAG, "Token refresh worker scheduled (interval: $displayInterval)")
        } catch (e: Exception) {
            Log.e(TAG, "Failed to schedule token refresh worker", e)
            throw e
        }
    }

    /**
     * Schedule periodic library sync worker
     *
     * @param context Application context
     * @param intervalHours How often to sync library (recommended: 24 hours)
     *                      Note: WorkManager enforces minimum 15 minute interval
     * @param wifiOnly If true, only sync on unmetered (WiFi) connections
     */
    fun scheduleLibrarySync(context: Context, intervalHours: Long, wifiOnly: Boolean) {
        try {
            // WorkManager enforces minimum 15 minute interval
            val interval = if (intervalHours < 1) 15L else intervalHours * 60
            val unit = if (intervalHours < 1) TimeUnit.MINUTES else TimeUnit.MINUTES

            // Set network constraints
            val constraints = Constraints.Builder()
                .setRequiredNetworkType(
                    if (wifiOnly) NetworkType.UNMETERED else NetworkType.CONNECTED
                )
                .build()

            val workRequest = PeriodicWorkRequestBuilder<LibrarySyncWorker>(
                interval,
                unit
            )
                .setConstraints(constraints)
                .setInitialDelay(5, TimeUnit.MINUTES) // Give time for token refresh to run first
                .build()

            WorkManager.getInstance(context).enqueueUniquePeriodicWork(
                LIBRARY_SYNC_WORK,
                ExistingPeriodicWorkPolicy.UPDATE,
                workRequest
            )

            Log.d(TAG, "Library sync worker scheduled (interval: ${intervalHours}h, WiFi-only: $wifiOnly)")
        } catch (e: Exception) {
            Log.e(TAG, "Failed to schedule library sync worker", e)
            throw e
        }
    }

    /**
     * Enqueue an immediate, user-requested library sync.
     *
     * Library sync is deferrable data transfer, so it should be scheduled through
     * WorkManager instead of keeping a dataSync foreground service alive.
     */
    fun enqueueLibrarySyncNow(context: Context, fullSync: Boolean) {
        try {
            val constraints = Constraints.Builder()
                .setRequiredNetworkType(NetworkType.CONNECTED)
                .build()

            val workRequest = OneTimeWorkRequestBuilder<LibrarySyncWorker>()
                .setInputData(workDataOf("full_sync" to fullSync))
                .setConstraints(constraints)
                .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
                .build()

            WorkManager.getInstance(context).enqueueUniqueWork(
                LIBRARY_SYNC_NOW_WORK,
                ExistingWorkPolicy.REPLACE,
                workRequest
            )

            Log.d(TAG, "Immediate library sync enqueued (full=$fullSync)")
        } catch (e: Exception) {
            Log.e(TAG, "Failed to enqueue immediate library sync", e)
            throw e
        }
    }

    /**
     * Schedule the connected-mode wants worker ([ServerWantsWorker]) every 15 minutes
     * (WorkManager's minimum).
     *
     * Uses auto-download's Wi-Fi setting (`auto_download_prefs` / `wifi_only`, default on)
     * — pulling a book onto the phone is the same kind of transfer.
     */
    fun scheduleServerWants(context: Context) {
        val wifiOnly = context.getSharedPreferences(AUTO_DOWNLOAD_PREFS, Context.MODE_PRIVATE)
            .getBoolean(AUTO_DOWNLOAD_WIFI_ONLY, true)
        val constraints = Constraints.Builder()
            .setRequiredNetworkType(if (wifiOnly) NetworkType.UNMETERED else NetworkType.CONNECTED)
            .build()

        val workRequest = PeriodicWorkRequestBuilder<ServerWantsWorker>(15, TimeUnit.MINUTES)
            .setConstraints(constraints)
            .build()

        WorkManager.getInstance(context).enqueueUniquePeriodicWork(
            SERVER_WANTS_WORK,
            ExistingPeriodicWorkPolicy.UPDATE,
            workRequest
        )
        Log.d(TAG, "Server wants worker scheduled (every 15 min, WiFi-only: $wifiOnly)")
    }

    /**
     * Run the wants worker once, now — called when the app comes to the foreground, the
     * moment a download service start is certain to be allowed. Same network rule as the
     * periodic run.
     */
    fun runServerWantsNow(context: Context) {
        val wifiOnly = context.getSharedPreferences(AUTO_DOWNLOAD_PREFS, Context.MODE_PRIVATE)
            .getBoolean(AUTO_DOWNLOAD_WIFI_ONLY, true)
        val constraints = Constraints.Builder()
            .setRequiredNetworkType(if (wifiOnly) NetworkType.UNMETERED else NetworkType.CONNECTED)
            .build()

        // Not expedited: before Android 12 an expedited CoroutineWorker must supply
        // foreground info, and an ordinary one-off request with the app open runs promptly.
        val workRequest = OneTimeWorkRequestBuilder<ServerWantsWorker>()
            .setConstraints(constraints)
            .build()

        WorkManager.getInstance(context).enqueueUniqueWork(
            SERVER_WANTS_NOW_WORK,
            ExistingWorkPolicy.KEEP,
            workRequest
        )
    }

    /**
     * Schedule the daily download folder reconcile ([DownloadReconcileWorker]) unless it is
     * already scheduled — KEEP, so calling this on every app start doesn't push the next
     * run back a day each time. Battery-not-low: it walks the whole download folder.
     */
    fun scheduleDownloadReconcile(context: Context) {
        val constraints = Constraints.Builder()
            .setRequiresBatteryNotLow(true)
            .build()
        val workRequest = PeriodicWorkRequestBuilder<DownloadReconcileWorker>(24, TimeUnit.HOURS)
            .setConstraints(constraints)
            .setInitialDelay(1, TimeUnit.HOURS)
            .build()

        WorkManager.getInstance(context).enqueueUniquePeriodicWork(
            DOWNLOAD_RECONCILE_WORK,
            ExistingPeriodicWorkPolicy.KEEP,
            workRequest
        )
        Log.d(TAG, "Download folder reconcile scheduled (daily, battery not low)")
    }

    /** Stop both the periodic and any pending one-off wants run (on disconnect). */
    fun cancelServerWants(context: Context) {
        val workManager = WorkManager.getInstance(context)
        workManager.cancelUniqueWork(SERVER_WANTS_WORK)
        workManager.cancelUniqueWork(SERVER_WANTS_NOW_WORK)
        Log.d(TAG, "Server wants worker cancelled")
    }

    /**
     * Cancel token refresh worker
     */
    fun cancelTokenRefresh(context: Context) {
        try {
            WorkManager.getInstance(context).cancelUniqueWork(TOKEN_REFRESH_WORK)
            Log.d(TAG, "Token refresh worker cancelled")
        } catch (e: Exception) {
            Log.e(TAG, "Failed to cancel token refresh worker", e)
            throw e
        }
    }

    /**
     * Cancel library sync worker
     */
    fun cancelLibrarySync(context: Context) {
        try {
            WorkManager.getInstance(context).cancelUniqueWork(LIBRARY_SYNC_WORK)
            Log.d(TAG, "Library sync worker cancelled")
        } catch (e: Exception) {
            Log.e(TAG, "Failed to cancel library sync worker", e)
            throw e
        }
    }

    /**
     * Cancel all background workers
     */
    fun cancelAllWork(context: Context) {
        try {
            cancelTokenRefresh(context)
            cancelLibrarySync(context)
            Log.d(TAG, "All background workers cancelled")
        } catch (e: Exception) {
            Log.e(TAG, "Failed to cancel all workers", e)
            throw e
        }
    }

    /**
     * Get status of token refresh worker
     */
    fun getTokenRefreshStatus(context: Context): WorkInfo.State? {
        val workInfos = WorkManager.getInstance(context)
            .getWorkInfosForUniqueWork(TOKEN_REFRESH_WORK)
            .get()
        return workInfos.firstOrNull()?.state
    }

    /**
     * Get status of library sync worker
     */
    fun getLibrarySyncStatus(context: Context): WorkInfo.State? {
        val workInfos = WorkManager.getInstance(context)
            .getWorkInfosForUniqueWork(LIBRARY_SYNC_WORK)
            .get()
        return workInfos.firstOrNull()?.state
    }
}
