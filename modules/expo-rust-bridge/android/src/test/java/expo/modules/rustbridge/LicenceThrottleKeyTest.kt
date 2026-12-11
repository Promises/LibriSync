package expo.modules.rustbridge

import org.junit.Assert.assertEquals
import org.junit.Test

/** Run: ./gradlew :expo-rust-bridge:testDebugUnitTest */
class LicenceThrottleKeyTest {
    @Test
    fun caseVariantsOfOneAccountShareOneKey() {
        // The database matches account ids case-insensitively, so the gate must too.
        assertEquals(
            LicenceThrottleKey.of("amzn1.account.ABC:us"),
            LicenceThrottleKey.of("AMZN1.account.abc:US "),
        )
        assertEquals("license_throttled_until_amzn1.account.abc:us", LicenceThrottleKey.of("amzn1.account.ABC:us"))
    }

    @Test
    fun noAccountIdUsesTheSharedKey() {
        assertEquals("license_throttled_until", LicenceThrottleKey.of(null))
        assertEquals("license_throttled_until", LicenceThrottleKey.of("  "))
        assertEquals(listOf("license_throttled_until"), LicenceThrottleKey.candidates(null))
    }

    @Test
    fun readersAlsoCheckTheExactCaseKeyEarlierBuildsWrote() {
        assertEquals(
            listOf("license_throttled_until_amzn1.account.abc:us", "license_throttled_until_amzn1.account.ABC:us"),
            LicenceThrottleKey.candidates("amzn1.account.ABC:us"),
        )
    }

    @Test
    fun anAlreadyNormalisedIdHasOneCandidate() {
        assertEquals(listOf("license_throttled_until_user@example.com"), LicenceThrottleKey.candidates("user@example.com"))
    }
}
