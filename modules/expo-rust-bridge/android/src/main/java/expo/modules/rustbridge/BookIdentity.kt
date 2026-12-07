package expo.modules.rustbridge

import android.util.Log
import org.json.JSONObject

/**
 * The identity tags a downloaded book's files carry (`rust_core::tags`): which store it
 * came from and which book it is, so the folder scan, players and Audiobookshelf can
 * tell a book from its file rather than its name.
 *
 * MP3 output gets them as ffmpeg `-metadata` pairs, which become ID3 `TXXX` frames. The
 * mp4 muxer drops unknown keys, so an M4B gets them afterwards from [writeInto].
 * Replaces the product id older builds wrote into `grouping`, which Audiobookshelf reads
 * as the series.
 */
object BookIdentity {
    private const val TAG = "BookIdentity"

    /** `rust_core::tags::TAG_FORMAT_VERSION`. */
    private const val TAG_FORMAT_VERSION = "1"

    /** Every id format we write (store ids, ASINs, ISBNs, prefixed product ids) fits this. */
    private val SAFE = Regex("^[A-Za-z0-9_.\\-]{1,64}$")

    data class Ids(val source: String, val id: String, val asin: String?, val isbn: String?) {
        fun pairs(): List<Pair<String, String>> = buildList {
            add("LIBRISYNC_SOURCE" to source)
            add("LIBRISYNC_ID" to id)
            asin?.let { add("ASIN" to it) }
            isbn?.let { add("ISBN" to it) }
            add("LIBRISYNC_TAGS" to TAG_FORMAT_VERSION)
        }
    }

    /**
     * The ids from `fetchBookMetadata`'s map: `audible_asin` is the product id, `source`
     * the store (rows from before the column read as Audible). Null if there's no id or a
     * value isn't plain enough to put on an ffmpeg command line.
     */
    fun of(metadata: Map<String, Any?>?): Ids? {
        fun text(key: String) = metadata?.get(key)?.toString()?.trim()?.takeIf { it.isNotEmpty() && it != "null" }
        val id = text("audible_asin") ?: return null
        val source = text("source") ?: "audible"
        val ids = Ids(source, id, if (source == "audible") id else null, text("isbn"))
        return ids.takeIf { it.pairs().all { (_, v) -> SAFE.matches(v) } }
    }

    /** `-metadata KEY=value` arguments for an ffmpeg command writing MP3. */
    fun ffmpegArgs(metadata: Map<String, Any?>?): List<String> =
        of(metadata)?.pairs()?.flatMap { (k, v) -> listOf("-metadata", "$k=$v") }.orEmpty()

    /**
     * Write the tags into the M4B/M4A at [path] (in the app's cache, before it is copied to
     * the user's folder). A failure is logged, not thrown, and leaves the file as it was: a
     * good book isn't failed over its tags.
     *
     * [rewrite]: write a checked copy and rename it over the file, keeping its layout — for
     * a store's file, which nothing validates afterwards and which may be faststart.
     * Otherwise the metadata is rewritten in place, for the app's own conversion output,
     * which is validated afterwards.
     */
    fun writeInto(path: String, metadata: Map<String, Any?>?, rewrite: Boolean = false) {
        val ids = of(metadata) ?: return
        val params = JSONObject()
            .put("path", path)
            .put("source", ids.source)
            .put("id", ids.id)
            .put("asin", ids.asin ?: JSONObject.NULL)
            .put("isbn", ids.isbn ?: JSONObject.NULL)
            .put("mode", if (rewrite) "rewrite" else "compact")
        val response = runCatching { JSONObject(ExpoRustBridgeModule.nativeWriteFileIdentity(params.toString())) }
            .getOrElse { Log.w(TAG, "Identity tags not written to $path: ${it.message}"); return }
        if (!response.optBoolean("success")) {
            Log.w(TAG, "Identity tags not written to $path: ${response.optString("error")}")
        }
    }
}
