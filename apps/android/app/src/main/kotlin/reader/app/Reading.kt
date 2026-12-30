package reader.app

import android.content.Context
import android.util.Log
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.SliderState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.edit
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withContext
import reader.app.ui.DarkTokens
import reader.app.ui.LightTokens
import reader.app.ui.LocalTokens
import reader.app.ui.TokensTheme
import reader.app.ui.paperAccent
import reader.app.ui.rememberOpenSheet
import reader.app.ui.themed
import reader.engine.Cancel
import reader.engine.Document
import reader.engine.FlowBlock
import reader.engine.OutlineItem
import reader.engine.flow
import reader.app.ui.fadedVerticalScroll
import reader.app.ui.scrollEdgeFade

/**
 * Reading mode's state for a document: on or off (remembered per document: it reopens in the mode it
 * was left in), the reading style (the same for every document), the flow on screen, and where it
 * begins. As iOS's ReaderSession keeps it.
 */
class Reading(private val context: Context, private val key: String?, page: Int = 0, y: Float = 0f) {
    var on by mutableStateOf(key != null && remembered(context).contains(key))
        private set
    var style by mutableStateOf(ReadingStyle.saved(context))
        private set
    /** The flow, while it shows. */
    var flow: FlowView? = null
    /** Where the flow begins: the page and point (page points) the pages showed, and whether to mark it. */
    // A document reopened in reading mode begins where reading stopped ([page], [y] from its
    // recent), as iOS's ReaderSession does: with nothing here the flow opened at the document's
    // top, however far down the reader had got.
    var start: Triple<Int, Float, Boolean>? = if (on) Triple(page, y, false) else null
    private var switchedAt = 0L

    /** Into reading mode at the place the pages show ([page], [y] points down it), or out of it. */
    fun set(on: Boolean, page: Int = 0, y: Float = 0f) {
        if (on == this.on) return
        if (on) {
            start = Triple(page, y, true)
            switchedAt = android.os.SystemClock.uptimeMillis()
        }
        this.on = on
        val all = remembered(context).toMutableSet()
        if (key != null) if (on) all.add(key) else all.remove(key)
        context.getSharedPreferences(ReadingStyle.PREFS, Context.MODE_PRIVATE).edit { putStringSet(DOCUMENTS, all) }
        if (!on) flow = null
    }

    fun restyle(s: ReadingStyle) {
        style = s
        s.save(context)
    }

    /** The flow's first window is on screen. */
    fun shown() {
        if (switchedAt > 0) {
            Log.i("reader", "reading switch-ms=${android.os.SystemClock.uptimeMillis() - switchedAt}")
            switchedAt = 0
        }
    }

    companion object {
        private const val DOCUMENTS = "documents"
        private fun remembered(context: Context): Set<String> = context.getSharedPreferences(ReadingStyle.PREFS, Context.MODE_PRIVATE).getStringSet(DOCUMENTS, emptySet()) ?: emptySet()
    }
}

/** The flow, over the pages (which keep their place under it). */
@Composable
fun ReadingSurface(
    reading: Reading,
    doc: Document,
    padTop: Int,
    padBottom: Int,
    onPage: (Int) -> Unit,
    onShowPage: (Int, Float) -> Unit,
    onUri: (String) -> Unit,
    onSettled: () -> Unit,
    onOpenImage: (FlowView.Opened) -> Unit,
    modifier: Modifier = Modifier,
) {
    val resources = LocalResources.current
    val dark = isSystemInDarkTheme()
    // The accent for the reading theme's paper, light or dark whatever the app's.
    val accent = paperAccent(AppThemeColor.current(LocalContext.current), reading.style.dark(dark)).toArgb()
    // Text selected in the flow: Back clears it first.
    var selecting by remember { mutableStateOf(false) }
    BackHandler(enabled = selecting) { reading.flow?.clearSelection() }
    val strings = remember(resources) {
        FlowView.Strings(
            noText = resources.getString(R.string.page_no_text),
            figurePage = { resources.getString(R.string.figure_page, it) },
            tablePage = { resources.getString(R.string.table_page, it) },
            asText = resources.getString(R.string.as_text),
            asOnPage = resources.getString(R.string.as_on_page),
            showOnPage = resources.getString(R.string.show_on_page),
            pageForm = resources.getString(R.string.page_form),
            openImage = resources.getString(R.string.open_image),
            share = resources.getString(R.string.share),
        )
    }
    AndroidView(
        modifier = modifier.fillMaxSize(),
        factory = { ctx ->
            FlowView(ctx, object : FlowView.Host {
                override val document get() = doc
                override val pageCount get() = doc.pageCount
                override fun onPage(page: Int) = onPage(page)
                override fun onShown(page: Int) {
                    reading.shown()
                    onPage(page)
                }
                override fun onShowPage(page: Int, y: Float) = onShowPage(page, y)
                override fun onUri(uri: String) = onUri(uri)
                override fun onSettled() = onSettled()
                override fun onOpenImage(o: FlowView.Opened) = onOpenImage(o)
                override fun onSelecting(on: Boolean) {
                    selecting = on
                }
                override val pageLabel: (Int) -> String = { resources.getString(R.string.page, it + 1) }
                override val strings = strings
            }).apply {
                setStyle(reading.style, dark)
                this.padTop = padTop
                reading.flow = this
                val (p, y, mark) = reading.start ?: Triple(0, 0f, false)
                reading.start = null
                // Once it has its size: the window there first.
                post { start(p, y, mark) }
            }
        },
        update = { v ->
            v.padTop = padTop
            v.padBottom = padBottom
            v.accent = accent
            v.setStyle(reading.style, dark)
        },
    )
    DisposableEffect(Unit) { onDispose { if (reading.flow != null) reading.flow = null } }
}

/** Reading mode's switch: a page of text, lit while reading ("Reading mode" to a screen reader). */
@Composable
fun ReadingToggle(on: Boolean, onClick: () -> Unit) {
    val t = LocalTokens.current
    val label = stringResource(R.string.reading_mode)
    // 48 dp to touch, the lit circle 40 dp inside it.
    Box(Modifier.size(48.dp).toggleable(on, role = Role.Switch) { onClick() }.semantics { contentDescription = label }, contentAlignment = Alignment.Center) {
        Box(Modifier.size(40.dp).clip(RoundedCornerShape(20.dp)).background(if (on) t.layer03 else Color.Transparent), contentAlignment = Alignment.Center) {
            Icon(painterResource(R.drawable.ic_article), null, Modifier.size(22.dp), tint = if (on) t.active else t.icon)
        }
    }
}

/**
 * Aa, while reading: the text's size, font and theme, in a short sheet on a phone (the flow clear above
 * it, to see each change) or a popover from Aa in a wide window (as iOS: a sheet on the iPhone, a
 * popover on the iPad).
 */
@Composable
fun AaButton(style: ReadingStyle, wide: Boolean, onStyle: (ReadingStyle) -> Unit) {
    val t = LocalTokens.current
    val label = stringResource(R.string.text_options)
    var open by remember { mutableStateOf(false) }
    Box {
        Box(Modifier.size(48.dp).clip(RoundedCornerShape(24.dp)).clickable(role = Role.Button) { open = true }.semantics { contentDescription = label }, contentAlignment = Alignment.Center) {
            // An icon, as the bar's others are: its size in dp, so a large font size doesn't make it outgrow them.
            Text("Aa", color = t.icon, fontSize = with(LocalDensity.current) { 17.dp.toSp() }, fontWeight = FontWeight.Medium, fontFamily = FontFamily.Serif)
        }
        if (open && wide) {
            DropdownMenu(open, onDismissRequest = { open = false }, containerColor = t.bgBase, shape = RoundedCornerShape(10.dp), border = BorderStroke(1.dp, t.border), modifier = Modifier.width(340.dp)) {
                ReadingOptions(style, onStyle, Modifier.padding(horizontal = 20.dp, vertical = 12.dp))
            }
        }
    }
    if (open && !wide) ReadingSheet(style, onStyle) { open = false }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ReadingSheet(style: ReadingStyle, onStyle: (ReadingStyle) -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, scrimColor = Color.Transparent, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        ReadingOptions(style, onStyle, Modifier.weight(1f, fill = false).fadedVerticalScroll().padding(horizontal = 20.dp).padding(bottom = 20.dp))
    }
}

@OptIn(ExperimentalMaterial3Api::class)
/**
 * Aa's choices: the size (from the system's font size, then smaller or larger), Serif or Sans, the
 * theme (Auto, Light, Sepia, Dark). Each change shows at once in the flow, which keeps its place.
 * Rune's neutrals; the accent only rings what's chosen.
 */
@Composable
private fun ReadingOptions(style: ReadingStyle, onStyle: (ReadingStyle) -> Unit, modifier: Modifier) {
    val t = LocalTokens.current
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        val sizeLabel = stringResource(R.string.text_size)
        val fromSystem = stringResource(R.string.size_from_system)
        val colors = SliderDefaults.colors(thumbColor = t.text, activeTrackColor = t.text, inactiveTrackColor = t.layer03, activeTickColor = Color.Transparent, inactiveTickColor = Color.Transparent)
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("A", color = t.textMuted, fontSize = 13.sp)
            val range = ReadingStyle.STEPS.first.toFloat()..ReadingStyle.STEPS.last.toFloat()
            val slider = remember { SliderState(style.step.toFloat(), ReadingStyle.STEPS.last - ReadingStyle.STEPS.first - 1, range) }
            Slider(
                state = slider,
                onValueChange = { v: Float ->
                    slider.value = v
                    v.roundToInt().let { s -> if (s != style.step) onStyle(style.copy(step = s)) }
                },
                modifier = Modifier.weight(1f).padding(horizontal = 12.dp).semantics {
                    contentDescription = sizeLabel
                    stateDescription = if (style.step == 0) fromSystem else (if (style.step > 0) "+" else "") + style.step
                },
                colors = colors,
                // No ticks, no stop dot: a plain neutral track.
                track = { s: SliderState -> SliderDefaults.Track(sliderState = s, colors = colors, drawStopIndicator = null, drawTick = { _: Offset, _: Color -> }) },
            )
            Text("A", color = t.textMuted, fontSize = 20.sp)
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Chip(stringResource(R.string.serif), !style.sans, Modifier.weight(1f), fontFamily = FontFamily.Serif) { onStyle(style.copy(sans = false)) }
            Chip(stringResource(R.string.sans), style.sans, Modifier.weight(1f)) { onStyle(style.copy(sans = true)) }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            for (theme in ReadingStyle.Theme.entries) ThemeButton(theme, style.theme == theme, Modifier.weight(1f)) { onStyle(style.copy(theme = theme)) }
        }
        Text(fromSystem, Modifier.fillMaxWidth(), color = t.textMuted, fontSize = 13.sp, textAlign = TextAlign.Center)
    }
}

/** A choice of Aa's: its words on the panel's paper, ringed in the accent when chosen. */
@Composable
private fun Chip(text: String, on: Boolean, modifier: Modifier, fontFamily: FontFamily? = null, onClick: () -> Unit) {
    val t = LocalTokens.current
    Box(
        modifier.heightIn(min = 48.dp).clip(RoundedCornerShape(10.dp)).background(t.bgBase)
            .border(if (on) 2.dp else 1.dp, if (on) t.accent else t.border, RoundedCornerShape(10.dp))
            .selectable(on, role = Role.RadioButton, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, color = t.text, fontSize = 15.sp, fontFamily = fontFamily, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

/** "Page 12 of 340" under the title while reading (as iOS's subtitle), the page at the middle of the view; read only here, so a page change recomposes this alone. */
@Composable
fun ReadingSubtitle(page: androidx.compose.runtime.IntState, count: Int) {
    val t = LocalTokens.current
    Text(stringResource(R.string.page_of_count, page.intValue + 1, count), color = t.textMuted, fontSize = 13.sp, lineHeight = 16.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
}

/** A theme: its paper with its ink (Auto: half light, half dark, its word on a small label of its own), ringed in the accent when chosen. */
@Composable
private fun ThemeButton(theme: ReadingStyle.Theme, on: Boolean, modifier: Modifier, onClick: () -> Unit) {
    val t = LocalTokens.current
    val light = ReadingStyle.Colors.light
    val dark = ReadingStyle.Colors.dark
    val sepia = ReadingStyle.Colors.sepia
    val name = stringResource(
        when (theme) {
            ReadingStyle.Theme.AUTO -> R.string.theme_auto
            ReadingStyle.Theme.LIGHT -> R.string.appearance_light
            ReadingStyle.Theme.SEPIA -> R.string.sepia
            ReadingStyle.Theme.DARK -> R.string.appearance_dark
        },
    )
    val paper = when (theme) {
        ReadingStyle.Theme.AUTO -> Brush.horizontalGradient(0.5f to Color(light.background), 0.5f to Color(dark.background))
        ReadingStyle.Theme.LIGHT -> SolidColor(Color(light.background))
        ReadingStyle.Theme.SEPIA -> SolidColor(Color(sepia.background))
        ReadingStyle.Theme.DARK -> SolidColor(Color(dark.background))
    }
    val ink = when (theme) {
        ReadingStyle.Theme.DARK -> Color(dark.ink)
        ReadingStyle.Theme.SEPIA -> Color(sepia.ink)
        else -> Color(light.ink)
    }
    Box(
        modifier.heightIn(min = 48.dp).clip(RoundedCornerShape(10.dp)).background(paper)
            .border(if (on) 2.dp else 1.dp, if (on) t.accent else t.border, RoundedCornerShape(10.dp))
            .selectable(on, role = Role.RadioButton, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        // Clear of its edges, smaller before it's cut (a long word at a large font size: "Dunkel").
        val label = Modifier.padding(horizontal = 6.dp).then(if (theme == ReadingStyle.Theme.AUTO) Modifier.clip(RoundedCornerShape(4.dp)).background(Color(light.background)).padding(horizontal = 6.dp, vertical = 2.dp) else Modifier)
        Text(name, label, color = ink, maxLines = 1, overflow = TextOverflow.Ellipsis, autoSize = TextAutoSize.StepBased(minFontSize = 10.sp, maxFontSize = 14.sp))
    }
}

/**
 * Reading mode's bars, Aa and Contents in the reading theme (as iOS sets the flow's light or dark);
 * sepia's paper and ink on light. [bars]: the status and navigation bars' icons too (the top bar's
 * wrapper; a sheet's leaves them).
 */
@Composable
fun ReadingChrome(reading: Reading, window: android.view.Window, bars: Boolean = true, content: @Composable () -> Unit) {
    if (!reading.on) return content()
    val system = isSystemInDarkTheme()
    val style = reading.style
    val dark = style.dark(system)
    val t = when {
        style.theme == ReadingStyle.Theme.SEPIA -> ReadingStyle.Colors.sepia.let { c ->
            LightTokens.copy(
                bgBase = Color(c.background), bgDeep = Color(c.background), layer01 = Color(0xFFEFE5CC), layer02 = Color(0xFFEFE5CC), layer03 = Color(0xFFE6D9BB),
                text = Color(c.ink), textMuted = Color(c.muted), textFaint = Color(c.muted), icon = Color(c.ink), border = Color(c.line), borderMuted = Color(c.line), surround = Color(c.background),
            )
        }
        dark -> DarkTokens
        else -> LightTokens
    }.let { themed(it, AppThemeColor.current(LocalContext.current), dark) }
    // The status and navigation bars' icons readable on the theme's paper; as they were once reading ends.
    if (bars) DisposableEffect(dark, window) {
        val c = androidx.core.view.WindowCompat.getInsetsController(window, window.decorView)
        c.isAppearanceLightStatusBars = !dark
        c.isAppearanceLightNavigationBars = !dark
        onDispose {
            c.isAppearanceLightStatusBars = !system
            c.isAppearanceLightNavigationBars = !system
        }
    }
    TokensTheme(t, dark, content)
}

/**
 * Contents while reading: the document's outline, or for a document without one the titles and
 * headings the core finds (the document flowed 24 pages at a time off the main thread, listed as
 * they're found; kept while the reader is open). A tap goes there in the flow; an entry that switches
 * layers ([OutlineItem.ocgActionJson]) switches them first ([onLayers]).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ReadingContents(outline: List<OutlineItem>?, headings: Headings, doc: Document, onGo: (Int, Float) -> Unit, onLayers: (String) -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    val pageLabel = LocalResources.current
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        Text(stringResource(R.string.contents), Modifier.padding(horizontal = 20.dp, vertical = 8.dp).semantics { heading() }, style = MaterialTheme.typography.titleMedium, color = t.text)
        if (outline == null) {
            Box(Modifier.fillMaxWidth().height(120.dp), contentAlignment = Alignment.Center) { CircularProgressIndicator(color = t.accent) }
            return@ModalBottomSheet
        }
        // Each row's depth, title and place, and the layers its entry switches (null: none).
        val items: List<Pair<Triple<Int, String, Pair<Int, Float>>, String?>> = if (outline.isNotEmpty()) {
            buildList {
                fun walk(l: List<OutlineItem>, depth: Int) {
                    for (o in l) {
                        if (o.page >= 0) add(Triple(depth, o.title, o.page to (if (o.top.isNaN()) 0f else o.top)) to o.ocgActionJson)
                        walk(o.children, depth + 1)
                    }
                }
                walk(outline, 0)
            }
        } else {
            androidx.compose.runtime.LaunchedEffect(Unit) { headings.find(doc) }
            headings.items.map { Triple(max0(it.level - 1), it.title, it.page to it.y) to null }
        }
        if (outline.isEmpty() && headings.done && headings.items.isEmpty()) {
            Box(Modifier.fillMaxWidth().height(160.dp), contentAlignment = Alignment.Center) { Text(stringResource(R.string.no_headings), color = t.textMuted) }
            return@ModalBottomSheet
        }
        val scroll = rememberLazyListState()
        LazyColumn(Modifier.fillMaxWidth().heightIn(max = 520.dp).scrollEdgeFade(scroll), state = scroll) {
            items(items) { (row, action) ->
                val (depth, title, at) = row
                val spoken = pageLabel.getString(R.string.page, at.first + 1)
                Row(
                    Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable {
                        action?.let(onLayers)
                        onGo(at.first, at.second)
                    }.padding(start = 20.dp + (depth * 16).dp, end = 20.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(title, Modifier.weight(1f), color = t.text, fontWeight = if (depth == 0) FontWeight.SemiBold else FontWeight.Normal, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Spacer(Modifier.width(12.dp))
                    Text("${at.first + 1}", Modifier.semantics { contentDescription = spoken }, color = t.textMuted, fontSize = 14.sp)
                }
            }
            if (outline.isEmpty() && !headings.done) item {
                Box(Modifier.fillMaxWidth().height(56.dp), contentAlignment = Alignment.Center) { CircularProgressIndicator(Modifier.size(24.dp), color = t.accent) }
            }
        }
    }
}

private fun max0(v: Int) = if (v < 0) 0 else v

/** A document's titles and headings as reading mode finds them (a document without an outline), found a window at a time while Contents shows. */
class Headings {
    class Item(val level: Int, val title: String, val page: Int, val y: Float)

    val items = mutableStateListOf<Item>()
    var done by mutableStateOf(false)
        private set
    private var next = 0

    /** Goes on finding them while the caller is active (Contents shows); taken up again where it stopped. */
    suspend fun find(doc: Document) {
        while (!done) {
            val first = next
            val n = doc.pageCount
            if (first >= n) {
                done = true
                return
            }
            val count = minOf(WINDOW, n - first)
            val found = withContext(Dispatchers.Default) {
                Cancel().use { c ->
                    doc.flow(first, count, c)?.mapNotNull { b ->
                        val level = when (b.kind) {
                            FlowBlock.Kind.TITLE -> 0
                            FlowBlock.Kind.HEADING -> b.level
                            else -> return@mapNotNull null
                        }
                        val title = b.text.trim().takeIf { it.isNotEmpty() } ?: return@mapNotNull null
                        Item(level, title, b.page, b.source.firstOrNull()?.rects?.getOrNull(1) ?: 0f)
                    }
                }
            } ?: return
            if (!kotlin.coroutines.coroutineContext.isActive) return
            items.addAll(found)
            next = first + count
        }
    }

    companion object {
        private const val WINDOW = 24
    }
}
