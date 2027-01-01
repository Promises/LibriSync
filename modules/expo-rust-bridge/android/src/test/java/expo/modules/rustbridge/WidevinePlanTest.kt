package expo.modules.rustbridge

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.json.JSONObject

/** The Widevine download path's pure parts. Run: ./gradlew :expo-rust-bridge:testDebugUnitTest */
class WidevinePlanTest {

    private fun planJson(part: String) = JSONObject("""{"parts":[$part],"embed_metadata":true}""")

    @Test
    fun aWidevinePartCarriesWhatTheDeviceLicensesAndDecryptsWith() {
        val part = JSONObject()
            .put("kind", "widevine")
            .put("url", "https://dash.example.invalid/media/B0BOOK?sig=x")
            .put("headers", JSONObject().put("User-Agent", "player"))
            .put("filename", "B0BOOK.mp4")
            .put("pssh", "AAAAWnBzc2gA")
            .put("codec", "mp4a.40.42")
            .put("duration_s", 36_062.5)
        val plan = DownloadPlan.fromJson(planJson(part.toString()))
        val widevine = plan.parts.single() as DownloadPart.WidevinePart
        assertEquals("https://dash.example.invalid/media/B0BOOK?sig=x", widevine.url)
        assertEquals(mapOf("User-Agent" to "player"), widevine.headers)
        assertEquals("B0BOOK.mp4", widevine.filename)
        assertEquals("AAAAWnBzc2gA", widevine.pssh)
        assertEquals("mp4a.40.42", widevine.codec)
        assertEquals(36_062.5, widevine.durationSec, 0.0)
        // The licence announces the size elsewhere; a plan built from the part alone
        // does not know it.
        assertEquals(0L, plan.contentBytes)
    }

    @Test
    fun aWidevinePartWithoutTheOptionalFactsStillParses() {
        val part = JSONObject().put("kind", "widevine").put("url", "https://x/y").put("filename", "y.mp4").put("pssh", "AAAA")
        val widevine = DownloadPlan.fromJson(planJson(part.toString())).parts.single() as DownloadPart.WidevinePart
        assertEquals("", widevine.codec)
        assertEquals(0.0, widevine.durationSec, 0.0)
        assertTrue(widevine.headers.isEmpty())
    }

    @Test
    fun aWidevinePartsFileNameIsCheckedLikeAnyOther() {
        PlanSafety.requireSafe(
            "B0BOOK",
            DownloadPlan(listOf(DownloadPart.WidevinePart("https://x", emptyMap(), "B0BOOK.mp4", "AAAA"))),
        )
        assertThrows(IllegalArgumentException::class.java) {
            PlanSafety.requireSafe(
                "B0BOOK",
                DownloadPlan(listOf(DownloadPart.WidevinePart("https://x", emptyMap(), "../B0BOOK.mp4", "AAAA"))),
            )
        }
    }

    @Test
    fun aWidevineBookNeedsRoomForThreeCopies() {
        val mb = 1024L * 1024L
        // The encrypted file, its decrypted samples and the clear file: the samples are
        // deleted before the M4B, so three is the most the cache holds at once.
        val needed = StoragePreflight.requiredBytes(100 * mb, writtenTwice = true, extraCopies = 1)
        assertEquals(300 * mb + StoragePreflight.HEADROOM, needed)
        // Without the extra copy, as before.
        assertEquals(200 * mb + StoragePreflight.HEADROOM, StoragePreflight.requiredBytes(100 * mb, writtenTwice = true))
        // Unknown size: the floor, whatever the copies.
        assertEquals(StoragePreflight.MIN_FREE_BEFORE_REQUEST, StoragePreflight.requiredBytes(0, writtenTwice = true, extraCopies = 1))
        // Saturating.
        assertEquals(Long.MAX_VALUE, StoragePreflight.requiredBytes(Long.MAX_VALUE / 2, writtenTwice = true, extraCopies = 1))
    }

    @Test
    fun aChunkCounterIsTheRunsIvPlusTheBlocksIntoIt() {
        val run = ByteArray(16) { 0 }
        // The IV's last byte is 0xfe: two more carries into the byte before.
        run[15] = 0xfe.toByte()
        run[14] = 0x7f
        val advanced = WidevineL1.advanceCounter(run, 2)
        val expected = ByteArray(16)
        expected[14] = 0x80.toByte()
        expected[15] = 0
        assertArrayEquals(expected, advanced)
        // The run's own IV is left as it was.
        assertArrayEquals(ByteArray(16) { if (it == 14) 0x7f else if (it == 15) 0xfe.toByte() else 0 }, run)

        // An 8-byte IV sits in the leading bytes; the count goes into the zeros after it.
        val eight = ByteArray(16)
        eight[3] = 0xab.toByte()
        val plusOne = WidevineL1.advanceCounter(eight, 1)
        assertEquals(0xab, plusOne[3].toInt() and 0xff)
        assertEquals(1, plusOne[15].toInt())
        assertEquals(0, plusOne[14].toInt())

        // A large count, more than a byte, carries as a number.
        val big = WidevineL1.advanceCounter(ByteArray(16), 0x01_00_01L)
        assertEquals(1, big[13].toInt())
        assertEquals(0, big[14].toInt())
        assertEquals(1, big[15].toInt())
        assertFalse(big.contentEquals(ByteArray(16)))
    }
}
