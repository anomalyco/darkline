package reader.app

import android.content.Context
import android.net.Uri
import androidx.compose.runtime.Immutable
import androidx.core.content.edit
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.security.MessageDigest
import kotlinx.coroutines.Dispatchers
import org.json.JSONArray
import org.json.JSONObject

/**
 * A document opened before: where it is, what it's called, and where reading stopped ([page],
 * [offset] points down it: the line at the top of the view, which it opens at again). [shown] is
 * the page the reader named while it was open, the one filling the view: at a page's edge the top
 * of the view is still on the page before, so Home says this one and agrees with the reader.
 * [file] is the file's own address in the media store, when the provider has one: the same file
 * reached another way (the picker's Recent or Downloads, Files, a share) has another URI but the
 * same [file], and stays one recent. A provider with no such address (the downloads list's own
 * ids, another app's) is matched by [name] and [size] (bytes; -1 unknown).
 * [locked]: it took a password to open (Home shows a lock).
 */
@Immutable
data class Recent(val uri: Uri, val name: String, val page: Int, val pages: Int, val opened: Long, val offset: Float = 0f, val from: String? = null, val file: String? = null, val size: Long = -1, val locked: Boolean = false, val shown: Int = page) {
    /** The same file as [o]: the same URI, the same media store file, or (one has none) the same name and size. */
    fun same(o: Recent) = uri == o.uri || if (file != null && o.file != null) file == o.file else size > 0 && size == o.size && name == o.name
}

/**
 * The recent documents, newest first, in a small JSON list in shared preferences, and each one's
 * first page as a thumbnail in the cache. Called off the main thread.
 *
 * A document another app handed over for a moment (its grant ends with the activity) is copied
 * into the app's files, for the newest [COPIES] such recents up to [COPY_LIMIT] each; the rest
 * keep their thumbnail and ask to be opened again from where they're stored.
 */
class Recents(private val context: Context) {
    private val prefs = context.getSharedPreferences("recents", Context.MODE_PRIVATE)

    fun list(): List<Recent> {
        val a = JSONArray(prefs.getString("list", "[]"))
        return List(a.length()) { i ->
            val o = a.getJSONObject(i)
            Recent(Uri.parse(o.getString("uri")), o.getString("name"), o.optInt("page"), o.optInt("pages"), o.optLong("opened"), o.optDouble("offset", 0.0).toFloat(), o.optString("from").ifEmpty { null }, o.optString("file").ifEmpty { null }, o.optLong("size", -1), o.optBoolean("locked"), o.optInt("shown", o.optInt("page")))
        }
    }

    /** [r] first; the recent it replaces goes, and so does one of the same file reached through another URI. */
    fun put(r: Recent) {
        val (same, rest) = list().partition { it.same(r) }
        val list = listOf(r) + rest
        save(list.take(MAX))
        // The same file's look stays until it's drawn again for this URI: no row without one meanwhile.
        val now = thumbnail(r.uri)
        for (old in same.filter { it.uri != r.uri }) if (!now.exists()) thumbnail(old.uri).renameTo(now)
        for (old in list.drop(MAX) + same.filter { it.uri != r.uri }) forget(old.uri)
        prune()
    }

    /** [from]'s recent as [to], named [name] (the file was renamed): in its place, its look and copy with it. */
    fun rename(from: Uri, to: Uri, name: String) {
        save(list().map { if (it.uri == from) it.copy(uri = to, name = name) else it })
        if (from != to) {
            thumbnail(from).renameTo(thumbnail(to))
            copy(from).renameTo(copy(to))
        }
    }

    fun remove(uri: Uri) {
        save(list().filter { it.uri != uri })
        forget(uri)
    }

    /** Out of the list, its thumbnail and copy kept for [restore] until [forgetHidden] (or the next prune). */
    fun hide(uri: Uri) = save(list().filter { it.uri != uri })

    /** [r] back at [index], as it was before [hide]. */
    fun restore(r: Recent, index: Int) {
        val l = list().filter { it.uri != r.uri }.toMutableList()
        l.add(index.coerceIn(0, l.size), r)
        save(l.take(MAX))
    }

    /** A hidden recent's thumbnail and copy go, unless it was put back meanwhile. */
    fun forgetHidden(uri: Uri) {
        if (find(uri) == null) forget(uri)
    }

    private fun forget(uri: Uri) {
        thumbnail(uri).delete()
        copy(uri).delete()
    }

    fun copy(uri: Uri) = File(context.filesDir, "opened/${key(uri)}.pdf")

    /** Copies the file behind [uri] (readable now) for reopening once the grant has gone. */
    fun keepCopy(uri: Uri) {
        val f = copy(uri)
        f.parentFile?.mkdirs()
        val tmp = File(f.path + PART)
        val r = context.contentResolver
        val size = r.openFileDescriptor(uri, "r")?.use { it.statSize } ?: return
        if (size > COPY_LIMIT) return
        try {
            // Counted as it's copied too: a stream of unknown length (a pipe's size is -1) past the limit isn't kept.
            val whole = r.openInputStream(uri)?.use { input -> tmp.outputStream().use { copyAtMost(input, it, COPY_LIMIT) } } ?: return
            if (whole) tmp.renameTo(f)
        } finally {
            // Renamed into place, or not kept (too long, a read that failed part way): nothing left beside it.
            tmp.delete()
        }
        prune()
    }

    /**
     * Keeps the copies of the newest [COPIES] recents; a copy whose recent has gone goes too, and
     * so does a thumbnail.
     */
    private fun prune() {
        val recents = list()
        File(context.filesDir, "opened").listFiles()?.let { files ->
            val keep = recents.map { copy(it.uri) }.filter { it.exists() }.take(COPIES).map { it.name }.toSet()
            for (f in files) if (f.name !in keep && !f.name.endsWith(PART)) f.delete()
        }
        File(context.cacheDir, "thumbnails").listFiles()?.let { files ->
            val keep = recents.map { thumbnail(it.uri).name }.toSet()
            for (f in files) if (f.name !in keep) f.delete()
        }
    }

    /** A document's name among the copies and thumbnails: its address's SHA-256 (128 bits of it), so no two share one. */
    private fun key(uri: Uri): String =
        MessageDigest.getInstance("SHA-256").digest(uri.toString().toByteArray()).take(16).joinToString("") { "%02x".format(it) }

    /** Copies [input] to [out] unless it's longer than [limit] bytes: whether it all went. */
    private fun copyAtMost(input: InputStream, out: OutputStream, limit: Long): Boolean {
        val buf = ByteArray(1 shl 16)
        var total = 0L
        while (true) {
            val n = input.read(buf)
            if (n < 0) return true
            total += n
            if (total > limit) return false
            out.write(buf, 0, n)
        }
    }

    fun find(uri: Uri) = list().firstOrNull { it.uri == uri }

    /** The recent of [r]'s URI, or of the same file reached through another. */
    fun find(r: Recent) = list().let { l -> l.firstOrNull { it.uri == r.uri } ?: l.firstOrNull { it.same(r) } }

    fun thumbnail(uri: Uri) = File(context.cacheDir, "thumbnails/${key(uri)}.png")

    private fun save(list: List<Recent>) {
        val a = JSONArray()
        for (r in list) a.put(JSONObject().put("uri", r.uri.toString()).put("name", r.name).put("page", r.page).put("pages", r.pages).put("opened", r.opened).put("offset", r.offset.toDouble()).put("from", r.from ?: "").put("file", r.file ?: "").put("size", r.size).put("locked", r.locked).put("shown", r.shown))
        prefs.edit { putString("list", a.toString()) }
    }

    companion object {
        /** Where the list is read and written, one call at a time in the order asked: the reader's place, put as it's left, before Home reads it. */
        val IO = Dispatchers.IO.limitedParallelism(1)

        /** A copy on its way in, beside its name (prune leaves it to the copy under way). */
        private const val PART = ".part"

        /** Copies the last process left half made (killed part way): gone, from a thread of their own, as the app starts. */
        fun sweepParts(context: Context) {
            val dir = File(context.filesDir, "opened")
            // Only those from before this process (a file's time may be whole seconds): one it has begun is being written.
            val before = System.currentTimeMillis() - 2_000
            Thread({ dir.listFiles { f -> f.name.endsWith(PART) && f.lastModified() < before }?.forEach { it.delete() } }, "copies sweep").apply { priority = Thread.MIN_PRIORITY }.start()
        }

        private const val MAX = 50
        private const val COPIES = 10
        private const val COPY_LIMIT = 512L shl 20
    }
}
