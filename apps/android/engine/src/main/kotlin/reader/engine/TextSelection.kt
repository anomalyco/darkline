package reader.engine

import java.io.Closeable
import reader.ffi.Native

/**
 * A selection of a document's text, kept by the core (reader_core::Selection, as the desktop's): from
 * a caret on one page to one on another, snapped to words or lines as it started. Points are in
 * page space. Calls do real work (a page's text is read the first time it's reached): off the main
 * thread, one at a time.
 */
class TextSelection internal constructor(private var handle: Long) : Closeable {
    /** The word or line under the point ([granularity]), or a caret ([CHAR]); false when there's no text there. */
    fun start(page: Int, x: Float, y: Float, granularity: Int) = Native.selectionStart(handle, page, x, y, granularity) == 0 && range() != null

    /** Moves the gesture's end to the point, on any page, snapped as it started. */
    fun extend(page: Int, x: Float, y: Float) {
        Native.selectionExtend(handle, page, x, y)
    }

    /** Moves one end ([START] or [END]: a handle) to the point; dragged past the other, they swap. */
    fun move(end: Int, page: Int, x: Float, y: Float) {
        Native.selectionMove(handle, end, page, x, y)
    }

    fun all() {
        Native.selectionAll(handle)
    }

    fun clear() = Native.selectionClear(handle)

    /** Where it runs: start page, start character, end page, end character (exclusive), and 1 where the
     *  start's and the end's lines read right to left (else 0); null when it covers no text. */
    fun range(): IntArray? = IntArray(6).takeIf { Native.selectionRange(handle, it) == 1 }

    /** Its highlight on pages [first] to [first] + [count]: one hit a page with a rectangle a line. */
    fun rects(first: Int, count: Int): List<SearchHit> = Document.readHits(Native.selectionRects(handle, first, count))

    /** The text as copying gives it; a whole book's reads every page. */
    fun text(): String? = Native.selectionText(handle)

    /** Runs [f] with the core's handle (an edit marks the selection's text). */
    internal fun <T> withHandle(f: (Long) -> T): T = f(handle)

    override fun close() {
        if (handle != 0L) Native.selectionFree(handle)
        handle = 0
    }

    companion object {
        const val CHAR = 0
        const val WORD = 1
        const val LINE = 2
        const val START = 0
        const val END = 1
    }
}
