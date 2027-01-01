package expo.modules.rustbridge

/**
 * What the parts of a joined plan become, by what they are and the user's output format.
 * Mirrors `Pipeline::join` in `native/rust-core/src/pipeline/exec.rs`, so the phone and the
 * server save the same book the same way:
 *
 * - AAC tracks are stream-copied into one M4B (which the MP3 format then cuts by chapter).
 * - MP3 tracks with the MP3 format are stream-copied into one MP3, also cut by chapter.
 * - MP3 tracks with the single-file format are encoded to AAC: the setting promises an M4B,
 *   and a joined MP3's ID3 chapter markers depend on the player (FFmpeg's default ID3v2.4
 *   tags aren't read at all by some).
 */
enum class JoinOutput(
    val extension: String,
    /** The audio is re-encoded, which takes minutes, rather than copied in seconds. */
    val encodesAac: Boolean,
    /** The task status and progress stage while it runs. */
    val stage: String,
) {
    COPY_TO_M4B("m4b", encodesAac = false, stage = "joining"),
    COPY_TO_MP3("mp3", encodesAac = false, stage = "joining"),
    ENCODE_TO_M4B("m4b", encodesAac = true, stage = "encoding");

    /** FFmpeg's audio codec arguments; [aacKbps] only matters when encoding. */
    fun audioArgs(aacKbps: Int): List<String> =
        if (encodesAac) listOf("-c:a", "aac", "-b:a", "${aacKbps}k") else listOf("-c:a", "copy")

    /**
     * Whether the joined file is then cut into MP3s. [mp3Format] is the setting now: only a
     * copied M4B follows it. The other two were made for one format, and the setting may have
     * changed during an encode; cutting that book into MP3s would be a second lossy encode.
     */
    fun splitsToMp3(mp3Format: Boolean): Boolean = when (this) {
        COPY_TO_M4B -> mp3Format
        COPY_TO_MP3 -> true
        ENCODE_TO_M4B -> false
    }

    companion object {
        /** `MP3_MIN_KBPS` / `MP3_MAX_KBPS` in `pipeline/args.rs`. */
        private const val MIN_KBPS = 64L
        private const val MAX_KBPS = 128L

        fun of(partPaths: List<String>, mp3Format: Boolean): JoinOutput = when {
            !partPaths.all { it.endsWith(".mp3", ignoreCase = true) } -> COPY_TO_M4B
            mp3Format -> COPY_TO_MP3
            else -> ENCODE_TO_M4B
        }

        /**
         * The AAC bitrate for parts of these bitrates (bits/s, null = unknown): the highest,
         * kept within 64–128 kbps; 64 when none is known. `mp3_bitrate_kbps` in Rust.
         */
        fun aacKbps(partBitrates: List<Long?>): Int =
            ((partBitrates.filterNotNull().maxOrNull() ?: 0L) / 1000).coerceIn(MIN_KBPS, MAX_KBPS).toInt()

        /**
         * Bytes the encoded book needs. Not the source's size: a 32 kbps MP3 doubles at the
         * 64 kbps floor, and a 320 kbps one shrinks. With the length unknown, twice the
         * source, which is that 32 kbps case.
         */
        fun encodedBytes(durationMs: Long?, aacKbps: Int, sourceBytes: Long): Long =
            if (durationMs != null && durationMs > 0) durationMs * aacKbps / 8 else sourceBytes * 2

        /** The whole book's length, or null when any part's is unknown. */
        fun totalDurationMs(partDurationsMs: List<Long?>): Long? =
            partDurationsMs.takeIf { it.isNotEmpty() && null !in it }?.sumOf { it!! }

        /**
         * The markers for an encoded book. One plan chapter per part: the plan's titles timed
         * by the parts' real lengths, since a store's figures drift over a long book. Otherwise
         * the plan's own times; with no plan chapters, one "Part n" per part.
         */
        fun chapters(plan: List<PlanChapter>, partDurationsMs: List<Long?>): List<PlanChapter> {
            val titles = when {
                plan.isEmpty() -> partDurationsMs.indices.map { "Part ${it + 1}" }
                plan.size == partDurationsMs.size -> plan.map { it.title }
                else -> return ChapterSplit.normalise(plan)
            }
            if (totalDurationMs(partDurationsMs) == null) return ChapterSplit.normalise(plan)
            var start = 0L
            return ChapterSplit.normalise(
                titles.zip(partDurationsMs) { title, length ->
                    PlanChapter(title, start, start + length!!).also { start = it.endMs }
                }
            )
        }
    }
}
