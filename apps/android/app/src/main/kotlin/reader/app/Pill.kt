package reader.app

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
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

/** A pill's plain action (Undo): its word in a capsule the item's height, lit only while pressed. */
@Composable
internal fun PillButton(text: String, onClick: () -> Unit, modifier: Modifier = Modifier) {
    Box(modifier.fillMaxHeight().clip(CAPSULE).clickable(role = Role.Button, onClick = onClick).padding(horizontal = 16.dp), contentAlignment = Alignment.Center) {
        Text(text, style = MaterialTheme.typography.labelLarge.copy(fontWeight = FontWeight.SemiBold), color = LocalTokens.current.text, maxLines = 1)
    }
}
