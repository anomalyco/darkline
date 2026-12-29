package reader.app

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import reader.app.ui.LocalTokens
import reader.engine.TextBlock
import reader.engine.TextRun
import reader.pages.PageView

/**
 * A paragraph typed in place (Edit text): its [block], the page's [blocks] as told, what its text
 * as typed does ([state], from the page view), and once Done found it too long for the room below
 * it, that it [asked] and what fits it ([fit]: the share of its size and that size; null: even a
 * tenth smaller won't). A line typed in place is one too: its [run] (its block that one line), and
 * [why] its block isn't a paragraph's edit.
 */
internal class ParaEntry(val block: TextBlock, blocks: List<TextBlock>, val run: TextRun? = null, val why: String? = null) {
    var state by mutableStateOf<PageView.ParagraphState?>(null)
    var asked by mutableStateOf(false)
    var fit by mutableStateOf<Pair<Float, Float>?>(null)

    /** The block below it in its column, as told, to join with. */
    val next: TextBlock? = blocks.filter { it !== block && it.rect[1] >= block.rect[3] - 1 && it.rect[0] < block.rect[2] && it.rect[2] > block.rect[0] }.minByOrNull { it.rect[1] }
}

/**
 * Under the pages while a paragraph (or a line) is typed: a note on what its text as typed does
 * (quietly, a standard font standing in, or why a line is changed alone; in the danger colour, a
 * character no font has, or too long for the room below), and Done. Unchanged, it offers to change only the caret's line, and to split or join
 * a block told wrong; too long once Done is pressed, it asks: set smaller, let it overlap, undo.
 * The note keeps two lines, so the bar doesn't grow as it changes.
 */
@Composable
internal fun ParagraphBar(
    p: ParaEntry, onDone: () -> Unit, onFit: () -> Unit, onOverlap: () -> Unit, onUndo: () -> Unit,
    onOneLine: () -> Unit, onSplit: () -> Unit, onJoin: () -> Unit, modifier: Modifier,
) {
    val t = LocalTokens.current
    val s = p.state
    val note = when {
        s == null -> null
        s.refused -> stringResource(R.string.text_unsupported) to t.danger
        s.overflow -> (if (p.asked && p.fit == null) stringResource(R.string.text_wont_fit) + "\n" + stringResource(R.string.text_fit_none) else stringResource(R.string.text_wont_fit)) to t.danger
        s.substituted > 0 && s.substitute.isNotEmpty() -> pluralStringResource(R.plurals.text_substituted, s.substituted, s.substituted, p.block.font, s.substitute) to t.textMuted
        p.why != null -> stringResource(R.string.text_line_only, p.why) to t.textMuted
        p.run != null -> p.run.font to t.textMuted
        else -> null
    }
    Surface(modifier.fillMaxWidth(), color = t.bgBase) {
        Column {
            HorizontalDivider(color = t.border, thickness = 1.dp)
            Row(Modifier.padding(start = 16.dp, end = 4.dp, top = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                Row(Modifier.weight(1f)) {
                    // What's wrong with it, with its warning circle (a field's error); a quiet note without.
                    if (note?.second == t.danger) Icon(painterResource(R.drawable.ic_r_error), null, Modifier.padding(top = 2.dp, end = 6.dp).size(16.dp), tint = t.danger)
                    Text(note?.first ?: "", style = MaterialTheme.typography.bodyMedium, color = note?.second ?: t.textMuted, minLines = 2, maxLines = 2)
                }
                if (!p.asked) {
                    TextButton(onClick = onDone, modifier = Modifier.heightIn(min = 48.dp).testTag("text-done"), shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.done), color = t.text) }
                }
            }
            // A line has no more to offer.
            if (p.run == null) Row(Modifier.horizontalScroll(rememberScrollState()).padding(start = 12.dp, end = 12.dp, top = 2.dp, bottom = 8.dp), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                if (p.asked) {
                    p.fit?.let { f -> Chip(stringResource(R.string.text_fit, "%.1f".format(f.second)), "text-fit", primary = true, onFit) }
                    Chip(stringResource(R.string.text_overlap), "text-overlap", onClick = onOverlap)
                    Chip(stringResource(R.string.undo), "text-undo", onClick = onUndo)
                } else if (s?.unchanged != false) {
                    Chip(stringResource(R.string.text_one_line), "text-one-line", onClick = onOneLine)
                    if ((s?.line ?: 0) > 0) Chip(stringResource(R.string.text_split), "text-split", onClick = onSplit)
                    if (p.next != null) Chip(stringResource(R.string.text_join), "text-join", onClick = onJoin)
                }
            }
        }
    }
}

/**
 * Under the text box typed in while its text can't be set (a letter no font has, checked as it's typed, as a paragraph's
 * is): what's wrong, beside its warning circle in the danger colour, the box outlined so, until it's fixed or closed
 * (Close: nothing kept, the box as it was). The paragraph's bar's look; its two lines kept, so it doesn't move.
 */
@Composable
internal fun TextBoxError(onClose: () -> Unit) {
    val t = LocalTokens.current
    Surface(Modifier.fillMaxWidth(), color = t.bgBase) {
        Column {
            HorizontalDivider(color = t.border, thickness = 1.dp)
            Row(Modifier.padding(start = 16.dp, end = 4.dp, top = 4.dp, bottom = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                Row(Modifier.weight(1f)) {
                    Icon(painterResource(R.drawable.ic_r_error), null, Modifier.padding(top = 2.dp, end = 6.dp).size(16.dp), tint = t.danger)
                    Text(stringResource(R.string.text_unsupported), style = MaterialTheme.typography.bodyMedium, color = t.danger, minLines = 2, maxLines = 2)
                }
                TextButton(onClick = onClose, modifier = Modifier.heightIn(min = 48.dp).testTag("text-box-close"), shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.close), color = t.text) }
            }
        }
    }
}

@Composable
private fun Chip(label: String, tag: String, primary: Boolean = false, onClick: () -> Unit) {
    val t = LocalTokens.current
    Surface(onClick = onClick, modifier = Modifier.heightIn(min = 36.dp).testTag(tag), shape = RoundedCornerShape(50), color = if (primary) t.contrast else t.layer02, contentColor = if (primary) t.onContrast else t.text) {
        Text(label, Modifier.padding(horizontal = 14.dp, vertical = 8.dp), style = MaterialTheme.typography.labelLarge, maxLines = 1)
    }
}

/** After a paragraph got a line or more shorter: Close up the space (the text below pulled up), or dismissed. */
@Composable
internal fun CloseUpBar(onCloseUp: () -> Unit, onDismiss: () -> Unit, modifier: Modifier) {
    val t = LocalTokens.current
    Pill(modifier) {
        PillAction(stringResource(R.string.text_close_up), onCloseUp, Modifier.testTag("text-close-up"))
        Spacer(Modifier.weight(1f))
        IconButton(onClick = onDismiss, modifier = Modifier.size(48.dp)) { Icon(painterResource(R.drawable.ic_r_close), stringResource(R.string.close), Modifier.size(20.dp), tint = t.icon) }
    }
}

/** A save appended to a signed file whose text was changed: the text replaced is still in it. */
@Composable
internal fun KeptTextNotice(onDismiss: () -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        title = { Text(stringResource(R.string.text_saved_signed), color = t.text) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                Text(stringResource(R.string.text_saved_signed_about), color = t.textMuted)
            }
        },
        confirmButton = { TextButton(onClick = onDismiss, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.ok)) } },
    )
}
