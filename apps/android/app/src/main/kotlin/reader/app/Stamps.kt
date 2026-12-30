package reader.app

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.text.NumberFormat
import kotlin.math.roundToInt
import reader.app.ui.LocalTokens
import reader.app.ui.rememberOpenSheet
import reader.engine.Edit

// The Stamp sheet (the desktop's Stamp, as iOS has it): a watermark across the pages, or a stamp
// at an edge or a corner; its text ({page}, {pages} and {file} filled in), colour, size and opacity, on
// every page or the ones picked in the Pages sheet.

/** The font scale from which the sheet's top row stacks (Add stamp under the styles). */
private const val LARGE_TEXT = 1.5f

/** What the sheet keeps while the reader is: the text, the style and the place (size, colour and opacity go back to each style's own). */
internal class StampChoice {
    var text by mutableStateOf("CONFIDENTIAL")
    var watermark by mutableStateOf(true)
    var place by mutableIntStateOf(Edit.STAMP_TOP_RIGHT)
}

/** The places in the grid, row by row (Edit.STAMP_TOP_LEFT to STAMP_BOTTOM_RIGHT), as a screen reader names them. */
private val PLACES = listOf(
    R.string.at_top_left, R.string.at_top, R.string.at_top_right,
    R.string.at_left, R.string.at_centre, R.string.at_right,
    R.string.at_bottom_left, R.string.at_bottom, R.string.at_bottom_right,
)

/**
 * The sheet: [picked] the pages picked in the Pages sheet (null: none, so every page). [onStamp]
 * stamps (its pages, null for all) and hears the status: the sheet goes once it's done; with a
 * character the font lacks it stays, saying so.
 */
@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
internal fun StampSheet(choice: StampChoice, picked: List<Int>?, onStamp: (pages: List<Int>?, text: String, place: Int, colour: Int, size: Float, opacity: Float, done: (Int) -> Unit) -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    // Each style's own (the desktop's): a watermark 72 pt black at 25%, a stamp 36 pt red at 60%.
    fun colourOf(w: Boolean) = if (w) SWATCHES.lastIndex else RED
    fun sizeOf(w: Boolean) = if (w) 72f else 36f
    fun opacityOf(w: Boolean) = if (w) 0.25f else 0.6f
    var colour by remember { mutableIntStateOf(colourOf(choice.watermark)) }
    var size by remember { mutableFloatStateOf(sizeOf(choice.watermark)) }
    var opacity by remember { mutableFloatStateOf(opacityOf(choice.watermark)) }
    var selectedOnly by remember { mutableStateOf(picked != null) }
    // What's wrong with the text (said where its help is, so nothing moves), and a stamp under way.
    var problem by remember { mutableStateOf<Int?>(null) }
    var busy by remember { mutableStateOf(false) }
    val segments = SegmentedButtonDefaults.colors(activeContainerColor = t.layer03, activeContentColor = t.text, inactiveContainerColor = t.bgBase, inactiveContentColor = t.textMuted, activeBorderColor = t.border, inactiveBorderColor = t.border)
    val slider = SliderDefaults.colors(thumbColor = t.text, activeTrackColor = t.text, inactiveTrackColor = t.layer03)
    val percent = remember { NumberFormat.getPercentInstance() }
    val stamp = {
        if (choice.text.isBlank()) {
            problem = R.string.stamp_text_needed
        } else if (!busy) {
            busy = true
            onStamp(if (selectedOnly) picked else null, choice.text, if (choice.watermark) Edit.STAMP_WATERMARK else choice.place, colour, size, opacity) { status ->
                busy = false
                if (status == Edit.INVALID_ARGUMENT) problem = R.string.stamp_cant_set else onDismiss()
            }
        }
    }
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).windowInsetsPadding(WindowInsets.navigationBars).padding(start = 20.dp, end = 20.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
            // The style, and the one thing the sheet is for (up here, so the grid coming and going moves nothing above it).
            // At a large font size Add stamp goes under the styles, each with the width it needs.
            val styles: @Composable (Modifier) -> Unit = { m ->
                SingleChoiceSegmentedButtonRow(m) {
                    listOf(true to R.string.watermark, false to R.string.stamp).forEachIndexed { i, (w, label) ->
                        SegmentedButton(
                            selected = choice.watermark == w,
                            onClick = {
                                if (choice.watermark != w) {
                                    choice.watermark = w
                                    colour = colourOf(w)
                                    size = sizeOf(w)
                                    opacity = opacityOf(w)
                                }
                            },
                            shape = SegmentedButtonDefaults.itemShape(i, 2, MaterialTheme.shapes.small), icon = {}, colors = segments,
                        ) { Text(stringResource(label), maxLines = 1, autoSize = TextAutoSize.StepBased(minFontSize = 10.sp, maxFontSize = 14.sp)) }
                    }
                }
            }
            val add: @Composable (Modifier) -> Unit = { m ->
                Box(m.heightIn(min = 48.dp).clip(RoundedCornerShape(10.dp)).background(t.contrast).clickable(role = Role.Button, onClick = stamp).padding(horizontal = 16.dp), contentAlignment = Alignment.Center) {
                    Text(stringResource(R.string.add_stamp), color = t.onContrast, fontSize = 15.sp, fontWeight = FontWeight.Medium, maxLines = 1)
                }
            }
            if (LocalDensity.current.fontScale >= LARGE_TEXT) {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    styles(Modifier.fillMaxWidth())
                    add(Modifier.fillMaxWidth())
                }
            } else {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    styles(Modifier.weight(1f))
                    Spacer(Modifier.width(12.dp))
                    add(Modifier)
                }
            }
            OutlinedTextField(
                value = choice.text,
                onValueChange = {
                    choice.text = it
                    problem = null
                },
                modifier = Modifier.fillMaxWidth(), singleLine = true, isError = problem != null,
                label = { Text(stringResource(R.string.stamp_text)) },
                supportingText = {
                    val p = problem
                    Text(if (p != null) stringResource(p) else stringResource(R.string.stamp_text_help, "{page}", "{pages}", "{file}"), color = if (p != null) t.danger else t.textMuted, minLines = 2)
                },
            )
            // The colours, the one in use ringed.
            Column {
                Text(stringResource(R.string.colour), style = MaterialTheme.typography.labelLarge, color = t.text)
                Spacer(Modifier.height(8.dp))
                FlowRow(Modifier.selectableGroup(), horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    SWATCHES.forEachIndexed { i, s ->
                        val name = stringResource(s.name)
                        Box(Modifier.size(48.dp).selectable(i == colour, role = Role.RadioButton) { colour = i }.semantics { contentDescription = name }, contentAlignment = Alignment.Center) {
                            Chip(s.color, 26, i == colour)
                        }
                    }
                }
            }
            Column {
                Row {
                    Text(stringResource(R.string.stamp_size), Modifier.weight(1f), style = MaterialTheme.typography.labelLarge, color = t.text)
                    Text(size.roundToInt().toString(), style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum"), color = t.textMuted)
                }
                Slider(size, { size = it.roundToInt().toFloat() }, valueRange = 12f..144f, colors = slider)
            }
            Column {
                Row {
                    Text(stringResource(R.string.stamp_opacity), Modifier.weight(1f), style = MaterialTheme.typography.labelLarge, color = t.text)
                    Text(percent.format(opacity), style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum"), color = t.textMuted)
                }
                Slider(opacity, { opacity = (it * 20).roundToInt() / 20f }, valueRange = 0.1f..1f, colors = slider)
            }
            // Every page, or the ones picked (only when some are).
            if (picked != null) {
                SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                    SegmentedButton(selected = !selectedOnly, onClick = { selectedOnly = false }, shape = SegmentedButtonDefaults.itemShape(0, 2, MaterialTheme.shapes.small), icon = {}, colors = segments) {
                        Text(stringResource(R.string.stamp_all_pages), maxLines = 1)
                    }
                    SegmentedButton(selected = selectedOnly, onClick = { selectedOnly = true }, shape = SegmentedButtonDefaults.itemShape(1, 2, MaterialTheme.shapes.small), icon = {}, colors = segments) {
                        Text(pluralStringResource(R.plurals.stamp_selected_pages, picked.size, picked.size), maxLines = 1)
                    }
                }
            }
            // Where a stamp goes: a 3 x 3 grid like the page. A watermark is across its middle: the
            // grid's room is kept (unseen, untouchable), as the sheet grows upward and would move all above.
            val stampOnly = !choice.watermark
            run {
                val group = stringResource(R.string.stamp_position)
                Column(Modifier.alpha(if (stampOnly) 1f else 0f).then(if (stampOnly) Modifier else Modifier.clearAndSetSemantics {})) {
                    Text(group, style = MaterialTheme.typography.labelLarge, color = t.text)
                    Spacer(Modifier.height(8.dp))
                    Column(Modifier.width(152.dp).border(1.dp, t.borderStrong, RoundedCornerShape(6.dp)).padding(4.dp).selectableGroup().semantics { contentDescription = group }) {
                        for (row in 0 until 3) Row {
                            for (col in 0 until 3) {
                                val p = row * 3 + col
                                val name = stringResource(PLACES[p])
                                Box(Modifier.size(48.dp, 52.dp).selectable(p == choice.place, enabled = stampOnly, role = Role.RadioButton) { choice.place = p }.semantics { contentDescription = name }, contentAlignment = Alignment.Center) {
                                    Box(Modifier.size(12.dp).clip(CircleShape).background(if (p == choice.place) t.text else Color.Transparent).border(1.dp, if (p == choice.place) t.text else t.borderStrong, CircleShape))
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
