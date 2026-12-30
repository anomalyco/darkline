package reader.app.ui

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.max
import kotlin.math.min

class ThemeContrastTest {
    private fun contrast(a: Color, b: Color): Float {
        val la = a.luminance()
        val lb = b.luminance()
        return (max(la, lb) + 0.05f) / (min(la, lb) + 0.05f)
    }

    @Test
    fun switchesKeepLegibleContrastAndWhiteKnobAcrossAllThemeColours() {
        val colours: List<ThemeColor?> = listOf(null) + ThemeColor.entries
        for (c in colours) {
            for (dark in listOf(false, true)) {
                val t = themed(if (dark) DarkTokens else LightTokens, c, dark)
                assertTrue(
                    "colour=$c dark=$dark: switchKnob luminance ${t.switchKnob.luminance()} must be bright",
                    t.switchKnob.luminance() >= 0.95f,
                )
                val trackKnob = contrast(t.switchOn, t.switchKnob)
                assertTrue(
                    "colour=$c dark=$dark: switchOn vs switchKnob contrast $trackKnob < 3.0",
                    trackKnob >= 3.0f,
                )
                if (c == null && dark) {
                    val trackOff = contrast(t.switchOn, t.layer02)
                    assertTrue(
                        "Black & white dark switchOn vs unchecked track layer02 contrast $trackOff < 3.0",
                        trackOff >= 3.0f,
                    )
                }
            }
        }
    }
}