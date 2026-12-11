package expo.modules.rustbridge

import java.util.Locale

/**
 * The SharedPreferences key of an account's licence-throttle cooldown.
 *
 * The database matches account ids case-insensitively, so the same account can reach this
 * code as `amzn1.account.ABC:us` from one caller and `amzn1.account.abc:us` from another.
 * Keyed on the id exactly, a cooldown recorded under one spelling was invisible under the
 * other, and a case variant skipped the gate. The key is therefore the trimmed, lowercased
 * id. Builds before this wrote the exact id, so readers also check that spelling until the
 * cooldown it holds (at most an hour) has run out.
 */
object LicenceThrottleKey {
    const val PREFIX = "license_throttled_until"

    /** The key a cooldown is written under: per account, or shared when there is no id. */
    fun of(accountId: String?): String {
        val normalised = accountId?.trim()?.lowercase(Locale.ROOT)?.takeIf { it.isNotEmpty() }
        return if (normalised != null) "${PREFIX}_$normalised" else PREFIX
    }

    /** Every key a cooldown for [accountId] may be stored under: [of] first, then the legacy exact-case key. */
    fun candidates(accountId: String?): List<String> {
        val key = of(accountId)
        val legacy = accountId?.takeIf { it.isNotBlank() }?.let { "${PREFIX}_$it" }
        return if (legacy == null || legacy == key) listOf(key) else listOf(key, legacy)
    }
}
