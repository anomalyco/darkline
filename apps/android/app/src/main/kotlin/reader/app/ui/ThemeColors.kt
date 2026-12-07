// Made by scripts/mobile-theme.sh from Verdigris and msg-bot's palette: edit the script, not this.
package reader.app.ui

import androidx.annotation.StringRes
import androidx.compose.ui.graphics.Color
import reader.app.R

/** The theme colours: each one's id (the setting's value), its name, its primary in light and dark, what's on it, and its accent in light and dark. */
internal enum class ThemeColor(val id: String, @StringRes val title: Int, val light: Color, val dark: Color, val ink: Color, val accentLight: Color, val accentDark: Color) {
    VERDIGRIS("verdigris", R.string.theme_colour_verdigris, Color(0xFF218467), Color(0xFF006F53), Color(0xFFFFFFFF), Color(0xFF0A7659), Color(0xFF3FCFA4)),
    HARBOR("harbor", R.string.theme_colour_harbor, Color(0xFF4075AA), Color(0xFF2C6194), Color(0xFFFFFFFF), Color(0xFF32669A), Color(0xFF8CC3FC)),
    LAGOON("lagoon", R.string.theme_colour_lagoon, Color(0xFF208085), Color(0xFF006C70), Color(0xFFFFFFFF), Color(0xFF007176), Color(0xFF77CFD3)),
    SAGE("sage", R.string.theme_colour_sage, Color(0xFF4C7F5E), Color(0xFF386A4B), Color(0xFFFFFFFF), Color(0xFF3E7050), Color(0xFF97CDA9)),
    LAVENDER("lavender", R.string.theme_colour_lavender, Color(0xFF7167A8), Color(0xFF5D5292), Color(0xFFFFFFFF), Color(0xFF635898), Color(0xFFBCB3FA)),
    ROSE("rose", R.string.theme_colour_rose, Color(0xFF995C74), Color(0xFF834860), Color(0xFFFFFFFF), Color(0xFF894E66), Color(0xFFEAA7C0)),
    CLAY("clay", R.string.theme_colour_clay, Color(0xFF9B6049), Color(0xFF864C36), Color(0xFFFFFFFF), Color(0xFF8C523B), Color(0xFFEDAC93)),
    SLATE("slate", R.string.theme_colour_slate, Color(0xFF627389), Color(0xFF4F5F74), Color(0xFFFFFFFF), Color(0xFF54657A), Color(0xFFADC0D8)),
    HEATHER("heather", R.string.theme_colour_heather, Color(0xFF82668A), Color(0xFF6D5276), Color(0xFFFFFFFF), Color(0xFF73577B), Color(0xFFD0B1D9)),
}

/** Black and white's accent in light and dark: Rune's ink, and a graphite that holds on white paper. */
internal val MonoAccentLight = Color(0xFF242424)
internal val MonoAccentDark = Color(0xFF8C8C8C)
