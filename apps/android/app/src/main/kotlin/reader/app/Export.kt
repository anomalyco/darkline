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
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import reader.app.ui.LocalTokens
import reader.app.ui.rememberOpenSheet
import reader.ffi.Native

// The Export sheet (More > Export): the document as a Word or an Excel file, written by the core,
// then handed to the share sheet or saved in Files. Once it has taken a moment (most take less,
// and a spinner there and gone would flicker) the button pressed spins in its own width and the
// other one is Cancel, so nothing moves; a failure is said under the
// format picked, in its line's place, until the sheet closes or another begins.

/** The formats, each with what its file has; PDF only when the document can be converted to it. */
private fun formats(canConvertPdf: Boolean) = buildList {
    if (canConvertPdf) add(Triple(Native.EXPORT_PDF, R.string.convert_to_pdf, R.string.save_as_pdf))
    add(Triple(Native.EXPORT_DOCX, R.string.export_word, R.string.export_word_about))
    add(Triple(Native.EXPORT_XLSX, R.string.export_excel, R.string.export_excel_about))
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ExportSheet(state: ReaderModel.Export, canConvertPdf: Boolean, onFormat: (Int) -> Unit, onShare: () -> Unit, onFiles: () -> Unit, onCancel: () -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    val running = state.running
    // A file under way for a moment: only then the spinner and Cancel.
    var slow by remember(running) { mutableStateOf(false) }
    LaunchedEffect(running) {
        if (running != null) {
            delay(SLOW_MS)
            slow = true
        }
    }
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        Column(Modifier.fillMaxWidth().weight(1f, fill = false).verticalScroll(rememberScrollState()).windowInsetsPadding(WindowInsets.navigationBars).padding(start = 20.dp, end = 20.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text(stringResource(R.string.export), style = MaterialTheme.typography.titleMedium, color = t.text)
            Column(Modifier.selectableGroup()) {
                for ((format, name, about) in formats(canConvertPdf)) {
                    val picked = state.format == format
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = 48.dp).selectable(picked, enabled = running == null, role = Role.RadioButton) { onFormat(format) }.padding(vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        RadioButton(selected = picked, onClick = null, colors = RadioButtonDefaults.colors(selectedColor = t.accent, unselectedColor = t.textMuted, disabledSelectedColor = t.accent, disabledUnselectedColor = t.textMuted))
                        Spacer(Modifier.width(12.dp))
                        Column {
                            Text(if (format == Native.EXPORT_PDF) "PDF" else stringResource(name), style = MaterialTheme.typography.bodyLarge, color = t.text)
                            // Reserve the description height, but let a failure explain how to retry.
                            val error = state.error.takeIf { picked }
                            Text(error ?: stringResource(about), style = MaterialTheme.typography.bodyMedium, color = if (error != null) t.danger else t.textMuted, minLines = 2, maxLines = if (error == null) 2 else Int.MAX_VALUE, overflow = TextOverflow.Ellipsis)
                        }
                    }
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                val cancel = stringResource(R.string.cancel)
                val busy: () -> Unit = { if (slow) onCancel() }
                SheetButton(Modifier.weight(1f), main = false, text = if (slow && running == ExportTo.Share) cancel else stringResource(R.string.save_to_files), spinning = slow && running == ExportTo.Files, onClick = if (running == null) onFiles else busy)
                SheetButton(Modifier.weight(1f), main = true, text = if (slow && running == ExportTo.Files) cancel else stringResource(R.string.share), spinning = slow && running == ExportTo.Share, onClick = if (running == null) onShare else busy)
            }
        }
    }
}

private typealias ExportTo = ReaderModel.ExportTo

/** How long a file is under way before the sheet shows it is. */
private const val SLOW_MS = 400L

/** A button of the sheet's ([main]: filled), [spinning] in its own width while its file is written. */
@Composable
private fun SheetButton(modifier: Modifier, main: Boolean, text: String, spinning: Boolean, onClick: () -> Unit) {
    val t = LocalTokens.current
    val fg = if (main) t.onContrast else t.text
    val label = stringResource(R.string.exporting)
    Box(
        modifier.heightIn(min = 48.dp).clip(RoundedCornerShape(10.dp)).background(if (main) t.contrast else Color.Transparent)
            .then(if (main) Modifier else Modifier.border(1.dp, t.border, RoundedCornerShape(10.dp)))
            .then(if (spinning) Modifier.semantics { contentDescription = label } else Modifier.clickable(role = Role.Button, onClick = onClick)),
        contentAlignment = Alignment.Center,
    ) {
        if (spinning) {
            CircularProgressIndicator(Modifier.size(20.dp), color = fg, strokeWidth = 2.dp)
        } else {
            // On one line, smaller before it's cut (a large font size, a long language).
            Text(text, color = fg, fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.padding(horizontal = 12.dp), autoSize = TextAutoSize.StepBased(minFontSize = 10.sp, maxFontSize = 15.sp))
        }
    }
}
