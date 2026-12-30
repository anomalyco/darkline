package reader.app.ui

import androidx.compose.foundation.gestures.ScrollableState
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp

/** The top and foot faded where the content scrolls on past them. */
@Composable
fun Modifier.fadedVerticalScroll(): Modifier {
    val state = rememberScrollState()
    return scrollEdgeFade(state).verticalScroll(state)
}

@Composable
fun Modifier.fadedHorizontalScroll(): Modifier {
    val state = rememberScrollState()
    return horizontalEdgeFade(state).horizontalScroll(state)
}

fun Modifier.horizontalEdgeFade(state: ScrollableState) = graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }.drawWithContent {
    drawContent()
    val w = minOf(16.dp.toPx(), size.width / 2)
    val rtl = layoutDirection == LayoutDirection.Rtl
    val left = if (rtl) state.canScrollForward else state.canScrollBackward
    val right = if (rtl) state.canScrollBackward else state.canScrollForward
    if (left) {
        drawRect(Brush.horizontalGradient(listOf(Color.Transparent, Color.Black), endX = w), size = Size(w, size.height), blendMode = BlendMode.DstIn)
    }
    if (right) {
        drawRect(Brush.horizontalGradient(listOf(Color.Black, Color.Transparent), startX = size.width - w, endX = size.width), topLeft = Offset(size.width - w, 0f), size = Size(w, size.height), blendMode = BlendMode.DstIn)
    }
}

fun Modifier.scrollEdgeFade(state: ScrollableState) = graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }.drawWithContent {
    drawContent()
    val h = minOf(16.dp.toPx(), size.height / 2)
    if (state.canScrollBackward) drawRect(Brush.verticalGradient(listOf(Color.Transparent, Color.Black), endY = h), size = Size(size.width, h), blendMode = BlendMode.DstIn)
    if (state.canScrollForward) {
        drawRect(Brush.verticalGradient(listOf(Color.Black, Color.Transparent), startY = size.height - h, endY = size.height), topLeft = Offset(0f, size.height - h), size = Size(size.width, h), blendMode = BlendMode.DstIn)
    }
}
