package reader.app.ui

import android.app.UiModeManager
import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.LocalTextSelectionColors
import androidx.compose.foundation.text.selection.TextSelectionColors
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontVariation
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import reader.app.AppAppearance
import reader.app.AppThemeColor
import reader.app.Appearance
import reader.app.R

/**
 * The desktop's look (rune-theme-opencode's v2 tokens, RuneColors.kt as scripts/mobile-theme.sh
 * makes it) over Material 3: flat surfaces with hairline borders, small radii, Inter. Material
 * components keep their structure and behaviour; only colour, type and shape change.
 */
@Immutable
data class Tokens(
    val bgBase: Color,
    val bgDeep: Color,
    val layer01: Color,
    val layer02: Color,
    val layer03: Color,
    val text: Color,
    val textMuted: Color,
    val textFaint: Color,
    val icon: Color,
    val border: Color,
    val borderMuted: Color,
    val borderStrong: Color,
    val accent: Color,
    val textAccent: Color,
    val danger: Color,
    val dangerBg: Color,
    /** A caution that isn't a failure (a reduced copy drops the signature): the desktop's warning colour. */
    val warning: Color,
    /** The one main action's fill, and its text: Rune's contrast, or the theme colour and white on it. */
    val contrast: Color,
    val onContrast: Color,
    /** A checked switch's track and knob: the theme colour and white, or in Black and white the dark ink in light / neutral graphite in dark with a white knob. */
    val switchOn: Color,
    val switchKnob: Color,
    /** What marks the current or active thing (the current page's ring, reading mode on, the load bar): the text colour, or the theme colour's accent. */
    val active: Color,
    /** Every other button: a raised neutral fill, its ring, its top edge and its shadow. */
    val buttonNeutral: Color,
    val buttonNeutralRing: Color,
    val buttonNeutralTop: Color,
    val buttonNeutralShadow: Color,
    /** Keyboard focus: the accent. */
    val focus: Color,
    /** Around the pages. */
    val surround: Color,
    val hit: Color,
    val currentHit: Color,
    val selection: Color,
    /** What's on a fill of [accent] (a picked page's check, the count dragged). */
    val onAccent: Color = Color.White,
)

// Highlights sit on paper, white in both appearances: search hits the light amber 9 at 40%, the
// current hit an ember of our own at 80%, the selection the accent at 25%.
private val hit = RuneLight.amber9.copy(alpha = 0.4f)
private val currentHit = Color(0xCCFF8B3D)
private val selection = RuneLight.accent.copy(alpha = 0.25f)

// A warning's words, legible on the page in both appearances: amber 11 on white, Rune's amber 9 on
// black (amber 9 alone fails on white).
private val warningLight = Color(0xFF8A5300)
private val warningDark = RuneDark.amber9

val LightTokens = RuneLight.run {
    Tokens(
        bgBase = bgBase, bgDeep = bgDeep, layer01 = layer01, layer02 = layer02, layer03 = layer03,
        text = text, textMuted = textMuted, textFaint = textFaint, icon = icon, border = border, borderMuted = borderMuted, borderStrong = borderStrong,
        accent = accent, textAccent = textAccent, danger = danger, dangerBg = dangerBg, warning = warningLight, contrast = contrast, onContrast = onContrast, switchOn = text, switchKnob = bgBase, active = text,
        buttonNeutral = buttonNeutral, buttonNeutralRing = buttonNeutralRing, buttonNeutralTop = buttonNeutralTop, buttonNeutralShadow = buttonNeutralShadow, focus = focus,
        surround = layer02, hit = hit, currentHit = currentHit, selection = selection,
    )
}

val DarkTokens = RuneDark.run {
    Tokens(
        bgBase = bgBase, bgDeep = bgDeep, layer01 = layer01, layer02 = layer02, layer03 = layer03,
        text = text, textMuted = textMuted, textFaint = textFaint, icon = icon, border = border, borderMuted = borderMuted, borderStrong = borderStrong,
        accent = accent, textAccent = textAccent, danger = danger, dangerBg = dangerBg, warning = warningDark, contrast = contrast, onContrast = onContrast, switchOn = text, switchKnob = bgBase, active = text,
        buttonNeutral = buttonNeutral, buttonNeutralRing = buttonNeutralRing, buttonNeutralTop = buttonNeutralTop, buttonNeutralShadow = buttonNeutralShadow, focus = focus,
        surround = bgDeep, hit = hit, currentHit = currentHit, selection = selection,
    )
}

val LocalTokens = staticCompositionLocalOf { LightTokens }

/**
 * [base] in the theme colour [c] (Settings ▸ Theme colour; none: Black and white): its primary fills
 * the main action and the checked switches, white on it; its accent marks meaning (the selection,
 * focus, the current page, reading mode on, the load bar) in place of Rune's blue. Black and white
 * keeps Rune's primary for buttons, uses the neutral graphite (`MonoAccentDark`, 3.36:1 against a
 * white knob and 4.02:1 against `layer02`) for dark checked switches, and marks meaning in a neutral
 * accent, Rune's ink in light and a graphite in dark, which holds on white paper (3.36:1) as on the
 * chrome (3.38:1 or more), so one colour does for both there (with the page's near-black on a fill
 * of it, 5.38:1).
 */
internal fun themed(base: Tokens, c: ThemeColor?, dark: Boolean): Tokens {
    if (c == null) {
        val accent = paperAccent(null, dark)
        return base.copy(
            switchOn = if (dark) MonoAccentDark else base.switchOn,
            switchKnob = if (dark) Color.White else base.switchKnob,
            accent = accent, textAccent = accent, focus = accent, selection = MonoAccentLight.copy(alpha = 0.25f),
            onAccent = if (dark) RuneDark.bgBase else Color.White,
        )
    }
    val fill = if (dark) c.dark else c.light
    // Its accent, as msg-bot's: on the chrome in the appearance's tone, on paper (the selection,
    // fields, the picked pages' fill) in light's.
    val accent = if (dark) c.accentDark else c.accentLight
    return base.copy(
        contrast = fill, onContrast = c.ink, switchOn = fill, switchKnob = c.ink,
        accent = c.accentLight, textAccent = accent, focus = accent, active = accent, selection = c.accentLight.copy(alpha = 0.25f),
    )
}

/**
 * Lifts the quiet text and borders toward the text colour as the system's contrast setting rises
 * (0: unchanged, 1: high contrast): muted, faint and icon by up to half, the borders by up to a
 * third, matching Rune's Kit::increased_contrast.
 */
internal fun Tokens.withContrast(contrast: Float): Tokens {
    val k = contrast.coerceIn(0f, 1f)
    if (k <= 0f) return this
    val ink = k * 0.5f
    val line = k / 3f
    return copy(
        textMuted = lerp(textMuted, text, ink),
        textFaint = lerp(textFaint, text, ink),
        icon = lerp(icon, text, ink),
        border = lerp(border, text, line),
        borderStrong = lerp(borderStrong, text, line),
    )
}

/** The system's contrast setting (API 34+: 0 standard, 1 high contrast), live while the screen shows. */
@Composable
internal fun rememberSystemContrast(): Float {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) return 0f
    val context = LocalContext.current
    var contrast by remember { mutableFloatStateOf(runCatching { context.getSystemService(UiModeManager::class.java)?.contrast ?: 0f }.getOrDefault(0f)) }
    DisposableEffect(context) {
        val manager = runCatching { context.getSystemService(UiModeManager::class.java) }.getOrNull() ?: return@DisposableEffect onDispose {}
        val listener = UiModeManager.ContrastChangeListener { contrast = it }
        runCatching { manager.addContrastChangeListener(context.mainExecutor, listener) }
        contrast = runCatching { manager.contrast }.getOrDefault(contrast)
        onDispose { runCatching { manager.removeContrastChangeListener(listener) } }
    }
    return contrast
}

/**
 * The accent on paper in light or dark (the pages, reading mode's column): a theme colour's light
 * accent, or Black and white's ink or graphite.
 */
internal fun paperAccent(c: ThemeColor?, dark: Boolean) = c?.accentLight ?: if (dark) MonoAccentDark else MonoAccentLight

private fun inter(weight: Int) = Font(R.font.inter, FontWeight(weight), variationSettings = FontVariation.Settings(FontVariation.weight(weight)))

/** Inter at the theme's weights (regular 400, medium 500, bold 670). */
val Inter = FontFamily(inter(400), inter(500), inter(670))

/** The theme's sizes on a phone: meaning-carrying text is 14 sp or more; lines 20 sp as on the desktop. */
private val typography = typography()

private fun typography(): Typography {
    fun s(size: Int, line: Int, weight: Int, tracking: Double = 0.0) =
        TextStyle(fontFamily = Inter, fontSize = size.sp, lineHeight = line.sp, fontWeight = FontWeight(weight), letterSpacing = tracking.sp)
    return Typography(
        titleLarge = s(20, 28, 500, -0.32),
        titleMedium = s(16, 22, 500, -0.16),
        titleSmall = s(14, 20, 500),
        bodyLarge = s(16, 22, 400),
        bodyMedium = s(14, 20, 400),
        bodySmall = s(14, 20, 400),
        labelLarge = s(14, 20, 500),
        labelMedium = s(14, 20, 500),
        labelSmall = s(13, 16, 500),
    )
}

/** The theme's radii: 4 for controls, 6 for fields and cards, 8 for menus, 10 for sheets and dialogs. */
private val shapes = Shapes(
    extraSmall = RoundedCornerShape(4.dp),
    small = RoundedCornerShape(6.dp),
    medium = RoundedCornerShape(8.dp),
    large = RoundedCornerShape(10.dp),
    extraLarge = RoundedCornerShape(10.dp),
)

@Composable
fun ReaderTheme(content: @Composable () -> Unit) {
    // Settings ▸ Appearance: from Android 12 the system applies it for the app (nothing to read
    // here); before, it's read the first time a screen shows.
    val system = isSystemInDarkTheme()
    val dark = if (Build.VERSION.SDK_INT >= 31) {
        system
    } else {
        when (AppAppearance.legacy(LocalContext.current)) {
            Appearance.SYSTEM -> system
            Appearance.LIGHT -> false
            Appearance.DARK -> true
        }
    }
    val colour = AppThemeColor.current(LocalContext.current)
    val t = themed(if (dark) DarkTokens else LightTokens, colour, dark).withContrast(rememberSystemContrast())
    MaterialTheme(colorScheme = if (dark) darkScheme else lightScheme, typography = typography, shapes = shapes) {
        // A text field's handles and selection in the accent.
        val selection = TextSelectionColors(handleColor = t.textAccent, backgroundColor = t.textAccent.copy(alpha = 0.4f))
        CompositionLocalProvider(LocalTokens provides t, LocalTextSelectionColors provides selection, content = content)
    }
}

/** [t] for [content] (and Material's colours from it): reading mode's bars and Aa in its theme. */
@Composable
fun TokensTheme(t: Tokens, dark: Boolean, content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = scheme(t, if (dark) darkColorScheme() else lightColorScheme()), typography = typography, shapes = shapes) {
        CompositionLocalProvider(LocalTokens provides t, content = content)
    }
}

// Made once, not on each recomposition of the theme.
private val lightScheme = scheme(LightTokens, lightColorScheme())
private val darkScheme = scheme(DarkTokens, darkColorScheme())

/**
 * The one main action of a screen: Rune's contrast fill and its text (or the theme colour's).
 * Everything else is neutral; the accent only marks meaning (the selection, focus, what's current).
 */
@Composable
fun mainButtonColors() = LocalTokens.current.let { ButtonDefaults.buttonColors(containerColor = it.contrast, contentColor = it.onContrast) }

/** Every tonal surface is the same flat layer: elevation shows as a border, never a tint. */
private fun scheme(t: Tokens, base: ColorScheme) =
    base.copy(
        primary = t.text, onPrimary = t.bgBase, primaryContainer = t.layer02, onPrimaryContainer = t.text,
        secondary = t.textMuted, onSecondary = t.bgBase, secondaryContainer = t.layer03, onSecondaryContainer = t.text,
        background = t.bgBase, onBackground = t.text, surface = t.bgBase, onSurface = t.text, surfaceVariant = t.layer02, onSurfaceVariant = t.textMuted,
        surfaceContainerLowest = t.bgBase, surfaceContainerLow = t.bgBase, surfaceContainer = t.bgBase, surfaceContainerHigh = t.bgBase, surfaceContainerHighest = t.layer02,
        surfaceTint = Color.Transparent, outline = t.borderStrong, outlineVariant = t.border, error = t.danger, onError = Color.White, errorContainer = t.dangerBg,
    )
