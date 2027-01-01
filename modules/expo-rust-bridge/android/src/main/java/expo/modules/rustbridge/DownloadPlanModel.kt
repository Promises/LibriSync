package expo.modules.rustbridge

import org.json.JSONObject

/**
 * Kotlin mirror of the Rust `providers::DownloadPlan` (see native providers module).
 *
 * A provider produces a typed plan; the download engine ([DownloadOrchestrator.enqueuePlan])
 * executes it without knowing which provider it came from. Each part carries how to turn it
 * into a finished file:
 *  - [PlainPart]  — copy as-is (LibriVox mp3, Libro.fm packaged m4b)
 *  - [AaxcPart]   — FFmpeg-decrypt with key/iv (Audible)
 *  - [WidevinePart] — decrypted on the device's Widevine CDM, undecoded (Audible's
 *    xHE-AAC and spatial renditions), then remuxed by FFmpeg
 *  - [ZipPart]    — a ZIP of audio files, extracted into the book folder
 *
 * A plan with [DownloadPlan.joinParts] set is one recording split across plain parts
 * (Chirp's per-track files): the parts are downloaded, then joined into a single book.
 */
sealed class DownloadPart {
    abstract val url: String
    abstract val headers: Map<String, String>

    data class PlainPart(
        override val url: String,
        override val headers: Map<String, String>,
        val filename: String,
    ) : DownloadPart()

    /**
     * Legacy AAX: decrypted with per-account activation bytes (FFmpeg
     * `-activation_bytes`) rather than a per-book key/iv pair. Produced by the CDE
     * fallback when Audible refuses a download licence.
     */
    data class AaxPart(
        override val url: String,
        override val headers: Map<String, String>,
        val activationBytes: String,
        val filename: String,
    ) : DownloadPart()

    data class AaxcPart(
        override val url: String,
        override val headers: Map<String, String>,
        val key: String,
        val iv: String,
        val filename: String,
    ) : DownloadPart()

    /**
     * A CENC-encrypted MPEG-DASH file under Widevine. Nothing in the plan decrypts it: the
     * content key stays in the device's CDM ([WidevineL1]), which licences it on [pssh]
     * (the manifest's Widevine `pssh` box, base64) and decrypts the samples undecoded.
     */
    data class WidevinePart(
        override val url: String,
        override val headers: Map<String, String>,
        val filename: String,
        val pssh: String,
        /** The manifest's `codecs` name (`mp4a.40.42`, `mp4a.40.2`, `ec-3`). */
        val codec: String = "",
        /** The manifest's duration in seconds, 0 when it says none. */
        val durationSec: Double = 0.0,
    ) : DownloadPart()

    data class ZipPart(
        override val url: String,
        override val headers: Map<String, String>,
    ) : DownloadPart()
}

/**
 * One chapter marker supplied by the provider (Audible license chapter_info,
 * Libro.fm manifest tracks). Times are milliseconds from the start of the book.
 * Used when the user asked for per-chapter output.
 */
data class PlanChapter(
    val title: String,
    val startMs: Long,
    val endMs: Long,
)

data class DownloadPlan(
    val parts: List<DownloadPart>,
    val embedMetadata: Boolean = false,
    val chapters: List<PlanChapter> = emptyList(),
    /**
     * The parts are consecutive slices of one recording, not independent files: download
     * them all, join them (with [chapters] as markers), then apply the output format.
     */
    val joinParts: Boolean = false,
    /**
     * The whole download's size in bytes as the plan states it (each part's
     * `content_size`, which an Audible licence carries), or 0 when any part's is unknown.
     */
    val contentBytes: Long = 0L,
) {
    companion object {
        /** Parse a plan from the JSON emitted by `nativeProviderGetDownloadPlan`. */
        fun fromJson(json: JSONObject): DownloadPlan {
            val partsJson = json.optJSONArray("parts") ?: org.json.JSONArray()
            val parts = ArrayList<DownloadPart>(partsJson.length())
            val partSizes = ArrayList<Long>(partsJson.length())
            for (i in 0 until partsJson.length()) {
                val p = partsJson.getJSONObject(i)
                val headers = headersOf(p.optJSONObject("headers"))
                val before = parts.size
                when (p.optString("kind")) {
                    "plain" -> parts.add(
                        DownloadPart.PlainPart(p.getString("url"), headers, p.getString("filename"))
                    )
                    "aaxc" -> parts.add(
                        DownloadPart.AaxcPart(
                            p.getString("url"), headers,
                            p.getString("key"), p.getString("iv"), p.getString("filename")
                        )
                    )
                    "aax" -> parts.add(
                        DownloadPart.AaxPart(
                            p.getString("url"), headers,
                            p.getString("activation_bytes"), p.getString("filename")
                        )
                    )
                    "widevine" -> parts.add(
                        DownloadPart.WidevinePart(
                            p.getString("url"), headers, p.getString("filename"), p.getString("pssh"),
                            p.optString("codec"), p.optDouble("duration_s", 0.0)
                        )
                    )
                    "zip" -> parts.add(DownloadPart.ZipPart(p.getString("url"), headers))
                    else -> {}
                }
                if (parts.size > before) partSizes.add(p.optLong("content_size", 0L))
            }
            return DownloadPlan(
                parts,
                json.optBoolean("embed_metadata", false),
                chaptersOf(json),
                json.optBoolean("join_parts", false),
                totalContentBytes(partSizes),
            )
        }

        /**
         * The plan's size from its parts' stated sizes: their sum, or 0 (unknown) when
         * there are no parts, any part's size is unknown (≤ 0), or the sum would overflow.
         */
        fun totalContentBytes(partSizes: List<Long>): Long {
            if (partSizes.isEmpty()) return 0L
            var total = 0L
            for (size in partSizes) {
                if (size <= 0 || total > Long.MAX_VALUE - size) return 0L
                total += size
            }
            return total
        }

        /** Parse `chapters[]`; a provider that supplies none yields an empty list. */
        private fun chaptersOf(json: JSONObject): List<PlanChapter> {
            val arr = json.optJSONArray("chapters") ?: return emptyList()
            val out = ArrayList<PlanChapter>(arr.length())
            for (i in 0 until arr.length()) {
                val c = arr.optJSONObject(i) ?: continue
                val start = c.optLong("start_ms", -1L)
                val end = c.optLong("end_ms", -1L)
                // Drop malformed/zero-length markers rather than emitting empty files.
                if (start < 0 || end <= start) continue
                out.add(PlanChapter(c.optString("title"), start, end))
            }
            return out
        }

        private fun headersOf(obj: JSONObject?): Map<String, String> {
            if (obj == null) return emptyMap()
            val out = HashMap<String, String>()
            val keys = obj.keys()
            while (keys.hasNext()) {
                val k = keys.next()
                out[k] = obj.getString(k)
            }
            return out
        }
    }
}
