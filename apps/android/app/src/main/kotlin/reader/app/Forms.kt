package reader.app

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.ui.draw.clip
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import kotlin.math.min
import reader.app.ui.LocalTokens
import reader.app.ui.rememberOpenSheet
import reader.engine.Field
import reader.app.ui.scrollEdgeFade

// Filling a form: a text field is typed in a bar over the keyboard (the field scrolled into view
// above it, ringed on the page), a choice field's options open in a sheet; both appear complete
// on the frame they're asked for. Check boxes and radio buttons change on the tap itself.

/** A text field's words, opened where they end. */
internal fun fieldText(f: Field) = TextFieldValue(f.value, TextRange(f.value.length))

/**
 * The bar over the keyboard while text field [field] is typed in: Previous field and Next field
 * when there's one that way, and Done. The words are typed on the page; only a field turned on the
 * page ([value] not null) is typed here instead: its words, at most its maxLen characters, hidden
 * for a password, several lines for a multiline field. While the field's scripts refuse what's
 * typed ([error]: said under the field on the page, under this one here), Cancel ([onCancel]) puts
 * it back as it was.
 */
@Composable
internal fun FieldBar(field: Field, value: TextFieldValue?, onValue: (TextFieldValue) -> Unit, hasPrev: Boolean, hasNext: Boolean, onPrev: () -> Unit, onNext: () -> Unit, onDone: () -> Unit, error: String? = null, onCancel: (() -> Unit)? = null, modifier: Modifier) {
    val t = LocalTokens.current
    Surface(modifier.fillMaxWidth(), color = t.bgBase) {
        Column {
            HorizontalDivider(color = t.border, thickness = 1.dp)
            Row(Modifier.padding(start = 12.dp, end = 4.dp, top = 4.dp, bottom = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                if (value != null) TurnedField(field, value, onValue, hasNext, onNext, onDone, error, Modifier.weight(1f)) else Spacer(Modifier.weight(1f))
                if (hasPrev) {
                    IconButton(onClick = onPrev, modifier = Modifier.size(48.dp)) { Icon(painterResource(R.drawable.ic_chevron_up), stringResource(R.string.previous_field), Modifier.size(20.dp), tint = t.icon) }
                }
                if (hasNext) {
                    IconButton(onClick = onNext, modifier = Modifier.size(48.dp)) { Icon(painterResource(R.drawable.ic_chevron_down), stringResource(R.string.next_field), Modifier.size(20.dp), tint = t.icon) }
                }
                if (onCancel != null) {
                    TextButton(onClick = onCancel, modifier = Modifier.heightIn(min = 48.dp), shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel), color = t.text) }
                }
                TextButton(onClick = onDone, modifier = Modifier.heightIn(min = 48.dp), shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.done), color = t.text) }
            }
        }
    }
}

/** A field turned on the page (its text sideways or upside down there) is typed in the bar. */
@Composable
private fun TurnedField(field: Field, value: TextFieldValue, onValue: (TextFieldValue) -> Unit, hasNext: Boolean, onNext: () -> Unit, onDone: () -> Unit, error: String?, modifier: Modifier) {
    val focus = remember { FocusRequester() }
    LaunchedEffect(field.widget) { focus.requestFocus() }
    OutlinedTextField(
        value = value,
        onValueChange = { v ->
            val max = field.maxLen
            onValue(if (max > 0 && v.text.length > max) TextFieldValue(v.text.take(max), TextRange(min(v.selection.end, max))) else v)
        },
        modifier = modifier.focusRequester(focus),
        label = { Text(field.title, maxLines = 1) },
        isError = error != null,
        supportingText = error?.let { { FieldError(it) } },
        singleLine = !field.multiline,
        minLines = if (field.multiline) 2 else 1,
        maxLines = if (field.multiline) 4 else 1,
        visualTransformation = if (field.password) PasswordVisualTransformation() else VisualTransformation.None,
        keyboardOptions = KeyboardOptions(
            keyboardType = if (field.password) KeyboardType.Password else KeyboardType.Text,
            imeAction = when {
                field.multiline -> ImeAction.Default
                hasNext -> ImeAction.Next
                else -> ImeAction.Done
            },
        ),
        keyboardActions = KeyboardActions(onNext = { onNext() }, onDone = { onDone() }),
    )
}

/** While a field of a certified document is filled: filling may invalidate the certification (at level 1, it does). */
@Composable
internal fun CertifiedPill(level: Int, modifier: Modifier) {
    val t = LocalTokens.current
    // Not a Surface: it takes no touches, so the field under it can still be tapped.
    val shape = RoundedCornerShape(16.dp)
    Text(
        stringResource(if (level == 1) R.string.form_certified_locked else R.string.form_certified),
        modifier.widthIn(max = 480.dp).clip(shape).background(t.bgBase).border(1.dp, t.border, shape).padding(horizontal = 14.dp, vertical = 8.dp),
        style = MaterialTheme.typography.bodySmall,
        color = t.textMuted,
        textAlign = TextAlign.Center,
    )
}

/**
 * A choice field's options: a tap chooses one (a combo or list box) and closes; several are
 * ticked then Done (a multiple-selection list); an editable combo box also takes words of its own.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ChoiceSheet(field: Field, onChoose: (IntArray) -> Unit, onText: (String) -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        Column(Modifier.fillMaxWidth().weight(1f, fill = false).padding(bottom = 16.dp)) {
            Text(field.title, Modifier.padding(horizontal = 16.dp), style = MaterialTheme.typography.titleMedium, color = t.text)
            Spacer(Modifier.size(8.dp))
            if (field.editable) {
                var own by remember { mutableStateOf(fieldText(field)) }
                OutlinedTextField(
                    value = own,
                    onValueChange = { own = it },
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp),
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(onDone = { onText(own.text) }),
                )
                Spacer(Modifier.size(8.dp))
            }
            val chosen = remember { mutableStateListOf<Int>().apply { field.options.forEachIndexed { i, o -> if (o.selected) add(i) } } }
            val scroll = rememberLazyListState()
            LazyColumn(Modifier.weight(1f, fill = false).heightIn(max = 440.dp).scrollEdgeFade(scroll), state = scroll) {
                itemsIndexed(field.options) { i, o ->
                    val on = i in chosen
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(role = if (field.multiSelect) Role.Checkbox else Role.RadioButton) {
                            if (!field.multiSelect) onChoose(intArrayOf(i)) else if (on) chosen.remove(i) else chosen.add(i)
                        }.padding(horizontal = 16.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (field.multiSelect) Checkbox(checked = on, onCheckedChange = null) else RadioButton(selected = on, onClick = null)
                        Text(o.text.ifEmpty { o.export }, Modifier.padding(start = 12.dp), style = MaterialTheme.typography.bodyLarge, color = t.text)
                    }
                }
            }
            if (field.multiSelect) {
                Row(Modifier.fillMaxWidth().padding(horizontal = 8.dp)) {
                    Spacer(Modifier.weight(1f))
                    TextButton(onClick = { onChoose(chosen.sorted().toIntArray()) }, modifier = Modifier.heightIn(min = 48.dp), shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.done), color = t.text) }
                }
            }
        }
    }
}
