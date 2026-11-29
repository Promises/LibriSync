package expo.modules.rustbridge.reconcile

import android.content.Context
import android.util.Log
import expo.modules.rustbridge.DownloadDirectorySettings
import expo.modules.rustbridge.ExpoRustBridgeModule
import expo.modules.rustbridge.ServerModeState
import expo.modules.rustbridge.StageProgressStore
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Download folder reconcile: make the phone's record of downloaded books agree with
 * what is actually in the download folder.
 *
 *  1. **Verify** — every book whose download is recorded (a completed task **with** an
 *     output path, the rule the Library uses) is checked on disk. For a multi-file book
 *     (MP3 per chapter, a store's zip of parts) the output path is its first file, and
 *     that is what is checked. A book whose file is gone has its download state cleared,
 *     as "Mark as not downloaded" does — without deleting anything.
 *  2. **Discover** — audio files no recorded download points at are matched against
 *     the candidate books (standalone: the phone's library; connected: the server's,
 *     passed in by JS or fetched by the worker). A confident, unique match is linked
 *     (a completed task with the file as output path); in connected mode the server book
 *     is first recorded in the phone DB as the `librisync` provider would. Anything that
 *     could be two books is reported, never guessed.
 *
 * Safety: nothing is ever deleted or moved. An unreadable folder (no persisted
 * permission, gone, partly unlistable) aborts before any change. If more than a quarter
 * of the recorded downloads (and at least five) would be marked missing at once — an
 * unmounted card, a moved folder — the run aborts with `mass_missing` and changes
 * nothing unless the caller confirms. Missing books that discovery finds again (a moved
 * or renamed file) are relinked rather than counted missing. Runs never overlap.
 */
object DownloadReconciler {
    private const val TAG = "DownloadReconciler"
    private const val PREFS_NAME = "download_reconcile"
    private const val PREF_LAST_RUN = "last_run_at"
    private const val BOOKS_PAGE_SIZE = 500
    /** Titles carried back for the confirm dialog / summary; the counts are complete. */
    private const val MAX_LISTED = 20

    private val running = AtomicBoolean(false)

    /** A book discovery may link a file to. [recordJson] (connected) is upserted on a link. */
    data class Candidate(val book: MatchBook, val recordJson: String?)

    data class Options(
        /** Go ahead even if the mass-missing guard trips (the user confirmed). */
        val confirmMassMissing: Boolean = false,
        /** Verify recorded downloads only; no discovery (the server is unreachable). */
        val verifyOnly: Boolean = false,
    )

    enum class Abort(val code: String) {
        BUSY("busy"),
        NO_DIRECTORY("no_directory"),
        NO_PERMISSION("no_permission"),
        NOT_ACCESSIBLE("not_accessible"),
        MASS_MISSING("mass_missing"),
    }

    data class Ambiguity(val files: List<String>, val books: List<Pair<String, String>>)

    data class Result(
        val filesScanned: Int = 0,
        /** Recorded downloads checked. */
        val recorded: Int = 0,
        /** Recorded downloads whose file is still there. */
        val alreadyLinked: Int = 0,
        /** Books linked to a file found in the folder (including missing ones found again). */
        val linkedIds: List<String> = emptyList(),
        /** Books marked not downloaded — or, when aborted with mass_missing, that would be. */
        val missingIds: List<String> = emptyList(),
        val missingTitles: List<String> = emptyList(),
        /** Recorded downloads that couldn't be checked (storage away): left alone. */
        val unverifiable: Int = 0,
        val ambiguous: List<Ambiguity> = emptyList(),
        val unmatchedFiles: Int = 0,
        val discovery: Boolean = false,
        val errors: List<String> = emptyList(),
        val aborted: Abort? = null,
        val durationMs: Long = 0,
    ) {
        val changed: Boolean get() = aborted == null && (linkedIds.isNotEmpty() || missingIds.isNotEmpty())

        fun toMap(): Map<String, Any?> = mapOf(
            "filesScanned" to filesScanned,
            "recorded" to recorded,
            "alreadyLinked" to alreadyLinked,
            "linked" to linkedIds.size,
            "linkedIds" to linkedIds,
            "missing" to missingIds.size,
            "missingIds" to missingIds,
            "missingTitles" to missingTitles.take(MAX_LISTED),
            "unverifiable" to unverifiable,
            "ambiguous" to ambiguous.map { a ->
                mapOf(
                    "files" to a.files,
                    "books" to a.books.map { (id, title) -> mapOf("id" to id, "title" to title) },
                )
            },
            "unmatchedFiles" to unmatchedFiles,
            "discovery" to discovery,
            "errors" to errors,
            "aborted" to aborted?.code,
            "changed" to changed,
            "durationMs" to durationMs,
        )

        fun summary(): String = if (aborted != null) "aborted: ${aborted.code}" else
            "$filesScanned files, $alreadyLinked present, ${linkedIds.size} linked, ${missingIds.size} missing, " +
                "$unverifiable unverifiable, ${ambiguous.size} ambiguous, $unmatchedFiles unmatched"
    }

    /** When a reconcile last finished (or was refused by the folder), epoch ms; 0 = never. */
    fun lastRunAt(context: Context): Long =
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE).getLong(PREF_LAST_RUN, 0L)

    private fun recordRun(context: Context) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit().putLong(PREF_LAST_RUN, System.currentTimeMillis()).apply()
    }

    /**
     * Run a reconcile. Blocking (call it off the main thread).
     *
     * @param directory the download folder; null = the saved one.
     * @param candidates the books discovery may link to; null = the phone DB's library
     *   (standalone). Connected mode passes the server's books.
     */
    fun reconcile(
        context: Context,
        dbPath: String,
        directory: String?,
        candidates: List<Candidate>?,
        options: Options = Options(),
    ): Result {
        if (!running.compareAndSet(false, true)) return Result(aborted = Abort.BUSY)
        val started = System.currentTimeMillis()
        try {
            val result = run(context, dbPath, directory ?: DownloadDirectorySettings.get(context), candidates, options)
                .copy(durationMs = System.currentTimeMillis() - started)
            Log.i(TAG, "Reconcile: ${result.summary()} in ${result.durationMs} ms")
            return result
        } finally {
            running.set(false)
        }
    }

    private fun run(
        context: Context,
        dbPath: String,
        directory: String?,
        candidates: List<Candidate>?,
        options: Options,
    ): Result {
        val (folder, problem) = DownloadFolder.open(context, directory)
        if (folder == null) {
            recordRun(context)
            return Result(
                aborted = when (problem) {
                    DownloadFolder.Problem.NOT_SET -> Abort.NO_DIRECTORY
                    DownloadFolder.Problem.NO_PERMISSION -> Abort.NO_PERMISSION
                    else -> Abort.NOT_ACCESSIBLE
                }
            )
        }

        val walk = folder.walk()
        if (!walk.complete) {
            recordRun(context)
            return Result(
                filesScanned = walk.entries.size,
                errors = listOf("Part of the download folder could not be read"),
                aborted = Abort.NOT_ACCESSIBLE,
            )
        }
        val files = walk.entries.map { it.file }
        val fileByKey = files.associateBy { it.key }
        val errors = mutableListOf<String>()

        // ---- verify ------------------------------------------------------------------
        val tasks = loadTasks(dbPath, errors) ?: return Result(filesScanned = files.size, errors = errors)
        val saved = ReconcilePolicy.savedDownloads(tasks.rows)
        val present = mutableSetOf<String>()
        val unverifiable = mutableSetOf<String>()
        val missing = mutableListOf<String>()
        val linkedFileKeys = mutableSetOf<String>()
        val linkedFolders = mutableMapOf<String, String>()

        for ((asin, path) in saved) {
            val key = DownloadFolder.keyOf(path)
            linkedFileKeys.add(key)
            val walked = fileByKey[key]
            val presence = if (walked != null) DownloadFolder.Presence.PRESENT else folder.presenceOf(path)
            when (presence) {
                DownloadFolder.Presence.PRESENT -> {
                    present.add(asin)
                    if (walked != null && walked.folderPath.isNotEmpty()) linkedFolders[walked.folderPath] = asin
                }
                DownloadFolder.Presence.MISSING -> missing.add(asin)
                DownloadFolder.Presence.UNVERIFIABLE -> unverifiable.add(asin)
            }
        }

        // ---- discover ----------------------------------------------------------------
        val discover = !options.verifyOnly
        val books = if (!discover) emptyList() else candidates ?: loadPhoneBooks(dbPath, errors)
        val titles = HashMap<String, String>()
        tasks.titles.forEach { (id, title) -> titles[id] = title }
        books.forEach { titles[it.book.id] = it.book.title }

        val plan = if (discover && books.isNotEmpty()) {
            // A missing book is not skipped, so discovery may find it again (moved/renamed).
            val busy = ReconcilePolicy.busyBooks(tasks.rows) + StageProgressStore.activeIds()
            DiscoveryPlanner.plan(
                files, ReconcileMatcher(books.map { it.book }), linkedFileKeys, linkedFolders,
                skipBookIds = present + unverifiable + busy,
            )
        } else {
            DiscoveryPlan(emptyList(), emptyList(), 0)
        }

        val relinked = plan.links.map { it.bookId }.toSet()
        val stillMissing = missing.filter { it !in relinked }
        val ambiguous = plan.ambiguous.map { find ->
            Ambiguity(find.files, find.bookIds.map { it to (titles[it] ?: it) })
        }
        val base = Result(
            filesScanned = files.size,
            recorded = saved.size,
            alreadyLinked = present.size,
            missingIds = stillMissing,
            missingTitles = stillMissing.map { titles[it] ?: it },
            unverifiable = unverifiable.size,
            ambiguous = ambiguous,
            unmatchedFiles = plan.unmatchedFiles,
            discovery = discover,
            errors = errors,
        )

        if (ReconcilePolicy.isMassMissing(stillMissing.size, saved.size) && !options.confirmMassMissing) {
            recordRun(context)
            return base.copy(aborted = Abort.MASS_MISSING)
        }

        // ---- apply -------------------------------------------------------------------
        val cleared = stillMissing.filter { clearDownloadState(dbPath, it, errors) }

        val byId = books.associateBy { it.book.id }
        val recordAccount = if (candidates != null) ServerModeState.connectedAccountId(context) else null
        val linked = mutableListOf<String>()
        for (link in plan.links) {
            val candidate = byId[link.bookId] ?: continue
            if (candidates != null) {
                // Server books may not be in the phone DB yet; the task needs a book row.
                val record = candidate.recordJson
                if (recordAccount == null || record == null) {
                    errors.add("${candidate.book.title}: not connected, can't record the server book")
                    continue
                }
                if (!recordServerBook(dbPath, recordAccount, record, errors)) continue
            }
            if (setFilePath(dbPath, link.bookId, candidate.book.title, link.file.uri, errors)) {
                linked.add(link.bookId)
            }
        }

        recordRun(context)
        return base.copy(
            linkedIds = linked,
            missingIds = cleared,
            missingTitles = cleared.map { titles[it] ?: it },
        )
    }

    /**
     * Before downloading [bookId], look for its files where a download would put them
     * (the naming pattern's folder) and, if they're unmistakably there, link them instead.
     * The book must already be in the phone DB (the path is built from its metadata).
     *
     * Confident means: the expected file name (any audio extension) with the expected
     * size; or, for a multi-file book, every one of the server's files by name and size.
     * Without [expectedFiles] only a single file with the expected name counts. Anything
     * less returns null and the caller downloads as usual.
     *
     * @return the linked file's location, or null.
     */
    fun linkIfAlreadyPresent(
        context: Context,
        dbPath: String,
        directory: String?,
        bookId: String,
        title: String,
        expectedFiles: List<Pair<String, Long>>?,
    ): String? {
        val (folder, _) = DownloadFolder.open(context, directory ?: DownloadDirectorySettings.get(context))
        if (folder == null) return null

        val relative = expectedRelativePath(context, dbPath, bookId) ?: return null
        val parts = relative.split('/').filter { it.isNotEmpty() }
        if (parts.isEmpty()) return null
        val entries = folder.listFolder(parts.dropLast(1)) ?: return null
        val found = ExpectedFiles.pick(entries, parts.last(), expectedFiles) ?: return null

        // Never adopt a file another book's download already points at.
        val errors = mutableListOf<String>()
        val tasks = loadTasks(dbPath, errors) ?: return null
        val taken = ReconcilePolicy.savedDownloads(tasks.rows).values.map(DownloadFolder::keyOf).toSet()
        if (found.file.key in taken) return null

        return if (setFilePath(dbPath, bookId, title, found.file.uri, errors)) found.file.uri else {
            Log.w(TAG, "Linking existing file for $bookId failed: $errors")
            null
        }
    }

    // ---- bridge calls --------------------------------------------------------------------

    private class Tasks(val rows: List<TaskRow>, val titles: Map<String, String>)

    private fun loadTasks(dbPath: String, errors: MutableList<String>): Tasks? {
        val params = JSONObject().apply { put("db_path", dbPath) }
        val response = JSONObject(ExpoRustBridgeModule.nativeListDownloadTasks(params.toString()))
        if (!response.optBoolean("success")) {
            errors.add(response.optString("error", "Could not read download tasks"))
            return null
        }
        val array = response.optJSONObject("data")?.optJSONArray("tasks") ?: JSONArray()
        val rows = ArrayList<TaskRow>(array.length())
        val titles = HashMap<String, String>()
        for (i in 0 until array.length()) {
            val task = array.optJSONObject(i) ?: continue
            val asin = task.optString("asin")
            if (asin.isBlank()) continue
            rows.add(TaskRow(asin, task.optString("status"), task.optString("output_path")))
            task.optString("title").takeIf { it.isNotBlank() }?.let { titles.putIfAbsent(asin, it) }
        }
        return Tasks(rows, titles)
    }

    private fun loadPhoneBooks(dbPath: String, errors: MutableList<String>): List<Candidate> {
        val books = mutableListOf<Candidate>()
        var offset = 0
        var total = Int.MAX_VALUE
        while (offset < total) {
            val params = JSONObject().apply {
                put("db_path", dbPath)
                put("offset", offset)
                put("limit", BOOKS_PAGE_SIZE)
                put("sort_field", "title")
                put("sort_direction", "asc")
            }
            val response = JSONObject(ExpoRustBridgeModule.nativeGetBooksWithFilters(params.toString()))
            if (!response.optBoolean("success")) {
                errors.add(response.optString("error", "Could not read the library"))
                break
            }
            val data = response.optJSONObject("data") ?: break
            total = data.optInt("total_count", offset)
            val page = data.optJSONArray("books") ?: JSONArray()
            if (page.length() == 0) break
            for (i in 0 until page.length()) {
                val book = page.optJSONObject(i) ?: continue
                val id = book.optString("audible_product_id")
                val title = book.optString("title")
                if (id.isBlank() || title.isBlank()) continue
                books.add(
                    Candidate(
                        MatchBook(
                            id, title, strings(book.optJSONArray("authors")), book.optStringOrNull("series_name"),
                            parseSeriesSequence(book.opt("series_sequence")),
                        ),
                        recordJson = null,
                    )
                )
            }
            offset += page.length()
        }
        return books
    }

    private fun clearDownloadState(dbPath: String, asin: String, errors: MutableList<String>): Boolean {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("asin", asin)
            put("delete_file", false)
        }
        val response = JSONObject(ExpoRustBridgeModule.nativeClearBookDownloadState(params.toString()))
        if (!response.optBoolean("success")) {
            errors.add("$asin: ${response.optString("error", "could not mark as not downloaded")}")
            return false
        }
        return true
    }

    private fun recordServerBook(dbPath: String, accountId: String, bookJson: String, errors: MutableList<String>): Boolean {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("account_id", accountId)
            put("book", JSONObject(bookJson))
        }
        val response = JSONObject(ExpoRustBridgeModule.nativeRecordServerBook(params.toString()))
        if (!response.optBoolean("success")) {
            errors.add(response.optString("error", "Could not record a server book"))
            return false
        }
        return true
    }

    private fun setFilePath(dbPath: String, asin: String, title: String, path: String, errors: MutableList<String>): Boolean {
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("asin", asin)
            put("title", title)
            put("file_path", path)
        }
        val response = JSONObject(ExpoRustBridgeModule.nativeSetBookFilePath(params.toString()))
        if (!response.optBoolean("success")) {
            errors.add("$title: ${response.optString("error", "could not link the file")}")
            return false
        }
        return true
    }

    /** Where a download of [bookId] would be saved, relative to the folder (naming pattern). */
    private fun expectedRelativePath(context: Context, dbPath: String, bookId: String): String? {
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        val params = JSONObject().apply {
            put("db_path", dbPath)
            put("asin", bookId)
            put("naming_pattern", prefs.getString("naming_pattern", "author_series_book") ?: "author_series_book")
            put("podcast_naming_pattern", prefs.getString("podcast_naming_pattern", "podcast_episode_folder") ?: "podcast_episode_folder")
        }
        val response = JSONObject(ExpoRustBridgeModule.nativeBuildFilePath(params.toString()))
        if (!response.optBoolean("success")) return null
        return response.optJSONObject("data")?.optStringOrNull("file_path")
    }

    /** Parse the candidate list JS passes in (`[{id, title, authors, series, …}]`). */
    fun parseCandidates(json: String): List<Candidate> {
        val array = JSONArray(json)
        val out = ArrayList<Candidate>(array.length())
        for (i in 0 until array.length()) {
            val item = array.optJSONObject(i) ?: continue
            val id = item.optString("id")
            val title = item.optString("title")
            if (id.isBlank() || title.isBlank()) continue
            out.add(
                Candidate(
                    MatchBook(
                        id, title, strings(item.optJSONArray("authors")), item.optStringOrNull("series"),
                        parseSeriesSequence(item.opt("seriesSequence")),
                    ),
                    recordJson = item.toString(),
                )
            )
        }
        return out
    }

    private fun strings(array: JSONArray?): List<String> {
        if (array == null) return emptyList()
        return (0 until array.length()).mapNotNull { array.optString(it).takeIf(String::isNotBlank) }
    }

    private fun JSONObject.optStringOrNull(name: String): String? {
        if (!has(name) || isNull(name)) return null
        return optString(name).takeIf { it.isNotBlank() }
    }
}
