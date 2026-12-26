#!/usr/bin/env bash
# Checks a macOS release (scripts/release-macos.sh's output, or .github/release/sign-macos.sh's)
# the way a Mac would, and runs it briefly, as Deadbolt's verify-macos-release.sh does (without
# its Touch ID helper and daemon). The Release workflow runs it on the build and, without
# secrets, on the signed files.
#
#   scripts/verify-macos-release.sh <dir> <version>
#
# - The DMG opens in its styled window (background, layout, volume icon) beside an Applications
#   link.
# - DMG and zip hold the same <Name>.app: the bundle identifier and version, arm64 and x86_64, an
#   intact signature (codesign --verify --deep --strict), and nothing but the app's own code. Signed with a Developer ID, the app
#   and DMG must also be notarized and stapled and pass Gatekeeper; ad hoc, they can't.
# - The app starts: a headless snapshot of its window (Rune's --snap).
# - The CLI tarballs hold only the CLI, thin for their architecture, which reports the version.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/brand.sh"

die() {
  echo "$*" >&2
  exit 1
}
[ $# -eq 2 ] || die "Usage: $0 <dir> <version>"
dir=$1
v=$2
dmg="$dir/$NAME-$v-macos-universal.dmg"
zip="$dir/$NAME-$v-macos-universal.zip"
check=$(mktemp -d)
trap 'hdiutil detach -quiet "$check/dmg" 2>/dev/null || true; rm -rf "$check"' EXIT

developer_id() {
  local info
  info=$(codesign -dv --verbose=2 "$1" 2>&1) || return 1
  grep -q '^Authority=Developer ID Application:' <<< "$info"
}

check_entitlements() {
  local target=$1
  shift
  local xml="$check/entitlements.plist"
  rm -f "$xml"
  codesign -d --entitlements - --xml "$@" "$target" 2>/dev/null > "$xml" ||
    die "Could not read entitlements from $target${*:+ ($*)}."
  [ "$(/usr/libexec/PlistBuddy -c 'Print :com.apple.security.cs.disable-library-validation' "$xml" 2>/dev/null || true)" = "true" ] ||
    die "$target${*:+ ($*)} is missing com.apple.security.cs.disable-library-validation."
}

check_app() {
  local app=$1 plist="$1/Contents/Info.plist"
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$plist")" = "$ID" ] || die "$app has the wrong identifier."
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist")" = "$v" ] || die "$app is not version $v."
  [ -s "$app/Contents/Resources/Assets.car" ] || die "$app has no Assets.car."
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIconName' "$plist")" = "AppIcon" ] || die "$app has the wrong CFBundleIconName."
  [ -s "$app/Contents/Resources/pdf-doc.icns" ] || die "$app has no pdf-doc.icns."
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleDocumentTypes:0:CFBundleTypeIconFile' "$plist")" = "pdf-doc.icns" ] || die "$app has the wrong CFBundleTypeIconFile."
  [ "$(lipo -archs "$app/Contents/MacOS/$NAME" | tr ' ' '\n' | LC_ALL=C sort | tr '\n' ' ')" = "arm64 x86_64 " ] ||
    die "$app is not universal (arm64 and x86_64)."
  codesign --verify --deep --strict --verbose=2 "$app"
  if developer_id "$app"; then
    local arch
    for arch in arm64 x86_64; do
      check_entitlements "$app" --architecture "$arch"
    done
    xcrun stapler validate "$app"
    spctl --assess --type execute --verbose=2 "$app"
  else
    echo "$app is signed ad hoc: Gatekeeper asks before the first launch of a downloaded copy."
  fi
}

if developer_id "$dmg" 2> /dev/null; then
  xcrun stapler validate "$dmg"
  spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
fi
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$check/dmg" "$dmg"
[ -L "$check/dmg/Applications" ] || die "The DMG has no Applications link."
# The installer window (apps/desktop/assets/dmg) and the volume's icon.
for file in .background.tiff .DS_Store .VolumeIcon.icns; do
  [ -f "$check/dmg/$file" ] || die "The DMG has no $file."
done
/usr/bin/ditto -x -k "$zip" "$check/zip"
check_app "$check/dmg/$NAME.app"
check_app "$check/zip/$NAME.app"
diff -qr "$check/dmg/$NAME.app" "$check/zip/$NAME.app"

# A headless frame of the window: the app starts, lays out and draws.
"$check/zip/$NAME.app/Contents/MacOS/$NAME" --snap "$check/snap.png" --size 800x600 --scale 1 > /dev/null 2>&1 ||
  die "$NAME.app did not start (--snap)."
[ "$(head -c 8 "$check/snap.png" | xxd -p)" = 89504e470d0a1a0a ] || die "$NAME.app's snapshot is not a PNG."

native=$(uname -m)
for pair in darwin-arm64=arm64 darwin-x64=x86_64; do
  platform=${pair%%=*} arch=${pair#*=}
  cli="$check/cli/$platform"
  mkdir -p "$cli"
  tar -xzf "$dir/$CLI-$v-$platform.tar.gz" -C "$cli"
  [ "$(cd "$cli" && echo *)" = "$CLI" ] || die "$platform's tarball must hold exactly $CLI."
  [ "$(lipo -archs "$cli/$CLI")" = "$arch" ] || die "$platform/$CLI is not a thin $arch Mach-O."
  codesign --verify --strict "$cli/$CLI"
  if developer_id "$cli/$CLI"; then
    check_entitlements "$cli/$CLI"
  fi
  if [ "$arch" = "$native" ]; then
    "$cli/$CLI" --version | grep -qxF "$CLI $v" || die "$platform/$CLI is not version $v."
  fi
done
echo "Verified $NAME $v for macOS."
