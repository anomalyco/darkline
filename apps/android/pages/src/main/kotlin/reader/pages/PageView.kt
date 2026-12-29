package reader.pages

import android.annotation.SuppressLint
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.widget.EditText
import android.view.inputmethod.InputMethodManager
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.BaseInputConnection
import android.view.animation.DecelerateInterpolator
import android.view.ViewGroup
import android.view.Gravity
import android.text.InputType
import android.text.InputFilter
import android.text.Editable
import android.text.StaticLayout
import android.text.TextPaint
import android.text.TextWatcher
import android.graphics.Typeface
import android.animation.ValueAnimator
import android.animation.AnimatorListenerAdapter
import android.animation.Animator
import android.graphics.Bitmap
import android.graphics.BlendMode
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.drawable.Drawable
import android.util.SparseArray
import android.util.TypedValue
import android.os.Bundle
import android.view.ActionMode
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyEvent
import android.view.ViewConfiguration
import android.view.accessibility.AccessibilityManager
import android.view.accessibility.AccessibilityNodeInfo
import androidx.core.graphics.createBitmap
import androidx.core.util.forEach
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.accessibility.AccessibilityNodeInfoCompat
import androidx.customview.widget.ExploreByTouchHelper
import android.view.GestureDetector
import android.view.Menu
import android.view.MenuItem
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.View
import android.widget.Magnifier
import android.widget.OverScroller
import kotlin.math.abs
import kotlin.math.atan2
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.hypot
import kotlin.math.ln
import kotlin.math.max
import kotlin.math.min
import kotlin.math.pow
import kotlin.math.roundToInt
import reader.engine.Annot
import reader.engine.Document
import reader.engine.Edit
import reader.engine.TextBoxSet
import reader.engine.Field
import reader.engine.Link
import reader.engine.NamedAction
import reader.engine.SubmitTarget
import reader.engine.GoToRTarget
import reader.engine.Paragraph
import reader.engine.ParagraphPreview
import reader.engine.TextBlock
import java.nio.ByteBuffer
import reader.engine.PageMedia
import reader.engine.PageNote
import reader.engine.PageTheme
import reader.engine.TextSelection
import reader.engine.SearchHit
import reader.ffi.Native

/**
 * The pages, in a column. Their boxes come from their sizes before any pixels (nothing moves as
 * pixels land); each page draws its paper, then its preview, then the last complete tile level,
 * then the current one, so a pinch or a fling never shows a blank tile or a flash: what's there is
 * scaled until sharper tiles replace it. Direct input lands 1:1 on the next frame; nothing animates
 * but a fling's own deceleration.
 *
 * Geometry: page sizes are in points; at zoom 1 a row (one page, or a spread of two) of the widest
 * pages fits the width less [margin] each side ([fit] pixels per point); scroll offsets are in
 * content pixels at the current scale.
 */
class PageView(context: Context) : View(context) {
    interface Listener {
        fun onPage(page: Int) {}
        fun onTap() {}
        fun onUri(uri: String) {}
        /** The first time every page on screen is sharp (the reader's "fully drawn"). */
        fun onSharp() {}
        /** The view came to rest on [page] (a screen reader says it then, not every page a fling passes). */
        fun onSettled(page: Int) {}
        /** Share or Search on a selection: its text. */
        fun onShareText(text: String) {}
        fun onSearchText(text: String) {}
        /** A pen stroke lifted: x, y, pressure per point, page space. */
        fun onInk(page: Int, points: FloatArray) {}
        /** A rectangle, an arrow (tail to head) or a text box's area dragged out, or a note's spot (x0, y0). */
        fun onShape(page: Int, tool: Int, x0: Float, y0: Float, x1: Float, y1: Float) {}
        /** A tap on a page, on no link: the annotation there, if any, is the app's to find; [miss] when there's none. */
        fun onPageTap(page: Int, x: Float, y: Float, miss: () -> Unit) = miss()
        /** The selected annotation moved or resized to [rect] (page space). */
        fun onAnnotMoved(annot: Annot, rect: FloatArray) {}
        /** The selected stamp's round handle turned it [degrees] clockwise (a multiple of 15). */
        fun onAnnotTurned(annot: Annot, degrees: Float) {}
        /** A screen reader's action on the selected stamp: one of [STAMP_ACTIONS]' ids. */
        fun onStampAction(annot: Annot, action: Int) {}
        /** Highlight, Underline or Strike through chosen on the selection (Edit.HIGHLIGHT...). */
        fun onMark(kind: Int) {}
        /** Add note on the selection: one highlight carrying the note. */
        fun onAddNote() {}

        /** A long press at a point (page space) of [page] with no text under it. */
        fun onPressNoText(page: Int, x: Float, y: Float) {}

        /** Edit text from the selection's menu: the point (page space) of [page] where the selection starts, its line to change. */
        fun onEditText(page: Int, x: Float, y: Float) {}

        /** The keyboard's Done while a paragraph is typed in. */
        fun onParagraphDone() {}
        /** [page] shows: its form fields, please ([setFields]). */
        fun onFieldsWanted(page: Int) {}
        /** A tap on a fillable field. */
        fun onFieldTap(field: Field) {}
        /** The keyboard's Next on the field typed in ([step] 1), or its Done. */
        fun onFieldStep(step: Int) {}
        fun onFieldDone() {}
        /** Typing in [field] turned [before] into [now] (not while something's being composed): its keystroke script's turn. */
        fun onFieldTyped(field: Field, before: String, now: String) {}
        /** A note's marker tapped (or clicked with TalkBack): its note, and the marker's place in the view, for the bubble. */
        fun onNoteMarker(note: PageNote, anchor: RectF) {}
        /** A sticky note's marker dragged by [dx], [dy] page points and let go. */
        fun onNoteMoved(note: PageNote, dx: Float, dy: Float) {}
        /** The selected annotation tapped (let go where it was pressed) at page point [x], [y]: a text box is typed in again. */
        fun onAnnotTap(annot: Annot, x: Float, y: Float) {}
        /** A clip's badge tapped (or TalkBack's button for it): the app plays it, or says why it can't; a 3D model's opens it. */
        fun onMediaTap(page: Int, media: PageMedia) {}
        /** A GoTo3DView link tapped ([Link.GOTO_3D]), its page already turned to: the app opens the model at the view it names. */
        fun onGoTo3D(link: Link) {}
        /** A layers link tapped ([Link.SET_OCG_STATE]): the app switches the layers its [action] (JSON) names; the view turns to its page only when the action goes on to one. */
        fun onSetOcgState(action: String) {}
        /** A link to a page tapped: where the view was ([page], points down it) before it turns there, for the reader's Back. */
        fun onLinkJump(page: Int, offset: Float) {}
        /** A viewer command link tapped ([Link.NAMED]): the app turns the page, goes back or forward, or prints. */
        fun onNamed(action: NamedAction) {}
        /** A link to another file tapped ([Link.GOTOR]): the app says it can't be opened, or asks for the file first. */
        fun onRemote(target: GoToRTarget) {}
        /** A submit action tapped ([Link.SUBMIT_FORM], a link or a push button): the app refuses it in the pill. */
        fun onLinkSubmit(target: SubmitTarget) {}
        /** A launch action tapped ([Link.LAUNCH], a link or a push button): the app refuses it in the pill. */
        fun onLinkLaunch(target: String) {}
        /**
         * A text box typed in place was kept: [id] 0 a new one; its [text] set in [rect] (its
         * top-left and the width it wraps at; one that [grows] is as wide as its text), [size]
         * points, in [color] (ARGB). Its rectangle is the box that holds the text so set.
         */
        fun onTextBoxKept(page: Int, id: Long, rect: FloatArray, grows: Boolean, text: String, size: Float, color: Int) {}
        /** Text box [id] typed in place was left empty, or deleted from its strip: it goes. */
        fun onTextBoxEmptied(page: Int, id: Long) {}
        /** A text box is typed in ([typing]) or not, and whether text in it is [selected] (its strip shows then). */
        fun onTextBoxState(typing: Boolean, selected: Boolean) {}
        /**
         * The text box typed in can't be set as typed ([refused]: a letter no font has), checked as it's typed: it isn't kept
         * and stays open, as typed, until it's fixed or closed ([closeTextBox]); false again once it can be.
         */
        fun onTextBoxRefused(refused: Boolean) {}
    }

    var listener: Listener? = null

    /** How much black dims the pages (0: none), for reading in the dark; their colours stay as they are. */
    var dim = 0f
        set(v) {
            if (field == v) return
            field = v
            dimPaint.color = Color.argb((v * 255).roundToInt(), 0, 0, 0)
            invalidate()
        }
    private val dimPaint = Paint()

    /** "Page 3 of 15" in the app's language: TalkBack's name for a page, and the view's state. */
    var pageLabel: (page: Int, count: Int) -> String = { p, n -> "${p + 1} / $n" }
    private var pages: Pages? = null
    private var sizes = emptyList<reader.engine.PageSize>()

    private val density = resources.displayMetrics.density
    private val margin = 8 * density
    private val gap = 8 * density
    private var tops = FloatArray(0) // each page's top in points
    private var lefts = FloatArray(0) // each page's left in points, from the middle of its row
    private var rowTops = FloatArray(0) // the top and bottom of each page's row, in points
    private var rowBottoms = FloatArray(0)
    private var rowWidth = 1f
    private var rowFirst = IntArray(0) // the first and last page of each page's row
    private var rowLast = IntArray(0)

    /** Pages per row: 1, a column; 2, a spread (landscape with room for two readable pages). */
    var perRow = 1
        private set
    private var total = 0f
    private var widest = 1f
    private var fit = 1f
    private var zoom = 1f
    private val scale get() = fit * zoom
    private var sx = 0f
    private var sy = 0f

    /** Space the chrome covers (status bar and toolbar above, navigation bar below), in pixels. */
    var padTop = 0
        set(v) {
            if (field == v) return
            field = v
            if (fitPage) refit() else clamp()
            invalidate()
        }
    var padBottom = 0
        set(v) {
            if (field == v) return
            field = v
            if (fitPage) refit() else clamp()
            invalidate()
        }

    /** Whole pages fit the space between the bars (true), or the pages fill the width (false). */
    var fitPage = false
        set(v) {
            if (field == v) return
            field = v
            zoom = 1f
            refit()
        }

    /** Non-destructive clockwise view rotation: 0, 90, 180 or 270 degrees. */
    var viewRotation = 0
        set(value) {
            val n = ((value % 360) + 360) % 360
            val r = n - n % 90
            if (field == r) return
            val cx = width / 2f
            val cy = (padTop + height - padBottom) / 2f
            val anchor: Triple<Int, Float, Float>? = if (sizes.isNotEmpty() && width > 0 && height > 0) {
                val hit = pageAt(cx, cy)
                if (hit != null) hit else {
                    val near = pageNear(cx, cy)
                    if (near != null) Triple(near.first, near.second.coerceIn(0f, sizes[near.first].width), near.third.coerceIn(0f, sizes[near.first].height)) else null
                }
            } else null
            field = r
            if (sizes.isEmpty() || width == 0 || height == 0) return
            relayout()
            if (anchor != null) {
                sx += viewX(anchor.first, anchor.second, anchor.third) - cx
                sy += viewY(anchor.first, anchor.second, anchor.third) - cy
                clamp()
            }
            targetQ = levelQ()
            fallbackQ = targetQ
            changed()
            invalidate()
            if (a11yOn()) a11y.invalidateRoot()
        }

    /** A page's displayed width in points (its stored size swapped for a quarter turn). */
    private fun dispWidth(i: Int) = if (viewRotation == 90 || viewRotation == 270) sizes[i].height else sizes[i].width

    /** A page's displayed height in points (its stored size swapped for a quarter turn). */
    private fun dispHeight(i: Int) = if (viewRotation == 90 || viewRotation == 270) sizes[i].width else sizes[i].height

    /** The view X of page point ([px], [py]) (page space, in points). */
    private fun viewX(i: Int, px: Float, py: Float): Float {
        val u = when (viewRotation) {
            90 -> sizes[i].height - py
            180 -> sizes[i].width - px
            270 -> py
            else -> px
        }
        return pageLeft(i) + u * scale
    }

    /** The view Y of page point ([px], [py]) (page space, in points). */
    private fun viewY(i: Int, px: Float, py: Float): Float {
        val v = when (viewRotation) {
            90 -> px
            180 -> sizes[i].height - py
            270 -> sizes[i].width - px
            else -> py
        }
        return pageTop(i) + v * scale
    }

    /** The page-space X of view point ([x], [y]). */
    private fun rawX(i: Int, x: Float, y: Float): Float {
        val u = (x - pageLeft(i)) / scale
        val v = (y - pageTop(i)) / scale
        return when (viewRotation) {
            90 -> v
            180 -> sizes[i].width - u
            270 -> sizes[i].width - v
            else -> u
        }
    }

    /** The page-space Y of view point ([x], [y]). */
    private fun rawY(i: Int, x: Float, y: Float): Float {
        val u = (x - pageLeft(i)) / scale
        val v = (y - pageTop(i)) / scale
        return when (viewRotation) {
            90 -> sizes[i].height - u
            180 -> sizes[i].height - v
            270 -> u
            else -> v
        }
    }

    /** [page]'s page-space rect [r] (left, top, right, bottom) in the view, into [out]. */
    private fun viewRectOf(page: Int, r: FloatArray, out: RectF): RectF {
        val ax = viewX(page, r[0], r[1])
        val ay = viewY(page, r[0], r[1])
        val bx = viewX(page, r[2], r[3])
        val by = viewY(page, r[2], r[3])
        out.set(min(ax, bx), min(ay, by), max(ax, bx), max(ay, by))
        return out
    }

    /** [page]'s page-space rect ([x0], [y0], [x1], [y1]) in the view, into [out]. */
    private fun viewRectOf(page: Int, x0: Float, y0: Float, x1: Float, y1: Float, out: RectF): RectF {
        val ax = viewX(page, x0, y0)
        val ay = viewY(page, x0, y0)
        val bx = viewX(page, x1, y1)
        val by = viewY(page, x1, y1)
        out.set(min(ax, bx), min(ay, by), max(ax, bx), max(ay, by))
        return out
    }

    /** [page]'s page-space rect [r] in display page-local points, into [out]. */
    private fun dispLocal(page: Int, r: FloatArray, out: RectF): RectF = dispLocal(page, r[0], r[1], r[2], r[3], out)

    /** [page]'s page-space rect ([x0], [y0], [x1], [y1]) in display page-local points, into [out]. */
    private fun dispLocal(page: Int, x0: Float, y0: Float, x1: Float, y1: Float, out: RectF): RectF {
        val w = sizes[page].width
        val h = sizes[page].height
        val ax = when (viewRotation) {
            90 -> h - y0
            180 -> w - x0
            270 -> y0
            else -> x0
        }
        val ay = when (viewRotation) {
            90 -> x0
            180 -> h - y0
            270 -> w - x0
            else -> y0
        }
        val bx = when (viewRotation) {
            90 -> h - y1
            180 -> w - x1
            270 -> y1
            else -> x1
        }
        val by = when (viewRotation) {
            90 -> x1
            180 -> h - y1
            270 -> w - x1
            else -> y1
        }
        out.set(min(ax, bx), min(ay, by), max(ax, bx), max(ay, by))
        return out
    }

    /** A view-space drag offset ([dx], [dy]) in page-space points. */
    private fun viewDeltaToPage(dx: Float, dy: Float, out: FloatArray) {
        val k = 1f / scale
        when (viewRotation) {
            90 -> { out[0] = dy * k; out[1] = -dx * k }
            180 -> { out[0] = -dx * k; out[1] = -dy * k }
            270 -> { out[0] = -dy * k; out[1] = dx * k }
            else -> { out[0] = dx * k; out[1] = dy * k }
        }
    }

    /** Lays the pages out again at the same reading position (a new fit). */
    private fun refit() {
        if (sizes.isEmpty() || width == 0) return
        val keep = position()
        relayout()
        goTo(keep.first, keep.second)
    }

    /** The tile level shown when complete, and the one being completed. */
    private var targetQ = 0
    private var fallbackQ = 0
    private var pinching = false
    private var sharpOnce = false
    private var page = -1
    private var pending: Pair<Int, Float>? = null

    private val paper = Paint().apply { color = Color.WHITE }
    private val edge = Paint().apply { style = Paint.Style.STROKE; strokeWidth = 1f }
    private val filtered = Paint(Paint.FILTER_BITMAP_FLAG)
    private val nearest = Paint()
    private var surround = Color.TRANSPARENT
    private val surroundPaint = Paint()
    // Multiply preserves dark glyphs on white paper (the current match's ember drawn over its
    // glyphs was 1.8:1 with them); screen preserves light glyphs on dark paper.
    private val hitPaint = Paint().apply { blendMode = BlendMode.MULTIPLY }
    private val currentHitPaint = Paint().apply { blendMode = BlendMode.MULTIPLY }
    private val selectionPaint = Paint().apply { blendMode = BlendMode.MULTIPLY }
    private val r = Rect()
    private val rf = RectF()

    private val scroller = OverScroller(context)
    private val onLanded: () -> Unit = { invalidate() }

    fun setColors(surround: Int, border: Int, hit: Int, currentHit: Int, selection: Int) {
        // Set from Compose's update on every recomposition: only a change redraws.
        if (surround == this.surround && border == edge.color && hit == hitPaint.color && currentHit == currentHitPaint.color && selection == selectionPaint.color) return
        this.surround = surround
        surroundPaint.color = surround
        edge.color = border
        hitPaint.color = hit
        currentHitPaint.color = currentHit
        selectionPaint.color = selection
        invalidate()
    }

    /** The document's exact page sizes replaced its quick ones: the same spot, laid out again. */
    private val onSizes: () -> Unit = {
        val keep = position()
        sizes = pages?.doc?.pageSizes ?: emptyList()
        indexHits()
        relayout()
        goTo(keep.first, keep.second)
    }

    fun setPages(p: Pages?) {
        pages?.removeListener(onLanded)
        pages?.removeSizeListener(onSizes)
        pages = p
        p?.addListener(onLanded)
        p?.addSizeListener(onSizes)
        sizes = p?.doc?.pageSizes ?: emptyList()
        sharpOnce = false
        clearSelection()
        previewKeys.clear()
        hits = emptyList()
        indexHits()
        relayout()
        invalidate()
    }

    override fun onDetachedFromWindow() {
        super.onDetachedFromWindow()
        pages?.removeListener(onLanded)
        pages?.removeSizeListener(onSizes)
        mode?.finish()
        magnifier?.dismiss()
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        pages?.let {
            it.removeListener(onLanded)
            it.addListener(onLanded)
            it.removeSizeListener(onSizes)
            it.addSizeListener(onSizes)
        }
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        val keep = if (oldw > 0) position() else null
        relayout()
        keep?.let { goTo(it.first, it.second) }
    }

    private fun relayout() {
        if (sizes.isEmpty() || width == 0 || height == 0) return
        widest = sizes.indices.maxOf { dispWidth(it) }
        // Two pages side by side when the view is landscape and each still gets a readable size at
        // the width (no smaller than 3/4 of a dp a point: 10 pt text at about 7.5 dp); else a column.
        val spreadFit = (width - 2 * margin - gap) / (2 * widest)
        perRow = if (width > height && sizes.size > 1 && spreadFit >= READABLE * density) 2 else 1
        fit = (width - 2 * margin - (perRow - 1) * gap) / (perRow * widest)
        // Fit page: the tallest page fits between the bars too (the width's fit if that's smaller).
        if (fitPage) fit = min(fit, (height - padTop - padBottom - 2 * margin) / max(1f, sizes.indices.maxOf { dispHeight(it) }))
        val gapPts = gap / fit
        rowWidth = perRow * widest + (perRow - 1) * gapPts
        // The desktop's rows (apps/desktop/src/layout.rs, Layout::arranged): each page centred in
        // its row's height, a spread's two meeting at the spine; lefts from the middle of the row.
        tops = FloatArray(sizes.size)
        lefts = FloatArray(sizes.size)
        rowTops = FloatArray(sizes.size)
        rowBottoms = FloatArray(sizes.size)
        rowFirst = IntArray(sizes.size)
        rowLast = IntArray(sizes.size)
        // As the file asks (its hints): a spread's cover alone in the second cell, then 2-3, 4-5...;
        // right to left, the cells reversed.
        val hints = pages?.hints ?: 0
        val cover = perRow == 2 && hints and Document.HINT_COVER_ALONE != 0
        val r2l = hints and Document.HINT_RIGHT_TO_LEFT != 0
        var y = 0f
        var start = 0
        while (start < sizes.size) {
            val first = cover && start == 0
            val end = if (first) 1 else min(start + perRow, sizes.size)
            var rowH = 0f
            for (i in start until end) rowH = max(rowH, dispHeight(i))
            for (i in start until end) {
                val w = dispWidth(i)
                val slot = i - start + if (first) 1 else 0
                val col = if (r2l && perRow == 2) 1 - slot else slot
                lefts[i] = when {
                    perRow == 1 -> -w / 2
                    col == 0 -> -gapPts / 2 - w
                    else -> gapPts / 2
                }
                tops[i] = y + (rowH - dispHeight(i)) / 2
                rowTops[i] = y
                rowBottoms[i] = y + rowH
                rowFirst[i] = start
                rowLast[i] = end - 1
            }
            y += rowH + gapPts
            start = end
        }
        total = y - gapPts
        targetQ = levelQ()
        fallbackQ = targetQ
        pending?.let { (p, o) -> pending = null; goTo(p, o) }
        clamp()
    }

    // ---- Geometry ----

    private fun contentWidth() = max(width.toFloat(), (rowWidth + 2 * margin / fit) * scale)

    private fun contentHeight() = padTop + total * scale + padBottom

    private fun pageLeft(i: Int) = contentWidth() / 2 + lefts[i] * scale - sx

    private fun pageTop(i: Int) = padTop + tops[i] * scale - sy

    /** The tile scale for this zoom: steps of √2 above it, so tiles are never softer than the screen. */
    private fun levelQ(): Int {
        val level = ceil(2 * ln(zoom.toDouble()) / ln(2.0) - 0.01).toInt().coerceIn(0, 6)
        return (fit * 2.0.pow(level / 2.0) * 1000).roundToInt()
    }

    private fun clamp() {
        sx = sx.coerceIn(0f, max(0f, contentWidth() - width))
        sy = sy.coerceIn(0f, max(0f, contentHeight() - height))
    }

    /** The page at a view point, and the point in its points, or null between pages. */
    private fun pageAt(x: Float, y: Float): Triple<Int, Float, Float>? {
        for (i in visible()) {
            val u = (x - pageLeft(i)) / scale
            val v = (y - pageTop(i)) / scale
            if (u >= 0 && v >= 0 && u <= dispWidth(i) && v <= dispHeight(i)) return Triple(i, rawX(i, x, y), rawY(i, x, y))
        }
        return null
    }

    /** The first page whose row ends after [y] points (rows never go back up, so a binary search finds it). */
    private fun firstBelow(y: Float): Int {
        var lo = 0
        var hi = sizes.size
        while (lo < hi) {
            val mid = (lo + hi) / 2
            if (rowBottoms[mid] <= y) lo = mid + 1 else hi = mid
        }
        return lo
    }

    /** The first page of the row at [y] points, the nearer row in a gap. */
    private fun rowAt(y: Float): Int {
        val i = firstInRow(firstBelow(y).coerceAtMost(sizes.size - 1))
        val prev = i - 1
        if (prev >= 0 && y < rowTops[i] && rowTops[i] - y > y - rowBottoms[prev]) return firstInRow(prev)
        return i
    }

    private fun firstInRow(i: Int) = rowFirst[i]

    // The pages on screen this frame (visFirst > visLast: none), kept in fields: a range a frame allocates.
    private var visFirst = 0
    private var visLast = -1

    private fun updateVisible() {
        visLast = -1
        if (sizes.isEmpty()) return
        visFirst = firstBelow((sy - padTop) / scale)
        visLast = visFirst - 1
        val bottomPts = (sy + height - padTop) / scale
        while (visLast + 1 < sizes.size && rowTops[visLast + 1] < bottomPts) visLast++
    }

    private fun visible(): IntRange {
        if (sizes.isEmpty()) return IntRange.EMPTY
        val first = firstBelow((sy - padTop) / scale)
        var last = first - 1
        val bottomPts = (sy + height - padTop) / scale
        while (last + 1 < sizes.size && rowTops[last + 1] < bottomPts) last++
        return first..last
    }

    /** Where the view is: the page at its top edge, and how far down that page, in points ([goTo] returns here). */
    fun position(): Pair<Int, Float> {
        if (sizes.isEmpty()) return 0 to 0f
        val y = sy / scale
        val i = rowAt(y)
        return i to y - tops[i]
    }

    /** The page being read: at most a third down the viewport, capped at half the top row's height so short landscape pages start on page 1. */
    fun currentPage(): Int {
        if (sizes.isEmpty()) return 0
        val topY = sy / scale
        val topRow = rowAt(topY)
        val rowH = max(0f, rowBottoms[topRow] - rowTops[topRow])
        val probe = topY + min(max(0f, (height - padTop - padBottom).toFloat()) / 3f / scale, rowH * 0.5f)
        return rowAt(probe)
    }

    /** The zoom over the fit (1 to 8) and how far across the pages are scrolled (pixels): with [position], a view to put back. */
    val zoomed get() = zoom
    val across get() = sx

    /** The pages on screen at the last frame. */
    val shownPages get() = visFirst..visLast

    /** [goTo] at [zoom] over the fit, [across] pixels to the side: a tab's view as it was left. */
    fun goTo(page: Int, offset: Float, zoom: Float, across: Float) {
        this.zoom = zoom.coerceIn(1f, 8f)
        targetQ = levelQ()
        fallbackQ = targetQ
        sx = across
        goTo(page, offset)
    }

    /** Scrolls so [page]'s page-space point ([px], [py]) shows under the chrome, aligned to its leading side. */
    private fun revealPagePoint(page: Int, px: Float, py: Float) {
        if (page !in sizes.indices) return
        if (width == 0 || height == 0 || sizes.isEmpty()) {
            pending = page to 0f
            return
        }
        scroller.forceFinished(true)
        val w = sizes[page].width
        val h = sizes[page].height
        fun du(x: Float, y: Float) = when (viewRotation) {
            90 -> h - y
            180 -> w - x
            270 -> y
            else -> x
        }
        fun dv(x: Float, y: Float) = when (viewRotation) {
            90 -> x
            180 -> h - y
            270 -> w - x
            else -> y
        }
        if (px == 0f) {
            // A left-edge point is a whole horizontal line: map both ends so a quarter turn does
            // not put the jump past the page's displayed edge.
            val u0 = du(0f, py)
            val u1 = du(w, py)
            val v0 = dv(0f, py)
            val v1 = dv(w, py)
            val minU = min(u0, u1)
            val maxU = max(u0, u1)
            val minV = min(v0, v1)
            val maxV = max(v0, v1)
            val u: Float
            val v: Float
            val toX: Float
            val toY: Float
            when (viewRotation) {
                90 -> {
                    u = maxU
                    v = minV
                    toX = width.toFloat()
                    toY = padTop + 24 * zoom
                }
                180 -> {
                    u = maxU
                    v = maxV
                    toX = width.toFloat()
                    toY = height - padBottom - 24 * zoom
                }
                270 -> {
                    u = minU
                    v = minV
                    toX = 0f
                    toY = padTop + 24 * zoom
                }
                else -> {
                    u = minU
                    v = minV
                    toX = 0f
                    toY = padTop + 24 * zoom
                }
            }
            sx = contentWidth() / 2 + (lefts[page] + u) * scale - toX
            sy = padTop + (tops[page] + v) * scale - toY
        } else {
            val u = du(px, py)
            val v = dv(px, py)
            sx = contentWidth() / 2 + (lefts[page] + u) * scale - width / 2f
            sy = padTop + (tops[page] + v) * scale - (padTop + 24 * zoom)
        }
        clamp()
        changed()
        invalidate()
    }

    /** Scrolls so [page]'s point [offset] (from its top, in points) is just under the chrome. */
    fun goTo(page: Int, offset: Float = 0f) {
        if (width == 0 || height == 0 || sizes.isEmpty()) {
            pending = page to offset
            return
        }
        scroller.forceFinished(true)
        sy = (tops[page.coerceIn(0, sizes.size - 1)] + offset) * scale
        clamp()
        changed()
    }

    private fun changed() {
        val p = currentPage()
        if (p != page) {
            page = p
            listener?.onPage(p)
            // TalkBack says the new page when the view's state changes (it reads stateDescription).
            if (a11yOn()) {
                ViewCompat.setStateDescription(this, pageLabel(p, sizes.size))
                a11y.invalidateRoot()
            }
            // Links load as pages come into view, for the tap that follows.
            pages?.let { ps -> for (i in visible()) ps.linksNow(i) }
        }
        mode?.invalidateContentRect()
        // A screen reader hears the page once the view comes to rest, not every page a fling passes.
        if (a11yOn()) {
            removeCallbacks(settled)
            postDelayed(settled, SETTLE_MS)
        }
        invalidate()
    }

    private val settled = Runnable {
        if (scroller.isFinished && !fingerDown) listener?.onSettled(currentPage()) else postDelayed(settledAgain, SETTLE_MS)
    }
    private val settledAgain = Runnable { changed() }

    /** The screen reader's names for the view's page actions, in the app's language. */
    var nextPageLabel = "Next page"
    var previousPageLabel = "Previous page"

    // ---- Keyboard and mouse ----

    /** Zooms by [factor] about the middle of the space under the chrome (Ctrl+= and Ctrl+−); lands at once. */
    fun zoomBy(factor: Float) = zoomTo(zoom * factor, width / 2f, (padTop + height - padBottom) / 2f)

    /** Back to the page width (Ctrl+0). */
    fun zoomReset() = zoomBy(1f / zoom)

    /** The reading keys: arrows a line, Page Up/Down and Space a screen (Shift+Space back), Home and End the ends. True when used. */
    fun key(code: Int, shift: Boolean): Boolean {
        val line = 48 * density
        val screen = (height - padTop - padBottom) * 0.9f
        when (code) {
            KeyEvent.KEYCODE_DPAD_DOWN -> scrollByPx(0f, line)
            KeyEvent.KEYCODE_DPAD_UP -> scrollByPx(0f, -line)
            KeyEvent.KEYCODE_DPAD_RIGHT -> scrollByPx(line, 0f)
            KeyEvent.KEYCODE_DPAD_LEFT -> scrollByPx(-line, 0f)
            KeyEvent.KEYCODE_PAGE_DOWN -> scrollByPx(0f, screen)
            KeyEvent.KEYCODE_PAGE_UP -> scrollByPx(0f, -screen)
            KeyEvent.KEYCODE_SPACE -> scrollByPx(0f, if (shift) -screen else screen)
            KeyEvent.KEYCODE_MOVE_HOME -> goTo(0)
            KeyEvent.KEYCODE_MOVE_END -> goTo(sizes.size - 1)
            else -> return false
        }
        scroller.forceFinished(true)
        return true
    }

    /** A mouse wheel or touchpad scrolls by the platform's step; with Ctrl it zooms at the pointer. */
    override fun onGenericMotionEvent(e: MotionEvent): Boolean {
        if (e.isFromSource(InputDevice.SOURCE_CLASS_POINTER) && e.actionMasked == MotionEvent.ACTION_SCROLL) {
            val v = e.getAxisValue(MotionEvent.AXIS_VSCROLL)
            val h = e.getAxisValue(MotionEvent.AXIS_HSCROLL)
            if (e.metaState and KeyEvent.META_CTRL_ON != 0) {
                zoomTo(zoom * 1.1f.pow(v), e.x, e.y)
            } else {
                val c = ViewConfiguration.get(context)
                scroller.forceFinished(true)
                scrollByPx(-h * c.scaledHorizontalScrollFactor, -v * c.scaledVerticalScrollFactor)
            }
            return true
        }
        return super.onGenericMotionEvent(e)
    }

    // ---- TalkBack ----

    private val accessibility = context.getSystemService(AccessibilityManager::class.java)

    private fun a11yOn() = accessibility.isEnabled

    /**
     * Each page on screen is a TalkBack node: its number, then its text as the core reads it (loaded
     * off the main thread, the node updated when it lands). The view itself scrolls a page at a time.
     */
    private val a11y = object : ExploreByTouchHelper(this) {
        // A page's id is its index; its notes' markers', NOTE_ID plus page and place (after the page);
        // its clips' badges, MEDIA_ID plus page and place in the page's media list.
        override fun getVirtualViewAt(x: Float, y: Float): Int {
            // The selected stamp, where a finger exploring the page touches it.
            val s = selectedAnnot
            if (s != null && s.turnable && selectedStampName != null && s.page in sizes.indices) {
                viewRectOf(s.page, s.rect, rf)
                if (x in rf.left..rf.right && y in rf.top..rf.bottom) return STAMP_ID
            }
            mediaAt(x, y)?.let { (page, m) -> pages?.mediaNow(page, onMedia)?.indexOf(m)?.takeIf { it in 0 until MEDIA_A_PAGE }?.let { return MEDIA_ID + page * MEDIA_A_PAGE + it } }
            noteAt(x, y)?.let { d -> drawnNotes[d.note.page]?.indexOf(d)?.let { return NOTE_ID + d.note.page * NOTES_A_PAGE + it } }
            return pageAt(x, y)?.first ?: INVALID_ID
        }

        override fun getVisibleVirtualViews(ids: MutableList<Int>) {
            if (selectedAnnot?.turnable == true && selectedStampName != null) ids += STAMP_ID
            for (i in visible()) {
                ids += i
                drawnNotes[i]?.indices?.forEach { if (it < NOTES_A_PAGE) ids += NOTE_ID + i * NOTES_A_PAGE + it }
                pages?.mediaNow(i, onMedia)?.forEachIndexed { n, m -> if (n < MEDIA_A_PAGE && badged(m)) ids += MEDIA_ID + i * MEDIA_A_PAGE + n }
            }
        }

        private fun mediaFor(id: Int): Pair<Int, PageMedia>? {
            val page = (id - MEDIA_ID) / MEDIA_A_PAGE
            if (page !in sizes.indices) return null
            return pages?.mediaNow(page, onMedia)?.getOrNull((id - MEDIA_ID) % MEDIA_A_PAGE)?.let { page to it }
        }

        private fun drawnFor(id: Int): Drawn? = if (id < NOTE_ID) null else drawnNotes[(id - NOTE_ID) / NOTES_A_PAGE]?.getOrNull((id - NOTE_ID) % NOTES_A_PAGE)

        @Suppress("DEPRECATION") // ExploreByTouchHelper still requires bounds in the parent.
        override fun onPopulateNodeForVirtualView(id: Int, node: AccessibilityNodeInfoCompat) {
            if (id >= MEDIA_ID) {
                // A clip's badge: a button named for its kind and title, a click plays it.
                val pm = mediaFor(id)
                node.contentDescription = pm?.let { mediaName(it.second) } ?: ""
                node.className = "android.widget.Button"
                node.isClickable = true
                node.addAction(AccessibilityNodeInfoCompat.AccessibilityActionCompat.ACTION_CLICK)
                if (pm != null) atLeastTarget(mediaBox(pm.first, pm.second, rf)).roundOut(r)
                if (pm == null || r.isEmpty) r.set(0, 0, 1, 1)
                node.setBoundsInParent(r)
                return
            }
            if (id == STAMP_ID) {
                val a = selectedAnnot
                node.contentDescription = selectedStampName ?: ""
                node.className = "android.view.View"
                STAMP_ACTIONS.forEachIndexed { i, act -> stampActionLabels.getOrNull(i)?.let { node.addAction(AccessibilityNodeInfoCompat.AccessibilityActionCompat(act, it)) } }
                if (a != null && a.page in sizes.indices) viewRectOf(a.page, a.rect, rf).roundOut(r)
                if (a == null || r.isEmpty) r.set(0, 0, 1, 1)
                node.setBoundsInParent(r)
                return
            }
            if (id >= NOTE_ID) {
                val d = drawnFor(id)
                node.contentDescription = d?.let { noteName(it.note) } ?: ""
                node.className = "android.widget.Button"
                node.isClickable = true
                node.addAction(AccessibilityNodeInfoCompat.AccessibilityActionCompat.ACTION_CLICK)
                d?.rect?.let { atLeastTarget(rf.apply { set(it) }).roundOut(r) }
                if (d == null || r.isEmpty) r.set(0, 0, 1, 1)
                node.setBoundsInParent(r)
                return
            }
            val label = pageLabel(id, sizes.size)
            val text = pages?.pageString(id) { _ -> invalidateVirtualView(id) }
            node.text = if (text.isNullOrBlank()) label else label + "\n" + text
            val left = pageLeft(id)
            val top = pageTop(id)
            r.set(max(0, left.toInt()), max(0, top.toInt()), min(width, (left + dispWidth(id) * scale).toInt()), min(height, (top + dispHeight(id) * scale).toInt()))
            if (r.isEmpty) r.set(0, 0, 1, 1)
            node.setBoundsInParent(r)
        }

        override fun onPerformActionForVirtualView(id: Int, action: Int, args: Bundle?): Boolean {
            if (id >= MEDIA_ID) {
                val (page, m) = mediaFor(id) ?: return false
                if (action != AccessibilityNodeInfoCompat.ACTION_CLICK) return false
                listener?.onMediaTap(page, m)
                return true
            }
            if (id == STAMP_ID) {
                val a = selectedAnnot ?: return false
                if (action !in STAMP_ACTIONS) return false
                listener?.onStampAction(a, action)
                return true
            }
            val d = drawnFor(id) ?: return false
            if (action != AccessibilityNodeInfoCompat.ACTION_CLICK) return false
            listener?.onNoteMarker(d.note, RectF(d.rect))
            return true
        }
    }

    init {
        ViewCompat.setAccessibilityDelegate(this, a11y)
        isFocusable = true
    }

    override fun dispatchHoverEvent(e: MotionEvent) = a11y.dispatchHoverEvent(e) || super.dispatchHoverEvent(e)

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        if (sizes.isNotEmpty()) AccessibilityNodeInfoCompat.wrap(info).stateDescription = pageLabel(max(0, page), sizes.size)
        info.isScrollable = true
        info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_FORWARD)
        info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_BACKWARD)
        // Named actions in the screen reader's menu, beside scrolling.
        info.addAction(AccessibilityNodeInfo.AccessibilityAction(R.id.action_next_page, nextPageLabel))
        info.addAction(AccessibilityNodeInfo.AccessibilityAction(R.id.action_previous_page, previousPageLabel))
    }

    override fun performAccessibilityAction(action: Int, args: Bundle?): Boolean = when (action) {
        AccessibilityNodeInfo.ACTION_SCROLL_FORWARD, R.id.action_next_page -> { goTo(min(sizes.size - 1, currentPage() + 1)); true }
        AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD, R.id.action_previous_page -> { goTo(max(0, currentPage() - 1)); true }
        else -> super.performAccessibilityAction(action, args)
    }

    private fun scrollByPx(dx: Float, dy: Float) {
        if (dy != 0f) scrollDir = if (dy > 0) 1 else -1
        sx += dx
        sy += dy
        clamp()
        changed()
    }

    private fun zoomTo(z: Float, fx: Float, fy: Float) {
        val nz = z.coerceIn(1f, 8f)
        if (nz == zoom) {
            // A pinch at a zoom limit still pans.
            clamp()
            changed()
            return
        }
        // Keep the document point under the focus where it is.
        val docX = (sx + fx - contentWidth() / 2) / scale
        val docY = (sy + fy - padTop) / scale
        zoom = nz
        sx = docX * scale + contentWidth() / 2 - fx
        sy = docY * scale + padTop - fy
        clamp()
        if (!pinching) targetQ = levelQ()
        changed()
    }

    // ---- Drawing ----

    private fun changePaper(p: Pages) {
        probe = TileKey(themeBits = p.pageTheme.bits)
        previewKeys.clear()
        paper.color = p.paperColor
        val blend = if (p.pageTheme.isDark) BlendMode.SCREEN else BlendMode.MULTIPLY
        hitPaint.blendMode = blend
        currentHitPaint.blendMode = blend
        selectionPaint.blendMode = blend
        // The page under an editor is a separate render, outside the tile cache.
        committed.clear()
        setParagraphs.clear()
        para?.let(::redrawParagraph)
        boxKept.clear()
        patch = null
        editing?.let {
            fieldEditor.setTextColor(p.editorInk(it.color))
            requestPatch(it)
        }
        prepareDrag()
        boxUnder = null
        box?.let {
            requestBoxPatch(it)
            setBox()
        }
    }

    override fun onDraw(canvas: Canvas) {
        val p = pages ?: return
        if (sizes.isEmpty()) return
        if (probe.themeBits != p.pageTheme.bits) changePaper(p)
        // A video over a page follows it on this frame (the parent draws it right after this view).
        if (anchor != null) placeAnchor()
        want.clear()
        staleShown.clear()
        var complete = true
        updateVisible()
        askFields()
        // The surround everywhere but the pages, which are opaque: non-overlapping rectangles
        // instead of clipOutRect (which forces a stencil/difference clip pass on Skia every frame).
        drawSurround(canvas)
        for (i in visFirst..visLast) {
            val left = pageLeft(i)
            val top = pageTop(i)
            // Only a page still missing some of the current level's tiles draws what goes under
            // them (paper, its preview, the last complete level); a sharp page is its tiles alone.
            savePage(canvas, i, left, top)
            if (!gather(p, i, targetQ, left, top, if (pinching) null else want, current)) {
                complete = false
                val page = rawPageRect(i)
                canvas.drawRect(page, paper)
                p.preview(previewKey(i))?.let { canvas.drawBitmap(it, null, page, filtered) }
                if (fallbackQ != targetQ) {
                    gather(p, i, fallbackQ, left, top, null, under)
                    drawFound(canvas, under)
                }
            }
            drawFound(canvas, current)
            canvas.restore()
            canvas.drawRect(pageRect(i), edge)
            savePage(canvas, i, left, top)
            drawOverlays(canvas, i, left, top)
            drawTextBoxes(canvas, i, left, top)
            drawParagraphs(canvas, i, left, top)
            canvas.restore()
            drawMedia(canvas, p, i, left, top)
            drawNotes(canvas, i, left, top)
        }
        drawMarks(canvas)
        // Over the pages and their highlights, under the handles: dimmed, not recoloured.
        if (dim > 0f && !p.pageTheme.isDark) canvas.drawRect(0f, 0f, width.toFloat(), height.toFloat(), dimPaint)
        drawAnnotFrame(canvas)
        drawHandles(canvas)
        drawFieldError(canvas)
        placeEditor()
        placeBoxEditor()
        if (complete && !pinching) {
            fallbackQ = targetQ
            if (!sharpOnce) {
                sharpOnce = true
                listener?.onSharp()
            }
        }
        if (!pinching) request(p)
        // A selection's highlight follows the pages into view.
        if (selRange != null && !selBusy && (visFirst != selFirst || visLast != selLast)) select {}
    }

    private val pageR = RectF()
    private val solidPaint = Paint()

    private fun pageRect(i: Int): RectF {
        val left = pageLeft(i)
        val top = pageTop(i)
        pageR.set(left, top, left + dispWidth(i) * scale, top + dispHeight(i) * scale)
        return pageR
    }

    /** The raw (unrotated) page rect in the view, for drawing under the page's rotation. */
    private fun rawPageRect(i: Int): RectF {
        val left = pageLeft(i)
        val top = pageTop(i)
        pageR.set(left, top, left + sizes[i].width * scale, top + sizes[i].height * scale)
        return pageR
    }

    /** Saves [canvas] and maps raw page drawing to this page's displayed orientation. */
    private fun savePage(canvas: Canvas, page: Int, left: Float, top: Float) {
        canvas.save()
        if (viewRotation == 0) return
        val s = scale
        val ox = when (viewRotation) {
            90 -> sizes[page].height * s
            180 -> sizes[page].width * s
            else -> 0f
        }
        val oy = when (viewRotation) {
            180 -> sizes[page].height * s
            270 -> sizes[page].width * s
            else -> 0f
        }
        canvas.translate(left + ox, top + oy)
        canvas.rotate(viewRotation.toFloat())
        canvas.translate(-left, -top)
    }

    /** Fills everything outside visible page rects with [surroundPaint] using axis-aligned strips. */
    private fun drawSurround(canvas: Canvas) {
        val w = width.toFloat()
        val h = height.toFloat()
        if (visFirst > visLast) {
            canvas.drawRect(0f, 0f, w, h, surroundPaint)
            return
        }
        var y = 0f
        var i = rowFirst[visFirst]
        while (i <= visLast) {
            val end = rowLast[i]
            val rt = max(0f, padTop + rowTops[i] * scale - sy)
            val rb = min(h, padTop + rowBottoms[i] * scale - sy)
            if (rt > y) canvas.drawRect(0f, y, w, rt, surroundPaint)
            if (rb > rt) {
                if (i == end) {
                    val l = pageLeft(i)
                    val r = l + dispWidth(i) * scale
                    if (l > 0f) canvas.drawRect(0f, rt, min(l, w), rb, surroundPaint)
                    if (r < w) canvas.drawRect(max(r, 0f), rt, w, rb, surroundPaint)
                } else {
                    val a = if (pageLeft(i) <= pageLeft(end)) i else end
                    val b = if (a == i) end else i
                    val al = pageLeft(a)
                    val ar = al + dispWidth(a) * scale
                    val at = pageTop(a)
                    val ab = at + dispHeight(a) * scale
                    val bl = pageLeft(b)
                    val br = bl + dispWidth(b) * scale
                    val bt = pageTop(b)
                    val bb = bt + dispHeight(b) * scale
                    if (al > 0f) canvas.drawRect(0f, rt, min(al, w), rb, surroundPaint)
                    if (bl > ar) canvas.drawRect(max(ar, 0f), rt, min(bl, w), rb, surroundPaint)
                    if (br < w) canvas.drawRect(max(br, 0f), rt, w, rb, surroundPaint)
                    if (at > rt) canvas.drawRect(max(al, 0f), rt, min(ar, w), min(at, rb), surroundPaint)
                    if (ab < rb) canvas.drawRect(max(al, 0f), max(ab, rt), min(ar, w), rb, surroundPaint)
                    if (bt > rt) canvas.drawRect(max(bl, 0f), rt, min(br, w), min(bt, rb), surroundPaint)
                    if (bb < rb) canvas.drawRect(max(bl, 0f), max(bb, rt), min(br, w), rb, surroundPaint)
                }
            }
            if (rb > y) y = rb
            i = end + 1
        }
        if (y < h) canvas.drawRect(0f, y, w, h, surroundPaint)
    }

    /** The tiles this frame missed and the previews around it, for the workers ([want] holds what onDraw found). */
    private val want = ArrayList<TileKey>()
    private var asked: List<TileKey> = ArrayList()

    private val byDistance = Comparator<TileKey> { a, b -> distance(a).compareTo(distance(b)) }
    private val previewKeys = SparseArray<TileKey>()

    private fun previewKey(i: Int): TileKey = previewKeys.get(i) ?: TileKey(i, 0, -1, -1, probe.themeBits).also { previewKeys.put(i, it) }

    private fun addPreviewIfNeeded(p: Pages, page: Int) {
        val k = previewKey(page)
        if (!p.has(k) || p.isStale(k)) want += k
    }

    private fun request(p: Pages) {
        // Visible tiles first, nearest the middle first; then a tile's height ahead in the
        // direction of travel (reading on finds them sharp, skipped while flinging fast so off-screen
        // tiles aren't rendered and immediately cancelled); then missing previews around the view.
        if (want.size > 1) want.sortWith(byDistance)
        if (scroller.isFinished || scroller.currVelocity <= 2500f) wantAt(p, sy + scrollDir * TILE.toFloat())
        for (i in visFirst..visLast) addPreviewIfNeeded(p, i)
        for (i in visLast + 1..min(sizes.size - 1, visLast + 3)) addPreviewIfNeeded(p, i)
        for (i in max(0, visFirst - 2) until visFirst) addPreviewIfNeeded(p, i)
        // Most frames want what the last one did: the workers' list changes only when this does.
        if (!same(want, asked)) {
            asked = ArrayList(want)
            p.want(asked)
        }
    }

    /** Adds the current level's tiles missing from the view as it would be scrolled to [at] (not already wanted). */
    private fun wantAt(p: Pages, at: Float) {
        val n = want.size
        var i = firstBelow((at - padTop) / scale)
        val bottom = (at + height - padTop) / scale
        while (i < sizes.size && rowTops[i] < bottom) {
            gather(p, i, targetQ, pageLeft(i), padTop + tops[i] * scale - at, ahead, under)
            i++
        }
        for (k in ahead.indices) if (!want.subList(0, n).contains(ahead[k])) want += ahead[k]
        ahead.clear()
    }

    private val ahead = ArrayList<TileKey>()

    /** The last scroll's direction: 1 down the document, -1 up. */
    private var scrollDir = 1

    private fun same(a: List<TileKey>, b: List<TileKey>): Boolean {
        if (a.size != b.size) return false
        for (i in a.indices) if (a[i] != b[i]) return false
        return true
    }

    private fun distance(k: TileKey): Float {
        val rs = k.scaleQ / 1000f
        val px = (k.col + 0.5f) * TILE / rs
        val py = (k.row + 0.5f) * TILE / rs
        val cx = viewX(k.page, px, py)
        val cy = viewY(k.page, px, py)
        return hypot(cx - width / 2f, cy - height / 2f)
    }

    /** One level's tiles found for a page this frame, drawn once what goes under them is. */
    private class Found {
        val bitmaps = ArrayList<Bitmap>()
        var cells = IntArray(64) // column, row
        var solidCount = 0
        var solidCells = IntArray(32) // col, row, w, h
        var solidColors = IntArray(8)
        var k = 1f
        var left = 0f
        var top = 0f

        fun clear() {
            bitmaps.clear()
            solidCount = 0
        }

        fun add(b: Bitmap, col: Int, row: Int) {
            val n = bitmaps.size
            if (cells.size < 2 * n + 2) cells = cells.copyOf(cells.size * 2)
            cells[2 * n] = col
            cells[2 * n + 1] = row
            bitmaps += b
        }

        fun addSolid(color: Int, col: Int, row: Int, w: Int, h: Int) {
            val n = solidCount
            if (solidCells.size < 4 * n + 4) solidCells = solidCells.copyOf(solidCells.size * 2)
            if (solidColors.size < n + 1) solidColors = solidColors.copyOf(solidColors.size * 2)
            solidCells[4 * n] = col
            solidCells[4 * n + 1] = row
            solidCells[4 * n + 2] = w
            solidCells[4 * n + 3] = h
            solidColors[n] = color
            solidCount = n + 1
        }
    }

    private val current = Found()
    private var probe = TileKey()
    private val under = Found()

    /** Finds level [q]'s tiles of [page] on screen into [into]; true when none is missing (those go in [want]). */
    private fun gather(p: Pages, page: Int, q: Int, left: Float, top: Float, want: MutableList<TileKey>?, into: Found): Boolean {
        into.clear()
        val rs = q / 1000f
        val k = scale / rs
        into.k = k
        into.left = left
        into.top = top
        val pw = ceil(sizes[page].width * rs)
        val ph = ceil(sizes[page].height * rs)
        val pwi = pw.toInt()
        val phi = ph.toInt()
        val dw = dispWidth(page) * scale
        val dh = dispHeight(page) * scale
        val u0 = max(0f, -left)
        val v0 = max(0f, -top)
        val u1 = min(dw, width - left)
        val v1 = min(dh, height - top)
        if (u1 <= u0 || v1 <= v0) return true
        val du0 = u0 / scale
        val dv0 = v0 / scale
        val du1 = u1 / scale
        val dv1 = v1 / scale
        val rw = sizes[page].width
        val rh = sizes[page].height
        val rx0: Float
        val rx1: Float
        val ry0: Float
        val ry1: Float
        when (viewRotation) {
            90 -> { rx0 = dv0; rx1 = dv1; ry0 = rh - du1; ry1 = rh - du0 }
            180 -> { rx0 = rw - du1; rx1 = rw - du0; ry0 = rh - dv1; ry1 = rh - dv0 }
            270 -> { rx0 = rw - dv1; rx1 = rw - dv0; ry0 = du0; ry1 = du1 }
            else -> { rx0 = du0; rx1 = du1; ry0 = dv0; ry1 = dv1 }
        }
        val x0 = max(0f, rx0 * rs)
        val y0 = max(0f, ry0 * rs)
        val x1 = min(pw, rx1 * rs)
        val y1 = min(ph, ry1 * rs)
        if (x1 <= x0 || y1 <= y0) return true
        var all = true
        for (row in floor(y0 / TILE).toInt()..floor((y1 - 1) / TILE).toInt()) {
            for (col in floor(x0 / TILE).toInt()..floor((x1 - 1) / TILE).toInt()) {
                val bmp = p.tile(probe.set(page, q, col, row))
                if (bmp != null) {
                    into.add(bmp, col, row)
                    // Drawn before an edit touched it: shown until its new pixels replace it.
                    if (p.isStale(probe)) {
                        want?.add(probe.copy())
                        staleShown.set(page)
                    }
                } else {
                    val solid = p.solidTile(probe)
                    if (solid != null) {
                        into.addSolid(solid, col, row, min(TILE, pwi - col * TILE), min(TILE, phi - row * TILE))
                        if (p.isStale(probe)) {
                            want?.add(probe.copy())
                            staleShown.set(page)
                        }
                    } else {
                        all = false
                        want?.add(probe.copy())
                    }
                }
            }
        }
        return all
    }

    private fun drawFound(canvas: Canvas, f: Found) {
        val k = f.k
        // Tiles shown one pixel for one need no filtering: sharper, and cheaper to sample.
        val paint = if (abs(k - 1f) < 1e-3f) nearest else filtered
        for (n in f.bitmaps.indices) {
            val bmp = f.bitmaps[n]
            val col = f.cells[2 * n]
            val row = f.cells[2 * n + 1]
            // Rounded edges shared by neighbours: no hairline seams at fractional scales.
            r.set(
                (f.left + col * TILE * k).roundToInt(), (f.top + row * TILE * k).roundToInt(),
                (f.left + (col * TILE + bmp.width) * k).roundToInt(), (f.top + (row * TILE + bmp.height) * k).roundToInt(),
            )
            canvas.drawBitmap(bmp, null, r, paint)
        }
        for (n in 0 until f.solidCount) {
            val col = f.solidCells[4 * n]
            val row = f.solidCells[4 * n + 1]
            val w = f.solidCells[4 * n + 2]
            val h = f.solidCells[4 * n + 3]
            solidPaint.color = f.solidColors[n]
            r.set(
                (f.left + col * TILE * k).roundToInt(), (f.top + row * TILE * k).roundToInt(),
                (f.left + (col * TILE + w) * k).roundToInt(), (f.top + (row * TILE + h) * k).roundToInt(),
            )
            canvas.drawRect(r, solidPaint)
        }
    }

    // ---- Search hits and selection ----

    private var hits: List<SearchHit> = emptyList()
    private var currentHit = -1

    fun setHits(list: List<SearchHit>, current: Int) {
        if (list === hits && current == currentHit) return
        if (list !== hits) {
            hits = list
            indexHits()
        }
        currentHit = current
        invalidate()
    }

    // Page i's hits are hitOrder[hitStart[i] until hitStart[i + 1]]: a frame draws its pages' hits
    // without going through the document's.
    private var hitStart = IntArray(1)
    private var hitOrder = IntArray(0)

    private fun indexHits() {
        val n = sizes.size
        val start = IntArray(n + 1)
        for (h in hits) if (h.page in 0 until n) start[h.page + 1]++
        for (i in 0 until n) start[i + 1] += start[i]
        val fill = start.copyOf()
        val order = IntArray(start[n])
        for (k in hits.indices) {
            val pg = hits[k].page
            if (pg in 0 until n) order[fill[pg]++] = k
        }
        hitStart = start
        hitOrder = order
    }

    /** Lines [rect] (points: left, top, right, bottom) on [page], marked in the margin beside them for 2 s (shown at once, then faded): where reading mode's view was. */
    fun markPlace(page: Int, rect: RectF) {
        placeFade?.cancel()
        placePage = page
        placeRect.set(rect)
        placeAlpha = 1f
        placeFade = ValueAnimator.ofFloat(1f, 0f).apply {
            startDelay = 2000
            duration = 300
            addUpdateListener {
                placeAlpha = it.animatedValue as Float
                invalidate()
            }
            start()
        }
        invalidate()
    }

    private var placePage = -1
    private val placeRect = RectF()
    private var placeAlpha = 0f
    private var placeFade: ValueAnimator? = null
    private val placePaint = Paint(Paint.ANTI_ALIAS_FLAG)

    /**
     * Shows match [index], scrolled to just under [clearTop] if it's out of the space between it and [clearBottom] (pixels
     * from the foot); and across, to the middle, if it's out of the width (zoomed in, or the other page of a spread).
     */
    fun showHit(index: Int, clearTop: Int = padTop, clearBottom: Int = padBottom) {
        val h = hits.getOrNull(index) ?: return
        currentHit = index
        if (h.rects.size >= 4) {
            viewRectOf(h.page, h.rects, rf)
            val left = rf.left
            val right = rf.right
            val edge = 16 * density
            if (left < edge || right > width - edge) {
                sx += (left + right) / 2 - width / 2f
                clamp()
                changed()
            }
            viewRectOf(h.page, h.rects, rf)
            val top = rf.top
            val bottom = rf.bottom
            if (top < clearTop || bottom > height - clearBottom) scrollByPx(0f, top - (clearTop + 8 * density))
        }
        invalidate()
    }

    private fun drawOverlays(canvas: Canvas, page: Int, left: Float, top: Float) {
        drawFields(canvas, page, left, top)
        if (page + 1 < hitStart.size) for (o in hitStart[page] until hitStart[page + 1]) {
            val n = hitOrder[o]
            val h = hits[n]
            val paint = if (n == currentHit) currentHitPaint else hitPaint
            for (j in 0 until h.rects.size / 4) {
                rf.set(left + h.rects[j * 4] * scale, top + h.rects[j * 4 + 1] * scale, left + h.rects[j * 4 + 2] * scale, top + h.rects[j * 4 + 3] * scale)
                canvas.drawRect(rf, paint)
            }
        }
        // The place reading mode came back from: a thin bar in the accent, just left of its lines.
        if (page == placePage && placeAlpha > 0f) {
            val d = resources.displayMetrics.density
            val x = max(left + 2 * d, left + placeRect.left * scale - 9 * d)
            val y = top + placeRect.top * scale
            placePaint.color = frameColor
            placePaint.alpha = (placeAlpha * 255).toInt()
            rf.set(x, y, x + 3 * d, y + max(placeRect.height() * scale, 12 * d))
            canvas.drawRoundRect(rf, 1.5f * d, 1.5f * d, placePaint)
        }
        // The selection's highlight on this page: the core's rectangles, one a line.
        for (i in selHits.indices) {
            val h = selHits[i]
            if (h.page != page) continue
            for (j in 0 until h.rects.size / 4) {
                rf.set(left + h.rects[j * 4] * scale, top + h.rects[j * 4 + 1] * scale, left + h.rects[j * 4 + 2] * scale, top + h.rects[j * 4 + 3] * scale)
                canvas.drawRect(rf, selectionPaint)
            }
        }
    }

    // ---- Notes ----
    //
    // Notes are left off the pages (READER_RENDER_NO_NOTES) and drawn here as markers of one size at
    // any zoom, in the theme's colour, where the core puts them (Pages.marks): a markup's comment
    // never over text, a sticky note where it was put. A tap opens the note's bubble (the app's); a
    // long press on a sticky note's marker drags it. Each marker is a button for TalkBack.

    /** ⋯ ▸ Show notes: off, no marker shows but the open note's. */
    var notesShown = true
        set(v) {
            field = v
            invalidate()
            a11y.invalidateRoot()
        }

    /** The note whose bubble is open (page and place in /Annots), -1: none. */
    var openNote = -1L
        set(v) {
            field = v
            invalidate()
        }

    var noteFill = Color.BLACK
    var noteInk = Color.WHITE
    var noteIcon: Drawable? = null
    /** What TalkBack calls a note's marker (its kind and first words). */
    var noteName: (PageNote) -> String = { it.words }

    private class Drawn(val note: PageNote, val rect: RectF)

    private val drawnNotes = HashMap<Int, List<Drawn>>()
    private val noteFillPaint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val noteRingPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE; color = Color.WHITE }
    private val noteSides get() = floatArrayOf(24 * density, 20 * density, 14 * density)

    private fun drawNotes(canvas: Canvas, page: Int, left: Float, top: Float) {
        val p = pages ?: return
        val pw = dispWidth(page) * scale
        val room = max(0f, min(left, width - left - pw))
        val m = p.marks(page, scale, room, noteSides) {
            invalidate()
            a11y.invalidateRoot()
        }
        if (m == null || m.markers.isEmpty()) return run { drawnNotes.remove(page) }
        // While fresh places load for a new zoom, the old ones follow it.
        val out = ArrayList<Drawn>(m.markers.size)
        for (mk in m.markers) {
            val n = m.notes.firstOrNull { it.index == mk.index } ?: continue
            if (!notesShown && openNote != key(page, mk.index)) continue
            // The marker's middle in core page points, mapped through the view rotation.
            val px = mk.x / m.zoom + mk.side / (2f * scale)
            val py = mk.y / m.zoom + mk.side / (2f * scale)
            var x = viewX(page, px, py) - mk.side / 2f
            var y = viewY(page, px, py) - mk.side / 2f
            if (noteDrag?.note === n && noteDragging) {
                x += noteDx
                y += noteDy
            }
            val r = RectF(x, y, x + mk.side, y + mk.side)
            out += Drawn(n, r)
            noteFillPaint.color = noteFill
            canvas.drawRoundRect(r, mk.side / 4, mk.side / 4, noteFillPaint)
            noteRingPaint.strokeWidth = 1.5f * density
            canvas.drawRoundRect(r, mk.side / 4, mk.side / 4, noteRingPaint)
            noteIcon?.let { d ->
                val inset = mk.side * 0.2f
                d.setBounds((r.left + inset).toInt(), (r.top + inset).toInt(), (r.right - inset).toInt(), (r.bottom - inset).toInt())
                d.setTint(noteInk)
                d.draw(canvas)
            }
        }
        drawnNotes[page] = out
    }

    private fun key(page: Int, index: Int) = (page.toLong() shl 32) or index.toLong()

    /** The marker under a point of the view (touchTarget's 48 dp around each, the topmost first). */
    private fun noteAt(x: Float, y: Float): Drawn? {
        val list = ArrayList<Drawn>()
        for (i in visFirst..visLast) drawnNotes[i]?.asReversed()?.let { list += it }
        return touchTarget(list, x, y, 48 * density) { d, r -> d.rect.let { r[0] = it.left; r[1] = it.top; r[2] = it.right; r[3] = it.bottom }; true }
    }

    /** Note [index] of [page]'s marker in the view, if it's drawn. */
    fun noteAnchor(page: Int, index: Int): RectF? = drawnNotes[page]?.firstOrNull { it.note.index == index }?.rect?.let { RectF(it) }

    // ---- Media ----
    //
    // A page's videos and sounds (the core's list, Pages.mediaNow) show where the page puts them as
    // a play badge: over the clip's own poster, a small capsule in its corner (the poster untouched);
    // where the page draws nothing, a framed card with the play glyph and the clip's title. A tap on
    // one goes to the app (Listener.onMediaTap), which plays it or says why it can't; TalkBack has
    // each as a button. A 3D model's is a "3D" capsule in its box's bottom-end corner over the poster
    // the page already draws (the whole box is its target), and opens the app's viewer; hidden clips
    // have none. A page without media costs one lookup a frame, of the one shared empty list.
    //
    // The clip playing is drawn by the app's overlay, a sibling over this view: a PageAnchor told the
    // clip's box at the top of every onDraw, so the two land on the same frame.

    /** Something laid over a page's box (the video playing there): told where it is on every frame the pages draw. */
    fun interface PageAnchor {
        fun onPageRect(page: Int, rect: RectF, visible: Boolean)
    }

    private var anchor: PageAnchor? = null
    private var anchorPage = 0
    private val anchorBox = FloatArray(4)
    // Reused for every frame's rectangle: following the pages allocates nothing.
    private val anchorRect = RectF()

    /** [a] follows [rect] (page points) of [page] from the next frame on, until [detachAnchor]. */
    fun attachAnchor(page: Int, rect: FloatArray, a: PageAnchor) {
        if (anchor === a && anchorPage == page && anchorBox.contentEquals(rect)) return
        anchor = a
        anchorPage = page
        rect.copyInto(anchorBox, endIndex = 4)
        invalidate()
    }

    fun detachAnchor() {
        anchor = null
    }

    /** A fling stops where it is (a video going full screen: the pages under it hold still). */
    fun stopMotion() {
        scroller.forceFinished(true)
    }

    private fun placeAnchor() {
        val a = anchor ?: return
        if (anchorPage !in sizes.indices) return
        viewRectOf(anchorPage, anchorBox[0], anchorBox[1], anchorBox[2], anchorBox[3], anchorRect)
        a.onPageRect(anchorPage, anchorRect, anchorRect.right > 0f && anchorRect.left < width && anchorRect.bottom > 0f && anchorRect.top < height)
    }

    /** The clip the app's overlay shows (page and place in /Annots, packed as note keys are; -1: none): no badge over it. */
    var shownMedia = -1L
        set(v) {
            if (field == v) return
            field = v
            invalidate()
        }

    /** The clip currently active in the audio bar (packed page+index; -1: none) and its state: 0 idle/paused, 1 playing, 2 ended. */
    var activeMedia = -1L
        set(v) {
            if (field == v) return
            field = v
            invalidate()
        }
    var activeMediaState = 0
        set(v) {
            if (field == v) return
            field = v
            invalidate()
        }

    /** What a card says where a clip has no title, and TalkBack's name for a clip (its kind and title). */
    var videoLabel = "Video"
    var audioLabel = "Audio"
    var playLabel = "Play"
    var pauseLabel = "Pause"
    var playAgainLabel = "Play again"
    var mediaAccentColor = 0xFF0E7C66.toInt()
        set(v) {
            if (field == v) return
            field = v
            mediaAccent.color = v
            invalidate()
        }
    var mediaName: (PageMedia) -> String = { m -> m.title.ifEmpty { if (m.hasVideo) videoLabel else audioLabel } }

    /** The letters on a 3D model's capsule. */
    var model3DLabel = "3D"

    private val onMedia: () -> Unit = {
        invalidate()
        if (a11yOn()) a11y.invalidateRoot()
    }
    private val mediaScrim = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = 0x99000000.toInt() }
    private val mediaAccent = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = 0xFF0E7C66.toInt() }
    private val mediaPillText = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.WHITE
        typeface = Typeface.DEFAULT_BOLD
        textAlign = Paint.Align.LEFT
    }
    private val mediaStroke = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.WHITE
        style = Paint.Style.STROKE
        strokeCap = Paint.Cap.ROUND
    }
    private val mediaArc = RectF()
    private val mediaGlyph = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.WHITE }
    private val mediaCard = Paint().apply { color = 0xFFF2F2F2.toInt() }
    private val mediaFrame = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE; color = 0x33000000 }
    private val mediaTitle = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = 0xFF333333.toInt() }
    private val mediaPath = Path()
    private val mediaPill = RectF()
    private val model3DText = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.WHITE
        typeface = Typeface.DEFAULT_BOLD
        textAlign = Paint.Align.CENTER
    }

    /** Active-content toggles from Settings ▸ General ▸ Active content (both on by default). */
    var mediaEnabled = true
        set(v) {
            if (field == v) return
            field = v
            invalidate()
            if (a11yOn()) a11y.invalidateRoot()
        }
    var models3DEnabled = true
        set(v) {
            if (field == v) return
            field = v
            invalidate()
            if (a11yOn()) a11y.invalidateRoot()
        }

    /** Whether a clip or a 3D model has a badge (a tap, a TalkBack button). */
    private fun badged(m: PageMedia) = !m.hidden && if (m.kind == Native.MEDIA_3D) models3DEnabled else mediaEnabled

    /** [m]'s box on [page] in the view, into [out]. */
    private fun mediaBox(page: Int, m: PageMedia, out: RectF): RectF = viewRectOf(page, m.rect, out)

    private fun drawMedia(canvas: Canvas, p: Pages, page: Int, left: Float, top: Float) {
        val list = p.mediaNow(page, onMedia) ?: return
        if (list.isEmpty()) return
        for (i in list.indices) {
            val m = list[i]
            if (!badged(m) || key(page, m.index) == shownMedia) continue
            mediaBox(page, m, rf)
            if (rf.width() < 1f || rf.height() < 1f) continue
            val state = if (key(page, m.index) == activeMedia) activeMediaState else 0
            if (m.kind == Native.MEDIA_3D) draw3DPill(canvas, rf) else if (m.hasPoster) drawPlayPill(canvas, rf, state) else drawMediaCard(canvas, rf, m, state)
        }
    }

    /**
     * A 3D model's capsule, its letters in it, in its box's bottom-end corner (its middle on a small box). Only the
     * capsule: the page draws the poster (or the core's own picture of the model), so nothing moves or flashes.
     */
    private fun draw3DPill(canvas: Canvas, box: RectF) {
        model3DText.textSize = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 13f, resources.displayMetrics)
        val h = 28 * density
        val w = max(h, model3DText.measureText(model3DLabel) + 20 * density)
        val inset = 8 * density
        val rtl = layoutDirection == LAYOUT_DIRECTION_RTL
        val x = if (box.width() >= w + 2 * inset) (if (rtl) box.left + inset else box.right - inset - w) else box.centerX() - w / 2
        val y = if (box.height() >= h + 2 * inset) box.bottom - inset - h else box.centerY() - h / 2
        mediaPill.set(x, y, x + w, y + h)
        canvas.drawRoundRect(mediaPill, h / 2, h / 2, mediaScrim)
        val fm = model3DText.fontMetrics
        canvas.drawText(model3DLabel, mediaPill.centerX(), mediaPill.centerY() - (fm.ascent + fm.descent) / 2, model3DText)
    }

    /** Over a poster: a capsule in its bottom corner (its middle on a small one), a play glyph in it. */
    private fun drawPlayPill(canvas: Canvas, box: RectF, state: Int) {
        val h = 32 * density
        val w = 44 * density
        val inset = 8 * density
        val x = if (box.width() >= w + 2 * inset) box.left + inset else box.centerX() - w / 2
        val y = if (box.height() >= h + 2 * inset) box.bottom - inset - h else box.centerY() - h / 2
        mediaPill.set(x, y, x + w, y + h)
        canvas.drawRoundRect(mediaPill, h / 2, h / 2, mediaScrim)
        drawMediaGlyph(canvas, mediaPill.centerX(), mediaPill.centerY(), 14 * density, state)
    }

    /**
     * Where the page draws nothing: an accent capsule matching iOS/desktop/web showing Play, Pause,
     * or Play again (scaled to fit the rect so text is never clipped; icon-only when narrower),
     * inside a framed paper card with its title when the rect is tall enough.
     */
    private fun drawMediaCard(canvas: Canvas, box: RectF, m: PageMedia, state: Int) {
        val compact = box.height() < 76 * density || box.width() < 96 * density
        val availW = max(1f, box.width() - if (compact) 0f else 16 * density)
        val availH = max(1f, box.height() - if (compact) 0f else 8 * density)
        // A sound's box is often a 20 pt icon (13 dp at a phone's width): its capsule stays 24 dp, past the box if it must.
        val pillH = if (compact) min(40 * density, max(24 * density, availH)) else min(38 * density, availH * 0.45f)
        val pillCy = if (compact) {
            box.centerY()
        } else {
            canvas.drawRect(box, mediaCard)
            mediaFrame.strokeWidth = density
            canvas.drawRect(box, mediaFrame)
            val titleSize = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 13f, resources.displayMetrics)
            val title = m.title.ifEmpty { if (m.hasVideo) videoLabel else audioLabel }
            mediaTitle.textSize = titleSize
            val maxT = box.width() - 16 * density
            var n = mediaTitle.breakText(title, true, maxT, null)
            val cut = n < title.length
            if (cut) n = mediaTitle.breakText(title, 0, title.length, true, maxT - mediaTitle.measureText("…"), null)
            val tw = mediaTitle.measureText(title, 0, n) + if (cut) mediaTitle.measureText("…") else 0f
            val tx = box.centerX() - tw / 2
            val ty = box.centerY() - pillH * 0.35f
            canvas.drawText(title, 0, n, tx, ty, mediaTitle)
            if (cut) canvas.drawText("…", tx + mediaTitle.measureText(title, 0, n), ty, mediaTitle)
            box.centerY() + pillH * 0.45f
        }
        val label = when (state) {
            1 -> pauseLabel
            2 -> playAgainLabel
            else -> playLabel
        }
        val maxSp = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 14f, resources.displayMetrics)
        val minSp = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 9f, resources.displayMetrics)
        mediaPillText.textSize = min(maxSp, max(minSp, pillH * 0.52f))
        val glyphSize = min(14 * density, max(8 * density, pillH * 0.46f))
        val sidePad = max(6 * density, pillH * 0.32f)
        val gap = max(4 * density, pillH * 0.18f)
        val textW = mediaPillText.measureText(label)
        val labeledW = sidePad + glyphSize + gap + textW + sidePad
        val showLabel = pillH >= 14 * density && labeledW <= availW
        val pillW = if (showLabel) min(max(labeledW, min(availW, pillH * 2.2f)), availW) else max(pillH, min(availW, glyphSize + 2 * sidePad))
        mediaPill.set(box.centerX() - pillW / 2, pillCy - pillH / 2, box.centerX() + pillW / 2, pillCy + pillH / 2)
        canvas.drawRoundRect(mediaPill, pillH / 2, pillH / 2, mediaAccent)
        if (showLabel) {
            val groupW = glyphSize + gap + textW
            val startX = mediaPill.centerX() - groupW / 2
            drawMediaGlyph(canvas, startX + glyphSize / 2, mediaPill.centerY(), glyphSize, state)
            val fm = mediaPillText.fontMetrics
            canvas.drawText(label, startX + glyphSize + gap, mediaPill.centerY() - (fm.ascent + fm.descent) / 2, mediaPillText)
        } else {
            drawMediaGlyph(canvas, mediaPill.centerX(), mediaPill.centerY(), glyphSize, state)
        }
    }

    /** A play triangle [size] tall, centred optically at ([cx], [cy]). */
    private fun drawPlayGlyph(canvas: Canvas, cx: Float, cy: Float, size: Float) {
        val w = size * 0.87f
        val x = cx - w / 3
        mediaPath.rewind()
        mediaPath.moveTo(x, cy - size / 2)
        mediaPath.lineTo(x + w, cy)
        mediaPath.lineTo(x, cy + size / 2)
        mediaPath.close()
        canvas.drawPath(mediaPath, mediaGlyph)
    }

    /** Two vertical pause bars [size] tall, centred at ([cx], [cy]). */
    private fun drawPauseGlyph(canvas: Canvas, cx: Float, cy: Float, size: Float) {
        val barW = size * 0.28f
        val gap = size * 0.24f
        val top = cy - size / 2
        val r = barW * 0.35f
        canvas.drawRoundRect(cx - gap / 2 - barW, top, cx - gap / 2, top + size, r, r, mediaGlyph)
        canvas.drawRoundRect(cx + gap / 2, top, cx + gap / 2 + barW, top + size, r, r, mediaGlyph)
    }

    /** A clockwise replay arc with arrowhead, centred at ([cx], [cy]). */
    private fun drawReplayGlyph(canvas: Canvas, cx: Float, cy: Float, size: Float) {
        val r = size * 0.44f
        val stroke = max(1.5f * density, size * 0.14f)
        mediaStroke.strokeWidth = stroke
        mediaArc.set(cx - r, cy - r, cx + r, cy + r)
        canvas.drawArc(mediaArc, -60f, 290f, false, mediaStroke)
        val ax = cx + r * 0.55f
        val ay = cy - r * 0.84f
        val head = size * 0.28f
        mediaPath.rewind()
        mediaPath.moveTo(ax, ay - head * 0.5f)
        mediaPath.lineTo(ax + head * 0.7f, ay + head * 0.45f)
        mediaPath.lineTo(ax - head * 0.5f, ay + head * 0.45f)
        mediaPath.close()
        canvas.drawPath(mediaPath, mediaGlyph)
    }

    private fun drawMediaGlyph(canvas: Canvas, cx: Float, cy: Float, size: Float, state: Int) {
        when (state) {
            1 -> drawPauseGlyph(canvas, cx, cy, size)
            2 -> drawReplayGlyph(canvas, cx, cy, size)
            else -> drawPlayGlyph(canvas, cx, cy, size)
        }
    }

    /** The badged clip under a view point: its box, or touchTarget's 48 dp around its middle where the box is smaller, the topmost first. */
    private fun mediaAt(x: Float, y: Float): Pair<Int, PageMedia>? {
        val p = pages ?: return null
        val list = ArrayList<Pair<Int, PageMedia>>()
        for (page in visFirst..visLast) p.mediaNow(page, onMedia)?.asReversed()?.forEach { if (badged(it)) list += page to it }
        return touchTarget(list, x, y, 48 * density) { (page, m), r ->
            val b = mediaBox(page, m, rf)
            r[0] = b.left; r[1] = b.top; r[2] = b.right; r[3] = b.bottom
            true
        }
    }

    /** [r] grown about its middle to at least 48 dp a side: a marker's or a badge's TalkBack bounds, as big as the touch target. */
    private fun atLeastTarget(r: RectF): RectF {
        val side = 48 * density
        r.inset(-max(0f, (side - r.width()) / 2), -max(0f, (side - r.height()) / 2))
        return r
    }

    /** A rectangle of [page] (page points) in the view. */
    fun viewRect(page: Int, r: FloatArray): RectF = viewRectOf(page, r, RectF())

    private var noteDrag: Drawn? = null
    private val noteDelta = FloatArray(2)
    private var noteDown: MotionEvent? = null
    private var noteDragging = false
    private var noteDx = 0f
    private var noteDy = 0f
    private val noteHold = Runnable {
        if (noteDrag?.note?.sticky == true) {
            noteDragging = true
            performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
        }
    }

    /** A press on a marker: a tap opens it; held, a sticky note's drags; moved first, the pages scroll. */
    private fun noteGesture(e: MotionEvent): Boolean {
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                if (selRange != null || tool != TOOL_NONE) return false
                val d = noteAt(e.x, e.y) ?: return false
                noteDrag = d
                noteDown = MotionEvent.obtain(e)
                noteDragging = false
                noteDx = 0f
                noteDy = 0f
                postDelayed(noteHold, ViewConfiguration.getLongPressTimeout().toLong())
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                val down = noteDown ?: return false
                val dx = e.x - down.x
                val dy = e.y - down.y
                if (noteDragging) {
                    noteDx = dx
                    noteDy = dy
                    invalidate()
                    return true
                }
                if (hypot(dx, dy) > ViewConfiguration.get(context).scaledTouchSlop) {
                    // Not a tap: the pages take the gesture from its start.
                    removeCallbacks(noteHold)
                    noteDrag = null
                    noteDown = null
                    gestures.onTouchEvent(down)
                    down.recycle()
                    return false
                }
                return true
            }
            MotionEvent.ACTION_UP -> {
                val d = noteDrag ?: return false
                removeCallbacks(noteHold)
                if (noteDragging) {
                    viewDeltaToPage(noteDx, noteDy, noteDelta)
                    listener?.onNoteMoved(d.note, noteDelta[0], noteDelta[1])
                } else listener?.onNoteMarker(d.note, RectF(d.rect))
                endNoteGesture()
                return true
            }
            MotionEvent.ACTION_CANCEL -> {
                if (noteDrag == null) return false
                removeCallbacks(noteHold)
                endNoteGesture()
                return true
            }
        }
        return noteDrag != null
    }

    private fun endNoteGesture() {
        noteDrag = null
        noteDown?.recycle()
        noteDown = null
        noteDragging = false
        invalidate()
    }

    // ---- Selection ----
    //
    // The core keeps the selection (reader_core::Selection, as the desktop's): a long press selects
    // a word, a drag after it extends by words across pages, a handle moves its end. Each call runs
    // on Pages' data thread; while one is out, only the newest waits (a drag's latest point).

    /** Where the selection runs (start page, character, end page, character; 1 where the start's and the end's lines read right to left); null: none. */
    private var selRange: IntArray? = null
    /** Its highlight on pages [selFirst] to [selLast], those in view when it was asked for. */
    private var selHits: List<SearchHit> = emptyList()
    private var selFirst = 0
    private var selLast = -1
    private var selBusy = false
    private var selNext: ((TextSelection) -> Unit)? = null
    // Bumped when the selection is dropped: answers to calls made before then are ignored.
    private var selGen = 0
    private var mode: ActionMode? = null
    private var pressed = false // a long press waiting to hear whether it found a word

    /** The selection menu's own items, in the app's language (Copy and Select all are the platform's). */
    var shareLabel = "Share"
    var searchLabel = "Search"

    private fun select(op: (TextSelection) -> Unit) {
        val p = pages ?: return
        if (selBusy) {
            selNext = op
            return
        }
        selBusy = true
        val gen = selGen
        p.select(visFirst, visLast, op) { s ->
            if (gen != selGen) return@select
            selBusy = false
            selRange = s.range
            selHits = s.hits
            selFirst = s.first
            selLast = s.last
            swapped()
            magnify()
            invalidate()
            val next = selNext
            selNext = null
            if (next != null) select(next) else settle()
        }
    }

    /** After the last call's answer: the menu once nothing's moving, a tick when a long press found a word. */
    private fun settle() {
        if (selRange == null) {
            // A long press that found no word: the app's (an image there, to pick).
            if (pressed) listener?.onPressNoText(pressPage, pressX, pressY)
            pressed = false
            mode?.finish()
            return
        }
        if (pressed) {
            pressed = false
            // Unless the app's Haptics switch is off (reader.app.Feedback's store and key) or the phone is silent.
            val silent = context.getSystemService(android.media.AudioManager::class.java)?.ringerMode == android.media.AudioManager.RINGER_MODE_SILENT
            if (!silent && context.getSharedPreferences("feedback", android.content.Context.MODE_PRIVATE).getBoolean("haptics", true)) {
                performHapticFeedback(android.view.HapticFeedbackConstants.LONG_PRESS)
            }
        }
        if (dragging == 0 && !fingerDown) {
            // Highlight's tool: what's selected is marked at once (the app lets the selection go), no menu.
            if (stickyMark != 0) listener?.onMark(stickyMark) else showActions()
        } else {
            mode?.invalidateContentRect()
        }
    }

    fun clearSelection() {
        selGen++
        selBusy = false
        selNext = null
        if (selRange != null) pages?.select(0, -1, { it.clear() }) {}
        selRange = null
        selHits = emptyList()
        dragging = 0
        magnify()
        pressed = false
        val m = mode
        mode = null
        m?.finish()
        invalidate()
    }

    /** The platform's own selection handles, from the theme, pointing left and right: the start's and
     *  the end's (both ends may want the same one). */
    private val handleDrawables: List<Pair<Drawable?, Drawable?>> by lazy {
        fun handle(attr: Int): Drawable? {
            val v = TypedValue()
            // Its own copy, so a tint (handleTint) stays off every other user of the drawable.
            return if (context.theme.resolveAttribute(attr, v, true)) context.getDrawable(v.resourceId)?.mutate() else null
        }
        List(2) { handle(android.R.attr.textSelectHandleLeft) to handle(android.R.attr.textSelectHandleRight) }
    }
    private var startHandle: Drawable? = null
    private var endHandle: Drawable? = null

    /** The handles' tint, the app's accent; 0 keeps the platform's. */
    var handleTint = 0
        set(v) {
            if (field == v) return
            field = v
            for (d in handleDrawables.flatMap { it.toList() }) if (v == 0) d?.setTintList(null) else d?.setTint(v)
            invalidate()
        }

    /** 1: the start handle, 2: the end handle, 3: the finger still down after a long press (extends by words). */
    private var dragging = 0
    private var fixedPage = 0 // the end not being dragged, to see when a handle crosses it
    private var fixedIndex = 0
    private var pressPage = 0 // where the long press was, in its page's points
    private var pressX = 0f
    private var pressY = 0f
    private var dragX = 0f
    private var dragY = 0f
    private var autoScrolling = false

    /** Where the pages the reader can see begin: under the bars while they show. A handle above it scrolls up. */
    var edgeTop = 0

    /** The handles go over every page, so they're drawn last; an end off screen has none to grab. The
     *  dragged one isn't drawn while the magnifier shows: it copies the window, and TextView's handle
     *  (a window of its own) stays out of its magnifier too. */
    private fun drawHandles(canvas: Canvas) {
        startHandle = null
        endHandle = null
        val range = selRange ?: return
        // As TextView's Editor: each end's caret at its line piece's side where that end's text begins or
        // ends (the start's on the left, the right where the line reads right to left; the end's the
        // other way), its handle pointing away from the selection; the platform's hotspots, the
        // left-pointing handle's at 3/4 of its width, the right-pointing's at 1/4.
        fun place(d: Drawable, x: Float, y: Float, left: Boolean): Drawable {
            val l = x.roundToInt() - if (left) d.intrinsicWidth * 3 / 4 else d.intrinsicWidth / 4
            d.setBounds(l, y.roundToInt(), l + d.intrinsicWidth, y.roundToInt() + d.intrinsicHeight)
            return d
        }
        val (startRtl, endRtl) = (range[4] == 1) to (range[5] == 1)
        for (i in selHits.indices) {
            val h = selHits[i]
            if (h.rects.size < 4) continue
            val s = if (startRtl) handleDrawables[0].second else handleDrawables[0].first
            if (h.page == range[0] && s != null) {
                val x = h.rects[if (startRtl) 2 else 0]
                val y = h.rects[3]
                startHandle = place(s, viewX(h.page, x, y), viewY(h.page, x, y), !startRtl)
                if (!magnifying || dragging != 1) s.draw(canvas)
            }
            val e = if (endRtl) handleDrawables[1].first else handleDrawables[1].second
            if (h.page == range[2] && e != null) {
                val n = h.rects.size - 4
                val x = h.rects[n + if (endRtl) 0 else 2]
                val y = h.rects[n + 3]
                endHandle = place(e, viewX(h.page, x, y), viewY(h.page, x, y), endRtl)
                if (!magnifying || dragging != 2) e.draw(canvas)
            }
        }
    }

    /** A handle dragged past the other end: the core swapped them, so the finger now holds the other. */
    private fun swapped() {
        val r = selRange ?: return
        if (dragging == 1 && r[0] == fixedPage && r[1] == fixedIndex && (r[2] != fixedPage || r[3] != fixedIndex)) dragging = 2
        else if (dragging == 2 && r[2] == fixedPage && r[3] == fixedIndex && (r[0] != fixedPage || r[1] != fixedIndex)) dragging = 1
    }

    /** The page under a point, or the nearest one when it's in a gap (a handle dragged between pages). */
    private fun pageNear(x: Float, y: Float): Triple<Int, Float, Float>? {
        if (sizes.isEmpty()) return null
        val first = rowAt((y + sy - padTop) / scale)
        // In a spread, the page of the row nearest across (Layout::page_at_point).
        var i = first
        var best = Float.MAX_VALUE
        for (j in first..rowLast[first]) {
            val l = pageLeft(j)
            val off = max(0f, max(l - x, x - (l + dispWidth(j) * scale)))
            if (off < best) {
                best = off
                i = j
            }
        }
        return Triple(i, rawX(i, x, y), rawY(i, x, y))
    }

    private fun selectWord(x: Float, y: Float) {
        val (page, px, py) = pageAt(x, y) ?: return
        clearSelection()
        pressPage = page
        pressX = px
        pressY = py
        pressed = true
        // Still pressing: moving on extends the selection a word at a time, as in a text field.
        if (fingerDown) {
            dragging = 3
            dragX = x
            dragY = y
        }
        select { it.start(page, px, py, TextSelection.WORD) }
        magnify()
    }

    /** The platform's text magnifier, made on the first drag, and whether it shows. */
    private var magnifier: Magnifier? = null
    private var magnifying = false

    /**
     * The magnifier over the text the finger moves while a handle drags or a long press extends: on
     * the line of the end it moves, the finger's x kept within that line's piece (as TextView's), else
     * where that text is ([dragTo]'s point); gone once the finger lifts. It copies the window, so it
     * shows the pages as drawn, zoomed or not.
     */
    private fun magnify() {
        // A long press that found no word (an image, say) has nothing to place.
        if (dragging == 0 || !fingerDown || (selRange == null && !selBusy)) {
            magnifier?.dismiss()
            if (magnifying) {
                magnifying = false
                invalidate() // the dragged handle back
            }
            return
        }
        val range = selRange
        var x = dragX
        var y = if (dragging == 3) dragY else dragY - 24 * density
        if (range != null) {
            // The ends' lines in view: the start's first piece, the end's last.
            var start: RectF? = null
            var end: RectF? = null
            for (h in selHits) {
                if (h.rects.size < 4) continue
                val n = h.rects.size - 4
                if (h.page == range[0]) start = viewRectOf(h.page, h.rects[0], h.rects[1], h.rects[2], h.rects[3], RectF())
                if (h.page == range[2]) end = viewRectOf(h.page, h.rects[n], h.rects[n + 1], h.rects[n + 2], h.rects[n + 3], RectF())
            }
            // A long press extends whichever end is nearer the finger.
            val line = when (dragging) {
                1 -> start
                2 -> end
                else -> listOfNotNull(start, end).minByOrNull { abs(it.centerY() - y) }
            }
            if (line != null) {
                x = x.coerceIn(line.left, line.right)
                y = line.centerY()
            }
        }
        // The only public way to the system's text magnifier style (its theme's size, corners and zoom,
        // as a text field in Compose has); Magnifier.Builder starts from plainer framework defaults.
        @Suppress("DEPRECATION")
        val m = magnifier ?: Magnifier(this).also { magnifier = it }
        m.show(x, y)
        if (!magnifying) {
            magnifying = true
            invalidate()
        }
    }

    /** Moves the dragged end to the text under ([x], [y]), on whatever page that is. */
    private fun dragTo(x: Float, y: Float) {
        // A handle's text is just above the finger; a long press's is under it.
        val (page, px, py) = pageNear(x, if (dragging == 3) y else y - 24 * density) ?: return
        when (dragging) {
            1, 2 -> {
                val end = if (dragging == 1) TextSelection.START else TextSelection.END
                select { it.move(end, page, px, py) }
            }
            3 -> {
                val p0 = pressPage
                val x0 = pressX
                val y0 = pressY
                // Whole, so the newest point alone can stand for the ones it replaced.
                select {
                    it.start(p0, x0, y0, TextSelection.WORD)
                    it.extend(page, px, py)
                }
            }
        }
    }

    /** A handle held near the top or bottom scrolls the pages under it, faster the nearer the edge, and keeps selecting. */
    private val autoScroll = object : Runnable {
        override fun run() {
            val zone = 48 * density
            val bottomEdge = height - padBottom - zone
            val v = when {
                dragging == 0 -> 0f
                dragY < edgeTop + zone -> -(edgeTop + zone - dragY) / zone
                dragY > bottomEdge -> (dragY - bottomEdge) / zone
                else -> 0f
            }.coerceIn(-1f, 1f)
            if (v == 0f) {
                autoScrolling = false
                return
            }
            scrollByPx(0f, v * 16 * density)
            dragTo(dragX, dragY)
            postOnAnimation(this)
        }
    }

    // Copy and Share go through the clipboard and an intent, both over Binder, which refuses about
    // a megabyte; a whole long document's text is cut to what fits.
    private val clipLimit = 200_000

    private fun showActions() {
        if (mode != null) {
            mode?.hide(0)
            mode?.invalidateContentRect()
            return
        }
        mode = startActionMode(object : ActionMode.Callback2() {
            override fun onCreateActionMode(m: ActionMode, menu: Menu): Boolean {
                menu.add(Menu.NONE, android.R.id.copy, 0, android.R.string.copy).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
                menu.add(Menu.NONE, android.R.id.shareText, 1, shareLabel).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
                menu.add(Menu.NONE, SEARCH, 2, searchLabel).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
                menu.add(Menu.NONE, android.R.id.selectAll, 3, android.R.string.selectAll).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
                // Highlight, Add note (beside it, as on the desktop and the iPhone), Underline, Strike through.
                if (markable) for (k in 0 until 3) menu.add(Menu.NONE, MARK + k, if (k == 0) 4 else 5 + k, markLabels[k]).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
                if (markable) menu.add(Menu.NONE, ADD_NOTE, 5, addNoteLabel).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
                if (markable) menu.add(Menu.NONE, EDIT_TEXT, 8, editTextLabel).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
                return true
            }

            override fun onPrepareActionMode(m: ActionMode, menu: Menu) = false

            override fun onActionItemClicked(m: ActionMode, item: MenuItem): Boolean {
                val p = pages ?: return false
                when (item.itemId) {
                    android.R.id.copy -> {
                        p.selectedText(clipLimit) { text -> context.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText(null, text)) }
                        clearSelection()
                    }
                    android.R.id.shareText -> {
                        p.selectedText(clipLimit) { text -> listener?.onShareText(text) }
                        clearSelection()
                    }
                    MARK, MARK + 1, MARK + 2 -> {
                        // The app marks it, then lets the selection go (marking reads it).
                        listener?.onMark(item.itemId - MARK + 1)
                        mode?.hide(Long.MAX_VALUE)
                    }
                    ADD_NOTE -> {
                        // A highlight carrying the note, made by the app (marking reads the selection).
                        listener?.onAddNote()
                        mode?.hide(Long.MAX_VALUE)
                    }
                    EDIT_TEXT -> {
                        // The line where the selection starts: a point inside its first piece.
                        val r = selRange
                        val h = selHits.firstOrNull { r != null && it.page == r[0] && it.rects.size >= 4 }
                        if (h != null) listener?.onEditText(h.page, h.rects[0] + min(4f, (h.rects[2] - h.rects[0]) / 2), (h.rects[1] + h.rects[3]) / 2)
                        clearSelection()
                    }
                    SEARCH -> {
                        p.selectedText(200) { text -> listener?.onSearchText(text.replace(Regex("\\s+"), " ").trim().take(100)) }
                        clearSelection()
                    }
                    android.R.id.selectAll -> select { it.all() }
                }
                return true
            }

            override fun onDestroyActionMode(m: ActionMode) {
                if (mode === m) {
                    mode = null
                    clearSelection()
                }
            }

            override fun onGetContentRect(m: ActionMode, view: View, out: Rect) {
                val u = RectF()
                var any = false
                for (i in selHits.indices) {
                    val h = selHits[i]
                    for (j in 0 until h.rects.size / 4) {
                        val v = viewRectOf(h.page, h.rects[j * 4], h.rects[j * 4 + 1], h.rects[j * 4 + 2], h.rects[j * 4 + 3], RectF())
                        if (any) u.union(v) else u.set(v)
                        any = true
                    }
                }
                // Both ends off screen (a long selection mid-way): the menu over the middle of the pages.
                if (!any) u.set(0f, edgeTop.toFloat(), width.toFloat(), (height - padBottom).toFloat())
                if (!u.intersect(0f, edgeTop.toFloat(), width.toFloat(), (height - padBottom).toFloat())) u.set(0f, edgeTop.toFloat(), width.toFloat(), edgeTop + 1f)
                out.set(u.left.toInt(), u.top.toInt(), u.right.toInt(), u.bottom.toInt())
            }
        }, ActionMode.TYPE_FLOATING)
    }

    private var fingerDown = false

    /** A drag that starts on a selection handle (or follows a long press) moves that end of the selection. */
    private fun dragHandle(e: MotionEvent): Boolean {
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                fingerDown = true
                val range = selRange ?: return false
                val slop = 24 * density
                dragging = when {
                    startHandle?.bounds?.let { grow(it, slop).contains(e.x.toInt(), e.y.toInt()) } == true -> 1
                    endHandle?.bounds?.let { grow(it, slop).contains(e.x.toInt(), e.y.toInt()) } == true -> 2
                    else -> 0
                }
                if (dragging != 0) {
                    fixedPage = if (dragging == 1) range[2] else range[0]
                    fixedIndex = if (dragging == 1) range[3] else range[1]
                    dragX = e.x
                    dragY = e.y
                    mode?.hide(Long.MAX_VALUE)
                }
                return dragging != 0
            }
            MotionEvent.ACTION_MOVE -> {
                if (dragging == 0) return false
                dragX = e.x
                dragY = e.y
                dragTo(e.x, e.y)
                magnify()
                if (!autoScrolling) {
                    autoScrolling = true
                    postOnAnimation(autoScroll)
                }
                return true
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                fingerDown = false
                magnify()
                if (dragging == 0) return false
                dragging = 0
                if (!selBusy) settle()
                return true
            }
        }
        return dragging != 0
    }

    private fun grow(b: Rect, by: Float) = Rect(b).apply { inset(-by.toInt(), -by.toInt()) }

    // ---- Markup ----
    //
    // With a tool on, one finger marks the page (a pen stroke, a rectangle, an arrow, a text box's
    // area, a note's spot); two still pan and zoom. What's drawn live is drawn again, on top of the
    // tiles, until the change has swapped in its document and the page's new tiles have landed:
    // nothing blinks out between the stroke and its rendering.

    /** The tool a single finger marks with ([TOOL_NONE]: it reads, as without). */
    var tool = TOOL_NONE
        set(v) {
            if (field == v) return
            field = v
            cancelMark()
        }

    /** The tool's colour (ARGB, its alpha the mark's opacity) and line width in points. */
    var toolColor = Color.BLACK
    var toolWidth = 2f

    /** The annotation selected (a frame; handles when it can be resized), or null. */
    var selectedAnnot: Annot? = null
        set(v) {
            if (field === v) return
            field = v
            movedTo = null
            prepareDrag()
            invalidate()
            a11y.invalidateRoot()
        }

    /** The selected stamp as a screen reader names it ("Stamp: Approved, …"), and its actions' names (as [STAMP_ACTIONS]). */
    var selectedStampName: String? = null
        set(v) {
            if (field == v) return
            field = v
            // A screen reader's cached tree learns the stamp is there (or gone).
            a11y.invalidateRoot()
        }
    var stampActionLabels: Array<String> = emptyArray()

    /** The selected annotation's place in /Annots (the app's, Edit.annotPlace; -1: unknown): the page under a text box dragged is drawn without it. */
    var selectedPlace = -1
        set(v) {
            if (field == v) return
            field = v
            prepareDrag()
        }

    /**
     * Highlight's tool, on while the reader's Highlight is (the mark's kind, Listener.onMark's; 0:
     * off): a finger drawn across text selects it by words from where it went down, as a long press
     * and a drag do, and on lifting it's marked. Taps and two fingers do what they do without it.
     */
    var stickyMark = 0
        set(v) {
            if (field == v) return
            field = v
            clearSelection()
        }
    private var stickyDown = false

    /** With Highlight's tool on: a finger moved from text, not paused on it first, starts selecting there. */
    private fun stickyStart(e: MotionEvent): Boolean {
        if (stickyMark == 0 || tool != TOOL_NONE || dragging != 0) return false
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                stickyDown = pageAt(e.x, e.y) != null
                downX = e.x
                downY = e.y
            }
            MotionEvent.ACTION_POINTER_DOWN -> stickyDown = false
            MotionEvent.ACTION_MOVE -> if (stickyDown && !pinching && hypot(e.x - downX, e.y - downY) > STICKY_SLOP * density) {
                stickyDown = false
                // Before the gesture detector's slop: it hasn't scrolled, and hears the gesture end.
                gestures.onTouchEvent(MotionEvent.obtain(e).apply { action = MotionEvent.ACTION_CANCEL })
                selectWord(downX, downY)
                dragX = e.x
                dragY = e.y
                dragTo(e.x, e.y)
                return true
            }
        }
        return false
    }

    /** Whether the selection menu offers Highlight, Underline and Strike through (an edit session is on), and their names. */
    var markable = false
    var markLabels = arrayOf("Highlight", "Underline", "Strike through")
    var editTextLabel = "Edit text"
    var addNoteLabel = "Add note"

    private var marking = false
    private var markPage = 0
    private var markTool = TOOL_NONE
    private var ink = FloatArray(3 * 256) // x, y, pressure: page space
    private var inkN = 0
    private val shape = FloatArray(4) // x0, y0, x1, y1: page space
    private var downX = 0f
    private var downY = 0f
    private val markPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeCap = Paint.Cap.ROUND
        strokeJoin = Paint.Join.ROUND
    }

    /**
     * A mark committed and drawn on until its rendering lands: the change's own swap done ([Pages.generation]
     * at [generation]: each committed mark swaps once, in order) and no tile drawn of its page from before.
     */
    private class Pending(val page: Int, val tool: Int, val points: FloatArray, val n: Int, val color: Int, val width: Float, val generation: Long)
    private val waiting = ArrayList<Pending>()

    // Pages a tile drawn before the last change was shown on this frame (its new one not landed yet).
    private val staleShown = java.util.BitSet()

    /** The generation a mark committed now waits for: one past the last swap asked for. */
    private fun nextGeneration(): Long {
        val now = pages?.generation ?: 0
        return max(max(now, setParagraphs.lastOrNull()?.generation ?: 0), max(waiting.lastOrNull()?.generation ?: 0, committed.lastOrNull()?.generation ?: 0)) + 1
    }

    /** Drops what's drawn for marks not yet rendered (a change that didn't go through, a dialog cancelled). */
    fun dropPending() {
        waiting.clear()
        setParagraphs.clear()
        dropCommitted()
        invalidate()
    }

    private fun cancelMark() {
        marking = false
        inkN = 0
        invalidate()
    }

    private fun addInk(x: Float, y: Float, pressure: Float) {
        if (ink.size < (inkN + 1) * 3) ink = ink.copyOf(ink.size * 2)
        ink[inkN * 3] = rawX(markPage, x, y)
        ink[inkN * 3 + 1] = rawY(markPage, x, y)
        ink[inkN * 3 + 2] = pressure
        inkN++
    }

    /** A stylus's pressure (0..1); a finger or a mouse draws at full width. */
    private fun pressure(e: MotionEvent, i: Int) = if (e.getToolType(0) == MotionEvent.TOOL_TYPE_STYLUS) i.let { if (it < 0) e.pressure else e.getHistoricalPressure(it) }.coerceIn(0.1f, 1f) else 1f

    /** The tool's gesture: true while one finger marks. */
    private fun markGesture(e: MotionEvent): Boolean {
        if (tool == TOOL_NONE) return false
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val hit = pageAt(e.x, e.y) ?: return false
                marking = true
                markPage = hit.first
                markTool = tool
                downX = e.x
                downY = e.y
                inkN = 0
                if (markTool == TOOL_INK) addInk(e.x, e.y, pressure(e, -1))
                shape[0] = hit.second
                shape[1] = hit.third
                shape[2] = hit.second
                shape[3] = hit.third
                invalidate()
                return true
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                // A second finger: it's a pinch or a pan, not a mark.
                if (marking) cancelMark()
                return false
            }
            MotionEvent.ACTION_MOVE -> {
                if (!marking) return false
                if (markTool == TOOL_INK) {
                    for (h in 0 until e.historySize) addInk(e.getHistoricalX(h), e.getHistoricalY(h), pressure(e, h))
                    addInk(e.x, e.y, pressure(e, -1))
                } else {
                    shape[2] = rawX(markPage, e.x, e.y)
                    shape[3] = rawY(markPage, e.x, e.y)
                }
                invalidate()
                return true
            }
            MotionEvent.ACTION_UP -> {
                if (!marking) return false
                marking = false
                val tap = hypot(e.x - downX, e.y - downY) < 8 * density
                when (markTool) {
                    TOOL_INK -> if (inkN > 0) {
                        val pts = ink.copyOf(inkN * 3)
                        waiting += Pending(markPage, TOOL_INK, pts, inkN, toolColor, toolWidth, nextGeneration())
                        listener?.onInk(markPage, pts)
                    }
                    TOOL_NOTE -> listener?.onShape(markPage, TOOL_NOTE, shape[0], shape[1], shape[0], shape[1])
                    else -> {
                        if (markTool == TOOL_TEXT) {
                            // Typed where it sits: a tap's caret there, growing; a drag's width.
                            startTextBox(markPage, shape[0], shape[1], if (tap) null else shape[2])
                        } else if (!tap) {
                            waiting += Pending(markPage, markTool, shape.copyOf(), 2, toolColor, toolWidth, nextGeneration())
                            listener?.onShape(markPage, markTool, shape[0], shape[1], shape[2], shape[3])
                        } else {
                            // A tap with a rectangle or an arrow: the annotation there, to change it.
                            listener?.onPageTap(markPage, shape[0], shape[1]) {}
                        }
                    }
                }
                inkN = 0
                invalidate()
                return true
            }
            MotionEvent.ACTION_CANCEL -> {
                val was = marking
                cancelMark()
                return was
            }
        }
        return marking
    }

    /** Draws the live mark and the committed ones still waiting for their rendering. */
    private fun drawMarks(canvas: Canvas) {
        val p = pages
        if (p != null && waiting.isNotEmpty()) {
            var i = waiting.size - 1
            while (i >= 0) {
                val m = waiting[i]
                if (p.generation >= m.generation && !staleShown.get(m.page)) waiting.removeAt(i) else drawMark(canvas, m.page, m.tool, m.points, m.n, m.color, m.width)
                i--
            }
        }
        if (marking) {
            if (markTool == TOOL_INK) drawMark(canvas, markPage, TOOL_INK, ink, inkN, toolColor, toolWidth)
            else if (markTool != TOOL_NOTE) drawMark(canvas, markPage, markTool, shape, 2, toolColor, toolWidth)
        }
    }

    private fun drawMark(canvas: Canvas, page: Int, kind: Int, pts: FloatArray, n: Int, color: Int, width: Float) {
        if (page !in sizes.indices) return
        val left = pageLeft(page)
        val top = pageTop(page)
        savePage(canvas, page, left, top)
        markPaint.color = pages?.editorInk(color) ?: color
        markPaint.strokeWidth = max(1f, width * scale)
        when (kind) {
            TOOL_INK -> {
                if (n == 1) {
                    markPaint.style = Paint.Style.FILL
                    canvas.drawCircle(left + pts[0] * scale, top + pts[1] * scale, markPaint.strokeWidth / 2, markPaint)
                    markPaint.style = Paint.Style.STROKE
                }
                for (j in 1 until n) {
                    markPaint.strokeWidth = max(1f, width * scale * (pts[j * 3 - 1] + pts[j * 3 + 2]) / 2)
                    canvas.drawLine(left + pts[j * 3 - 3] * scale, top + pts[j * 3 - 2] * scale, left + pts[j * 3] * scale, top + pts[j * 3 + 1] * scale, markPaint)
                }
            }
            TOOL_ARROW -> {
                val x0 = left + pts[0] * scale
                val y0 = top + pts[1] * scale
                val x1 = left + pts[2] * scale
                val y1 = top + pts[3] * scale
                canvas.drawLine(x0, y0, x1, y1, markPaint)
                val len = hypot(x1 - x0, y1 - y0)
                if (len > 1f) {
                    val head = max(markPaint.strokeWidth * 4, 10 * scale)
                    val ux = (x1 - x0) / len
                    val uy = (y1 - y0) / len
                    canvas.drawLine(x1, y1, x1 - head * (ux * 0.87f - uy * 0.5f), y1 - head * (uy * 0.87f + ux * 0.5f), markPaint)
                    canvas.drawLine(x1, y1, x1 - head * (ux * 0.87f + uy * 0.5f), y1 - head * (uy * 0.87f - ux * 0.5f), markPaint)
                }
            }
            else -> canvas.drawRect(left + min(pts[0], pts[2]) * scale, top + min(pts[1], pts[3]) * scale, left + max(pts[0], pts[2]) * scale, top + max(pts[1], pts[3]) * scale, markPaint)
        }
        canvas.restore()
    }

    // A selected annotation: dragged inside to move it, by a corner to resize it.
    private var annotDrag = 0 // 1: moving; 2-5: the corner held (top left, top right, bottom left, bottom right)
    private var movedTo: FloatArray? = null // where it was dropped, drawn there until its new state comes back
    private val dragRect = FloatArray(4)
    private val framePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }
    private val knobPaint = Paint(Paint.ANTI_ALIAS_FLAG)
    /** The selected stamp's round handle held: degrees turned so far (every 15), and the angle the drag began at. */
    private var turnedBy = 0f
    private var turnFrom = 0f

    /** The frame's colour (the accent), set with the others. */
    var frameColor = Color.BLUE
        set(v) {
            field = v
            framePaint.color = v
        }

    /** The danger colour: a text box's frame while its text can't be set. */
    var dangerColor = Color.RED

    private val annotDelta = FloatArray(2)

    private fun annotGesture(e: MotionEvent): Boolean {
        val a = selectedAnnot ?: return false
        if (a.page !in sizes.indices) return false
        val r = movedTo ?: a.rect
        val mx = (r[0] + r[2]) / 2
        val my = (r[1] + r[3]) / 2
        val cx = viewX(a.page, mx, my)
        val cy = viewY(a.page, mx, my)
        val turnYPage = r[3] + TURN_REACH * density / scale
        val turnX = viewX(a.page, mx, turnYPage)
        val turnY = viewY(a.page, mx, turnYPage)
        val c00x = viewX(a.page, r[0], r[1]); val c00y = viewY(a.page, r[0], r[1])
        val c10x = viewX(a.page, r[2], r[1]); val c10y = viewY(a.page, r[2], r[1])
        val c01x = viewX(a.page, r[0], r[3]); val c01y = viewY(a.page, r[0], r[3])
        val c11x = viewX(a.page, r[2], r[3]); val c11y = viewY(a.page, r[2], r[3])
        val minX = min(min(c00x, c10x), min(c01x, c11x))
        val maxX = max(max(c00x, c10x), max(c01x, c11x))
        val minY = min(min(c00y, c10y), min(c01y, c11y))
        val maxY = max(max(c00y, c10y), max(c01y, c11y))
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val slop = 24 * density
                annotDrag = when {
                    a.turnable && hypot(e.x - turnX, e.y - turnY) < slop -> 6
                    a.resizable && hypot(e.x - c00x, e.y - c00y) < slop -> 2
                    a.resizable && hypot(e.x - c10x, e.y - c10y) < slop -> 3
                    a.resizable && hypot(e.x - c01x, e.y - c01y) < slop -> 4
                    a.resizable && hypot(e.x - c11x, e.y - c11y) < slop -> 5
                    a.movable && e.x in minX - slop / 3..maxX + slop / 3 && e.y in minY - slop / 3..maxY + slop / 3 -> 1
                    else -> 0
                }
                if (annotDrag == 0) return false
                downX = e.x
                downY = e.y
                r.copyInto(dragRect)
                turnedBy = 0f
                turnFrom = Math.toDegrees(atan2((e.y - cy).toDouble(), (e.x - cx).toDouble())).toFloat()
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                if (annotDrag == 0) return false
                if (annotDrag == 6) {
                    val now = Math.toDegrees(atan2((e.y - cy).toDouble(), (e.x - cx).toDouble())).toFloat()
                    turnedBy = Math.round((now - turnFrom) / 15f) * 15f
                    invalidate()
                    return true
                }
                viewDeltaToPage(e.x - downX, e.y - downY, annotDelta)
                val dx = annotDelta[0]
                val dy = annotDelta[1]
                when (annotDrag) {
                    1 -> {
                        dragRect[0] = r[0] + dx
                        dragRect[1] = r[1] + dy
                        dragRect[2] = r[2] + dx
                        dragRect[3] = r[3] + dy
                    }
                    2 -> { dragRect[0] = r[0] + dx; dragRect[1] = r[1] + dy }
                    3 -> { dragRect[2] = r[2] + dx; dragRect[1] = r[1] + dy }
                    4 -> { dragRect[0] = r[0] + dx; dragRect[3] = r[3] + dy }
                    5 -> { dragRect[2] = r[2] + dx; dragRect[3] = r[3] + dy }
                }
                if (annotDrag >= 2 && a.kind == Edit.TEXT_BOX) sizeDrag(a)
                if (annotDrag >= 2 && (a.kind == Edit.SIGNATURE || a.kind == Edit.IMAGE || a.kind == Edit.STAMP)) {
                    // A signature, a stamp or an image keeps its shape: the height follows the width, from the corner held still.
                    val h = abs(dragRect[2] - dragRect[0]) * (r[3] - r[1]) / max(1e-3f, r[2] - r[0])
                    if (annotDrag <= 3) dragRect[1] = dragRect[3] - h else dragRect[3] = dragRect[1] + h
                }
                invalidate()
                return true
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (annotDrag == 0) return false
                if (annotDrag == 6) {
                    annotDrag = 0
                    if (e.actionMasked == MotionEvent.ACTION_UP && turnedBy != 0f) listener?.onAnnotTurned(a, turnedBy)
                    turnedBy = 0f
                    invalidate()
                    return true
                }
                val moved = hypot(e.x - downX, e.y - downY) > 4 * density && e.actionMasked == MotionEvent.ACTION_UP
                val to = dragged()
                if (moved) keepDragged(a, to)
                annotDrag = 0
                if (moved) {
                    movedTo = to
                    listener?.onAnnotMoved(a, to)
                } else if (e.actionMasked == MotionEvent.ACTION_UP) {
                    // Let go where it was pressed (on it or a corner of a small one): a tap.
                    listener?.onAnnotTap(a, rawX(a.page, e.x, e.y), rawY(a.page, e.x, e.y))
                }
                invalidate()
                return true
            }
        }
        return annotDrag != 0
    }

    private fun drawKnob(canvas: Canvas, x: Float, y: Float, r: Float) {
        canvas.drawCircle(x, y, r, knobPaint)
        canvas.drawCircle(x, y, r, framePaint)
    }

    private fun drawAnnotFrame(canvas: Canvas) {
        val a = selectedAnnot ?: return
        if (a.page !in sizes.indices) return
        val r = if (annotDrag != 0) dragged() else movedTo ?: a.rect
        val left = pageLeft(a.page)
        val top = pageTop(a.page)
        savePage(canvas, a.page, left, top)
        val pad = 3 * density
        val x0 = left + min(r[0], r[2]) * scale - pad
        val y0 = top + min(r[1], r[3]) * scale - pad
        val x1 = left + max(r[0], r[2]) * scale + pad
        val y1 = top + max(r[1], r[3]) * scale + pad
        framePaint.strokeWidth = 1.5f * density
        if (annotDrag == 6) {
            // Turning: the frame as it'll stand.
            canvas.save()
            canvas.rotate(turnedBy, (x0 + x1) / 2, (y0 + y1) / 2)
            canvas.drawRect(x0, y0, x1, y1, framePaint)
            canvas.restore()
        } else {
            canvas.drawRect(x0, y0, x1, y1, framePaint)
        }
        if (a.turnable && annotDrag != 6) {
            // A stamp's round handle below it, on a stem.
            val kx = (x0 + x1) / 2
            val ky = y1 - pad + TURN_REACH * density
            canvas.drawLine(kx, y1, kx, ky - 8 * density, framePaint)
            knobPaint.color = Color.WHITE
            drawKnob(canvas, kx, ky, 8 * density)
        }
        if (a.resizable && annotDrag != 6) {
            val k = 5 * density
            knobPaint.color = Color.WHITE
            drawKnob(canvas, x0, y0, k)
            drawKnob(canvas, x1, y0, k)
            drawKnob(canvas, x0, y1, k)
            drawKnob(canvas, x1, y1, k)
        }
        canvas.restore()
    }

    // ---- Forms ----
    //
    // The document's form fields, a page's list asked of the app once the page shows (and again
    // after each change), washed in the accent where they can be filled. A tap on a check box,
    // radio button, text or choice field is the app's at once, on the finger's lift (no wait for a
    // second tap; no zoom on a double one); a signature field's comes after an annotation there
    // had its chance (a signature placed on it is picked instead).

    private val fieldsByPage = SparseArray<List<Field>>()
    // The touch a field took on its lift (by its down time): its later single- or double-tap isn't
    // the page's, wherever the field has moved to since (zoomed onto).
    private var fieldTouch = -1L
    private val fieldsAsked = java.util.BitSet()
    private val washPaint = Paint()
    private val ringPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }

    /** Whether the document's fields are asked for and filled (an edit session is on). */
    var forms = false
        set(v) {
            if (field == v) return
            field = v
            invalidate()
        }

    /** The field being filled (ringed), or null. */
    var focusedField: Field? = null
        set(v) {
            if (field === v) return
            field = v
            invalidate()
        }

    /** The fields' wash and the focused one's ring: the accent. */
    fun setFieldColor(accent: Int) {
        washPaint.color = (accent and 0xFFFFFF) or (26 shl 24) // 10%, as the desktop washes them
        ringPaint.color = accent
    }

    /** [page]'s fields as filled now (the app's answer to Listener.onFieldsWanted). */
    fun setFields(page: Int, fields: List<Field>) {
        fieldsByPage.put(page, fields)
        val f = focusedField
        if (f != null && f.page == page) focusedField = fields.firstOrNull { it.widget == f.widget } ?: f
        invalidate()
    }

    /** After a change: every page's fields are asked for again (the ones shown stay until then). */
    fun refreshFields() {
        fieldsAsked.clear()
        invalidate()
    }

    /**
     * The text field [step] away from [from] in the form's order (page by page, each page's in
     * its order), among the pages read so far; null at either end.
     */
    fun nearField(from: Field, step: Int): Field? {
        val order = ArrayList<Field>()
        fieldsByPage.forEach { _, list -> for (f in list) if (f.fillable && f.kind == Edit.FIELD_TEXT) order += f }
        val i = order.indexOfFirst { it.widget == from.widget }
        return if (i < 0) null else order.getOrNull(i + step)
    }

    /** The text field named [name] (a script's SetFocus), among the pages read; null when it's on none of them. */
    fun fieldNamed(name: String): Field? {
        fieldsByPage.forEach { _, list -> list.firstOrNull { it.name == name && it.fillable && it.kind == Edit.FIELD_TEXT }?.let { return it } }
        return null
    }

    /** The visible pages' fields not yet asked for: asked (from onDraw: the app answers later). */
    private fun askFields() {
        if (!forms) return
        for (i in visFirst..visLast) {
            if (fieldsAsked.get(i)) continue
            fieldsAsked.set(i)
            listener?.onFieldsWanted(i)
        }
    }

    /** Push buttons take taps: while the document's scripts run (their action is a script's to run). */


    /**
     * The fillable field under a page point, the topmost; a signature field only when [signature]. Hidden and not-shown
     * widgets take none. With [near], one within touchTarget's 48 dp (in page points at this zoom) takes it too.
     */
    private fun fieldAt(page: Int, x: Float, y: Float, signature: Boolean, near: Boolean = true): Field? {
        if (!forms || tool != TOOL_NONE) return null
        val list = fieldsByPage.get(page) ?: return null
        return touchTarget(list.asReversed(), x, y, if (near) 48 * density / scale else 0f) { f, r ->
            f.rect.copyInto(r)
            (f.fillable || f.pushButton && !f.readOnly && f.shown) && (f.kind == Edit.FIELD_SIGNATURE) == signature
        }
    }

    /** The field a tap takes: one it's on, else one within 48 dp unless a link or a clip's badge is right under it. */
    private fun fieldAt(e: MotionEvent): Field? {
        // The page nearest: a widget at a page's edge takes a tap just past it, in the gap.
        val (page, px, py) = pageNear(e.x, e.y) ?: return null
        fieldAt(page, px, py, false, near = false)?.let { return it }
        if (linkAt(page, px, py, near = false) != null || mediaAt(e.x, e.y)?.let { (p, m) -> mediaBox(p, m, rf).contains(e.x, e.y) } == true) return null
        return fieldAt(page, px, py, false)
    }

    /** The link under a page point, the first; with [near], one within touchTarget's 48 dp takes it too. */
    private fun linkAt(page: Int, x: Float, y: Float, near: Boolean): Link? {
        val list = pages?.linksNow(page) ?: return null
        return touchTarget(list, x, y, if (near) 48 * density / scale else 0f) { l, r ->
            r[0] = l.left; r[1] = l.top; r[2] = l.right; r[3] = l.bottom
            true
        }
    }

    private fun drawFields(canvas: Canvas, page: Int, left: Float, top: Float) {
        if (!forms || tool != TOOL_NONE) return
        drawPatches(canvas, page, left, top)
        fieldsByPage.get(page)?.let { washFields(canvas, page, it, left, top) }
        drawCommitted(canvas, page, left, top)
    }

    private fun washFields(canvas: Canvas, page: Int, list: List<Field>, left: Float, top: Float) {
        val focus = focusedField
        for (i in list.indices) {
            val f = list[i]
            if (!f.fillable) continue
            rf.set(left + f.rect[0] * scale, top + f.rect[1] * scale, left + f.rect[2] * scale, top + f.rect[3] * scale)
            canvas.drawRect(rf, washPaint)
            if (focus != null && focus.widget == f.widget && focus.page == page) {
                ringPaint.strokeWidth = 2 * density
                canvas.drawRect(rf, ringPaint)
            }
        }
    }

    /** The point of [page] (page space) in the middle of what shows of it, between the chrome and the view's bottom. */
    fun visibleMiddle(page: Int): FloatArray? {
        if (page !in sizes.indices || width == 0) return null
        val y = (padTop + height - padBottom) / 2f
        val u = ((width / 2f - pageLeft(page)) / scale).coerceIn(0f, dispWidth(page))
        val v = ((y - pageTop(page)) / scale).coerceIn(0f, dispHeight(page))
        val px = when (viewRotation) {
            90 -> v
            180 -> sizes[page].width - u
            270 -> sizes[page].width - v
            else -> u
        }
        val py = when (viewRotation) {
            90 -> sizes[page].height - u
            180 -> sizes[page].height - v
            270 -> u
            else -> v
        }
        return floatArrayOf(px, py)
    }

    /**
     * Scrolls the least that shows [rect] (page space) of [page] between the chrome and [bottom]
     * pixels off the view's bottom (a keyboard, the bar over it, a pill).
     */
    fun reveal(page: Int, rect: FloatArray, bottom: Int) {
        // Zooming onto a field: it's revealed where the zoom ends.
        revealBelow = bottom
        if (zoomAnim != null) return
        if (page !in sizes.indices || width == 0) return
        val m = 12 * density
        viewRectOf(page, rect, rf)
        val high = rf.top
        val low = rf.bottom
        val edge = padTop + m
        val left = rf.left
        val right = rf.right
        val dy = when {
            low > height - bottom - m -> min(low - (height - bottom - m), high - edge)
            high < edge -> high - edge
            else -> 0f
        }
        val dx = when {
            right > width - m -> min(right - width + m, left - m)
            left < m -> left - m
            else -> 0f
        }
        if (dx != 0f || dy != 0f) {
            scroller.forceFinished(true)
            scrollByPx(dx, dy)
            invalidate()
        }
    }

    // ---- Typing in a field ----
    //
    // A text field is typed where it is: an EditText (the system's cursor, handles, suggestions,
    // voice and composition) laid over the field's box at the field's size, alignment and colour,
    // following the page as it scrolls and zooms (scaled with it, laid out again once it settles).
    // Under it, the field's box as the page is without annotations (no old value showing through),
    // then the wash. Its words, once put in, are drawn on there until the field's new tiles land,
    // then go in that same frame. A field whose text would be small on screen is zoomed onto.

    /** The text box a field is typed in: the app puts it over this view (a sibling above it). */
    val fieldEditor: EditText by lazy { makeEditor() }

    private var editing: Field? = null
    // The editor's text set here, not typed: no keystroke script hears it.
    private var quietText = false
    private var editScale = 1f // the scale the editor is laid out at
    private var editShown = false
    private var rebasing = false

    /** A field's box as the page is under it (no annotations), at [scale] pixels a point from [x], [y]. */
    private class Patch(val bitmap: Bitmap, val x: Int, val y: Int, val scale: Float)
    private var patch: Patch? = null

    /** Words put in, drawn over their patch until the field's new tiles land ([generation]). */
    private class Committed(val page: Int, val widget: Long, val rect: FloatArray, val patch: Patch?, val text: Bitmap, val textScale: Float, val generation: Long)
    private val committed = ArrayList<Committed>()
    private val patchPaint = Paint(Paint.FILTER_BITMAP_FLAG)
    private var zoomAnim: ValueAnimator? = null
    private var revealBelow = 0

    private fun makeEditor() = EditText(context).apply {
        background = null
        includeFontPadding = false
        typeface = Typeface.SANS_SERIF
        pivotX = 0f
        pivotY = 0f
        alpha = 0f
        visibility = INVISIBLE
        isFocusable = false
        setOnEditorActionListener { _, action, _ ->
            when (action) {
                EditorInfo.IME_ACTION_NEXT -> listener?.onFieldStep(1)
                EditorInfo.IME_ACTION_DONE -> listener?.onFieldDone()
                else -> return@setOnEditorActionListener false
            }
            true
        }
        addTextChangedListener(object : TextWatcher {
            private var before = ""

            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {
                val composing = (s as? Editable)?.let { BaseInputConnection.getComposingSpanStart(it) } ?: -1
                if (composing < 0) before = s?.toString().orEmpty()
            }

            override fun onTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}

            override fun afterTextChanged(s: Editable?) {
                val f = editing ?: return
                if (quietText || s == null || BaseInputConnection.getComposingSpanStart(s) >= 0) return
                val now = s.toString()
                if (now != before) listener?.onFieldTyped(f, before, now)
                before = now
            }
        })
    }

    /** What's typed in the field now (null: none is), without ending it. */
    fun editingText(): String? = editing?.let { fieldEditor.text?.toString().orEmpty() }

    /** The field's keystroke script left [text] where [expected] was typed: shown instead (unless more was typed since). */
    fun putEditingText(f: Field, expected: String, text: String) {
        val e = fieldEditor
        if (editing?.widget != f.widget || e.text?.toString() != expected) return
        quietText = true
        e.setText(text)
        e.setSelection(e.length())
        quietText = false
    }

    /** The field typed in put back as it was (its error's Cancel), before it ends. */
    fun revertEditing() {
        val f = editing ?: return
        quietText = true
        fieldEditor.setText(f.value)
        quietText = false
    }

    /**
     * What the field typed in's scripts refused, said under it until it's changed or put back: its outline and the words
     * in the danger colour after the warning circle ([errorIcon]), on [errorBackground] so they read over the page.
     */
    var fieldError: String? = null
        @Suppress("DEPRECATION") // announceForAccessibility: drawn on the canvas, the words have no view of their own to be a live region.
        set(v) {
            if (field == v) return
            field = v
            if (v != null) announceForAccessibility(v)
            invalidate()
        }
    var errorIcon: Drawable? = null
    var errorBackground = Color.WHITE
    private val errorText = TextPaint(Paint.ANTI_ALIAS_FLAG)
    private val errorFill = Paint(Paint.ANTI_ALIAS_FLAG)
    private val errorRing = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }
    private val errorBox = RectF()

    private fun drawFieldError(canvas: Canvas) {
        val words = fieldError ?: return
        val f = editing ?: return
        if (f.page !in sizes.indices) return
        viewRectOf(f.page, f.rect, rf)
        errorRing.color = dangerColor
        errorRing.strokeWidth = 2 * density
        canvas.drawRect(rf, errorRing)
        val pad = 8 * density
        val icon = 16 * density
        val gap = 6 * density
        val w = max(rf.width(), 240 * density).coerceAtMost(width - 2 * margin)
        errorText.color = dangerColor
        errorText.textSize = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 14f, resources.displayMetrics)
        val layout = StaticLayout.Builder.obtain(words, 0, words.length, errorText, max(1, (w - 2 * pad - icon - gap).roundToInt())).build()
        val x = rf.left.coerceIn(margin, max(margin, width - margin - w))
        // Under the field; over it instead where under would hide another of the page's fields (a check box right below)
        // and over hides none and stays under the top bar. Never over the field itself.
        val h = layout.height + 2 * pad
        var y = rf.bottom + 4 * density
        if (coversField(f, x, y, w, h)) {
            val above = rf.top - 4 * density - h
            if (above >= padTop && !coversField(f, x, above, w, h)) y = above
        }
        errorBox.set(x, y, x + w, y + h)
        errorFill.color = errorBackground
        canvas.drawRoundRect(errorBox, 8 * density, 8 * density, errorFill)
        errorIcon?.let { d ->
            // On the first line's middle.
            val cy = y + pad + layout.getLineBaseline(0) - errorText.textSize * 0.35f
            d.setBounds(x.roundToInt() + pad.roundToInt(), (cy - icon / 2).roundToInt(), (x + pad + icon).roundToInt(), (cy + icon / 2).roundToInt())
            d.setTint(dangerColor)
            d.draw(canvas)
        }
        canvas.save()
        canvas.translate(x + pad + icon + gap, y + pad)
        layout.draw(canvas)
        canvas.restore()
    }

    /** Whether a box at ([x], [y]), [w] by [h] in the view, would cover any of [f]'s page's other fields shown. */
    private fun coversField(f: Field, x: Float, y: Float, w: Float, h: Float): Boolean {
        val list = fieldsByPage.get(f.page) ?: return false
        return list.any { o ->
            if (o.widget == f.widget || !o.shown) return@any false
            val r = viewRectOf(f.page, o.rect, RectF())
            r.left < x + w && r.right > x && r.top < y + h && r.bottom > y
        }
    }

    /** The size [f]'s text is drawn at, in points: its /DA's, else as its appearance fits it to the box. */
    private fun fontPt(f: Field): Float {
        val h = f.rect[3] - f.rect[1]
        return when {
            f.fontSize > 0f -> f.fontSize
            f.multiline -> min(12f, max(4f, h - 2 * FIELD_PAD))
            else -> ((h - 2 * FIELD_PAD) * 0.85f).coerceIn(4f, 12f)
        }
    }

    /**
     * Starts typing in text field [f] (its words, the keyboard), its action Next when [hasNext]
     * else Done; zoomed onto when its text would be under about 14 sp on screen.
     */
    fun editField(f: Field, hasNext: Boolean) {
        val e = fieldEditor
        editing = f
        focusedField = f
        editShown = f.value.isEmpty() // nothing under it to hide: shown at once
        patch = null
        e.apply {
            isFocusable = true
            isFocusableInTouchMode = true
            setSingleLine(!f.multiline)
            inputType = when {
                f.password -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
                f.multiline -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
                else -> InputType.TYPE_CLASS_TEXT
            }
            imeOptions = (if (f.multiline) EditorInfo.IME_ACTION_NONE else if (hasNext) EditorInfo.IME_ACTION_NEXT else EditorInfo.IME_ACTION_DONE) or
                EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN
            filters = if (f.maxLen > 0) arrayOf(InputFilter.LengthFilter(f.maxLen)) else arrayOf()
            gravity = (if (f.multiline) Gravity.TOP else Gravity.CENTER_VERTICAL) or when (f.align) {
                1 -> Gravity.CENTER_HORIZONTAL
                2 -> Gravity.RIGHT
                else -> Gravity.LEFT
            }
            setTextColor(pages?.editorInk(f.color) ?: f.color)
            highlightColor = (ringPaint.color and 0xFFFFFF) or (0x55 shl 24)
            fontFeatureSettings = if (f.comb) "tnum" else null
            quietText = true
            setText(f.value)
            quietText = false
            setSelection(length())
            alpha = if (editShown) 1f else 0f
            visibility = VISIBLE
        }
        editScale = scale
        layoutEditor(f)
        requestPatch(f)
        e.requestFocus()
        val imm = context.getSystemService(InputMethodManager::class.java)
        // The keyboard reads the field's kind and action anew (one box moves from field to field).
        imm?.restartInput(e)
        e.post { imm?.showSoftInput(e, 0) }
        zoomOnto(f)
        invalidate()
    }

    /**
     * Ends typing in the field: its words when they changed (else null), drawn on over the field
     * until its new tiles land. [keepKeyboard] when another field is typed in next.
     */
    fun finishEditing(keepKeyboard: Boolean): String? {
        val f = editing ?: return null
        val e = fieldEditor
        editing = null
        fieldError = null
        e.text?.let { BaseInputConnection.removeComposingSpans(it) }
        val text = e.text?.toString().orEmpty()
        val changed = text != f.value
        if (changed) snapshot()?.let { committed += Committed(f.page, f.widget, f.rect, patch, it, editScale, nextGeneration()) }
        patch = null
        e.alpha = 0f
        if (!keepKeyboard) {
            // The window's own request (the input method's would be ignored once its view has moved on).
            ViewCompat.getWindowInsetsController(e)?.hide(WindowInsetsCompat.Type.ime())
            e.isFocusable = false
            e.visibility = INVISIBLE
            // The pages take the focus back (they're no text editor): the keyboard lets the box go,
            // and a key pressed later doesn't bring it up again.
            isFocusableInTouchMode = true
            defaultFocusHighlightEnabled = false
            requestFocus()
        }
        invalidate()
        return if (changed) text else null
    }

    /** The words as they show (no cursor, selection or composition underline), at the editor's size. */
    private fun snapshot(): Bitmap? {
        val e = fieldEditor
        if (e.width <= 0 || e.height <= 0) return null
        val bmp = createBitmap(e.width, e.height)
        val end = e.length()
        e.setSelection(end)
        e.isCursorVisible = false
        e.draw(Canvas(bmp))
        e.isCursorVisible = true
        return bmp
    }

    /** The editor laid out at [editScale]: the field's box, its text's size and padding (a comb's cells spaced). */
    private fun layoutEditor(f: Field) {
        val e = fieldEditor
        val s = editScale
        val w = max(1, ((f.rect[2] - f.rect[0]) * s).roundToInt())
        val h = max(1, ((f.rect[3] - f.rect[1]) * s).roundToInt())
        e.layoutParams = (e.layoutParams ?: ViewGroup.LayoutParams(w, h)).also {
            it.width = w
            it.height = h
        }
        val px = fontPt(f) * s
        e.setTextSize(TypedValue.COMPLEX_UNIT_PX, px)
        val pad = (FIELD_PAD * s).roundToInt()
        if (f.comb && f.maxLen > 0) {
            // One character a cell: figures are all as wide, spaced to the cell's width from its middle.
            e.letterSpacing = 0f
            val cell = w.toFloat() / f.maxLen
            val glyph = e.paint.measureText("0")
            e.letterSpacing = max(0f, (cell - glyph) / px)
            e.setPadding(max(0, ((cell - glyph) / 2).roundToInt()), 0, 0, 0)
        } else {
            e.letterSpacing = 0f
            e.setPadding(pad, if (f.multiline) pad else 0, pad, if (f.multiline) pad else 0)
        }
        if (f.multiline) e.setLineHeight(max(1, (px * 1.15f).roundToInt()))
    }

    /** [f]'s box as the page is without annotations, at the scale now (at most [PATCH_MAX] pixels a side). */
    private fun requestPatch(f: Field) {
        val p = pages ?: return
        if (f.page !in sizes.indices) return
        val ps = min(scale, PATCH_MAX / max(1f, max(f.rect[2] - f.rect[0], f.rect[3] - f.rect[1])))
        val pw = ceil(sizes[f.page].width * ps).toInt()
        val ph = ceil(sizes[f.page].height * ps).toInt()
        val x = floor(f.rect[0] * ps).toInt().coerceIn(0, max(0, pw - 1))
        val y = floor(f.rect[1] * ps).toInt().coerceIn(0, max(0, ph - 1))
        val w = (ceil(f.rect[2] * ps).toInt() - x).coerceIn(1, max(1, pw - x))
        val h = (ceil(f.rect[3] * ps).toInt() - y).coerceIn(1, max(1, ph - y))
        p.renderBare(f.page, ps, x, y, w, h) { bmp ->
            if (editing?.widget != f.widget) return@renderBare
            if (bmp != null) patch = Patch(bmp, x, y, ps)
            // Shown with the patch under it, in the frame it lands (or as it is, if it couldn't be drawn).
            editShown = true
            invalidate()
        }
    }

    private fun drawPatch(canvas: Canvas, pt: Patch, left: Float, top: Float) {
        val k = scale / pt.scale
        rf.set(left + pt.x * k, top + pt.y * k, left + (pt.x + pt.bitmap.width) * k, top + (pt.y + pt.bitmap.height) * k)
        canvas.drawBitmap(pt.bitmap, null, rf, patchPaint)
    }

    /** Under the wash: the patches of the field typed in and of those put in but not yet redrawn. */
    private fun drawPatches(canvas: Canvas, page: Int, left: Float, top: Float) {
        val e = editing
        if (e != null && e.page == page && editShown) patch?.let { drawPatch(canvas, it, left, top) }
        if (committed.isEmpty()) return
        val p = pages ?: return
        var i = committed.size - 1
        while (i >= 0) {
            val c = committed[i]
            // Gone in the frame the field's new tiles are all there (the change swapped in, none stale here).
            if (c.page == page && p.generation >= c.generation && !staleShown.get(page)) committed.removeAt(i)
            else if (c.page == page) c.patch?.let { drawPatch(canvas, it, left, top) }
            i--
        }
    }

    /** Over the wash: the words put in, until their tiles land. */
    private fun drawCommitted(canvas: Canvas, page: Int, left: Float, top: Float) {
        for (c in committed) {
            if (c.page != page) continue
            val k = scale / c.textScale
            rf.set(left + c.rect[0] * scale, top + c.rect[1] * scale, left + c.rect[0] * scale + c.text.width * k, top + c.rect[1] * scale + c.text.height * k)
            canvas.drawBitmap(c.text, null, rf, patchPaint)
        }
    }

    /** Puts the editor over its field, as the page is this frame; laid out again once a zoom settles. */
    private fun placeEditor() {
        val f = editing ?: return
        if (f.page !in sizes.indices) return
        val e = fieldEditor
        val k = scale / editScale
        e.scaleX = k
        e.scaleY = k
        e.pivotX = 0f
        e.pivotY = 0f
        e.rotation = viewRotation.toFloat()
        e.translationX = viewX(f.page, f.rect[0], f.rect[1])
        e.translationY = viewY(f.page, f.rect[0], f.rect[1])
        if (editShown && e.alpha == 0f) e.alpha = 1f
        if (!pinching && zoomAnim == null && !rebasing && abs(k - 1f) > 0.02f) {
            rebasing = true
            // Outside this frame: laid out at the new scale before the next draws it.
            post {
                rebasing = false
                val now = editing ?: return@post
                editScale = scale
                layoutEditor(now)
                requestPatch(now)
                invalidate()
            }
        }
    }

    /**
     * When [f]'s text would be under about 14 sp on screen: zooms (the approved motion: the pages
     * move to their new places) until it's about 16 sp, the field whole across the view, a fifth
     * of the way down what shows. Input during it stops it where it is.
     */
    private fun zoomOnto(f: Field) = zoomOnto(f.page, f.rect, fontPt(f)) { editing?.let { reveal(it.page, it.rect, revealBelow) } }

    /** As [zoomOnto] a field: [rect] of [page], its text [pt] points; [landed] when the zoom ends. */
    private fun zoomOnto(page: Int, rect: FloatArray, pt: Float, landed: () -> Unit) {
        if (page !in sizes.indices || width == 0) return
        val px = pt * scale
        val readable = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 14f, resources.displayMetrics)
        if (px >= readable) return
        val m = 16 * density
        val dr = dispLocal(page, rect, RectF())
        val fw = dr.width()
        val z1 = min(zoom * TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 16f, resources.displayMetrics) / px, (width - 2 * m) / (fw * fit)).coerceIn(zoom, 8f)
        if (z1 <= zoom * 1.01f) return
        val z0 = zoom
        val vr = viewRectOf(page, rect, RectF())
        val x0 = vr.left
        val y0 = vr.top
        val x1 = max(m, (width - fw * fit * z1) / 2)
        val y1 = padTop + (height - padTop - padBottom) / 5f
        scroller.forceFinished(true)
        zoomAnim?.cancel()
        zoomAnim = ValueAnimator.ofFloat(0f, 1f).apply {
            duration = FIELD_ZOOM_MS
            interpolator = DecelerateInterpolator(1.5f)
            addUpdateListener {
                val t = it.animatedValue as Float
                zoom = z0 + (z1 - z0) * t
                sx = contentWidth() / 2 + (lefts[page] + dr.left) * scale - (x0 + (x1 - x0) * t)
                sy = padTop + (tops[page] + dr.top) * scale - (y0 + (y1 - y0) * t)
                clamp()
                changed()
                invalidate()
            }
            addListener(object : AnimatorListenerAdapter() {
                override fun onAnimationEnd(a: Animator) {
                    if (zoomAnim !== a) return
                    zoomAnim = null
                    targetQ = levelQ()
                    landed()
                    invalidate()
                }
            })
            start()
        }
    }

    /** Drops the words put in that are drawn on (a change that didn't go through). */
    private fun dropCommitted() {
        committed.clear()
        invalidate()
    }

    // ---- A paragraph changed in place (Edit text) ----
    //
    // Drawn as the edit will set it: each keystroke's text set anew by the core a line at a time
    // (its glyphs on paper, the text below pushed in its place, transparent elsewhere), the caret
    // or the selection drawn from the core's carets, an EditText unseen taking the keys (the
    // system's keyboard, composition, voice). Set, the drawing stays until the page's new tiles
    // land, then goes in that same frame. Paragraphs let overlap what's below are marked until saved.

    /** What the paragraph as typed does, for the bar: too long for the room below ([overflow]), the font standing in for [substituted] characters its fonts lack (empty: none), [refused] (a character no font has), the caret's [line] of the block. */
    class ParagraphState(val text: String, val unchanged: Boolean, val overflow: Boolean, val substitute: String, val substituted: Int, val refused: Boolean, val line: Int)

    /** The text a paragraph is typed in, unseen: the app puts it over this view, as [fieldEditor]. */
    val paragraphEditor: EditText by lazy { makeParagraphEditor() }

    private class OpenParagraph(val block: TextBlock, val paragraph: Paragraph, val from: String, val line: Boolean, val onState: (ParagraphState) -> Unit) {
        var preview: ParagraphPreview? = null
        var refused = false
        var bitmap: Bitmap? = null
        var buffer: ByteBuffer? = null
        var area = FloatArray(4) // page space, what the bitmap covers
        var drawnAt = 0f // its pixels a point
    }
    private var para: OpenParagraph? = null

    /** Paragraphs set, drawn until the page's new tiles land ([generation]). */
    private class SetParagraph(val page: Int, val area: FloatArray, val bitmap: Bitmap, val generation: Long)
    private val setParagraphs = ArrayList<SetParagraph>()
    private val overlaps = ArrayList<Pair<Int, FloatArray>>()
    private val paraCaretPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { strokeWidth = 2 * density }
    private val outlinePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = 1.5f * density
    }
    private val overlapPaint = Paint(Paint.ANTI_ALIAS_FLAG)

    private fun makeParagraphEditor() = object : EditText(context) {
        override fun onSelectionChanged(selStart: Int, selEnd: Int) {
            super.onSelectionChanged(selStart, selEnd)
            this@PageView.para?.let { report(it) }
        }
    }.apply {
        background = null
        alpha = 0f
        visibility = INVISIBLE
        isFocusable = false
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        imeOptions = EditorInfo.IME_ACTION_DONE
        setOnEditorActionListener { _, action, _ ->
            if (action != EditorInfo.IME_ACTION_DONE) return@setOnEditorActionListener false
            listener?.onParagraphDone()
            true
        }
        addTextChangedListener(object : android.text.TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
            override fun afterTextChanged(s: android.text.Editable?) {
                val o = this@PageView.para ?: return
                repreview(o)
                report(o)
                invalidate()
            }
        })
    }

    /** Whether a paragraph is typed in. */
    val paragraphOpen get() = para != null

    /** The paragraph's text as typed now. */
    fun paragraphText(): String = paragraphEditor.text?.toString().orEmpty()

    /** What fits the paragraph's text as typed in the room below it (Paragraph.fit). */
    fun paragraphFit(): Pair<Float, Float>? = para?.paragraph?.fit(paragraphText())

    /** The paragraph drawn as Fit sets it at [fit] of its size, kept drawn (endParagraph) while that edit's page is drawn. */
    fun previewParagraphFit(fit: Float) {
        val o = para ?: return
        o.preview = o.paragraph.previewFit(paragraphText(), fit) ?: return
        redrawParagraph(o)
    }

    /** Pixels a point the pages show at now (a paragraph's glyphs are hinted for it). */
    fun pixelScale() = scale

    /** Starts typing in [block], opened as [paragraph] (this view closes it; a [line]: a run, Edit.openRun, its one line the block's), the caret nearest page point [at]; [onState] hears what the text as typed does. */
    fun startParagraph(block: TextBlock, paragraph: Paragraph, at: FloatArray, accent: Int, line: Boolean = false, onState: (ParagraphState) -> Unit) {
        endParagraph(false)
        outlinePaint.color = accent
        paraCaretPaint.color = accent
        val o = OpenParagraph(block, paragraph, paragraph.text, line, onState)
        val e = paragraphEditor
        e.setText(o.from)
        para = o
        repreview(o)
        e.isFocusable = true
        e.isFocusableInTouchMode = true
        e.visibility = VISIBLE
        e.requestFocus()
        e.setSelection(o.preview?.let { caretNear(it, at[0], at[1], block.size) }?.coerceIn(0, e.length()) ?: e.length())
        val imm = context.getSystemService(InputMethodManager::class.java)
        e.post { imm?.showSoftInput(e, 0) }
        report(o)
        invalidate()
    }

    /** The UTF-16 offset whose caret is nearest page point [x], [y]: on the line whose baseline is nearest, the nearest along it (of two in one place, a line's start, the later). */
    private fun caretNear(p: ParagraphPreview, x: Float, y: Float, size: Float): Int {
        var line = Float.NaN
        for (i in 0 until p.count) {
            val b = p.carets[2 * i + 1]
            if (line.isNaN() || abs(b - 0.3f * size - y) < abs(line - 0.3f * size - y)) line = b
        }
        var best = 0
        var d = Float.MAX_VALUE
        for (i in 0 until p.count) {
            if (abs(p.carets[2 * i + 1] - line) > 0.01f || abs(p.carets[2 * i] - x) > d) continue
            best = i
            d = abs(p.carets[2 * i] - x)
        }
        return best
    }

    /** The text as typed set anew (the last that could be set kept when it can't), and drawn. */
    private fun repreview(o: OpenParagraph) {
        val v = o.paragraph.preview(paragraphText())
        if (v != null) o.preview = v
        o.refused = v == null
        redrawParagraph(o)
    }

    /** The preview drawn at the scale the page shows at (at most 4096 pixels a side). */
    private fun redrawParagraph(o: OpenParagraph) {
        val v = o.preview ?: return
        val b = o.block.rect
        val r = v.rect
        val grown = r[2] > r[0]
        // A line is drawn on paper throughout: only a hair around it, not over the lines beside it.
        val (px, py) = if (o.line) 1f to 0.5f else 2f to 2f
        val area = floatArrayOf((if (grown) min(b[0], r[0]) else b[0]) - px, (if (grown) min(b[1], r[1]) else b[1]) - py, (if (grown) max(b[2], r[2]) else b[2]) + px, (if (grown) max(b[3], r[3]) else b[3]) + py)
        val k = min(scale, 4096f / max(area[2] - area[0], area[3] - area[1]))
        val w = ceil((area[2] - area[0]) * k).toInt()
        val h = ceil((area[3] - area[1]) * k).toInt()
        if (w <= 0 || h <= 0) return
        var bmp = o.bitmap
        if (bmp == null || bmp.width != w || bmp.height != h) {
            bmp = createBitmap(w, h)
            o.bitmap = bmp
            o.buffer = ByteBuffer.allocateDirect(w * h * 4)
        }
        val buf = o.buffer ?: return
        buf.clear()
        if (!o.paragraph.draw(k, area[0], area[1], w, h, buf, PageTheme(probe.themeBits))) return
        buf.rewind()
        bmp.copyPixelsFromBuffer(buf)
        o.area = area
        o.drawnAt = k
    }

    private fun report(o: OpenParagraph) {
        val v = o.preview
        val text = paragraphText()
        val at = paragraphEditor.selectionEnd.coerceAtLeast(0)
        val base = if (v != null && at < v.count) v.carets[2 * at + 1] else Float.NaN
        val line = o.block.lines.indexOfFirst { base >= it[1] && base <= it[3] + 0.5f }.coerceAtLeast(0)
        o.onState(ParagraphState(text, text == o.from, v?.overflow == true, v?.substitute.orEmpty(), v?.substituted ?: 0, o.refused, line))
        invalidate()
    }

    /** A tap in the paragraph typed in puts the caret there; false when it's elsewhere. */
    private fun paragraphTap(x: Float, y: Float): Boolean {
        val o = para ?: return false
        val v = o.preview ?: return false
        val page = o.block.page
        if (page !in sizes.indices) return false
        val px = rawX(page, x, y)
        val py = rawY(page, x, y)
        val a = o.area
        if (px < a[0] || px > a[2] || py < a[1] || py > a[3]) return false
        val e = paragraphEditor
        e.setSelection(caretNear(v, px, py, o.block.size).coerceIn(0, e.length()))
        e.requestFocus()
        context.getSystemService(InputMethodManager::class.java)?.showSoftInput(e, 0)
        return true
    }

    /** Scrolls the least that shows the paragraph above [bottom] pixels off the view's bottom (the keyboard and the bar over it). */
    fun revealParagraph(bottom: Int) {
        val o = para ?: return
        reveal(o.block.page, o.area, bottom)
    }

    /** Ends typing in the paragraph: [set] (it's being set) keeps its drawing until the page's new tiles land. */
    fun endParagraph(set: Boolean) {
        val o = para ?: return
        para = null
        if (set) o.bitmap?.let { setParagraphs += SetParagraph(o.block.page, o.area, it, nextGeneration()) }
        o.paragraph.close()
        val e = paragraphEditor
        ViewCompat.getWindowInsetsController(e)?.hide(WindowInsetsCompat.Type.ime())
        e.isFocusable = false
        e.visibility = INVISIBLE
        isFocusableInTouchMode = true
        defaultFocusHighlightEnabled = false
        requestFocus()
        invalidate()
    }

    /** A paragraph let overlap what's below it ([rect], page space, of [page]): marked in red until [clearOverlaps]. */
    fun markOverlap(page: Int, rect: FloatArray) {
        overlaps += page to rect
        invalidate()
    }

    /** Saved: the overlaps' marks go. */
    fun clearOverlaps() {
        if (overlaps.isEmpty()) return
        overlaps.clear()
        invalidate()
    }

    /** The area drawn for the paragraph typed in (page space), to mark it overlapping once set. */
    fun paragraphArea(): FloatArray? = para?.area?.copyOf()

    private fun drawParagraphs(canvas: Canvas, page: Int, left: Float, top: Float) {
        val p = pages ?: return
        var i = setParagraphs.size - 1
        while (i >= 0) {
            val s = setParagraphs[i]
            // Gone in the frame the page's new tiles are all there (the change swapped in, none stale here).
            if (s.page == page && p.generation >= s.generation && !staleShown.get(page)) setParagraphs.removeAt(i)
            else if (s.page == page) {
                rf.set(left + s.area[0] * scale, top + s.area[1] * scale, left + s.area[2] * scale, top + s.area[3] * scale)
                canvas.drawBitmap(s.bitmap, null, rf, patchPaint)
            }
            i--
        }
        for ((pg, r) in overlaps) {
            if (pg != page) continue
            rf.set(left + r[0] * scale, top + r[1] * scale, left + r[2] * scale, top + r[3] * scale)
            overlapPaint.style = Paint.Style.FILL
            overlapPaint.color = 0x14FF3B30
            canvas.drawRect(rf, overlapPaint)
            overlapPaint.style = Paint.Style.STROKE
            overlapPaint.strokeWidth = 1.5f * density
            overlapPaint.color = 0xFFFF3B30.toInt()
            canvas.drawRect(rf, overlapPaint)
        }
        val o = para ?: return
        if (o.block.page != page) return
        val a = o.area
        rf.set(left + a[0] * scale, top + a[1] * scale, left + a[2] * scale, top + a[3] * scale)
        o.bitmap?.let { canvas.drawBitmap(it, null, rf, patchPaint) }
        canvas.drawRect(rf, outlinePaint)
        drawParagraphCaret(canvas, o, left, top)
        // A zoom settled at another scale: drawn again sharp, outside this frame.
        if (!pinching && zoomAnim == null && o.drawnAt > 0f && abs(scale / o.drawnAt - 1f) > 0.05f && scale * max(a[2] - a[0], a[3] - a[1]) <= 4096f) {
            o.drawnAt = 0f
            post {
                if (para === o) {
                    redrawParagraph(o)
                    invalidate()
                }
            }
        }
    }

    /** The caret, or the selection a character at a time, from the core's carets. */
    private fun drawParagraphCaret(canvas: Canvas, o: OpenParagraph, left: Float, top: Float) {
        val v = o.preview ?: return
        if (v.count == 0) return
        val e = paragraphEditor
        val s = o.block.size
        val from = min(e.selectionStart, e.selectionEnd).coerceIn(0, v.count - 1)
        val to = max(e.selectionStart, e.selectionEnd).coerceIn(0, v.count - 1)
        fun x(i: Int) = left + v.carets[2 * i] * scale
        fun b(i: Int) = v.carets[2 * i + 1]
        if (from == to) {
            canvas.drawLine(x(from), top + (b(from) - 0.85f * s) * scale, x(from), top + (b(from) + 0.25f * s) * scale, paraCaretPaint)
            return
        }
        paraCaretPaint.alpha = 0x50
        for (i in from until to) {
            // A character ending its line (the caret after it is on the next) has no width here.
            if (abs(b(i + 1) - b(i)) > 0.01f) continue
            canvas.drawRect(x(i), top + (b(i) - 0.85f * s) * scale, x(i + 1), top + (b(i) + 0.25f * s) * scale, paraCaretPaint)
        }
        paraCaretPaint.alpha = 0xFF
    }

    // ---- Input ----

    private var lastFx = 0f
    private var lastFy = 0f

    private val scaler = ScaleGestureDetector(context, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
        override fun onScaleBegin(d: ScaleGestureDetector): Boolean {
            pinching = true
            scroller.forceFinished(true)
            lastFx = d.focusX
            lastFy = d.focusY
            return true
        }

        override fun onScale(d: ScaleGestureDetector): Boolean {
            // Two fingers that move together also pan.
            sx += lastFx - d.focusX
            sy += lastFy - d.focusY
            lastFx = d.focusX
            lastFy = d.focusY
            zoomTo(zoom * d.scaleFactor, d.focusX, d.focusY)
            return true
        }

        override fun onScaleEnd(d: ScaleGestureDetector) {
            pinching = false
            targetQ = levelQ()
            invalidate()
        }
    }).apply { isQuickScaleEnabled = false }

    private val gestures = GestureDetector(context, object : GestureDetector.SimpleOnGestureListener() {
        override fun onDown(e: MotionEvent): Boolean {
            scroller.forceFinished(true)
            return true
        }

        override fun onScroll(e1: MotionEvent?, e2: MotionEvent, dx: Float, dy: Float): Boolean {
            if (!pinching) scrollByPx(dx, dy)
            return true
        }

        override fun onFling(e1: MotionEvent?, e2: MotionEvent, vx: Float, vy: Float): Boolean {
            if (pinching) return false
            scroller.fling(sx.toInt(), sy.toInt(), -vx.toInt(), -vy.toInt(), 0, max(0f, contentWidth() - width).toInt(), 0, max(0f, contentHeight() - height).toInt())
            postInvalidateOnAnimation()
            return true
        }

        override fun onSingleTapUp(e: MotionEvent): Boolean {
            // A field is filled on the lift: no wait to see if a second tap follows.
            if (selRange != null) return false
            val f = fieldAt(e) ?: return false
            fieldTouch = e.downTime
            listener?.onFieldTap(f)
            return true
        }

        override fun onSingleTapConfirmed(e: MotionEvent): Boolean {
            if (paragraphTap(e.x, e.y)) return true
            if (selRange != null) {
                clearSelection()
                return true
            }
            if (e.downTime == fieldTouch) return true
            // A clip's badge plays it (over a link or an annotation under it: the badge is what shows).
            mediaAt(e.x, e.y)?.let { (page, m) ->
                listener?.onMediaTap(page, m)
                return true
            }
            val hit = pageAt(e.x, e.y)
            if (hit != null) {
                val (page, px, py) = hit
                linkAt(page, px, py, near = false)?.let {
                    follow(it)
                    return true
                }
                // An annotation there selects it (or an image an editor added, under no link); else a link or a
                // signature field within 48 dp takes it; else the tap shows or hides the chrome.
                val miss: () -> Unit = {
                    val link = linkAt(page, px, py, near = true)
                    val sign = if (link == null) fieldAt(page, px, py, true) else null
                    if (link != null) follow(link) else if (sign != null) listener?.onFieldTap(sign) else performClick()
                }
                listener?.onPageTap(page, px, py, miss) ?: miss()
                return true
            }
            performClick()
            return true
        }

        private fun follow(link: Link) {
            val uri = link.uri
            if (link.kind == Link.SET_OCG_STATE) {
                // A layers link: its layers switch where they're shown (the pages drawn again in place);
                // one whose action goes on to a page (its /Next) turns to it, else the view stays put.
                link.ocgActionJson?.let { listener?.onSetOcgState(it) }
                if (link.page >= 0) revealPagePoint(link.page, 0f, max(0f, link.y))
            } else if (link.kind == Link.GOTO_3D && link.page >= 0 && link.annot >= 0) {
                // A model link: its annotation's page shown (turned to only when it's out of sight), then the
                // app's viewer opens the model at the view the link names.
                if (link.page !in visFirst..visLast) revealPagePoint(link.page, 0f, max(0f, link.y))
                listener?.onGoTo3D(link)
            } else if (link.kind == Link.NAMED) {
                link.named?.let { listener?.onNamed(it) }
            } else if (link.kind == Link.GOTOR) {
                link.remote?.let { listener?.onRemote(it) }
            } else if (link.kind == Link.SUBMIT_FORM) {
                link.submit?.let { listener?.onLinkSubmit(it) }
            } else if (link.kind == Link.LAUNCH) {
                link.uri?.let { listener?.onLinkLaunch(it) }
            } else if (uri != null) {
                listener?.onUri(uri)
            } else if (link.kind == Link.GOTO && link.page >= 0) {
                val (from, down) = position()
                listener?.onLinkJump(from, down)
                revealPagePoint(link.page, 0f, max(0f, link.y))
            }
        }

        override fun onDoubleTap(e: MotionEvent): Boolean {
            // Two quick taps on a field fill it once; the page stays as it is.
            if (e.downTime == fieldTouch) return true
            // Read a column: 1 → 2.5 at the tap, back to 1 from anything else. Lands at once.
            zoomTo(if (zoom < 1.5f) 2.5f else 1f, e.x, e.y)
            targetQ = levelQ()
            return true
        }

        override fun onLongPress(e: MotionEvent) {
            if (!pinching) selectWord(e.x, e.y)
        }
    })

    /** A tap between links shows or hides the reader's chrome (what TalkBack's click does too). */
    override fun performClick(): Boolean {
        super.performClick()
        listener?.onTap()
        return true
    }

    // performClick runs from the gesture detector's single tap (onSingleTapConfirmed), which lint can't follow.
    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(e: MotionEvent): Boolean {
        // Input stops a zoom onto a field where it is: it lands 1:1 from there.
        if (e.actionMasked == MotionEvent.ACTION_DOWN) zoomAnim?.cancel()
        if (boxGesture(e) || noteGesture(e) || annotGesture(e) || markGesture(e) || stickyStart(e)) return true
        if (dragHandle(e)) {
            // A drag after a long press began as the detector's; it hears the gesture end.
            if (e.actionMasked == MotionEvent.ACTION_UP) gestures.onTouchEvent(MotionEvent.obtain(e).apply { action = MotionEvent.ACTION_CANCEL })
            return true
        }
        scaler.onTouchEvent(e)
        if (!scaler.isInProgress) gestures.onTouchEvent(e)
        return true
    }

    override fun computeScroll() {
        if (scroller.computeScrollOffset()) {
            if (scroller.currY.toFloat() != sy) scrollDir = if (scroller.currY > sy) 1 else -1
            sx = scroller.currX.toFloat()
            sy = scroller.currY.toFloat()
            clamp()
            changed()
        }
    }

    // ---- Text boxes typed where they sit ----
    // As the desktop's (apps/desktop/src/edit/text_box.rs): the text box tool's tap puts a caret
    // there and the box grows with its text, up to the page's edge; a drag sets the width it wraps
    // at. A picked box tapped again (or its Edit text) is typed in again. The box is drawn as the
    // saved file will draw it (the core sets and draws it, off the main thread: Pages.setTextBox),
    // over the page drawn without it where it was; an EditText over it, unseen, takes the keys (an
    // input method's composition too) and is what TalkBack reads. A tap elsewhere keeps it as one
    // edit (the app's: Listener.onTextBoxKept), the box picked; one left empty goes.

    /** The text field a text box is typed in: the app puts it over this view, as [fieldEditor]. */
    val boxEditor: EditText by lazy { makeBoxEditor() }

    /** A new box's text size in points (the last one picked). */
    var textBoxSize = 12f

    /** The box typed in: [id] 0 for a new one; [rect] its top-left and the width it wraps at. */
    private class OpenBox(val page: Int, val id: Long, val rect: FloatArray, var size: Float, var color: Int, var grows: Boolean, val was: WasBox?, var at: FloatArray?) {
        /** Its text as typed can't be set (a letter no font has): not kept until it can be. */
        var refused = false

        /** Kept once its text as typed is set (asked to finish while that was on its way). */
        var finishing = false
    }

    /** A box as it was when it was opened (kept as it was, it's no edit), and its place in /Annots. */
    private class WasBox(val text: String, val rect: FloatArray, val size: Float, val color: Int, val index: Int)

    /** A box just kept: drawn over the page drawn without it until its new tiles land ([generation]). */
    private class KeptBox(val page: Int, var set: TextBoxSet, val under: Patch?, val generation: Long, var dx: Float = 0f, var dy: Float = 0f)

    // A picked text box dragged: its text goes with its frame, drawn as the file will draw it, over
    // the page drawn without it where it was (as the desktop's); by a corner, set again at the width
    // dragged to. Let go, it's drawn where it went until the page's new tiles land: no jump.
    private var dragUnder: Patch? = null
    private var dragSet: TextBoxSet? = null
    /** Set at the width a corner drags to, and the rectangle it was set in. */
    private var dragSized: Pair<TextBoxSet, FloatArray>? = null
    private var dragAsked = 0

    /** The picked text box's text set and the page under it drawn, ready for a drag. */
    private fun prepareDrag() {
        dragUnder = null
        dragSet = null
        dragSized = null
        dragAsked++
        sizing = false
        sizeWanted = null
        val a = selectedAnnot ?: return
        val p = pages ?: return
        val text = a.text
        if (a.kind != Edit.TEXT_BOX || a.page !in sizes.indices || text.isNullOrEmpty()) return
        val color = Color.rgb((a.color[0] * 255).roundToInt(), (a.color[1] * 255).roundToInt(), (a.color[2] * 255).roundToInt())
        p.setTextBox(text, a.rect, a.width, color, scale) { s -> if (selectedAnnot === a) dragSet = s }
        val index = selectedPlace
        if (index < 0) return
        val r = a.rect
        val ps = min(scale, PATCH_MAX / max(1f, max(r[2] - r[0], r[3] - r[1])))
        val pw = ceil(sizes[a.page].width * ps).toInt()
        val ph = ceil(sizes[a.page].height * ps).toInt()
        val x = floor((r[0] - 2) * ps).toInt().coerceIn(0, max(0, pw - 1))
        val y = floor((r[1] - 2) * ps).toInt().coerceIn(0, max(0, ph - 1))
        val w = (ceil((r[2] + 2) * ps).toInt() - x).coerceIn(1, max(1, pw - x))
        val h = (ceil((r[3] + 2) * ps).toInt() - y).coerceIn(1, max(1, ph - y))
        p.renderHiding(a.page, ps, x, y, w, h, index) { bmp -> if (selectedAnnot === a && bmp != null) dragUnder = Patch(bmp, x, y, ps) }
    }

    /**
     * The rectangle the picked annotation is dragged to, normalised; a text box's by a corner as tall
     * as its lines set at that width (the frame grows and shrinks with them).
     */
    private fun dragged(): FloatArray {
        val r = floatArrayOf(min(dragRect[0], dragRect[2]), min(dragRect[1], dragRect[3]), max(dragRect[0], dragRect[2]), max(dragRect[1], dragRect[3]))
        val sized = dragSized
        if (annotDrag >= 2 && selectedAnnot?.kind == Edit.TEXT_BOX && sized != null) r[3] = r[1] + sized.first.height
        return r
    }

    /** A corner's drag asks for a setting while one is out: the latest rectangle, set when that's back. */
    private var sizing = false
    private var sizeWanted: FloatArray? = null

    /**
     * A corner dragged: the box set again at the width it's dragged to. One setting at a time, of
     * the latest width (queued, each move's would fall behind the finger).
     */
    private fun sizeDrag(a: Annot) {
        val r = dragged()
        if (r[2] - r[0] < a.width) return
        sizeWanted = r
        if (!sizing) setSized(a)
    }

    private fun setSized(a: Annot) {
        val p = pages ?: return
        val r = sizeWanted ?: return
        sizeWanted = null
        sizing = true
        val n = dragAsked
        val color = Color.rgb((a.color[0] * 255).roundToInt(), (a.color[1] * 255).roundToInt(), (a.color[2] * 255).roundToInt())
        p.setTextBox(a.text.orEmpty(), r, a.width, color, scale) { s ->
            sizing = false
            if (n != dragAsked || selectedAnnot !== a) return@setTextBox
            if (s != null) {
                dragSized = s to r
                invalidate()
            }
            if (sizeWanted != null) setSized(a)
        }
    }

    /** The picked text box as it's dragged now, its page under it where it was. */
    private fun drawDragged(canvas: Canvas, page: Int, left: Float, top: Float) {
        val a = selectedAnnot ?: return
        if (annotDrag == 0 || a.page != page || a.kind != Edit.TEXT_BOX) return
        val s = dragSet ?: return
        dragUnder?.let { drawPatch(canvas, it, left, top) }
        val r = dragged()
        val sized = dragSized
        if (annotDrag == 1 || sized == null) drawSet(canvas, s, left, top, r[0] - a.rect[0], r[1] - a.rect[1])
        else drawSet(canvas, sized.first, left, top, r[0] - sized.second[0], r[1] - sized.second[1])
    }

    /** Let go of a picked text box dragged to [to]: drawn there until the page's new tiles land. */
    private fun keepDragged(a: Annot, to: FloatArray) {
        if (a.kind != Edit.TEXT_BOX) return
        val s = dragSet ?: return
        val sized = dragSized
        if (annotDrag == 1 || sized == null) {
            boxKept += KeptBox(a.page, s, dragUnder, nextGeneration(), to[0] - a.rect[0], to[1] - a.rect[1])
            return
        }
        val k = KeptBox(a.page, sized.first, dragUnder, nextGeneration(), to[0] - sized.second[0], to[1] - sized.second[1])
        boxKept += k
        // Its last setting a step behind the finger (they come back off the main thread): set again
        // where it was let go, drawn when it's back.
        if (abs((sized.second[2] - sized.second[0]) - (to[2] - to[0])) > 0.1f) {
            val color = Color.rgb((a.color[0] * 255).roundToInt(), (a.color[1] * 255).roundToInt(), (a.color[2] * 255).roundToInt())
            pages?.setTextBox(a.text.orEmpty(), floatArrayOf(to[0], to[1], to[2], to[1] + 1), a.width, color, scale) { s2 ->
                if (s2 != null && k in boxKept) {
                    k.set = s2
                    k.dx = 0f
                    k.dy = 0f
                    invalidate()
                }
            }
        }
    }

    private var box: OpenBox? = null
    private var boxSet: TextBoxSet? = null
    private var boxAsked = 0
    private var boxUnder: Patch? = null
    private val boxKept = ArrayList<KeptBox>()
    private var boxDrag = false
    private var boxAnchor = 0
    private var boxSelected = false
    private var boxScaleAsked = 0f
    private var boxBelow = 0
    private val caretPaint = Paint().apply { color = 0xFF161616.toInt() }

    private fun makeBoxEditor(): EditText = object : EditText(context) {
        override fun onSelectionChanged(selStart: Int, selEnd: Int) {
            super.onSelectionChanged(selStart, selEnd)
            // Also while it's made (EditText's constructor sets a selection): no box then.
            if (box != null) boxSelectionChanged(this)
        }

        // Presses go through to the pages: they put the caret where the glyphs are drawn (boxGesture),
        // not where this field's own layout, unseen, would.
        @SuppressLint("ClickableViewAccessibility")
        override fun dispatchTouchEvent(event: MotionEvent?) = false
    }.apply {
        background = null
        includeFontPadding = false
        typeface = Typeface.SANS_SERIF
        pivotX = 0f
        pivotY = 0f
        // Unseen: the box is drawn as the file will draw it, its caret and selection by the glyphs.
        alpha = 0f
        visibility = INVISIBLE
        isFocusable = false
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
        imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN
        addTextChangedListener(object : android.text.TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
            override fun afterTextChanged(s: android.text.Editable?) = setBox()
        })
        // Esc keeps it, as a click elsewhere does.
        setOnKeyListener { _, code, ev ->
            if (code == KeyEvent.KEYCODE_ESCAPE && ev.action == KeyEvent.ACTION_UP) finishTextBox()
            code == KeyEvent.KEYCODE_ESCAPE
        }
    }

    /** Whether a text box is typed in. */
    val typingTextBox get() = box != null

    /** The size and colour (ARGB) of the box typed in. */
    fun textBoxStyle(): Pair<Float, Int>? = box?.let { it.size to it.color }

    /** A new box on [page]: the caret at page point [x], [y], growing with its text, or (with [toX]) wrapping at the width dragged to there. */
    fun startTextBox(page: Int, x: Float, y: Float, toX: Float?) {
        if (!finishTextBox()) return
        if (page !in sizes.indices) return
        val size = textBoxSize
        // The caret's middle where the page was tapped.
        val y0 = max(0f, y - BOX_PAD - size * 0.6f)
        val x0 = if (toX != null) min(x, toX) - BOX_PAD else x - BOX_PAD
        val x1 = if (toX != null) max(x, toX) + BOX_PAD else x + size
        openBox(OpenBox(page, 0L, floatArrayOf(max(0f, x0), y0, x1, y0 + size * 1.2f + 2 * BOX_PAD), size, toolColor or 0xFF000000.toInt(), toX == null, null, null), "")
    }

    /** Type in text box [a] again, [index] its place in /Annots (-1: unknown), the caret at page point [at] (null: its end). */
    fun editTextBox(a: Annot, index: Int, at: FloatArray?) {
        if (!finishTextBox()) return
        if (a.page !in sizes.indices) return
        val color = Color.rgb((a.color[0] * 255).roundToInt(), (a.color[1] * 255).roundToInt(), (a.color[2] * 255).roundToInt())
        val text = a.text.orEmpty()
        openBox(OpenBox(a.page, a.id, a.rect.copyOf(), a.width, color, false, WasBox(text, a.rect.copyOf(), a.width, color, index), at), text)
    }

    private fun openBox(b: OpenBox, text: String) {
        box = b
        boxSet = null
        boxUnder = null
        boxSelected = false
        val e = boxEditor
        e.isFocusable = true
        e.isFocusableInTouchMode = true
        e.setText(text)
        e.setSelection(text.length)
        e.visibility = VISIBLE
        placeBoxEditor()
        e.requestFocus()
        val imm = context.getSystemService(InputMethodManager::class.java)
        imm?.restartInput(e)
        e.post { imm?.showSoftInput(e, 0) }
        requestBoxPatch(b)
        listener?.onTextBoxState(true, false)
        // Readable as it's typed: zoomed onto (as a field is) when its text would be small, the
        // room it can grow into across the view.
        zoomOnto(b.page, layoutRect(b), b.size) { revealTextBox(boxBelow) }
        invalidate()
    }

    private fun requestBoxPatch(b: OpenBox) {
        // The page under it as it is without it, where it was.
        val p = pages
        val w = b.was
        if (p != null && w != null && w.index >= 0) {
            val ps = min(scale, PATCH_MAX / max(1f, max(w.rect[2] - w.rect[0], w.rect[3] - w.rect[1])))
            val pw = ceil(sizes[b.page].width * ps).toInt()
            val ph = ceil(sizes[b.page].height * ps).toInt()
            val x = floor((w.rect[0] - 2) * ps).toInt().coerceIn(0, max(0, pw - 1))
            val y = floor((w.rect[1] - 2) * ps).toInt().coerceIn(0, max(0, ph - 1))
            val pw2 = (ceil((w.rect[2] + 2) * ps).toInt() - x).coerceIn(1, max(1, pw - x))
            val ph2 = (ceil((w.rect[3] + 2) * ps).toInt() - y).coerceIn(1, max(1, ph - y))
            p.renderHiding(b.page, ps, x, y, pw2, ph2, w.index) { bmp ->
                if (box === b && bmp != null) boxUnder = Patch(bmp, x, y, ps)
                invalidate()
            }
        }
    }

    /** The view's bottom [bottom] pixels are covered (the keyboard, the strip): the box typed in is kept above them as it grows. */
    fun revealTextBox(bottom: Int) {
        boxBelow = bottom
        val b = box ?: return
        reveal(b.page, boxFrame(b), bottom)
    }

    /** The rectangle the box's text is laid out in: a growing box has the room to the page's edge. */
    private fun layoutRect(b: OpenBox): FloatArray {
        val r = b.rect
        if (!b.grows) return r
        val pw = sizes.getOrNull(b.page)?.width ?: 612f
        return floatArrayOf(r[0], r[1], max(pw - BOX_EDGE, r[0] + b.size * 2), r[3])
    }

    /** The box set again (its text, size, colour or the zoom changed); the newest asked for is drawn. */
    private fun setBox() {
        val b = box ?: return
        val p = pages ?: return
        val n = ++boxAsked
        val text = boxEditor.text?.toString().orEmpty()
        p.setTextBox(text, layoutRect(b), b.size, b.color, scale) { s ->
            if (n != boxAsked || box !== b) return@setTextBox
            // Checked as typed: text that can't be set isn't kept (the last that could stays drawn), said until it's fixed.
            val refused = s == null && text.isNotBlank()
            if (refused != b.refused) {
                b.refused = refused
                listener?.onTextBoxRefused(refused)
                invalidate()
            }
            if (s == null) {
                b.finishing = false
                return@setTextBox
            }
            // A box its text doesn't wrap in (placed with a tap, or never made narrower) goes on growing.
            if (b.was != null && boxSet == null && !b.grows && s.wrapsNowhere) {
                b.grows = true
                boxSet = s
                setBox()
                return@setTextBox
            }
            val grew = boxSet?.let { it.height != s.height || it.width != s.width } ?: true
            boxSet = s
            if (grew && boxBelow > 0) reveal(b.page, boxFrame(b), boxBelow)
            b.at?.let { at ->
                b.at = null
                boxEditor.setSelection(s.indexAt(at[0], at[1]))
            }
            if (b.finishing && s.text == boxEditor.text?.toString()) finishTextBox()
            invalidate()
        }
        invalidate()
    }

    private fun boxSelectionChanged(e: EditText) {
        val selected = box != null && e.selectionStart != e.selectionEnd && BaseInputConnection.getComposingSpanStart(e.text) < 0
        if (selected != boxSelected) {
            boxSelected = selected
            listener?.onTextBoxState(box != null, selected)
        }
        invalidate()
    }

    /** A size or colour (ARGB) from the strip for the box typed in, which takes the keys again. */
    fun restyleTextBox(size: Float?, color: Int?) {
        val b = box ?: return
        size?.let { b.size = it }
        color?.let { b.color = it or 0xFF000000.toInt() }
        boxEditor.requestFocus()
        setBox()
    }

    /** Takes the box typed in away (the strip's Delete): a new one isn't made, one there goes. */
    fun discardTextBox() {
        val b = box ?: return
        boxEditor.setText("")
        if (b.id == 0L) {
            closeBox()
        } else {
            closeBox()
            listener?.onTextBoxEmptied(b.page, b.id)
        }
    }

    /**
     * Keeps what was typed: a new box made, the box changed, or (left empty) taken away; one edit,
     * the app's ([Listener.onTextBoxKept], [Listener.onTextBoxEmptied]). Drawn on until its tiles land.
     * Text that can't be set isn't kept: the box stays open, as typed ([Listener.onTextBoxRefused]),
     * and this says false; one whose check is still on its way is kept when it comes back, if it can be.
     */
    fun finishTextBox(): Boolean {
        val b = box ?: return true
        val e = boxEditor
        e.text?.let { BaseInputConnection.removeComposingSpans(it) }
        val typed = e.text?.toString().orEmpty()
        val text = typed.trimEnd()
        if (text.isNotBlank() && (b.refused || boxSet?.text != typed)) {
            b.finishing = !b.refused
            return false
        }
        val s = boxSet
        val under = boxUnder
        closeBox()
        val w = b.was
        when {
            text.isBlank() -> if (b.id != 0L) listener?.onTextBoxEmptied(b.page, b.id)
            w != null && w.text == text && w.size == b.size && w.color == b.color -> {}
            else -> {
                // Drawn on, as typed, until the page's new tiles land (when it's what was kept).
                if (s != null && s.text == text) boxKept += KeptBox(b.page, s, under, nextGeneration())
                listener?.onTextBoxKept(b.page, b.id, layoutRect(b), b.grows, text, b.size, b.color)
            }
        }
        invalidate()
        return true
    }

    /** Stops typing in the box, keeping nothing (its error's Close): a new one isn't made, one there stays as it was. */
    fun closeTextBox() {
        if (box != null) closeBox()
    }

    private fun closeBox() {
        box = null
        boxSet = null
        boxUnder = null
        boxAsked++
        boxDrag = false
        val e = boxEditor
        ViewCompat.getWindowInsetsController(e)?.hide(WindowInsetsCompat.Type.ime())
        e.isFocusable = false
        e.visibility = INVISIBLE
        isFocusableInTouchMode = true
        defaultFocusHighlightEnabled = false
        requestFocus()
        if (boxSelected) boxSelected = false
        listener?.onTextBoxState(false, false)
        invalidate()
    }

    /** The box's frame as its text is set now (page points). */
    private fun boxFrame(b: OpenBox): FloatArray = boxSet?.fitted(layoutRect(b), b.grows, b.size) ?: b.rect

    /** The editor over the box, as the page is this frame (its text's size the box's, at the zoom). */
    private fun placeBoxEditor() {
        val b = box ?: return
        if (b.page !in sizes.indices) return
        val e = boxEditor
        val f = boxFrame(b)
        val w = max(1, ((f[2] - f[0]) * scale).roundToInt())
        val h = max(1, ((f[3] - f[1]) * scale).roundToInt())
        val lp = e.layoutParams
        if (lp == null || lp.width != w || lp.height != h) {
            e.layoutParams = (lp ?: ViewGroup.LayoutParams(w, h)).also {
                it.width = w
                it.height = h
            }
            e.setTextSize(TypedValue.COMPLEX_UNIT_PX, max(6f, b.size * scale))
        }
        e.pivotX = 0f
        e.pivotY = 0f
        e.rotation = viewRotation.toFloat()
        e.translationX = viewX(b.page, f[0], f[1])
        e.translationY = viewY(b.page, f[0], f[1])
        // Drawn again at the zoom it settled at (scaled meanwhile).
        val s = boxSet
        if (s != null && !pinching && zoomAnim == null && abs(s.scale - scale) > 0.02f * scale && boxScaleAsked != scale) {
            boxScaleAsked = scale
            post { setBox() }
        }
    }

    private fun drawSet(canvas: Canvas, s: TextBoxSet, left: Float, top: Float, dx: Float = 0f, dy: Float = 0f) {
        val bmp = s.bitmap ?: return
        val k = scale / s.scale
        val x = left + (s.x + dx) * scale
        val y = top + (s.y + dy) * scale
        rf.set(x, y, x + bmp.width * k, y + bmp.height * k)
        canvas.drawBitmap(bmp, null, rf, patchPaint)
    }

    /** Page [page]'s text boxes: one just kept (until its tiles land) and the one typed in, its caret, selection and composition. */
    private fun drawTextBoxes(canvas: Canvas, page: Int, left: Float, top: Float) {
        val p = pages
        var i = boxKept.size - 1
        while (i >= 0) {
            val k = boxKept[i]
            if (k.page == page && p != null && p.generation >= k.generation && !staleShown.get(page)) {
                boxKept.removeAt(i)
            } else if (k.page == page) {
                k.under?.let { drawPatch(canvas, it, left, top) }
                drawSet(canvas, k.set, left, top, k.dx, k.dy)
            }
            i--
        }
        drawDragged(canvas, page, left, top)
        val b = box ?: return
        if (b.page != page) return
        boxUnder?.let { drawPatch(canvas, it, left, top) }
        val s = boxSet
        if (s != null) drawSet(canvas, s, left, top)
        val f = boxFrame(b)
        rf.set(left + f[0] * scale - 2 * density, top + f[1] * scale - 2 * density, left + f[2] * scale + 2 * density, top + f[3] * scale + 2 * density)
        framePaint.strokeWidth = 1.5f * density
        // Its text can't be set: outlined in the danger colour until it's fixed or closed.
        if (b.refused) framePaint.color = dangerColor
        canvas.drawRoundRect(rf, 2 * density, 2 * density, framePaint)
        framePaint.color = frameColor
        if (s == null || s.text != boxEditor.text?.toString()) return
        val e = boxEditor
        val a = min(e.selectionStart, e.selectionEnd).coerceAtLeast(0)
        val z = max(e.selectionStart, e.selectionEnd).coerceAtLeast(0)
        val cs = BaseInputConnection.getComposingSpanStart(e.text)
        val ce = BaseInputConnection.getComposingSpanEnd(e.text)
        val caretLine = s.lineOf(a)
        for ((k, l) in s.lines.withIndex()) {
            val y0 = top + l.top * scale
            val y1 = top + l.bottom * scale
            if (z > a && a <= l.end && z >= l.start) {
                canvas.drawRect(left + s.caretX(k, max(a, l.start)) * scale, y0, left + s.caretX(k, min(z, l.end)) * scale, y1, selectionPaint)
            } else if (z == a && k == caretLine) {
                val x = left + s.caretX(k, a) * scale
                canvas.drawRect(x - density / 2, y0, x + density / 2, y1, caretPaint)
            }
            // An input method's composition, underlined, as a native field draws it.
            if (cs >= 0 && ce > cs && cs <= l.end && ce >= l.start) {
                val x0 = left + s.caretX(k, max(cs, l.start)) * scale
                val x1 = left + s.caretX(k, min(ce, l.end)) * scale
                if (x1 > x0 + 2) canvas.drawRect(x0 + 1, y1 - 2 * density, x1 - 1, y1 - density, caretPaint)
            }
        }
    }

    /** A press while a box is typed in: on it, the caret or a selection where the glyphs are; elsewhere, the box is kept (and the press goes on). */
    private fun boxGesture(e: MotionEvent): Boolean {
        val b = box ?: return false
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val hit = pageAt(e.x, e.y)
                val s = boxSet
                val f = boxFrame(b)
                val slop = 12 * density / scale
                if (hit != null && hit.first == b.page && hit.second in f[0] - slop..f[2] + slop && hit.third in f[1] - slop..f[3] + slop) {
                    // A composition is put in first, as a field's is when it's pressed.
                    val imm = context.getSystemService(InputMethodManager::class.java)
                    boxEditor.text?.let { t ->
                        if (BaseInputConnection.getComposingSpanStart(t) >= 0) {
                            BaseInputConnection.removeComposingSpans(t)
                            imm?.restartInput(boxEditor)
                        }
                    }
                    val i = s?.indexAt(hit.second, hit.third) ?: boxEditor.length()
                    boxAnchor = i
                    boxEditor.setSelection(i.coerceIn(0, boxEditor.length()))
                    boxDrag = true
                    boxEditor.requestFocus()
                    imm?.showSoftInput(boxEditor, 0)
                    invalidate()
                    return true
                }
                // Not while its text can't be set: the press is its own, the box stays.
                return !finishTextBox()
            }
            MotionEvent.ACTION_MOVE -> {
                if (!boxDrag) return false
                val hit = pageAt(e.x, e.y) ?: return true
                val s = boxSet ?: return true
                if (hit.first == b.page) boxEditor.setSelection(boxAnchor.coerceIn(0, boxEditor.length()), s.indexAt(hit.second, hit.third).coerceIn(0, boxEditor.length()))
                return true
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                boxDrag = false
                return false
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (!boxDrag) return false
                boxDrag = false
                return true
            }
        }
        return boxDrag
    }

    companion object {
        /** A text box's text sits this far inside its box, in points (reader-ops' TEXT_PAD). */
        private const val BOX_PAD = 2f

        /** Room kept between a box that grows and the page's right edge, in points. */
        private const val BOX_EDGE = 8f

        /** TalkBack's ids for notes' markers: above every page's, room for this many a page. */
        private const val NOTE_ID = 1 shl 24
        /** TalkBack's ids for clips' badges: above the notes' (a 250,000-page document's included), this many a page. */
        private const val MEDIA_ID = 1 shl 30
        private const val MEDIA_A_PAGE = 16
        /** The selected stamp, for a screen reader. */
        private const val STAMP_ID = (1 shl 24) - 1
        /** How far below a stamp its round handle sits, in dp. */
        private const val TURN_REACH = 28f
        /** A screen reader's actions on a selected stamp: turn right, turn left, left, right, up, down, bigger, smaller, delete. */
        val STAMP_ACTIONS = intArrayOf(R.id.action_stamp_turn_right, R.id.action_stamp_turn_left, R.id.action_stamp_left, R.id.action_stamp_right, R.id.action_stamp_up, R.id.action_stamp_down, R.id.action_stamp_bigger, R.id.action_stamp_smaller, R.id.action_stamp_delete)
        private const val NOTES_A_PAGE = 4096
        private const val SEARCH = 1
        private const val MARK = 10
        private const val EDIT_TEXT = 20
        private const val ADD_NOTE = 30

        /** A field's text sits this far inside its box, in points (reader-ops' forms PAD). */
        private const val FIELD_PAD = 2f

        /** A field's patch: at most this many pixels a side (a long field at a high zoom). */
        private const val PATCH_MAX = 2048f

        /** The zoom onto a small field (the approved zoom motion: eased, no bounce). */
        private const val FIELD_ZOOM_MS = 300L // the selection menu's Highlight, Underline and Strike through

        /** Markup tools. */
        const val TOOL_NONE = 0
        const val TOOL_INK = 1
        const val TOOL_NOTE = 2
        const val TOOL_SQUARE = 3
        const val TOOL_ARROW = 4
        const val TOOL_TEXT = 5

        /** How far a finger moves, in dp, before Highlight's tool selects from where it went down (under the platform's touch slop). */
        private const val STICKY_SLOP = 6f

        /** How long the view stays still before it counts as settled on a page. */
        private const val SETTLE_MS = 300L

        /** The smallest fit, in dp per point, at which a spread replaces the column. */
        private const val READABLE = 0.75f
    }

    /** Bytes of the tiles on screen now, for trimming to them under memory pressure. */
    fun onScreenBytes(): Int {
        val vis = visible()
        if (vis.isEmpty()) return 0
        val area = width.toLong() * height * 4 * 2 // this level and the one under it
        return min(area, Int.MAX_VALUE.toLong()).toInt()
    }
}

