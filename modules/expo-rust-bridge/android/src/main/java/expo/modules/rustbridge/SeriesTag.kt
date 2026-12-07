package expo.modules.rustbridge

import java.math.BigDecimal

/**
 * The album tag written into a downloaded book: the series name, and its place in the
 * series when known ("Red Rising, Book 1").
 *
 * The place arrives from Rust as a float (`SeriesBooks.index`), so printing it as-is
 * gave "Book 1.0". Whole numbers print without a fraction; real fractions ("Book 1.5",
 * a novella between two books) keep theirs.
 */
object SeriesTag {

    /** The album tag, or null when there's no series name. */
    fun album(seriesName: Any?, seriesNumber: Any?): String? {
        val name = seriesName?.toString()?.trim()?.takeIf { it.isNotEmpty() } ?: return null
        val number = number(seriesNumber) ?: return name
        return "$name, Book $number"
    }

    /** A series number for display: `1.0` → "1", `1.5` → "1.5"; null if there's none. */
    fun number(raw: Any?): String? {
        val decimal = when (raw) {
            is Number -> raw.toDouble().takeIf { it.isFinite() }?.let { BigDecimal(it.toString()) }
            is String -> raw.trim().takeIf { it.isNotEmpty() }?.let {
                // Not a number ("Book One", "1-2"): show it as the store gave it.
                it.replace(',', '.').toBigDecimalOrNull() ?: return it
            }
            else -> null
        } ?: return null
        return decimal.stripTrailingZeros().toPlainString()
    }
}
