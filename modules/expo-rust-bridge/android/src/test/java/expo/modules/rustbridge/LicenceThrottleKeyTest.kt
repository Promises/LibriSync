package expo.modules.rustbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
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
    }

    @Test
    fun anAudibleCooldownIsTheCustomersNotTheMarketplaces() {
        // Audible throttles the login: every store it is signed in to shares the cooldown.
        assertEquals("license_throttled_until_amzn1.account.abc", LicenceThrottleKey.of("amzn1.account.ABC:us"))
        assertEquals(LicenceThrottleKey.of("amzn1.account.abc:us"), LicenceThrottleKey.of("amzn1.account.abc:uk"))
        assertEquals(LicenceThrottleKey.autoOnlyOf("amzn1.account.abc:us"), LicenceThrottleKey.autoOnlyOf("amzn1.account.abc:de"))
        assertEquals("license_auto_throttled_until_amzn1.account.abc", LicenceThrottleKey.autoOnlyOf("AMZN1.account.ABC:us "))
        // A legacy row with no provider is Audible's.
        assertEquals(LicenceThrottleKey.of("amzn1.account.abc:us"), LicenceThrottleKey.of("amzn1.account.abc:us", null))
        // Different logins stay apart.
        assertFalse(LicenceThrottleKey.of("amzn1.account.abc:us") == LicenceThrottleKey.of("amzn1.account.xyz:us"))
    }

    @Test
    fun onlyAStoreSuffixIsStripped() {
        // An id without a marketplace suffix is kept whole.
        assertEquals("license_throttled_until_user@example.com", LicenceThrottleKey.of("user@example.com"))
        assertEquals("amzn1.account.abc", LicenceThrottleKey.customerOf("amzn1.account.ABC"))
        // Never stripped down to nothing.
        assertEquals(":us", LicenceThrottleKey.customerOf(":us"))
    }

    @Test
    fun otherProvidersKeepTheWholeId() {
        // Chirp's `chirp:<id>` has a colon of its own; two Chirp accounts mustn't share a key.
        assertEquals("license_throttled_until_chirp:12", LicenceThrottleKey.of("chirp:12", "chirp"))
        assertFalse(LicenceThrottleKey.of("chirp:12", "chirp") == LicenceThrottleKey.of("chirp:34", "chirp"))
        assertEquals("license_throttled_until_x@y.z:us", LicenceThrottleKey.of("x@y.z:us", "librofm"))
        assertTrue(LicenceThrottleKey.isAudible(null))
        assertTrue(LicenceThrottleKey.isAudible(" Audible "))
        assertFalse(LicenceThrottleKey.isAudible("librofm"))
    }

    @Test
    fun noAccountIdUsesTheSharedKey() {
        assertEquals("license_throttled_until", LicenceThrottleKey.of(null))
        assertEquals("license_throttled_until", LicenceThrottleKey.of("  "))
        assertEquals(listOf("license_throttled_until"), LicenceThrottleKey.candidates(null))
        assertEquals("license_auto_throttled_until", LicenceThrottleKey.autoOnlyOf(null))
        assertEquals(listOf("license_auto_throttled_until"), LicenceThrottleKey.autoOnlyCandidates(null))
    }

    @Test
    fun readersAlsoCheckTheKeysEarlierBuildsWrote() {
        assertEquals(
            listOf(
                "license_throttled_until_amzn1.account.abc",
                // Per account, lowercased (the build before customer keys).
                "license_throttled_until_amzn1.account.abc:us",
                // Per account, exactly as given (before that).
                "license_throttled_until_amzn1.account.ABC:us",
            ),
            LicenceThrottleKey.candidates("amzn1.account.ABC:us"),
        )
        assertEquals(
            listOf("license_auto_throttled_until_amzn1.account.abc", "license_auto_throttled_until_amzn1.account.abc:us"),
            LicenceThrottleKey.autoOnlyCandidates("AMZN1.account.ABC:us"),
        )
    }

    @Test
    fun theAutoOnlyCooldownNeverHoldsAManualDownloadBack() {
        for (id in listOf("a", "amzn1.account.abc:us")) {
            for (key in LicenceThrottleKey.autoOnlyCandidates(id)) {
                assertFalse(key in LicenceThrottleKey.candidates(id))
            }
        }
    }

    @Test
    fun anAlreadyNormalisedIdHasOneCandidate() {
        assertEquals(listOf("license_throttled_until_user@example.com"), LicenceThrottleKey.candidates("user@example.com"))
    }
}
