package reader.app

import android.app.UiModeManager
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Process
import android.provider.Settings
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.mutableStateOf
import androidx.core.content.edit
import androidx.core.net.toUri
import java.io.File
import kotlin.concurrent.thread
import org.json.JSONObject
import reader.app.ui.ThemeColor
import reader.engine.Formats
import reader.engine.PageAppearance
import reader.engine.PagePreset
import reader.engine.PageTheme
import reader.ffi.Native

/**
 * What Settings keeps, and where: the reader's defaults in "reader" (the keys the reader reads),
 * and the app's own in "app" (the sounds and haptics are [Feedback]'s). Read and written off the
 * main thread.
 */
object Prefs {
    const val READER = "reader"
    const val DARK_PAGES = "dark_pages"
    const val PAGE_THEME = "page_theme"
    const val PAGE_PAPER = "page_paper"
    const val PAGE_INK = "page_ink"
    const val PRESERVE_IMAGES = "preserve_images"
    const val DIM = "dim"
    const val FIT_PAGE = "fit_page"
    const val KEEP_ON = "keep_on"

    /** A tablet reader's tabs (the core's saved form), in a file of their own: written on every change. */
    const val TABS = "tabs"

    const val APP = "app"
    const val APPEARANCE = "appearance"
    const val THEME_COLOR = "theme_color"
    const val DEBUG_LOGS = "debug_logs"
    /** Settings ▸ General ▸ Active content: on unless switched off (matching desktop/web and iOS). */
    const val SCRIPTS = "scripts"
    const val MEDIA = "media"
    const val MODELS_3D = "models-3d"
    /** Home's line offering to open PDFs from other apps, closed by the person. */
    const val DEFAULT_OFFER_CLOSED = "default_offer_closed"
    /** Built-in formats the person switched off (codes of the formats, so a new format starts on). */
    const val FORMATS_DISABLED = "formats_disabled"
    /** A book's text options (BookStyle), in "reader". */
    const val BOOK_FONT = "book.font"
    const val BOOK_FONT_SIZE = "book.font_size"
    const val BOOK_LINE_SPACING = "book.line_spacing"
    const val BOOK_MARGINS = "book.margins"
    const val BOOK_ALIGN = "book.alignment"
    const val BOOK_HYPHENATE = "book.hyphenate"
    const val BOOK_KEEP_STYLES = "book.publisher_styles"

    fun prefs(context: Context, name: String) = context.getSharedPreferences(name, Context.MODE_PRIVATE)
}

/**
 * Built-in document formats switched on in the core (reader_set_enabled_formats). Only formats
 * switched off are kept, so one added later starts on; PDF is always on.
 */
object FormatPrefs {
    fun disabled(context: Context): Set<String> =
        Prefs.prefs(context, Prefs.APP).getStringSet(Prefs.FORMATS_DISABLED, emptySet())?.toSet() ?: emptySet()

    fun isEnabled(context: Context, code: String): Boolean =
        code.equals("pdf", ignoreCase = true) || code !in disabled(context)

    /** Saves the choice and applies the whole mask to the core before the next open. */
    fun setEnabled(context: Context, code: String, enabled: Boolean) {
        if (code.equals("pdf", ignoreCase = true)) return
        val next = disabled(context).toMutableSet()
        if (enabled) next.remove(code) else next.add(code)
        Prefs.prefs(context, Prefs.APP).edit { putStringSet(Prefs.FORMATS_DISABLED, next) }
        apply(context, next)
    }

    /** Applies the saved choices to the core (before any file opens). */
    fun apply(context: Context) = apply(context, disabled(context))

    private fun apply(context: Context, disabled: Set<String>) {
        var mask = 0
        for (f in Formats.all()) if (f.code !in disabled) mask = mask or f.bit
        Native.setEnabledFormats(mask)
        Formats.invalidate()
    }
}

/**
 * A reflowable book's text options, kept under book.* in the reader's preferences: typeface, size,
 * line spacing, margins, alignment, hyphenation and whether the book's own styles stay.
 */
data class BookStyle(
    val font: Font = Font.PUBLISHER,
    val fontSizePt: Float = 12f,
    val lineSpacing: LineSpacing = LineSpacing.NORMAL,
    val margins: Margins = Margins.NORMAL,
    val align: Align = Align.PUBLISHER,
    val hyphenate: Boolean = true,
    val keepStyles: Boolean = true,
) {
    enum class Font(val id: String) { PUBLISHER("publisher"), SERIF("serif"), SANS("sans"), MONO("mono") }
    enum class LineSpacing(val id: String, val lineHeight: Float) { COMPACT("compact", 1.25f), NORMAL("normal", 1.45f), RELAXED("relaxed", 1.7f) }
    enum class Margins(val id: String, val horizontal: Float, val vertical: Float) {
        NARROW("narrow", 24f, 21f), NORMAL("normal", 48f, 42f), WIDE("wide", 72f, 63f)
    }
    enum class Align(val id: String) { PUBLISHER("publisher"), START("start"), JUSTIFY("justify") }

    /** The document's ReflowOptions JSON with these choices applied (page size and pagination kept). */
    fun optionsJson(base: String): String {
        val o = JSONObject(base)
        o.put("font", font.id)
        o.put("font_size_pt", fontSizePt.toDouble())
        o.put("line_height", lineSpacing.lineHeight.toDouble())
        o.put("margin_horizontal_pt", margins.horizontal.toDouble())
        o.put("margin_vertical_pt", margins.vertical.toDouble())
        o.put("align", align.id)
        o.put("hyphenate", hyphenate)
        o.put("publisher_styles", keepStyles)
        return o.toString()
    }

    fun save(context: Context) {
        Prefs.prefs(context, Prefs.READER).edit {
            putString(Prefs.BOOK_FONT, font.id)
            putFloat(Prefs.BOOK_FONT_SIZE, fontSizePt)
            putString(Prefs.BOOK_LINE_SPACING, lineSpacing.id)
            putString(Prefs.BOOK_MARGINS, margins.id)
            putString(Prefs.BOOK_ALIGN, align.id)
            putBoolean(Prefs.BOOK_HYPHENATE, hyphenate)
            putBoolean(Prefs.BOOK_KEEP_STYLES, keepStyles)
        }
    }

    companion object {
        const val MIN_FONT_PT = 8f
        const val MAX_FONT_PT = 32f

        fun load(context: Context): BookStyle {
            val p = Prefs.prefs(context, Prefs.READER)
            return BookStyle(
                font = Font.entries.firstOrNull { it.id == p.getString(Prefs.BOOK_FONT, null) } ?: Font.PUBLISHER,
                fontSizePt = p.getFloat(Prefs.BOOK_FONT_SIZE, 12f).coerceIn(MIN_FONT_PT, MAX_FONT_PT),
                lineSpacing = LineSpacing.entries.firstOrNull { it.id == p.getString(Prefs.BOOK_LINE_SPACING, null) } ?: LineSpacing.NORMAL,
                margins = Margins.entries.firstOrNull { it.id == p.getString(Prefs.BOOK_MARGINS, null) } ?: Margins.NORMAL,
                align = Align.entries.firstOrNull { it.id == p.getString(Prefs.BOOK_ALIGN, null) } ?: Align.PUBLISHER,
                hyphenate = p.getBoolean(Prefs.BOOK_HYPHENATE, true),
                keepStyles = p.getBoolean(Prefs.BOOK_KEEP_STYLES, true),
            )
        }
    }
}

/** System, Light or Dark. */
enum class Appearance { SYSTEM, LIGHT, DARK }

/**
 * The app's appearance. From Android 12 the system keeps it for the app ([UiModeManager.setApplicationNightMode])
 * and applies it before the first frame, with nothing read at launch; before that it's kept here
 * and read once, the first time a screen needs it.
 */
object AppAppearance {
    fun get(context: Context): Appearance = runCatching { Appearance.valueOf(Prefs.prefs(context, Prefs.APP).getString(Prefs.APPEARANCE, null) ?: "SYSTEM") }.getOrDefault(Appearance.SYSTEM)

    fun set(context: Context, a: Appearance) {
        Prefs.prefs(context, Prefs.APP).edit { putString(Prefs.APPEARANCE, a.name) }
        legacy = a
        if (Build.VERSION.SDK_INT >= 31) {
            val mode = when (a) {
                Appearance.SYSTEM -> UiModeManager.MODE_NIGHT_AUTO
                Appearance.LIGHT -> UiModeManager.MODE_NIGHT_NO
                Appearance.DARK -> UiModeManager.MODE_NIGHT_YES
            }
            context.getSystemService(UiModeManager::class.java)?.setApplicationNightMode(mode)
        }
    }

    /** Before Android 12: the appearance chosen, read on first use (the system applies it from 12 on). */
    @Volatile private var legacy: Appearance? = null

    fun legacy(context: Context): Appearance = legacy ?: get(context).also { legacy = it }

    /** The app's effective dark boolean: the stored appearance applied to the system's current dark mode. */
    fun isDark(context: Context, systemDark: Boolean): Boolean = when (get(context)) {
        Appearance.SYSTEM -> systemDark
        Appearance.LIGHT -> false
        Appearance.DARK -> true
    }
}

/**
 * Page appearance preferences (global default, custom paper/ink, keep image colours) in "reader".
 * Legacy dark_pages is read as a fallback when page_theme is absent or unrecognized and cleared
 * whenever page_theme is saved.
 */
data class PageThemePrefs(
    val appearance: PageAppearance = PageAppearance.ORIGINAL,
    val paper: Int = PageTheme.DEFAULT_CUSTOM_PAPER,
    val ink: Int = PageTheme.DEFAULT_CUSTOM_INK,
    val keepImages: Boolean = true,
) {
    fun defaultTheme(appDark: Boolean): PageTheme = appearance.resolve(appDark, paper, ink, keepImages)

    /** The theme for a tab's preset override (null: use the global default). */
    fun resolve(override: PagePreset?, appDark: Boolean): PageTheme =
        (override ?: appearance.preset(appDark)).resolve(paper, ink, keepImages)

    companion object {
        fun get(context: Context): PageThemePrefs {
            val prefs = Prefs.prefs(context, Prefs.READER)
            val appearance = PageAppearance.parse(prefs.getString(Prefs.PAGE_THEME, null))
                ?: if (prefs.getBoolean(Prefs.DARK_PAGES, false)) PageAppearance.DARK else PageAppearance.ORIGINAL
            val paper = prefs.getString(Prefs.PAGE_PAPER, null)?.let { PageTheme.parseHex(it) } ?: PageTheme.DEFAULT_CUSTOM_PAPER
            val ink = prefs.getString(Prefs.PAGE_INK, null)?.let { PageTheme.parseHex(it) } ?: PageTheme.DEFAULT_CUSTOM_INK
            val keep = prefs.getBoolean(Prefs.PRESERVE_IMAGES, true)
            return PageThemePrefs(appearance, paper, ink, keep)
        }

        /** Saves page_theme (omitted for Original) and clears the legacy dark_pages key in the same edit. */
        fun saveAppearance(context: Context, choice: PageAppearance) {
            Prefs.prefs(context, Prefs.READER).edit {
                remove(Prefs.DARK_PAGES)
                if (choice == PageAppearance.ORIGINAL) remove(Prefs.PAGE_THEME) else putString(Prefs.PAGE_THEME, choice.id)
            }
        }

        /** Saves the custom paper and ink colours, omitting each when it is the default. */
        fun saveCustom(context: Context, paper: Int, ink: Int) {
            Prefs.prefs(context, Prefs.READER).edit {
                if (paper == PageTheme.DEFAULT_CUSTOM_PAPER) remove(Prefs.PAGE_PAPER) else putString(Prefs.PAGE_PAPER, PageTheme.formatHex(paper))
                if (ink == PageTheme.DEFAULT_CUSTOM_INK) remove(Prefs.PAGE_INK) else putString(Prefs.PAGE_INK, PageTheme.formatHex(ink))
            }
        }

        /** keep_images is on by default: omitted when true, stored as false when off. */
        fun saveKeepImages(context: Context, keep: Boolean) {
            Prefs.prefs(context, Prefs.READER).edit {
                if (keep) remove(Prefs.PRESERVE_IMAGES) else putBoolean(Prefs.PRESERVE_IMAGES, false)
            }
        }
    }
}

/**
 * The theme colour (Settings ▸ Theme colour): one of [ThemeColor], Verdigris by default (no key), or none for Black and white. Read
 * the first time a screen needs it, as the appearance before Android 12 is; a change recomposes
 * every screen showing at once.
 */
internal object AppThemeColor {
    private var chosen: MutableState<ThemeColor?>? = null

    fun current(context: Context): ThemeColor? = state(context).value

    fun set(context: Context, c: ThemeColor?) {
        state(context).value = c
        Prefs.prefs(context, Prefs.APP).edit { putString(Prefs.THEME_COLOR, c?.id ?: BLACK_AND_WHITE) }
    }

    private fun state(context: Context) = chosen ?: mutableStateOf(read(context)).also { chosen = it }

    private fun read(context: Context): ThemeColor? {
        val id = Prefs.prefs(context, Prefs.APP).getString(Prefs.THEME_COLOR, null)
        return if (id == BLACK_AND_WHITE) null else ThemeColor.entries.firstOrNull { it.id == id } ?: ThemeColor.VERDIGRIS
    }

    /** The setting's value for Black and white, no theme colour; none (a fresh install) or an unknown one is Verdigris. */
    private const val BLACK_AND_WHITE = "black-and-white"
}

/** Which app opens PDF files: this one, another, or none yet (Android asks). */
sealed interface PdfReader {
    data object This : PdfReader
    data object Asks : PdfReader
    data class Other(val pkg: String) : PdfReader

    companion object {
        /** Asked of the package manager (a call to another process): off the main thread. */
        fun now(context: Context): PdfReader {
            val view = Intent(Intent.ACTION_VIEW).setDataAndType("content://reader.example/document.pdf".toUri(), "application/pdf")
            val found = context.packageManager.resolveActivity(view, PackageManager.MATCH_DEFAULT_ONLY)?.activityInfo ?: return Asks
            return when {
                found.packageName == context.packageName -> This
                // The chooser: no default yet.
                found.packageName == "android" || found.name.endsWith("ResolverActivity") -> Asks
                else -> Other(found.packageName)
            }
        }

        /** The page where [pkg]'s defaults are cleared or set ("Open by default"), else its app info. */
        fun openDefaults(context: Context, pkg: String) {
            val uri = Uri.fromParts("package", pkg, null)
            val byDefault = if (Build.VERSION.SDK_INT >= 31) Intent(Settings.ACTION_APP_OPEN_BY_DEFAULT_SETTINGS, uri) else null
            try {
                context.startActivity(byDefault ?: Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, uri))
            } catch (_: ActivityNotFoundException) {
                context.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, uri))
            }
        }
    }
}

/**
 * Debug logs: while on, the app's own process log (logcat for this process, every level) goes to
 * a file in the cache, two files of 1 MB at most, which Share log file sends. Started off the
 * main thread once the app runs, and when the switch turns on.
 */
object DebugLogs {
    private var collector: java.lang.Process? = null

    fun dir(context: Context) = File(context.cacheDir, "logs")

    fun file(context: Context) = File(dir(context), "app.log")

    /** Starts collecting if the switch is on (off the main thread). */
    fun resume(context: Context) {
        val app = context.applicationContext
        thread(name = "debug logs") { if (Prefs.prefs(app, Prefs.APP).getBoolean(Prefs.DEBUG_LOGS, false)) start(app) }
    }

    @Synchronized
    fun start(context: Context) {
        if (collector?.isAlive == true) return
        dir(context).mkdirs()
        collector = runCatching {
            Runtime.getRuntime().exec(arrayOf("logcat", "-f", file(context).path, "-r", "1024", "-n", "1", "-v", "threadtime", "--pid=" + Process.myPid(), "*:V"))
        }.getOrNull()
    }

    @Synchronized
    fun stop() {
        collector?.destroy()
        collector = null
    }
}
