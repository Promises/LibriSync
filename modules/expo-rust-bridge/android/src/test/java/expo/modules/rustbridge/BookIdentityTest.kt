package expo.modules.rustbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Run: ./gradlew :expo-rust-bridge:testDebugUnitTest */
class BookIdentityTest {

    @Test
    fun audibleBooksCarryTheirAsin() {
        val ids = BookIdentity.of(mapOf("audible_asin" to "B00I2VWW5U", "source" to "audible"))!!
        assertEquals(listOf("LIBRISYNC_SOURCE" to "audible", "LIBRISYNC_ID" to "B00I2VWW5U",
            "ASIN" to "B00I2VWW5U", "LIBRISYNC_TAGS" to "1"), ids.pairs())
    }

    @Test
    fun storeBooksCarryTheirIsbnAndNoAsin() {
        val args = BookIdentity.ffmpegArgs(mapOf(
            "audible_asin" to "audiobooksdotcom_207032", "source" to "audiobooksdotcom", "isbn" to "9781470380281",
        ))
        assertEquals(listOf(
            "-metadata", "LIBRISYNC_SOURCE=audiobooksdotcom",
            "-metadata", "LIBRISYNC_ID=audiobooksdotcom_207032",
            "-metadata", "ISBN=9781470380281",
            "-metadata", "LIBRISYNC_TAGS=1",
        ), args)
    }

    @Test
    fun rowsFromBeforeTheSourceColumnAreAudible() {
        assertEquals("audible", BookIdentity.of(mapOf("audible_asin" to "B000000001", "isbn" to null))!!.source)
    }

    @Test
    fun nothingIsWrittenWithoutAnIdOrForAValueThatIsntPlain() {
        assertNull(BookIdentity.of(null))
        assertNull(BookIdentity.of(mapOf("source" to "audible")))
        assertNull(BookIdentity.of(mapOf("audible_asin" to "B0 \"x\"", "source" to "audible")))
        assertTrue(BookIdentity.ffmpegArgs(mapOf("audible_asin" to "a;b")).isEmpty())
    }
}
