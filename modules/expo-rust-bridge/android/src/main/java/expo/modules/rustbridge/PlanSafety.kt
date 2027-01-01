package expo.modules.rustbridge

/**
 * Checks on the names a download plan brings with it before any of them becomes a path.
 *
 * The engine caches a book's parts as `<cache>/audiobooks/<filename>` and
 * `<cache>/audiobooks/<book id>.zip|.m4b`. Book ids and file names come from providers —
 * and in connected mode from the user's own LibriSync Server — so a `/`, `\` or `..`
 * in one could make a download write outside the cache folder. The Rust providers
 * already produce safe names; this refuses anything that slips through.
 */
object PlanSafety {
    /** Whether [id] can name cache files: no path separators, `..` or control characters. */
    fun isSafeBookId(id: String): Boolean =
        id.isNotBlank() && '/' !in id && '\\' !in id && ".." !in id && id.none(Char::isISOControl)

    /** Whether [name] is a plain file name (no directory part, not `.`/`..`). */
    fun isSafeFileName(name: String): Boolean =
        name.isNotBlank() && name != "." && name != ".." && '/' !in name && '\\' !in name &&
            name.none(Char::isISOControl)

    /** Throw unless [bookId] and every part's file name are safe to put in a path. */
    fun requireSafe(bookId: String, plan: DownloadPlan) {
        if (!isSafeBookId(bookId)) throw IllegalArgumentException("Refusing to download: invalid book id")
        for (part in plan.parts) {
            val name = when (part) {
                is DownloadPart.PlainPart -> part.filename
                is DownloadPart.AaxcPart -> part.filename
                is DownloadPart.AaxPart -> part.filename
                is DownloadPart.WidevinePart -> part.filename
                is DownloadPart.ZipPart -> continue
            }
            if (!isSafeFileName(name)) {
                throw IllegalArgumentException("Refusing to download $bookId: invalid file name in the download plan")
            }
        }
    }
}
