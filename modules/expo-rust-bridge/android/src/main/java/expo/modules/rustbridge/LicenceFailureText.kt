package expo.modules.rustbridge

/**
 * The message for a failed licence request (upstream `ContentLicenseDeniedUserMessage` and
 * `LicenseRecoveryGuidance`, Libation 14.0.1 d926b8b9 / 9c51b695).
 *
 * The recovery step upstream recommends is a fresh device registration. Here that is the
 * account's in-place "Sign In Again" (Accounts → the account), which registers the device
 * anew but keeps the account row, so its library, downloads and extra marketplaces stay, as
 * they do upstream.
 *
 * Pure logic, so it is unit-tested without Android.
 */
object LicenceFailureText {
    /** Where the fresh registration comes from; also used by the throttle hint. */
    const val SIGN_IN_AGAIN_STEP =
        "open Accounts, choose this account and tap Sign In Again. That gets a fresh device " +
            "registration and keeps the account's library, downloads and other marketplaces."

    private const val PLUS_REFUSED =
        "Audible refused the licence for this Audible Plus title. Check that your " +
            "membership is active and that the title plays in the Audible app. Heavy Plus " +
            "use can also make Audible refuse Plus titles for a day or two; try again later."

    private const val RECOVERY =
        "If it keeps failing while the title plays in the Audible app, $SIGN_IN_AGAIN_STEP"

    /**
     * `license_asset_unavailable`: Audible granted nothing downloadable (no offline URL, no
     * recording yet, or a streaming-only Widevine title). Upstream 824ff10d's AssetUnavailable.
     */
    const val ASSET_UNAVAILABLE =
        "Audible has no downloadable audio for this title right now. It may be a pre-order " +
            "that hasn't been released yet, or a title Audible only offers for streaming. " +
            "Auto-download will try it again later; signing in again won't change this."

    /**
     * @param errorCode the envelope's `error_code` (`license_denied`, `license_throttled`,
     *   `license_asset_unavailable`, …)
     * @param notEntitled the envelope's `not_entitled` flag (no ownership, not a throttle)
     * @param plusTitle the book is an Audible Plus catalogue title (`Books.is_ayce`)
     */
    fun explain(
        error: String,
        errorCode: String?,
        notEntitled: Boolean,
        plusTitle: Boolean,
    ): String {
        val raw = "License request failed: $error"
        return when {
            errorCode == "license_asset_unavailable" -> ASSET_UNAVAILABLE
            // An entitlement refusal of a Plus title (upstream b694e319): the membership may
            // have lapsed, or heavy Plus use made Audible refuse Plus titles for a while.
            notEntitled && plusTitle -> "$PLUS_REFUSED $RECOVERY"
            // Not owned and not Plus: the refusal is the answer; signing in again won't help.
            notEntitled -> raw
            // Any other refusal: possibly an outage, possibly the registration (upstream's
            // BuildDialogBodyForPossibleOutage).
            errorCode == "license_denied" ->
                "$raw\n\nThis may be a temporary interruption of service; try again later. $RECOVERY"
            else -> raw
        }
    }
}
