package expo.modules.rustbridge

import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/** Run: ./gradlew :expo-rust-bridge:testDebugUnitTest */
class PlanSafetyTest {

    @Test
    fun storeIdsAreSafeBookIds() {
        for (id in listOf("B07NP9L44Y", "chirp_42", "librivox_123", "9781234567897")) {
            assertTrue(id, PlanSafety.isSafeBookId(id))
        }
    }

    @Test
    fun idsThatCouldNameAPathAreRefused() {
        for (id in listOf("", " ", "../x", "a/b", "a\\b", "..", "x..y", "a\nb", "a\u0000b")) {
            assertFalse(id, PlanSafety.isSafeBookId(id))
        }
    }

    @Test
    fun onlyPlainFileNamesAreSafe() {
        for (name in listOf("Book.m4b", "001.m4a", "B07NP9L44Y.aaxc", "..hidden.mp3")) {
            assertTrue(name, PlanSafety.isSafeFileName(name))
        }
        for (name in listOf("", ".", "..", "../x.m4b", "/data/x.m4b", "a\\b.mp3", "a\tb.mp3")) {
            assertFalse(name, PlanSafety.isSafeFileName(name))
        }
    }

    @Test
    fun aPlanWithAnUnsafeIdOrNameIsRefused() {
        val ok = DownloadPlan(listOf(DownloadPart.PlainPart("https://x/a", emptyMap(), "Book.m4b")))
        PlanSafety.requireSafe("B0TEST0001", ok)
        PlanSafety.requireSafe("B0TEST0001", DownloadPlan(listOf(DownloadPart.ZipPart("https://x/a.zip", emptyMap()))))

        assertThrows(IllegalArgumentException::class.java) { PlanSafety.requireSafe("../B0TEST0001", ok) }
        val badName = DownloadPlan(listOf(DownloadPart.AaxcPart("https://x/a", emptyMap(), "k", "i", "../../x.aaxc")))
        assertThrows(IllegalArgumentException::class.java) { PlanSafety.requireSafe("B0TEST0001", badName) }
    }
}
