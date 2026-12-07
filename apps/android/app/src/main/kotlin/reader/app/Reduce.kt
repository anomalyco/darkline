package reader.app

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import reader.app.ui.LocalTokens
import reader.app.ui.rememberOpenSheet
import reader.engine.Edit
import kotlin.math.roundToInt

// The Reduce file size sheet (More > Reduce file size…), the desktop's dialog: the three levels
// with what each does, the copy for the one picked made in the background (the core's reduce:
// checked to open with every page, encrypted as the file is, unsaved edits in it), and what it
// comes to — "before → after, N% smaller", or that it wouldn't be smaller, when nothing is
// offered to keep. Share and Save copy… at the foot, within thumb reach; Replace original… last,
// after a divider, in the danger colour, asking first, where the original can be written.

/** The levels, each with what it does. */
private val LEVELS = listOf(
    Triple(Edit.REDUCE_LOSSLESS, R.string.reduce_lossless, R.string.reduce_lossless_about),
    Triple(Edit.REDUCE_BALANCED, R.string.reduce_balanced, R.string.reduce_balanced_about),
    Triple(Edit.REDUCE_SMALLEST, R.string.reduce_smallest, R.string.reduce_smallest_about),
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ReduceSheet(
    state: ReaderModel.Reduce,
    unsaved: Boolean,
    onLevel: (Int) -> Unit,
    onShare: () -> Unit,
    onSave: () -> Unit,
    onReplace: () -> Unit,
    onDismiss: () -> Unit,
) {
    val t = LocalTokens.current
    val outcome = state.outcome
    val working = outcome == null
    val smaller = state.smaller != null
    val compression = stringResource(R.string.reduce_compression)
    val context = androidx.compose.ui.platform.LocalContext.current
    val size = { bytes: Long -> android.text.format.Formatter.formatFileSize(context, bytes) }
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        Column(Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.navigationBars).padding(start = 20.dp, end = 20.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text(stringResource(R.string.reduce_title), style = MaterialTheme.typography.titleMedium, color = t.text)
            Column(Modifier.selectableGroup().semantics { contentDescription = compression }) {
                for ((level, name, about) in LEVELS) {
                    val picked = state.level == level
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = 48.dp).selectable(picked, role = Role.RadioButton) { onLevel(level) }.padding(vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        RadioButton(selected = picked, onClick = null, colors = RadioButtonDefaults.colors(selectedColor = t.accent, unselectedColor = t.textMuted))
                        Spacer(Modifier.width(12.dp))
                        Column {
                            Text(stringResource(name), style = MaterialTheme.typography.bodyLarge, color = t.text)
                            Text(stringResource(about), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
                        }
                    }
                }
            }
            // What it comes to, in tabular figures (the sizes change as levels are picked), said
            // aloud as it lands; three lines kept, so nothing moves while it's worked out.
            Column(Modifier.fillMaxWidth().heightIn(min = 72.dp).semantics { liveRegion = LiveRegionMode.Polite }, verticalArrangement = Arrangement.spacedBy(4.dp)) {
                when {
                    working -> Row(verticalAlignment = Alignment.CenterVertically) {
                        CircularProgressIndicator(Modifier.size(16.dp), color = t.textMuted, strokeWidth = 2.dp)
                        Spacer(Modifier.width(8.dp))
                        Text(stringResource(R.string.reduce_working), style = MaterialTheme.typography.bodyLarge, color = t.textMuted)
                    }
                    outcome is ReaderModel.Outcome.Failed ->
                        Text(outcome.error, style = MaterialTheme.typography.bodyLarge, color = t.danger)
                    outcome is ReaderModel.Outcome.Made && !outcome.reduced.smaller ->
                        Text(stringResource(R.string.reduce_no_smaller, size(outcome.reduced.before)), style = MaterialTheme.typography.bodyLarge, color = t.text)
                    outcome is ReaderModel.Outcome.Made ->
                        Text(
                            stringResource(R.string.reduce_smaller, size(outcome.reduced.before), size(outcome.reduced.after), outcome.reduced.percent.roundToInt().toString()),
                            style = MaterialTheme.typography.bodyLarge.copy(fontFeatureSettings = TABULAR),
                            fontWeight = FontWeight.Medium,
                            color = t.text,
                        )
                }
                // A signed file's copy keeps no signature (it's a rewrite): said here, not as
                // another dialog, since Save copy… leaves the signed file as it is.
                if (state.signed) Text(stringResource(R.string.reduce_signed), style = MaterialTheme.typography.bodyMedium, color = t.warning)
                if (unsaved) Text(stringResource(R.string.reduce_unsaved_kept), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
            }
            // Nothing worth keeping: no buttons (as the desktop offers no save).
            if (working || smaller) {
                Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    SheetAction(Modifier.weight(1f), main = false, text = stringResource(R.string.share), spinning = false, enabled = smaller, onClick = onShare)
                    SheetAction(Modifier.weight(1f), main = true, text = stringResource(R.string.reduce_save_copy), spinning = working, enabled = smaller, onClick = onSave)
                }
                // Only where the original can be written (not another app's file, shared for reading).
                if (smaller && state.replaceable) {
                    Text(
                        stringResource(R.string.reduce_replace),
                        style = MaterialTheme.typography.bodyLarge,
                        color = t.danger,
                        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(role = Role.Button, onClick = onReplace).padding(vertical = 12.dp),
                    )
                }
            }
        }
    }
}

/** Tabular figures, so the sizes don't shift as they change. */
private const val TABULAR = "tnum"

/** Asked before the reduced copy goes in the original's place; [name] is the document's. */
@Composable
internal fun ReplaceWithReducedDialog(name: String, onReplace: () -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        text = { Text(stringResource(R.string.reduce_replace_question, name), color = t.text) },
        confirmButton = {
            TextButton(onClick = onReplace, shape = MaterialTheme.shapes.small) {
                Text(stringResource(R.string.reduce_replace_button, name), color = t.danger, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        },
        dismissButton = { TextButton(onClick = onDismiss, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) } },
    )
}

/** A button of the sheet's ([main]: filled), [spinning] in its own width while the copy is made. */
@Composable
private fun SheetAction(modifier: Modifier, main: Boolean, text: String, spinning: Boolean, enabled: Boolean, onClick: () -> Unit) {
    val t = LocalTokens.current
    val fg = if (main) t.onContrast else t.text
    val working = stringResource(R.string.reduce_working)
    Box(
        modifier.height(44.dp).clip(RoundedCornerShape(10.dp)).background(if (main) t.contrast else Color.Transparent)
            .then(if (main) Modifier else Modifier.border(1.dp, t.border, RoundedCornerShape(10.dp)))
            .then(if (spinning) Modifier.semantics { contentDescription = working } else Modifier.clickable(enabled = enabled, role = Role.Button, onClick = onClick)),
        contentAlignment = Alignment.Center,
    ) {
        if (spinning) {
            CircularProgressIndicator(Modifier.size(20.dp), color = fg, strokeWidth = 2.dp)
        } else {
            Text(text, color = fg, fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.padding(horizontal = 12.dp), autoSize = TextAutoSize.StepBased(minFontSize = 10.sp, maxFontSize = 15.sp))
        }
    }
}
