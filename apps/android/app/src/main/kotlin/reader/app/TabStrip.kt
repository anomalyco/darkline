package reader.app

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.awaitLongPressOrCancellation
import androidx.compose.foundation.gestures.drag
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.semantics.onLongClick
import androidx.compose.foundation.horizontalScroll
import reader.app.ui.horizontalEdgeFade
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.max
import androidx.compose.ui.unit.min
import androidx.compose.ui.zIndex
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlin.math.roundToInt
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull
import reader.app.ui.LocalTokens
import reader.app.ui.Menu
import reader.app.ui.MenuRow
import reader.engine.Tabs

/**
 * A tablet's reader: the tab showing, with the strip from two tabs on, and the close prompt for an edited tab.
 * A tab already open shows at once, as it was left (its page view's state kept by tab); one still opening leaves
 * the tab before it up to 150 ms (DESIGN: no flash of placeholders). The last tab closed (or gone): [onEmpty].
 */
@Composable
internal fun TabbedReader(
    tabs: ReaderTabs,
    onNew: () -> Unit,
    onOpenInGroup: (Long) -> Unit,
    onEmpty: () -> Unit,
    reader: @Composable (ReaderModel, strip: (@Composable () -> Unit)?, rail: (@Composable () -> Unit)?) -> Unit,
) {
    val empty = tabs.strip?.tabs?.isEmpty() == true
    LaunchedEffect(empty) { if (empty) onEmpty() }
    val states = rememberSaveableStateHolder()
    val want = tabs.shown
    var drawn by remember { mutableStateOf(want) }
    LaunchedEffect(want) {
        val m = tabs.model(want)
        if (m != null && tabs.model(drawn) != null) withTimeoutOrNull(OPENING_MS) { m.state.first { it !is ReaderModel.State.Opening } }
        drawn = want
    }
    val view = tabs.strip
    // A tab closed takes its kept state with it.
    val kept = remember { mutableSetOf<Long>() }
    LaunchedEffect(view) {
        val open = view?.tabs?.map { it.id }?.toSet() ?: return@LaunchedEffect
        kept.retainAll { id -> (id in open).also { if (!it) states.removeState(id) } }
    }
    val id = (drawn?.takeIf { tabs.model(it) != null } ?: want) ?: return
    val m = tabs.model(id) ?: return
    val stripView = view?.takeIf { it.tabs.size >= 2 }
    var previewWidth by remember { mutableStateOf<Float?>(null) }
    BoxWithConstraints(Modifier.fillMaxSize()) {
        // Adaptive: the vertical rail only in a tablet landscape window at least 840 dp wide and wider than tall;
        // everywhere else the strip stays on top.
        val railShown = stripView != null && stripView.layout.vertical && maxWidth >= 840.dp && maxWidth > maxHeight
        val strip: (@Composable () -> Unit)? = stripView?.let { v ->
            if (railShown) null else ({
                TabStrip(tabs, v, onNew, onOpenInGroup)
            })
        }
        val rail: (@Composable () -> Unit)? = stripView?.let { v ->
            if (!railShown) null else ({
                val width = previewWidth ?: v.layout.width
                VerticalTabRail(
                    tabs = tabs,
                    view = v,
                    width = width,
                    onWidthPreview = { previewWidth = it },
                    onWidthCommit = { w ->
                        previewWidth = null
                        val layout = tabs.strip?.layout ?: v.layout
                        tabs.layout(layout.vertical, w, layout.pinned)
                    },
                    onNew = onNew,
                    onOpenInGroup = onOpenInGroup,
                )
            })
        }
        LaunchedEffect(railShown) { if (!railShown) previewWidth = null }
        SideEffect { kept += id }
        key(id) { states.SaveableStateProvider(id) { reader(m, strip, rail) } }
    }
    tabs.asking?.let { a ->
        val asked = tabs.model(a) ?: return@let
        val edits by asked.edits.collectAsStateWithLifecycle()
        val state by asked.state.collectAsStateWithLifecycle()
        // The changed file's choice first: Save can't go ahead without it (the tab shows to ask it).
        val changed by asked.fileChanged.collectAsStateWithLifecycle()
        LaunchedEffect(a, changed) { if (changed && id != a) tabs.select(a) }
        // Asked once its edits are back (a restored tab loads first): Don't Save has a session to drop them from.
        if (!changed && (edits != null || state is ReaderModel.State.Failed)) {
            SaveChanges(view?.tabs?.firstOrNull { it.id == a }?.title.orEmpty()) { save ->
                tabs.answer(
                    when (save) {
                        true -> Tabs.Choice.SAVE
                        false -> Tabs.Choice.DONT_SAVE
                        null -> Tabs.Choice.CANCEL
                    },
                )
            }
        }
    }
}

private const val OPENING_MS = 150L

/** The tab strip's height (a 48 dp target), under the reader's top bar. */
internal val STRIP = 49.dp
private val TAB_MAX = 220.dp
private val TAB_MIN = 120.dp
private val ROOMY = 160.dp
private val BUTTON = 48.dp
private val SEPARATOR = 20.dp

/**
 * A tablet reader's tabs, one row under the top bar from two tabs on (with one the reader is a phone's). The
 * tabs share its width from 220 dp down to 120, then it scrolls, the active tab kept in view; + opens a document
 * in a new tab (held: Recently Closed), and All tabs lists them when they don't fit. A tab: tap shows it, × (the
 * active one's only: a stray tap never closes another) closes it, touch and hold for its menu, and drag on to
 * move it. Nothing animates but the tab being dragged.
 */
@Composable
internal fun TabStrip(tabs: ReaderTabs, view: Tabs.View, onNew: () -> Unit, onOpenInGroup: (Long) -> Unit) {
    val t = LocalTokens.current
    val n = view.tabs.size
    val groups = view.groups.associateBy { it.id }
    Column(Modifier.fillMaxWidth().height(STRIP).background(t.bgBase)) {
        BoxWithConstraints(Modifier.fillMaxWidth().weight(1f)) {
            // The active tab keeps room for its title beside its × (ROOMY), however narrow the others get.
            // New tab and the tab-layout switch always sit at the end; All tabs joins them when they overflow.
            val overflow = TAB_MIN * (n - 1) + ROOMY > maxWidth - BUTTON * 2
            val room = maxWidth - BUTTON * 2 - if (overflow) BUTTON else 0.dp
            val shared = room / n.coerceAtLeast(1)
            val width = if (shared >= ROOMY) min(shared, TAB_MAX) else max((room - ROOMY) / (n - 1).coerceAtLeast(1), TAB_MIN)
            val wide = max(width, ROOMY)
            val scroll = rememberScrollState()
            val density = LocalDensity.current
            // The active tab scrolled into view at once (switching tabs has no motion), whenever its place, the
            // tabs' width or the strip's reach changes: a tab just opened at the end is reachable only once laid out.
            val at = view.tabs.indexOfFirst { it.id == view.active }
            LaunchedEffect(at, width, wide, scroll.viewportSize, scroll.maxValue) {
                if (at < 0) return@LaunchedEffect
                val left = at * with(density) { width.roundToPx() }
                val right = left + with(density) { wide.roundToPx() }
                when {
                    left < scroll.value -> scroll.scrollTo(left)
                    right > scroll.value + scroll.viewportSize -> scroll.scrollTo(right - scroll.viewportSize)
                }
            }
            Row(Modifier.fillMaxHeight(), verticalAlignment = Alignment.CenterVertically) {
                Row(Modifier.weight(1f).fillMaxHeight().horizontalEdgeFade(scroll).horizontalScroll(scroll).selectableGroup()) {
                    view.tabs.forEachIndexed { i, row ->
                        // A separator before each tab where neither it nor the one before is active (the desktop's
                        // strip): many narrow tabs still read as tabs.
                        val apart = i > 0 && row.id != view.active && view.tabs[i - 1].id != view.active
                        key(row.id) { Tab(tabs, view, row, i, n, row.id == view.active, if (row.id == view.active) wide else width, width, apart, row.group?.let { groups[it] }, onOpenInGroup) }
                    }
                }
                if (overflow) AllTabs(tabs, view)
                LayoutButton(tabs, view.layout)
                NewTab(tabs, view.closed > 0, onNew)
            }
        }
        HorizontalDivider(thickness = 1.dp, color = t.border)
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun Tab(tabs: ReaderTabs, view: Tabs.View, row: Tabs.Row, index: Int, count: Int, active: Boolean, width: Dp, step: Dp, apart: Boolean, group: Tabs.Group?, onOpenInGroup: (Long) -> Unit) {
    val t = LocalTokens.current
    var menu by remember { mutableStateOf(false) }
    // A drag after touch and hold: the tab follows the finger, and takes a neighbour's place past its middle.
    var drag by remember { mutableFloatStateOf(0f) }
    var dragging by remember { mutableStateOf(false) }
    val place by rememberUpdatedState(index)
    val last by rememberUpdatedState(count - 1)
    // A drag moves a place per neighbour passed: theirs is the step.
    val w = with(LocalDensity.current) { step.toPx() }
    val sign = if (LocalLayoutDirection.current == LayoutDirection.Rtl) -1 else 1
    val muted = row.audio == Tabs.Audio.MUTED
    val hasAudio = row.audio != null || tabs.model(row.id)?.hasMedia?.collectAsStateWithLifecycle()?.value == true
    val close = stringResource(R.string.close_tab)
    val mute = stringResource(if (muted) R.string.unmute_tab else R.string.mute_tab)
    val left = stringResource(R.string.move_left)
    val right = stringResource(R.string.move_right)
    val state = listOfNotNull(
        stringResource(R.string.edited).takeIf { row.edited },
        when (row.audio) {
            Tabs.Audio.PLAYING -> stringResource(R.string.tab_playing)
            Tabs.Audio.MUTED -> stringResource(R.string.tab_muted)
            null -> null
        },
        stringResource(R.string.tab_of, index + 1, count),
    ).joinToString(", ")
    Box(
        Modifier.width(width).fillMaxHeight()
            .zIndex(if (dragging) 1f else 0f)
            .graphicsLayer { translationX = drag }
            .drawBehind {
                if (apart && !dragging) {
                    val h = SEPARATOR.toPx()
                    val x = if (layoutDirection == LayoutDirection.Rtl) size.width else 0f
                    drawLine(t.border, Offset(x, (size.height - h) / 2), Offset(x, (size.height + h) / 2), strokeWidth = 1.dp.toPx())
                }
            }
            .clickable { tabs.select(row.id) }
            // Touch and hold: the menu; moving on drags the tab, and the menu goes. Inside the click, so it sees
            // the hold before the click does, and the click never sees a hold.
            .pointerInput(row.id) {
                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false)
                    val held = awaitLongPressOrCancellation(down.id) ?: return@awaitEachGesture
                    held.consume()
                    menu = true
                    dragging = true
                    drag(held.id) { change ->
                        val dx = change.positionChange().x
                        change.consume()
                        if (dx == 0f) return@drag
                        menu = false
                        drag += dx
                        val to = (place + sign * (drag / w).roundToInt()).coerceIn(0, last)
                        if (to != place) {
                            drag -= sign * (to - place) * w
                            tabs.move(row.id, to)
                        }
                    }
                    currentEvent.changes.forEach { it.consume() }
                    drag = 0f
                    dragging = false
                }
            }
            .semantics {
                role = Role.Tab
                selected = active
                onLongClick { (true).also { menu = true } }
                stateDescription = state
                customActions = listOfNotNull(
                    CustomAccessibilityAction(close) { tabs.close(row.id).let { true } },
                    CustomAccessibilityAction(mute) { tabs.mute(row.id, !muted).let { true } }.takeIf { hasAudio },
                    CustomAccessibilityAction(left) { tabs.move(row.id, index - sign).let { true } }.takeIf { index - sign in 0 until count },
                    CustomAccessibilityAction(right) { tabs.move(row.id, index + sign).let { true } }.takeIf { index + sign in 0 until count },
                )
            }
            .padding(4.dp),
    ) {
        // The active tab: its cell's capsule, the strip's full height less the inset.
        Row(
            Modifier.fillMaxWidth().fillMaxHeight().clip(CircleShape).background(if (active) t.layer02 else t.bgBase).padding(start = 4.dp, end = if (active) 0.dp else 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (group != null) Box(Modifier.padding(start = 4.dp, end = 4.dp).size(8.dp).clip(CircleShape).background(groupColor(group.color)))
            // The document, or the speaker while it plays or is muted: a tap mutes or unmutes the tab. A narrow tab
            // keeps its room for the title.
            when (row.audio) {
                null -> if (step >= ROOMY) Box(Modifier.size(32.dp), contentAlignment = Alignment.Center) { Icon(painterResource(R.drawable.ic_document), null, Modifier.size(18.dp), tint = t.icon) } else Spacer(Modifier.width(8.dp))
                else -> Box(Modifier.size(BUTTON - 8.dp).clip(CircleShape).combinedClickable(onClick = { tabs.mute(row.id, !muted) }), contentAlignment = Alignment.Center) {
                    Icon(painterResource(if (muted) R.drawable.ic_r_volume_off else R.drawable.ic_r_volume_up), mute, Modifier.size(18.dp), tint = t.icon)
                }
            }
            Spacer(Modifier.width(4.dp))
            Row(Modifier.weight(1f), verticalAlignment = Alignment.CenterVertically) {
                Text(row.title, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.labelLarge, color = if (active) t.text else t.textMuted, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                // Unsaved edits: a dot after the title (the tab's state says it).
                if (row.edited) Box(Modifier.padding(start = 4.dp).size(7.dp).clip(CircleShape).background(t.text))
            }
            if (active) {
                Box(Modifier.size(BUTTON - 8.dp).clip(CircleShape).combinedClickable(onClick = { tabs.close(row.id) }), contentAlignment = Alignment.Center) {
                    Icon(painterResource(R.drawable.ic_close), close, Modifier.size(16.dp), tint = t.icon)
                }
            }
        }
        TabMenu(menu, onDismissRequest = { menu = false }, tabs = tabs, view = view, row = row, index = index, count = count, onOpenInGroup = onOpenInGroup)
    }
}

/** Switch between the strip on top and the vertical rail (the rail itself when there is room). */
@Composable
private fun LayoutButton(tabs: ReaderTabs, layout: Tabs.Layout) {
    val t = LocalTokens.current
    val label = stringResource(if (layout.vertical) R.string.switch_horizontal_tabs else R.string.switch_vertical_tabs)
    Box(
        Modifier.size(BUTTON).clip(CircleShape).clickable(role = Role.Button) { tabs.layout(!layout.vertical, layout.width, layout.pinned) }
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        Icon(painterResource(R.drawable.ic_sidebar), null, Modifier.size(22.dp), tint = t.icon)
    }
}

/** Every tab, when they don't all fit: the active one checked, each one's speaker. */
@Composable
private fun AllTabs(tabs: ReaderTabs, view: Tabs.View) {
    val t = LocalTokens.current
    var open by remember { mutableStateOf(false) }
    Box {
        BarIcon(R.drawable.ic_chevron_down, stringResource(R.string.all_tabs)) { open = true }
        Menu(open, onDismissRequest = { open = false }) {
            for (row in view.tabs) {
                val icon = when (row.audio) {
                    Tabs.Audio.PLAYING -> R.drawable.ic_r_volume_up
                    Tabs.Audio.MUTED -> R.drawable.ic_r_volume_off
                    null -> R.drawable.ic_document
                }
                MenuRow(icon, row.title, checked = row.id == view.active) {
                    open = false
                    tabs.select(row.id)
                }
            }
        }
    }
}

/** + : a document in a new tab; touch and hold: Recently Closed, the newest first. */
@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun NewTab(tabs: ReaderTabs, closed: Boolean, onNew: () -> Unit) {
    val t = LocalTokens.current
    var recent by remember { mutableStateOf<List<Tabs.ClosedTab>?>(null) }
    val label = stringResource(R.string.recently_closed)
    Box {
        Box(
            Modifier.size(BUTTON).clip(CircleShape).combinedClickable(
                onLongClickLabel = label.takeIf { closed },
                onLongClick = { if (closed) recent = tabs.closed() },
                onClick = onNew,
            ),
            contentAlignment = Alignment.Center,
        ) {
            Icon(painterResource(R.drawable.ic_plus), stringResource(R.string.new_tab), Modifier.size(22.dp), tint = t.icon)
        }
        Menu(recent != null, onDismissRequest = { recent = null }) {
            recent.orEmpty().forEachIndexed { i, c ->
                MenuRow(R.drawable.ic_document, c.title) {
                    recent = null
                    // The newest is the core's own Reopen (it leaves Recently Closed); another opens at its place.
                    if (i == 0) tabs.reopen() else tabs.reopen(c)
                }
            }
        }
    }
}
