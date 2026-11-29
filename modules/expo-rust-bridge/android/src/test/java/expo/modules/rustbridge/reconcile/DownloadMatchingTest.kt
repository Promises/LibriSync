package expo.modules.rustbridge.reconcile

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The pure half of the download folder reconcile.
 * Run: ./gradlew :expo-rust-bridge:testDebugUnitTest
 */
class DownloadMatchingTest {

    private fun file(path: String, key: String = "k:$path"): MatchFile {
        val parts = path.split('/')
        return MatchFile(key, "content://x/$path", parts.dropLast(1), parts.last())
    }

    private val library = listOf(
        MatchBook("B000000001", "All These Worlds", listOf("Dennis E. Taylor"), "Bobiverse"),
        MatchBook("B000000002", "Dune", listOf("Frank Herbert")),
        MatchBook("B000000003", "Dune Messiah", listOf("Frank Herbert")),
        MatchBook("B000000004", "Project Hail Mary", listOf("Andy Weir")),
        MatchBook("9781234567897", "Project Hail Mary", listOf("Andy Weir")),
        MatchBook("chirp_42", "The Spider-Man Chronicles", listOf("Stan Lee")),
    )
    private val matcher = ReconcileMatcher(library)

    // ---- matching -------------------------------------------------------------------

    @Test
    fun namingPatternFolderMatchesTheBook() {
        val match = matcher.match(file("Dennis E. Taylor/Bobiverse 3 - All These Worlds/Bobiverse 3 - All These Worlds.m4b"))
        assertEquals("B000000001", (match as FileMatch.Match).bookId)
    }

    /** Book 1's title is the series name, so it is in every path of the series. */
    private val seriesWhoseFirstTitleIsTheSeries = ReconcileMatcher(listOf(
        MatchBook("B08V8B2CGV", "Dungeon Crawler Carl", listOf("Matt Dinniman"), "Dungeon Crawler Carl", 1.0),
        MatchBook("B0934GTSGT", "Carl's Doomsday Scenario", listOf("Matt Dinniman"), "Dungeon Crawler Carl", 2.0),
        MatchBook("B094XCNV6G", "The Dungeon Anarchist's Cookbook", listOf("Matt Dinniman"), "Dungeon Crawler Carl", 3.0),
        MatchBook("B09ZJ82C7Y", "The Butcher's Masquerade", listOf("Matt Dinniman"), "Dungeon Crawler Carl", 5.0),
    ))

    @Test
    fun theSeriesNumberInThePathPicksTheBookWhenTheFirstTitleIsTheSeriesName() {
        // Paths exactly as the phone's naming pattern wrote them (seen on a Pixel 10).
        for ((path, id) in listOf(
            "Matt Dinniman/Dungeon Crawler Carl 2 - Carls Doomsday Scenario/Dungeon Crawler Carl 2 - Carl's Doomsday Scenario.m4b" to "B0934GTSGT",
            "Matt Dinniman/Dungeon Crawler Carl 3 - The Dungeon Anarchist's Cookbook/Dungeon Crawler Carl 3 - The Dungeon Anarchist's Cookbook.m4b" to "B094XCNV6G",
            "Matt Dinniman/Dungeon Crawler Carl 5 - The Butcher's Masquerade/Dungeon Crawler Carl 5 - The Butcher's Masquerade.m4b" to "B09ZJ82C7Y",
            "Matt Dinniman/Dungeon Crawler Carl 1 - Dungeon Crawler Carl/Dungeon Crawler Carl 1 - Dungeon Crawler Carl.m4b" to "B08V8B2CGV",
        )) {
            val match = seriesWhoseFirstTitleIsTheSeries.match(file(path))
            assertTrue("$path → $match", match is FileMatch.Match && match.bookId == id)
        }
    }

    @Test
    fun seriesPositionsParseFromBothStores() {
        assertEquals(2.0, parseSeriesSequence("2")!!, 0.0)
        assertEquals(2.5, parseSeriesSequence("2.5")!!, 0.0)
        assertEquals(3.0, parseSeriesSequence(3.0)!!, 0.0)
        assertNull(parseSeriesSequence("Book Three"))
        assertNull(parseSeriesSequence(null))
    }

    @Test
    fun productIdInThePathWinsOutright() {
        val match = matcher.match(file("misc/B000000002_download.m4b"))
        assertEquals(FileMatch.Match("B000000002", ReconcileMatcher.ID_SCORE), match)
    }

    @Test
    fun chirpStyleIdsWithUnderscoresAreFound() {
        val match = matcher.match(file("chirp_42.m4a"))
        assertEquals("chirp_42", (match as FileMatch.Match).bookId)
    }

    @Test
    fun aLongerTitleDoesNotStealTheShorterOnesFile() {
        assertEquals("B000000003", (matcher.match(file("Frank Herbert/Dune Messiah/Dune Messiah.m4b")) as FileMatch.Match).bookId)
        assertEquals("B000000002", (matcher.match(file("Frank Herbert/Dune/Dune.m4b")) as FileMatch.Match).bookId)
    }

    @Test
    fun theSameTitleInTwoStoresIsAmbiguousNotGuessed() {
        val match = matcher.match(file("Andy Weir/Project Hail Mary/Project Hail Mary.m4b"))
        assertTrue(match is FileMatch.Ambiguous)
        assertEquals(setOf("B000000004", "9781234567897"), (match as FileMatch.Ambiguous).bookIds.toSet())
    }

    @Test
    fun titleWordsRunTogetherInTheFileNameStillMatch() {
        val match = matcher.match(file("Stan Lee/TheSpiderManChronicles.mp3"))
        assertEquals("chirp_42", (match as FileMatch.Match).bookId)
    }

    @Test
    fun accentsAndPunctuationAreIgnored() {
        val m = ReconcileMatcher(listOf(MatchBook("B0ACCENT01", "Les Misérables: Tome Premier", listOf("Victor Hugo"))))
        val match = m.match(file("Victor Hugo/Les Miserables - Tome Premier.m4b"))
        assertEquals("B0ACCENT01", (match as FileMatch.Match).bookId)
    }

    @Test
    fun anUnrelatedFileMatchesNothing() {
        assertEquals(FileMatch.None, matcher.match(file("Podcasts/Episode 12 - Interview.mp3")))
    }

    @Test
    fun aShortTitleOnlyMatchesAnExactFileName() {
        val m = ReconcileMatcher(listOf(MatchBook("B0SHORT001", "It", listOf("Stephen King"))))
        assertEquals("B0SHORT001", (m.match(file("It.m4b")) as FileMatch.Match).bookId)
        assertEquals(FileMatch.None, m.match(file("Itinerary.m4b")))
    }

    @Test
    fun indexedMatchingAgreesWithScoringEveryBook() {
        // The index must only skip books that would score nothing: compare against a
        // matcher holding just the expected book.
        val paths = listOf(
            "Dennis E. Taylor/Bobiverse 3 - All These Worlds/01 - Opening.mp3",
            "Frank Herbert/Dune Messiah/Dune Messiah.m4b",
            "Stan Lee/The Spider-Man Chronicles.m4a",
        )
        for (path in paths) {
            val full = matcher.match(file(path))
            val id = (full as FileMatch.Match).bookId
            val alone = ReconcileMatcher(library.filter { it.id == id }).match(file(path)) as FileMatch.Match
            assertEquals(alone.score, full.score)
        }
    }

    @Test
    fun matchingThousandsOfFilesAgainstThousandsOfBooksIsFast() {
        val books = (1..3000).map { MatchBook("B0%08d".format(it), "Saga Volume Title Number $it Of Many", listOf("Author $it")) }
        val files = (1..1500).map { file("Author $it/Saga Volume Title Number $it Of Many/Track $it.mp3") }
        val m = ReconcileMatcher(books)
        val started = System.nanoTime()
        files.forEach { m.match(it) }
        val elapsedMs = (System.nanoTime() - started) / 1_000_000
        assertTrue("took $elapsedMs ms", elapsedMs < 10_000)
    }

    // ---- discovery planning ---------------------------------------------------------

    @Test
    fun chaptersOfOneBookLinkItsFirstFileOnce() {
        val files = listOf(
            file("Dennis E. Taylor/Bobiverse 3 - All These Worlds/10 - Ten.mp3"),
            file("Dennis E. Taylor/Bobiverse 3 - All These Worlds/2 - Two.mp3"),
            file("Dennis E. Taylor/Bobiverse 3 - All These Worlds/1 - One.mp3"),
        )
        val plan = DiscoveryPlanner.plan(files, matcher, emptySet(), emptyMap(), emptySet())
        assertEquals(1, plan.links.size)
        assertEquals("B000000001", plan.links[0].bookId)
        assertEquals("1 - One.mp3", plan.links[0].file.name)
        assertEquals(0, plan.unmatchedFiles)
    }

    @Test
    fun aBookFoundInTwoFoldersIsReportedNotLinked() {
        val files = listOf(
            file("Frank Herbert/Dune/Dune.m4b"),
            file("Backup/Frank Herbert/Dune/Dune.m4b"),
        )
        val plan = DiscoveryPlanner.plan(files, matcher, emptySet(), emptyMap(), emptySet())
        assertTrue(plan.links.isEmpty())
        assertEquals(1, plan.ambiguous.size)
        assertEquals(listOf("B000000002"), plan.ambiguous[0].bookIds)
    }

    @Test
    fun presentBooksAndLinkedFilesAreLeftAlone() {
        val linked = file("Frank Herbert/Dune/Dune.m4b", key = "linked")
        val sibling = file("Frank Herbert/Dune Messiah/Dune Messiah.m4b")
        val plan = DiscoveryPlanner.plan(
            listOf(linked, sibling), matcher,
            linkedFileKeys = setOf("linked"),
            linkedFolders = mapOf("Frank Herbert/Dune" to "B000000002"),
            skipBookIds = setOf("B000000002", "B000000003"),
        )
        assertTrue(plan.links.isEmpty())
        assertEquals(0, plan.unmatchedFiles)
    }

    @Test
    fun tracksBesideALinkedBookAreNotGivenToAWeakerSameTitledBook() {
        // A LibriVox book's tracks: the first is linked (to a book not among the
        // candidates); its siblings must not be adopted by a server book of the same name.
        val m = ReconcileMatcher(listOf(MatchBook("B0PRIDE001", "Pride and Prejudice", listOf("Jane Austen"))))
        val files = listOf(
            file("Austen/Pride/prideandprejudice_01_austen_64kb.mp3", key = "first"),
            file("Austen/Pride/prideandprejudice_02_austen_64kb.mp3"),
        )
        val plan = DiscoveryPlanner.plan(
            files, m, linkedFileKeys = setOf("first"),
            linkedFolders = mapOf("Austen/Pride" to "librivox_123"), skipBookIds = setOf("librivox_123"),
        )
        assertTrue(plan.links.isEmpty())
        assertEquals(0, plan.unmatchedFiles)
    }

    @Test
    fun aStrongMatchBesideALinkedBookIsStillLinked() {
        // An author folder holding two single-file books: the second is its own book.
        val files = listOf(
            file("Frank Herbert/Dune.m4b", key = "linked"),
            file("Frank Herbert/Dune Messiah.m4b"),
        )
        val plan = DiscoveryPlanner.plan(
            files, matcher, linkedFileKeys = setOf("linked"),
            linkedFolders = mapOf("Frank Herbert" to "B000000002"), skipBookIds = setOf("B000000002"),
        )
        assertEquals(listOf("B000000003"), plan.links.map { it.bookId })
    }

    @Test
    fun unmatchedFilesAreCounted() {
        val plan = DiscoveryPlanner.plan(listOf(file("random.mp3"), file("Notes/voice memo.m4a")), matcher, emptySet(), emptyMap(), emptySet())
        assertEquals(2, plan.unmatchedFiles)
    }

    @Test
    fun naturalOrderSortsChapterNumbersNumerically() {
        val sorted = listOf("10 - x.mp3", "2 - x.mp3", "01 - x.mp3", "Intro.mp3").sortedWith(NaturalOrder)
        assertEquals(listOf("01 - x.mp3", "2 - x.mp3", "10 - x.mp3", "Intro.mp3"), sorted)
    }

    // ---- policy ---------------------------------------------------------------------

    @Test
    fun massMissingNeedsAQuarterAndAtLeastFive() {
        assertFalse(ReconcilePolicy.isMassMissing(missing = 4, recorded = 4))
        assertFalse(ReconcilePolicy.isMassMissing(missing = 5, recorded = 20))
        assertTrue(ReconcilePolicy.isMassMissing(missing = 6, recorded = 20))
        assertTrue(ReconcilePolicy.isMassMissing(missing = 1000, recorded = 1000))
        assertFalse(ReconcilePolicy.isMassMissing(missing = 0, recorded = 0))
    }

    @Test
    fun savedDownloadsFollowTheLibrarysRule() {
        val tasks = listOf(
            // newest first
            TaskRow("A", "completed", "content://a"),
            TaskRow("A", "completed", "content://a-old"),
            TaskRow("B", "failed", ""),
            TaskRow("B", "completed", "content://b"),
            TaskRow("C", "completed", "content://c"),
            TaskRow("C", "downloading", ""), // re-downloading: in flight beats finished
            TaskRow("D", "completed", ""), // a finished part, not a saved book
        )
        assertEquals(mapOf("A" to "content://a"), ReconcilePolicy.savedDownloads(tasks))
        // In flight (C) or between parts (D): discovery must not link a half-written file.
        assertEquals(setOf("C", "D"), ReconcilePolicy.busyBooks(tasks))
    }

    // ---- single-book check ----------------------------------------------------------

    private fun entry(name: String, size: Long) = FolderEntry(file("Author/Book/$name"), size)

    @Test
    fun singleFileIsFoundByNameAndSize() {
        val entries = listOf(entry("Book.m4b", 1000), entry("cover.mp3", 5))
        assertEquals("Book.m4b", ExpectedFiles.pick(entries, "Book.m4b", listOf("Book.m4b" to 1000L))?.file?.name)
        assertNull(ExpectedFiles.pick(entries, "Book.m4b", listOf("Book.m4b" to 999L)))
        // The download keeps the source extension; the pattern's .m4b is a placeholder.
        assertEquals("Book.m4a", ExpectedFiles.pick(listOf(entry("Book.m4a", 7)), "Book.m4b", null)?.file?.name)
        assertNull(ExpectedFiles.pick(listOf(entry("Book.m4a", 0)), "Book.m4b", null))
        assertNull(ExpectedFiles.pick(listOf(entry("Book.m4a", 7), entry("Book.mp3", 7)), "Book.m4b", null))
    }

    @Test
    fun multiFileBookNeedsEveryFile() {
        val expected = listOf("01 - One.mp3" to 10L, "02 - Two.mp3" to 20L)
        val complete = listOf(entry("02 - Two.mp3", 20), entry("01 - One.mp3", 10))
        assertEquals("01 - One.mp3", ExpectedFiles.pick(complete, "Book.m4b", expected)?.file?.name)
        assertNull(ExpectedFiles.pick(listOf(entry("01 - One.mp3", 10)), "Book.m4b", expected))
        assertNull(ExpectedFiles.pick(listOf(entry("01 - One.mp3", 10), entry("02 - Two.mp3", 19)), "Book.m4b", expected))
    }
}
