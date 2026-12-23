#!/bin/sh
# Builds the macOS release as the Release workflow's build-macos job publishes it,
# into dist/ or <out>:
#   <Name>-<v>-macos-universal.zip   <Name>.app, arm64 + x86_64 (install.sh installs this one)
#   <Name>-<v>-macos-universal.dmg   the same app beside an Applications link, in the window
#                                    apps/desktop/assets/dmg draws
#   <cli>-<v>-darwin-arm64.tar.gz    the CLI on its own, one per architecture (servers, agents)
#   <cli>-<v>-darwin-x64.tar.gz
#   install.sh, SHA256SUMS           the install script and the checksums it checks
# The app and CLI are signed ad hoc, or with READER_CODESIGN_IDENTITY; when the release
# environment has the Apple values, CI's sign-macos job signs them with the Developer ID and
# notarizes them (.github/release/sign-macos.sh). READER_VERSION stamps a release version first
# (scripts/set-crate-version.sh; CI does, and never commits it).
#
#   scripts/release-macos.sh [<out>]
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
# The toolchain: rustup's when it's there (a Homebrew cargo first on the PATH has no x86_64
# target), and both macOS targets checked before anything is built or removed.
[ -x "$HOME/.cargo/bin/cargo" ] && PATH="$HOME/.cargo/bin:$PATH" && export PATH
if command -v rustup >/dev/null 2>&1; then rustup target add aarch64-apple-darwin x86_64-apple-darwin >&2; fi
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  [ -d "$(rustc --print sysroot)/lib/rustlib/$t/lib" ] ||
    { echo "release-macos.sh: $(command -v cargo) ($(rustc --version)) has no $t target: install rustup (https://rustup.rs) or run rustup target add $t" >&2; exit 1; }
done
[ -z "${READER_VERSION:-}" ] || scripts/set-crate-version.sh "$ROOT" "$READER_VERSION"
. scripts/brand.sh
mkdir -p "${1:-dist}"
out=$(cd "${1:-dist}" && pwd)
PROFILE=${PROFILE:-dist}
export PROFILE
v=$VERSION
zip="$out/$NAME-$v-macos-universal.zip"
dmg="$out/$NAME-$v-macos-universal.dmg"
rm -f "$zip" "$dmg" "$out/$CLI-$v-darwin-arm64.tar.gz" "$out/$CLI-$v-darwin-x64.tar.gz" "$out/install.sh" "$out/SHA256SUMS"

# Build each target sequentially so two fat-LTO links never peak RAM together on CI runners.
cargo build --locked --profile "$PROFILE" -p reader-cli --target aarch64-apple-darwin
cargo build --locked --profile "$PROFILE" -p reader-cli --target x86_64-apple-darwin
app=$(scripts/bundle-macos.sh --universal)

IDENTITY=${READER_CODESIGN_IDENTITY:--}
for pair in darwin-arm64=aarch64 darwin-x64=x86_64; do
  bin="$TARGET/${pair#*=}-apple-darwin/$PROFILE"
  if [ "$IDENTITY" = - ]; then
    codesign --force --sign - --identifier "$ID.cli" "$bin/$CLI"
  else
    codesign --force --timestamp --options runtime --entitlements "$ROOT/.github/release/macos-entitlements.plist" --sign "$IDENTITY" --identifier "$ID.cli" "$bin/$CLI"
  fi
  scripts/package-cli.sh "$v" "${pair%%=*}" "$bin" "$out" > /dev/null
done

/usr/bin/ditto -c -k --sequesterRsrc --keepParent "$app" "$zip"
bash .github/release/make-dmg.sh "$app" "$dmg"
[ "$IDENTITY" = - ] || codesign --force --timestamp --sign "$IDENTITY" "$dmg"

bash .github/release/render-install.sh "$out/install.sh"
sha256_sums "$out"
ls -l "$out" >&2
