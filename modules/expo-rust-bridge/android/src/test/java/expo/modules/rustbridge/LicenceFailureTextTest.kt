package expo.modules.rustbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Run: ./gradlew :expo-rust-bridge:testDebugUnitTest */
class LicenceFailureTextTest {
    private fun explain(
        errorCode: String? = "license_denied",
        notEntitled: Boolean = false,
        plusTitle: Boolean = false,
        hasAdditional: Boolean = false,
    ) = LicenceFailureText.explain("Denied", errorCode, notEntitled, plusTitle, hasAdditional)

    @Test
    fun aPlusRefusalExplainsMembershipAndRecovery() {
        val text = explain(notEntitled = true, plusTitle = true)
        assertTrue(text.contains("Audible Plus title"))
        assertTrue(text.contains("sign out of this account and sign in again"))
    }

    @Test
    fun aGenericDenialSuggestsAnOutageThenRecovery() {
        val text = explain()
        assertTrue(text.startsWith("License request failed: Denied"))
        assertTrue(text.contains("temporary interruption of service"))
        assertTrue(text.contains("sign in again"))
    }

    // Upstream: the extra-marketplace note only for an account that has extra marketplaces.
    @Test
    fun extraMarketplaceAdviceOnlyWhenTheAccountHasThem() {
        for (has in listOf(true, false)) {
            assertEquals(has, explain(hasAdditional = has).contains("other marketplaces"))
            assertEquals(
                has,
                explain(notEntitled = true, plusTitle = true, hasAdditional = has).contains("other marketplaces"),
            )
        }
    }

    @Test
    fun anOwnedTitleNotEntitledIsReportedAsItIs() {
        assertEquals("License request failed: Denied", explain(notEntitled = true, hasAdditional = true))
    }

    @Test
    fun otherFailuresAreReportedAsTheyAre() {
        for (code in listOf(null, "network", "license_throttled")) {
            val text = explain(errorCode = code, hasAdditional = true)
            assertEquals("License request failed: Denied", text)
            assertFalse(text.contains("marketplaces"))
        }
    }
}
