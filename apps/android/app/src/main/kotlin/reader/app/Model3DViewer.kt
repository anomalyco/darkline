package reader.app

import android.content.ComponentCallbacks2
import android.view.ViewGroup
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.colorspace.ColorSpaces
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChanged
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.LocalViewConfiguration
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.view.WindowCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import java.text.NumberFormat
import kotlin.math.abs
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import reader.app.ui.DarkTokens
import reader.app.ui.LocalTokens
import reader.app.ui.MainButton
import reader.app.ui.rememberOpenSheet
import reader.engine.Cancel
import reader.engine.Document
import reader.engine.Scene3D
import reader.ffi.Native

/**
 * The 3D model open over the reader: a page's 3D annotation ([annot], its place in [page]'s /Annots) from its badge (the
 * file's default view), or from a GoTo3DView link at the view it names ([viewKind] MODEL_3D_VIEW_*, with [viewIndex] or
 * [view]). Plain values: the scene it opens is the viewer's, made and closed there.
 */
@Immutable
data class Model3DOpen(val page: Int, val annot: Int, val viewKind: Int = Native.MODEL_3D_VIEW_DEFAULT, val viewIndex: Int = 0, val view: String? = null)

/** How far the model's decode is. */
private sealed interface Load {
    data object Reading : Load
    class Ready(val scene: Scene3D) : Load
    class Failed(val reason: String) : Load
}

/** The toolbar's sheets, one at a time. */
private enum class Sheet { Views, Modes, Lights, Parts, Section }

/** How long the page stays as it is while the model decodes before the viewer shows its progress (DESIGN.md: 150 ms). */
private const val REST_MS = 150L

/**
 * A page's 3D model, turned by hand (the image viewer's pattern, ImageViewer.kt): the whole window, over the reader, so
 * the model's drags and pinches never meet the pages' scrolling. The model decodes off the main thread while the page
 * stays as it is; within [REST_MS] the viewer appears complete with the model, else it shows a linear progress line
 * until it lands, and a model that can't be read says so in its place, with Close. Dismissing it stops the decode.
 *
 * Direct and 1:1, no inertia or springs: one finger turns the model, two pan and pinch it, a double tap puts it back.
 * Under it a floating capsule: Reset view, Views (the file's named views), Render mode, Lighting, Parts (each part's
 * eye), Cross-section, and Done. Back closes it. The GL thread and every GPU object go with it ([Gl3DViewportView]);
 * [setTrim] hands the reader's onTrimMemory to the viewport while it shows, and out of sight (ON_STOP) it lets its GL
 * context go and draws again on ON_START.
 */
@Composable
internal fun Model3DViewer(doc: Document, open: Model3DOpen, setTrim: (((Int) -> Unit)?) -> Unit, onClose: () -> Unit) {
    var load by remember(open) { mutableStateOf<Load>(Load.Reading) }
    var slow by remember(open) { mutableStateOf(false) }
    // One Cancel an opening: cancelled the moment the viewer goes (the decode stops at its next check), freed only once the
    // decode has returned (the core still holds its flag until then).
    val cancel = remember(open) { Cancel() }
    DisposableEffect(cancel) { onDispose { cancel.cancel() } }
    LaunchedEffect(open) {
        delay(REST_MS)
        slow = true
    }
    LaunchedEffect(open) {
        var made: Scene3D? = null
        try {
            val reason = withContext(Dispatchers.IO) {
                val s = try {
                    doc.openScene3D(open.page, open.annot, cancel)
                } catch (e: Exception) {
                    return@withContext e.message.orEmpty()
                }
                made = s
                // The core's reason is this thread's, right after the call.
                if (s == null) return@withContext Native.lastError()
                // A link's view lands with the model: the first frame drawn is the one it asks for.
                if (open.viewKind != Native.MODEL_3D_VIEW_DEFAULT) s.setView(open.viewKind, open.viewIndex, open.view)
                null
            }
            val s = made
            if (s == null) {
                load = Load.Failed(reason.orEmpty())
            } else {
                load = Load.Ready(s)
                made = null
            }
        } finally {
            // Dismissed while it decoded: the scene it made is nobody's.
            made?.close()
            cancel.close()
        }
    }
    // Before the viewer shows, Back leaves the page as it is.
    BackHandler(onBack = onClose)
    if (load is Load.Reading && !slow) return
    Dialog(onDismissRequest = onClose, properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false)) {
        val view = LocalView.current
        SideEffect {
            (view.parent as? DialogWindowProvider)?.window?.let { w ->
                // The whole window, nothing dimmed or faded in or out (DESIGN.md), light icons over the dark ground.
                w.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
                w.setWindowAnimations(0)
                w.setDimAmount(0f)
                WindowCompat.getInsetsController(w, w.decorView).run {
                    isAppearanceLightStatusBars = false
                    isAppearanceLightNavigationBars = false
                }
            }
        }
        CompositionLocalProvider(LocalTokens provides DarkTokens) {
            val t = LocalTokens.current
            val title = stringResource(R.string.scene3d_model)
            Box(Modifier.fillMaxSize().background(t.surround).semantics { paneTitle = title }) {
                when (val l = load) {
                    // A new scene is a new viewport, never the last one's state.
                    is Load.Ready -> key(l.scene) { Live(l.scene, setTrim, onClose) }
                    is Load.Failed -> Failed(l.reason, onClose)
                    Load.Reading -> Reading(onClose)
                }
            }
        }
    }
}

/** The model still decoding past the rest time: Close, and the words over a linear progress line in the middle. */
@Composable
private fun Reading(onClose: () -> Unit) {
    val t = LocalTokens.current
    Box(Modifier.fillMaxSize()) {
        Box(Modifier.statusBarsPadding().padding(start = 4.dp, top = 4.dp)) {
            BarIcon(R.drawable.ic_r_close, stringResource(R.string.close), onClick = onClose)
        }
        Column(Modifier.align(Alignment.Center).widthIn(max = 280.dp).fillMaxWidth().padding(horizontal = 24.dp), horizontalAlignment = Alignment.CenterHorizontally) {
            Text(stringResource(R.string.scene3d_loading), color = t.text, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
            Spacer(Modifier.size(12.dp))
            LinearProgressIndicator(Modifier.fillMaxWidth(), color = t.accent, trackColor = t.layer03)
        }
    }
}

/** A model that can't be shown, in its place (DESIGN.md): what happened, the core's reason, and Close. */
@Composable
private fun Failed(reason: String, onClose: () -> Unit) {
    val t = LocalTokens.current
    BoxWithConstraints(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
        Surface(Modifier.widthIn(max = 400.dp).heightIn(max = maxHeight).fillMaxWidth(), shape = MaterialTheme.shapes.medium, color = t.bgBase, border = BorderStroke(1.dp, t.border)) {
            Column(Modifier.padding(20.dp).verticalScroll(rememberScrollState()).semantics { liveRegion = LiveRegionMode.Assertive }) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Icon(painterResource(R.drawable.ic_r_error), null, Modifier.size(20.dp), tint = t.danger)
                    Spacer(Modifier.width(8.dp))
                    Text(stringResource(R.string.scene3d_error), color = t.text, style = MaterialTheme.typography.titleSmall)
                }
                if (reason.isNotBlank()) {
                    Spacer(Modifier.size(8.dp))
                    Text(reason, color = t.textMuted, style = MaterialTheme.typography.bodyMedium)
                }
                Spacer(Modifier.size(16.dp))
                MainButton(stringResource(R.string.close), onClose, Modifier.align(Alignment.End))
            }
        }
    }
}

/**
 * The model drawn and turned. [rev] counts the scene's state changes the sheets show (the view, the render mode, the
 * lighting, the parts); orbit and zoom don't touch it, so a drag recomposes nothing.
 */
@Composable
private fun Live(scene: Scene3D, setTrim: (((Int) -> Unit)?) -> Unit, onClose: () -> Unit) {
    val context = LocalContext.current
    // The dark viewer's surround under a model whose view names no `/BG`, in the linear light the GL clear takes.
    val surround = LocalTokens.current.surround.convert(ColorSpaces.LinearSrgb)
    val viewport = remember { Gl3DViewportView(context).apply { ground = floatArrayOf(surround.red, surround.green, surround.blue, 1f) } }
    var rev by remember { mutableIntStateOf(0) }
    var sheet by remember { mutableStateOf<Sheet?>(null) }
    // The cross-section as the sheet set it (the core's camera says only whether one cuts): off, or an axis and where.
    var axis by remember { mutableIntStateOf(-1) }
    var at by remember { mutableFloatStateOf(0.5f) }
    // The GL context let go (out of sight, or memory nearly out): the next frame asked for attaches the scene again.
    var trimmed by remember { mutableStateOf(false) }

    DisposableEffect(scene) {
        viewport.attach(scene)
        onDispose {
            // Closed once its GL thread is done with it: a teardown past the viewport's wait still draws from it.
            viewport.release(scene::close)
        }
    }
    fun draw() {
        if (trimmed) {
            trimmed = false
            viewport.attach(scene)
        } else {
            viewport.requestRender()
        }
    }
    fun changed() {
        rev++
        draw()
    }
    DisposableEffect(viewport) {
        setTrim { level ->
            viewport.trimMemory(level)
            // The levels at which the viewport frees its context (Gl3DViewportView.trimMemory).
            if (level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL) trimmed = true
        }
        onDispose { setTrim(null) }
    }
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) {
        viewport.trimMemory(ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN)
        trimmed = true
    }
    LifecycleEventEffect(Lifecycle.Event.ON_START) {
        if (trimmed) draw()
    }

    val reset = {
        scene.reset()
        axis = -1
        changed()
    }
    val modelName = stringResource(R.string.scene3d_model)
    val resetLabel = stringResource(R.string.scene3d_reset)
    val viewNames = viewNames(scene)
    val slop = LocalViewConfiguration.current.touchSlop
    Box(Modifier.fillMaxSize()) {
        AndroidView(factory = { viewport }, modifier = Modifier.fillMaxSize())
        // Over the viewport, the gestures (the TextureView takes none): nothing under the dialog sees them.
        Box(
            Modifier.fillMaxSize()
                .pointerInput(scene) { detectTapGestures(onDoubleTap = { reset() }) }
                .pointerInput(scene) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        // A finger turns the model once it has moved past the touch slop (a double tap stays a tap); from
                        // then on it lands 1:1, the slop included, so the model stays under the finger.
                        var moved = false
                        var travel = Offset.Zero
                        do {
                            val e = awaitPointerEvent()
                            val held = e.changes.count { it.pressed && it.previousPressed }
                            if (held >= 2) {
                                moved = true
                                val zoom = e.calculateZoom()
                                val pan = e.calculatePan()
                                if (zoom != 1f) scene.zoom(zoom)
                                if (pan != Offset.Zero) scene.pan(pan.x, pan.y)
                                if (zoom != 1f || pan != Offset.Zero) draw()
                                e.changes.forEach { if (it.positionChanged()) it.consume() }
                            } else if (held == 1) {
                                val c = e.changes.first { it.pressed && it.previousPressed }
                                var d = c.position - c.previousPosition
                                if (!moved) {
                                    travel += d
                                    if (abs(travel.x) < slop && abs(travel.y) < slop && c.id == down.id) continue
                                    moved = true
                                    d = travel
                                }
                                if (d != Offset.Zero) {
                                    // A drag across the viewport's height is about 180° (the core's scale), yaw against the
                                    // finger as the desktop's.
                                    val k = 180f / size.height.coerceAtLeast(1)
                                    scene.orbit(-d.x * k, d.y * k)
                                    draw()
                                }
                                c.consume()
                            }
                        } while (e.changes.any { it.pressed })
                    }
                }
                .semantics {
                    contentDescription = modelName
                    customActions = listOf(CustomAccessibilityAction(resetLabel) { reset(); true }) +
                        viewNames.mapIndexed { i, name -> CustomAccessibilityAction(name) { scene.setView(Native.MODEL_3D_VIEW_INDEX, i); changed(); true } }
                },
        )
        Toolbar(
            scene, sheet, Modifier.align(Alignment.BottomCenter).fillMaxWidth().navigationBarsPadding().padding(start = 8.dp, end = 8.dp, bottom = 16.dp),
            onReset = reset, onSheet = { sheet = if (sheet == it) null else it }, onDone = onClose,
        )
    }

    val close = { sheet = null }
    when (sheet) {
        Sheet.Views -> ChoiceSheet(stringResource(R.string.scene3d_views), close) {
            val active = remember(rev) { scene.camera().activeView }
            val default = scene.views.indexOfFirst { it.isDefault }
            Choice(stringResource(R.string.scene3d_default_view), active >= 0 && active == default) {
                scene.setView(Native.MODEL_3D_VIEW_DEFAULT)
                changed()
            }
            viewNames.forEachIndexed { i, name ->
                if (i != default) Choice(name, active == i) {
                    scene.setView(Native.MODEL_3D_VIEW_INDEX, i)
                    changed()
                }
            }
        }
        Sheet.Modes -> ChoiceSheet(stringResource(R.string.scene3d_render_mode), close) {
            val now = remember(rev) { scene.camera().renderMode }
            for ((mode, label) in MODES) Choice(stringResource(label), mode == now) {
                scene.setRenderMode(mode)
                changed()
            }
        }
        Sheet.Lights -> ChoiceSheet(stringResource(R.string.scene3d_lighting), close) {
            val now = remember(rev) { scene.camera().lighting }
            for ((light, label) in LIGHTS) Choice(stringResource(label), light == now) {
                scene.setLighting(light)
                changed()
            }
        }
        Sheet.Parts -> ChoiceSheet(stringResource(R.string.scene3d_parts), close) {
            Parts(scene, rev, ::changed)
        }
        Sheet.Section -> ChoiceSheet(stringResource(R.string.scene3d_section), close) {
            Section(axis, at) { a, p ->
                axis = a
                at = p
                scene.setCrossSection(if (a < 0) -1 else a, p)
                changed()
            }
        }
        null -> {}
    }
}

/** Every /VA view's name, a nameless one numbered ("View 3"). */
@Composable
private fun viewNames(scene: Scene3D): List<String> {
    val numbered = stringResource(R.string.scene3d_view_n)
    return remember(scene, numbered) { scene.views.mapIndexed { i, v -> v.name.trim().ifEmpty { String.format(numbered, (i + 1).toString()) } } }
}

/**
 * The floating capsule (DESIGN.md, Bars and pills): its tools share its width, each a 48 dp concentric capsule lit while
 * its sheet is open, and Done trailing in the primary style. Views shows only for a file that names views, Parts only
 * for a model of more than one part. Where the window is too narrow for every tool's 48 dp and Done's word (a 360 dp
 * phone with all six), Done is its check in the same primary capsule, still named Done.
 */
@Composable
private fun Toolbar(scene: Scene3D, sheet: Sheet?, modifier: Modifier, onReset: () -> Unit, onSheet: (Sheet) -> Unit, onDone: () -> Unit) {
    val t = LocalTokens.current
    val tools = 4 + (if (scene.views.isNotEmpty()) 1 else 0) + (if (scene.nodes.size > 1) 1 else 0)
    BoxWithConstraints(modifier, contentAlignment = Alignment.Center) {
        val compact = maxWidth < PILL_ITEM * tools + DONE_WIDTH + PILL_INSET * 2
        val done = stringResource(R.string.done)
        Pill(Modifier.widthIn(max = 520.dp).fillMaxWidth()) {
            PillTool(R.drawable.ic_r_restart, stringResource(R.string.scene3d_reset), on = false, role = Role.Button, named = false, onClick = onReset)
            if (scene.views.isNotEmpty()) {
                PillTool(R.drawable.ic_r_view_in_ar, stringResource(R.string.scene3d_views), on = sheet == Sheet.Views, role = Role.Button, named = false) { onSheet(Sheet.Views) }
            }
            PillTool(R.drawable.ic_r_deployed_code, stringResource(R.string.scene3d_render_mode), on = sheet == Sheet.Modes, role = Role.Button, named = false) { onSheet(Sheet.Modes) }
            PillTool(R.drawable.ic_r_light_mode, stringResource(R.string.scene3d_lighting), on = sheet == Sheet.Lights, role = Role.Button, named = false) { onSheet(Sheet.Lights) }
            if (scene.nodes.size > 1) {
                PillTool(R.drawable.ic_r_account_tree, stringResource(R.string.scene3d_parts), on = sheet == Sheet.Parts, role = Role.Button, named = false) { onSheet(Sheet.Parts) }
            }
            PillTool(R.drawable.ic_r_flip, stringResource(R.string.scene3d_section), on = sheet == Sheet.Section, role = Role.Button, named = false) { onSheet(Sheet.Section) }
            if (!compact) {
                PillAction(done, onDone)
            } else {
                Box(
                    Modifier.size(PILL_ITEM).clip(CAPSULE).background(t.contrast).clickable(role = Role.Button, onClick = onDone).semantics { contentDescription = done },
                    contentAlignment = Alignment.Center,
                ) { Icon(painterResource(R.drawable.ic_r_check), null, Modifier.size(24.dp), tint = t.onContrast) }
            }
        }
    }
}

/** Done's word in its capsule, about: what the bar keeps for it beside the tools' 48 dp each. */
private val DONE_WIDTH = 88.dp

/**
 * A toolbar's sheet: complete on its first frame, no scrim (the model stays in sight while a choice applies at once), at
 * most half the window tall so the model shows above it, its rows scrolling.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ChoiceSheet(title: String, onDismiss: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    val t = LocalTokens.current
    val half = (LocalConfiguration.current.screenHeightDp / 2).dp
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, scrimColor = Color.Transparent, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        Text(title, Modifier.padding(horizontal = 20.dp, vertical = 8.dp).semantics { heading() }, style = MaterialTheme.typography.titleMedium, color = t.text)
        Column(Modifier.fillMaxWidth().heightIn(max = half).verticalScroll(rememberScrollState()).padding(horizontal = 8.dp).padding(bottom = 16.dp), content = content)
    }
}

/** One of a choice: 48 dp, the selected one lit (its own rounded cell) with a check at its end. */
@Composable
private fun Choice(text: String, selected: Boolean, onClick: () -> Unit) {
    val t = LocalTokens.current
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp).clip(MaterialTheme.shapes.small).background(if (selected) t.layer03 else Color.Transparent)
            .selectable(selected, role = Role.RadioButton, onClick = onClick).padding(horizontal = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(text, Modifier.weight(1f).padding(vertical = 12.dp), color = t.text, style = MaterialTheme.typography.labelLarge, fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium)
        if (selected) Icon(painterResource(R.drawable.ic_m_check), null, Modifier.size(24.dp), tint = t.text)
    }
}

/** Parts: each node indented under its parent, its eye hiding or showing it (and what hangs under it), Show all under them. */
@Composable
private fun Parts(scene: Scene3D, rev: Int, changed: () -> Unit) {
    val t = LocalTokens.current
    val shown = remember(rev) { scene.nodeVisibility() }
    val numbered = stringResource(R.string.scene3d_part_n)
    val depths = remember(scene) {
        IntArray(scene.nodes.size) { i ->
            var d = 0
            var p = scene.nodes[i].parent
            // Bounded: a damaged file's parents could loop.
            while (p >= 0 && p < scene.nodes.size && d < 16) {
                d++
                p = scene.nodes[p].parent
            }
            d
        }
    }
    scene.nodes.forEachIndexed { i, node ->
        val name = node.name.trim().ifEmpty { String.format(numbered, (i + 1).toString()) }
        val on = shown.getOrElse(i) { true }
        val label = stringResource(if (on) R.string.scene3d_hide_part else R.string.scene3d_show_part, name)
        Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(start = (12 + depths[i] * 16).dp), verticalAlignment = Alignment.CenterVertically) {
            Text(name, Modifier.weight(1f), color = if (on) t.text else t.textMuted, style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
            Box(
                Modifier.size(48.dp).clip(CAPSULE).clickable(role = Role.Switch) {
                    scene.setNodeVisible(i, !on)
                    changed()
                }.semantics { contentDescription = label },
                contentAlignment = Alignment.Center,
            ) {
                Icon(painterResource(if (on) R.drawable.ic_r_visibility else R.drawable.ic_r_visibility_off), null, Modifier.size(24.dp), tint = if (on) t.icon else t.textMuted)
            }
        }
    }
    Spacer(Modifier.size(8.dp))
    Choice(stringResource(R.string.scene3d_show_all), false) {
        for (i in scene.nodes.indices) scene.setNodeVisible(i, true)
        changed()
    }
}

/** Cross-section: Off or the axis it cuts across, and, while it cuts, where (0–100 %), applied as it moves. */
@Composable
private fun Section(axis: Int, at: Float, onChange: (Int, Float) -> Unit) {
    val t = LocalTokens.current
    val choices = listOf(-1 to R.string.scene3d_section_off, Native.MODEL_3D_AXIS_X to R.string.scene3d_axis_x, Native.MODEL_3D_AXIS_Y to R.string.scene3d_axis_y, Native.MODEL_3D_AXIS_Z to R.string.scene3d_axis_z)
    SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 8.dp)) {
        choices.forEachIndexed { i, (a, label) ->
            SegmentedButton(
                selected = axis == a,
                onClick = { onChange(a, at) },
                shape = SegmentedButtonDefaults.itemShape(i, choices.size, MaterialTheme.shapes.small),
                icon = {},
                colors = SegmentedButtonDefaults.colors(activeContainerColor = t.layer03, activeContentColor = t.text, inactiveContainerColor = t.bgBase, inactiveContentColor = t.textMuted, activeBorderColor = t.border, inactiveBorderColor = t.border),
            ) { Text(stringResource(label), maxLines = 1) }
        }
    }
    if (axis < 0) return
    val locale = LocalConfiguration.current.locales[0]
    val percent = remember(locale) { NumberFormat.getPercentInstance(locale) }
    val shown = percent.format(at.toDouble())
    Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
        Text(stringResource(R.string.scene3d_section_position), color = t.text, style = MaterialTheme.typography.labelLarge)
        Text(shown, color = t.textMuted, style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum"))
    }
    Slider(
        value = at,
        onValueChange = { onChange(axis, it) },
        valueRange = 0f..1f,
        colors = SliderDefaults.colors(thumbColor = t.text, activeTrackColor = t.text, inactiveTrackColor = t.layer03),
        modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp).semantics { stateDescription = shown },
    )
}

/** The 15 render modes ISO 32000 names, surfaces first, then lines and points, then boxes. */
private val MODES = listOf(
    Native.MODEL_3D_MODE_SOLID to R.string.scene3d_solid,
    Native.MODEL_3D_MODE_SOLID_WIREFRAME to R.string.scene3d_solid_wireframe,
    Native.MODEL_3D_MODE_SOLID_OUTLINE to R.string.scene3d_solid_outline,
    Native.MODEL_3D_MODE_TRANSPARENT to R.string.scene3d_transparent,
    Native.MODEL_3D_MODE_TRANSPARENT_WIREFRAME to R.string.scene3d_transparent_wireframe,
    Native.MODEL_3D_MODE_ILLUSTRATION to R.string.scene3d_illustration,
    Native.MODEL_3D_MODE_SHADED_ILLUSTRATION to R.string.scene3d_shaded_illustration,
    Native.MODEL_3D_MODE_WIREFRAME to R.string.scene3d_wireframe,
    Native.MODEL_3D_MODE_SHADED_WIREFRAME to R.string.scene3d_shaded_wireframe,
    Native.MODEL_3D_MODE_HIDDEN_WIREFRAME to R.string.scene3d_hidden_wireframe,
    Native.MODEL_3D_MODE_VERTICES to R.string.scene3d_vertices,
    Native.MODEL_3D_MODE_SHADED_VERTICES to R.string.scene3d_shaded_vertices,
    Native.MODEL_3D_MODE_BOUNDING_BOX to R.string.scene3d_bounding_box,
    Native.MODEL_3D_MODE_TRANSPARENT_BOUNDING_BOX to R.string.scene3d_transparent_bounding_box,
    Native.MODEL_3D_MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE to R.string.scene3d_transparent_bounding_box_outline,
)

/** The 12 lighting schemes ISO 32000 names, the file's own first. */
private val LIGHTS = listOf(
    Native.MODEL_3D_LIGHT_ARTWORK to R.string.scene3d_light_artwork,
    Native.MODEL_3D_LIGHT_CAD to R.string.scene3d_light_cad,
    Native.MODEL_3D_LIGHT_WHITE to R.string.scene3d_light_white,
    Native.MODEL_3D_LIGHT_DAY to R.string.scene3d_light_day,
    Native.MODEL_3D_LIGHT_NIGHT to R.string.scene3d_light_night,
    Native.MODEL_3D_LIGHT_HARD to R.string.scene3d_light_hard,
    Native.MODEL_3D_LIGHT_PRIMARY to R.string.scene3d_light_primary,
    Native.MODEL_3D_LIGHT_BLUE to R.string.scene3d_light_blue,
    Native.MODEL_3D_LIGHT_RED to R.string.scene3d_light_red,
    Native.MODEL_3D_LIGHT_CUBE to R.string.scene3d_light_cube,
    Native.MODEL_3D_LIGHT_HEADLAMP to R.string.scene3d_light_headlamp,
    Native.MODEL_3D_LIGHT_NONE to R.string.scene3d_light_none,
)