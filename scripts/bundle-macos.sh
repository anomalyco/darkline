#!/bin/sh
# Make a macOS .app from the release build, signed ad hoc (or with READER_CODESIGN_IDENTITY). The
# name and bundle id come from apps/desktop/src/brand.rs, the one place they are spelled.
#   scripts/bundle-macos.sh               target/<profile>/<Name>.app, for this Mac
#   scripts/bundle-macos.sh --universal   target/universal/<profile>/<Name>.app, arm64 + x86_64
#   scripts/bundle-macos.sh --mas         target/mas/<profile>/<Name>.app, sandboxed App Store build
#   scripts/bundle-macos.sh --mas --universal   target/universal-mas/<profile>/<Name>.app
# BIN_DIR=<dir> bundles the reader-desktop built there instead of building it, and puts the .app
# there. READER_CODESIGN_IDENTITY=none leaves the linker's ad hoc signature, for a build without
# codesign (packaging/nix).
# In --mas mode, MAS_APP_IDENTITY signs with the App Store distribution identity and sandbox
# entitlements; MAS_PROVISIONING_PROFILE embeds the profile, MAS_INSTALLER_IDENTITY builds a signed
# .pkg, and MAS_KEYCHAIN and MAS_TEAM_ID select the keychain and team.
# The CLI isn't in the bundle: it's a download of its own (scripts/package-cli.sh, install.sh).
set -eu
cd "$(dirname "$0")/.."
ROOT=$PWD
. scripts/brand.sh
UNIVERSAL=0
MAS=0
while [ $# -gt 0 ]; do
  case "$1" in
    --universal) UNIVERSAL=1 ;;
    --mas) MAS=1 ;;
    *)
      echo "usage: $0 [--universal] [--mas]" >&2
      exit 2
      ;;
  esac
  shift
done
# The shipping profile (fat LTO, Cargo.toml); PROFILE=release for a quicker local bundle.
PROFILE=${PROFILE:-dist}
if [ "$MAS" = 1 ]; then
  # App Store builds carry no release build stamp.
  unset READER_VERSION READER_RELEASE_SEQUENCE
  MAS_FEATURES="gpu,threads,fs,system-fonts,ocr-native,printing,scanner,mas"
  if [ -n "${BIN_DIR:-}" ]; then
    OUT=$BIN_DIR
    BIN="$BIN_DIR/reader-desktop"
  elif [ "$UNIVERSAL" = 1 ]; then
    # Build each target sequentially so two fat-LTO links never peak RAM together and thrash swap on CI runners.
    cargo build --locked --profile "$PROFILE" -p reader-desktop --no-default-features --features "$MAS_FEATURES" --target aarch64-apple-darwin
    cargo build --locked --profile "$PROFILE" -p reader-desktop --no-default-features --features "$MAS_FEATURES" --target x86_64-apple-darwin
    OUT="target/universal-mas/$PROFILE"
    BIN="$OUT/reader-desktop"
    mkdir -p "$OUT"
    lipo -create -output "$BIN" "$TARGET/aarch64-apple-darwin/$PROFILE/reader-desktop" "$TARGET/x86_64-apple-darwin/$PROFILE/reader-desktop"
  else
    cargo build --locked --profile "$PROFILE" -p reader-desktop --no-default-features --features "$MAS_FEATURES"
    OUT="target/mas/$PROFILE"
    BIN="$TARGET/$PROFILE/reader-desktop"
  fi
elif [ "$UNIVERSAL" = 1 ]; then
  # Build each target sequentially so two fat-LTO links never peak RAM together and thrash swap on CI runners.
  cargo build --locked --profile "$PROFILE" -p reader-desktop --target aarch64-apple-darwin
  cargo build --locked --profile "$PROFILE" -p reader-desktop --target x86_64-apple-darwin
  OUT="target/universal/$PROFILE"
  BIN="$OUT/reader-desktop"
  mkdir -p "$OUT"
  lipo -create -output "$BIN" "$TARGET/aarch64-apple-darwin/$PROFILE/reader-desktop" "$TARGET/x86_64-apple-darwin/$PROFILE/reader-desktop"
else
  if [ -n "${BIN_DIR:-}" ]; then
    OUT=$BIN_DIR
    BIN="$BIN_DIR/reader-desktop"
  else
    cargo build --locked --profile "$PROFILE" -p reader-desktop
    OUT="target/$PROFILE"
    BIN="$TARGET/$PROFILE/reader-desktop"
  fi
fi
# CFBundleVersion must be numbers: a dev build's run number, else X.Y.Z as one number (Hex's).
case "$VERSION" in
  0.0.0-dev-[0-9]*) BUILD=${VERSION#0.0.0-dev-} ;;
  *) BUILD=$(printf '%s\n' "${VERSION%%-*}" | awk -F. '{ print ($1 * 10000) + ($2 * 100) + $3 }') ;;
esac
APP="$OUT/$NAME.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/$NAME"
# The App Store requires a 1024x1024 app icon with no alpha channel; the iOS asset is RGB.
if [ "$MAS" = 1 ]; then
  cp apps/desktop/assets/PrivacyInfo.xcprivacy "$APP/Contents/Resources/PrivacyInfo.xcprivacy"
  MAS_ICON="$ROOT/apps/ios/Sources/Assets.xcassets/AppIcon.appiconset/icon-1024.png"
  [ -f "$MAS_ICON" ] || { echo "bundle-macos.sh: missing $MAS_ICON" >&2; exit 1; }
  if command -v sips >/dev/null 2>&1; then
    MAS_ICON_ALPHA=$(sips -g hasAlpha "$MAS_ICON" 2>/dev/null | awk '/hasAlpha:/{print $2}')
    MAS_ICON_W=$(sips -g pixelWidth "$MAS_ICON" 2>/dev/null | awk '/pixelWidth:/{print $2}')
    MAS_ICON_H=$(sips -g pixelHeight "$MAS_ICON" 2>/dev/null | awk '/pixelHeight:/{print $2}')
    if [ "$MAS_ICON_ALPHA" != no ] || [ "$MAS_ICON_W" != 1024 ] || [ "$MAS_ICON_H" != 1024 ]; then
      echo "bundle-macos.sh: $MAS_ICON must be 1024x1024 with no alpha (hasAlpha=$MAS_ICON_ALPHA pixelWidth=$MAS_ICON_W pixelHeight=$MAS_ICON_H)" >&2
      exit 1
    fi
  elif command -v file >/dev/null 2>&1; then
    MAS_ICON_INFO=$(file -b "$MAS_ICON")
    case "$MAS_ICON_INFO" in
      *"1024 x 1024"*) ;;
      *)
        echo "bundle-macos.sh: $MAS_ICON is not 1024x1024: $MAS_ICON_INFO" >&2
        exit 1
        ;;
    esac
    case "$MAS_ICON_INFO" in
      *RGBA*|*[Aa]lpha*)
        echo "bundle-macos.sh: $MAS_ICON must have no alpha channel: $MAS_ICON_INFO" >&2
        exit 1
        ;;
    esac
  else
    echo "bundle-macos.sh: sips or file is required to check $MAS_ICON" >&2
    exit 1
  fi
  cp "$MAS_ICON" "$APP/Contents/Resources/icon-1024.png"
  chmod 644 "$APP/Contents/Resources/icon-1024.png"
fi
# The icon (apps/desktop/assets/icon): the flat .icns stays as CFBundleIconFile for macOS 13-15,
# and Xcode's actool compiles AppIcon.icon into Assets.car (CFBundleIconName = AppIcon) so
# macOS 26+ renders automatic Light, Dark, Clear and Tinted Dock/Finder icons.
cp apps/desktop/assets/icon/icon.icns "$APP/Contents/Resources/icon.icns"
cp apps/desktop/assets/icon/pdf-doc.icns "$APP/Contents/Resources/pdf-doc.icns"
WORK_TMP=""
trap '[ -n "$WORK_TMP" ] && rm -rf "$WORK_TMP"' EXIT
ICON_NAME_PLIST=""
if xcrun --find actool >/dev/null 2>&1; then
  WORK_TMP=$(mktemp -d)
  xcrun actool "$ROOT/apps/desktop/assets/icon/AppIcon.icon" \
    --compile "$WORK_TMP" \
    --app-icon AppIcon \
    --include-all-app-icons \
    --enable-on-demand-resources NO \
    --development-region en \
    --target-device mac \
    --platform macosx \
    --minimum-deployment-target 13.0 \
    --output-format human-readable-text \
    --notices --warnings --errors \
    --output-partial-info-plist "$WORK_TMP/partial.plist" >&2
  [ -s "$WORK_TMP/Assets.car" ] || { echo "bundle-macos.sh: actool did not produce Assets.car" >&2; exit 1; }
  cp "$WORK_TMP/Assets.car" "$APP/Contents/Resources/Assets.car"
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
MAS_PLIST_KEYS=""
BONJOUR_SERVICES='<string>_uscan._tcp</string><string>_uscans._tcp</string>'
DOC_TYPE_ROLE='      <key>CFBundleTypeRole</key><string>Viewer</string>'
if [ "$MAS" = 1 ]; then
  MAS_PLIST_KEYS='
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleSupportedPlatforms</key><array><string>MacOSX</string></array>
  <key>NSPrincipalClass</key><string>NSApplication</string>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>ITSAppUsesNonExemptEncryption</key><false/>
  <key>NSHumanReadableCopyright</key><string>Copyright (c) 2026 Anomaly Innovations, Inc. All rights reserved.</string>'
  BONJOUR_SERVICES='<string>_uscan._tcp</string>'
  DOC_TYPE_ROLE='      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>CFBundleTypeExtensions</key><array><string>pdf</string></array>
      <key>CFBundleTypeMIMETypes</key><array><string>application/pdf</string></array>'
fi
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
  <key>CFBundlePackageType</key><string>APPL</string>${MAS_PLIST_KEYS}
  <key>NSHighResolutionCapable</key><true/>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleLocalizations</key><array>$LOCALIZATIONS</array>
  <key>NSLocalNetworkUsageDescription</key><string>$NAME looks for scanners on your network, to scan pages into a PDF.</string>
  <key>NSBonjourServices</key><array>${BONJOUR_SERVICES}</array>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>PDF document</string>
      <key>CFBundleTypeIconFile</key><string>pdf-doc.icns</string>
${DOC_TYPE_ROLE}
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key><array><string>com.adobe.pdf</string></array>
    </dict>
    <dict>
      <key>CFBundleTypeName</key><string>EPUB publication</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key><array><string>org.idpf.epub-container</string></array>
    </dict>
  </array>
</dict>
</plist>
EOF
if [ "$MAS" = 1 ]; then
  if command -v plutil >/dev/null 2>&1; then
    plutil -lint "$APP/Contents/Info.plist" "$APP/Contents/Resources/PrivacyInfo.xcprivacy" >&2
  fi
  # Strip Finder metadata and stray resource forks before signing.
  xattr -cr "$APP" 2>/dev/null || true
  find "$APP" -name .DS_Store -type f -exec rm -f {} + 2>/dev/null || true
  if [ -n "${MAS_PROVISIONING_PROFILE:-}" ]; then
    [ -f "$MAS_PROVISIONING_PROFILE" ] ||
      { echo "bundle-macos.sh: missing provisioning profile $MAS_PROVISIONING_PROFILE" >&2; exit 1; }
    cp "$MAS_PROVISIONING_PROFILE" "$APP/Contents/embedded.provisionprofile"
    chmod 644 "$APP/Contents/embedded.provisionprofile"
  fi
  if [ -n "${MAS_INSTALLER_IDENTITY:-}" ] && [ -z "${MAS_APP_IDENTITY:-}" ]; then
    echo "bundle-macos.sh: MAS_INSTALLER_IDENTITY requires MAS_APP_IDENTITY to sign the app before packaging" >&2
    exit 1
  fi
  BASE_ENT="$ROOT/scripts/mas-entitlements.plist"
  ENT="$BASE_ENT"
  if [ -n "${MAS_APP_IDENTITY:-}" ]; then
    if [ -n "${MAS_INSTALLER_IDENTITY:-}" ] && [ -z "${MAS_PROVISIONING_PROFILE:-}" ]; then
      echo "bundle-macos.sh: MAS_INSTALLER_IDENTITY requires MAS_PROVISIONING_PROFILE (the .pkg needs embedded.provisionprofile)" >&2
      exit 1
    fi
    [ -n "$WORK_TMP" ] || WORK_TMP=$(mktemp -d)
    PROFILE_PLIST=""
    if [ -n "${MAS_PROVISIONING_PROFILE:-}" ]; then
      PROFILE_PLIST="$WORK_TMP/profile.plist"
      if ! security cms -D -i "$MAS_PROVISIONING_PROFILE" > "$PROFILE_PLIST" 2>/dev/null || [ ! -s "$PROFILE_PLIST" ]; then
        echo "bundle-macos.sh: failed to decode provisioning profile $MAS_PROVISIONING_PROFILE" >&2
        exit 1
      fi
    fi
    TEAM_ID=${MAS_TEAM_ID:-}
    if [ -z "$TEAM_ID" ] && [ -n "$PROFILE_PLIST" ]; then
      TEAM_ID=$(/usr/libexec/PlistBuddy -c 'Print :TeamIdentifier:0' "$PROFILE_PLIST" 2>/dev/null || true)
      if [ -z "$TEAM_ID" ]; then
        TEAM_ID=$(/usr/libexec/PlistBuddy -c 'Print :TeamIdentifier' "$PROFILE_PLIST" 2>/dev/null || true)
      fi
    fi
    if [ -z "$TEAM_ID" ]; then
      echo "bundle-macos.sh: could not determine the team id; set MAS_PROVISIONING_PROFILE or MAS_TEAM_ID" >&2
      exit 1
    fi
    if [ -n "$PROFILE_PLIST" ]; then
      PROFILE_APP_ID=$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:com.apple.application-identifier' "$PROFILE_PLIST" 2>/dev/null || true)
      if [ -z "$PROFILE_APP_ID" ]; then
        PROFILE_APP_ID=$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:application-identifier' "$PROFILE_PLIST" 2>/dev/null || true)
      fi
      if [ -z "$PROFILE_APP_ID" ]; then
        echo "bundle-macos.sh: provisioning profile has no application-identifier entitlement; expected $TEAM_ID.$ID or $TEAM_ID.*" >&2
        exit 1
      fi
      if [ "$PROFILE_APP_ID" != "$TEAM_ID.$ID" ] && [ "$PROFILE_APP_ID" != "$TEAM_ID.*" ]; then
        echo "bundle-macos.sh: provisioning profile application-identifier '$PROFILE_APP_ID' does not match $TEAM_ID.$ID or $TEAM_ID.*" >&2
        exit 1
      fi
    fi
    ENT="$WORK_TMP/mas-entitlements.plist"
    cp "$BASE_ENT" "$ENT"
    /usr/libexec/PlistBuddy -c "Add :com.apple.application-identifier string $TEAM_ID.$ID" "$ENT" >/dev/null
    /usr/libexec/PlistBuddy -c "Add :com.apple.developer.team-identifier string $TEAM_ID" "$ENT" >/dev/null
    mas_codesign() {
      _ent=$1
      _target=$2
      if [ -n "${MAS_KEYCHAIN:-}" ]; then
        if [ -n "$_ent" ]; then
          codesign --force --timestamp --keychain "$MAS_KEYCHAIN" --entitlements "$_ent" --sign "$MAS_APP_IDENTITY" "$_target" >&2
        else
          codesign --force --timestamp --keychain "$MAS_KEYCHAIN" --sign "$MAS_APP_IDENTITY" "$_target" >&2
        fi
      else
        if [ -n "$_ent" ]; then
          codesign --force --timestamp --entitlements "$_ent" --sign "$MAS_APP_IDENTITY" "$_target" >&2
        else
          codesign --force --timestamp --sign "$MAS_APP_IDENTITY" "$_target" >&2
        fi
      fi
    }
    INHERIT_ENT="$WORK_TMP/mas-inherit-entitlements.plist"
    cat > "$INHERIT_ENT" <<'INHERIT_EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>com.apple.security.app-sandbox</key>
  <true/>
  <key>com.apple.security.inherit</key>
  <true/>
</dict>
</plist>
INHERIT_EOF
    # Sign nested code inside-out: libraries and frameworks without entitlements, nested helpers
    # with sandbox-inherit entitlements (never the parent's application-identifier).
    find "$APP/Contents" -type f -exec sh -c 'for f; do case "$(file -b "$f")" in *Mach-O*) printf "%s\n" "$f" ;; esac; done' _ {} + |
      awk -F/ '{ print NF "\t" $0 }' | sort -rn | cut -f2- |
      while IFS= read -r f; do
        [ "$f" = "$APP/Contents/MacOS/$NAME" ] && continue
        case "$f" in
          *.dylib|*.so|*.framework/*) mas_codesign "" "$f" || exit 1 ;;
          *) mas_codesign "$INHERIT_ENT" "$f" || exit 1 ;;
        esac
      done
    find "$APP/Contents" -mindepth 1 -type d \( -name '*.framework' -o -name '*.app' -o -name '*.appex' -o -name '*.xpc' -o -name '*.bundle' \) |
      awk -F/ '{ print NF "\t" $0 }' | sort -rn | cut -f2- |
      while IFS= read -r b; do
        case "$b" in
          *.framework) mas_codesign "" "$b" || exit 1 ;;
          *) mas_codesign "$INHERIT_ENT" "$b" || exit 1 ;;
        esac
      done
    mas_codesign "$ENT" "$APP/Contents/MacOS/$NAME"
    mas_codesign "$ENT" "$APP"
  elif [ "${READER_CODESIGN_IDENTITY:-}" = none ]; then
    echo "$APP"
    exit 0
  else
    codesign --force --entitlements "$ROOT/scripts/mas-entitlements.plist" --sign - "$APP" >&2
  fi
  codesign --verify --deep --strict "$APP" >&2
  if [ -n "${MAS_APP_IDENTITY:-}" ] && [ -n "${MAS_INSTALLER_IDENTITY:-}" ]; then
    if [ "$UNIVERSAL" = 1 ]; then PKG_SUFFIX="mas-universal"; else PKG_SUFFIX="mas"; fi
    PKG="$OUT/$NAME-$VERSION-$PKG_SUFFIX.pkg"
    rm -f "$PKG"
    if [ -n "${MAS_KEYCHAIN:-}" ]; then
      productbuild --component "$APP" /Applications --keychain "$MAS_KEYCHAIN" --sign "$MAS_INSTALLER_IDENTITY" --timestamp "$PKG" >&2
    else
      productbuild --component "$APP" /Applications --sign "$MAS_INSTALLER_IDENTITY" --timestamp "$PKG" >&2
    fi
    pkgutil --check-signature "$PKG" >&2
    echo "bundle-macos.sh: wrote $PKG" >&2
  fi
  echo "$APP"
else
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
fi
