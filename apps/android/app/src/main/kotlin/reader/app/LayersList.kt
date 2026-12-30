package reader.app

import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.collapse
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.expand
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.toggleableState
import androidx.compose.ui.state.ToggleableState
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import reader.app.ui.LocalTokens
import reader.engine.LayerRow
import reader.engine.LayerSnapshot
import reader.app.ui.scrollEdgeFade

/**
 * Contents' Layers tab (a document with layers only): its optional content groups as the tree its
 * /Order gives, as the desktop's panel (apps/desktop/src/layers.rs). A group's row or eye shows or
 * hides it at once (DESIGN.md: a switch applies at once), the pages drawn again in place; the state
 * shown is the document's, read again after every change ([ReaderModel.layerSnapshot]: this panel,
 * a link's or outline entry's SetOCGState, a script).
 *
 * The tree is presentation only (ISO 32000-2 8.11.4.3): a group's eye turns that group alone on or
 * off, never those under it; its arrow only folds them, at once (no row moves into place). A
 * radio-button group's eye sits in a ring (turning one on turns its siblings off; turning it off
 * leaves none on). A /Locked group shows a lock in the eye's place: the panel can't switch it,
 * though the document's own actions can, and its name still says whether it shows.
 */
@Composable
internal fun LayersList(model: ReaderModel, modifier: Modifier) {
    val snapshot by model.layerSnapshot.collectAsStateWithLifecycle()
    val generation by model.layerGeneration.collectAsStateWithLifecycle()
    val snap = snapshot
    if (snap == null) {
        Box(modifier.fillMaxWidth())
        return
    }
    Layers(model, snap, generation, modifier)
}

@Composable
private fun Layers(model: ReaderModel, snap: LayerSnapshot, generation: Long, modifier: Modifier) {
    val t = LocalTokens.current
    val rows = snap.rows
    // Worked out again only when the rows do (every change brings a new snapshot): past each row's
    // last descendant, each group's number among the groups (an unnamed one's name), whether any
    // row has children (every row then keeps room for an arrow).
    val tree = remember(rows, generation) { Tree(rows) }
    // Past FOLD_PAST rows (a CAD drawing's hundreds of layers) the top level starts folded, so the
    // list opens short enough to scan; otherwise everything is open. Kept per document.
    var folded by rememberSaveable(model.uri, rows.size, stateSaver = FOLDS) {
        mutableStateOf(if (rows.size > FOLD_PAST) rows.indices.filter { rows[it].depth == 0 && rows[it].hasChildren }.toSet() else emptySet())
    }
    val shown = remember(tree, folded) {
        val out = ArrayList<Int>(rows.size)
        var i = 0
        while (i < rows.size) {
            out += i
            i = if (i in folded) tree.end[i] else i + 1
        }
        out
    }
    val fold: (Int) -> Unit = { i -> folded = if (i in folded) folded - i else folded + i }
    Column(modifier.fillMaxWidth()) {
        // Always this tall, so the rows never move when Reset layers comes or goes; it shows only
        // while a layer isn't as the document has it (never greyed out).
        Row(Modifier.fillMaxWidth().height(48.dp).padding(horizontal = 8.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.End) {
            if (!snap.isDefault) {
                TextButton(onClick = model::resetLayers, shape = MaterialTheme.shapes.small) {
                    Icon(painterResource(R.drawable.ic_r_restart), null, Modifier.size(20.dp), tint = t.icon)
                    Spacer(Modifier.width(8.dp))
                    Text(stringResource(R.string.layers_reset), color = t.text)
                }
            }
        }
        val scroll = rememberLazyListState()
        LazyColumn(Modifier.fillMaxSize().scrollEdgeFade(scroll), state = scroll) {
            items(shown, key = { it }) { i ->
                LayerItem(rows[i], tree, i, open = i !in folded, onFold = { fold(i) }) { model.setLayerVisible(rows[i].id, !rows[i].visible) }
            }
        }
    }
}

/** One row: its arrow (rows with children), its name, and its eye, ring or lock at the end; all 48 dp. */
@Composable
private fun LayerItem(row: LayerRow, tree: Tree, i: Int, open: Boolean, onFold: () -> Unit, onToggle: () -> Unit) {
    val t = LocalTokens.current
    val name = row.name.trim().ifEmpty { if (row.label) "" else stringResource(R.string.layer_unnamed, tree.number[i].toString()) }
    val hint = stringResource(R.string.layer_radio_group)
    val locked = stringResource(R.string.layer_locked)
    val action = stringResource(if (row.visible) R.string.layer_hide else R.string.layer_show, name)
    // What the row does with a tap, and what a screen reader hears of it.
    val behaviour = when {
        row.label -> Modifier.then(if (row.hasChildren) Modifier.clickable(onClick = onFold) else Modifier).semantics(mergeDescendants = true) { heading() }
        row.locked -> Modifier.semantics(mergeDescendants = true) {
            contentDescription = "$name, $locked"
            toggleableState = ToggleableState(row.visible)
        }
        else -> Modifier.toggleable(row.visible, role = Role.Switch) { onToggle() }.semantics {
            contentDescription = if (row.inRadioGroup) "$action, $hint" else action
        }
    }
    // Folding, for a screen reader: the row's own expand and collapse (the arrow itself is for touch).
    val folding = if (!row.hasChildren) Modifier else Modifier.semantics {
        if (open) collapse { onFold(); true } else expand { onFold(); true }
    }
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp).then(behaviour).then(folding)
            .padding(start = (if (tree.nested) 0 else 16).dp + (row.depth.coerceAtMost(10) * 16).dp, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (tree.nested) {
            if (row.hasChildren) {
                Box(Modifier.size(48.dp).clip(CircleShape).clickable(onClick = onFold).clearAndSetSemantics {}, contentAlignment = Alignment.Center) {
                    Icon(painterResource(if (open) R.drawable.ic_chevron_down else R.drawable.ic_r_chevron_right), null, Modifier.size(20.dp), tint = t.icon)
                }
            } else {
                Spacer(Modifier.width(48.dp))
            }
        }
        if (row.label) {
            Text(name, Modifier.weight(1f).padding(end = 12.dp), color = t.textMuted, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
            return@Row
        }
        Text(name, Modifier.weight(1f), color = if (row.visible) t.text else t.textMuted, style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
        // The end slot, 48 dp in every row so names and eyes line up: the lock, else the eye (in a
        // ring for a radio button, the accent's while it's the one shown). Part of the row's own
        // target: a tap on it is a tap on the row.
        Box(Modifier.size(48.dp), contentAlignment = Alignment.Center) {
            when {
                row.locked -> Icon(painterResource(R.drawable.ic_lock), null, Modifier.size(20.dp), tint = t.textMuted)
                else -> {
                    val eye = if (row.visible) R.drawable.ic_r_visibility else R.drawable.ic_r_visibility_off
                    val tint = if (row.visible) t.icon else t.textMuted
                    if (row.inRadioGroup) {
                        Box(Modifier.size(34.dp).border(1.5.dp, if (row.visible) t.accent else t.borderStrong, CircleShape), contentAlignment = Alignment.Center) {
                            Icon(painterResource(eye), null, Modifier.size(20.dp), tint = if (row.visible) t.accent else tint)
                        }
                    } else {
                        Icon(painterResource(eye), null, Modifier.size(24.dp), tint = tint)
                    }
                }
            }
        }
    }
}

/** The rows' shape: past each row's last descendant, each group's number among the groups (from 1), whether any row has children. */
private class Tree(rows: List<LayerRow>) {
    val end = IntArray(rows.size) { rows.size }
    val number = IntArray(rows.size)
    val nested = rows.any { it.hasChildren }

    init {
        // Rows come parents first, each followed by its descendants.
        val open = ArrayList<Int>()
        var groups = 0
        for ((i, r) in rows.withIndex()) {
            while (open.isNotEmpty() && rows[open.last()].depth >= r.depth) end[open.removeAt(open.size - 1)] = i
            open += i
            if (!r.label) number[i] = ++groups
        }
    }
}

/** Past this many rows the top level starts folded (the desktop's FOLD_PAST). */
private const val FOLD_PAST = 200

private val FOLDS = Saver<Set<Int>, IntArray>(save = { it.toIntArray() }, restore = { it.toSet() })