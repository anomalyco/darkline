package reader.engine

import android.graphics.RectF
import androidx.compose.runtime.Immutable
import java.io.Closeable
import java.nio.ByteBuffer
import java.nio.ByteOrder
import reader.ffi.Native

/** A page's shown size in points. */
@Immutable
data class PageSize(val width: Float, val height: Float)

/**
 * An outline entry: where it goes (page -1: nowhere in the document; top in points, NaN: the
 * page's top), and the `SetOCGState` action its own /A carries ([ocgActionJson], null: none): a
 * bookmark that switches the document's layers.
 */
@Immutable
data class OutlineItem(
    val title: String,
    val page: Int,
    val top: Float,
    val children: List<OutlineItem>,
    val ocgActionJson: String? = null,
)

/** A viewer command (`/S /Named`) a link or a bookmark asks for: its [code] (Native.NAMED_*) and its `/N` [name]. */
@Immutable
data class NamedAction(val code: Int, val name: String) {
    /** The page it turns to from [current] in a document of [count] pages, or null when it doesn't turn. */
    fun targetPage(current: Int, count: Int): Int? = when (code) {
        Native.NAMED_NEXT_PAGE -> (current + 1).takeIf { it < count }
        Native.NAMED_PREV_PAGE -> (current - 1).takeIf { it >= 0 }
        Native.NAMED_FIRST_PAGE -> 0.takeIf { count > 0 && current > 0 }
        Native.NAMED_LAST_PAGE -> (count - 1).takeIf { count > 0 && current < count - 1 }
        else -> null
    }
}

/**
 * What a `/GoToR` link names: another file ([file], its display name, and [hint], a relative path
 * for a sandboxed platform or "" for an absolute one), whether the name may be used at all
 * ([blocked]: a URL, a device path, a name that isn't a PDF…, refused on the name alone), whether
 * the file opens in a new window, and the destination in it: [destName] (a named destination,
 * resolved with [Document.resolveRemoteDest]) or [destPage] (0-based; -1 when it names none) and
 * [destTop] (page points, NaN when the destination names none).
 */
@Immutable
data class GoToRTarget(
    val file: String,
    val hint: String,
    val blocked: Boolean,
    val newWindow: Boolean,
    val destName: String?,
    val destPage: Int,
    val destTop: Float,
)

/**
 * A form-submit action as the core carries it: its URL, fields, Table 237 flags, the host the
 * resolver sees, and why it is refused (null: a public https host).
 */
@Immutable
data class SubmitTarget(
    val url: String,
    val fields: List<String>,
    val flags: Int,
    val host: String,
    val refusal: String?,
)

/** A form submit serialized for its confirmation: the whole destination, the format and every field it sends. */
@Immutable
data class SubmitConfirmation(
    val url: String,
    val displayUrl: String,
    val host: String,
    /** html, fdf, xfdf or pdf. */
    val format: String,
    val wholeDocument: Boolean,
    val fields: List<Field>,
    val flags: Int,
) {
    @Immutable data class Field(val name: String, val value: String)
}

/** A page and a place on it (page points from the top-left); [top] is NaN when it names none. */
@Immutable
data class PagePlace(val page: Int, val top: Float) {
    val topOrNull: Float? get() = if (top.isNaN()) null else top
}

/**
 * A link's area on its page (points from the top-left), and what it targets: a page in the
 * document, a URI, a 3D view ([kind] [GOTO_3D], naming the annotation at [annot] of [page] and
 * the view to apply: [viewKind] MODEL_3D_VIEW_* with [viewIndex] or [view] its name), a viewer
 * command ([kind] [NAMED], [named]) or a place in another file ([kind] [GOTOR], [remote]).
 */
@Immutable
data class Link(
    val left: Float,
    val top: Float,
    val right: Float,
    val bottom: Float,
    val page: Int,
    val y: Float,
    val uri: String?,
    val kind: Int = GOTO,
    val annot: Int = -1,
    val viewKind: Int = 0,
    val viewIndex: Int = 0,
    val view: String? = null,
    /**
     * A SetOCGState action as JSON ([kind] [SET_OCG_STATE]), for
     * [Document.applySetOcgState]; [page] is >= 0 when the action chains to a /Next GoTo, or -1
     * when it switches layers in place without scrolling.
     */
    val ocgActionJson: String? = null,
    /** A viewer command ([kind] [NAMED]): its code and its name as the file writes it. */
    val named: NamedAction? = null,
    /** Another file's place ([kind] [GOTOR]): its name, whether it may be used, and its destination. */
    val remote: GoToRTarget? = null,
    /** A submit action ([kind] [SUBMIT_FORM]): its URL, fields, flags, host and refusal. */
    val submit: SubmitTarget? = null,
) {
    companion object {
        /** READER_LINK_GOTO: a page. */
        const val GOTO = 0
        /** READER_LINK_URI: [uri]. */
        const val URI = 1
        /** READER_LINK_GOTO_3D: a GoTo3DView action. */
        const val GOTO_3D = 2
        /** READER_LINK_SET_OCG_STATE: a SetOCGState action, [ocgActionJson]. */
        const val SET_OCG_STATE = 3
        /** READER_LINK_NAMED: a viewer command, [named]. */
        const val NAMED = 4
        /** READER_LINK_GOTOR: a place in another file, [remote]. */
        const val GOTOR = 5
        /** READER_LINK_SUBMIT_FORM: a submit action, [submit]. */
        const val SUBMIT_FORM = 6
        /** READER_LINK_LAUNCH: a launch action's file or command, in [uri]. */
        const val LAUNCH = 7
    }
}

/** A page's `/Trans`, normalized: [style] (Native.TRANS_*), [duration] seconds (0 for Replace), [direction] `/Di` in degrees (-1 for `/None`). */
@Immutable
class PageTransition(
    val style: Int,
    val duration: Float,
    val dimension: Int,
    val motion: Int,
    val direction: Int,
    val scale: Float,
    val opaque: Boolean,
) {
    /** `/Di /None`: a centre scale with no travel (only Fly reads it). */
    val noDirection get() = direction < 0
}

/** A page's `/Trans` and `/Dur` (seconds; null: no auto-advance). */
@Immutable
class PagePresentation(val transition: PageTransition?, val duration: Float?)

/**
 * A transition fixed for one page pair and stage, as [Document.pagePresentation] gives it: its
 * length, whether it reveals through a mask (Dissolve, Glitter, the diagonal Wipe), and the frame
 * at one progress. It holds the core's plan: close it when the transition ends.
 */
class TransitionPlan private constructor(private var handle: Long) : Closeable {
    /**
     * A plan from a page's [presentation] (its `/Trans`), as `reducedMotion` plays it, for the pair
     * [fromPage] to [toPage] on a [stageWidth] x [stageHeight] stage with the pages at [oldRect]
     * and [newRect] (four floats each: left, top, right, bottom). Close it when the transition ends.
     */
    constructor(
        presentation: PagePresentation,
        reducedMotion: Boolean,
        fromPage: Int,
        toPage: Int,
        stageWidth: Float,
        stageHeight: Float,
        oldRect: FloatArray,
        newRect: FloatArray,
    ) : this(Native.transitionPlanNew(spec(presentation), reducedMotion, fromPage, toPage, stageWidth, stageHeight, oldRect, newRect))

    /** Whether the core made the plan (a failed [Native.transitionPlanNew]). */
    val valid get() = handle != 0L
    val durationMs: Long = if (handle == 0L) 0 else Native.transitionPlanDurationMs(handle)
    val hasMask: Boolean = handle != 0L && Native.transitionPlanHasMask(handle)

    /** The frame at progress [t] (0..=1), or null once closed (Native.lastStatus says why). */
    fun sample(t: Float): TransitionFrame? = synchronized(this) {
        if (handle == 0L) return null
        val b = Native.transitionPlanSample(handle, t) ?: return null
        if (b.size < Native.TRANSITION_FRAME) return null
        val buf = ByteBuffer.wrap(b).order(ByteOrder.nativeOrder())
        fun layer(o: Int) = TransitionLayer(
            present = buf.getInt(o) != 0,
            source = buf.getInt(o + 4),
            left = buf.getFloat(o + 8),
            top = buf.getFloat(o + 12),
            width = buf.getFloat(o + 16),
            height = buf.getFloat(o + 20),
            offsetX = buf.getFloat(o + 24),
            offsetY = buf.getFloat(o + 28),
            scale = buf.getFloat(o + 32),
            opacity = buf.getFloat(o + 36),
            mask = buf.getInt(o + 40),
            clipCount = buf.getInt(o + 44).coerceIn(0, 16),
            clips = FloatArray(16 * 4) { k ->
                val clip = o + 48 + (k / 4) * 16
                buf.getFloat(clip + (k % 4) * 4)
            },
        )
        TransitionFrame(listOf(layer(0), layer(Native.TRANSITION_LAYER)), buf.getFloat(608), buf.getInt(612) != 0)
    }

    /** Paint the cells the mask reveals in (prevT, nextT] from [newPixels] into [dst]: both direct RGBA8, [width] x [height]. */
    fun applyMaskDelta(dst: ByteBuffer, newPixels: ByteBuffer, width: Int, height: Int, prevT: Float, nextT: Float): Boolean = synchronized(this) {
        handle != 0L && Native.transitionPlanApplyMaskDelta(handle, dst, newPixels, width, height, prevT, nextT) == 0
    }

    override fun close() = synchronized(this) {
        if (handle != 0L) Native.transitionPlanFree(handle)
        handle = 0L
    }

    private companion object {
        /** A [PagePresentation] as the PAGE_PRESENTATION bytes reader_transition_plan_new reads. */
        fun spec(p: PagePresentation): ByteArray {
            val b = ByteBuffer.allocate(Native.PAGE_PRESENTATION).order(ByteOrder.nativeOrder())
            p.transition?.let { t ->
                b.putInt(0, 1)
                b.putInt(4, t.style)
                b.putFloat(8, t.duration)
                b.putInt(12, t.dimension)
                b.putInt(16, t.motion)
                b.putInt(20, t.direction)
                b.putFloat(24, t.scale)
                b.putInt(28, if (t.opaque) 1 else 0)
            }
            p.duration?.let {
                b.putInt(32, 1)
                b.putFloat(36, it)
            }
            return b.array()
        }
    }
}

/** One page layer of a [TransitionFrame]: [source] is Native.LAYER_OLD or LAYER_NEW; [clips] are four floats each (left, top, right, bottom). */
@Immutable
class TransitionLayer(
    val present: Boolean,
    val source: Int,
    val left: Float,
    val top: Float,
    val width: Float,
    val height: Float,
    val offsetX: Float,
    val offsetY: Float,
    val scale: Float,
    val opacity: Float,
    val mask: Int,
    /** The clips in use, 0..=16 (0: the layer isn't clipped); [clips] past them are zero. */
    val clipCount: Int,
    val clips: FloatArray,
)

/** The frame at one progress: the layers to paint in order (the new page over the old one) and whether the transition is over. */
@Immutable
class TransitionFrame(val layers: List<TransitionLayer>, val progress: Float, val done: Boolean)

/**
 * One row of the layers panel: a group to switch, or a heading from the file's /Order that only
 * groups what's under it (a label: no id, no state). [parent] is the row's parent index in the
 * snapshot, -1 at the top; [radioGroup] is the first radio-button group it belongs to, -1 for
 * none (turning it on turns its siblings off).
 */
@Immutable
data class LayerRow(
    val id: Long,
    val parent: Int,
    val depth: Int,
    val flags: Int,
    val radioGroup: Int,
    val name: String,
) {
    val label get() = flags and Native.LAYER_FLAG_LABEL != 0
    val visible get() = flags and Native.LAYER_FLAG_VISIBLE != 0
    /** On in the document's default configuration. */
    val defaultVisible get() = flags and Native.LAYER_FLAG_DEFAULT_VISIBLE != 0
    /** /Locked: the panel can't switch it (a link or an outline action still can). */
    val locked get() = flags and Native.LAYER_FLAG_LOCKED != 0
    val hasChildren get() = flags and Native.LAYER_FLAG_HAS_CHILDREN != 0
    val inRadioGroup get() = flags and Native.LAYER_FLAG_RADIO_GROUP != 0
}

/**
 * The document's layers at one moment: the panel's rows depth first (parents before their
 * children) and the state they were read with.
 */
@Immutable
class LayerSnapshot(val rows: List<LayerRow>, val isDefault: Boolean, val generation: Long)

/** What [Document.setLayerVisible] did. */
enum class LayerToggleResult {
    /** It moved to the state asked for. */
    CHANGED,

    /** It was already in the state asked for. */
    UNCHANGED,

    /** /Locked: the panel can't switch it. */
    LOCKED,

    /** No group has that id. */
    NOT_FOUND,
}

/**
 * A page's characters in reading order: each one's box ([boxes], four floats: left, top, right,
 * bottom in points) and line ([lines]); [words] as first, count pairs. Selection works on these
 * character indices.
 */
@Immutable
class PageText(val boxes: FloatArray, val lines: IntArray, val words: IntArray) {
    val count get() = lines.size
}

/** One match: its page, characters [start] to [end] there, and rectangles (four floats each, points from the top-left, one per line). */
@Immutable
class SearchHit(val page: Int, val rects: FloatArray, val start: Int = 0, val end: Int = 0)

/** A match with the words around it: [before] it, the match, [after] it, cut at word edges. */
@Immutable
class Snippet(val before: String, val match: String, val after: String)

/** The core couldn't: [status] is its ReaderStatus (2: the file couldn't be read, 3: not a PDF it can read). */
open class EngineException(message: String, val status: Int = 0) : Exception(message)

/** The document is encrypted: no password was given, or [wrong] (the one given didn't open it). */
class NeedsPassword(val wrong: Boolean) : EngineException(if (wrong) "wrong password" else "password needed")

/**
 * A note on a page as the core lists it (the desktop's rules): a sticky note ([Edit.NOTE]) or a
 * highlight, underline or strike-through with a comment; its place in the page's /Annots, its
 * rectangle (page points), its colour (RGB 0..1), its words, who and when (ISO 8601), the words a
 * text mark covers, and its replies with words.
 */
@Immutable
class PageNote(
    val page: Int, val index: Int, val kind: Int, val rect: FloatArray, val color: FloatArray?, val words: String,
    val author: String?, val modified: String?, val quote: String?, val replies: List<Reply>,
) {
    @Immutable
    class Reply(val author: String?, val modified: String?, val words: String)

    /** Where it was put and dragged to move; else a markup's comment, beside its text. */
    val sticky get() = kind == Edit.NOTE
}

/** Where a note's marker goes (pixels from the page's top left at the zoom asked for), its side, and whether it's a markup's comment. */
@Immutable
class NoteMarker(val index: Int, val x: Float, val y: Float, val side: Float, val comment: Boolean)

/**
 * A page's media as the core lists it: a Sound clip, a Movie, a Screen rendition, a RichMedia asset
 * or a 3D model. [index] is its place in the page's /Annots ([Document.openMediaStream] takes it),
 * [rect] is page points from the top-left, [size] a length hint (0: unknown; the stream says it),
 * and [title], [mime], [ext] and [uri] what the file declares (empty when none).
 */
@Immutable
class PageMedia(
    val index: Int, val kind: Int, val flags: Int, val tempPolicy: Int, val size: Long,
    val rect: FloatArray, val title: String, val mime: String, val ext: String, val uri: String,
) {
    /** Its bytes are in the file: they can be streamed or written out. */
    val embedded get() = flags and Native.MEDIA_EMBEDDED != 0
    /** A path or URL the document names: reported, never opened, nothing to stream. */
    val external get() = flags and Native.MEDIA_EXTERNAL != 0
    val hasPoster get() = flags and Native.MEDIA_HAS_POSTER != 0
    val hidden get() = flags and Native.MEDIA_HIDDEN != 0
    /** A video container, not audio. */
    val hasVideo get() = flags and Native.MEDIA_HAS_VIDEO != 0
    /** The core can stream it ([Document.openMediaStream]). */
    val playable get() = flags and Native.MEDIA_PLAYABLE != 0
}

/**
 * A page's 3D annotation (`/Subtype /3D`) as the core lists it: its place in the page's
 * /Annots ([annotIndex], what [Document.openScene3D] takes), the payload's [format]
 * ([Native.MODEL_3D_U3D] or [Native.MODEL_3D_PRC]; [Native.MODEL_3D_UNKNOWN] for one this
 * build can't decode), the `/3DA` [activation] hints, whether the author intended interaction
 * ([interactive]) and whether a poster exists ([hasPoster]), its `/VA` view count ([viewCount],
 * 0 for the default view alone) and its rectangle in page points from the top-left ([rect], never
 * modify it).
 *
 * Only dictionaries are read to build one: no stream is decoded, so listing a page's models is
 * cheap and a page without 3D gives an empty list with nothing allocated.
 */
@Immutable
class Model3DInfo(
    val annotIndex: Int,
    val format: Int,
    val activation: Int,
    val interactive: Boolean,
    val hasPoster: Boolean,
    val viewCount: Int,
    val rect: RectF,
) {
    /** `/3DA /AIS /L`: live as soon as it's activated. */
    val autoStart get() = activation and Native.MODEL_3D_ACTIVATE_AUTO_START != 0
    /** `/3DA /TB`: the activation asked for a toolbar. */
    val toolbar get() = activation and Native.MODEL_3D_ACTIVATE_TOOLBAR != 0
    /** `/3DA /NP`: the activation asked for the model tree. */
    val navigationPanel get() = activation and Native.MODEL_3D_ACTIVATE_NAVIGATION_PANEL != 0
    /** `/3DA /A /PV`: activate when its page becomes visible. */
    val activatesWithPage get() = activation and Native.MODEL_3D_ACTIVATE_PAGE_VISIBLE != 0
}

/**
 * A clip's bytes as a random-access stream over the core's own backing (a window into the PDF for
 * an unfiltered clip, a bounded decode in RAM, or a private spill file): [size] bytes, the [mime]
 * and [ext] sniffed from them, and [zeroCopy] when they are the file's own. Close it when the
 * player is done; reads are serialised, so a player may read from its own thread.
 */
class MediaStream internal constructor(
    private var handle: Long,
    val size: Long,
    val mime: String,
    val ext: String,
    val zeroCopy: Boolean,
) : Closeable {
    private val lock = Any()

    /** Copies up to [len] bytes from [offset] into [buf] at [bufOffset]: the bytes read (0 at or past the end), or -1. */
    fun readAt(offset: Long, buf: ByteArray, bufOffset: Int = 0, len: Int = buf.size - bufOffset): Int = synchronized(lock) {
        if (handle == 0L) -1 else Native.mediaStreamReadAt(handle, offset, buf, bufOffset, len)
    }

    override fun close() = synchronized(lock) {
        if (handle != 0L) Native.mediaStreamFree(handle)
        handle = 0L
    }
}
