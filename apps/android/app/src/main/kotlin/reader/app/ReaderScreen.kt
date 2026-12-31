package reader.app

import android.content.Intent
import android.graphics.RectF
import android.net.Uri
import android.print.PrintManager
import android.view.HapticFeedbackConstants
import android.view.KeyEvent
import android.view.View
import android.view.Window
import android.widget.FrameLayout
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.detectDragGesturesAfterLongPress
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsIgnoringVisibility
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsIgnoringVisibility
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.windowInsetsTopHeight
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.rememberLazyGridState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.VerticalDivider
import androidx.compose.material3.adaptive.currentWindowAdaptiveInfo
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.compose.runtime.IntState
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.onLongClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.DialogWindowProvider
import androidx.compose.ui.zIndex
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.window.core.layout.WindowSizeClass
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import reader.app.ui.LocalTokens
import reader.app.ui.Menu
import reader.app.ui.MenuCaption
import reader.app.ui.MenuDivider
import reader.app.ui.MenuRow
import reader.app.ui.MonoAccentDark
import reader.app.ui.mainButtonColors
import reader.app.ui.rememberOpenSheet
import reader.app.ui.tabularDigits
import reader.engine.Annot
import reader.engine.Edit
import reader.engine.Field
import reader.engine.GoToRTarget
import reader.engine.Link
import reader.engine.NamedAction
import reader.engine.OutlineItem
import reader.engine.PageMedia
import reader.engine.PageNote
import reader.engine.PagePreset
import reader.engine.Snippet
import reader.engine.SubmitTarget
import reader.engine.Tabs
import reader.engine.TextBlock
import reader.ffi.Native
import reader.pages.MediaBackdrop
import reader.pages.MediaOverlay
import reader.pages.PageView
import reader.pages.Pages
import reader.pages.TileKey

/** The top bar's row, under the status bar. */
/**
 * The bars' height: 56 dp on a phone held upright, 48 dp where the pages need the room (a window
 * at expanded width, or a short one: a phone on its side, a split screen).
 */
private val LocalBar = staticCompositionLocalOf { 56.dp }

/** The bar's row of buttons alone (the whole bar, [LocalBar], has the title under it at large text sizes). */
private val LocalBarRow = staticCompositionLocalOf { 56.dp }

@Composable
private fun barRow(): Dp {
    val size = currentWindowAdaptiveInfo().windowSizeClass
    val roomy = size.isWidthAtLeastBreakpoint(WindowSizeClass.WIDTH_DP_EXPANDED_LOWER_BOUND) || !size.isHeightAtLeastBreakpoint(WindowSizeClass.HEIGHT_DP_MEDIUM_LOWER_BOUND)
    return if (roomy) 48.dp else 56.dp
}

/** At large text sizes (130% and up) the title and its page line go under the bar's buttons, a line
 *  of their own (as iOS puts them at accessibility sizes): beside them they were squeezed to "atte…df". */
@Composable
private fun titleUnder() = LocalDensity.current.fontScale >= 1.3f

@Composable
private fun barHeight(): Dp {
    val scale = LocalDensity.current.fontScale
    // The title's line (titleMedium, 24 sp) and the page's (16 sp), and a little room.
    return barRow() + if (titleUnder()) ((24 + 16) * scale + 8).dp else 0.dp
}

/**
 * [strip]: a tablet's tab strip, under the top bar (null: none, as on a phone, the bar's mute then the document's);
 * [onClose]: Back and the bar's arrow, where the tabs decide (a phone's close, asking about unsaved edits, otherwise).
 */
@Composable
fun ReaderScreen(model: ReaderModel, onBack: () -> Unit, onSharp: () -> Unit, onUri: (String) -> Unit, onOpen: (Uri) -> Unit, onOpenRemote: (Uri) -> Unit, onShare: () -> Unit, window: Window, keys: Keys, interceptBack: Boolean = false, strip: (@Composable () -> Unit)? = null, rail: (@Composable () -> Unit)? = null, tabLayout: Tabs.Layout? = null, onToggleVertical: (() -> Unit)? = null, onTogglePin: (() -> Unit)? = null, onClose: (() -> Unit)? = null) {
    val state by model.state.collectAsStateWithLifecycle()
    val t = LocalTokens.current
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri -> uri?.let(onOpen) }
    // Opened by another app, system Back goes to Home too. Declared before the reading's, which take Back first;
    // off otherwise, so Back to Home below keeps the system's predictive animation.
    BackHandler(enabled = interceptBack) { onBack() }
    CompositionLocalProvider(LocalBar provides barHeight() + if (strip != null) STRIP else 0.dp, LocalBarRow provides barRow()) {
        // The pages draw their own surround (each pixel once); the other states sit on it.
        // Behind the password prompt the theme's surface (the grey around pages is for pages).
        Row(Modifier.fillMaxSize()) {
            if (rail != null && state !is ReaderModel.State.Ready) rail()
            Box(Modifier.weight(1f).fillMaxHeight().then(if (state is ReaderModel.State.Ready) Modifier.fillMaxSize() else Modifier.fillMaxSize().background(if (state is ReaderModel.State.Password) t.bgBase else t.surround))) {
                when (val s = state) {
                    ReaderModel.State.Opening -> Opening()
                    is ReaderModel.State.Password -> PasswordPrompt(s, onCancel = onBack, onOpen = model::unlock)
                    is ReaderModel.State.Failed -> Failed(s, onBack, onOpenAnother = { pick.launch(FileNames.openDocumentMimeTypes()) }, onChooseAgain = {
                        model.forget()
                        pick.launch(FileNames.openDocumentMimeTypes())
                    }, onRetry = model::retry, onEnableFormat = model::enableFormatAndRetry)
                    // A new document (a share into the open reader) is a new reading: its own page view and state.
                    is ReaderModel.State.Ready -> key(s.pages) { Reading(model, s.name, s.pages, onBack, onSharp, onUri, onOpenRemote, onShare, window, keys, strip, onClose, rail, tabLayout, onToggleVertical, onTogglePin) }
                }
                // Opening, the password or a document that can't be shown: the other tabs are still there, where they show over pages.
                if (strip != null && state !is ReaderModel.State.Ready) {
                    Column(Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.statusBarsIgnoringVisibility)) {
                        Spacer(Modifier.height(LocalBarRow.current))
                        strip()
                    }
                }
            }
        }
    }
}

/** Nothing for the first 150 ms (most documents open sooner), then a linear indicator under the status bar. */
@Composable
private fun Opening() {
    var show by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) {
        delay(150)
        show = true
    }
    if (show) {
        Column(Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.statusBarsIgnoringVisibility)) {
            LinearProgressIndicator(Modifier.fillMaxWidth(), color = LocalTokens.current.active, trackColor = Color.Transparent)
        }
    }
}

@Composable
private fun Failed(s: ReaderModel.State.Failed, onBack: () -> Unit, onOpenAnother: () -> Unit, onChooseAgain: () -> Unit, onRetry: () -> Unit, onEnableFormat: (String) -> Unit) {
    val t = LocalTokens.current
    Column(Modifier.fillMaxSize().background(t.bgBase).windowInsetsPadding(WindowInsets.statusBarsIgnoringVisibility)) {
        Row(Modifier.height(LocalBarRow.current).padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            BarIcon(R.drawable.ic_arrow_left, stringResource(R.string.back), onBack)
        }
        Column(Modifier.fillMaxSize().padding(horizontal = 24.dp), verticalArrangement = Arrangement.Center) {
            Text(stringResource(R.string.cant_open, s.name), style = MaterialTheme.typography.titleLarge, color = t.text)
            Spacer(Modifier.height(8.dp))
            // What happened, in words, and the one thing to do about it first.
            val body = when (s.failure) {
                ReaderModel.Failure.Gone -> stringResource(R.string.cant_open_body, stringResource(R.string.gone).trimEnd('.'))
                ReaderModel.Failure.Damaged -> stringResource(R.string.error_invalid)
                ReaderModel.Failure.Truncated -> stringResource(R.string.truncated)
                ReaderModel.Failure.Unreadable -> stringResource(R.string.error_io)
                ReaderModel.Failure.Drm -> stringResource(R.string.open_drm_body)
                ReaderModel.Failure.FormatDisabled -> s.formatName?.let { stringResource(R.string.open_format_disabled, it) } ?: stringResource(R.string.open_format_disabled_generic)
                ReaderModel.Failure.DamagedDocument -> s.formatName?.let { stringResource(R.string.open_damaged_format, it) } ?: stringResource(R.string.open_damaged_document)
                ReaderModel.Failure.Other -> stringResource(R.string.error_other, s.detail.trimEnd('.'))
            }
            Text(body, style = MaterialTheme.typography.bodyLarge, color = t.textMuted)
            Spacer(Modifier.height(24.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                val code = s.formatCode
                when {
                    s.failure == ReaderModel.Failure.Gone -> Button(onClick = onChooseAgain, shape = MaterialTheme.shapes.small, colors = mainButtonColors()) { Text(stringResource(R.string.choose_again)) }
                    s.failure == ReaderModel.Failure.FormatDisabled && code != null -> {
                        Button(onClick = { onEnableFormat(code) }, modifier = Modifier.heightIn(min = 48.dp), shape = MaterialTheme.shapes.small, colors = mainButtonColors()) {
                            Text(stringResource(R.string.open_format_enable, s.formatName ?: code.uppercase()))
                        }
                        TextButton(onClick = onOpenAnother, modifier = Modifier.heightIn(min = 48.dp), shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.open_another)) }
                    }
                    s.failure == ReaderModel.Failure.Unreadable -> {
                        Button(onClick = onRetry, shape = MaterialTheme.shapes.small, colors = mainButtonColors()) { Text(stringResource(R.string.try_again)) }
                        TextButton(onClick = onOpenAnother, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.open_another)) }
                    }
                    else -> Button(onClick = onOpenAnother, shape = MaterialTheme.shapes.small, colors = mainButtonColors()) { Text(stringResource(R.string.open_another)) }
                }
            }
        }
    }
}

/** A read-only non-PDF document's notice (the desktop's), under the bar, until it's closed. */
@Composable
private fun ReadOnlyBanner(formatName: String, onConvert: (() -> Unit)?, onClose: () -> Unit) {
    val t = LocalTokens.current
    Row(Modifier.fillMaxWidth().background(t.layer01).padding(start = 16.dp, end = 4.dp).semantics { liveRegion = LiveRegionMode.Polite }, verticalAlignment = Alignment.CenterVertically) {
        Text(stringResource(R.string.format_read_only_notice, formatName), Modifier.weight(1f).padding(vertical = 12.dp), style = MaterialTheme.typography.bodyMedium, color = t.text)
        if (onConvert != null) TextButton(onClick = onConvert, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.convert_to_pdf), color = t.text) }
        IconButton(onClick = onClose) { Icon(painterResource(R.drawable.ic_r_close), stringResource(R.string.close), Modifier.size(20.dp), tint = t.icon) }
    }
}

/**
 * Aa for a reflowable book: its Text options in a short sheet on a phone (the pages clear above
 * it) or a popover from Aa in a wide window. Each change lays the book out again at the place
 * being read (the model's reflow).
 */
@Composable
private fun BookAaButton(style: BookStyle, wide: Boolean, onChange: (BookStyle) -> Unit, onReset: () -> Unit) {
    val t = LocalTokens.current
    val label = stringResource(R.string.text_options)
    var open by remember { mutableStateOf(false) }
    Box {
        Box(Modifier.size(48.dp).clip(RoundedCornerShape(24.dp)).clickable(role = Role.Button) { open = true }.semantics { contentDescription = label }, contentAlignment = Alignment.Center) {
            Text("Aa", color = t.icon, fontSize = with(LocalDensity.current) { 17.dp.toSp() }, fontWeight = FontWeight.Medium, fontFamily = FontFamily.Serif)
        }
        if (open && wide) {
            DropdownMenu(open, onDismissRequest = { open = false }, containerColor = t.bgBase, shape = RoundedCornerShape(10.dp), border = BorderStroke(1.dp, t.border), modifier = Modifier.width(340.dp)) {
                BookOptions(style, onChange, onReset, Modifier.padding(horizontal = 20.dp, vertical = 12.dp))
            }
        }
    }
    if (open && !wide) BookSheet(style, onChange, onReset) { open = false }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun BookSheet(style: BookStyle, onChange: (BookStyle) -> Unit, onReset: () -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, scrimColor = Color.Transparent, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        BookOptions(style, onChange, onReset, Modifier.padding(horizontal = 20.dp).padding(bottom = 20.dp).verticalScroll(rememberScrollState()))
    }
}

/** A book's Text options: size, typeface, line spacing, margins, alignment, hyphenation, book styles, and Reset when changed. */
@Composable
private fun BookOptions(style: BookStyle, onChange: (BookStyle) -> Unit, onReset: () -> Unit, modifier: Modifier) {
    val t = LocalTokens.current
    val rtl = LocalLayoutDirection.current == LayoutDirection.Rtl
    val fontOptions = listOf(
        BookStyle.Font.PUBLISHER to stringResource(R.string.book_original),
        BookStyle.Font.SERIF to stringResource(R.string.reading_serif),
        BookStyle.Font.SANS to stringResource(R.string.reading_sans),
        BookStyle.Font.MONO to stringResource(R.string.hf_font_mono),
    )
    val spacingOptions = listOf(
        BookStyle.LineSpacing.COMPACT to stringResource(R.string.book_spacing_compact),
        BookStyle.LineSpacing.NORMAL to stringResource(R.string.book_spacing_normal),
        BookStyle.LineSpacing.RELAXED to stringResource(R.string.book_spacing_relaxed),
    )
    val marginOptions = listOf(
        BookStyle.Margins.NARROW to stringResource(R.string.book_margins_narrow),
        BookStyle.Margins.NORMAL to stringResource(R.string.book_margins_normal),
        BookStyle.Margins.WIDE to stringResource(R.string.book_margins_wide),
    )
    val alignOptions = listOf(
        BookStyle.Align.PUBLISHER to stringResource(R.string.book_original),
        BookStyle.Align.START to stringResource(if (rtl) R.string.book_align_right else R.string.book_align_left),
        BookStyle.Align.JUSTIFY to stringResource(R.string.book_align_justified),
    )
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(14.dp)) {
        Text(stringResource(R.string.text_size), color = t.textMuted, fontSize = 13.sp)
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            BookAction(stringResource(R.string.reading_smaller), Modifier.weight(1f)) {
                onChange(style.copy(fontSizePt = (style.fontSizePt - 1f).coerceAtLeast(BookStyle.MIN_FONT_PT)))
            }
            Text(tabularDigits(stringResource(R.string.reading_points, style.fontSizePt.roundToInt().toString())), Modifier.weight(1f), color = t.text, fontSize = 15.sp, textAlign = TextAlign.Center)
            BookAction(stringResource(R.string.reading_bigger), Modifier.weight(1f)) {
                onChange(style.copy(fontSizePt = (style.fontSizePt + 1f).coerceAtMost(BookStyle.MAX_FONT_PT)))
            }
        }
        BookChoices(stringResource(R.string.reading_face), fontOptions, style.font) { onChange(style.copy(font = it)) }
        BookChoices(stringResource(R.string.book_line_spacing), spacingOptions, style.lineSpacing) { onChange(style.copy(lineSpacing = it)) }
        BookChoices(stringResource(R.string.size_mode_margins), marginOptions, style.margins) { onChange(style.copy(margins = it)) }
        BookChoices(stringResource(R.string.book_alignment), alignOptions, style.align) { onChange(style.copy(align = it)) }
        BookSwitch(stringResource(R.string.book_hyphenate), style.hyphenate) { onChange(style.copy(hyphenate = it)) }
        BookSwitch(stringResource(R.string.book_keep_styles), style.keepStyles) { onChange(style.copy(keepStyles = it)) }
        if (style != BookStyle()) {
            TextButton(onClick = onReset, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp), shape = MaterialTheme.shapes.small) {
                Text(stringResource(R.string.reset_to_default), color = t.text)
            }
        }
    }
}

@Composable
private fun <T> BookChoices(title: String, options: List<Pair<T, String>>, current: T, onPick: (T) -> Unit) {
    val t = LocalTokens.current
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(title, color = t.textMuted, fontSize = 13.sp)
        Row(Modifier.fillMaxWidth().selectableGroup(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            for ((value, label) in options) {
                BookChoice(label, value == current, Modifier.weight(1f)) { onPick(value) }
            }
        }
    }
}

/** A text option choice: its word on the panel's paper, ringed in the accent when chosen; 48 dp to touch. */
@Composable
private fun BookChoice(label: String, on: Boolean, modifier: Modifier, onClick: () -> Unit) {
    val t = LocalTokens.current
    Box(
        modifier.heightIn(min = 48.dp).clip(RoundedCornerShape(10.dp)).background(t.bgBase)
            .border(if (on) 2.dp else 1.dp, if (on) t.accent else t.border, RoundedCornerShape(10.dp))
            .selectable(on, role = Role.RadioButton, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = t.text, fontSize = 15.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
private fun BookAction(text: String, modifier: Modifier, onClick: () -> Unit) {
    val t = LocalTokens.current
    TextButton(onClick = onClick, modifier = modifier.heightIn(min = 48.dp), shape = MaterialTheme.shapes.small) {
        Text(text, color = t.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
private fun BookSwitch(title: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    val t = LocalTokens.current
    Row(
        Modifier.fillMaxWidth().toggleable(checked, role = Role.Switch, onValueChange = onChange).heightIn(min = 56.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(title, Modifier.weight(1f).padding(end = 16.dp), color = t.text, style = MaterialTheme.typography.bodyLarge)
        Switch(checked, onCheckedChange = null, colors = SwitchDefaults.colors(checkedTrackColor = t.switchOn, checkedThumbColor = t.switchKnob))
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Reading(model: ReaderModel, name: String, pages: Pages, onBack: () -> Unit, onSharp: () -> Unit, onUri: (String) -> Unit, onOpenRemote: (Uri) -> Unit, onShare: () -> Unit, window: Window, keys: Keys, strip: (@Composable () -> Unit)?, onClose: (() -> Unit)?, rail: (@Composable () -> Unit)? = null, tabLayout: Tabs.Layout? = null, onToggleVertical: (() -> Unit)? = null, onTogglePin: (() -> Unit)? = null) {
    val t = LocalTokens.current
    val density = LocalDensity.current
    val context = LocalContext.current
    // Resources that follow a configuration change (the app's language among them).
    val resources = LocalResources.current
    val reflowable = model.isReflowable
    val bookStyle by model.bookStyle.collectAsStateWithLifecycle()
    val docRevision by model.docRevision.collectAsStateWithLifecycle()
    val search by model.search.collectAsStateWithLifecycle()
    val pageTheme by model.pageTheme.collectAsStateWithLifecycle()
    val dim by model.dim.collectAsStateWithLifecycle()
    val showNotes by model.showNotes.collectAsStateWithLifecycle()
    val openNote by model.openNote.collectAsStateWithLifecycle()
    val fitPage by model.fitPage.collectAsStateWithLifecycle()
    val source by model.source.collectAsStateWithLifecycle()
    val edits by model.edits.collectAsStateWithLifecycle()
    val editable = model.isEditable && edits != null
    val annot by model.annot.collectAsStateWithLifecycle()
    val saveCopy by model.saveCopy.collectAsStateWithLifecycle()
    val exportSheet by model.export.collectAsStateWithLifecycle()
    val exported by model.exported.collectAsStateWithLifecycle()
    val saveError by model.saveError.collectAsStateWithLifecycle()
    val leaveFailed by model.leaveFailed.collectAsStateWithLifecycle()
    // A damaged file read repaired: asked at once, and again as tiles land (some repairs are found reading a page).
    val repaired by model.repaired.collectAsStateWithLifecycle()
    // A non-PDF format opens read-only: said under the bar until it's closed (or converted).
    val readOnlyNotice = !model.isPdf && !model.isEditable && !model.readOnlyDismissed
    // The file moved or deleted under unsaved edits, or their journal unwritable: said under the bar while it lasts.
    val fit by model.fit.collectAsStateWithLifecycle()
    val fileChanged by model.fileChanged.collectAsStateWithLifecycle()
    val missing = fit == Edit.FIT_MISSING && edits?.unsaved == true
    val unkept = edits?.let { it.unsaved && !it.journaled } == true
    DisposableEffect(pages) {
        model.checkRepairs()
        val l: () -> Unit = { model.checkRepairs() }
        pages.addListener(l)
        onDispose { pages.removeListener(l) }
    }
    // Back and the bar's arrow close the document: with unsaved edits, once the close prompt is answered.
    val leave = onClose ?: { model.leave(onBack) }
    val closing by model.closing.collectAsStateWithLifecycle()
    var chrome by rememberSaveable { mutableStateOf(true) }
    // A page's video or sound playing (the model's, one at a time). Full screen hides the chrome
    // and puts it back as it was, on the same frame; a clip closing while full screen does too.
    val playback = model.playback
    val hasMedia by model.hasMedia.collectAsStateWithLifecycle()
    var chromeBeforeFull by remember { mutableStateOf(true) }
    var wasFull by remember { mutableStateOf(false) }
    val setFullscreen: (Boolean) -> Unit = { on ->
        if (on != playback.fullscreen) {
            if (on) {
                chromeBeforeFull = chrome
                chrome = false
            } else {
                chrome = chromeBeforeFull
            }
            wasFull = on
            playback.fullscreen = on
        }
    }
    LaunchedEffect(playback.fullscreen) {
        if (!playback.fullscreen && wasFull) chrome = chromeBeforeFull
        wasFull = playback.fullscreen
    }
    // The tool on (ON_*), drawing's tool (PageView.TOOL_*) and the colour marks are made in (SWATCHES).
    var mode by rememberSaveable { mutableIntStateOf(ON_NONE) }
    // What Highlight's tool marks with (Edit.HIGHLIGHT, UNDERLINE or STRIKE) and its colour: a wide window's Highlight ▾ picks them.
    var markKind by rememberSaveable { mutableIntStateOf(Edit.HIGHLIGHT) }
    var markColour by rememberSaveable { mutableIntStateOf(YELLOW) }
    var tool by rememberSaveable { mutableIntStateOf(PageView.TOOL_INK) }
    var colour by rememberSaveable { mutableIntStateOf(RED) }
    // A note's spot (page, x, y), an annotation's words: their dialogs.
    var noteAt by remember { mutableStateOf<FloatArray?>(null) }
    var wording by remember { mutableStateOf<Annot?>(null) }
    // A text box typed in place (PageView's): whether one is, whether text in it is selected (its
    // strip shows then), a tick its strip reads to show a new size or colour, and a new box's size.
    var boxTyping by remember { mutableStateOf(false) }
    var boxSelected by remember { mutableStateOf(false) }
    // Its text as typed can't be set (a letter no font has): said under it until it's fixed or closed.
    var boxRefused by remember { mutableStateOf(false) }
    var boxTick by remember { mutableIntStateOf(0) }
    var boxSize by rememberSaveable { mutableFloatStateOf(TEXT_SIZE) }
    // A failed action's pill above the dock (ErrorPill), until it's closed, its fix works or what it was about goes; its
    // Details while they show.
    var failure by remember { mutableStateOf<Failure?>(null) }
    var failureDetails by remember { mutableStateOf<FailureDetails?>(null) }
    // Edit text: a paragraph (or a line) typed in place and its bar's height; each page's blocks
    // split and joined by hand (kind, x, y each); what the paragraph just set offers.
    var para by remember { mutableStateOf<ParaEntry?>(null) }
    var paraBar by remember { mutableIntStateOf(0) }
    val manual = remember { HashMap<Int, FloatArray>() }
    val closeUp by model.closeUp.collectAsStateWithLifecycle()
    val keptText by model.keptText.collectAsStateWithLifecycle()
    // Filling a form: the field last tapped (ringed; the certification pill), the text field typed
    // in (in place, over the page; a field turned on the page in the bar, with [fillText]), the
    // choice field whose options show, where a signature goes.
    val certified by model.certified.collectAsStateWithLifecycle()
    val signatures by model.signatures.collectAsStateWithLifecycle()
    val signatureCount by model.signatureCount.collectAsStateWithLifecycle()
    val signatureCheck by model.signatureCheck.collectAsStateWithLifecycle()
    var view by remember { mutableStateOf<PageView?>(null) }
    // The playing clip's page across the view (pixels), where it last settled: the video's bar goes under that page,
    // not across a spread's gutter (a tablet's two pages) or past the page's sides.
    var clipSpan by remember { mutableStateOf<IntRange?>(null) }
    val spanOf: (Int) -> IntRange? = { page ->
        view?.let { v ->
            pages.doc.pageSizes.getOrNull(page)?.let { s ->
                val r = v.viewRect(page, floatArrayOf(0f, 0f, s.width, s.height))
                (max(0f, r.left).toInt()..min(v.width.toFloat(), r.right).toInt()).takeIf { it.last - it.first >= 1 }
            }
        }
    }
    // A text box typed in where it is: its place in /Annots first (the page under it is drawn without it).
    val typeInBox: (Annot, FloatArray?) -> Unit = { a, at -> model.annotPlace(a) { i -> view?.editTextBox(a, i ?: -1, at) } }
    var focus by remember { mutableStateOf<Field?>(null) }
    var filling by remember { mutableStateOf<Field?>(null) }
    var fillText by remember { mutableStateOf(TextFieldValue()) }
    var choosing by remember { mutableStateOf<Field?>(null) }
    var signing by remember { mutableStateOf<SignAt?>(null) }
    // An annotation picked (a signature just placed among them): the field is done with.
    LaunchedEffect(annot) { if (annot != null && filling == null) focus = null }
    // The document's scripts (Scripts.kt): nothing runs for a document without them. The latest instance, read at
    // every use: a switch or a reopen (ReaderModel.restart) makes a new one, and the page's listener, made once by
    // AndroidView's factory, outlives this composition; a captured instance would take form and button taps to the
    // closed document's scripts.
    val scripts by rememberUpdatedState(model.scripts)
    // Back in front: Settings may have switched active-content options on or off.
    LifecycleResumeEffect(scripts, playback, model) {
        scripts.refresh()
        model.refreshPageTheme()
        val appPrefs = Prefs.prefs(context, Prefs.APP)
        playback.updateEnabled(appPrefs.getBoolean(Prefs.MEDIA, true))
        model.updateModels3DEnabled(appPrefs.getBoolean(Prefs.MODELS_3D, true))
        onPauseOrDispose {}
    }
    // Words the field's scripts took already (Done, Next, a tap elsewhere): not put in a second time.
    var scriptTook by remember { mutableStateOf<Pair<Long, String>?>(null) }
    // A push button's non-script actions (a layer switch, a page, a URI, a submit, a launch): followed
    // as a link's is, with the same pill for what's refused.
    fun followWidgetActions(page: Int, widget: Long) {
        for (l in model.widgetActions(page, widget)) {
            when (l.kind) {
                Link.SUBMIT_FORM -> l.submit?.let { scripts.requestSubmit(it, userInitiated = true) }
                Link.LAUNCH -> scripts.said = DocumentScripts.Said.Launch
                Link.URI -> l.uri?.let { if (linkAllowed(it)) onUri(it) else scripts.said = DocumentScripts.Said.Link }
                Link.SET_OCG_STATE -> {
                    l.ocgActionJson?.let(model::applySetOcgState)
                    if (l.page >= 0) view?.goTo(l.page, 0f)
                }
                Link.GOTO -> if (l.page >= 0) view?.goTo(l.page, 0f)
                Link.GOTO_3D -> model.open3D(l.page, l.annot, l.viewKind, l.viewIndex, l.view)
                Link.GOTOR -> l.remote?.let(model::followRemote)
            }
        }
    }
    // The words typed go in (if they changed) on Done, Next or Previous, a tap elsewhere, Back or
    // leaving, through the document's scripts while they run; [keep] the keyboard when another field
    // is typed in next.
    val commitFilling: (Boolean) -> Unit = { keep ->
        filling?.let { f ->
            val text = if (f.turn == 0) view?.finishEditing(keep) else fillText.text.takeIf { it != f.value }
            val took = scriptTook
            if (text != null && !(took != null && took.first == f.widget && took.second == text)) model.commitFieldText(f, text)
            scripts.blurred(f)
        }
        scriptTook = null
        scripts.clearError()
        filling = null
    }
    // Done, Next, Previous, Return or a tap elsewhere: while the document's scripts run, what's typed goes through them
    // first ([key]: 0 none, 1 a tap away, 2 Return, 3 the next field); refused, the editor stays with what was typed and
    // the reason under the field, and [then] waits for it to be fixed.
    val tryCommit: (Int, () -> Unit) -> Unit = { key, then ->
        val f = filling
        val typed = f?.let { if (it.turn == 0) view?.editingText() else fillText.text }
        if (f == null || typed == null || typed == f.value || !scripts.runs) {
            then()
        } else {
            scripts.commit(f, typed, key) { taken ->
                if (filling?.widget == f.widget) {
                    if (taken == true) scriptTook = f.widget to typed
                    if (taken != false) then()
                }
            }
        }
    }
    val fillNow: (Field) -> Unit = { f ->
        commitFilling(f.kind == Edit.FIELD_TEXT && f.turn == 0)
        model.deselect()
        focus = f
        when (f.kind) {
            // A check box through its scripts while they run; a radio button's own on-state, then the calculations.
            Edit.FIELD_CHECKBOX -> if (!scripts.toggle(f)) model.toggleField(f)
            Edit.FIELD_RADIO -> model.toggleField(f) { c -> if (c?.ok == true) scripts.calculate() }
            Edit.FIELD_TEXT -> {
                filling = f
                if (f.turn == 0) view?.editField(f, hasNext = view?.nearField(f, 1) != null) else fillText = fieldText(f)
                scripts.focused(f)
                // The next page's fields too: Next goes on to them.
                model.loadFields(f.page + 1)
            }
            Edit.FIELD_CHOICE -> choosing = f
            Edit.FIELD_SIGNATURE -> {
                model.loadSignatures()
                signing = SignAt(f.page, f.rect, null)
            }
            // A push button: its scripts while they run, then its non-script actions (a submit or launch included).
            else -> if (f.pushButton) {
                if (scripts.runs) scripts.click(f)
                followWidgetActions(f.page, f.widget)
            }
        }
    }
    val fill: (Field) -> Unit = { f -> if (filling != null && filling?.widget != f.widget) tryCommit(1) { fillNow(f) } else fillNow(f) }
    var searching by rememberSaveable { mutableStateOf(false) }
    // The replace row under the search field (its chevron, Ctrl+Shift+F), for the session, and the text matches become.
    var replaceShown by rememberSaveable { mutableStateOf(false) }
    val replacement = rememberTextFieldState()
    val replaceNotice by model.replaceNotice.collectAsStateWithLifecycle()
    val replacing by model.replacing.collectAsStateWithLifecycle()
    // Search's pills over the bottom (steps, replace, what a replace did): how tall, so a match stepped to stays above them.
    var searchPills by remember { mutableIntStateOf(0) }
    var contents by rememberSaveable { mutableStateOf(false) }
    // Reading mode (remembered per document), its Aa panel and its Contents. A reflowable book has
    // its own Text options (Aa) instead; PDF reading mode is hidden for it.
    val reading = remember(model.uri) { Reading(context, model.uri?.toString(), model.startPage, model.offset) }
    val readingOn = reading.on && !reflowable
    LaunchedEffect(reflowable) { if (reflowable && reading.on) reading.set(false) }
    var readingContents by remember { mutableStateOf(false) }
    // Back to the pages at the line the flow shows, its place marked: before a page tool too (as on
    // iOS and the desktop, it doesn't work out of sight).
    val toPages: () -> Unit = {
        if (readingOn) {
            val flow = reading.flow
            flow?.pagePlace()?.let { (p, y) -> view?.goTo(p, y) }
            flow?.pageMark()?.let { (p, r) -> view?.markPlace(p, r) }
            reading.set(false)
        }
    }
    val headings = remember(model.uri) { Headings() }
    var goTo by rememberSaveable { mutableStateOf(false) }
    var matches by rememberSaveable { mutableStateOf(false) }
    // The page the view last came to rest on: a polite live region says it to a screen reader.
    var settledPage by remember { mutableIntStateOf(model.page) }
    var pane by rememberSaveable { mutableStateOf(true) }
    // A new search from a selection starts the bar again with its text.
    var searchKey by remember { mutableIntStateOf(0) }
    // Read only by what shows it (the pill, the contents' cells): a page change during a fling
    // recomposes them, not the reader or its page view.
    val pageState = remember { mutableIntStateOf(model.page) }
    var fieldBar by remember { mutableIntStateOf(0) }
    var pill by remember { mutableIntStateOf(0) }
    val ime = WindowInsets.ime.getBottom(density)
    val themeIsDark = pageTheme.isDark
    val pageAccent = if (themeIsDark) AppThemeColor.current(context)?.accentDark ?: MonoAccentDark else t.accent
    val accent = pageAccent.toArgb()
    val selection = if (themeIsDark) pageAccent.copy(alpha = 0.35f) else t.selection
    val pageHit = if (themeIsDark) t.hit.copy(alpha = 0.22f) else t.hit
    val currentHit = if (themeIsDark) t.currentHit.copy(alpha = 0.42f) else t.currentHit

    // Edit text at a page point: its paragraph typed in place, or its line so ([oneLine], or where
    // its block can't be a paragraph's edit, the bar saying why).
    fun editTextAt(page: Int, x: Float, y: Float, oneLine: Boolean = false) {
        val v = view ?: return
        // One thing typed in at a time: a text box typed in is kept first (not one whose text can't be set: it stays).
        if (boxTyping && !v.finishTextBox()) return
        model.textAt(page, x, y, manual[page], v.pixelScale(), oneLine) { r ->
            when (r) {
                is ReaderModel.TextAt.Para -> {
                    val e = ParaEntry(r.block, r.blocks)
                    para = e
                    v.startParagraph(r.block, r.paragraph, floatArrayOf(x, y), accent) { st ->
                        e.state = st
                        if (!st.overflow) e.asked = false
                    }
                }
                is ReaderModel.TextAt.Line -> {
                    val run = r.run
                    if (run == null || r.paragraph == null) {
                        // The engine's reason ("": no text there) under Details.
                        val why = if (run == null) r.why.orEmpty() else r.cant
                        val title = resources.getString(R.string.text_not_editable)
                        failure = Failure(title, if (why.isEmpty()) null else resources.getString(R.string.details), onClose = { failure = null }) { failureDetails = FailureDetails(title, why, null) }
                        return@textAt
                    }
                    val e = ParaEntry(TextBlock(run.page, listOf(run.rect), run.rect, run.size, run.font, null), emptyList(), run, r.why)
                    para = e
                    v.startParagraph(e.block, r.paragraph, floatArrayOf(x, y), accent, line = true) { st -> e.state = st }
                }
            }
        }
    }

    fun closePara() {
        view?.endParagraph(false)
        para = null
    }

    // The paragraph set, its drawing (set smaller: as Fit sets it) kept until its new tiles land;
    // one let overlap what's below it is marked until saved. A line is set as one.
    fun setPara(e: ParaEntry, grow: Int, fit: Float) {
        val v = view ?: return
        if (grow == Edit.FIT) v.previewParagraphFit(fit)
        val text = v.paragraphText()
        val area = v.paragraphArea()
        v.endParagraph(true)
        para = null
        if (e.run != null) return model.setText(e.run, text) {}
        model.setParagraph(e.block, text, grow, fit) { status -> if (status == 0 && grow == Edit.OVERLAP && area != null) v.markOverlap(e.block.page, area) }
    }

    // Done: unchanged, it just closes; a character no font has, it stays; too long for the room
    // below, it asks first.
    fun finishPara() {
        val e = para ?: return
        val st = e.state ?: return
        when {
            st.unchanged -> closePara()
            st.refused -> {}
            st.overflow -> if (!e.asked) {
                e.fit = view?.paragraphFit()?.takeIf { it.first < 1f }
                e.asked = true
            }
            else -> setPara(e, Edit.PUSH, 1f)
        }
    }

    // The block told wrong, split before the caret's line or joined with the one below: the page's
    // blocks told again so, and it opened again.
    fun retell(e: ParaEntry, kind: Int, line: FloatArray) {
        val page = e.block.page
        manual[page] = (manual[page] ?: FloatArray(0)) + floatArrayOf(kind.toFloat(), line[0], line[1])
        closePara()
        val first = e.block.lines[0]
        editTextAt(page, first[0] + 1, (first[1] + first[3]) / 2)
    }
    val count = remember(docRevision, pages) { pages.doc.pageCount }
    // The printer takes PDF bytes: a non-PDF format goes through a converted copy.
    val printable = !model.encrypted && (model.isPdf || model.canConvertToPdf)
    // Print: the original file. A scripted document's words being typed go in first, then its Will Print scripts, and
    // the job is its print copy (form values drawn, no form or scripts left: nothing downstream runs or redraws them),
    // then Did Print as the print dialog closes.
    val print: () -> Unit = {
        val pm = context.getSystemService(PrintManager::class.java)
        if (!model.isPdf) {
            if (model.canConvertToPdf) {
                model.printPdfCopy { file ->
                    if (file == null) {
                        failure = Failure(resources.getString(R.string.convert_to_pdf_failed), null, onClose = { failure = null }) {}
                    } else {
                        pm.print(name, PdfPrint(name, count, { file.inputStream() }) { file.delete() }, null)
                    }
                }
            }
        } else if (!scripts.runs) {
            pm.print(name, PdfPrint(name, count, model::original), null)
        } else {
            commitFilling(false)
            scripts.willPrint {
                model.printCopy { file ->
                    if (file == null) pm.print(name, PdfPrint(name, count, model::original), null)
                    else pm.print(name, PdfPrint(name, count, { file.inputStream() }) {
                        file.delete()
                        scripts.didPrint()
                    }, null)
                }
            }
        }
    }
    // View ▸ Present (and a full-screen document's notice): the pages full screen from the page being read. The words typed
    // go in first; reading mode and a tool give way to the pages.
    var presenting by rememberSaveable { mutableStateOf(false) }
    var pageAppearanceOpen by remember { mutableStateOf(false) }
    val offerPresent by model.offerPresent.collectAsStateWithLifecycle()
    val present: () -> Unit = {
        commitFilling(false)
        toPages()
        mode = ON_NONE
        model.deselect()
        presenting = true
    }
    // A viewer command link: a page turned from the one being read (never past the ends), the jump kept for Back; Back and
    // Forward through those jumps; Print as the menu's (not a password-protected file's); a command this build doesn't
    // know, nothing.
    val command: (NamedAction) -> Unit = { a ->
        val v = view
        val (p, o) = v?.position() ?: (pageState.intValue to 0f)
        when (a.code) {
            Native.NAMED_PRINT -> if (printable) print()
            Native.NAMED_GO_BACK -> model.historyBack(p, o)?.let { to -> v?.goTo(to.page, to.top) }
            Native.NAMED_GO_FORWARD -> model.historyForward(p, o)?.let { to -> v?.goTo(to.page, to.top) }
            else -> a.targetPage(pageState.intValue, pages.doc.pageCount)?.let { to ->
                model.pushHistory(p, o)
                v?.goTo(to)
            }
        }
    }
    val commandNow by rememberUpdatedState(command)
    // What the scripts ask of the screen: a page shown, a field typed in, the print dialog.
    SideEffect {
        scripts.onGoTo = { p, top ->
            if (readingOn) reading.set(false)
            view?.goTo(p, top ?: 0f)
        }
        scripts.onFocusField = { n -> view?.fieldNamed(n)?.let(fill) }
        scripts.onPrint = print
    }
    DisposableEffect(scripts) {
        onDispose {
            scripts.onGoTo = null
            scripts.onFocusField = null
            scripts.onPrint = null
        }
    }

    // Where the window is: a phone, a wide window (840 dp and up, and 480 dp tall: the contents beside
    // the pages; a phone on its side keeps the phone's layout, its title not squeezed by the tool row),
    // a book posture (a vertical fold: the contents on one screen, the pages on the other) or tabletop
    // (half open flat: the pages above the fold, the contents below).
    val info = currentWindowAdaptiveInfo()
    val wide = info.windowSizeClass.isWidthAtLeastBreakpoint(WindowSizeClass.WIDTH_DP_EXPANDED_LOWER_BOUND) &&
        info.windowSizeClass.isHeightAtLeastBreakpoint(WindowSizeClass.HEIGHT_DP_MEDIUM_LOWER_BOUND)
    val hinge = info.windowPosture.hingeList.firstOrNull { it.isSeparating }
    val book = hinge != null && hinge.isVertical
    val tabletop = info.windowPosture.isTabletop && hinge != null && !hinge.isVertical
    val showPane = (wide || book) && pane && !tabletop
    // A tablet (600 dp wide and 480 tall, as an iPad's regular width; not a phone on its side): reading
    // mode is in More too, as on the iPad.
    val tablet = info.windowSizeClass.isWidthAtLeastBreakpoint(WindowSizeClass.WIDTH_DP_MEDIUM_LOWER_BOUND) &&
        info.windowSizeClass.isHeightAtLeastBreakpoint(WindowSizeClass.HEIGHT_DP_MEDIUM_LOWER_BOUND)

    // The bars' sizes whether they're showing or not: hiding the chrome must not move the pages.
    val statusTop = WindowInsets.statusBarsIgnoringVisibility.getTop(density)
    val bar = LocalBar.current
    // The notices that last while the edits aren't safe (the file gone, the journal unwritable) take
    // their own room under the bar: the pages start below them, never under them.
    var noticesHeight by remember { mutableIntStateOf(0) }
    val notices = if (missing || unkept) noticesHeight else 0
    val top = statusTop + with(density) { bar.roundToPx() } + notices
    val bottom = if (tabletop) 0 else WindowInsets.navigationBarsIgnoringVisibility.getBottom(density)

    // The dock's room under the pages while an edit session is on: kept whether it shows or not,
    // so the pages don't move (in tabletop it's over the fold's top half).
    // A wide window has the tools in its top bar instead (the toolbar design's tablet row).
    val toolRow = wide && !tabletop && editable
    val dockGap = if (editable && !toolRow) DOCK + 1.dp else 0.dp
    val signHere = {
        model.loadSignatures()
        val p = pageState.intValue
        signing = SignAt(p, null, view?.visibleMiddle(p))
    }
    val dockRoom = with(density) { dockGap.roundToPx() }
    val openContents = {
        model.loadOutline()
        if (wide || book) pane = !pane else contents = true
    }
    // A line of help for a moment: where Highlight marks, where a note or a text box goes as the
    // tool comes on; that there's nothing to undo. Each new one shows its full time, draining along
    // its foot (held while it's touched).
    var hint by remember { mutableStateOf<Int?>(null) }
    var hinted by remember { mutableIntStateOf(0) }
    val showHint: (Int?) -> Unit = {
        hint = it
        hinted++
    }
    val hintTime = hint?.let { key(hinted) { rememberCountdown(HINT_MS.toInt()) { hint = null } } }
    LaunchedEffect(mode) {
        showHint(
            when (mode) {
                ON_HIGHLIGHT -> R.string.highlight_hint
                ON_NOTE -> R.string.note_hint
                ON_TEXT_BOX -> R.string.text_box_hint
                else -> null
            },
        )
    }

    // The Pages sheet's selection, while editing: each one step to undo, the reading kept on its
    // page (page_map); Extract asks where the new file goes, says for a moment where it went, and
    // when it couldn't be saved, the error pill says so until it's closed (Try again asks again).
    var pagesNote by remember { mutableStateOf<String?>(null) }
    var noted by remember { mutableIntStateOf(0) }
    val onPagesNote: (String) -> Unit = {
        pagesNote = it
        noted++
    }
    LaunchedEffect(noted) {
        if (pagesNote == null) return@LaunchedEffect
        delay(HINT_MS)
        pagesNote = null
    }
    var extracting by remember { mutableStateOf<Pair<List<Int>, String>?>(null) }
    var extractFailed by remember { mutableStateOf<Pair<List<Int>, String>?>(null) }
    // The Stamp sheet while it shows (the pages picked, if any), and what it keeps between showings.
    var stampFor by remember { mutableStateOf<StampFor?>(null) }
    // Add ▸ Stamp's sheet (Stamping.kt), and what the picked stamp is now.
    var stampsOpen by remember { mutableStateOf(false) }
    val stampInfo by model.stampInfo.collectAsStateWithLifecycle()
    LaunchedEffect(annot) { model.loadStampInfo(annot) }
    // The dock's Add menu is open (the page pill gives way to it).
    var adding by remember { mutableStateOf(false) }
    val stampChoice = remember { StampChoice() }
    val extractTo = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/pdf")) { u ->
        val (list, file) = extracting ?: return@rememberLauncherForActivityResult
        extracting = null
        if (u != null) model.extractPages(list, u) { ok ->
            extractFailed = if (ok) null else list to file
            if (ok) onPagesNote(resources.getString(R.string.extracted, file))
        }
    }
    val reorder: (List<Int>) -> Unit = model::setPages
    // The Pages sheet's Select mode: kept here, as the sheet comes and goes (Add's Stamp offers the
    // picked pages; an outline section picks its own). Pages gone: the picks were of the pages before.
    val picks = rememberSaveable(saver = PagePicks.Saver) { PagePicks() }
    LaunchedEffect(count) { picks.picked = picks.picked.filter { it < count }.toSet() }
    // The scanner's pages, back from it: added after the page they were scanned for (the + 's gap,
    // its line drawn until then).
    val scanPages = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) { r ->
        picks.gap = -1
        r.data?.getStringExtra(ScanActivity.RESULT_DRAFT)?.takeIf { r.resultCode == android.app.Activity.RESULT_OK }?.let(model::addScans)
    }
    val scanAfter: (Int) -> Unit = { after -> model.uri?.let { scanPages.launch(ScanActivity.intent(context, it, name, after)) } }
    // A blank page put in, shown once it's there (as the first page scanned in is): the Pages grid follows.
    var showNew by remember { mutableIntStateOf(-1) }
    LaunchedEffect(count) {
        if (showNew in 0 until count) view?.goTo(showNew)
        showNew = -1
    }
    // Insert ▸ From file…: a PDF picked, then an encrypted one's password; the gap's line drawn until its pages are
    // in (shown then, as a blank page is), or it's let go. A failure's pill stays until it's closed; its Details say the
    // engine's reason, and Try again picks a file again for the same gap.
    var fileAfter by rememberSaveable { mutableIntStateOf(-1) }
    var fileLocked by remember { mutableStateOf<LockedFile?>(null) }
    var fileFailed by remember { mutableStateOf<FileFailed?>(null) }
    val insertFile: (Uri, Int, String?) -> Unit = { u, after, password ->
        picks.gap = after
        model.insertFile(u, after, password) { status, file, why ->
            val tries = fileLocked?.state?.tries ?: 0
            fileLocked = null
            when {
                status == 0 -> showNew = after + 1
                status == Edit.PASSWORD_NEEDED || status == Edit.PASSWORD_WRONG ->
                    fileLocked = LockedFile(u, after, ReaderModel.State.Password(file, status == Edit.PASSWORD_WRONG, tries + 1))
                why != null -> fileFailed = FileFailed(file, why, after)
            }
            if (fileLocked == null) picks.gap = -1
        }
    }
    val chooseFile = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { u ->
        if (u == null) picks.gap = -1 else insertFile(u, fileAfter, null)
    }
    // A link to another file: refused on its name (the error pill, nothing offered to open it), or the file asked for in
    // the system's picker; once it opens, it shows at the place the link names (the model's). This document picked again,
    // it shows that place at once, the jump kept for Back.
    val remote by model.remote.collectAsStateWithLifecycle()
    val pickRemote = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { u -> if (u == null) model.dismissRemote() else onOpenRemote(u) }
    val jump by model.jump.collectAsStateWithLifecycle()
    LaunchedEffect(jump) {
        val to = jump ?: return@LaunchedEffect
        model.jumped()
        val v = view ?: return@LaunchedEffect
        val (p, o) = v.position()
        model.pushHistory(p, o)
        v.goTo(to.page, max(0f, to.topOrNull ?: 0f))
    }
    // A reflow or settled layout moved the pages to a place: show it once the new layout is in.
    val bookJump by model.bookJump.collectAsStateWithLifecycle()
    LaunchedEffect(bookJump) {
        val to = bookJump ?: return@LaunchedEffect
        model.bookJumped()
        view?.goTo(to.page, max(0f, to.topOrNull ?: 0f))
    }
    // The one error pill: the latest failed action's, then a link's file that can't be opened, then Extract's copy that
    // couldn't be saved (Try again asks where again), then pages a file couldn't give (Details: the engine's reason, and Try
    // again, a file picked again for the same gap), then a save that failed (the file as it was, the changes kept).
    val shownFailure = failure ?: (remote as? ReaderModel.Remote.Blocked)?.let { b ->
        Failure(stringResource(R.string.gotor_blocked, b.name), null, onClose = model::dismissRemote) {}
    } ?: extractFailed?.let { (list, file) ->
        Failure(stringResource(R.string.save_failed, file), stringResource(R.string.try_again), onClose = { extractFailed = null }) {
            extractFailed = null
            extracting = list to file
            extractTo.launch(file)
        }
    } ?: fileFailed?.let { ff ->
        val title = stringResource(R.string.insert_failed, ff.file)
        Failure(title, stringResource(R.string.details), onClose = { fileFailed = null }) {
            failureDetails = FailureDetails(title, ff.why) {
                fileFailed = null
                fileAfter = ff.after
                picks.gap = ff.after
                chooseFile.launch(FileNames.OPEN_PDF_MIME_TYPES)
            }
        }
    } ?: saveError?.let { Failure(stringResource(R.string.save_failed, name), stringResource(R.string.save_copy), onClose = model::dismissSaveError, onFix = model::askSaveCopy) }
        // A clip that can't play here, and Save media… for one kept in the document; why, on a second line where the
        // window has the room (a phone's pill, beside Save media…, has two lines for the first alone).
        ?: playback.problem?.let { pr ->
            val detail = pr.detail?.takeIf { wide || pr.save == null }?.let { "\n" + stringResource(it) } ?: ""
            val text = if (pr.arg != null) stringResource(pr.text, pr.arg) else stringResource(pr.text) + detail
            val fix = pr.save?.let { stringResource(if (pr.text == R.string.save_failed) R.string.try_again else R.string.media_share) }
            Failure(text, fix, onClose = { playback.problem = null }) { pr.save?.let { playback.save(pr.page, it) } }
        }
    // Each one that changes pages goes back to them first (the pane shows beside the flow too).
    val pageActions = if (!editable) null else PageActions(
        rotate = { list, turn ->
            toPages()
            model.rotatePages(list, turn)
        },
        extract = { list ->
            val fallback = resources.getString(R.string.document)
            val base = FileNames.sanitizeSuggested(name, fallback).replace(Regex("\\.pdf$", RegexOption.IGNORE_CASE), "").ifBlank { fallback }
            val file = resources.getQuantityString(R.plurals.extracted_name, list.size, list.size, base, pageRuns(list)) + ".pdf"
            extracting = list to file
            extractTo.launch(file)
        },
        delete = { list ->
            toPages()
            reorder((0 until count).filter { it !in list })
        },
        // Each picked page with its copy right after it (as on iOS and the desktop).
        duplicate = { list ->
            toPages()
            reorder((0 until count).flatMap { if (it in list) listOf(it, it) else listOf(it) })
        },
        reorder = { order ->
            toPages()
            reorder(order)
        },
        insertBlank = { after ->
            toPages()
            showNew = after + 1
            model.insertBlankPage(after)
        },
        insertFile = { after ->
            toPages()
            fileAfter = after
            chooseFile.launch(FileNames.OPEN_PDF_MIME_TYPES)
        },
        scan = { after ->
            toPages()
            scanAfter(after)
        },
    )

    val controller = remember(window) { WindowCompat.getInsetsController(window, window.decorView) }
    DisposableEffect(chrome, playback.fullscreen, presenting) {
        controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        if (chrome && !playback.fullscreen && !presenting) controller.show(WindowInsetsCompat.Type.systemBars()) else controller.hide(WindowInsetsCompat.Type.systemBars())
        onDispose {}
    }

    // Declared first, so search, a field, a tool and a pick take Back before it.
    BackHandler(enabled = edits?.unsaved == true) { leave() }
    BackHandler(enabled = searching) {
        searching = false
        model.closeSearch()
    }
    BackHandler(enabled = filling != null) { commitFilling(false) }
    // Back keeps the box; one whose text can't be set it closes, keeping nothing (as its error's Close).
    BackHandler(enabled = boxTyping) { if (view?.finishTextBox() == false && boxRefused) view?.closeTextBox() }
    BackHandler(enabled = para != null) { closePara() }
    // The paragraph typed in stays above the keyboard and its bar; overlaps' marks go once saved.
    LaunchedEffect(para, ime, paraBar) { if (para != null) view?.revealParagraph(max(ime, bottom) + paraBar) }
    LaunchedEffect(edits?.unsaved) { if (edits?.unsaved != true) view?.clearOverlaps() }
    BackHandler(enabled = !searching && (annot != null || mode != ON_NONE)) {
        if (annot != null) model.deselect() else mode = ON_NONE
    }
    // Declared last: a video on the whole window takes Back first, back to its page in one frame.
    BackHandler(enabled = playback.fullscreen) { setFullscreen(false) }
    // A clip written out by Save media…: on to the share sheet.
    LaunchedEffect(playback.saved) {
        val (u, type) = playback.saved ?: return@LaunchedEffect
        playback.saved = null
        val send = Intent(Intent.ACTION_SEND).setType(type).putExtra(Intent.EXTRA_STREAM, u).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        runCatching { context.startActivity(Intent.createChooser(send, null)) }
    }
    playback.remote?.let { r ->
        RemoteMediaDialog(r, onOpen = {
            playback.remote = null
            onUri(r.uri)
        }) { playback.remote = null }
    }

    // A picture from the photo picker, onto the page in view (made ready off the main thread).
    val scope = rememberCoroutineScope()
    val images = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri ->
        if (uri == null) return@rememberLauncherForActivityResult
        val p = pageState.intValue
        val at = view?.visibleMiddle(p)
        scope.launch {
            val ready = withContext(Dispatchers.IO) { runCatching { placeable(context.contentResolver, uri) }.getOrNull() }
            if (ready != null) model.addImage(p, at, ready.first, ready.second, ready.third)
        }
    }

    // Add's picture and pages from the camera (the dock's, or More's in a wide window): after the page in view.
    val pickImage = { images.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) }
    val scanIn: () -> Unit = { scanAfter(pageState.intValue) }
    val added by model.added.collectAsStateWithLifecycle()
    // The first page scanned in, shown (the pill says how many and offers Undo).
    LaunchedEffect(added) { added?.let { view?.goTo(it.at) } }

    // Rename (the bar's name): the name asked, said under the field when it's taken; where it can't be, Save a copy.
    var renaming by rememberSaveable { mutableStateOf(false) }
    var renameError by remember { mutableStateOf<String?>(null) }
    var cantRename by remember { mutableStateOf(false) }
    if (renaming) {
        NameDialog(stringResource(R.string.rename_title), name, stringResource(R.string.rename_title), renameError, onDismiss = { renaming = false; renameError = null }) { to ->
            model.rename(to) { r ->
                when (r) {
                    is Renamed.Done -> { renaming = false; renameError = null }
                    Renamed.Taken -> renameError = resources.getString(R.string.name_taken, FileNames.pdf(to))
                    // Save a copy offered while editing; else nothing to choose: the error pill says so.
                    Renamed.Cant -> {
                        renaming = false
                        if (edits != null) cantRename = true else failure = Failure(resources.getString(R.string.cant_rename), null, onClose = { failure = null }) {}
                    }
                }
            }
        }
    }
    if (cantRename) CantRenameDialog(onCopy = { cantRename = false; model.askSaveCopy() }) { cantRename = false }

    // Saving where the file can't be written: the system asks where the copy goes.
    val create = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/pdf")) { u -> if (u != null) model.saveCopyTo(u) else model.dismissSaveCopy() }
    LaunchedEffect(saveCopy) {
        val n = saveCopy ?: return@LaunchedEffect
        model.pickCopy()
        create.launch(FileNames.pdf(FileNames.sanitizeSuggested(n, resources.getString(R.string.document))))
    }

    // Export: Save to Files asks where (a picker for each type); a file for the share sheet goes on to it.
    val exportPdf = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument(PDF)) { u -> u?.let(model::exportTo) }
    val exportDocx = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument(DOCX)) { u -> u?.let(model::exportTo) }
    val exportXlsx = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument(XLSX)) { u -> u?.let(model::exportTo) }
    LaunchedEffect(exported) {
        val u = exported ?: return@LaunchedEffect
        model.sharedExport()
        val path = u.path.orEmpty()
        val type = when {
            path.endsWith(".pdf", ignoreCase = true) -> PDF
            path.endsWith(".xlsx", ignoreCase = true) -> XLSX
            else -> DOCX
        }
        val send = Intent(Intent.ACTION_SEND).setType(type).putExtra(Intent.EXTRA_STREAM, u).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        runCatching { context.startActivity(Intent.createChooser(send, null)) }
    }

    // The model asks the page view where reading is when it saves it; not past the view's life.
    DisposableEffect(Unit) {
        onDispose {
            model.where = null
            model.lens = null
            model.onEditFailed = null
            model.onChanged = null
            model.onFields = null
            model.onPagesMoved = null
            model.onLeave = null
        }
    }

    val onGo: (Int, Float) -> Unit = { p, y -> if (readingOn) reading.flow?.show(p, y) else view?.goTo(p, y) }
    // Into reading mode at the paragraph the pages show; back to the pages at the line the flow shows.
    val toggleReading: () -> Unit = {
        if (!reflowable) {
            if (!readingOn) {
                val (p, o) = view?.position() ?: (pageState.intValue to 0f)
                // The view's top at a page's foot or in the gap below it is the next page's top.
                val h = pages.doc.pageSizes.getOrNull(p)?.height ?: Float.MAX_VALUE
                mode = ON_NONE
                model.deselect()
                if (o > h - 4 && p + 1 < count) reading.set(true, p + 1, 0f) else reading.set(true, p, o)
            } else {
                toPages()
            }
        }
    }
    // Reading mode's text a step bigger or smaller (Ctrl+= and Ctrl+−, as Aa's slider steps).
    val stepText: (Int) -> Unit = { d ->
        val s = reading.style
        val step = (s.step + d).coerceIn(ReadingStyle.STEPS)
        if (step != s.step) reading.restyle(s.copy(step = step))
    }
    // Where reading is, saved with the document: the flow's place while reading. And the page view's other ties to the
    // model, here rather than in its factory: a document handed to the reader showing one (a new intent) makes this
    // screen again in the frame the old one goes (key(pages)), and the old one's onDispose, which lets go of them, runs
    // after the new view's factory; side effects run after it, so the new view keeps them (its form fields came, then).
    SideEffect {
        model.where = if (readingOn) ({ reading.flow?.pagePlace() ?: (model.page to 0f) }) else view?.let { v -> v::position }
        model.lens = if (readingOn) null else view?.let { v -> { ReaderModel.Lens(v.zoomed, v.across, v.shownPages) } }
        val v = view
        model.onEditFailed = v?.let { it::dropPending }
        model.onChanged = v?.let {
            {
                it.clearSelection()
                it.refreshFields()
            }
        }
        model.onFields = v?.let { it::setFields }
        // Pages moved (a delete, a reorder, their undo): the page shown stays, where it went.
        model.onPagesMoved = v?.let {
            { map ->
                val (p, o) = it.position()
                val now = map.indexOf(p)
                if (now >= 0 && now != p) it.goTo(now, o)
            }
        }
    }

    // A keyboard: the activity hands every key here first. Reading mode as off the Mac on the desktop:
    // Ctrl+H toggles it (Ctrl+Alt+R is AltGr+R on most layouts), Esc goes back
    // to the page, Ctrl+= and Ctrl+− step its text.
    DisposableEffect(keys) {
        keys.handler = handler@{ e ->
            if (e.action != KeyEvent.ACTION_DOWN) return@handler false
            val ctrl = e.isCtrlPressed
            val canEdit = model.isEditable && edits != null
            when {
                playback.fullscreen && e.keyCode == KeyEvent.KEYCODE_ESCAPE -> setFullscreen(false)
                playback.fullscreen -> return@handler false
                ctrl && e.keyCode == KeyEvent.KEYCODE_H && !reflowable -> toggleReading()
                // Replace…, the desktop's key off the Mac (Ctrl+H is Reading mode's); again with the row open, it closes it.
                ctrl && e.isShiftPressed && e.keyCode == KeyEvent.KEYCODE_F -> if (canEdit) {
                    if (searching && replaceShown) replaceShown = false else {
                        searching = true
                        replaceShown = true
                    }
                }
                ctrl && e.keyCode == KeyEvent.KEYCODE_F -> searching = true
                ctrl && e.keyCode == KeyEvent.KEYCODE_G -> model.step(if (e.isShiftPressed) -1 else 1)
                ctrl && e.keyCode in ZOOM_IN -> if (readingOn) stepText(1) else view?.zoomBy(1.25f)
                ctrl && e.keyCode in ZOOM_OUT -> if (readingOn) stepText(-1) else view?.zoomBy(0.8f)
                ctrl && e.keyCode == KeyEvent.KEYCODE_0 -> if (!readingOn) view?.zoomReset()
                e.keyCode == KeyEvent.KEYCODE_ESCAPE && searching -> {
                    searching = false
                    model.closeSearch()
                }
                e.keyCode == KeyEvent.KEYCODE_ESCAPE && para != null -> closePara()
                // The search field, a form's text field and the text being edited type (and undo their own typing); everything else reads.
                searching || filling != null || para != null -> return@handler false
                ctrl && e.keyCode == KeyEvent.KEYCODE_Z -> if (canEdit) { if (e.isShiftPressed) model.redo() else model.undo() }
                ctrl && e.keyCode == KeyEvent.KEYCODE_Y -> if (canEdit) model.redo()
                canEdit && annot != null && (e.keyCode == KeyEvent.KEYCODE_DEL || e.keyCode == KeyEvent.KEYCODE_FORWARD_DEL) -> annot?.let(model::deleteAnnot)
                e.keyCode == KeyEvent.KEYCODE_ESCAPE && (annot != null || mode != ON_NONE) -> if (annot != null) model.deselect() else mode = ON_NONE
                e.keyCode == KeyEvent.KEYCODE_ESCAPE && readingOn -> toPages()
                // While reading, the flow scrolls itself (not the pages out of sight).
                readingOn -> return@handler false
                else -> return@handler view?.key(e.keyCode, e.isShiftPressed) ?: false
            }
            true
        }
        onDispose { keys.handler = null }
    }

    Row(Modifier.fillMaxSize()) {
        // The vertical tab rail sits beside the reader with the chrome, like the strip under the bar; a tap on the
        // page hides both, and comes back with them.
        if (rail != null && (chrome || searching || repaired || missing || unkept || offerPresent || scripts.notice != null || readOnlyNotice)) {
            ReadingChrome(reading, window, bars = false) { rail() }
        }
        if (showPane) {
            // While reading, in the reading theme as the bars are: its paper, and the status bar's
            // icons (set by the bars) readable over it too.
            ReadingChrome(reading, window, bars = false) {
                val p = LocalTokens.current
                Column(Modifier.width(if (book) with(density) { hinge!!.bounds.left.toDp() } else PANE).fillMaxHeight().background(p.bgBase)) {
                    Spacer(Modifier.windowInsetsTopHeight(WindowInsets.statusBarsIgnoringVisibility))
                    Contents(model, pages, count, pageState, pageActions, picks, pagesNote, Modifier.weight(1f), onGo = onGo)
                }
                VerticalDivider(color = p.border, thickness = 1.dp)
            }
            if (book) Spacer(Modifier.width(with(density) { hinge!!.bounds.width.toDp() }))
        }
        Column(Modifier.weight(1f).fillMaxHeight()) {
            Box(if (tabletop) Modifier.fillMaxWidth().height(with(density) { hinge!!.bounds.top.toDp() }) else Modifier.fillMaxWidth().weight(1f)) {
                AndroidView(
                    modifier = Modifier.fillMaxSize(),
                    factory = { ctx ->
                        val pv = PageView(ctx).apply {
                            listener = object : PageView.Listener {
                                override fun onPage(page: Int) {
                                    model.page = page
                                    setPage(page)
                                    scripts.pageChanged(page)
                                }

                                private fun setPage(p: Int) {
                                    pageState.intValue = p
                                }

                                override fun onTap() {
                                    // Typing in a field: a tap on the page puts its words in and lets it go.
                                    if (filling != null) return tryCommit(1) { commitFilling(false) }
                                    focus = null
                                    chrome = !chrome
                                }

                                override fun onFieldsWanted(page: Int) = model.loadFields(page)

                                override fun onFieldTap(field: Field) = fill(field)

                                override fun onFieldStep(step: Int) {
                                    filling?.let { f -> tryCommit(2) { view?.nearField(f, step)?.let(fillNow) } }
                                }

                                override fun onFieldDone() = tryCommit(2) { commitFilling(false) }

                                override fun onFieldTyped(field: Field, before: String, now: String) {
                                    scripts.clearError()
                                    scripts.keystroke(field, before, now) { shown -> view?.putEditingText(field, now, shown) }
                                }

                                // A link only the web or mail may open: a refused one says so in the pill.
                                override fun onUri(uri: String) {
                                    if (linkAllowed(uri)) onUri(uri) else scripts.said = DocumentScripts.Said.Link
                                }

                                override fun onLinkSubmit(target: SubmitTarget) = scripts.requestSubmit(target, userInitiated = true)

                                override fun onLinkLaunch(target: String) {
                                    scripts.said = DocumentScripts.Said.Launch
                                }

                                override fun onSharp() = onSharp()

                                override fun onSettled(page: Int) {
                                    settledPage = page
                                    playback.clip?.let { clipSpan = spanOf(it.page) }
                                }

                                override fun onShareText(text: String) {
                                    val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text)
                                    context.startActivity(Intent.createChooser(send, null))
                                }

                                override fun onInk(page: Int, points: FloatArray) = model.addInk(page, points, style(SWATCHES[colour].color, LINE))

                                override fun onShape(page: Int, tool: Int, x0: Float, y0: Float, x1: Float, y1: Float) {
                                    // A note is placed once: its dialog, and the tool off.
                                    when (tool) {
                                        PageView.TOOL_NOTE -> {
                                            noteAt = floatArrayOf(page.toFloat(), x0, y0)
                                            mode = ON_NONE
                                        }
                                        else -> model.addShape(page, if (tool == PageView.TOOL_ARROW) Edit.ARROW else Edit.SQUARE, x0, y0, x1, y1, style(SWATCHES[colour].color, LINE))
                                    }
                                }

                                override fun onPageTap(page: Int, x: Float, y: Float, miss: () -> Unit) = model.tapAnnot(page, x, y, miss)

                                override fun onAnnotMoved(annot: Annot, rect: FloatArray) = model.moveAnnot(annot, rect)

                                // A stamp's round handle, and a screen reader's actions on it.
                                override fun onAnnotTurned(annot: Annot, degrees: Float) = model.turnStamp(annot, degrees)

                                override fun onStampAction(annot: Annot, action: Int) = model.stampAction(annot, PageView.STAMP_ACTIONS.indexOf(action))

                                // Text boxes typed where they sit (PageView's): a picked one tapped again is typed in,
                                // the caret there; one kept is made or changed, one left empty goes. Placing one puts
                                // the tool down, as a note does.
                                override fun onAnnotTap(annot: Annot, x: Float, y: Float) {
                                    if (annot.kind == Edit.TEXT_BOX && annot.restylable) typeInBox(annot, floatArrayOf(x, y))
                                }

                                // Its text was checked as typed (onTextBoxRefused): only text that can be set gets here.
                                override fun onTextBoxKept(page: Int, id: Long, rect: FloatArray, grows: Boolean, text: String, size: Float, color: Int) =
                                    model.keepTextBox(page, id, rect, grows, text, style(Color(color), size))

                                override fun onTextBoxRefused(refused: Boolean) {
                                    boxRefused = refused
                                }

                                override fun onTextBoxEmptied(page: Int, id: Long) = model.deleteAnnot(page, id)

                                override fun onTextBoxState(typing: Boolean, selected: Boolean) {
                                    if (typing && !boxTyping) {
                                        if (mode == ON_TEXT_BOX) mode = ON_NONE
                                        model.deselect()
                                        // A paragraph being typed: set, as Done would, else (it can't be) left.
                                        if (para != null) finishPara()
                                        if (para != null) closePara()
                                    }
                                    boxTyping = typing
                                    boxSelected = selected
                                    if (!typing) boxRefused = false
                                }

                                // Highlights yellow, underlines and strikes red: the bar that comes up recolours it
                                // (none with Highlight's tool on, which marks one after another).
                                override fun onMark(kind: Int) = model.mark(kind, style(SWATCHES[if (mode == ON_HIGHLIGHT) markColour else if (kind == Edit.HIGHLIGHT) YELLOW else RED].color, 1f), pick = mode != ON_HIGHLIGHT)

                                // Notes: a marker opens its bubble; a sticky note's, held, drags it; Add note on a
                                // selection makes a highlight carrying the note.
                                override fun onNoteMarker(note: PageNote, anchor: RectF) {
                                    if (model.isEditable) model.openNote(note)
                                }

                                override fun onNoteMoved(note: PageNote, dx: Float, dy: Float) = model.moveNote(note, dx, dy)

                                override fun onAddNote() = model.addNoteOnSelection(style(SWATCHES[YELLOW].color, 1f))

                                // A long press on no text, while editing: the image there, picked.
                                override fun onPressNoText(page: Int, x: Float, y: Float) {
                                    if (model.isEditable && edits != null) model.pickImage(page, x, y) {}
                                }

                                override fun onEditText(page: Int, x: Float, y: Float) = editTextAt(page, x, y)

                                override fun onParagraphDone() = finishPara()

                                override fun onSearchText(text: String) {
                                    if (text.isEmpty()) return
                                    model.search(text, pageState.intValue)
                                    searchKey++
                                    searching = true
                                }

                                // A clip's badge: it plays (or pauses), or the pill or the question says why it can't. A 3D
                                // model's opens it in its viewer, at the file's default view.
                                override fun onMediaTap(page: Int, media: PageMedia) {
                                    if (filling != null) commitFilling(false)
                                    if (media.kind == Native.MEDIA_3D) model.open3D(page, media.index) else playback.tap(page, media)
                                }

                                // A GoTo3DView link (its page already shown): its model, at the view it names.
                                override fun onGoTo3D(link: Link) {
                                    if (filling != null) commitFilling(false)
                                    model.open3D(link.page, link.annot, link.viewKind, link.viewIndex, link.view)
                                }

                                // A layers link: its layers switch, the pages drawn again where they are.
                                override fun onSetOcgState(action: String) = model.applySetOcgState(action)

                                // A page link turns the page (PageView's); where it was is kept for a document's Back.
                                override fun onLinkJump(page: Int, offset: Float) = model.pushHistory(page, offset)

                                override fun onNamed(action: NamedAction) = commandNow(action)

                                override fun onRemote(target: GoToRTarget) = model.followRemote(target)
                            }
                            nextPageLabel = resources.getString(R.string.next_page)
                            previousPageLabel = resources.getString(R.string.previous_page)
                            shareLabel = resources.getString(R.string.share)
                            searchLabel = resources.getString(R.string.search)
                            pageLabel = { p, n -> resources.getString(R.string.page_of_count, p + 1, n) }
                            linkName = { l ->
                                when {
                                    l.kind == Link.SET_OCG_STATE -> resources.getString(R.string.layers)
                                    l.kind == Link.GOTO_3D -> l.view?.takeIf { it.isNotBlank() } ?: resources.getString(R.string.scene3d_open)
                                    l.kind == Link.NAMED -> when (l.named?.code) {
                                        Native.NAMED_NEXT_PAGE -> resources.getString(R.string.next_page)
                                        Native.NAMED_PREV_PAGE -> resources.getString(R.string.previous_page)
                                        Native.NAMED_PRINT -> resources.getString(R.string.print)
                                        Native.NAMED_GO_BACK -> resources.getString(R.string.back)
                                        else -> l.named?.name.orEmpty()
                                    }
                                    l.kind == Link.GOTOR -> l.remote?.file.orEmpty()
                                    l.kind == Link.SUBMIT_FORM -> l.submit?.url.orEmpty()
                                    l.kind == Link.LAUNCH -> l.uri ?: ""
                                    l.kind == Link.URI -> l.uri ?: resources.getString(R.string.script_open_link)
                                    l.kind == Link.GOTO && l.page >= 0 -> resources.getString(R.string.go_to_page_number, l.page + 1)
                                    else -> l.uri ?: l.named?.name ?: l.remote?.file ?: l.submit?.url ?: resources.getString(R.string.script_open_link)
                                }
                            }
                            fieldName = { f ->
                                val value = if (f.password || f.kind == Edit.FIELD_CHECKBOX || f.kind == Edit.FIELD_RADIO) "" else f.value
                                listOf(f.title, value).filter { it.isNotEmpty() }.joinToString(", ")
                            }
                            markLabels = arrayOf(resources.getString(R.string.highlight), resources.getString(R.string.underline), resources.getString(R.string.strike_through))
                            addNoteLabel = resources.getString(R.string.add_note)
                            noteIcon = ContextCompat.getDrawable(ctx, R.drawable.ic_r_note)?.mutate()
                            noteName = { noteName(it, resources) }
                            editTextLabel = resources.getString(R.string.edit_text)
                            videoLabel = resources.getString(R.string.media_video)
                            audioLabel = resources.getString(R.string.media_audio)
                            model3DLabel = resources.getString(R.string.scene3d_badge)
                            val open3D = resources.getString(R.string.scene3d_open)
                            mediaName = { m ->
                                val kind = if (m.kind == Native.MEDIA_3D) open3D else if (m.hasVideo) videoLabel else audioLabel
                                if (m.title.isEmpty()) kind else "$kind, ${m.title}"
                            }
                            stampActionLabels = arrayOf(R.string.stamps_turn_right, R.string.stamps_turn_left, R.string.move_left, R.string.move_right, R.string.stamps_move_up, R.string.stamps_move_down, R.string.stamps_bigger, R.string.stamps_smaller, R.string.stamps_delete).map(resources::getString).toTypedArray()
                            setPages(pages)
                            // A tab shown again: as it was left, its zoom too (1, and the left edge, otherwise).
                            goTo(model.page, model.offset, model.zoom, model.across)
                            view = this
                        }
                        // The clip playing, over its page's box: after the pages (drawn just after them, the
                        // same frame), under the editors; full screen, the black between it and the pages.
                        val overlay = MediaOverlay(ctx).apply { onSurface = playback::setSurface }
                        // The box a field is typed in, over the pages.
                        FrameLayout(ctx).apply {
                            addView(pv)
                            addView(MediaBackdrop(ctx))
                            addView(overlay)
                            // Full screen follows the window's size (a rotation keeps the surface: the activity isn't made again).
                            addOnLayoutChangeListener { _, l, t, r, b, ol, ot, or, ob ->
                                if (overlay.full && (r - l != or - ol || b - t != ob - ot)) overlay.fill(r - l, b - t)
                            }
                            addView(pv.fieldEditor)
                            addView(pv.boxEditor.apply { contentDescription = ctx.getString(R.string.text_box) })
                            addView(pv.paragraphEditor)
                        }
                    },
                    update = { frame ->
                        val v = frame.getChildAt(0) as PageView
                        v.padTop = top
                        v.padBottom = bottom + dockRoom
                        v.edgeTop = if (chrome || searching) top else if (notices > 0) statusTop + notices else 0
                        v.setColors(t.surround.toArgb(), t.border.toArgb(), pageHit.toArgb(), currentHit.toArgb(), selection.toArgb())
                        v.setHits(search.hits, search.current)
                        v.dim = if (dim) DIM_AMOUNT else 0f
                        v.fitPage = fitPage
                        v.markable = editable
                        v.tool = if (!editable) PageView.TOOL_NONE else when (mode) {
                            ON_DRAW -> tool
                            ON_NOTE -> PageView.TOOL_NOTE
                            ON_TEXT_BOX -> PageView.TOOL_TEXT
                            else -> PageView.TOOL_NONE
                        }
                        v.stickyMark = if (mode == ON_HIGHLIGHT && editable) markKind else 0
                        v.toolColor = SWATCHES[colour].color.toArgb()
                        v.toolWidth = if (mode == ON_TEXT_BOX) 1f else LINE
                        v.textBoxSize = boxSize
                        v.frameColor = accent
                        v.dangerColor = t.danger.toArgb()
                        v.selectedAnnot = annot
                        v.selectedStampName = annot?.takeIf { it.turnable }?.let { frame.context.getString(R.string.stamps_named, it.text.orEmpty().replace(" · ", ", ")) }
                        v.forms = editable
                        v.mediaEnabled = playback.enabled
                        v.mediaAccentColor = t.accent.toArgb()
                        v.playLabel = frame.context.getString(R.string.media_play)
                        v.pauseLabel = frame.context.getString(R.string.media_pause)
                        v.playAgainLabel = frame.context.getString(R.string.media_play_again)
                        v.models3DEnabled = model.models3DEnabled
                        v.fieldError = filling?.takeIf { it.turn == 0 }?.let { scripts.error(it.name) }
                        v.errorBackground = t.bgBase.toArgb()
                        if (v.errorIcon == null) v.errorIcon = ContextCompat.getDrawable(frame.context, R.drawable.ic_r_error)?.mutate()
                        v.setFieldColor(accent)
                        // Read here, a state AndroidView's update observes: a new colour tints them at once.
                        v.handleTint = accent
                        v.focusedField = focus
                        // Notes' markers in the theme's colour (its contrast fill), on or off, the open one kept.
                        v.noteFill = t.contrast.toArgb()
                        v.noteInk = t.onContrast.toArgb()
                        v.notesShown = showNotes
                        v.openNote = openNote?.let { (it.page.toLong() shl 32) or it.index.toLong() } ?: -1L
                        // The clip playing: a video's overlay on its box (the window's, full screen; the pages under
                        // the black held still and hidden from TalkBack), its badge left off; with its player let go
                        // (the reader left, memory short), the badge again until Play. Read here, states this update
                        // observes: it runs when they change, and does only what changed.
                        val back = frame.getChildAt(1)
                        val o = frame.getChildAt(2) as MediaOverlay
                        val c = playback.clip
                        val full = playback.fullscreen
                        v.activeMedia = if (c != null && !c.video) (c.page.toLong() shl 32) or (c.media.index.toLong() and 0xffffffffL) else -1L
                        v.activeMediaState = when {
                            c == null || c.video -> 0
                            playback.playing -> 1
                            playback.ended -> 2
                            else -> 0
                        }
                        if (c != null && c.video && (playback.live || full)) {
                            o.open(c.width, c.height, playback.turn)
                            v.shownMedia = (c.page.toLong() shl 32) or c.media.index.toLong()
                            if (full && !o.full) {
                                v.stopMotion()
                                v.detachAnchor()
                                back.visibility = View.VISIBLE
                                v.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
                                o.fill(frame.width, frame.height)
                            } else if (!full) {
                                if (o.full) o.unfill()
                                back.visibility = View.GONE
                                v.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
                                v.attachAnchor(c.page, c.media.rect, o)
                            }
                        } else {
                            v.detachAnchor()
                            v.shownMedia = -1L
                            o.close()
                            back.visibility = View.GONE
                            v.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
                        }
                    },
                    // The reader's view goes (another document, leaving): the clip stops before its surface goes. A
                    // tab's view goes with another tab shown, the tab staying: its sound plays on, its video (paused
                    // as it was hidden) waits for the next surface.
                    onRelease = { frame ->
                        if (onClose == null) playback.close() else playback.setSurface(null)
                        (frame.getChildAt(2) as MediaOverlay).onSurface = null
                        (frame.getChildAt(0) as PageView).detachAnchor()
                    },
                )
                // A note's bubble, by its marker (or under its words, before its marker is drawn). The
                // note is first brought into the view's upper part: the bubble under it and the keyboard
                // its words take fit below (a popup's window running under the keyboard is panned).
                var noteAnchor by remember { mutableStateOf<RectF?>(null) }
                LaunchedEffect(openNote) {
                    val n = openNote
                    val v = view
                    if (n == null || v == null) {
                        noteAnchor = null
                        return@LaunchedEffect
                    }
                    v.reveal(n.page, n.rect, (v.height * 0.68f).toInt())
                    withFrameNanos {}
                    noteAnchor = v.noteAnchor(n.page, n.index) ?: v.viewRect(n.page, n.rect)
                }
                openNote?.let { n ->
                    noteAnchor?.let { a -> if (model.isEditable && !readingOn) NoteBubble(model, n, a) }
                }
                if (readingOn) {
                    // Reading mode's image viewer, over everything: a figure or a tile tapped.
                    var viewing by remember { mutableStateOf<FlowView.Opened?>(null) }
                    val showPage: (Int, Float) -> Unit = { p, y ->
                        reading.set(false)
                        view?.goTo(p, y)
                    }
                    ReadingSurface(
                        reading, pages.doc, padTop = top, padBottom = bottom,
                        onPage = {
                            model.page = it
                            pageState.intValue = it
                            scripts.pageChanged(it)
                        },
                        onShowPage = showPage,
                        onUri = onUri,
                        onSettled = model::savePosition,
                        onOpenImage = { viewing = it },
                    )
                    viewing?.let { o ->
                        ImageViewer(pages.doc, o, name, onShowPage = { p, y ->
                            viewing = null
                            showPage(p, y)
                        }) { viewing = null }
                    }
                }
                // A page's 3D model, over everything: its badge or a GoTo3DView link tapped.
                val model3D by model.model3D.collectAsStateWithLifecycle()
                model3D?.let { o -> Model3DViewer(pages.doc, o, setTrim = { model.trim3D = it }, onClose = model::close3D) }
                // While reading, the bars in the reading theme.
                val scriptsNotice = scripts.notice
                if (chrome || searching || repaired || missing || unkept || scriptsNotice != null || offerPresent || readOnlyNotice) ReadingChrome(reading, window) {
                    Column(Modifier.fillMaxWidth().background(LocalTokens.current.bgBase)) {
                        Spacer(Modifier.windowInsetsTopHeight(WindowInsets.statusBarsIgnoringVisibility))
                        // The top bar stays while searching, as on iOS: the field floats under it, the steps over the bottom.
                        if (chrome || searching) {
                            // The contents' button where the dock's Pages isn't, or it shows the pane beside the pages.
                            // Undo always there while editing (never greyed: with nothing to undo it says so).
                            val undo = {
                                if (edits?.canUndo == true) model.undo() else showHint(R.string.nothing_to_undo)
                            }
                            TopBar(
                                name, edited = edits?.unsaved == true, leave, onUndo = undo.takeIf { editable && !readingOn },
                                // With the tab strip, the tab's speaker is the mute.
                                muted = playback.muted, onMute = if (strip == null && playback.enabled && hasMedia) playback::toggleMute else null,
                                onSearch = {
                                    // Pressed again, it closes the search, as the field's ✕.
                                    if (searching) {
                                        searching = false
                                        model.closeSearch()
                                    } else searching = true
                                },
                                onContents = if (readingOn) ({
                                    model.loadOutline()
                                    readingContents = true
                                }) else openContents.takeIf { edits == null || wide || book },
                                reading = {
                                    if (reflowable) {
                                        BookAaButton(bookStyle, wide || book, onChange = model::setBookStyle, onReset = model::resetBookStyle)
                                    } else {
                                        ReadingToggle(readingOn, toggleReading)
                                        if (readingOn) AaButton(reading.style, wide || book, reading::restyle)
                                    }
                                },
                                subtitle = if (readingOn) ({ ReadingSubtitle(pageState, count) }) else null,
                                onRename = { renaming = true },
                                strip = strip,
                                tools = if (!toolRow || readingOn) null else ({ labels ->
                                    ToolRow(
                                        mode, labels, markKind, markColour, tool, colour,
                                        onMode = { on ->
                                            mode = on
                                            focus = null
                                            model.deselect()
                                        },
                                        onMark = { kind, c ->
                                            markKind = kind
                                            markColour = c
                                            mode = ON_HIGHLIGHT
                                        },
                                        onDraw = { d, c ->
                                            tool = d
                                            colour = c
                                            mode = ON_DRAW
                                        },
                                        onSign = signHere,
                                    )
                                }),
                            ) { close ->
                                // In groups: where the file is | redo, go to page | (a wide window) add | save, copy, export |
                                // share, print | how the pages look. What doesn't apply isn't there (nothing greyed).
                                val act: (() -> Unit) -> () -> Unit = { f -> { close(); f() } }
                                // Where the file is, and (when something can) a way to show it there.
                                source?.let { src ->
                                    MenuCaption(R.drawable.ic_m_source, stringResource(R.string.from, src.place))
                                    src.open?.let { open -> MenuRow(R.drawable.ic_m_open_location, stringResource(R.string.open_location), onClick = act { runCatching { context.startActivity(open) } }) }
                                    MenuDivider()
                                }
                                // Redo while there's something to redo (Undo is in the bar).
                                if (edits?.canRedo == true) MenuRow(R.drawable.ic_m_redo, stringResource(R.string.redo), onClick = act { model.redo() })
                                if (tablet && !reflowable) MenuRow(R.drawable.ic_m_article, stringResource(R.string.reading_mode), checked = readingOn, onClick = act(toggleReading))
                                MenuRow(R.drawable.ic_m_go_to_page, stringResource(R.string.go_to_page), onClick = act { goTo = true })
                                MenuRow(R.drawable.ic_r_fullscreen, stringResource(R.string.present), onClick = act(present))
                                // A wide window has no dock: what its Add has (Note and Text box are in the row). Not
                                // while reading: they're the page view's.
                                if (toolRow && !readingOn) {
                                    MenuDivider()
                                    MenuRow(R.drawable.ic_m_image, stringResource(R.string.image), onClick = act { pickImage() })
                                    MenuRow(R.drawable.ic_m_stamp, stringResource(R.string.stamps), onClick = act { stampsOpen = true })
                                    MenuRow(R.drawable.ic_m_watermark, stringResource(R.string.watermark), onClick = act { stampFor = StampFor(picks.list()) })
                                    MenuRow(R.drawable.ic_m_scan, stringResource(R.string.scan_pages), onClick = act { scanIn() })
                                }
                                MenuDivider()
                                if (editable && edits?.unsaved == true) MenuRow(R.drawable.ic_m_save, stringResource(R.string.save), onClick = act { model.save() })
                                if (editable) MenuRow(R.drawable.ic_m_save_copy, stringResource(R.string.save_copy), onClick = act { model.askSaveCopy() })
                                if (model.canConvertToPdf) MenuRow(R.drawable.ic_m_export, stringResource(R.string.convert_to_pdf), onClick = act { model.askConvertToPdf() })
                                MenuRow(R.drawable.ic_m_export, stringResource(R.string.export_menu), onClick = act { model.askExport() })
                                if (editable) MenuRow(R.drawable.ic_m_reduce, stringResource(R.string.reduce_file_size), onClick = act { model.askReduce() })
                                MenuDivider()
                                MenuRow(R.drawable.ic_m_share, stringResource(R.string.share), onClick = act { onShare() })
                                // The original file goes to the printer (a scripted document's print copy); a password-protected one
                                // can't be previewed there. A non-PDF one is converted first.
                                if (printable) {
                                    MenuRow(R.drawable.ic_m_print, stringResource(R.string.print)) {
                                        close()
                                        print()
                                    }
                                }
                                // How the pages look: the page view's (reading has its own, in Aa).
                                if (!readingOn) {
                                    MenuDivider()
                                    // Names what it switches to.
                                    MenuRow(if (fitPage) R.drawable.ic_m_fit_width else R.drawable.ic_m_fit_page, stringResource(if (fitPage) R.string.fit_width else R.string.fit_page), onClick = act { model.setFitPage(!fitPage) })
                                    PageAppearanceMenuRow(model) { close(); pageAppearanceOpen = true }
                                    if (!pageTheme.isDark) MenuRow(R.drawable.ic_r_light_mode, stringResource(R.string.dim_pages), checked = dim, onClick = act { model.setDim(!dim) })
                                    // Notes' markers on the pages (highlights stay: they're the page's marks).
                                    MenuRow(R.drawable.ic_r_note, stringResource(R.string.show_notes), checked = showNotes, onClick = act { model.setShowNotes(!showNotes) })
                                }
                                if (tabLayout != null) {
                                    MenuDivider()
                                    MenuRow(R.drawable.ic_sidebar, stringResource(if (tabLayout.vertical) R.string.switch_horizontal_tabs else R.string.switch_vertical_tabs)) {
                                        close()
                                        onToggleVertical?.invoke()
                                    }
                                    if (tabLayout.vertical) {
                                        MenuRow(if (tabLayout.pinned) R.drawable.ic_chevron_up else R.drawable.ic_chevron_down, stringResource(if (tabLayout.pinned) R.string.collapse_tab_rail else R.string.expand_tab_rail)) {
                                            close()
                                            onTogglePin?.invoke()
                                        }
                                    }
                                }
                            }
                        }
                        if (chrome || searching) HorizontalDivider(color = t.border, thickness = 1.dp)
                        if (missing || unkept) Column(Modifier.onSizeChanged { noticesHeight = it.height }) {
                            if (unkept) {
                                JournalFailedBanner()
                                HorizontalDivider(color = t.border, thickness = 1.dp)
                            }
                            if (missing) {
                                FileMissingBanner(name, onSaveCopy = model::askSaveCopy)
                                HorizontalDivider(color = t.border, thickness = 1.dp)
                            }
                        }
                        if (repaired) {
                            RepairedBanner(onClose = model::closeRepaired)
                            HorizontalDivider(color = t.border, thickness = 1.dp)
                        }
                        if (readOnlyNotice) {
                            ReadOnlyBanner(model.formatName, onConvert = if (model.canConvertToPdf) model::askConvertToPdf else null, onClose = model::dismissReadOnly)
                            HorizontalDivider(color = t.border, thickness = 1.dp)
                        }
                        if (offerPresent) {
                            PresentBanner(onPresent = present, onClose = model::dismissPresentOffer)
                            HorizontalDivider(color = t.border, thickness = 1.dp)
                        }
                        if (scriptsNotice != null) {
                            ScriptsBanner(stringResource(scriptsNotice), onTurnOn = scripts::turnOn, onClose = { scripts.dismissed = true })
                            HorizontalDivider(color = t.border, thickness = 1.dp)
                        }
                    }
                }
                // Over the bottom: above the bar typed in (the field scrolled clear of both), else above the bars there.
                if (certified > 0 && focus != null) {
                    val lift = with(density) { (if (filling != null) max(ime, bottom) + fieldBar else bottom).toDp() } + if (filling != null) 8.dp else 80.dp
                    Box(Modifier.fillMaxSize().padding(bottom = lift, start = 16.dp, end = 16.dp), contentAlignment = Alignment.BottomCenter) {
                        CertifiedPill(certified, Modifier.onSizeChanged { pill = it.height })
                    }
                }
                val above = if (tabletop) Modifier.padding(bottom = 16.dp) else Modifier.windowInsetsPadding(WindowInsets.navigationBars).padding(bottom = 16.dp)
                val a = annot
                val f = filling
                val pe = para
                when {
                    f != null -> Box(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars)), contentAlignment = Alignment.BottomCenter) {
                        val move: (Int) -> Unit = { step -> tryCommit(3) { view?.nearField(f, step)?.let(fillNow) } }
                        val error = scripts.error(f.name)
                        FieldBar(
                            f, if (f.turn == 0) null else fillText, onValue = { v ->
                                val before = fillText.text
                                fillText = v
                                if (v.text != before) {
                                    scripts.clearError()
                                    scripts.keystroke(f, before, v.text) { shown -> if (fillText.text == v.text) fillText = TextFieldValue(shown, TextRange(shown.length)) }
                                }
                            },
                            hasPrev = view?.nearField(f, -1) != null, hasNext = view?.nearField(f, 1) != null,
                            onPrev = { move(-1) }, onNext = { move(1) }, onDone = { tryCommit(0) { commitFilling(false) } },
                            error = error,
                            // The field's scripts refused what's typed: put back as it was, and the field let go.
                            onCancel = if (error == null) null else ({
                                if (f.turn == 0) view?.revertEditing() else fillText = fieldText(f)
                                commitFilling(false)
                            }),
                            modifier = Modifier.onSizeChanged { fieldBar = it.height },
                        )
                    }
                    // A text box typed in with text selected: its colour, size and Delete, for the box, over the keyboard; under
                    // them, while its text can't be set, what's wrong (as the paragraph's bar says it), with Close.
                    boxTyping && (boxSelected || boxRefused) -> Column(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars)), verticalArrangement = Arrangement.Bottom, horizontalAlignment = Alignment.CenterHorizontally) {
                        boxTick
                        if (boxSelected) view?.textBoxStyle()?.let { (size, argb) ->
                            val c = Color(argb)
                            val open = Annot(0, 0, Edit.TEXT_BOX, Edit.RESTYLABLE, FloatArray(4), floatArrayOf(c.red, c.green, c.blue), 1f, size, null)
                            AnnotBar(
                                open, typing = true,
                                onColour = { i ->
                                    colour = i
                                    view?.restyleTextBox(null, SWATCHES[i].color.toArgb())
                                    boxTick++
                                },
                                onSize = { s ->
                                    boxSize = s
                                    view?.restyleTextBox(s, null)
                                    boxTick++
                                },
                                onEditText = {}, onDelete = { view?.discardTextBox() }, onClose = { view?.finishTextBox() }, modifier = Modifier.padding(8.dp),
                            )
                        }
                        if (boxRefused) TextBoxError(onClose = { view?.closeTextBox() })
                    }
                    pe != null -> Box(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars)), contentAlignment = Alignment.BottomCenter) {
                        ParagraphBar(
                            pe, onDone = ::finishPara, onFit = { pe.fit?.let { setPara(pe, Edit.FIT, it.first) } }, onOverlap = { setPara(pe, Edit.OVERLAP, 1f) }, onUndo = ::closePara,
                            onOneLine = {
                                val line = pe.block.lines[(pe.state?.line ?: 0).coerceIn(pe.block.lines.indices)]
                                closePara()
                                editTextAt(pe.block.page, line[0] + 1, (line[1] + line[3]) / 2, oneLine = true)
                            },
                            onSplit = { pe.block.lines.getOrNull(pe.state?.line ?: 0)?.let { retell(pe, Edit.SPLIT, it) } },
                            onJoin = { pe.next?.let { retell(pe, Edit.JOIN, it.lines[0]) } },
                            modifier = Modifier.onSizeChanged { paraBar = it.height },
                        )
                    }
                    // Search's pills, in thumb reach above the keyboard (or the navigation bar), as iOS's bar under the pages:
                    // what a replace did, the replace row while its chevron is open, then the count and the steps.
                    searching -> Box(
                        Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars)).padding(start = 16.dp, end = 16.dp, bottom = 8.dp),
                        contentAlignment = Alignment.BottomCenter,
                    ) {
                        Column(Modifier.widthIn(max = 640.dp).onSizeChanged { searchPills = it.height }, horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            replaceNotice?.let { n -> key(n.id) { ReplaceNoticePill(n, Modifier, onClose = model::dismissReplace) } }
                            if (search.query.isNotBlank()) {
                                if (replaceShown && editable) {
                                    ReplacePill(replacement, hits = search.hits.isNotEmpty(), replacing, Modifier.fillMaxWidth()) { all -> model.replace(all, replacement.text.toString()) }
                                }
                                SearchSteps(search, onStep = model::step, onList = { matches = true }, replaceShown = replaceShown, onReplaceToggle = if (editable) ({ replaceShown = !replaceShown }) else null)
                            }
                        }
                    }
                    closeUp != null && annot == null -> Box(Modifier.fillMaxSize().then(above).padding(horizontal = 8.dp), contentAlignment = Alignment.BottomCenter) {
                        CloseUpBar(onCloseUp = model::closeUpNow, onDismiss = model::dismissCloseUp, modifier = Modifier.widthIn(max = 640.dp).fillMaxWidth())
                    }
                    a != null -> Box(Modifier.fillMaxSize().then(above).padding(horizontal = 8.dp), contentAlignment = Alignment.BottomCenter) {
                        val box = a.kind == Edit.TEXT_BOX
                        AnnotBar(
                            a,
                            onColour = { i -> if (box) model.restyleTextBox(a, a.width, SWATCHES[i].color.let { c -> floatArrayOf(c.red, c.green, c.blue) }) else model.restyleAnnot(a, style(SWATCHES[i].color, a.width, a.opacity), null) },
                            onSize = { s ->
                                boxSize = s
                                model.restyleTextBox(a, s, a.color)
                            },
                            onEditText = { if (box) typeInBox(a, null) else wording = a },
                            onDelete = { model.deleteAnnot(a) }, onClose = model::deselect, modifier = Modifier,
                            stamp = stampInfo, onTurn = { model.turnStamp(a, 90f) }, onOpacity = { model.stampOpacity(a, it) },
                            // Said in the hint pill under the top bar, its time draining (as on iOS), clear of this bar.
                            onKeep = { model.keepStamp(a) { ok -> if (ok) showHint(R.string.stamps_saved) } },
                        )
                    }
                    mode == ON_DRAW && editable -> Box(Modifier.fillMaxSize().then(above).padding(horizontal = 8.dp), contentAlignment = Alignment.BottomCenter) {
                        DrawPill(tool, colour, canUndo = edits?.canUndo == true, onTool = { tool = it }, onColour = { colour = it }, onUndo = model::undo, onDone = { mode = ON_NONE }, modifier = Modifier)
                    }
                    else -> {
                        // The dock with the chrome, and while a tool is on (Highlight, a note's place).
                        if (editable && !toolRow && !readingOn && (chrome || mode != ON_NONE)) {
                            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.BottomCenter) {
                                Dock(
                                    mode, adding, onAdding = { adding = it }, onPages = openContents, onTool = { on ->
                                        // The dock's Highlight highlights (a wide window's ▾ may have picked another mark).
                                        if (on == ON_HIGHLIGHT) {
                                            markKind = Edit.HIGHLIGHT
                                            markColour = YELLOW
                                        }
                                        mode = on
                                        focus = null
                                        model.deselect()
                                    }, onSign = signHere, onImage = pickImage, onStamps = { stampsOpen = true }, onStamp = { stampFor = StampFor(picks.list()) }, onScan = scanIn,
                                    modifier = Modifier.background(t.bgBase).then(if (tabletop) Modifier else Modifier.windowInsetsPadding(WindowInsets.navigationBars)),
                                )
                            }
                        }
                        // Not beside the open Add menu; while reading the page is the bar's subtitle (as on iOS): no pill over the text.
                        if (chrome && !adding && !readingOn) PagePill(pageState, count, above.padding(bottom = dockGap)) { goTo = true }
                    }
                }
                // A tool's help, under the top bar for a moment.
                hint?.let { h -> Box(Modifier.fillMaxWidth().padding(top = with(density) { top.toDp() } + 12.dp, start = 16.dp, end = 16.dp), contentAlignment = Alignment.TopCenter) { ToolHint(stringResource(h), Modifier, hintTime) } }
                // After scanned pages were added: how many, and the way back (one step).
                added?.let { a -> AddedPill(a.count, above.padding(bottom = 56.dp + dockGap), onUndo = model::undoScans) }
                // A failed action, above the dock and the page pill, 16 in from the sides; not over a bar typed in or search's
                // pills (it's back once they go). In the Pages sheet while that's open.
                // The clip playing's controls in the same place, under the pill: a video's bar (at the window's foot, full
                // screen), a sound's pill.
                val failing = shownFailure != null && !(contents && !showPane) && f == null && pe == null && !boxTyping && !searching
                val clip = playback.clip?.takeIf { f == null && pe == null && !boxTyping && !searching }
                // The document's scripts paused, or a request of theirs refused: where the status pills sit, till it's closed.
                val scriptsPill = scripts.pillText()?.takeIf { f == null && pe == null && !boxTyping && !searching }
                if (failing || clip != null || scriptsPill != null) {
                    val at = if (playback.fullscreen) Modifier.windowInsetsPadding(WindowInsets.navigationBars).padding(bottom = 16.dp) else above.padding(bottom = 56.dp + dockGap)
                    Box(Modifier.fillMaxSize().then(at).padding(start = 16.dp, end = 16.dp), contentAlignment = Alignment.BottomCenter) {
                        Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            if (failing && shownFailure != null) ErrorPill(shownFailure.text, shownFailure.fix, shownFailure.onFix, shownFailure.onClose)
                            if (scriptsPill != null) ScriptsPill(scriptsPill, resume = scripts.paused, error = scripts.pillFailed, onResume = scripts::turnOn, onClose = scripts::closePill)
                            if (clip != null) {
                                if (clip.video) {
                                    LaunchedEffect(clip) { clipSpan = spanOf(clip.page) }
                                    // No wider than its page, under it (a phone's page, its margins in the bar's 16, leaves it as it was).
                                    val span = clipSpan.takeIf { !playback.fullscreen }
                                    val under = if (span == null) Modifier else with(density) {
                                        val sides = 16.dp.roundToPx()
                                        val w = view?.width ?: 0
                                        Modifier.fillMaxWidth().padding(start = max(0, span.first - sides).toDp(), end = max(0, w - span.last - sides).toDp())
                                    }
                                    Box(under, contentAlignment = Alignment.Center) {
                                        TransportBar(playback, onFullscreen = { setFullscreen(!playback.fullscreen) }, onClose = playback::close)
                                    }
                                } else {
                                    AudioPill(playback, onClose = playback::close)
                                }
                            }
                        }
                    }
                }
                // Search's field, floating under the top bar as iOS's (the pages don't move).
                if (searching) {
                    Box(Modifier.fillMaxWidth().padding(top = with(density) { top.toDp() } + 8.dp, start = 16.dp, end = 16.dp), contentAlignment = Alignment.TopCenter) {
                        key(searchKey) {
                            SearchField(search.query, focusField = searchKey == 0, Modifier.widthIn(max = 640.dp).fillMaxWidth(), onClose = {
                                searching = false
                                model.closeSearch()
                            }, onQuery = { model.search(it, pageState.intValue) }) { model.step(0) }
                        }
                    }
                }
            }
            if (tabletop) {
                Spacer(Modifier.height(with(density) { hinge!!.bounds.height.toDp() }))
                Box(Modifier.fillMaxWidth().weight(1f).background(t.bgBase)) {
                    Contents(model, pages, count, pageState, pageActions, picks, pagesNote, Modifier.fillMaxSize(), onGo = onGo)
                }
            }
        }
    }

    val settledLabel = stringResource(R.string.page_of_count, settledPage + 1, count)
    Box(Modifier.size(0.dp).semantics {
        liveRegion = LiveRegionMode.Polite
        contentDescription = settledLabel
    })

    // Presenting: over the reader, the whole window; leaving shows the page it reached.
    if (presenting) {
        Presentation(model, pages, pageState.intValue, keys, window, onPrint = print.takeIf { printable }, onUri = onUri) { p ->
            presenting = false
            view?.goTo(p)
        }
    }

    // A match stepped to clear of the field above and the pills (and keyboard) below.
    val fieldBottom = top + with(density) { (8.dp + PILL_ITEM + PILL_INSET * 2 + 8.dp).roundToPx() }
    val pillsTop = max(ime, bottom) + searchPills + with(density) { 16.dp.roundToPx() }
    LaunchedEffect(search.current, search.hits.size, pillsTop) {
        if (search.current >= 0 && !readingOn) view?.showHit(search.current, fieldBottom, pillsTop)
    }
    // While reading, the flow marks the matches and shows the current one.
    LaunchedEffect(search, readingOn, reading.flow) {
        val flow = reading.flow ?: return@LaunchedEffect
        val hit = search.hits.getOrNull(search.current)
        val onPage = if (hit == null) emptyList() else search.hits.filter { it.page == hit.page }.map { it.rects.copyOf(4) }
        flow.searchChanged(if (searching) search.query else "", hit?.let { it.page to it.rects.copyOf(4) }, onPage, reveal = hit != null)
    }
    LaunchedEffect(showPane, tabletop) {
        if (showPane || tabletop) model.loadOutline()
    }

    if (contents && !showPane) {
        ModalBottomSheet(onDismissRequest = { contents = false }, sheetState = rememberOpenSheet(), containerColor = t.bgBase, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
            Contents(model, pages, count, pageState, pageActions, picks, pagesNote, Modifier.height(520.dp), shownFailure) { p, y ->
                contents = false
                view?.goTo(p, y)
            }
        }
    }

    if (matches && search.hits.isNotEmpty()) {
        ModalBottomSheet(onDismissRequest = { matches = false }, sheetState = rememberOpenSheet(), containerColor = t.bgBase, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
            Matches(model, search) { i ->
                matches = false
                model.jump(i)
            }
        }
    }

    PageAppearanceHost(model, pageAppearanceOpen) { pageAppearanceOpen = false }

    noteAt?.let { at ->
        TextDialog(stringResource(R.string.note), "", null, onDismiss = { noteAt = null }) { text ->
            noteAt = null
            if (text.isNotBlank()) model.addNote(at[0].toInt(), at[1], at[2], text, style(SWATCHES[colour].color, LINE))
        }
    }
    wording?.let { a ->
        TextDialog(stringResource(if (a.kind == Edit.NOTE) R.string.note else R.string.text_box), a.text.orEmpty(), null, onDismiss = { wording = null }) { text ->
            wording = null
            model.restyleAnnot(a, style(Color(a.color[0], a.color[1], a.color[2]), a.width, a.opacity), text)
        }
    }
    ReaderLeaveDialogs(model, name, keptText, closing, fileChanged, leaveFailed, onBack)
    failureDetails?.let { d -> FailureDetailsDialog(d) { failureDetails = null } }
    if (stampsOpen) StampsSheet(model, pageState.intValue, onDismiss = { stampsOpen = false })
    stampFor?.let { at ->
        StampSheet(stampChoice, at.picked, onStamp = { list, text, place, c, size, opacity, done ->
            // {file}: the document's name (the core can't tell it for a file another app handed over).
            val filled = text.replace("{file}", name.removeSuffix(".pdf").removeSuffix(".PDF"))
            model.addStamp(list ?: (0 until count).toList(), filled, place, style(SWATCHES[c].color, size, opacity), done)
        }, onDismiss = { stampFor = null })
    }
    // Reduce file size: the copy's size is said in the sheet; Save copy… asks where (SAF), Share
    // hands the cache's copy to the share sheet, Replace original… asks first.
    val reduceSheet by model.reduce.collectAsStateWithLifecycle()
    val reducedFile by model.reduced.collectAsStateWithLifecycle()
    var replacingWithReduced by remember { mutableStateOf(false) }
    val saveReduced = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/pdf")) { u -> u?.let(model::saveReducedTo) }
    LaunchedEffect(reducedFile) {
        val u = reducedFile ?: return@LaunchedEffect
        model.sharedReduced()
        val send = Intent(Intent.ACTION_SEND).setType("application/pdf").putExtra(Intent.EXTRA_STREAM, u).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        runCatching { context.startActivity(Intent.createChooser(send, null)) }
    }
    reduceSheet?.let { r ->
        ReduceSheet(
            r,
            unsaved = edits?.unsaved == true,
            onLevel = model::setReduceLevel,
            onTarget = model::setReduceTarget,
            onShare = model::shareReduced,
            onSave = { saveReduced.launch(model.reduceName()) },
            onReplace = { replacingWithReduced = true },
            onDismiss = model::dismissReduce,
        )
        if (replacingWithReduced) {
            ReplaceWithReducedDialog(name, onReplace = {
                replacingWithReduced = false
                model.replaceWithReduced()
            }) { replacingWithReduced = false }
        }
    }
    exportSheet?.let { e ->
        ExportSheet(e, canConvertPdf = model.canConvertToPdf, onFormat = model::setExportFormat, onShare = model::exportToShare, onFiles = {
            when (e.format) {
                Native.EXPORT_PDF -> exportPdf
                Native.EXPORT_XLSX -> exportXlsx
                else -> exportDocx
            }.launch(model.exportName(e.format))
        }, onCancel = model::cancelExport, onDismiss = model::dismissExport)
    }

    // Leaving the reader puts the words typed in.
    SideEffect { model.onLeave = { commitFilling(false) } }
    // A picked text box's place in /Annots: the page under it is drawn without it while it's dragged.
    LaunchedEffect(annot) {
        val a = annot
        if (a != null && a.kind == Edit.TEXT_BOX) model.annotPlace(a) { i -> if (annot === a) view?.selectedPlace = i ?: -1 } else view?.selectedPlace = -1
    }
    // A text box typed in: above the keyboard, and its strip while text in it is selected.
    LaunchedEffect(boxTyping, boxSelected, boxRefused, ime) {
        if (boxTyping) view?.revealTextBox(max(ime, bottom) + with(density) { ((if (boxSelected) 72.dp else 8.dp) + (if (boxRefused) 64.dp else 0.dp)).roundToPx() })
    }
    LaunchedEffect(filling, ime, fieldBar, pill) {
        val f = filling ?: return@LaunchedEffect
        // The field typed in stays in view, above the keyboard, the bar over it and the pill.
        view?.reveal(f.page, f.rect, max(ime, bottom) + fieldBar + if (certified > 0) pill + with(density) { 8.dp.roundToPx() } else 0)
    }
    choosing?.let { f ->
        ChoiceSheet(f, onChoose = { i ->
            choosing = null
            if (!scripts.choose(f, i)) model.setFieldChoice(f, i)
        }, onText = { text ->
            choosing = null
            if (text != f.value) model.commitFieldText(f, text)
        }, onDismiss = { choosing = null })
    }
    // A script's alert or question, and a link or a reset it asked for, confirmed first.
    scripts.prompt?.let { q -> key(q) { ScriptDialog(scripts, q) } }
    scripts.ask?.let { a ->
        when (a) {
            is DocumentScripts.Ask.Submit -> SubmitConfirmDialog(scripts, a, onCancel = { scripts.cancelAsk(a) })
            else -> ScriptConfirm(a, onConfirm = { scripts.confirm(a, onUri) }, onCancel = { scripts.cancelAsk(a) })
        }
    }
    (remote as? ReaderModel.Remote.Pick)?.takeIf { !it.picking }?.let { r ->
        RemoteFileDialog(r.target.file, onPick = {
            model.pickingRemote()
            pickRemote.launch(FileNames.openDocumentMimeTypes())
        }, onDismiss = model::dismissRemote)
    }
    signing?.let { at ->
        val viewSignatures: (() -> Unit)? = if (signatureCount > 0) {
            {
                signing = null
                model.verifySignatures()
            }
        } else {
            null
        }
        SignSheet(signatures, onPlace = { sig ->
            signing = null
            model.sign(sig, at.page, at.rect, at.middle)
        }, onKeep = { sig ->
            signing = null
            model.keepSignature(sig, at.page, at.rect, at.middle)
        }, onForget = model::forgetSignature, onDismiss = { signing = null }, onViewSignatures = viewSignatures)
    }
    signatureCheck?.let { state ->
        SignatureDetailsSheet(state, onRetry = model::verifySignatures, onDismiss = model::closeSignatures)
    }

    fileLocked?.let { l ->
        PasswordPrompt(l.state, overPages = true, onCancel = {
            fileLocked = null
            picks.gap = -1
        }) { p -> insertFile(l.uri, l.after, p) }
    }
    if (goTo) {
        GoToPage(count, onDismiss = { goTo = false }) { p ->
            goTo = false
            if (readingOn) reading.flow?.show(p, 0f) else view?.goTo(p)
        }
    }
    if (readingContents && readingOn) {
        val outline by model.outline.collectAsStateWithLifecycle()
        ReadingChrome(reading, window, bars = false) {
            ReadingContents(outline, headings, pages.doc, onGo = { p, y ->
                readingContents = false
                reading.flow?.show(p, y)
            }, onLayers = model::applySetOcgState) { readingContents = false }
        }
    }
}

/** The page being read, over the pages; a tap opens Go to page. TalkBack hears "Page 3 of 15". */
@Composable
private fun PagePill(pageState: IntState, count: Int, modifier: Modifier, onClick: () -> Unit) {
    val t = LocalTokens.current
    val page = pageState.intValue
    val spoken = stringResource(R.string.page_of_count, page + 1, count)
    val action = stringResource(R.string.go_to_page)
    Box(Modifier.fillMaxSize().then(modifier), contentAlignment = Alignment.BottomCenter) {
        Surface(
            onClick = onClick,
            modifier = Modifier.semantics(mergeDescendants = true) {
                contentDescription = spoken
                onClick(label = action) { onClick(); true }
            },
            shape = CAPSULE,
            color = t.bgBase,
            border = BorderStroke(1.dp, t.border),
        ) {
            Text(
                stringResource(R.string.page_of, page + 1, count),
                Modifier.padding(horizontal = 12.dp, vertical = 6.dp).clearAndSetSemantics {},
                // Left to right in every language: in an RTL one "1 / 74" read as "74 / 1".
                style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum", textDirection = TextDirection.Ltr),
                color = t.text,
            )
        }
    }
}

/** Where a signature goes: a signature field's [rect] on [page], else the [middle] of what shows of it. */
private class SignAt(val page: Int, val rect: FloatArray?, val middle: FloatArray?)

/** How much black dims the pages when Dim pages is on. */
private const val DIM_AMOUNT = 0.4f

/** How long a tool's help shows as it comes on. */
private const val HINT_MS = 2500L

/** A failed action's error pill: what happened, the [fix] offered ([onFix]: what it does), and its Close. */
internal class Failure(val text: String, val fix: String?, val onClose: () -> Unit, val onFix: () -> Unit)

/** An error pill's Details: what failed ([title]), the engine's reason in its own words, and Try again when there's one. */
internal class FailureDetails(val title: String, val why: String, val onTryAgain: (() -> Unit)?)

/** Pages from [file] that couldn't be put in after page [after]: the engine's reason, [why]. */
private class FileFailed(val file: String, val why: String, val after: Int)

/** The export types (Export's files). */
private const val PDF = "application/pdf"
private const val DOCX = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
private const val XLSX = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"

/** The Stamp sheet showing, for the pages [picked] in the Pages sheet (null: none, so every page). */
private class StampFor(val picked: List<Int>?)

/** From this width the top bar's tools show their names (the row's width with them, and the bar's other buttons and title). */
private val ROW_LABELS = 1000.dp

/** The contents pane's width beside the pages in a wide window. */
private val PANE = 320.dp
private val ZOOM_IN = setOf(KeyEvent.KEYCODE_EQUALS, KeyEvent.KEYCODE_PLUS, KeyEvent.KEYCODE_NUMPAD_ADD)
private val ZOOM_OUT = setOf(KeyEvent.KEYCODE_MINUS, KeyEvent.KEYCODE_NUMPAD_SUBTRACT)

@Composable
private fun ReaderLeaveDialogs(
    model: ReaderModel,
    name: String,
    keptText: Boolean,
    closing: Boolean,
    fileChanged: Boolean,
    leaveFailed: Boolean?,
    onBack: () -> Unit,
) {
    if (keptText) KeptTextNotice(onDismiss = model::dismissKeptText)
    if (closing) SaveChanges(name, onAnswer = model::answerClose)
    if (fileChanged) FileChanged(name, onAnswer = model::answerFit)
    leaveFailed?.let { readOnly ->
        LeaveFailed(name, readOnly, onSaveCopy = {
            model.dismissLeaveFailed()
            model.askSaveCopy()
        }, onTryAgain = {
            model.dismissLeaveFailed()
            model.saveAndLeave(onBack)
        }, onLeave = {
            model.dismissLeaveFailed()
            onBack()
        }, onStay = model::dismissLeaveFailed)
    }
}

@Composable
private fun PageAppearanceMenuRow(model: ReaderModel, onOpen: () -> Unit) {
    val override by model.pageThemeOverride.collectAsStateWithLifecycle()
    val label = when (override) {
        null -> stringResource(R.string.page_appearance_use_default)
        PagePreset.ORIGINAL -> stringResource(R.string.page_appearance_original)
        PagePreset.SEPIA -> stringResource(R.string.page_appearance_sepia)
        PagePreset.SAGE -> stringResource(R.string.page_appearance_sage)
        PagePreset.DARK -> stringResource(R.string.page_appearance_dark)
        PagePreset.CUSTOM -> stringResource(R.string.page_appearance_custom)
    }
    MenuRow(R.drawable.ic_m_dim, stringResource(R.string.page_appearance) + ": " + label, onClick = onOpen)
}

@Composable
private fun PageAppearanceHost(model: ReaderModel, open: Boolean, onDismiss: () -> Unit) {
    val context = LocalContext.current
    // Follow app tracks the app's effective light/dark mode, not the raw OS setting.
    val appDark = AppAppearance.isDark(context, isSystemInDarkTheme())
    LaunchedEffect(appDark) { model.setAppDark(appDark) }
    if (!open) return
    val override by model.pageThemeOverride.collectAsStateWithLifecycle()
    val theme by model.pageTheme.collectAsStateWithLifecycle()
    PageAppearanceSheet(
        current = override,
        defaultPaper = PageThemePrefs.get(context).defaultTheme(appDark).paperArgb,
        onDismiss = onDismiss,
        onPick = { model.setPagePreset(it) },
        onChangeColours = {
            onDismiss()
            context.startActivity(
                Intent(context, SettingsActivity::class.java)
                    .putExtra(SettingsActivity.EXTRA_REVEAL_CUSTOM_COLOURS, true)
                    .putExtra(SettingsActivity.EXTRA_ANY_CUSTOM, theme.isCustom),
            )
        },
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun PageAppearanceSheet(
    current: PagePreset?,
    defaultPaper: Int,
    onDismiss: () -> Unit,
    onPick: (PagePreset?) -> Unit,
    onChangeColours: () -> Unit,
) {
    val t = LocalTokens.current
    val prefs = PageThemePrefs.get(LocalContext.current)
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, scrimColor = Color.Transparent, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        Column(Modifier.fillMaxWidth().padding(horizontal = 20.dp).padding(bottom = 20.dp).selectableGroup()) {
            PageAppearanceRow(stringResource(R.string.page_appearance_use_default), defaultPaper, selected = current == null) { onPick(null) }
            HorizontalDivider(Modifier.padding(vertical = 8.dp), thickness = 1.dp, color = t.border)
            for (preset in PagePreset.entries) {
                val name = when (preset) {
                    PagePreset.ORIGINAL -> stringResource(R.string.page_appearance_original)
                    PagePreset.SEPIA -> stringResource(R.string.page_appearance_sepia)
                    PagePreset.SAGE -> stringResource(R.string.page_appearance_sage)
                    PagePreset.DARK -> stringResource(R.string.page_appearance_dark)
                    PagePreset.CUSTOM -> stringResource(R.string.page_appearance_custom)
                }
                val paper = preset.resolve(prefs.paper, prefs.ink, prefs.keepImages).paperArgb
                PageAppearanceRow(name, paper, selected = current == preset) { onPick(preset) }
            }
            HorizontalDivider(Modifier.padding(vertical = 8.dp), thickness = 1.dp, color = t.border)
            Row(
                Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(role = Role.Button) { onChangeColours() },
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(stringResource(R.string.page_appearance_change_colours), Modifier.weight(1f).padding(vertical = 12.dp), style = MaterialTheme.typography.labelLarge, color = t.text)
            }
        }
    }
}

@Composable
private fun PageAppearanceRow(label: String, paper: Int, selected: Boolean, onClick: () -> Unit) {
    val t = LocalTokens.current
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp).selectable(selected = selected, role = Role.RadioButton, onClick = onClick),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Box(Modifier.size(18.dp).clip(CircleShape).background(Color(paper)).border(1.dp, t.borderStrong, CircleShape))
        Text(label, Modifier.weight(1f).padding(vertical = 12.dp), style = MaterialTheme.typography.labelLarge, color = t.text)
        if (selected) Icon(painterResource(R.drawable.ic_m_check), null, Modifier.size(22.dp), tint = t.text)
    }
}

@Composable
internal fun BarIcon(icon: Int, label: String, onClick: () -> Unit) {
    IconButton(onClick = onClick) { Icon(painterResource(icon), label, Modifier.size(22.dp), tint = LocalTokens.current.icon) }
}

@Composable
private fun TopBar(name: String, edited: Boolean, onBack: () -> Unit, onUndo: (() -> Unit)?, muted: Boolean = false, onMute: (() -> Unit)? = null, onSearch: () -> Unit, onContents: (() -> Unit)?, reading: @Composable () -> Unit = {}, subtitle: (@Composable () -> Unit)? = null, tools: (@Composable (labels: Boolean) -> Unit)? = null, onRename: (() -> Unit)? = null, strip: (@Composable () -> Unit)? = null, menu: @Composable (close: () -> Unit) -> Unit) {
    val t = LocalTokens.current
    var more by remember { mutableStateOf(false) }
    // The name tapped or long-pressed: Rename.
    var nameMenu by remember { mutableStateOf(false) }
    // The tools' names beside their icons where the bar has the room (the pane beside it takes some).
    BoxWithConstraints(Modifier.fillMaxWidth()) {
    val labels = maxWidth >= ROW_LABELS
    val under = titleUnder()
    val title: @Composable (Modifier) -> Unit = { m ->
        Column(m) {
            Box {
                val rename = stringResource(R.string.rename)
                val press = if (onRename == null) Modifier else Modifier.combinedClickable(onClickLabel = rename, onLongClickLabel = rename, onLongClick = { nameMenu = true }) { nameMenu = true }
                Row(press, verticalAlignment = Alignment.CenterVertically) {
                    Text(name, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.titleMedium, color = t.text, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                    // Unsaved edits: a dot after the name until they're saved.
                    if (edited) EditedDot()
                }
                if (onRename != null) {
                    Menu(nameMenu, onDismissRequest = { nameMenu = false }) {
                        MenuRow(R.drawable.ic_pen, rename) {
                            nameMenu = false
                            onRename()
                        }
                    }
                }
            }
            subtitle?.invoke()
        }
    }
    Column(Modifier.fillMaxWidth().height(LocalBar.current)) {
    Row(Modifier.fillMaxWidth().height(LocalBarRow.current).padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        BarIcon(R.drawable.ic_arrow_left, stringResource(R.string.back), onBack)
        if (under) Spacer(Modifier.weight(1f)) else title(Modifier.weight(1f).padding(horizontal = 4.dp))
        if (tools != null) {
            tools(labels)
            Spacer(Modifier.width(8.dp))
        }
        reading()
        if (onUndo != null) BarIcon(R.drawable.ic_undo, stringResource(R.string.undo), onUndo)
        if (onMute != null) BarIcon(if (muted) R.drawable.ic_r_volume_off else R.drawable.ic_r_volume_up, stringResource(if (muted) R.string.media_unmute else R.string.media_mute), onMute)
        BarIcon(R.drawable.ic_search, stringResource(R.string.search), onSearch)
        if (onContents != null) BarIcon(R.drawable.ic_sidebar, stringResource(R.string.contents), onContents)
        Box {
            BarIcon(R.drawable.ic_more, stringResource(R.string.more)) { more = true }
            Menu(more, onDismissRequest = { more = false }) {
                menu { more = false }
            }
        }
    }
    if (under) title(Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, bottom = 8.dp))
    // A tablet's tabs, the bar above where it was.
    strip?.invoke()
    }
    }
}

/**
 * Search's field, floating under the top bar as iOS's: a pill with the search icon, what's typed (found as it's typed;
 * the keyboard's Search goes to the first match and puts the keyboard away) and ✕, which closes the search.
 */
@Composable
private fun SearchField(query: String, focusField: Boolean, modifier: Modifier, onClose: () -> Unit, onQuery: (String) -> Unit, onSubmit: () -> Unit) {
    val t = LocalTokens.current
    val focus = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current
    val text = rememberTextFieldState(query)
    // Opened to type, the field takes the keyboard; opened from a selection's Search, the query is there already.
    LaunchedEffect(Unit) { if (focusField) focus.requestFocus() }
    LaunchedEffect(text) {
        snapshotFlow { text.text.toString() }.drop(1).collect(onQuery)
    }
    val hint = stringResource(R.string.search_hint)
    Pill(modifier) {
        Box(Modifier.size(PILL_ITEM), contentAlignment = Alignment.Center) { Icon(painterResource(R.drawable.ic_search), null, Modifier.size(22.dp), tint = t.icon) }
        BasicTextField(
            state = text,
            modifier = Modifier.weight(1f).focusRequester(focus),
            lineLimits = TextFieldLineLimits.SingleLine,
            textStyle = MaterialTheme.typography.bodyLarge.copy(color = t.text),
            cursorBrush = SolidColor(t.accent),
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
            onKeyboardAction = {
                keyboard?.hide()
                onSubmit()
            },
            decorator = { field ->
                Box(contentAlignment = Alignment.CenterStart) {
                    if (text.text.isEmpty()) Text(hint, style = MaterialTheme.typography.bodyLarge, color = t.textMuted)
                    field()
                }
            },
        )
        BarIcon(R.drawable.ic_close, stringResource(R.string.close_search), onClose)
    }
}

/**
 * Search's steps, over the bottom in thumb reach as iOS's bar: the replace row's chevron (where the document can be edited),
 * the count with the match's page (it opens the list of matches), and previous and next once there's something to step
 * through. As wide as what it holds.
 */
@Composable
private fun SearchSteps(search: ReaderModel.Search, onStep: (Int) -> Unit, onList: () -> Unit, replaceShown: Boolean, onReplaceToggle: (() -> Unit)?) {
    val t = LocalTokens.current
    Pill {
        onReplaceToggle?.let { BarIcon(if (replaceShown) R.drawable.ic_chevron_down else R.drawable.ic_r_chevron_right, stringResource(R.string.replace_toggle), it) }
        val status = when {
            // The current match's page beside the count (the mockup: a page number by each hit).
            search.hits.isNotEmpty() -> stringResource(R.string.match_count, search.current + 1, search.hits.size) +
                (search.hits.getOrNull(search.current)?.let { " · " + stringResource(R.string.page, it.page + 1) } ?: "")
            search.done -> stringResource(R.string.no_matches)
            else -> stringResource(R.string.searching)
        }
        // With matches, the count opens the list of them with their context.
        val listLabel = stringResource(R.string.show_matches)
        val open = if (search.hits.isNotEmpty()) Modifier.clip(CAPSULE).clickable(onClickLabel = listLabel, role = Role.Button, onClick = onList) else Modifier
        // A live region: a screen reader hears the count change ("3 of 12", "No matches").
        Box(open.fillMaxHeight().semantics { liveRegion = LiveRegionMode.Polite }.padding(horizontal = 12.dp), contentAlignment = Alignment.Center) {
            Text(status, style = MaterialTheme.typography.bodyMedium.copy(fontFeatureSettings = "tnum"), color = t.textMuted, maxLines = 1)
        }
        // No greyed-out arrows: they show once there's something to step through.
        if (search.hits.isNotEmpty()) {
            BarIcon(R.drawable.ic_chevron_up, stringResource(R.string.previous_match)) { onStep(-1) }
            BarIcon(R.drawable.ic_chevron_down, stringResource(R.string.next_match)) { onStep(1) }
        }
    }
}

/**
 * The replace row, over the steps while its chevron is open: the text matches become, and once there's a match, Replace
 * and Replace all at its end, the app's neutral buttons as the pill's concentric items.
 */
@Composable
private fun ReplacePill(text: TextFieldState, hits: Boolean, replacing: Boolean?, modifier: Modifier, onReplace: (Boolean) -> Unit) {
    val t = LocalTokens.current
    val hint = stringResource(R.string.replace_with)
    Pill(modifier) {
        BasicTextField(
            state = text,
            modifier = Modifier.weight(1f).padding(horizontal = 12.dp).semantics { contentDescription = hint },
            lineLimits = TextFieldLineLimits.SingleLine,
            textStyle = MaterialTheme.typography.bodyLarge.copy(color = t.text),
            cursorBrush = SolidColor(t.accent),
            decorator = { field ->
                Box(contentAlignment = Alignment.CenterStart) {
                    if (text.text.isEmpty()) Text(hint, style = MaterialTheme.typography.bodyLarge, color = t.textMuted)
                    field()
                }
            },
        )
        // No greyed-out buttons: they show once there's a match. A second press waits for the first.
        if (hits) {
            PillNeutral(stringResource(R.string.replace_match), { if (replacing == null) onReplace(false) })
            Spacer(Modifier.width(PILL_INSET))
            PillNeutral(stringResource(R.string.replace_all), { if (replacing == null) onReplace(true) })
        }
    }
}
@Composable
private fun Contents(model: ReaderModel, pages: Pages, count: Int, current: IntState, actions: PageActions?, picks: PagePicks, note: String?, modifier: Modifier, failed: Failure? = null, onGo: (Int, Float) -> Unit) {
    val t = LocalTokens.current
    val outline by model.outline.collectAsStateWithLifecycle()
    val hasLayers by model.hasLayers.collectAsStateWithLifecycle()
    var chosen by rememberSaveable { mutableIntStateOf(0) }
    // A document without layers opened while Layers was the tab: Pages, for good (not while it's still unknown).
    LaunchedEffect(hasLayers) { if (hasLayers == false && chosen == 3) chosen = 0 }
    val tab = if (chosen == 3 && hasLayers != true) 0 else chosen
    Column(Modifier.fillMaxWidth().then(modifier).windowInsetsPadding(WindowInsets.navigationBars)) {
        val items = outline
        // Pages, Contents (with an outline), Layers (with layers) and Notes: tab 0, 1, 3 and 2.
        val tabs = listOfNotNull(0 to R.string.pages, (1 to R.string.outline).takeIf { !items.isNullOrEmpty() }, (3 to R.string.layers).takeIf { hasLayers == true }, 2 to R.string.notes)
        SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)) {
            tabs.forEachIndexed { i, (id, label) ->
                SegmentedButton(
                    selected = tab == id,
                    onClick = { chosen = id },
                    shape = SegmentedButtonDefaults.itemShape(i, tabs.size, MaterialTheme.shapes.small),
                    icon = {},
                    colors = SegmentedButtonDefaults.colors(activeContainerColor = t.layer03, activeContentColor = t.text, inactiveContainerColor = t.bgBase, inactiveContentColor = t.textMuted, activeBorderColor = t.border, inactiveBorderColor = t.border),
                ) { Text(stringResource(label)) }
            }
        }
        if (tab == 2) {
            NotesList(model, Modifier.weight(1f)) { n ->
                onGo(n.page, max(0f, n.rect[1] - 60f))
                if (model.isEditable) model.openNote(n)
            }
        } else if (tab == 3) {
            LayersList(model, Modifier.weight(1f))
        } else if (tab == 1 && !items.isNullOrEmpty()) {
            // A section's pages picked go to the Pages tab, where the bar acts on them (editing only).
            Outline(items, count, onGo, onLayers = model::applySetOcgState, onSelect = if (actions == null) null else { range ->
                picks.start(range.toSet())
                chosen = 0
            })
        } else {
            Thumbnails(pages, count, current, actions, picks, note, failed) { onGo(it, 0f) }
        }
    }
}

/**
 * The pages as thumbnails; a tap goes to one (the page in view, ringed, is where an insert goes).
 * While editing ([actions]): a long press starts Select mode with that page picked (Material), or
 * picks it too, and held, drags the picked pages to another place; Select does the same with none
 * picked. The bar under the grid acts on the picks; the header says how many, with Select all and
 * Done. The header's + puts a blank or scanned page after the last picked page, else the page in
 * view, a line in that gap while its menu or the scanner is open. [note] says for a moment what
 * happened (in the title's place, so nothing moves).
 */
@Composable
private fun Thumbnails(pages: Pages, count: Int, current: IntState, actions: PageActions?, picks: PagePicks, note: String?, failed: Failure?, onGo: (Int) -> Unit) {
    val t = LocalTokens.current
    // Pages picked as it shows (an outline section's): the first of them in view, not the page read.
    val startAt = remember { picks.list()?.first() }
    val startPage = remember { current.intValue }
    val grid = rememberLazyGridState(initialFirstVisibleItemIndex = maxOf(0, (startAt ?: current.intValue) - 3))
    // Bumped when a preview lands (not a tile): each cell reads it, so a page edited (its preview
    // stale, redrawn) shows its new one when it lands, not only a page that had none.
    var landed by remember { mutableIntStateOf(0) }
    // A page being dragged to another place (the picked ones with it): which, and how far it's gone.
    var dragging by remember { mutableIntStateOf(-1) }
    var moved by remember { mutableStateOf(Offset.Zero) }
    // The + 's menu is open (its gap is picks.gap).
    var inserting by remember { mutableStateOf(false) }
    val view = LocalView.current
    val selectLabel = stringResource(R.string.select)
    // Back leaves Select mode, its picks with it, before it closes the sheet.
    BackHandler(enabled = picks.on) { picks.end() }
    DisposableEffect(pages) {
        val l: () -> Unit = { landed++ }
        pages.addPreviewListener(l)
        onDispose {
            pages.removePreviewListener(l)
            pages.wantExtra(emptyList())
        }
    }
    // The page being read stays in view (beside the pages, the pane follows the reading): moved to
    // at once, only when it's out of sight, and checked again when the pane's size changes (a
    // posture or a resize changes its columns). Shown for picked pages, it follows once the page changes.
    LaunchedEffect(grid) {
        snapshotFlow { current.intValue to grid.layoutInfo.viewportSize }.collect { (c, _) ->
            val shown = grid.layoutInfo.visibleItemsInfo
            if (startAt != null && c == startPage) return@collect
            if (dragging < 0 && shown.isNotEmpty() && (c < shown.first().index || c > shown.last().index)) grid.scrollToItem(c)
        }
    }
    LaunchedEffect(grid) {
        snapshotFlow { grid.layoutInfo.visibleItemsInfo.map { it.index } }.collect { shown ->
            if (shown.isEmpty()) return@collect
            val ahead = (shown.last() + 1..minOf(pages.doc.pageCount - 1, shown.last() + 9))
            pages.wantExtra((shown + ahead).map { TileKey(it, 0, -1, -1, pages.pageTheme.bits) })
        }
    }
    // A long press (or a screen reader's): Select mode with this page picked, or this page picked too.
    val pick: (Int) -> Unit = { i -> if (!picks.on) picks.start(setOf(i)) else picks.picked += i }
    Column(Modifier.fillMaxSize()) {
        if (actions != null) {
            Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(start = 4.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                val after = picks.after(current.intValue)
                val insertName = stringResource(R.string.insert_after_page, after + 1)
                Box {
                    BarIcon(R.drawable.ic_r_add, insertName) {
                        picks.gap = after
                        inserting = true
                    }
                    Menu(inserting, onDismissRequest = {
                        inserting = false
                        picks.gap = -1
                    }) {
                        Text(stringResource(R.string.insert_after_page, picks.gap + 1), Modifier.padding(horizontal = 12.dp, vertical = 8.dp).semantics { heading() }, style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"), color = t.textMuted)
                        MenuRow(R.drawable.ic_r_blank_page, stringResource(R.string.blank_page)) {
                            inserting = false
                            actions.insertBlank(picks.gap)
                            picks.gap = -1
                        }
                        // The line stays until the file's pages are in (or it's let go), as the scanner's.
                        MenuRow(R.drawable.ic_r_file_open, stringResource(R.string.insert_file)) {
                            inserting = false
                            actions.insertFile(picks.gap)
                        }
                        // The line stays until the scanner's pages are in (or it's closed).
                        MenuRow(R.drawable.ic_m_scan, stringResource(R.string.scan_pages)) {
                            inserting = false
                            actions.scan(picks.gap)
                        }
                    }
                }
                val n = picks.picked.size
                val title = note ?: when {
                    !picks.on -> stringResource(R.string.pages)
                    n == 0 -> stringResource(R.string.select_pages)
                    else -> pluralStringResource(R.plurals.page_count, n, n)
                }
                Text(title, Modifier.weight(1f).padding(start = 4.dp).semantics { liveRegion = LiveRegionMode.Polite }, style = MaterialTheme.typography.titleMedium.copy(fontFeatureSettings = "tnum"), color = t.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
                // Not once every page is picked (hidden, not greyed).
                if (picks.on && n < count) {
                    TextButton(onClick = { picks.picked = (0 until count).toSet() }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.select_all), color = t.text) }
                }
                TextButton(onClick = { if (picks.on) picks.end() else picks.start(emptySet()) }, shape = MaterialTheme.shapes.small) {
                    Text(stringResource(if (picks.on) R.string.done else R.string.select), color = t.text)
                }
            }
        }
        LazyVerticalGrid(
            GridCells.Adaptive(104.dp),
            Modifier.weight(1f).fillMaxWidth(),
            state = grid,
            contentPadding = PaddingValues(16.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            items(count) { i ->
                val size = pages.doc.pageSizes.getOrNull(i) ?: return@items
                // Only the cells whose highlight changes recompose when the page does.
                val here by remember(i) { derivedStateOf { current.intValue == i } }
                val picked = picks.on && i in picks.picked
                val pageName = stringResource(R.string.page_of_count, i + 1, count)
                val drag = if (actions == null) Modifier else Modifier.pointerInput(i, count) {
                    detectDragGesturesAfterLongPress(
                        onDragStart = {
                            pick(i)
                            dragging = i
                            moved = Offset.Zero
                            Feedback.haptic(view, HapticFeedbackConstants.LONG_PRESS)
                        },
                        onDragEnd = {
                            // The page under the dragged one's middle: the picked pages go to its place, together.
                            val items = grid.layoutInfo.visibleItemsInfo
                            val from = items.firstOrNull { it.index == i }
                            if (from != null) {
                                val c = Offset(from.offset.x + from.size.width / 2f, from.offset.y + from.size.height / 2f) + moved
                                val to = items.firstOrNull { c.x >= it.offset.x && c.x < it.offset.x + it.size.width + 12.dp.toPx() && c.y >= it.offset.y && c.y < it.offset.y + it.size.height + 16.dp.toPx() }?.index
                                val moving = picks.picked.sorted()
                                val order = if (to == null || to == i) null else movedOrder(count, moving, i, to)
                                if (order != null) {
                                    actions.reorder(order)
                                    // Still picked, where they went.
                                    picks.picked = moving.map(order::indexOf).toSet()
                                    Feedback.dropped(view)
                                }
                            }
                            dragging = -1
                            moved = Offset.Zero
                        },
                        onDragCancel = {
                            dragging = -1
                            moved = Offset.Zero
                        },
                    ) { change, d ->
                        change.consume()
                        moved += d
                    }
                }
                Column(
                    Modifier.zIndex(if (dragging == i) 1f else 0f).graphicsLayer {
                        if (dragging == i) {
                            translationX = moved.x
                            translationY = moved.y
                        }
                    }.then(drag).then(
                        // Named "Page 3 of 12" (its number under it isn't read again); picking, a check box.
                        if (picks.on) Modifier.toggleable(picked, role = Role.Checkbox) { picks.picked = if (i in picks.picked) picks.picked - i else picks.picked + i } else Modifier.clickable(role = Role.Button) { onGo(i) },
                    ).semantics {
                        contentDescription = pageName
                        // A screen reader's long press does what a finger's does (the drag is the sheet's Move, by touch).
                        if (actions != null && !picked) {
                            onLongClick(selectLabel) {
                                pick(i)
                                true
                            }
                        }
                    },
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    // Read the preview and its paper together when a preview lands or the theme changes.
                    val bmp = landed.let { pages.preview(i) }
                    Box(
                        Modifier.fillMaxWidth().aspectRatio(size.width / size.height).background(Color(pages.paperColor))
                            .border(if (here || picked) 2.dp else 1.dp, if (picked) t.accent else if (here) t.active else t.border)
                            .drawWithContent {
                                drawContent()
                                // The gap an insert goes into: a line in the text colour after this page (its end side).
                                if (picks.gap == i) {
                                    val box = this.size
                                    val x = if (layoutDirection == LayoutDirection.Ltr) box.width + 6.dp.toPx() else -6.dp.toPx()
                                    drawLine(t.text, Offset(x, -4.dp.toPx()), Offset(x, box.height + 4.dp.toPx()), strokeWidth = 3.dp.toPx(), cap = StrokeCap.Round)
                                }
                            },
                    ) {
                        bmp?.let { b -> Image(remember(b) { b.asImageBitmap() }, null, Modifier.fillMaxSize(), contentScale = ContentScale.FillBounds) }
                        // Selecting: each page's check, filled in the accent when it's picked.
                        if (picks.on) {
                            Box(
                                Modifier.align(Alignment.BottomEnd).padding(6.dp).size(22.dp).clip(CircleShape)
                                    .background(if (picked) t.accent else Color.White.copy(alpha = 0.85f)).border(1.dp, if (picked) t.accent else t.borderStrong, CircleShape),
                                contentAlignment = Alignment.Center,
                            ) {
                                if (picked) Icon(painterResource(R.drawable.ic_r_check), null, Modifier.size(15.dp), tint = t.onAccent)
                            }
                        }
                        // Dragging several: how many go with it.
                        if (dragging == i && picks.picked.size > 1) {
                            Box(Modifier.align(Alignment.TopStart).padding(6.dp).heightIn(min = 22.dp).clip(RoundedCornerShape(11.dp)).background(t.accent).padding(horizontal = 7.dp), contentAlignment = Alignment.Center) {
                                Text("${picks.picked.size}", style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"), color = t.onAccent)
                            }
                        }
                    }
                    Spacer(Modifier.height(6.dp))
                    Text("${i + 1}", Modifier.clearAndSetSemantics {}, style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"), color = if (here || picked) t.text else t.textMuted)
                }
            }
        }
        // A failed action (Extract's save), over the bar it came from, until it's closed or fixed.
        failed?.let { ErrorPill(it.text, it.fix, it.onFix, it.onClose, Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
        val a = actions
        if (a != null && picks.on && picks.picked.isNotEmpty()) {
            val list = picks.picked.sorted()
            PageBar(
                all = list.size >= count,
                onRotate = { a.rotate(list, 90) },
                onExtract = { a.extract(list) },
                onDelete = {
                    a.delete(list)
                    picks.picked = emptySet()
                },
                onRotateLeft = { a.rotate(list, -90) },
                onDuplicate = {
                    // The picks were of the pages before the copies went in.
                    picks.picked = emptySet()
                    a.duplicate(list)
                },
            )
        }
    }
}

/** A search's matches, a row each: its page and the words around it, the match in bold; the current one marked. */
@Composable
private fun Matches(model: ReaderModel, search: ReaderModel.Search, onGo: (Int) -> Unit) {
    val t = LocalTokens.current
    val list = rememberLazyListState(initialFirstVisibleItemIndex = maxOf(0, search.current - 2))
    Column(Modifier.fillMaxWidth().height(520.dp).windowInsetsPadding(WindowInsets.navigationBars)) {
        Text(stringResource(R.string.matches), Modifier.padding(start = 20.dp, top = 4.dp, bottom = 8.dp).semantics { heading() }, style = MaterialTheme.typography.titleMedium, color = t.text)
        LazyColumn(Modifier.fillMaxSize(), state = list) {
            items(search.hits.size) { i ->
                val hit = search.hits[i]
                val snippet by produceState<Snippet?>(null, hit) { value = model.snippet(hit) }
                val here = i == search.current
                Column(
                    Modifier.fillMaxWidth().background(if (here) t.layer02 else Color.Transparent).clickable(role = Role.Button) { onGo(i) }.padding(horizontal = 20.dp, vertical = 10.dp),
                ) {
                    Text(stringResource(R.string.page, hit.page + 1), style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"), color = if (here) t.text else t.textMuted)
                    val s = snippet
                    // Its line is there from the first frame, filled when the words land: rows never move.
                    Text(
                        if (s == null) AnnotatedString(" ") else buildAnnotatedString {
                            append(s.before)
                            withStyle(SpanStyle(fontWeight = FontWeight.Bold, color = t.text)) { append(s.match) }
                            append(s.after)
                        },
                        style = MaterialTheme.typography.bodyMedium,
                        color = t.textMuted,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

/**
 * The document's outline, a row each, indented by depth; a tap goes to its page. An entry that
 * switches layers ([OutlineItem.ocgActionJson], [onLayers]) switches them, then goes to its page if it
 * has one. A long press offers Go to page and, while editing ([onSelect]), Select pages: its section,
 * from its page to the page before the next entry at its depth or above (else the last page), picked
 * for the Pages tab's bar.
 */
@Composable
private fun Outline(items: List<OutlineItem>, count: Int, onGo: (Int, Float) -> Unit, onLayers: (String) -> Unit, onSelect: ((IntRange) -> Unit)?) {
    val t = LocalTokens.current
    val rows = remember(items) {
        val out = ArrayList<Pair<Int, OutlineItem>>()
        fun walk(list: List<OutlineItem>, depth: Int) {
            for (it in list) {
                out += depth to it
                walk(it.children, depth + 1)
            }
        }
        walk(items, 0)
        out
    }
    var menu by remember { mutableIntStateOf(-1) }
    LazyColumn(Modifier.fillMaxSize()) {
        itemsIndexed(rows) { k, (depth, item) ->
            val action = item.ocgActionJson
            Box {
                Row(
                    Modifier.fillMaxWidth().then(
                        when {
                            action != null -> Modifier.combinedClickable(role = Role.Button, onLongClick = if (item.page < 0) null else ({ menu = k })) {
                                onLayers(action)
                                if (item.page >= 0) onGo(item.page, if (item.top.isNaN()) 0f else max(0f, item.top))
                            }
                            item.page < 0 -> Modifier
                            else -> Modifier.combinedClickable(role = Role.Button, onLongClick = { menu = k }) { onGo(item.page, 0f) }
                        },
                    ).padding(start = (16 + depth * 16).dp, end = 16.dp).height(48.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(item.title, Modifier.weight(1f), style = if (depth == 0) MaterialTheme.typography.titleSmall else MaterialTheme.typography.bodyMedium, color = t.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    if (item.page >= 0) {
                        Text("${item.page + 1}", Modifier.width(48.dp).padding(start = 8.dp), style = MaterialTheme.typography.bodyMedium.copy(fontFeatureSettings = "tnum", textAlign = TextAlign.End), color = t.textMuted)
                    }
                }
                Menu(menu == k, onDismissRequest = { menu = -1 }) {
                    MenuRow(R.drawable.ic_m_go_to_page, stringResource(R.string.go_to_page_number, item.page + 1)) {
                        menu = -1
                        onGo(item.page, 0f)
                    }
                    if (onSelect != null) {
                        val next = rows.drop(k + 1).firstOrNull { (d, o) -> d <= depth && o.page >= 0 }?.second?.page
                        val last = (if (next != null && next > item.page) next - 1 else if (next == null) count - 1 else item.page).coerceIn(item.page, count - 1)
                        val label = if (last > item.page) stringResource(R.string.select_page_range, item.page + 1, last + 1) else stringResource(R.string.select_one_page, item.page + 1)
                        MenuRow(R.drawable.ic_r_pages, label) {
                            menu = -1
                            onSelect(item.page..last)
                        }
                    }
                }
            }
        }
    }
}

/**
 * An encrypted document's password. Open always works: with nothing typed or the wrong password it
 * says so under the field, and the wrong one stays selected to type over.
 */
@Composable
private fun PasswordPrompt(s: ReaderModel.State.Password, overPages: Boolean = false, onCancel: () -> Unit, onOpen: (String) -> Unit) {
    val t = LocalTokens.current
    var text by remember { mutableStateOf(TextFieldValue()) }
    var empty by remember { mutableStateOf(false) }
    var checking by remember { mutableStateOf(false) }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    LaunchedEffect(s.tries) {
        checking = false
        if (s.wrong) text = text.copy(selection = TextRange(0, text.text.length))
    }
    val open = {
        when {
            text.text.isEmpty() -> empty = true
            !checking -> {
                checking = true
                onOpen(text.text)
            }
        }
    }
    val error = when {
        empty -> stringResource(R.string.password_empty)
        s.wrong && !checking -> stringResource(R.string.password_wrong)
        else -> null
    }
    AlertDialog(
        onDismissRequest = onCancel,
        // On the theme's surface, nothing dimmed: a card with its border, not a box on grey. Over the pages (a file to
        // insert), dimmed as Go to page is.
        modifier = Modifier.border(1.dp, t.border, MaterialTheme.shapes.large),
        containerColor = t.bgBase,
        shape = MaterialTheme.shapes.large,
        title = {
            val view = LocalView.current
            SideEffect { if (!overPages) (view.parent as? DialogWindowProvider)?.window?.setDimAmount(0f) }
            Text(stringResource(R.string.password_title, s.name), style = MaterialTheme.typography.titleMedium)
        },
        text = {
            Column {
                Text(if (s.changes) stringResource(R.string.password_changes_body, s.name) else stringResource(R.string.password_body), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
                Spacer(Modifier.height(16.dp))
                OutlinedTextField(
                    value = text,
                    onValueChange = {
                        text = it
                        empty = false
                    },
                    modifier = Modifier.fillMaxWidth().focusRequester(focus),
                    singleLine = true,
                    isError = error != null,
                    label = { Text(stringResource(R.string.password)) },
                    // Its two lines kept while there's nothing to say (a phone wraps the wrong password's),
                    // so the dialog doesn't move when there is.
                    supportingText = {
                        Row {
                            if (error != null) Icon(painterResource(R.drawable.ic_r_error), null, Modifier.padding(top = 1.dp, end = 6.dp).size(14.dp), tint = LocalTokens.current.danger)
                            Text(error ?: "", minLines = 2)
                        }
                    },
                    visualTransformation = PasswordVisualTransformation(),
                    shape = MaterialTheme.shapes.small,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Go, autoCorrectEnabled = false),
                    keyboardActions = KeyboardActions(onGo = { open() }),
                )
            }
        },
        confirmButton = { TextButton(onClick = open) { Text(stringResource(R.string.open)) } },
        dismissButton = { TextButton(onClick = onCancel) { Text(stringResource(R.string.cancel)) } },
    )
}

/** A file to insert that asks for its password: where it goes, and the prompt's state. */
private class LockedFile(val uri: Uri, val after: Int, val state: ReaderModel.State.Password)

@Composable
private fun GoToPage(count: Int, onDismiss: () -> Unit, onGo: (Int) -> Unit) {
    val t = LocalTokens.current
    var text by rememberSaveable { mutableStateOf("") }
    var wrong by remember { mutableStateOf(false) }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    val go = {
        val n = text.trim().toIntOrNull()
        if (n != null && n in 1..count) onGo(n - 1) else wrong = true
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        shape = MaterialTheme.shapes.large,
        title = { Text(stringResource(R.string.go_to_page), style = MaterialTheme.typography.titleMedium) },
        text = {
            OutlinedTextField(
                value = text,
                onValueChange = {
                    text = it.filter(Char::isDigit)
                    wrong = false
                },
                modifier = Modifier.focusRequester(focus),
                singleLine = true,
                isError = wrong,
                label = { Text(stringResource(R.string.page_number, count)) },
                shape = MaterialTheme.shapes.small,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number, imeAction = ImeAction.Go),
                keyboardActions = KeyboardActions(onGo = { go() }),
            )
        },
        confirmButton = { TextButton(onClick = go) { Text(stringResource(R.string.go)) } },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.cancel)) } },
    )
}