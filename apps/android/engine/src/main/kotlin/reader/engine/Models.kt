package reader.engine

import android.graphics.RectF
import androidx.compose.runtime.Immutable
import java.io.Closeable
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

/**
 * A link's area on its page (points from the top-left), and what it targets: a page in the
 * document, a URI, or a 3D view ([kind] [GOTO_3D], naming the annotation at [annot] of [page] and
 * the view to apply: [viewKind] MODEL_3D_VIEW_* with [viewIndex] or [view] its name).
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
    }
}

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
