package expo.modules.rustbridge

/**
 * Free-space rules for downloads (upstream 77f518f8, b9490966, f8c5f0da, ad590326): check
 * before a request costs anything, recognise a full disk in whatever words it arrives, say
 * which volume ran out, and stop the rest of the queue instead of running every queued book
 * into the same full disk. Pure, so it is unit-tested without Android.
 */
object StoragePreflight {
    private const val MB = 1024L * 1024

    /**
     * Free space the cache must have before an Audible licence request, whose size isn't
     * known yet: an average audiobook downloaded and decrypted next to itself.
     */
    const val MIN_FREE_BEFORE_REQUEST = 450 * MB

    /**
     * Free space the cache must have for a DRM-free book whose size the store doesn't say:
     * it is written once, so this only refuses a phone that plainly has no room. A join's
     * real need is checked again before it runs, and a write that still runs out is
     * recognised as a full disk.
     */
    const val MIN_FREE_UNKNOWN_SIZE = 200 * MB

    /**
     * Headroom on top of a known size: FFmpeg's output overshoots its input slightly (cover
     * art, chapter track), and a phone at its last few MB misbehaves in other ways too.
     */
    const val HEADROOM = 100 * MB

    /** Where the app's cache lives (downloads, decrypts, joins). */
    const val CACHE_VOLUME = "the phone's internal storage"

    /** Where the finished book is written. */
    const val TARGET_VOLUME = "the download folder's storage"

    /**
     * Bytes the cache needs before downloading a book of [expectedBytes] (≤ 0 = unknown:
     * [unknownFloor], which is [MIN_FREE_BEFORE_REQUEST] for a book to be decrypted and
     * [MIN_FREE_UNKNOWN_SIZE] for a DRM-free one). [alreadyHave] bytes of it are in the
     * cache already (a paused download's partial file). [extraCopies]: more whole copies
     * the book's processing keeps beside these (a Widevine book's decrypted samples and
     * its clear file).
     *
     * A book that is decrypted or joined ([writtenTwice]) is written a second time, whole,
     * next to its source before the source is deleted. [mp3Split]: the book is then cut
     * into one MP3 per chapter while the source and its decrypted copy are both still in
     * the cache; a chapter can be the whole book, so a third copy is allowed for. (A join
     * deletes its parts before the encode, so a joined book needs no third copy.)
     */
    fun requiredBytes(
        expectedBytes: Long,
        writtenTwice: Boolean,
        alreadyHave: Long = 0L,
        mp3Split: Boolean = false,
        unknownFloor: Long = MIN_FREE_BEFORE_REQUEST,
        extraCopies: Int = 0,
    ): Long {
        if (expectedBytes <= 0) return unknownFloor
        val copies = 1 + (if (writtenTwice) 1 else 0) + (if (mp3Split) 1 else 0) + extraCopies.coerceAtLeast(0)
        // Saturating, so an absurd announced size can't wrap into a small requirement.
        if (expectedBytes > (Long.MAX_VALUE - HEADROOM) / copies) return Long.MAX_VALUE
        val toDownload = (expectedBytes - alreadyHave.coerceAtLeast(0L)).coerceAtLeast(0L)
        return toDownload + expectedBytes * (copies - 1) + HEADROOM
    }

    /**
     * After a pre-flight refusal: whether the cache is below what any book needs to start
     * ([MIN_FREE_UNKNOWN_SIZE]), so the books held back would each be refused too. Above
     * it, a refusal is about that one book's size and says nothing about the others.
     */
    fun nothingFits(freeBytes: Long): Boolean = freeBytes < MIN_FREE_UNKNOWN_SIZE

    fun formatMb(bytes: Long): String = "${bytes / MB} MB"

    /** The pre-flight refusal: [required] bytes needed on [volume], [free] there. */
    fun notEnoughMessage(required: Long, free: Long, volume: String): String =
        "Not enough storage: this download needs about ${formatMb(required)} free on $volume, " +
            "${formatMb(free)} available. Free up some space and download again."

    /** A write that failed for want of space on [volume]; [free] is null when unknown. */
    fun ranOutMessage(free: Long?, volume: String): String =
        if (free != null) {
            "Ran out of storage while saving the book (${formatMb(free)} free on $volume). " +
                "Free up some space and download again."
        } else {
            "Ran out of storage on $volume while saving the book. Free up some space and " +
                "download again."
        }

    /**
     * Disk-full text: ENOSPC's, a quota's (EDQUOT, "Disk quota exceeded": an adopted or
     * work-profile volume can hit a quota with space left; upstream b9490966),
     * [ffmpegFailureMessage]'s rewording of FFmpeg's "No space left on device", and
     * [ranOutMessage], which is what a failed write is reported as once explained. Never
     * [notEnoughMessage]: a pre-flight refusal is not a write that ran out.
     */
    fun indicatesDiskFull(message: String?): Boolean {
        val text = message ?: return false
        return text.contains("ENOSPC") || text.contains("EDQUOT") ||
            text.contains("Ran out of storage", ignoreCase = true) ||
            text.contains("No space left", ignoreCase = true) ||
            text.contains("disk quota", ignoreCase = true) ||
            text.contains("quota exceeded", ignoreCase = true) ||
            text.contains("storage quota", ignoreCase = true) ||
            text.contains("not enough free storage", ignoreCase = true)
    }

    /**
     * What a full disk did to the rest of the queue, appended to the one notification:
     * [paused] downloads paused (resumable), [dropped] books that hadn't started and were
     * taken out of the queue. Empty when nothing else was waiting.
     */
    fun haltNote(paused: Int, dropped: Int): String {
        val parts = buildList {
            if (paused > 0) add("$paused other download${if (paused == 1) " was" else "s were"} paused; resume ${if (paused == 1) "it" else "them"} from Settings → Downloads")
            if (dropped > 0) add("$dropped waiting book${if (dropped == 1) " was" else "s were"} taken out of the queue; download ${if (dropped == 1) "it" else "them"} again")
        }
        return if (parts.isEmpty()) "" else " ${parts.joinToString(", and ")} once there is room."
    }
}
