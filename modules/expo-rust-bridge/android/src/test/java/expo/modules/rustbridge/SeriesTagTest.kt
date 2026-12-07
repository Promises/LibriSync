package expo.modules.rustbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** Run: ./gradlew :expo-rust-bridge:testDebugUnitTest */
class SeriesTagTest {

    @Test
    fun wholeNumbersHaveNoFraction() {
        assertEquals("Red Rising, Book 1", SeriesTag.album("Red Rising", 1.0))
        assertEquals("Red Rising, Book 1", SeriesTag.album("Red Rising", 1.0f))
        assertEquals("Red Rising, Book 10", SeriesTag.album("Red Rising", 10))
        assertEquals("Red Rising, Book 0", SeriesTag.album("Red Rising", 0.0))
    }

    @Test
    fun realFractionsAreKept() {
        assertEquals("Saga, Book 1.5", SeriesTag.album("Saga", 1.5))
        assertEquals("Saga, Book 2.25", SeriesTag.album("Saga", "2,25"))
    }

    @Test
    fun aMissingNumberLeavesTheSeriesName() {
        assertEquals("Saga", SeriesTag.album("Saga", null))
        assertEquals("Saga", SeriesTag.album("Saga", " "))
        assertEquals("Saga", SeriesTag.album("Saga", Double.NaN))
    }

    @Test
    fun aNonNumericNumberIsShownAsGiven() {
        assertEquals("Saga, Book 1-2", SeriesTag.album("Saga", "1-2"))
    }

    @Test
    fun noSeriesNameMeansNoAlbumTag() {
        assertNull(SeriesTag.album(null, 1.0))
        assertNull(SeriesTag.album("  ", 1.0))
    }
}
