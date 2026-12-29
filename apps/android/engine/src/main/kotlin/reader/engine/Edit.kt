package reader.engine

import java.io.Closeable
import java.nio.ByteBuffer
import java.nio.ByteOrder
import org.json.JSONArray
import org.json.JSONObject
import reader.ffi.Native

/** A session's state after a change (ReaderEditState). */
class EditState(val revision: Long, val pageCount: Int, val pagesMoved: Boolean, val canUndo: Boolean, val canRedo: Boolean, val unsaved: Boolean, val journaled: Boolean)

/** What a change redrew: [rect] (x0, y0, x1, y1, page space) of [page], or the whole page. */
class Dirty(val page: Int, val whole: Boolean, val rect: FloatArray)

/** A run of [page]'s text (one text showing operator): [index] what Edit.setText takes, [rect] page space, [size] in points; [blocked] why it can't be edited (null: it can). */
class TextRun(val page: Int, val index: Int, val rect: FloatArray, val size: Float, val text: String, val font: String, val blocked: String?)

/**
 * An image [page] draws: its [index] in drawing order (what the calls take), its [rect] and the
 * [room] it can go in without a clip cutting it (page space), whether it's [movable] (and
 * resizable; else only removed) and whether an editor [added] it.
 */
class PageImage(val page: Int, val index: Int, val rect: FloatArray, val room: FloatArray, val movable: Boolean, val added: Boolean)

/** How a run would be (or was) set: [substitute] the standard font setting [substituted] distinct characters its font lacks (empty: none); [refused] distinct characters no font has. */
class TextSetting(val substitute: String, val substituted: Int, val refused: Int)

/** A change's outcome: the core's [status] (0: done), the state after it, what it redrew. */
class Change(val status: Int, val state: EditState, val dirty: List<Dirty>) {
    val ok get() = status == 0

    /** Whether it changed the document: done, or stopped part way (a restore whose later edits no longer apply). */
    val changed get() = ok || dirty.isNotEmpty()
}

/**
 * An annotation as edited now: [id] (stable through undo), [kind] (Edit.HIGHLIGHT...),
 * [abilities] (Edit.MOVABLE...), [rect] (x0, y0, x1, y1, page space), colour (r, g, b 0..1),
 * opacity, [width] (a line's, or a text box's text size), and a note's or text box's [text].
 */
class Annot(val page: Int, val id: Long, val kind: Int, val abilities: Int, val rect: FloatArray, val color: FloatArray, val opacity: Float, val width: Float, val text: String?) {
    val movable get() = abilities and Edit.MOVABLE != 0
    val resizable get() = abilities and Edit.RESIZABLE != 0
    val restylable get() = abilities and Edit.RESTYLABLE != 0
    /** A stamp placed here: turned to any angle ([Edit.turnStamp]). */
    val turnable get() = abilities and Edit.TURNABLE != 0
}

/**
 * A form field's widget on a page, as filled now: the field's [id] (text and choices are set on
 * it) and this widget's (a check box or radio button is set by its [widget]), its [kind]
 * (Edit.FIELD_TEXT...) and [flags] (Edit.FIELD_READ_ONLY...), at most [maxLen] characters (0: no
 * limit), its [rect] (x0, y0, x1, y1, page space), whether it's [checked], its [name], its [label]
 * for people (may be empty), a text field's [value] and a choice field's [options].
 */
class Field(
    val page: Int, val id: Long, val widget: Long, val kind: Int, val flags: Int, val maxLen: Int, val checked: Boolean, val rect: FloatArray,
    val name: String, val label: String, val value: String, val options: List<FieldOption>,
    /** A text field's look, to type over it in place: its text's size in points (0: fitted to the box), [align] (0 left, 1 centred, 2 right), [color] (ARGB), [turn] on the page as shown (0, 90, 180, 270 clockwise). */
    val fontSize: Float = 0f, val align: Int = 0, val color: Int = 0xFF000000.toInt(), val turn: Int = 0,
) {
    val readOnly get() = flags and Edit.FIELD_READ_ONLY != 0
    val multiline get() = flags and Edit.FIELD_MULTILINE != 0
    val password get() = flags and Edit.FIELD_PASSWORD != 0
    val editable get() = flags and Edit.FIELD_EDITABLE != 0
    val multiSelect get() = flags and Edit.FIELD_MULTI_SELECT != 0
    val comb get() = flags and Edit.FIELD_COMB != 0
    /** A push button (kind OTHER): a tap runs its action, through the document's scripts. */
    val pushButton get() = flags and Edit.FIELD_PUSHBUTTON != 0
    /** Drawn on screen: neither Hidden nor NoView. A widget that isn't takes no taps and no stepping to it. */
    val shown get() = flags and (Edit.FIELD_HIDDEN or Edit.FIELD_NO_VIEW) == 0
    /** Its typing goes through a keystroke script (`/AA /K`). */
    val keystrokeScript get() = flags and Edit.FIELD_JS_KEYSTROKE != 0
    /** It has an action or a script of its own: the document has scripts to run. */
    val scripted get() = flags and (Edit.FIELD_HAS_ACTION or Edit.FIELD_JS_KEYSTROKE or Edit.FIELD_JS_VALIDATE or Edit.FIELD_JS_CALCULATE or Edit.FIELD_JS_FORMAT) != 0

    /** Filled by a tap: not read-only, not a push button, and shown. */
    val fillable get() = !readOnly && kind != Edit.FIELD_OTHER && shown

    /** What people call it: its label, else its name. */
    val title get() = label.ifEmpty { name }
}

/** A placed stamp: its [angle] (degrees clockwise), its shape ([aspect], width over height before it's turned), its [opacity], whether Save to my stamps [keepable]s it. */
class StampInfo(val angle: Float, val aspect: Float, val opacity: Float, val keepable: Boolean)

/** A choice field's option: the value it exports, the [text] it shows, whether it's chosen. */
class FieldOption(val export: String, val text: String, val selected: Boolean)

/** How a markup looks: colour (r, g, b 0..1), opacity, and width (a line's in points, a text box's text size). */
class Style(val r: Float, val g: Float, val b: Float, val opacity: Float, val width: Float) {
    internal fun array() = floatArrayOf(r, g, b, opacity, width)
}

/**
 * An edit session on a document (reader_edit_*, the desktop's editing): every change is journaled
 * in the app's own folder as it's made, so a session that ends without saving (a crash, a kill)
 * is offered back the next time ([recoverable]). The core serialises its calls, and each may
 * write the journal: off the main thread, one at a time.
 */
class Edit private constructor(private var handle: Long) : Closeable {
    private val state = LongArray(7)

    /** Edits a journal holds from a session that ended without saving them (0: none). */
    fun recoverable(): Int = Native.editRecoverable(handle)

    fun recover() = change(Native.editRecover(handle))

    fun discard() = change(Native.editDiscard(handle))

    /** Whether the document's file is still the one the edits are on: [FIT_SAME], [FIT_CHANGED] (save refuses: ask Save as a Copy, [saveOver] or Discard) or [FIT_MISSING] (offer Save As). Reads the file: not every frame. */
    fun fit(): Int = Native.editFit(handle)

    /** The document was renamed and has a new URI, [key]: its journal follows, so its edits stay journaled without a save. A status: IO when the journal can't move (it stays under the old key). */
    fun rekey(key: String): Int = Native.editRekey(handle, key)

    fun state(): EditState {
        Native.editState(handle, state)
        return EditState(state[0], state[1].toInt(), state[2] != 0L, state[3] != 0L, state[4] != 0L, state[5] != 0L, state[6] != 0L)
    }

    /** The document as edited now, to render and read (a new handle: the caller closes it). */
    fun document(): Document? = Document.adopt(Native.editDocument(handle))

    fun undo() = change(Native.editUndo(handle))

    /** [scan]'s pages at index [at] (after page N: N + 1), each in its mode with its words: one step to undo. */
    fun insertScan(scan: Scan, at: Int) = change(Native.editInsertScan(handle, scan.raw, at))

    fun redo() = change(Native.editRedo(handle))

    /** Marks [selection]'s text ([HIGHLIGHT], [UNDERLINE] or [STRIKE]): a step to undo, whatever pages it covers. */
    fun markSelection(selection: TextSelection, kind: Int, style: Style) = change(selection.withHandle { Native.editMarkSelection(handle, it, kind, style.array()) })

    /** [points]: x, y, pressure per point; [strokes]: points a stroke. */
    fun addInk(page: Int, points: FloatArray, strokes: IntArray, style: Style) = change(Native.editAddInk(handle, page, points, strokes, style.array()))

    fun addNote(page: Int, x: Float, y: Float, text: String?, style: Style) = change(Native.editAddNote(handle, page, x, y, text, style.array()))

    /** [SQUARE] from corner to corner, or [ARROW] from its tail to its head. */
    fun addShape(page: Int, kind: Int, x0: Float, y0: Float, x1: Float, y1: Float, style: Style) = change(Native.editAddShape(handle, page, kind, x0, y0, x1, y1, style.array()))

    /** Status [UNSUPPORTED] when the text has letters the box's font lacks. */
    fun addTextBox(page: Int, x0: Float, y0: Float, x1: Float, y1: Float, text: String, style: Style) = change(Native.editAddTextBox(handle, page, x0, y0, x1, y1, text, style.array()))

    /** Text box [id]'s text, rectangle, size (style's width) and colour, one step to undo; [UNSUPPORTED] as [addTextBox]. */
    fun setTextBox(page: Int, id: Long, rect: FloatArray, text: String, style: Style) = change(Native.editSetTextBox(handle, page, id, rect[0], rect[1], rect[2], rect[3], text, style.array()))

    /** Where annotation [id] is in [page]'s /Annots (what [Document.renderHiding] leaves out), or null. */
    fun annotPlace(page: Int, id: Long): Int? = Native.editAnnotPlace(handle, page, id).takeIf { it >= 0 }

    /** [page]'s annotations, bottom to top. */
    fun annots(page: Int): List<Annot> {
        val a = Native.editAnnots(handle, page)
        if (a == 0L) return emptyList()
        try {
            val items = (Native.annotsItems(a) as ByteBuffer?)?.order(ByteOrder.nativeOrder()) ?: return emptyList()
            val strings = (Native.annotsStrings(a) as ByteBuffer?)?.let { bytes(it) } ?: ByteArray(0)
            return List(items.capacity() / ANNOT) { i ->
                val b = i * ANNOT
                val off = items.getInt(b + 52)
                val len = items.getInt(b + 56)
                Annot(
                    page, items.getLong(b), items.getInt(b + 8), items.getInt(b + 12),
                    FloatArray(4) { items.getFloat(b + 16 + it * 4) },
                    FloatArray(3) { items.getFloat(b + 32 + it * 4) }, items.getFloat(b + 44), items.getFloat(b + 48),
                    if (len > 0 && off + len <= strings.size) String(strings, off, len, Charsets.UTF_8) else null,
                )
            }
        } finally {
            Native.annotsFree(a)
        }
    }

    /** The session's id for the annotation at place [index] of [page]'s /Annots (as [Document.notes] lists it), or null. */
    fun annotId(page: Int, index: Int): Long? = Native.editAnnotId(handle, page, index).takeIf { it != -1L }

    /** The annotation the last change added (the first, over pages): page, place in /Annots, id; null when it added none. */
    fun lastAdded(): Triple<Int, Int, Long>? {
        val out = LongArray(3)
        return if (Native.editLastAdded(handle, out)) Triple(out[0].toInt(), out[1].toInt(), out[2]) else null
    }

    /** The topmost annotation under the point (page space), or null. */
    fun hit(page: Int, x: Float, y: Float): Annot? {
        val id = Native.editHit(handle, page, x, y)
        if (id == 0L) return null
        return annots(page).firstOrNull { it.id == id }
    }

    /** Moves (same size) or stretches annotation [id] to [rect]. */
    fun move(page: Int, id: Long, rect: FloatArray) = change(Native.editMoveAnnot(handle, page, id, rect[0], rect[1], rect[2], rect[3]))

    /** A new look, and new [text] (null keeps it): a note's or text box's words, a text mark's comment. */
    fun restyle(page: Int, id: Long, style: Style, text: String?) = change(Native.editRestyleAnnot(handle, page, id, style.array(), text))

    fun delete(page: Int, ids: LongArray) = change(Native.editDeleteAnnots(handle, page, ids))

    /** [page]'s form fields as filled now, a record per widget. */
    fun formFields(page: Int): List<Field> {
        val f = Native.editFormFields(handle, page)
        if (f == 0L) return emptyList()
        try {
            val items = (Native.fieldsItems(f) as ByteBuffer?)?.order(ByteOrder.nativeOrder()) ?: return emptyList()
            val opts = (Native.fieldsOptions(f) as ByteBuffer?)?.order(ByteOrder.nativeOrder())
            val strings = (Native.fieldsStrings(f) as ByteBuffer?)?.let { bytes(it) } ?: ByteArray(0)
            fun str(off: Int, len: Int) = if (len > 0 && off >= 0 && off + len <= strings.size) String(strings, off, len, Charsets.UTF_8) else ""
            return List(items.capacity() / FIELD) { i ->
                val b = i * FIELD
                val first = items.getInt(b + 72)
                val count = items.getInt(b + 76)
                val options = if (opts == null) emptyList() else List(count.coerceAtMost(opts.capacity() / OPTION - first).coerceAtLeast(0)) { k ->
                    val o = (first + k) * OPTION
                    FieldOption(str(opts.getInt(o), opts.getInt(o + 4)), str(opts.getInt(o + 8), opts.getInt(o + 12)), opts.getInt(o + 16) != 0)
                }
                Field(
                    page, items.getLong(b), items.getLong(b + 8), items.getInt(b + 16), items.getInt(b + 20), items.getInt(b + 24), items.getInt(b + 28) != 0,
                    FloatArray(4) { items.getFloat(b + 32 + it * 4) },
                    str(items.getInt(b + 48), items.getInt(b + 52)), str(items.getInt(b + 56), items.getInt(b + 60)), str(items.getInt(b + 64), items.getInt(b + 68)),
                    options,
                    items.getFloat(b + 80), items.getInt(b + 84),
                    argb(items.getFloat(b + 88), items.getFloat(b + 92), items.getFloat(b + 96)), items.getInt(b + 100),
                )
            }
        } finally {
            Native.fieldsFree(f)
        }
    }

    /** 0, or the document's certification level: 1, no changes (filling breaks it); 2, filling and signing; 3, annotating too. */
    fun certified(): Int = Native.editIsCertified(handle)

    /** A text field's text, or an editable combo box's own. */
    fun setFieldText(field: Long, text: String?) = change(Native.editSetFieldText(handle, field, text))

    /** Turns a check box or radio button on (its group's others off) or off. */
    fun setFieldBool(widget: Long, on: Boolean) = change(Native.editSetFieldBool(handle, widget, on))

    /** Chooses a choice field's options [indices] (none clears it). */
    fun setFieldChoice(field: Long, indices: IntArray) = change(Native.editSetFieldChoice(handle, field, indices))

    /** A drawn signature in [rect] (as large as fits, its aspect kept): [points] x, y, pressure in the pad's coordinates, [strokes] points a stroke. */
    fun addSignatureInk(page: Int, rect: FloatArray, points: FloatArray, strokes: IntArray, style: Style) =
        change(Native.editAddSignatureInk(handle, page, rect[0], rect[1], rect[2], rect[3], points, strokes, style.array()))

    /** A typed signature in [rect]: [text] set in [font] (a direct buffer of a TrueType or OpenType face) as outlines. */
    fun addSignatureText(page: Int, rect: FloatArray, text: String, font: ByteBuffer, style: Style) =
        change(Native.editAddSignatureText(handle, page, rect[0], rect[1], rect[2], rect[3], text, font, style.array()))

    /** A signature from a picture in [rect], its paper taken out: [data] a direct buffer of a PNG or JPEG file. */
    fun addSignatureImage(page: Int, rect: FloatArray, data: ByteBuffer) =
        change(Native.editAddSignatureImage(handle, page, rect[0], rect[1], rect[2], rect[3], data, 0, 0))

/**
     * Stamp [key] (a standard one's id or one of [stamps]) on [page], centred on [x], [y], [width]
     * points wide before it's turned [angle] degrees clockwise; its fields from [fill] (word, name, date).
     */
    fun placeStamp(stamps: StampLibrary, key: String, fill: Array<String?>, page: Int, x: Float, y: Float, width: Float, angle: Float = 0f) =
        change(stamps.use { Native.editPlaceStamp(handle, it, key, fill, page, x, y, width, angle) })

    /** A placed stamp ([Annot.turnable]) to [angle] degrees clockwise, about its centre. */
    fun turnStamp(page: Int, id: Long, angle: Float) = change(Native.editTurnStamp(handle, page, id, angle))

    /** 0.05 to 1. */
    fun stampOpacity(page: Int, id: Long, opacity: Float) = change(Native.editStampOpacity(handle, page, id, opacity))

    /** A placed stamp now, or null when [id] isn't one. */
    fun stampInfo(page: Int, id: Long): StampInfo? {
        val i = FloatArray(5)
        return if (Native.editStampInfo(handle, page, id, i)) StampInfo(i[0], i[1] / maxOf(i[2], 0.001f), i[3], i[4] != 0f) else null
    }

    /** Save to my stamps: placed stamp [id] kept in [stamps] (status). */
    fun keepStamp(stamps: StampLibrary, page: Int, id: Long): Int = stamps.use { Native.stampsAddPlaced(it, handle, page, id, null) }

    /** [page]'s text runs touching the area (page space; a point: x0 == x1, y0 == y1), topmost first. */
    fun textRuns(page: Int, x0: Float, y0: Float, x1: Float, y1: Float): List<TextRun> {
        val r = Native.editTextRuns(handle, page, x0, y0, x1, y1)
        if (r == 0L) return emptyList()
        try {
            val items = (Native.runsItems(r) as ByteBuffer?)?.order(ByteOrder.nativeOrder()) ?: return emptyList()
            val strings = (Native.runsStrings(r) as ByteBuffer?)?.let { bytes(it) } ?: ByteArray(0)
            fun str(off: Int, len: Int) = if (len > 0 && off >= 0 && off + len <= strings.size) String(strings, off, len, Charsets.UTF_8) else ""
            return List(items.capacity() / RUN) { i ->
                val b = i * RUN
                TextRun(
                    page, items.getInt(b), FloatArray(4) { items.getFloat(b + 4 + it * 4) }, items.getFloat(b + 20),
                    str(items.getInt(b + 28), items.getInt(b + 32)), str(items.getInt(b + 36), items.getInt(b + 40)),
                    if (items.getInt(b + 24) != 0) null else str(items.getInt(b + 44), items.getInt(b + 48)),
                )
            }
        } finally {
            Native.runsFree(r)
        }
    }

    /** What a replace did: how many matches it replaced, and those it didn't, each with its page and why, in kind (Native.REFUSED_*). */
    class Replaced(val replaced: Int, val refused: List<Refusal>)

    class Refusal(val page: Int, val kind: Int)

    /**
     * [query]'s matches, as search finds them, replaced with [with] as the desktop does (a paragraph set anew, else the
     * match's run; refused, with its kind, what can't be edited cleanly), one undo step: every match, or with [hit] only it.
     */
    fun replace(query: String, hit: SearchHit?, with: String): Pair<Change, Replaced?> {
        val a = Native.editReplace(handle, query, Document.SEARCH_IGNORE_DIACRITICS, hit?.page ?: -1, hit?.start ?: 0, hit?.end ?: 0, with)
        val status = if (a == null) Native.lastStatus() else 0
        val r = a?.takeIf { it.size >= 2 }?.let { v -> Replaced(v[0], List(minOf(v[1], (v.size - 2) / 4)) { i -> Refusal(v[2 + i * 4], v[5 + i * 4]) }) }
        return change(status) to r
    }

    /** Sets [run] to [text], one undo step: status [UNSUPPORTED] (nothing changed) for a character no font has; how it was set. */
    fun setText(run: TextRun, text: String): Pair<Change, TextSetting?> {
        val s = Native.editSetText(handle, run.page, run.index, text)
        val status = if (s == null) Native.lastStatus() else 0
        return change(status) to s?.let(::setting)
    }

    /** [page]'s blocks, as reading mode tells them, with [manual]'s splits and joins made (kind: [SPLIT] or [JOIN], x, y each). */
    fun textBlocks(page: Int, manual: FloatArray?): List<TextBlock> {
        val r = Native.editTextBlocks(handle, page, manual)
        if (r == 0L) return emptyList()
        try {
            val items = (Native.textBlocksItems(r) as ByteBuffer?)?.order(ByteOrder.nativeOrder()) ?: return emptyList()
            val lines = (Native.textBlocksLines(r) as ByteBuffer?)?.order(ByteOrder.nativeOrder()) ?: return emptyList()
            val strings = (Native.textBlocksStrings(r) as ByteBuffer?)?.let { bytes(it) } ?: ByteArray(0)
            fun str(off: Int, len: Int) = if (len > 0 && off >= 0 && off + len <= strings.size) String(strings, off, len, Charsets.UTF_8) else ""
            return List(items.capacity() / BLOCK) { i ->
                val b = i * BLOCK
                val first = items.getInt(b + 16)
                TextBlock(
                    page, List(items.getInt(b + 20)) { l -> FloatArray(4) { lines.getFloat((first + l) * 16 + it * 4) } }, FloatArray(4) { items.getFloat(b + it * 4) },
                    items.getFloat(b + 24), str(items.getInt(b + 28), items.getInt(b + 32)), if (items.getInt(b + 36) != 0) null else str(items.getInt(b + 40), items.getInt(b + 44)),
                )
            }
        } finally {
            Native.textBlocksFree(r)
        }
    }

    /** [block] opened for typing, its glyphs hinted for [scale] pixels a point (0: unhinted); null if it can't be. */
    fun openParagraph(block: TextBlock, scale: Float): Paragraph? =
        Native.paragraphOpen(handle, block.page, block.flat(), scale).takeIf { it != 0L }?.let(::Paragraph)

    /** [run] opened to type in place as a paragraph is (set with [setText]); null if it can't be edited. */
    fun openRun(run: TextRun, scale: Float): Paragraph? =
        Native.paragraphOpenRun(handle, run.page, run.index, scale).takeIf { it != 0L }?.let(::Paragraph)

    /** Sets [block] to [text], one undo step; where it grows past the room below it, [grow] ([PUSH], [OVERLAP], [FIT] at [fit], Paragraph.fit's share). How far up closing the space it left would bring the text below (null: none). */
    fun setParagraph(block: TextBlock, text: String, grow: Int, fit: Float): Pair<Change, Float?> {
        val c = Native.editSetParagraph(handle, block.page, block.flat(), text, grow, fit)
        val status = if (c == null) Native.lastStatus() else 0
        val by = c?.let { ByteBuffer.wrap(it).order(ByteOrder.nativeOrder()) }?.takeIf { it.getInt(0) != 0 }?.getFloat(4)
        return change(status) to by
    }

    /** Closes up the space the last setParagraph left, as it offered: one undo step. */
    fun closeUp() = change(Native.editCloseUp(handle))

    private fun setting(a: ByteArray): TextSetting {
        val b = ByteBuffer.wrap(a).order(ByteOrder.nativeOrder())
        val name = a.copyOf(32).let { n -> String(n, 0, n.indexOf(0).let { if (it < 0) 32 else it }, Charsets.US_ASCII) }
        return TextSetting(name, b.getInt(32), b.getInt(36))
    }

    /** The images [page] draws, in drawing order (the topmost last). */
    fun pageImages(page: Int): List<PageImage> {
        val a = Native.editPageImages(handle, page) ?: return emptyList()
        val b = ByteBuffer.wrap(a).order(ByteOrder.nativeOrder())
        return List(a.size / PAGE_IMAGE) { i ->
            val o = i * PAGE_IMAGE
            PageImage(page, b.getInt(o), FloatArray(4) { b.getFloat(o + 4 + it * 4) }, FloatArray(4) { b.getFloat(o + 20 + it * 4) }, b.getInt(o + 36) != 0, b.getInt(o + 40) != 0)
        }
    }

    /** The topmost image [page] draws under the point (page space), or null. */
    fun imageAt(page: Int, x: Float, y: Float): PageImage? {
        val i = Native.editImageAt(handle, page, x, y)
        if (i < 0) return null
        return pageImages(page).firstOrNull { it.index == i }
    }

    /** Moves or resizes [image] to fill [rect] (page space). */
    fun moveImage(image: PageImage, rect: FloatArray) = change(Native.editMoveImage(handle, image.page, image.index, rect[0], rect[1], rect[2], rect[3]))

    fun deleteImage(image: PageImage) = change(Native.editDeleteImage(handle, image.page, image.index))

    /** A picture ([data] a direct buffer of a PNG or JPEG file) on [page], filling [rect] (its aspect the caller's). */
    fun addImage(page: Int, rect: FloatArray, data: ByteBuffer) = change(Native.editAddImage(handle, page, rect[0], rect[1], rect[2], rect[3], data))

    /** Turns [pages] by [degrees] clockwise (a multiple of 90). */
    fun rotatePages(pages: IntArray, degrees: Int) = change(Native.editRotatePages(handle, pages, degrees))

    /** The pages in [order]: today's indices (one left out is removed, one given twice duplicated). */
    fun setPages(order: IntArray) = change(Native.editSetPages(handle, order))

    /** For each page now, the page it was before the last change (-1: new). */
    fun pageMap(): IntArray = Native.editPageMap(handle) ?: IntArray(0)

    /** A new document of [pages] as edited, written to the file [fd] is open on (emptied first); its status. The session's document doesn't change. */
    fun extractPages(pages: IntArray, fd: Int): Int = Native.editExtractPages(handle, pages, null, fd)

    /**
     * Stamps [text] on [pages] at [place] ([STAMP_TOP_LEFT] to [STAMP_BOTTOM_RIGHT], row by row, or
     * [STAMP_WATERMARK] across the middle at 45 degrees), bold Helvetica in [style]'s colour and
     * opacity, its width the size in points; {page} and {pages} filled in on each page. Status
     * [INVALID_ARGUMENT], nothing changed: a character the standard fonts can't show.
     */
    fun addStamp(pages: IntArray, text: String, place: Int, style: Style) = change(Native.editAddStamp(handle, pages, text, place, style.array()))

    /** A blank page after page [after], the size of that page. */
    fun insertBlankPage(after: Int) = change(Native.editInsertBlankPage(handle, after, 0f, 0f))

    /**
     * Every page of the PDF open on [fd] before page [at] (the page count: after the last), read whole now (the
     * caller closes [fd]); [password] an encrypted one's, null for none: PASSWORD_NEEDED or PASSWORD_WRONG, ask.
     */
    fun insertFile(fd: Int, password: String?, at: Int) = change(Native.editInsertFile(handle, null, fd, password?.toByteArray(), at))

    /** Saves into the file [fd] is open on, read and write (the caller closes it after); [keptText] whether it appended to a signed file whose text was changed (its old text still in it). */
    fun save(fd: Int): Pair<Change, Boolean> {
        val report = LongArray(3)
        return change(Native.editSave(handle, fd, report)) to (report[2] != 0L)
    }

    /** Saves to a new file [fd] (emptied first) and goes on from it, journaled as [key]. */
    fun saveAs(fd: Int, key: String) = change(Native.editSaveAs(handle, null, fd, key, null))

    /** Replace: saves the edits over the file [fd] is open on (read and write) that changed since they were made ([FIT_CHANGED]), as the person chose. */
    fun saveOver(fd: Int) = change(Native.editSaveOver(handle, fd, null))

    /** A reduced copy (Reduce file size): the file's size now and the copy's, whether it's smaller, how many images were replaced. */
    class Reduced(val before: Long, val after: Long, val smaller: Boolean, val images: Int) {
        /** How much smaller, in percent of the file's size. */
        val percent get() = 100 - after * 100.0 / before.coerceAtLeast(1)
    }

    /**
     * The document as edited reduced at [level] ([REDUCE_LOSSLESS]...[REDUCE_SMALLEST]) and written whole to
     * [path], checked to open with every page and kept encrypted as the document is; null when it couldn't be
     * made ([Native.lastError] says why, [STATUS_CANCELLED] when [cancel] stopped it). By path, not a
     * descriptor: the core then streams the copy to disk instead of holding it, and a big scan's copy would be
     * hundreds of megabytes. Seconds for one: the session isn't held while it works, so edits and saves go on
     * meanwhile.
     */
    fun reduce(level: Int, path: String, cancel: Cancel): Reduced? {
        val report = LongArray(4)
        status = Native.editReduce(handle, level, path, -1, cancel.handle, report)
        if (status != 0) return null
        return Reduced(report[0], report[1], report[2] != 0L, report[3].toInt())
    }

    /**
     * A copy reduced to fit a size ([reduceToTarget]): its [reduced] sizes, the size asked for, whether the copy is no
     * larger ([met]; when not, it's the smallest readable copy), and the resolution and JPEG quality its images were
     * saved at (0 and 0: the lossless rewrite).
     */
    class Targeted(val reduced: Reduced, val targetBytes: Long, val met: Boolean, val dpi: Int, val quality: Int)

    /**
     * The document as edited reduced as finely as fits in [maxBytes] (> 0) and written whole to [path], as [reduce]
     * writes it: Lossless when that fits, else images scaled down only as far as it takes, never coarser than the
     * smallest readable copy. Null when it couldn't be made ([status] [STATUS_CANCELLED] when [cancel] stopped it);
     * nothing is left at or beside [path] then. Up to six copies, so seconds more than one level's.
     */
    fun reduceToTarget(maxBytes: Long, path: String, cancel: Cancel): Targeted? {
        val report = LongArray(8)
        status = Native.editReduceToTarget(handle, maxBytes, path, -1, cancel.handle, report)
        if (status != 0) return null
        return Targeted(Reduced(report[0], report[1], report[3] != 0L, report[4].toInt()), report[2], report[5] != 0L, report[6].toInt(), report[7].toInt())
    }

    /** The status of the last [reduce] or [reduceToTarget]. */
    var status = 0
        private set

    // ---- Document scripts (crates/ffi/src/edit/js.rs): a callback-free JSON wire ----

    /** Gives the session its document's scripts ([on]; the VM made on the first event) or takes them away: READER_STATUS_*. */
    fun scriptsBegin(on: Boolean): Int = Native.jsBegin(handle, on)

    /** The document's `/AA /WC` if its scripts run, then its VM goes. */
    fun scriptsEnd() = Native.jsEnd(handle)

    /** READER_JS_* bits for the session now ([JS_POISONED]...). */
    fun scriptState(): Int = Native.jsState(handle)

    /**
     * Runs one event (reader.js_event/1 JSON) with the answers given so far (reader.js_answers/1, null for none): its
     * reader.js/1 JSON (null: the core refused it, Native.lastError says why), and what it changed (one step to undo,
     * made before this returns), null when it changed nothing.
     */
    fun fire(event: String, answers: String?): Pair<String?, Change?> {
        val before = state().revision
        val json = Native.jsFire(handle, event, answers)?.toString(Charsets.UTF_8)
        return json to if (json != null && state().revision != before) change(0) else null
    }

    /** The print job of the document as edited, with no form, actions or scripts left, written to [path]: READER_STATUS_*. */
    fun printCopy(path: String): Int = Native.editPrintCopy(handle, path)

    /**
     * A form submit prepared for its confirmation (reader.edit_submit/1): a refused decision with its reason, or the
     * whole destination, format and fields. Reads the document only: no undo step, journal write or dirty change.
     * Call it off the main thread.
     */
    fun submitPrepare(url: String, fields: List<String>, flags: Int, userInitiated: Boolean): JSONObject? =
        Native.submitPrepare(handle, url, JSONArray(fields).toString(), flags, userInitiated)?.let { runCatching { JSONObject(String(it, Charsets.UTF_8)) }.getOrNull() }

    /** Prepares and sends a form submit, re-checking the destination and every redirect in the core; the body is ignored. Call it off the main thread. */
    fun submitSend(url: String, fields: List<String>, flags: Int): JSONObject? =
        Native.submitSend(handle, url, JSONArray(fields).toString(), flags)?.let { runCatching { JSONObject(String(it, Charsets.UTF_8)) }.getOrNull() }

    /** How many digital signatures the document has (0: not signed); a reduced copy is a rewrite, so it has none. */
    fun signatures(): Int = Native.editSignatures(handle)

    /**
     * Verifies the saved document's digital signatures offline: a JSON array of reports
     * (reader.signatures/1, including eIDAS qualification when [eutlDir] holds a verified local EU
     * Trusted List cache), or null on failure. Call off the main thread.
     */
    fun verifySignaturesJson(eutlDir: String? = null): String? = Native.editVerifySignatures(handle, eutlDir)

    override fun close() {
        if (handle != 0L) Native.editEnd(handle)
        handle = 0L
    }

    private fun change(status: Int): Change {
        val dirty = Native.editDirty(handle)?.let { ByteBuffer.wrap(it).order(ByteOrder.nativeOrder()) }
        val list = if (dirty == null) emptyList() else List(dirty.capacity() / DIRTY) { i ->
            val b = i * DIRTY
            Dirty(dirty.getInt(b), dirty.getInt(b + 4) != 0, FloatArray(4) { dirty.getFloat(b + 8 + it * 4) })
        }
        return Change(status, state(), list)
    }

    companion object {
        // READER_MARKUP_*.
        const val HIGHLIGHT = 1
        const val UNDERLINE = 2
        const val STRIKE = 3
        const val NOTE = 4
        const val INK = 5
        const val SQUARE = 6
        const val ARROW = 7
        const val TEXT_BOX = 8
        const val SIGNATURE = 9
        const val STAMP = 10

        // READER_FIT_*.
        const val FIT_SAME = 0
        const val FIT_CHANGED = 1
        const val FIT_MISSING = 2

        // A save's READER_STATUS_* when the file isn't the edits' any more: CHANGED (ask), GONE (Save As).
        const val STATUS_CHANGED = 14
        const val STATUS_GONE = 15

        /** Not the core's: an image the page draws, picked in the app as an annotation is (its id the image's index). */
        const val IMAGE = 100

        // READER_FIELD_* kinds.
        const val FIELD_OTHER = 0
        const val FIELD_TEXT = 1
        const val FIELD_CHECKBOX = 2
        const val FIELD_RADIO = 3
        const val FIELD_CHOICE = 4
        const val FIELD_SIGNATURE = 5

        // READER_FIELD_* flags.
        const val FIELD_READ_ONLY = 1
        const val FIELD_MULTILINE = 2
        const val FIELD_PASSWORD = 4
        const val FIELD_COMB = 8
        const val FIELD_COMBO = 16
        const val FIELD_EDITABLE = 32
        const val FIELD_MULTI_SELECT = 64
        const val FIELD_PUSHBUTTON = 1 shl 7
        const val FIELD_HAS_ACTION = 1 shl 8
        const val FIELD_JS_KEYSTROKE = 1 shl 9
        const val FIELD_JS_VALIDATE = 1 shl 10
        const val FIELD_JS_CALCULATE = 1 shl 11
        const val FIELD_JS_FORMAT = 1 shl 12
        const val FIELD_REQUIRED = 1 shl 13
        const val FIELD_HIDDEN = 1 shl 14
        const val FIELD_NO_VIEW = 1 shl 15
        const val FIELD_NO_PRINT = 1 shl 16

        // READER_JS_*: the catalog's script bits that mean the document carries scripts (reader-core's has_any_js_hint:
        // named scripts, a script as the open action, the document's own actions), and the session's state.
        const val JS_CATALOG = 1 or (1 shl 2) or (1 shl 3)
        const val JS_POISONED = 1 shl 2

        // READER_ANNOT_*.
        const val MOVABLE = 1
        const val RESIZABLE = 2
        const val RESTYLABLE = 4
        const val TURNABLE = 8

        /** READER_STATUS_UNSUPPORTED: a text box's text has letters its font lacks. */
        const val UNSUPPORTED = 8
        const val INVALID_ARGUMENT = 1
        /** READER_STATUS_PASSWORD_*: a file to insert is encrypted (insertFile), or a journal sealed (beginJournal). */
        const val PASSWORD_NEEDED = 10
        const val PASSWORD_WRONG = 11

        // READER_BLOCK_*: a block told wrong, split before a line or joined with the block above.
        const val SPLIT = 0
        const val JOIN = 1

        // READER_GROW_*: a paragraph grown past the room below it pushes what's below down, overlaps it, or is set smaller.
        const val PUSH = 0
        const val OVERLAP = 1
        const val FIT = 2

        // READER_REDUCE_*: Reduce file size's levels, in the order the sheet offers them.
        const val REDUCE_LOSSLESS = 0
        const val REDUCE_BALANCED = 1
        const val REDUCE_SMALLEST = 2

        // READER_STAMP_*: the places row by row, then the watermark.
        const val STAMP_TOP_LEFT = 0
        const val STAMP_TOP_RIGHT = 2
        const val STAMP_BOTTOM_RIGHT = 8
        const val STAMP_WATERMARK = 9

        private const val ANNOT = 64 // id, kind, abilities, rect, style, text_offset, text_len (8-aligned)
        private const val RUN = 52 // index, rect, size, editable, text, font and blocked offsets and lengths
        private const val PAGE_IMAGE = 44 // index, rect, room, movable, added
        private const val DIRTY = 24 // page, whole, rect
        private const val BLOCK = 48 // rect, lines offset and count, size, font, editable, why
        private const val FIELD = 104 // id, widget, kind, flags, max_len, checked, rect, name, label, value, options, font_size, align, color, turn
        private const val OPTION = 20 // export, text, selected

        /**
         * Begins editing [doc] (opened from a descriptor or a path), journaled in [journalDir] under
         * [key] (the document's URI: the same name across launches); null if the core can't.
         */
        fun begin(doc: Document, password: String?, journalDir: String, key: String): Edit? {
            val bytes = password?.encodeToByteArray()
            try {
                val h = doc.withHandle(0L) { Native.editBegin(it, bytes, journalDir, key) }
                return if (h == 0L) null else Edit(h)
            } finally {
                bytes?.fill(0)
            }
        }

        /**
         * Begins editing the document journaled in [journalDir] under [key] from the copy kept with its journal, when its
         * file can't be opened any more ([FIT_MISSING]: save it with [saveAs]); null if there's no journal with one.
         * An encrypted document's needs its [password] (its journal is sealed with it): [NeedsPassword] without it.
         */
        fun beginJournal(journalDir: String, key: String, password: String?): Edit? {
            val bytes = password?.encodeToByteArray()
            try {
                val h = Native.editBeginJournal(journalDir, key, bytes)
                if (h == 0L) when (Native.lastStatus()) {
                    PASSWORD_NEEDED -> throw NeedsPassword(wrong = false)
                    PASSWORD_WRONG -> throw NeedsPassword(wrong = true)
                }
                return if (h == 0L) null else Edit(h)
            } finally {
                bytes?.fill(0)
            }
        }

        /** The journals in [journalDir], as JSON: [{key, edits, base, sealed, written}]. One with edits is unsaved work: never pruned. */
        fun journals(journalDir: String): String = Native.journals(journalDir) ?: "[]"

        private fun argb(r: Float, g: Float, b: Float) =
            (0xFF shl 24) or ((r.coerceIn(0f, 1f) * 255 + 0.5f).toInt() shl 16) or ((g.coerceIn(0f, 1f) * 255 + 0.5f).toInt() shl 8) or (b.coerceIn(0f, 1f) * 255 + 0.5f).toInt()

        private fun bytes(b: ByteBuffer) = ByteArray(b.capacity()).also { b.duplicate().apply { position(0) }.get(it) }
    }
}
