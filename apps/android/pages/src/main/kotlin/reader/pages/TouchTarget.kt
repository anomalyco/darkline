package reader.pages

import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min

/**
 * What a finger's tap at ([x], [y]) takes among [items], [box] writing each one's x0, y0, x1, y1
 * (false for one that takes no taps), all in one space: view pixels, or page points with [side]
 * in them too.
 *
 * Each takes taps over at least [side] by [side] around its middle (48 dp, DESIGN.md), however
 * small it's drawn: a form's 10 pt radio button is about 7 dp at a phone's width. One the tap is
 * inside takes it outright, the earliest first (pass the topmost first); else, of those whose
 * grown box holds it, the one whose drawn box is nearest (then whose middle), so two radio
 * buttons a few points apart each keep their own side of the gap between them.
 */
internal fun <T> touchTarget(items: List<T>, x: Float, y: Float, side: Float, box: (T, FloatArray) -> Boolean): T? {
    val r = FloatArray(4)
    var best: T? = null
    var bestGap = Float.MAX_VALUE
    var bestMid = Float.MAX_VALUE
    for (item in items) {
        if (!box(item, r)) continue
        val x0 = min(r[0], r[2])
        val x1 = max(r[0], r[2])
        val y0 = min(r[1], r[3])
        val y1 = max(r[1], r[3])
        if (x in x0..x1 && y in y0..y1) return item
        val gx = max(0f, (side - (x1 - x0)) / 2)
        val gy = max(0f, (side - (y1 - y0)) / 2)
        if (x < x0 - gx || x > x1 + gx || y < y0 - gy || y > y1 + gy) continue
        val gap = hypot(max(0f, max(x0 - x, x - x1)), max(0f, max(y0 - y, y - y1)))
        val mid = hypot(x - (x0 + x1) / 2, y - (y0 + y1) / 2)
        if (gap < bestGap || gap == bestGap && mid < bestMid) {
            best = item
            bestGap = gap
            bestMid = mid
        }
    }
    return best
}