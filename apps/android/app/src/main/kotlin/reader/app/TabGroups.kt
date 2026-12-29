package reader.app

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import reader.app.ui.LocalTokens
import reader.app.ui.Menu
import reader.app.ui.MenuDivider
import reader.app.ui.MenuRow
import reader.engine.Tabs

/** The eight group colours in order: teal, blue, purple, pink, red, orange, yellow, green. */
internal val GROUP_COLORS_LIGHT = intArrayOf(
    0xFF0D9488.toInt(), 0xFF3B82F6.toInt(), 0xFF8B5CF6.toInt(), 0xFFEC4899.toInt(),
    0xFFEF4444.toInt(), 0xFFF97316.toInt(), 0xFFCA8A04.toInt(), 0xFF16A34A.toInt(),
)
internal val GROUP_COLORS_DARK = intArrayOf(
    0xFF2DD4BF.toInt(), 0xFF60A5FA.toInt(), 0xFFA78BFA.toInt(), 0xFFF472B6.toInt(),
    0xFFF87171.toInt(), 0xFFFB923C.toInt(), 0xFFFACC15.toInt(), 0xFF4ADE80.toInt(),
)
private val GROUP_COLOR_NAMES = intArrayOf(
    R.string.group_teal, R.string.group_blue, R.string.group_purple, R.string.group_pink,
    R.string.group_red, R.string.group_orange, R.string.group_yellow, R.string.group_green,
)

@Composable
internal fun groupColor(index: Int): Color {
    val dark = LocalTokens.current.bgBase.luminance() < 0.5f
    val palette = if (dark) GROUP_COLORS_DARK else GROUP_COLORS_LIGHT
    return Color(palette[index.coerceIn(0, 7)])
}

@Composable
internal fun groupTitle(group: Tabs.Group): String = group.name.ifBlank { stringResource(R.string.new_tab_group) }

internal fun nextGroupColor(view: Tabs.View): Int {
    val used = view.groups.map { it.color }.toSet()
    return (0 until 8).firstOrNull { it !in used } ?: (view.groups.size % 8)
}

@Composable
internal fun GroupDot(color: Int, size: Int = 10) {
    Box(Modifier.size(size.dp).clip(androidx.compose.foundation.shape.CircleShape).background(groupColor(color)))
}

/** A tab's menu: sound, closing, and its group's actions; the menu keeps its actions at 48 dp. */
@Composable
internal fun TabMenu(
    expanded: Boolean,
    onDismissRequest: () -> Unit,
    tabs: ReaderTabs,
    view: Tabs.View,
    row: Tabs.Row,
    index: Int,
    count: Int,
    onOpenInGroup: (Long) -> Unit,
) {
    val muted = row.audio == Tabs.Audio.MUTED
    val hasAudio = row.audio != null || tabs.model(row.id)?.hasMedia?.collectAsStateWithLifecycle()?.value == true
    val group = row.group?.let { id -> view.groups.firstOrNull { it.id == id } }
    val defaultName = stringResource(R.string.new_tab_group)
    var addToGroup by remember { mutableStateOf(false) }
    var renaming by remember { mutableStateOf(false) }
    var recoloring by remember { mutableStateOf(false) }
    val layout = view.layout
    Menu(expanded, onDismissRequest = onDismissRequest) {
        if (hasAudio) {
            MenuRow(if (muted) R.drawable.ic_r_volume_up else R.drawable.ic_r_volume_off, stringResource(if (muted) R.string.unmute_tab else R.string.mute_tab)) {
                onDismissRequest()
                tabs.mute(row.id, !muted)
            }
            MenuDivider()
        }
        MenuRow(R.drawable.ic_close, stringResource(R.string.close_tab)) {
            onDismissRequest()
            tabs.close(row.id)
        }
        if (count > 1) {
            MenuRow(R.drawable.ic_close, stringResource(R.string.close_other_tabs)) {
                onDismissRequest()
                tabs.closeOthers(row.id)
            }
        }
        MenuDivider()
        if (group == null) {
            MenuRow(R.drawable.ic_r_add, stringResource(R.string.add_new_tab_group)) {
                onDismissRequest()
                tabs.newGroup(row.id, defaultName, nextGroupColor(view))
            }
            if (view.groups.isNotEmpty()) {
                MenuRow(R.drawable.ic_r_account_tree, stringResource(R.string.add_to_group)) {
                    onDismissRequest()
                    addToGroup = true
                }
            }
        } else {
            MenuRow(R.drawable.ic_r_file_open, stringResource(R.string.open_in_group)) {
                onDismissRequest()
                onOpenInGroup(group.id)
            }
            if (view.groups.size > 1) {
                MenuRow(R.drawable.ic_r_account_tree, stringResource(R.string.add_to_group)) {
                    onDismissRequest()
                    addToGroup = true
                }
            }
            MenuRow(R.drawable.ic_r_close, stringResource(R.string.remove_from_group)) {
                onDismissRequest()
                tabs.setGroup(row.id, null)
            }
            MenuRow(if (group.collapsed) R.drawable.ic_chevron_down else R.drawable.ic_chevron_up, stringResource(if (group.collapsed) R.string.expand_tab_group else R.string.collapse_tab_group)) {
                onDismissRequest()
                tabs.editGroup(group.id, group.name, group.color, !group.collapsed)
            }
            MenuRow(R.drawable.ic_pen, stringResource(R.string.rename_tab_group)) {
                onDismissRequest()
                renaming = true
            }
            MenuRow(R.drawable.ic_opacity, stringResource(R.string.change_group_color)) {
                onDismissRequest()
                recoloring = true
            }
            MenuRow(R.drawable.ic_r_account_tree, stringResource(R.string.ungroup_tabs)) {
                onDismissRequest()
                tabs.ungroup(group.id)
            }
            MenuDivider()
            MenuRow(R.drawable.ic_close, stringResource(R.string.close_tab_group), danger = true) {
                onDismissRequest()
                tabs.closeGroup(group.id)
            }
        }
        MenuDivider()
        MenuRow(R.drawable.ic_sidebar, stringResource(if (layout.vertical) R.string.switch_horizontal_tabs else R.string.switch_vertical_tabs)) {
            onDismissRequest()
            tabs.layout(!layout.vertical, layout.width, layout.pinned)
        }
        MenuRow(if (layout.pinned) R.drawable.ic_chevron_up else R.drawable.ic_chevron_down, stringResource(if (layout.pinned) R.string.collapse_tab_rail else R.string.expand_tab_rail)) {
            onDismissRequest()
            tabs.layout(layout.vertical, layout.width, !layout.pinned)
        }
    }
    if (addToGroup) AddToGroupDialog(row, view.groups, tabs) { addToGroup = false }
    if (group != null && renaming) RenameGroupDialog(group, tabs) { renaming = false }
    if (group != null && recoloring) GroupColorDialog(group, tabs) { recoloring = false }
}

/** A group's menu: opening in it, renaming, its colour, collapsing, ungrouping, closing. */
@Composable
internal fun GroupMenu(
    group: Tabs.Group,
    tabs: ReaderTabs,
    expanded: Boolean,
    onDismissRequest: () -> Unit,
    onOpenInGroup: (Long) -> Unit,
) {
    var renaming by remember { mutableStateOf(false) }
    var recoloring by remember { mutableStateOf(false) }
    Menu(expanded, onDismissRequest = onDismissRequest) {
        MenuRow(R.drawable.ic_r_file_open, stringResource(R.string.open_in_group)) {
            onDismissRequest()
            onOpenInGroup(group.id)
        }
        MenuRow(R.drawable.ic_pen, stringResource(R.string.rename_tab_group)) {
            onDismissRequest()
            renaming = true
        }
        MenuRow(R.drawable.ic_opacity, stringResource(R.string.change_group_color)) {
            onDismissRequest()
            recoloring = true
        }
        MenuRow(if (group.collapsed) R.drawable.ic_chevron_down else R.drawable.ic_chevron_up, stringResource(if (group.collapsed) R.string.expand_tab_group else R.string.collapse_tab_group)) {
            onDismissRequest()
            tabs.editGroup(group.id, group.name, group.color, !group.collapsed)
        }
        MenuRow(R.drawable.ic_r_account_tree, stringResource(R.string.ungroup_tabs)) {
            onDismissRequest()
            tabs.ungroup(group.id)
        }
        MenuDivider()
        MenuRow(R.drawable.ic_close, stringResource(R.string.close_tab_group), danger = true) {
            onDismissRequest()
            tabs.closeGroup(group.id)
        }
    }
    if (renaming) RenameGroupDialog(group, tabs) { renaming = false }
    if (recoloring) GroupColorDialog(group, tabs) { recoloring = false }
}

@Composable
private fun RenameGroupDialog(group: Tabs.Group, tabs: ReaderTabs, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    var value by remember(group.id) { mutableStateOf(group.name) }
    val done = {
        val trimmed = value.trim()
        if (trimmed.isNotEmpty()) {
            tabs.editGroup(group.id, trimmed, group.color, group.collapsed)
            onDismiss()
        }
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        shape = MaterialTheme.shapes.large,
        title = { Text(stringResource(R.string.rename_tab_group), color = t.text, style = MaterialTheme.typography.titleMedium) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                OutlinedTextField(
                    value = value,
                    onValueChange = { value = it.take(80) },
                    modifier = Modifier.fillMaxWidth(),
                    singleLine = true,
                    label = { Text(stringResource(R.string.tab_group_name)) },
                    shape = MaterialTheme.shapes.small,
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(onDone = { done() }),
                )
            }
        },
        confirmButton = { TextButton(onClick = done, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.save)) } },
        dismissButton = { TextButton(onClick = onDismiss, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) } },
    )
}

@Composable
private fun GroupColorDialog(group: Tabs.Group, tabs: ReaderTabs, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        shape = MaterialTheme.shapes.large,
        title = { Text(stringResource(R.string.change_group_color), color = t.text, style = MaterialTheme.typography.titleMedium) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                for (i in 0 until 8) {
                    val checked = group.color.coerceIn(0, 7) == i
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = 48.dp)
                            .selectable(checked, role = Role.RadioButton) {
                                tabs.editGroup(group.id, group.name, i, group.collapsed)
                                onDismiss()
                            }
                            .padding(horizontal = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        GroupDot(i, 18)
                        Spacer(Modifier.width(12.dp))
                        Text(stringResource(GROUP_COLOR_NAMES[i]), Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge, color = t.text)
                        if (checked) Icon(painterResource(R.drawable.ic_m_check), null, Modifier.size(20.dp), tint = t.text)
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) } },
    )
}

@Composable
private fun AddToGroupDialog(row: Tabs.Row, groups: List<Tabs.Group>, tabs: ReaderTabs, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    val defaultName = stringResource(R.string.new_tab_group)
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        shape = MaterialTheme.shapes.large,
        title = { Text(stringResource(R.string.add_to_group), color = t.text, style = MaterialTheme.typography.titleMedium) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                for (g in groups) {
                    val checked = row.group == g.id
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = 48.dp)
                            .selectable(checked, role = Role.RadioButton) {
                                tabs.setGroup(row.id, g.id)
                                onDismiss()
                            }
                            .padding(horizontal = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        GroupDot(g.color, 18)
                        Spacer(Modifier.width(12.dp))
                        Text(groupTitle(g), Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge, color = t.text)
                        if (checked) Icon(painterResource(R.drawable.ic_m_check), null, Modifier.size(20.dp), tint = t.text)
                    }
                }
                if (groups.isNotEmpty()) Spacer(Modifier.height(4.dp))
                Row(
                    Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable {
                        val used = groups.map { it.color }.toSet()
                        val color = (0 until 8).firstOrNull { it !in used } ?: (groups.size % 8)
                        tabs.newGroup(row.id, defaultName, color)
                        onDismiss()
                    }.padding(horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(painterResource(R.drawable.ic_r_add), null, Modifier.size(22.dp), tint = t.icon)
                    Spacer(Modifier.width(12.dp))
                    Text(stringResource(R.string.add_new_tab_group), style = MaterialTheme.typography.bodyLarge, color = t.text)
                }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) } },
    )
}
