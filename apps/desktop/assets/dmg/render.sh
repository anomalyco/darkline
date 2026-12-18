#!/bin/sh
# Regenerates the installer window (a fixed 660×400 window: the app's icon, an arrow to
# Applications, on a warm paper background): background.tiff, its 660×400 pt picture at 1× and
# 2× (background.ts), and DS_Store, the Finder layout, taken from a throwaway image dmgbuild
# makes (layout.py), as Hex's packaging/macos/dmg/render.sh does. The DS_Store names the volume
# and the app, so run it again after a rename. Needs macOS, Bun and python3; dmgbuild is pinned
# and installed in a throwaway venv. To restyle, edit background.ts or layout.py, run this and
# commit what changed; .github/release/make-dmg.sh puts both files in every DMG.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$here/../../../.." && pwd)
. "$ROOT/scripts/brand.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/dmg-render.XXXXXX")
trap 'hdiutil detach -quiet "$work/mnt" 2>/dev/null || true; rm -rf "$work"' EXIT HUP INT TERM

# The caption in the app's typeface (Inter, from the Rune theme the app uses) when Cargo has it.
font=$(find "${CARGO_HOME:-$HOME/.cargo}/git/checkouts" -path '*themes/opencode/assets/fonts/InterVariable.ttf' 2>/dev/null | head -n 1 || true)
(cd "$here" && bun install --silent && NAME="$NAME" FONT="$font" OUT="$work" bun run background.ts)
tiffutil -cathidpicheck "$work/background@1x.png" "$work/background@2x.png" -out "$here/background.tiff" >/dev/null 2>&1

python3 -m venv "$work/venv"
"$work/venv/bin/pip" install --quiet --disable-pip-version-check dmgbuild==1.6.7
mkdir "$work/$NAME.app"
"$work/venv/bin/dmgbuild" -s "$here/layout.py" -D app="$work/$NAME.app" -D background="$here/background.tiff" \
  "$NAME" "$work/layout.dmg" >/dev/null
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$work/mnt" "$work/layout.dmg"
cp "$work/mnt/.DS_Store" "$here/DS_Store"
echo "Regenerated background.tiff and DS_Store for $NAME."
