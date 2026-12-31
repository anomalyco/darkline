package reader.ffi

import android.graphics.Bitmap
import java.nio.ByteBuffer
import reader.engine.BuildConfig

/**
 * The Rust core's C interface (crates/ffi), whose JNI shim registers these natives on this class
 * when the library loads; the declarations are the shim's (crates/ffi/src/jni.rs). Handles are
 * longs (0 when a call failed: [lastStatus] and [lastError] say why); results come back as direct
 * buffers over the core's memory, valid until freed, read in native byte order with the header's
 * record layouts (crates/ffi/include/reader.h). Every call does real work: none runs on the main
 * thread.
 */
object Native {
    /** The C interface version this app reads (READER_ABI_VERSION). */
    const val ABI = 56
    /** Per-tab audio indicator states (READER_TAB_AUDIO_*). */
    const val TAB_AUDIO_NONE = 0
    const val TAB_AUDIO_PLAYING = 1
    const val TAB_AUDIO_MUTED = 2
    /** [export]'s formats (READER_EXPORT_*). */
    const val EXPORT_MARKDOWN = 0
    const val EXPORT_TEXT = 1
    const val EXPORT_DOCX = 2
    const val EXPORT_XLSX = 3
    const val EXPORT_PDF = 4
    /** Document formats (READER_FORMAT_*) and the built-in format mask bits (READER_FORMAT_BIT_*). */
    const val FORMAT_PDF = 0
    const val FORMAT_EPUB = 1
    const val FORMAT_DJVU = 2
    const val FORMAT_OFD = 3
    const val FORMAT_OTHER = 255
    const val FORMAT_BIT_EPUB = 1 shl 0
    const val FORMAT_BIT_DJVU = 1 shl 1
    const val FORMAT_BIT_OFD = 1 shl 2
    /** Document capabilities (READER_CAP_*). */
    const val CAP_FIXED_PAGE = 1L shl 0
    const val CAP_REFLOWABLE = 1L shl 1
    const val CAP_EDITABLE = 1L shl 2
    const val CAP_FORMS = 1L shl 6
    const val CAP_SCRIPTS = 1L shl 14
    const val CAP_CONVERT_TO_PDF = 1L shl 17
    /** [lastStatus]'s format-related codes (READER_STATUS_*). */
    const val DRM_PROTECTED = 16
    const val INVALID_DOCUMENT = 17
    const val FORMAT_DISABLED = 18
    /** [repairs]' kinds (READER_REPAIR_*). */
    const val REPAIR_XREF_REBUILT = 0
    const val REPAIR_STREAM_LENGTH = 1
    const val REPAIR_PAGE_TREE = 2
    const val REPAIR_OBJECT_STREAM = 3
    const val REPAIR_TRUNCATED = 4
    /** [figureImage]'s formats (READER_IMAGE_*): the file as stored, or a PNG of decoded pixels. */
    const val IMAGE_JPEG = 1
    const val IMAGE_JP2 = 2
    const val IMAGE_PNG = 3
    /** [pageMedia]'s kinds (READER_MEDIA_*): the annotation the bytes come from. */
    const val MEDIA_SOUND = 1
    const val MEDIA_MOVIE = 2
    const val MEDIA_SCREEN = 3
    const val MEDIA_RICH = 4
    const val MEDIA_3D = 5
    /** [pageMedia]'s flags (READER_MEDIA_*). */
    const val MEDIA_EMBEDDED = 1
    const val MEDIA_EXTERNAL = 2
    const val MEDIA_HAS_POSTER = 4
    const val MEDIA_HIDDEN = 8
    const val MEDIA_HAS_VIDEO = 16
    const val MEDIA_PLAYABLE = 32
    const val MEDIA_NO_ZOOM = 64
    const val MEDIA_NO_ROTATE = 128
    /** [mediaStreamOpen]'s flags (READER_MEDIA_STREAM_*). */
    const val MEDIA_STREAM_ZERO_COPY = 1
    const val MEDIA_STREAM_SPILLED = 2
    /** sizeof(ReaderMedia): the record [mediaItems] gives, checked once (Document.preload). */
    const val MEDIA_RECORD = 72
    /** [editReplace]'s refusals' kinds (READER_REFUSED_*). */
    const val REFUSED_OTHER = 0
    const val REFUSED_LAYOUT = 1
    const val REFUSED_LINES = 2
    const val REFUSED_STYLES = 3
    const val REFUSED_TEXT = 4

    init {
        System.loadLibrary(BuildConfig.NATIVE_LIB)
    }

    external fun abiVersion(): Int
    external fun lastStatus(): Int
    external fun lastError(): String
    /**
     * Passwords are UTF-8 bytes the shim copies only into memory it wipes; wipe the array after the
     * call. 0 with [lastStatus] PASSWORD_NEEDED (10) or PASSWORD_WRONG (11): ask, and open again.
     */
    external fun openPath(path: String, password: ByteArray?): Long
    /** Dups [fd]: the caller closes its own right after. Large files are mapped, not copied. */
    external fun openFd(fd: Int, password: ByteArray?): Long
    external fun close(doc: Long)
    external fun pageCount(doc: Long): Int
    /**
     * What reading the file needed repairing, as pairs [kind, count, ...] (REPAIR_*); empty for a
     * sound file. Any: show the desktop's "This file was damaged" notice. Cheap.
     */
    external fun repairs(doc: Long): IntArray?
    /**
     * Every page's width and height pairs into [sizes]: the status, | 0x10000 when exact. Quick unless
     * [flags] has READER_PAGE_SIZES_EXACT (1): a long document gives the first page's size to all but
     * [exactPages]; ask again with the flag from a worker.
     */
    external fun pageSizes(doc: Long, flags: Int, exactPages: IntArray?, sizes: FloatArray): Int
    /** How the file asks to be laid out: READER_HINT_TWO_PAGES 1, COVER_ALONE 2, RIGHT_TO_LEFT 4, FULL_SCREEN 8. */
    external fun pageHints(doc: Long): Int
    external fun cancelNew(): Long
    external fun cancel(cancel: Long)
    external fun cancelFree(cancel: Long)
    /**
     * The status, | 0x10000 when the render was cut short at its budget, | 0x20000 when every pixel is
     * the first one's (show that colour). [flags]: READER_RENDER_RGBX (2) for opaque pixels, white past
     * the page's edge (a Bitmap with setHasAlpha(false)).
     */
    external fun render(doc: Long, page: Int, scale: Float, x: Int, y: Int, width: Int, height: Int, pixels: ByteBuffer, stride: Int, cancel: Long, flags: Int): Int
    /** As [render], straight into an ARGB_8888 [bitmap]'s pixels at its top-left (locked for the call): no copy. */
    external fun renderBitmap(doc: Long, page: Int, scale: Float, x: Int, y: Int, width: Int, height: Int, bitmap: Bitmap, cancel: Long, flags: Int): Int
    /** As [renderBitmap], themed by READER_PAGE_THEME_* bits ([theme]): READER_RENDER_DARK_PAGES in [flags] is ignored. */
    external fun renderBitmapThemed(doc: Long, page: Int, scale: Float, x: Int, y: Int, width: Int, height: Int, bitmap: Bitmap, cancel: Long, flags: Int, theme: Long): Int
    /** As [render], with the annotation at place [hidden] of the page's /Annots left out. */
    external fun renderHiding(doc: Long, page: Int, scale: Float, x: Int, y: Int, width: Int, height: Int, pixels: ByteBuffer, stride: Int, cancel: Long, flags: Int, hidden: Int): Int
    /** As [renderHiding], themed by READER_PAGE_THEME_* bits ([theme]): READER_RENDER_DARK_PAGES in [flags] is ignored. */
    external fun renderHidingThemed(doc: Long, page: Int, scale: Float, x: Int, y: Int, width: Int, height: Int, pixels: ByteBuffer, stride: Int, cancel: Long, flags: Int, theme: Long, hidden: Int): Int
    /** The paper colour of [theme] (READER_PAGE_THEME_* bits), as 0x00RRGGBB. */
    external fun pageThemePaper(theme: Long): Int
    /** The ink colour of [theme], as 0x00RRGGBB. */
    external fun pageThemeInk(theme: Long): Int
    /** Whether [theme] draws light ink on dark paper. */
    external fun pageThemeIsDark(theme: Long): Boolean
    /** WCAG 2.1 contrast ratio of two 0x00RRGGBB colours. */
    external fun pageThemeContrast(paperRgb: Int, inkRgb: Int): Float
    /** [inkRgb] adjusted toward >= 7:1 contrast with [paperRgb], keeping its hue when possible; 0x00RRGGBB. */
    external fun pageThemeImproveInk(paperRgb: Int, inkRgb: Int): Int
    external fun thumbnail(doc: Long, page: Int, maxWidth: Int, maxHeight: Int, pixels: ByteBuffer, stride: Int, cancel: Long, size: IntArray): Int
    external fun textOpen(doc: Long, page: Int): Long
    external fun textChars(text: Long): ByteBuffer
    external fun textWords(text: Long): ByteBuffer
    external fun textUtf8(text: Long): ByteBuffer
    external fun textRange(text: Long, start: Int, end: Int): String
    external fun textFree(text: Long)
    external fun search(doc: Long, query: String, flags: Int, firstPage: Int, pageCount: Int, maxHits: Int, cancel: Long): Long
    external fun searchHits(search: Long): ByteBuffer
    external fun searchRects(search: Long): ByteBuffer
    external fun searchFree(search: Long)
    external fun outlineOpen(doc: Long): Long
    external fun outlineItems(outline: Long): ByteBuffer
    external fun outlineStrings(outline: Long): ByteBuffer
    external fun outlineFree(outline: Long)
    external fun linksOpen(doc: Long, page: Int): Long
    /** A form widget's non-script actions, carried as [linksItems] records (a push button's submit or launch). */
    external fun widgetActionsOpen(doc: Long, page: Int, widget: Int): Long
    external fun linksItems(links: Long): ByteBuffer
    external fun linksStrings(links: Long): ByteBuffer
    external fun linksFree(links: Long)

    // Page transitions and presentation (crates/ffi/src/presentation.rs): a page's /Trans and
    // /Dur, a remote destination resolved against the target document, and a plan sampled per
    // frame. pagePresentation is a copy (PAGE_PRESENTATION bytes), transitionPlanSample a
    // TRANSITION_FRAME copy; a plan is a handle, freed with transitionPlanFree.
    /** [pageHints]' full-screen bit (READER_HINT_FULL_SCREEN). */
    const val HINT_FULL_SCREEN = 8
    /** [linksItems]' kinds for a viewer command and a place in another file. */
    const val LINK_NAMED = 4
    const val LINK_GOTOR = 5
    /** A submit action (its JSON in the link's URI field) and a launch action (its target there). */
    const val LINK_SUBMIT_FORM = 6
    const val LINK_LAUNCH = 7
    /** A named action's command ([Link.named]'s code). */
    const val NAMED_CUSTOM = 0
    const val NAMED_NEXT_PAGE = 1
    const val NAMED_PREV_PAGE = 2
    const val NAMED_FIRST_PAGE = 3
    const val NAMED_LAST_PAGE = 4
    const val NAMED_PRINT = 5
    const val NAMED_GO_BACK = 6
    const val NAMED_GO_FORWARD = 7
    /** A GoToR link's flags ([Link.remote]). */
    const val GOTOR_FLAG_BLOCKED = 1
    const val GOTOR_FLAG_NEW_WINDOW = 2
    const val GOTOR_FLAG_SAME_WINDOW = 4
    const val GOTOR_FLAG_HAS_DEST_NAME = 8
    /** A transition's styles (READER_TRANS_*). */
    const val TRANS_REPLACE = 0
    const val TRANS_SPLIT = 1
    const val TRANS_BLINDS = 2
    const val TRANS_BOX = 3
    const val TRANS_WIPE = 4
    const val TRANS_DISSOLVE = 5
    const val TRANS_GLITTER = 6
    const val TRANS_FLY = 7
    const val TRANS_PUSH = 8
    const val TRANS_COVER = 9
    const val TRANS_UNCOVER = 10
    const val TRANS_FADE = 11
    /** A transition's /Dm and /M (READER_TRANS_DIM_* and READER_TRANS_MOTION_*). */
    const val TRANS_DIM_H = 0
    const val TRANS_DIM_V = 1
    const val TRANS_MOTION_IN = 0
    const val TRANS_MOTION_OUT = 1
    /** A layer's reveal mask (READER_TRANS_MASK_*). */
    const val TRANS_MASK_NONE = 0
    const val TRANS_MASK_DISSOLVE = 1
    const val TRANS_MASK_GLITTER = 2
    const val TRANS_MASK_DIAGONAL_WIPE = 3
    /** A layer's page (READER_LAYER_*). */
    const val LAYER_OLD = 0
    const val LAYER_NEW = 1
    /** sizeof(ReaderPagePresentation), ReaderTransitionLayer, ReaderTransitionFrame. */
    const val PAGE_PRESENTATION = 40
    const val TRANSITION_LAYER = 304
    const val TRANSITION_FRAME = 616
    /** Page [page]'s /Trans and /Dur (PAGE_PRESENTATION bytes), or null ([lastStatus]). */
    external fun pagePresentation(doc: Long, page: Int): ByteArray?
    /** A GoToR destination against the document: the status, then [outPage] and [outTop] (NaN: the page's top). */
    external fun resolveRemoteDest(doc: Long, page: Int, top: Float, destName: String?, outPage: IntArray, outTop: FloatArray): Int
    /** A plan from a page's presentation bytes (PAGE_PRESENTATION); free it with [transitionPlanFree]. */
    external fun transitionPlanNew(spec: ByteArray, reducedMotion: Boolean, fromPage: Int, toPage: Int, stageW: Float, stageH: Float, oldRect: FloatArray, newRect: FloatArray): Long
    external fun transitionPlanDurationMs(plan: Long): Long
    external fun transitionPlanHasMask(plan: Long): Boolean
    /** The frame at progress [t] (TRANSITION_FRAME bytes), or null ([lastStatus]). */
    external fun transitionPlanSample(plan: Long, t: Float): ByteArray?
    /** Paint the cells a mask reveals in (prevT, nextT] from [newPixels] into [dst]: both direct RGBA8. */
    external fun transitionPlanApplyMaskDelta(plan: Long, dst: ByteBuffer, newPixels: ByteBuffer, width: Int, height: Int, prevT: Float, nextT: Float): Int
    external fun transitionPlanFree(plan: Long)
    // Layers (crates/ffi/src/layers.rs): the panel's rows and the state they were read with.
    /** [layersItems]' flags (READER_LAYER_FLAG_*). */
    const val LAYER_FLAG_LABEL = 1
    const val LAYER_FLAG_VISIBLE = 2
    const val LAYER_FLAG_DEFAULT_VISIBLE = 4
    const val LAYER_FLAG_LOCKED = 8
    const val LAYER_FLAG_HAS_CHILDREN = 16
    const val LAYER_FLAG_RADIO_GROUP = 32
    /** [layerSetVisible]'s results (READER_LAYER_TOGGLE_*). */
    const val LAYER_TOGGLE_UNCHANGED = 0
    const val LAYER_TOGGLE_CHANGED = 1
    const val LAYER_TOGGLE_LOCKED = 2
    const val LAYER_TOGGLE_NOT_FOUND = 3
    /** sizeof(ReaderLayerRow): 32 bytes. */
    const val LAYER_ROW = 32
    /** The document's format (FORMAT_*). Cheap. */
    external fun documentFormat(doc: Long): Int
    /** The document's capability bits (CAP_*). Cheap. */
    external fun documentCapabilities(doc: Long): Long
    /** Whether the document accepts an edit session. Cheap. */
    external fun documentIsEditable(doc: Long): Boolean
    /** The document's format name for messages (e.g. "EPUB", "PDF"). Cheap. */
    external fun documentFormatName(doc: Long): String
    /** Which built-in formats may open (FORMAT_BIT_*); set before opening. */
    external fun setEnabledFormats(mask: Int)
    external fun enabledFormats(): Int
    external fun registeredFormats(): Int
    /**
     * The built-in formats as reader_core JSON: enabled extensions, MIME types and UTIs, and each
     * registered format's id, code, settings id, name, mask bit, enabled state and type lists.
     */
    external fun formatsJson(): String
    /** Whether not every page of a reflowable document has been laid out yet. */
    external fun documentPaginationIsProvisional(doc: Long): Boolean
    /** The document's current reflow options as JSON (null when it isn't reflowable). */
    external fun documentReflowOptionsJson(doc: Long): String?
    /** Re-lays out a reflowable document with options JSON: a fresh document handle (0 on error). */
    external fun documentReflow(doc: Long, optionsJson: String, cancel: Long): Long
    /** Lays out every page of a provisional reflowable document: a fresh handle, or 0 when already exact or on error. */
    external fun documentSettlePagination(doc: Long, cancel: Long): Long
    /** The place at [page], [top] as JSON (reader_core::DocLocation), or null on error. */
    external fun documentAnchorAtJson(doc: Long, page: Int, hasTop: Boolean, top: Float): String?
    /** The page at [locationJson] (0-based, or -1 when not found); [outTop] gets its top or NaN. */
    external fun documentLocateJson(doc: Long, locationJson: String, outTop: FloatArray): Int
    /** A link's note preview as JSON, or null when it has none. */
    external fun documentNotePreviewJson(doc: Long, page: Int, linkIndex: Int): String?
    /** Whether the document declares layers the panel can show. Cheap: nothing is built. */
    external fun documentHasLayers(doc: Long): Boolean
    /** Bumped on every change to the layer state: tiles of another generation are stale. */
    external fun documentLayerGeneration(doc: Long): Long
    /**
     * A list for [layersItems], [layersStrings] and [layersFree] (0: [lastStatus]); [state] gets
     * [row count, has layers, is default, generation].
     */
    external fun layersOpen(doc: Long, state: LongArray): Long
    /** ReaderLayerRow records, LAYER_ROW bytes each: a copy the app owns; null on failure. */
    external fun layersItems(list: Long): ByteArray?
    /** The UTF-8 bytes the rows' name offsets are into: a copy the app owns. */
    external fun layersStrings(list: Long): ByteArray?
    external fun layersFree(list: Long)
    /** LAYER_TOGGLE_*: a /Locked group doesn't move from the panel. */
    external fun layerSetVisible(doc: Long, layerId: Long, visible: Boolean): Int
    /** Back to the document's default configuration: whether it moved. */
    external fun layersReset(doc: Long): Boolean
    /**
     * Run a SetOCGState action as JSON ({"ops":[{"op":"on","ids":[...]}]} or the script shape
     * {"changes":[{"on":["Layer A"]}]}), both with preserve_rb: whether any layer's visibility
     * changed. A /Locked group moves: the action is the document's own instruction.
     */
    external fun layersApplyOcgState(doc: Long, actionJson: String): Boolean
    external fun setMemoryBudget(bytes: Long)
    /** READER_TRIM_MODERATE 1, READER_TRIM_ALL 2. */
    external fun trim(level: Int)
    external fun selectionNew(doc: Long): Long
    external fun selectionFree(selection: Long)
    /** [granularity]: READER_SELECT_CHAR 0, WORD 1, LINE 2; [x], [y] in page space. */
    external fun selectionStart(selection: Long, page: Int, x: Float, y: Float, granularity: Int): Int
    external fun selectionExtend(selection: Long, page: Int, x: Float, y: Float): Int
    /** [end]: READER_SELECTION_START 0, END 1 (a handle dragged). */
    external fun selectionMove(selection: Long, end: Int, page: Int, x: Float, y: Float): Int
    external fun selectionAll(selection: Long): Int
    external fun selectionClear(selection: Long)
    /** 1 when it covers text; [range] (six long): startPage, startIndex, endPage, endIndex, startRtl, endRtl. */
    external fun selectionRange(selection: Long, range: IntArray): Int
    /** A search handle (searchHits, searchRects, searchFree): one hit per page in view. */
    external fun selectionRects(selection: Long, firstPage: Int, pageCount: Int): Long
    external fun selectionText(selection: Long): String?

    /**
     * Pages [firstPage] (0-based) to [firstPage] + [pageCount] flowed for reading, as reader.flow/1
     * JSON, whose `page` fields are 1-based; null on failure (lastStatus). Off the main thread.
     */
    external fun flow(doc: Long, firstPage: Int, pageCount: Int, cancel: Long): String?
    /**
     * reader_flow_copy: the text from [from] to [to] as copying gives it (paragraphs a blank line
     * apart, list markers, footnote marks, tables as tab-separated rows) and the same as HTML
     * (headings, lists, tables with their merged cells), as [text, html]; null on failure
     * (lastStatus). Each place is [firstPage, pageCount, block, piece, offset]: the window as
     * [flow] was called for it, the block's index in that flow, the piece (a list item, a table
     * cell in reading order), UTF-16 units into its text; pageCount 0 is the document's start or
     * end, -1 the end of a block, piece or text. Off the main thread.
     */
    external fun flowCopy(doc: Long, from: IntArray, to: IntArray, cancel: Long): Array<String>?
    /** reader_justify: a figure run's rows of tiles for these shapes (width over height), [first, end, fills (0 or 1)] per row. */
    external fun justify(aspects: FloatArray, width: Float, height: Float, gap: Float): IntArray?
    /**
     * Every figure of the document in reading order, as reader.figures/1 JSON: each one's 1-based
     * `page` and `rect` are its flow `region`'s, to find a tile's index by. Null on failure
     * (lastStatus). Off the main thread.
     */
    external fun figures(doc: Long, cancel: Long): String?
    /**
     * The image file a figure is, when it's exactly one, its kind in [format][0] (IMAGE_JPEG,
     * IMAGE_JP2, IMAGE_PNG): [page] 0-based, the rect its flow region's. Null with lastStatus OK
     * when it isn't one image, or is one stored decoded past 16 megapixels (render the region
     * instead), else on failure. Off the main thread.
     */
    external fun figureImage(doc: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float, cancel: Long, format: IntArray): ByteArray?
    /**
     * The whole document as [format] (EXPORT_MARKDOWN, EXPORT_TEXT, EXPORT_DOCX, EXPORT_XLSX) into
     * [fd], open for writing on a new file to share; the caller closes its own. A status. Off the
     * main thread. report (9 longs): pages, tables (0: no tables found), headings, paragraphs,
     * lists, figures, footnotes, images, chars.
     */
    external fun export(doc: Long, format: Int, fd: Int, cancel: Long, report: LongArray?): Int
    /**
     * Whether [page] has media, as a bit per kind (1 shl MEDIA_SOUND ... 1 shl MEDIA_3D; 0: none):
     * the scroll path's question, reusing the page's media list (read once and kept) and allocating no records.
     */
    /** Whether the document contains any playable audio or video (computed once at open; O(1)). */
    /** A tablet window's tabs from the JSON [tabsSaved] gave (null: none); free it with [tabsFree]. */
    external fun tabsNew(saved: String?): Long
    /** One event (JSON) stepped: {"effects": [...], "view": {...} | null}, or null with [lastStatus]. */
    external fun tabsStep(tabs: Long, event: String): String?
    /** The JSON to persist, after a "persist" effect. */
    external fun tabsSaved(tabs: Long): String?
    /** The window's id in a step's "others" (one clip heard in the app across windows). */
    external fun tabsWindow(tabs: Long): Long
    external fun tabsFree(tabs: Long)
    /** Shared tab audio indicator state (TAB_AUDIO_*) from playing and muted flags. */
    external fun tabAudioState(playing: Boolean, muted: Boolean): Int
    external fun documentHasMedia(doc: Long): Boolean
    external fun pageMediaFlags(doc: Long, page: Int): Int
    /** Page [page]'s media (dictionaries only, nothing decoded): a list for [mediaItems], [mediaStrings] and [mediaListFree]; 0: [lastStatus]. */
    external fun pageMedia(doc: Long, page: Int): Long
    /** ReaderMedia records, MEDIA_RECORD bytes each, valid until [mediaListFree]. */
    external fun mediaItems(list: Long): ByteBuffer
    /** The UTF-8 bytes the records' offsets are into, valid until [mediaListFree]. */
    external fun mediaStrings(list: Long): ByteBuffer
    external fun mediaListFree(list: Long)
    /**
     * Opens media [index] of [page] as a random-access stream over the core's bytes (a window into
     * the file for an unfiltered clip, a bounded decode or a private spill file otherwise), filling
     * [out] with [byte length, MEDIA_STREAM_* flags]; 0: [lastStatus]. Off the main thread.
     */
    external fun mediaStreamOpen(doc: Long, page: Int, index: Int, cancel: Long, out: LongArray): Long
    /** The opened stream's MIME type, sniffed from its bytes. */
    external fun mediaStreamMime(stream: Long): ByteBuffer
    /** The opened stream's extension (no dot), sniffed from its bytes. */
    external fun mediaStreamExt(stream: Long): ByteBuffer
    /** Copies up to [len] bytes from [offset] into [buf] at [bufOffset]: the bytes read, or -1 ([lastStatus]). */
    external fun mediaStreamReadAt(stream: Long, offset: Long, buf: ByteArray, bufOffset: Int, len: Int): Int
    external fun mediaStreamFree(stream: Long)
    /** Writes media [index] of [page] into [fd], the caller's own descriptor (duplicated here): [out] gets [bytes written]. */
    external fun mediaWriteFd(doc: Long, page: Int, index: Int, fd: Int, cancel: Long, out: LongArray): Int
    /** sizeof(ReaderMedia): 72, the one layout assumption the app makes. */
    external fun mediaRecordSize(): Int

    // 3D models (crates/ffi/src/model3d.rs): a page's /Subtype /3D annotations and a decoded
    // scene. Geometry buffers are direct ByteBuffers over the scene's arena (read-only by
    // contract, no FFI copy) and stay valid until model3DFree; records are the header's layout.
    /** [pageModels3D]'s formats (READER_3D_UNKNOWN, READER_3D_U3D, READER_3D_PRC). */
    const val MODEL_3D_UNKNOWN = 0
    const val MODEL_3D_U3D = 1
    const val MODEL_3D_PRC = 2
    /** [pageModels3D]'s activation bits (READER_3D_ACTIVATE_*). */
    const val MODEL_3D_ACTIVATE_AUTO_START = 1
    const val MODEL_3D_ACTIVATE_TOOLBAR = 2
    const val MODEL_3D_ACTIVATE_NAVIGATION_PANEL = 4
    const val MODEL_3D_ACTIVATE_PAGE_VISIBLE = 8
    /** [pageModels3D]'s flags (READER_3D_FLAG_*). */
    const val MODEL_3D_INTERACTIVE = 1
    const val MODEL_3D_HAS_POSTER = 2
    /** Node flags (READER_3D_NODE_*). */
    const val MODEL_3D_NODE_DRAWABLE = 1
    const val MODEL_3D_NODE_ANIMATED = 2
    /** Material flags (READER_3D_MATERIAL_*): its shader has lighting off. */
    const val MODEL_3D_MATERIAL_UNLIT = 1
    /** View flags (READER_3D_VIEW_FLAG_*). */
    const val MODEL_3D_VIEW_FLAG_DEFAULT = 1
    const val MODEL_3D_VIEW_FLAG_HAS_CAMERA = 2
    const val MODEL_3D_VIEW_FLAG_ORTHOGRAPHIC = 4
    const val MODEL_3D_VIEW_FLAG_NODE_OVERRIDES = 8
    /** Texture flags (READER_3D_TEXTURE_*). */
    const val MODEL_3D_TEXTURE_SRGB = 1
    const val MODEL_3D_TEXTURE_HAS_ALPHA = 2
    const val MODEL_3D_TEXTURE_UNDECODABLE = 4
    /** Camera flags (READER_3D_CAMERA_*). */
    const val MODEL_3D_CAMERA_ORTHOGRAPHIC = 1
    const val MODEL_3D_CAMERA_MIRROR_X = 2
    /** The view names no `/BG`: the background is white, so draw the app's own ground. */
    const val MODEL_3D_CAMERA_NO_BACKGROUND = 4
    /** Draw batch flags (READER_3D_DRAW_*). */
    const val MODEL_3D_DRAW_TRIANGLES = 1
    const val MODEL_3D_DRAW_LINES = 2
    const val MODEL_3D_DRAW_POINTS = 4
    const val MODEL_3D_DRAW_EDGES = 8
    const val MODEL_3D_DRAW_CREASES = 16
    /** [model3DSetView]'s kinds (READER_3D_VIEW_*). */
    const val MODEL_3D_VIEW_DEFAULT = 0
    const val MODEL_3D_VIEW_FIRST = 1
    const val MODEL_3D_VIEW_LAST = 2
    const val MODEL_3D_VIEW_NEXT = 3
    const val MODEL_3D_VIEW_PREV = 4
    const val MODEL_3D_VIEW_INDEX = 5
    const val MODEL_3D_VIEW_NAME = 6
    /** [model3DRenderMode]'s modes (READER_3D_MODE_*). */
    const val MODEL_3D_MODE_SOLID = 0
    const val MODEL_3D_MODE_SOLID_WIREFRAME = 1
    const val MODEL_3D_MODE_TRANSPARENT = 2
    const val MODEL_3D_MODE_TRANSPARENT_WIREFRAME = 3
    const val MODEL_3D_MODE_BOUNDING_BOX = 4
    const val MODEL_3D_MODE_TRANSPARENT_BOUNDING_BOX = 5
    const val MODEL_3D_MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE = 6
    const val MODEL_3D_MODE_WIREFRAME = 7
    const val MODEL_3D_MODE_SHADED_WIREFRAME = 8
    const val MODEL_3D_MODE_HIDDEN_WIREFRAME = 9
    const val MODEL_3D_MODE_VERTICES = 10
    const val MODEL_3D_MODE_SHADED_VERTICES = 11
    const val MODEL_3D_MODE_ILLUSTRATION = 12
    const val MODEL_3D_MODE_SOLID_OUTLINE = 13
    const val MODEL_3D_MODE_SHADED_ILLUSTRATION = 14
    /** [model3DLighting]'s schemes (READER_3D_LIGHT_*). */
    const val MODEL_3D_LIGHT_ARTWORK = 0
    const val MODEL_3D_LIGHT_NONE = 1
    const val MODEL_3D_LIGHT_WHITE = 2
    const val MODEL_3D_LIGHT_DAY = 3
    const val MODEL_3D_LIGHT_NIGHT = 4
    const val MODEL_3D_LIGHT_HARD = 5
    const val MODEL_3D_LIGHT_PRIMARY = 6
    const val MODEL_3D_LIGHT_BLUE = 7
    const val MODEL_3D_LIGHT_RED = 8
    const val MODEL_3D_LIGHT_CUBE = 9
    const val MODEL_3D_LIGHT_CAD = 10
    const val MODEL_3D_LIGHT_HEADLAMP = 11
    /** [model3DCrossSection]'s axes (READER_3D_AXIS_*); -1 turns it off. */
    const val MODEL_3D_AXIS_X = 0
    const val MODEL_3D_AXIS_Y = 1
    const val MODEL_3D_AXIS_Z = 2
    /** Record sizes: sizeof(ReaderPageModel3D), Reader3DVertex, ... . */
    const val MODEL_3D_RECORD = 40
    const val MODEL_3D_VERTEX = 36
    const val MODEL_3D_DRAW = 24
    const val MODEL_3D_MATERIAL = 76
    const val MODEL_3D_NODE = 124
    const val MODEL_3D_VIEW = 16
    const val MODEL_3D_TEXTURE = 24
    const val MODEL_3D_CAMERA = 384
    /** Page [page]'s 3D annotations (MODEL_3D_RECORD records): a copy the app owns; null on failure. */
    external fun pageModels3D(doc: Long, page: Int): ByteArray?
    /** Decodes a 3D annotation into a scene (0: [lastStatus]); off the main thread. */
    external fun model3DOpen(doc: Long, page: Int, annot: Int, cancel: Long): Long
    external fun model3DFree(scene: Long)
    /** Scenes alive in the process: 0 when every one opened has been freed. */
    external fun model3DLiveScenes(): Int
    /** MODEL_3D_VERTEX records, over the arena (zero-copy); valid until [model3DFree]. */
    external fun model3DVertices(scene: Long): ByteBuffer
    external fun model3DIndices(scene: Long): ByteBuffer
    /** Deduplicated wireframe edges (built on the first call). */
    external fun model3DEdges(scene: Long): ByteBuffer
    /** Boundary and crease edges (built with [model3DEdges]). */
    external fun model3DCreases(scene: Long): ByteBuffer
    external fun model3DLines(scene: Long): ByteBuffer
    external fun model3DPoints(scene: Long): ByteBuffer
    /** MODEL_3D_DRAW records. */
    external fun model3DDraws(scene: Long): ByteBuffer
    /** MODEL_3D_MATERIAL records. */
    external fun model3DMaterials(scene: Long): ByteBuffer
    /** MODEL_3D_NODE records. */
    external fun model3DNodes(scene: Long): ByteBuffer
    /** MODEL_3D_VIEW records. */
    external fun model3DViews(scene: Long): ByteBuffer
    /** MODEL_3D_TEXTURE records. */
    external fun model3DTextures(scene: Long): ByteBuffer
    /** The UTF-8 bytes the records' name offsets are into. */
    external fun model3DStrings(scene: Long): ByteBuffer
    /**
     * Decodes texture [index]: [out] gets [width, height, needed bytes]. With [rgba] null it only
     * reports the size; with a direct buffer of at least the needed bytes it copies the pixels in.
     */
    external fun model3DTextureDecode(scene: Long, index: Int, out: IntArray, rgba: ByteBuffer?): Int
    external fun model3DResize(scene: Long, width: Int, height: Int): Int
    /** Yaw and pitch in degrees. */
    external fun model3DOrbit(scene: Long, dyaw: Float, dpitch: Float): Int
    external fun model3DPan(scene: Long, dx: Float, dy: Float): Int
    /** Greater than 1 moves closer. */
    external fun model3DZoom(scene: Long, factor: Float): Int
    external fun model3DReset(scene: Long): Int
    /** [kind] MODEL_3D_VIEW_*; [index] for INDEX, [name] (an /IN or /XN match) for NAME. */
    external fun model3DSetView(scene: Long, kind: Int, index: Int, name: String?): Int
    external fun model3DRenderMode(scene: Long, mode: Int): Int
    external fun model3DLighting(scene: Long, scheme: Int): Int
    external fun model3DNodeVisible(scene: Long, node: Int, visible: Boolean): Int
    /** [axis] MODEL_3D_AXIS_X/Y/Z, -1 off; [position] 0..1 along the scene's bounds. */
    external fun model3DCrossSection(scene: Long, axis: Int, position: Float): Int
    /** MODEL_3D_CAMERA bytes written into the caller's 384-byte direct buffer. */
    external fun model3DCamera(scene: Long, out: ByteBuffer): Int
    /** ceil(nodes / 32) u32 visibility words (bit i is node i), a copy the app owns. */
    external fun model3DNodeVisibility(scene: Long): ByteArray?
    /**
     * The software rasteriser: [flags] READER_RENDER_RGBX 2 / BGRX 4 (0: RGBA) into [pixels];
     * [stats] gets [width, height, covered, dropped, non-finite depth, hash].
     */
    external fun model3DRenderSoftware(scene: Long, width: Int, height: Int, flags: Int, pixels: ByteBuffer, stride: Int, cancel: Long, stats: LongArray): Int

    // Editing (crates/ffi/src/edit.rs): a session per document. A change returns its status; then
    // editState fills [revision, pageCount, pagesMoved, canUndo, canRedo, unsaved, journaled], and
    // editDirty / editPageMap say what to redraw. style: [r, g, b, opacity, width].
    external fun editBegin(doc: Long, password: ByteArray?, journalDir: String?, key: String?): Long
    external fun editEnd(edit: Long)
    external fun editRecoverable(edit: Long): Int
    // READER_FIT_*: 0 the file is the one the edits are on, 1 it changed since, 2 it's gone.
    external fun editFit(edit: Long): Int
    // The journal (and its base) under a new key: the document's new URI after a rename.
    external fun editRekey(edit: Long, key: String): Int
    // A session from a journal's base when the document's file is gone (fit 2); 0 on failure (lastStatus).
    external fun editBeginJournal(journalDir: String, key: String, password: ByteArray?): Long
    // reader_journals: [{key, edits, base, sealed, written}] as JSON; null on failure (lastStatus).
    external fun journals(journalDir: String): String?
    external fun editRecover(edit: Long): Int
    external fun editDiscard(edit: Long): Int
    external fun editState(edit: Long, state: LongArray): Int
    /** The document as edited now: a new handle to render (close it). */
    external fun editDocument(edit: Long): Long
    /** ReaderDirty records (page, whole, rect): a copy, in native byte order. */
    external fun editDirty(edit: Long): ByteArray?
    /** Per page: the page it was before the last change (-1: new); a copy. */
    external fun editPageMap(edit: Long): IntArray?
    /** The app's cache folder, for private copies of big documents opened from a descriptor (a save into it then never changes bytes a document maps). */
    external fun setTempDir(dir: String?): Int
    external fun editUndo(edit: Long): Int
    external fun editRedo(edit: Long): Int
    /** kind: READER_MARKUP_HIGHLIGHT 1, UNDERLINE 2, STRIKE 3. */
    external fun editMarkSelection(edit: Long, selection: Long, kind: Int, style: FloatArray): Int
    /** points: x, y, pressure (0..1) per point; strokeLengths: points per stroke. */
    external fun editAddInk(edit: Long, page: Int, points: FloatArray, strokeLengths: IntArray, style: FloatArray): Int
    external fun editAddNote(edit: Long, page: Int, x: Float, y: Float, text: String?, style: FloatArray): Int
    /** kind: READER_MARKUP_SQUARE 6 (a rectangle), ARROW 7 (tail x0, y0; head x1, y1). */
    external fun editAddShape(edit: Long, page: Int, kind: Int, x0: Float, y0: Float, x1: Float, y1: Float, style: FloatArray): Int
    /** style's width is the text's size. */
    external fun editAddTextBox(edit: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float, text: String, style: FloatArray): Int
    /** A text box's text, rectangle, size (style's width) and colour, one step to undo. */
    external fun editSetTextBox(edit: Long, page: Int, id: Long, x0: Float, y0: Float, x1: Float, y1: Float, text: String, style: FloatArray): Int
    /** The annotation's place in its page's /Annots (what [renderHiding] leaves out), -1 when none. */
    external fun editAnnotPlace(edit: Long, page: Int, id: Long): Int
    /** A text box's text as it's set (free with [textBoxFree]): its lines, carets, extent and glyphs. */
    external fun textBoxLayout(text: String, x0: Float, y0: Float, x1: Float, y1: Float, size: Float): Long
    /** ReaderTextBoxLine records: start, end (UTF-16 units), top, bottom, carets offset. */
    external fun textBoxLines(layout: Long): ByteArray?
    /** The carets the lines' offsets are into, 32-bit floats. */
    external fun textBoxCarets(layout: Long): ByteArray?
    /** Width and height into [extent]. */
    external fun textBoxExtent(layout: Long, extent: FloatArray)
    /** The glyphs in [color] (r, g, b) at [scale] into premultiplied RGBA [pixels] whose top-left is page point x, y. */
    external fun textBoxDraw(layout: Long, color: FloatArray, scale: Float, x: Float, y: Float, width: Int, height: Int, pixels: ByteBuffer, stride: Int): Int
    external fun textBoxFree(layout: Long)
    external fun editAnnots(edit: Long, page: Int): Long
    /** ReaderAnnot records. */
    external fun annotsItems(annots: Long): ByteBuffer
    external fun annotsStrings(annots: Long): ByteBuffer
    external fun annotsFree(annots: Long)
    /** The topmost annotation's id under the point, 0 when none. */
    external fun editHit(edit: Long, page: Int, x: Float, y: Float): Long
    external fun editMoveAnnot(edit: Long, page: Int, id: Long, x0: Float, y0: Float, x1: Float, y1: Float): Int
    external fun editRestyleAnnot(edit: Long, page: Int, id: Long, style: FloatArray, text: String?): Int
    /** The annotation the last change added into out: page, its place in /Annots, its id; false: none. */
    external fun editLastAdded(edit: Long, out: LongArray): Boolean
    /** The session's id for the annotation at place index of page page's /Annots (as documentAnnots lists it); -1: none. */
    external fun editAnnotId(edit: Long, page: Int, index: Int): Long
    /** Page page's annotations with no edit session: ReaderPageAnnot records (index, kind, rect, has_color, color, reply_to). */
    external fun documentAnnots(doc: Long, page: Int): ByteArray?
    /** A READER_ANNOT_ field (0 contents, 1 author, 2 modified, 3 state, 4 quote), or null. */
    external fun documentAnnotText(doc: Long, page: Int, index: Int, field: Int): String?
    /** Page page's note markers, where they never cover text: ReaderNoteMarker records (index, x, y, side, comment). */
    external fun documentNoteMarkers(doc: Long, page: Int, zoom: Float, room: Float, noteSide: Float, side: Float, badge: Float): ByteArray?
    external fun editDeleteAnnots(edit: Long, page: Int, ids: LongArray): Int
    /** fd -1: the path it was opened from; else a descriptor open read-write on the same file. report: [incremental, bytes, kept_text]. */
    external fun editSave(edit: Long, fd: Int, report: LongArray?): Int
    external fun editSaveAs(edit: Long, path: String?, fd: Int, key: String?, report: LongArray?): Int
    // Replace: the edits over the file that changed since (fit 1); report as editSave's.
    external fun editSaveOver(edit: Long, fd: Int, report: LongArray?): Int
    /** Reduce file size at a level (0 lossless, 1 balanced, 2 smallest) to path, or fd with path null; cancel 0 or from cancelNew. report: [before, after, smaller (0/1), images]. */
    external fun editReduce(edit: Long, level: Int, path: String?, fd: Int, cancel: Long, report: LongArray?): Int
    /** Reduce file size to fit maxBytes (> 0), to path or fd as [editReduce]. report: [before, after, target_bytes, smaller (0/1), images, met (0/1), dpi (0: lossless), quality (0: lossless)]. */
    external fun editReduceToTarget(edit: Long, maxBytes: Long, path: String?, fd: Int, cancel: Long, report: LongArray?): Int
    /** How many digital signatures the document has (0: not signed); a reduced copy has none. */
    external fun editSignatures(edit: Long): Int
    /** Verifies the saved document's signatures offline: a JSON array of signature reports, null on failure; eutlDir: local EU Trusted List folder (null: none). */
    external fun editVerifySignatures(edit: Long, eutlDir: String?): String?

    // Forms and signatures (crates/ffi/src/edit/forms.rs), through the edit session.
    /** A page's form fields, a record per widget: fieldsItems, fieldsOptions, fieldsStrings, fieldsFree. */
    external fun editFormFields(edit: Long, page: Int): Long
    /** ReaderField records. */
    external fun fieldsItems(fields: Long): ByteBuffer
    /** ReaderFieldOption records. */
    external fun fieldsOptions(fields: Long): ByteBuffer
    external fun fieldsStrings(fields: Long): ByteBuffer
    external fun fieldsFree(fields: Long)
    /** 0, or the certification's level: 1 (filling breaks it: warn first), 2, 3. */
    external fun editIsCertified(edit: Long): Int
    external fun editSetFieldText(edit: Long, field: Long, text: String?): Int
    /** widget: ReaderField.widget (a radio button's own). */
    external fun editSetFieldBool(edit: Long, widget: Long, on: Boolean): Int
    external fun editSetFieldChoice(edit: Long, field: Long, indices: IntArray): Int
    /** points: x, y, pressure per point (the pad's coordinates; pressure unused); placed in the rectangle at its aspect. */
    external fun editAddSignatureInk(edit: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float, points: FloatArray, strokeLengths: IntArray, style: FloatArray): Int
    /** font: a direct buffer of a TrueType or OpenType face. */
    external fun editAddSignatureText(edit: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float, text: String, font: ByteBuffer, style: FloatArray): Int
    /** data: a direct buffer; width 0: a PNG or JPEG file, else width x height RGBA pixels. */
    external fun editAddSignatureImage(edit: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float, data: ByteBuffer, width: Int, height: Int): Int

    // Document scripts (crates/ffi/src/edit/js.rs), through the edit session: a callback-free JSON
    // wire (reader.js_event/1 in, reader.js/1 out), prompts replayed with reader.js_answers/1.
    /** READER_JS_* bits from the document's catalog: cheap, no VM, no page scan. */
    external fun documentJavascript(doc: Long): Int
    /** Gives the session its document's scripts (true) or takes them away (false). */
    external fun jsBegin(edit: Long, enabled: Boolean): Int
    /** Runs the document's `/AA /WC` if it has scripts, then drops the VM. */
    external fun jsEnd(edit: Long)
    /** READER_JS_* bits for the session now. */
    external fun jsState(edit: Long): Int
    /** reader.js/1 JSON for one reader.js_event/1 event with reader.js_answers/1 answers; null on failure. */
    external fun jsFire(edit: Long, event: String, answers: String?): ByteArray?
    /** reader.edit_submit/1 JSON: a refused or confirm decision for the confirmation dialog. */
    external fun submitPrepare(edit: Long, url: String, fields: String?, flags: Int, userInitiated: Boolean): ByteArray?
    /** reader.edit_submit/1 JSON: the send's outcome (the body is never read). */
    external fun submitSend(edit: Long, url: String, fields: String?, flags: Int): ByteArray?
    /** A scripted document's print job (no form, actions or scripts left) written to path. */
    external fun editPrintCopy(edit: Long, path: String): Int

    // Camera scanning (crates/ffi/src/scan.rs). A scan is a session over its draft folder (every
    // photo synced before the call returns). Corners: TL, TR, BR, BL, x then y, normalised to the
    // photo turned upright by its exif degrees. mode: READER_SCAN_AUTO 0, TEXT 1, COLOUR 2.
    // Records (scanPage, scanProcess) are ReaderScanPageInfo copies in native byte order.
    external fun scanOpen(dir: String): Long
    external fun scanClose(scan: Long)
    /** Closes the scan and deletes its draft folder. */
    external fun scanDiscard(scan: Long): Int
    external fun scanPageCount(scan: Long): Int
    external fun scanPage(scan: Long, page: Int): ByteArray?
    /** The page's index, or -1 ([lastStatus]). corners: 8 floats or null (the whole photo); replace -1 appends, else a retake. */
    external fun scanAdd(scan: Long, jpeg: ByteArray, corners: FloatArray?, exif: Int, replace: Int): Int
    external fun scanAttachBurst(scan: Long, page: Int, detector: Long): Int
    external fun scanThumbOverText(scan: Long, page: Int): Int
    external fun scanFillMargin(scan: Long, page: Int, mask: ByteArray, width: Int, height: Int): Float
    external fun scanClearMargin(scan: Long, page: Int): Int
    external fun scanSet(scan: Long, page: Int, corners: FloatArray?, mode: Int, turn: Int): Int
    external fun scanMove(scan: Long, from: Int, to: Int): Int
    external fun scanDelete(scan: Long, page: Int): Int
    /** The app's own JSON object (where the pages go), kept in the draft's manifest. */
    external fun scanSetTarget(scan: Long, json: String?): Int
    external fun scanTarget(scan: Long): String?
    /** The page's photo in the draft, the camera's JPEG as it came (for the corner editor). */
    external fun scanPhotoPath(scan: Long, page: Int): String?
    /** Makes the page in every mode: its sizes (bytes) per mode and page size, or null ([lastStatus]). */
    external fun scanProcess(scan: Long, page: Int, cancel: Long): ByteArray?
    /** The page as it will be, upright, fitted to maxWidth x maxHeight (as [thumbnail]); flags: READER_RENDER_RGBX 2. size: [width, height]. */
    external fun scanPreview(scan: Long, page: Int, maxWidth: Int, maxHeight: Int, pixels: ByteBuffer, stride: Int, flags: Int, size: IntArray): Int
    /** PP-OCR (after [ocrSetModels]); languages: BCP 47, comma-separated, or null. Seconds: off the main thread. */
    external fun scanRecognize(scan: Long, page: Int, languages: String?, cancel: Long): Int
    /** A new document: path, or with path null fd (open for writing). */
    external fun scanWritePdf(scan: Long, path: String?, fd: Int, cancel: Long): Int
    /** The scan's pages at index at (after page N: N + 1), with their text, as one undo step. */
    external fun editInsertScan(edit: Long, scan: Long, at: Int): Int
    external fun detectorNew(): Long
    external fun detectorFree(detector: Long)
    external fun detectorReset(detector: Long)
    /** A page was just taken (Auto or the shutter): steady waits until a page turns or the camera moves. */
    external fun detectorTaken(detector: Long)
    /** luma: CameraX's plane 0 (direct). quad filled (normalised to the upright frame) when found. Flags: 1 found, 2 steady, 4 small, 8 dark; bits 8 to 15 the tip (READER_TIP_*: 0 found, 1 dark, 2 blurry, 3 low contrast, 4 partly out, 5 no page); bits 16 to 23 the progress towards steady (0 to 255, as ReaderSeen's progress: a countdown shown by it isn't restarted by a frame of jitter or one missed; take on steady); -1 on failure. */
    external fun detectorLook(detector: Long, luma: ByteBuffer, width: Int, height: Int, rowStride: Int, rotation: Int, quad: FloatArray): Int
    external fun detectorLookYuv(detector: Long, luma: ByteBuffer, width: Int, height: Int, rowStride: Int, cb: ByteBuffer?, cr: ByteBuffer?, uvStride: Int, uvPx: Int, rotation: Int, quad: FloatArray): Int
    /** PP-OCR's model files: fetch each to models/path, check it, then [ocrSetModels]. */
    external fun ocrModelCount(): Int
    /** [path, url, sha256]. */
    external fun ocrModel(index: Int): Array<String>?
    /** 0 when the file at path is model file index (its SHA-256). */
    external fun ocrCheckModel(index: Int, path: String): Int
    external fun ocrSetModels(dir: String): Int

    // A document's own content (crates/ffi/src/edit/content.rs), through the edit session: each
    // change one undo step, journaled. Records: ReaderTextRun, ReaderTextSetting, ReaderPageImage.
    /** The text runs touching the area (a point: x0 == x1, y0 == y1), topmost first: runsItems, runsStrings, runsFree. */
    external fun editTextRuns(edit: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float): Long
    external fun runsItems(runs: Long): ByteBuffer
    external fun runsStrings(runs: Long): ByteBuffer
    external fun runsFree(runs: Long)
    /** Sets run index to text, one undo step: its ReaderTextSetting, or null ([lastStatus] UNSUPPORTED: a character no font has; nothing changed). */
    external fun editSetText(edit: Long, page: Int, index: Int, text: String): ByteArray?
    /** Replace [query]'s matches (SEARCH_* [flags]) with [with], one undo step: every match, or with [page] 0 or more the one at [start]..[end] there. Replaced, refused, then each refusal's page, start, end and kind (REFUSED_*); null on a failure. */
    external fun editReplace(edit: Long, query: String, flags: Int, page: Int, start: Int, end: Int, with: String): IntArray?
    // Paragraphs (crates/ffi/src/edit/paragraph.rs). Records: ReaderTextBlock, ReaderRect,
    // ReaderParagraphInfo, ReaderParagraphCaret, ReaderCloseUp.
    /** The page's blocks, as reading mode tells them; manual: kind (READER_BLOCK_SPLIT 0, JOIN 1), x, y each, or null: textBlocksItems, textBlocksLines, textBlocksStrings, textBlocksFree. */
    external fun editTextBlocks(edit: Long, page: Int, manual: FloatArray?): Long
    external fun textBlocksItems(blocks: Long): ByteBuffer
    external fun textBlocksLines(blocks: Long): ByteBuffer
    external fun textBlocksStrings(blocks: Long): ByteBuffer
    external fun textBlocksFree(blocks: Long)
    /** A paragraph opened for typing (its lines' boxes: x0, y0, x1, y1 each), hinted for scale pixels per point; free with paragraphFree. */
    external fun paragraphOpen(edit: Long, page: Int, lines: FloatArray, scale: Float): Long
    /** Its text as editing starts. */
    external fun paragraphText(paragraph: Long): String?
    /** Its ReaderParagraphInfo as an edit to text would set it, or null ([lastStatus] INVALID_ARGUMENT: a character no font has). */
    external fun paragraphPreview(paragraph: Long, text: String): ByteArray?
    /** As [paragraphPreview], set at [fit] of its size (paragraphFit's share): what's kept drawn while Fit's page is drawn. */
    external fun paragraphPreviewFit(paragraph: Long, text: String, fit: Float): ByteArray?
    /** Run [run] of [page] (editTextRuns' index) opened to type in place as a paragraph is, set with editSetText; 0 when it can't be edited. */
    external fun paragraphOpenRun(edit: Long, page: Int, run: Int, scale: Float): Long
    /** The last preview's carets, ReaderParagraphCaret at each UTF-16 boundary. */
    external fun paragraphCarets(paragraph: Long): ByteBuffer
    /** The last preview drawn into pixels (direct, RGBA premultiplied), its top-left at page point x, y. */
    external fun paragraphDraw(paragraph: Long, scale: Float, x: Float, y: Float, width: Int, height: Int, pixels: ByteBuffer, stride: Int, flags: Int): Int
    /** As [paragraphDraw], themed by READER_PAGE_THEME_* bits ([theme]): READER_RENDER_DARK_PAGES in [flags] is ignored. */
    external fun paragraphDrawThemed(paragraph: Long, scale: Float, x: Float, y: Float, width: Int, height: Int, pixels: ByteBuffer, stride: Int, flags: Int, theme: Long): Int
    /** Two floats: the share of its size that fits text, and that size (0: none fits). */
    external fun paragraphFit(paragraph: Long, text: String): ByteArray?
    external fun paragraphFree(paragraph: Long)
    /** Sets the paragraph to text, one undo step; grow READER_GROW_PUSH 0, OVERLAP 1, FIT 2 (fit: paragraphFit's share). Its ReaderCloseUp, or null. */
    external fun editSetParagraph(edit: Long, page: Int, lines: FloatArray, text: String, grow: Int, fit: Float): ByteArray?
    /** Closes up the space the last editSetParagraph left, as it offered. */
    external fun editCloseUp(edit: Long): Int
    /** The images the page draws, ReaderPageImage records (topmost last), a copy. */
    external fun editPageImages(edit: Long, page: Int): ByteArray?
    /** The topmost image's index under the point, or -1. */
    external fun editImageAt(edit: Long, page: Int, x: Float, y: Float): Int
    external fun editMoveImage(edit: Long, page: Int, index: Int, x0: Float, y0: Float, x1: Float, y1: Float): Int
    external fun editDeleteImage(edit: Long, page: Int, index: Int): Int
    /** data: a direct buffer of a PNG or JPEG file, filling the rectangle. */
    external fun editAddImage(edit: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float, data: ByteBuffer): Int
    /** By a multiple of 90 degrees, clockwise. */
    external fun editRotatePages(edit: Long, pages: IntArray, degrees: Int): Int
    /** The pages as they'll be: today's indices in the new order (left out: removed; twice: duplicated). editPageMap then maps them. */
    external fun editSetPages(edit: Long, order: IntArray): Int
    /** A new document of these pages as edited: path, or with path null fd (open for writing). */
    external fun editExtractPages(edit: Long, pages: IntArray, path: String?, fd: Int): Int
    /**
     * The desktop's Stamp: text into the pages' content. place: READER_STAMP_TOP_LEFT 0 .. BOTTOM_RIGHT 8
     * (edges and corners, row by row), WATERMARK 9 (across the middle, 45 degrees); style's width is
     * the size. {page}, {pages} and {file} are filled in.
     */
    external fun editAddStamp(edit: Long, pages: IntArray, text: String, place: Int, style: FloatArray): Int
    /** After page after (-1: first); width and height 0: page after's size (the first page's for -1). */
    external fun editInsertBlankPage(edit: Long, after: Int, width: Float, height: Float): Int
    /**
     * Every page of a PDF file before page at (0: first; the page count: after the last), one step:
     * path, or with it null fd (read whole now; the caller closes its own); password its UTF-8 bytes
     * for an encrypted one (null: none). Kept with the edits as its bytes.
     */
    external fun editInsertFile(edit: Long, path: String?, fd: Int, password: ByteArray?, at: Int): Int

    // Stamps (crates/ffi/src/edit/stamps.rs): the library, kept in a folder of the app's own, and
    // stamps placed through the edit session. A stamp's key: a standard one's id (approved,
    // rejected, draft, final, confidential, received, reviewed, for-comment) or a library stamp's.
    // fill: the standard stamp's word, the person's name and the date, in the app's language.
    const val STAMP_WORDS = 1
    const val STAMP_IMAGE = 2
    const val STAMP_BORDER_NONE = 0
    const val STAMP_BORDER_BOX = 1
    const val STAMP_BORDER_DOUBLE = 2
    /** A library handle (0: lastStatus); free it with stampsFree. */
    external fun stampsOpen(dir: String): Long
    external fun stampsFree(stamps: Long)
    external fun stampsCount(stamps: Long): Int
    /** Stamp index's id (what stampsRender and editPlaceStamp take), or null. */
    external fun stampsId(stamps: Long, index: Int): String?
    external fun stampsLabel(stamps: Long, index: Int): String?
    /** STAMP_WORDS or STAMP_IMAGE; 0: none. */
    external fun stampsKind(stamps: Long, index: Int): Int
    /** The name standard stamps carry. */
    external fun stampsName(stamps: Long): String
    external fun stampsSetName(stamps: Long, name: String?): Int
    /** {date}, {name}, {page}, {pages} filled in when placed; color: r, g, b 0..1; border: STAMP_BORDER_*. */
    external fun stampsAddWords(stamps: Long, label: String?, text: String, color: FloatArray, border: Int): Int
    /** data: a direct buffer of a PNG, JPEG or PDF file; paperOut takes the paper out of a photo. */
    external fun stampsAddImage(stamps: Long, label: String?, data: ByteBuffer, paperOut: Boolean, opacity: Float): Int
    external fun stampsRemove(stamps: Long, id: String): Int
    external fun stampsExport(stamps: Long, path: String): Int
    /** How many were added (those already here skipped), or -1 (lastStatus). */
    external fun stampsImport(stamps: Long, path: String): Int
    /**
     * Stamp key drawn height pixels tall (at most maxWidth wide) into pixels, a direct buffer of
     * premultiplied RGBA (null: only its size); size gets its width and height.
     */
    external fun stampsRender(stamps: Long, key: String, fill: Array<String?>, height: Int, maxWidth: Int, pixels: ByteBuffer?, stride: Int, size: IntArray): Int
    /** Save to my stamps: a placed stamp whose editStampInfo says it's keepable. */
    external fun stampsAddPlaced(stamps: Long, edit: Long, page: Int, id: Long, label: String?): Int
    /** Centred on x, y (page space), width points wide before it's turned angle degrees clockwise; editLastAdded then names it. */
    external fun editPlaceStamp(edit: Long, stamps: Long, key: String, fill: Array<String?>, page: Int, x: Float, y: Float, width: Float, angle: Float): Int
    /** A placed stamp (READER_ANNOT_TURNABLE 8) to angle degrees clockwise, about its centre. */
    external fun editTurnStamp(edit: Long, page: Int, id: Long, angle: Float): Int
    /** 0.05 to 1. */
    external fun editStampOpacity(edit: Long, page: Int, id: Long, opacity: Float): Int
    /** info: angle, width and height before it's turned (its shape), opacity, keepable (1 or 0); false: not a stamp placed here. */
    external fun editStampInfo(edit: Long, page: Int, id: Long, info: FloatArray): Boolean
}
