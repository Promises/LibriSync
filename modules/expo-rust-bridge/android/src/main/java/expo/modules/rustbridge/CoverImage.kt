package expo.modules.rustbridge

/**
 * Checks on a downloaded cover before it goes to FFmpeg (upstream 9f255a3b; the pipeline's
 * `pipeline/sidecars.rs::fetch_cover`). An empty body, an HTML error page or a huge file
 * passed as the cover input fails the whole decrypt, so anything that isn't a JPEG, PNG or
 * WebP image of sane size is dropped and the book is saved without a cover.
 * Pure, so it is unit-tested without Android.
 */
object CoverImage {
    /** Larger than any real cover; the pipeline's limit. */
    const val MAX_BYTES = 20 * 1024 * 1024

    /** The image type from its magic bytes ("jpg", "png", "webp"), or null when it is none. */
    fun sniff(bytes: ByteArray): String? = when {
        bytes.startsWith(0xFF, 0xD8, 0xFF) -> "jpg"
        bytes.startsWith(0x89, 'P'.code, 'N'.code, 'G'.code, 0x0D, 0x0A, 0x1A, 0x0A) -> "png"
        bytes.size >= 12 && bytes.startsWith('R'.code, 'I'.code, 'F'.code, 'F'.code) &&
            String(bytes, 8, 4, Charsets.US_ASCII) == "WEBP" -> "webp"
        else -> null
    }

    private fun ByteArray.startsWith(vararg prefix: Int): Boolean =
        size >= prefix.size && prefix.indices.all { this[it] == prefix[it].toByte() }
}
