package reader.pages

import android.content.ComponentCallbacks2
import android.graphics.Bitmap
import android.graphics.Color
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.Trace
import android.util.LruCache
import android.util.SparseArray
import android.util.SparseBooleanArray
import android.util.SparseLongArray
import androidx.core.graphics.createBitmap
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import reader.engine.Cancel
import reader.engine.Dirty
import reader.engine.Document
import reader.engine.Link
import reader.engine.NoteMarker
import reader.engine.PageMedia
import reader.engine.PageNote
import reader.engine.PageSize
import reader.engine.PageTheme
import reader.engine.SearchHit
import reader.engine.TextBoxSet
import reader.engine.TextSelection

/** Pixels on a tile's side: 512 keeps a phone screen to about 20 draws and a tile to 1 MB. */
const val TILE = 512

/**
 * A tile of [page] at [scaleQ] (render scale × 1000, so a rotation's new scale gets new keys), or
 * the page's preview when [col] is -1. The coordinates are packed in one long; the page theme is
 * separate. A frame reuses one key ([set]) and allocates only for a tile it's missing ([copy]).
 */
class TileKey(bits: Long = 0, val themeBits: Long = 0L) {
    constructor(page: Int, scaleQ: Int, col: Int, row: Int, themeBits: Long = 0L) : this(pack(page, scaleQ, col, row), themeBits)

    var bits = bits
        private set
    val page get() = (bits ushr 40).toInt()
    val scaleQ get() = ((bits ushr 22) and 0x3FFFF).toInt()
    val col get() = ((bits ushr 11) and 0x7FF).toInt() - 1
    val row get() = (bits and 0x7FF).toInt() - 1
    val preview get() = col < 0

    /** Makes this key another tile's: only for a lookup key, never one a cache or a list holds. */
    fun set(page: Int, scaleQ: Int, col: Int, row: Int): TileKey {
        bits = pack(page, scaleQ, col, row)
        return this
    }

    fun copy(themeBits: Long = this.themeBits) = TileKey(bits, themeBits)

    override fun equals(other: Any?) = other is TileKey && other.bits == bits && other.themeBits == themeBits

    override fun hashCode() = (bits xor (bits ushr 32)).toInt() xor (themeBits xor (themeBits ushr 32)).toInt()

    override fun toString() = "TileKey(page=$page, scaleQ=$scaleQ, col=$col, row=$row, themeBits=$themeBits)"

    private companion object {
        // Page 24 bits, scale 18, column and row 11 each (stored + 1, so a preview's -1 is 0).
        fun pack(page: Int, scaleQ: Int, col: Int, row: Int): Long =
            (page.toLong() shl 40) or ((scaleQ.toLong() and 0x3FFFF) shl 22) or (((col + 1).toLong() and 0x7FF) shl 11) or ((row + 1).toLong() and 0x7FF)
    }
}

/**
 * One document's pixels and page data, shared by its page view and thumbnails and kept across a
 * rotation. Tiles and previews render on [WORKERS] threads in the order the view wants them
 * ([want]); a tile no longer wanted is skipped, or cancelled if it's being drawn. Text and links
 * load on a thread of their own, so a long press never waits behind tiles.
 *
 * Memory: tiles are bounded by [tileBytes] (most recently drawn kept), previews by [previewBytes];
 * [trim] drops what isn't on screen when the system asks.
 */
class Pages(doc: Document, val previewWidth: Int, tileBytes: Int, previewBytes: Int = tileBytes / 4, pageTheme: PageTheme = PageTheme.ORIGINAL) {
    /** The document drawn: the opened one, then the document as edited after each change ([swap]). */
    @Volatile
    var doc: Document = doc
        private set

    @Volatile
    var pageTheme: PageTheme = pageTheme
        private set
    val paperColor get() = pageTheme.paperArgb
    val inkColor get() = pageTheme.inkArgb

    /** The override belongs to this open document. A late render can only fill its own theme's key. */
    fun usePageTheme(theme: PageTheme) {
        lock.withLock {
            if (!running || pageTheme == theme) return
            pageTheme = theme
            cancels.forEach { it?.cancel() }
            wanted = wanted.map { it.copy(theme.bits) }
            extra = extra.map { it.copy(theme.bits) }
            changed.signalAll()
        }
        landed()
        previewLanded()
    }

    // Tiles drawn before a change that touched them: still drawn (nothing goes blank), and drawn
    // again from the document as edited, each replaced in place when it lands.
    private val stale: MutableSet<TileKey> = ConcurrentHashMap.newKeySet()

    /** Bumped by each [swap]: what the view showed before it (a stroke just drawn) waits for the next. */
    @Volatile
    var generation = 0L
        private set

    fun isStale(key: TileKey) = stale.isNotEmpty() && stale.contains(key)

    /**
     * Draws from [edited] (the document as a change left it) from now on, on the main thread:
     * the tiles and previews [dirty] touches are drawn again, the old ones shown until then; the
     * document before is closed once its renders end. Once the pages are closed (the reader gone
     * while a save or a change was finishing) there's nothing to draw: [edited] is closed instead.
     */
    fun swap(edited: Document, dirty: List<Dirty>) {
        val old = doc
        val open = lock.withLock {
            if (!running) return@withLock false
            doc = edited
            generation++
            for (k in tiles.snapshot().keys) if (touches(k, dirty)) stale += k
            for (k in solidTiles.snapshot().keys) if (touches(k, dirty)) stale += k
            for (k in previews.snapshot().keys) if (dirty.any { it.page == k.page }) stale += k
            for (k in inFlight) if (k != null && touches(k, dirty)) stale += k
            changed.signalAll()
            true
        }
        if (!open) {
            edited.close()
            return
        }
        // What was read of the pages the change touched is the old document's (pages moved: every
        // page): their text goes, and their links are read again, the old ones kept until then.
        val touched = dirty.mapTo(HashSet()) { it.page }
        for (page in touched) strings.remove(page)
        val reread = links.snapshot().keys.filter { it in touched }
        // The text selection is the old document's: it goes first (the view lets its own go), then
        // the document, once its renders end (its lock waits for them).
        data.execute {
            selection?.close()
            selection = null
            old.close()
            val g = generation
            for (page in reread) {
                val l = runCatching { doc.links(page) }.getOrDefault(emptyList())
                if (generation == g) links.put(page, l)
            }
        }
        landed()
    }

    // Bumped by each [layersChanged]: a render that began before one was drawn with the layers as
    // they were, so it stays stale though the document is the same.
    @Volatile
    private var layerChanges = 0L

    /**
     * The document's layers changed (the panel, a link's or outline entry's SetOCGState, a script),
     * on the main thread: every tile and preview is drawn again, the old ones shown until each new
     * one lands, as [swap]'s are; the pages' links already read are read again (one on a hidden
     * layer goes with it), the old ones kept until then, and their text when it's next asked for.
     */
    fun layersChanged() {
        val open = lock.withLock {
            if (!running) return@withLock false
            layerChanges++
            stale += tiles.snapshot().keys
            stale += solidTiles.snapshot().keys
            stale += previews.snapshot().keys
            for (k in inFlight) if (k != null) stale += k
            changed.signalAll()
            true
        }
        if (!open) return
        strings.evictAll()
        val read = links.snapshot().keys
        if (read.isNotEmpty() && !data.isShutdown) {
            runCatching {
                data.execute {
                    val g = generation
                    for (page in read) {
                        val l = runCatching { doc.links(page) }.getOrDefault(emptyList())
                        if (generation == g) links.put(page, l)
                    }
                }
            }
        }
        landed()
    }

    /** Whether a change's [dirty] areas reach tile [k] (two points' slack for antialiasing). */
    private fun touches(k: TileKey, dirty: List<Dirty>): Boolean {
        for (d in dirty) {
            if (d.page != k.page) continue
            if (d.whole || k.preview) return true
            val s = k.scaleQ / 1000f
            val x0 = k.col * TILE / s
            val y0 = k.row * TILE / s
            if (d.rect[2] + 2 >= x0 && d.rect[0] - 2 <= x0 + TILE / s && d.rect[3] + 2 >= y0 && d.rect[1] - 2 <= y0 + TILE / s) return true
        }
        return false
    }

    private val main = Handler(Looper.getMainLooper())

    /** How the file asks to be laid out (Document.HINT_*: spreads, the cover alone, right to left), read once. */
    val hints = doc.pageHints()
    private val tiles = object : LruCache<TileKey, Bitmap>(tileBytes) {
        override fun sizeOf(key: TileKey, value: Bitmap) = value.byteCount
    }
    /** Blank/uniform tiles (Document.SOLID): 4-byte ARGB colour, no 1 MB Bitmap or GPU texture. */
    private val solidTiles = LruCache<TileKey, Int>(1024)
    private val previews = object : LruCache<TileKey, Bitmap>(previewBytes) {
        override fun sizeOf(key: TileKey, value: Bitmap) = value.byteCount
    }
    private val links = LruCache<Int, List<Link>>(64)
    private val strings = LruCache<Int, String>(16)
    // Pages whose links or strings are loading: each is asked for once however often it's wanted.
    private val loadingLinks: MutableSet<Int> = ConcurrentHashMap.newKeySet()
    private val loadingStrings: MutableSet<Int> = ConcurrentHashMap.newKeySet()
    private val data = Executors.newSingleThreadExecutor { Thread(it, "pages-data") }
    // A text box set as it's typed in place: its own thread, so a keystroke's isn't behind a page's work.
    private val boxes = Executors.newSingleThreadExecutor { Thread(it, "pages-text-box") }

    private val lock = ReentrantLock()
    private val changed = lock.newCondition()
    private var wanted: List<TileKey> = emptyList()
    private var extra: List<TileKey> = emptyList()
    // What each worker is drawing, and its cancel flag.
    private val inFlight = arrayOfNulls<TileKey>(WORKERS)
    private val cancels = arrayOfNulls<Cancel>(WORKERS)
    private var running = true
    // Copy-on-write: a listener may remove itself while they're being called (the recent list's
    // thumbnail does, once page 1's preview lands).
    private val listeners = CopyOnWriteArrayList<() -> Unit>()
    private val previewListeners = CopyOnWriteArrayList<() -> Unit>()
    private val sizeListeners = CopyOnWriteArrayList<() -> Unit>()
    private val workers = List(WORKERS) { n ->
        Thread({
            // Below the UI and render threads, so a tile never takes a frame's time; not
            // background, which some phones keep to their small cores.
            Process.setThreadPriority(Process.THREAD_PRIORITY_DEFAULT + 2)
            work(n)
        }, "pages-render-$n").apply { start() }
    }

    fun tile(key: TileKey): Bitmap? = tiles.get(key)

    fun solidTile(key: TileKey): Int? = solidTiles.get(key)

    fun preview(key: TileKey): Bitmap? = previews.get(key)

    fun preview(page: Int): Bitmap? = previews.get(TileKey(page, 0, -1, -1, pageTheme.bits))

    fun has(key: TileKey) = if (key.preview) previews.get(key) != null else (tiles.get(key) != null || solidTiles.get(key) != null)

    /** Called on the main thread when a tile or preview lands. */
    fun addListener(l: () -> Unit) = listeners.add(l)

    fun removeListener(l: () -> Unit) = listeners.remove(l)

    /** Called on the main thread when the pages' sizes change ([useSizes]). */
    fun addSizeListener(l: () -> Unit) = sizeListeners.add(l)

    fun removeSizeListener(l: () -> Unit) = sizeListeners.remove(l)

    /**
     * Swaps in the document's exact page sizes, on the main thread (the view lays out again where it
     * was). Tiles already drawn at the quick sizes are left to the cache: the new layout's scale
     * keys new ones.
     */
    fun useSizes(sizes: List<PageSize>) {
        doc.pageSizes = sizes
        previews.evictAll()
        sizeListeners.forEach { it() }
    }

    /** Called on the main thread when a preview lands (the thumbnails' redraw; tiles don't call it). */
    fun addPreviewListener(l: () -> Unit) = previewListeners.add(l)

    fun removePreviewListener(l: () -> Unit) = previewListeners.remove(l)

    /** What to draw, most wanted first; replaces the last list. Cancels renders no longer in it. */
    fun want(keys: List<TileKey>) = lock.withLock {
        wanted = keys
        // Under the lock, as the worker frees its flag under it when done (setting it is one store).
        for (n in 0 until WORKERS) {
            val k = inFlight[n] ?: continue
            if (!keys.contains(k)) cancels[n]?.cancel()
        }
        changed.signalAll()
    }

    /**
     * The tiles a page view [width] pixels wide (one page a row at zoom 1, [margin] each side) shows
     * first of [page] from [offset] points down it to [height] pixels further, and its preview: asked
     * for before the view exists. The view's first request names the same ones.
     */
    fun wantFirstScreen(page: Int, offset: Float, width: Int, height: Int, margin: Float) {
        val sizes = doc.pageSizes
        if (page !in sizes.indices) return
        val fit = (width - 2 * margin) / sizes.maxOf { it.width }
        val q = (fit * 1000).roundToInt()
        val pw = ceil(sizes[page].width * q / 1000f).toInt()
        val full = ceil(sizes[page].height * q / 1000f).toInt()
        val y0 = (offset * q / 1000f).toInt().coerceIn(0, max(0, full - 1))
        val y1 = min(full, y0 + height)
        val keys = ArrayList<TileKey>()
        for (row in y0 / TILE..(y1 - 1) / TILE) for (col in 0..(pw - 1) / TILE) keys += TileKey(page, q, col, row, pageTheme.bits)
        keys += TileKey(page, 0, -1, -1, pageTheme.bits)
        want(keys)
    }

    /**
     * What else to draw after the view's own list, which [want] doesn't replace (the thumbnails'
     * previews, most wanted first): as many as the previews' cache holds beside the view's own. Past
     * that, each one drawn would push out another still wanted, drawn again in turn, round and round.
     */
    fun wantExtra(keys: List<TileKey>) {
        val sizes = doc.pageSizes
        fun bytes(k: TileKey): Long {
            val s = sizes.getOrNull(k.page) ?: return 0L
            if (!k.preview) return TILE.toLong() * TILE * 4
            return previewWidth.toLong() * ceil(s.height * previewWidth / max(1f, s.width)).toLong() * 4
        }
        lock.withLock {
            var room = previews.maxSize().toLong() - wanted.sumOf { if (it.preview) bytes(it) else 0L }
            extra = keys.takeWhile { k -> bytes(k).let { room -= it; room >= 0 } }
            changed.signalAll()
        }
    }

    /** The selection's range (start page, character, end page, character) and its highlight on pages [first] to [last]. */
    class Selected(val range: IntArray?, val hits: List<SearchHit>, val first: Int, val last: Int)

    private var selection: TextSelection? = null // the data thread's

    /**
     * [page]'s pixels at [scale] from [x], [y], [w] x [h], without its annotations' appearances (a
     * field typed over shows the page under it, not its old value), off the main thread; [done]
     * on it, with null if they couldn't be drawn.
     */
    fun renderBare(page: Int, scale: Float, x: Int, y: Int, w: Int, h: Int, done: (Bitmap?) -> Unit) {
        val theme = pageTheme
        data.execute {
            val bmp = runCatching { createBitmap(w, h) }.getOrNull()
            val drawn = bmp != null && Cancel().use { doc.renderInto(page, scale, x, y, w, h, bmp, it, annotations = false, theme = theme) } != Document.FAILED
            main.post { if (theme == pageTheme) done(if (drawn) bmp else null) }
        }
    }

    /** As [renderBare], the page's annotations drawn but the one at place [hidden] of its /Annots: the page under a text box typed in place. */
    fun renderHiding(page: Int, scale: Float, x: Int, y: Int, w: Int, h: Int, hidden: Int, done: (Bitmap?) -> Unit) {
        val theme = pageTheme
        data.execute {
            val bmp = runCatching { createBitmap(w, h) }.getOrNull()
            val drawn = bmp != null && Cancel().use { doc.renderHiding(page, scale, x, y, w, h, bmp, it, hidden, theme = theme) } != Document.FAILED
            main.post { if (theme == pageTheme) done(if (drawn) bmp else null) }
        }
    }

    /** Live tools draw outside the renderer: show black ink in the page's ink colour without changing the tool's colour. */
    internal fun editorInk(color: Int) = if (color == Color.BLACK) pageTheme.inkArgb else color

    /** [text] set in a text box at [rect], [size] points, drawn in [color] at [scale] (TextBoxSet.of), to [done] on the main thread (null: it can't be set). */
    fun setTextBox(text: String, rect: FloatArray, size: Float, color: Int, scale: Float, done: (TextBoxSet?) -> Unit) {
        val ink = editorInk(color)
        boxes.execute {
            val s = runCatching { TextBoxSet.of(text, rect, size, ink, scale) }.getOrNull()
            main.post { done(s) }
        }
    }

    /** Runs [f] with the text selection on the data thread, which owns it, and waits for it (an edit marks its text). */
    fun <T> withSelection(f: (TextSelection?) -> T): T = data.submit<T> { f(selection) }.get()

    /** Runs [op] on the document's selection off the main thread, then gives [done], on the main thread, where it runs and its highlight on pages [first] to [last]. */
    fun select(first: Int, last: Int, op: (TextSelection) -> Unit, done: (Selected) -> Unit) {
        data.execute {
            val s = selection ?: doc.selection()?.also { selection = it } ?: return@execute
            op(s)
            val range = s.range()
            val hits = if (range == null || last < first) emptyList() else s.rects(first, last - first + 1)
            main.post { done(Selected(range, hits, first, last)) }
        }
    }

    /** The selected text, cut at [limit] characters, to [done] on the main thread. */
    fun selectedText(limit: Int, done: (String) -> Unit) {
        data.execute {
            val t = selection?.text().orEmpty()
            main.post { done(if (t.length > limit) t.substring(0, limit) else t) }
        }
    }

    /** The page's text as one string (TalkBack reads it), if loaded; else it loads, [landed] runs on the main thread, and null comes back. */
    fun pageString(page: Int, landed: (String) -> Unit): String? {
        strings.get(page)?.let { return it }
        if (!loadingStrings.add(page)) return null
        data.execute {
            // Read from the document of [generation]: a change meanwhile (swap) may have made the page another's.
            val g = generation
            val s = strings.get(page) ?: runCatching { doc.pageString(page) }.getOrDefault("").also { if (generation == g) strings.put(page, it) }
            loadingStrings.remove(page)
            main.post { landed(s) }
        }
        return null
    }

    /** A page's notes and where their markers go, read at [zoom] pixels a point with [room] pixels beside the page. */
    class Marks(val zoom: Float, val room: Float, val generation: Long, val notes: List<PageNote>, val markers: List<NoteMarker>)

    private val marks = ConcurrentHashMap<Int, Marks>()
    private val loadingMarks: MutableSet<Int> = ConcurrentHashMap.newKeySet()

    /**
     * [page]'s notes and markers as last read (null: none yet). When they're of an older document or
     * another zoom, fresh ones load on the data thread and [landed] runs on the main thread; the old
     * ones show meanwhile, so nothing blinks. [sides]: a note's, a comment's and the badge's, in pixels.
     */
    fun marks(page: Int, zoom: Float, room: Float, sides: FloatArray, landed: () -> Unit): Marks? {
        val have = marks[page]
        val fresh = have != null && have.generation == generation && abs(have.zoom - zoom) <= zoom * 1e-3f && abs(have.room - room) < 1f
        if (!fresh && loadingMarks.add(page)) {
            val g = generation
            data.execute {
                val d = doc
                runCatching { Marks(zoom, room, g, d.notes(page), d.noteMarkers(page, zoom, room, sides[0], sides[1], sides[2])) }.getOrNull()?.let { marks[page] = it }
                loadingMarks.remove(page)
                main.post(landed)
            }
        }
        return have
    }

    /** The page's links if they're loaded; else they load and null comes back, calling [landed] on the main thread once they're in. */
    fun linksNow(page: Int, landed: () -> Unit = {}): List<Link>? {
        links.get(page)?.let { return it }
        if (data.isShutdown || !loadingLinks.add(page)) return null
        data.execute {
            // As [pageString]: a page's links read across a change are dropped, and asked for again.
            val g = generation
            if (links.get(page) == null) runCatching { doc.links(page) }.getOrDefault(emptyList()).let { if (generation == g) links.put(page, it) }
            loadingLinks.remove(page)
            if (generation == g && !data.isShutdown) main.post(landed)
        }
        return null
    }

    // A page's media (Document.media: dictionaries only, nothing decoded) as last read, kept on the
    // main thread, which alone reads and writes these. Most pages have none: the core's flag call
    // answers that without building records, and such a page keeps the one empty list, so asking
    // for it on every frame allocates nothing.
    private val media = SparseArray<List<PageMedia>>()
    private val mediaRead = SparseLongArray()
    private val mediaLoading = SparseBooleanArray()

    /**
     * [page]'s media as last read (null: not yet), on the main thread. When it's unread or of an
     * older document (a change since), it loads on the data thread and [landed] runs on the main
     * thread once it's in; the old list shows meanwhile.
     */
    fun mediaNow(page: Int, landed: () -> Unit): List<PageMedia>? {
        val have = media.get(page)
        if ((have == null || mediaRead.get(page, -1L) != generation) && !mediaLoading.get(page) && !data.isShutdown) {
            mediaLoading.put(page, true)
            val g = generation
            data.execute {
                val d = doc
                val list = runCatching { if (d.mediaFlags(page) == 0) emptyList() else d.media(page) }.getOrDefault(emptyList())
                main.post {
                    mediaLoading.delete(page)
                    media.put(page, list)
                    mediaRead.put(page, g)
                    landed()
                }
            }
        }
        return have
    }

    /** Memory pressure (ComponentCallbacks2): keep what's on screen when running low, nothing tile-sized when hidden. */
    fun trim(level: Int, onScreenBytes: Int) {
        if (level >= ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN) {
            tiles.evictAll()
            solidTiles.evictAll()
            previews.trimToSize(previews.maxSize() / 4)
        } else {
            tiles.trimToSize(onScreenBytes)
        }
        strings.evictAll()
    }

    /**
     * Behind another tab: only what it showed stays, the tiles of [shown] (the last drawn, at most [tileBytes]) and
     * their previews, so it draws its page at once when it's shown again; the rest goes.
     */
    fun hide(shown: IntRange, tileBytes: Int) {
        for (k in tiles.snapshot().keys) if (k.page !in shown) tiles.remove(k)
        tiles.trimToSize(tileBytes)
        for (k in previews.snapshot().keys) if (k.page !in shown) previews.remove(k)
        strings.evictAll()
    }

    fun close() {
        lock.withLock {
            running = false
            cancels.forEach { it?.cancel() }
            changed.signalAll()
        }
        workers.forEach { it.join() }
        // The selection is freed by the data thread's last task, after any still using it.
        data.execute { selection?.close() }
        data.shutdown()
        boxes.shutdown()
        tiles.evictAll()
        solidTiles.evictAll()
        previews.evictAll()
    }

    private fun next(n: Int, cancel: Cancel): TileKey? = lock.withLock {
        while (running) {
            val k = first(wanted) ?: first(extra)
            if (k != null) {
                inFlight[n] = k
                cancels[n] = cancel
                return k
            }
            changed.await()
        }
        null
    }

    private fun first(keys: List<TileKey>): TileKey? {
        for (k in keys) if (!inFlight.contains(k) && (!has(k) || isStale(k))) return k
        return null
    }

    private val landedPosted = AtomicBoolean()
    private val notifyLanded = Runnable {
        landedPosted.set(false)
        listeners.forEach { it() }
    }

    private val previewPosted = AtomicBoolean()
    private val notifyPreviews = Runnable {
        previewPosted.set(false)
        previewListeners.forEach { it() }
    }

    private fun previewLanded() {
        if (previewPosted.compareAndSet(false, true)) main.post(notifyPreviews)
    }

    /** Tiles landing within a frame tell the main thread once. */
    private fun landed() {
        if (landedPosted.compareAndSet(false, true)) main.post(notifyLanded)
    }

    private fun work(n: Int) {
        // The core draws straight into the tile's bitmap; one whose render was cancelled is kept for
        // the next.
        var spare: Bitmap? = null
        while (true) {
            // The flag is made here, not under the lock (it's two calls into the core).
            val cancel = Cancel()
            val key = next(n, cancel)
            if (key == null) {
                cancel.close()
                return
            }
            try {
                // The document this render reads: a change may swap in another meanwhile, or switch its layers.
                val d = doc
                val layers = layerChanges
                // A tile wanted before a change took pages out (an undone insert): its page is gone.
                val size = d.pageSizes.getOrNull(key.page) ?: continue
                val scale = if (key.preview) previewWidth / size.width else key.scaleQ / 1000f
                val pw = ceil(size.width * scale).toInt()
                val ph = ceil(size.height * scale).toInt()
                val x = if (key.preview) 0 else key.col * TILE
                val y = if (key.preview) 0 else key.row * TILE
                val w = if (key.preview) pw else min(TILE, pw - x)
                val h = if (key.preview) ph else min(TILE, ph - y)
                if (w <= 0 || h <= 0) continue
                val bmp = bitmap(spare, w, h)
                spare = null
                Trace.beginSection("render tile")
                val result = try {
                    d.renderInto(key.page, scale, x, y, w, h, bmp, cancel, theme = PageTheme(key.themeBits))
                } finally {
                    Trace.endSection()
                }
                if (result == Document.FAILED || key.themeBits != pageTheme.bits) {
                    spare = bmp
                    continue
                }
                if (result == Document.SOLID && !key.preview) {
                    val color = bmp.getPixel(0, 0)
                    spare = bmp
                    tiles.remove(key)
                    solidTiles.put(key, color)
                    if (d === doc && layers == layerChanges) stale.remove(key)
                    landed()
                    continue
                }
                // Uploads the texture on the render thread now, not in the frame that first draws it.
                // (Hardware bitmaps, which skip the heap copy, measured slower on the emulator:
                // cold start 300 -> 470 ms, frames 16 -> 20 ms; to be tried on a device.)
                bmp.prepareToDraw()
                if (key.preview) {
                    previews.put(key, bmp)
                } else {
                    solidTiles.remove(key)
                    tiles.put(key, bmp)
                }
                // Drawn from the document as it is now: no longer stale (one from before a swap or a layer change stays so).
                if (d === doc && layers == layerChanges) stale.remove(key)
                landed()
                if (key.preview) previewLanded()
            } finally {
                lock.withLock {
                    inFlight[n] = null
                    cancels[n] = null
                }
                cancel.close()
            }
        }
    }

    /** A [w]×[h] opaque bitmap: [spare] made that size if it's big enough, else a new one. */
    private fun bitmap(spare: Bitmap?, w: Int, h: Int): Bitmap {
        val b = if (spare != null && spare.allocationByteCount >= w * h * 4) {
            spare.apply { reconfigure(w, h, Bitmap.Config.ARGB_8888) }
        } else {
            createBitmap(w, h)
        }
        // Every pixel is opaque (paper past the page's edge): drawn without blending.
        b.setHasAlpha(false)
        return b
    }

    companion object {
        /** Render threads: two keep a phone's big cores busy without starving the UI's. */
        const val WORKERS = 2
    }
}
