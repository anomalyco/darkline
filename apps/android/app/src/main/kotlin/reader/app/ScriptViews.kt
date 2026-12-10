package reader.app

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import reader.app.ui.LocalTokens
import reader.engine.SubmitConfirmation

// What a document's scripts show (Scripts.kt): the neutral notice under the top bar while they don't run, the pill where
// the status pills sit (paused, or a request refused), a script's alert or question, and the confirmations for a link or
// a reset it asked for.

/** A document with scripts whose scripts don't run (off in Settings, stopped, or ended): neutral, under the top bar as the repaired notice is, with Turn on (for this document) and Close. */
@Composable
internal fun ScriptsBanner(text: String, onTurnOn: () -> Unit, onClose: () -> Unit) {
    val t = LocalTokens.current
    Row(Modifier.fillMaxWidth().background(t.layer01).padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(text, Modifier.weight(1f).padding(vertical = 12.dp), style = MaterialTheme.typography.bodyMedium, color = t.text)
        TextButton(onClick = onTurnOn, modifier = Modifier.heightIn(min = 48.dp), shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.scripts_turn_on), color = t.text) }
        IconButton(onClick = onClose) { Icon(painterResource(R.drawable.ic_r_close), stringResource(R.string.close), Modifier.size(20.dp), tint = t.icon) }
    }
}

/** The pill's words: the document's scripts paused, or a request of theirs refused. */
@Composable
internal fun DocumentScripts.pillText(): String? = when {
    paused -> stringResource(R.string.scripts_paused)
    else -> when (val s = said) {
        DocumentScripts.Said.Link -> stringResource(R.string.script_link_refused)
        is DocumentScripts.Said.SubmitAuto -> stringResource(R.string.action_submit_auto_refused, s.host)
        is DocumentScripts.Said.SubmitHttp -> stringResource(R.string.action_submit_http_refused, s.host)
        is DocumentScripts.Said.SubmitPrivate -> stringResource(R.string.action_submit_private_refused, s.host)
        DocumentScripts.Said.SubmitScheme -> stringResource(R.string.action_submit_scheme_refused)
        is DocumentScripts.Said.SubmitSending -> stringResource(R.string.submit_sending, s.host)
        is DocumentScripts.Said.SubmitSent -> stringResource(R.string.submit_sent, s.host, s.status)
        is DocumentScripts.Said.SubmitFailed -> stringResource(R.string.submit_http_error, s.host, s.status)
        is DocumentScripts.Said.SubmitNetwork -> stringResource(R.string.submit_network_error, s.host)
        is DocumentScripts.Said.SubmitPrivateFailed -> stringResource(R.string.submit_private_error, s.host)
        DocumentScripts.Said.Launch -> stringResource(R.string.script_launch_refused)
        null -> null
    }
}

/** Where the status pills sit, neutral (not an error) and staying until it's closed: its words, Resume while the scripts are paused, and Close. */
@Composable
internal fun ScriptsPill(text: String, resume: Boolean, error: Boolean, onResume: () -> Unit, onClose: () -> Unit) {
    val t = LocalTokens.current
    // A capsule while its words take a line or two: its radius half its least height.
    Surface(Modifier.widthIn(max = 640.dp).fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite }, shape = RoundedCornerShape(28.dp), color = t.bgBase, border = BorderStroke(1.dp, t.border)) {
        Row(Modifier.padding(PILL_INSET).heightIn(min = PILL_ITEM), verticalAlignment = Alignment.CenterVertically) {
            Text(text, Modifier.weight(1f).padding(horizontal = 12.dp, vertical = 6.dp), style = MaterialTheme.typography.bodyMedium, color = if (error) t.danger else t.text, maxLines = 4)
            if (resume) PillButton(stringResource(R.string.scripts_resume), onResume, Modifier.heightIn(min = PILL_ITEM))
            Box(Modifier.size(PILL_ITEM).clip(CAPSULE).clickable(role = Role.Button, onClick = onClose), contentAlignment = Alignment.Center) {
                Icon(painterResource(R.drawable.ic_r_close), stringResource(R.string.close), Modifier.size(20.dp), tint = t.icon)
            }
        }
    }
}

/**
 * A script's alert or question (app.alert, app.response): a header naming the document, never a title the script chose,
 * with "From this document — not {app}" under it, muted; the script's own title, if it gave one, muted in the body;
 * the message; an answer field for a question (masked when the script asks for a password: the owner's call, with where
 * the answer goes under it); sentence-case verbs as the script's buttons ask; and Stop scripts at its foot. No × beside
 * Cancel. Answering replays the script's event with the answer; dismissing is its one button, or Cancel.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun ScriptDialog(scripts: DocumentScripts, p: DocumentScripts.Prompt) {
    val t = LocalTokens.current
    val q = p.question
    val ok: () -> Unit = { if (p.response) scripts.answerWith(scripts.answer) else scripts.answerWith(0) }
    val other: () -> Unit = { scripts.answerWith(1) }
    // The script's nType: one button that closes; Cancel, or Don't continue, before Continue.
    val (okLabel, otherLabel) = when {
        p.response -> R.string.script_continue to R.string.cancel
        q.buttons == 0 -> R.string.close to null
        q.buttons == 1 -> R.string.script_continue to R.string.cancel
        else -> R.string.script_continue to R.string.script_dont_continue
    }
    Dialog(onDismissRequest = if (otherLabel == null) ok else other) {
        Surface(shape = RoundedCornerShape(24.dp), color = t.bgBase) {
            // The whole dialog card sizes to its content and scrolls only when it exceeds the
            // available height (small phones, landscape, keyboard up, or large font scale).
            Column(
                Modifier
                    .verticalScroll(rememberScrollState())
                    .padding(start = 24.dp, end = 24.dp, top = 24.dp, bottom = 8.dp),
            ) {
                Text(p.header, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleLarge, color = t.text)
                Text(stringResource(R.string.script_from_document, stringResource(R.string.app_name)), Modifier.padding(top = 2.dp), style = MaterialTheme.typography.bodySmall, color = t.textMuted)
                p.subtitle?.let { Text(it, Modifier.padding(top = 16.dp).testTag("script-subtitle"), style = MaterialTheme.typography.bodySmall, color = t.textMuted) }
                Text(
                    p.message,
                    Modifier.padding(top = if (p.subtitle != null) 8.dp else 16.dp).testTag("script-message"),
                    style = MaterialTheme.typography.bodyMedium,
                    color = t.text,
                )
                if (p.response) {
                    val focus = remember { FocusRequester() }
                    LaunchedEffect(Unit) { focus.requestFocus() }
                    OutlinedTextField(
                        value = scripts.answer,
                        onValueChange = { scripts.answer = it },
                        modifier = Modifier.fillMaxWidth().padding(top = 12.dp).focusRequester(focus).testTag("script-answer"),
                        label = { Text(stringResource(R.string.script_answer)) },
                        singleLine = true,
                        visualTransformation = if (q.password) PasswordVisualTransformation() else VisualTransformation.None,
                        keyboardOptions = KeyboardOptions(keyboardType = if (q.password) KeyboardType.Password else KeyboardType.Text, imeAction = ImeAction.Done),
                        keyboardActions = KeyboardActions(onDone = { ok() }),
                    )
                    if (q.password) {
                        Text(stringResource(R.string.script_password_hint, stringResource(R.string.app_name)), Modifier.padding(top = 4.dp).testTag("script-password-hint"), style = MaterialTheme.typography.bodySmall, color = t.textMuted)
                    }
                }
                FlowRow(Modifier.fillMaxWidth().padding(top = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End)) {
                    if (otherLabel != null) TextButton(onClick = other, modifier = Modifier.heightIn(min = 48.dp)) { Text(stringResource(otherLabel), color = t.text) }
                    TextButton(onClick = ok, modifier = Modifier.heightIn(min = 48.dp)) { Text(stringResource(okLabel), color = t.text, style = MaterialTheme.typography.labelLarge) }
                }
                HorizontalDivider(Modifier.padding(top = 8.dp), color = t.border, thickness = 1.dp)
                // Its words on the dialog's text's edge (the button's own 12 in pulled back), its ripple as wide as before.
                TextButton(onClick = scripts::stop, modifier = Modifier.heightIn(min = 48.dp).offset(x = (-12).dp)) { Text(stringResource(R.string.scripts_stop), color = t.textMuted) }
                Spacer(Modifier.size(0.dp))
            }
        }
    }
}

/** A form submit confirmed before anything leaves the app: the whole destination, every field or the whole document, Cancel and Send form. */
@Composable
internal fun SubmitConfirmDialog(scripts: DocumentScripts, ask: DocumentScripts.Ask.Submit, onCancel: () -> Unit) {
    val t = LocalTokens.current
    val prepared: SubmitConfirmation = ask.prepared
    val format = when (prepared.format) {
        "pdf" -> stringResource(R.string.submit_whole_pdf)
        "fdf" -> stringResource(R.string.submit_format_fdf)
        "xfdf" -> stringResource(R.string.submit_format_xfdf)
        else -> stringResource(R.string.submit_format_html)
    }
    AlertDialog(
        onDismissRequest = onCancel,
        containerColor = t.bgBase,
        title = { Text(stringResource(R.string.submit_title, prepared.host), color = t.text) },
        text = {
            Column {
                Column(Modifier.heightIn(max = 120.dp).verticalScroll(rememberScrollState())) {
                    Text(stringResource(R.string.submit_about, prepared.displayUrl), color = t.text, modifier = Modifier.testTag("submit-about"))
                }
                if (prepared.wholeDocument) {
                    Text(stringResource(R.string.submit_whole_heading), modifier = Modifier.padding(top = 12.dp).testTag("submit-whole-heading"), color = t.textMuted, style = MaterialTheme.typography.labelMedium)
                    Text(stringResource(R.string.submit_whole_pdf), modifier = Modifier.padding(top = 2.dp).testTag("submit-whole-pdf"), color = t.text)
                } else {
                    Text(stringResource(R.string.submit_fields_heading, format), modifier = Modifier.padding(top = 12.dp).testTag("submit-fields-heading"), color = t.textMuted, style = MaterialTheme.typography.labelMedium)
                    if (prepared.fields.isEmpty()) {
                        Text(stringResource(R.string.submit_fields_empty), modifier = Modifier.padding(top = 2.dp).testTag("submit-fields-empty"), color = t.textMuted)
                    } else {
                        Column(Modifier.heightIn(max = 240.dp).verticalScroll(rememberScrollState())) {
                            prepared.fields.forEachIndexed { i, f ->
                                Text("${f.name}: ${f.value}", modifier = Modifier.testTag("submit-field-$i"), color = t.text)
                            }
                        }
                    }
                }
            }
        },
        confirmButton = {
            TextButton(onClick = { scripts.send(ask) }, modifier = Modifier.heightIn(min = 48.dp)) { Text(stringResource(R.string.submit_send), color = t.text) }
        },
        dismissButton = { TextButton(onClick = onCancel, modifier = Modifier.heightIn(min = 48.dp)) { Text(stringResource(R.string.cancel), color = t.text) } },
    )
}

/** A link or a reset a document's scripts asked for, confirmed first: the real question with the thing's name, Cancel, and the verb (no × beside Cancel). */
@Composable
internal fun ScriptConfirm(a: DocumentScripts.Ask, onConfirm: () -> Unit, onCancel: () -> Unit) {
    val t = LocalTokens.current
    val (title, about, verb) = when (a) {
        // The whole address, never a cut one: the query or fragment is where a script puts what it took from the form.
        is DocumentScripts.Ask.Link -> Triple(stringResource(R.string.script_link_title, a.host), stringResource(R.string.script_link_about, a.uri), stringResource(R.string.script_open_link))
        is DocumentScripts.Ask.Reset -> Triple(stringResource(R.string.script_reset_title), stringResource(R.string.script_reset_about), stringResource(R.string.script_reset))
        is DocumentScripts.Ask.Submit -> Triple(stringResource(R.string.submit_title, a.prepared.host), stringResource(R.string.submit_about, a.prepared.displayUrl), stringResource(R.string.submit_send))
    }
    AlertDialog(
        onDismissRequest = onCancel,
        containerColor = t.bgBase,
        title = { Text(title, color = t.text) },
        text = {
            // A long address wraps and scrolls, so every character stays inspectable.
            Column(Modifier.heightIn(max = 320.dp).verticalScroll(rememberScrollState())) {
                Text(about, color = t.textMuted)
                if (a is DocumentScripts.Ask.Link && a.leakedFields.isNotEmpty()) {
                    Text(
                        stringResource(R.string.script_link_leak_warning, a.leakedFields.joinToString(", "), a.host),
                        color = t.danger,
                        modifier = Modifier.padding(top = 12.dp),
                    )
                }
            }
        },
        confirmButton = {
            TextButton(onClick = onConfirm, modifier = Modifier.heightIn(min = 48.dp)) {
                Text(verb, color = if (a is DocumentScripts.Ask.Reset) t.danger else t.text)
            }
        },
        dismissButton = { TextButton(onClick = onCancel, modifier = Modifier.heightIn(min = 48.dp)) { Text(stringResource(R.string.cancel), color = t.text) } },
    )
}