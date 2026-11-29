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

/** What a file matched. */
sealed class FileMatch {
    object None : FileMatch()
    /** Two or more books score too close to call. Never guessed. */
    data class Ambiguous(val bookIds: List<String>) : FileMatch()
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
                return FileMatch.Ambiguous(listOf(best.book.id) + close.map { it.first.book.id })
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

/** Files that could belong to more than one book, or a book found in more than one place. */
data class AmbiguousFind(val files: List<String>, val bookIds: List<String>)

data class DiscoveryPlan(
    val links: List<PlannedLink>,
    val ambiguous: List<AmbiguousFind>,
    /** Audio files that matched no book and aren't part of a linked book's folder. */
    val unmatchedFiles: Int,
)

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
     * Decide which unlinked files to link to which books.
     *
     * @param files every audio file in the download folder (one tree walk).
     * @param linkedFileKeys files already some book's recorded download.
     * @param linkedFolders non-root folders holding a linked file → that file's book.
     * @param skipBookIds books discovery must not link: their recorded download is present
     *   or can't be checked, or a download of them is under way.
     *
     * A book's files are linked only when its best-scoring files are all in one folder;
     * of the files matched to it there, the first by name is linked — the same file a
     * download records for a multi-file book (its first track). A book found in two
     * folders is reported as ambiguous, never guessed.
     */
    fun plan(
        files: List<MatchFile>,
        matcher: ReconcileMatcher,
        linkedFileKeys: Set<String>,
        linkedFolders: Map<String, String>,
        skipBookIds: Set<String>,
    ): DiscoveryPlan {
        val ambiguous = mutableListOf<AmbiguousFind>()
        val byBook = LinkedHashMap<String, MutableList<Pair<MatchFile, Int>>>()
        var unmatched = 0

        for (file in files) {
            if (file.key in linkedFileKeys) continue
            val folderBook = if (file.folderPath.isNotEmpty()) linkedFolders[file.folderPath] else null

            when (val match = matcher.match(file)) {
                FileMatch.None -> if (folderBook == null) unmatched++
                is FileMatch.Ambiguous -> if (folderBook == null) {
                    ambiguous.add(AmbiguousFind(listOf(file.displayPath), match.bookIds))
                }
                is FileMatch.Match -> {
                    if (folderBook != null && folderBook != match.bookId && match.score < STRONG_SCORE) continue
                    if (match.bookId in skipBookIds) continue
                    byBook.getOrPut(match.bookId) { mutableListOf() }.add(file to match.score)
                }
            }
        }

        val links = mutableListOf<PlannedLink>()
        for ((bookId, matched) in byBook) {
            val best = matched.maxOf { it.second }
            val bestFolders = matched.filter { it.second == best }.map { it.first.folderPath }.toSet()
            if (bestFolders.size > 1) {
                ambiguous.add(AmbiguousFind(matched.filter { it.second == best }.map { it.first.displayPath }, listOf(bookId)))
                continue
            }
            val folder = bestFolders.single()
            val first = matched.map { it.first }
                .filter { it.folderPath == folder }
                .minWithOrNull(compareBy(NaturalOrder) { it.name })
                ?: continue
            links.add(PlannedLink(bookId, first))
        }
        return DiscoveryPlan(links, ambiguous, unmatched)
    }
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

/** An audio file in the download folder and its size in bytes (-1 when unknown). */
data class FolderEntry(val file: MatchFile, val size: Long)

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
     */
    fun pick(entries: List<FolderEntry>, expectedName: String, expected: List<Pair<String, Long>>?): FolderEntry? {
        if (expected != null && expected.size > 1) {
            val byName = entries.associateBy { it.file.name }
            val complete = expected.all { (name, size) ->
                val entry = byName[name] ?: return@all false
                entry.size >= 0 && (size <= 0 || entry.size == size)
            }
            return if (complete) byName[expected[0].first] else null
        }

        val stem = expectedName.substringBeforeLast('.', expectedName)
        val named = entries.filter { it.file.name.substringBeforeLast('.', it.file.name) == stem }
        val entry = named.singleOrNull() ?: return null
        if (entry.size <= 0) return null
        val expectedSize = expected?.singleOrNull()?.second
        return if (expectedSize == null || expectedSize <= 0 || entry.size == expectedSize) entry else null
    }
}
