package reader.app

import android.content.Context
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
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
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
import kotlin.math.roundToLong

// The Reduce file size sheet (More > Reduce file size…), the desktop's dialog: the three levels
// with what each does, the copy for the one picked made in the background (the core's reduce:
// checked to open with every page, encrypted as the file is, unsaved edits in it), and what it
// comes to — "before → after, N% smaller", or that it wouldn't be smaller, when nothing is
// offered to keep. Share and Save copy… at the foot, within thumb reach; Replace original… last,
// after a divider, in the danger colour, asking first, where the original can be written.
// Target size, after the levels, makes the finest copy under a size: a preset's at once, or one
// typed, checked as it's typed and tried on Apply (each try is several copies, never a keystroke).

/** Reduce file size's fourth choice after Edit.REDUCE_*: the finest copy under a size. */
internal const val REDUCE_TARGET = 3

/** Target size's presets, in binary megabytes as the core counts sizes (1 MB is 1,048,576 bytes); 2 MB to start with. */
internal val REDUCE_TARGETS = listOf(1L shl 20, 2L shl 20, 5L shl 20, 10L shl 20)

/** The levels, each with what it does. */
private val LEVELS = listOf(
    Triple(Edit.REDUCE_LOSSLESS, R.string.reduce_lossless, R.string.reduce_lossless_about),
    Triple(Edit.REDUCE_BALANCED, R.string.reduce_balanced, R.string.reduce_balanced_about),
    Triple(Edit.REDUCE_SMALLEST, R.string.reduce_smallest, R.string.reduce_smallest_about),
    Triple(REDUCE_TARGET, R.string.reduce_target, R.string.reduce_target_about),
)

private const val MB = 1L shl 20
private const val KB = 1L shl 10

/**
 * What's typed in Target size's field, in bytes, or null when it isn't a size. A number alone is in MB, as the
 * presets are; a unit as the sheet shows sizes ([mb], [kb]: Mo, МБ) counts as the core's (500K, 1.5 MB, 2MiB) does.
 */
internal fun typedSize(typed: String, mb: String, kb: String): Long? {
    var v = typed.trim().replace(',', '.').lowercase()
    for ((shown, unit) in listOf(mb.trim().lowercase() to "mb", kb.trim().lowercase() to "kb")) {
        if (shown.isNotEmpty() && v.endsWith(shown)) v = v.dropLast(shown.length) + unit
    }
    if (v.lastOrNull()?.let { it in '0'..'9' || it == '.' } == true) v += "mb"
    val split = v.indexOfFirst { it !in '0'..'9' && it != '.' }.let { if (it < 0) v.length else it }
    val unit = when (v.substring(split).trim()) {
        "", "b" -> 1L
        "k", "kb", "kib" -> KB
        "m", "mb", "mib" -> MB
        "g", "gb", "gib" -> 1L shl 30
        else -> return null
    }
    val n = v.substring(0, split).toDoubleOrNull() ?: return null
    val bytes = n * unit
    return if (bytes >= 1 && bytes < Long.MAX_VALUE) bytes.roundToLong() else null
}

/** The sheet's sizes, in binary units as the core counts Target size's (so a copy said to fit under 2 MB never reads as more) and the desktop shows them. */
private fun sizeText(context: Context, bytes: Long): String {
    val number = java.text.NumberFormat.getNumberInstance(context.resources.configuration.locales[0]).apply { maximumFractionDigits = 1; minimumFractionDigits = 1 }
    return when {
        bytes >= MB -> context.getString(R.string.reduce_size_mb, number.format(bytes / MB.toDouble()))
        else -> context.getString(R.string.reduce_size_kb, number.format(bytes / KB.toDouble()))
    }
}

/** A size Target size was given, whole megabytes or kilobytes as such ("2 MB"). */
private fun targetText(context: Context, bytes: Long): String = when {
    bytes >= MB && bytes % MB == 0L -> context.getString(R.string.reduce_size_mb, (bytes / MB).toString())
    bytes in KB until MB && bytes % KB == 0L -> context.getString(R.string.reduce_size_kb, (bytes / KB).toString())
    else -> sizeText(context, bytes)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ReduceSheet(
    state: ReaderModel.Reduce,
    unsaved: Boolean,
    onLevel: (Int) -> Unit,
    onTarget: (Long) -> Unit,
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
    val size = { bytes: Long -> sizeText(context, bytes) }
    val target = { bytes: Long -> targetText(context, bytes) }
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        Column(Modifier.fillMaxWidth().weight(1f, fill = false).verticalScroll(rememberScrollState()).windowInsetsPadding(WindowInsets.navigationBars).padding(start = 20.dp, end = 20.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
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
            if (state.level == REDUCE_TARGET) TargetSizes(state.target, target, onTarget)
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
                    // Target size: whether it fits, said as it is; the smallest readable copy still
                    // too large is offered when it's smaller, since it's the nearest there is.
                    outcome is ReaderModel.Outcome.Made && outcome.target > 0 -> {
                        val r = outcome.reduced
                        val said = when {
                            outcome.met && !r.smaller -> stringResource(R.string.reduce_target_already, size(r.before), target(outcome.target))
                            outcome.met -> stringResource(R.string.reduce_target_met, size(r.before), size(r.after), r.percent.roundToInt().toString(), target(outcome.target))
                            else -> stringResource(R.string.reduce_target_missed, size(r.after), target(outcome.target))
                        }
                        Text(said, style = MaterialTheme.typography.bodyLarge.copy(fontFeatureSettings = TABULAR), fontWeight = if (r.smaller) FontWeight.Medium else null, color = t.text)
                    }
                    outcome is ReaderModel.Outcome.Made && !outcome.reduced.smaller ->
                        Text(stringResource(R.string.reduce_no_smaller, size(outcome.reduced.before)), style = MaterialTheme.typography.bodyLarge.copy(fontFeatureSettings = TABULAR), color = t.text)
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

/**
 * Target size's sizes: the presets, ringed in the accent when picked (a tap makes its copy at once), then a field for
 * another with Apply; what's typed is checked as it's typed and said under the field until it's a size.
 */
@Composable
private fun TargetSizes(target: Long, text: (Long) -> String, onTarget: (Long) -> Unit) {
    val t = LocalTokens.current
    val mb = stringResource(R.string.reduce_size_mb, "")
    val kb = stringResource(R.string.reduce_size_kb, "")
    var typed by rememberSaveable { mutableStateOf("") }
    var bad by rememberSaveable { mutableStateOf(false) }
    val sizes = stringResource(R.string.reduce_target_sizes)
    val other = stringResource(R.string.reduce_target_other)
    val focus = LocalFocusManager.current
    val apply = {
        val bytes = typedSize(typed, mb, kb)
        bad = bytes == null
        if (bytes != null) {
            focus.clearFocus()
            onTarget(bytes)
        }
    }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(Modifier.fillMaxWidth().selectableGroup().semantics { contentDescription = sizes }, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            for (preset in REDUCE_TARGETS) {
                val picked = target == preset
                Box(
                    Modifier.weight(1f).heightIn(min = 48.dp).clip(RoundedCornerShape(10.dp)).background(t.bgBase)
                        .border(if (picked) 2.dp else 1.dp, if (picked) t.accent else t.border, RoundedCornerShape(10.dp))
                        .selectable(picked, role = Role.RadioButton) {
                            typed = ""
                            bad = false
                            onTarget(preset)
                        },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(text(preset), color = t.text, style = MaterialTheme.typography.bodyLarge.copy(fontFeatureSettings = TABULAR), maxLines = 1, overflow = TextOverflow.Ellipsis, autoSize = TextAutoSize.StepBased(minFontSize = 10.sp, maxFontSize = 16.sp))
                }
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(
                value = typed,
                onValueChange = {
                    typed = it
                    bad = it.isNotBlank() && typedSize(it, mb, kb) == null
                },
                modifier = Modifier.weight(1f),
                placeholder = { Text(other, maxLines = 1) },
                label = null,
                singleLine = true,
                isError = bad,
                textStyle = MaterialTheme.typography.bodyLarge.copy(fontFeatureSettings = TABULAR, color = t.text),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Ascii, imeAction = ImeAction.Done),
                keyboardActions = KeyboardActions(onDone = { apply() }),
            )
            Box(
                Modifier.heightIn(min = 48.dp).clip(RoundedCornerShape(10.dp)).border(1.dp, t.border, RoundedCornerShape(10.dp))
                    .clickable(role = Role.Button, onClick = apply).padding(horizontal = 16.dp, vertical = 12.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(stringResource(R.string.apply), color = t.text, fontWeight = FontWeight.Medium, maxLines = 1)
            }
        }
        if (bad) FieldError(stringResource(R.string.reduce_target_invalid))
    }
}

/** Asked before the reduced copy goes in the original's place; [name] is the document's. */
@Composable
internal fun ReplaceWithReducedDialog(name: String, onReplace: () -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                Text(stringResource(R.string.reduce_replace_question, name), color = t.text)
            }
        },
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
        modifier.heightIn(min = 48.dp).clip(RoundedCornerShape(10.dp)).background(if (main) t.contrast else Color.Transparent)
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
