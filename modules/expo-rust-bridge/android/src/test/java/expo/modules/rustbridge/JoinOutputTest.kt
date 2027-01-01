package expo.modules.rustbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * What a joined plan's parts become; the bitrate cases are `pipeline/args.rs`'s.
 * Run: ./gradlew :expo-rust-bridge:testDebugUnitTest
 */
class JoinOutputTest {
    private fun ch(title: String, start: Long, end: Long) = PlanChapter(title, start, end)

    @Test
    fun mp3PartsBecomeAnM4bWhenTheFormatIsSingleFile() {
        val output = JoinOutput.of(listOf("/c/1-part1.mp3", "/c/1-part2.MP3"), mp3Format = false)
        assertEquals(JoinOutput.ENCODE_TO_M4B, output)
        assertEquals("m4b", output.extension)
        assertEquals("encoding", output.stage)
        assertEquals(listOf("-c:a", "aac", "-b:a", "96k"), output.audioArgs(96))
    }

    @Test
    fun mp3PartsAreCopiedWhenTheFormatIsMp3() {
        val output = JoinOutput.of(listOf("/c/1-part1.mp3"), mp3Format = true)
        assertEquals(JoinOutput.COPY_TO_MP3, output)
        assertEquals("mp3", output.extension)
        assertEquals("joining", output.stage)
        assertEquals(listOf("-c:a", "copy"), output.audioArgs(96))
    }

    @Test
    fun aacPartsAreCopiedIntoAnM4bInBothFormats() {
        for (mp3Format in listOf(false, true)) {
            val output = JoinOutput.of(listOf("/c/1-part1.m4a", "/c/1-part2.m4a"), mp3Format)
            assertEquals(JoinOutput.COPY_TO_M4B, output)
            assertEquals("m4b", output.extension)
            assertEquals("joining", output.stage)
            assertEquals(listOf("-c:a", "copy"), output.audioArgs(96))
        }
    }

    @Test
    fun aSettingChangedDuringTheJoinDoesNotEncodeTwice() {
        for (mp3Format in listOf(false, true)) {
            assertEquals(false, JoinOutput.ENCODE_TO_M4B.splitsToMp3(mp3Format))
            assertEquals(true, JoinOutput.COPY_TO_MP3.splitsToMp3(mp3Format))
            assertEquals(mp3Format, JoinOutput.COPY_TO_M4B.splitsToMp3(mp3Format))
        }
    }

    @Test
    fun bitrateIsTheHighestPartsClampedAsOnTheServer() {
        assertEquals(64, JoinOutput.aacKbps(emptyList()))
        assertEquals(64, JoinOutput.aacKbps(listOf(null)))
        assertEquals(64, JoinOutput.aacKbps(listOf(0L)))
        assertEquals(64, JoinOutput.aacKbps(listOf(32_000L)))
        assertEquals(96, JoinOutput.aacKbps(listOf(64_000L, null, 96_500L)))
        assertEquals(128, JoinOutput.aacKbps(listOf(320_000L)))
    }

    @Test
    fun spaceIsForTheEncodedBookNotItsSource() {
        // 10 h at 64 kbps, from a 32 kbps source half that size.
        assertEquals(288_000_000L, JoinOutput.encodedBytes(36_000_000L, 64, 144_000_000L))
        assertEquals(288_000_000L, JoinOutput.encodedBytes(null, 64, 144_000_000L))
    }

    @Test
    fun totalDurationNeedsEveryPart() {
        assertEquals(3_000L, JoinOutput.totalDurationMs(listOf(1_000L, 2_000L)))
        assertNull(JoinOutput.totalDurationMs(listOf(1_000L, null)))
        assertNull(JoinOutput.totalDurationMs(emptyList()))
    }

    @Test
    fun oneFileKeepsThePlansChapterTimes() {
        val plan = listOf(ch("Intro", 0, 60_000), ch("", 60_000, 120_000))
        assertEquals(
            listOf(ch("Intro", 0, 60_000), ch("Chapter 2", 60_000, 120_000)),
            JoinOutput.chapters(plan, listOf(120_500L))
        )
    }

    @Test
    fun aChapterPerPartIsTimedByTheParts() {
        val plan = listOf(ch("One", 0, 60_000), ch("Two", 60_000, 120_000))
        assertEquals(
            listOf(ch("One", 0, 60_400), ch("Two", 60_400, 120_900)),
            JoinOutput.chapters(plan, listOf(60_400L, 60_500L))
        )
        assertEquals(plan, JoinOutput.chapters(plan, listOf(60_400L, null)))
    }

    @Test
    fun withoutPlanChaptersEachPartIsOne() {
        assertEquals(
            listOf(ch("Part 1", 0, 1_000), ch("Part 2", 1_000, 3_000)),
            JoinOutput.chapters(emptyList(), listOf(1_000L, 2_000L))
        )
        assertEquals(emptyList<PlanChapter>(), JoinOutput.chapters(emptyList(), listOf(1_000L, null)))
    }
}
