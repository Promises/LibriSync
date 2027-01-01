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
        assertTrue(plan.ambiguous.isEmpty())
        val duplicates = DuplicateFinder.find(plan.matches, emptyMap(), emptySet())
        assertEquals(
            listOf(Duplicate("B000000002", listOf("Backup/Frank Herbert/Dune/Dune.m4b", "Frank Herbert/Dune/Dune.m4b"), linked = false)),
            duplicates,
        )
    }

    @Test
    fun anUnclearMatchCarriesEachCandidatesScore() {
        val plan = DiscoveryPlanner.plan(
            listOf(file("Andy Weir/Project Hail Mary/Project Hail Mary.m4b")), matcher, emptySet(), emptyMap(), emptySet(),
        )
        val unclear = plan.ambiguous.single()
        assertEquals("Andy Weir/Project Hail Mary/Project Hail Mary.m4b", unclear.file.displayPath)
        assertEquals(setOf("B000000004", "9781234567897"), unclear.candidates.map { it.bookId }.toSet())
        // Same title, same author: identical scores, which is why it can't be called.
        assertEquals(1, unclear.candidates.map { it.score }.toSet().size)
        assertTrue(unclear.candidates.all { it.score >= ReconcileMatcher.MIN_MATCH_SCORE })
    }

    @Test
    fun unmatchedFilesAreNamed() {
        val plan = DiscoveryPlanner.plan(listOf(file("random.mp3")), matcher, emptySet(), emptyMap(), emptySet())
        assertEquals(listOf("random.mp3"), plan.unmatched.map { it.displayPath })
    }

    // ---- identity tags --------------------------------------------------------------

    @Test
    fun tagsPlaceFilesTheNamesCannot() {
        val files = listOf(
            file("Unknown/Track 01.mp3"),
            file("Unknown/Track 02.mp3"),
            file("Andy Weir/Project Hail Mary/Project Hail Mary.m4b"), // two books share this title
        )
        val reads = mutableListOf<String>()
        val tags = mapOf(
            "Track 01.mp3" to listOf("chirp_42"),
            "Track 02.mp3" to listOf("chirp_42"),
            "Project Hail Mary.m4b" to listOf("9781234567897"),
        )
        val plan = DiscoveryPlanner.plan(files, matcher, emptySet(), emptyMap(), emptySet()) {
            reads.add(it.name); tags[it.name].orEmpty()
        }
        assertEquals(setOf("chirp_42", "9781234567897"), plan.links.map { it.bookId }.toSet())
        assertEquals("Track 01.mp3", plan.links.first { it.bookId == "chirp_42" }.file.name)
        assertEquals(listOf("Track 01.mp3", "Track 02.mp3", "Project Hail Mary.m4b"), reads)
        assertEquals(3, plan.matchedByTag)
        assertTrue(plan.ambiguous.isEmpty())
        assertEquals(0, plan.unmatchedFiles)
    }

    /** Review finding: one file's tags must never speak for another file in its folder. */
    @Test
    fun twoBooksInOneFolderAreEachLinkedToTheirOwnFile() {
        // The folder listing returns b before a; names place neither.
        val files = listOf(file("Shelf/b.m4b"), file("Shelf/a.m4b"))
        val tags = mapOf("b.m4b" to listOf("B000000002"), "a.m4b" to listOf("B000000003"))
        val plan = DiscoveryPlanner.plan(files, matcher, emptySet(), emptyMap(), emptySet()) { tags[it.name].orEmpty() }
        val linked = plan.links.associate { it.bookId to it.file.name }
        assertEquals(mapOf("B000000002" to "b.m4b", "B000000003" to "a.m4b"), linked)
    }

    @Test
    fun filesTheNamesMatchAreNeverOpened() {
        val files = listOf(file("Frank Herbert/Dune Messiah/Dune Messiah.m4b"))
        val plan = DiscoveryPlanner.plan(files, matcher, emptySet(), emptyMap(), emptySet()) {
            error("read ${it.name}")
        }
        assertEquals(listOf("B000000003"), plan.links.map { it.bookId })
        assertEquals(0, plan.tagReads)
    }

    @Test
    fun tagsNamingTwoBooksOrNoneLeaveTheFileAsItWas() {
        val files = listOf(file("x/a.mp3"), file("y/b.mp3"), file("z/c.mp3"))
        val plan = DiscoveryPlanner.plan(files, matcher, emptySet(), emptyMap(), emptySet()) {
            when (it.name) {
                "a.mp3" -> listOf("B000000002", "B000000003") // disagree
                "b.mp3" -> listOf("NOT_A_BOOK1")
                else -> throw IllegalStateException("unreadable")
            }
        }
        assertTrue(plan.links.isEmpty())
        assertEquals(3, plan.unmatchedFiles)
    }

    @Test
    fun matchIdsIgnoresCaseAndWhitespace() {
        assertEquals("chirp_42", matcher.matchIds(listOf(" CHIRP_42 ")))
        assertEquals("B000000004", matcher.matchIds(listOf("b000000004")))
        assertNull(matcher.matchIds(emptyList()))
    }

    // ---- duplicates -----------------------------------------------------------------

    @Test
    fun aPresentBookWithACopyInAnotherFolderIsADuplicate() {
        val recorded = file("Frank Herbert/Dune/Dune.m4b", key = "linked")
        val copy = file("Old/Dune.m4b")
        val plan = DiscoveryPlanner.plan(
            listOf(recorded, copy), matcher,
            linkedFileKeys = setOf("linked"),
            linkedFolders = mapOf("Frank Herbert/Dune" to "B000000002"),
            skipBookIds = setOf("B000000002"),
        )
        // Nothing changes for it…
        assertTrue(plan.links.isEmpty())
        // …but it is reported, the recorded file first.
        val duplicates = DuplicateFinder.find(
            plan.matches,
            mapOf("B000000002" to RecordedPlace(DuplicateFinder.placeOf(recorded), recorded.displayPath)),
            emptySet(),
        )
        assertEquals(
            listOf(Duplicate("B000000002", listOf("Frank Herbert/Dune/Dune.m4b", "Old/Dune.m4b"), linked = true)),
            duplicates,
        )
    }

    @Test
    fun chaptersInOneFolderAreOneCopy() {
        val folder = "Dennis E. Taylor/Bobiverse 3 - All These Worlds"
        val first = file("$folder/1 - One.mp3", key = "first")
        val plan = DiscoveryPlanner.plan(
            listOf(first, file("$folder/2 - Two.mp3"), file("$folder/3 - Three.mp3")), matcher,
            linkedFileKeys = setOf("first"),
            linkedFolders = mapOf(folder to "B000000001"),
            skipBookIds = setOf("B000000001"),
        )
        val recorded = mapOf("B000000001" to RecordedPlace(DuplicateFinder.placeOf(first), first.displayPath))
        assertTrue(DuplicateFinder.find(plan.matches, recorded, emptySet()).isEmpty())
    }

    @Test
    fun aRecordedFileOutsideTheFolderPlusACopyInsideIsADuplicate() {
        val plan = DiscoveryPlanner.plan(listOf(file("Frank Herbert/Dune/Dune.m4b")), matcher, emptySet(), emptyMap(), setOf("B000000002"))
        val duplicates = DuplicateFinder.find(
            plan.matches, mapOf("B000000002" to RecordedPlace("outside:old", "Old Audiobooks/Dune.m4b")), emptySet(),
        )
        assertEquals(listOf("Old Audiobooks/Dune.m4b", "Frank Herbert/Dune/Dune.m4b"), duplicates.single().paths)
    }

    @Test
    fun anOlderMp3BesideTheM4bOfTheSameBookIsNeitherLinkedNorReported() {
        // Saved as .mp3 by an older version, downloaded again as .m4b: both stay in the folder.
        val m4b = file("Frank Herbert/Dune/Dune.m4b")
        val mp3 = file("Frank Herbert/Dune/Dune.mp3")
        val linked = DiscoveryPlanner.plan(
            listOf(mp3, m4b), matcher, setOf(m4b.key), mapOf(m4b.folderPath to "B000000002"), setOf("B000000002"),
        )
        assertTrue(linked.links.isEmpty())
        assertTrue(linked.unmatched.isEmpty())
        val recorded = mapOf("B000000002" to RecordedPlace(DuplicateFinder.placeOf(m4b), m4b.displayPath))
        assertTrue(DuplicateFinder.find(linked.matches, recorded, emptySet()).isEmpty())

        // With nothing recorded (a reinstall), the scan picks the M4B.
        val fresh = DiscoveryPlanner.plan(listOf(mp3, m4b), matcher, emptySet(), emptyMap(), emptySet())
        assertEquals(listOf(PlannedLink("B000000002", m4b)), fresh.links)
    }

    @Test
    fun booksBeingDownloadedAreNotReportedAsDuplicates() {
        val files = listOf(file("Frank Herbert/Dune/Dune.m4b"), file("Backup/Dune/Dune.m4b"))
        val plan = DiscoveryPlanner.plan(files, matcher, emptySet(), emptyMap(), setOf("B000000002"))
        assertTrue(DuplicateFinder.find(plan.matches, emptyMap(), skipBookIds = setOf("B000000002")).isEmpty())
    }

    // ---- report helpers -------------------------------------------------------------

    @Test
    fun longListsAreCappedAndFlagged() {
        val capped = Capped.of((1..2500).toList(), 2000)
        assertEquals(2000, capped.items.size)
        assertEquals(1, capped.items.first())
        assertTrue(capped.truncated)
        assertEquals(Capped(listOf(1, 2), false), Capped.of(listOf(1, 2), 2))
    }

    @Test
    fun storedLocationsReadRelativeToTheDownloadFolder() {
        assertEquals(
            DisplayPath("Author/Book.m4b", inFolder = true),
            relativeDisplayPath("primary:Audiobooks/Author/Book.m4b", "primary:Audiobooks", isDocumentId = true),
        )
        // Not a prefix match on the name: "Audiobooks2" is another folder.
        assertEquals(
            DisplayPath("Internal storage/Audiobooks2/Book.m4b", inFolder = false),
            relativeDisplayPath("primary:Audiobooks2/Book.m4b", "primary:Audiobooks", isDocumentId = true),
        )
        // Saved before the folder was changed, or on a card: the path on its storage.
        assertEquals(
            DisplayPath("1234-5678/Old/Book.m4b", inFolder = false),
            relativeDisplayPath("1234-5678:Old/Book.m4b", "primary:Audiobooks", isDocumentId = true),
        )
        // A tree at the storage root.
        assertEquals(
            DisplayPath("Audiobooks/Book.m4b", inFolder = true),
            relativeDisplayPath("primary:Audiobooks/Book.m4b", "primary:", isDocumentId = true),
        )
        assertEquals(DisplayPath("A/B.mp3", true), relativeDisplayPath("/sdcard/Books/A/B.mp3", "/sdcard/Books", isDocumentId = false))
        assertEquals(DisplayPath("/other/B.mp3", false), relativeDisplayPath("/other/B.mp3", "/sdcard/Books", isDocumentId = false))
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

    @Test
    fun booksChangedDuringTheScanAreLeftAlone() {
        // What the run checked: A and B saved (both found missing), C not downloaded.
        val checked = mapOf("A" to "content://a", "B" to "content://b")
        val before = listOf(TaskRow("A", "completed", "content://a"), TaskRow("B", "completed", "content://b"))
        fun unchanged(id: String, now: List<TaskRow>) = ReconcilePolicy.unchangedSince(
            id, checked, ReconcilePolicy.savedDownloads(now), ReconcilePolicy.busyBooks(now),
        )

        // Nothing happened: missing books may be cleared, an undownloaded one linked.
        assertTrue(unchanged("A", before))
        assertTrue(unchanged("C", before))

        // A re-download of A started, B was saved again elsewhere, C finished downloading.
        val after = listOf(
            TaskRow("A", "downloading", ""),
            TaskRow("A", "completed", "content://a"),
            TaskRow("B", "completed", "content://b-new"),
            TaskRow("C", "completed", "content://c"),
        ) + before
        assertFalse(unchanged("A", after))
        assertFalse(unchanged("B", after))
        assertFalse(unchanged("C", after))

        // The user marked B not downloaded meanwhile: nothing left to clear.
        val cleared = listOf(TaskRow("A", "completed", "content://a"))
        assertFalse(unchanged("B", cleared))
    }

    @Test
    fun skippedBooksAreNotLinkedButStillCountAsMatched() {
        // How automatic runs leave books the user marked not downloaded alone.
        val files = listOf(file("Andy Weir/Project Hail Mary/01 - Chapter.mp3"), file("Frank Herbert/Dune Messiah.m4b"))
        val plan = DiscoveryPlanner.plan(
            files, ReconcileMatcher(library), emptySet(), emptyMap(), skipBookIds = setOf("B000000003"),
        )
        assertTrue(plan.links.none { it.bookId == "B000000003" })
        assertTrue(plan.unmatched.none { it.name == "Dune Messiah.m4b" })
        assertTrue("B000000003" in plan.matches)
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

    // ---- names from the naming rules before 2026-12 ----------------------------------

    @Test
    fun `legacy names match what the old rules wrote`() {
        // Old → new: ASCII quotes, a backslash as "_", a kept trailing space, a doubled
        // extension; none of it changes the letters and digits.
        assertTrue(LegacyNames.sameFileName("\"Hello\" World.m4b", "“Hello” World.m4b"))
        assertTrue(LegacyNames.sameFileName("Back_slash.m4b", "Backslash.m4b"))
        assertTrue(LegacyNames.sameFileName("Vol. 1. .m4b", "Vol. 1.m4b"))
        assertTrue(LegacyNames.sameFileName("Title.m4b.m4b", "Title.m4b"))
        assertTrue(LegacyNames.sameName("Jr. ", "Jr"))
        // Other scripts keep their letters; a name of no letters at all matches nothing.
        assertTrue(LegacyNames.sameFileName("Война и мир.m4b", "Война и мир.mp3"))
        assertFalse(LegacyNames.sameFileName("Война.m4b", "Мир.m4b"))
        assertFalse(LegacyNames.sameFileName("???.m4b", "!!!.m4b"))
        assertFalse(LegacyNames.sameFileName("Book 1.m4b", "Book 2.m4b"))
        assertFalse(LegacyNames.sameFileName("Book.m4b", "Book Two.m4b"))
    }

    @Test
    fun `legacy over-long names match by their start`() {
        val full = "A Very Long Title ".repeat(20).trim()
        val old = full.take(239) + "..."   // cut with an ellipsis
        val new = full.take(246).trimEnd() // cut clean
        assertTrue(LegacyNames.sameName(old, new))
        // Short names are never compared by prefix.
        assertFalse(LegacyNames.sameName("A Very Long Title", "A Very Long Title Two"))
    }

    @Test
    fun `legacy layouts include the old split for a slash inside a value`() {
        assertEquals(
            listOf(
                listOf("AC∕DC", "Back in Black", "Back in Black.m4b"),
                listOf("AC", "DC", "Back in Black", "Back in Black.m4b"),
            ),
            LegacyNames.layouts("AC∕DC/Back in Black/Back in Black.m4b"),
        )
        assertEquals(listOf(listOf("A", "B.m4b")), LegacyNames.layouts("A/B.m4b"))
    }

    @Test
    fun `legacy folder pick prefers the exact name and refuses a tie`() {
        assertEquals("Jr", LegacyNames.pickFolder(listOf("Jr. ", "Jr"), "Jr"))
        assertEquals("Jr. ", LegacyNames.pickFolder(listOf("Jr. ", "Other"), "Jr"))
        assertNull(LegacyNames.pickFolder(listOf("Jr. ", "Jr.."), "Jr"))
    }

    @Test
    fun `expected files pick by legacy name only when asked`() {
        val entries = listOf(entry("Vol. 1. .m4b", 1000))
        assertNull(ExpectedFiles.pick(entries, "Vol. 1.m4b", null))
        assertEquals("Vol. 1. .m4b", ExpectedFiles.pick(entries, "Vol. 1.m4b", null, legacy = true)?.file?.name)
        assertNull(ExpectedFiles.pick(entries, "Vol. 1.m4b", listOf("x" to 999L), legacy = true))
    }
}
