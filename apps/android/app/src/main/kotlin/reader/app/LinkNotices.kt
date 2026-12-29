package reader.app

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import reader.app.ui.LocalTokens

/**
 * A document that asks to open full screen (/PageMode /FullScreen): a neutral notice under the top bar offering Present
 * (DESIGN.md: a notice about the document that isn't an error), until it's closed; closed, it isn't offered again for the
 * document. Nothing goes full screen on its own.
 */
@Composable
internal fun PresentBanner(onPresent: () -> Unit, onClose: () -> Unit) {
    val t = LocalTokens.current
    Row(Modifier.fillMaxWidth().background(t.layer01).padding(start = 8.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        TextButton(onClick = onPresent, shape = MaterialTheme.shapes.small) {
            Icon(painterResource(R.drawable.ic_r_fullscreen), null, Modifier.size(20.dp), tint = t.icon)
            Spacer(Modifier.width(8.dp))
            Text(stringResource(R.string.present), color = t.text)
        }
        Spacer(Modifier.weight(1f))
        IconButton(onClick = onClose) { Icon(painterResource(R.drawable.ic_r_close), stringResource(R.string.close), Modifier.size(20.dp), tint = t.icon) }
    }
}

/**
 * Before a link to another file opens it: the app may read only files it's handed, so the file is asked for by name (the
 * link's [name]) in the system's picker. Choose file… opens the picker; Cancel leaves the reader as it was.
 */
@Composable
internal fun RemoteFileDialog(name: String, onPick: () -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        title = { Text(stringResource(R.string.gotor_sandboxed_title, name), color = t.text, maxLines = 3, overflow = TextOverflow.MiddleEllipsis) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                Text(stringResource(R.string.gotor_sandboxed_body), color = t.textMuted)
            }
        },
        confirmButton = { TextButton(onClick = onPick, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.gotor_sandboxed_pick)) } },
        dismissButton = { TextButton(onClick = onDismiss, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) } },
    )
}