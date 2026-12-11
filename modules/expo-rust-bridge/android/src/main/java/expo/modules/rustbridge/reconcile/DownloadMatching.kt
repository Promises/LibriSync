package expo.modules.rustbridge.reconcile

import java.text.Normalizer
import java.util.Locale

/**
 * The pure half of the download folder reconcile: deciding which book an audio file in
 * the download folder belongs to, and what a run is allowed to change. No Android
 * types, so all of it is unit-tested on the JVM (`DownloadMatchingTest`).
 *
 * Matching is the scoring the old `ExistingDownloadScanner` used (title / author /
 * series / product id found in the file's path), made fast enough for thousands of
 * files × thousands of books: books are indexed by their title words, and a file is only
 * scored against the books with a title word inside its path. The index changes speed,
 * not results (one rare exception, see [ReconcileMatcher.candidatesFor]).
 */

/** A book a file may belong to: a phone DB book (standalone) or a server book (connected). */
data class MatchBook(
    val id: String,
    val title: String,
    val authors: List<String> = emptyList(),
    val series: String? = null,
    /** Position in [series] ("2", 2.0). Breaks ties between books of one series. */
    val seriesSequence: Double? = null,
)

/** Parse a series position as the stores give it ("2", "2.5", 2.0); null if absent. */
fun parseSeriesSequence(raw: Any?): Double? = when (raw) {
    is Number -> raw.toDouble().takeIf { it.isFinite() && it > 0 }
    is String -> raw.trim().replace(',', '.').toDoubleOrNull()?.takeIf { it.isFinite() && it > 0 }
    else -> null
}

/**
 * An audio file found in the download folder.
 *
 * @param key identifies the file across runs regardless of how its URI was spelled
 *   (SAF: authority + document id; plain files: the absolute path).
 * @param folders the folders between the download folder and the file, outermost first
 *   (empty for a file directly in the download folder).
 */
data class MatchFile(
    val key: String,
    val uri: String,
    val folders: List<String>,
    val name: String,
) {
    /** The folder the file is in, relative to the download folder ("" for the root). */
    val folderPath: String = folders.joinToString("/")
    val displayPath: String = (folders + name).joinToString("/")
}

/** A book and the score a file got against it. */
data class ScoredBook(val bookId: String, val score: Int)

/** What a file matched. */
sealed class FileMatch {
    object None : FileMatch()
    /** Two or more books score too close to call (best first). Never guessed. */
    data class Ambiguous(val candidates: List<ScoredBook>) : FileMatch() {
        val bookIds: List<String> get() = candidates.map { it.bookId }
    }
    data class Match(val bookId: String, val score: Int) : FileMatch()
}

internal object TextNorm {
    private val MARKS = "\\p{Mn}+".toRegex()
    private val NON_ALNUM = "[^a-z0-9]+".toRegex()
    private val SPACES = "\\s+".toRegex()

    val STOP_WORDS = setOf(
        "the", "and", "for", "with", "from", "into", "onto", "book", "part", "vol",
        "volume", "edition", "unabridged", "audiobook"
    )

    fun normalize(value: String): String =
        Normalizer.normalize(value, Normalizer.Form.NFD)
            .replace(MARKS, "")
            .lowercase(Locale.US)
            .replace(NON_ALNUM, " ")
            .trim()
            .replace(SPACES, " ")

    fun compact(value: String): String = normalize(value).replace(" ", "")

    fun tokens(value: String): Set<String> =
        normalize(value).split(' ')
            .filter { it.length >= 3 && it !in STOP_WORDS }
            .toSet()
}

class ReconcileMatcher(books: List<MatchBook>) {

    companion object {
        /**
         * An id (ASIN, ISBN, `chirp_<id>`, …) found verbatim in the path: certain, and
         * above any title score (at most 850 + 150 + 80), so two books with the same
         * title and author can never look certain.
         */
        const val ID_SCORE = 2000
        /** The file is named exactly after the title. */
        const val EXACT_STEM_SCORE = 850
        const val MIN_MATCH_SCORE = 700
        /** The best book must beat the runner-up by this much, or the file is ambiguous. */
        const val MIN_SCORE_MARGIN = 40
        /**
         * The path names the book's position right after the series name ("Dungeon Crawler
         * Carl 2 - …"). A file of book 2 otherwise ties with book 1 when book 1's title is
         * the series name, since that title is in every path of the series.
         */
        const val SEQUENCE_MATCH_BONUS = 60
        /** The path names a different position in this series: almost certainly another book. */
        const val SEQUENCE_MISMATCH_PENALTY = 200
        /** Ids shorter than this are too likely to appear by accident. */
        private const val MIN_ID_LENGTH = 6
        private const val MAX_JOINED_WORD = 40
        private val ID_SPLIT = "[^A-Za-z0-9_]+".toRegex()
        private val ID_SPLIT_STRICT = "[^A-Za-z0-9]+".toRegex()
    }

    private class IndexedBook(val book: MatchBook) {
        val normalizedTitle = TextNorm.normalize(book.title)
        val compactTitle = TextNorm.compact(book.title)
        val titleTokens = TextNorm.tokens(book.title)
        val compactAuthors = book.authors.map(TextNorm::compact).filter { it.length >= 5 }
        val compactSeries = book.series?.let(TextNorm::compact).orEmpty()
        /** "<series> [book|vol|volume|part|no] <n>" in a normalized path; only for whole-number positions. */
        val sequencePattern: Regex? = book.series?.let(TextNorm::normalize)
            ?.takeIf { it.length >= 5 && book.seriesSequence != null && book.seriesSequence % 1.0 == 0.0 }
            ?.let { Regex("(?:^| )" + Regex.escape(it) + " (?:book |vol |volume |part |no )?(\\d+)(?: |$)") }
        val wholeSequence: Long? = book.seriesSequence?.takeIf { it % 1.0 == 0.0 }?.toLong()
        val upperId = book.id.uppercase(Locale.US)
    }

    private class IndexedFile(file: MatchFile) {
        val stem = TextNorm.normalize(file.name.substringBeforeLast('.', file.name))
        private val parts = file.folders + file.name
        val searchText = TextNorm.normalize(parts.joinToString(" "))
        val compactSearchText = searchText.replace(" ", "")
        val words: List<String> = searchText.split(' ').filter { it.isNotEmpty() }
        val idTokens: Set<String> = parts.flatMap { part ->
            (part.split(ID_SPLIT) + part.split(ID_SPLIT_STRICT))
        }.filter { it.isNotEmpty() }.map { it.uppercase(Locale.US) }.toSet()
    }

    private val books = books.filter { it.id.isNotBlank() && it.title.isNotBlank() }.map(::IndexedBook)
    private val byToken = HashMap<String, MutableList<IndexedBook>>()
    private val byId = HashMap<String, IndexedBook>()
    private val byExactTitle = HashMap<String, MutableList<IndexedBook>>()
    /** Books whose title has no indexable word ("It", "Up"): only an exact name finds them. */
    private val untokenized = mutableListOf<IndexedBook>()
    /** Longest indexed title word: no longer substring can hit the index. */
    private var longestToken = 0

    init {
        for (book in this.books) {
            if (book.upperId.length >= MIN_ID_LENGTH) byId[book.upperId] = book
            byExactTitle.getOrPut(book.normalizedTitle) { mutableListOf() }.add(book)
            if (book.titleTokens.isEmpty()) untokenized.add(book)
            for (token in book.titleTokens) {
                byToken.getOrPut(token) { mutableListOf() }.add(book)
                longestToken = maxOf(longestToken, token.length)
            }
        }
    }

    val size: Int get() = books.size

    /**
     * The one book whose id is among [ids] — a file's identity tags (`LIBRISYNC_ID`,
     * `grouping`, ASIN, ISBN) — or null when none is, or they name different books.
     */
    fun matchIds(ids: Collection<String>): String? =
        ids.mapNotNull { byId[it.trim().uppercase(Locale.US)]?.book?.id }.toSet().singleOrNull()

    fun match(file: MatchFile): FileMatch {
        val indexed = IndexedFile(file)
        val scored = candidatesFor(indexed)
            .map { it to score(indexed, it) }
            .filter { it.second >= MIN_MATCH_SCORE }
            .sortedByDescending { it.second }
        if (scored.isEmpty()) return FileMatch.None

        val (best, bestScore) = scored[0]
        if (bestScore < ID_SCORE) {
            val close = scored.drop(1).filter { bestScore - it.second < MIN_SCORE_MARGIN }
            if (close.isNotEmpty()) {
                return FileMatch.Ambiguous((listOf(scored[0]) + close).map { ScoredBook(it.first.book.id, it.second) })
            }
        }
        return FileMatch.Match(best.book.id, bestScore)
    }

    /**
     * Every book that can score above zero for [file]. Scoring needs one of: the id in
     * the path, the whole title as the file's name, or title words found in the path
     * (substring containment, so "spiderman" finds the words "spider" and "man"). Each of
     * those puts at least one title word inside a path word — or, for a title split
     * across two path words, inside the two joined — so looking up every substring of
     * every path word (and of each adjacent pair) finds them. The exception is a title
     * whose words are all split across three or more path words, which is not worth a
     * slower index.
     */
    private fun candidatesFor(file: IndexedFile): Collection<IndexedBook> {
        val found = LinkedHashSet<IndexedBook>()
        for (token in file.idTokens) byId[token]?.let(found::add)
        byExactTitle[file.stem]?.let(found::addAll)
        if (untokenized.isNotEmpty()) found.addAll(untokenized)

        val words = ArrayList<String>(file.words.size * 2)
        words.addAll(file.words)
        for (i in 0 until file.words.size - 1) {
            val joined = file.words[i] + file.words[i + 1]
            if (joined.length <= MAX_JOINED_WORD) words.add(joined)
        }
        for (word in words) {
            for (start in 0..word.length - 3) {
                for (end in start + 3..minOf(word.length, start + longestToken)) {
                    byToken[word.substring(start, end)]?.let(found::addAll)
                }
            }
        }
        return found
    }

    private fun score(file: IndexedFile, book: IndexedBook): Int {
        if (book.upperId.length >= MIN_ID_LENGTH && book.upperId in file.idTokens) return ID_SCORE

        var score = 0
        if (book.normalizedTitle.isNotBlank() && file.stem == book.normalizedTitle) {
            score = EXACT_STEM_SCORE
        }
        if (book.normalizedTitle.length >= 8 && file.searchText.contains(book.normalizedTitle)) {
            score = maxOf(score, 780)
        }
        if (book.compactTitle.length >= 8 && file.compactSearchText.contains(book.compactTitle)) {
            score = maxOf(score, 760)
        }
        val coverage = coverage(book.titleTokens, file.searchText)
        if (coverage >= 0.9 && book.titleTokens.size >= 2) {
            score = maxOf(score, 680)
        } else if (coverage >= 0.75 && book.titleTokens.size >= 3) {
            score = maxOf(score, 620)
        }
        if (score > 0 && book.compactAuthors.any { file.compactSearchText.contains(it) }) score += 150
        if (score > 0 && book.compactSeries.length >= 5 && file.compactSearchText.contains(book.compactSeries)) {
            score += 80
        }
        if (score > 0 && book.sequencePattern != null) {
            val named = book.sequencePattern.findAll(file.searchText)
                .mapNotNull { it.groupValues[1].toLongOrNull() }
                .toSet()
            if (named.isNotEmpty()) {
                score += if (book.wholeSequence in named) SEQUENCE_MATCH_BONUS else -SEQUENCE_MISMATCH_PENALTY
            }
        }
        return score
    }

    private fun coverage(tokens: Set<String>, text: String): Double {
        if (tokens.isEmpty()) return 0.0
        return tokens.count { text.contains(it) }.toDouble() / tokens.size
    }
}

/** A file to link to a book (the book's recorded download). */
data class PlannedLink(val bookId: String, val file: MatchFile)

/** A file that could belong to more than one book (scores too close to call). */
data class AmbiguousFile(val file: MatchFile, val candidates: List<ScoredBook>)

data class DiscoveryPlan(
    val links: List<PlannedLink>,
    /** Files that could be more than one book: reported, never linked. */
    val ambiguous: List<AmbiguousFile>,
    /** Audio files that matched no book and aren't part of a linked book's folder. */
    val unmatched: List<MatchFile>,
    /**
     * Every confident match, by book — including books discovery was told to skip, and
     * books left unlinked because their best files lie in more than one folder. What
     * [DuplicateFinder] reports from; it changes nothing.
     */
    val matches: Map<String, List<MatchFile>> = emptyMap(),
    /** Files the names couldn't place that their identity tags matched. */
    val matchedByTag: Int = 0,
    /** Tag reads done (one per file the names couldn't place, capped by [DiscoveryPlanner.MAX_TAG_READS]). */
    val tagReads: Int = 0,
) {
    val unmatchedFiles: Int get() = unmatched.size
}

object DiscoveryPlanner {
    /**
     * A file sitting in the same (non-root) folder as a linked book's file is taken to be
     * part of that book — the other chapters of an MP3-per-chapter book, or a LibriVox
     * zip's tracks — unless it matches a *different* book at least this well (an exact
     * file name, or a title plus its author). Keeps a book's chapter files from being
     * linked to a same-titled book from another store.
     */
    const val STRONG_SCORE = ReconcileMatcher.EXACT_STEM_SCORE

    /**
     * Reading a file's tags opens it, so a scan reads at most this many. Names settle most
     * files; tags are only asked for the ones names can't. Every such file is read on its
     * own: a folder can hold several books (`{author}/{series}/{title}` layouts, files the
     * user moved), so one file's tags never speak for another's.
     */
    const val MAX_TAG_READS = 1000

    /**
     * Decide which unlinked files to link to which books.
     *
     * @param files every audio file in the download folder (one tree walk).
     * @param linkedFileKeys files already some book's recorded download.
     * @param linkedFolders non-root folders holding a linked file → that file's book.
     * @param skipBookIds books discovery must not link: their recorded download is present
     *   or can't be checked, or a download of them is under way.
     * @param readIds a file's identity-tag ids, asked only for files the names leave
     *   unmatched or ambiguous. A hit is as certain as an id in the path.
     *
     * A book's files are linked only when its best-scoring files are all in one folder;
     * of the files matched to it there, the first by name is linked — the same file a
     * download records for a multi-file book (its first track). A book whose best files
     * lie in two folders is not linked (never guessed); [DuplicateFinder] reports it from
     * [DiscoveryPlan.matches].
     */
    fun plan(
        files: List<MatchFile>,
        matcher: ReconcileMatcher,
        linkedFileKeys: Set<String>,
        linkedFolders: Map<String, String>,
        skipBookIds: Set<String>,
        readIds: ((MatchFile) -> List<String>)? = null,
    ): DiscoveryPlan {
        val ambiguous = mutableListOf<AmbiguousFile>()
        var tagReads = 0
        var matchedByTag = 0
        fun tagMatch(file: MatchFile): FileMatch.Match? {
            if (readIds == null || tagReads >= MAX_TAG_READS) return null
            tagReads++
            val bookId = matcher.matchIds(runCatching { readIds(file) }.getOrDefault(emptyList()))
            return bookId?.let { matchedByTag++; FileMatch.Match(it, ReconcileMatcher.ID_SCORE) }
        }
        val byBook = LinkedHashMap<String, MutableList<Pair<MatchFile, Int>>>()
        val matches = LinkedHashMap<String, MutableList<MatchFile>>()
        val unmatched = mutableListOf<MatchFile>()

        for (file in files) {
            if (file.key in linkedFileKeys) continue
            val folderBook = if (file.folderPath.isNotEmpty()) linkedFolders[file.folderPath] else null

            val byName = matcher.match(file)
            val match = if (byName is FileMatch.Match || folderBook != null) byName else tagMatch(file) ?: byName
            when (match) {
                FileMatch.None -> if (folderBook == null) unmatched.add(file)
                is FileMatch.Ambiguous -> if (folderBook == null) {
                    ambiguous.add(AmbiguousFile(file, match.candidates))
                }
                is FileMatch.Match -> {
                    if (folderBook != null && folderBook != match.bookId && match.score < STRONG_SCORE) continue
                    matches.getOrPut(match.bookId) { mutableListOf() }.add(file)
                    if (match.bookId in skipBookIds) continue
                    byBook.getOrPut(match.bookId) { mutableListOf() }.add(file to match.score)
                }
            }
        }

        val links = mutableListOf<PlannedLink>()
        for ((bookId, matched) in byBook) {
            val best = matched.maxOf { it.second }
            val bestFolders = matched.filter { it.second == best }.map { it.first.folderPath }.toSet()
            if (bestFolders.size > 1) continue
            val folder = bestFolders.single()
            val first = matched.map { it.first }
                .filter { it.folderPath == folder }
                .minWithOrNull(compareBy(NaturalOrder) { it.name })
                ?: continue
            links.add(PlannedLink(bookId, first))
        }
        return DiscoveryPlan(links, ambiguous, unmatched, matches, matchedByTag, tagReads)
    }
}

/** Where a book's recorded (or just linked) download is, for [DuplicateFinder]. */
data class RecordedPlace(
    /** [DuplicateFinder.placeOf] for a file in the folder; any other unique key outside it. */
    val place: String,
    val displayPath: String,
)

/** A book whose files were found in more than one place. Reported only, never acted on. */
data class Duplicate(
    val bookId: String,
    /** One file per place, the recorded download (if any) first. */
    val paths: List<String>,
    /** Whether the book has a download recorded (it was present, or linked this run). */
    val linked: Boolean,
)

object DuplicateFinder {
    /**
     * A "place" is a folder: the files of one book in one folder (an MP3-per-chapter
     * book's chapters) are one copy. Files loose in the download folder's root share a
     * place, so two copies side by side there are not told apart.
     */
    fun placeOf(file: MatchFile): String = "folder:${file.folderPath}"

    /**
     * Books found in more than one place: a recorded download plus confident matches in
     * another folder, or (not linked) confident matches in two or more folders.
     *
     * @param matches [DiscoveryPlan.matches].
     * @param recorded each book's recorded download, when it is present (or just linked).
     * @param skipBookIds books not to report (a download under way may be mid-write).
     */
    fun find(
        matches: Map<String, List<MatchFile>>,
        recorded: Map<String, RecordedPlace>,
        skipBookIds: Set<String>,
    ): List<Duplicate> {
        val out = mutableListOf<Duplicate>()
        for ((bookId, files) in matches) {
            if (bookId in skipBookIds) continue
            val own = recorded[bookId]
            val elsewhere = files.groupBy(::placeOf).filterKeys { it != own?.place }
            val places = elsewhere.size + (if (own != null) 1 else 0)
            if (places < 2) continue
            val others = elsewhere.entries.sortedWith(compareBy(NaturalOrder) { it.key }).map { (_, inPlace) ->
                inPlace.sortedWith(compareBy(NaturalOrder) { it.name }).first().displayPath
            }
            out.add(Duplicate(bookId, listOfNotNull(own?.displayPath) + others, linked = own != null))
        }
        return out
    }
}

/** A list cut to at most [max] items, and whether anything was cut. */
data class Capped<T>(val items: List<T>, val truncated: Boolean) {
    companion object {
        fun <T> of(list: List<T>, max: Int): Capped<T> =
            if (list.size <= max) Capped(list, false) else Capped(list.take(max), true)
    }
}

/** A stored location as a person reads it; [inFolder]: [path] is relative to the download folder. */
data class DisplayPath(val path: String, val inFolder: Boolean)

/**
 * A stored location as a person reads it: relative to the download folder ([base]: its
 * SAF document id or directory path) when it lies inside it. Otherwise a SAF document id
 * names its storage (`primary:Old/Book.m4b` → `Internal storage/Old/Book.m4b`) and a
 * path is kept whole.
 */
fun relativeDisplayPath(location: String, base: String?, isDocumentId: Boolean): DisplayPath {
    if (!base.isNullOrEmpty()) {
        val prefix = if (isDocumentId && base.endsWith(":")) base else base.trimEnd('/') + "/"
        if (location.startsWith(prefix)) return DisplayPath(location.removePrefix(prefix), inFolder = true)
    }
    if (!isDocumentId || ':' !in location) return DisplayPath(location, inFolder = false)
    val volume = location.substringBefore(':')
    val rest = location.substringAfter(':')
    val shown = when (volume) {
        "primary" -> "Internal storage/$rest"
        "raw" -> rest // the Downloads provider's raw:/storage/… ids are already a path
        else -> "$volume/$rest" // a removable card, by its volume id
    }
    return DisplayPath(shown, inFolder = false)
}

/** "2 - x" before "10 - x": chapter files sort the way a player plays them. */
object NaturalOrder : Comparator<String> {
    private val CHUNK = "\\d+|\\D+".toRegex()

    override fun compare(a: String, b: String): Int {
        val left = CHUNK.findAll(a.lowercase(Locale.US)).map { it.value }.toList()
        val right = CHUNK.findAll(b.lowercase(Locale.US)).map { it.value }.toList()
        for (i in 0 until minOf(left.size, right.size)) {
            val x = left[i]
            val y = right[i]
            val bothNumbers = x[0].isDigit() && y[0].isDigit()
            val cmp = if (bothNumbers) {
                val trimmedX = x.trimStart('0')
                val trimmedY = y.trimStart('0')
                if (trimmedX.length != trimmedY.length) trimmedX.length - trimmedY.length else trimmedX.compareTo(trimmedY)
            } else {
                x.compareTo(y)
            }
            if (cmp != 0) return cmp
        }
        return left.size - right.size
    }
}

/** A recorded download task, reduced to what the verify step needs. */
data class TaskRow(val asin: String, val status: String, val outputPath: String)

object ReconcilePolicy {
    /** More than this share of recorded downloads going missing at once needs confirming. */
    const val MASS_MISSING_FRACTION = 0.25
    /** …and at least this many: losing 2 of 4 books is not a mass event. */
    const val MASS_MISSING_MIN = 5

    private val ACTIVE_STATUSES = setOf(
        "queued", "downloading", "paused", "decrypting", "joining", "validating", "copying", "encoding",
    )

    /**
     * Whether marking [missing] of [recorded] downloads as gone looks like a storage
     * problem (an unmounted card, a moved folder) rather than the user deleting books.
     */
    fun isMassMissing(missing: Int, recorded: Int): Boolean =
        missing >= MASS_MISSING_MIN && missing > recorded * MASS_MISSING_FRACTION

    /**
     * The saved download of every book, by the rule the Library uses
     * (`src/services/downloadTasks.ts`): the newest task per book represents it, except
     * that an in-flight task beats a finished one; it is saved when it is `completed`
     * **with** an output path. [newestFirst] is in `created_at DESC` order, as the
     * bridge lists it. A book being downloaded again is therefore not verified.
     */
    fun savedDownloads(newestFirst: List<TaskRow>): Map<String, String> =
        representatives(newestFirst)
            .filter { it.status == "completed" && it.outputPath.isNotBlank() }
            .associate { it.asin to it.outputPath }

    /**
     * Books with a download under way: an in-flight task, or a finished part of a
     * multi-part book with no saved file yet. Discovery leaves them alone — a file being
     * written right now must not be linked as the finished book.
     */
    fun busyBooks(newestFirst: List<TaskRow>): Set<String> =
        representatives(newestFirst)
            .filter { it.status in ACTIVE_STATUSES || (it.status == "completed" && it.outputPath.isBlank()) }
            .map { it.asin }
            .toSet()

    /**
     * Whether [bookId] is as the run found it, so a change planned from that snapshot may
     * still be applied: no download of it has started since ([busyNow]), and its saved
     * download ([savedNow]) is the one the run checked ([checked]; absent when it had
     * none). A book downloaded, re-linked or cleared in the meantime is left alone — the
     * scan of a large folder takes a while, and the user may act during it.
     */
    fun unchangedSince(
        bookId: String,
        checked: Map<String, String>,
        savedNow: Map<String, String>,
        busyNow: Set<String>,
    ): Boolean = bookId !in busyNow && savedNow[bookId] == checked[bookId]

    private fun representatives(newestFirst: List<TaskRow>): Collection<TaskRow> {
        val representative = LinkedHashMap<String, TaskRow>()
        for (task in newestFirst) {
            val current = representative[task.asin]
            if (current == null || (task.status in ACTIVE_STATUSES && current.status !in ACTIVE_STATUSES)) {
                representative[task.asin] = task
            }
        }
        return representative.values
    }
}

/**
 * An audio file in the download folder, its size in bytes and when it was last modified
 * (epoch ms); -1 when unknown.
 */
data class FolderEntry(val file: MatchFile, val size: Long, val modified: Long = -1L)

/**
 * The single-book check before a download: is this book's download already sitting
 * where a download would put it?
 */
object ExpectedFiles {
    /**
     * Pick the file to link from the [entries] of the book's expected folder, or null
     * when not certain.
     *
     * @param expectedName the file name the naming pattern gives the book (its
     *   extension is ignored: a download keeps the source's).
     * @param expected the server's files (name, size) in playback order, when known.
     *   Several → a multi-file book: every one must be there by name with its size, and
     *   the first is linked, as a download records it. One → the file named
     *   [expectedName] must have that size. None → a single non-empty file named
     *   [expectedName].
     * @param legacy compare [expectedName] by [LegacyNames.sameFileName] instead of
     *   exactly, to find a download saved under the old naming rules. The server's file
     *   names ([expected]) are always compared exactly: the naming rules don't make them.
     */
    fun pick(
        entries: List<FolderEntry>,
        expectedName: String,
        expected: List<Pair<String, Long>>?,
        legacy: Boolean = false,
    ): FolderEntry? {
        if (expected != null && expected.size > 1) {
            val byName = entries.associateBy { it.file.name }
            val complete = expected.all { (name, size) ->
                val entry = byName[name] ?: return@all false
                entry.size >= 0 && (size <= 0 || entry.size == size)
            }
            return if (complete) byName[expected[0].first] else null
        }

        val stem = expectedName.substringBeforeLast('.', expectedName)
        val named = if (legacy) {
            entries.filter { LegacyNames.sameFileName(it.file.name, expectedName) }
        } else {
            entries.filter { it.file.name.substringBeforeLast('.', it.file.name) == stem }
        }
        val entry = named.singleOrNull() ?: return null
        if (entry.size <= 0) return null
        val expectedSize = expected?.singleOrNull()?.second
        return if (expectedSize == null || expectedSize <= 0 || entry.size == expectedSize) entry else null
    }
}

/**
 * Names a download got under the naming rules before 2026-12 (`file::paths` in the Rust
 * core), which files saved then still carry. `nativeBuildFilePath` now gives these books
 * a different path, so the single-book check ([ExpectedFiles]) falls back to this.
 *
 * What changed: a `/` inside a value ("AC/DC") split the path into extra folders and is
 * now `∕`; a `\` in a file name was `_` and is now dropped; quotes were ASCII and are now
 * typographic; a trailing ". ." kept a space and is now trimmed; an over-long name was cut
 * with "..." and is now cut clean; a title ending in the extension got it twice
 * ("X.m4b.m4b", now "X.m4b"). None of that touches a name's letters and digits, so names
 * are compared by those alone ([key]); an over-long one by its start, since the two rules
 * cut it at slightly different places.
 *
 * Only for names the naming pattern makes, in the one folder a download would use: never
 * for the folder-wide scan, which matches by title words and tags anyway.
 */
object LegacyNames {
    /** Extensions a book file can have; stripped (repeatedly) before comparing. */
    private val BOOK_EXTENSIONS = setOf("m4b", "m4a", "mp3", "mp4", "aac", "ogg", "opus", "flac", "wav")

    /** Both names at least this long (UTF-8 bytes) can have been cut (the cap is 255). */
    private const val CUT_NAME_BYTES = 200

    /** A cut name is compared by its first letters and digits, at least this many. */
    private const val CUT_KEY_CHARS = 64

    /** The letters and digits of [name], lower-cased (any script). */
    fun key(name: String): String {
        val normalized = Normalizer.normalize(name, Normalizer.Form.NFKC).lowercase(Locale.ROOT)
        val out = StringBuilder(normalized.length)
        var i = 0
        while (i < normalized.length) {
            val cp = normalized.codePointAt(i)
            if (Character.isLetterOrDigit(cp)) out.appendCodePoint(cp)
            i += Character.charCount(cp)
        }
        return out.toString()
    }

    /** Whether two folder or file-stem names are the same name under either rule set. */
    fun sameName(a: String, b: String): Boolean {
        val ka = key(a)
        val kb = key(b)
        if (ka.isEmpty() || kb.isEmpty()) return false
        if (ka == kb) return true
        val cut = a.toByteArray(Charsets.UTF_8).size >= CUT_NAME_BYTES &&
            b.toByteArray(Charsets.UTF_8).size >= CUT_NAME_BYTES
        val (short, long) = if (ka.length <= kb.length) ka to kb else kb to ka
        return cut && short.length >= CUT_KEY_CHARS && long.startsWith(short)
    }

    /** [sameName] for two file names, ignoring their (possibly doubled) extensions. */
    fun sameFileName(a: String, b: String): Boolean = sameName(stem(a), stem(b))

    private fun stem(fileName: String): String {
        var name = fileName
        while (true) {
            val ext = name.substringAfterLast('.', "")
            if (ext.isEmpty() || ext.lowercase(Locale.ROOT) !in BOOK_EXTENSIONS) return name
            name = name.substringBeforeLast('.')
        }
    }

    /**
     * The folder-and-file layouts a download of [relative] (today's path) may have been
     * saved under: today's, and, if a value held a `/` (now `∕`), the old split one.
     */
    fun layouts(relative: String): List<List<String>> {
        fun parts(path: String) = path.split('/').filter { it.isNotEmpty() }
        return listOf(parts(relative), parts(relative.replace('∕', '/')))
            .filter { it.isNotEmpty() }
            .distinct()
    }

    /** Of the folder [names] in one place, the one [wanted] means: exactly, else by [sameName] if only one fits. */
    fun pickFolder(names: List<String>, wanted: String): String? =
        names.firstOrNull { it == wanted } ?: names.filter { sameName(it, wanted) }.singleOrNull()
}
