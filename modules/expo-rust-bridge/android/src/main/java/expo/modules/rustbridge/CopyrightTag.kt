package expo.modules.rustbridge

/**
 * The `copyright` tag of a converted book. Port of upstream 178b7ee1
 * (`DownloadDecryptBook.FillMissingTags`: `tags.Copyright ??= book.Copyright`) and the
 * fixup in `AaxcDownloadConvertBase.Step_GetMetadata`, as `pipeline/args.rs` does it.
 *
 * The file's own line wins (it is what Audible shipped with this recording); the catalogue's
 * `Books.copyright` is only the fallback. Neither present: no tag. One is never made up
 * from the publisher and a year. Pure, so it is unit-tested without Android.
 */
object CopyrightTag {
    /** Libation's fixup: "(P)" → "℗" and "&#169;" → "©". */
    fun normalise(text: String): String = text.replace("(P)", "℗").replace("&#169;", "©")

    /** The line to write, or null to write none. [book] is the DB value, any type. */
    fun choose(source: String?, book: Any?): String? {
        val text = source?.takeIf { it.isNotBlank() }
            ?: (book as? String)?.takeIf { it.isNotBlank() }
            ?: return null
        return normalise(text.trim())
    }
}
