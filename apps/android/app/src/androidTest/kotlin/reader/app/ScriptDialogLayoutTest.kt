package reader.app

import android.content.Intent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.text.TextLayoutResult
import androidx.core.content.FileProvider
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class ScriptDialogLayoutTest {
    @get:Rule val compose = createEmptyComposeRule()

    @Test
    fun passwordPromptShowsQuestionUnclipped() {
        val ctx = InstrumentationRegistry.getInstrumentation().targetContext
        val file = writePasswordPromptPdf(ctx)
        val uri = FileProvider.getUriForFile(ctx, ctx.packageName + SCANS_AUTHORITY, file)
        val intent = Intent(Intent.ACTION_VIEW, uri, ctx, ReaderActivity::class.java)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)

        val scenario = ActivityScenario.launch<ReaderActivity>(intent)
        try {
            compose.waitUntil(10_000) {
                runCatching {
                    compose.onAllNodes(hasTestTag("script-message")).fetchSemanticsNodes().isNotEmpty()
                }.getOrDefault(false)
            }

            val sub = compose.onNode(hasTestTag("script-subtitle")).assertIsDisplayed()
            val msg = compose.onNode(hasTestTag("script-message")).assertIsDisplayed()
            val ans = compose.onNode(hasTestTag("script-answer")).assertIsDisplayed()
            compose.onNode(hasTestTag("script-password-hint")).assertIsDisplayed()

            val subRect = sub.fetchSemanticsNode().boundsInRoot
            val msgNode = msg.fetchSemanticsNode()
            val msgRect = msgNode.boundsInRoot
            val ansRect = ans.fetchSemanticsNode().boundsInRoot

            val layouts = mutableListOf<TextLayoutResult>()
            msgNode.config[SemanticsActions.GetTextLayoutResult].action?.invoke(layouts)
            assertTrue("expected text layout for script-message", layouts.isNotEmpty())
            val laidOutHeight = layouts.first().size.height.toFloat()

            assertTrue(
                "question label height (${msgRect.height}) clipped below laid-out text height ($laidOutHeight)",
                msgRect.height >= laidOutHeight - 1f,
            )
            assertTrue(
                "question label (${msgRect.height}) squeezed shorter than subtitle (${subRect.height})",
                msgRect.height >= subRect.height - 1f,
            )
            assertTrue(
                "question label bottom (${msgRect.bottom}) overlapped answer field top (${ansRect.top})",
                msgRect.bottom <= ansRect.top + 1f,
            )
        } finally {
            scenario.close()
            file.delete()
        }
    }

    private fun writePasswordPromptPdf(ctx: android.content.Context): File {
        val js = """app.response({ cQuestion: "Enter your account password:", cTitle: "Account Security", bPassword: true });"""
        val escaped = js.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
        val objs = listOf(
            "<< /Type /Catalog /Pages 2 0 R /OpenAction 4 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /S /JavaScript /JS ($escaped) >>",
        )
        val sb = StringBuilder("%PDF-1.7\n")
        val offsets = mutableListOf<Int>()
        objs.forEachIndexed { idx, body ->
            offsets.add(sb.toString().toByteArray(Charsets.UTF_8).size)
            sb.append("${idx + 1} 0 obj\n$body\nendobj\n")
        }
        val xref = sb.toString().toByteArray(Charsets.UTF_8).size
        sb.append("xref\n0 ${objs.size + 1}\n0000000000 65535 f \n")
        for (off in offsets) sb.append(String.format("%010d 00000 n \n", off))
        sb.append("trailer\n<< /Size ${objs.size + 1} /Root 1 0 R >>\nstartxref\n$xref\n%%EOF\n")
        val scans = File(ctx.filesDir, "Scans").apply { mkdirs() }
        return File(scans, "prompt-layout-test.pdf").apply { writeBytes(sb.toString().toByteArray(Charsets.UTF_8)) }
    }
}