package reader.engine

import android.graphics.Bitmap
import android.graphics.RectF
import java.io.Closeable
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.locks.ReentrantReadWriteLock
import org.json.JSONArray
import org.json.JSONObject
import kotlin.concurrent.read
import kotlin.concurrent.write
import kotlin.math.max
import kotlin.math.min
import reader.ffi.Native

/**
 * An open PDF. Reads go to the core from any thread (its document is shared and thread-safe);
 * [close] waits for calls in flight, so a render never meets a freed handle. Nothing here may run
 * on the main thread.
 */
class Document private constructor(private var handle: Long, sizes: List<PageSize>, exact: Boolean) : Closeable {
    private val lock = ReentrantReadWriteLock()

    /**
     * Every page's size. A long document opens with quick ones (pages the core hasn't walked to are
     * given the first page's size; the page reading starts on is exact) until [exactSizes]' are
     * swapped in on the main thread.
     */
    @Volatile var pageSizes: List<PageSize> = sizes

    /** Whether [pageSizes] are all exact. */
    @Volatile var sizesExact = exact
        private set

    /** Every page's exact size (it walks the page tree: off the main thread), or null when the quick ones were right. */
    fun exactSizes(): List<PageSize>? = use(null) { h ->
        if (sizesExact) return@use null
        val n = pageCount
        val buf = FloatArray(2 * n)
        if ((Native.pageSizes(h, PAGE_SIZES_EXACT, null, buf) and 0xFFFF) != OK) return@use null
        sizesExact = true
        List(n) { PageSize(buf[2 * it], buf[2 * it + 1]) }.takeIf { it != pageSizes }
    }

    val pageCount: Int get() = pageSizes.size

    /** The file's format (Native.FORMAT_*), read once at open. */
    val format: Int = use(Native.FORMAT_OTHER) { Native.documentFormat(it) }

    /** The document's capability bits (Native.CAP_*), read once at open. */
    val capabilities: Long = use(0L) { Native.documentCapabilities(it) }

    /** Whether the file is a PDF (the only format with an edit session). */
    val isPdf: Boolean get() = format == Native.FORMAT_PDF

    /** Whether the core accepts an edit session for this document. */
    val isEditable: Boolean = use(false) { Native.documentIsEditable(it) }

    /** Whether the core can write this document as a PDF copy. */
    val canConvertToPdf: Boolean get() = capabilities and Native.CAP_CONVERT_TO_PDF != 0L

    /** The format's name for messages, read once at open. */
    val formatName: String = use("") { Native.documentFormatName(it) }

    /** Whether the document reflows (an EPUB book): its pages follow text options, not fixed layout. */
    val isReflowable: Boolean get() = capabilities and Native.CAP_REFLOWABLE != 0L

    /** Whether not every page of a reflowable document has been laid out yet. */
    val isPaginationProvisional: Boolean get() = use(false) { Native.documentPaginationIsProvisional(it) }

    /** The document's current reflow options as JSON (reader_core::ReflowOptions), or null when not reflowable. */
    fun reflowOptionsJson(): String? = use(null) { Native.documentReflowOptionsJson(it) }

    /**
     * Lays out a reflowable document again with [optionsJson] (reader_core::ReflowOptions), returning
     * a fresh document that shares its bytes. Off the main thread; [cancel] stops it.
     */
    fun reflow(optionsJson: String, cancel: Cancel): Document {
        val h = use(0L) { Native.documentReflow(it, optionsJson, cancel.handle) }
        if (h == 0L) throw EngineException(Native.lastError().ifEmpty { "the document can't be laid out" }, Native.lastStatus())
        return opened(h, 0)
    }

    /**
     * Lays out every page of a reflowable document whose pagination is provisional, returning the
     * settled document, or null when it was already exact. Off the main thread; [cancel] stops it.
     */
    fun settlePagination(cancel: Cancel): Document? {
        if (lock.read { handle == 0L }) return null
        val h = use(0L) { Native.documentSettlePagination(it, cancel.handle) }
        if (h == 0L) {
            if (Native.lastStatus() == OK) return null
            throw EngineException(Native.lastError().ifEmpty { "the pages can't be laid out" }, Native.lastStatus())
        }
        return opened(h, 0)
    }

    /** The place at [page], [top] as a reader_core::DocLocation JSON string, or null on error. */
    fun anchorAtJson(page: Int, top: Float?): String? = use(null) { Native.documentAnchorAtJson(it, page, top != null && !top.isNaN(), top ?: 0f) }

    /** The page (and top, null when none) a DocLocation JSON names, or null when it isn't in this document. */
    fun locateJson(locationJson: String): Pair<Int, Float?>? = use(null) { h ->
        val outTop = FloatArray(1)
        val page = Native.documentLocateJson(h, locationJson, outTop)
        if (page < 0) null else page to outTop[0].takeUnless { it.isNaN() }
    }

    /** The preview of the note a link at place [linkIndex] of [page] points to, as JSON; null when none. */
    fun notePreviewJson(page: Int, linkIndex: Int): String? = use(null) { Native.documentNotePreviewJson(it, page, linkIndex) }

    private inline fun <T> use(fallback: T, f: (Long) -> T): T = lock.read { if (handle == 0L) fallback else f(handle) }

    // Notes are left off: the reader draws them as markers of one size (PageView's notes).
    private fun pageFlags(annotations: Boolean) = RENDER_RGBX or RENDER_NO_NOTES or if (annotations) 0 else RENDER_NO_ANNOTATIONS

    /**
     * Draws the [w]×[h] pixels at ([x], [y]) of [page] at [scale] pixels a point straight into
     * [bitmap]'s pixels (ARGB_8888, at least [w]×[h]; opaque, paper past the page's edge), with no
     * copy: [RENDERED], [SOLID] when every pixel is the first one's, or [FAILED] (cancelled, or the
     * core couldn't).
     */
    fun renderInto(page: Int, scale: Float, x: Int, y: Int, w: Int, h: Int, bitmap: Bitmap, cancel: Cancel, annotations: Boolean = true, theme: PageTheme = PageTheme.ORIGINAL): Int = use(FAILED) {
        val s = Native.renderBitmapThemed(it, page, scale, x, y, w, h, bitmap, cancel.handle, pageFlags(annotations), theme.bits)
        when {
            (s and 0xFFFF) != OK -> FAILED
            (s and RENDERED_SOLID_BIT) != 0 -> SOLID
            else -> RENDERED
        }
    }

    /** As [renderInto] (annotations drawn), with the annotation at place [hidden] of the page's /Annots left out: the page under a text box typed in place. */
    fun renderHiding(page: Int, scale: Float, x: Int, y: Int, w: Int, h: Int, bitmap: Bitmap, cancel: Cancel, hidden: Int, theme: PageTheme = PageTheme.ORIGINAL): Int = use(FAILED) {
        val buf = java.nio.ByteBuffer.allocateDirect(w * h * 4)
        val s = Native.renderHidingThemed(it, page, scale, x, y, w, h, buf, w * 4, cancel.handle, pageFlags(true), theme.bits, hidden)
        if ((s and 0xFFFF) != OK) return@use FAILED
        bitmap.copyPixelsFromBuffer(buf.rewind())
        RENDERED
    }

    fun outline(): List<OutlineItem> = use(emptyList()) { h ->
        val o = Native.outlineOpen(h)
        if (o == 0L) return@use emptyList()
        try {
            val items = Native.outlineItems(o).order(ByteOrder.nativeOrder())
            val strings = bytes(Native.outlineStrings(o))
            // Depth first with depths: rebuilt into a tree with a stack of open parents.
            data class Node(
                val title: String, val page: Int, val top: Float, val depth: Int, val ocgActionJson: String?,
                val children: MutableList<Node> = ArrayList(),
            )
            val roots = ArrayList<Node>()
            val stack = ArrayList<Node>()
            for (i in 0 until items.capacity() / OUTLINE_ITEM) {
                val b = i * OUTLINE_ITEM
                val actionLen = items.getInt(b + 28)
                val action = if (actionLen > 0) String(strings, items.getInt(b + 24), actionLen, Charsets.UTF_8) else null
                val n = Node(String(strings, items.getInt(b), items.getInt(b + 4), Charsets.UTF_8), items.getInt(b + 8), items.getFloat(b + 12), items.getInt(b + 16), action)
                while (stack.isNotEmpty() && stack.last().depth >= n.depth) stack.removeAt(stack.size - 1)
                (stack.lastOrNull()?.children ?: roots) += n
                stack += n
            }
            fun freeze(list: List<Node>): List<OutlineItem> = list.map { OutlineItem(it.title, it.page, it.top, freeze(it.children), it.ocgActionJson) }
            freeze(roots)
        } finally {
            Native.outlineFree(o)
        }
    }

    /**
     * [page]'s notes (sticky notes, and highlights, underlines and strike-throughs with a comment;
     * [also] the annotation at that place though it has no words yet), in reading order, with their
     * replies that have words.
     */
    fun notes(page: Int, also: Int = -1): List<PageNote> = use(emptyList()) { h ->
        val b = Native.documentAnnots(h, page) ?: return@use emptyList()
        val buf = ByteBuffer.wrap(b).order(ByteOrder.nativeOrder())
        class Raw(val index: Int, val kind: Int, val rect: FloatArray, val color: FloatArray?, val replyTo: Int)
        val all = (0 until b.size / PAGE_ANNOT).map { i ->
            val o = i * PAGE_ANNOT
            Raw(buf.getInt(o), buf.getInt(o + 4), floatArrayOf(buf.getFloat(o + 8), buf.getFloat(o + 12), buf.getFloat(o + 16), buf.getFloat(o + 20)),
                if (buf.get(o + 24).toInt() != 0) floatArrayOf(buf.getFloat(o + 28), buf.getFloat(o + 32), buf.getFloat(o + 36)) else null, buf.getInt(o + 40))
        }
        fun text(i: Int, field: Int) = Native.documentAnnotText(h, page, i, field)
        all.filter { a ->
            a.replyTo < 0 && (a.kind == Edit.NOTE || (a.kind in Edit.HIGHLIGHT..Edit.STRIKE && (a.index == also || text(a.index, ANNOT_CONTENTS) != null)))
        }.map { a ->
            val replies = all.filter { it.replyTo == a.index && text(it.index, ANNOT_STATE) == null }.mapNotNull { r ->
                text(r.index, ANNOT_CONTENTS)?.let { PageNote.Reply(text(r.index, ANNOT_AUTHOR), text(r.index, ANNOT_MODIFIED), it) }
            }
            PageNote(page, a.index, a.kind, a.rect, a.color, text(a.index, ANNOT_CONTENTS).orEmpty(), text(a.index, ANNOT_AUTHOR), text(a.index, ANNOT_MODIFIED),
                if (a.kind == Edit.NOTE) null else text(a.index, ANNOT_QUOTE), replies)
        }.sortedWith(compareBy({ it.rect[1] }, { it.rect[0] }))
    }

    /**
     * Where [page]'s note markers go, never over text (the desktop's rules): [zoom] pixels a page
     * point, [room] pixels free beside the page, the sides in pixels.
     */
    fun noteMarkers(page: Int, zoom: Float, room: Float, noteSide: Float, side: Float, badge: Float): List<NoteMarker> = use(emptyList()) { h ->
        val b = Native.documentNoteMarkers(h, page, zoom, room, noteSide, side, badge) ?: return@use emptyList()
        val buf = ByteBuffer.wrap(b).order(ByteOrder.nativeOrder())
        (0 until b.size / NOTE_MARKER).map { i ->
            val o = i * NOTE_MARKER
            NoteMarker(buf.getInt(o), buf.getFloat(o + 4), buf.getFloat(o + 8), buf.getFloat(o + 12), buf.getInt(o + 16) != 0)
        }
    }

    // Layers (crates/ffi/src/layers.rs): the panel's rows and the changes two kinds of caller make.

    /** Whether the document declares layers the panel can show. Cheap: nothing is built. */
    fun hasLayers(): Boolean = use(false) { Native.documentHasLayers(it) }

    /** Bumped on every change to the layer state: tiles rendered with another are stale. */
    fun layerGeneration(): Long = use(0L) { Native.documentLayerGeneration(it) }

    /**
     * The panel's rows, depth first (parents before their children), and the state they were read
     * with; an empty snapshot for a document without layers, null when the core can't read them.
     */
    fun layers(): LayerSnapshot? = use(null) { h ->
        val state = LongArray(4)
        val l = Native.layersOpen(h, state)
        if (l == 0L) return@use null
        try {
            val records = Native.layersItems(l) ?: return@use null
            val buf = ByteBuffer.wrap(records).order(ByteOrder.nativeOrder())
            val strings = Native.layersStrings(l) ?: ByteArray(0)
            LayerSnapshot(
                rows = List(records.size / Native.LAYER_ROW) { i ->
                    val b = i * Native.LAYER_ROW
                    LayerRow(
                        id = buf.getLong(b), parent = buf.getInt(b + 8), depth = buf.getInt(b + 12), flags = buf.getInt(b + 16),
                        radioGroup = buf.getInt(b + 20),
                        name = String(strings, buf.getInt(b + 24), buf.getInt(b + 28), Charsets.UTF_8),
                    )
                },
                isDefault = state[2] != 0L,
                generation = state[3],
            )
        } finally {
            Native.layersFree(l)
        }
    }

    /** Turn a layer on or off from the panel: a /Locked group doesn't move (an action still can). */
    fun setLayerVisible(id: Long, visible: Boolean): LayerToggleResult = use(LayerToggleResult.NOT_FOUND) { h ->
        when (Native.layerSetVisible(h, id, visible)) {
            Native.LAYER_TOGGLE_CHANGED -> LayerToggleResult.CHANGED
            Native.LAYER_TOGGLE_LOCKED -> LayerToggleResult.LOCKED
            Native.LAYER_TOGGLE_NOT_FOUND -> LayerToggleResult.NOT_FOUND
            else -> LayerToggleResult.UNCHANGED
        }
    }

    /** Back to the document's default layer configuration: whether it moved. */
    fun resetLayers(): Boolean = use(false) { Native.layersReset(it) }

    /**
     * Run a `SetOCGState` action as JSON (a [Link.ocgActionJson] or an [OutlineItem.ocgActionJson]):
     * whether any layer's visibility changed. A /Locked group moves: the action is the document's
     * own instruction.
     */
    fun applySetOcgState(json: String): Boolean = use(false) { Native.layersApplyOcgState(it, json) }

    fun links(page: Int): List<Link> = use(emptyList()) { h ->
        Native.linksOpen(h, page).takeIf { it != 0L }?.let(::linksFrom) ?: emptyList()
    }

    /** A form widget's non-script actions (a push button's SubmitForm or Launch), as [links] carries them. */
    fun widgetActions(page: Int, widget: Long): List<Link> = use(emptyList()) { h ->
        Native.widgetActionsOpen(h, page, widget.toInt()).takeIf { it != 0L }?.let(::linksFrom) ?: emptyList()
    }

    private fun linksFrom(l: Long): List<Link> = try {
        val items = Native.linksItems(l).order(ByteOrder.nativeOrder())
        val strings = bytes(Native.linksStrings(l))
        List(items.capacity() / LINK) { i -> decodedLink(items, strings, i * LINK) }
    } finally {
        Native.linksFree(l)
    }

    private fun decodedLink(items: ByteBuffer, strings: ByteArray, b: Int): Link {
        val kind = items.getInt(b + 32)
        val flags = items.getInt(b + 56)
        // A layers or submit action is JSON where a URI sits; its page is >= 0 only when the
        // action chains to a /Next GoTo (otherwise -1 so tapping acts in place).
        fun text(offset: Int, len: Int) = if (len > 0) String(strings, items.getInt(b + offset), len, Charsets.UTF_8) else null
        val uriText = text(24, items.getInt(b + 28))
        val viewText = text(48, items.getInt(b + 52))
        val hintText = text(60, items.getInt(b + 64))
        val y = items.getFloat(b + 20)
        return Link(
            items.getFloat(b), items.getFloat(b + 4), items.getFloat(b + 8), items.getFloat(b + 12),
            items.getInt(b + 16),
            if (y.isNaN()) 0f else y,
            // Only a URI link or a launch target carries a URI; a layers or submit action, a named
            // command and another file's name sit in their own fields so no tap opens them as a site.
            if (kind == Link.URI || kind == Link.LAUNCH) uriText else null,
            kind = kind,
            annot = items.getInt(b + 36),
            viewKind = items.getInt(b + 40),
            viewIndex = items.getInt(b + 44),
            view = viewText,
            ocgActionJson = if (kind == Link.SET_OCG_STATE) uriText else null,
            named = if (kind == Link.NAMED) NamedAction(items.getInt(b + 40), viewText.orEmpty()) else null,
            remote = if (kind == Link.GOTOR) GoToRTarget(
                file = uriText.orEmpty(),
                hint = hintText.orEmpty(),
                blocked = flags and Native.GOTOR_FLAG_BLOCKED != 0,
                newWindow = flags and Native.GOTOR_FLAG_NEW_WINDOW != 0,
                destName = if (flags and Native.GOTOR_FLAG_HAS_DEST_NAME != 0) viewText else null,
                destPage = items.getInt(b + 16),
                destTop = y,
            ) else null,
            submit = if (kind == Link.SUBMIT_FORM) uriText?.let(::submitTarget) else null,
        )
    }

    private fun submitTarget(json: String): SubmitTarget? = runCatching {
        val o = JSONObject(json)
        SubmitTarget(
            url = o.optString("url"),
            fields = o.optJSONArray("fields")?.let { a -> List(a.length()) { a.optString(it) } } ?: emptyList(),
            flags = o.optInt("flags"),
            host = o.optString("display_host"),
            refusal = o.optString("refused").takeIf { it.isNotEmpty() && it != "null" },
        )
    }.getOrNull()

    /** Whether the catalog asks to open in presentation mode (`/PageMode /FullScreen`). */
    val isFullScreen: Boolean get() = pageHints() and HINT_FULL_SCREEN != 0

    /**
     * [page]'s `/Trans` and `/Dur`, or null when the core can't read it. The transition plays on
     * arrival; [PagePresentation.duration] is the `/Dur` hold in seconds (null: no auto-advance).
     */
    fun pagePresentation(page: Int): PagePresentation? = use(null) { h ->
        val b = Native.pagePresentation(h, page) ?: return@use null
        if (b.size < Native.PAGE_PRESENTATION) return@use null
        val buf = ByteBuffer.wrap(b).order(ByteOrder.nativeOrder())
        val transition = if (buf.getInt(0) != 0) PageTransition(
            style = buf.getInt(4), duration = buf.getFloat(8), dimension = buf.getInt(12), motion = buf.getInt(16),
            direction = buf.getInt(20), scale = buf.getFloat(24), opaque = buf.getInt(28) != 0,
        ) else null
        PagePresentation(transition, if (buf.getInt(32) != 0) buf.getFloat(36) else null)
    }

    /**
     * Resolve a `/GoToR` destination against this (target) document: [destName] (null: none) is a
     * named destination in it, else [page] (0-based) and [top] (NaN: the page's top) are used. Null
     * when the destination names no page; [PagePlace.top] is NaN when it names none.
     */
    fun resolveRemoteDest(page: Int, top: Float = Float.NaN, destName: String? = null): PagePlace? = use(null) { h ->
        val outPage = IntArray(1)
        val outTop = FloatArray(1)
        if (Native.resolveRemoteDest(h, page, top, destName?.takeIf { it.isNotEmpty() }, outPage, outTop) != OK) return@use null
        PagePlace(outPage[0], outTop[0])
    }

    /**
     * [page]'s 3D annotations in /Annots order, from the page's dictionaries alone (nothing is
     * decoded): empty without allocating records for the pages that have none. [Model3DInfo]
     * carries each one's place for [openScene3D].
     */
    fun models3D(page: Int): List<Model3DInfo> = use(emptyList()) { h ->
        val b = Native.pageModels3D(h, page) ?: return@use emptyList()
        if (b.size < Native.MODEL_3D_RECORD) return@use emptyList()
        val buf = ByteBuffer.wrap(b).order(ByteOrder.nativeOrder())
        List(b.size / Native.MODEL_3D_RECORD) { i ->
            val o = i * Native.MODEL_3D_RECORD
            val flags = buf.getInt(o + 12)
            Model3DInfo(
                annotIndex = buf.getInt(o),
                format = buf.getInt(o + 4),
                activation = buf.getInt(o + 8),
                interactive = flags and Native.MODEL_3D_INTERACTIVE != 0,
                hasPoster = flags and Native.MODEL_3D_HAS_POSTER != 0,
                viewCount = buf.getInt(o + 16),
                rect = RectF(buf.getFloat(o + 24), buf.getFloat(o + 28), buf.getFloat(o + 32), buf.getFloat(o + 36)),
            )
        }
    }

    /**
     * Decodes the 3D annotation at place [annotIndex] of [page] (as [models3D] lists it) into a
     * [Scene3D] the viewport drives, or null when this build can't read it (Native.lastStatus()
     * and lastError() on this thread right after say why: unsupported, over the mobile budget,
     * malformed). Off the main thread; [cancel] stops it.
     * Close the scene once its viewport is detached: it doesn't depend on this document.
     */
    fun openScene3D(page: Int, annotIndex: Int, cancel: Cancel? = null): Scene3D? = use(null) { h ->
        Scene3D.open(Native.model3DOpen(h, page, annotIndex, cancel?.handle ?: 0L))
    }

    /**
     * Whether [page] has media, as a bit per kind ([Native.MEDIA_SOUND] ... [Native.MEDIA_3D]; 0:
     * none). Cheap: it reuses the page's media list, read once and kept, so the scroll path may ask.
     */
    /** Whether the document contains any playable audio or video (computed once at open; O(1)). */
    fun hasMedia(): Boolean = use(false) { Native.documentHasMedia(it) }

    fun mediaFlags(page: Int): Int = use(0) { Native.pageMediaFlags(it, page) }

    /** Whether [page] has any media at all. */
    fun hasMedia(page: Int): Boolean = mediaFlags(page) != 0

    /**
     * [page]'s media in /Annots order, one record a clip (a Sound, a Movie, a Screen rendition, a
     * RichMedia asset or a 3D model). Reads dictionaries only: no clip is decoded.
     */
    fun media(page: Int): List<PageMedia> = use(emptyList()) { h ->
        val l = Native.pageMedia(h, page)
        if (l == 0L) return@use emptyList()
        try {
            val items = Native.mediaItems(l).order(ByteOrder.nativeOrder())
            val strings = bytes(Native.mediaStrings(l))
            List(items.capacity() / Native.MEDIA_RECORD) { i ->
                val b = i * Native.MEDIA_RECORD
                PageMedia(
                    index = items.getInt(b), kind = items.getInt(b + 4), flags = items.getInt(b + 8),
                    tempPolicy = items.getInt(b + 12), size = items.getLong(b + 16),
                    rect = floatArrayOf(items.getFloat(b + 24), items.getFloat(b + 28), items.getFloat(b + 32), items.getFloat(b + 36)),
                    title = String(strings, items.getInt(b + 40), items.getInt(b + 44), Charsets.UTF_8),
                    ext = String(strings, items.getInt(b + 48), items.getInt(b + 52), Charsets.UTF_8),
                    mime = String(strings, items.getInt(b + 56), items.getInt(b + 60), Charsets.UTF_8),
                    uri = String(strings, items.getInt(b + 64), items.getInt(b + 68), Charsets.UTF_8),
                )
            }
        } finally {
            Native.mediaListFree(l)
        }
    }

    /**
     * Opens media [index] of [page] (a [PageMedia.index]) as a random-access stream over the core's
     * bytes: a window into the file for an unfiltered clip, a decode or a private spill file
     * otherwise. Null when it can't be opened ([Native.lastStatus]); close the stream when done.
     */
    fun openMediaStream(page: Int, index: Int, cancel: Cancel? = null): MediaStream? = use(null) { h ->
        val out = LongArray(2)
        val stream = Native.mediaStreamOpen(h, page, index, cancel?.handle ?: 0L, out)
        if (stream == 0L) return@use null
        val mime = Native.mediaStreamMime(stream)
        val ext = Native.mediaStreamExt(stream)
        MediaStream(
            stream, out[0], String(bytes(mime), Charsets.UTF_8), String(bytes(ext), Charsets.UTF_8),
            out[1] and Native.MEDIA_STREAM_ZERO_COPY.toLong() != 0L,
        )
    }

    /**
     * Writes media [index] of [page] into [fd], a descriptor open for writing on a new file (the
     * caller's own: duplicated here, closed by the caller): the bytes written, or -1
     * ([Native.lastStatus]). Off the main thread: the core decodes once, straight into the file.
     */
    fun writeMediaToFd(page: Int, index: Int, fd: Int, cancel: Cancel? = null): Long = use(-1L) { h ->
        val out = LongArray(1)
        if (Native.mediaWriteFd(h, page, index, fd, cancel?.handle ?: 0L, out) != OK) return@use -1L
        out[0]
    }

    fun text(page: Int): PageText = use(PageText(FloatArray(0), IntArray(0), IntArray(0))) { h ->
        val t = Native.textOpen(h, page)
        if (t == 0L) return@use PageText(FloatArray(0), IntArray(0), IntArray(0))
        try {
            val chars = Native.textChars(t).order(ByteOrder.nativeOrder())
            val n = chars.capacity() / CHAR
            val boxes = FloatArray(n * 4)
            val lines = IntArray(n)
            for (i in 0 until n) {
                val b = i * CHAR
                lines[i] = chars.getInt(b + 4)
                // The glyph's quad (four corners, x then y each) to its upright box.
                var x0 = Float.MAX_VALUE
                var y0 = Float.MAX_VALUE
                var x1 = -Float.MAX_VALUE
                var y1 = -Float.MAX_VALUE
                for (c in 0 until 4) {
                    val x = chars.getFloat(b + 8 + c * 8)
                    val y = chars.getFloat(b + 12 + c * 8)
                    x0 = min(x0, x)
                    y0 = min(y0, y)
                    x1 = max(x1, x)
                    y1 = max(y1, y)
                }
                boxes[i * 4] = x0
                boxes[i * 4 + 1] = y0
                boxes[i * 4 + 2] = x1
                boxes[i * 4 + 3] = y1
            }
            val w = Native.textWords(t).order(ByteOrder.nativeOrder())
            val words = IntArray(w.capacity() / SPAN * 2)
            for (i in 0 until words.size / 2) {
                words[i * 2] = w.getInt(i * SPAN)
                words[i * 2 + 1] = w.getInt(i * SPAN + 4)
            }
            PageText(boxes, lines, words)
        } finally {
            Native.textFree(t)
        }
    }

    /** [page]'s whole text, lines joined by newlines (for reading aloud; it doesn't index like the characters). */
    fun pageString(page: Int): String = use("") { h ->
        val t = Native.textOpen(h, page)
        if (t == 0L) return@use ""
        try {
            String(bytes(Native.textUtf8(t)), Charsets.UTF_8)
        } finally {
            Native.textFree(t)
        }
    }

    /** Characters [start] to [end] of [page]'s text, as the core joins them (spaces and line breaks where they read). */
    fun textRange(page: Int, start: Int, end: Int): String = use("") { h ->
        val t = Native.textOpen(h, page)
        if (t == 0L) return@use ""
        try {
            Native.textRange(t, start, end)
        } finally {
            Native.textFree(t)
        }
    }

    /** Matches of [query] on pages [first] to [first] + [count], case- and accent-insensitive. */
    fun search(query: String, first: Int, count: Int, cancel: Cancel): List<SearchHit> = use(emptyList()) { h ->
        readHits(Native.search(h, query, SEARCH_IGNORE_DIACRITICS, first, count, 0, cancel.handle))
    }

    /**
     * The whole document written as [format] (Native.EXPORT_*) into [fd], a new, empty file the
     * caller closes, and what it wrote into [report] (Native.export's 9: [EXPORT_TABLES] is the
     * tables'): a READER_STATUS (0 written, 6 cancelled; 1 once the document is closed). Off the
     * main thread: a long document takes a second or so.
     */
    fun export(format: Int, fd: Int, cancel: Cancel, report: LongArray? = null): Int = use(1) { h -> Native.export(h, format, fd, cancel.handle, report) }

    /** Whether reading the file has needed repairing so far (a damaged file, read repaired in memory; the file is untouched). Cheap. */
    fun repaired(): Boolean = use(false) { h -> (Native.repairs(h)?.size ?: 0) > 0 }

    /** What the catalog says about scripts (READER_JS_* bits): a few dictionary lookups, no VM; 0 for a document without any. */
    fun scriptHints(): Int = use(0) { h -> Native.documentJavascript(h) }

    /** [hit]'s text with up to [around] characters of its page's text each side (one text read). */
    fun snippet(hit: SearchHit, around: Int): Snippet? = use(null) { h ->
        val t = Native.textOpen(h, hit.page)
        if (t == 0L) return@use null
        try {
            val n = Native.textChars(t).capacity() / CHAR
            val s = hit.start.coerceIn(0, n)
            val e = hit.end.coerceIn(s, n)
            // One range read whole: the core puts the space or line break between lines only inside
            // a range, so the match is found in it rather than read on its own.
            val before = Native.textRange(t, max(0, s - around), s)
            val match = Native.textRange(t, s, e)
            val whole = Native.textRange(t, max(0, s - around), min(n, e + around))
            val at = whole.indexOf(match, max(0, before.length - 2)).takeIf { it >= 0 } ?: before.length.coerceAtMost(whole.length)
            Snippet(whole.substring(0, at), match, whole.substring(min(whole.length, at + match.length)))
        } finally {
            Native.textFree(t)
        }
    }

    /** How the file asks to be laid out: [HINT_TWO_PAGES], [HINT_COVER_ALONE], [HINT_RIGHT_TO_LEFT] flags. */
    fun pageHints(): Int = use(0) { Native.pageHints(it) }

    /** Runs [f] with the core's handle (an edit session begins from it), [fallback] once closed. */
    internal fun <T> withHandle(fallback: T, f: (Long) -> T): T = use(fallback, f)

    /** A new, empty selection of the text (the core's), or null if the core couldn't make one. */
    fun selection(): TextSelection? = use(null) { h -> Native.selectionNew(h).takeIf { it != 0L }?.let { TextSelection(it) } }

    override fun close() = lock.write {
        if (handle != 0L) Native.close(handle)
        handle = 0L
    }

    companion object {
        private const val OK = 0
        private const val RENDER_RGBX = 2 // READER_RENDER_RGBX
        private const val RENDER_NO_ANNOTATIONS = 1 // READER_RENDER_NO_ANNOTATIONS
        private const val RENDER_NO_NOTES = 8 // READER_RENDER_NO_NOTES
        private const val PAGE_ANNOT = 44 // sizeof(ReaderPageAnnot)
        private const val NOTE_MARKER = 20 // sizeof(ReaderNoteMarker)
        // reader_document_annot_text's READER_ANNOT_ fields.
        private const val ANNOT_CONTENTS = 0
        private const val ANNOT_AUTHOR = 1
        private const val ANNOT_MODIFIED = 2
        private const val ANNOT_STATE = 3
        private const val ANNOT_QUOTE = 4
        private const val RENDERED_SOLID_BIT = 0x20000 // READER_RENDERED_SOLID in a render's result

        /** [renderInto]'s results. */
        const val FAILED = -1
        const val RENDERED = 0
        const val SOLID = 1
        private const val PAGE_SIZES_EXACT = 1 // READER_PAGE_SIZES_EXACT
        private const val SIZES_EXACT = 0x10000 // reader_page_sizes' result when every size is exact
        private const val STATUS_PASSWORD_NEEDED = 10 // READER_STATUS_PASSWORD_NEEDED
        private const val STATUS_PASSWORD_WRONG = 11 // READER_STATUS_PASSWORD_WRONG
        internal const val SEARCH_IGNORE_DIACRITICS = 4

        // Record sizes in bytes (crates/ffi/include/reader.h).
        private const val CHAR = 40 // codepoint, line, quad[8]
        private const val SPAN = 28 // first, count, bbox, rtl
        private const val HIT = 20 // page, start, end, first_rect, rect_count
        private const val OUTLINE_ITEM = 32 // title_offset, title_len, page, top, depth, open, action_offset, action_len
        private const val LINK = 68 // rect, page, top, uri_offset, uri_len, kind, annot, view_kind, view_index, view_offset, view_len, flags, hint_offset, hint_len

        /** Loads the core's library (its JNI_OnLoad registers the natives): off the main thread, early, so the first open doesn't wait for it. */
        fun preload() {
            Native.abiVersion()
            check(Native.mediaRecordSize() == Native.MEDIA_RECORD) { "ReaderMedia is ${Native.mediaRecordSize()} bytes, the app reads ${Native.MEDIA_RECORD}" }
        }

        /** Bound the core's caches to about [bytes] (reader_set_memory_budget); before the first open. */
        fun setMemoryBudget(bytes: Long) = Native.setMemoryBudget(bytes)

        /** The app's cache folder for private copies of big documents opened from a descriptor (reader_set_temp_dir); before the first open. */
        fun setTempDir(dir: String) = Native.setTempDir(dir)

        /** Let go of the core's caches (reader_trim): [all] when memory is critical or the app is out of sight. */
        fun trim(all: Boolean) = Native.trim(if (all) 2 else 1)

        /** Opens the file at [path]; [startPage]'s size is exact from the start (the others may be quick: [pageSizes]). */
        fun open(path: String, password: String? = null, startPage: Int = 0): Document = withPassword(password) { opened(Native.openPath(path, it), startPage) }

        /** Opens the file behind [fd] (a ParcelFileDescriptor's, from any content provider); the core keeps its own copy of the descriptor. */
        fun open(fd: Int, password: String? = null, startPage: Int = 0): Document = withPassword(password) { opened(Native.openFd(fd, it), startPage) }

        /** [password] as the UTF-8 bytes the core takes, wiped once [f] returns. */
        private inline fun <T> withPassword(password: String?, f: (ByteArray?) -> T): T {
            val bytes = password?.encodeToByteArray()
            try {
                return f(bytes)
            } finally {
                bytes?.fill(0)
            }
        }

        private fun opened(handle: Long, startPage: Int): Document {
            if (Native.abiVersion() != Native.ABI) throw EngineException("the native library is interface ${Native.abiVersion()}, this app reads ${Native.ABI}")
            val h = handle
            if (h == 0L) when (Native.lastStatus()) {
                STATUS_PASSWORD_NEEDED -> throw NeedsPassword(wrong = false)
                STATUS_PASSWORD_WRONG -> throw NeedsPassword(wrong = true)
            }
            if (h == 0L) throw EngineException(Native.lastError().ifEmpty { "the file can't be opened" }, Native.lastStatus())
            // Every page's size in one call, quick: a long document's page tree isn't walked before
            // its first page shows.
            val n = Native.pageCount(h)
            val buf = FloatArray(2 * n)
            val status = Native.pageSizes(h, 0, intArrayOf(startPage.coerceIn(0, max(0, n - 1))), buf)
            if ((status and 0xFFFF) != OK) {
                Native.close(h)
                throw EngineException(Native.lastError().ifEmpty { "the pages' sizes can't be read" })
            }
            return Document(h, List(n) { PageSize(buf[2 * it], buf[2 * it + 1]) }, status and SIZES_EXACT != 0)
        }

        // READER_HINT_*.
        const val HINT_TWO_PAGES = 1
        const val HINT_COVER_ALONE = 2
        const val HINT_RIGHT_TO_LEFT = 4
        const val HINT_FULL_SCREEN = 8

        /** A document handle the core made (an edit session's document as edited), or null for 0. */
        internal fun adopt(handle: Long): Document? = if (handle == 0L) null else opened(handle, 0)

        /** A search handle's hits (a search's, or a selection's highlight), read and freed; none for 0. */
        internal fun readHits(s: Long): List<SearchHit> {
            if (s == 0L) return emptyList()
            try {
                val hits = Native.searchHits(s).order(ByteOrder.nativeOrder())
                val rects = Native.searchRects(s).order(ByteOrder.nativeOrder())
                return List(hits.capacity() / HIT) { i ->
                    val b = i * HIT
                    val firstRect = hits.getInt(b + 12)
                    val n = hits.getInt(b + 16)
                    SearchHit(hits.getInt(b), FloatArray(n * 4) { rects.getFloat((firstRect + it / 4) * 16 + (it % 4) * 4) }, hits.getInt(b + 4), hits.getInt(b + 8))
                }
            } finally {
                Native.searchFree(s)
            }
        }

        // A relative read from a duplicate: the absolute bulk get(index, array) is API 35.
        private fun bytes(b: ByteBuffer) = ByteArray(b.capacity()).also { b.duplicate().apply { position(0) }.get(it) }
    }
}

/** A cancel flag in the core: [cancel] stops the render or search given it as soon as it can. */
class Cancel : Closeable {
    // Cancelled from one thread while another may close it: one at a time, and once closed (or
    // closed again) neither touches the freed flag.
    private var flag = Native.cancelNew()

    internal val handle: Long
        get() = synchronized(this) { flag }

    fun cancel() = synchronized(this) {
        if (flag != 0L) Native.cancel(flag)
    }

    override fun close() = synchronized(this) {
        if (flag != 0L) Native.cancelFree(flag)
        flag = 0L
    }
}

/**
 * The registered built-in formats (Native.formatsJson, reader_core's format registry): their codes,
 * names, mask bits and type lists, and the enabled extensions, MIME types and UTIs. Parsed once and
 * kept until [invalidate] (after the enabled mask changes).
 */
object Formats {
    data class Format(
        val id: Int,
        val code: String,
        val settingsId: String,
        val name: String,
        val bit: Int,
        val enabled: Boolean,
        val extensions: List<String>,
        val mimeTypes: List<String>,
        val utTypes: List<String>,
    )

    private class Snapshot(
        val formats: List<Format>,
        val enabledExtensions: List<String>,
        val enabledMimeTypes: List<String>,
        val enabledUtTypes: List<String>,
    )

    @Volatile private var cached: Snapshot? = null

    private fun snapshot(): Snapshot = cached ?: synchronized(this) {
        cached ?: parse().also { cached = it }
    }

    /** Every registered built-in format (PDF is implicit, always enabled). */
    fun all(): List<Format> = snapshot().formats

    /** The registered formats currently enabled. */
    fun enabled(): List<Format> = all().filter { it.enabled }

    /** Every file extension the enabled formats accept, starting with PDF's. */
    fun enabledExtensions(): List<String> = snapshot().enabledExtensions

    /** Every MIME type the enabled formats accept, starting with application/pdf. */
    fun enabledMimeTypes(): List<String> = snapshot().enabledMimeTypes

    /** Every Unix file type the enabled formats accept, starting with com.adobe.pdf. */
    fun enabledUtTypes(): List<String> = snapshot().enabledUtTypes

    fun byCode(code: String?): Format? = code?.takeIf { it.isNotEmpty() }?.let { c -> all().firstOrNull { it.code.equals(c, ignoreCase = true) || it.settingsId.equals(c, ignoreCase = true) } }

    fun byExtension(ext: String?): Format? {
        val e = ext?.trim()?.trimStart('.')?.takeIf { it.isNotEmpty() } ?: return null
        return all().firstOrNull { f -> f.extensions.any { it.equals(e, ignoreCase = true) } }
    }

    /** The format a file name or path names by its extension, or null. */
    fun byFilename(name: String?): Format? {
        if (name.isNullOrBlank()) return null
        val base = name.substringAfterLast('/').substringAfterLast('\\')
        val ext = base.substringAfterLast('.', "")
        return (if (ext.isNotEmpty()) byExtension(ext) else null) ?: byExtension(base.trimStart('.'))
    }

    fun byMime(mime: String?): Format? {
        val m = mime?.substringBefore(';')?.trim()?.takeIf { it.isNotEmpty() } ?: return null
        return all().firstOrNull { f -> f.mimeTypes.any { it.equals(m, ignoreCase = true) } }
    }

    /**
     * The format code at the start of a format error message ("epub: ..." or
     * "format_disabled: epub: ..."), or null when the message names none.
     */
    fun errorCode(message: String?): String? {
        if (message.isNullOrBlank()) return null
        val m = message.removePrefix("format_disabled: ").removePrefix("invalid_document: ")
        val code = m.substringBefore(':', "").trim()
        return code.takeIf { it.isNotEmpty() && it.all { c -> c.isLetterOrDigit() || c == '-' || c == '_' || c == '.' } }
    }

    /** The next call re-reads the registry (after its enabled mask changes). */
    fun invalidate() {
        cached = null
    }

    private fun parse(): Snapshot {
        val root = JSONObject(Native.formatsJson())
        fun strings(o: JSONObject, key: String): List<String> {
            val a = o.optJSONArray(key) ?: return emptyList()
            return List(a.length()) { i -> a.optString(i) }.filter { it.isNotEmpty() }
        }
        val list = root.optJSONArray("formats") ?: JSONArray()
        val formats = List(list.length()) { i -> list.optJSONObject(i) }.mapNotNull { o ->
            if (o == null) return@mapNotNull null
            val code = o.optString("code")
            Format(
                id = o.optInt("id"),
                code = code,
                settingsId = o.optString("settings_id", code),
                name = o.optString("name", code.uppercase()),
                bit = o.optInt("bit"),
                enabled = o.optBoolean("enabled", true),
                extensions = strings(o, "extensions"),
                mimeTypes = strings(o, "mime_types"),
                utTypes = strings(o, "ut_types"),
            )
        }
        return Snapshot(formats, strings(root, "enabled_extensions"), strings(root, "enabled_mime_types"), strings(root, "enabled_ut_types"))
    }
}
