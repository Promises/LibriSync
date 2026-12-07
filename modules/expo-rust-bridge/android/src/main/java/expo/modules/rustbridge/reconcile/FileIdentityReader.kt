package expo.modules.rustbridge.reconcile

import android.content.Context
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.util.Log
import expo.modules.rustbridge.ExpoRustBridgeModule
import org.json.JSONObject
import java.io.File

/**
 * A downloaded file's identity tags — the product id, ASIN or ISBN LibriSync (or another
 * tool) wrote into it — for files the folder scan can't place by name. The file is
 * opened read-only and only its tag area is read (see `rust_core::tags`).
 */
object FileIdentityReader {
    private const val TAG = "FileIdentityReader"

    /** The reader [DiscoveryPlanner.plan] takes. */
    fun reader(context: Context): (MatchFile) -> List<String> = { idsOf(context, it) }

    /** Candidate product ids from [file]'s tags, most specific first; empty if none or unreadable. */
    fun idsOf(context: Context, file: MatchFile): List<String> {
        val pfd = open(context, file.uri) ?: return emptyList()
        return pfd.use { fd ->
            val params = JSONObject().put("fd", fd.fd).toString()
            parse(ExpoRustBridgeModule.nativeReadFileIdentity(params), file.displayPath)
        }
    }

    private fun open(context: Context, location: String): ParcelFileDescriptor? = try {
        if (location.startsWith("content:")) {
            context.contentResolver.openFileDescriptor(Uri.parse(location), "r")
        } else {
            ParcelFileDescriptor.open(File(location.removePrefix("file://")), ParcelFileDescriptor.MODE_READ_ONLY)
        }
    } catch (e: Exception) {
        Log.w(TAG, "Could not open $location to read its tags: ${e.message}")
        null
    }

    internal fun parse(response: String, what: String): List<String> {
        val json = runCatching { JSONObject(response) }.getOrNull() ?: return emptyList()
        if (!json.optBoolean("success")) {
            Log.w(TAG, "Could not read the tags of $what: ${json.optString("error")}")
            return emptyList()
        }
        val ids = json.optJSONObject("data")?.optJSONArray("ids") ?: return emptyList()
        return (0 until ids.length()).mapNotNull { ids.optString(it).takeIf(String::isNotBlank) }
    }
}
