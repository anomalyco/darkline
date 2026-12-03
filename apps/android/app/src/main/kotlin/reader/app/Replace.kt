package reader.app

import android.os.SystemClock
import android.provider.Settings
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.matchParentSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import androidx.compose.runtime.withFrameMillis
import reader.app.ui.LocalTokens
import reader.ffi.Native

/** How long a replace's notice with nothing left to fix stays (unless a finger is on it). */
private const val NOTICE_MS = 5000

/**
 * What a replace did, over the bars: "Replaced 87 · 10 not replaced" and close; with matches not replaced, Show details
 * (each reason once, its count and pages), and it stays until closed (DESIGN.md: an error stays until dismissed). With
 * everything replaced it goes after five seconds, a thin bar along its foot draining over them, held while it's touched,
 * as Home's Undo pill (DESIGN.md: a pill that leaves on its own; with animations off, no bar, the same time). Complete on
 * its first frame, as every pill.
 */
@Composable
internal fun ReplaceNoticePill(notice: ReaderModel.ReplaceNotice, modifier: Modifier, onClose: () -> Unit) {
    val t = LocalTokens.current
    val context = LocalContext.current
    val still = remember { Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f }
    val timed = notice.kinds.isEmpty()
    var held by remember(notice.id) { mutableStateOf(false) }
    var left by remember(notice.id) { mutableLongStateOf(NOTICE_MS.toLong()) }
    var details by remember(notice.id) { mutableStateOf(false) }
    if (timed) {
        LaunchedEffect(notice.id) {
            var last = SystemClock.uptimeMillis()
            while (left > 0) {
                // Each frame while the bar shows; with animations off, a few times a second.
                if (still) delay(100) else withFrameMillis { }
                val now = SystemClock.uptimeMillis()
                if (!held) left -= now - last
                last = now
            }
            onClose()
        }
    }
    val title = stringResource(R.string.replaced, notice.replaced) + if (notice.refused > 0) " · " + stringResource(R.string.not_replaced, notice.refused) else ""
    Box(Modifier.fillMaxSize().then(modifier), contentAlignment = Alignment.BottomCenter) {
        Pill(
            Modifier.padding(horizontal = 16.dp).semantics { liveRegion = LiveRegionMode.Polite }.pointerInput(notice.id) {
                awaitPointerEventScope {
                    while (true) {
                        val e = awaitPointerEvent(PointerEventPass.Initial)
                        held = when (e.type) {
                            PointerEventType.Press, PointerEventType.Enter -> true
                            PointerEventType.Release, PointerEventType.Exit -> e.changes.any { it.pressed }
                            else -> held
                        }
                    }
                }
            },
            overlay = {
                // The time left along its foot, draining from the end (drawn only: no layout each frame).
                if (timed && !still) {
                    Box(
                        Modifier.matchParentSize().drawBehind {
                            val w = size.width * (left.coerceAtLeast(0).toFloat() / NOTICE_MS)
                            val h = 2.dp.toPx()
                            drawRect(t.accent, topLeft = Offset(if (layoutDirection == LayoutDirection.Rtl) size.width - w else 0f, size.height - h), size = Size(w, h))
                        },
                    )
                }
            },
        ) {
            PillText(title)
            if (!timed) PillButton(stringResource(R.string.show_details), { details = true })
            val close = stringResource(R.string.close)
            Box(Modifier.width(PILL_ITEM).fillMaxHeight().clip(CAPSULE).clickable(role = Role.Button, onClick = onClose).semantics { contentDescription = close }, contentAlignment = Alignment.Center) {
                Icon(painterResource(R.drawable.ic_close), null, Modifier.size(22.dp), tint = t.icon)
            }
        }
    }
    if (details) {
        AlertDialog(
            onDismissRequest = { details = false },
            title = { Text(title) },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    for (k in notice.kinds) Text(skipped(k), Modifier.padding(vertical = 6.dp), style = MaterialTheme.typography.bodyMedium, color = t.text)
                }
            },
            confirmButton = { TextButton({ details = false }) { Text(stringResource(R.string.done)) } },
        )
    }
}

/** A reason matches weren't replaced, in plain words, with how many and their pages. */
@Composable
private fun skipped(k: ReaderModel.Skipped): String {
    val why = when (k.kind) {
        Native.REFUSED_LAYOUT -> pluralStringResource(R.plurals.replace_skipped_layout, k.count, k.count)
        Native.REFUSED_LINES -> pluralStringResource(R.plurals.replace_skipped_lines, k.count, k.count)
        Native.REFUSED_STYLES -> pluralStringResource(R.plurals.replace_skipped_styles, k.count, k.count)
        Native.REFUSED_TEXT -> pluralStringResource(R.plurals.replace_skipped_text, k.count, k.count)
        else -> pluralStringResource(R.plurals.replace_skipped_other, k.count, k.count)
    }
    val pages = k.pages.sorted().joinToString(", ") { (it + 1).toString() }
    return why + " · " + pluralStringResource(R.plurals.replace_pages, k.pages.size, k.pages.size, pages)
}
