package reader.app

import android.animation.ValueAnimator
import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.text.LineBreaker
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.Layout
import android.text.PrecomputedText
import android.text.Spannable
import android.text.SpannableString
import android.text.Spanned
import android.text.StaticLayout
import android.text.TextPaint
import android.text.method.ArrowKeyMovementMethod
import android.text.style.BackgroundColorSpan
import android.text.style.ClickableSpan
import android.util.Log
import android.util.LruCache
import android.view.ActionMode
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.PopupWindow
import android.widget.ProgressBar
import android.widget.TextView
import androidx.core.graphics.createBitmap
import androidx.core.graphics.withTranslation
import androidx.core.view.isVisible
import androidx.recyclerview.widget.LinearLayoutManager
import androidx.recyclerview.widget.RecyclerView
import java.text.Normalizer
import java.util.concurrent.Executors
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import reader.engine.Cancel
import reader.engine.Document
import reader.engine.FlowBlock
import reader.engine.flow
import reader.engine.flowCopyWithHtml
import reader.ffi.Native

/**
 * Reading mode: the document's text flowed to the screen's width, the core's blocks in reading order
 * (reader_flow), in the reading style. Pages are flowed a window at a time off the main thread as the
 * reader nears either end, their text measured there too (PrecomputedText), a window still to come
 * dropped when the reader scrolls away from it. A window put in above keeps the rows on screen where
 * they are (the list keeps its first visible row in place); far windows go again past a limit, so a
 * long read keeps a bounded number of rows. Figures and tables are drawn from their pages at a size
 * known before their pixels come, so nothing moves when they do.
 */
@SuppressLint("ViewConstructor")
class FlowView(context: Context, private val host: Host) : FrameLayout(context) {
    interface Host {
        val document: Document?
        val pageCount: Int
        /** The page being read: the one at the middle of the view (the page pill's). */
        fun onPage(page: Int)
        /** The first window is on screen, at [page]. */
        fun onShown(page: Int)
        /** Back to the pages at [page], [y] (page points) at the top: a figure or table opened there. */
        fun onShowPage(page: Int, y: Float)
        fun onUri(uri: String)
        /** A scroll ended (where reading is is saved). */
        fun onSettled()
        /** A figure or a tile tapped: the image viewer, at it. */
        fun onOpenImage(o: Opened)
        /** Text is selected, or no longer (Back clears it first). */
        fun onSelecting(on: Boolean)
        val pageLabel: (Int) -> String
        val strings: Strings
    }

    /** The words the flow shows itself (the app's language). */
    class Strings(val noText: String, val figurePage: (Int) -> String, val tablePage: (Int) -> String, val asText: String, val asOnPage: String, val showOnPage: String, val pageForm: String, val openImage: String, val share: String)

    /**
     * A figure opened in the image viewer: its page (0-based) and region, and whether the document reads right to left there.
     * (TalkBack's focus goes back to its tile as the viewer's window closes: it was the last focused in this one.)
     */
    class Opened(val page: Int, val x0: Float, val y0: Float, val x1: Float, val y1: Float, val rtl: Boolean)

    /** Figure [b] opened in the image viewer. */
    private fun open(b: FlowBlock, rtl: Boolean) {
        val r = b.region ?: return
        host.onOpenImage(Opened(r.page, r.x0, r.y0, r.x1, r.y1, rtl))
    }

    /** A figure's TalkBack action: Open image. */
    private fun opens(v: View, label: String) {
        v.accessibilityDelegate = object : AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                info.addAction(AccessibilityNodeInfo.AccessibilityAction(AccessibilityNodeInfo.ACTION_CLICK, label))
            }
        }
    }

    /** A block as shown: its text in the reading style (measured: [height] at the width it was set for), a table shown as its cells. */
    private class Row(val block: FlowBlock, var text: CharSequence?, var height: Int, var asText: Boolean = false) {
        /** Set close to the next row: both short paragraphs (see [tighten]). */
        var tight = false
        /** A run of figures shown as rows of tiles (see [group]): [block] is its first figure. */
        var tiles: Tiles? = null
        /** A caption under a picture on its own narrower than the column: the picture's width (see [underPictures]). */
        var under: Int? = null
    }

    /** A figure in a row of tiles: its box in the run (pixels from its top left) and its own caption under it, set and measured. */
    private class Tile(val block: FlowBlock, val x: Int, val y: Int, val w: Int, val h: Int, val caption: CharSequence?, val captionBlock: FlowBlock?, val captionH: Int)

    /** A run's tiles, a caption under them all, and the run's height; [blocks] its figures and captions in order (set again from them). */
    private class Tiles(val tiles: List<Tile>, val shared: CharSequence?, val sharedBlock: FlowBlock?, val sharedY: Int, val sharedH: Int, val height: Int, val blocks: List<FlowBlock>, val rtl: Boolean)

    private val list = RecyclerView(context)
    private val layoutManager = object : LinearLayoutManager(context) {
        // A screen laid out beyond each end: rows are bound, and their figures asked for, before they show.
        override fun calculateExtraLayoutSpace(state: RecyclerView.State, extra: IntArray) {
            extra[0] = height
            extra[1] = height
        }
    }
    private val adapter = Adapter()
    /** The selection's ends (see Selection). */
    private val startHandle = Handle(true)
    private val endHandle = Handle(false)
    private val spinner = ProgressBar(context)
    private val main = Handler(Looper.getMainLooper())
    private val flowing = Executors.newSingleThreadExecutor { r -> Thread(r, "reading-flow").apply { priority = Thread.NORM_PRIORITY } }
    private val drawing = Executors.newSingleThreadExecutor { r -> Thread(r, "reading-regions") }

    private var rows = ArrayList<Row>()
    /** The pages flowed, [lo] until [hi]. */
    private var lo = 0
    private var hi = 0
    private var above: Cancel? = null
    private var below: Cancel? = null
    /** Bumped when the flow starts again elsewhere or is set again: windows asked for before are dropped. */
    private var generation = 0
    private var shown = false
    private var startedAt = 0L
    /** A place the view couldn't reach yet (too little text above it): put there as more comes in above, until the reader moves. */
    private var pending: Pair<Int, Float>? = null

    var style = ReadingStyle.saved(context)
        private set
    private var systemDark = false
    private var colors = ReadingStyle.Colors.light
    private var size = 0f
    private var setWidth = 0

    /** Figures and tables drawn from their pages, the most recent kept: 32 MB of pixels (a screen-wide table is several). */
    private val regions = object : LruCache<String, Bitmap>(32 shl 20) {
        override fun sizeOf(key: String, value: Bitmap) = value.byteCount
    }
    private val rendering = HashMap<String, Cancel>()

    /** The accent for the reading theme's paper (`paperAccent`): the selection, its handles and the place marked. */
    var accent = MARK
        set(v) {
            if (field == v) return
            field = v
            list.invalidate()
            startHandle.invalidate()
            endHandle.invalidate()
        }

    var padTop = 0
        set(v) {
            if (field == v) return
            field = v
            list.setPadding(0, v, 0, padBottom)
        }
    var padBottom = 0
        set(v) {
            if (field == v) return
            field = v
            list.setPadding(0, padTop, 0, v)
        }

    init {
        list.layoutManager = layoutManager
        list.adapter = adapter
        list.clipToPadding = false
        list.itemAnimator = null
        list.setItemViewCacheSize(8)
        addView(list, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        spinner.isIndeterminate = true
        spinner.visibility = GONE
        addView(spinner, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.CENTER))
        list.addItemDecoration(Highlight())
        list.addOnItemTouchListener(Gestures())
        for (h in listOf(startHandle, endHandle)) addView(h, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))
        list.addOnScrollListener(object : RecyclerView.OnScrollListener() {
            override fun onScrollStateChanged(rv: RecyclerView, state: Int) {
                if (state == RecyclerView.SCROLL_STATE_DRAGGING) pending = null
                if (state == RecyclerView.SCROLL_STATE_IDLE) host.onSettled()
            }

            override fun onScrolled(rv: RecyclerView, dx: Int, dy: Int) {
                if (dy != 0 && selected() != null) {
                    placeHandles()
                    mode?.hide(ActionMode.DEFAULT_HIDE_DURATION.toLong())
                }
                if (!shown) return
                middlePage()?.let(host::onPage)
                loadMore()
            }
        })
        // A fling asks for the next window at once: it goes further than a window's margin.
        list.onFlingListener = object : RecyclerView.OnFlingListener() {
            override fun onFling(vx: Int, vy: Int): Boolean {
                loadMore(fling = vy)
                return false
            }
        }
        // The page shows until the flow is ready (up to 150 ms; then the flow, with progress).
        visibility = INVISIBLE
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        if (list.itemDecorationCount == 0) list.addItemDecoration(marker)
    }

    override fun onDetachedFromWindow() {
        super.onDetachedFromWindow()
        mode?.finish()
        generation++
        above?.cancel()
        below?.cancel()
        rendering.values.forEach { it.cancel() }
        flowing.shutdown()
        drawing.shutdown()
        // Done with (its threads are): its rows, views and pictures let go now, not when the last
        // reference goes (an accessibility service's snapshot of the screen can keep the view a while).
        list.adapter = null
        rows = ArrayList()
        regions.evictAll()
    }

    /**
     * [task] on this thread, unless the flow's been taken off the window (its threads shut down): a start posted for once it
     * had its size can come after that, when the app's rebuilt at once (a language changed as a document opens).
     */
    private fun java.util.concurrent.ExecutorService.later(task: Runnable) {
        if (!isShutdown) execute(task)
    }

    // ---- Style

    /** The text's width: the view's less its margins, at most a comfortable line's. */
    private fun textWidth(w: Int = width): Int {
        val dp = resources.displayMetrics.density
        val margin = (if (w > 500 * dp) 32 else 20) * dp
        return max(80 * dp, min(w - 2 * margin, style.maxLineWidth(context))).roundToInt()
    }

    private fun leftMargin(w: Int = width) = (w - textWidth(w)) / 2

    /** The reading style or the system's light or dark changed: every row set again, the place kept. */
    fun setStyle(s: ReadingStyle, dark: Boolean) {
        val first = size == 0f
        if (!first && s == style && dark == systemDark && size == s.size(context)) return
        style = s
        systemDark = dark
        colors = s.colors(dark)
        size = s.size(context)
        setBackgroundColor(colors.background)
        list.setBackgroundColor(colors.background)
        if (first || rows.isEmpty()) return
        // Set again off the main thread, the place kept.
        remake(topPlace())
    }

    /** Every row set and measured again off the main thread (a new size or face), then put back at [place]. */
    private fun remake(place: Pair<Int, Float>?) {
        clearSelection()
        val gen = ++generation
        // A run of tiles as its figures and captions, grouped again at the new size.
        val blocks = rows.flatMap { r -> r.tiles?.blocks ?: listOf(r.block) }
        val asText = rows.flatMap { r -> r.tiles?.blocks?.map { false } ?: listOf(r.asText) }
        val w = width
        val s = style
        val c = colors
        val sz = size
        params(true, s, sz)
        params(false, s, sz)
        flowing.later {
            // Each table as it was shown (its cells or its region), measured that way.
            val made = group(blocks.mapIndexed { i, b -> make(b, s, c, sz, w, asText[i]) }.also { tighten(it, s, sz) }, s, c, sz, w)
            main.post {
                if (gen != generation) return@post
                rows = ArrayList(made)
                setWidth = w
                adapter.notifyItemRangeChanged(0, rows.size)
                place?.let { scroll(it.first, it.second) }
                loadMore()
            }
        }
    }

    // ---- Rows

    private val links = object : ReadingStyle.Links {
        override fun note(n: Int) = object : ClickableSpan() {
            override fun onClick(v: View) = showNote(n, v, this)
            override fun updateDrawState(ds: TextPaint) {}
        }

        override fun noteName(mark: String): String = resources.getString(R.string.footnote, mark)

        override fun page(page: Int, top: Float) = object : ClickableSpan() {
            override fun onClick(v: View) = show(page, if (top.isNaN()) 0f else top)
            override fun updateDrawState(ds: TextPaint) {
                ds.isUnderlineText = true
            }
        }

        override fun uri(uri: String) = object : ClickableSpan() {
            // The reader checks it again: a refused one says so in the pill.
            override fun onClick(v: View) {
                host.onUri(uri)
            }

            override fun updateDrawState(ds: TextPaint) {
                ds.isUnderlineText = true
            }
        }
    }

    /** A text view as the rows use it, so text measured for one fits all. */
    private fun configure(tv: TextView, hyphenated: Boolean, s: ReadingStyle = style, sz: Float = size) {
        tv.setTextSize(android.util.TypedValue.COMPLEX_UNIT_PX, sz)
        tv.typeface = s.body
        tv.includeFontPadding = false
        tv.breakStrategy = LineBreaker.BREAK_STRATEGY_HIGH_QUALITY
        tv.hyphenationFrequency = if (hyphenated) Layout.HYPHENATION_FREQUENCY_NORMAL else Layout.HYPHENATION_FREQUENCY_NONE
        // Each paragraph in its own text's direction, numbers alone left to right (as on iOS), not
        // the window's.
        tv.textDirection = View.TEXT_DIRECTION_FIRST_STRONG_LTR
    }

    private val templates = HashMap<String, PrecomputedText.Params>()

    /** Measures for a style (made on the main thread, used on the flow's). */
    private fun params(hyphenated: Boolean, s: ReadingStyle, sz: Float): PrecomputedText.Params {
        val key = "$hyphenated:${s.sans}:$sz"
        synchronized(templates) { templates[key]?.let { return it } }
        val tv = TextView(context)
        configure(tv, hyphenated, s, sz)
        val p = tv.textMetricsParams
        synchronized(templates) { templates[key] = p }
        return p
    }

    /** [text] measured (off the main thread), and its height at width [w]'s text width. */
    private fun precompute(text: CharSequence, b: FlowBlock, w: Int, s: ReadingStyle = style, sz: Float = size): Pair<CharSequence, Int> {
        val p = synchronized(templates) { templates["${s.hyphenated(b)}:${s.sans}:$sz"] } ?: return text to 0
        val pre = runCatching { PrecomputedText.create(text, p) }.getOrNull() ?: return text to 0
        if (w <= 0) return pre to 0
        val tw = textWidth(w)
        val l = StaticLayout.Builder.obtain(pre, 0, pre.length, p.textPaint, tw)
            .setBreakStrategy(p.breakStrategy).setHyphenationFrequency(p.hyphenationFrequency).setIncludePad(false).setTextDirection(p.textDirection).build()
        return pre to l.height
    }

    /** A block's row: its text set and measured (on the flow's thread), its height at width [w]. A
     *  table shows its cells when [asText], by default when ruled (as on the desktop: a ruled table's
     *  cells read well, an unruled one's are a guess), else its page region. */
    private fun make(b: FlowBlock, s: ReadingStyle, c: ReadingStyle.Colors, sz: Float, w: Int, asText: Boolean = b.ruled): Row {
        val (top, bottom) = s.padding(b.kind, sz)
        b.region?.let { r ->
            if (b.kind != FlowBlock.Kind.TABLE) return Row(b, null, top + regionHeight(r, w, sz) + bottom)
            return Row(b, null, top + (if (asText) cells(b, sz, textWidth(w)).height else regionHeight(r, w, sz)) + controls + bottom, asText)
        }
        if (b.kind == FlowBlock.Kind.PAGE) return Row(b, null, markerHeight + if (!b.reflows) bannerHeight else 0)
        val t = s.text(b, c, sz, links) ?: return Row(b, null, 0)
        val (pre, h) = precompute(t, b, w, s, sz)
        return Row(b, pre, top + h + bottom)
    }

    /**
     * Runs of short paragraphs set close, as lines of one block (as on the desktop and iOS): a title
     * block's names and affiliations, an address. Short: two lines and ten words at most, not ending
     * as a sentence or a lead-in does. Within a window (a run is on a page, and a page in one window).
     */
    private fun tighten(made: List<Row>, s: ReadingStyle, sz: Float) {
        val (_, normal) = s.padding(FlowBlock.Kind.PARA, sz)
        val close = closeGap(sz)
        for (k in 0 until made.size - 1) {
            if (short(made[k].block) && short(made[k + 1].block)) {
                made[k].tight = true
                made[k].height -= normal - close
            }
        }
    }

    private fun short(b: FlowBlock): Boolean {
        if (b.kind != FlowBlock.Kind.PARA) return false
        val t = b.text.trimEnd()
        return b.source.sumOf { it.lineCount } <= 2 && t.split(Regex("\\s+")).count { it.isNotEmpty() } <= 10 && t.lastOrNull() !in SENTENCE_ENDS
    }

    private fun closeGap(sz: Float) = (0.2f * sz).roundToInt()

    /**
     * The core's runs of figures (each with its caption, or one caption under them all) as one row of tiles, as the
     * desktop's: a page's marker inside a run comes after it. A run is in one window. On the flow's thread.
     */
    private fun group(made: List<Row>, s: ReadingStyle, c: ReadingStyle.Colors, sz: Float, w: Int): List<Row> {
        // Each row by its block's window and place in it, as a run names them (every window's rows when set again).
        val at = HashMap<Long, Int>(made.size * 2)
        made.forEachIndexed { k, r -> at[(r.block.firstPage.toLong() shl 32) or r.block.index.toLong()] = k }
        val taken = BooleanArray(made.size)
        val out = ArrayList<Row>(made.size)
        for ((k, r) in made.withIndex()) {
            if (taken[k]) continue
            val run = r.block.run
            fun row(i: Int) = at[(r.block.firstPage.toLong() shl 32) or i.toLong()]
            // Its figures' rows and their captions' (-1: named but not here), and its caption under them all.
            val figures = run?.figures?.map { (f, own) -> row(f) to own?.let { row(it) ?: -1 } }
            val shared = run?.shared?.let { row(it) ?: -1 }
            if (run == null || figures == null || shared == -1 || figures.any { (f, own) -> f == null || own == -1 || made[f].block.kind != FlowBlock.Kind.FIGURE }) {
                out += r
                continue
            }
            out += tiles(figures.map { (f, own) -> made[f!!].block to own?.let { made[it].block } }, shared?.let { made[it].block }, run.rtl, s, c, sz, w)
            figures.forEach { (f, own) -> taken[f!!] = true; own?.let { taken[it] = true } }
            shared?.let { taken[it] = true }
        }
        underPictures(out, s, sz, w)
        return out
    }

    /**
     * A caption under a picture on its own narrower than the column, set under it: as wide as it and centred (as the
     * desktop's and iOS's: Attention's Figure 1 had its caption at the column's edge), measured at that width.
     */
    private fun underPictures(rows: List<Row>, s: ReadingStyle, sz: Float, w: Int) {
        for (k in 1 until rows.size) {
            val r = rows[k]
            val p = rows[k - 1]
            val region = p.block.region
            if (r.block.kind != FlowBlock.Kind.CAPTION || r.text == null || p.block.kind != FlowBlock.Kind.FIGURE || region == null || p.tiles != null) continue
            val pw = regionSize(region, w, sz).first
            if (pw <= 0 || pw >= textWidth(w) - 37 * dp) continue
            val (top, bottom) = s.padding(r.block.kind, sz)
            val (pre, h) = measureAt(r.text!!, r.block, pw, s, sz)
            r.text = pre
            r.height = top + h + bottom
            r.under = pw
        }
    }

    /** Whether the document reads right to left around row [i] (a lone figure's, for the image viewer): the words after it, else before (a figure's own text is its alt). */
    private fun rtl(made: List<Row>, i: Int): Boolean {
        fun words(r: Row) = r.block.kind != FlowBlock.Kind.FIGURE && r.block.kind != FlowBlock.Kind.PAGE && r.block.text.isNotBlank()
        val near = made.drop(i).firstOrNull(::words) ?: made.take(i).lastOrNull(::words) ?: return false
        for (ch in near.block.text) when (Character.getDirectionality(ch)) {
            Character.DIRECTIONALITY_RIGHT_TO_LEFT, Character.DIRECTIONALITY_RIGHT_TO_LEFT_ARABIC -> return true
            Character.DIRECTIONALITY_LEFT_TO_RIGHT -> return false
        }
        return false
    }

    /**
     * A run's row of tiles at width [w]: rows about nine lines tall across the text's width (the core's reader_justify), 6 dp apart, each
     * tile its figure's shape; a last row that doesn't fill as tall as its tallest figure would be alone, at least the
     * row's height, never wider than the column. Right to left when the document reads so. Captions set and measured.
     */
    private fun tiles(figures: List<Pair<FlowBlock, FlowBlock?>>, shared: FlowBlock?, rtl: Boolean, s: ReadingStyle, c: ReadingStyle.Colors, sz: Float, w: Int): Row {
        val width = textWidth(w)
        val target = 9f * sz
        val gap = (6 * dp).roundToInt()
        val under = (4 * dp).roundToInt()
        val aspects = figures.map { (b, _) -> b.region!!.let { r -> max(r.width, 1f) / max(r.height, 1f) } }
        fun caption(b: FlowBlock?, at: Int): Pair<CharSequence?, Int> {
            val t = b?.let { s.text(it, c, sz, links) } ?: return null to 0
            return measureAt(t, b, at, s, sz)
        }
        val placed = ArrayList<Tile>()
        var y = 0
        val packed = Native.justify(aspects.toFloatArray(), width.toFloat(), target, gap.toFloat()) ?: IntArray(0)
        for ((range, fills) in (0 until packed.size / 3).map { (packed[it * 3] until packed[it * 3 + 1]) to (packed[it * 3 + 2] != 0) }) {
            val room = width - gap * (range.count() - 1)
            val sum = range.sumOf { aspects[it].toDouble() }.toFloat()
            val most = room / max(sum, 1e-3f)
            val tall = if (fills) most else min(most, range.map { regionSize(figures[it].first.region!!, w, sz).second.toFloat() }.fold(target, ::max))
            val h = tall.roundToInt()
            var x = 0
            var rowH = h
            for ((n, k) in range.withIndex()) {
                val tw = if (fills && n == range.count() - 1) room - range.take(n).sumOf { (aspects[it] * tall).roundToInt() } else (aspects[k] * tall).roundToInt()
                val (own, ownH) = caption(figures[k].second, tw)
                placed += Tile(figures[k].first, if (rtl) width - x - tw else x, y, tw, h, own, figures[k].second, ownH)
                if (own != null) rowH = max(rowH, h + under + ownH)
                x += tw + gap
            }
            y += rowH + gap
        }
        y -= gap
        val (sharedText, sharedH) = caption(shared, width)
        val sharedY = if (sharedText != null) y + under else y
        val height = sharedY + sharedH
        val (top, figureBottom) = s.padding(FlowBlock.Kind.FIGURE, sz)
        val bottom = if (shared != null || figures.last().second != null) s.padding(FlowBlock.Kind.CAPTION, sz).second else figureBottom
        val blocks = figures.flatMap { (f, own) -> listOfNotNull(f, own) } + listOfNotNull(shared)
        return Row(figures[0].first, null, top + height + bottom).also { it.tiles = Tiles(placed, sharedText, shared, sharedY, sharedH, height, blocks, rtl) }
    }

    /** [text] measured (off the main thread) at a width of [tw] pixels: its height. */
    private fun measureAt(text: CharSequence, b: FlowBlock, tw: Int, s: ReadingStyle, sz: Float): Pair<CharSequence, Int> {
        val p = synchronized(templates) { templates["${s.hyphenated(b)}:${s.sans}:$sz"] } ?: return text to 0
        val pre = runCatching { PrecomputedText.create(text, p) }.getOrNull() ?: return text to 0
        val l = StaticLayout.Builder.obtain(pre, 0, pre.length, p.textPaint, max(1, tw))
            .setBreakStrategy(p.breakStrategy).setHyphenationFrequency(p.hyphenationFrequency).setIncludePad(false).setTextDirection(p.textDirection).build()
        return pre to l.height
    }

    /** A caption beside row [i]'s figure or table (a figure's under it, a table's usually over it),
     *  past the run of figures it's one of (attention's Figure 2 is two pictures, one caption). */
    private fun captioned(i: Int): Boolean {
        fun from(step: Int): Boolean {
            var j = i + step
            while (rows.getOrNull(j)?.block?.kind == FlowBlock.Kind.FIGURE) j += step
            return rows.getOrNull(j)?.block?.kind == FlowBlock.Kind.CAPTION
        }
        return from(1) || from(-1)
    }

    /** A row's padding above and below: its kind's, less below when it's set close to the next. */
    private fun padding(r: Row): Pair<Int, Int> {
        val (top, bottom) = style.padding(r.block.kind, size)
        return top to if (r.tight) closeGap(size) else bottom
    }

    private val dp get() = resources.displayMetrics.density
    private val markerHeight get() = (40 * dp).roundToInt()
    private val bannerHeight get() = (72 * dp).roundToInt()
    private val controls get() = (48 * dp).roundToInt()

    /**
     * A region's size on screen, its shape kept, at most the text's width: at the scale the reading text has to the page's
     * body text (as the desktop's), so a logo or a small photo is its size beside the words, not the column's width. A
     * document with no text: at most 1.6 times its size on the page.
     */
    private fun regionSize(r: FlowBlock.Region, w: Int = width, sz: Float = size): Pair<Int, Int> {
        val scaled = if (r.bodySize > 1f) r.width * sz / r.bodySize else r.width * 1.6f * dp
        val rw = max(1f, min(textWidth(w).toFloat(), scaled))
        return rw.roundToInt() to (rw * r.height / max(r.width, 1f)).roundToInt()
    }

    private fun regionHeight(r: FlowBlock.Region, w: Int, sz: Float = size) = regionSize(r, w, sz).second

    private fun regionKey(b: FlowBlock, w: Int? = null): String? = b.region?.let { r -> "${r.page}:${r.x0.toInt()}:${r.y0.toInt()}:${r.width.toInt()}:${w ?: regionSize(r).first}" }

    /** The region drawn from its page at the screen's pixels ([w] wide: a tile's, else its own), off the main thread. */
    private fun render(b: FlowBlock, w: Int = b.region?.let { regionSize(it).first } ?: 0) {
        val r = b.region ?: return
        val key = regionKey(b, w) ?: return
        val doc = host.document ?: return
        if (regions.get(key) != null || rendering.containsKey(key)) return
        // At most 2,048 pixels tall: a tall region is drawn a little softer, not a huge image.
        if (!r.x0.isFinite() || !r.y0.isFinite() || !r.x1.isFinite() || !r.y1.isFinite() ||
            r.x1 <= r.x0 || r.y1 <= r.y0 || r.x1 <= 0f || r.y1 <= 0f
        ) return
        var scale = min(w / max(r.width, 1f), 2048f / max(r.height, 1f))
        if (!scale.isFinite() || scale <= 0f) return
        var x = 0
        var y = 0
        var pw = 0
        var ph = 0
        while (true) {
            x = floor(r.x0 * scale).toInt().coerceAtLeast(0)
            y = floor(r.y0 * scale).toInt().coerceAtLeast(0)
            if (x >= Int.MAX_VALUE || y >= Int.MAX_VALUE) return
            pw = max(1, ceil(r.x1 * scale).toInt() - x)
            ph = max(1, ceil(r.y1 * scale).toInt() - y)
            if (ph <= 2048) break
            val next = scale * 2047f / ph
            if (!(next > 0f && next < scale)) break
            scale = next
        }
        val renderScale = scale
        val rx = x
        val ry = y
        val rpw = pw
        val rph = ph
        val cancel = Cancel()
        rendering[key] = cancel
        drawing.later {
            val bmp = runCatching { createBitmap(rpw, rph) }.getOrNull()
            val ok = bmp != null && runCatching { doc.renderInto(r.page, renderScale, rx, ry, rpw, rph, bmp, cancel) }.getOrDefault(-1) == 0
            main.post {
                rendering.remove(key)
                cancel.close()
                if (!ok || bmp == null) return@post
                regions.put(key, bmp)
                for (i in 0 until list.childCount) when (val v = list.getChildAt(i)) {
                    is RegionRow -> if (v.key == key) v.set(bmp)
                    is TilesRow -> v.set(key, bmp)
                }
            }
        }
    }

    // ---- Loading

    /** The flow begins again at page [page], [y] (page points) on it, the window there first; [mark]: the place marked for a moment. */
    fun start(page: Int, y: Float, mark: Boolean = false) {
        clearSelection()
        val doc = host.document ?: return
        val n = host.pageCount
        val p = page.coerceIn(0, max(n - 1, 0))
        val gen = ++generation
        above?.cancel()
        below?.cancel()
        above = null
        startedAt = SystemClock.uptimeMillis()
        // From the page before, so there's text above the place to put at the view's top.
        val from = max(0, p - 1)
        val count = min(FIRST_WINDOW + p - from, n - from)
        if (count <= 0) return
        val cancel = Cancel()
        below = cancel
        if (!shown) main.postDelayed({
            if (!shown && gen == generation) {
                visibility = VISIBLE
                spinner.visibility = VISIBLE
            }
        }, 150)
        val s = style
        val c = colors
        val sz = size
        val w = width
        params(true, s, sz)
        params(false, s, sz)
        flowing.later {
            val t0 = SystemClock.uptimeMillis()
            val blocks = doc.flow(from, count, cancel)
            val ms = SystemClock.uptimeMillis() - t0
            val made = blocks?.map { make(it, s, c, sz, w) }?.also { tighten(it, s, sz) }?.let { group(it, s, c, sz, w) }
            main.post {
                cancel.close()
                if (gen != generation || made == null) return@post
                below = null
                val old = rows.size
                rows = ArrayList(made)
                setWidth = w
                lo = from
                hi = from + count
                adapter.notifyItemRangeRemoved(0, old)
                adapter.notifyItemRangeInserted(0, rows.size)
                val target = row(p, y)
                pending = if (scroll(target.first, target.second)) null else p to y
                spinner.visibility = GONE
                visibility = VISIBLE
                if (mark && target.first in rows.indices) mark(target.first, target.second)
                val first = !shown
                shown = true
                Log.i(TAG, "reading window-ms=$ms shown-ms=${SystemClock.uptimeMillis() - startedAt} pages=$count blocks=${made.size}")
                host.onShown(p)
                post { middlePage()?.let(host::onPage) }
                if (first) post { focusRow(target.first) }
                post { loadMore() }
            }
        }
    }

    /** Pixels of rows past the view's bottom (or above its top), as measured when they were set. */
    private fun beyond(bottom: Boolean): Int {
        if (rows.isEmpty()) return 0
        if (bottom) {
            val last = layoutManager.findLastVisibleItemPosition()
            if (last == RecyclerView.NO_POSITION) return 0
            val v = layoutManager.findViewByPosition(last)
            var px = (v?.bottom ?: 0) - (list.height - list.paddingBottom)
            for (i in last + 1 until rows.size) px += rows[i].height
            return px
        }
        val first = layoutManager.findFirstVisibleItemPosition()
        if (first == RecyclerView.NO_POSITION) return 0
        val v = layoutManager.findViewByPosition(first)
        var px = list.paddingTop - (v?.top ?: 0)
        for (i in 0 until first) px += rows[i].height
        return px
    }

    /** Windows asked for where the reader is near an end (further for a fling); one far from the reader let go. */
    private fun loadMore(fling: Int = 0) {
        if (rows.isEmpty() || width == 0) return
        val screen = max(list.height, 1)
        val n = host.pageCount
        val down = beyond(true)
        val up = beyond(false)
        val margin = AHEAD * screen
        if (hi < n && below == null && (down < margin || fling > 0)) load(hi, min(WINDOW, n - hi), false)
        if (lo > 0 && above == null && (up < margin || fling < 0)) load(max(0, lo - WINDOW), lo - max(0, lo - WINDOW), true)
        // Scrolled away from a window still to come: it's let go, and asked for again on return.
        if (down > 2 * margin) below?.let { it.cancel(); below = null }
        if (up > 2 * margin) above?.let { it.cancel(); above = null }
    }

    private fun load(first: Int, count: Int, isAbove: Boolean) {
        if (count <= 0) return
        val doc = host.document ?: return
        val cancel = Cancel()
        val gen = generation
        if (isAbove) above = cancel else below = cancel
        val s = style
        val c = colors
        val sz = size
        val w = width
        flowing.later {
            if (gen != generation) return@later
            val blocks = doc.flow(first, count, cancel)
            val made = blocks?.map { make(it, s, c, sz, w) }?.also { tighten(it, s, sz) }?.let { group(it, s, c, sz, w) }
            main.post {
                cancel.close()
                if (gen != generation || made == null || (if (isAbove) above else below) !== cancel) return@post
                val t0 = SystemClock.uptimeMillis()
                if (isAbove) {
                    above = null
                    if (first + count != lo) return@post
                    // Put in above: the list keeps its first visible row where it is.
                    rows.addAll(0, made)
                    adapter.notifyItemRangeInserted(0, made.size)
                    lo = first
                    pending?.let { (p, y) ->
                        val t = row(p, y)
                        if (scroll(t.first, t.second)) pending = null
                    }
                } else {
                    below = null
                    if (first != hi) return@post
                    val at = rows.size
                    rows.addAll(made)
                    adapter.notifyItemRangeInserted(at, made.size)
                    hi = first + count
                }
                trim()
                Log.i(TAG, "reading window above=$isAbove pages=$count blocks=${made.size} main-ms=${SystemClock.uptimeMillis() - t0} rows=${rows.size}")
                post { loadMore() }
            }
        }
    }

    /** Past [KEPT_PAGES] flowed, the windows farthest from the reader go. */
    private fun trim() {
        if (hi - lo <= KEPT_PAGES) return
        val top = topPlace() ?: return
        val page = rows[top.first].block.page
        if (page - lo > hi - page) {
            val cut = lo + WINDOW
            val n = rows.indexOfFirst { it.block.page >= cut }.takeIf { it >= 0 } ?: return
            if (n <= 0 || n >= top.first) return
            repeat(n) { rows.removeAt(0) }
            adapter.notifyItemRangeRemoved(0, n)
            lo = cut
        } else {
            val cut = hi - WINDOW
            val first = rows.indexOfFirst { it.block.page >= cut }
            if (first < 0 || first <= top.first + 1) return
            val gone = rows.size - first
            while (rows.size > first) rows.removeAt(rows.size - 1)
            adapter.notifyItemRangeRemoved(first, gone)
            hi = cut
        }
    }

    // ---- Selection: one through the flow in reading order (each text row, a text table's cells one after another)

    /** A place in the flow's text: a block (its key), which of its texts (a text table's cell; a text row has one), a character. */
    private data class Spot(val key: String, val part: Int, val at: Int)

    private var selStart: Spot? = null
    private var selEnd: Spot? = null
    /** Select all: the whole document, copied from its start to its end (its rows laid out drawn so). */
    private var all = false
    private var mode: ActionMode? = null
    private val origin = android.graphics.Rect()

    private fun rowOf(key: String) = rows.indexOfFirst { it.block.key == key }

    /** Each text row's layout for the selection (see [layoutOf]), by its text and width. */
    private val shadows = java.util.WeakHashMap<CharSequence, android.text.Layout>()

    /**
     * [tv]'s layout for finding and drawing places in it. A row's PrecomputedText draws as it should, but its layout's
     * positions across a line are wrong (every character after a line's first reports the line's end: a long press picked
     * the line's first or last word); the same spans set again from a plain copy, at the same width and settings, break
     * into the same lines and give each character's place. A table's cells (plain text) use their own.
     */
    private fun layoutOf(tv: TextView): android.text.Layout? {
        val l = tv.layout ?: return null
        val text = tv.text
        if (text !is PrecomputedText) return l
        shadows[text]?.takeIf { it.width == l.width }?.let { return it }
        val copy = SpannableString(text)
        val made = StaticLayout.Builder.obtain(copy, 0, copy.length, tv.paint, l.width)
            .setBreakStrategy(tv.breakStrategy).setHyphenationFrequency(tv.hyphenationFrequency).setJustificationMode(tv.justificationMode)
            .setIncludePad(tv.includeFontPadding).setLineSpacing(tv.lineSpacingExtra, tv.lineSpacingMultiplier)
            .setTextDirection(android.text.TextDirectionHeuristics.FIRSTSTRONG_LTR).build()
        shadows[text] = made
        return made
    }

    /** The character nearest [x], [y] in [tv] (its own coordinates), or -1 when it isn't laid out. */
    private fun offsetIn(tv: TextView, x: Float, y: Float): Int {
        val l = layoutOf(tv) ?: return -1
        val line = l.getLineForVertical((y - tv.totalPaddingTop).toInt())
        return l.getOffsetForHorizontal(line, x - tv.totalPaddingLeft)
    }

    /** Whether [a] comes before [b] in reading order. */
    private fun before(a: Spot, b: Spot): Boolean {
        val ra = rowOf(a.key)
        val rb = rowOf(b.key)
        return if (ra != rb) ra < rb else if (a.part != b.part) a.part < b.part else a.at < b.at
    }

    /** The selection, its start and end, or null with none (or once a row of it has gone, a far window let go). */
    private fun selected(): Pair<Spot, Spot>? {
        val a = selStart ?: return null
        val b = selEnd ?: return null
        return if (rowOf(a.key) < 0 || rowOf(b.key) < 0) null else a to b
    }

    /** A laid-out row's texts, in reading order: a text row itself, a text table's cells. */
    private fun parts(v: View): List<TextView> = when (v) {
        is TextView -> listOf(v)
        is RegionRow -> v.cellViews()
        else -> emptyList()
    }

    /** A view's top left in the list (through a table's sideways scroll). */
    private fun originOf(v: View): android.graphics.Rect {
        origin.set(0, 0, 0, 0)
        list.offsetDescendantRectToMyCoords(v, origin)
        return origin
    }

    private fun viewOf(key: String): View? = rowOf(key).takeIf { it >= 0 }?.let { list.findViewHolderForAdapterPosition(it)?.itemView }

    private fun partOf(s: Spot): TextView? = viewOf(s.key)?.let { parts(it).getOrNull(s.part) }

    /** The place in the text at [x], [y] (the list's), or null off any text (a figure, a page's marker). */
    private fun spotAt(x: Float, y: Float): Spot? {
        val v = list.findChildViewUnder(x, y.coerceIn(list.paddingTop.toFloat(), (list.height - list.paddingBottom - 1).toFloat())) ?: return null
        val i = list.getChildAdapterPosition(v).takeIf { it in rows.indices } ?: return null
        val ps = parts(v)
        for ((k, tv) in ps.withIndex()) {
            val o = originOf(tv)
            // A table's cell under the point; a text row, wherever in it.
            if (ps.size == 1 || (x >= o.left && x < o.left + tv.width && y >= o.top && y < o.top + tv.height)) {
                val at = offsetIn(tv, x - o.left, y - o.top)
                return if (at < 0) null else Spot(rows[i].block.key, k, at)
            }
        }
        return null
    }

    /** The word at [s] selected, the toolbar shown (a long press). */
    private fun selectWord(s: Spot) {
        val text = partOf(s)?.text?.toString() ?: return
        if (text.isEmpty()) return
        val words = java.text.BreakIterator.getWordInstance()
        words.setText(text)
        val at = s.at.coerceIn(0, text.length - 1)
        val end = words.following(at).takeIf { it != java.text.BreakIterator.DONE } ?: text.length
        val start = words.previous().takeIf { it != java.text.BreakIterator.DONE && it <= at } ?: 0
        all = false
        selStart = s.copy(at = start)
        selEnd = s.copy(at = max(end, start + 1).coerceAtMost(text.length))
        list.performHapticFeedback(android.view.HapticFeedbackConstants.LONG_PRESS)
        changed()
    }

    /** No selection (a tap, Back, the flow set again). */
    fun clearSelection() {
        if (selStart == null && mode == null) return
        all = false
        selStart = null
        selEnd = null
        mode?.finish()
        mode = null
        startHandle.visibility = GONE
        endHandle.visibility = GONE
        list.invalidate()
        host.onSelecting(false)
    }

    /** The selection moved: drawn, its handles placed, the toolbar shown (or moved). */
    private fun changed() {
        list.invalidate()
        placeHandles()
        if (mode == null) {
            host.onSelecting(true)
            mode = list.startActionMode(Toolbar(), ActionMode.TYPE_FLOATING)
        } else {
            mode?.invalidateContentRect()
        }
    }

    /** Where [s] is drawn: its x, its line's top and bottom (the list's), or null when it isn't laid out. */
    private fun placeOf(s: Spot): FloatArray? {
        val tv = partOf(s) ?: return null
        val l = layoutOf(tv) ?: return null
        val o = originOf(tv)
        val at = s.at.coerceIn(0, tv.text.length)
        val line = l.getLineForOffset(at)
        val x = o.left + tv.totalPaddingLeft + l.getPrimaryHorizontal(at)
        return floatArrayOf(x, (o.top + tv.totalPaddingTop + l.getLineTop(line)).toFloat(), (o.top + tv.totalPaddingTop + l.getLineBottom(line)).toFloat())
    }

    private fun placeHandles() {
        val (a, b) = selected() ?: return
        startHandle.place(placeOf(a))
        endHandle.place(placeOf(b))
    }

    /** Every row's text selected (the toolbar's Select all): copied as the whole document. */
    private fun selectAll() {
        if (rows.isEmpty()) return
        all = true
        selStart = Spot(rows.first().block.key, 0, 0)
        selEnd = Spot(rows.last().block.key, Int.MAX_VALUE, Int.MAX_VALUE)
        changed()
    }

    /**
     * [s] as the core's place (reader_flow_copy): its block's window and index there, the piece its text is (the texts a
     * reading view draws, reader.h's ReaderFlowPlace) and the offset in it. The rows draw what the pieces hold, with a list
     * item's marker and a footnote's mark before it, and a text table's empty cells too (the core's pieces are the cells that
     * hold something).
     */
    private fun placeIn(s: Spot): IntArray {
        val b = rows[rowOf(s.key)].block
        val (piece, at) = when {
            s.part == Int.MAX_VALUE -> -1 to -1
            b.kind == FlowBlock.Kind.TABLE -> cells(b, size, textWidth()).cells.take(s.part).count { it.text.isNotEmpty() } to s.at
            b.kind == FlowBlock.Kind.FOOTNOTE -> 0 to max(0, s.at - b.mark.length - 1)
            b.kind == FlowBlock.Kind.LIST -> listPiece(b, s.at)
            else -> 0 to s.at
        }
        return intArrayOf(b.firstPage, b.pageCount, b.index, piece, at)
    }

    /**
     * Offset [d] of a list's text (as ReadingStyle sets it: a line an item, its marker and a tab before it) as the core's
     * piece and offset: an item is one piece, a contents entry two (its title, its page number; the leader between them is
     * the title's end), as reader_flow_copy has them.
     */
    private fun listPiece(b: FlowBlock, d: Int): Pair<Int, Int> {
        var pos = 0
        var piece = 0
        for ((k, item) in b.items.withIndex()) {
            if (k > 0) pos++
            pos += (if (b.ordered) item.number ?: "${k + 1}." else "•").length + 1
            val len = item.spans.sumOf { it.text.length }
            val sp = item.spans
            val entry = sp.size >= 2 && sp.last().page >= 0 && sp[sp.size - 2].text.trim() == "…" && sp.last().text.length <= 6
            if (d <= pos + len || k == b.items.size - 1) {
                val off = (d - pos).coerceIn(0, len)
                if (!entry) return piece to off
                val title = sp.dropLast(2).sumOf { it.text.length }
                val dots = sp[sp.size - 2].text.length
                return when {
                    off <= title -> piece to off
                    off < title + dots -> piece to title
                    else -> piece + 1 to off - title - dots
                }
            }
            piece += if (entry) 2 else 1
            pos += len
        }
        return -1 to -1
    }

    /**
     * The selection as copying gives it (the core's rules, the same on every platform): its text, and the same as HTML (headings,
     * lists, tables with their merged cells; empty when the core has none), then [done] with them.
     */
    private fun copied(done: (String, String) -> Unit) {
        val doc = host.document ?: return
        val (from, to) = if (all) IntArray(5) to IntArray(5) else selected()?.let { (a, b) -> placeIn(a) to placeIn(b) } ?: return
        // Off the main thread (the windows at its ends are flowed again), not in the flow's (a window waits for nothing).
        Thread({
            val cancel = Cancel()
            val copy = try { doc.flowCopyWithHtml(from, to, cancel) } finally { cancel.close() }
            if (copy != null) main.post { done(copy.first, copy.second) }
        }, "reading-copy").start()
    }

    /** The selection drawn under each laid-out row's text it covers. */
    private inner class Highlight : RecyclerView.ItemDecoration() {
        private val path = android.graphics.Path()
        private val paint = Paint()

        override fun onDraw(c: Canvas, parent: RecyclerView, state: RecyclerView.State) {
            val (a, b) = selected() ?: return
            val ra = rowOf(a.key)
            val rb = rowOf(b.key)
            // The accent (the theme colour's, or Black and white's ink or graphite), light enough under each reading theme's text.
            paint.color = (accent and 0xFFFFFF) or ((if (style.dark(systemDark)) 0.38f else 0.28f) * 255).roundToInt().shl(24)
            for (j in 0 until parent.childCount) {
                val v = parent.getChildAt(j)
                val i = parent.getChildAdapterPosition(v)
                if (i < ra || i > rb) continue
                for ((k, tv) in parts(v).withIndex()) {
                    if (i == ra && k < a.part || i == rb && k > b.part) continue
                    val l = layoutOf(tv) ?: continue
                    val n = tv.text.length
                    val from = if (i == ra && k == a.part) a.at.coerceIn(0, n) else 0
                    val to = if (i == rb && k == b.part) b.at.coerceIn(0, n) else n
                    if (to <= from) continue
                    path.reset()
                    l.getSelectionPath(from, to, path)
                    val o = originOf(tv)
                    c.withTranslation((o.left + tv.totalPaddingLeft).toFloat(), (o.top + tv.totalPaddingTop).toFloat()) { drawPath(path, paint) }
                }
            }
        }
    }

    /** A long press selects the word under it; a tap, while there's a selection, clears it (nothing else). */
    private inner class Gestures : RecyclerView.SimpleOnItemTouchListener() {
        private var taken = false
        private val detector = android.view.GestureDetector(context, object : android.view.GestureDetector.SimpleOnGestureListener() {
            override fun onLongPress(e: MotionEvent) {
                spotAt(e.x, e.y)?.let(::selectWord)
            }

            override fun onSingleTapUp(e: MotionEvent): Boolean {
                if (selStart == null) return false
                clearSelection()
                taken = true
                return true
            }
        })

        override fun onInterceptTouchEvent(rv: RecyclerView, e: MotionEvent): Boolean {
            if (e.actionMasked == MotionEvent.ACTION_DOWN) taken = false
            detector.onTouchEvent(e)
            return taken
        }
    }

    /** One of the selection's ends, the system's own handle: dragged, it moves its end (the column scrolls near its edges). */
    private inner class Handle(private val start: Boolean) : View(context) {
        private val shape = TextView(context).let { if (start) it.textSelectHandleLeft else it.textSelectHandleRight }!!.mutate()
        private val hotspot = if (start) shape.intrinsicWidth * 3f / 4f else shape.intrinsicWidth / 4f
        private var grabX = 0f
        private var grabY = 0f
        private var lastX = 0f
        private var lastY = 0f
        private var dragging = false
        private val scroller = object : Runnable {
            override fun run() {
                if (!dragging) return
                val edge = 48 * dp
                val dy = when {
                    lastY < list.paddingTop + edge -> -(12 * dp).roundToInt()
                    lastY > list.height - list.paddingBottom - edge -> (12 * dp).roundToInt()
                    else -> 0
                }
                if (dy != 0) {
                    list.scrollBy(0, dy)
                    moveTo(lastX, lastY)
                }
                postOnAnimation(this)
            }
        }

        init {
            visibility = GONE
        }

        override fun onMeasure(w: Int, h: Int) = setMeasuredDimension(shape.intrinsicWidth, shape.intrinsicHeight)

        override fun onDraw(c: Canvas) {
            // In the theme's accent, as the selection is (the system's handle is its own blue).
            shape.setTint(accent)
            shape.setBounds(0, 0, width, height)
            shape.draw(c)
        }

        /** At [p] (x, its line's top and bottom), or hidden when that isn't laid out or is under the bars. */
        fun place(p: FloatArray?) {
            if (p == null || p[2] < list.paddingTop || p[2] > list.height - list.paddingBottom) {
                visibility = INVISIBLE
                return
            }
            translationX = p[0] - hotspot
            translationY = p[2]
            visibility = VISIBLE
        }

        @SuppressLint("ClickableViewAccessibility")
        override fun onTouchEvent(e: MotionEvent): Boolean {
            when (e.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    // The point aimed at: the handle's tip, half a line up (the finger's under the text, not on it).
                    grabX = e.x - hotspot
                    grabY = e.y + size * 0.6f
                    dragging = true
                    mode?.hide(Long.MAX_VALUE)
                    postOnAnimation(scroller)
                }
                MotionEvent.ACTION_MOVE -> {
                    lastX = translationX + e.x - grabX
                    lastY = translationY + e.y - grabY
                    moveTo(lastX, lastY)
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    dragging = false
                    mode?.hide(0)
                    mode?.invalidateContentRect()
                }
            }
            return true
        }

        private fun moveTo(x: Float, y: Float) {
            val s = spotAt(x, y) ?: return
            val (a, b) = selected() ?: return
            // An end never passes the other.
            if (start && before(s, b)) selStart = s
            if (!start && before(a, s)) selEnd = s
            all = false
            list.invalidate()
            placeHandles()
        }
    }

    /** The system's floating text toolbar over the selection: Copy, Share, Select all. */
    private inner class Toolbar : ActionMode.Callback2() {
        override fun onCreateActionMode(m: ActionMode, menu: android.view.Menu): Boolean {
            menu.add(0, COPY, 0, android.R.string.copy)
            menu.add(0, SHARE, 1, host.strings.share)
            menu.add(0, SELECT_ALL, 2, android.R.string.selectAll)
            return true
        }

        override fun onPrepareActionMode(m: ActionMode, menu: android.view.Menu) = false

        override fun onActionItemClicked(m: ActionMode, item: android.view.MenuItem): Boolean {
            when (item.itemId) {
                SELECT_ALL -> {
                    selectAll()
                    return true
                }
                // Both, so a paste into a document or a spreadsheet keeps its tables, lists and headings; plain text elsewhere.
                COPY -> copied { text, html ->
                    val clip = if (html.isNotEmpty()) android.content.ClipData.newHtmlText(null, text, html) else android.content.ClipData.newPlainText(null, text)
                    context.getSystemService(android.content.ClipboardManager::class.java).setPrimaryClip(clip)
                }
                SHARE -> copied { text, _ ->
                    runCatching {
                        val send = android.content.Intent(android.content.Intent.ACTION_SEND).setType("text/plain").putExtra(android.content.Intent.EXTRA_TEXT, text)
                        context.startActivity(android.content.Intent.createChooser(send, null))
                    }
                }
            }
            clearSelection()
            return true
        }

        override fun onDestroyActionMode(m: ActionMode) {
            if (mode === m) mode = null
        }

        override fun onGetContentRect(m: ActionMode, view: View, out: android.graphics.Rect) {
            val (a, b) = selected() ?: return
            val p = placeOf(a)
            val q = placeOf(b)
            val top = p?.get(1) ?: list.paddingTop.toFloat()
            val bottom = q?.get(2) ?: (list.height - list.paddingBottom).toFloat()
            out.set(0, top.roundToInt(), list.width, bottom.roundToInt())
        }
    }

    // ---- Places

    /** The row at the view's top and how far down it the top is (0 to 1). */
    fun topPlace(): Pair<Int, Float>? {
        val i = layoutManager.findFirstVisibleItemPosition()
        if (i == RecyclerView.NO_POSITION || i !in rows.indices) return null
        val v = layoutManager.findViewByPosition(i) ?: return null
        val f = if (v.height > 0) ((list.paddingTop - v.top).toFloat() / v.height).coerceIn(0f, 1f) else 0f
        return i to f
    }

    /**
     * The row holding page [page] at [y] (page points), and how far down it: the first block on the
     * page whose lines reach [y], the line there. At the top of a form's page, its number and the
     * line saying it's read as the page.
     */
    private fun row(page: Int, y: Float): Pair<Int, Float> {
        val at = lineRow(page, y)
        val before = rows.getOrNull(at.first - 1)?.block
        if (at.second == 0f && before != null && before.kind == FlowBlock.Kind.PAGE && before.page == page && !before.reflows) return at.first - 1 to 0f
        return at
    }

    private fun lineRow(page: Int, y: Float): Pair<Int, Float> {
        var last = -1
        for ((i, r) in rows.withIndex()) {
            // A figure or table: as far down its region.
            r.block.region?.let { reg ->
                if (reg.page == page) {
                    if (reg.y1 > y) return i to ((y - reg.y0) / max(reg.height, 1f)).coerceIn(0f, 1f)
                    last = i
                }
            }
            if (r.block.region != null) continue
            val src = r.block.source
            val at = src.indexOfFirst { it.page == page }
            if (at < 0) continue
            last = i
            val total = src.sumOf { it.lineCount }
            val before = src.take(at).sumOf { it.lineCount }
            val here = src[at]
            for (k in 0 until here.lineCount) if (here.rects[k * 4 + 3] > y) return i to if (total == 0) 0f else (before + k).toFloat() / total
        }
        if (last >= 0) return last to 0f
        return (rows.indexOfFirst { it.block.page >= page }.takeIf { it >= 0 } ?: 0) to 0f
    }

    /** Row [i], [fraction] down it, at the top of the view; false when the view couldn't go there (too little text below it). */
    private fun scroll(i: Int, fraction: Float): Boolean {
        if (i !in rows.indices) return true
        val h = layoutManager.findViewByPosition(i)?.height ?: rows[i].height
        layoutManager.scrollToPositionWithOffset(i, -(fraction * h).roundToInt())
        // Whether it got there shows once it's laid out; with more rows below to come it will.
        var below = 0
        for (k in i until rows.size) {
            below += rows[k].height
            if (below > list.height) return true
        }
        return hi >= host.pageCount
    }

    /**
     * The page of the line at the middle of the view (in the space under the bars): the page being read. At the
     * document's start, its first page (a short first page, a cover, never reaches the middle of a tall view).
     */
    fun middlePage(): Int? {
        if (rows.isEmpty()) return null
        if (lo == 0 && !list.canScrollVertically(-1)) return rows.first().block.page
        val y = list.paddingTop + (list.height - list.paddingTop - list.paddingBottom) / 2f
        val v = list.findChildViewUnder(list.width / 2f, y) ?: return if (rows.isNotEmpty() && (layoutManager.findLastVisibleItemPosition() == rows.size - 1)) rows.last().block.page else null
        val i = list.getChildAdapterPosition(v)
        if (i !in rows.indices) return null
        val b = rows[i].block
        b.region?.let { return it.page }
        val lines = b.source.flatMap { s -> List(s.lineCount) { s.page } }
        if (lines.isEmpty()) return b.page
        val f = if (v.height > 0) ((y - v.top) / v.height).coerceIn(0f, 0.999f) else 0f
        return lines[(f * lines.size).toInt()]
    }

    /** The page and point the top of the view shows (page points), from the top row's lines. */
    fun pagePlace(): Pair<Int, Float>? {
        val (i, f) = topPlace() ?: return null
        val b = rows[i].block
        b.region?.let { r -> return r.page to r.y0 + f * r.height }
        val lines = b.source.flatMap { s -> (0 until s.lineCount).map { s.page to s.rects[it * 4 + 1] } }
        if (lines.isEmpty()) return b.page to 0f
        return lines[min((f * lines.size).toInt(), lines.size - 1)]
    }

    /** The lines the top of the view shows on their page (up to three: page, x0, y0, x1, y1), to mark there when going back to the pages. */
    fun pageMark(): Pair<Int, RectF>? {
        val (i, f) = topPlace() ?: return null
        val b = rows[i].block
        b.region?.let { r ->
            val y = r.y0 + f * r.height
            return r.page to RectF(r.x0, y, r.x1, min(r.y1, y + 40))
        }
        val lines = b.source.flatMap { s -> (0 until s.lineCount).map { k -> s.page to RectF(s.rects[k * 4], s.rects[k * 4 + 1], s.rects[k * 4 + 2], s.rects[k * 4 + 3]) } }
        if (lines.isEmpty()) return null
        val at = min((f * lines.size).toInt(), lines.size - 1)
        val page = lines[at].first
        val shown = lines.drop(at).takeWhile { it.first == page }.take(3).map { it.second }
        return page to RectF(shown[0]).apply { shown.drop(1).forEach { union(it) } }
    }

    /** Goes to page [page] at [y]: scrolled there if it's flowed, else flowed there. */
    fun show(page: Int, y: Float) {
        if (page in lo until hi && rows.any { it.block.page == page }) {
            val t = row(page, y)
            pending = if (scroll(t.first, t.second)) null else page to y
            post { loadMore() }
        } else start(page, y)
    }

    /** TalkBack goes on from the paragraph the page showed (as VoiceOver does on iOS), once, as the flow first shows. */
    @SuppressLint("AccessibilityFocus")
    private fun focusRow(i: Int) {
        layoutManager.findViewByPosition(i)?.performAccessibilityAction(AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS, null)
    }

    // ---- The place marked: a thin bar beside the lines for 2 s, shown at once, then faded.

    private val marker by lazy { Marker() }

    private inner class Marker : RecyclerView.ItemDecoration() {
        val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = MARK }
        var key: String? = null
        var fraction = 0f
        var alpha = 0f

        override fun onDrawOver(c: Canvas, parent: RecyclerView, state: RecyclerView.State) {
            val k = key ?: return
            if (alpha <= 0f) return
            val i = rows.indexOfFirst { it.block.key == k }.takeIf { it >= 0 } ?: return
            val v = layoutManager.findViewByPosition(i) ?: return
            val (top, bottom) = padding(rows[i])
            val textH = max(v.height - top - bottom, 1)
            var at = max(0f, fraction * v.height - top)
            var line = size * 1.2f
            (v as? TextView)?.layout?.let { l ->
                val n = l.getLineForVertical(at.toInt().coerceAtMost(textH - 1))
                at = l.getLineTop(n).toFloat()
                line = (l.getLineBottom(n) - l.getLineTop(n)).toFloat()
            }
            val h = max(min(textH - at, line * 3), min(line, textH.toFloat()))
            val x = max(4 * dp, leftMargin() - 14 * dp)
            paint.color = accent
            paint.alpha = (alpha * 255).roundToInt()
            val y0 = v.top + top + at
            c.drawRoundRect(x, y0, x + 3 * dp, y0 + h, 1.5f * dp, 1.5f * dp, paint)
        }
    }
    private var fade: ValueAnimator? = null

    private fun mark(i: Int, fraction: Float) {
        fade?.cancel()
        marker.key = rows[i].block.key
        marker.fraction = fraction
        marker.alpha = 1f
        list.invalidateItemDecorations()
        val key = marker.key
        fade = ValueAnimator.ofFloat(1f, 0f).apply {
            startDelay = 2000
            duration = 300
            addUpdateListener {
                if (marker.key != key) return@addUpdateListener
                marker.alpha = it.animatedValue as Float
                list.invalidate()
            }
            start()
        }
    }

    // ---- Search

    private var query = ""
    /** The current hit: its block and which of the query's occurrences in it. */
    private var current: Pair<String, Int>? = null

    /**
     * The search changed: every occurrence in the flow highlighted, the current hit more; with
     * [reveal], the current hit brought into view (its pages flowed first if need be). [hit] is the
     * current match's page and first rectangle (x0, y0, x1, y1), [onPage] that page's match rectangles.
     */
    fun searchChanged(q: String, hit: Pair<Int, FloatArray>?, onPage: List<FloatArray>, reveal: Boolean) {
        val was = query
        query = q.trim()
        if (was.isEmpty() && query.isEmpty() && current == null) return
        current = null
        if (query.isNotEmpty() && hit != null) {
            val (page, r) = hit
            val meets = { b: FlowBlock, x: FloatArray -> b.source.any { s -> s.page == page && (0 until s.lineCount).any { k -> s.rects[k * 4] - 1 < x[2] && s.rects[k * 4 + 2] + 1 > x[0] && s.rects[k * 4 + 1] - 1 < x[3] && s.rects[k * 4 + 3] + 1 > x[1] } } }
            val i = rows.indexOfFirst { meets(it.block, r) }
            if (i >= 0) {
                val before = onPage.takeWhile { !it.contentEquals(r) }.count { meets(rows[i].block, it) }
                current = rows[i].block.key to before
                if (reveal) revealRow(i)
            } else if (reveal) {
                start(page, r[1])
                return
            }
        }
        for (k in 0 until list.childCount) {
            val v = list.getChildAt(k) as? TextView ?: continue
            val i = list.getChildAdapterPosition(v)
            if (i in rows.indices) runCatching { v.text = highlighted(i) }
        }
    }

    private val hitColor get() = 0x66FFD54F
    private val currentColor get() = 0xCCFF9800.toInt()

    /** Row [i]'s text with the query's occurrences marked (the current one more). */
    private fun highlighted(i: Int): CharSequence? {
        val t = rows[i].text ?: return null
        if (t is Spannable) t.getSpans(0, t.length, HitSpan::class.java).forEach { t.removeSpan(it) }
        if (query.isEmpty()) return t
        val at = occurrences(query, t.toString())
        if (at.isEmpty()) return t
        val s = t as? Spannable ?: SpannableString(t)
        val isCurrent = current?.first == rows[i].block.key
        for ((k, r) in at.withIndex()) s.setSpan(HitSpan(if (isCurrent && k == current?.second) currentColor else hitColor), r.first, r.last + 1, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        return s
    }

    private class HitSpan(color: Int) : BackgroundColorSpan(color)

    private fun revealRow(i: Int) {
        val t = rows[i].text
        val at = t?.let { occurrences(query, it.toString()) }.orEmpty()
        val o = current?.second ?: 0
        val fraction = if (t != null && t.isNotEmpty() && o in at.indices) at[o].first.toFloat() / t.length else 0f
        val v = layoutManager.findViewByPosition(i)
        if (v != null) {
            val y = v.top + fraction * v.height
            if (y > list.paddingTop + 20 * dp && y < list.height - list.paddingBottom - 60 * dp) return
        }
        val visible = list.height - list.paddingTop - list.paddingBottom
        val h = v?.height ?: rows[i].height
        layoutManager.scrollToPositionWithOffset(i, (visible / 3 - fraction * h).roundToInt())
        post { loadMore() }
    }

    // ---- Footnotes

    private var note: PopupWindow? = null

    private fun showNote(n: Int, from: View, span: Any) {
        // A footnote's number is the document's (reader_flow numbers them once per document), so it's looked up among every loaded window's.
        val i = rows.indexOfFirst { it.block.kind == FlowBlock.Kind.FOOTNOTE && it.block.note == n }.takeIf { it >= 0 } ?: return
        val text = rows[i].text ?: return
        note?.dismiss()
        val pad = (16 * dp).roundToInt()
        val tv = TextView(context).apply {
            configure(this, style.hyphenated(rows[i].block))
            setText(SpannableString(text.toString()).also { s -> (text as? Spanned)?.let { android.text.TextUtils.copySpansFrom(it, 0, it.length, null, s, 0) } })
            setTextColor(colors.ink)
            setPadding(pad, (14 * dp).roundToInt(), pad, (14 * dp).roundToInt())
            background = GradientDrawable().apply {
                setColor(this@FlowView.colors.background)
                cornerRadius = 10 * dp
                setStroke(max(1, dp.roundToInt()), this@FlowView.colors.line)
            }
            elevation = 8 * dp
        }
        val w = min(textWidth(), (360 * dp).roundToInt())
        tv.measure(MeasureSpec.makeMeasureSpec(w, MeasureSpec.EXACTLY), MeasureSpec.makeMeasureSpec((360 * dp).roundToInt(), MeasureSpec.AT_MOST))
        val popup = PopupWindow(tv, w, tv.measuredHeight, true).apply {
            elevation = 8 * dp
            isOutsideTouchable = true
        }
        val r = from.spanBounds((from as TextView).text, span) ?: android.graphics.Rect(0, 0, from.width, 0)
        val loc = IntArray(2)
        from.getLocationInWindow(loc)
        val edge = (8 * dp).roundToInt()
        val x = (loc[0] + r.left - w / 4).coerceIn(edge, max(edge, rootView.width - w - edge))
        val below = loc[1] + r.bottom + (6 * dp).roundToInt()
        val y = if (below + tv.measuredHeight < rootView.height - padBottom) below else loc[1] + r.top - tv.measuredHeight - (6 * dp).roundToInt()
        popup.showAtLocation(this, Gravity.NO_GRAVITY, x, y)
        note = popup
    }

    // ---- The rows' views

    private inner class Adapter : RecyclerView.Adapter<RecyclerView.ViewHolder>() {
        override fun getItemCount() = rows.size

        override fun getItemViewType(i: Int) = when {
            rows[i].block.kind == FlowBlock.Kind.PAGE -> PAGE
            rows[i].tiles != null -> TILES
            rows[i].block.region != null -> REGION
            else -> TEXT
        }

        override fun onCreateViewHolder(parent: ViewGroup, type: Int): RecyclerView.ViewHolder = object : RecyclerView.ViewHolder(
            when (type) {
                PAGE -> MarkerRow(context)
                REGION -> RegionRow(context)
                TILES -> TilesRow(context)
                // Not selectable on its own: the flow's one selection runs through every row (see Gestures).
                else -> TextView(context).apply { movementMethod = TapLinks }
            }.apply { layoutParams = RecyclerView.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT) },
        ) {}

        override fun onBindViewHolder(h: RecyclerView.ViewHolder, i: Int) {
            val r = rows[i]
            val b = r.block
            val (top, bottom) = padding(r)
            val left = leftMargin()
            val right = width - left - textWidth()
            when (val v = h.itemView) {
                is MarkerRow -> v.show(b, colors)
                is TilesRow -> {
                    v.setPadding(left, top, right, bottom)
                    r.tiles?.let { v.show(it, colors) }
                }
                is RegionRow -> {
                    v.setPadding(left, top, right, bottom)
                    v.show(b, r.asText, colors, captioned(i))
                    val key = regionKey(b)
                    v.key = key
                    if (!r.asText || b.kind != FlowBlock.Kind.TABLE) key?.let { regions.get(it) }?.let(v::set) ?: render(b)
                }
                is TextView -> {
                    configure(v, style.hyphenated(b))
                    // A caption under its picture: as wide as it, centred.
                    val under = r.under
                    if (under == null) v.setPadding(left, top, max(0, right), bottom) else (left + (textWidth() - under) / 2).let { l -> v.setPadding(l, top, max(0, width - l - under), bottom) }
                    v.textAlignment = if (under == null) View.TEXT_ALIGNMENT_GRAVITY else View.TEXT_ALIGNMENT_CENTER
                    v.setTextColor(colors.ink)
                    v.setLinkTextColor(colors.ink)
                    // The document's own headings are headings to TalkBack too (its heading navigation
                    // goes section by section, not only page by page).
                    v.isAccessibilityHeading = b.kind == FlowBlock.Kind.HEADING || b.kind == FlowBlock.Kind.TITLE
                    // Measured off the main thread for these settings; set as it is unless they don't match.
                    val t = if (query.isEmpty()) r.text else highlighted(i)
                    runCatching { v.text = t }.onFailure { v.text = t?.let { SpannableString(it.toString()) } }
                }
            }
        }

        // A row laid out ahead (kept in the list's cache, not bound again) takes its region drawn meanwhile as it comes on.
        override fun onViewAttachedToWindow(h: RecyclerView.ViewHolder) {
            (h.itemView as? RegionRow)?.let { v -> if (v.waiting) v.key?.let { regions.get(it) }?.let(v::set) }
            (h.itemView as? TilesRow)?.waiting()
        }

    }

    /** Between pages: the next page's number, small, between two hairlines; a form's page says it's read as the page. */
    private inner class MarkerRow(context: Context) : LinearLayout(context) {
        private val line = object : View(context) {
            val paint = Paint(Paint.ANTI_ALIAS_FLAG)
            val ink = TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
                textSize = android.util.TypedValue.applyDimension(android.util.TypedValue.COMPLEX_UNIT_SP, 11f, resources.displayMetrics)
                typeface = Typeface.create(Typeface.DEFAULT, Typeface.NORMAL)
                fontFeatureSettings = "tnum"
            }
            var label = ""

            override fun onDraw(c: Canvas) {
                val w = min(width - 40 * dp, 680 * dp)
                val x = (width - w) / 2
                val tw = ink.measureText(label)
                val cy = height / 2f
                paint.color = colors.line
                paint.strokeWidth = max(1f, dp / 2)
                c.drawLine(x, cy, (width - tw) / 2 - 8 * dp, cy, paint)
                c.drawLine((width + tw) / 2 + 8 * dp, cy, x + w, cy, paint)
                // Muted, not faint: 4.5:1 or more in every theme (faint is 3.0:1 on sepia).
                ink.color = colors.muted
                c.drawText(label, (width - tw) / 2, cy - (ink.ascent() + ink.descent()) / 2, ink)
            }
        }
        private val banner = LinearLayout(context).apply {
            orientation = HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        private val bannerText = TextView(context)
        private val bannerButton = TextView(context)

        init {
            orientation = VERTICAL
            addView(line, LayoutParams(LayoutParams.MATCH_PARENT, markerHeight))
            banner.addView(bannerText, LinearLayout.LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f))
            banner.addView(bannerButton, LinearLayout.LayoutParams(LayoutParams.WRAP_CONTENT, (48 * dp).roundToInt()))
            banner.minimumHeight = bannerHeight
            addView(banner, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
            line.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
            // Not a heading: TalkBack's have no levels, and a page's number among the document's headings stopped heading
            // navigation at every page (the desktop's is a heading of level 6, below the document's own). Go to page goes there.
        }

        fun show(b: FlowBlock, c: ReadingStyle.Colors) {
            val page = b.page + 1
            line.label = if (b.empty) "$page · ${host.strings.noText}" else "$page"
            line.contentDescription = if (b.empty) host.pageLabel(b.page) + ", " + host.strings.noText else host.pageLabel(b.page)
            line.invalidate()
            banner.visibility = if (b.reflows) GONE else VISIBLE
            if (!b.reflows) {
                val left = leftMargin()
                val pad = (8 * dp).roundToInt()
                banner.setPadding(left, pad, max(0, this@FlowView.width - left - textWidth()), pad)
                bannerText.text = host.strings.pageForm
                bannerText.setTextColor(c.muted)
                bannerText.textSize = 14f
                bannerButton.text = SpannableString(host.strings.showOnPage).apply { setSpan(android.text.style.UnderlineSpan(), 0, length, 0) }
                bannerButton.setTextColor(c.ink)
                bannerButton.textSize = 14f
                bannerButton.gravity = Gravity.CENTER
                bannerButton.setPadding((12 * dp).roundToInt(), 0, 0, 0)
                bannerButton.setOnClickListener { host.onShowPage(b.page, 0f) }
            }
        }
    }

    /** A region's pixels, its placeholder until they come; a tap, not a swipe across it. */
    private class Picture(context: Context) : View(context) {
        var bitmap: Bitmap? = null
        var key: String? = null
        val paint = Paint(Paint.FILTER_BITMAP_FLAG)
        var placeholder = 0
        private val to = android.graphics.Rect()
        private val slop = android.view.ViewConfiguration.get(context).scaledTouchSlop
        private var downX = 0f
        private var downY = 0f
        private var swiped = false

        override fun onDraw(c: Canvas) {
            val b = bitmap
            to.set(0, 0, width, height)
            if (b == null) c.drawColor(placeholder) else c.drawBitmap(b, null, to, paint)
        }

        // A tap, not a swipe across it: the list takes only up and down, so a sideways swipe that stays
        // on the picture would otherwise end as a click and open the page.
        override fun onTouchEvent(e: MotionEvent): Boolean {
            when (e.actionMasked) {
                MotionEvent.ACTION_DOWN -> { downX = e.x; downY = e.y; swiped = false }
                MotionEvent.ACTION_MOVE -> if (abs(e.x - downX) > slop || abs(e.y - downY) > slop) swiped = true
                MotionEvent.ACTION_UP -> if (!swiped) performClick()
            }
            return true
        }

        override fun performClick() = super.performClick()
    }

    /**
     * A run of figures as rows of tiles: each its region at its tile's size (a tap opens the image viewer), named "Figure,
     * page 3" (its alt text only with no caption), its own caption under it, a shared caption under them all.
     */
    private inner class TilesRow(context: Context) : FrameLayout(context) {
        private val pictures = ArrayList<Picture>()

        init {
            placed(this)
        }

        fun show(t: Tiles, c: ReadingStyle.Colors) {
            removeAllViews()
            pictures.clear()
            for (tile in t.tiles) {
                val r = tile.block.region ?: continue
                val p = Picture(context)
                p.placeholder = c.line
                p.key = regionKey(tile.block, tile.w)
                // Named with what's said of it, as the viewer reads it: its own caption, else the shared
                // one (neither read again after it), else its alt text; never the core's placeholder, "Figure".
                val said = tile.caption?.toString() ?: t.shared?.toString() ?: tile.block.alt?.takeIf { it.isNotBlank() && it != "Figure" }
                p.contentDescription = host.strings.figurePage(r.page + 1) + (said?.let { ", $it" } ?: "")
                p.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
                opens(p, host.strings.openImage)
                p.setOnClickListener { open(tile.block, t.rtl) }
                addView(p, at(tile.w, tile.h, tile.x, tile.y))
                pictures += p
                p.key?.let { regions.get(it) }?.let { p.bitmap = it } ?: render(tile.block, tile.w)
                tile.caption?.let { addView(caption(it, tile.captionBlock!!, c).apply { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }, at(tile.w, tile.captionH, tile.x, tile.y + tile.h + (4 * dp).roundToInt())) }
            }
            t.shared?.let { addView(caption(it, t.sharedBlock!!, c).apply { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }, LayoutParams(LayoutParams.MATCH_PARENT, t.sharedH).apply { topMargin = t.sharedY }) }
            minimumHeight = t.height
        }

        private fun caption(text: CharSequence, b: FlowBlock, c: ReadingStyle.Colors) = TextView(context).apply {
            configure(this, style.hyphenated(b))
            setTextColor(c.ink)
            setLinkTextColor(c.ink)
            runCatching { this.text = text }.onFailure { this.text = SpannableString(text.toString()) }
        }

        /** Each picture still without its pixels takes them once drawn. */
        fun waiting() {
            for (p in pictures) if (p.bitmap == null) p.key?.let { regions.get(it) }?.let { p.bitmap = it; p.invalidate() }
        }

        fun set(key: String, b: Bitmap) {
            for (p in pictures) if (p.key == key) { p.bitmap = b; p.invalidate() }
        }
    }

    /** A figure or table: its page region drawn at screen size (a tap opens the page there), or a table's cells as text; a table's As text (or As on the page) and Show on page under it. */
    private inner class RegionRow(context: Context) : LinearLayout(context) {
        var key: String? = null
        private val picture = Picture(context)
        private val grid = HorizontalScrollView(context)
        private val buttons = LinearLayout(context)
        private val asText = TextView(context)
        private val onPage = TextView(context)
        private var block: FlowBlock? = null

        init {
            orientation = VERTICAL
            addView(picture)
            // A table wider than the column scrolls sideways: its far edge fades and its scrollbar stays,
            // so there's plainly more (at large text sizes most tables are wider).
            grid.isHorizontalFadingEdgeEnabled = true
            grid.setFadingEdgeLength((32 * dp).roundToInt())
            grid.isScrollbarFadingEnabled = false
            addView(grid)
            buttons.orientation = HORIZONTAL
            for (t in listOf(asText, onPage)) {
                t.textSize = 13f
                t.gravity = Gravity.CENTER_VERTICAL
                t.minWidth = (44 * dp).roundToInt()
                buttons.addView(t, LinearLayout.LayoutParams(LayoutParams.WRAP_CONTENT, controls).apply { marginEnd = (16 * dp).roundToInt() })
            }
            addView(buttons)
            picture.importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
            picture.setOnClickListener {
                val b = block ?: return@setOnClickListener
                val r = b.region ?: return@setOnClickListener
                if (b.kind == FlowBlock.Kind.TABLE) host.onShowPage(r.page, r.y0) else open(b, rtl(rows, max(0, rows.indexOfFirst { it.block === b })))
            }
            asText.setOnClickListener { block?.let(::toggleAsText) }
            onPage.setOnClickListener { block?.region?.let { r -> host.onShowPage(r.page, r.y0) } }
        }

        fun show(b: FlowBlock, cells: Boolean, c: ReadingStyle.Colors, captioned: Boolean) {
            block = b
            val r = b.region ?: return
            val table = b.kind == FlowBlock.Kind.TABLE
            val asGrid = cells && table
            val (w, h) = regionSize(r)
            picture.bitmap = null
            picture.placeholder = c.line
            picture.visibility = if (asGrid) GONE else VISIBLE
            // A figure centred; a table's region at the column's start, over its buttons (as the desktop's).
            picture.layoutParams = LayoutParams(w, h).apply { gravity = if (table) Gravity.START else Gravity.CENTER_HORIZONTAL }
            val page = r.page + 1
            // Named "Figure, page 3" (or "Table, page 6"); its alt text only when no caption shows, so
            // TalkBack doesn't read the caption twice.
            val alt = b.alt?.takeIf { it.isNotBlank() && it != "Figure" && !captioned }
            picture.contentDescription = (if (table) host.strings.tablePage(page) else host.strings.figurePage(page)) + (alt?.let { ", $it" } ?: "")
            // A figure opens the image viewer; a table's region its page (Show on page).
            opens(picture, if (table) host.strings.showOnPage else host.strings.openImage)
            grid.removeAllViews()
            grid.visibility = if (asGrid) VISIBLE else GONE
            if (asGrid) {
                val t = cells(b, size, textWidth())
                grid.addView(cellsView(t, c))
                // Sideways, a right-to-left table starts at its first column, at the right.
                grid.post { grid.scrollTo(if (t.rtl) t.width else 0, 0) }
            }
            buttons.visibility = if (table) VISIBLE else GONE
            if (table) {
                asText.text = underlined(if (cells) host.strings.asOnPage else host.strings.asText)
                onPage.text = underlined(host.strings.showOnPage)
                asText.setTextColor(c.muted)
                onPage.setTextColor(c.muted)
            }
        }

        /** Shown as its page region with no pixels yet. */
        val waiting get() = picture.isVisible && picture.bitmap == null

        /** Its cells' texts when it's a table shown as text, in reading order (each cell's rule between them left out). */
        fun cellViews(): List<TextView> = if (grid.isVisible) (grid.getChildAt(0) as? ViewGroup)?.let { g -> (0 until g.childCount).mapNotNull { g.getChildAt(it) as? TextView } } ?: emptyList() else emptyList()

        fun set(b: Bitmap) {
            picture.bitmap = b
            picture.invalidate()
        }
    }

    private fun underlined(s: String) = SpannableString(s).apply { setSpan(android.text.style.UnderlineSpan(), 0, length, 0) }

    /** A table's cells laid out at a width: each cell's box and words, [width] past the column's when it scrolls sideways. */
    private class Cells(val width: Int, val height: Int, val line: Int, val pad: Int, val vpad: Int, val font: Float, val cells: List<Cell>, val rows: Int, val cols: Int, val rtl: Boolean)

    /** A cell's text and box, and its place in the grid for TalkBack: its row and column (the columns kept), and how many each it spans. */
    private class Cell(val text: String, val header: Boolean, val x: Int, val y: Int, val w: Int, val h: Int, val row: Int, val col: Int, val rowSpan: Int, val colSpan: Int)

    /**
     * A table's cells as text at [room] wide, as the desktop's: only the columns that hold something, each at least
     * as wide as its longest word (28 to 160 dp) and a share of the rest by how much it holds, past the column
     * (scrolling sideways) only when those least widths don't fit. A merged cell takes its columns' width and its
     * rows' height, the cells under it left out; a long cell wraps. On the flow's thread too (its row's height).
     */
    private fun cells(b: FlowBlock, sz: Float, room: Int): Cells {
        val font = sz * 0.8f
        val paint = TextPaint(Paint.ANTI_ALIAS_FLAG).apply { textSize = font; typeface = Typeface.DEFAULT }
        val bold = TextPaint(paint).apply { typeface = Typeface.DEFAULT_BOLD }
        val n = b.rows.size
        // The core's cells (a merged one where it starts, over its rows and kept columns), each within the table.
        val kept = b.kept.size
        val cells = b.cells.filter { it.row in 0 until n && it.rows > 0 && it.at in 0 until kept && it.cols > 0 }
            .map { FlowBlock.Cell(it.row, min(it.rows, n - it.row), it.at, min(it.cols, kept - it.at), it.text.trim()) }
        fun paint(r: Int) = if (r < b.headerRows) bold else paint
        val pad = (12 * dp).roundToInt()
        val vpad = (5 * dp).roundToInt()
        val least = FloatArray(kept) { 28 * dp }
        val share = FloatArray(kept) { 4f }
        // A merged cell's over its columns: its share split between them, its longest word in their least widths together.
        val wide = ArrayList<Triple<Int, Int, Float>>()
        for (cell in cells) {
            val (k, w) = cell.at to cell.cols
            val t = cell.text
            val word = min(t.split(WHITESPACE).maxOf { paint(cell.row).measureText(it) }, 160 * dp)
            for (j in k until k + w) share[j] = max(share[j], min(t.length, 40).toFloat() / w)
            if (w == 1) least[k] = max(least[k], word) else wide += Triple(k, w, word)
        }
        for ((k, w, word) in wide) {
            // Its text is as wide as its columns less one pad.
            val short = word - (w - 1) * pad - (k until k + w).sumOf { least[it].toDouble() }.toFloat()
            if (short > 0) for (j in k until k + w) least[j] += short / w
        }
        for (k in least.indices) least[k] += pad
        val widths = least.copyOf()
        if (least.sum() <= room) {
            // A share of the room by how much each holds; one that would be under its least keeps its least, the rest shared again.
            val held = BooleanArray(kept)
            while (true) {
                val left = room - (0 until kept).filter { held[it] }.sumOf { least[it].toDouble() }
                val shares = (0 until kept).filter { !held[it] }.sumOf { share[it].toDouble() }
                val short = (0 until kept).filter { !held[it] && left * share[it] / shares < least[it] }
                if (short.isNotEmpty()) { short.forEach { held[it] = true }; continue }
                for (k in 0 until kept) if (!held[k]) widths[k] = (left * share[k] / shares).toFloat()
                break
            }
        }
        val xs = IntArray(kept + 1).also { x -> var sum = 0f; for (k in 0 until kept) { sum += widths[k]; x[k + 1] = sum.roundToInt() } }
        class Placed(val r: Int, val k: Int, val rows: Int, val cols: Int, val text: String, val h: Int)
        val placed = ArrayList<Placed>()
        for (cell in cells) {
            val (k, w) = cell.at to cell.cols
            val t = cell.text
            // Set as its TextView sets it.
            val h = StaticLayout.Builder.obtain(t, 0, t.length, paint(cell.row), max(1, xs[k + w] - xs[k] - pad))
                .setBreakStrategy(LineBreaker.BREAK_STRATEGY_SIMPLE).setHyphenationFrequency(Layout.HYPHENATION_FREQUENCY_NONE)
                .setUseLineSpacingFromFallbacks(true).build().height
            placed += Placed(cell.row, k, cell.rows, w, t, h + 2 * vpad)
        }
        val line = max(1, (dp / 2).roundToInt())
        // Each row as tall as its tallest cell; a merged cell taller than its rows shares what more it needs among them (as
        // the desktop and iOS lay it: f1040's line numbers beside its merged line items, not one pushed below them).
        val heights = IntArray(n)
        for (p in placed) if (p.rows == 1) heights[p.r] = max(heights[p.r], p.h)
        for (p in placed.filter { it.rows > 1 }.sortedBy { it.rows }) {
            val more = p.h - (p.r until p.r + p.rows).sumOf { heights[it] } - (p.rows - 1) * line
            if (more > 0) for (j in 0 until p.rows) heights[p.r + j] += more / p.rows + if (j < more % p.rows) 1 else 0
        }
        val ys = IntArray(n + 1).also { y -> for (r in 0 until n) y[r + 1] = y[r] + heights[r] + line }
        // A right-to-left table's columns are in reading order: its first at the right.
        val rtl = b.rows.flatten().joinToString(" ").firstOrNull { Character.getDirectionality(it).let { d -> d == Character.DIRECTIONALITY_LEFT_TO_RIGHT || d == Character.DIRECTIONALITY_RIGHT_TO_LEFT || d == Character.DIRECTIONALITY_RIGHT_TO_LEFT_ARABIC } }
            ?.let { Character.getDirectionality(it) != Character.DIRECTIONALITY_LEFT_TO_RIGHT } ?: false
        val x = { k: Int, w: Int -> if (rtl) xs.last() - xs[k + w] else xs[k] }
        return Cells(xs.last(), ys.last(), line, pad, vpad, font, placed.map { Cell(it.text, it.r < b.headerRows, x(it.k, it.cols), ys[it.r], xs[it.k + it.cols] - xs[it.k], ys[it.r + it.rows] - ys[it.r] - line, it.r, it.k, it.rows, it.cols) }, n, kept, rtl)
    }

    /**
     * A box at [x], [y] from its parent's top left, in a frame laid out left to right ([placed]): the cells' and tiles'
     * places are from the left whichever way the app reads (in Arabic a frame's start is its right, and they piled up there).
     */
    private fun at(w: Int, h: Int, x: Int, y: Int) = FrameLayout.LayoutParams(w, h).apply { leftMargin = x; topMargin = y }

    /** A frame of boxes [at] places: left to right (its text still in its own direction). */
    private fun placed(f: FrameLayout) = f.apply { layoutDirection = LAYOUT_DIRECTION_LTR }

    /** A table's cells as text: each in its box, a rule under it; header rows bold. To TalkBack a grid, each cell with its row, column and span. */
    @Suppress("DEPRECATION") // CollectionInfo.obtain and CollectionItemInfo.obtain: their builders are API 33's.
    private fun cellsView(t: Cells, c: ReadingStyle.Colors): View = placed(FrameLayout(context)).apply {
        accessibilityDelegate = object : AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                info.collectionInfo = AccessibilityNodeInfo.CollectionInfo.obtain(t.rows, t.cols, false)
            }
        }
        for (cell in t.cells) {
            addView(TextView(context).apply {
                accessibilityDelegate = object : AccessibilityDelegate() {
                    override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                        super.onInitializeAccessibilityNodeInfo(host, info)
                        info.collectionItemInfo = AccessibilityNodeInfo.CollectionItemInfo.obtain(cell.row, cell.rowSpan, cell.col, cell.colSpan, cell.header)
                    }
                }
                text = cell.text
                setTextSize(android.util.TypedValue.COMPLEX_UNIT_PX, t.font)
                typeface = if (cell.header) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
                setTextColor(c.ink)
                breakStrategy = LineBreaker.BREAK_STRATEGY_SIMPLE
                hyphenationFrequency = Layout.HYPHENATION_FREQUENCY_NONE
                setPaddingRelative(0, t.vpad, t.pad, t.vpad)
            }, at(cell.w, cell.h, cell.x, cell.y))
            addView(View(context).apply { setBackgroundColor(c.line) }, at(cell.w, t.line, cell.x, cell.y + cell.h))
        }
    }

    /** A table between its page region and its cells as text: measured again, the place kept. */
    private fun toggleAsText(b: FlowBlock) {
        val i = rows.indexOfFirst { it.block === b }.takeIf { it >= 0 } ?: return
        val place = topPlace()
        val r = rows[i]
        r.asText = !r.asText
        val (top, bottom) = style.padding(b.kind, size)
        r.height = top + (if (r.asText) cells(b, size, textWidth()).height else regionSize(b.region!!).second) + controls + bottom
        adapter.notifyItemChanged(i)
        if (place != null && place.first != i) scroll(place.first, place.second)
    }

    override fun onSizeChanged(w: Int, h: Int, ow: Int, oh: Int) {
        super.onSizeChanged(w, h, ow, oh)
        // A new width (rotation, a fold): set and measured again, the place kept.
        if (ow != 0 && w != ow && rows.isNotEmpty()) remake(topPlace())
    }

    companion object {
        private const val TAG = "reader"
        /** What a sentence or a lead-in ends with: such a paragraph isn't one of a run set close. */
        private val SENTENCE_ENDS = setOf('.', '!', '?', ':')
        private val WHITESPACE = Regex("\\s+")
        private const val PAGE = 0
        private const val REGION = 1
        private const val TEXT = 2
        private const val TILES = 3
        private const val COPY = 1
        private const val SHARE = 2
        private const val SELECT_ALL = 3
        /** Pages a window flows: a small first one (to show soon), then larger ones. */
        private const val FIRST_WINDOW = 3
        private const val WINDOW = 6
        /** Past this many pages flowed, the farthest windows go again. */
        private const val KEPT_PAGES = 48
        /** Screens of rows kept ready beyond each end. */
        private const val AHEAD = 4
        /** The accent until the host sets one. */
        private val MARK = 0xFF3B5CF6.toInt()

        /** The query's occurrences in [s], case- and accent-insensitive (index ranges into [s]). */
        fun occurrences(q: String, s: String): List<IntRange> {
            if (q.isEmpty()) return emptyList()
            val fold = { t: String -> Normalizer.normalize(t, Normalizer.Form.NFD).replace(Regex("\\p{Mn}+"), "").lowercase() }
            // Folding can change lengths; map folded indices back through a per-character fold.
            val map = ArrayList<Int>(s.length)
            val folded = StringBuilder()
            for ((i, ch) in s.withIndex()) {
                val f = fold(ch.toString())
                folded.append(f)
                repeat(f.length) { map.add(i) }
            }
            val fq = fold(q)
            if (fq.isEmpty()) return emptyList()
            val out = ArrayList<IntRange>()
            var from = 0
            while (true) {
                val at = folded.indexOf(fq, from)
                if (at < 0) break
                out.add(map[at]..map[at + fq.length - 1])
                from = at + max(fq.length, 1)
            }
            return out
        }
    }
}

/** A selectable text's links and footnote marks: a tap on one opens it (selection works as it does). */
private object TapLinks : ArrowKeyMovementMethod() {
    private var downX = 0f
    private var downY = 0f

    override fun onTouchEvent(widget: TextView, buffer: Spannable, e: MotionEvent): Boolean {
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                downX = e.x
                downY = e.y
            }
            MotionEvent.ACTION_UP -> if (abs(e.x - downX) < 24 && abs(e.y - downY) < 24) {
                val l = widget.layout
                if (l != null) {
                    val x = (e.x - widget.totalPaddingLeft + widget.scrollX).toInt()
                    val y = (e.y - widget.totalPaddingTop + widget.scrollY).toInt()
                    val line = l.getLineForVertical(y)
                    if (x >= l.getLineLeft(line) && x <= l.getLineRight(line)) {
                        val off = l.getOffsetForHorizontal(line, x.toFloat())
                        buffer.getSpans(off, off, ClickableSpan::class.java).firstOrNull()?.let {
                            it.onClick(widget)
                            return true
                        }
                    }
                }
            }
        }
        return super.onTouchEvent(widget, buffer, e)
    }
}