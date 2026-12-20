package expo.modules.rustbridge.reconcile

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.util.Log
import java.io.File
import java.io.FileNotFoundException
import java.util.Locale

/**
 * The download folder as the reconcile reads it: a SAF tree (`content://…/tree/…`, the
 * normal case) or a plain directory path. Read-only — nothing here creates, moves or
 * deletes anything.
 *
 * SAF is read through `DocumentsContract` child queries with a projection, one query
 * per folder, rather than `DocumentFile.listFiles()`, which costs a query per child per
 * property.
 */
class DownloadFolder private constructor(
    private val context: Context,
    /** The directory as stored in settings. */
    val location: String,
    private val treeUri: Uri?,
    private val rootFile: File?,
) {
    /** Why a folder can't be reconciled; null when it can. */
    enum class Problem { NOT_SET, NO_PERMISSION, NOT_ACCESSIBLE }

    /** A full walk, or `complete = false` when some folder could not be listed. */
    data class Walk(val entries: List<FolderEntry>, val complete: Boolean)

    enum class Presence { PRESENT, MISSING, UNVERIFIABLE }

    /** Why a recorded download couldn't be checked. */
    enum class Unverifiable(val code: String) {
        /** The app no longer holds a permission for where it was saved. */
        NO_ACCESS("no_access"),
        /** The storage it is on doesn't answer (an SD card taken out, say). */
        STORAGE_AWAY("storage_unavailable"),
    }

    /** A recorded download's [presence]; [reason] when it is [Presence.UNVERIFIABLE]. */
    data class Check(val presence: Presence, val reason: Unverifiable? = null)

    companion object {
        private const val TAG = "DownloadFolder"
        /** Deeper than any naming pattern produces; stops a pathological tree. */
        private const val MAX_DEPTH = 8

        private val AUDIO_EXTENSIONS = setOf("m4b", "m4a", "mp4", "mp3", "aac", "flac", "ogg", "opus", "wav")

        /**
         * Open [location] if it can be read right now: a SAF tree the app still holds a
         * persisted read permission for and whose root answers, or an existing readable
         * directory. Otherwise the problem, so the caller can abort without changing anything.
         */
        fun open(context: Context, location: String?): Pair<DownloadFolder?, Problem?> {
            if (location.isNullOrBlank()) return null to Problem.NOT_SET
            return if (location.startsWith("content://")) {
                val treeUri = Uri.parse(location)
                val treeId = runCatching { DocumentsContract.getTreeDocumentId(treeUri) }.getOrNull()
                    ?: return null to Problem.NOT_ACCESSIBLE
                // Compared by tree id, not URI spelling (encoding can differ).
                val held = context.contentResolver.persistedUriPermissions.any {
                    it.isReadPermission && it.uri.authority == treeUri.authority &&
                        runCatching { DocumentsContract.getTreeDocumentId(it.uri) }.getOrNull() == treeId
                }
                if (!held) return null to Problem.NO_PERMISSION
                val folder = DownloadFolder(context, location, treeUri, null)
                if (!folder.rootAnswers()) null to Problem.NOT_ACCESSIBLE else folder to null
            } else {
                val dir = File(location.removePrefix("file://"))
                if (!dir.isDirectory || !dir.canRead()) null to Problem.NOT_ACCESSIBLE
                else DownloadFolder(context, location, null, dir) to null
            }
        }

        /**
         * [location]'s name as a person reads it ("Audiobooks"), not its URI. Works on a
         * location [open] refused too, so a message about that folder can still name it.
         */
        fun displayNameOf(location: String): String {
            if (!location.startsWith("content://")) return File(location.removePrefix("file://")).absolutePath
            val treeId = runCatching { DocumentsContract.getTreeDocumentId(Uri.parse(location)) }.getOrNull()
                ?: return location
            val path = treeId.substringAfter(':', treeId)
            return path.ifBlank { if (treeId.startsWith("primary:")) "Internal storage" else treeId.trimEnd(':') }
        }

        fun isAudioName(name: String, mimeType: String? = null): Boolean {
            if (name.startsWith(".")) return false
            if (mimeType?.startsWith("audio/") == true) return true
            return name.substringAfterLast('.', "").lowercase(Locale.US) in AUDIO_EXTENSIONS
        }

        /**
         * A stable identity for a stored file location, so a path recorded through one
         * tree URI still matches the same file seen through another (the user re-picked
         * a parent folder): SAF → authority + document id; plain → absolute path.
         */
        fun keyOf(location: String): String {
            if (location.startsWith("content://")) {
                val uri = Uri.parse(location)
                val docId = runCatching { DocumentsContract.getDocumentId(uri) }.getOrNull()
                return if (docId != null) "saf:${uri.authority}:$docId" else "uri:$location"
            }
            return "file:" + File(location.removePrefix("file://")).absolutePath
        }

        /**
         * Take a persistable permission on a tree the user just picked, as
         * `Directory.pickDirectoryAsync` does. Read + write: downloads are saved there.
         */
        fun persistPermission(context: Context, treeUri: Uri, flags: Int) {
            val modeFlags = flags and (Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
            context.contentResolver.takePersistableUriPermission(
                treeUri,
                if (modeFlags != 0) modeFlags else Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
            )
        }
    }

    private val resolver get() = context.contentResolver

    private fun rootAnswers(): Boolean {
        val tree = treeUri ?: return rootFile?.isDirectory == true
        return try {
            val rootDoc = DocumentsContract.buildDocumentUriUsingTree(tree, DocumentsContract.getTreeDocumentId(tree))
            resolver.query(rootDoc, arrayOf(DocumentsContract.Document.COLUMN_MIME_TYPE), null, null, null)?.use {
                it.moveToFirst() && it.getString(0) == DocumentsContract.Document.MIME_TYPE_DIR
            } ?: false
        } catch (e: Exception) {
            Log.w(TAG, "Download folder root not readable: ${e.message}")
            false
        }
    }

    /** Every audio file under the folder, in one pass. Dot-files and dot-folders are skipped. */
    fun walk(): Walk {
        val entries = mutableListOf<FolderEntry>()
        var complete = true

        if (rootFile != null) {
            fun visit(dir: File, folders: List<String>) {
                val children = dir.listFiles()
                if (children == null) {
                    complete = false
                    return
                }
                for (child in children) {
                    if (child.name.startsWith(".")) continue
                    if (child.isDirectory) {
                        if (folders.size < MAX_DEPTH) visit(child, folders + child.name)
                    } else if (isAudioName(child.name)) {
                        val path = child.absolutePath
                        entries.add(
                            FolderEntry(
                                MatchFile(keyOf(path), path, folders, child.name),
                                child.length(),
                                child.lastModified().takeIf { it > 0 } ?: -1L,
                            )
                        )
                    }
                }
            }
            visit(rootFile, emptyList())
            return Walk(entries, complete)
        }

        val tree = treeUri!!
        val projection = arrayOf(
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE,
            DocumentsContract.Document.COLUMN_SIZE,
            DocumentsContract.Document.COLUMN_LAST_MODIFIED,
        )
        val authority = tree.authority
        val pending = ArrayDeque<Pair<String, List<String>>>()
        pending.add(DocumentsContract.getTreeDocumentId(tree) to emptyList())

        while (pending.isNotEmpty()) {
            val (docId, folders) = pending.removeFirst()
            val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(tree, docId)
            val cursor = try {
                resolver.query(childrenUri, projection, null, null, null)
            } catch (e: Exception) {
                Log.w(TAG, "Listing $folders failed: ${e.message}")
                null
            }
            if (cursor == null) {
                complete = false
                continue
            }
            cursor.use { c ->
                while (c.moveToNext()) {
                    val childId = c.getString(0) ?: continue
                    val name = c.getString(1) ?: continue
                    val mime = c.getString(2)
                    if (name.startsWith(".")) continue
                    if (mime == DocumentsContract.Document.MIME_TYPE_DIR) {
                        if (folders.size < MAX_DEPTH) pending.add(childId to folders + name)
                    } else if (isAudioName(name, mime)) {
                        val uri = DocumentsContract.buildDocumentUriUsingTree(tree, childId).toString()
                        val size = if (c.isNull(3)) -1L else c.getLong(3)
                        val modified = if (c.isNull(4)) -1L else (c.getLong(4).takeIf { it > 0 } ?: -1L)
                        entries.add(FolderEntry(MatchFile("saf:$authority:$childId", uri, folders, name), size, modified))
                    }
                }
            }
        }
        return Walk(entries, complete)
    }

    /**
     * Whether a recorded download that the walk did not see still exists — it may lie
     * outside this folder (downloaded before the folder was changed).
     *
     * Declared [Presence.MISSING] only when the storage that held it is demonstrably
     * readable: for SAF, the tree it was saved through still answers (so a lost
     * permission or an unmounted card reads as [Presence.UNVERIFIABLE], never as gone);
     * for a plain path, its nearest existing ancestor is a real, readable folder.
     */
    fun presenceOf(location: String): Check {
        if (!location.startsWith("content://")) {
            val file = File(location.removePrefix("file://"))
            if (file.exists()) return Check(Presence.PRESENT)
            var ancestor = file.parentFile
            while (ancestor != null && !ancestor.exists()) ancestor = ancestor.parentFile
            val volumeLevel = ancestor == null || ancestor.absolutePath.count { it == '/' } < 3
            return when {
                volumeLevel -> Check(Presence.UNVERIFIABLE, Unverifiable.STORAGE_AWAY)
                !ancestor!!.canRead() -> Check(Presence.UNVERIFIABLE, Unverifiable.NO_ACCESS)
                else -> Check(Presence.MISSING)
            }
        }

        val uri = Uri.parse(location)
        return try {
            val exists = resolver.query(uri, arrayOf(DocumentsContract.Document.COLUMN_DOCUMENT_ID), null, null, null)
                ?.use { it.moveToFirst() }
            when {
                exists == true -> Check(Presence.PRESENT)
                storageAnswersFor(uri) -> Check(Presence.MISSING)
                else -> unverifiable(uri)
            }
        } catch (e: SecurityException) {
            Check(Presence.UNVERIFIABLE, Unverifiable.NO_ACCESS)
        } catch (e: Exception) {
            // Providers report a deleted document as FileNotFoundException, or (asking
            // whether it is inside the tree) IllegalArgumentException.
            val looksMissing = e is FileNotFoundException || e is IllegalArgumentException
            if (looksMissing && storageAnswersFor(uri)) Check(Presence.MISSING) else unverifiable(uri)
        }
    }

    /** A SAF location whose storage didn't answer: lost permission, or storage that's away. */
    private fun unverifiable(uri: Uri): Check {
        val treeId = runCatching { DocumentsContract.getTreeDocumentId(uri) }.getOrNull()
        val held = treeId != null && resolver.persistedUriPermissions.any {
            it.isReadPermission && it.uri.authority == uri.authority &&
                runCatching { DocumentsContract.getTreeDocumentId(it.uri) }.getOrNull() == treeId
        }
        return Check(Presence.UNVERIFIABLE, if (held) Unverifiable.STORAGE_AWAY else Unverifiable.NO_ACCESS)
    }

    /**
     * [location] (a recorded download) as a person reads it: relative to this folder
     * when inside it, else the path on its storage.
     */
    fun displayPathOf(location: String): DisplayPath {
        if (!location.startsWith("content://")) {
            return relativeDisplayPath(location.removePrefix("file://"), rootFile?.absolutePath, isDocumentId = false)
        }
        val docId = runCatching { DocumentsContract.getDocumentId(Uri.parse(location)) }.getOrNull()
            ?: return DisplayPath(location, inFolder = false)
        val treeId = treeUri?.let { runCatching { DocumentsContract.getTreeDocumentId(it) }.getOrNull() }
        return relativeDisplayPath(docId, treeId, isDocumentId = true)
    }

    /** The folder's name as a person reads it ("Audiobooks"), not its URI. */
    val displayName: String
        get() = displayNameOf(location)

    private val treeAnswers = HashMap<String, Boolean>()

    /** The tree a document URI was built from still lists (cached per tree). */
    private fun storageAnswersFor(uri: Uri): Boolean {
        val treeId = runCatching { DocumentsContract.getTreeDocumentId(uri) }.getOrNull() ?: return false
        val key = "${uri.authority}:$treeId"
        return treeAnswers.getOrPut(key) {
            try {
                val tree = DocumentsContract.buildTreeDocumentUri(uri.authority, treeId)
                val root = DocumentsContract.buildDocumentUriUsingTree(tree, treeId)
                resolver.query(root, arrayOf(DocumentsContract.Document.COLUMN_DOCUMENT_ID), null, null, null)
                    ?.use { it.moveToFirst() } ?: false
            } catch (e: Exception) {
                false
            }
        }
    }

    /**
     * The files directly in the folder at [relativeFolders] (names as the naming pattern
     * produced them), or null if any folder on the way doesn't exist. One query per level;
     * for the single-book check, which must stay cheap.
     *
     * [legacy]: each folder may also be one named under the old naming rules
     * ([LegacyNames.pickFolder]); the entries then carry the folders' real names.
     */
    fun listFolder(relativeFolders: List<String>, legacy: Boolean = false): List<FolderEntry>? {
        if (rootFile != null) {
            var dir: File = rootFile
            val folders = if (!legacy) {
                dir = File(rootFile, relativeFolders.joinToString("/"))
                relativeFolders
            } else {
                relativeFolders.map { wanted ->
                    val names = dir.listFiles()?.filter { it.isDirectory }?.map { it.name } ?: return null
                    val name = LegacyNames.pickFolder(names, wanted) ?: return null
                    dir = File(dir, name)
                    name
                }
            }
            val children = dir.listFiles() ?: return null
            return children.filter { it.isFile && isAudioName(it.name) }.map {
                FolderEntry(MatchFile(keyOf(it.absolutePath), it.absolutePath, folders, it.name), it.length())
            }
        }

        val tree = treeUri!!
        val authority = tree.authority
        var docId = DocumentsContract.getTreeDocumentId(tree)
        val projection = arrayOf(
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE,
            DocumentsContract.Document.COLUMN_SIZE,
        )

        fun children(parentId: String): List<Array<Any?>>? = try {
            resolver.query(DocumentsContract.buildChildDocumentsUriUsingTree(tree, parentId), projection, null, null, null)
                ?.use { c ->
                    val rows = mutableListOf<Array<Any?>>()
                    while (c.moveToNext()) {
                        rows.add(arrayOf(c.getString(0), c.getString(1), c.getString(2), if (c.isNull(3)) -1L else c.getLong(3)))
                    }
                    rows
                }
        } catch (e: Exception) {
            null
        }

        val folders = relativeFolders.map { wanted ->
            val dirs = children(docId)?.filter { it[2] == DocumentsContract.Document.MIME_TYPE_DIR } ?: return null
            val name = (if (legacy) LegacyNames.pickFolder(dirs.mapNotNull { it[1] as? String }, wanted) else wanted)
                ?: return null
            val match = dirs.firstOrNull { it[1] == name } ?: return null
            docId = match[0] as String
            match[1] as String
        }
        return children(docId)?.filter {
            val name = it[1] as? String ?: return@filter false
            it[2] != DocumentsContract.Document.MIME_TYPE_DIR && isAudioName(name, it[2] as String?)
        }?.map {
            val childId = it[0] as String
            val uri = DocumentsContract.buildDocumentUriUsingTree(tree, childId).toString()
            FolderEntry(MatchFile("saf:$authority:$childId", uri, folders, it[1] as String), it[3] as Long)
        }
    }
}
