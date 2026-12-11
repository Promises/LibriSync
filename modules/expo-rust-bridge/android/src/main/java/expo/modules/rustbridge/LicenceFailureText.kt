package expo.modules.rustbridge

/**
 * The message for a failed licence request (upstream `ContentLicenseDeniedUserMessage` and
 * `LicenseRecoveryGuidance`, Libation 14.0.1 d926b8b9 / 9c51b695).
 *
 * The recovery step upstream recommends is a fresh device registration; here that is
 * signing out of the account and in again. Upstream keeps an account's extra marketplaces
 * through that. This app does not: signing out deletes the account, and with it the list
 * of extra stores it scans. So when the account has any, the message says to tick them
 * again, and only then (upstream shows the marketplace note only for an affected account).
 *
 * Pure logic, so it is unit-tested without Android.
 */
object LicenceFailureText {
    private const val PLUS_REFUSED =
        "Audible refused the licence for this Audible Plus title. Check that your " +
            "membership is active and that the title plays in the Audible app. Heavy Plus " +
            "use can also make Audible refuse Plus titles for a day or two; try again later."

    private const val SIGN_IN_AGAIN =
        "If it keeps failing while the title plays in the Audible app, sign out of this " +
            "account and sign in again."

    private const val MARKETPLACES_FORGOTTEN =
        "Signing out forgets the other marketplaces this account scans: tick them again " +
            "under Marketplaces after signing back in."

    /**
     * @param errorCode the envelope's `error_code` (`license_denied`, `license_throttled`, …)
     * @param notEntitled the envelope's `not_entitled` flag (no ownership, not a throttle)
     * @param plusTitle the book is an Audible Plus catalogue title (`Books.is_ayce`)
     * @param hasAdditionalMarketplaces the account scans stores besides its home store
     */
    fun explain(
        error: String,
        errorCode: String?,
        notEntitled: Boolean,
        plusTitle: Boolean,
        hasAdditionalMarketplaces: Boolean,
    ): String {
        val raw = "License request failed: $error"
        val recovery = if (hasAdditionalMarketplaces) "$SIGN_IN_AGAIN $MARKETPLACES_FORGOTTEN" else SIGN_IN_AGAIN
        return when {
            // An entitlement refusal of a Plus title (upstream b694e319): the membership may
            // have lapsed, or heavy Plus use made Audible refuse Plus titles for a while.
            notEntitled && plusTitle -> "$PLUS_REFUSED $recovery"
            // Not owned and not Plus: the refusal is the answer; signing in again won't help.
            notEntitled -> raw
            // Any other refusal: possibly an outage, possibly the registration (upstream's
            // BuildDialogBodyForPossibleOutage).
            errorCode == "license_denied" ->
                "$raw\n\nThis may be a temporary interruption of service; try again later. $recovery"
            else -> raw
        }
    }
}
