package reader.engine

import java.io.Closeable
import java.nio.ByteBuffer
import java.nio.ByteOrder
import reader.ffi.Native

/**
 * A block of a page's text: its [lines]' boxes (x0, y0, x1, y1, page space, top to bottom), the
 * [rect] they make, its type's [size] and [font], and [why] it changes a line at a time (null: it's
 * edited as a paragraph).
 */
class TextBlock(val page: Int, val lines: List<FloatArray>, val rect: FloatArray, val size: Float, val font: String, val why: String?) {
    val editable get() = why == null

    /** Its lines' boxes one after another, as the calls take them. */
    fun flat() = FloatArray(lines.size * 4) { lines[it / 4][it % 4] }
}

/** What a paragraph's text as typed would do: the area drawn ([rect], page space; empty: nothing set anew), too long for the room below it, the font standing in for [substituted] characters its fonts lack (empty: none), and the caret at each UTF-16 boundary ([carets]: x, its line's baseline). */
class ParagraphPreview(val rect: FloatArray, val overflow: Boolean, val substitute: String, val substituted: Int, val carets: FloatArray) {
    val count get() = carets.size / 2
}

/**
 * A paragraph of a page's text being changed (Edit.openParagraph), or a line (Edit.openRun), each
 * keystroke's text set anew a line at a time as the edit would set it: where each caret goes and
 * its glyphs, drawn by the rasteriser the page's tiles use. One thread at a time (the main one, once opened).
 */
class Paragraph internal constructor(private var handle: Long) : Closeable {
    /** Its text as editing started. */
    val text: String = Native.paragraphText(handle).orEmpty()

    /** The paragraph as an edit to [text] would set it; null when it can't be (a character no font has). */
    fun preview(text: String): ParagraphPreview? = previewed(Native.paragraphPreview(handle, text))

    /** The paragraph as Fit sets [text] at [fit] of its size ([fit]'s share): drawn so while the edit's page is drawn. */
    fun previewFit(text: String, fit: Float): ParagraphPreview? = previewed(Native.paragraphPreviewFit(handle, text, fit))

    private fun previewed(a: ByteArray?): ParagraphPreview? {
        if (a == null) return null
        val b = ByteBuffer.wrap(a).order(ByteOrder.nativeOrder())
        val name = a.copyOfRange(20, 52).let { n -> String(n, 0, n.indexOf(0).let { if (it < 0) 32 else it }, Charsets.UTF_8) }
        val c = (Native.paragraphCarets(handle) as ByteBuffer?)?.order(ByteOrder.nativeOrder())
        val carets = if (c == null) FloatArray(0) else FloatArray(c.capacity() / 4) { c.getFloat(it * 4) }
        return ParagraphPreview(FloatArray(4) { b.getFloat(it * 4) }, b.getInt(16) != 0, name, b.getInt(52), carets)
    }

    /** The last preview drawn at [scale] pixels a point, its top-left at page point [x], [y], into [pixels] (direct, RGBA premultiplied: a Bitmap's ARGB_8888): the lines set anew on paper, the text below pushed in its place, transparent elsewhere. */
    fun draw(scale: Float, x: Float, y: Float, width: Int, height: Int, pixels: ByteBuffer, darkPages: Boolean) =
        Native.paragraphDraw(handle, scale, x, y, width, height, pixels, width * 4, if (darkPages) Document.RENDER_DARK_PAGES else 0) == 0

    /** The share of its size the paragraph needs to fit [text] in the room below it, and that size (points); null when even a tenth smaller won't do. */
    fun fit(text: String): Pair<Float, Float>? {
        val a = Native.paragraphFit(handle, text) ?: return null
        val b = ByteBuffer.wrap(a).order(ByteOrder.nativeOrder())
        val share = b.getFloat(0)
        return if (share > 0f) share to b.getFloat(4) else null
    }

    override fun close() {
        if (handle != 0L) Native.paragraphFree(handle)
        handle = 0L
    }
}
