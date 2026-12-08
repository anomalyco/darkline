package reader.pages

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.graphics.Matrix
import android.graphics.RectF
import android.graphics.SurfaceTexture
import android.view.Gravity
import android.view.MotionEvent
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.widget.FrameLayout
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * The video playing over a page: a TextureView laid out once at the clip's own size (at most
 * [MAX_SIDE] a side, so a zoomed page samples the video's pixels, never an upscaled small layer)
 * and put onto the clip's box on every frame the pages draw ([PageView.PageAnchor]) through its
 * RenderNode's translation and scale alone: no layout, no recomposition, nothing allocated. It's
 * the page view's sibling after it in one FrameLayout, so the parent draws it just after the page
 * view wrote where the box is, and both land on the same frame. A box scrolled off is clipped by
 * the parent: the view stays visible while it plays (a hidden TextureView stops taking frames and
 * stalls the decoder) and goes only once the clip closes.
 *
 * It takes no input (touches fall through to the pages under it) and TalkBack skips it: the page's
 * badge is the clip's node. Full screen is the same view put onto the window's box ([fill]), never
 * moved to another parent, which would tear down its SurfaceTexture and flash black.
 */
class MediaOverlay(context: Context) : FrameLayout(context), PageView.PageAnchor {
    private val texture = TextureView(context)
    private var surface: Surface? = null
    private var baseW = 16
    private var baseH = 9
    private var turn = 0
    private val box = RectF()

    /** Whether it fills [fill]'s box (full screen) instead of following a page. */
    var full = false
        private set

    /** The surface the player draws into, as it comes (a Surface) and goes (null: before it's released). */
    var onSurface: ((Surface?) -> Unit)? = null

    /** Its surface while it has one. */
    val currentSurface: Surface? get() = surface

    init {
        isClickable = false
        isFocusable = false
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        // Scaled about its top-left corner: translation is then where that corner lands.
        pivotX = 0f
        pivotY = 0f
        visibility = GONE
        texture.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        texture.isClickable = false
        texture.isFocusable = false
        texture.surfaceTextureListener = object : TextureView.SurfaceTextureListener {
            override fun onSurfaceTextureAvailable(st: SurfaceTexture, w: Int, h: Int) {
                surface?.release()
                surface = Surface(st).also { onSurface?.invoke(it) }
            }

            override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, w: Int, h: Int) {}

            // The player lets the surface go first, then it's released (in that order whichever comes first).
            override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
                onSurface?.invoke(null)
                surface?.release()
                surface = null
                return true
            }

            override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}
        }
        addView(texture, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
    }

    /**
     * Shows a [w]×[h] clip (as it's seen, rotation applied), its picture turned [turn] degrees more
     * ([TextureView.setTransform]: only where the platform left the container's rotation to the
     * view). Laid out again only when its size changes: once a clip, or when the player first says it.
     */
    fun open(w: Int, h: Int, turn: Int) {
        val k = min(1f, MAX_SIDE.toFloat() / max(max(w, h), 1))
        val bw = max(1, (w * k).roundToInt())
        val bh = max(1, (h * k).roundToInt())
        if (bw != baseW || bh != baseH || layoutParams == null) {
            baseW = bw
            baseH = bh
            layoutParams = FrameLayout.LayoutParams(bw, bh, Gravity.TOP or Gravity.START)
            this.turn = -1
        }
        if (turn != this.turn) {
            this.turn = turn
            texture.setTransform(turned(turn, bw.toFloat(), bh.toFloat()))
        }
        if (visibility != VISIBLE) visibility = VISIBLE
        if (full) place(box)
    }

    /** The clip closed: it goes (never while one plays). */
    fun close() {
        full = false
        if (visibility != GONE) visibility = GONE
    }

    /** Full screen: onto the [w]×[h] box at the parent's top-left, letterboxed, until [unfill]. */
    fun fill(w: Int, h: Int) {
        full = true
        box.set(0f, 0f, w.toFloat(), h.toFloat())
        place(box)
    }

    /** Back onto the page: the next frame's anchor puts it there. */
    fun unfill() {
        full = false
    }

    override fun onPageRect(page: Int, rect: RectF, visible: Boolean) {
        if (!full) place(rect)
    }

    /** Letterboxed inside [r]: two floats of scale and two of translation, on the RenderNode. */
    private fun place(r: RectF) {
        val s = min(r.width() / baseW, r.height() / baseH)
        scaleX = s
        scaleY = s
        translationX = r.left + (r.width() - baseW * s) / 2f
        translationY = r.top + (r.height() - baseH * s) / 2f
    }

    private companion object {
        /** The layer's longest side: a 4K clip is sampled down once, not drawn at full size. */
        const val MAX_SIDE = 2048

        /** The picture turned [deg] degrees inside a [w]×[h] view, filling it (90 and 270 swap its sides). */
        fun turned(deg: Int, w: Float, h: Float): Matrix = Matrix().apply {
            if (deg % 360 == 0) return@apply
            setRotate(deg.toFloat(), w / 2, h / 2)
            if (deg % 180 != 0) postScale(w / h, h / w, w / 2, h / 2)
        }
    }
}

/**
 * Black over the pages behind a video on the whole window, between the page view and the overlay.
 * The pages stay laid out under it (hiding them would lay them out again and move the reading
 * position) and it keeps every touch from them.
 */
class MediaBackdrop(context: Context) : View(context) {
    init {
        setBackgroundColor(Color.BLACK)
        visibility = GONE
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    // Touches are taken only to keep them from the pages under it: there's nothing to click.
    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean = true
}
