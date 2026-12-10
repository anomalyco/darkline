package reader.app

import android.content.ContentResolver
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.media.ExifInterface
import android.net.Uri
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.min
import androidx.compose.ui.unit.sp
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import reader.app.ui.LocalTokens
import reader.app.ui.Menu
import reader.engine.Edit
import reader.pages.PageView

// The reader's tools on a phone (the toolbar design, 2026-11-29: the desktop's commands, by their
// ids): a dock under the pages with Pages, Highlight, Draw, Sign and Add; Draw swaps it for the
// drawing pill until Done. Each is complete on its first frame; a tool on is its lit indicator.

/** What the reader's tools are doing: nothing, Highlight on, drawing, or a note or text box waiting for its place. */
internal const val ON_NONE = 0
internal const val ON_HIGHLIGHT = 1
internal const val ON_DRAW = 2
internal const val ON_NOTE = 3
internal const val ON_TEXT_BOX = 4

/** The dock's height over the navigation bar: the pages leave it room whether it shows or not. */
internal val DOCK = 80.dp

/** Drawing's tools in the pill, as the page view knows them. */
private val DRAW_TOOLS = listOf(
    Triple(PageView.TOOL_INK, R.drawable.ic_pen, R.string.pen),
    Triple(PageView.TOOL_SQUARE, R.drawable.ic_square, R.string.rectangle),
    Triple(PageView.TOOL_ARROW, R.drawable.ic_arrow, R.string.arrow),
)

/** One of the dock's or the pill's places: its icon in an indicator lit while it's on, its name under it. */
@Composable
private fun RowScope.Place(icon: Int, label: String, on: Boolean, role: Role, content: (@Composable () -> Unit)? = null, tint: Color? = null, named: Boolean = true, onClick: () -> Unit) {
    val t = LocalTokens.current
    Column(
        // A switch says on or off, one of a choice whether it's the one; a button only acts (a
        // selected state would be read out on it).
        Modifier.weight(1f).heightIn(min = 64.dp).then(
            when (role) {
                Role.Switch -> Modifier.toggleable(on, role = role) { onClick() }
                Role.RadioButton -> Modifier.selectable(on, role = role, onClick = onClick)
                else -> Modifier.clickable(role = role, onClick = onClick)
            },
        ).semantics { contentDescription = label },
        verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Box(Modifier.size(56.dp, 32.dp).clip(RoundedCornerShape(16.dp)).background(if (on) t.layer03 else Color.Transparent), contentAlignment = Alignment.Center) {
            if (content != null) content() else Icon(painterResource(icon), null, Modifier.size(24.dp), tint = if (on) t.text else tint ?: t.icon)
        }
        if (named) {
            Spacer(Modifier.height(4.dp))
            Text(label, Modifier.clearAndSetSemantics {}, color = tint ?: t.text, fontSize = LABEL, fontWeight = if (on) FontWeight.SemiBold else FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
    }
}

/** The dock's labels' size (Material's navigation bar's). */
private val LABEL = 12.sp

/**
 * Whether [labels] all fit the dock's cells of [width] (the dock's five, 4 dp in each side), at the
 * reader's font size and the weight a tool that's on shows: past that the dock is icons only, as
 * Material's navigation bar is, its names still there for a screen reader.
 */
@Composable
private fun labelsFit(labels: List<String>, width: Dp): Boolean {
    val measurer = rememberTextMeasurer()
    val room = with(LocalDensity.current) { ((width - 8.dp) / labels.size - 8.dp).roundToPx() }
    val style = TextStyle(fontSize = LABEL, fontWeight = FontWeight.SemiBold)
    return labels.all { measurer.measure(it, style, maxLines = 1).size.width <= room }
}

/**
 * The dock: Pages (the thumbnails), Highlight (on until tapped again), Draw (the pill), Sign (the
 * signatures) and Add (a note, a text box, a picture, a stamp, pages from the camera). [tool] is what's on.
 */
@Composable
internal fun Dock(tool: Int, adding: Boolean, onAdding: (Boolean) -> Unit, onPages: () -> Unit, onTool: (Int) -> Unit, onSign: () -> Unit, onImage: () -> Unit, onStamps: () -> Unit, onStamp: () -> Unit, onScan: () -> Unit, modifier: Modifier) {
    val t = LocalTokens.current
    // The dock spans the window: its names fit its cells, or it's icons only.
    val names = listOf(stringResource(R.string.pages), stringResource(R.string.highlight), stringResource(R.string.draw), stringResource(R.string.sign), stringResource(R.string.add))
    val window = with(LocalDensity.current) { LocalWindowInfo.current.containerSize.width.toDp() }
    val named = labelsFit(names, min(window, 560.dp))
    Column(modifier.fillMaxWidth().background(t.bgBase)) {
        HorizontalDivider(color = t.border, thickness = 1.dp)
        Row(Modifier.fillMaxWidth().height(DOCK).widthIn(max = 560.dp).align(Alignment.CenterHorizontally).padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            Place(R.drawable.ic_r_pages, names[0], false, Role.Button, named = named, onClick = onPages)
            Place(R.drawable.ic_r_highlight, names[1], tool == ON_HIGHLIGHT, Role.Switch, named = named) { onTool(if (tool == ON_HIGHLIGHT) ON_NONE else ON_HIGHLIGHT) }
            Place(R.drawable.ic_r_draw, names[2], tool == ON_DRAW, Role.Switch, named = named) { onTool(ON_DRAW) }
            Place(R.drawable.ic_r_sign, names[3], false, Role.Button, named = named, onClick = onSign)
            Box(Modifier.weight(1f)) {
                Row { Place(R.drawable.ic_r_add, names[4], tool == ON_NOTE || tool == ON_TEXT_BOX || adding, Role.Button, named = named) { onAdding(true) } }
                Box(Modifier.align(Alignment.TopEnd)) {
                    Menu(adding, onDismissRequest = { onAdding(false) }) {
                        val item: @Composable (Int, Int, () -> Unit) -> Unit = { icon, label, f ->
                            DropdownMenuItem(text = { Text(stringResource(label)) }, leadingIcon = { Icon(painterResource(icon), null, Modifier.size(22.dp)) }, onClick = {
                                onAdding(false)
                                f()
                            })
                        }
                        item(R.drawable.ic_r_note, R.string.note) { onTool(ON_NOTE) }
                        item(R.drawable.ic_r_text_box, R.string.text_box) { onTool(ON_TEXT_BOX) }
                        item(R.drawable.ic_r_image, R.string.image, onImage)
                        item(R.drawable.ic_r_stamp, R.string.stamps, onStamps)
                        item(R.drawable.ic_r_watermark, R.string.watermark, onStamp)
                        item(R.drawable.ic_r_scan, R.string.scan_pages, onScan)
                    }
                }
            }
        }
    }
}

/**
 * The tools in a wide window's top bar, in place of the dock (the toolbar design's tablet row,
 * the desktop's default tools): Highlight ▾, Note, Draw ▾, Text box, Sign; with [labels] their
 * names beside their icons (dropped where the bar is narrow). A tool on is lit, a tap turns it
 * off; Highlight's ▾ picks its style and colour, Draw's its tool and colour, each turning it on.
 */
@Composable
internal fun ToolRow(
    mode: Int, labels: Boolean, markKind: Int, markColour: Int, drawTool: Int, drawColour: Int,
    onMode: (Int) -> Unit, onMark: (kind: Int, colour: Int) -> Unit, onDraw: (tool: Int, colour: Int) -> Unit, onSign: () -> Unit,
) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        val toggle: (Int) -> Unit = { m -> onMode(if (mode == m) ON_NONE else m) }
        RowTool(R.drawable.ic_r_highlight, stringResource(R.string.highlight), mode == ON_HIGHLIGHT, labels) { toggle(ON_HIGHLIGHT) }
        ToolMenu(stringResource(R.string.highlight)) { close ->
            for ((kind, label) in listOf(Edit.HIGHLIGHT to R.string.highlight, Edit.UNDERLINE to R.string.underline, Edit.STRIKE to R.string.strike_through)) {
                Checked(stringResource(label), kind == markKind) {
                    close()
                    // A colour picked stays; else the mark's own (yellow for a highlight, red for a line, as the selection menu's).
                    onMark(kind, if (markColour == markDefault(markKind)) markDefault(kind) else markColour)
                }
            }
            Colours(markColour) { c ->
                close()
                onMark(markKind, c)
            }
        }
        RowTool(R.drawable.ic_r_note, stringResource(R.string.note), mode == ON_NOTE, labels) { toggle(ON_NOTE) }
        RowTool(R.drawable.ic_r_draw, stringResource(R.string.draw), mode == ON_DRAW, labels) { toggle(ON_DRAW) }
        ToolMenu(stringResource(R.string.draw)) { close ->
            for ((id, _, label) in DRAW_TOOLS) {
                Checked(stringResource(label), id == drawTool) {
                    close()
                    onDraw(id, drawColour)
                }
            }
            Colours(drawColour) { c ->
                close()
                onDraw(drawTool, c)
            }
        }
        RowTool(R.drawable.ic_r_text_box, stringResource(R.string.text_box), mode == ON_TEXT_BOX, labels) { toggle(ON_TEXT_BOX) }
        RowTool(R.drawable.ic_r_sign, stringResource(R.string.sign), false, labels, toggle = false, onClick = onSign)
    }
}

/** A mark's colour until another is picked: yellow for a highlight, red for an underline or a strike. */
private fun markDefault(kind: Int) = if (kind == Edit.HIGHLIGHT) YELLOW else RED

/** A tool in the row: its icon (and name), lit while it's on. */
@Composable
private fun RowTool(icon: Int, label: String, on: Boolean, labels: Boolean, toggle: Boolean = true, onClick: () -> Unit) {
    val t = LocalTokens.current
    // The pill, 40 high, in a target of at least 48 x 48; a tool that stays on is a switch, Sign a button.
    val act = if (toggle) Modifier.toggleable(on, role = Role.Switch) { onClick() } else Modifier.clickable(role = Role.Button, onClick = onClick)
    Box(Modifier.sizeIn(minWidth = 48.dp, minHeight = 48.dp).clip(RoundedCornerShape(24.dp)).then(act).semantics { contentDescription = label }, contentAlignment = Alignment.Center) {
        Row(
            Modifier.height(40.dp).clip(RoundedCornerShape(20.dp)).background(if (on) t.layer03 else Color.Transparent).padding(horizontal = if (labels) 12.dp else 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            // On, in the theme's accent (DESIGN.md: it marks the active tool), Black and white's ink.
            Icon(painterResource(icon), null, Modifier.size(20.dp), tint = if (on) t.active else t.icon)
            if (labels) {
                Spacer(Modifier.width(6.dp))
                Text(label, Modifier.clearAndSetSemantics {}, color = if (on) t.active else t.text, fontSize = 14.sp, fontWeight = FontWeight.Medium, maxLines = 1)
            }
        }
    }
}

/** A tool's ▾: its options in a menu ("Highlight options" to a screen reader). */
@Composable
private fun ToolMenu(name: String, items: @Composable ColumnScope.(close: () -> Unit) -> Unit) {
    val t = LocalTokens.current
    var open by remember { mutableStateOf(false) }
    val label = stringResource(R.string.tool_options, name)
    Box {
        // Its target 48 x 48 (the chevron drawn as before, in the middle).
        Box(Modifier.size(48.dp).clip(RoundedCornerShape(24.dp)).clickable(role = Role.Button) { open = true }.semantics { contentDescription = label }, contentAlignment = Alignment.Center) {
            Icon(painterResource(R.drawable.ic_chevron_down), null, Modifier.size(16.dp), tint = t.icon)
        }
        Menu(open, onDismissRequest = { open = false }) { items { open = false } }
    }
}

/** A menu's choice, a check by the one in use. */
@Composable
private fun Checked(text: String, on: Boolean, onClick: () -> Unit) {
    DropdownMenuItem(
        text = { Text(text) },
        leadingIcon = { Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) { if (on) Icon(painterResource(R.drawable.ic_r_check), null, Modifier.size(18.dp)) } },
        onClick = onClick,
    )
}

/** The colours under a rule, the one in use ringed. */
@Composable
private fun ColumnScope.Colours(current: Int, onColour: (Int) -> Unit) {
    val t = LocalTokens.current
    HorizontalDivider(Modifier.padding(vertical = 4.dp), color = t.border, thickness = 1.dp)
    SWATCHES.forEachIndexed { i, s ->
        DropdownMenuItem(text = { Text(stringResource(s.name)) }, leadingIcon = { Chip(s.color, 18, i == current) }, onClick = { onColour(i) })
    }
}

/**
 * What the Pages sheet's selection can do, each one step to undo (Extract changes nothing: it
 * writes a new file): [rotate] by degrees clockwise (90, or -90 for Rotate left), [duplicate] each
 * page a copy right after it, [reorder] the pages in a new order (a drag). And what its + puts into
 * a gap: [insertBlank] a page after the one given, [insertFile] a PDF's pages after it (picked first), [scan] the
 * scanner's pages after it.
 */
internal class PageActions(
    val rotate: (List<Int>, Int) -> Unit, val extract: (List<Int>) -> Unit, val delete: (List<Int>) -> Unit,
    val duplicate: (List<Int>) -> Unit, val reorder: (List<Int>) -> Unit, val insertBlank: (after: Int) -> Unit,
    val insertFile: (after: Int) -> Unit, val scan: (after: Int) -> Unit,
)

/**
 * The Pages sheet's Select mode, kept by the reader (the sheet comes and goes; the dock's Stamp and
 * the outline read and set it): [on] while selecting, [picked] the pages picked (0-based), [gap]
 * the page an insert goes after while its menu or the scanner is open (its line drawn), else -1.
 */
internal class PagePicks {
    var on by mutableStateOf(false)
    var picked by mutableStateOf(emptySet<Int>())
    var gap by mutableIntStateOf(-1)

    /** Select mode with [pages] picked (a long press, an outline section). */
    fun start(pages: Set<Int>) {
        on = true
        picked = pages
    }

    fun end() {
        on = false
        picked = emptySet()
    }

    /** The picked pages, in order, or null with none (Stamp's "All pages" alone). */
    fun list(): List<Int>? = if (on && picked.isNotEmpty()) picked.sorted() else null

    /** Where an insert goes: after the last picked page, else after the page in view. */
    fun after(current: Int): Int = list()?.last() ?: current

    companion object {
        val Saver = listSaver<PagePicks, Int>(save = { listOf(if (it.on) 1 else 0) + it.picked.sorted() }, restore = { s -> PagePicks().apply { on = s[0] == 1; picked = s.drop(1).toSet() } })
    }
}

/**
 * The page order after the pages [moving] (sorted) are dropped on page [onto] of [count]: they go
 * together, in their order, before it when it was ahead of [from] (the page held), else after it, as
 * one page dragged takes the other's place. Null when [onto] is one of them (nothing moves).
 */
internal fun movedOrder(count: Int, moving: List<Int>, from: Int, onto: Int): List<Int>? {
    if (onto in moving) return null
    val rest = (0 until count).filter { it !in moving }.toMutableList()
    rest.addAll(rest.indexOf(onto) + if (onto > from) 1 else 0, moving)
    return rest
}

/**
 * Under the Pages sheet's grid while pages are picked: Rotate, Extract, Delete in red (not when every
 * page is picked: one has to stay), and More with the rest (Rotate left, Duplicate pages). Inserts
 * are the sheet's +, Stamp is Add's: the bar holds only what acts on the picked pages.
 */
@Composable
internal fun PageBar(all: Boolean, onRotate: () -> Unit, onExtract: () -> Unit, onDelete: () -> Unit, onRotateLeft: () -> Unit, onDuplicate: () -> Unit) {
    val t = LocalTokens.current
    var more by remember { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().background(t.bgBase)) {
        HorizontalDivider(color = t.border, thickness = 1.dp)
        Row(Modifier.fillMaxWidth().height(DOCK).padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            Place(R.drawable.ic_r_rotate_right, stringResource(R.string.rotate), false, Role.Button, onClick = onRotate)
            Place(R.drawable.ic_r_extract, stringResource(R.string.extract), false, Role.Button, onClick = onExtract)
            if (!all) Place(R.drawable.ic_r_delete, stringResource(R.string.delete), false, Role.Button, tint = t.danger, onClick = onDelete)
            Box(Modifier.weight(1f)) {
                Row { Place(R.drawable.ic_r_more_horiz, stringResource(R.string.more), more, Role.Button) { more = true } }
                Box(Modifier.align(Alignment.TopEnd)) {
                    Menu(more, onDismissRequest = { more = false }) {
                        val item: @Composable (Int, Int, () -> Unit) -> Unit = { icon, label, f ->
                            DropdownMenuItem(text = { Text(stringResource(label)) }, leadingIcon = { Icon(painterResource(icon), null, Modifier.size(22.dp)) }, onClick = {
                                more = false
                                f()
                            })
                        }
                        item(R.drawable.ic_r_rotate_left, R.string.rotate_left, onRotateLeft)
                        item(R.drawable.ic_r_duplicate, R.string.duplicate_pages, onDuplicate)
                    }
                }
            }
        }
    }
}

/** "Rome, pages 2–3, 5": the pages (0-based) as the people reading them count, runs joined. */
internal fun pageRuns(pages: List<Int>): String {
    val s = pages.sorted().map { it + 1 }
    val runs = ArrayList<String>()
    var i = 0
    while (i < s.size) {
        var j = i
        while (j + 1 < s.size && s[j + 1] == s[j] + 1) j++
        runs += if (j > i) "${s[i]}–${s[j]}" else "${s[i]}"
        i = j + 1
    }
    return runs.joinToString(", ")
}

/** Drawing's pill over the dock's place: Pen, Rectangle, Arrow, the colour, Undo, and Done (the dock back). */
@Composable
internal fun DrawPill(tool: Int, colour: Int, canUndo: Boolean, onTool: (Int) -> Unit, onColour: (Int) -> Unit, onUndo: () -> Unit, onDone: () -> Unit, modifier: Modifier) {
    val t = LocalTokens.current
    var colours by remember { mutableStateOf(false) }
    val names = DRAW_TOOLS.map { stringResource(it.third) } + listOf(stringResource(R.string.colour), stringResource(R.string.undo))
    val done = stringResource(R.string.done)
    BoxWithConstraints(modifier.widthIn(max = 480.dp).fillMaxWidth()) {
        // Its names, all one size, when each fits its cell (the pill's width less its insets and Done): the dock's 12, else
        // down to 10 (as iOS's words shrink to fit); else icons only.
        val measurer = rememberTextMeasurer()
        val style = LocalTextStyle.current
        val words = with(LocalDensity.current) {
            val cells = (maxWidth - PILL_INSET * 2 - 40.dp).roundToPx() - measurer.measure(done, style.merge(fontSize = 15.sp, fontWeight = FontWeight.Medium)).size.width
            listOf(LABEL, 11.sp, 10.sp).firstOrNull { size -> names.all { measurer.measure(it, style.merge(fontSize = size, fontWeight = FontWeight.SemiBold), maxLines = 1).size.width <= cells / names.size - 8.dp.roundToPx() } }
        }
        val named = words != null
        val size = words ?: LABEL
        Pill(Modifier.fillMaxWidth(), item = PILL_TOOL) {
            for ((id, icon, label) in DRAW_TOOLS) PillTool(icon, stringResource(label), tool == id, Role.RadioButton, named, size) { onTool(id) }
            Box(Modifier.weight(1f).fillMaxHeight()) {
                Row {
                    PillTool(0, stringResource(R.string.colour), false, Role.Button, named, size, content = { Box(Modifier.size(20.dp).clip(CircleShape).background(SWATCHES[colour].color)) }) { colours = true }
                }
                Menu(colours, onDismissRequest = { colours = false }) {
                    SWATCHES.forEachIndexed { i, s ->
                        DropdownMenuItem(text = { Text(stringResource(s.name)) }, leadingIcon = { Chip(s.color, 18, i == colour) }, onClick = {
                            colours = false
                            onColour(i)
                        })
                    }
                }
            }
            // Undo only with something to undo (as iOS's); its place kept, so the tools don't move when it comes.
            Row(Modifier.weight(1f).fillMaxHeight().alpha(if (canUndo) 1f else 0f).then(if (canUndo) Modifier else Modifier.clearAndSetSemantics {})) {
                PillTool(R.drawable.ic_undo, stringResource(R.string.undo), false, Role.Button, named, size) { if (canUndo) onUndo() }
            }
            PillAction(done, onDone)
        }
    }
}

/**
 * A picture from the photo picker as a page takes it, with its size in pixels: a PNG, or a JPEG
 * that's upright, as it is; anything else (HEIC, WebP, a JPEG its camera turned) drawn upright, at
 * most [IMAGE_SIDE] pixels a side, as a JPEG (a PNG where it's see-through). Off the main thread.
 */
internal fun placeable(resolver: ContentResolver, uri: Uri): Triple<ByteArray, Int, Int>? {
    val bytes = resolver.openInputStream(uri)?.use { it.readBytes() } ?: return null
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
    val w = bounds.outWidth
    val h = bounds.outHeight
    val turn = if (bounds.outMimeType == "image/jpeg") ExifInterface(ByteArrayInputStream(bytes)).getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL) else ExifInterface.ORIENTATION_NORMAL
    val asIs = (bounds.outMimeType == "image/png" || bounds.outMimeType == "image/jpeg") && turn <= ExifInterface.ORIENTATION_NORMAL
    if (asIs && w > 0 && h > 0 && max(w, h) <= IMAGE_SIDE) return Triple(bytes, w, h)
    val bmp = ImageDecoder.decodeBitmap(ImageDecoder.createSource(ByteBuffer.wrap(bytes))) { d, info, _ ->
        val s = min(1f, IMAGE_SIDE.toFloat() / max(info.size.width, info.size.height))
        if (s < 1f) d.setTargetSize((info.size.width * s).roundToInt().coerceAtLeast(1), (info.size.height * s).roundToInt().coerceAtLeast(1))
        d.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
    }
    val out = ByteArrayOutputStream()
    bmp.compress(if (bmp.hasAlpha()) Bitmap.CompressFormat.PNG else Bitmap.CompressFormat.JPEG, 90, out)
    return Triple(out.toByteArray(), bmp.width, bmp.height)
}

/** A picture's longest side, in pixels, when it's drawn anew for a page (about 300 to the inch across half a page). */
private const val IMAGE_SIDE = 2400

/**
 * A line of help or a confirmation near the top of the pages (Highlight's, a note's place; Saved to your stamps), said once
 * to a screen reader: neutral, on the base surface with its hairline as iOS's hint and every other pill (the theme colour is
 * for meaning, not for a passing word); its [time] draining along its foot in the accent, held while it's touched.
 */
@Composable
internal fun ToolHint(text: String, modifier: Modifier, time: Countdown?) {
    val t = LocalTokens.current
    // The line under its words: in as far as they are, a third of that off its foot.
    val drain = time?.let { Modifier.holding(it, keep = true).drain(it, t.accent, inset = 16.dp) } ?: Modifier
    Box(
        modifier.heightIn(min = 36.dp).clip(CAPSULE).background(t.bgBase).border(1.dp, t.border, CAPSULE).then(drain).semantics { liveRegion = LiveRegionMode.Polite }.padding(horizontal = 16.dp, vertical = 8.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, color = t.text, fontSize = 14.sp, fontWeight = FontWeight.Medium)
    }
}