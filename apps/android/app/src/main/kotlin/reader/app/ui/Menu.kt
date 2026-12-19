package reader.app.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SheetState
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.ui.window.PopupProperties
import kotlin.math.max
import reader.app.R

/**
 * A menu that's complete on the frame it appears in (DESIGN.md: menus never fade, scale or slide
 * in; Material's DropdownMenu does both), under its trigger and aligned to its end, flat with a
 * border like every surface here; it closes at once. Its rows are [MenuRow]s, in groups between
 * [MenuDivider]s.
 */
@Composable
fun Menu(expanded: Boolean, onDismissRequest: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    if (!expanded) return
    val t = LocalTokens.current
    val margin = with(LocalDensity.current) { 8.dp.roundToPx() }
    Popup(popupPositionProvider = remember(margin) { UnderEnd(margin) }, onDismissRequest = onDismissRequest, properties = PopupProperties(focusable = true)) {
        Surface(shape = MaterialTheme.shapes.medium, color = t.bgBase, border = BorderStroke(1.dp, t.border)) {
            // Taller than the window (a phone on its side, a tablet's long menu), it scrolls, its cut edge faded, the
            // rows past it showing there are more (DESIGN.md), rather than a row cut hard at the window's foot.
            val scroll = rememberScrollState()
            Column(Modifier.width(IntrinsicSize.Max).widthIn(min = 112.dp, max = 280.dp).fadedEdges(scroll).verticalScroll(scroll).padding(vertical = 8.dp), content = content)
        }
    }
}

/** The top and foot faded where the content scrolls on past them. */
private fun Modifier.fadedEdges(s: ScrollState) = graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }.drawWithContent {
    drawContent()
    val h = 32.dp.toPx()
    if (s.value > 0) drawRect(Brush.verticalGradient(listOf(Color.Transparent, Color.Black), endY = h), size = Size(size.width, h), blendMode = BlendMode.DstIn)
    if (s.value < s.maxValue) {
        drawRect(Brush.verticalGradient(listOf(Color.Black, Color.Transparent), startY = size.height - h, endY = size.height), topLeft = Offset(0f, size.height - h), size = Size(size.width, h), blendMode = BlendMode.DstIn)
    }
}

/**
 * A menu's row, as Material 3 measures one: 48 dp high, 12 dp in, its icon 24 dp and 12 dp before
 * the label. A switch's ([checked]) shows a check mark at its end while it's on, nothing while off.
 */
@Composable
fun MenuRow(icon: Int, text: String, checked: Boolean? = null, danger: Boolean = false, onClick: () -> Unit) {
    val t = LocalTokens.current
    val act = if (checked != null) Modifier.toggleable(checked, role = Role.Checkbox) { onClick() } else Modifier.clickable(onClick = onClick)
    Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).then(act).padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        Icon(painterResource(icon), null, Modifier.size(24.dp), tint = if (danger) t.danger else t.icon)
        Spacer(Modifier.width(12.dp))
        Text(text, Modifier.weight(1f).padding(vertical = 12.dp), style = MaterialTheme.typography.labelLarge, color = if (danger) t.danger else t.text)
        if (checked == true) {
            Spacer(Modifier.width(12.dp))
            Icon(painterResource(R.drawable.ic_m_check), null, Modifier.size(24.dp), tint = t.text)
        }
    }
}

/** Between a menu's groups. */
@Composable
fun MenuDivider() = HorizontalDivider(Modifier.padding(vertical = 8.dp), thickness = 1.dp, color = LocalTokens.current.border)

/** A small line over a menu's rows (where the document is from), with its icon. */
@Composable
fun MenuCaption(icon: Int, text: String) {
    val t = LocalTokens.current
    Row(Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, top = 4.dp, bottom = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Icon(painterResource(icon), null, Modifier.size(16.dp), tint = t.textMuted)
        Spacer(Modifier.width(8.dp))
        Text(text, style = MaterialTheme.typography.bodySmall, color = t.textMuted, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

/** Under the trigger, its end edge on the trigger's; above it when there's no room below; inside the window. */
private class UnderEnd(private val margin: Int) : PopupPositionProvider {
    override fun calculatePosition(anchorBounds: IntRect, windowSize: IntSize, layoutDirection: LayoutDirection, popupContentSize: IntSize): IntOffset {
        val x = if (layoutDirection == LayoutDirection.Ltr) anchorBounds.right - popupContentSize.width else anchorBounds.left
        val fits = anchorBounds.bottom + popupContentSize.height <= windowSize.height - margin
        val y = if (fits) anchorBounds.bottom else max(margin, anchorBounds.top - popupContentSize.height)
        return IntOffset(x.coerceIn(margin, max(margin, windowSize.width - popupContentSize.width - margin)), y)
    }
}

/**
 * A bottom sheet's state that starts open: the sheet is complete on its first frame instead of
 * sliding up (DESIGN.md). It still follows a drag and dismisses on a flick or past its threshold
 * (Material's own thresholds).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun rememberOpenSheet(): SheetState {
    val density = LocalDensity.current
    return remember {
        SheetState(
            skipPartiallyExpanded = true,
            positionalThreshold = { with(density) { 56.dp.toPx() } },
            velocityThreshold = { with(density) { 125.dp.toPx() } },
            initialValue = SheetValue.Expanded,
        )
    }
}
