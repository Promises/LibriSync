package expo.modules.rustbridge

import android.media.MediaCodec
import android.media.MediaCrypto
import android.media.MediaDrm
import android.media.MediaFormat
import android.media.NotProvisionedException
import android.util.Base64
import android.util.Log
import kotlinx.coroutines.CancellationException
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.Closeable
import java.io.DataInputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.RandomAccessFile
import java.net.HttpURLConnection
import java.net.URL
import java.nio.ByteBuffer
import java.util.UUID

/**
 * Widevine L1 on this handset: the half of a Widevine download that has to run here,
 * because the content key never leaves the device's Content Decryption Module (CDM).
 *
 * Audible serves its xHE-AAC and spatial (E-AC-3) renditions only as CENC-encrypted
 * MPEG-DASH, licensed through Widevine. Rust does everything around the decryption
 * (`native/rust-core/src/crypto/widevine.rs`): the licence request, the manifest, the
 * sample table of the encrypted file, the decrypt plan and the clear file rebuilt from
 * the decrypted samples. This class does the one thing that needs the CDM:
 *
 * 1. [Session.challenge]: a `MediaDrm` session, opened on the manifest's PSSH, produces
 *    the licence challenge; Rust exchanges it with Audible
 *    (`nativeWidevineDrmLicense`) and hands the licence back to [Session.provide].
 * 2. [Session.decrypt]: every chunk of sample data goes through `MediaCodec` with a
 *    `MediaCrypto` bound to the session and a `CryptoInfo` naming the key id, the
 *    chunk's counter and AES-CTR — the normal playback path (OEMCrypto_DecryptCTR).
 *    The component that receives the plaintext is the AOSP passthrough decoder
 *    [PASSTHROUGH_CODEC] (`audio/raw`), which copies its input to its output
 *    undecoded. Nothing is decoded: the decrypted compressed frames themselves are
 *    what comes back, exactly as Audible encoded them.
 *
 * Port of audible-cli's `spatial-l1-adb` helper (`_l1/java/audible/l1oracle/Main.java`),
 * which runs the same thing under adb for a desktop client.
 */
object WidevineL1 {
    private const val TAG = "WidevineL1"

    /** The Widevine DRM system. */
    @JvmField
    val WIDEVINE_UUID: UUID = UUID.fromString("edef8ba9-79d6-4ace-a3c8-27dcd51d21ed")

    /**
     * The AOSP passthrough component: an `audio/raw` "decoder" that hands its input to
     * its output unchanged. Feeding it decrypted buffers through the CDM is what makes
     * the decrypted bitstream readable without decoding it.
     */
    const val PASSTHROUGH_CODEC = "OMX.google.raw.decoder"
    const val PASSTHROUGH_MIME = "audio/raw"

    /** The media type a licence is asked for; this content is audio-only MP4. */
    private const val MIME_AUDIO_MP4 = "audio/mp4"

    /** Each chunk handed to the CDM: a multiple of 16 so a chunk's counter is exact. */
    private const val CHUNK_BYTES = 256 * 1024L

    /** Failures of the passthrough component tolerated per run before giving up. */
    private const val MAX_CODEC_ERRORS = 50

    /** `CryptoInfo.MODE_AES_CTR`, the one mode "cenc" uses. */
    private const val MODE_AES_CTR = 1
    private const val CODEC_TIMEOUT_US = 10_000_000L

    /** What this device offers for the Widevine path. */
    data class Capabilities(
        /** `MediaDrm` accepts the Widevine scheme. */
        val supported: Boolean,
        /** The CDM's security level as it reports it: `L1` is hardware-backed, `L3` software. */
        val securityLevel: String,
        /** The passthrough component exists. */
        val passthroughDecoder: Boolean,
        /** Why the path cannot be used on this device, or null when it can. */
        val unavailableReason: String?,
    ) {
        val usable: Boolean get() = unavailableReason == null

        fun toJson(): Map<String, Any?> = mapOf(
            "supported" to supported,
            "security_level" to securityLevel,
            "passthrough_decoder" to passthroughDecoder,
            "usable" to usable,
            "unavailable_reason" to unavailableReason,
        )
    }

    /**
     * Whether this device can decrypt Widevine undecoded. It needs the Widevine CDM at
     * security level L1 (the licence Audible's app is granted is for hardware-backed
     * playback, and the reference client refuses anything else) and the passthrough
     * component. Never throws: a device without any of it reports why.
     */
    fun capabilities(): Capabilities {
        val supported = try {
            MediaDrm.isCryptoSchemeSupported(WIDEVINE_UUID)
        } catch (e: Exception) {
            Log.w(TAG, "MediaDrm cannot be asked about Widevine", e)
            false
        }
        var level = ""
        if (supported) {
            // `close()` is API 28; `release()` is the same thing on every level.
            var probe: MediaDrm? = null
            try {
                probe = MediaDrm(WIDEVINE_UUID)
                level = probe.getPropertyString("securityLevel")
            } catch (e: Exception) {
                Log.w(TAG, "Cannot read the Widevine security level", e)
            } finally {
                probe?.release()
            }
        }
        val passthrough = try {
            val list = android.media.MediaCodecList(android.media.MediaCodecList.REGULAR_CODECS)
            list.codecInfos.any { it.name == PASSTHROUGH_CODEC && !it.isEncoder }
        } catch (e: Exception) {
            Log.w(TAG, "Cannot list codecs", e)
            false
        }
        val reason = when {
            !supported -> "This device has no Widevine DRM."
            !level.equals("L1", ignoreCase = true) ->
                if (level.isEmpty()) "This device does not report a Widevine security level."
                else "This device's Widevine is $level, not hardware-backed L1."
            !passthrough -> "This device lacks the $PASSTHROUGH_CODEC component."
            else -> null
        }
        return Capabilities(supported, level, passthrough, reason)
    }

    /**
     * A run's counter advanced by [blocks]: a big-endian addition into the low bytes,
     * carrying upward. The counter block of AES-CTR is one 128-bit big-endian number, so
     * the chunk starting `blocks` blocks into a run uses the run's IV plus [blocks].
     */
    internal fun advanceCounter(iv: ByteArray, blocks: Long): ByteArray {
        val out = iv.copyOf()
        var carry = blocks
        var index = out.size - 1
        while (carry != 0L && index >= 0) {
            val sum = (out[index].toLong() and 0xff) + (carry and 0xff)
            out[index] = (sum and 0xff).toByte()
            carry = (carry ushr 8) + (sum shr 8)
            index--
        }
        return out
    }

    /** Base64 of bytes, as Rust and `MediaDrm` hand them over the bridge. */
    fun encode(bytes: ByteArray): String = Base64.encodeToString(bytes, Base64.NO_WRAP)

    fun decode(text: String): ByteArray = Base64.decode(text, Base64.NO_WRAP)

    /**
     * A decrypt plan as Rust wrote it (`crypto::widevine::DecryptPlan`): a 56-byte
     * header, then one 32-byte record per run.
     */
    class Plan(file: File) : Closeable {
        val ivSize: Int
        val format: String
        val keyId: ByteArray
        val samples: Long
        val bytes: Long
        private val stream: DataInputStream
        private var runsLeft: Long

        init {
            stream = DataInputStream(BufferedInputStream(FileInputStream(file), 1 shl 16))
            val magic = ByteArray(4)
            stream.readFully(magic)
            require(magic.contentEquals("LSWV".toByteArray())) { "Not a decrypt plan" }
            val version = stream.readInt()
            require(version == 1) { "Decrypt plan version $version is not supported" }
            ivSize = stream.readUnsignedByte()
            val formatBytes = ByteArray(4)
            stream.readFully(formatBytes)
            format = String(formatBytes, Charsets.US_ASCII).trim()
            keyId = ByteArray(16)
            stream.readFully(keyId)
            samples = stream.readLong()
            bytes = stream.readLong()
            runsLeft = stream.readLong()
            stream.skipBytes(3)
        }

        val runs: Long get() = runsLeft

        /** The next run, or null at the end. */
        fun next(): Run? {
            if (runsLeft <= 0) return null
            val offset = stream.readLong()
            val length = stream.readLong()
            val iv = ByteArray(16)
            stream.readFully(iv)
            runsLeft--
            return Run(offset, length, iv)
        }

        override fun close() = stream.close()

        class Run(val offset: Long, val length: Long, val iv: ByteArray)
    }

    /**
     * One licensed CDM session. Not thread-safe: one book at a time.
     */
    class Session : Closeable {
        private val drm: MediaDrm = MediaDrm(WIDEVINE_UUID)
        private var sessionId: ByteArray? = null
        private var crypto: MediaCrypto? = null
        private var codec: MediaCodec? = null

        /**
         * Open a session on the PSSH and return the licence challenge, base64, for Rust to
         * exchange with Audible.
         */
        fun challenge(psshBase64: String): String {
            closeSession()
            val id = openSession()
            sessionId = id
            val request = drm.getKeyRequest(id, decode(psshBase64), MIME_AUDIO_MP4, keyType(), null)
            return encode(request.data)
        }

        /** `KEY_TYPE_OFFLINE` where the platform has it (a download's licence), else streaming. */
        private fun keyType(): Int =
            if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.P) {
                MediaDrm.KEY_TYPE_OFFLINE
            } else {
                MediaDrm.KEY_TYPE_STREAMING
            }

        private fun openSession(): ByteArray {
            return try {
                drm.openSession()
            } catch (e: NotProvisionedException) {
                // This app has not been provisioned yet (a fresh install): run the
                // standard round-trip with Google's provisioning server.
                provision()
                drm.openSession()
            }
        }

        /** The standard Widevine provisioning round-trip; the certificate is signed in the TEE. */
        private fun provision() {
            val request = drm.provisionRequest
            // The request is a signed message whose data is base64 text; the server wants it
            // wrapped in JSON and answers with JSON the CDM verifies itself.
            val body = JSONObject().put("signedRequest", String(request.data, Charsets.UTF_8)).toString()
            val connection = URL(request.defaultUrl).openConnection() as HttpURLConnection
            try {
                connection.requestMethod = "POST"
                connection.doOutput = true
                connection.setRequestProperty("Content-Type", "application/json")
                connection.connectTimeout = 30_000
                connection.readTimeout = 60_000
                connection.outputStream.use { it.write(body.toByteArray(Charsets.UTF_8)) }
                val status = connection.responseCode
                val stream = if (status >= 400) connection.errorStream else connection.inputStream
                val response = stream?.use { it.readBytes() } ?: ByteArray(0)
                if (status >= 400) {
                    throw IOException("Widevine provisioning server answered HTTP $status")
                }
                drm.provideProvisionResponse(response)
            } finally {
                connection.disconnect()
            }
        }

        /**
         * Hand Audible's licence (base64, from Rust) to the CDM. Throws unless the CDM
         * then says the content may be played: a licence it accepted but will not
         * decrypt with would otherwise show up only as garbage much later.
         */
        fun provide(licenseBase64: String) {
            val id = sessionId ?: throw IllegalStateException("No open Widevine session")
            drm.provideKeyResponse(id, decode(licenseBase64))
            val status = drm.queryKeyStatus(id)
            val playAllowed = status?.get("PlayAllowed")?.equals("True", ignoreCase = true) == true
            if (!playAllowed) {
                throw IllegalStateException("The Widevine licence was not accepted: $status")
            }
            crypto = MediaCrypto(WIDEVINE_UUID, id)
        }

        /**
         * Decrypt the samples of [input] into [output], as [plan] says, writing the
         * plaintext in sample order. [onProgress] is told the bytes done and the total;
         * [isCancelled] is asked between chunks.
         *
         * @throws CancellationException when [isCancelled] says so; [output] is then
         *   incomplete and the caller deletes it
         * @throws IllegalStateException when the CDM or the passthrough component fails
         *   too often, or hands back fewer bytes than it was given
         */
        fun decrypt(
            plan: Plan,
            input: File,
            output: File,
            onProgress: (done: Long, total: Long) -> Unit,
            isCancelled: () -> Boolean,
        ) {
            val crypto = crypto ?: throw IllegalStateException("No licensed Widevine session")
            var done = 0L
            var errors = 0
            var lastError: Throwable? = null
            onProgress(0, plan.bytes)
            RandomAccessFile(input, "r").use { source ->
                BufferedOutputStream(FileOutputStream(output), 1 shl 16).use { sink ->
                    // Reused across chunks: the buffers and the descriptor of one piece.
                    var cipher = ByteArray(0)
                    val info = MediaCodec.CryptoInfo()
                    while (true) {
                        if (isCancelled()) throw CancellationException("Widevine decrypt cancelled")
                        val run = plan.next() ?: break
                        var runOffset = 0L
                        while (runOffset < run.length) {
                            val length = minOf(CHUNK_BYTES, run.length - runOffset)
                            if (cipher.size < length) cipher = ByteArray(length.toInt())
                            source.seek(run.offset + runOffset)
                            source.readFully(cipher, 0, length.toInt())
                            val iv = advanceCounter(run.iv, runOffset / 16)
                            // One subsample, all of it encrypted; AES-CTR (mode 1 on every
                            // API level; `MediaCodec.CipherTypes` names it only since 29).
                            info.set(1, intArrayOf(0), intArrayOf(length.toInt()), plan.keyId, iv, MODE_AES_CTR)
                            try {
                                writePlain(codec(), length.toInt(), cipher, info, sink, done)
                            } catch (e: CancellationException) {
                                throw e
                            } catch (e: Exception) {
                                // Reopen the component and try the chunk once more, as the
                                // reference does; a stream of failures is a real problem.
                                errors++
                                lastError = e
                                Log.e(TAG, "Widevine chunk at ${run.offset + runOffset} failed: $e")
                                releaseCodec()
                                if (errors > MAX_CODEC_ERRORS) {
                                    throw IllegalStateException("Widevine decryption failed $errors times; last: $e", e)
                                }
                                continue
                            }
                            runOffset += length
                            done += length
                            onProgress(done, plan.bytes)
                        }
                    }
                }
            }
            if (done != plan.bytes) {
                throw IllegalStateException("Decrypted $done bytes, the plan says ${plan.bytes}")
            }
            if (errors > 0) Log.w(TAG, "Widevine decryption finished after $errors recovered errors; last: $lastError")
        }

        /** The passthrough component, opened on first use with room for [inputSize] bytes. */
        private fun codec(): MediaCodec {
            codec?.let { return it }
            val format = MediaFormat.createAudioFormat(PASSTHROUGH_MIME, 48_000, 2)
            format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(65_536, CHUNK_BYTES.toInt() + 4096))
            val created = MediaCodec.createByCodecName(PASSTHROUGH_CODEC)
            created.configure(format, null, crypto, 0)
            created.start()
            codec = created
            return created
        }

        private fun releaseCodec() {
            codec?.let { c ->
                try {
                    c.stop()
                } catch (_: Exception) {
                }
                try {
                    c.release()
                } catch (_: Exception) {
                }
            }
            codec = null
        }

        /**
         * Queue one encrypted chunk and collect the plaintext the passthrough component
         * emits for it. Output-driven: the next chunk is not queued until this one's
         * plaintext is complete, since polling for input buffers while waiting would
         * consume the component's remaining buffers and stall it.
         */
        private fun writePlain(
            codec: MediaCodec,
            length: Int,
            cipher: ByteArray,
            info: MediaCodec.CryptoInfo,
            sink: BufferedOutputStream,
            pts: Long,
        ) {
            val index = codec.dequeueInputBuffer(CODEC_TIMEOUT_US)
            if (index < 0) throw IllegalStateException("No input buffer for the Widevine chunk")
            val input: ByteBuffer = codec.getInputBuffer(index) ?: throw IllegalStateException("No input buffer")
            input.clear()
            input.put(cipher, 0, length)
            codec.queueSecureInputBuffer(index, 0, info, pts, 0)

            var written = 0
            val deadline = android.os.SystemClock.elapsedRealtime() + 10_000
            val bufferInfo = MediaCodec.BufferInfo()
            while (written < length) {
                val left = deadline - android.os.SystemClock.elapsedRealtime()
                if (left <= 0) {
                    throw IllegalStateException("The Widevine component emitted $written of $length bytes in time")
                }
                val out = codec.dequeueOutputBuffer(bufferInfo, minOf(left, 100))
                if (out < 0) continue
                if (bufferInfo.size > 0) {
                    val output: ByteBuffer = codec.getOutputBuffer(out) ?: throw IllegalStateException("No output buffer")
                    output.position(bufferInfo.offset)
                    output.limit(bufferInfo.offset + bufferInfo.size)
                    val piece = ByteArray(bufferInfo.size)
                    output.get(piece)
                    sink.write(piece)
                    written += piece.size
                }
                codec.releaseOutputBuffer(out, false)
            }
            if (written != length) throw IllegalStateException("The Widevine component emitted $written bytes for $length")
        }

        private fun closeSession() {
            releaseCodec()
            crypto?.release()
            crypto = null
            sessionId?.let { id ->
                try {
                    drm.closeSession(id)
                } catch (e: Exception) {
                    Log.w(TAG, "Closing the Widevine session failed", e)
                }
            }
            sessionId = null
        }

        override fun close() {
            closeSession()
            drm.release()
        }
    }
}
