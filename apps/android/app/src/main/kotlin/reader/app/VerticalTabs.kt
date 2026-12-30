package reader.app

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.awaitLongPressOrCancellation
import androidx.compose.foundation.gestures.drag
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsIgnoringVisibility
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsIgnoringVisibility
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import reader.app.ui.scrollEdgeFade
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.zIndex
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.onLongClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlin.math.roundToInt
import reader.app.ui.LocalTokens
import reader.app.ui.Menu
import reader.app.ui.MenuRow
import reader.engine.Tabs

/** Height of one vertical tab row, including its 2 dp gap around the 48 dp target. */
private val RAIL_ROW = 52.dp
private val RAIL_BUTTON = 48.dp
private val RAIL_MIN = 180f
private val RAIL_MAX = 420f
/** The resize handle's touch target and how far it reaches past the rail's inner edge. */
private val HANDLE = 48.dp
/** Room kept clear at the rail's inner edge so controls are never under the resize handle. */
private val HANDLE_CLEAR = 28.dp

private sealed interface RailItem {
    data class Header(val group: Tabs.Group, val active: Boolean) : RailItem
    data class Tab(val row: Tabs.Row, val index: Int, val group: Tabs.Group?) : RailItem
}

/**
 * The tablet's vertical tab bar, shown in a wide landscape window when vertical tabs are on. It holds the tabs in
 * order, grouped under named coloured headers, with the active tab kept in view; + opens a new tab (held: Recently
 * Closed), the chevron collapses the rail, and the inner edge is a 48 dp touch handle that resizes it (180..420 dp).
 * The bar respects the status and navigation bars and mirrors in right-to-left languages.
 */
@Composable
internal fun VerticalTabRail(
    tabs: ReaderTabs,
    view: Tabs.View,
    width: Float,
    onWidthPreview: (Float?) -> Unit,
    onWidthCommit: (Float) -> Unit,
    onNew: () -> Unit,
    onOpenInGroup: (Long) -> Unit,
) {
    val t = LocalTokens.current
    val rtl = LocalLayoutDirection.current == LayoutDirection.Rtl
    val collapsed = !view.layout.pinned
    if (collapsed) {
        Box(
            Modifier.width(RAIL_BUTTON).fillMaxHeight().background(t.bgBase)
                .drawBehind {
                    val x = if (rtl) 0f else size.width - 1.dp.toPx()
                    drawRect(t.border, topLeft = Offset(x, 0f), size = Size(1.dp.toPx(), size.height))
                },
        ) {
            Column(
                Modifier.fillMaxSize()
                    .windowInsetsPadding(WindowInsets.statusBarsIgnoringVisibility)
                    .windowInsetsPadding(WindowInsets.navigationBarsIgnoringVisibility),
            ) {
                val expand = stringResource(R.string.expand_tab_rail)
                Box(
                    Modifier.size(RAIL_BUTTON).clip(CircleShape).clickable(role = Role.Button) { tabs.togglePin() }
                        .semantics { contentDescription = expand },
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(painterResource(R.drawable.ic_r_pages), null, Modifier.size(22.dp), tint = t.icon)
                }
            }
        }
        return
    }

    val w = width.coerceIn(RAIL_MIN, RAIL_MAX)
    val groups = view.groups.associateBy { it.id }
    val railItems = buildList {
        val seen = HashSet<Long>()
        view.tabs.forEachIndexed { index, row ->
            val group = row.group?.let { groups[it] }
            if (group != null) {
                if (seen.add(group.id)) {
                    add(RailItem.Header(group, view.tabs.any { it.group == group.id && it.id == view.active }))
                }
                if (!group.collapsed) add(RailItem.Tab(row, index, group))
            } else {
                add(RailItem.Tab(row, index, null))
            }
        }
    }
    val list = rememberLazyListState()
    val activeIndex = railItems.indexOfFirst { it is RailItem.Tab && it.row.id == view.active }
    LaunchedEffect(activeIndex, railItems.size) {
        if (activeIndex >= 0) list.scrollToItem(activeIndex)
    }

    Box(Modifier.width((w + 24f).dp).fillMaxHeight()) {
        // The rail's surface; the 24 dp past it leaves room for the resize handle's touch target.
        Box(
            Modifier.width(w.dp).fillMaxHeight()
                .align(Alignment.CenterStart)
                .background(t.bgBase)
                .drawBehind {
                    val x = if (rtl) 0f else size.width - 1.dp.toPx()
                    drawRect(t.border, topLeft = Offset(x, 0f), size = Size(1.dp.toPx(), size.height))
                },
        ) {
            Column(
                Modifier.fillMaxSize()
                    .windowInsetsPadding(WindowInsets.statusBarsIgnoringVisibility)
                    .windowInsetsPadding(WindowInsets.navigationBarsIgnoringVisibility)
                    .padding(start = 4.dp, end = HANDLE_CLEAR),
            ) {
                Row(Modifier.fillMaxWidth().height(RAIL_BUTTON), verticalAlignment = Alignment.CenterVertically) {
                    val horizontal = stringResource(R.string.switch_horizontal_tabs)
                    Box(
                        Modifier.size(RAIL_BUTTON).clip(CircleShape).clickable(role = Role.Button) {
                            tabs.layout(false, view.layout.width, view.layout.pinned)
                        }.semantics { contentDescription = horizontal },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(painterResource(R.drawable.ic_sidebar), null, Modifier.size(20.dp), tint = t.icon)
                    }
                    if (w >= 230f) {
                        Text(
                            stringResource(R.string.tabs),
                            Modifier.weight(1f).padding(start = 4.dp),
                            style = MaterialTheme.typography.titleSmall,
                            color = t.textMuted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    } else {
                        Spacer(Modifier.weight(1f))
                    }
                    val defaultName = stringResource(R.string.new_tab_group)
                    val newGroup = stringResource(R.string.new_tab_group)
                    Box(
                        Modifier.size(RAIL_BUTTON).clip(CircleShape).clickable(role = Role.Button) {
                            val id = view.active ?: view.tabs.firstOrNull()?.id
                            if (id != null) tabs.newGroup(id, defaultName, nextGroupColor(view))
                        }.semantics { contentDescription = newGroup },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(painterResource(R.drawable.ic_r_add), null, Modifier.size(20.dp), tint = t.icon)
                    }
                    val collapse = stringResource(R.string.collapse_tab_rail)
                    Box(
                        Modifier.size(RAIL_BUTTON).clip(CircleShape).clickable(role = Role.Button) { tabs.togglePin() }
                            .semantics { contentDescription = collapse },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            painterResource(if (rtl) R.drawable.ic_r_chevron_right else R.drawable.ic_r_chevron_left),
                            null,
                            Modifier.size(20.dp),
                            tint = t.icon,
                        )
                    }
                }
                HorizontalDivider(color = t.border, thickness = 1.dp)
                LazyColumn(
                    state = list,
                    modifier = Modifier.fillMaxWidth().weight(1f).scrollEdgeFade(list).selectableGroup(),
                ) {
                    itemsIndexed(
                        railItems,
                        key = { _, it ->
                            when (it) {
                                is RailItem.Header -> "g${it.group.id}"
                                is RailItem.Tab -> "t${it.row.id}"
                            }
                        },
                    ) { visibleIndex, item ->
                        when (item) {
                            is RailItem.Header -> GroupHeader(item.group, item.active, tabs, view, onOpenInGroup)
                            is RailItem.Tab -> VerticalTab(
                                tabs, view, item.row, item.index, view.tabs.size, item.group,
                                item.row.id == view.active, onOpenInGroup, railItems, visibleIndex,
                            )
                        }
                    }
                }
                HorizontalDivider(color = t.border, thickness = 1.dp)
                RailNewTab(tabs, view.closed > 0, onNew)
            }
        }
        RailResizeHandle(
            width = w,
            rtl = rtl,
            onPreview = onWidthPreview,
            onCommit = onWidthCommit,
            modifier = Modifier.align(Alignment.TopStart).padding(start = (w - 24f).dp),
        )
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun GroupHeader(group: Tabs.Group, active: Boolean, tabs: ReaderTabs, view: Tabs.View, onOpenInGroup: (Long) -> Unit) {
    val t = LocalTokens.current
    var menu by remember { mutableStateOf(false) }
    val color = groupColor(group.color)
    val title = groupTitle(group)
    val toggle = stringResource(if (group.collapsed) R.string.expand_tab_group else R.string.collapse_tab_group)
    val more = stringResource(R.string.more)
    val rtl = LocalLayoutDirection.current == LayoutDirection.Rtl
    val chevron = when {
        !group.collapsed -> R.drawable.ic_chevron_up
        rtl -> R.drawable.ic_r_chevron_left
        else -> R.drawable.ic_r_chevron_right
    }
    Box(Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(horizontal = 4.dp, vertical = 2.dp)) {
        Row(
            Modifier.fillMaxWidth().height(48.dp).clip(MaterialTheme.shapes.small).background(t.layer01),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(Modifier.padding(start = 4.dp).width(4.dp).height(24.dp).clip(CircleShape).background(color))
            Row(
                Modifier.weight(1f).fillMaxHeight()
                    .combinedClickable(
                        onClickLabel = toggle,
                        onLongClickLabel = more,
                        onClick = { tabs.editGroup(group.id, group.name, group.color, !group.collapsed) },
                        onLongClick = { menu = true },
                    )
                    .semantics(mergeDescendants = true) { contentDescription = toggle }
                    .padding(horizontal = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(title, Modifier.weight(1f), style = MaterialTheme.typography.labelLarge, color = t.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
                if (active) Box(Modifier.padding(start = 4.dp).size(6.dp).clip(CircleShape).background(t.active))
                Spacer(Modifier.width(4.dp))
                Icon(painterResource(chevron), null, Modifier.size(18.dp), tint = t.textMuted)
            }
            Box(
                Modifier.size(RAIL_BUTTON).clip(CircleShape).combinedClickable(onClick = { menu = true }, onLongClick = { menu = true })
                    .semantics { contentDescription = "$title, $more" },
                contentAlignment = Alignment.Center,
            ) {
                Icon(painterResource(R.drawable.ic_more), null, Modifier.size(20.dp), tint = t.icon)
            }
        }
        GroupMenu(group, tabs, menu, onDismissRequest = { menu = false }, onOpenInGroup = onOpenInGroup)
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun VerticalTab(
    tabs: ReaderTabs,
    view: Tabs.View,
    row: Tabs.Row,
    index: Int,
    count: Int,
    group: Tabs.Group?,
    active: Boolean,
    onOpenInGroup: (Long) -> Unit,
    items: List<RailItem>,
    visibleIndex: Int,
) {
    val t = LocalTokens.current
    var menu by remember { mutableStateOf(false) }
    var drag by remember { mutableFloatStateOf(0f) }
    var dragging by remember { mutableStateOf(false) }
    // Resolve a visible row to the near/far edge of its whole run. A header may
    // stand in for many hidden tabs, and no membership changes until release.
    fun destination(delta: Int): Int {
        val at = (visibleIndex + delta).coerceIn(items.indices)
        return when (val target = items[at]) {
            is RailItem.Tab -> target.index
            is RailItem.Header -> if (delta > 0) {
                view.tabs.indexOfLast { it.group == target.group.id }
            } else {
                view.tabs.indexOfFirst { it.group == target.group.id }
            }
        }
    }
    val drop by rememberUpdatedState<(Int) -> Unit> { delta ->
        val to = destination(delta)
        if (to >= 0 && to != index) tabs.move(row.id, to)
    }
    val step = with(LocalDensity.current) { RAIL_ROW.toPx() }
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
        Modifier.fillMaxWidth().height(RAIL_ROW)
            .zIndex(if (dragging) 1f else 0f)
            .graphicsLayer { translationY = drag }
            .pointerInput(row.id) {
                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false)
                    val held = awaitLongPressOrCancellation(down.id) ?: return@awaitEachGesture
                    held.consume()
                    menu = true
                    dragging = true
                    val released = drag(held.id) { change ->
                        val dy = change.positionChange().y
                        change.consume()
                        if (dy == 0f) return@drag
                        menu = false
                        drag += dy
                    }
                    if (released && !menu) drop((drag / step).roundToInt())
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
                    CustomAccessibilityAction(left) { drop(-1); true }.takeIf { visibleIndex > 0 },
                    CustomAccessibilityAction(right) { drop(1); true }.takeIf { visibleIndex < items.lastIndex },
                )
            }
            .clickable { tabs.select(row.id) }
            .padding(horizontal = 4.dp, vertical = 2.dp),
    ) {
        Row(
            Modifier.fillMaxWidth().fillMaxHeight().clip(CircleShape).background(if (active) t.layer02 else t.bgBase)
                .padding(start = 4.dp, end = if (active) 0.dp else 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (group != null) {
                Box(Modifier.padding(start = 2.dp, end = 4.dp).width(3.dp).height(20.dp).clip(CircleShape).background(groupColor(group.color)))
            }
            when (row.audio) {
                null -> Box(Modifier.size(32.dp), contentAlignment = Alignment.Center) {
                    Icon(painterResource(R.drawable.ic_document), null, Modifier.size(18.dp), tint = t.icon)
                }
                else -> Box(
                    Modifier.size(RAIL_BUTTON).clip(CircleShape).combinedClickable(onClick = { tabs.mute(row.id, !muted) }),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(painterResource(if (muted) R.drawable.ic_r_volume_off else R.drawable.ic_r_volume_up), mute, Modifier.size(18.dp), tint = t.icon)
                }
            }
            if (row.audio == null) Spacer(Modifier.width(4.dp))
            Row(Modifier.weight(1f), verticalAlignment = Alignment.CenterVertically) {
                Text(row.title, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.labelLarge, color = if (active) t.text else t.textMuted, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                if (row.edited) Box(Modifier.padding(start = 4.dp).size(7.dp).clip(CircleShape).background(t.text))
            }
            if (active) {
                Box(
                    Modifier.size(RAIL_BUTTON).clip(CircleShape).combinedClickable(onClick = { tabs.close(row.id) }),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(painterResource(R.drawable.ic_close), close, Modifier.size(16.dp), tint = t.icon)
                }
            }
        }
        TabMenu(menu, { menu = false }, tabs, view, row, index, count, onOpenInGroup)
    }
}

/** + at the foot of the rail: a document in a new tab; touch and hold: Recently Closed, the newest first. */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun RailNewTab(tabs: ReaderTabs, closed: Boolean, onNew: () -> Unit) {
    val t = LocalTokens.current
    var recent by remember { mutableStateOf<List<Tabs.ClosedTab>?>(null) }
    val label = stringResource(R.string.new_tab)
    val recentLabel = stringResource(R.string.recently_closed)
    Box(Modifier.fillMaxWidth().height(RAIL_BUTTON).padding(horizontal = 4.dp)) {
        Row(
            Modifier.fillMaxWidth().fillMaxHeight().clip(CircleShape)
                .combinedClickable(
                    onLongClickLabel = recentLabel.takeIf { closed },
                    onLongClick = { if (closed) recent = tabs.closed() },
                    onClick = onNew,
                )
                .semantics { contentDescription = label }
                .padding(horizontal = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(painterResource(R.drawable.ic_plus), null, Modifier.size(22.dp), tint = t.icon)
            Spacer(Modifier.width(8.dp))
            Text(label, style = MaterialTheme.typography.labelLarge, color = t.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        Menu(recent != null, onDismissRequest = { recent = null }) {
            recent.orEmpty().forEachIndexed { i, c ->
                MenuRow(R.drawable.ic_document, c.title) {
                    recent = null
                    if (i == 0) tabs.reopen() else tabs.reopen(c)
                }
            }
        }
    }
}

/** The rail's inner edge: a 48 dp wide drag handle that previews a new width while dragged and saves it on release. */
@Composable
private fun RailResizeHandle(
    width: Float,
    rtl: Boolean,
    onPreview: (Float?) -> Unit,
    onCommit: (Float) -> Unit,
    modifier: Modifier = Modifier,
) {
    val t = LocalTokens.current
    val label = stringResource(R.string.resize_tab_rail)
    val current by rememberUpdatedState(width)
    val preview by rememberUpdatedState(onPreview)
    val commit by rememberUpdatedState(onCommit)
    var dragging by remember { mutableStateOf(false) }
    val pxPerDp = LocalDensity.current.density
    val sign = if (rtl) -1f else 1f
    Box(
        modifier.width(HANDLE).fillMaxHeight()
            .pointerInput(Unit) {
                awaitEachGesture {
                    val down = awaitFirstDown()
                    down.consume()
                    dragging = true
                    val start = current
                    var moved = 0f
                    var next = start
                    drag(down.id) { change ->
                        val dx = change.positionChange().x
                        change.consume()
                        moved += dx
                        next = (start + sign * moved / pxPerDp).coerceIn(RAIL_MIN, RAIL_MAX)
                        preview(next)
                    }
                    dragging = false
                    if (moved != 0f) commit(next.coerceIn(RAIL_MIN, RAIL_MAX)) else preview(null)
                }
            }
            .semantics { contentDescription = label; role = Role.Button }
            .drawBehind {
                val x = 24.dp.toPx() - if (dragging) 1.dp.toPx() else 0.5.dp.toPx()
                drawRect(if (dragging) t.accent else t.border, topLeft = Offset(x, 0f), size = Size(if (dragging) 2.dp.toPx() else 1.dp.toPx(), size.height))
            },
    )
}
