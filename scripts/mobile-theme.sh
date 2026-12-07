#!/bin/sh
# The mobile apps' colours from Rune's theme (rune-theme-opencode's assets/theme.json, at the rev
# Cargo.lock has for it): Android's (apps/android/app/src/main/kotlin/reader/app/ui/RuneColors.kt)
# and iOS's asset catalog colour sets (apps/ios/Sources/Assets.xcassets/<Name>.colorset); the theme
# colours (THEME below) for all three apps; then the stamp scripts/guardrails.sh checks
# (apps/mobile-theme.sum). Run it after moving Rune's rev, or to take another of its colours (the
# list below), or after changing THEME.
#   scripts/mobile-theme.sh
set -eu
cd "$(dirname "$0")/.."
. scripts/mobile-sum.sh
manifest=$(cargo metadata --format-version 1 | grep -o '"manifest_path":"[^"]*/themes/opencode/Cargo.toml"' | head -1 | cut -d'"' -f4)
theme=$(dirname "$manifest")/assets/theme.json
[ -f "$theme" ] || { echo "no Rune theme at $theme" >&2; exit 2; }
rev=$(grep -A2 '^name = "rune-theme-opencode"' Cargo.lock | sed -n 's/.*#\([0-9a-f]\{7\}\).*/\1/p')

# The colours taken: the apps' name, then the theme's key in each appearance's section; a key
# "shadow:<name>:<n>" is the n-th colour of one of the theme's shadows (its layers, in order).
# focus is Rune's text accent, as the desktop's ring is (chrome::kit): its border-focus is 2.73:1 on
# white in light, under the 3:1 a focus indicator needs; the accent is 5.19:1, and the same in dark.
# contrast and onContrast are the desktop's primary button (Submit, chrome::kit): near-black with
# white in light, near-white with near-black in dark (12.9:1); bg-contrast's dark grey read as off.
COLOURS='
bgBase v2-background-bg-base
bgDeep v2-background-bg-deep
layer01 v2-background-bg-layer-01
layer02 v2-background-bg-layer-02
layer03 v2-background-bg-layer-03
text v2-text-text-base
textMuted v2-text-text-muted
textFaint v2-text-text-faint
icon v2-icon-icon-base
border v2-border-border-base
borderMuted v2-border-border-muted
borderStrong v2-border-border-strong
accent v2-background-bg-accent
textAccent v2-text-text-accent
focus v2-text-text-accent
danger v2-state-fg-danger
dangerBg v2-state-bg-danger
contrast v2-background-bg-icon-button-contrast
onContrast v2-text-text-inverse
buttonNeutral v2-background-bg-button-neutral
buttonNeutralTop shadow:v2-elevation-button-neutral:1
buttonNeutralRing shadow:v2-elevation-button-neutral:2
buttonNeutralShadow shadow:v2-elevation-button-neutral:3
amber9 amber-light-9
'
# iOS's colour sets: the apps' name, then its set's name (AccentColor, the tint: Rune's text; none
# other named Accent: Xcode's asset symbols drop a trailing Color, so it would clash with the tint's).
IOS='
text AccentColor
contrast Contrast
onContrast OnContrast
buttonNeutral ButtonNeutral
buttonNeutralTop ButtonNeutralTop
buttonNeutralRing ButtonNeutralRing
buttonNeutralShadow ButtonNeutralShadow
bgBase BgBase
layer01 Layer01
layer02 Layer02
layer03 Layer03
textMuted TextMuted
textFaint TextFaint
icon Icon
border Border
borderStrong BorderStrong
danger Danger
'
# The theme colours (Settings ▸ Theme colour): the brand's Verdigris, then msg-bot's palette (its
# packages/web/src/ui/logic/theme.ts): each one's id (the setting's value), then its OKLCH hue and
# chroma, and optionally its accents in light and dark as RRGGBB in place of the lightnesses below. Its primary is that colour at
# msg-bot's --primary lightness, .55 in light and .48 in dark, with white on it (its --primary-ink):
# 4.66:1 or more in light, 6.21:1 or more in dark. Its accent, what marks meaning (the selection,
# focus, the current page, the active tool, progress), is msg-bot's --accent: lightness .50 in light
# and .80 in dark, 5.5:1 or more against the page and surfaces in both. Made once here for the desktop
# (apps/desktop/src/theme_color/colors.rs), Android (ThemeColors.kt beside RuneColors.kt) and iOS
# (apps/ios/Sources/Support/ThemeColors.swift).
# Verdigris is the brand's (its palette): #3FCFA4, "accent on dark", and its light step
# #0A7659, "accent on light", are its accents as they stand (4.83:1 or more on the light surfaces,
# 5.78:1 or more on the dark). #3FCFA4 itself is too light to carry white (1.97:1), so the primaries
# are its hue and the light step's chroma at msg-bot's lightnesses: #218467 (4.60:1) and #006F53 (6.18:1).
THEME='
verdigris 168.7 .100 0A7659 3FCFA4
harbor 250 .10
lagoon 200 .085
sage 155 .075
lavender 290 .10
rose 355 .085
clay 42 .085
slate 255 .040
heather 318 .065
'
INK=FFFFFF
# Black and white's accent (no theme colour), light then dark, what marks meaning as a theme
# colour's accent does, neutral. Light's is Rune's ink, its primary there (bg-icon-button-contrast):
# 15.5:1 on white, 12:1 or more on every light surface, sepia's paper included. Dark's is a graphite:
# what's marked on the pages (the selection's handles, fields, frames) sits on white paper in dark
# too, where Rune's near-white ink would be 1.38:1; #8C8C8C is 3.36:1 there and 3.38:1 or more on
# every dark surface (5.38:1 on the page).
MONO='242424 8C8C8C'
mono_light=${MONO% *} mono_dark=${MONO#* }

# Each "<appearance> <key> <#rrggbbaa>" in the theme: its colours, then each shadow's layers numbered.
all=$(awk '
  /^ "(light|dark)": \{/ { split($1, a, "\""); sec = a[2]; next }
  /^ "shadows": \{/ { sec = ""; sh = 1; next }
  sh && /^  "(light|dark)": \{/ { split($1, a, "\""); sec = a[2]; next }
  /^ ?\}/ { if (!sh) sec = "" }
  sec != "" && /^   ?"[^"]+": "/ {
    split($0, p, "\""); key = p[2]; val = p[4]
    if (!sh) { print sec, key, val; next }
    n = split(val, layer, ",")
    for (i = 1; i <= n; i++) { match(layer[i], /#[0-9a-f]+/); print sec, "shadow:" key ":" i, substr(layer[i], RSTART, RLENGTH) }
  }' "$theme")
pick() { printf '%s\n' "$all" | awk -v s="$1" -v k="$2" '$1 == s && $2 == k { print $3; exit }'; }
# #rrggbb[aa] as RRGGBBAA.
hex() { v=$(echo "$1" | tr a-f A-F | sed 's/^#//'); [ ${#v} = 6 ] && v=${v}FF; echo "$v"; }

kt=apps/android/app/src/main/kotlin/reader/app/ui/RuneColors.kt
{
  echo "// Made by scripts/mobile-theme.sh from Rune's theme (rune-theme-opencode $rev): edit the script, not this."
  echo "package reader.app.ui"
  echo
  echo "import androidx.compose.ui.graphics.Color"
  for a in light dark; do
    echo
    [ $a = light ] && obj=RuneLight || obj=RuneDark
    echo "/** Rune's colours, $a. */"
    echo "internal object $obj {"
    printf '%s\n' "$COLOURS" | while read -r name key; do
      [ -n "$name" ] || continue
      v=$(pick $a "$key"); [ -n "$v" ] || { echo "no $key in Rune's $a theme" >&2; exit 2; }
      v=$(hex "$v")
      echo "    val $name = Color(0x$(echo "$v" | cut -c7-8)$(echo "$v" | cut -c1-6))"
    done
    echo "}"
  done
} > "$kt.tmp"
mv "$kt.tmp" "$kt"

# A colour set: Rune's light value, then its dark one for the dark appearance.
# The shell reads the hex byte: awks differ (mawk and gawk read "0x…" as 0, BSD awk as hex).
component() { awk -v n="$(printf '%d' "0x$1")" 'BEGIN { printf "%.3f", n / 255 }'; }
colour() {
  v=$(hex "$1")
  printf '"color" : { "color-space" : "srgb", "components" : { "alpha" : "%s", "blue" : "%s", "green" : "%s", "red" : "%s" } }' \
    "$(component $(echo $v | cut -c7-8))" "$(component $(echo $v | cut -c5-6))" "$(component $(echo $v | cut -c3-4))" "$(component $(echo $v | cut -c1-2))"
}
printf '%s\n' "$IOS" | while read -r name set; do
  [ -n "$name" ] || continue
  key=$(printf '%s\n' "$COLOURS" | awk -v n="$name" '$1 == n { print $2 }')
  d=apps/ios/Sources/Assets.xcassets/$set.colorset; mkdir -p "$d"
  cat > "$d/Contents.json" <<EOF
{
  "colors" : [
    { $(colour "$(pick light "$key")"), "idiom" : "universal" },
    { "appearances" : [ { "appearance" : "luminosity", "value" : "dark" } ], $(colour "$(pick dark "$key")"), "idiom" : "universal" }
  ],
  "info" : { "author" : "scripts/mobile-theme.sh", "version" : 1 }
}
EOF
done

# OKLCH as sRGB, RRGGBB, as CSS's oklch() and msg-bot compute it: each channel clipped, then
# rounded half up.
oklch() {
  awk -v L="$1" -v C="$2" -v h="$3" '
    function ch(x) { x = x < 0 ? 0 : x > 1 ? 1 : x; x = x <= .0031308 ? 12.92 * x : 1.055 * x ^ (1 / 2.4) - .055; return int(255 * x + .5) }
    BEGIN {
      t = h * atan2(0, -1) / 180; a = C * cos(t); b = C * sin(t)
      l = (L + .3963377774 * a + .2158037573 * b) ^ 3; m = (L - .1055613458 * a - .0638541728 * b) ^ 3; s = (L - .0894841775 * a - 1.291485548 * b) ^ 3
      printf "%02X%02X%02X\n", ch(4.0767416621 * l - 3.3077115913 * m + .2309699292 * s), ch(-1.2684380046 * l + 2.6097574011 * m - .3413193965 * s), ch(-.0041960863 * l - .7034186147 * m + 1.707614701 * s)
    }'
}
# Each theme colour as "<id> <Id> <light RRGGBB> <dark RRGGBB> <accent light> <accent dark>".
theme=$(printf '%s\n' "$THEME" | while read -r id hue chroma accent_light accent_dark; do
  [ -n "$id" ] || continue
  echo "$id $(echo "$id" | awk '{ print toupper(substr($0, 1, 1)) substr($0, 2) }') $(oklch .55 "$chroma" "$hue") $(oklch .48 "$chroma" "$hue") ${accent_light:-$(oklch .50 "$chroma" "$hue")} ${accent_dark:-$(oklch .80 "$chroma" "$hue")}"
done)
n=$(printf '%s\n' "$theme" | grep -c .)
each() { printf '%s\n' "$theme" | while read -r id Id light dark accent_light accent_dark; do eval "echo \"$1\""; done; }

rs=apps/desktop/src/theme_color/colors.rs
mkdir -p "$(dirname "$rs")"
{
  echo "// Made by scripts/mobile-theme.sh from Verdigris and msg-bot's palette: edit the script, not this."
  echo
  echo "use super::ThemeColor;"
  echo "use reader_i18n::t;"
  echo
  echo "pub const ALL: [ThemeColor; $n] = ["
  each '    ThemeColor { id: \"$id\", name: t::theme_colour_$id, light: \"#$light\", dark: \"#$dark\", ink: \"#$INK\", accent_light: \"#$accent_light\", accent_dark: \"#$accent_dark\" },'
  echo "];"
  echo
  echo "/// Black and white's accent in light and dark: Rune's ink, and a graphite that holds on white paper."
  echo "pub const MONO_ACCENT_LIGHT: &str = \"#$mono_light\";"
  echo "pub const MONO_ACCENT_DARK: &str = \"#$mono_dark\";"
} > "$rs"

{
  echo "// Made by scripts/mobile-theme.sh from Verdigris and msg-bot's palette: edit the script, not this."
  echo "package reader.app.ui"
  echo
  echo "import androidx.annotation.StringRes"
  echo "import androidx.compose.ui.graphics.Color"
  echo "import reader.app.R"
  echo
  echo "/** The theme colours: each one's id (the setting's value), its name, its primary in light and dark, what's on it, and its accent in light and dark. */"
  echo "internal enum class ThemeColor(val id: String, @StringRes val title: Int, val light: Color, val dark: Color, val ink: Color, val accentLight: Color, val accentDark: Color) {"
  each '    $(echo $id | tr a-z A-Z)(\"$id\", R.string.theme_colour_$id, Color(0xFF$light), Color(0xFF$dark), Color(0xFF$INK), Color(0xFF$accent_light), Color(0xFF$accent_dark)),'
  echo "}"
  echo
  echo "/** Black and white's accent in light and dark: Rune's ink, and a graphite that holds on white paper. */"
  echo "internal val MonoAccentLight = Color(0xFF$mono_light)"
  echo "internal val MonoAccentDark = Color(0xFF$mono_dark)"
} > apps/android/app/src/main/kotlin/reader/app/ui/ThemeColors.kt

{
  echo "// Made by scripts/mobile-theme.sh from Verdigris and msg-bot's palette: edit the script, not this."
  echo
  echo "/// The theme colours: each one's id (the setting's value), its name, its primary in light and dark"
  echo "/// (sRGB), what's on it, and its accent in light and dark."
  echo "enum ThemeColor: String, CaseIterable, Identifiable, Sendable {"
  echo "    case $(printf '%s\n' "$theme" | cut -d' ' -f1 | paste -sd, - | sed 's/,/, /g')"
  echo
  echo "    var id: String { rawValue }"
  echo
  echo "    var name: String {"
  echo "        switch self {"
  each '        case .$id: Strings.themeColour$Id'
  echo "        }"
  echo "    }"
  for v in light dark accent_light accent_dark; do
    echo
    echo "    var $(echo $v | sed 's/_l/L/; s/_d/D/'): UInt32 {"
    echo "        switch self {"
    each "        case .\$id: 0x\$$v"
    echo "        }"
    echo "    }"
  done
  echo
  echo "    var ink: UInt32 { 0x$INK }"
  echo
  echo "    /// Black and white's accent in light and dark: Rune's ink, and a graphite that holds on white paper."
  echo "    static let monoAccentLight: UInt32 = 0x$mono_light"
  echo "    static let monoAccentDark: UInt32 = 0x$mono_dark"
  echo "}"
} > apps/ios/Sources/Support/ThemeColors.swift
[ "$(grep -c '#[0-9A-F]\{6\}", dark: "#[0-9A-F]\{6\}"' "$rs")" = "$n" ] || { echo "mobile-theme.sh: $rs is missing theme colours" >&2; exit 1; }

# Every colour made, and none all zeros in both appearances (one can be clear in one: a shadow's
# top in light): a missing key or a hex read as 0 leaves no stamp, and fails.
n=$(printf '%s\n' "$COLOURS" | grep -c .)
[ "$(grep -c '= Color(0x[0-9A-F]\{8\})$' "$kt")" = $((2 * n)) ] || { echo "mobile-theme.sh: $kt is missing colours" >&2; exit 1; }
zero=$(awk '$4 == "Color(0x00000000)" { z[$2]++ } END { for (k in z) if (z[k] == 2) print k }' "$kt")
[ -z "$zero" ] || { echo "mobile-theme.sh: $kt has colours all zero:" $zero >&2; exit 1; }
num='"[0-9]\.[0-9]\{3\}"'
printf '%s\n' "$IOS" | while read -r name set; do
  [ -n "$name" ] || continue
  c=$(grep -o "\"alpha\" : $num, \"blue\" : $num, \"green\" : $num, \"red\" : $num" "apps/ios/Sources/Assets.xcassets/$set.colorset/Contents.json" || true)
  [ "$(printf '%s\n' "$c" | grep -c .)" = 2 ] && printf '%s\n' "$c" | grep -vq '"0\.000".*"0\.000".*"0\.000".*"0\.000"' || { echo "mobile-theme.sh: $set's colours are missing or all zero" >&2; exit 1; }
done

mobile_theme_sum > apps/mobile-theme.sum
