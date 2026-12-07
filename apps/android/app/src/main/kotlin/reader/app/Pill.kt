package reader.app

import android.os.SystemClock
import android.provider.Settings
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameMillis
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import reader.app.ui.LocalTokens

/** Every pill's shape, and every shape in one: a capsule (DESIGN.md, Bars and pills). */
internal val CAPSULE = RoundedCornerShape(percent = 50)

/** How far a pill's items sit in from its edge, all round. */
internal val PILL_INSET = 4.dp

/** A tool pill's items (an icon over its word): its height less twice the inset, iOS's 52. */
internal val PILL_TOOL = 52.dp

/** A notice pill's and an action bar's items (a word, a button): a 48 dp target. */
internal val PILL_ITEM = 48.dp

/**
 * A floating bar or pill over the pages: one capsule, its items [PILL_INSET] in from its edge all round and [item] tall,
 * every shape in it a capsule too, so concentric with it (its radius the pill's less the inset). [overlay] draws over its
 * content, clipped to it (a notice's time draining along its foot).
 */
@Composable
internal fun Pill(modifier: Modifier = Modifier, item: Dp = PILL_ITEM, overlay: @Composable BoxScope.() -> Unit = {}, content: @Composable RowScope.() -> Unit) {
    val t = LocalTokens.current
    Surface(modifier, shape = CAPSULE, color = t.bgBase, border = BorderStroke(1.dp, t.border)) {
        Box {
            Row(Modifier.padding(PILL_INSET).height(item), verticalAlignment = Alignment.CenterVertically, content = content)
            overlay()
        }
    }
}

/**
 * A tool in a pill: an equal share of its width, its icon (or [content]) over its word ([named]; else the icon alone, for
 * every tool at once), and while [on] its cell's own capsule lit, the item's full height. A tool that stays on is a switch,
 * one of a choice a radio button, the rest buttons. Its word at [size], the pill's one size for every word.
 */
@Composable
internal fun RowScope.PillTool(icon: Int, label: String, on: Boolean, role: Role, named: Boolean, size: TextUnit = 12.sp, content: (@Composable () -> Unit)? = null, onClick: () -> Unit) {
    val t = LocalTokens.current
    val act = when (role) {
        Role.Switch -> Modifier.toggleable(on, role = role) { onClick() }
        Role.RadioButton -> Modifier.selectable(on, role = role, onClick = onClick)
        else -> Modifier.clickable(role = role, onClick = onClick)
    }
    Column(
        Modifier.weight(1f).fillMaxHeight().clip(CAPSULE).background(if (on) t.layer03 else Color.Transparent).then(act).semantics { contentDescription = label },
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        // Every glyph in a 24 dp box, so the words share one line.
        Box(Modifier.height(24.dp), contentAlignment = Alignment.Center) {
            if (content != null) content() else Icon(painterResource(icon), null, Modifier.height(24.dp), tint = if (on) t.text else t.icon)
        }
        if (named) {
            Spacer(Modifier.height(2.dp))
            Text(label, Modifier.clearAndSetSemantics {}, color = t.text, fontSize = size, fontWeight = if (on) FontWeight.SemiBold else FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
    }
}

/** A pill's trailing primary action (Done): an item like the rest, the full item height, a capsule in the primary style. */
@Composable
internal fun PillAction(text: String, onClick: () -> Unit, modifier: Modifier = Modifier) {
    val t = LocalTokens.current
    Box(modifier.fillMaxHeight().clip(CAPSULE).background(t.contrast).clickable(role = Role.Button, onClick = onClick).padding(horizontal = 20.dp), contentAlignment = Alignment.Center) {
        Text(text, color = t.onContrast, fontSize = 15.sp, fontWeight = FontWeight.Medium, maxLines = 1)
    }
}

/** A pill's secondary action (Replace): the app's neutral button (its fill and ring) as an item, a concentric capsule. */
@Composable
internal fun PillNeutral(text: String, onClick: () -> Unit, modifier: Modifier = Modifier) {
    val t = LocalTokens.current
    Box(
        modifier.fillMaxHeight().clip(CAPSULE).background(t.buttonNeutral).border(0.5.dp, t.buttonNeutralRing, CAPSULE).clickable(role = Role.Button, onClick = onClick).padding(horizontal = 16.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, color = t.text, fontSize = 15.sp, fontWeight = FontWeight.Medium, maxLines = 1)
    }
}

/**
 * What a notice says, aligned with the pill's rounded end: as much of the pill as it needs, its size stepping down to 11
 * where the window is narrow (as iOS's words shrink to fit), so the pill's action stays whole.
 */
@Composable
internal fun RowScope.PillText(text: String, modifier: Modifier = Modifier, style: TextStyle = MaterialTheme.typography.labelLarge) {
    Text(
        text, modifier.weight(1f, fill = false).padding(horizontal = 12.dp), style = style, color = LocalTokens.current.text, maxLines = 1,
        overflow = TextOverflow.Ellipsis, autoSize = TextAutoSize.StepBased(minFontSize = 11.sp, maxFontSize = style.fontSize),
    )
}

/**
 * A pill that leaves on its own (DESIGN.md: its time left as a thin line along its foot, draining linearly): its [millis]
 * counted down, held while it's touched or a screen reader's finger is on it ([holding]), [onGone] once they're up. With
 * animations off, no line ([drain]), the same time.
 */
@Stable
internal class Countdown(val millis: Int, val still: Boolean) {
    var left by mutableLongStateOf(millis.toLong())
    var held by mutableStateOf(false)
}

@Composable
internal fun rememberCountdown(millis: Int, onGone: () -> Unit): Countdown {
    val context = LocalContext.current
    val c = remember { Countdown(millis, Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f) }
    val gone by rememberUpdatedState(onGone)
    LaunchedEffect(c) {
        var last = SystemClock.uptimeMillis()
        while (c.left > 0) {
            // Each frame while the line shows; with animations off, a few times a second.
            if (c.still) delay(100) else withFrameMillis { }
            val now = SystemClock.uptimeMillis()
            if (!c.held) c.left -= now - last
            last = now
        }
        gone()
    }
    return c
}

/**
 * [c] held while a finger, a screen reader's or a pointer is on what this modifies. [keep]: the touches are its own too, not
 * the pages' under it (a pill with no buttons over the pages, which would take a held finger for a long press).
 */
internal fun Modifier.holding(c: Countdown, keep: Boolean = false) = pointerInput(c) {
    awaitPointerEventScope {
        while (true) {
            val e = awaitPointerEvent(PointerEventPass.Initial)
            if (keep) e.changes.forEach { it.consume() }
            c.held = when (e.type) {
                PointerEventType.Press, PointerEventType.Enter -> true
                PointerEventType.Release, PointerEventType.Exit -> e.changes.any { it.pressed }
                else -> c.held
            }
        }
    }
}

/**
 * [c]'s time left over what this modifies: a 2 dp line in [color] along its foot, draining from its end (the start's side
 * keeps it, mirrored right to left). Drawn only, no layout each frame; clipped by whatever clips before it. [inset] lifts it
 * off the foot and in from the sides, its ends rounded (on a filled pill, where a line at the edge would read as a bite).
 */
internal fun Modifier.drain(c: Countdown, color: Color, inset: Dp = 0.dp) = drawWithContent {
    drawContent()
    if (!c.still) {
        val i = inset.toPx()
        val w = (size.width - 2 * i) * (c.left.coerceAtLeast(0).toFloat() / c.millis)
        val h = 2.dp.toPx()
        val at = Offset(if (layoutDirection == LayoutDirection.Rtl) size.width - i - w else i, size.height - h - i / 3)
        if (i == 0f) drawRect(color, topLeft = at, size = Size(w, h)) else drawRoundRect(color, topLeft = at, size = Size(w, h), cornerRadius = CornerRadius(h / 2))
    }
}

/**
 * A failed action (Couldn't save “Report.pdf”): what happened, in the danger colour's warning circle on the base surface
 * (never filled red), the [fix] that might help (Try again, Save a copy…, Details), and Close. It stays until it's closed,
 * its fix works or what it was about goes (DESIGN.md: an error stays until it's fixed): no time line. Over the pages, above
 * the dock, 16 in from the sides; its words take two lines before they're cut.
 */
@Composable
internal fun ErrorPill(text: String, fix: String?, onFix: () -> Unit, onClose: () -> Unit, modifier: Modifier = Modifier) {
    val t = LocalTokens.current
    Pill(modifier.widthIn(max = 640.dp).fillMaxWidth().semantics { liveRegion = LiveRegionMode.Assertive }) {
        Icon(painterResource(R.drawable.ic_r_error), null, Modifier.padding(start = 10.dp).size(20.dp), tint = t.danger)
        Text(text, Modifier.weight(1f).padding(horizontal = 10.dp), style = MaterialTheme.typography.bodyMedium, color = t.text, maxLines = 2, overflow = TextOverflow.Ellipsis)
        if (fix != null) PillButton(fix, onFix)
        Box(Modifier.size(PILL_ITEM).clip(CAPSULE).clickable(role = Role.Button, onClick = onClose), contentAlignment = Alignment.Center) {
            Icon(painterResource(R.drawable.ic_r_close), stringResource(R.string.close), Modifier.size(20.dp), tint = t.icon)
        }
    }
}

/** What's wrong with a field or an object, under it until it's fixed: a warning circle and the words, in the danger colour. */
@Composable
internal fun FieldError(text: String, modifier: Modifier = Modifier) {
    val t = LocalTokens.current
    Row(modifier) {
        // On the first line's middle.
        Icon(painterResource(R.drawable.ic_r_error), null, Modifier.padding(top = 2.dp, end = 6.dp).size(16.dp), tint = t.danger)
        Text(text, style = MaterialTheme.typography.bodyMedium, color = t.danger)
    }
}

/** A pill's plain action (Undo): its word in a capsule the item's height, lit only while pressed. */
@Composable
internal fun PillButton(text: String, onClick: () -> Unit, modifier: Modifier = Modifier) {
    Box(modifier.fillMaxHeight().clip(CAPSULE).clickable(role = Role.Button, onClick = onClick).padding(horizontal = 16.dp), contentAlignment = Alignment.Center) {
        Text(text, style = MaterialTheme.typography.labelLarge.copy(fontWeight = FontWeight.SemiBold), color = LocalTokens.current.text, maxLines = 1)
    }
}
