package reader.app

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.toggleableState
import androidx.compose.ui.state.ToggleableState
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import reader.app.ui.DarkTokens
import reader.app.ui.Inter
import reader.app.ui.LocalTokens
import reader.engine.Detector

// The camera scanner (the scanner design, 2026-11-29): the preview is the screen, with the page's
// outline, one line of guidance, a shutter that always takes a page, the pages so far and a way
// out that keeps them. Always dark, the photo the only colour. The armed ring is the only motion.

/** The camera's surfaces are dark whatever the system's appearance, as a camera is. */
@Composable
internal fun CameraDark(content: @Composable () -> Unit) {
    val t = DarkTokens
    val scheme = darkColorScheme(primary = t.text, onPrimary = t.bgBase, surface = Color.Black, onSurface = Color.White, background = Color.Black)
    MaterialTheme(colorScheme = scheme, typography = MaterialTheme.typography, shapes = MaterialTheme.shapes) {
        CompositionLocalProvider(LocalTokens provides t, content = content)
    }
}

/** The camera's state for the screen: what can be done with it ([camera] null until it's allowed). */
internal class CameraUi(val camera: ScanSource?, val allowed: Boolean, val failed: Boolean, val onSettings: () -> Unit)

/**
 * A line the pill says for a while instead of the guidance, with its [action] (Undo...); its [time] if it goes on its own.
 * With [onClose], a failure (a page that couldn't be kept): the error pill, until it's closed or a page is kept.
 */
internal class Notice(val text: String, val action: String?, val onAction: () -> Unit, val time: Countdown? = null, val onClose: (() -> Unit)? = null)

@Composable
internal fun CameraScreen(model: ScanModel, ui: CameraUi, title: String, notice: Notice?, torch: Boolean, onTorch: (Boolean) -> Unit, onClose: () -> Unit, onTake: (auto: Boolean) -> Unit, onReview: () -> Unit) {
    val pages by model.pages.collectAsStateWithLifecycle()
    val thumbs by model.thumbs.collectAsStateWithLifecycle()
    val seen by model.seen.collectAsStateWithLifecycle()
    val auto by model.auto.collectAsStateWithLifecycle()
    val armed by model.armed.collectAsStateWithLifecycle()
    val tip by model.tip.collectAsStateWithLifecycle()

    // Auto: as the page is held still the arc round the shutter follows the detector's progress
    // (which leaks rather than restarting over a frame of jitter), and the page is taken on the frame
    // it's steady. Then not again until the detector counts again after hearing of the capture (a
    // page turned, the camera moved), or after a resume until that page has left (the model's armed).
    val arming = ui.allowed && seen.quad != null && !seen.small && auto && armed
    val take = arming && seen.steady
    LaunchedEffect(take) { if (take) onTake(true) }
    // The arc goes on to each frame's progress over a frame's time, so it fills rather than steps,
    // and leaks back the same way; only to nothing (a capture, the page lost) is it there at once.
    val ring = remember { Animatable(0f) }
    val progress = if (arming) seen.progress else 0f
    LaunchedEffect(progress) {
        if (progress == 0f) ring.snapTo(0f) else ring.animateTo(progress, tween(RING_MS, easing = LinearEasing))
    }
    val light = {
        onTorch(true)
        model.lightOn()
    }
    val guide = notice ?: guidance(seen, tip, ui, auto && armed, torch, light)

    BoxWithConstraints(Modifier.fillMaxSize().background(Color.Black)) {
        val wide = maxWidth > maxHeight
        val preview: @Composable (Modifier) -> Unit = { m -> Preview(ui, seen, guide, if (wide) 4f / 3f else 3f / 4f, m) }
        val stack: @Composable () -> Unit = { PageStack(pages, thumbs, onReview) }
        // The track is there exactly while the page's outline is (the core holds it through a missed
        // frame or two), whether or not it will be taken; the arc fills only while arming.
        val shutter: @Composable () -> Unit = { Shutter(if (auto && seen.quad != null) ring.value else null) { onTake(false) } }
        val control: @Composable () -> Unit = { AutoControl(auto, model::setAuto) }
        val bar: @Composable () -> Unit = { TopBar(title, onClose, torch.takeIf { ui.camera?.hasTorch == true }, onTorch) }
        if (wide) {
            Row(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)) {
                Column(Modifier.weight(1f).fillMaxHeight()) {
                    bar()
                    Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) { preview(Modifier.fillMaxHeight()) }
                }
                Column(Modifier.width(160.dp).fillMaxHeight(), verticalArrangement = Arrangement.spacedBy(36.dp, Alignment.CenterVertically), horizontalAlignment = Alignment.CenterHorizontally) {
                    control()
                    shutter()
                    stack()
                }
            }
        } else {
            Column(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)) {
                bar()
                preview(Modifier.fillMaxWidth())
                // Three columns (1fr, 84, 1fr, 10 apart), centred, 34 above the bottom; at a large font
                // size Auto and Manual go on a line of their own above, the whole width theirs.
                val own = LocalDensity.current.fontScale >= 1.5f
                Column(Modifier.weight(1f).fillMaxWidth().padding(bottom = 34.dp), verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically)) {
                    if (own) Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) { control() }
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                        Box(Modifier.weight(1f), contentAlignment = Alignment.Center) { stack() }
                        Box(Modifier.width(84.dp), contentAlignment = Alignment.Center) { shutter() }
                        Box(Modifier.weight(1f), contentAlignment = Alignment.Center) { if (!own) control() }
                    }
                }
            }
        }
    }
}

/**
 * What the pill says now, in place, the frame it changes: with a page, what Auto will do with it
 * ([arming]: it will take it, held steady); without, the tip (timed by [Tips]). Too dark offers the
 * torch while it's off ([onLight]).
 */
@Composable
private fun guidance(seen: Seen, tip: Int, ui: CameraUi, arming: Boolean, torch: Boolean, onLight: () -> Unit): Notice? {
    if (!ui.allowed || ui.failed) return null
    val text = when {
        seen.quad != null && seen.small -> R.string.move_closer
        seen.quad != null -> if (arming) R.string.hold_steady else R.string.page_found
        tip == Detector.TIP_DARK && ui.camera?.hasTorch == true && !torch -> return Notice(stringResource(R.string.tip_dark), stringResource(R.string.tip_dark_action), onLight)
        tip == Detector.TIP_DARK -> R.string.tip_dark_no_torch
        tip == Detector.TIP_BLURRY -> R.string.tip_moving
        tip == Detector.TIP_LOW_CONTRAST -> R.string.tip_contrast
        tip == Detector.TIP_PARTLY_OUT -> R.string.tip_partial
        else -> R.string.line_up_page
    }
    return Notice(stringResource(text), null, {})
}

/** Close, the title (wrapping to two lines at 14 rather than cut) and the torch, 48 tall. */
@Composable
private fun TopBar(title: String, onClose: () -> Unit, torch: Boolean?, onTorch: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        GlassIcon(R.drawable.ic_r_close, stringResource(R.string.close), onClick = onClose)
        BasicText(
            title, Modifier.weight(1f).padding(horizontal = 8.dp), maxLines = 2,
            style = TextStyle(fontFamily = Inter, fontWeight = FontWeight.Medium, fontSize = 16.sp, color = Color.White, textAlign = TextAlign.Center),
            autoSize = TextAutoSize.StepBased(minFontSize = 14.sp, maxFontSize = 16.sp),
        )
        if (torch != null) GlassIcon(if (torch) R.drawable.ic_r_flash_on else R.drawable.ic_r_flash_off, stringResource(R.string.torch), on = torch, toggle = true) { onTorch(!torch) }
        else Spacer(Modifier.size(48.dp))
    }
}

/** A round button on the camera: black 35% (the torch on: #FAFAFA, its icon #161616). */
@Composable
internal fun GlassIcon(icon: Int, label: String, on: Boolean = false, toggle: Boolean = false, onClick: () -> Unit) {
    val colors = IconButtonDefaults.iconButtonColors(containerColor = if (on) CAMERA_WHITE else Color.Black.copy(alpha = 0.35f), contentColor = if (on) CAMERA_INK else Color.White)
    // A switch ([toggle]: the torch) says whether it's on.
    val state = if (toggle) Modifier.semantics { role = Role.Switch; toggleableState = ToggleableState(on) } else Modifier
    IconButton(onClick = onClick, modifier = Modifier.size(48.dp).then(state), colors = colors) {
        Icon(painterResource(icon), label, Modifier.size(22.dp))
    }
}

/** The preview, 3:4 (4:3 on its side), the page's outline over it, and the pill 18 above its bottom; nothing drawn past it. */
@Composable
private fun Preview(ui: CameraUi, seen: Seen, guide: Notice?, aspect: Float, modifier: Modifier) {
    BoxWithConstraints(modifier.aspectRatio(aspect).clipToBounds()) {
        val room = maxWidth - 32.dp
        val cam = ui.camera
        when {
            cam != null && ui.allowed && !ui.failed -> {
                AndroidView({ cam.view }, Modifier.fillMaxSize())
                seen.quad?.let { Outline(it) }
            }
            !ui.allowed -> Blocked(stringResource(R.string.camera_off), stringResource(R.string.open_settings), ui.onSettings)
            else -> Blocked(stringResource(R.string.camera_failed), null) {}
        }
        val close = guide?.onClose
        if (guide != null && close != null) {
            Box(Modifier.align(Alignment.BottomCenter).padding(start = 16.dp, end = 16.dp, bottom = 18.dp)) { ErrorPill(guide.text, guide.action, guide.onAction, close) }
        } else if (guide != null) {
            Box(Modifier.align(Alignment.BottomCenter).padding(bottom = 18.dp)) { Pill(guide, room) }
        }
    }
}

/** The camera can't be shown: why, in the preview's place, and the one thing to do about it. */
@Composable
private fun Blocked(why: String, action: String?, onAction: () -> Unit) {
    Column(Modifier.fillMaxSize().background(Color(0xFF111111)).padding(24.dp), verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally) {
        Text(why, color = Color.White, style = MaterialTheme.typography.bodyLarge, textAlign = TextAlign.Center)
        if (action != null) {
            Spacer(Modifier.height(16.dp))
            Button(onClick = onAction, shape = MaterialTheme.shapes.small, colors = ButtonDefaults.buttonColors(containerColor = CAMERA_WHITE, contentColor = CAMERA_INK), modifier = Modifier.heightIn(min = 48.dp)) { Text(action) }
        }
    }
}

/** The detected page, drawn on the frame's quad as it comes (no easing, no fade): an 8 black 45% halo, a 3 white line, a white 12% fill. */
@Composable
private fun Outline(quad: FloatArray) {
    Canvas(Modifier.fillMaxSize().clearAndSetSemantics {}) {
        val path = Path().apply {
            moveTo(quad[0] * size.width, quad[1] * size.height)
            for (i in 1 until 4) lineTo(quad[i * 2] * size.width, quad[i * 2 + 1] * size.height)
            close()
        }
        drawPath(path, Color.White.copy(alpha = 0.12f))
        drawPath(path, Color.Black.copy(alpha = 0.45f), style = Stroke(8.dp.toPx(), join = StrokeJoin.Round))
        drawPath(path, Color.White, style = Stroke(3.dp.toPx(), join = StrokeJoin.Round))
    }
}

/**
 * The guidance pill: 36 tall, black 50% with a white 14% hairline, its text 14 Medium. With an
 * action: a 1x18 divider 12 either side, the action in Bold, its 48-tall target from the divider to
 * the end. Two rows when they don't fit in [max]: the tip (two lines at most), a rule, the action. A notice that goes on its
 * own drains its time along the pill's foot, white, held while it's touched.
 */
@Composable
private fun Pill(n: Notice, max: androidx.compose.ui.unit.Dp) {
    val tip = TextStyle(fontFamily = Inter, fontWeight = FontWeight.Medium, fontSize = 14.sp, color = Color.White, textAlign = TextAlign.Center)
    val act = tip.copy(fontWeight = FontWeight.Bold)
    val shape = RoundedCornerShape(18.dp)
    val look = Modifier.widthIn(max = max).clip(shape).background(Color.Black.copy(alpha = 0.5f)).border(0.5.dp, Color.White.copy(alpha = 0.14f), shape).semantics { liveRegion = LiveRegionMode.Polite }
        .then(n.time?.let { Modifier.holding(it).drain(it, Color.White) } ?: Modifier)
    val measure = rememberTextMeasurer()
    val density = LocalDensity.current
    val fits = n.action == null || with(density) {
        (measure.measure(n.text, tip).size.width + measure.measure(n.action, act).size.width).toDp() + 16.dp * 2 + 12.dp * 2 + 1.dp <= max
    }
    if (fits) {
        Row(look.height(36.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(n.text, Modifier.padding(start = 16.dp, end = if (n.action == null) 16.dp else 12.dp), style = tip, maxLines = 1)
            if (n.action != null) {
                Box(Modifier.size(1.dp, 18.dp).background(Color.White.copy(alpha = 0.3f)))
                Box(Modifier.height(48.dp).clickable(role = Role.Button, onClick = n.onAction).padding(start = 12.dp, end = 16.dp), contentAlignment = Alignment.Center) {
                    Text(n.action, style = act, maxLines = 1)
                }
            }
        }
    } else {
        Column(look, horizontalAlignment = Alignment.CenterHorizontally) {
            Text(n.text, Modifier.padding(start = 18.dp, end = 18.dp, top = 10.dp, bottom = 8.dp), style = tip, maxLines = 2)
            Box(Modifier.fillMaxWidth().height(1.dp).background(Color.White.copy(alpha = 0.2f)))
            Box(Modifier.fillMaxWidth().height(48.dp).clickable(role = Role.Button, onClick = n.onAction), contentAlignment = Alignment.Center) {
                Text(n.action ?: "", style = act, maxLines = 1)
            }
        }
    }
}

/**
 * The shutter, 84 across, always live: a white ring (r 39, 4 wide) round a 66 white disc (#DBDBDB
 * while pressed). With Auto and a page outlined ([ring] 0..1): the ring's track white 30%, a white arc
 * filling from 12.
 */
@Composable
private fun Shutter(ring: Float?, onTake: () -> Unit) {
    val label = stringResource(R.string.capture_page)
    val press = remember { MutableInteractionSource() }
    val pressed by press.collectIsPressedAsState()
    Box(Modifier.size(84.dp).clip(CircleShape).clickable(interactionSource = press, indication = null, role = Role.Button, onClick = onTake).semantics { contentDescription = label }) {
        Canvas(Modifier.fillMaxSize()) {
            val r = 39.dp.toPx()
            drawCircle(if (ring != null) Color.White.copy(alpha = 0.3f) else Color.White, r, style = Stroke(4.dp.toPx()))
            if (ring != null && ring > 0f) drawArc(Color.White, -90f, 360f * ring, false, Offset(center.x - r, center.y - r), Size(2 * r, 2 * r), style = Stroke(4.dp.toPx(), cap = StrokeCap.Round))
            drawCircle(if (pressed) Color(0xFFDBDBDB) else Color.White, 33.dp.toPx())
        }
    }
}

/**
 * Auto · Manual, both always shown; the state is the filled word and its check. One switch for a
 * screen reader ("Auto-capture, on"); a tap anywhere on it toggles.
 */
@Composable
private fun AutoControl(auto: Boolean, onChange: (Boolean) -> Unit) {
    val label = stringResource(R.string.auto_capture)
    val line = Color.White.copy(alpha = 0.6f)
    val shape = RoundedCornerShape(20.dp)
    Row(
        Modifier.height(40.dp).clip(shape).border(1.dp, line, shape)
            .toggleable(value = auto, role = Role.Switch, onValueChange = onChange)
            .semantics { contentDescription = label },
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // Each at most half: at a large font size both shrink alike, neither cut.
        Segment(stringResource(R.string.auto), auto, Modifier.weight(1f, fill = false))
        Box(Modifier.width(1.dp).fillMaxHeight().background(line))
        Segment(stringResource(R.string.manual), !auto, Modifier.weight(1f, fill = false))
    }
}

@Composable
private fun Segment(text: String, on: Boolean, modifier: Modifier) {
    Row(modifier.fillMaxHeight().background(if (on) CAMERA_WHITE else Color.Transparent).padding(horizontal = 11.dp).clearAndSetSemantics {}, verticalAlignment = Alignment.CenterVertically) {
        val ink = if (on) CAMERA_INK else CAMERA_WHITE
        // At a large font size the filled segment says which it is without its check (room for both words).
        if (on && LocalDensity.current.fontScale < 1.5f) {
            Icon(painterResource(R.drawable.ic_r_check), null, Modifier.size(16.dp), tint = ink)
            Spacer(Modifier.width(4.dp))
        }
        Text(text, color = ink, style = TextStyle(fontFamily = Inter, fontWeight = FontWeight.Medium), maxLines = 1, autoSize = TextAutoSize.StepBased(minFontSize = 8.sp, maxFontSize = 14.sp))
    }
}

/** The last three pages (52x68, turned -7, +5 and 0 degrees) and how many; a tap opens the review. Its space kept while there's none. */
@Composable
private fun PageStack(pages: List<ScanPage>, thumbs: Map<ScanPage, ImageBitmap>, onReview: () -> Unit) {
    val size = Modifier.size(72.dp, 98.dp)
    if (pages.isEmpty()) {
        Spacer(size)
        return
    }
    val label = pluralStringResource(R.plurals.pages_captured, pages.size, pages.size)
    Column(size.clickable(role = Role.Button, onClick = onReview).semantics(mergeDescendants = true) { contentDescription = label }, horizontalAlignment = Alignment.CenterHorizontally) {
        Box(Modifier.size(72.dp, 72.dp), contentAlignment = Alignment.Center) {
            val last = pages.takeLast(3)
            val turns = listOf(-7f, 5f, 0f).takeLast(last.size)
            last.forEachIndexed { i, p ->
                Box(
                    Modifier.size(52.dp, 68.dp).rotate(turns[i]).shadow(3.dp, ambientColor = Color.Black.copy(alpha = 0.4f), spotColor = Color.Black.copy(alpha = 0.4f))
                        .background(Color.White).border(0.5.dp, Color.Black.copy(alpha = 0.3f)),
                ) {
                    thumbs[p]?.let { Image(it, null, Modifier.fillMaxSize(), contentScale = ContentScale.Fit) }
                }
            }
        }
        Spacer(Modifier.height(8.dp))
        Text(
            pluralStringResource(R.plurals.page_count, pages.size, pages.size), color = Color.White.copy(alpha = 0.85f), maxLines = 1,
            style = TextStyle(fontFamily = Inter, fontWeight = FontWeight.SemiBold, fontSize = 12.5.sp, fontFeatureSettings = "tnum"),
        )
    }
}

/** The camera's two whites: its chrome (#FAFAFA) and the ink on it (#161616). */
internal val CAMERA_WHITE = Color(0xFFFAFAFA)
internal val CAMERA_INK = Color(0xFF161616)


/** How long the arc takes to reach a frame's progress: a frame's time while the page is being found (about 15 a second). */
private const val RING_MS = 66
