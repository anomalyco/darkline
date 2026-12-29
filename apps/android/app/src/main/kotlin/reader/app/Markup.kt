package reader.app

import android.content.ContentResolver
import android.content.Intent
import android.net.Uri
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.VerticalDivider
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.PopupProperties
import kotlin.math.abs
import kotlin.math.roundToInt
import reader.app.ui.LocalTokens
import reader.app.ui.Menu
import reader.engine.Annot
import reader.engine.Edit
import reader.engine.StampInfo
import reader.engine.Style
import reader.pages.PageView

// The markup bar, the bar of a selected annotation, the close prompts and the text dialogs: all
// shown complete on the frame they're asked for (DESIGN.md), each a plain composable over the pages.

/** An annotation colour (the desktop's six) and its name for a screen reader. */
internal class Swatch(val color: Color, val name: Int)

internal val SWATCHES = listOf(
    Swatch(Color(0xFFFFD43B), R.string.colour_yellow),
    Swatch(Color(0xFF40C057), R.string.colour_green),
    Swatch(Color(0xFF339AF0), R.string.colour_blue),
    Swatch(Color(0xFF9775FA), R.string.colour_purple),
    Swatch(Color(0xFFF03E3E), R.string.colour_red),
    Swatch(Color(0xFF000000), R.string.colour_black),
)

internal const val YELLOW = 0
internal const val RED = 4

/** A line's width in points: ink, a rectangle's sides, an arrow. */
internal const val LINE = 2f

/** A new text box's text size in points, and the sizes its strip offers (the desktop's). */
internal const val TEXT_SIZE = 12f
internal val TEXT_SIZES = floatArrayOf(8f, 10f, 12f, 14f, 18f, 24f, 36f)

internal fun style(c: Color, width: Float, opacity: Float = 1f) = Style(c.red, c.green, c.blue, opacity, width)

/** The swatch nearest an annotation's colour (the one its chip rings). */
internal fun nearest(a: Annot): Int = SWATCHES.indices.minBy { i ->
    val c = SWATCHES[i].color
    abs(c.red - a.color[0]) + abs(c.green - a.color[1]) + abs(c.blue - a.color[2])
}

/** Picked in the system's picker: read and write kept across restarts (saved in place), else read only. */
internal fun keepAccess(resolver: ContentResolver, uri: Uri) {
    runCatching { resolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION) }
        .onFailure { runCatching { resolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION) } }
}

@Composable
private fun SmallIcon(icon: Int, label: String, onClick: () -> Unit) {
    IconButton(onClick = onClick, modifier = Modifier.size(48.dp)) { Icon(painterResource(icon), label, Modifier.size(20.dp), tint = LocalTokens.current.icon) }
}

@Composable
internal fun Chip(colour: Color, size: Int, ringed: Boolean) {
    val t = LocalTokens.current
    Box(
        Modifier.size(size.dp).clip(CircleShape).background(colour)
            .border(BorderStroke(if (ringed) 2.dp else 1.dp, if (ringed) t.text else t.borderStrong), CircleShape),
    )
}

/**
 * A pill's row of 48 dp buttons: wider than the window (a phone held upright), it scrolls, the
 * edge where it's cut faded rather than cut hard (DESIGN.md).
 */
@Composable
private fun BarRow(content: @Composable RowScope.() -> Unit) {
    val scroll = rememberScrollState()
    Row(Modifier.fadedEdges(scroll).horizontalScroll(scroll), verticalAlignment = Alignment.CenterVertically, content = content)
}

private fun Modifier.fadedEdges(s: ScrollState) = graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }.drawWithContent {
    drawContent()
    val w = 24.dp.toPx()
    if (s.value > 0) drawRect(Brush.horizontalGradient(listOf(Color.Transparent, Color.Black), endX = w), size = Size(w, size.height), blendMode = BlendMode.DstIn)
    if (s.value < s.maxValue) {
        drawRect(Brush.horizontalGradient(listOf(Color.Black, Color.Transparent), startX = size.width - w, endX = size.width), topLeft = Offset(size.width - w, 0f), size = Size(w, size.height), blendMode = BlendMode.DstIn)
    }
}

internal fun removalLabel(kind: Int): Int = when (kind) {
    Edit.HIGHLIGHT -> R.string.markup_remove_highlight
    Edit.UNDERLINE -> R.string.markup_remove_underline
    // The mobile interface groups strike-throughs and wavy underlines together.
    Edit.STRIKE -> R.string.markup_remove_text_mark
    Edit.NOTE -> R.string.markup_delete_note
    Edit.INK -> R.string.markup_delete_drawing
    Edit.SQUARE, Edit.ARROW -> R.string.markup_delete_shape
    Edit.TEXT_BOX -> R.string.markup_delete_text_box
    Edit.SIGNATURE -> R.string.delete_signature
    Edit.STAMP -> R.string.stamps_delete
    Edit.IMAGE -> R.string.edit_delete_image
    else -> R.string.markup_delete_annotation
}

/**
 * A selected annotation's actions: its colours (when it can take another), a text box's size, its
 * words (a note's; a text box is typed in where it is), Delete. [typing]: the text box typed in
 * now, while text in it is selected (no Edit text: it's being typed in).
 */
@Composable
internal fun AnnotBar(
    annot: Annot, onColour: (Int) -> Unit, onEditText: () -> Unit, onDelete: () -> Unit, onClose: () -> Unit, modifier: Modifier,
    stamp: StampInfo? = null, onTurn: () -> Unit = {}, onOpacity: (Float) -> Unit = {}, onKeep: () -> Unit = {},
    onSize: (Float) -> Unit = {}, typing: Boolean = false,
) {
    val t = LocalTokens.current
    Pill(modifier) {
        BarRow {
            if (annot.restylable) {
                val current = nearest(annot)
                SWATCHES.forEachIndexed { i, s ->
                    val name = stringResource(s.name)
                    Box(
                        Modifier.size(48.dp).clip(CAPSULE).selectable(i == current, role = Role.RadioButton) { onColour(i) }.semantics { contentDescription = name },
                        contentAlignment = Alignment.Center,
                    ) { Chip(s.color, 22, i == current) }
                }
                VerticalDivider(Modifier.height(24.dp).padding(horizontal = 4.dp), color = t.border, thickness = 1.dp)
            }
            if (annot.kind == Edit.TEXT_BOX && annot.restylable) TextSize(annot.width, onSize)
            if (annot.kind == Edit.NOTE || (annot.kind == Edit.TEXT_BOX && !typing)) {
                TextButton(onClick = onEditText, modifier = Modifier.height(48.dp), shape = CAPSULE) { Text(stringResource(if (annot.kind == Edit.NOTE) R.string.markup_edit_note else R.string.edit_text), color = t.text) }
            }
            if (annot.turnable) {
                // A stamp placed here: Turn 90°, Opacity, Save to my stamps (one's own).
                SmallIcon(R.drawable.ic_r_rotate_right, stringResource(R.string.stamps_turn), onTurn)
                var levels by remember { mutableStateOf(false) }
                Box {
                    SmallIcon(R.drawable.ic_opacity, stringResource(R.string.stamps_opacity)) { levels = true }
                    DropdownMenu(levels, onDismissRequest = { levels = false }) {
                        for (v in listOf(0.25f, 0.5f, 0.75f, 1f)) {
                            DropdownMenuItem(text = { Text("${(v * 100).roundToInt()}%") }, trailingIcon = { if (stamp != null && abs(stamp.opacity - v) < 0.01f) Icon(painterResource(R.drawable.ic_m_check), null, Modifier.size(18.dp)) }, onClick = {
                                levels = false
                                onOpacity(v)
                            })
                        }
                    }
                }
                if (stamp?.keepable == true) SmallIcon(R.drawable.ic_bookmark_add, stringResource(R.string.stamps_save_mine), onKeep)
                VerticalDivider(Modifier.height(24.dp).padding(horizontal = 4.dp), color = t.border, thickness = 1.dp)
            }
            SmallIcon(R.drawable.ic_trash, stringResource(removalLabel(annot.kind)), onDelete)
            SmallIcon(R.drawable.ic_close, stringResource(R.string.done), onClose)
        }
    }
}

/** A text box's size, the presets in a menu that doesn't take the keys (a box typed in keeps them). */
@Composable
private fun TextSize(size: Float, onSize: (Float) -> Unit) {
    val t = LocalTokens.current
    var open by remember { mutableStateOf(false) }
    Box {
        TextButton(onClick = { open = true }, modifier = Modifier.height(48.dp), shape = CAPSULE) {
            Text(stringResource(R.string.text_size) + " " + size.roundToInt(), color = t.text)
        }
        DropdownMenu(open, onDismissRequest = { open = false }, properties = PopupProperties(focusable = false), containerColor = t.bgBase, shape = RoundedCornerShape(10.dp), border = BorderStroke(1.dp, t.border)) {
            for (v in TEXT_SIZES) {
                val on = abs(v - size) < 0.01f
                DropdownMenuItem(
                    text = { Text(v.roundToInt().toString(), color = t.text, fontWeight = if (on) FontWeight.SemiBold else null) },
                    onClick = {
                        open = false
                        if (!on) onSize(v)
                    },
                    modifier = Modifier.selectable(on, role = Role.RadioButton) {},
                )
            }
        }
    }
}

/** The document's file was moved or deleted under unsaved edits (shown from their journal): saving them goes to a new file. */
@Composable
internal fun FileMissingBanner(name: String, onSaveCopy: () -> Unit) {
    val t = LocalTokens.current
    Row(Modifier.fillMaxWidth().background(t.layer01).padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(stringResource(R.string.file_missing, name), Modifier.weight(1f).padding(vertical = 12.dp), style = MaterialTheme.typography.bodyMedium, color = t.text)
        TextButton(onClick = onSaveCopy, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.save_copy), color = t.text) }
    }
}

/** Unsaved edits that couldn't be written to the journal (a full device): said under the bar until a write works; editing goes on. */
@Composable
internal fun JournalFailedBanner() {
    val t = LocalTokens.current
    Row(Modifier.fillMaxWidth().background(t.layer01).padding(horizontal = 16.dp), verticalAlignment = Alignment.CenterVertically) {
        Icon(painterResource(R.drawable.ic_r_error), null, Modifier.size(20.dp), tint = t.danger)
        Text(stringResource(R.string.journal_failed), Modifier.weight(1f).padding(start = 12.dp).padding(vertical = 12.dp), style = MaterialTheme.typography.bodyMedium, color = t.text)
    }
}

/** A damaged file read repaired (the desktop's notice, under the bar), until it's closed. */
@Composable
internal fun RepairedBanner(onClose: () -> Unit) {
    val t = LocalTokens.current
    Row(Modifier.fillMaxWidth().background(t.layer01).padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(stringResource(R.string.repaired_notice, stringResource(R.string.app_name)), Modifier.weight(1f).padding(vertical = 12.dp), style = MaterialTheme.typography.bodyMedium, color = t.text)
        IconButton(onClick = onClose) { Icon(painterResource(R.drawable.ic_r_close), stringResource(R.string.close), Modifier.size(20.dp), tint = t.icon) }
    }
}

/**
 * A note's or a text box's words: [initial] to start from, [error] said under the field (a text
 * box's font lacking letters) until the words change.
 */
@Composable
internal fun TextDialog(title: String, initial: String, error: String?, onDismiss: () -> Unit, onDone: (String) -> Unit) {
    val t = LocalTokens.current
    var text by remember { mutableStateOf(initial) }
    var shownError by remember(error) { mutableStateOf(error) }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        title = { Text(title, color = t.text) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                OutlinedTextField(
                    value = text,
                    onValueChange = {
                        text = it
                        shownError = null
                    },
                    modifier = Modifier.fillMaxWidth().focusRequester(focus),
                    minLines = 3,
                    isError = shownError != null,
                )
                shownError?.let {
                    Spacer(Modifier.height(8.dp))
                    FieldError(it)
                }
            }
        },
        confirmButton = { TextButton(onClick = { onDone(text) }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.done)) } },
        dismissButton = { TextButton(onClick = onDismiss, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) } },
    )
}

/** An error pill's Details: what failed, the engine's reason in its words, and Try again when there's one. */
@Composable
internal fun FailureDetailsDialog(d: FailureDetails, onClose: () -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = onClose,
        containerColor = t.bgBase,
        title = { Text(d.title, color = t.text) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                Text(d.why, color = t.textMuted)
            }
        },
        confirmButton = {
            d.onTryAgain?.let { again ->
                TextButton(onClick = {
                    onClose()
                    again()
                }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.try_again)) }
            }
        },
        dismissButton = { TextButton(onClick = onClose, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.close)) } },
    )
}

/**
 * Closing a document with unsaved edits (the desktop's question): Save (true), Don't Save (false)
 * or Cancel (null, as dismissing it).
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun SaveChanges(name: String, onAnswer: (Boolean?) -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = { onAnswer(null) },
        containerColor = t.bgBase,
        title = { Text(stringResource(R.string.save_changes, name), color = t.text, maxLines = 3, overflow = TextOverflow.MiddleEllipsis) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                Text(stringResource(R.string.save_changes_about), color = t.textMuted)
                Spacer(Modifier.height(16.dp))
                FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End)) {
                    TextButton(onClick = { onAnswer(false) }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.dont_save), color = t.danger) }
                    TextButton(onClick = { onAnswer(null) }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) }
                    TextButton(onClick = { onAnswer(true) }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.save)) }
                }
            }
        },
        confirmButton = {},
    )
}

/**
 * The file changed (another app, a sync) since the unsaved edits on it: they're never applied to it
 * or dropped unasked. Save a copy…, Save anyway (the edits' version over it), Discard changes, or
 * Cancel (dismissing it too: they stay journaled). Stacked, as there are more than two.
 */
@Composable
internal fun FileChanged(name: String, onAnswer: (ReaderModel.FitAnswer) -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = { onAnswer(ReaderModel.FitAnswer.Cancel) },
        containerColor = t.bgBase,
        title = { Text(stringResource(R.string.file_changed, name), color = t.text, maxLines = 3, overflow = TextOverflow.MiddleEllipsis) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                Text(stringResource(R.string.file_changed_about), color = t.textMuted)
                Spacer(Modifier.height(16.dp))
                Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.End) {
                    TextButton(onClick = { onAnswer(ReaderModel.FitAnswer.Copy) }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.save_copy)) }
                    TextButton(onClick = { onAnswer(ReaderModel.FitAnswer.Replace) }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.save_anyway)) }
                    TextButton(onClick = { onAnswer(ReaderModel.FitAnswer.Discard) }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.discard_changes), color = t.danger) }
                    TextButton(onClick = { onAnswer(ReaderModel.FitAnswer.Cancel) }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) }
                }
            }
        },
        confirmButton = {},
    )
}

/**
 * Leaving with edits that couldn't be saved where the file is (iOS's alert): a copy somewhere
 * else, again (not when the file can't be written there), leave anyway (they stay kept, back
 * next time), or stay. Stacked, as there are more than two.
 */
@Composable
internal fun LeaveFailed(name: String, readOnly: Boolean, onSaveCopy: () -> Unit, onTryAgain: () -> Unit, onLeave: () -> Unit, onStay: () -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = onStay,
        containerColor = t.bgBase,
        title = { Text(stringResource(R.string.save_failed, name), color = t.text, maxLines = 3, overflow = TextOverflow.MiddleEllipsis) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                Text(stringResource(if (readOnly) R.string.save_read_only else R.string.save_failed_about), color = t.textMuted)
                Spacer(Modifier.height(16.dp))
                Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.End) {
                    TextButton(onClick = onSaveCopy, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.save_copy)) }
                    if (!readOnly) TextButton(onClick = onTryAgain, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.try_again)) }
                    TextButton(onClick = onLeave, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.leave_anyway)) }
                    TextButton(onClick = onStay, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) }
                }
            }
        },
        confirmButton = {},
    )
}

@Composable
internal fun EditedDot() {
    val t = LocalTokens.current
    val label = stringResource(R.string.edited)
    Box(Modifier.padding(start = 2.dp, end = 4.dp).size(7.dp).clip(CircleShape).background(t.text).semantics { contentDescription = label })
}