#!/usr/bin/env bash
# sign-macos.sh <build dir> <out dir>: signs the macOS release that scripts/release-macos.sh built
# (ad hoc) with the Developer ID (hardened runtime, secure timestamp), notarizes it, and writes
# into <out dir> the same files, signed (Deadbolt's sign-macos.sh, without its Touch ID helper):
#
#   <cli>-<version>-darwin-arm64.tar.gz      the CLI, signed and notarized (not stapled: bare
#   <cli>-<version>-darwin-x64.tar.gz        Mach-O files cannot hold a ticket)
#   <Name>-<version>-macos-universal.zip     <Name>.app, notarized
#                                            and stapled
#   <Name>-<version>-macos-universal.dmg     signed, notarized, stapled
#
# Everything here is data: nothing from the build is ever run.
#
# Environment: RELEASE_VERSION, RELEASE_SIGNING_IDENTITY, RELEASE_KEYCHAIN, RELEASE_NOTARY_KEY
# (macos-credentials.sh), RELEASE_NOTARY_KEY_ID, RELEASE_NOTARY_ISSUER.
. "$(dirname "$0")/lib.sh"

build=$(cd "$1" && pwd)
out=$2
v=$RELEASE_VERSION
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"

# Hardened Runtime Library Validation otherwise blocks dlopen() of third-party PKCS#11 libraries.
# Used only for the CLI Mach-O binaries (darwin-arm64, darwin-x64) and $app (<Name>.app); the DMG
# is signed separately without --entitlements or --options runtime.
entitlements="$(cd "$(dirname "$0")" && pwd)/macos-entitlements.plist"
{ [ -f "$entitlements" ] && [ ! -L "$entitlements" ]; } || die "Missing $entitlements."

sign() {
  codesign --force --timestamp --options runtime --entitlements "$entitlements" --keychain "$RELEASE_KEYCHAIN" --sign "$RELEASE_SIGNING_IDENTITY" "$@"
}
check_entitlements() {
  local target=$1
  shift
  local xml="$work/entitlements.plist"
  rm -f "$xml"
  codesign -d --entitlements - --xml "$@" "$target" 2>/dev/null > "$xml" ||
    die "Could not read entitlements from $target${*:+ ($*)}."
  [ "$(/usr/libexec/PlistBuddy -c 'Print :com.apple.security.cs.disable-library-validation' "$xml" 2>/dev/null || true)" = "true" ] ||
    die "$target${*:+ ($*)} is missing com.apple.security.cs.disable-library-validation."
}
notarize() {
  local result="$work/notary.json"
  xcrun notarytool submit "$1" --key "$RELEASE_NOTARY_KEY" --key-id "$RELEASE_NOTARY_KEY_ID" \
    --issuer "$RELEASE_NOTARY_ISSUER" --wait --timeout 45m --output-format json > "$result" || true
  if [ "$(jq -r '.status // empty' "$result")" != Accepted ]; then
    cat "$result" >&2
    id=$(jq -r '.id // empty' "$result")
    [ -z "$id" ] || xcrun notarytool log "$id" --key "$RELEASE_NOTARY_KEY" --key-id "$RELEASE_NOTARY_KEY_ID" \
      --issuer "$RELEASE_NOTARY_ISSUER" >&2 || true
    die "Notarization of $(basename "$1") was not accepted."
  fi
  echo "Notarized $(basename "$1") ($(jq -r .id "$result"))."
}

# ---- The CLI tarballs -------------------------------------------------------

for pair in darwin-arm64=arm64 darwin-x64=x86_64; do
  platform=${pair%%=*} arch=${pair#*=}
  tarball="$build/$CLI-$v-$platform.tar.gz"
  [ -f "$tarball" ] || die "The macOS build has no $CLI-$v-$platform.tar.gz."
  dir="$work/cli/$platform"
  mkdir -p "$dir"
  tar -xzf "$tarball" -C "$dir"
  [ "$(cd "$dir" && find . -mindepth 1 | sed 's|^\./||' | tr '\n' ' ')" = "$CLI " ] || die "$platform must hold exactly $CLI."
  [ "$(lipo -archs "$dir/$CLI")" = "$arch" ] || die "$platform/$CLI is not a thin $arch Mach-O."
  sign --identifier "$ID.cli" "$dir/$CLI"
  codesign --verify --strict "$dir/$CLI"
  check_entitlements "$dir/$CLI"
done
/usr/bin/ditto -c -k --sequesterRsrc "$work/cli" "$work/cli-notarize.zip"
notarize "$work/cli-notarize.zip"
for platform in darwin-arm64 darwin-x64; do
  COPYFILE_DISABLE=1 tar -czf "$out/$CLI-$v-$platform.tar.gz" -C "$work/cli/$platform" "$CLI"
done

# ---- The app ----------------------------------------------------------------

zip="$out/$NAME-$v-macos-universal.zip"
dmg="$out/$NAME-$v-macos-universal.dmg"
/usr/bin/ditto -x -k "$build/$NAME-$v-macos-universal.zip" "$work/unpacked"
app="$work/unpacked/$NAME.app"
if [ ! -d "$app" ] || [ "$(find "$work/unpacked" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')" != 1 ]; then
  die "The macOS build must hold exactly $NAME.app."
fi
plist() { /usr/libexec/PlistBuddy -c "Print :$1" "$app/Contents/Info.plist"; }
[ "$(plist CFBundleIdentifier)" = "$ID" ] || die "$NAME.app has the wrong bundle identifier."
[ "$(plist CFBundleShortVersionString)" = "$v" ] || die "$NAME.app is not version $v."
# Every Mach-O in the bundle must be the one this script signs.
found=$(cd "$app" && find . -type f -exec sh -c 'file -b "$1" | grep -q Mach-O && printf "%s\n" "${1#./}"' _ {} \; | LC_ALL=C sort)
[ "$found" = "Contents/MacOS/$NAME" ] || die "Unexpected code in $NAME.app: $found"
[ "$(lipo -archs "$app/Contents/MacOS/$NAME" | tr ' ' '\n' | LC_ALL=C sort | tr '\n' ' ')" = "arm64 x86_64 " ] ||
  die "$NAME.app is not universal (arm64 and x86_64)."
sign "$app"
codesign --verify --deep --strict --verbose=2 "$app"
for arch in arm64 x86_64; do
  check_entitlements "$app" --architecture "$arch"
done

# Notarize the app first so its ticket is stapled inside both targets.
/usr/bin/ditto -c -k --sequesterRsrc --keepParent "$app" "$work/app-notarize.zip"
notarize "$work/app-notarize.zip"
xcrun stapler staple "$app"
xcrun stapler validate "$app"
/usr/bin/ditto -c -k --sequesterRsrc --keepParent "$app" "$zip"

bash "$(dirname "$0")/make-dmg.sh" "$app" "$dmg"
codesign --force --timestamp --keychain "$RELEASE_KEYCHAIN" --sign "$RELEASE_SIGNING_IDENTITY" "$dmg"
notarize "$dmg"
xcrun stapler staple "$dmg"
xcrun stapler validate "$dmg"
ls -l "$out"
