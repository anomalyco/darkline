package reader.app

import android.content.Intent
import android.content.res.Resources
import android.net.Uri
import android.view.KeyEvent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isSelected
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performCustomAccessibilityActionWithLabel
import androidx.compose.ui.test.performTouchInput
import androidx.core.content.FileProvider
import androidx.lifecycle.ViewModelProvider
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import reader.engine.Style
import reader.engine.Tabs

/**
 * A tablet reader's tabs, what tear can't reach: the strip, the close prompt, drag, overflow, leaving and coming
 * back, a background tab's sound muted from another tab, and tabs whose files changed or went under their edits,
 * driven through the real activity. Checked by behaviour (the tab model, each tab's document and player), never
 * sizes, words or timings. A tablet only (it
 * skips on a phone); opt-in: `./gradlew :app:connectedAndroidTest` on a tablet emulator.
 */
@RunWith(AndroidJUnit4::class)
class TabletTabs {
    @get:Rule
    val compose = createEmptyComposeRule()

    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val dir = File(context.filesDir, "Scans/tabs-test")
    private var scenario: ActivityScenario<ReaderActivity>? = null

    @Before
    fun setUp() {
        assumeTrue(Resources.getSystem().configuration.smallestScreenWidthDp >= 600)
        Prefs.prefs(context, Prefs.TABS).edit().clear().commit()
        dir.mkdirs()
    }

    @After
    fun tearDown() {
        scenario?.close()
        Prefs.prefs(context, Prefs.TABS).edit().clear().commit()
        dir.deleteRecursively()
    }

    @Test
    fun opensSwitchesAndAsksBeforeClosingAnEditedTab() {
        val a = doc("a")
        val b = doc("b")
        open(a)
        // One document: the reader is a phone's, no strip.
        assertEquals(0, tabNodes().fetchSemanticsNodes().size)
        open(b)
        waitFor { strip().tabs.size == 2 && active()?.uri == b.uri }
        // The same document again selects its tab.
        open(a)
        waitFor { strip().tabs.size == 2 && active()?.uri == a.uri }
        tabNodes()[1].performClick()
        waitFor { active()?.uri == b.uri }
        tabNodes()[1].assertIsSelected()
        tabNodes()[0].performClick()
        waitFor { active()?.uri == a.uri && active()?.edits?.value != null }
        val before = a.readBytes()
        ink(active()!!)
        waitFor { strip().tabs[0].edited }
        // Close asks; Cancel keeps it, Don't Save closes it with the file as it was.
        compose.onNode(hasContentDescription(context.getString(R.string.close_tab))).performClick()
        compose.onNode(hasText(context.getString(R.string.cancel))).performClick()
        waitFor { strip().tabs.size == 2 && tabs { asking } == null }
        compose.onNode(hasContentDescription(context.getString(R.string.close_tab))).performClick()
        compose.onNode(hasText(context.getString(R.string.dont_save))).performClick()
        waitFor { strip().tabs.size == 1 && active()?.uri == b.uri }
        assertTrue(before.contentEquals(a.readBytes()))
        // Opened again, it has nothing unsaved: Don't Save dropped the journal.
        open(a)
        waitFor { active()?.uri == a.uri && active()?.edits?.value != null }
        assertFalse(active()!!.edits.value!!.unsaved)
    }

    @OptIn(ExperimentalTestApi::class)
    @Test
    fun reordersByDragAndActionAndListsTabsThatDontFit() {
        val docs = (0 until 3).map { doc("r$it") }
        docs.forEach(::open)
        waitFor { strip().tabs.size == 3 }
        val first = strip().tabs[0].id
        // Touch and hold (its menu shows), then drag right past the next tab's middle.
        tabNodes()[0].performTouchInput { down(center) }
        waitFor { compose.onAllNodes(hasText(context.getString(R.string.close_other_tabs))).fetchSemanticsNodes().isNotEmpty() }
        tabNodes()[0].performTouchInput {
            moveBy(Offset(width * 1.2f, 0f))
            up()
        }
        waitFor { strip().tabs[1].id == first }
        // TalkBack's Move left puts it back.
        tabNodes()[1].performCustomAccessibilityActionWithLabel(context.getString(R.string.move_left))
        waitFor { strip().tabs[0].id == first }
        // More than the strip holds: All tabs lists them, and the one picked shows, in view.
        var n = 3
        while (compose.onAllNodes(hasContentDescription(context.getString(R.string.all_tabs))).fetchSemanticsNodes().isEmpty()) {
            check(n < 40) { "the strip never overflowed" }
            open(doc("r${n++}"))
            waitFor { strip().tabs.size == n }
        }
        pick(0)
        tabNodes()[0].assertIsSelected()
        assertActiveInStrip()
        pick(n - 1)
        assertActiveInStrip()
        // Ctrl+Tab from the last wraps to the first.
        scenario!!.onActivity { it.dispatchKeyEvent(KeyEvent(0, 0, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_TAB, 0, KeyEvent.META_CTRL_ON)) }
        waitFor { strip().active == strip().tabs[0].id }
        assertActiveInStrip()
        // The active tab moved past the strip's end a step at a time (TalkBack's Move right) stays in view.
        val moving = strip().tabs[0].id
        repeat(n - 1) {
            compose.onNode(activeTab()).performCustomAccessibilityActionWithLabel(context.getString(R.string.move_right))
            compose.waitForIdle()
        }
        waitFor { strip().tabs.last().id == moving }
        assertActiveInStrip()
    }

    /** All tabs, then the tab at [i]: it's the one showing. */
    private fun pick(i: Int) {
        compose.onNode(hasContentDescription(context.getString(R.string.all_tabs))).performClick()
        compose.onNode(hasText(strip().tabs[i].title) and SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Checkbox)).performClick()
        waitFor { strip().active == strip().tabs[i].id }
    }

    private fun activeTab() = SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Tab) and isSelected()

    /** The active tab is on screen whole: inside the strip's scrolling part, clear of its ends and its buttons. */
    private fun assertActiveInStrip() {
        compose.waitForIdle()
        val tab = compose.onNode(activeTab()).assertIsDisplayed().fetchSemanticsNode()
        val strip = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsProperties.HorizontalScrollAxisRange) and SemanticsMatcher.keyIsDefined(SemanticsProperties.SelectableGroup))
            .fetchSemanticsNode().boundsInRoot
        val left = tab.positionInRoot.x
        val right = left + tab.size.width
        assertTrue("tab ${left}..${right} outside the strip ${strip.left}..${strip.right}", left >= strip.left - 1f && right <= strip.right + 1f)
    }

    @Test
    fun homeKeepsTheTabsAndTheyComeBackWhereTheyWere() {
        val a = doc("h-a", pages = 6)
        val b = doc("h-b", pages = 6)
        val c = doc("h-c")
        open(a)
        open(b)
        waitFor { active()?.uri == b.uri && active()?.edits?.value != null }
        ink(active()!!)
        waitFor { strip().tabs[1].edited }
        tabNodes()[0].performClick()
        waitFor { active()?.uri == a.uri }
        compose.waitForIdle()
        // Down a few screens in A, then Back: Home, every document let go, the list kept.
        repeat(4) { scenario!!.onActivity { it.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_PAGE_DOWN)) } }
        compose.waitForIdle()
        val place = active()!!.let { m -> main { m.camera()!! } }
        assertTrue(place.page > 0 || place.offset > 0f)
        scenario!!.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        waitFor { scenario!!.state == androidx.lifecycle.Lifecycle.State.DESTROYED }
        // A document opened from Home: every tab back, the new one beside them.
        open(c)
        waitFor { strip().tabs.size == 3 && active()?.uri == c.uri }
        // B's edits show before it loads, and come back from the journal when it does.
        val edited = strip().tabs.indexOfFirst { it.title == b.name }
        assertTrue(strip().tabs[edited].edited)
        val unloaded = strip().tabs[edited].id
        assertNull(tabs { model(unloaded) })
        tabNodes()[strip().tabs.indexOfFirst { it.title == a.name }].performClick()
        waitFor { active()?.uri == a.uri && active()?.state?.value is ReaderModel.State.Ready }
        compose.waitForIdle()
        val back = active()!!.let { m -> main { m.camera()!! } }
        assertEquals(place.page, back.page)
        assertEquals(place.offset, back.offset, 0.001f)
        assertEquals(place.zoom, back.zoom, 0.001f)
        tabNodes()[edited].performClick()
        waitFor { active()?.uri == b.uri && active()?.edits?.value?.unsaved == true }
        active()!!.let { m -> main { m.dropEdits() } }
    }

    @Test
    fun aCopySavedAndReadOnFromIsTheTabsDocument() {
        val a = doc("c-a")
        val b = doc("c-b")
        open(a)
        open(b)
        tabNodes()[0].performClick()
        waitFor { active()?.uri == a.uri && active()?.edits?.value != null }
        ink(active()!!)
        waitFor { strip().tabs[0].edited }
        val copy = File(dir, "c-copy.pdf").apply { writeBytes(ByteArray(0)) }
        active()!!.let { m -> main { m.saveCopyTo(copy.uri) } }
        waitFor { strip().tabs[0].title == copy.name }
        // Opening the copy finds its tab; Home and back, the tab comes back on the copy.
        open(copy)
        assertEquals(2, strip().tabs.size)
        scenario!!.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        waitFor { scenario!!.state == androidx.lifecycle.Lifecycle.State.DESTROYED }
        open(b)
        waitFor { strip().tabs.size == 2 }
        assertEquals(listOf(copy.name, b.name), strip().tabs.map { it.title })
        tabNodes()[0].performClick()
        waitFor { active()?.uri == copy.uri && active()?.state?.value is ReaderModel.State.Ready }
    }

    @Test
    fun aBackgroundTabPlaysOnIsMutedFromAnotherAndOneTabIsHeard() {
        val s1 = doc("s1", sound = true)
        val s2 = doc("s2", sound = true)
        val plain = doc("p")
        listOf(s1, plain, s2).forEach(::open)
        waitFor { strip().tabs.size == 3 }
        tabNodes()[0].performClick()
        waitFor { active()?.uri == s1.uri && active()?.state?.value is ReaderModel.State.Ready }
        val first = active()!!
        play(first)
        // Another tab shown: the sound plays on, its tab's speaker says so.
        tabNodes()[1].performClick()
        waitFor { active()?.uri == plain.uri }
        assertTrue(main { first.playback.playing })
        waitFor { strip().tabs[0].audio == Tabs.Audio.PLAYING }
        // Its speaker, from the tab showing, mutes it.
        compose.onNode(hasContentDescription(context.getString(R.string.mute_tab))).performClick()
        waitFor { strip().tabs[0].audio == Tabs.Audio.MUTED && main { first.playback.muted } }
        // A clip in another tab: the first one pauses.
        tabNodes()[2].performClick()
        waitFor { active()?.uri == s2.uri && active()?.state?.value is ReaderModel.State.Ready }
        play(active()!!)
        waitFor { !main { first.playback.playing } }
    }

    @Test
    fun aTabWhoseFileChangedAsksAndOneWhoseFileWentOpensFromItsJournal() {
        val a = doc("f-a")
        val b = doc("f-b")
        val c = doc("f-c")
        listOf(a, b, c).forEach(::open)
        waitFor { strip().tabs.size == 3 }
        for ((i, f) in listOf(a, b).withIndex()) {
            tabNodes()[i].performClick()
            waitFor { active()?.uri == f.uri && active()?.edits?.value != null }
            ink(active()!!)
            waitFor { strip().tabs[i].edited }
        }
        tabNodes()[2].performClick()
        waitFor { active()?.uri == c.uri }
        // Home: every document let go, the edits journaled. Another app rewrites A and deletes B meanwhile.
        scenario!!.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        waitFor { scenario!!.state == androidx.lifecycle.Lifecycle.State.DESTROYED }
        val other = doc("f-other", pages = 3).readBytes()
        a.writeBytes(other)
        assertTrue(b.delete())
        open(c)
        waitFor { strip().tabs.size == 3 }
        // A shows as it was left and asks; Save anyway writes the edits over the other app's file.
        tabNodes()[0].performClick()
        waitFor { active()?.uri == a.uri && active()?.fileChanged?.value == true }
        assertTrue(active()!!.edits.value!!.unsaved)
        compose.onNode(hasText(context.getString(R.string.save_anyway))).performClick()
        waitFor { active()?.edits?.value?.unsaved == false }
        assertFalse(other.contentEquals(a.readBytes()))
        // B's file is gone: its tab stays, open from its journal with the edits, and Save asks for a new file.
        tabNodes()[1].performClick()
        waitFor { active()?.uri == b.uri && active()?.fit?.value == reader.engine.Edit.FIT_MISSING }
        assertEquals(3, strip().tabs.size)
        assertTrue(active()!!.edits.value!!.unsaved)
        var refused = false
        active()!!.let { m -> main { m.save(refused = { refused = true }) {} } }
        waitFor { refused }
        assertFalse(b.exists())
        active()!!.let { m -> main { m.dropEdits() } }
    }
    private fun ink(m: ReaderModel) = main { m.addInk(0, floatArrayOf(100f, 100f, 1f, 200f, 220f, 1f), Style(1f, 0f, 0f, 1f, 2f)) }

    private fun play(m: ReaderModel) {
        main {
            val pages = (m.state.value as ReaderModel.State.Ready).pages
            m.playback.tap(0, pages.doc.media(0).first())
        }
        waitFor { main { m.playback.playing } }
    }

    private fun open(f: File) {
        val uri = FileProvider.getUriForFile(context, context.packageName + SCANS_AUTHORITY, f)
        val intent = Intent(Intent.ACTION_VIEW, uri, context, ReaderActivity::class.java).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        val s = scenario
        if (s == null || s.state == androidx.lifecycle.Lifecycle.State.DESTROYED) scenario = ActivityScenario.launch(intent) else s.onActivity { it.startActivity(intent) }
        waitFor { active()?.uri == uri }
    }

    /** [f] on the reader's tabs, on the main thread. */
    private fun <T> tabs(f: ReaderTabs.() -> T): T = main {
        lateinit var t: ReaderTabs
        scenario!!.onActivity { t = ViewModelProvider(it)[ReaderTabs::class.java] }
        t.f()
    }

    private fun strip(): Tabs.View = tabs { strip!! }

    private fun active(): ReaderModel? = tabs { model(shown) }

    private val File.uri: Uri get() = FileProvider.getUriForFile(context, context.packageName + SCANS_AUTHORITY, this)

    private fun tabNodes() = compose.onAllNodes(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Tab))

    private fun waitFor(f: () -> Boolean) = compose.waitUntil(WAIT_MS) { runCatching(f).getOrDefault(false) }

    private fun <T> main(f: () -> T): T {
        var r: Result<T>? = null
        InstrumentationRegistry.getInstrumentation().runOnMainSync { r = runCatching(f) }
        return r!!.getOrThrow()
    }

    /** A small PDF: [pages] pages of text, the first with a sound (a 30 s tone) when [sound]. */
    private fun doc(name: String, pages: Int = 2, sound: Boolean = false): File {
        val objs = mutableListOf("<< /Type /Catalog /Pages 2 0 R >>", "", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
        val binary = mutableMapOf<Int, ByteArray>()
        var tone = 0
        if (sound) {
            val data = ByteArray(8000 * 30) { if ((it / 20) % 2 == 0) 40 else -40 }
            objs += "<< /Type /Sound /R 8000 /C 1 /B 8 /E /Signed /Length ${data.size} >>"
            tone = objs.size
            binary[tone] = data
        }
        val kids = mutableListOf<Int>()
        for (p in 0 until pages) {
            val content = "BT /F1 24 Tf 72 700 Td ($name page ${p + 1}) Tj ET"
            objs += "<< /Length ${content.length} >>\nstream\n$content\nendstream"
            val annots = if (sound && p == 0) " /Annots [${objs.size + 2} 0 R]" else ""
            objs += "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents ${objs.size} 0 R /Resources << /Font << /F1 3 0 R >> >>$annots >>"
            kids += objs.size
            if (sound && p == 0) objs += "<< /Type /Annot /Subtype /Sound /Rect [500 700 560 760] /Sound $tone 0 R >>"
        }
        objs[1] = "<< /Type /Pages /Kids [${kids.joinToString(" ") { "$it 0 R" }}] /Count ${kids.size} >>"
        val out = java.io.ByteArrayOutputStream()
        fun w(s: String) = out.write(s.toByteArray(Charsets.ISO_8859_1))
        w("%PDF-1.7\n")
        val offsets = objs.mapIndexed { i, o ->
            out.size().also {
                w("${i + 1} 0 obj\n")
                val bytes = binary[i + 1]
                if (bytes == null) w(o) else {
                    w("$o\nstream\n")
                    out.write(bytes)
                    w("\nendstream")
                }
                w("\nendobj\n")
            }
        }
        val xref = out.size()
        w("xref\n0 ${objs.size + 1}\n0000000000 65535 f\r\n")
        offsets.forEach { w(String.format("%010d 00000 n\r\n", it)) }
        w("trailer\n<< /Size ${objs.size + 1} /Root 1 0 R >>\nstartxref\n$xref\n%%EOF\n")
        return File(dir, "$name.pdf").apply { writeBytes(out.toByteArray()) }
    }

    private companion object {
        const val WAIT_MS = 10_000L
    }
}
