package reader.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class FileNamesTest {
    /**
     * T10-001: attacker-controlled provider DISPLAY_NAMEs carrying Unicode bidi/format controls
     * (such as U+202E RLO) must have them stripped before becoming suggested or written filenames.
     */
    @Test
    fun bidiControlsNeverSurviveInSuggestedPdfNames() {
        val hostile = "Invoice\u202Egpj.scr.pdf"
        val result = FileNames.pdf(hostile)
        assertFalse("RLO must be stripped: $result", result.contains('\u202E'))
        assertEquals("Invoicegpj.scr.pdf", result)
    }

    @Test
    fun allBidiAndFormatControlsAreStrippedFromSuggestedNames() {
        val controls = listOf(
            '\u061C',
            '\u200B', '\u200C', '\u200D', '\u200E', '\u200F',
            '\u202A', '\u202B', '\u202C', '\u202D', '\u202E',
            '\u2066', '\u2067', '\u2068', '\u2069',
            '\uFEFF',
        )
        for (c in controls) {
            assertTrue("expected Cf control U+%04X to be flagged".format(c.code), FileNames.isBidiOrFormatControl(c))
            val sanitized = FileNames.sanitizeSuggested("Report${c}gpj.pdf", "Document")
            assertEquals("Reportgpj.pdf", sanitized)
        }
        // Path separators and control characters are stripped; empty or dot-only names fall back.
        assertEquals("subreport.pdf", FileNames.sanitizeSuggested("sub/report\u0000.pdf", "Document"))
        assertEquals("Document", FileNames.sanitizeSuggested("\u202E\u2066  ", "Document"))
        assertEquals("Document", FileNames.sanitizeSuggested("..", "Document"))
        // Legitimate international filenames are preserved intact.
        assertEquals("Rechnung März 2026.pdf", FileNames.sanitizeSuggested("Rechnung März 2026.pdf", "Document"))
    }

    @Test
    fun pdfHeaderSniffingAcceptsExtensionlessPdfAndRejectsNonPdf() {
        assertTrue(FileNames.hasPdfHeader("%PDF-1.7\n".toByteArray()))
        val withPreamble = ByteArray(512) { ' '.code.toByte() } + "%PDF-1.4\n".toByteArray()
        assertTrue(FileNames.hasPdfHeader(withPreamble))
        val pastLimit = ByteArray(1024) { 'x'.code.toByte() } + "%PDF-1.4\n".toByteArray()
        assertFalse(FileNames.hasPdfHeader(pastLimit))
        assertFalse(FileNames.hasPdfHeader("plain text".toByteArray()))
        assertFalse(FileNames.hasPdfHeader(ByteArray(0)))
        assertEquals(listOf("*/*"), FileNames.OPEN_PDF_MIME_TYPES.toList())
    }
}
