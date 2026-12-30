package reader.app

import android.content.res.Resources
import android.graphics.RectF
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.ui.window.PopupProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.time.LocalDate
import java.time.OffsetDateTime
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import kotlin.math.abs
import kotlin.math.max
import reader.app.ui.LocalTokens
import reader.engine.Edit
import reader.engine.PageNote

/** What TalkBack calls a note's marker: its kind and first words (as the desktop's). */
internal fun noteName(n: PageNote, res: Resources): String {
    val words = firstWords(n.words, 60)
    val q = n.quote
    return when {
        !n.sticky && q != null -> res.getString(R.string.comment_marker, firstWords(q, 30), words)
        words.isEmpty() -> res.getString(R.string.note)
        else -> res.getString(R.string.note_marker, words)
    }
}

/** About [n] characters of [s], cut at a word. */
private fun firstWords(s: String, n: Int): String {
    val flat = s.trim().split(Regex("\\s+")).filter { it.isNotEmpty() }.joinToString(" ")
    if (flat.length <= n) return flat
    val cut = flat.take(n)
    return cut.substringBeforeLast(' ', cut) + "…"
}

/** The day an ISO 8601 date names, as the person's language writes it (empty: none). */
private fun day(iso: String?): String {
    if (iso.isNullOrEmpty()) return ""
    val d = runCatching { OffsetDateTime.parse(iso).toLocalDate() }.recoverCatching { LocalDate.parse(iso.take(10)) }.getOrNull() ?: return ""
    return d.format(DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM))
}

private fun byline(author: String?, modified: String?) = listOfNotNull(author, day(modified).ifEmpty { null }).joinToString(" · ")

/** The swatch nearest a note's colour (none: it has none). */
private fun swatchOf(c: FloatArray?): Int = if (c == null) -1 else SWATCHES.indices.minBy { i ->
    val s = SWATCHES[i].color
    abs(s.red - c[0]) + abs(s.green - c[1]) + abs(s.blue - c[2])
}

/**
 * Under the marker, its middle level with the marker's, kept on screen and above the [keyboard]
 * (pixels): over the marker when there's no room under it, else as low as there is room.
 */
private class Below(private val anchor: RectF, private val gap: Int, private val keyboard: Int) : PopupPositionProvider {
    override fun calculatePosition(anchorBounds: IntRect, windowSize: IntSize, layoutDirection: LayoutDirection, popupContentSize: IntSize): IntOffset {
        val x = (anchorBounds.left + anchor.centerX().toInt() - popupContentSize.width / 2).coerceIn(gap, max(gap, windowSize.width - popupContentSize.width - gap))
        val bottom = windowSize.height - keyboard - gap
        val below = anchorBounds.top + anchor.bottom.toInt() + gap
        val above = anchorBounds.top + anchor.top.toInt() - gap - popupContentSize.height
        val y = when {
            below + popupContentSize.height <= bottom -> below
            above >= gap -> above
            else -> max(gap, bottom - popupContentSize.height)
        }
        return IntOffset(x, y)
    }
}

/**
 * A note's bubble by its marker: who and when, the words a highlight covers, its words to edit in
 * place (the keyboard up), its replies, its colour, Delete and Done. Closing keeps the words.
 */
@Composable
internal fun NoteBubble(model: ReaderModel, note: PageNote, anchor: RectF) {
    val t = LocalTokens.current
    // The cursor after the words, to go on with them.
    var field by remember(note.page, note.index) { mutableStateOf(TextFieldValue(note.words, TextRange(note.words.length))) }
    val words = field.text
    var colour by remember(note.page, note.index) { mutableIntStateOf(swatchOf(note.color)) }
    val focus = remember { FocusRequester() }
    val density = LocalDensity.current
    val gap = with(density) { 8.dp.roundToPx() }
    // Placed again as the keyboard the words take comes up and goes.
    val keyboard = WindowInsets.ime.getBottom(density)
    val close = {
        if (words != note.words) model.setNoteWords(note, words)
        model.openNote(null)
    }
    Popup(popupPositionProvider = Below(anchor, gap, keyboard), onDismissRequest = close, properties = PopupProperties(focusable = true)) {
        Surface(shape = RoundedCornerShape(12.dp), color = t.bgBase, contentColor = t.text, border = BorderStroke(1.dp, t.border), shadowElevation = 8.dp, modifier = Modifier.width(300.dp)) {
            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(byline(note.author, note.modified), color = t.textMuted, fontSize = 13.sp, modifier = Modifier.weight(1f))
                    Button(onClick = close, colors = ButtonDefaults.buttonColors(containerColor = t.contrast, contentColor = t.onContrast), modifier = Modifier.testTag("note-done")) {
                        Text(stringResource(R.string.done))
                    }
                }
                // The rest scrolls when the keyboard leaves less room than it takes; Done stays in view.
                Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    note.quote?.let { Text(it, fontSize = 13.sp, fontWeight = FontWeight.Medium, maxLines = 2) }
                    OutlinedTextField(
                        field, { field = it },
                        placeholder = { Text(stringResource(R.string.note)) },
                        minLines = 2, maxLines = 8,
                        colors = OutlinedTextFieldDefaults.colors(focusedBorderColor = t.focus, unfocusedBorderColor = t.border, cursorColor = t.accent),
                        modifier = Modifier.fillMaxWidth().focusRequester(focus).testTag("note-words"),
                    )
                    for (r in note.replies) {
                        Column(Modifier.semantics(mergeDescendants = true) {}) {
                            val rb = byline(r.author, r.modified)
                            if (rb.isNotEmpty()) Text(rb, color = t.textMuted, fontSize = 12.sp)
                            Text(r.words, fontSize = 15.sp)
                        }
                    }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Row(Modifier.weight(1f).horizontalScroll(rememberScrollState()), verticalAlignment = Alignment.CenterVertically) {
                            SWATCHES.forEachIndexed { i, s ->
                                val name = stringResource(s.name)
                                Box(
                                    Modifier.size(48.dp).clickable(role = Role.RadioButton) {
                                        colour = i
                                        model.recolourNote(note, floatArrayOf(s.color.red, s.color.green, s.color.blue), words)
                                    }.semantics {
                                        contentDescription = name
                                        selected = i == colour
                                    },
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Box(Modifier.size(34.dp).clip(CircleShape).border(2.dp, if (i == colour) t.text else Color.Transparent, CircleShape).padding(5.dp).background(s.color, CircleShape))
                                }
                            }
                        }
                        IconButton(onClick = { model.deleteNote(note) }, modifier = Modifier.testTag("note-delete")) {
                            Icon(painterResource(R.drawable.ic_r_delete), stringResource(removalLabel(note.kind)), tint = t.danger)
                        }
                    }
                }
            }
        }
    }
    LaunchedEffect(note.page, note.index) { focus.requestFocus() }
}

/**
 * The Notes tab: the document's notes by page, as the desktop's list (each one's kind, colour and
 * day, the words a highlight covers, its words, how many replies), a search field over them. A tap
 * goes to the note and opens its bubble.
 */
@Composable
internal fun NotesList(model: ReaderModel, modifier: Modifier, onPick: (PageNote) -> Unit) {
    val t = LocalTokens.current
    val edits by model.edits.collectAsStateWithLifecycle()
    var notes by remember { mutableStateOf<List<PageNote>?>(null) }
    var query by rememberSaveable { mutableStateOf("") }
    LaunchedEffect(edits) { notes = model.allNotes() }
    Column(modifier.fillMaxWidth()) {
        val list = notes
        when {
            list == null -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator(color = t.textMuted) }
            list.isEmpty() -> Placeholder(stringResource(R.string.notes_empty))
            else -> {
                OutlinedTextField(
                    query, { query = it }, singleLine = true,
                    placeholder = { Text(stringResource(R.string.search_notes)) },
                    leadingIcon = { Icon(painterResource(R.drawable.ic_search), null, tint = t.textMuted) },
                    trailingIcon = if (query.isEmpty()) null else ({
                        IconButton(onClick = { query = "" }) { Icon(painterResource(R.drawable.ic_close), stringResource(R.string.clear), tint = t.textMuted) }
                    }),
                    colors = OutlinedTextFieldDefaults.colors(focusedBorderColor = t.focus, unfocusedBorderColor = t.border, cursorColor = t.accent),
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp),
                )
                val q = query.trim().lowercase()
                val shown = if (q.isEmpty()) list else list.filter { n -> (listOfNotNull(n.words, n.quote, n.author) + n.replies.map { it.words }).any { it.lowercase().contains(q) } }
                if (shown.isEmpty()) {
                    Placeholder(stringResource(R.string.notes_no_match, query))
                } else {
                    LazyColumn(Modifier.fillMaxSize()) {
                        shown.groupBy { it.page }.forEach { (page, rows) ->
                            item(key = "page-$page") {
                                Text(stringResource(R.string.page, page + 1), color = t.textMuted, fontSize = 13.sp, fontWeight = FontWeight.Medium, modifier = Modifier.padding(start = 16.dp, top = 12.dp, bottom = 4.dp).semantics { heading() })
                            }
                            items(rows, key = { "${it.page}-${it.index}" }) { n -> NoteRow(n) { onPick(n) } }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun Placeholder(s: String) {
    val t = LocalTokens.current
    Box(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) { Text(s, color = t.textMuted) }
}

@Composable
private fun NoteRow(n: PageNote, onClick: () -> Unit) {
    val t = LocalTokens.current
    val kind = stringResource(
        when (n.kind) {
            Edit.HIGHLIGHT -> R.string.highlight
            Edit.UNDERLINE -> R.string.underline
            Edit.STRIKE -> R.string.strike_through
            else -> R.string.note
        },
    )
    Column(Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).padding(horizontal = 16.dp, vertical = 8.dp).semantics(mergeDescendants = true) {}, verticalArrangement = Arrangement.spacedBy(3.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            n.color?.let { c -> Box(Modifier.size(8.dp).background(Color(c[0], c[1], c[2]), CircleShape)) }
            Text(kind, color = t.textMuted, fontSize = 13.sp)
            Spacer(Modifier.weight(1f))
            Text(byline(n.author, n.modified), color = t.textMuted, fontSize = 13.sp)
        }
        n.quote?.let { Text(it, color = t.textMuted, fontSize = 13.sp, fontWeight = FontWeight.Medium, maxLines = 2) }
        if (n.words.isNotEmpty()) Text(n.words, fontSize = 16.sp, maxLines = 3)
        if (n.replies.isNotEmpty()) Text(pluralStringResource(R.plurals.note_replies, n.replies.size, n.replies.size), color = t.textMuted, fontSize = 13.sp)
    }
}
