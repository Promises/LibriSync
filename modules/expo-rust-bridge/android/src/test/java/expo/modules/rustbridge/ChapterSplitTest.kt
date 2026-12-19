package expo.modules.rustbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The cases of `pipeline/chapters.rs`'s tests, so the phone splits a book as the server does.
 * Run: ./gradlew :expo-rust-bridge:testDebugUnitTest
 */
class ChapterSplitTest {
    private fun ch(title: String, start: Long, end: Long) = PlanChapter(title, start, end)

    @Test
    fun shortChaptersMergeIntoTheNextAsLibationDoes() {
        val book = listOf(
            ch("Part 1", 0, 2_000),
            ch("Chapter 1", 2_000, 2_100_000),
            ch("Chapter 2", 2_100_000, 3_720_000),
            ch("Part 2", 3_720_000, 3_722_000),
            ch("Chapter 3", 3_722_000, 6_060_000),
            ch("Chapter 4", 6_060_000, 7_500_000),
        )
        assertEquals(
            listOf(
                ch("Part 1 Chapter 1", 0, 2_100_000),
                ch("Chapter 2", 2_100_000, 3_720_000),
                ch("Part 2 Chapter 3", 3_720_000, 6_060_000),
                ch("Chapter 4", 6_060_000, 7_500_000),
            ),
            ChapterSplit.combineShort(book, ChapterSplit.MIN_SPLIT_CHAPTER_MS)
        )
    }

    @Test
    fun aRunOfShortChaptersMergesUntilLongEnoughAndAShortLastOneStays() {
        val book = listOf(
            ch("A", 0, 1_000),
            ch("B", 1_000, 2_000),
            ch("C", 2_000, 3_500),
            ch("D", 3_500, 60_000),
            ch("End", 60_000, 61_000),
        )
        assertEquals(
            listOf(ch("A B C", 0, 3_500), ch("D", 3_500, 60_000), ch("End", 60_000, 61_000)),
            ChapterSplit.combineShort(book, 3_000)
        )
        // Exactly the minimum is long enough; zero disables merging.
        assertEquals(2, ChapterSplit.combineShort(listOf(ch("A", 0, 3_000), ch("B", 3_000, 4_000)), 3_000).size)
        assertEquals(book, ChapterSplit.combineShort(book, 0))
        assertTrue(ChapterSplit.combineShort(emptyList(), 3_000).isEmpty())
    }

    @Test
    fun theLastChapterEndsWithTheAudio() {
        val book = listOf(ch("One", 0, 1_000), ch("Two", 1_000, 2_000))
        assertEquals(ch("Two", 1_000, 2_500), ChapterSplit.endAtDuration(book, 2_500)[1])
        assertEquals(ch("Two", 1_000, 1_800), ChapterSplit.endAtDuration(book, 1_800)[1])
        assertEquals(book, ChapterSplit.endAtDuration(book, null))
        assertEquals("ends before the last starts", book, ChapterSplit.endAtDuration(book, 900))
        assertTrue(ChapterSplit.endAtDuration(emptyList(), 5).isEmpty())
    }

    @Test
    fun normaliseDropsEmptyChaptersAndNamesUntitledOnes() {
        val out = ChapterSplit.normalise(listOf(ch(" ", 0, 1_000), ch("Gone", 1_000, 1_000), ch("B", 1_000, 2_000)))
        assertEquals(listOf(ch("Chapter 1", 0, 1_000), ch("B", 1_000, 2_000)), out)
    }

    @Test
    fun forSplitNormalisesMergesThenRunsToTheEnd() {
        val book = listOf(ch("", 0, 1_000), ch("Body", 1_000, 50_000), ch("Credits", 50_000, 51_000))
        assertEquals(
            listOf(ch("Chapter 1 Body", 0, 50_000), ch("Credits", 50_000, 52_345)),
            ChapterSplit.forSplit(book, 52_345)
        )
    }

    @Test
    fun probedSecondsRoundToMillisecondsAsRustDoes() {
        // Rust: (s.max(0.0) * 1000.0).round() — half away from zero, never negative.
        assertEquals(3_000L, ChapterSplit.secondsToMs(2.9996))
        assertEquals(2_999L, ChapterSplit.secondsToMs(2.9994))
        assertEquals(0L, ChapterSplit.secondsToMs(0.0004))
        assertEquals(1L, ChapterSplit.secondsToMs(0.0006))
        assertEquals(12_500L, ChapterSplit.secondsToMs(12.5))
        assertEquals(0L, ChapterSplit.secondsToMs(-0.4))
        assertEquals(11_839_997L, ChapterSplit.secondsToMs(11839.996526))
    }

    @Test
    fun aChapterJustUnderThreeSecondsByTruncationIsNotMerged() {
        // ffprobe's 2.9996 s: truncated it was 2 999 ms and merged into the next chapter,
        // while the server (rounding) kept it as its own file.
        val chapters = listOf(
            ch("Intro", ChapterSplit.secondsToMs(0.0), ChapterSplit.secondsToMs(2.9996)),
            ch("One", ChapterSplit.secondsToMs(2.9996), ChapterSplit.secondsToMs(600.0)),
        )
        assertEquals(chapters, ChapterSplit.forSplit(chapters, null))
    }
}
