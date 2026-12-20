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
    ) = LicenceFailureText.explain("Denied", errorCode, notEntitled, plusTitle)

    @Test
    fun aPlusRefusalExplainsMembershipAndRecovery() {
        val text = explain(notEntitled = true, plusTitle = true)
        assertTrue(text.contains("Audible Plus title"))
        assertTrue(text.contains("Sign In Again"))
    }

    @Test
    fun aGenericDenialSuggestsAnOutageThenRecovery() {
        val text = explain()
        assertTrue(text.startsWith("License request failed: Denied"))
        assertTrue(text.contains("temporary interruption of service"))
        assertTrue(text.contains("Sign In Again"))
    }

    // The in-place Sign In Again keeps the account row: nothing has to be ticked again.
    @Test
    fun theRecoveryNoLongerSaysToSignOutOrReTickMarketplaces() {
        for (text in listOf(explain(), explain(notEntitled = true, plusTitle = true))) {
            assertFalse(text.contains("sign out", ignoreCase = true))
            assertFalse(text.contains("tick", ignoreCase = true))
            assertTrue(text.contains("keeps the account's library, downloads and other marketplaces"))
        }
    }

    @Test
    fun anUnavailableAssetSaysSoInsteadOfTheRawError() {
        val text = explain(errorCode = "license_asset_unavailable")
        assertEquals(LicenceFailureText.ASSET_UNAVAILABLE, text)
        assertTrue(text.contains("pre-order"))
        assertFalse(text.contains("Denied"))
    }

    @Test
    fun anOwnedTitleNotEntitledIsReportedAsItIs() {
        assertEquals("License request failed: Denied", explain(notEntitled = true))
    }

    @Test
    fun otherFailuresAreReportedAsTheyAre() {
        for (code in listOf(null, "network", "license_throttled")) {
            assertEquals("License request failed: Denied", explain(errorCode = code))
        }
    }
}
