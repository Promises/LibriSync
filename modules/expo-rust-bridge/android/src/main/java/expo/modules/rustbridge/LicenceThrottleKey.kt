package expo.modules.rustbridge

import java.util.Locale

/**
 * The SharedPreferences keys of an account's licence-throttle cooldowns.
 *
 * Audible throttles the *customer*, not one marketplace's registration: an Audible account
 * id is `<login>:<country code>` (`amzn1.account.ABC:us`), and the same login signed in for
 * a second store (`amzn1.account.ABC:uk`) is refused just the same. A cooldown keyed on the
 * whole id let the second store keep asking, which is what prolongs a throttle. Audible
 * cooldowns are therefore keyed on the login part ([customerOf]); other providers' ids are
 * kept whole (Chirp's `chirp:<id>` has a colon of its own, and isn't a login plus store).
 *
 * The database matches account ids case-insensitively, so the same account can reach this
 * code as `amzn1.account.ABC:us` from one caller and `amzn1.account.abc:us` from another.
 * Keys are therefore trimmed and lowercased.
 *
 * Earlier builds wrote the whole id: lowercased (per-account keys), and before that exactly
 * as given. Readers check those spellings too ([candidates], [autoOnlyCandidates]) until the
 * cooldown they hold (at most an hour) has run out; writers replace them.
 *
 * Two cooldowns exist: the full one ([of]), after Audible refused a licence as throttled,
 * which holds every download back; and the auto-download one ([autoOnlyOf]), after a
 * throttled refusal the legacy AAX fallback rescued. Downloads still work then, so the user
 * may still ask for a book, but auto-download stops asking `licenserequest` for a while.
 */
object LicenceThrottleKey {
    const val PREFIX = "license_throttled_until"
    const val AUTO_ONLY_PREFIX = "license_auto_throttled_until"
    const val AUDIBLE = "audible"

    /** An Audible account id's marketplace suffix: `:us`, `:uk`, `:de`, … */
    private val STORE_SUFFIX = Regex(":[a-z]{2,3}$")

    /**
     * What a cooldown is shared by, normalised: for Audible ([provider] null or `audible`, as
     * the database defaults it) the login without its `:<country>` suffix; for any other
     * provider the whole id. Null without an id.
     */
    fun customerOf(accountId: String?, provider: String? = AUDIBLE): String? {
        val normalised = normalise(accountId) ?: return null
        if (!isAudible(provider)) return normalised
        return normalised.replace(STORE_SUFFIX, "").takeIf { it.isNotEmpty() } ?: normalised
    }

    /** The key a full cooldown is written under: per customer, or shared when there is no id. */
    fun of(accountId: String?, provider: String? = AUDIBLE): String =
        keyOf(PREFIX, customerOf(accountId, provider))

    /** The key an auto-download-only cooldown is written under. */
    fun autoOnlyOf(accountId: String?, provider: String? = AUDIBLE): String =
        keyOf(AUTO_ONLY_PREFIX, customerOf(accountId, provider))

    /**
     * Every key a full cooldown for [accountId] may be stored under: [of] first, then the
     * per-account key and the exact-case key earlier builds wrote.
     */
    fun candidates(accountId: String?, provider: String? = AUDIBLE): List<String> =
        listOfNotNull(
            of(accountId, provider),
            normalise(accountId)?.let { "${PREFIX}_$it" },
            accountId?.takeIf { it.isNotBlank() }?.let { "${PREFIX}_$it" },
        ).distinct()

    /** Every key an auto-download-only cooldown may be stored under: [autoOnlyOf] first. */
    fun autoOnlyCandidates(accountId: String?, provider: String? = AUDIBLE): List<String> =
        listOfNotNull(
            autoOnlyOf(accountId, provider),
            normalise(accountId)?.let { "${AUTO_ONLY_PREFIX}_$it" },
        ).distinct()

    /** Whether [provider] is Audible: `audible`, or none (rows from before providers were recorded). */
    fun isAudible(provider: String?): Boolean =
        provider.isNullOrBlank() || provider.trim().equals(AUDIBLE, ignoreCase = true)

    private fun normalise(accountId: String?): String? =
        accountId?.trim()?.lowercase(Locale.ROOT)?.takeIf { it.isNotEmpty() }

    private fun keyOf(prefix: String, key: String?): String =
        if (key != null) "${prefix}_$key" else prefix
}
