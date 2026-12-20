package expo.modules.rustbridge

/**
 * The chapter list a book is split by when saved as one MP3 per chapter. Mirrors
 * `native/rust-core/src/pipeline/chapters.rs` (`normalise`, `combine_short`,
 * `end_at_duration`) exactly, so the phone and the server cut a book into the same files.
 */
object ChapterSplit {
    /**
     * Chapters shorter than this are merged into the next one. Libation's
     * `MinimumFileDuration` default (3 s, 068f3731); `MIN_SPLIT_CHAPTER_MS` in Rust.
     */
    const val MIN_SPLIT_CHAPTER_MS = 3_000L

    /**
     * An ffprobe time in seconds as whole milliseconds, rounded (half away from zero) and
     * never negative: Rust's `(s.max(0.0) * 1000.0).round()` in `pipeline/tools.rs`
     * (`parse_probe_json`, `ProbeInfo::duration_ms`). Truncating instead put a chapter of
     * 2.9996 s on the other side of the 3 s merge boundary from the server, and ended the
     * last chapter a millisecond early.
     */
    fun secondsToMs(seconds: Double): Long = Math.round(seconds.coerceAtLeast(0.0) * 1000.0)

    /** The chapters to split [chapters] by, given the audio's probed [durationMs] (null: unknown). */
    fun forSplit(chapters: List<PlanChapter>, durationMs: Long?): List<PlanChapter> =
        endAtDuration(combineShort(normalise(chapters), MIN_SPLIT_CHAPTER_MS), durationMs)

    /** Drop chapters with `end <= start` and name untitled ones `Chapter n` (n after dropping). */
    fun normalise(chapters: List<PlanChapter>): List<PlanChapter> =
        chapters
            .filter { it.endMs > it.startMs }
            .mapIndexed { i, c -> if (c.title.isBlank()) c.copy(title = "Chapter ${i + 1}") else c }

    /**
     * A chapter shorter than [minMs] absorbs the chapters after it until it is long enough,
     * titles joined with a space ("Part 1" + "Chapter 1" → "Part 1 Chapter 1"). A short final
     * chapter has nothing to absorb and stays.
     */
    fun combineShort(chapters: List<PlanChapter>, minMs: Long): List<PlanChapter> {
        val out = ArrayList<PlanChapter>(chapters.size)
        val iter = chapters.iterator()
        while (iter.hasNext()) {
            var chapter = iter.next()
            while (chapter.endMs - chapter.startMs < minMs && iter.hasNext()) {
                val next = iter.next()
                chapter = chapter.copy(title = "${chapter.title} ${next.title}", endMs = next.endMs)
            }
            out.add(chapter)
        }
        return out
    }

    /**
     * Make the last chapter end where the audio does: chapter data is sometimes short of (or
     * past) the real length, and split by it the tail of the book would be lost. Unknown
     * duration, or one that ends before the last chapter starts: unchanged.
     */
    fun endAtDuration(chapters: List<PlanChapter>, durationMs: Long?): List<PlanChapter> {
        val last = chapters.lastOrNull() ?: return chapters
        if (durationMs == null || durationMs <= last.startMs) return chapters
        return chapters.dropLast(1) + last.copy(endMs = durationMs)
    }
}
