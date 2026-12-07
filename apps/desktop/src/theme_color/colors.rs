// Made by scripts/mobile-theme.sh from Verdigris and msg-bot's palette: edit the script, not this.

use super::ThemeColor;
use reader_i18n::t;

pub const ALL: [ThemeColor; 9] = [
    ThemeColor { id: "verdigris", name: t::theme_colour_verdigris, light: "#218467", dark: "#006F53", ink: "#FFFFFF", accent_light: "#0A7659", accent_dark: "#3FCFA4" },
    ThemeColor { id: "harbor", name: t::theme_colour_harbor, light: "#4075AA", dark: "#2C6194", ink: "#FFFFFF", accent_light: "#32669A", accent_dark: "#8CC3FC" },
    ThemeColor { id: "lagoon", name: t::theme_colour_lagoon, light: "#208085", dark: "#006C70", ink: "#FFFFFF", accent_light: "#007176", accent_dark: "#77CFD3" },
    ThemeColor { id: "sage", name: t::theme_colour_sage, light: "#4C7F5E", dark: "#386A4B", ink: "#FFFFFF", accent_light: "#3E7050", accent_dark: "#97CDA9" },
    ThemeColor { id: "lavender", name: t::theme_colour_lavender, light: "#7167A8", dark: "#5D5292", ink: "#FFFFFF", accent_light: "#635898", accent_dark: "#BCB3FA" },
    ThemeColor { id: "rose", name: t::theme_colour_rose, light: "#995C74", dark: "#834860", ink: "#FFFFFF", accent_light: "#894E66", accent_dark: "#EAA7C0" },
    ThemeColor { id: "clay", name: t::theme_colour_clay, light: "#9B6049", dark: "#864C36", ink: "#FFFFFF", accent_light: "#8C523B", accent_dark: "#EDAC93" },
    ThemeColor { id: "slate", name: t::theme_colour_slate, light: "#627389", dark: "#4F5F74", ink: "#FFFFFF", accent_light: "#54657A", accent_dark: "#ADC0D8" },
    ThemeColor { id: "heather", name: t::theme_colour_heather, light: "#82668A", dark: "#6D5276", ink: "#FFFFFF", accent_light: "#73577B", accent_dark: "#D0B1D9" },
];

/// Black and white's accent in light and dark: Rune's ink, and a graphite that holds on white paper.
pub const MONO_ACCENT_LIGHT: &str = "#242424";
pub const MONO_ACCENT_DARK: &str = "#8C8C8C";
