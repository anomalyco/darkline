package reader.app

import android.view.TextureView
import android.widget.FrameLayout
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

class Gl3DViewportTest {
    /**
     * AND-01: on Android API 24+ a TextureView refuses a background drawable, so setBackground*
     * throws UnsupportedOperationException. The viewport is therefore a FrameLayout that holds
     * the TextureView as a child, never a TextureView itself.
     */
    @Test
    fun viewportIsAFrameLayoutNotATextureView() {
        val cls = Gl3DViewportView::class.java
        assertTrue("Gl3DViewportView must be a FrameLayout", FrameLayout::class.java.isAssignableFrom(cls))
        assertFalse("Gl3DViewportView must not extend TextureView", TextureView::class.java.isAssignableFrom(cls))
        assertTrue(
            "Gl3DViewportView must hold a TextureView for GLES rendering",
            cls.declaredFields.any { it.type == TextureView::class.java && it.name == "texture" },
        )
    }

    /**
     * The same rule across the Android sources: neither a TextureView subclass nor a TextureView
     * field ever gets a background. A background belongs on a plain View beside it.
     */
    @Test
    fun noTextureViewSetsABackground() {
        val violations = androidRoot().walkTopDown()
            .onEnter { it.name != "build" && it.name != ".gradle" }
            .filter { it.isFile && it.extension == "kt" && it.path.replace('\\', '/').contains("/src/main/") }
            .flatMap { violationsIn(it) }
            .toList()
        assertTrue(
            "TextureView backgrounds (AND-01):" + violations.joinToString("") { "\n" + it },
            violations.isEmpty(),
        )
    }

    /** The apps/android directory, found from the test's working directory upwards. */
    private fun androidRoot(): File {
        var dir: File? = File(System.getProperty("user.dir") ?: ".").absoluteFile
        while (dir != null) {
            if (dir.name == "android" && File(dir, "app/src/main").isDirectory) return dir
            val nested = File(dir, "apps/android")
            if (File(nested, "app/src/main").isDirectory) return nested
            dir = dir.parentFile
        }
        throw AssertionError("apps/android not found above " + System.getProperty("user.dir"))
    }

    private fun violationsIn(file: File): List<String> {
        val text = file.readText()
        // Most files never mention TextureView; skip them before any regex runs.
        if (!text.contains("TextureView")) return emptyList()
        val violations = mutableListOf<String>()
        fun line(index: Int) = text.substring(0, index).count { it == '\n' } + 1

        // A class whose supertypes include TextureView: it is the TextureView, so even a bare
        // `background =` in its body is illegal.
        for (match in subclassRegex.findAll(text)) {
            val bodyStart = match.range.last + 1
            val body = text.substring(bodyStart, bodyEnd(text, bodyStart))
            val hit = setterRegex.find(body) ?: continue
            val at = bodyStart + hit.range.first
            violations += "${file.path}:${line(at)}: ${match.groupValues[1]} (a TextureView) sets a background"
        }

        // A TextureView field, whether declared with its type or initialised from the constructor.
        for (match in fieldRegex.findAll(text)) {
            val name = match.groupValues[1].ifEmpty { match.groupValues[2] }
            val use = Regex("""\b${Regex.escape(name)}\s*\.\s*(?:background\s*=|setBackground\w*\s*\()""")
            val hit = use.find(text) ?: continue
            violations += "${file.path}:${line(hit.range.first)}: $name (a TextureView field) sets a background"
        }
        return violations
    }

    /** A class whose supertype list names TextureView. */
    private val subclassRegex = Regex(
        """\bclass\s+(\w+)[^{}]*?:\s*[^{}]*?\bTextureView\s*\(""",
        RegexOption.DOT_MATCHES_ALL,
    )

    /** A background being set from inside the class itself (the TextureView is `this`). */
    private val setterRegex = Regex("""(?:^|[^\w.])(?:background\s*=|setBackground\w*\s*\()""", RegexOption.MULTILINE)

    /** A TextureView field, declared with its type or initialised from the constructor. */
    private val fieldRegex = Regex(
        """\b(?:val|var)\s+(\w+)\s*:\s*TextureView\??|\b(?:val|var)\s+(\w+)\s*=\s*TextureView\s*\(""",
    )

    /** The index just past the body's closing brace, from the first `{` at or after [from]. */
    private fun bodyEnd(text: String, from: Int): Int {
        val open = text.indexOf('{', from)
        if (open < 0) return text.length
        var depth = 0
        for (i in open until text.length) {
            when (text[i]) {
                '{' -> depth++
                '}' -> if (--depth == 0) return i + 1
            }
        }
        return text.length
    }
}