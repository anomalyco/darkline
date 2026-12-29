package reader.app

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import reader.app.ui.LocalTokens

// The controls of the clip playing. A video's are docked (a bar above the page pill, never on the
// picture, which moves with the page: a control following it would be a frame late); a sound's are
// a floating pill, so reading goes on while it plays. Neither is in the pages' bottom inset (that
// would lay every page out again and move the reading position).

/** A time as m:ss (h:mm:ss past an hour), tabular where it's shown. */
internal fun clock(ms: Int): String {
    val s = (ms / 1000).coerceAtLeast(0)
    return if (s >= 3600) "%d:%02d:%02d".format(s / 3600, s / 60 % 60, s % 60) else "%d:%02d".format(s / 60, s % 60)
}

/** While the clip plays, its time read a few times a second (labels only; nothing decodes for it). */
@Composable
private fun Ticking(p: Playback) {
    LaunchedEffect(p.playing) {
        while (p.playing) {
            p.refresh()
            delay(TICK_MS)
        }
    }
}

/** One of a media pill's buttons: an icon in a 48 dp concentric capsule, named for TalkBack. */
@Composable
private fun MediaButton(icon: Int, label: String, onClick: () -> Unit) {
    Box(Modifier.size(PILL_ITEM).clip(CAPSULE).clickable(role = Role.Button, onClick = onClick).semantics { contentDescription = label }, contentAlignment = Alignment.Center) {
        Icon(painterResource(icon), null, Modifier.size(24.dp), tint = LocalTokens.current.icon)
    }
}

/** "0:12 / 1:45": tabular figures, left to right in every language. */
@Composable
private fun MediaTime(position: Int, duration: Int, modifier: Modifier = Modifier) {
    Text(
        clock(position) + " / " + clock(duration), modifier.padding(horizontal = 8.dp).clearAndSetSemantics {},
        style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum", textDirection = TextDirection.Ltr),
        color = LocalTokens.current.text, maxLines = 1,
    )
}

/**
 * A video's transport bar: play or pause, its time, the scrub bar (the sync frame before the
 * finger while it drags, the exact frame on release), mute, full screen and Close. One capsule,
 * its items 48 dp.
 */
@Composable
internal fun TransportBar(p: Playback, onFullscreen: () -> Unit, onClose: () -> Unit, modifier: Modifier = Modifier) {
    val t = LocalTokens.current
    Ticking(p)
    var drag by remember { mutableStateOf<Float?>(null) }
    val shown = drag?.toInt() ?: p.position
    val spoken = clock(shown) + " / " + clock(p.duration)
    Pill(modifier.widthIn(max = 640.dp).fillMaxWidth()) {
        MediaButton(if (p.playing) R.drawable.ic_r_pause else if (p.ended) R.drawable.ic_r_restart else R.drawable.ic_r_play, stringResource(if (p.playing) R.string.media_pause else if (p.ended) R.string.media_play_again else R.string.media_play), p::toggle)
        MediaTime(shown, p.duration)
        Slider(
            value = shown.toFloat().coerceIn(0f, p.duration.coerceAtLeast(1).toFloat()),
            onValueChange = {
                drag = it
                p.seek(it.toInt(), dragging = true)
            },
            onValueChangeFinished = {
                drag?.let { p.seek(it.toInt(), dragging = false) }
                drag = null
            },
            valueRange = 0f..p.duration.coerceAtLeast(1).toFloat(),
            // How far it's played, in the theme's accent (DESIGN.md: progress), Black and white's ink.
            colors = SliderDefaults.colors(thumbColor = t.active, activeTrackColor = t.active, inactiveTrackColor = t.layer03),
            modifier = Modifier.weight(1f).semantics { stateDescription = spoken },
        )
        MediaButton(if (p.muted) R.drawable.ic_r_volume_off else R.drawable.ic_r_volume_up, stringResource(if (p.muted) R.string.media_unmute else R.string.media_mute), p::toggleMute)
        MediaButton(
            if (p.fullscreen) R.drawable.ic_r_fullscreen_exit else R.drawable.ic_r_fullscreen,
            stringResource(if (p.fullscreen) R.string.media_exit_fullscreen else R.string.media_fullscreen), onFullscreen,
        )
        MediaButton(R.drawable.ic_r_close, stringResource(R.string.media_close), onClose)
    }
}

/**
 * A sound's pill, over the pages so reading goes on: play or pause, its title, its time, Close,
 * and how far it's played as a thin line along its foot.
 */
@Composable
internal fun AudioPill(p: Playback, onClose: () -> Unit, modifier: Modifier = Modifier) {
    val t = LocalTokens.current
    Ticking(p)
    val c = p.clip ?: return
    val title = c.media.title.ifEmpty { stringResource(R.string.media_audio) }
    val played = if (p.duration > 0) (p.position.toFloat() / p.duration).coerceIn(0f, 1f) else 0f
    val line = t.active
    Pill(modifier.widthIn(max = 480.dp).fillMaxWidth(), overlay = {
        Box(
            Modifier.matchParentSize().drawBehind {
                val h = 2.dp.toPx()
                val w = size.width * played
                drawRect(line, topLeft = Offset(if (layoutDirection == LayoutDirection.Rtl) size.width - w else 0f, size.height - h), size = Size(w, h))
            },
        )
    }) {
        MediaButton(if (p.playing) R.drawable.ic_r_pause else if (p.ended) R.drawable.ic_r_restart else R.drawable.ic_r_play, stringResource(if (p.playing) R.string.media_pause else if (p.ended) R.string.media_play_again else R.string.media_play), p::toggle)
        Text(title, Modifier.weight(1f).padding(horizontal = 4.dp), style = MaterialTheme.typography.labelLarge, color = t.text, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
        MediaTime(p.position, p.duration)
        MediaButton(if (p.muted) R.drawable.ic_r_volume_off else R.drawable.ic_r_volume_up, stringResource(if (p.muted) R.string.media_unmute else R.string.media_mute), p::toggleMute)
        MediaButton(R.drawable.ic_r_close, stringResource(R.string.media_close), onClose)
    }
}

/** Before a clip the document links to on the web opens: the question, its host, Open in browser. Nothing is fetched here. */
@Composable
internal fun RemoteMediaDialog(r: Playback.Remote, onOpen: () -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        title = { Text(stringResource(R.string.media_external_title), color = t.text) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                Text(stringResource(R.string.media_external_body, r.host), color = t.textMuted)
            }
        },
        confirmButton = { TextButton(onClick = onOpen, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.media_external_open)) } },
        dismissButton = { TextButton(onClick = onDismiss, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) } },
    )
}

/** How often the controls' time is read while a clip plays. */
private const val TICK_MS = 250L