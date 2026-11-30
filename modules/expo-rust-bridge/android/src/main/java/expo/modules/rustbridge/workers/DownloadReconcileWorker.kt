package expo.modules.rustbridge.workers

import android.content.Context
import android.util.Log
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import expo.modules.rustbridge.AppPaths
import expo.modules.rustbridge.DownloadDirectorySettings
import expo.modules.rustbridge.ServerApi
import expo.modules.rustbridge.reconcile.DownloadReconciler
import expo.modules.rustbridge.reconcile.MatchBook
import expo.modules.rustbridge.reconcile.parseSeriesSequence
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * The daily download folder reconcile ([DownloadReconciler]), so books deleted or added
 * in a file manager are noticed without opening the app.
 *
 * Standalone: verify + discover against the phone's library. Connected: discovery needs
 * the server's library; if the server can't be reached, the run verifies only. Linked
 * server books have this device's want for them removed, as the app does.
 *
 * An automatic run: books whose file is gone are reported, never marked not downloaded
 * (that needs the user: Settings → Scan Download Folder), and books the user marked not
 * downloaded aren't linked again. Scheduled with battery-not-low
 * (`WorkerScheduler.scheduleDownloadReconcile`).
 */
class DownloadReconcileWorker(
    context: Context,
    params: WorkerParameters
) : CoroutineWorker(context, params) {

    companion object {
        private const val TAG = "DownloadReconcileWorker"
    }

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val directory = DownloadDirectorySettings.get(applicationContext)
        if (directory == null) {
            Log.d(TAG, "No download folder chosen; nothing to reconcile")
            return@withContext Result.success()
        }
        val dbPath = AppPaths.databasePath(applicationContext)

        val server = ServerApi.connect(applicationContext)
        var candidates: List<DownloadReconciler.Candidate>? = null
        var verifyOnly = false
        if (server != null) {
            try {
                candidates = server.allBooks().mapNotNull { book ->
                    val id = book.optString("id")
                    val title = book.optString("title")
                    if (id.isBlank() || title.isBlank()) return@mapNotNull null
                    val authors = book.optJSONArray("authors")
                    DownloadReconciler.Candidate(
                        MatchBook(
                            id, title,
                            (0 until (authors?.length() ?: 0)).mapNotNull { authors!!.optString(it).takeIf(String::isNotBlank) },
                            book.optString("series").takeIf { it.isNotBlank() && it != "null" },
                            parseSeriesSequence(book.opt("seriesSequence")),
                        ),
                        recordJson = book.toString(),
                        provider = book.optString("provider").takeIf { it.isNotBlank() && it != "null" },
                    )
                }
            } catch (e: Exception) {
                Log.w(TAG, "Server library unavailable; verifying only: ${e.message}")
                candidates = emptyList()
                verifyOnly = true
            }
        }

        val result = DownloadReconciler.reconcile(
            applicationContext, dbPath, directory, candidates,
            DownloadReconciler.Options(verifyOnly = verifyOnly),
        )

        if (server != null) {
            for (id in result.linkedIds) {
                try {
                    server.removeWant(id)
                } catch (e: ServerApi.HttpStatusException) {
                    // 404: no want for it — the usual case.
                } catch (e: Exception) {
                    Log.w(TAG, "Could not remove the want for $id: ${e.message}")
                }
            }
        }

        Result.success()
    }
}
