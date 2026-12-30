package reader.app

import android.graphics.Matrix
import android.text.format.Formatter
import android.view.HapticFeedbackConstants
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectDragGesturesAfterLongPress
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathFillType
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.compose.ui.zIndex
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlin.math.atan2
import kotlin.math.min
import kotlin.math.roundToInt
import reader.app.ui.DarkTokens
import reader.app.ui.Inter
import reader.app.ui.LocalTokens
import reader.app.ui.Menu
import reader.app.ui.Tokens
import reader.app.ui.rememberOpenSheet
import reader.app.ui.fadedVerticalScroll
import reader.app.ui.horizontalEdgeFade
import reader.app.ui.scrollEdgeFade

// The scan's review and a page's corners (the scanner design, 2026-11-29). Rune's tokens only; the
// only colour is the photo. Everything is complete on its first frame and holds still while a page
// is made anew: sizes keep their last value, the preview its box and its last picture.

private fun style(size: TextUnit, weight: FontWeight, color: Color, tnum: Boolean = false) =
    TextStyle(fontFamily = Inter, fontSize = size, fontWeight = weight, color = color, fontFeatureSettings = if (tnum) "tnum" else null)

/** Whether these are the dark tokens (a few looks differ: rings for shadows). */
private val Tokens.dark get() = this === DarkTokens

/**
 * The review over the camera: the pages (a tap picks one, a long press drags it), the picked page
 * in a fixed box (a tap moves its corners), what can be done to it, its colour mode with the size
 * each mode makes of it, and the one thing the scan is for. A sheet on a phone, a dialog of three
 * columns on a tablet.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ReviewSheet(model: ScanModel, primary: String, error: String?, saving: Boolean, onKeepScanning: () -> Unit, onCrop: (Int) -> Unit, onBrush: (Int) -> Unit, onRetake: (Int) -> Unit, onPrimary: () -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    val pages by model.pages.collectAsStateWithLifecycle()
    var selected by remember { mutableIntStateOf(pages.lastIndex.coerceAtLeast(0)) }
    if (selected > pages.lastIndex) selected = pages.lastIndex.coerceAtLeast(0)
    if (pages.isEmpty()) return
    val r = Review(model, pages, selected, { selected = it }, primary, error, saving, onKeepScanning, onCrop, onBrush, onRetake, onPrimary)
    val window = with(LocalDensity.current) { LocalWindowInfo.current.containerSize.let { it.width.toDp() to it.height.toDp() } }
    if (window.first >= 600.dp && window.second >= 480.dp) {
        Dialog(onDismissRequest = onDismiss, properties = DialogProperties(usePlatformDefaultWidth = false)) {
            (LocalView.current.parent as? DialogWindowProvider)?.window?.setDimAmount(0.45f)
            Column(Modifier.widthIn(max = 880.dp).fillMaxWidth(0.92f).heightIn(max = 700.dp).fillMaxHeight(0.9f).clip(RoundedCornerShape(28.dp)).background(t.bgBase)) {
                r.Header()
                Row(Modifier.weight(1f)) {
                    r.Strip(vertical = true, Modifier.width(112.dp).fillMaxHeight())
                    Box(Modifier.width(1.dp).fillMaxHeight().background(t.border))
                    Box(Modifier.weight(1f).fillMaxHeight().padding(16.dp), contentAlignment = Alignment.Center) {
                        r.Preview(Modifier.widthIn(max = 390.dp).heightIn(max = 518.dp).aspectRatio(390f / 518f, matchHeightConstraintsFirst = true))
                    }
                    Column(Modifier.width(300.dp).fillMaxHeight().fadedVerticalScroll().padding(start = 20.dp, end = 20.dp, top = 8.dp, bottom = 24.dp)) {
                        r.Actions(rows = true)
                        Spacer(Modifier.height(10.dp))
                        r.ModeControl()
                        Spacer(Modifier.height(16.dp))
                        r.Save()
                    }
                }
            }
        }
    } else {
        ModalBottomSheet(
            onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, scrimColor = Color.Black.copy(alpha = 0.45f),
            shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
            dragHandle = { Box(Modifier.padding(top = 10.dp, bottom = 6.dp).size(32.dp, 4.dp).clip(RoundedCornerShape(2.dp)).background(t.borderStrong)) },
        ) {
            BoxWithConstraints(Modifier.fillMaxWidth()) {
                val previewHeight = minOf(maxWidth * 4f / 3f, maxHeight * 0.36f).coerceAtLeast(120.dp)
                Column(Modifier.fillMaxWidth().fadedVerticalScroll().windowInsetsPadding(WindowInsets.navigationBars)) {
                    r.Header()
                    r.Strip(vertical = false, Modifier.fillMaxWidth())
                    Box(Modifier.fillMaxWidth().padding(vertical = 12.dp), contentAlignment = Alignment.Center) {
                        r.Preview(Modifier.height(previewHeight).aspectRatio(3f / 4f, matchHeightConstraintsFirst = true))
                    }
                    r.ThumbBanner()
                    r.Actions(rows = false)
                    Spacer(Modifier.height(8.dp))
                    Box(Modifier.padding(start = 20.dp, end = 20.dp, bottom = 14.dp)) { r.ModeControl() }
                    Box(Modifier.padding(horizontal = 20.dp)) { r.Save() }
                    Spacer(Modifier.height(40.dp))
                }
            }
        }
    }
}

/** The review's parts, laid out by the phone's sheet or the tablet's dialog. */
private class Review(
    val model: ScanModel, val pages: List<ScanPage>, val selected: Int, val select: (Int) -> Unit, val primary: String, val error: String?, val saving: Boolean,
    val onKeepScanning: () -> Unit, val onCrop: (Int) -> Unit, val onBrush: (Int) -> Unit, val onRetake: (Int) -> Unit, val onPrimary: () -> Unit,
) {
    @Composable
    fun ThumbBanner() {
        val hints by model.thumbHints.collectAsStateWithLifecycle()
        if (page !in hints) return
        val t = LocalTokens.current
        val shape = RoundedCornerShape(10.dp)
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 4.dp).clip(shape)
                .background(Color(0xFFF59E0B).copy(alpha = if (t.dark) 0.18f else 0.12f))
                .border(0.5.dp, Color(0xFFD97706).copy(alpha = 0.45f), shape)
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(stringResource(R.string.thumb_over_text), Modifier.weight(1f), style = style(13.sp, FontWeight.Medium, t.text))
            Spacer(Modifier.width(8.dp))
            Box(
                Modifier.clip(RoundedCornerShape(7.dp)).background(t.contrast).clickable(role = Role.Button) { onRetake(selected) }
                    .padding(horizontal = 12.dp, vertical = 5.dp),
            ) {
                Text(stringResource(R.string.retake), style = style(12.sp, FontWeight.SemiBold, t.onContrast))
            }
        }
    }
    val page get() = pages[selected]

    /** "N pages", the scan's size (as last known while a page is made) or what failed; Keep scanning. */
    @Composable
    fun Header() {
        val t = LocalTokens.current
        val c = LocalContext.current
        val sizes by model.sizes.collectAsStateWithLifecycle()
        val total = pages.map { sizes[it]?.get(it.mode) }
        var size by remember { mutableStateOf("") }
        // Pages text recognition's models didn't come for (offline): not searchable once saved, said here until they're read.
        val unread by model.unread.collectAsStateWithLifecycle()
        val unsearchable = unread.any { it in pages }
        val getting by OcrFetch.percent.collectAsStateWithLifecycle()
        if (total.all { it != null }) {
            val bytes = Formatter.formatShortFileSize(c, total.sumOf { it ?: 0L })
            size = stringResource(if (unsearchable) R.string.scan_size_unsearchable else R.string.scan_size, bytes)
        }
        Column(Modifier.fillMaxWidth().padding(start = 20.dp, end = 20.dp, top = 10.dp, bottom = 14.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text(pluralStringResource(R.plurals.page_count, pages.size, pages.size), style = style(22.sp, FontWeight.Normal, t.text, tnum = true))
                    Text(error ?: getting?.let { stringResource(R.string.getting_ocr, it) } ?: size, style = style(13.sp, FontWeight.Normal, if (error != null) t.danger else t.textMuted, tnum = true), minLines = 1, maxLines = 2)
                }
                NeutralButton(stringResource(R.string.keep_scanning), R.drawable.ic_r_photo_camera, Modifier.heightIn(min = 48.dp), radius = 10.dp, onClick = onKeepScanning)
            }
            if (unsearchable && getting == null) {
                Row(Modifier.padding(top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(stringResource(R.string.scan_unread), Modifier.weight(1f).semantics { liveRegion = LiveRegionMode.Polite }, style = style(13.sp, FontWeight.Normal, t.text))
                    TextButton(onClick = model::readAgain, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.try_again), color = t.text) }
                }
            }
        }
    }

    /** The pages, 12 apart: the current one outlined in the text colour; a long press drags one to another place. */
    @Composable
    fun Strip(vertical: Boolean, modifier: Modifier) {
        val t = LocalTokens.current
        val c = LocalContext.current
        val sizes by model.sizes.collectAsStateWithLifecycle()
        val thumbs by model.thumbs.collectAsStateWithLifecycle()
        val view = LocalView.current
        val density = LocalDensity.current
        val w = if (vertical) 64.dp else 54.dp
        val h = if (vertical) 83.dp else 70.dp
        val gap = if (vertical) 14.dp else 12.dp
        // A thumbnail's place: its frame (2 outline, 3 offset) and number for a column, its width for a row.
        val step = with(density) { ((if (vertical) h + 10.dp + 17.dp else w + 10.dp) + gap - 10.dp).toPx() }
        var dragging by remember { mutableIntStateOf(-1) }
        var moved by remember { mutableFloatStateOf(0f) }
        val item: @Composable (Int, ScanPage) -> Unit = { i, p ->
            val size = sizes[p]?.get(p.mode)?.let { Formatter.formatShortFileSize(c, it) }
            val name = if (size != null) stringResource(R.string.scanned_page, i + 1, size) else stringResource(R.string.page, i + 1)
            val on = i == selected
            Column(
                Modifier.zIndex(if (dragging == i) 1f else 0f)
                    .graphicsLayer {
                        if (dragging == i) {
                            if (vertical) translationY = moved else translationX = moved
                        }
                    }
                    .pointerInput(i, pages.size) {
                        detectDragGesturesAfterLongPress(
                            onDragStart = {
                                dragging = i
                                moved = 0f
                                Feedback.haptic(view, HapticFeedbackConstants.LONG_PRESS)
                            },
                            onDragEnd = {
                                val to = (i + (moved / step).roundToInt()).coerceIn(0, pages.lastIndex)
                                if (to != i) {
                                    model.move(i, to)
                                    Feedback.dropped(view)
                                    if (selected == i) select(to)
                                }
                                dragging = -1
                                moved = 0f
                            },
                            onDragCancel = {
                                dragging = -1
                                moved = 0f
                            },
                        ) { change, d ->
                            change.consume()
                            moved += if (vertical) d.y else d.x
                        }
                    }
                    .clickable(role = Role.Tab) { select(i) }.semantics(mergeDescendants = true) { contentDescription = name },
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Box(Modifier.size(w + 10.dp, h + 10.dp), contentAlignment = Alignment.Center) {
                    if (on) Box(Modifier.fillMaxSize().border(2.dp, t.text, RoundedCornerShape(5.dp)))
                    Box(Modifier.size(w, h).background(Color.White).border(0.5.dp, t.border)) {
                        thumbs[p]?.let { Image(it, null, Modifier.fillMaxSize(), contentScale = ContentScale.Fit) }
                    }
                }
                Spacer(Modifier.height(1.dp))
                Text((i + 1).toString(), style = style(12.sp, if (on) FontWeight.Bold else FontWeight.Normal, if (on) t.text else t.textFaint, tnum = true))
            }
        }
        if (vertical) {
            val scroll = rememberLazyListState()
            LazyColumn(modifier.scrollEdgeFade(scroll), state = scroll, contentPadding = PaddingValues(vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(gap - 10.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                itemsIndexed(pages, key = { _, p -> p.photo }) { i, p -> item(i, p) }
            }
        } else {
            val scroll = rememberLazyListState()
            LazyRow(modifier.horizontalEdgeFade(scroll), state = scroll, contentPadding = PaddingValues(horizontal = 15.dp), horizontalArrangement = Arrangement.spacedBy(gap - 10.dp)) {
                itemsIndexed(pages, key = { _, p -> p.photo }) { i, p -> item(i, p) }
            }
        }
    }

    /** The picked page in its fixed box (fitted, its edge drawn), Straightening... while it's made; a tap moves its corners. */
    @Composable
    fun Preview(modifier: Modifier) {
        val t = LocalTokens.current
        val thumbs by model.thumbs.collectAsStateWithLifecycle()
        val large by model.large.collectAsStateWithLifecycle()
        val making by model.making.collectAsStateWithLifecycle()
        val page = this.page
        LaunchedEffect(page) { model.show(page) }
        Box(modifier.clickable(role = Role.Button) { onCrop(selected) }, contentAlignment = Alignment.Center) {
            // Large once it's made; meanwhile its small look, in the same place.
            (large?.takeIf { it.first == page }?.second ?: thumbs[page])?.let { img ->
                val edge = Modifier.aspectRatio(img.width.toFloat() / img.height)
                Image(
                    img, stringResource(R.string.page, selected + 1), contentScale = ContentScale.Fit,
                    modifier = if (t.dark) edge.border(0.5.dp, Color.White.copy(alpha = 0.12f))
                    else edge.shadow(6.dp, ambientColor = Color.Black.copy(alpha = 0.14f), spotColor = Color.Black.copy(alpha = 0.14f)).border(0.5.dp, Color.Black.copy(alpha = 0.18f)),
                )
            }
            if (page in making) Straightening(Modifier.align(Alignment.BottomEnd).padding(10.dp))
        }
    }

    /** Crop, Rotate, Retake and More: plain buttons in a row (a phone) or rows (a tablet); Delete page last in More. */
    @Composable
    fun Actions(rows: Boolean) {
        var more by remember { mutableStateOf(false) }
        val items: @Composable (Modifier) -> Unit = { m ->
            ActionButton(R.drawable.ic_r_crop, stringResource(R.string.crop), rows, m) { onCrop(selected) }
            ActionButton(R.drawable.ic_r_rotate_right, stringResource(R.string.rotate), rows, m) { model.change(selected, page.with(turn = (page.turn + 1) % 4)) }
            ActionButton(R.drawable.ic_r_photo_camera, stringResource(R.string.retake), rows, m) { onRetake(selected) }
            // The menu under More, from its start (its end, where there isn't room).
            Box(m) {
                ActionButton(R.drawable.ic_r_more_horiz, stringResource(R.string.more), rows, Modifier.fillMaxWidth()) { more = true }
                Menu(more, onDismissRequest = { more = false }) { PageMenu { more = false } }
            }
        }
        if (rows) Column(Modifier.fillMaxWidth()) { items(Modifier.fillMaxWidth()) }
        else Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(5.dp)) { items(Modifier.weight(1f)) }
    }

    /** Move left, Move right (where the page can go), then Delete page in red, last. */
    @Composable
    fun ColumnScope.PageMenu(close: () -> Unit) {
        val t = LocalTokens.current
        val i = selected
        if (i > 0) DropdownMenuItem(
            text = { Text(stringResource(R.string.move_left)) }, leadingIcon = { Icon(painterResource(R.drawable.ic_r_chevron_left), null, Modifier.size(20.dp)) },
            onClick = {
                close()
                model.move(i, i - 1)
                select(i - 1)
            },
        )
        if (i < pages.lastIndex) DropdownMenuItem(
            text = { Text(stringResource(R.string.move_right)) }, leadingIcon = { Icon(painterResource(R.drawable.ic_r_chevron_right), null, Modifier.size(20.dp)) },
            onClick = {
                close()
                model.move(i, i + 1)
                select(i + 1)
            },
        )
        DropdownMenuItem(
            text = { Text(stringResource(R.string.clean_margin)) }, leadingIcon = { Icon(painterResource(R.drawable.ic_r_crop), null, Modifier.size(20.dp)) },
            onClick = {
                close()
                onBrush(i)
            },
        )
        HorizontalDivider(Modifier.padding(vertical = 4.dp), thickness = 1.dp, color = t.border)
        DropdownMenuItem(
            text = { Text(stringResource(R.string.delete_page), color = t.danger) }, leadingIcon = { Icon(painterResource(R.drawable.ic_r_delete), null, Modifier.size(20.dp), tint = t.danger) },
            onClick = {
                close()
                model.delete(i)
            },
        )
    }

    @Composable
    fun ModeControl() {
        val sizes by model.sizes.collectAsStateWithLifecycle()
        Modes(page.mode, sizes[page], withSizes = true) { model.change(selected, page.with(mode = it)) }
    }

    /** The scan's one main action: the contrast fill, 52 tall; while saving it waits, a spinner in its place, its width kept. */
    @Composable
    fun Save() {
        val t = LocalTokens.current
        val shape = RoundedCornerShape(12.dp)
        Box(
            Modifier.fillMaxWidth().heightIn(min = 52.dp).clip(shape).background(t.contrast)
                .drawBehind { if (t.dark) drawLine(Color.White.copy(alpha = 0.12f), Offset(12.dp.toPx(), 0.25.dp.toPx()), Offset(size.width - 12.dp.toPx(), 0.25.dp.toPx()), 0.5.dp.toPx()) }
                .clickable(role = Role.Button, onClick = onPrimary),
            contentAlignment = Alignment.Center,
        ) {
            if (saving) CircularProgressIndicator(Modifier.size(20.dp), color = t.onContrast, strokeWidth = 2.dp)
            else Text(primary, Modifier.padding(horizontal = 16.dp), style = style(15.sp, FontWeight.Medium, t.onContrast), maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
        }
    }
}

/** Over a page being made: a spinner and Straightening... in a dark chip (28 tall). */
@Composable
private fun Straightening(modifier: Modifier) {
    Row(modifier.height(28.dp).clip(RoundedCornerShape(14.dp)).background(Color.Black.copy(alpha = 0.6f)).padding(horizontal = 10.dp), verticalAlignment = Alignment.CenterVertically) {
        CircularProgressIndicator(Modifier.size(14.dp), color = Color.White, strokeWidth = 1.5.dp)
        Spacer(Modifier.width(6.dp))
        Text(stringResource(R.string.straightening), style = style(12.5.sp, FontWeight.SemiBold, Color.White))
    }
}

/** A page's action: no border or fill, layer02 while pressed only (76x56 in a row; a 44-tall row on a tablet). */
@Composable
private fun ActionButton(icon: Int, label: String, row: Boolean, modifier: Modifier, onClick: () -> Unit) {
    val t = LocalTokens.current
    val press = remember { MutableInteractionSource() }
    val pressed by press.collectIsPressedAsState()
    val shape = RoundedCornerShape(if (row) 10.dp else 12.dp)
    val base = modifier.clip(shape).background(if (pressed) t.layer02 else Color.Transparent).clickable(interactionSource = press, indication = null, role = Role.Button, onClick = onClick)
    if (row) {
        Row(base.heightIn(min = 48.dp).padding(horizontal = 10.dp), verticalAlignment = Alignment.CenterVertically) {
            Icon(painterResource(icon), null, Modifier.size(22.dp), tint = t.icon)
            Spacer(Modifier.width(12.dp))
            Text(label, style = style(15.sp, FontWeight.Normal, t.text), maxLines = 1)
        }
    } else {
        Column(base.fillMaxWidth().heightIn(min = 56.dp), verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally) {
            Icon(painterResource(icon), null, Modifier.size(22.dp), tint = t.icon)
            Spacer(Modifier.height(3.dp))
            Text(label, style = style(12.sp, FontWeight.Medium, t.text), maxLines = 1, overflow = TextOverflow.Ellipsis, autoSize = TextAutoSize.StepBased(minFontSize = 8.sp, maxFontSize = 12.sp))
        }
    }
}

/** Rune's neutral raised button: its fill, a 0.5 ring, a soft shadow (and a top edge in dark), an icon and words. */
@Composable
internal fun NeutralButton(text: String, icon: Int?, modifier: Modifier, radius: Dp = 12.dp, onClick: () -> Unit) {
    val t = LocalTokens.current
    val shape = RoundedCornerShape(radius)
    val press = remember { MutableInteractionSource() }
    val pressed by press.collectIsPressedAsState()
    Row(
        modifier.shadow(1.dp, shape, ambientColor = t.buttonNeutralShadow, spotColor = t.buttonNeutralShadow).clip(shape)
            .background(t.buttonNeutral).background(if (pressed) t.layer02.copy(alpha = 0.6f) else Color.Transparent).border(0.5.dp, t.buttonNeutralRing, shape)
            .drawBehind { if (t.dark) drawLine(t.buttonNeutralTop, Offset(radius.toPx(), 0.25.dp.toPx()), Offset(size.width - radius.toPx(), 0.25.dp.toPx()), 0.5.dp.toPx()) }
            .clickable(interactionSource = press, indication = null, role = Role.Button, onClick = onClick).padding(horizontal = 14.dp),
        horizontalArrangement = Arrangement.Center, verticalAlignment = Alignment.CenterVertically,
    ) {
        if (icon != null) {
            Icon(painterResource(icon), null, Modifier.size(18.dp), tint = t.icon)
            Spacer(Modifier.width(7.dp))
        }
        Text(text, style = style(14.sp, FontWeight.Medium, t.text), maxLines = 1)
    }
}

/**
 * Auto, Text or Colour: an outlined row of three (radius 14, borderStrong), the chosen one filled
 * layer03 with a check; each its label over its size (as last known while the page is made). A
 * radio group, Colour mode, for a screen reader.
 */
@Composable
internal fun Modes(mode: Int, sizes: LongArray?, withSizes: Boolean, onMode: (Int) -> Unit) {
    val c = LocalContext.current
    val t = LocalTokens.current
    val names = listOf(R.string.auto, R.string.text_mode, R.string.colour_mode)
    val shape = RoundedCornerShape(14.dp)
    val group = stringResource(R.string.colour_mode_label)
    Row(Modifier.fillMaxWidth().heightIn(min = if (withSizes) 54.dp else 48.dp).height(IntrinsicSize.Min).clip(shape).border(1.dp, t.borderStrong, shape).selectableGroup().semantics { contentDescription = group }) {
        for (m in 0..2) {
            if (m > 0) Box(Modifier.width(1.dp).fillMaxHeight().background(t.borderStrong))
            val on = m == mode
            val label = stringResource(names[m])
            val size = sizes?.let { Formatter.formatShortFileSize(c, it[m]) }
            Column(
                Modifier.weight(1f).fillMaxHeight().background(if (on) t.layer03 else Color.Transparent)
                    .selectable(selected = on, role = Role.RadioButton) { onMode(m) }
                    .semantics(mergeDescendants = true) { contentDescription = if (withSizes && size != null) "$label, $size" else label },
                verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Row(Modifier.clearAndSetSemantics {}, verticalAlignment = Alignment.CenterVertically) {
                    if (on) {
                        Icon(painterResource(R.drawable.ic_r_check), null, Modifier.size(15.dp), tint = t.text)
                        Spacer(Modifier.width(4.dp))
                    }
                    Text(label, style = style(14.sp, FontWeight.Medium, if (on) t.text else t.textMuted), maxLines = 1)
                }
                // Always its line, so nothing under it moves (empty until the page's sizes are first known).
                if (withSizes) Text(size ?: "", Modifier.clearAndSetSemantics {}, style = style(12.sp, FontWeight.Medium, if (on) t.textMuted else t.textFaint, tnum = true), maxLines = 1)
            }
        }
    }
}

/**
 * A page's corners, over its photo (a fixed 3:4 box under the top bar), the rest dimmed: four
 * corner handles and four edge handles (an edge moves whole), a 2x loupe beside the finger while a
 * corner moves. Close leaves the corners as they were; Reset goes back to the camera's; Done keeps them.
 */
@Composable
internal fun CornerEditor(model: ScanModel, index: Int, onDone: () -> Unit) {
    val pages by model.pages.collectAsStateWithLifecycle()
    val page = pages.getOrNull(index) ?: return onDone()
    var turn by remember(page) { mutableIntStateOf(page.turn) }
    var mode by remember(page) { mutableIntStateOf(page.mode) }
    // In the shown photo's terms (turned), so a handle follows the finger whatever the turn.
    var quad by remember(page) { mutableStateOf(turned(page.corners ?: WHOLE, page.turn)) }
    var photo by remember(page) { mutableStateOf<ImageBitmap?>(null) }
    LaunchedEffect(page) { photo = model.photo(page) }
    // The photo as shown (turned): drawn, and read by the loupe, as it is.
    val shown = remember(photo, turn) { photo?.let { turnedBitmap(it, turn) } }
    val density = LocalDensity.current
    // Every touch on it is its own: none reaches the camera under it (its shutter among them).
    Column(Modifier.fillMaxSize().background(Color.Black).pointerInput(Unit) { awaitEachGesture { awaitFirstDown(requireUnconsumed = false) } }.windowInsetsPadding(WindowInsets.safeDrawing)) {
        Row(Modifier.fillMaxWidth().height(48.dp).padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            GlassIcon(R.drawable.ic_r_close, stringResource(R.string.cancel), onClick = onDone)
            Text(stringResource(R.string.page, index + 1), Modifier.weight(1f), style = style(16.sp, FontWeight.Medium, Color.White).copy(textAlign = TextAlign.Center))
            GlassIcon(R.drawable.ic_r_rotate_right, stringResource(R.string.rotate)) {
                turn = (turn + 1) % 4
                quad = turned(quad, 1)
            }
        }
        Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.TopCenter) {
            BoxWithConstraints(Modifier.aspectRatio(3f / 4f, matchHeightConstraintsFirst = false)) {
                val box = with(density) { Size(maxWidth.toPx(), maxHeight.toPx()) }
                val img = shown
                // The photo fitted in the box.
                val at = img?.let {
                    val s = min(box.width / it.width, box.height / it.height)
                    val w = it.width * s
                    val h = it.height * s
                    Rect(Offset((box.width - w) / 2, (box.height - h) / 2), Size(w, h))
                } ?: Rect.Zero
                var held by remember { mutableIntStateOf(-1) }
                var edge by remember { mutableIntStateOf(-1) }
                val corner = with(density) { 24.dp.toPx() }
                val side = with(density) { 22.dp.toPx() }
                fun point(k: Int) = Offset(at.left + quad[k * 2] * at.width, at.top + quad[k * 2 + 1] * at.height)
                fun mid(k: Int) = (point(k) + point((k + 1) % 4)) / 2f
                Canvas(
                    Modifier.fillMaxSize().pointerInput(page, at) {
                        detectDragGestures(
                            onDragStart = { down ->
                                held = (0 until 4).minByOrNull { (point(it) - down).getDistance() }?.takeIf { (point(it) - down).getDistance() < corner } ?: -1
                                edge = if (held >= 0) -1 else (0 until 4).minByOrNull { (mid(it) - down).getDistance() }?.takeIf { (mid(it) - down).getDistance() < side } ?: -1
                            },
                            onDragEnd = {
                                held = -1
                                edge = -1
                            },
                            onDragCancel = {
                                held = -1
                                edge = -1
                            },
                        ) { change, drag ->
                            if ((held < 0 && edge < 0) || at.isEmpty) return@detectDragGestures
                            change.consume()
                            val dx = drag.x / at.width
                            val dy = drag.y / at.height
                            quad = quad.copyOf().also { q ->
                                val moving = if (held >= 0) listOf(held) else listOf(edge, (edge + 1) % 4)
                                for (k in moving) {
                                    q[k * 2] = (q[k * 2] + dx).coerceIn(0f, 1f)
                                    q[k * 2 + 1] = (q[k * 2 + 1] + dy).coerceIn(0f, 1f)
                                }
                            }
                        }
                    },
                ) {
                    if (img == null) return@Canvas
                    val dstOffset = IntOffset(at.left.roundToInt(), at.top.roundToInt())
                    val dstSize = IntSize(at.width.roundToInt(), at.height.roundToInt())
                    drawImage(img, dstOffset = dstOffset, dstSize = dstSize)
                    val pts = List(4) { point(it) }
                    val path = Path().apply { moveTo(pts[0].x, pts[0].y); pts.drop(1).forEach { lineTo(it.x, it.y) }; close() }
                    drawPath(Path().apply { fillType = PathFillType.EvenOdd; addRect(at); addPath(path) }, Color.Black.copy(alpha = 0.5f))
                    drawPath(path, Color.White, style = Stroke(2.dp.toPx()))
                    // Edge handles: 8x26 white pills across each edge's middle.
                    for (k in 0 until 4) {
                        val a = pts[k]
                        val b = pts[(k + 1) % 4]
                        val m = (a + b) / 2f
                        val deg = Math.toDegrees(atan2((b.y - a.y).toDouble(), (b.x - a.x).toDouble())).toFloat()
                        rotate(deg + 90f, m) {
                            val w = 8.dp.toPx()
                            val h = 26.dp.toPx()
                            val o = 0.5.dp.toPx()
                            drawRoundRect(Color.Black.copy(alpha = 0.25f), Offset(m.x - w / 2 - o, m.y - h / 2 - o), Size(w + 2 * o, h + 2 * o), CornerRadius(w / 2 + o))
                            drawRoundRect(Color.White, Offset(m.x - w / 2, m.y - h / 2), Size(w, h), CornerRadius(w / 2))
                        }
                    }
                    // Corner handles: 26 white discs (a ring and a shadow); the one held, a 12 hollow ring.
                    pts.forEachIndexed { k, p ->
                        if (k == held) {
                            drawCircle(Color.White, 6.dp.toPx(), p, style = Stroke(2.dp.toPx()))
                        } else {
                            drawCircle(Color.Black.copy(alpha = 0.2f), 14.dp.toPx(), p + Offset(0f, 2.dp.toPx()))
                            drawCircle(Color.Black.copy(alpha = 0.25f), 13.5.dp.toPx(), p)
                            drawCircle(Color.White, 13.dp.toPx(), p)
                        }
                    }
                    // The loupe: 108 across at 2x, up and to the right of the corner held (flipped to stay in view).
                    if (held >= 0) {
                        val p = pts[held]
                        val r = 54.dp.toPx()
                        val off = 61.dp.toPx()
                        val cx = if (p.x + off + r > size.width) p.x - off else p.x + off
                        val cy = if (p.y - off - r < 0) p.y + off else p.y - off
                        val c = Offset(cx, cy)
                        clipPath(Path().apply { addOval(Rect(c, r)) }) {
                            drawRect(Color.Black, Offset(c.x - r, c.y - r), Size(2 * r, 2 * r))
                            scale(2f, c) {
                                translate(c.x - p.x, c.y - p.y) {
                                    drawImage(img, dstOffset = dstOffset, dstSize = dstSize)
                                    drawPath(path, Color.White, style = Stroke(1.dp.toPx()))
                                }
                            }
                        }
                        drawCircle(Color.White, r, c, style = Stroke(3.dp.toPx()))
                        val x = 9.dp.toPx()
                        drawLine(Color.White, Offset(c.x - x, c.y), Offset(c.x + x, c.y), 1.5.dp.toPx())
                        drawLine(Color.White, Offset(c.x, c.y - x), Offset(c.x, c.y + x), 1.5.dp.toPx())
                    }
                }
                // The handles kept from the system's edge swipes (Back), which would take a drag
                // started on a handle by the screen's edge.
                val s = with(density) { 48.dp.roundToPx() }
                for (k in 0 until 8) {
                    Box(
                        Modifier.layout { m, _ ->
                            val h = m.measure(Constraints.fixed(s, s))
                            val o = if (k < 4) point(k) else mid(k - 4)
                            layout(0, 0) { h.place((o.x - s / 2f).roundToInt(), (o.y - s / 2f).roundToInt()) }
                        }.systemGestureExclusion(),
                    )
                }
            }
        }
        // A phone's width at most: on a tablet, under the photo rather than across the screen.
        Column(Modifier.widthIn(max = 600.dp).fillMaxWidth().align(Alignment.CenterHorizontally).padding(start = 20.dp, end = 20.dp, bottom = 40.dp, top = 14.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
            Modes(mode, null, withSizes = false) { mode = it }
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                NeutralButton(stringResource(R.string.reset), null, Modifier.weight(1f).height(50.dp)) { quad = turned(page.found ?: WHOLE, turn) }
                val t = LocalTokens.current
                Box(
                    Modifier.weight(1f).height(50.dp).clip(RoundedCornerShape(12.dp)).background(t.contrast).clickable(role = Role.Button) {
                        model.change(index, page.with(corners = turned(quad, 4 - turn), mode = mode, turn = turn))
                        onDone()
                    },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(stringResource(R.string.done), style = style(15.sp, FontWeight.Medium, t.onContrast))
                }
            }
        }
    }
}

/** The whole photo: no corners found. */
private val WHOLE = floatArrayOf(0f, 0f, 1f, 0f, 1f, 1f, 0f, 1f)

/** Normalised points turned [q] quarter turns clockwise with their photo: (x, y) to (1 - y, x) each turn. */
internal fun turned(c: FloatArray, q: Int): FloatArray {
    var out = c.copyOf()
    repeat(((q % 4) + 4) % 4) {
        val next = FloatArray(8)
        for (i in 0 until 4) {
            next[i * 2] = 1f - out[i * 2 + 1]
            next[i * 2 + 1] = out[i * 2]
        }
        out = next
    }
    return out
}

/** [img] turned [turn] quarter turns clockwise (a new bitmap; the same one with none). */
private fun turnedBitmap(img: ImageBitmap, turn: Int): ImageBitmap {
    val q = ((turn % 4) + 4) % 4
    if (q == 0) return img
    val b = img.asAndroidBitmap()
    return android.graphics.Bitmap.createBitmap(b, 0, 0, b.width, b.height, Matrix().apply { postRotate(90f * q) }, true).asImageBitmap()
}

@Composable
internal fun MarginBrushEditor(model: ScanModel, index: Int, onClose: () -> Unit) {
    val t = LocalTokens.current
    val pages by model.pages.collectAsStateWithLifecycle()
    val page = pages.getOrNull(index) ?: return
    val large by model.large.collectAsStateWithLifecycle()
    val thumbs by model.thumbs.collectAsStateWithLifecycle()
    LaunchedEffect(page) { model.show(page) }
    val img = large?.takeIf { it.first == page }?.second ?: thumbs[page]

    var strokes by remember { mutableStateOf<List<Pair<Float, List<Offset>>>>(emptyList()) }
    var radius by remember { mutableFloatStateOf(0.055f) }
    var busy by remember { mutableStateOf(false) }
    var guardedShare by remember { mutableStateOf<Float?>(null) }

    fun applyMask() {
        if (strokes.isEmpty() || busy) return
        busy = true
        val mw = 240
        val mh = 320
        val mask = ByteArray(mw * mh)
        for ((rNorm, pts) in strokes) {
            val rPx = (rNorm * mw).coerceAtLeast(3f)
            val r2 = rPx * rPx
            for (k in pts.indices) {
                val p0 = pts[k]
                val p1 = pts.getOrElse(k + 1) { p0 }
                val steps = (kotlin.math.hypot(((p1.x - p0.x) * mw).toDouble(), ((p1.y - p0.y) * mh).toDouble()) / 2.0).toInt().coerceAtLeast(1)
                for (s in 0..steps) {
                    val u = s.toFloat() / steps
                    val cx = (p0.x + (p1.x - p0.x) * u) * mw
                    val cy = (p0.y + (p1.y - p0.y) * u) * mh
                    val x0 = (cx - rPx).toInt().coerceAtLeast(0)
                    val x1 = (cx + rPx).toInt().coerceAtMost(mw - 1)
                    val y0 = (cy - rPx).toInt().coerceAtLeast(0)
                    val y1 = (cy + rPx).toInt().coerceAtMost(mh - 1)
                    for (y in y0..y1) {
                        for (x in x0..x1) {
                            val dx = x - cx
                            val dy = y - cy
                            if (dx * dx + dy * dy <= r2) mask[y * mw + x] = 1
                        }
                    }
                }
            }
        }
        model.fillMargin(index, mask, mw, mh) { g ->
            busy = false
            strokes = emptyList()
            guardedShare = if (g >= 0f) g else null
        }
    }

    Column(Modifier.fillMaxSize().background(Color.Black).windowInsetsPadding(WindowInsets.safeDrawing)) {
        Box(Modifier.fillMaxWidth().height(52.dp).padding(horizontal = 12.dp)) {
            Box(Modifier.align(Alignment.CenterStart).size(40.dp).clip(RoundedCornerShape(20.dp)).background(Color.White.copy(alpha = 0.14f)).clickable(role = Role.Button, onClick = onClose), contentAlignment = Alignment.Center) {
                Icon(painterResource(R.drawable.ic_r_close), stringResource(R.string.close), Modifier.size(20.dp), tint = Color.White)
            }
            Text(stringResource(R.string.clean_margin), Modifier.align(Alignment.Center), style = style(16.sp, FontWeight.SemiBold, Color.White))
            Box(
                Modifier.align(Alignment.CenterEnd).clip(RoundedCornerShape(10.dp)).background(Color.White.copy(alpha = 0.14f))
                    .clickable(role = Role.Button) {
                        strokes = emptyList()
                        guardedShare = null
                        model.clearMargin(index)
                    }.padding(horizontal = 12.dp, vertical = 7.dp),
            ) {
                Text(stringResource(R.string.reset), style = style(13.sp, FontWeight.Medium, Color.White))
            }
        }

        Box(Modifier.weight(1f).fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp), contentAlignment = Alignment.Center) {
            if (img != null) {
                val aspect = img.width.toFloat() / img.height.coerceAtLeast(1)
                Box(
                    Modifier.fillMaxHeight().aspectRatio(aspect, matchHeightConstraintsFirst = true)
                        .pointerInput(radius) {
                            detectDragGestures(
                                onDragStart = { off ->
                                    val p = Offset((off.x / size.width).coerceIn(0f, 1f), (off.y / size.height).coerceIn(0f, 1f))
                                    strokes = strokes + (radius to listOf(p))
                                },
                                onDrag = { change, _ ->
                                    change.consume()
                                    val off = change.position
                                    val p = Offset((off.x / size.width).coerceIn(0f, 1f), (off.y / size.height).coerceIn(0f, 1f))
                                    if (strokes.isNotEmpty()) {
                                        val last = strokes.last()
                                        strokes = strokes.dropLast(1) + (last.first to (last.second + p))
                                    }
                                },
                            )
                        },
                ) {
                    Image(img, null, Modifier.fillMaxSize(), contentScale = ContentScale.FillBounds)
                    androidx.compose.foundation.Canvas(Modifier.fillMaxSize()) {
                        for ((rNorm, pts) in strokes) {
                            val rPx = rNorm * size.width
                            for (pt in pts) {
                                drawCircle(Color(0xFFF59E0B).copy(alpha = 0.42f), radius = rPx, center = Offset(pt.x * size.width, pt.y * size.height))
                            }
                        }
                    }
                }
            }
            guardedShare?.let {
                Row(
                    Modifier.align(Alignment.BottomCenter).padding(bottom = 10.dp).clip(RoundedCornerShape(16.dp))
                        .background(Color.Black.copy(alpha = 0.72f)).border(0.5.dp, Color.White.copy(alpha = 0.2f), RoundedCornerShape(16.dp))
                        .padding(horizontal = 14.dp, vertical = 7.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(stringResource(R.string.text_protected), style = style(12.sp, FontWeight.Medium, Color.White))
                }
            }
        }

        Column(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 14.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(stringResource(R.string.brush), style = style(13.sp, FontWeight.Medium, Color.White.copy(alpha = 0.85f)))
                androidx.compose.material3.Slider(value = radius, onValueChange = { radius = it }, valueRange = 0.025f..0.11f, modifier = Modifier.weight(1f))
            }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                NeutralButton(stringResource(R.string.clear), null, Modifier.weight(1f).height(48.dp)) { strokes = emptyList() }
                Box(
                    Modifier.weight(1.4f).height(48.dp).clip(RoundedCornerShape(12.dp))
                        .background(if (strokes.isNotEmpty() && !busy) t.contrast else t.contrast.copy(alpha = 0.4f))
                        .clickable(enabled = strokes.isNotEmpty() && !busy, role = Role.Button) { applyMask() },
                    contentAlignment = Alignment.Center,
                ) {
                    if (busy) CircularProgressIndicator(Modifier.size(18.dp), color = t.onContrast, strokeWidth = 2.dp)
                    else Text(stringResource(R.string.apply), style = style(15.sp, FontWeight.SemiBold, t.onContrast))
                }
                NeutralButton(stringResource(R.string.done), null, Modifier.weight(1f).height(48.dp)) { onClose() }
            }
        }
    }
}
