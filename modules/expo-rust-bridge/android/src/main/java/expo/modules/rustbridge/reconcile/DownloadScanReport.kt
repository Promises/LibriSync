package expo.modules.rustbridge.reconcile

import android.content.Context
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * What one download folder reconcile found, item by item — the data behind Settings →
 * Download folder scan. [DownloadReconciler] fills it in as it goes; the lists describe
 * what it saw and did, nothing here decides anything.
 */
data class ScanDetails(
    /** Books linked to a file found in the folder this run. */
    val linked: List<LinkedItem> = emptyList(),
    /**
     * Recorded downloads whose file is gone: marked not downloaded by the user's scan,
     * only reported by an automatic run (or one aborted with `mass_missing`).
     */
    val missing: List<BookAt> = emptyList(),
    /** Files that could be more than one book; not linked. */
    val ambiguous: List<AmbiguousItem> = emptyList(),
    /** Audio files that matched no book. */
    val unmatched: List<FileInfo> = emptyList(),
    /** Books found in more than one place. Reported only. */
    val duplicates: List<DuplicateItem> = emptyList(),
    /** Recorded downloads whose file is still there. */
    val present: List<BookAt> = emptyList(),
    /** Recorded downloads that couldn't be checked; left alone. */
    val unverifiable: List<UnverifiableItem> = emptyList(),
) {
    /** What is known of a book: from the candidates, the phone's library, or just its task's title. */
    data class BookInfo(
        val id: String,
        val title: String,
        val authors: List<String> = emptyList(),
        val provider: String? = null,
        val series: String? = null,
        val seriesSequence: Double? = null,
    )

    /** A file in the download folder; [sizeBytes] and [modified] (epoch ms) are -1 when unknown. */
    data class FileInfo(val path: String, val uri: String, val sizeBytes: Long, val modified: Long) {
        val name: String get() = path.substringAfterLast('/')
        val extension: String get() = name.substringAfterLast('.', "").lowercase()
    }

    data class LinkedItem(val book: BookInfo, val file: FileInfo)
    /** A book's recorded download at [path] (see [DisplayPath]). */
    data class BookAt(val book: BookInfo, val path: DisplayPath)
    data class AmbiguousItem(val file: FileInfo, val candidates: List<Pair<BookInfo, Int>>)
    data class DuplicateItem(val book: BookInfo, val paths: List<String>, val linked: Boolean)
    data class UnverifiableItem(val book: BookInfo, val path: DisplayPath, val reason: String)
}

/**
 * The last scan's details, as JSON in the app's files dir (overwritten by every run, from
 * the app or the daily worker). Read back by `getLastDownloadScan()` on the bridge.
 */
object DownloadScanStore {
    private const val TAG = "DownloadScanStore"
    private const val FILE_NAME = "last-download-scan.json"
    /** The same without the lists: what Settings shows, cheap to read on every visit. */
    private const val SUMMARY_FILE_NAME = "last-download-scan-summary.json"
    /** Entries kept per list; the counts stay complete. */
    const val MAX_PER_LIST = 2000
    private const val VERSION = 1

    fun write(context: Context, result: DownloadReconciler.Result, startedAt: Long) {
        try {
            val json = summaryJson(result, startedAt)
            val summary = json.toString()
            writeAtomically(File(context.filesDir, FILE_NAME), withLists(json, result).toString())
            writeAtomically(File(context.filesDir, SUMMARY_FILE_NAME), summary)
        } catch (e: Exception) {
            // The scan itself succeeded; only its details won't be viewable.
            Log.w(TAG, "Could not save the scan details: ${e.message}")
        }
    }

    /** The last scan's JSON ([summaryOnly]: without the lists), or null if none has been saved. */
    fun read(context: Context, summaryOnly: Boolean): String? {
        val file = File(context.filesDir, if (summaryOnly) SUMMARY_FILE_NAME else FILE_NAME)
        return if (file.isFile) file.readText() else null
    }

    private fun writeAtomically(target: File, text: String) {
        val temp = File(target.parentFile, "${target.name}.tmp")
        temp.writeText(text)
        if (!temp.renameTo(target)) {
            target.delete()
            if (!temp.renameTo(target)) throw java.io.IOException("Could not replace ${target.name}")
        }
    }

    private fun summaryJson(result: DownloadReconciler.Result, startedAt: Long): JSONObject {
        val details = result.details
        return JSONObject().apply {
            put("version", VERSION)
            put("startedAt", startedAt)
            put("durationMs", result.durationMs)
            put("mode", result.mode.code)
            put("folder", result.folder ?: JSONObject.NULL)
            put("folderName", result.folderName ?: JSONObject.NULL)
            put("aborted", result.aborted?.code ?: JSONObject.NULL)
            // false: the missing books were only reported (an automatic run) — not changed.
            put("missingCleared", result.missingCleared)
            put("minScoreMargin", ReconcileMatcher.MIN_SCORE_MARGIN)
            put("counts", JSONObject().apply {
                put("filesScanned", result.filesScanned)
                put("recorded", result.recorded)
                put("present", result.alreadyLinked)
                put("linked", result.linkedIds.size)
                put("missing", result.missingIds.size)
                put("unverifiable", result.unverifiable)
                put("ambiguous", details.ambiguous.size)
                put("unmatched", result.unmatchedFiles)
                put("duplicates", details.duplicates.size)
            })
            put("errors", JSONArray(result.errors.take(MAX_PER_LIST)))
        }
    }

    private fun withLists(json: JSONObject, result: DownloadReconciler.Result): JSONObject {
        val details = result.details
        val truncated = JSONObject()

        fun <T> list(name: String, items: List<T>, item: (T) -> JSONObject): JSONArray {
            val capped = Capped.of(items, MAX_PER_LIST)
            truncated.put(name, capped.truncated)
            return JSONArray().apply { capped.items.forEach { put(item(it)) } }
        }

        return json.apply {
            put("linked", list("linked", details.linked) { book(it.book).withFile(it.file) })
            put("missing", list("missing", details.missing) {
                book(it.book).put("previousPath", it.path.path).put("inFolder", it.path.inFolder)
            })
            put("ambiguous", list("ambiguous", details.ambiguous) { a ->
                JSONObject().withFile(a.file).put("candidates", JSONArray().apply {
                    a.candidates.forEach { (candidate, score) -> put(book(candidate).put("score", score)) }
                })
            })
            put("unmatched", list("unmatched", details.unmatched) { JSONObject().withFile(it).put("extension", it.extension) })
            put("duplicates", list("duplicates", details.duplicates) { d ->
                book(d.book).put("paths", JSONArray(d.paths)).put("linked", d.linked)
            })
            put("present", list("present", details.present) {
                book(it.book).put("path", it.path.path).put("inFolder", it.path.inFolder)
            })
            put("unverifiable", list("unverifiable", details.unverifiable) {
                book(it.book).put("path", it.path.path).put("inFolder", it.path.inFolder).put("reason", it.reason)
            })
            put("truncated", truncated)
        }
    }

    private fun book(book: ScanDetails.BookInfo): JSONObject = JSONObject().apply {
        put("bookId", book.id)
        put("title", book.title)
        put("authors", JSONArray(book.authors))
        put("provider", book.provider ?: JSONObject.NULL)
        put("series", book.series ?: JSONObject.NULL)
        put("seriesSequence", book.seriesSequence ?: JSONObject.NULL)
    }

    private fun JSONObject.withFile(file: ScanDetails.FileInfo): JSONObject = apply {
        put("path", file.path)
        put("uri", file.uri)
        put("sizeBytes", file.sizeBytes)
        put("modified", file.modified)
    }
}
