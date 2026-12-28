package reader.engine

import androidx.compose.runtime.Immutable
import java.util.Locale
import kotlin.math.floor
import kotlin.math.pow
import reader.ffi.Native

/**
 * How pages are drawn on screen, never a property of the document. The 64-bit [bits] match
 * reader-core's PageTheme::to_bits: kind in bits 0..3 (0 original, 1 dark, 2 sepia, 3 sage,
 * 4 custom), bit 3 inverts images on a dark theme, bits 8..32 are custom paper 0xRRGGBB and bits
 * 32..56 custom ink 0xRRGGBB.
 */
@Immutable
data class PageTheme(val bits: Long) {
    val isOriginal: Boolean get() = (bits and 7L) == 0L
    val isCustom: Boolean get() = (bits and 7L) == 4L

    val isDark: Boolean
        get() = when (bits and 7L) {
            1L -> true
            4L -> relativeLuminance(paperRgb) < relativeLuminance(inkRgb)
            else -> false
        }

    /** Opaque sRGB paper as 0x00RRGGBB. */
    val paperRgb: Int
        get() = when (bits and 7L) {
            1L -> DARK_PAPER
            2L -> SEPIA_PAPER
            3L -> SAGE_PAPER
            4L -> ((bits ushr 8) and 0xFFFFFFL).toInt()
            else -> ORIGINAL_PAPER
        }

    /** Opaque sRGB ink as 0x00RRGGBB. */
    val inkRgb: Int
        get() = when (bits and 7L) {
            1L -> DARK_INK
            2L -> SEPIA_INK
            3L -> SAGE_INK
            4L -> ((bits ushr 32) and 0xFFFFFFL).toInt()
            else -> ORIGINAL_INK
        }

    /** Opaque ARGB paper colour for Compose and Canvas. */
    val paperArgb: Int get() = 0xFF000000.toInt() or paperRgb

    /** Opaque ARGB ink colour for Compose and Canvas. */
    val inkArgb: Int get() = 0xFF000000.toInt() or inkRgb

    companion object {
        const val ORIGINAL_PAPER = 0xFFFFFF
        const val ORIGINAL_INK = 0x000000
        const val SEPIA_PAPER = 0xF6EEDB
        const val SEPIA_INK = 0x3C2F1D
        const val SAGE_PAPER = 0xE3ECE3
        const val SAGE_INK = 0x1F2E24
        const val DARK_PAPER = 0x18181A
        const val DARK_INK = 0xD8D8DA
        const val DEFAULT_CUSTOM_PAPER = 0xFAF4E8
        const val DEFAULT_CUSTOM_INK = 0x3B3026
        const val MIN_CONTRAST = 4.5f

        /** Six curated (paper, ink) pairs for the Custom colour editor, in UI order. */
        val CUSTOM_SWATCHES: List<Pair<Int, Int>> = listOf(
            DEFAULT_CUSTOM_PAPER to DEFAULT_CUSTOM_INK, // Cream, also the default
            0xCFE6D2 to 0x1C2B20, // Soft green
            0xE8EEF4 to 0x1F2933, // Pale blue
            0x1F1C18 to 0xE6DFD3, // Warm dark
            0x1E222A to 0xDCE2EC, // Dark slate
            0x000000 to 0xD0D0D2, // Black
        )

        val ORIGINAL = PageTheme(0L)
        val SEPIA = PageTheme(2L)
        val SAGE = PageTheme(3L)

        fun dark(keepImages: Boolean = true): PageTheme = PageTheme(if (keepImages) 1L else 9L)

        fun custom(paper: Int, ink: Int, keepImages: Boolean): PageTheme {
            val p = paper and 0xFFFFFF
            val i = ink and 0xFFFFFF
            // Light (or equal-luminance) pairs have no dark image inversion, matching reader-core.
            val invert = !keepImages && relativeLuminance(p) < relativeLuminance(i)
            return PageTheme(4L or (if (invert) 8L else 0L) or (p.toLong() shl 8) or (i.toLong() shl 32))
        }

        fun contrast(paperRgb: Int, inkRgb: Int): Float = Native.pageThemeContrast(paperRgb and 0xFFFFFF, inkRgb and 0xFFFFFF)

        fun improveInk(paperRgb: Int, inkRgb: Int): Int = Native.pageThemeImproveInk(paperRgb and 0xFFFFFF, inkRgb and 0xFFFFFF)

        /** WCAG 2.1 relative luminance of an 0x00RRGGBB colour. */
        fun relativeLuminance(rgb: Int): Float {
            fun channel(c: Int): Float {
                val v = c.coerceIn(0, 255) / 255f
                return if (v <= 0.04045f) v / 12.92f else ((v + 0.055f) / 1.055f).pow(2.4f)
            }
            return 0.2126f * channel((rgb ushr 16) and 0xFF) + 0.7152f * channel((rgb ushr 8) and 0xFF) + 0.0722f * channel(rgb and 0xFF)
        }

        /** Contrast rounded DOWN to one decimal place so it never overstates readability (4.48 -> "4.4"). */
        fun formatContrastFloor(ratio: Float): String {
            val tenths = floor(ratio * 10f).toInt().coerceAtLeast(10)
            return String.format(Locale.ROOT, "%d.%d", tenths / 10, tenths % 10)
        }

        /** Parses exactly six hex digits (optional #), for live typing so #F6E never flashes pink. */
        fun parseHexExact(s: String): Int? {
            val body = hexBody(s)
            if (body.length != 6) return null
            var rgb = 0
            for (c in body) {
                val n = hexNibble(c)
                if (n < 0) return null
                rgb = (rgb shl 4) or n
            }
            return rgb
        }

        /** Parses six hex digits or three expanded (#RGB -> #RRGGBB), optional #. */
        fun parseHex(s: String): Int? {
            val body = hexBody(s)
            return when (body.length) {
                6 -> {
                    var rgb = 0
                    for (c in body) {
                        val n = hexNibble(c)
                        if (n < 0) return null
                        rgb = (rgb shl 4) or n
                    }
                    rgb
                }
                3 -> {
                    var rgb = 0
                    for (c in body) {
                        val n = hexNibble(c)
                        if (n < 0) return null
                        rgb = (rgb shl 8) or (n * 17)
                    }
                    rgb
                }
                else -> null
            }
        }

        /** True while typing when at most six hex digits: impossible characters show an error at once. */
        fun isHexDraftValid(s: String): Boolean {
            val body = hexBody(s)
            return body.length <= 6 && body.all { hexNibble(it) >= 0 }
        }

        /** #RRGGBB uppercase. */
        fun formatHex(rgb: Int): String = String.format(Locale.ROOT, "#%06X", rgb and 0xFFFFFF)

        private fun isAsciiSpace(c: Char) = c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\u000C'

        private fun hexBody(s: String): String {
            var start = 0
            var end = s.length
            while (start < end && isAsciiSpace(s[start])) start++
            while (end > start && isAsciiSpace(s[end - 1])) end--
            val t = s.substring(start, end)
            return if (t.startsWith("#")) t.substring(1) else t
        }

        private fun hexNibble(c: Char): Int = when (c) {
            in '0'..'9' -> c - '0'
            in 'a'..'f' -> c - 'a' + 10
            in 'A'..'F' -> c - 'A' + 10
            else -> -1
        }
    }
}

/** Per-tab override choice: each of five concrete presets. */
enum class PagePreset(val id: String) {
    ORIGINAL("original"),
    SEPIA("sepia"),
    SAGE("sage"),
    DARK("dark"),
    CUSTOM("custom");

    fun resolve(paper: Int, ink: Int, keepImages: Boolean): PageTheme = when (this) {
        ORIGINAL -> PageTheme.ORIGINAL
        SEPIA -> PageTheme.SEPIA
        SAGE -> PageTheme.SAGE
        DARK -> PageTheme.dark(keepImages)
        CUSTOM -> PageTheme.custom(paper, ink, keepImages)
    }

    companion object {
        fun parse(raw: String?): PagePreset? {
            val s = raw?.trim() ?: return null
            return when {
                s.equals("original", true) || s.equals("light", true) -> ORIGINAL
                s.equals("sepia", true) -> SEPIA
                s.equals("sage", true) -> SAGE
                s.equals("dark", true) || s.equals("night", true) -> DARK
                s.equals("custom", true) -> CUSTOM
                else -> null
            }
        }
    }
}

/** Global default page appearance, six choices. */
enum class PageAppearance(val id: String) {
    FOLLOW_APP("follow-app"),
    ORIGINAL("original"),
    SEPIA("sepia"),
    SAGE("sage"),
    DARK("dark"),
    CUSTOM("custom");

    fun preset(appDark: Boolean): PagePreset = when (this) {
        FOLLOW_APP -> if (appDark) PagePreset.DARK else PagePreset.ORIGINAL
        ORIGINAL -> PagePreset.ORIGINAL
        SEPIA -> PagePreset.SEPIA
        SAGE -> PagePreset.SAGE
        DARK -> PagePreset.DARK
        CUSTOM -> PagePreset.CUSTOM
    }

    fun resolve(appDark: Boolean, paper: Int, ink: Int, keepImages: Boolean): PageTheme =
        preset(appDark).resolve(paper, ink, keepImages)

    companion object {
        fun parse(raw: String?): PageAppearance? {
            val s = raw?.trim() ?: return null
            return when {
                s.equals("follow-app", true) || s.equals("system", true) -> FOLLOW_APP
                s.equals("original", true) || s.equals("light", true) -> ORIGINAL
                s.equals("sepia", true) -> SEPIA
                s.equals("sage", true) -> SAGE
                s.equals("dark", true) || s.equals("night", true) -> DARK
                s.equals("custom", true) -> CUSTOM
                else -> null
            }
        }
    }
}
