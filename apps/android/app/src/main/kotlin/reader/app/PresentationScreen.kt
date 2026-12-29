package reader.app

import android.graphics.Bitmap
import android.os.SystemClock
import android.provider.Settings
import android.view.KeyEvent
import android.view.Window
import android.view.WindowManager
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.mandatorySystemGestures
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameMillis
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.core.graphics.createBitmap
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.nio.ByteBuffer
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.roundToLong
import kotlin.math.sqrt
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import reader.app.ui.LocalTokens
import reader.engine.Cancel
import reader.engine.Document
import reader.engine.Link
import reader.engine.NamedAction
import reader.engine.PagePresentation
import reader.engine.PageTheme
import reader.engine.TransitionFrame
import reader.engine.TransitionLayer
import reader.engine.TransitionPlan
import reader.ffi.Native
import reader.pages.Pages

/** How long the HUD stays after it shows or is used. */
private const val HUD_MS = 2500L

/** Its fade as it leaves on its own (DESIGN.md: leaving may fade, about .2 s). */
private const val HUD_FADE_MS = 200

/**
 * The most pixels a slide is drawn at (2048²): three are kept (the one shown and those either side of it), 16 MB each at
 * most, and a mask transition's reveal takes one more with its two buffers.
 */
private const val SLIDE_PIXELS = 2048f * 2048f

/** A swipe that turns the slide: this far across, and more across than down. */
private val SWIPE = 48.dp

/**
 * View ▸ Present: the document full screen on black, a page at a time, each arriving with its own transition (its /Trans, as
 * the core's plan plays it) and leaving after its /Dur when it has one. A side tapped or a swipe turns the page, the middle
 * shows the HUD; a link is followed, a page link with its page's transition. Back, Esc and the HUD's Exit leave at the page
 * reached ([onExit]); the reader shows it.
 */
@Composable
internal fun Presentation(model: ReaderModel, pages: Pages, start: Int, keys: Keys, window: Window, onPrint: (() -> Unit)?, onUri: (String) -> Unit, onExit: (Int) -> Unit) {
    val context = LocalContext.current
    val density = LocalDensity.current
    val scope = rememberCoroutineScope()
    // Remove animations (Settings ▸ Accessibility): the core plays each transition as it should be then, and /Dur waits for Play.
    val still = remember { Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f }
    // The page theme is frozen for the show: slides keep the look they started with.
    val theme = remember(pages) { pages.pageTheme }
    val viewRotation by model.viewRotation.collectAsStateWithLifecycle()
    val show = remember(pages) { Show(model, pages, start, still, theme, scope, viewRotation) }
    SideEffect {
        show.onPrint = onPrint
        show.onUri = onUri
    }
    val exit = { onExit(show.page) }

    // Full screen: the system bars hidden (a swipe from an edge shows them for a moment) and the screen kept on, both put
    // back as they were on leaving. The slides go once the frame that last drew them is done.
    DisposableEffect(window) {
        val decor = window.decorView
        val controller = WindowCompat.getInsetsController(window, decor)
        controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
        val awake = window.attributes.flags and WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON != 0
        if (!awake) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        onDispose {
            controller.show(WindowInsetsCompat.Type.systemBars())
            if (!awake) window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            show.stop()
            decor.post(show::recycle)
        }
    }
    BackHandler(onBack = exit)
    // A keyboard: the presentation's keys before the reader's; the system's (volume, Back) go on to it.
    DisposableEffect(keys) {
        val before = keys.handler
        keys.handler = handler@{ e ->
            val act: (() -> Unit)? = when (e.keyCode) {
                KeyEvent.KEYCODE_SPACE -> if (e.isShiftPressed) show::previous else show::next
                KeyEvent.KEYCODE_DPAD_RIGHT, KeyEvent.KEYCODE_DPAD_DOWN, KeyEvent.KEYCODE_PAGE_DOWN, KeyEvent.KEYCODE_ENTER -> show::next
                KeyEvent.KEYCODE_DPAD_LEFT, KeyEvent.KEYCODE_DPAD_UP, KeyEvent.KEYCODE_PAGE_UP -> show::previous
                KeyEvent.KEYCODE_MOVE_HOME -> show::first
                KeyEvent.KEYCODE_MOVE_END -> show::last
                KeyEvent.KEYCODE_P -> show::togglePause
                KeyEvent.KEYCODE_ESCAPE -> exit
                else -> null
            }
            if (act == null) return@handler !e.isSystem
            if (e.action == KeyEvent.ACTION_DOWN && (e.repeatCount == 0 || act != exit)) act()
            true
        }
        onDispose { keys.handler = before }
    }

    // /Dur: counted once the page has arrived (its transition done), held while a finger is down, stopped by Pause (and, under
    // Reduce Motion, until Play); Play goes on from the time left. Never past the last page.
    LaunchedEffect(show.page, show.arrived, show.paused, show.held, show.dwell) {
        if (!show.arrived || show.paused || show.held || !show.autoAdvances) return@LaunchedEffect
        var last = SystemClock.uptimeMillis()
        while (show.left > 0) {
            // Each frame while its line drains; with animations off (no line), a few times a second.
            if (still) delay(100) else withFrameMillis { }
            val now = SystemClock.uptimeMillis()
            show.left -= now - last
            last = now
        }
        show.next()
    }
    // The HUD leaves after a while untouched: complete the frame it's shown, fading as it goes (at once under Reduce Motion).
    LaunchedEffect(show.hud, show.poked) {
        if (!show.hud) return@LaunchedEffect
        delay(HUD_MS)
        show.hud = false
    }

    val remote by model.remote.collectAsStateWithLifecycle()
    val nextLabel = stringResource(R.string.next_slide)
    val previousLabel = stringResource(R.string.previous_slide)
    val spoken = stringResource(R.string.page_of_count, show.page + 1, show.count)
    Box(Modifier.fillMaxSize().background(Color.Black).onSizeChanged { show.resize(it, density.density) }) {
        // The stage: what the pills don't cover (they're its siblings, over it, so a touch on one stays with it).
        Canvas(
            Modifier.fillMaxSize()
                .semantics {
                    contentDescription = spoken
                    customActions = listOf(
                        CustomAccessibilityAction(nextLabel) { show.next(); true },
                        CustomAccessibilityAction(previousLabel) { show.previous(); true },
                    )
                }
                .pointerInput(show) {
                    val swipe = SWIPE.toPx()
                    awaitEachGesture {
                        val down = awaitFirstDown()
                        show.held = true
                        var up: Offset? = null
                        try {
                            while (true) {
                                val c = awaitPointerEvent().changes.firstOrNull { it.id == down.id } ?: break
                                if (!c.pressed) {
                                    up = c.position
                                    break
                                }
                            }
                        } finally {
                            show.held = false
                        }
                        val at = up ?: return@awaitEachGesture
                        val d = at - down.position
                        when {
                            abs(d.x) >= swipe && abs(d.x) > abs(d.y) -> if (d.x < 0) show.next() else show.previous()
                            d.getDistance() <= viewConfiguration.touchSlop -> show.tap(at, size.width)
                        }
                    }
                },
        ) { show.draw(this) }
        Column(
            // Clear of the system's swipe up too: with the bars hidden, safeDrawing has no foot, and Exit sat in the gesture area.
            Modifier.align(Alignment.BottomCenter).windowInsetsPadding(WindowInsets.safeDrawing.union(WindowInsets.mandatorySystemGestures.only(WindowInsetsSides.Bottom)))
                .padding(start = 16.dp, end = 16.dp, bottom = 16.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // A link to another file whose name is refused: said where the pills sit, until it's closed.
            (remote as? ReaderModel.Remote.Blocked)?.let { b -> ErrorPill(stringResource(R.string.gotor_blocked, b.name), null, {}, model::dismissRemote) }
            AnimatedVisibility(show.hud, enter = EnterTransition.None, exit = if (still) ExitTransition.None else fadeOut(tween(HUD_FADE_MS))) {
                Hud(show, onExit = exit)
            }
        }
    }
}

/**
 * The presentation's controls, one capsule: Previous, the page (tabular figures), Next, Pause or Play while the page
 * advances on its own (its time left draining along the pill's foot), and Exit, the trailing primary capsule.
 */
@Composable
private fun Hud(show: Show, onExit: () -> Unit) {
    val t = LocalTokens.current
    val page = show.page
    val auto = show.autoAdvances
    val line = t.accent
    val spoken = stringResource(R.string.page_of_count, page + 1, show.count)
    Pill(
        Modifier.widthIn(max = 640.dp),
        overlay = {
            if (auto && !show.still) {
                Box(Modifier.matchParentSize().drawWithContent {
                    drawContent()
                    val dwell = show.dwell ?: return@drawWithContent
                    val w = if (dwell <= 0L) 0f else size.width * (show.left.coerceIn(0L, dwell).toFloat() / dwell)
                    val h = 2.dp.toPx()
                    val x = if (layoutDirection == LayoutDirection.Rtl) size.width - w else 0f
                    drawRect(line, topLeft = Offset(x, size.height - h), size = Size(w, h))
                })
            }
        },
    ) {
        HudButton(R.drawable.ic_r_chevron_left, stringResource(R.string.previous_slide)) {
            show.poke()
            show.previous()
        }
        Text(
            stringResource(R.string.page_of, page + 1, show.count),
            Modifier.padding(horizontal = 8.dp).clearAndSetSemantics { contentDescription = spoken },
            // Left to right in every language, as the page pill: "3 / 24", not "24 / 3".
            style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum", textDirection = TextDirection.Ltr),
            color = t.text,
            maxLines = 1,
        )
        HudButton(R.drawable.ic_r_chevron_right, stringResource(R.string.next_slide)) {
            show.poke()
            show.next()
        }
        if (auto) {
            HudButton(if (show.paused) R.drawable.ic_r_play else R.drawable.ic_r_pause, stringResource(if (show.paused) R.string.resume_auto_advance else R.string.pause_auto_advance)) {
                show.poke()
                show.togglePause()
            }
        }
        Spacer(Modifier.width(PILL_INSET))
        PillAction(stringResource(R.string.exit_presentation), onExit)
    }
}

/** A HUD control: a 48 dp capsule, its icon 24 dp, named for a screen reader. */
@Composable
private fun HudButton(icon: Int, label: String, onClick: () -> Unit) {
    Box(Modifier.size(PILL_ITEM).clip(CAPSULE).clickable(role = Role.Button, onClick = onClick).semantics { contentDescription = label }, contentAlignment = Alignment.Center) {
        Icon(painterResource(icon), null, Modifier.size(24.dp), tint = LocalTokens.current.icon)
    }
}

/**
 * A mask transition's new page as revealed so far (Dissolve, Glitter, the diagonal Wipe): the core copies the cells each frame
 * uncovers from the page's pixels into [dst], which is put into [bitmap] (transparent where nothing shows yet).
 */
private class Reveal(page: Bitmap) {
    val w = page.width
    val h = page.height
    private val src: ByteBuffer = ByteBuffer.allocateDirect(w * h * 4).also {
        page.copyPixelsToBuffer(it)
        it.rewind()
    }
    private val dst: ByteBuffer = ByteBuffer.allocateDirect(w * h * 4)
    val bitmap = createBitmap(w, h).apply { eraseColor(0) }
    val image = bitmap.asImageBitmap()
    private var shown = 0f

    /** The cells revealed by progress [t]: only those since the last frame are copied. */
    fun advance(plan: TransitionPlan, t: Float) {
        if (t <= shown && shown > 0f) return
        if (plan.applyMaskDelta(dst, src, w, h, shown, t)) {
            dst.rewind()
            bitmap.copyPixelsFromBuffer(dst)
            dst.rewind()
        }
        shown = t
    }
}

/** A page's picture for the presentation, drawn off the main thread at the size it shows; [drawn] once it's there. */
private class Slide {
    @Volatile var cancel: Cancel? = null
    @Volatile var drawn: Bitmap? = null
    lateinit var bitmap: Deferred<Bitmap?>
}

/** A transition's frame: the core's [sample] and the pictures its layers draw. */
private class Frame(val sample: TransitionFrame, val old: ImageBitmap, val new: ImageBitmap, val reveal: Reveal?)

/**
 * The presentation's state, on the main thread: the page shown and its pictures, the transition in flight, /Dur's time left,
 * the HUD. A page arrives once its picture is drawn (the one before stays till then: no blank frame), the pictures either
 * side of it drawn next, so turning on finds them ready.
 */
@Stable
private class Show(private val model: ReaderModel, private val pages: Pages, start: Int, val still: Boolean, private val theme: PageTheme, private val scope: CoroutineScope, private val rotation: Int = 0) {
    private val doc: Document = pages.doc
    val count = doc.pageCount
    var onPrint: (() -> Unit)? = null
    var onUri: (String) -> Unit = {}

    var page by mutableIntStateOf(start.coerceIn(0, max(0, count - 1)))
        private set
    /** The page's transition is done (or it had none): /Dur counts from here. */
    var arrived by mutableStateOf(false)
        private set
    /** The page's /Dur in milliseconds (null: it doesn't advance on its own), and what's left of it. */
    var dwell by mutableStateOf<Long?>(null)
        private set
    var left by mutableLongStateOf(0L)
    var paused by mutableStateOf(still)
    var held by mutableStateOf(false)
    var hud by mutableStateOf(true)
    var poked by mutableIntStateOf(0)
        private set
    val autoAdvances get() = dwell != null && page < count - 1

    private var stage = IntSize.Zero
    // The stage in page-display orientation (width and height swapped for a quarter turn).
    private val stageW get() = if (rotation == 90 || rotation == 270) stage.height else stage.width
    private val stageH get() = if (rotation == 90 || rotation == 270) stage.width else stage.height
    // Pixels a stage unit: the core's plan works in dp, so Blinds' slats are as many on every screen.
    private var unit = 1f
    private var shown by mutableStateOf<ImageBitmap?>(null)
    private var shownPage = -1
    private var frame by mutableStateOf<Frame?>(null)
    private val slides = HashMap<Int, Slide>()
    private val links = HashMap<Int, List<Link>>()
    private val clip = Path()
    private var nav: Job? = null
    private var navs = 0

    fun next() = go(page + 1)
    fun previous() = go(page - 1)
    fun first() = go(0)
    fun last() = go(count - 1)

    fun togglePause() {
        if (autoAdvances) paused = !paused
    }

    fun poke() {
        hud = true
        poked++
    }

    /** The stage's size: the first shows the page; a new one (a rotation, a resized window) draws the pictures again for it. */
    fun resize(size: IntSize, px: Float) {
        if (size == stage || size.width <= 0 || size.height <= 0 || count == 0) return
        val first = stage == IntSize.Zero
        stage = size
        unit = px
        if (first) return land(page)
        // The old pictures show, fitted again, until the new ones are drawn.
        finish()
        for (s in slides.values) s.cancel?.cancel()
        slides.clear()
        val p = page
        scope.launch {
            val b = slide(p).bitmap.await() ?: return@launch
            if (page == p && frame == null) {
                shown = b.asImageBitmap()
                shownPage = p
            }
            around(p)
        }
    }

    /** A tap at [at] on a stage [width] wide: a link there is followed; else a side turns the page, the middle shows or hides the HUD. */
    fun tap(at: Offset, width: Int) {
        linkAt(at)?.let { return follow(it) }
        when {
            at.x < width / 3f -> previous()
            at.x > width * 2f / 3f -> next()
            else -> if (hud) hud = false else poke()
        }
    }

    /** A viewer command: pages turn with their transitions, Back and Forward through the reader's history, Print its dialog. */
    fun command(a: NamedAction) {
        when (a.code) {
            Native.NAMED_PRINT -> onPrint?.invoke()
            Native.NAMED_GO_BACK -> model.historyBack(page, 0f)?.let { go(it.page) }
            Native.NAMED_GO_FORWARD -> model.historyForward(page, 0f)?.let { go(it.page) }
            else -> a.targetPage(page, count)?.let(::jump)
        }
    }

    private fun follow(l: Link) {
        when (l.kind) {
            Link.NAMED -> l.named?.let(::command)
            Link.GOTOR -> l.remote?.let(model::followRemote)
            Link.URI -> l.uri?.let(onUri)
            Link.SET_OCG_STATE -> {
                l.ocgActionJson?.let(model::applySetOcgState)
                if (l.page >= 0) jump(l.page)
            }
            Link.GOTO -> if (l.page >= 0) jump(l.page)
        }
    }

    // A link's page: Back comes here again.
    private fun jump(to: Int) {
        if (to == page || to !in 0 until count) return
        model.pushHistory(page, 0f)
        go(to)
    }

    private fun linkAt(at: Offset): Link? {
        val r = rect(page)
        val s = doc.pageSizes.getOrNull(page) ?: return null
        if (s.width <= 0f || s.height <= 0f) return null
        val vx = when (rotation) {
            90 -> at.y
            180 -> stage.width - at.x
            270 -> stage.height - at.y
            else -> at.x
        }
        val vy = when (rotation) {
            90 -> stage.width - at.x
            180 -> stage.height - at.y
            270 -> at.x
            else -> at.y
        }
        if (vx < r.left || vx > r.right || vy < r.top || vy > r.bottom) return null
        val k = min(stageW / s.width, stageH / s.height)
        val x = (vx - r.left) / k
        val y = (vy - r.top) / k
        return links[page]?.firstOrNull { x >= it.left && x <= it.right && y >= it.top && y <= it.bottom }
    }

    /** [p] shown at once, no transition: the first page, its picture drawn first (the page's preview meanwhile). */
    private fun land(p: Int) {
        val token = ++navs
        nav?.cancel()
        nav = scope.launch {
            val pres = async(Dispatchers.Default) { doc.pagePresentation(p) }
            val b = slide(p).bitmap.await()
            val dur = pres.await()?.duration
            if (token != navs) return@launch
            if (b != null) {
                shown = b.asImageBitmap()
                shownPage = p
            }
            hold(dur)
            arrived = true
            around(p)
        }
    }

    /**
     * To page [to] (out of range: nothing, so the ends never wrap), with its transition from the page shown. The page shown
     * stays until the new one's picture is drawn; one in flight lands at once and the next starts from it.
     */
    private fun go(to: Int) {
        if (stage == IntSize.Zero || to !in 0 until count || to == page) return
        val from = page
        finish()
        val token = ++navs
        nav?.cancel()
        page = to
        arrived = false
        nav = scope.launch {
            val pres = async(Dispatchers.Default) { doc.pagePresentation(to) }
            val drawn = slide(to).bitmap.await()
            val p = pres.await()
            if (token != navs) return@launch
            hold(p?.duration)
            val old = shown?.takeIf { shownPage == from }
            val new = drawn?.asImageBitmap()
            val plan = if (p?.transition != null && old != null && drawn != null) plan(p, from, to) else null
            try {
                if (plan != null && old != null && drawn != null && new != null) play(plan, old, drawn, new, token)
            } finally {
                plan?.close()
                if (token == navs) {
                    frame = null
                    if (new != null) {
                        shown = new
                        shownPage = to
                    }
                    arrived = true
                    around(to)
                }
            }
        }
    }

    private fun hold(seconds: Float?) {
        dwell = seconds?.let { (it * 1000).roundToLong().coerceAtLeast(0L) }
        left = dwell ?: 0L
    }

    /** The core's plan for [from] to [to] on this stage (in dp), or null for a cut. */
    private suspend fun plan(p: PagePresentation, from: Int, to: Int): TransitionPlan? {
        val o = rect(from)
        val n = rect(to)
        val u = unit
        val w = stageW / u
        val h = stageH / u
        return withContext(Dispatchers.Default) {
            val plan = TransitionPlan(p, still, from, to, w, h, floatArrayOf(o.left / u, o.top / u, o.right / u, o.bottom / u), floatArrayOf(n.left / u, n.top / u, n.right / u, n.bottom / u))
            if (plan.valid && plan.durationMs > 0) plan else null.also { plan.close() }
        }
    }

    /** The transition, a frame of the core's plan each display frame (60 or 120 a second), until it's done. */
    private suspend fun play(plan: TransitionPlan, old: ImageBitmap, drawn: Bitmap, new: ImageBitmap, token: Int) {
        val reveal = if (plan.hasMask) withContext(Dispatchers.Default) { runCatching { Reveal(drawn) }.getOrNull() } else null
        val length = plan.durationMs * 1_000_000L
        var begin = -1L
        while (token == navs) {
            val now = withFrameNanos { it }
            if (begin < 0) begin = now
            val t = ((now - begin).toFloat() / length).coerceIn(0f, 1f)
            val sample = plan.sample(t) ?: return
            reveal?.advance(plan, t)
            frame = Frame(sample, old, new, reveal)
            if (sample.done || t >= 1f) return
        }
    }

    // A transition in flight lands: its page shown alone.
    private fun finish() {
        val f = frame ?: return
        frame = null
        shown = f.new
        shownPage = page
    }

    /** Keeps the pictures of [p] and the pages either side of it (drawing those that aren't yet), and [p]'s links; the rest go. */
    private fun around(p: Int) {
        val keep = (p - 1)..(p + 1)
        val each = slides.entries.iterator()
        while (each.hasNext()) {
            val (k, s) = each.next()
            if (k !in keep) {
                s.cancel?.cancel()
                each.remove()
            }
        }
        links.keys.retainAll { it in keep }
        if (p + 1 < count) slide(p + 1)
        if (p - 1 >= 0) slide(p - 1)
        if (links[p] == null) scope.launch {
            val l = withContext(Dispatchers.Default) { runCatching { doc.links(p) }.getOrDefault(emptyList()) }
            links[p] = l
        }
    }

    /** [p]'s picture at the size it shows (at most [SLIDE_PIXELS]), drawn on a worker once. */
    private fun slide(p: Int): Slide = slides.getOrPut(p) {
        val r = rect(p)
        var w = r.width
        var h = r.height
        val over = w * h / SLIDE_PIXELS
        if (over > 1f) {
            val k = sqrt(over)
            w /= k
            h /= k
        }
        val bw = w.roundToInt().coerceAtLeast(1)
        val bh = h.roundToInt().coerceAtLeast(1)
        val points = doc.pageSizes.getOrNull(p)?.width?.takeIf { it > 0f } ?: bw.toFloat()
        val s = Slide()
        s.bitmap = scope.async(Dispatchers.Default) {
            Cancel().use { c ->
                s.cancel = c
                try {
                    val b = createBitmap(bw, bh).apply { setHasAlpha(false) }
                    if (doc.renderInto(p, bw / points, 0, 0, bw, bh, b, c, theme = theme) == Document.FAILED) null else b.also { s.drawn = it }
                } catch (_: OutOfMemoryError) {
                    null
                }
            }
        }
        s
    }

    /** [p] fitted in the stage and centred, in pixels (page-display orientation). */
    private fun rect(p: Int): Rect {
        val s = doc.pageSizes.getOrNull(p) ?: return Rect.Zero
        if (s.width <= 0f || s.height <= 0f) return Rect.Zero
        val sw = stageW
        val sh = stageH
        val k = min(sw / s.width, sh / s.height)
        val w = s.width * k
        val h = s.height * k
        val l = (sw - w) / 2
        val t = (sh - h) / 2
        return Rect(l, t, l + w, t + h)
    }

    fun draw(d: DrawScope) = with(d) {
        val body: DrawScope.() -> Unit = body@{
            val f = frame
            if (f != null) {
                for (l in f.sample.layers) {
                    if (!l.present) continue
                    val img = when {
                        l.source == Native.LAYER_OLD -> f.old
                        l.mask != Native.TRANS_MASK_NONE && f.reveal != null -> f.reveal.image
                        else -> f.new
                    }
                    layer(l, img)
                }
                return@body
            }
            val img = shown
            if (img != null && shownPage == page) return@body image(img, rect(page))
            // Not drawn yet (the first page, or a picture that couldn't be): the page's preview, else the page before.
            val preview = pages.preview(page)
            if (preview != null) image(preview.asImageBitmap(), rect(page)) else if (img != null) image(img, rect(shownPage))
        }
        if (rotation == 0) return@with body()
        withTransform({
            when (rotation) {
                90 -> { translate(stage.width.toFloat(), 0f); rotate(90f, pivot = Offset.Zero) }
                180 -> { translate(stage.width.toFloat(), stage.height.toFloat()); rotate(180f, pivot = Offset.Zero) }
                270 -> { translate(0f, stage.height.toFloat()); rotate(270f, pivot = Offset.Zero) }
            }
        }) { body() }
    }

    /** One layer of a transition's frame: its rectangle (stage dp), clipped to the union of its clips, moved, scaled about its middle, faded. */
    private fun DrawScope.layer(l: TransitionLayer, img: ImageBitmap) {
        val u = unit
        val r = Rect(l.left * u, l.top * u, (l.left + l.width) * u, (l.top + l.height) * u)
        val body: DrawScope.() -> Unit = {
            withTransform({
                translate(l.offsetX * u, l.offsetY * u)
                scale(l.scale, l.scale, r.center)
            }) { image(img, r, l.opacity) }
        }
        if (l.clipCount == 0) return body()
        clip.rewind()
        val c = l.clips
        for (k in 0 until l.clipCount) clip.addRect(Rect(c[4 * k] * u, c[4 * k + 1] * u, c[4 * k + 2] * u, c[4 * k + 3] * u))
        clipPath(clip, block = body)
    }

    private fun DrawScope.image(img: ImageBitmap, r: Rect, alpha: Float = 1f) {
        if (alpha <= 0f || r.width <= 0f || r.height <= 0f) return
        drawImage(
            img, srcOffset = IntOffset.Zero, srcSize = IntSize(img.width, img.height),
            dstOffset = IntOffset(r.left.roundToInt(), r.top.roundToInt()), dstSize = IntSize(r.width.roundToInt(), r.height.roundToInt()),
            alpha = alpha.coerceIn(0f, 1f), filterQuality = FilterQuality.Low,
        )
    }

    /** Leaving: nothing more is drawn or turned to. */
    fun stop() {
        ++navs
        nav?.cancel()
        for (s in slides.values) s.cancel?.cancel()
    }

    /** After the last frame that drew them: the pictures' memory goes at once, not at the next collection. */
    fun recycle() {
        frame = null
        shown = null
        for (s in slides.values) s.drawn?.recycle()
        slides.clear()
        links.clear()
    }
}
