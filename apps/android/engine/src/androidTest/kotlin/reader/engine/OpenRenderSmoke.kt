package reader.engine

import android.graphics.Bitmap
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import reader.ffi.Native

/**
 * The critical path through the real JNI library on a device or emulator: open a PDF, render a
 * tile, read its text, search it, and reduce its file size. Opt-in: it runs only with `./gradlew :engine:connectedAndroidTest`.
 */
@RunWith(AndroidJUnit4::class)
class OpenRenderSmoke {
    /** One page with a line of Helvetica text. */
    private fun pdf(): ByteArray {
        val content = "BT /F1 36 Tf 72 700 Td (Hello reader) Tj ET"
        val objs = listOf(
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
            "<< /Length ${content.length} >>\nstream\n$content\nendstream",
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        )
        val out = StringBuilder("%PDF-1.7\n")
        val offsets = objs.mapIndexed { i, o -> out.length.also { out.append("${i + 1} 0 obj\n$o\nendobj\n") } }
        val xref = out.length
        out.append("xref\n0 ${objs.size + 1}\n0000000000 65535 f\r\n")
        offsets.forEach { out.append(String.format("%010d 00000 n\r\n", it)) }
        out.append("trailer\n<< /Size ${objs.size + 1} /Root 1 0 R >>\nstartxref\n$xref\n%%EOF\n")
        return out.toString().toByteArray(Charsets.ISO_8859_1)
    }

    @Test
    fun opensRendersReadsAndSearches() {
        val dir = InstrumentationRegistry.getInstrumentation().targetContext.cacheDir
        val file = File(dir, "smoke.pdf").apply { writeBytes(pdf()) }
        Document.open(file.path).use { doc ->
            assertEquals(1, doc.pageCount)
            assertEquals(612f, doc.pageSizes[0].width, 0.01f)
            // The text's corner: x 72, y 792 - 700 - 36 from the top, at one pixel a point.
            val bmp = Bitmap.createBitmap(256, 64, Bitmap.Config.ARGB_8888)
            Cancel().use { assertEquals(Document.RENDERED, doc.renderInto(0, 1f, 64, 50, 256, 64, bmp, it)) }
            val dark = (0 until 256 * 64).count { (bmp.getPixel(it % 256, it / 256) and 0xFF) < 128 }
            assertTrue("the text drew ($dark dark pixels)", dark > 100)
            val text = doc.text(0)
            assertTrue(text.count >= "Hello reader".length)
            assertEquals("Hello reader", doc.textRange(0, 0, text.count).trim())
            Cancel().use { assertEquals(1, doc.search("READER", 0, 1, it).size) }
        }
        file.delete()
    }

    /**
     * One page drawing a side x side unfiltered RGB image: smooth shades with grain, as a photo or
     * a scan is, so packing it beats storing it and JPEG beats packing it (a flat ramp packs so
     * well that no JPEG could).
     */
    private fun imagePdf(side: Int): ByteArray {
        var seed = 1L
        val px = ByteArray(side * side * 3)
        for (i in 0 until side * side) {
            seed = seed * 6364136223846793005L + 1442695040888963407L
            val grain = ((seed ushr 33) % 24).toInt() - 12
            val x = i % side
            val y = i / side
            px[i * 3] = ((x * 255 / side + grain).coerceIn(0, 255)).toByte()
            px[i * 3 + 1] = ((y * 255 / side + grain).coerceIn(0, 255)).toByte()
            px[i * 3 + 2] = (((x + y) * 255 / (side * 2) + grain).coerceIn(0, 255)).toByte()
        }
        fun str(s: String) = s.toByteArray(Charsets.ISO_8859_1)
        val content = str("q 100 0 0 100 50 50 cm /Im1 Do Q")
        val objs = listOf(
            str("<< /Type /Catalog /Pages 2 0 R >>"),
            str("<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 300] >>"),
            str("<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>"),
            str("<< /Length ${content.size} >>\nstream\n") + content + str("\nendstream"),
            str("<< /Type /XObject /Subtype /Image /Width $side /Height $side /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length ${px.size} >>\nstream\n") + px + str("\nendstream"),
        )
        var out = str("%PDF-1.7\n")
        val offsets = mutableListOf<Int>()
        objs.forEachIndexed { i, o ->
            offsets.add(out.size)
            out += str("${i + 1} 0 obj\n") + o + str("\nendobj\n")
        }
        val xref = out.size
        out += str("xref\n0 ${objs.size + 1}\n0000000000 65535 f\r\n")
        offsets.forEach { out += str(String.format("%010d 00000 n\r\n", it)) }
        out += str("trailer\n<< /Size ${objs.size + 1} /Root 1 0 R >>\nstartxref\n$xref\n%%EOF\n")
        return out
    }

    /**
     * Reduce file size through the real library: every level writes a copy that opens with every
     * page, the lossy levels replace the image and come out smaller than the lossless one, a
     * cancel leaves nothing, and an unsigned document says it has no signatures.
     */
    @Test
    fun reducesAtEveryLevel() {
        val dir = InstrumentationRegistry.getInstrumentation().targetContext.cacheDir
        val file = File(dir, "reduce.pdf").apply { writeBytes(imagePdf(600)) }
        val journal = File(dir, "reduce-journal").apply { mkdirs() }
        val sizes = mutableMapOf<Int, Long>()
        Document.open(file.path).use { doc ->
            Edit.begin(doc, null, journal.path, file.path)!!.use { edit ->
                assertEquals(0, edit.signatures())
                for (level in listOf(Edit.REDUCE_LOSSLESS, Edit.REDUCE_BALANCED, Edit.REDUCE_SMALLEST)) {
                    val copy = File(dir, "reduced-$level.pdf")
                    val made = Cancel().use { edit.reduce(level, copy.path, it) }
                    assertTrue("level $level: " + Native.lastError(), made != null)
                    assertEquals(file.length(), made!!.before)
                    assertTrue("level $level isn't smaller (${made.after} of ${made.before})", made.smaller)
                    assertEquals(if (level == Edit.REDUCE_LOSSLESS) 0 else 1, made.images)
                    Document.open(copy.path).use { assertEquals(1, it.pageCount) }
                    sizes[level] = made.after
                    copy.delete()
                }
                assertTrue("the lossy levels shrink the image: $sizes", sizes[Edit.REDUCE_BALANCED]!! < sizes[Edit.REDUCE_LOSSLESS]!!)
                assertTrue("72 dpi is smaller than 150 dpi: $sizes", sizes[Edit.REDUCE_SMALLEST]!! < sizes[Edit.REDUCE_BALANCED]!!)
                // A cancel: no copy, and the status says why.
                val stopped = File(dir, "stopped.pdf")
                val none = Cancel().use { it.cancel(); edit.reduce(Edit.REDUCE_SMALLEST, stopped.path, it) }
                assertEquals(null, none)
                assertEquals(CANCELLED, edit.status)
                assertTrue("a cancelled copy was left behind", !stopped.exists())
            }
        }
        file.delete()
        journal.deleteRecursively()
    }

    private companion object {
        /** READER_STATUS_CANCELLED. */
        const val CANCELLED = 6
    }
}
