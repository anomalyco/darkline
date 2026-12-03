package reader.app

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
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
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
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
    // Only with everything replaced does it go by itself (one notice a composition: the caller keys it).
    val time = if (notice.kinds.isEmpty()) rememberCountdown(NOTICE_MS, onClose) else null
    var details by remember { mutableStateOf(false) }
    val title = pluralStringResource(R.plurals.replaced, notice.replaced, notice.replaced) +
        if (notice.refused > 0) " · " + pluralStringResource(R.plurals.not_replaced, notice.refused, notice.refused) else ""
    Box(Modifier.fillMaxSize().then(modifier), contentAlignment = Alignment.BottomCenter) {
        Pill(
            Modifier.padding(horizontal = 16.dp).semantics { liveRegion = LiveRegionMode.Polite }.then(if (time != null) Modifier.holding(time) else Modifier),
            // The time left along its foot, clipped to the pill, as Home's Undo pill.
            overlay = { if (time != null) Box(Modifier.matchParentSize().drain(time, t.accent)) },
        ) {
            PillText(title)
            if (time == null) PillButton(stringResource(R.string.show_details), { details = true })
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
