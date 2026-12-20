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
 *     that is what is checked. A book whose file is gone is reported; only the user's
 *     own scan ([Options.clearMissing]) clears its download state, as "Mark as not
 *     downloaded" does — without deleting anything. Automatic runs never clear: auto-
 *     download would fetch every cleared book again, and for Audible a burst of licence
 *     requests is what gets an account throttled.
 *  2. **Discover** — audio files no recorded download points at are matched against
 *     the candidate books (standalone: the phone's library; connected: the server's,
 *     passed in by JS or fetched by the worker). A confident, unique match is linked
 *     (a completed task with the file as output path); in connected mode the server book
 *     is first recorded in the phone DB as the `librisync` provider would. Anything that
 *     could be two books is reported, never guessed. Books the user marked not
 *     downloaded ([UserClearedBooks]) are only linked by the user's own scan.
 *
 * Safety: nothing is ever deleted or moved. An unreadable folder (no persisted
 * permission, gone, partly unlistable) aborts before any change. If a clearing run would
 * mark more than a quarter of the recorded downloads (and at least five) missing at
 * once — an unmounted card, a moved folder — it aborts with `mass_missing` and changes
 * nothing unless the caller confirms. Missing books that discovery finds again (a moved
 * or renamed file) are relinked rather than counted missing. Before applying anything,
 * the download tasks are read again and books whose state changed during the scan are
 * left alone. Runs never overlap.
 */
object DownloadReconciler {
    private const val TAG = "DownloadReconciler"
    private const val PREFS_NAME = "download_reconcile"
    private const val PREF_LAST_RUN = "last_run_at"
    private const val BOOKS_PAGE_SIZE = 500
    /** Titles carried back for the confirm dialog / summary; the counts are complete. */
    private const val MAX_LISTED = 20

    private val running = AtomicBoolean(false)

    /**
     * A book discovery may link a file to. [recordJson] (connected) is upserted on a link;
     * [provider] (its store) is only shown in the scan's details.
     */
    data class Candidate(val book: MatchBook, val recordJson: String?, val provider: String? = null)

    /** What the files were matched against. */
    enum class Mode(val code: String) {
        /** The phone's own library. */
        STANDALONE("standalone"),
        /** The connected server's library. */
        SERVER("server"),
        /** Nothing: recorded downloads were only checked (the server was unreachable). */
        VERIFY_ONLY("verifyOnly"),
    }

    data class Options(
        /**
         * Mark books whose file is gone as not downloaded. Only the user's own scan sets
         * it; without it missing books are reported and left as they are.
         */
        val clearMissing: Boolean = false,
        /** Go ahead even if the mass-missing guard trips (the user confirmed). Needs [clearMissing]. */
        val confirmMassMissing: Boolean = false,
        /** Let discovery link books the user marked not downloaded (the user's own scan). */
        val relinkUserCleared: Boolean = false,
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

    data class Result(
        val mode: Mode = Mode.STANDALONE,
        /** The download folder as stored, and as a person reads it. */
        val folder: String? = null,
        val folderName: String? = null,
        val filesScanned: Int = 0,
        /** Recorded downloads checked. */
        val recorded: Int = 0,
        /** Recorded downloads whose file is still there. */
        val alreadyLinked: Int = 0,
        /** Books linked to a file found in the folder (including missing ones found again). */
        val linkedIds: List<String> = emptyList(),
        /**
         * Recorded downloads whose file is gone: marked not downloaded when
         * [missingCleared], otherwise only reported (an automatic run, or aborted with
         * mass_missing).
         */
        val missingIds: List<String> = emptyList(),
        val missingTitles: List<String> = emptyList(),
        /** Whether [missingIds] were marked not downloaded this run. */
        val missingCleared: Boolean = false,
        /** Recorded downloads that couldn't be checked (storage away): left alone. */
        val unverifiable: Int = 0,
        val unmatchedFiles: Int = 0,
        val discovery: Boolean = false,
        val errors: List<String> = emptyList(),
        val aborted: Abort? = null,
        val durationMs: Long = 0,
        /** The lists behind the counts, for the scan details screen (not sent to JS here). */
        val details: ScanDetails = ScanDetails(),
    ) {
        val changed: Boolean
            get() = aborted == null && (linkedIds.isNotEmpty() || (missingCleared && missingIds.isNotEmpty()))

        fun toMap(): Map<String, Any?> = mapOf(
            "mode" to mode.code,
            "filesScanned" to filesScanned,
            "recorded" to recorded,
            "alreadyLinked" to alreadyLinked,
            "linked" to linkedIds.size,
            "linkedIds" to linkedIds,
            "missing" to missingIds.size,
            "missingIds" to missingIds,
            "missingTitles" to missingTitles.take(MAX_LISTED),
            "missingCleared" to missingCleared,
            "unverifiable" to unverifiable,
            "ambiguous" to details.ambiguous.size,
            "duplicates" to details.duplicates.size,
            "unmatchedFiles" to unmatchedFiles,
            "discovery" to discovery,
            "errors" to errors,
            "aborted" to aborted?.code,
            "changed" to changed,
            "durationMs" to durationMs,
        )

        fun summary(): String = if (aborted != null) "aborted: ${aborted.code}" else
            "$filesScanned files, $alreadyLinked present, ${linkedIds.size} linked, " +
                "${missingIds.size} missing${if (missingCleared) " (cleared)" else " (reported)"}, " +
                "$unverifiable unverifiable, ${details.ambiguous.size} ambiguous, $unmatchedFiles unmatched, " +
                "${details.duplicates.size} duplicates"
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
            DownloadScanStore.write(context, result, started)
            return result
        } finally {
            running.set(false)
        }
    }

    /** The last run's details as JSON (see [DownloadScanStore]), or null if none was saved. */
    fun lastScanJson(context: Context, summaryOnly: Boolean = false): String? =
        DownloadScanStore.read(context, summaryOnly)

    private fun run(
        context: Context,
        dbPath: String,
        directory: String?,
        candidates: List<Candidate>?,
        options: Options,
    ): Result {
        val mode = when {
            options.verifyOnly -> Mode.VERIFY_ONLY
            candidates != null -> Mode.SERVER
            else -> Mode.STANDALONE
        }
        val (folder, problem) = DownloadFolder.open(context, directory)
        if (folder == null) {
            recordRun(context)
            return Result(
                mode = mode,
                folder = directory,
                aborted = when (problem) {
                    DownloadFolder.Problem.NOT_SET -> Abort.NO_DIRECTORY
                    DownloadFolder.Problem.NO_PERMISSION -> Abort.NO_PERMISSION
                    else -> Abort.NOT_ACCESSIBLE
                }
            )
        }
        val start = Result(mode = mode, folder = directory, folderName = folder.displayName)

        val walk = folder.walk()
        if (!walk.complete) {
            recordRun(context)
            return start.copy(
                filesScanned = walk.entries.size,
                errors = listOf("Part of the download folder could not be read"),
                aborted = Abort.NOT_ACCESSIBLE,
            )
        }
        val files = walk.entries.map { it.file }
        val entryByKey = walk.entries.associateBy { it.file.key }
        val errors = mutableListOf<String>()

        // ---- verify ------------------------------------------------------------------
        val tasks = loadTasks(dbPath, errors) ?: return start.copy(filesScanned = files.size, errors = errors)
        val saved = ReconcilePolicy.savedDownloads(tasks.rows)
        val present = mutableSetOf<String>()
        val unverifiable = mutableSetOf<String>()
        val missing = mutableListOf<String>()
        val linkedFileKeys = mutableSetOf<String>()
        val linkedFolders = mutableMapOf<String, String>()
        // For the details: where each recorded download is (or was), and why one couldn't be checked.
        val recordedPlaces = HashMap<String, RecordedPlace>()
        val recordedPaths = HashMap<String, DisplayPath>()
        val unverifiableReasons = HashMap<String, String>()

        for ((asin, path) in saved) {
            val key = DownloadFolder.keyOf(path)
            linkedFileKeys.add(key)
            val walked = entryByKey[key]?.file
            val check = if (walked != null) DownloadFolder.Check(DownloadFolder.Presence.PRESENT) else folder.presenceOf(path)
            val displayPath = walked?.let { DisplayPath(it.displayPath, inFolder = true) } ?: folder.displayPathOf(path)
            recordedPaths[asin] = displayPath
            when (check.presence) {
                DownloadFolder.Presence.PRESENT -> {
                    present.add(asin)
                    if (walked != null && walked.folderPath.isNotEmpty()) linkedFolders[walked.folderPath] = asin
                    recordedPlaces[asin] = RecordedPlace(
                        if (walked != null) DuplicateFinder.placeOf(walked) else "outside:$key", displayPath.path,
                    )
                }
                DownloadFolder.Presence.MISSING -> missing.add(asin)
                DownloadFolder.Presence.UNVERIFIABLE -> {
                    unverifiable.add(asin)
                    unverifiableReasons[asin] = (check.reason ?: DownloadFolder.Unverifiable.STORAGE_AWAY).code
                }
            }
        }

        // ---- discover ----------------------------------------------------------------
        val discover = !options.verifyOnly
        val books = if (!discover) emptyList() else candidates ?: loadPhoneBooks(dbPath, errors)
        val titles = HashMap<String, String>()
        tasks.titles.forEach { (id, title) -> titles[id] = title }
        books.forEach { titles[it.book.id] = it.book.title }
        val busy = ReconcilePolicy.busyBooks(tasks.rows) + StageProgressStore.activeIds()
        // The user said these aren't downloaded; only their own scan may say otherwise.
        val userCleared = if (options.relinkUserCleared) emptySet() else UserClearedBooks.all(context)

        val plan = if (discover && books.isNotEmpty()) {
            // A missing book is not skipped, so discovery may find it again (moved/renamed).
            DiscoveryPlanner.plan(
                files, ReconcileMatcher(books.map { it.book }), linkedFileKeys, linkedFolders,
                skipBookIds = present + unverifiable + busy + userCleared,
                readIds = FileIdentityReader.reader(context),
            ).also {
                if (it.tagReads > 0) Log.i(TAG, "Read tags of ${it.tagReads} file(s); ${it.matchedByTag} matched a book")
            }
        } else {
            DiscoveryPlan(emptyList(), emptyList(), emptyList())
        }

        // What is known of each book, for the details. The candidates first; recorded
        // downloads outside them (connected mode, or verify only) from the phone's library,
        // read only if some are needed.
        val candidateInfo = books.associate { it.book.id to bookInfo(it) }
        val phoneInfo by lazy {
            if (candidates == null && discover) emptyMap()
            else loadPhoneBooks(dbPath, mutableListOf()).associate { it.book.id to bookInfo(it) }
        }
        fun infoOf(id: String): ScanDetails.BookInfo =
            candidateInfo[id] ?: phoneInfo[id] ?: ScanDetails.BookInfo(id, titles[id] ?: id)
        fun fileInfo(file: MatchFile): ScanDetails.FileInfo {
            val entry = entryByKey[file.key]
            return ScanDetails.FileInfo(file.displayPath, file.uri, entry?.size ?: -1L, entry?.modified ?: -1L)
        }
        fun duplicates(recorded: Map<String, RecordedPlace>) =
            DuplicateFinder.find(plan.matches, recorded, busy).map {
                ScanDetails.DuplicateItem(infoOf(it.bookId), it.paths, it.linked)
            }
        val unknownPath = DisplayPath("", inFolder = false)
        fun missingDetails(ids: List<String>) = ids.map { ScanDetails.BookAt(infoOf(it), recordedPaths[it] ?: unknownPath) }

        val relinked = plan.links.map { it.bookId }.toSet()
        val stillMissing = missing.filter { it !in relinked }
        val details = ScanDetails(
            missing = missingDetails(stillMissing),
            ambiguous = plan.ambiguous.map { a ->
                ScanDetails.AmbiguousItem(fileInfo(a.file), a.candidates.map { infoOf(it.bookId) to it.score })
            },
            unmatched = plan.unmatched.map(::fileInfo),
            duplicates = duplicates(recordedPlaces),
            present = present.map { ScanDetails.BookAt(infoOf(it), recordedPaths[it] ?: unknownPath) },
            unverifiable = unverifiable.map {
                ScanDetails.UnverifiableItem(infoOf(it), recordedPaths[it] ?: unknownPath, unverifiableReasons[it] ?: "")
            },
        )
        val base = start.copy(
            filesScanned = files.size,
            recorded = saved.size,
            alreadyLinked = present.size,
            missingIds = stillMissing,
            missingTitles = stillMissing.map { titles[it] ?: it },
            unverifiable = unverifiable.size,
            unmatchedFiles = plan.unmatchedFiles,
            discovery = discover,
            errors = errors,
            details = details,
        )

        if (options.clearMissing && !options.confirmMassMissing &&
            ReconcilePolicy.isMassMissing(stillMissing.size, saved.size)
        ) {
            recordRun(context)
            return base.copy(aborted = Abort.MASS_MISSING)
        }

        // ---- apply -------------------------------------------------------------------
        // The walk and the matching take a while: re-read the tasks and leave alone any
        // book whose download started, finished or was cleared since the snapshot.
        val fresh = loadTasks(dbPath, errors)
        if (fresh == null) {
            recordRun(context)
            return base.copy(errors = errors)
        }
        val savedNow = ReconcilePolicy.savedDownloads(fresh.rows)
        val busyNow = ReconcilePolicy.busyBooks(fresh.rows) + StageProgressStore.activeIds()
        fun unchanged(id: String) = ReconcilePolicy.unchangedSince(id, saved, savedNow, busyNow)

        val cleared = if (options.clearMissing) {
            stillMissing.filter { unchanged(it) && clearDownloadState(dbPath, it, errors) }
        } else {
            emptyList()
        }
        val reportedMissing = if (options.clearMissing) cleared else stillMissing.filter(::unchanged)

        val byId = books.associateBy { it.book.id }
        val recordAccount = if (candidates != null) ServerModeState.connectedAccountId(context) else null
        val linked = mutableListOf<PlannedLink>()
        for (link in plan.links) {
            if (!unchanged(link.bookId)) continue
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
                linked.add(link)
            }
        }

        // Linked (only the user's scan links a book they had cleared): downloaded again.
        UserClearedBooks.removeAll(context, linked.map { it.bookId })

        // A book just linked is recorded now: other copies of it are duplicates.
        val recordedNow = HashMap(recordedPlaces)
        linked.forEach { recordedNow[it.bookId] = RecordedPlace(DuplicateFinder.placeOf(it.file), it.file.displayPath) }

        recordRun(context)
        return base.copy(
            linkedIds = linked.map { it.bookId },
            missingIds = reportedMissing,
            missingTitles = reportedMissing.map { titles[it] ?: it },
            missingCleared = options.clearMissing,
            details = details.copy(
                linked = linked.map { ScanDetails.LinkedItem(infoOf(it.bookId), fileInfo(it.file)) },
                missing = missingDetails(reportedMissing),
                duplicates = duplicates(recordedNow),
            ),
        )
    }

    private fun bookInfo(candidate: Candidate) = ScanDetails.BookInfo(
        candidate.book.id,
        candidate.book.title,
        candidate.book.authors,
        candidate.provider,
        candidate.book.series,
        candidate.book.seriesSequence,
    )

    /**
     * Before downloading [bookId], look for its files where a download would put them
     * (the naming pattern's folder) and, if they're unmistakably there, link them instead.
     * The book must already be in the phone DB (the path is built from its metadata).
     *
     * Confident means: the expected file name (any audio extension) with the expected
     * size; or, for a multi-file book, every one of the server's files by name and size.
     * Without [expectedFiles] only a single file with the expected name counts. The name
     * may also be the one the old naming rules gave it ([findExpected]). Anything less
     * returns null and the caller downloads as usual.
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
        val found = findExpected(folder, relative, expectedFiles) ?: return null

        // Never adopt a file another book's download already points at.
        val errors = mutableListOf<String>()
        val tasks = loadTasks(dbPath, errors) ?: return null
        val taken = ReconcilePolicy.savedDownloads(tasks.rows).values.map(DownloadFolder::keyOf).toSet()
        if (found.file.key in taken) return null

        return if (setFilePath(dbPath, bookId, title, found.file.uri, errors)) {
            // In place of a download: the book is downloaded again.
            UserClearedBooks.remove(context, bookId)
            found.file.uri
        } else {
            Log.w(TAG, "Linking existing file for $bookId failed: $errors")
            null
        }
    }

    /**
     * The book's file at [relative] (today's naming), by its exact name; else one saved
     * there under the naming rules before 2026-12 ([LegacyNames]): every folder and the
     * file compared by their letters and digits, and a `/` inside a value splitting the
     * path as it used to. The fallback only queries again when today's folders don't
     * exist, so a book that simply isn't there costs at most a few more folder listings.
     */
    private fun findExpected(
        folder: DownloadFolder,
        relative: String,
        expectedFiles: List<Pair<String, Long>>?,
    ): FolderEntry? {
        val parts = relative.split('/').filter { it.isNotEmpty() }
        if (parts.isEmpty()) return null
        val entries = folder.listFolder(parts.dropLast(1))
        if (entries != null) {
            ExpectedFiles.pick(entries, parts.last(), expectedFiles)?.let { return it }
            ExpectedFiles.pick(entries, parts.last(), expectedFiles, legacy = true)?.let { return it }
        }
        for (layout in LegacyNames.layouts(relative)) {
            if (entries != null && layout == parts) continue // that folder was just searched
            val legacyEntries = folder.listFolder(layout.dropLast(1), legacy = true) ?: continue
            ExpectedFiles.pick(legacyEntries, layout.last(), expectedFiles, legacy = true)?.let { return it }
        }
        return null
    }

    // ---- bridge calls --------------------------------------------------------------------

    private class Tasks(val rows: List<TaskRow>, val titles: Map<String, String>)

    /** Recorded downloads (book id → output path), as the scan verifies them; null if unreadable. */
    internal fun savedDownloads(dbPath: String, errors: MutableList<String>): Map<String, String>? =
        loadTasks(dbPath, errors)?.let { ReconcilePolicy.savedDownloads(it.rows) }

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
                        provider = book.optStringOrNull("source"),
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
                    provider = item.optStringOrNull("provider"),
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
