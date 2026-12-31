package reader.app

import android.app.LocaleManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.text.format.Formatter
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.annotation.StringRes
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.FileProvider
import androidx.core.content.edit
import androidx.lifecycle.compose.LifecycleResumeEffect
import java.io.File
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import reader.app.ui.DarkTokens
import reader.app.ui.LightTokens
import reader.app.ui.LocalTokens
import reader.app.ui.Menu
import reader.app.ui.NeutralButton
import reader.app.ui.ReaderTheme
import reader.app.ui.ThemeColor
import reader.app.ui.tabularDigits
import reader.engine.Formats
import reader.engine.PageAppearance
import reader.engine.PageTheme

/** Settings, from Home's Settings button: desktop's groups, in each platform's own controls and Rune's colours. */
class SettingsActivity : ComponentActivity() {
    companion object {
        /** Change page colours… opens Settings with the Custom colours editor visible, without changing page_theme. */
        const val EXTRA_REVEAL_CUSTOM_COLOURS = "reveal_custom_colours"
        /** An open document uses Custom page colours, so the editor shows even when the global choice isn't Custom. */
        const val EXTRA_ANY_CUSTOM = "any_custom"
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val reveal = intent?.getBooleanExtra(EXTRA_REVEAL_CUSTOM_COLOURS, false) == true
        val anyCustom = intent?.getBooleanExtra(EXTRA_ANY_CUSTOM, false) == true
        setContent { ReaderTheme { SettingsScreen(onBack = ::finish, revealCustomColours = reveal, anyCustom = anyCustom) } }
    }
}

private enum class Group(@StringRes val title: Int) {
    GENERAL(R.string.general),
    READING(R.string.reading),
    SIGNATURES(R.string.signatures),
    STAMPS(R.string.stamps_settings),
    SOUNDS(R.string.sounds),
    STORAGE(R.string.storage),
    TROUBLESHOOTING(R.string.troubleshooting),
    ABOUT(R.string.about),
}

/** A page under a group's row: the saved signatures, the licences. */
private enum class Sub { SIGNATURES, LICENCES }

/** Everything Settings shows, read off the main thread. */
private data class Values(
    val appearance: Appearance,
    val language: String,
    val reader: PdfReader,
    val pagePrefs: PageThemePrefs,
    val dim: Boolean,
    val fitPage: Boolean,
    val keepOn: Boolean,
    val signatures: List<Signature>,
    val sounds: Boolean,
    val soundPageAdded: Boolean,
    val soundBeep: Boolean,
    val scripts: Boolean,
    val media: Boolean,
    val models3d: Boolean,
    val formats: List<Formats.Format>,
    val disabledFormats: Set<String>,
    val haptics: Boolean,
    val cacheBytes: Long,
    val debugLogs: Boolean,
    val version: String,
)

private fun read(context: Context): Values {
    val reader = Prefs.prefs(context, Prefs.READER)
    val feedback = Prefs.prefs(context, Feedback.PREFS)
    val app = Prefs.prefs(context, Prefs.APP)
    val locale = if (Build.VERSION.SDK_INT >= 33) context.getSystemService(LocaleManager::class.java)?.applicationLocales?.get(0) else null
    val shown = locale ?: Locale.getDefault()
    val info = context.packageManager.getPackageInfo(context.packageName, 0)
    return Values(
        appearance = AppAppearance.get(context),
        language = shown.getDisplayName(shown).replaceFirstChar { it.titlecase(shown) },
        reader = PdfReader.now(context),
        pagePrefs = PageThemePrefs.get(context),
        dim = reader.getBoolean(Prefs.DIM, false),
        fitPage = reader.getBoolean(Prefs.FIT_PAGE, false),
        keepOn = reader.getBoolean(Prefs.KEEP_ON, false),
        signatures = SignatureLibrary(File(context.filesDir, "signatures")).load(),
        // A key that isn't set is on, but Play sounds (Feedback).
        sounds = feedback.getBoolean(Feedback.SOUNDS, false),
        soundPageAdded = feedback.getBoolean(Feedback.SOUND_PAGE_ADDED, true),
        soundBeep = feedback.getBoolean(Feedback.SOUND_BEEP, true),
        // Active content is on unless switched off (matching desktop/web and iOS).
        scripts = app.getBoolean(Prefs.SCRIPTS, true),
        media = app.getBoolean(Prefs.MEDIA, true),
        models3d = app.getBoolean(Prefs.MODELS_3D, true),
        formats = Formats.all(),
        disabledFormats = FormatPrefs.disabled(context),
        haptics = feedback.getBoolean(Feedback.HAPTICS, true),
        cacheBytes = cacheSize(context),
        debugLogs = app.getBoolean(Prefs.DEBUG_LOGS, false),
        version = "${info.versionName} (${info.longVersionCode})",
    )
}

/** Page images and thumbnails: the cache, the debug log apart. */
private fun cacheSize(context: Context): Long = context.cacheDir.listFiles().orEmpty().filter { it.name != DebugLogs.dir(context).name }.sumOf { f -> f.walkBottomUp().filter { it.isFile }.sumOf { it.length() } }

private fun clearCache(context: Context) {
    for (f in context.cacheDir.listFiles().orEmpty()) if (f.name != DebugLogs.dir(context).name) f.deleteRecursively()
}

@Composable
private fun SettingsScreen(onBack: () -> Unit, revealCustomColours: Boolean = false, anyCustom: Boolean = false) {
    val context = LocalContext.current
    val t = LocalTokens.current
    val scope = rememberCoroutineScope()
    var values by remember { mutableStateOf<Values?>(null) }
    var sub by remember { mutableStateOf<Sub?>(null) }
    // Launched from Change page colours…: land on Reading so the Custom colours editor is in view.
    var group by remember { mutableStateOf(if (revealCustomColours || anyCustom) Group.READING else Group.GENERAL) }
    // Read again on return: the language and the default reader are the system's to change.
    LifecycleResumeEffect(Unit) {
        val job = scope.launch { values = withContext(Dispatchers.IO) { read(context) } }
        onPauseOrDispose { job.cancel() }
    }
    BackHandler(sub != null) { sub = null }

    /** Changes [v] at once and keeps it (off the main thread). */
    fun change(v: Values, write: (Context) -> Unit) {
        values = v
        scope.launch(Dispatchers.IO) { write(context) }
    }

    val v = values
    val wide = with(LocalDensity.current) { LocalWindowInfo.current.containerSize.width.toDp() } >= 600.dp
    Box(Modifier.fillMaxSize().background(t.bgBase).windowInsetsPadding(WindowInsets.statusBars)) {
        if (v == null) return@Box
        val body: @Composable (Group) -> Unit = { g -> GroupRows(g, v, ::change, onSub = { sub = it }, refresh = { scope.launch { values = withContext(Dispatchers.IO) { read(context) } } }, revealCustomColours = revealCustomColours, anyCustom = anyCustom) }
        if (wide) {
            // Two panes, as Material's list-detail layout: the groups, and the group chosen.
            Row(Modifier.fillMaxSize()) {
                Column(Modifier.width(300.dp).fillMaxHeight().verticalScroll(rememberScrollState()).windowInsetsPadding(WindowInsets.navigationBars)) {
                    TopBar(stringResource(R.string.settings), onBack)
                    for (g in Group.entries) {
                        val on = g == group && sub == null || g == Group.SIGNATURES && sub == Sub.SIGNATURES
                        Text(
                            stringResource(g.title),
                            Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 2.dp)
                                .background(if (on) t.layer02 else Color.Transparent, MaterialTheme.shapes.small)
                                .selectable(selected = on, role = Role.Tab) { group = g; sub = null }
                                .heightIn(min = 48.dp).padding(horizontal = 12.dp, vertical = 14.dp),
                            style = MaterialTheme.typography.bodyLarge, color = t.text,
                        )
                    }
                }
                Box(Modifier.width(1.dp).fillMaxHeight().background(t.borderMuted))
                Column(Modifier.weight(1f).fillMaxHeight().verticalScroll(rememberScrollState()).windowInsetsPadding(WindowInsets.navigationBars).padding(bottom = 24.dp)) {
                    Box(Modifier.widthIn(max = 640.dp)) {
                        when (val s = sub) {
                            null -> Column {
                                Text(stringResource(group.title), Modifier.semantics { heading() }.padding(start = 24.dp, top = 20.dp, bottom = 8.dp), style = MaterialTheme.typography.titleLarge, color = t.text)
                                body(group)
                            }
                            else -> SubPage(s, v, onBack = { sub = null }, onChange = { values = it })
                        }
                    }
                }
            }
        } else {
            when (val s = sub) {
                null -> Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).windowInsetsPadding(WindowInsets.navigationBars).padding(bottom = 24.dp)) {
                    TopBar(stringResource(R.string.settings), onBack)
                    for (g in Group.entries) {
                        Header(stringResource(g.title))
                        body(g)
                    }
                }
                else -> Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).windowInsetsPadding(WindowInsets.navigationBars).padding(bottom = 24.dp)) {
                    SubPage(s, v, onBack = { sub = null }, onChange = { values = it })
                }
            }
        }
    }
}

@Composable
private fun TopBar(title: String, onBack: () -> Unit) {
    val t = LocalTokens.current
    Row(Modifier.fillMaxWidth().heightIn(min = 64.dp).padding(start = 4.dp, end = 16.dp), verticalAlignment = Alignment.CenterVertically) {
        // Back points to the start: right, in a language read right to left.
        val rtl = LocalLayoutDirection.current == LayoutDirection.Rtl
        IconButton(onClick = onBack) { Icon(painterResource(R.drawable.ic_arrow_left), stringResource(R.string.back), Modifier.size(22.dp).graphicsLayer { scaleX = if (rtl) -1f else 1f }, tint = t.icon) }
        Text(title, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleLarge, color = t.text)
    }
}

/** A group's title in the one list (a phone). */
@Composable
private fun Header(text: String) {
    val t = LocalTokens.current
    Text(text, Modifier.fillMaxWidth().semantics { heading() }.padding(start = 20.dp, end = 20.dp, top = 24.dp, bottom = 4.dp), style = MaterialTheme.typography.labelLarge, color = t.textMuted)
}

@Composable
private fun GroupRows(g: Group, v: Values, change: (Values, (Context) -> Unit) -> Unit, onSub: (Sub) -> Unit, refresh: () -> Unit, revealCustomColours: Boolean, anyCustom: Boolean) {
    val context = LocalContext.current
    val t = LocalTokens.current
    val app = stringResource(R.string.app_name)
    when (g) {
        Group.GENERAL -> {
            val names = mapOf(Appearance.SYSTEM to R.string.appearance_system, Appearance.LIGHT to R.string.appearance_light, Appearance.DARK to R.string.appearance_dark)
            ChoiceRow(stringResource(R.string.appearance), names.mapValues { stringResource(it.value) }, v.appearance) { a ->
                change(v.copy(appearance = a)) { c -> AppAppearance.set(c, a) }
                // Before Android 12 the app applies it itself: this screen again, in it.
                if (Build.VERSION.SDK_INT < 31) (context as? ComponentActivity)?.recreate()
            }
            ThemeColorRow()
            // The app's language is the system's per-app setting (Android 13 and up, from locales_config).
            if (Build.VERSION.SDK_INT >= 33) {
                ValueRow(stringResource(R.string.language), v.language) {
                    context.startActivity(Intent(Settings.ACTION_APP_LOCALE_SETTINGS, Uri.fromParts("package", context.packageName, null)))
                }
            }
            val (about, pkg) = when (val r = v.reader) {
                PdfReader.This -> stringResource(R.string.default_reader_is, app) to context.packageName
                PdfReader.Asks -> stringResource(R.string.default_reader_ask) to context.packageName
                is PdfReader.Other -> stringResource(R.string.default_reader_other) to r.pkg
            }
            ActionRow(stringResource(R.string.default_reader), about, stringResource(R.string.open)) { PdfReader.openDefaults(context, pkg) }
            Header(stringResource(R.string.settings_active_content))
            SwitchRow(stringResource(R.string.scripts_setting), stringResource(R.string.scripts_setting_about), v.scripts) { on ->
                change(v.copy(scripts = on)) { c -> Prefs.prefs(c, Prefs.APP).edit { putBoolean(Prefs.SCRIPTS, on) } }
            }
            SwitchRow(stringResource(R.string.settings_media), stringResource(R.string.settings_media_about), v.media) { on ->
                change(v.copy(media = on)) { c -> Prefs.prefs(c, Prefs.APP).edit { putBoolean(Prefs.MEDIA, on) } }
            }
            SwitchRow(stringResource(R.string.settings_3d), stringResource(R.string.settings_3d_about), v.models3d) { on ->
                change(v.copy(models3d = on)) { c -> Prefs.prefs(c, Prefs.APP).edit { putBoolean(Prefs.MODELS_3D, on) } }
            }
            // Built-in document formats (on unless switched off), each a switch row; hidden when none is registered.
            if (v.formats.isNotEmpty()) {
                Header(stringResource(R.string.plugins_builtin_formats))
                Text(
                    stringResource(R.string.plugins_builtin_formats_about),
                    Modifier.padding(start = 20.dp, end = 20.dp, bottom = 4.dp),
                    style = MaterialTheme.typography.bodyMedium,
                    color = t.textMuted,
                )
                for (f in v.formats) {
                    SwitchRow(f.name, stringResource(R.string.format_read_only_desc, f.name), f.code !in v.disabledFormats) { on ->
                        val disabled = if (on) v.disabledFormats - f.code else v.disabledFormats + f.code
                        change(v.copy(disabledFormats = disabled)) { c -> FormatPrefs.setEnabled(c, f.code, on) }
                    }
                }
            }
        }
        Group.READING -> {
            PageAppearanceRows(v, change, revealCustomColours, anyCustom)
            // Keep image colours applies to any dark page; always shown and interactive (no greyed switches).
            SwitchRow(stringResource(R.string.keep_image_colours), stringResource(R.string.keep_image_colours_about), v.pagePrefs.keepImages) { on ->
                change(v.copy(pagePrefs = v.pagePrefs.copy(keepImages = on))) { c -> PageThemePrefs.saveKeepImages(c, on) }
            }
            SwitchRow(stringResource(R.string.dim_pages), stringResource(R.string.dim_pages_about), v.dim) { on -> change(v.copy(dim = on)) { c -> Prefs.prefs(c, Prefs.READER).edit { putBoolean(Prefs.DIM, on) } } }
            ChoiceRow(stringResource(R.string.fit), mapOf(false to stringResource(R.string.fit_width_choice), true to stringResource(R.string.fit_page_choice)), v.fitPage) { page ->
                change(v.copy(fitPage = page)) { c -> Prefs.prefs(c, Prefs.READER).edit { putBoolean(Prefs.FIT_PAGE, page) } }
            }
            SwitchRow(stringResource(R.string.keep_screen_on), null, v.keepOn) { on -> change(v.copy(keepOn = on)) { c -> Prefs.prefs(c, Prefs.READER).edit { putBoolean(Prefs.KEEP_ON, on) } } }
        }
        Group.SIGNATURES -> {
            val n = v.signatures.size
            ValueRow(stringResource(R.string.saved_signatures), if (n == 0) stringResource(R.string.no_signatures) else pluralStringResource(R.plurals.signatures_kept, n, n)) { onSub(Sub.SIGNATURES) }
        }
        Group.STAMPS -> StampsSettingsRows()
        Group.SOUNDS -> {
            SwitchRow(stringResource(R.string.play_sounds), stringResource(R.string.play_sounds_about), v.sounds) { on -> change(v.copy(sounds = on)) { c -> Prefs.prefs(c, Feedback.PREFS).edit { putBoolean(Feedback.SOUNDS, on) } } }
            // Under Play sounds: shown while it's on (no greyed switches).
            if (v.sounds) {
                SwitchRow(stringResource(R.string.sound_page_added), stringResource(R.string.sound_page_added_about), v.soundPageAdded) { on ->
                    change(v.copy(soundPageAdded = on)) { c -> Prefs.prefs(c, Feedback.PREFS).edit { putBoolean(Feedback.SOUND_PAGE_ADDED, on) } }
                }
                SwitchRow(stringResource(R.string.sounds_beep), stringResource(R.string.sounds_beep_about), v.soundBeep) { on ->
                    change(v.copy(soundBeep = on)) { c -> Prefs.prefs(c, Feedback.PREFS).edit { putBoolean(Feedback.SOUND_BEEP, on) } }
                }
            }
            SwitchRow(stringResource(R.string.haptics), stringResource(R.string.haptics_about), v.haptics) { on -> change(v.copy(haptics = on)) { c -> Prefs.prefs(c, Feedback.PREFS).edit { putBoolean(Feedback.HAPTICS, on) } } }
        }
        Group.STORAGE -> {
            ActionRow(stringResource(R.string.page_images), Formatter.formatShortFileSize(context, v.cacheBytes), stringResource(R.string.clear)) {
                change(v.copy(cacheBytes = 0)) { c -> clearCache(c) }
                refresh()
            }
        }
        Group.TROUBLESHOOTING -> {
            SwitchRow(stringResource(R.string.debug_logs), stringResource(R.string.debug_logs_about), v.debugLogs) { on ->
                change(v.copy(debugLogs = on)) { c ->
                    Prefs.prefs(c, Prefs.APP).edit { putBoolean(Prefs.DEBUG_LOGS, on) }
                    if (on) DebugLogs.start(c) else DebugLogs.stop()
                }
            }
            var empty by remember { mutableStateOf(false) }
            ValueRow(stringResource(R.string.share_log), if (empty) stringResource(R.string.log_empty) else null) {
                val f = DebugLogs.file(context)
                empty = !f.exists() || f.length() == 0L
                if (!empty) {
                    val uri = FileProvider.getUriForFile(context, context.packageName + SCANS_AUTHORITY, f)
                    val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_STREAM, uri).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    context.startActivity(Intent.createChooser(send, null))
                }
            }
        }
        Group.ABOUT -> {
            ValueRow(stringResource(R.string.version), v.version, onClick = null)
            ValueRow(stringResource(R.string.licences), null) { onSub(Sub.LICENCES) }
        }
    }
}

/**
 * A row that opens something, or says something: its title and, below, its value. Its name is on
 * the row itself, so a row half scrolled under the top edge (its words out of view) still has one.
 */
@Composable
private fun ValueRow(title: String, value: String?, onClick: (() -> Unit)?) {
    val t = LocalTokens.current
    val said = listOfNotNull(title, value).joinToString(", ")
    Column(Modifier.fillMaxWidth().semantics { contentDescription = said }.then(if (onClick != null) Modifier.clickable(role = Role.Button, onClick = onClick) else Modifier).heightIn(min = 56.dp).padding(horizontal = 20.dp, vertical = 10.dp), verticalArrangement = Arrangement.Center) {
        Text(title, style = MaterialTheme.typography.bodyLarge, color = t.text)
        if (value != null) Text(tabularDigits(value), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
    }
}

/** A switch that applies at once (DESIGN.md), the whole row its target; in the text colour. */
@Composable
private fun SwitchRow(title: String, about: String?, checked: Boolean, onChange: (Boolean) -> Unit) {
    val t = LocalTokens.current
    val said = listOfNotNull(title, about).joinToString(", ")
    Row(Modifier.fillMaxWidth().semantics { contentDescription = said }.toggleable(checked, role = Role.Switch, onValueChange = onChange).heightIn(min = 56.dp).padding(horizontal = 20.dp, vertical = 10.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f).padding(end = 16.dp)) {
            Text(title, style = MaterialTheme.typography.bodyLarge, color = t.text)
            if (about != null) Text(about, style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
        }
        Switch(checked, onCheckedChange = null, colors = SwitchDefaults.colors(checkedTrackColor = t.switchOn, checkedThumbColor = t.switchKnob))
    }
}

/** The page appearance grid and, while Custom is shown, its paper and text editor. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PageAppearanceRows(
    v: Values,
    change: (Values, (Context) -> Unit) -> Unit,
    revealCustomColours: Boolean,
    anyCustom: Boolean,
) {
    val t = LocalTokens.current
    val prefs = v.pagePrefs
    val showCustom = prefs.appearance == PageAppearance.CUSTOM || anyCustom || revealCustomColours
    val config = LocalConfiguration.current
    val columns = if (config.fontScale >= 1.5f || config.screenWidthDp < 340) 2 else 3
    val focusManager = LocalFocusManager.current
    var paperDraft by remember { mutableStateOf(PageTheme.formatHex(prefs.paper)) }
    var inkDraft by remember { mutableStateOf(PageTheme.formatHex(prefs.ink)) }
    var paperError by remember { mutableStateOf(false) }
    var inkError by remember { mutableStateOf(false) }
    var paperFocused by remember { mutableStateOf(false) }
    var inkFocused by remember { mutableStateOf(false) }

    fun applyCustom(paper: Int, ink: Int) {
        change(v.copy(pagePrefs = prefs.copy(paper = paper, ink = ink))) { c -> PageThemePrefs.saveCustom(c, paper, ink) }
    }

    fun commitPaper() {
        val rgb = PageTheme.parseHex(paperDraft)
        if (rgb == null) {
            paperError = true
        } else {
            paperError = false
            paperDraft = PageTheme.formatHex(rgb)
            if (rgb != prefs.paper) applyCustom(rgb, prefs.ink)
        }
    }

    fun commitInk() {
        val rgb = PageTheme.parseHex(inkDraft)
        if (rgb == null) {
            inkError = true
        } else {
            inkError = false
            inkDraft = PageTheme.formatHex(rgb)
            if (rgb != prefs.ink) applyCustom(prefs.paper, rgb)
        }
    }

    // Settings re-read on resume: refresh drafts unless the person is editing them or they already match.
    LaunchedEffect(prefs.paper) {
        if (!paperFocused && PageTheme.parseHex(paperDraft) != prefs.paper) {
            paperDraft = PageTheme.formatHex(prefs.paper)
            paperError = false
        }
    }
    LaunchedEffect(prefs.ink) {
        if (!inkFocused && PageTheme.parseHex(inkDraft) != prefs.ink) {
            inkDraft = PageTheme.formatHex(prefs.ink)
            inkError = false
        }
    }

    Column(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 10.dp)) {
        val title = stringResource(R.string.page_appearance)
        Text(title, style = MaterialTheme.typography.bodyLarge, color = t.text)
        Column(Modifier.fillMaxWidth().padding(top = 8.dp).selectableGroup(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (row in PageAppearance.entries.chunked(columns)) {
                Row(Modifier.fillMaxWidth().height(IntrinsicSize.Max), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    for (choice in row) {
                        PageAppearanceCard(
                            choice = choice,
                            selected = prefs.appearance == choice,
                            prefs = prefs,
                            modifier = Modifier.weight(1f).fillMaxHeight(),
                            onPick = {
                                change(v.copy(pagePrefs = prefs.copy(appearance = choice))) { c -> PageThemePrefs.saveAppearance(c, choice) }
                            },
                        )
                    }
                }
            }
        }
        Text(stringResource(R.string.page_appearance_about), Modifier.padding(top = 8.dp), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)

        if (showCustom) {
            Column(Modifier.fillMaxWidth().padding(top = 16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(stringResource(R.string.page_colours), Modifier.semantics { heading() }, style = MaterialTheme.typography.titleSmall, color = t.text)
                val swatchNames = listOf(
                    R.string.page_colours_cream,
                    R.string.page_colours_soft_green,
                    R.string.page_colours_pale_blue,
                    R.string.page_colours_warm_dark,
                    R.string.page_colours_dark_slate,
                    R.string.page_colours_black,
                )
                FlowRow(Modifier.fillMaxWidth().selectableGroup(), horizontalArrangement = Arrangement.spacedBy(4.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    for ((i, pair) in PageTheme.CUSTOM_SWATCHES.withIndex()) {
                        val paper = pair.first
                        val ink = pair.second
                        val on = prefs.paper == paper && prefs.ink == ink
                        val name = stringResource(swatchNames[i])
                        Box(
                            Modifier.size(48.dp).clip(CircleShape).selectable(on, role = Role.RadioButton) {
                                if (!on) {
                                    paperDraft = PageTheme.formatHex(paper)
                                    inkDraft = PageTheme.formatHex(ink)
                                    paperError = false
                                    inkError = false
                                    applyCustom(paper, ink)
                                }
                            }.semantics { contentDescription = name },
                            contentAlignment = Alignment.Center,
                        ) {
                            Box(
                                Modifier.size(40.dp).border(2.dp, if (on) t.text else Color.Transparent, CircleShape).padding(4.dp)
                                    .background(Color(argb(paper)), CircleShape).border(1.dp, t.borderStrong, CircleShape),
                                contentAlignment = Alignment.Center,
                            ) {
                                Box(Modifier.size(10.dp).background(Color(argb(ink)), CircleShape))
                            }
                        }
                    }
                }
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        val livePaper = PageTheme.parseHexExact(paperDraft) ?: prefs.paper
                        Box(Modifier.size(24.dp).clip(CircleShape).background(Color(argb(livePaper))).border(1.dp, t.border, CircleShape))
                        OutlinedTextField(
                            value = paperDraft,
                            onValueChange = { next ->
                                paperDraft = next
                                val valid = PageTheme.isHexDraftValid(next)
                                val exact = if (valid) PageTheme.parseHexExact(next) else null
                                paperError = !valid
                                if (exact != null && exact != prefs.paper) applyCustom(exact, prefs.ink)
                            },
                            label = { Text(stringResource(R.string.page_colours_paper)) },
                            singleLine = true,
                            textStyle = LocalTextStyle.current.copy(textDirection = TextDirection.Ltr),
                            isError = paperError,
                            keyboardOptions = KeyboardOptions(
                                capitalization = KeyboardCapitalization.Characters,
                                autoCorrectEnabled = false,
                                keyboardType = KeyboardType.Ascii,
                                imeAction = ImeAction.Done,
                            ),
                            keyboardActions = KeyboardActions(onDone = {
                                commitPaper()
                                focusManager.clearFocus()
                            }),
                            supportingText = if (paperError) ({ PageColourError() }) else null,
                            colors = OutlinedTextFieldDefaults.colors(focusedBorderColor = t.focus, unfocusedBorderColor = t.border, cursorColor = t.accent),
                            modifier = Modifier.weight(1f).onFocusChanged { s ->
                                val was = paperFocused
                                paperFocused = s.isFocused
                                if (was && !s.isFocused) commitPaper()
                            },
                        )
                    }
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        val liveInk = PageTheme.parseHexExact(inkDraft) ?: prefs.ink
                        Box(Modifier.size(24.dp).clip(CircleShape).background(Color(argb(liveInk))).border(1.dp, t.border, CircleShape))
                        OutlinedTextField(
                            value = inkDraft,
                            onValueChange = { next ->
                                inkDraft = next
                                val valid = PageTheme.isHexDraftValid(next)
                                val exact = if (valid) PageTheme.parseHexExact(next) else null
                                inkError = !valid
                                if (exact != null && exact != prefs.ink) applyCustom(prefs.paper, exact)
                            },
                            label = { Text(stringResource(R.string.page_colours_text)) },
                            singleLine = true,
                            textStyle = LocalTextStyle.current.copy(textDirection = TextDirection.Ltr),
                            isError = inkError,
                            keyboardOptions = KeyboardOptions(
                                capitalization = KeyboardCapitalization.Characters,
                                autoCorrectEnabled = false,
                                keyboardType = KeyboardType.Ascii,
                                imeAction = ImeAction.Done,
                            ),
                            keyboardActions = KeyboardActions(onDone = {
                                commitInk()
                                focusManager.clearFocus()
                            }),
                            supportingText = if (inkError) ({ PageColourError() }) else null,
                            colors = OutlinedTextFieldDefaults.colors(focusedBorderColor = t.focus, unfocusedBorderColor = t.border, cursorColor = t.accent),
                            modifier = Modifier.weight(1f).onFocusChanged { s ->
                                val was = inkFocused
                                inkFocused = s.isFocused
                                if (was && !s.isFocused) commitInk()
                            },
                        )
                    }
                }
                val paperRgb = PageTheme.parseHexExact(paperDraft)
                val inkRgb = PageTheme.parseHexExact(inkDraft)
                if (paperRgb != null && inkRgb != null) {
                    val ratio = PageTheme.contrast(paperRgb, inkRgb)
                    if (ratio < PageTheme.MIN_CONTRAST) {
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                Icon(painterResource(R.drawable.ic_r_error), null, Modifier.size(16.dp), tint = t.textMuted)
                                Text(
                                    stringResource(R.string.page_colours_low_contrast, PageTheme.formatContrastFloor(ratio)),
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = t.text,
                                )
                            }
                            NeutralButton(
                                text = stringResource(R.string.page_colours_improve),
                                onClick = {
                                    val improved = PageTheme.improveInk(paperRgb, inkRgb)
                                    inkDraft = PageTheme.formatHex(improved)
                                    inkError = false
                                    applyCustom(paperRgb, improved)
                                },
                            )
                        }
                    }
                }
            }
        }
    }
}

private fun argb(rgb: Int): Int = 0xFF000000.toInt() or (rgb and 0xFFFFFF)

private fun pageAppearanceLabel(a: PageAppearance): Int = when (a) {
    PageAppearance.FOLLOW_APP -> R.string.page_appearance_follow_app
    PageAppearance.ORIGINAL -> R.string.page_appearance_original
    PageAppearance.SEPIA -> R.string.page_appearance_sepia
    PageAppearance.SAGE -> R.string.page_appearance_sage
    PageAppearance.DARK -> R.string.page_appearance_dark
    PageAppearance.CUSTOM -> R.string.page_appearance_custom
}

@Composable
private fun PageAppearanceCard(
    choice: PageAppearance,
    selected: Boolean,
    prefs: PageThemePrefs,
    modifier: Modifier = Modifier,
    onPick: () -> Unit,
) {
    val t = LocalTokens.current
    val name = stringResource(pageAppearanceLabel(choice))
    val sample = stringResource(R.string.page_theme_sample)
    val splitAt = if (sample.isNotEmpty()) Character.charCount(sample.codePointAt(0)) else 0
    val twoChars = splitAt in 1 until sample.length
    val sampleLeft = if (twoChars) sample.substring(0, splitAt) else sample
    val sampleRight = if (twoChars) {
        val secondEnd = (splitAt + Character.charCount(sample.codePointAt(splitAt))).coerceAtMost(sample.length)
        sample.substring(splitAt, secondEnd)
    } else sample
    val isSelected = selected
    val paper = when (choice) {
        PageAppearance.FOLLOW_APP, PageAppearance.ORIGINAL -> Color(0xFFFFFFFF.toInt())
        PageAppearance.SEPIA -> Color(argb(PageTheme.SEPIA_PAPER))
        PageAppearance.SAGE -> Color(argb(PageTheme.SAGE_PAPER))
        PageAppearance.DARK -> Color(argb(PageTheme.DARK_PAPER))
        PageAppearance.CUSTOM -> Color(argb(prefs.paper))
    }
    val ink = when (choice) {
        PageAppearance.FOLLOW_APP, PageAppearance.ORIGINAL -> Color(0xFF000000.toInt())
        PageAppearance.SEPIA -> Color(argb(PageTheme.SEPIA_INK))
        PageAppearance.SAGE -> Color(argb(PageTheme.SAGE_INK))
        PageAppearance.DARK -> Color(argb(PageTheme.DARK_INK))
        PageAppearance.CUSTOM -> Color(argb(prefs.ink))
    }
    Column(
        modifier
            .selectable(selected = selected, role = Role.RadioButton, onClick = onPick)
            .clearAndSetSemantics {
                contentDescription = name
                role = Role.RadioButton
                this.selected = isSelected
                onClick { onPick(); true }
            },
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        // 2 dp selection ring with its space reserved so choosing doesn't shift the grid.
        Box(
            Modifier.fillMaxWidth().padding(2.dp)
                .border(2.dp, if (selected) t.text else Color.Transparent, RoundedCornerShape(10.dp))
                .padding(4.dp),
        ) {
            Box(
                Modifier.fillMaxWidth().height(48.dp).clip(RoundedCornerShape(6.dp)).background(paper).border(1.dp, t.borderStrong, RoundedCornerShape(6.dp)),
                contentAlignment = Alignment.Center,
            ) {
                if (choice == PageAppearance.FOLLOW_APP) {
                    Row(Modifier.fillMaxSize()) {
                        Box(Modifier.weight(1f).fillMaxSize().background(Color(0xFFFFFFFF.toInt())), contentAlignment = Alignment.Center) {
                            Text(sampleLeft, color = Color(0xFF000000.toInt()), fontSize = 17.sp, fontWeight = FontWeight.Medium, maxLines = 1)
                        }
                        Box(Modifier.weight(1f).fillMaxSize().background(Color(argb(PageTheme.DARK_PAPER))), contentAlignment = Alignment.Center) {
                            Text(sampleRight, color = Color(argb(PageTheme.DARK_INK)), fontSize = 17.sp, fontWeight = FontWeight.Medium, maxLines = 1)
                        }
                    }
                } else {
                    Text(sample, color = ink, fontSize = 17.sp, fontWeight = FontWeight.Medium, maxLines = 1)
                }
            }
        }
        Text(
            name,
            Modifier.fillMaxWidth().padding(top = 2.dp),
            style = MaterialTheme.typography.bodyMedium,
            color = t.text,
            textAlign = TextAlign.Center,
            maxLines = 2,
            overflow = TextOverflow.Visible,
            softWrap = true,
        )
    }
}

@Composable
private fun PageColourError() {
    val t = LocalTokens.current
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Icon(painterResource(R.drawable.ic_r_error), null, Modifier.size(16.dp), tint = t.danger)
        Text(stringResource(R.string.page_colours_invalid), Modifier.weight(1f), color = t.danger, style = MaterialTheme.typography.bodyMedium)
    }
}

/**
 * The theme colour: Black and white (the main button's colour without one), then Verdigris and msg-bot's palette, a 48 dp
 * swatch each, the one chosen ringed in the text colour. Applies at once, every screen with it.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ThemeColorRow() {
    val context = LocalContext.current
    val t = LocalTokens.current
    val dark = t.bgBase.luminance() < 0.5f
    val chosen = AppThemeColor.current(context)
    val title = stringResource(R.string.theme_colour)
    Column(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 10.dp)) {
        Text(title, style = MaterialTheme.typography.bodyLarge, color = t.text)
        FlowRow(Modifier.padding(top = 6.dp).offset(x = (-6).dp).selectableGroup().semantics { contentDescription = title }) {
            for (c in listOf(null) + ThemeColor.entries) {
                val on = c == chosen
                val name = stringResource(c?.title ?: R.string.theme_colour_black_and_white)
                val fill = c?.let { if (dark) it.dark else it.light } ?: (if (dark) DarkTokens else LightTokens).contrast
                Box(
                    Modifier.size(48.dp).clip(CircleShape).selectable(on, role = Role.RadioButton) { if (!on) AppThemeColor.set(context, c) }
                        .semantics { contentDescription = name },
                    contentAlignment = Alignment.Center,
                ) {
                    Box(Modifier.size(34.dp).border(2.dp, if (on) t.text else Color.Transparent, CircleShape).padding(4.dp).background(fill, CircleShape).border(1.dp, t.border, CircleShape))
                }
            }
        }
    }
}

/** A choice among a few: its title, the one chosen below, the others in a menu. */
@Composable
private fun <T> ChoiceRow(title: String, choices: Map<T, String>, chosen: T, onPick: (T) -> Unit) {
    val t = LocalTokens.current
    var open by remember { mutableStateOf(false) }
    Box {
        ValueRow(title, choices[chosen]) { open = true }
        Menu(open, onDismissRequest = { open = false }) {
            for ((k, name) in choices) {
                DropdownMenuItem(text = { Text(name, color = t.text) }, onClick = {
                    open = false
                    if (k != chosen) onPick(k)
                }, trailingIcon = if (k == chosen) ({ Icon(painterResource(R.drawable.ic_r_check), null, Modifier.size(18.dp), tint = t.text) }) else null)
            }
        }
    }
}

/**
 * A row with what it is, a line about it, and its one action as a neutral button: beside them, or
 * under them once large text would squeeze the words (a long name broke inside a word).
 */
@Composable
private fun ActionRow(title: String, about: String, action: String, onAction: () -> Unit) {
    val t = LocalTokens.current
    val words: @Composable (Modifier) -> Unit = { m ->
        Column(m) {
            Text(title, style = MaterialTheme.typography.bodyLarge, color = t.text)
            Text(tabularDigits(about), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
        }
    }
    if (LocalDensity.current.fontScale > 1.3f) {
        Column(Modifier.fillMaxWidth().padding(start = 20.dp, end = 16.dp, top = 10.dp, bottom = 10.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            words(Modifier)
            NeutralButton(action, onAction)
        }
    } else {
        Row(Modifier.fillMaxWidth().heightIn(min = 56.dp).padding(start = 20.dp, end = 16.dp, top = 10.dp, bottom = 10.dp), verticalAlignment = Alignment.CenterVertically) {
            words(Modifier.weight(1f).padding(end = 16.dp))
            NeutralButton(action, onAction)
        }
    }
}

@Composable
private fun SubPage(s: Sub, v: Values, onBack: () -> Unit, onChange: (Values) -> Unit) {
    when (s) {
        Sub.SIGNATURES -> SignaturesPage(v, onBack, onChange)
        Sub.LICENCES -> LicencesPage(onBack)
    }
}

/** The signatures kept on this device, each deleted with its button. */
@Composable
private fun SignaturesPage(v: Values, onBack: () -> Unit, onChange: (Values) -> Unit) {
    val context = LocalContext.current
    val t = LocalTokens.current
    val scope = rememberCoroutineScope()
    TopBar(stringResource(R.string.saved_signatures), onBack)
    if (v.signatures.isEmpty()) {
        Text(stringResource(R.string.no_signatures), Modifier.padding(horizontal = 20.dp, vertical = 12.dp), style = MaterialTheme.typography.bodyLarge, color = t.textMuted)
    }
    for ((i, s) in v.signatures.withIndex()) {
        Row(Modifier.fillMaxWidth().heightIn(min = 72.dp).padding(start = 20.dp, end = 8.dp, top = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            Box(Modifier.weight(1f).height(64.dp).background(Color.White, MaterialTheme.shapes.small).border(1.dp, t.border, MaterialTheme.shapes.small).padding(8.dp)) {
                SignaturePreview(s, Modifier.fillMaxSize())
            }
            val name = stringResource(R.string.signature_n, i + 1)
            IconButton(onClick = {
                onChange(v.copy(signatures = v.signatures - s))
                scope.launch(Dispatchers.IO) { SignatureLibrary(File(context.filesDir, "signatures")).remove(s.id) }
            }) { Icon(painterResource(R.drawable.ic_trash), stringResource(R.string.delete_signature) + ", " + name, Modifier.size(22.dp), tint = t.danger) }
        }
    }
}

/** The licences of what the app ships: the type faces' (Inter, Dancing Script), as their files say. */
@Composable
private fun LicencesPage(onBack: () -> Unit) {
    val context = LocalContext.current
    val t = LocalTokens.current
    var texts by remember { mutableStateOf<List<Pair<String, String>>>(emptyList()) }
    androidx.compose.runtime.LaunchedEffect(Unit) {
        texts = withContext(Dispatchers.IO) {
            listOf("Inter" to "Inter-LICENSE.txt", "Dancing Script" to "DancingScript-OFL.txt").mapNotNull { (name, file) -> runCatching { name to context.assets.open(file).bufferedReader().readText() }.getOrNull() }
        }
    }
    TopBar(stringResource(R.string.licences), onBack)
    for ((name, text) in texts) {
        Text(name, Modifier.semantics { heading() }.padding(start = 20.dp, end = 20.dp, top = 16.dp, bottom = 4.dp), style = MaterialTheme.typography.titleSmall, color = t.text)
        Text(text, Modifier.padding(horizontal = 20.dp), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
        Spacer(Modifier.height(8.dp))
    }
}
