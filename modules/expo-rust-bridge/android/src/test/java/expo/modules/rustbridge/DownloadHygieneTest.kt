package expo.modules.rustbridge

import expo.modules.rustbridge.workers.AccountRotation
import expo.modules.rustbridge.workers.SignInRejection
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Copyright tag, cover checks, storage pre-flight and the persistent-401 counter.
 * Run: ./gradlew :expo-rust-bridge:testDebugUnitTest
 */
class DownloadHygieneTest {
    private val mb = 1024L * 1024

    // --- CopyrightTag (upstream 178b7ee1, pipeline/args.rs) ---

    @Test
    fun theFilesOwnCopyrightWinsAndIsNormalisedAsLibationDoes() {
        assertEquals(
            "©2024 Bentley Little ℗2025 Journalstone",
            CopyrightTag.choose("&#169;2024 Bentley Little (P)2025 Journalstone", "©1999 Other"),
        )
    }

    @Test
    fun theCatalogueCopyrightIsOnlyTheFallback() {
        assertEquals("©2019 Pub;℗2019 Pub", CopyrightTag.choose(null, "©2019 Pub;(P)2019 Pub"))
        assertEquals("©2019 Pub", CopyrightTag.choose("   ", " ©2019 Pub "))
    }

    @Test
    fun noCopyrightAnywhereWritesNoneAndNeverInventsOne() {
        assertNull(CopyrightTag.choose(null, null))
        assertNull(CopyrightTag.choose("", "  "))
        // A JSON null or a number from the book map is not a copyright line.
        assertNull(CopyrightTag.choose(null, org.json.JSONObject.NULL))
        assertNull(CopyrightTag.choose(null, 2024))
    }

    // --- CoverImage (upstream 9f255a3b, pipeline/sidecars.rs) ---

    private fun bytes(vararg b: Int) = ByteArray(b.size) { b[it].toByte() }

    @Test
    fun coversAreRecognisedByTheirMagicBytes() {
        assertEquals("jpg", CoverImage.sniff(bytes(0xFF, 0xD8, 0xFF, 0xE0, 0x00)))
        assertEquals("png", CoverImage.sniff(bytes(0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00)))
        assertEquals("webp", CoverImage.sniff("RIFF\u0000\u0000\u0000\u0000WEBPVP8 ".toByteArray(Charsets.ISO_8859_1)))
    }

    @Test
    fun anythingElseIsNoCover() {
        assertNull(CoverImage.sniff(ByteArray(0)))
        assertNull(CoverImage.sniff(bytes(0xFF, 0xD8)))
        assertNull(CoverImage.sniff("<!DOCTYPE html><html>".toByteArray()))
        assertNull(CoverImage.sniff("RIFF\u0000\u0000\u0000\u0000WAVE".toByteArray(Charsets.ISO_8859_1)))
        assertNull(CoverImage.sniff("RIFF".toByteArray()))
    }

    // --- StoragePreflight (upstream 77f518f8, f8c5f0da, ad590326) ---

    @Test
    fun anUnknownSizeNeedsTheFixedFloor() {
        assertEquals(450 * mb, StoragePreflight.requiredBytes(0, writtenTwice = true))
        assertEquals(450 * mb, StoragePreflight.requiredBytes(-1, writtenTwice = false))
    }

    @Test
    fun aKnownSizeNeedsItsCopiesPlusHeadroom() {
        assertEquals(300 * mb + StoragePreflight.HEADROOM, StoragePreflight.requiredBytes(150 * mb, writtenTwice = true))
        assertEquals(150 * mb + StoragePreflight.HEADROOM, StoragePreflight.requiredBytes(150 * mb, writtenTwice = false))
        assertEquals(Long.MAX_VALUE, StoragePreflight.requiredBytes(Long.MAX_VALUE / 2, writtenTwice = true))
    }

    @Test
    fun aPausedDownloadsPartialIsCountedButTheDecryptStillNeedsTheWholeBook() {
        // 150 MB book, 100 MB already in the cache: 50 MB more to fetch, then 150 MB decrypted.
        assertEquals(
            50 * mb + 150 * mb + StoragePreflight.HEADROOM,
            StoragePreflight.requiredBytes(150 * mb, writtenTwice = true, alreadyHave = 100 * mb),
        )
        // A partial larger than the announced size (a changed file) counts as nothing to fetch.
        assertEquals(
            150 * mb + StoragePreflight.HEADROOM,
            StoragePreflight.requiredBytes(150 * mb, writtenTwice = true, alreadyHave = 400 * mb),
        )
    }

    @Test
    fun fullDiskTextIsRecognisedInEveryWording() {
        for (text in listOf(
            "/data/user/0/x/cache/audiobooks/B0.aaxc: open failed: ENOSPC (No space left on device)",
            "Download failed: No space left on device (os error 28)",
            "write failed: EDQUOT (Disk quota exceeded)",
            ffmpegFailureMessage("[aac] av_interleaved_write_frame(): No space left on device"),
        )) assertTrue(text, StoragePreflight.indicatesDiskFull(text))
        assertFalse(StoragePreflight.indicatesDiskFull("Network error: timed out"))
        assertFalse(StoragePreflight.indicatesDiskFull(null))
    }

    @Test
    fun theFailedVolumeIsNamedWithItsFreeSpace() {
        val text = StoragePreflight.ranOutMessage(12 * mb, StoragePreflight.TARGET_VOLUME)
        assertTrue(text.contains("12 MB free on the download folder's storage"))
        assertTrue(StoragePreflight.ranOutMessage(null, StoragePreflight.TARGET_VOLUME).contains("on the download folder's storage"))
        assertTrue(
            StoragePreflight.notEnoughMessage(450 * mb, 80 * mb, StoragePreflight.CACHE_VOLUME)
                .contains("450 MB free on the phone's internal storage, 80 MB available")
        )
    }

    @Test
    fun theHaltNoteSaysWhatHappenedToTheRestOfTheQueue() {
        assertEquals("", StoragePreflight.haltNote(0, 0))
        assertEquals(
            " 1 other download was paused; resume it from Settings → Downloads once there is room.",
            StoragePreflight.haltNote(1, 0),
        )
        val both = StoragePreflight.haltNote(2, 3)
        assertTrue(both.contains("2 other downloads were paused"))
        assertTrue(both.contains("3 waiting books were taken out of the queue"))
    }

    // --- SignInRejection (upstream 4a70c41f) ---

    @Test
    fun aPersistent401IsRecognisedFromRustsWording() {
        assertTrue(SignInRejection.isUnauthorized("internal", "API request failed: API request failed: {\"message\":\"Unauthorized\"}"))
        assertTrue(SignInRejection.isUnauthorized("internal", "API request failed: {\"message\":\"Request could not be authenticated\"}"))
        assertTrue(SignInRejection.isUnauthorized(null, "API request failed: Audible did not accept this request's credentials: x"))
        // A refused refresh is an expired sign-in, handled on its own; other failures aren't 401s.
        assertFalse(SignInRejection.isUnauthorized("auth_expired", "{\"message\":\"Unauthorized\"}"))
        assertFalse(SignInRejection.isUnauthorized("network", "Network error"))
        assertFalse(SignInRejection.isUnauthorized("internal", "API request failed: Server error"))
    }

    @Test
    fun theEnvelopesHttpStatusDecidesWhenItIsThere() {
        // The status is believed over the wording, both ways.
        assertTrue(SignInRejection.isUnauthorized("internal", "API request failed: something", httpStatus = 401))
        assertFalse(SignInRejection.isUnauthorized("internal", "{\"message\":\"Unauthorized\"}", httpStatus = 500))
        assertFalse(SignInRejection.isUnauthorized("internal", "{\"message\":\"Unauthorized\"}", httpStatus = 403))
        // A refused refresh stays an expired sign-in even with a 401 status.
        assertFalse(SignInRejection.isUnauthorized("auth_expired", "x", httpStatus = 401))
    }

    @Test
    fun aRejectedRunCountsOnceHoweverManyAttemptsItTakes() {
        var runs = SignInRejection.Runs(0, null)
        // Run 1, retried twice by WorkManager: one run.
        repeat(3) { runs = SignInRejection.record(runs, "work@1000", rejected = true) }
        assertEquals(1, runs.count)
        runs = SignInRejection.record(runs, "work@2000", rejected = true)
        assertFalse(SignInRejection.shouldNotify(runs.count))
        runs = SignInRejection.record(runs, "work@3000", rejected = true)
        assertEquals(SignInRejection.RUNS_BEFORE_NOTICE, runs.count)
        assertTrue(SignInRejection.shouldNotify(runs.count))
    }

    @Test
    fun anAcceptedRunResetsTheCount() {
        var runs = SignInRejection.Runs(2, "work@2000")
        runs = SignInRejection.record(runs, "work@3000", rejected = false)
        assertEquals(SignInRejection.Runs(0, null), runs)
        runs = SignInRejection.record(runs, "work@4000", rejected = true)
        assertEquals(1, runs.count)
    }

    @Test
    fun retriesOfARunKeepItsTokenAndANewRunGetsAnother() {
        // First attempt: a new run.
        assertEquals("w1@100", SignInRejection.runToken("w1", attempt = 0, stored = "w1@50", nowMs = 100))
        // A retry keeps the run it belongs to.
        assertEquals("w1@100", SignInRejection.runToken("w1", attempt = 2, stored = "w1@100", nowMs = 900))
        // A retry with no stored run, or another work's, starts one.
        assertEquals("w1@900", SignInRejection.runToken("w1", attempt = 1, stored = null, nowMs = 900))
        assertEquals("w1@900", SignInRejection.runToken("w1", attempt = 1, stored = "w2@100", nowMs = 900))
    }

    // --- StoragePreflight: where the floors apply, and the MP3 encode ---

    @Test
    fun aDrmFreeBookOfUnknownSizeNeedsOnlyTheSmallFloor() {
        assertEquals(
            StoragePreflight.MIN_FREE_UNKNOWN_SIZE,
            StoragePreflight.requiredBytes(0, writtenTwice = false, unknownFloor = StoragePreflight.MIN_FREE_UNKNOWN_SIZE),
        )
        assertTrue(StoragePreflight.MIN_FREE_UNKNOWN_SIZE < StoragePreflight.MIN_FREE_BEFORE_REQUEST)
    }

    @Test
    fun theMp3SplitOfADecryptedBookNeedsAThirdCopy() {
        // 150 MB book: download, decrypted copy, then chapter MP3s while both are still there.
        assertEquals(
            450 * mb + StoragePreflight.HEADROOM,
            StoragePreflight.requiredBytes(150 * mb, writtenTwice = true, mp3Split = true),
        )
        assertEquals(
            50 * mb + 300 * mb + StoragePreflight.HEADROOM,
            StoragePreflight.requiredBytes(150 * mb, writtenTwice = true, alreadyHave = 100 * mb, mp3Split = true),
        )
        assertEquals(Long.MAX_VALUE, StoragePreflight.requiredBytes(Long.MAX_VALUE / 3, writtenTwice = true, mp3Split = true))
    }

    @Test
    fun aRefusalDropsTheHeldBooksOnlyWhenNoBookCouldStart() {
        assertTrue(StoragePreflight.nothingFits(StoragePreflight.MIN_FREE_UNKNOWN_SIZE - 1))
        // Below the Audible floor, a DRM-free book can still start: nothing is dropped.
        assertFalse(StoragePreflight.nothingFits(StoragePreflight.MIN_FREE_BEFORE_REQUEST - 1))
    }

    @Test
    fun aWriteThatRanOutIsRecognisedAfterItIsExplainedButAPreflightRefusalIsNot() {
        assertTrue(StoragePreflight.indicatesDiskFull(StoragePreflight.ranOutMessage(5 * mb, StoragePreflight.CACHE_VOLUME)))
        assertTrue(StoragePreflight.indicatesDiskFull(StoragePreflight.ranOutMessage(null, StoragePreflight.TARGET_VOLUME)))
        assertFalse(
            StoragePreflight.indicatesDiskFull(
                StoragePreflight.notEnoughMessage(450 * mb, 80 * mb, StoragePreflight.CACHE_VOLUME)
            )
        )
    }

    @Test
    fun aPlansSizeIsKnownOnlyWhenEveryPartStatesOne() {
        // Pure: org.json is only a stub in Android unit tests.
        assertEquals(300 * mb, DownloadPlan.totalContentBytes(listOf(100 * mb, 200 * mb)))
        assertEquals(0L, DownloadPlan.totalContentBytes(listOf(100 * mb, 0L)))
        assertEquals(0L, DownloadPlan.totalContentBytes(emptyList()))
        assertEquals(0L, DownloadPlan.totalContentBytes(listOf(Long.MAX_VALUE, 1L)))
    }

    // --- AccountRotation ---

    @Test
    fun eachRunStartsAfterTheAccountServedLast() {
        val ids = listOf("a:us", "b:uk", "c:de")
        assertEquals(listOf(0, 1, 2), AccountRotation.order(ids, null))
        assertEquals(listOf(1, 2, 0), AccountRotation.order(ids, "a:us"))
        assertEquals(listOf(0, 1, 2), AccountRotation.order(ids, "c:de"))
        // Compared as the database compares ids.
        assertEquals(listOf(2, 0, 1), AccountRotation.order(ids, " B:UK "))
        // An account since removed: the stored order.
        assertEquals(listOf(0, 1, 2), AccountRotation.order(ids, "gone:us"))
        assertEquals(emptyList<Int>(), AccountRotation.order(emptyList(), "a:us"))
    }
}
