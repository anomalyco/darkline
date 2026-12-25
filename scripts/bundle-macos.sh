#!/bin/sh
# Make a macOS .app from the release build, signed ad hoc (or with READER_CODESIGN_IDENTITY). The
# name and bundle id come from apps/desktop/src/brand.rs, the one place they are spelled.
#   scripts/bundle-macos.sh               target/<profile>/<Name>.app, for this Mac
#   scripts/bundle-macos.sh --universal   target/universal/<profile>/<Name>.app, arm64 + x86_64
# BIN_DIR=<dir> bundles the reader-desktop built there instead of building it, and puts the .app
# there. READER_CODESIGN_IDENTITY=none leaves the linker's ad hoc signature, for a build without
# codesign (packaging/nix).
# The CLI isn't in the bundle: it's a download of its own (scripts/package-cli.sh, install.sh).
set -eu
cd "$(dirname "$0")/.."
ROOT=$PWD
. scripts/brand.sh
# The shipping profile (fat LTO, Cargo.toml); PROFILE=release for a quicker local bundle.
PROFILE=${PROFILE:-dist}
case "${1:-}" in
  "")
    if [ -n "${BIN_DIR:-}" ]; then
      OUT=$BIN_DIR
      BIN="$BIN_DIR/reader-desktop"
    else
      cargo build --locked --profile "$PROFILE" -p reader-desktop
      OUT="target/$PROFILE"
      BIN="$TARGET/$PROFILE/reader-desktop"
    fi
    ;;
  --universal)
    # Build each target sequentially so two fat-LTO links never peak RAM together and thrash swap on CI runners.
    cargo build --locked --profile "$PROFILE" -p reader-desktop --target aarch64-apple-darwin
    cargo build --locked --profile "$PROFILE" -p reader-desktop --target x86_64-apple-darwin
    OUT="target/universal/$PROFILE"
    BIN="$OUT/reader-desktop"
    mkdir -p "$OUT"
    lipo -create -output "$BIN" "$TARGET/aarch64-apple-darwin/$PROFILE/reader-desktop" "$TARGET/x86_64-apple-darwin/$PROFILE/reader-desktop"
    ;;
  *)
    echo "usage: $0 [--universal]" >&2
    exit 2
    ;;
esac
# CFBundleVersion must be numbers: a dev build's run number, else X.Y.Z as one number (Hex's).
case "$VERSION" in
  0.0.0-dev-[0-9]*) BUILD=${VERSION#0.0.0-dev-} ;;
  *) BUILD=$(printf '%s\n' "${VERSION%%-*}" | awk -F. '{ print ($1 * 10000) + ($2 * 100) + $3 }') ;;
esac
APP="$OUT/$NAME.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/$NAME"
# The icon (apps/desktop/assets/icon): the flat .icns stays as CFBundleIconFile for macOS 13-15,
# and Xcode's actool compiles AppIcon.icon into Assets.car (CFBundleIconName = AppIcon) so
# macOS 26+ renders automatic Light, Dark, Clear and Tinted Dock/Finder icons.
cp apps/desktop/assets/icon/icon.icns "$APP/Contents/Resources/icon.icns"
ICON_TMP=""
trap '[ -n "$ICON_TMP" ] && rm -rf "$ICON_TMP"' EXIT
ICON_NAME_PLIST=""
if xcrun --find actool >/dev/null 2>&1; then
  ICON_TMP=$(mktemp -d)
  xcrun actool "$ROOT/apps/desktop/assets/icon/AppIcon.icon" \
    --compile "$ICON_TMP" \
    --app-icon AppIcon \
    --include-all-app-icons \
    --enable-on-demand-resources NO \
    --development-region en \
    --target-device mac \
    --platform macosx \
    --minimum-deployment-target 13.0 \
    --output-format human-readable-text \
    --notices --warnings --errors \
    --output-partial-info-plist "$ICON_TMP/partial.plist" >&2
  [ -s "$ICON_TMP/Assets.car" ] || { echo "bundle-macos.sh: actool did not produce Assets.car" >&2; exit 1; }
  cp "$ICON_TMP/Assets.car" "$APP/Contents/Resources/Assets.car"
  ICON_NAME_PLIST='
  <key>CFBundleIconName</key><string>AppIcon</string>'
else
  echo "bundle-macos.sh: xcrun actool not found; shipping icon.icns without macOS 26 Assets.car" >&2
fi
# PP-OCR models (optional on macOS, where Apple Vision is the default): BUNDLE_OCR_MODELS=1
# copies the detection and recognition models (31 MB) from crates/ocr/scripts/fetch-models.sh's
# directory into the bundle, for vertical CJK and as a fallback.
if [ "${BUNDLE_OCR_MODELS:-0}" = 1 ]; then
  M="${READER_OCR_MODELS:-$HOME/.cache/reader-ocr/models}"
  mkdir -p "$APP/Contents/Resources/ocr-models"
  for m in PP-OCRv6_small_det PP-OCRv6_small_rec; do cp -R "$M/$m" "$APP/Contents/Resources/ocr-models/"; done
fi
# The languages the app speaks (crates/i18n/locales), so macOS treats it as localised: the
# per-app language in System Settings lists them, and NSLocale.preferredLanguages follows it.
# Scanner discovery browses eSCL's services through Bonjour (crates/scan/src/escl/dnssd_macos.rs):
# macOS asks once whether the app may find devices on the local network, saying why.
LOCALIZATIONS=$(for f in "$ROOT"/crates/i18n/locales/*.ftl; do printf '<string>%s</string>' "$(basename "$f" .ftl)"; done)
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$NAME</string>
  <key>CFBundleDisplayName</key><string>$NAME</string>
  <key>CFBundleIdentifier</key><string>$ID</string>
  <key>CFBundleExecutable</key><string>$NAME</string>
  <key>CFBundleIconFile</key><string>icon</string>${ICON_NAME_PLIST}
  <key>CFBundleVersion</key><string>$BUILD</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleLocalizations</key><array>$LOCALIZATIONS</array>
  <key>NSLocalNetworkUsageDescription</key><string>$NAME looks for scanners on your network, to scan pages into a PDF.</string>
  <key>NSBonjourServices</key><array><string>_uscan._tcp</string><string>_uscans._tcp</string></array>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>PDF document</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key><array><string>com.adobe.pdf</string></array>
    </dict>
    <dict>
      <key>CFBundleTypeName</key><string>Image</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key><array><string>public.image</string><string>public.camera-raw-image</string></array>
    </dict>
  </array>
</dict>
</plist>
EOF
# Ad hoc, as Deadbolt's and Hex's build jobs sign: the Release workflow's sign-macos job signs
# with the Developer ID when it has one (.github/release/sign-macos.sh).
IDENTITY=${READER_CODESIGN_IDENTITY:--}
if [ "$IDENTITY" = none ]; then
  echo "$APP"
  exit 0
fi
if [ "$IDENTITY" = - ]; then
  codesign --force --sign - "$APP" >&2
else
  codesign --force --timestamp --options runtime --entitlements "$ROOT/.github/release/macos-entitlements.plist" --sign "$IDENTITY" "$APP" >&2
fi
codesign --verify --deep --strict "$APP" >&2
echo "$APP"
