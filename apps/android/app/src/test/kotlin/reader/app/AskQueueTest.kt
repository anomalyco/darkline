package reader.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * A document's scripts may ask for two things in one event, and its confirmation dialog is one at a time. Before the
 * queue the second request replaced the first unseen, and a tap that arrived after the replacement acted on whatever
 * showed then: a link the person never read opened. These keep that (the finding behind this fix), the order requests
 * show in, a timer that must not run behind an open confirmation, and the dialog's bounded host.
 */
class AskQueueTest {
    private fun link(uri: String) = DocumentScripts.Ask.Link(uri, "example.com", emptyList())
    private fun reset() = DocumentScripts.Ask.Reset(listOf("name"), false)

    /** Two links and a reset asked in one event show one after the other; answering each shows the next, none is dropped. */
    @Test
    fun requestsShowOneAfterTheOtherInTheOrderTheyWereAsked() {
        val q = AskQueue()
        val first = link("https://a.example/")
        val second = reset()
        val third = link("https://b.example/")
        q.add(first)
        q.add(second)
        q.add(third)
        assertSame(first, q.ask)
        assertTrue(q.answer(first))
        assertSame(second, q.ask)
        assertTrue(q.answer(second))
        assertSame(third, q.ask)
        assertTrue(q.answer(third))
        assertNull(q.ask)
    }

    /** A tap for a request that isn't the one showing does nothing: same words, another request, never acted on. */
    @Test
    fun anAnswerForARequestThatIsNotTheOneShowingDoesNothing() {
        val q = AskQueue()
        val shown = link("https://a.example/")
        q.add(shown)
        assertFalse(q.answer(link("https://a.example/")))
        assertSame(shown, q.ask)

        // Answered twice (a late tap after the next request showed): the second takes nothing with it.
        val next = reset()
        q.add(next)
        assertTrue(q.answer(shown))
        assertFalse(q.answer(shown))
        assertSame(next, q.ask)

        // Cleared (the scripts stopped): a tap that was already on its way opens nothing.
        q.clear()
        assertFalse(q.answer(next))
        assertNull(q.ask)
    }

    /** A timer that came due while a confirmation showed waits for it to go; with none showing it fires at once. */
    @Test
    fun aTimerThatCameDueWhileAConfirmationShowedWaitsForIt() {
        val q = AskQueue()
        assertFalse("nothing showing: it fires at once", q.hold(7))
        assertNull(q.takeHeld())

        q.add(link("https://a.example/"))
        assertTrue(q.hold(7))
        assertNull("held while it shows", q.takeHeld())
        assertTrue(q.answer(q.ask!!))
        assertEquals(7, q.takeHeld() ?: -1)
        assertNull("taken once", q.takeHeld())
    }

    /** Cleared requests and their held timer go; the next request after a stop shows at once, not behind them. */
    @Test
    fun clearingLeavesNothingAskedOrHeld() {
        val q = AskQueue()
        q.add(link("https://a.example/"))
        q.add(reset())
        q.hold(3)
        q.clear()
        assertNull(q.ask)
        assertNull(q.takeHeld())
        val now = reset()
        q.add(now)
        assertSame(now, q.ask)
    }

    /** A dialog's host is the punycode a resolver reads, and a hostile, megabyte-long name is cut to a line (120). */
    @Test
    fun aDialogHostIsPunycodeAndBounded() {
        assertEquals("xn--bcher-kva.example", DocumentScripts.host("https://b\u00fccher.example/a"))
        val hostile = "https://" + "a".repeat(400) + ".example/"
        val h = DocumentScripts.host(hostile)
        assertTrue("at most 120 characters: ${h.length}", h.length <= 120)
        assertTrue("cut with an ellipsis", h.endsWith("\u2026"))
    }
}
