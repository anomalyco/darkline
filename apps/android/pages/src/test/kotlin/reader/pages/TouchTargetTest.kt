package reader.pages

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * Radio buttons too small for a finger were hard to hit on Android: a tap had to land inside the
 * widget's own 12 pt box, about 8 dp at a phone's width. Each now takes 48 dp around it, the
 * nearest keeping a tap between two.
 */
class TouchTargetTest {
    private class Box(val name: String, vararg val r: Float)

    // A form's three radio buttons, 12 pt boxes 6 pt apart, and a text field beside the first.
    private val radios = listOf(Box("a", 50f, 100f, 62f, 112f), Box("b", 50f, 118f, 62f, 130f), Box("c", 50f, 136f, 62f, 148f))
    private val field = Box("field", 64f, 100f, 300f, 112f)

    /** 48 dp in page points at [pxPerPt] (a 2.625 density phone: 1.77 px a point fits a Letter page to its width). */
    private fun side(pxPerPt: Float) = 48 * 2.625f / pxPerPt

    private fun tap(items: List<Box>, x: Float, y: Float, pxPerPt: Float = 1.77f) =
        touchTarget(items, x, y, side(pxPerPt)) { b, r -> b.r.copyInto(r); true }?.name

    @Test
    fun aTapJustOffASmallRadioButtonTakesIt() {
        assertEquals("a", tap(radios, 56f, 85f))
        assertEquals("a", tap(radios, 40f, 106f))
        assertEquals("c", tap(radios, 70f, 160f))
        assertNull(tap(radios, 56f, 60f))
    }

    @Test
    fun aTapInsideOneTakesItOverANearerMiddle() {
        assertEquals("field", tap(radios + field, 65f, 106f))
        assertEquals("a", tap(radios + field, 63f, 106f))
    }

    @Test
    fun theNearestOfTwoNeighboursTakesTheGapBetweenThem() {
        assertEquals("a", tap(radios, 56f, 114f))
        assertEquals("b", tap(radios, 56f, 116.5f))
        assertEquals("b", tap(radios, 56f, 133f))
        assertEquals("c", tap(radios, 56f, 134.5f))
    }

    @Test
    fun theTargetStays48DpAtEveryZoom() {
        // Zoomed in 4×: 48 dp is about 18 pt, 3 pt past a 12 pt box.
        assertEquals("a", tap(radios, 64f, 106f, pxPerPt = 7.07f))
        assertNull(tap(radios, 66f, 106f, pxPerPt = 7.07f))
        // Zoomed out: 48 dp is far wider than the form, and the nearest still takes it.
        assertEquals("c", tap(radios, 56f, 200f, pxPerPt = 0.5f))
        assertEquals("a", tap(radios, 56f, 60f, pxPerPt = 0.5f))
    }

    @Test
    fun oneThatTakesNoTapsIsPassedOver() {
        val hit = touchTarget(radios, 56f, 106f, side(1.77f)) { b, r -> b.r.copyInto(r); b.name != "a" }
        assertEquals("b", hit?.name)
    }
}