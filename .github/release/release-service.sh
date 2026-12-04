#!/usr/bin/env bash
# Publishes Darkline's desktop and cli artifacts to Anomaly's release service
# (https://anoma.ly/release) via its shared client.sh using the job's GitHub OIDC token.
#
#   release-service.sh publish <artifact> <dist> <notes-url>
#
# Environment: RELEASE (https://anoma.ly/release), RELEASE_VERSION, RELEASE_CHANNEL.
. "$(dirname "$0")/lib.sh"

: "${RELEASE:?Set RELEASE to the release service origin}"
: "${RELEASE_VERSION:?Set RELEASE_VERSION}"
channel=${RELEASE_CHANNEL:-dev}
app=$(printf '%s' "$NAME" | tr '[:upper:]' '[:lower:]')
v=$RELEASE_VERSION

case "$RELEASE" in
  https://anoma.ly/release) ;;
  *) die "RELEASE must be https://anoma.ly/release." ;;
esac

temporary=$(mktemp -d)
trap 'rm -rf "$temporary"' EXIT HUP INT TERM
curl -fsSL --retry 5 --retry-all-errors "$RELEASE/client.sh" -o "$temporary/client.sh"
client() { RELEASE=$RELEASE bash "$temporary/client.sh" "$@"; }

targets() {
  case "$1" in
    desktop)
      echo "macos-arm64=$NAME-$v-macos-universal.zip"
      echo "macos-x64=$NAME-$v-macos-universal.zip"
      echo "macos-arm64-dmg=$NAME-$v-macos-universal.dmg"
      echo "macos-x64-dmg=$NAME-$v-macos-universal.dmg"
      echo "linux-x64=$CLI-$v-linux-x64.tar.gz"
      echo "linux-arm64=$CLI-$v-linux-arm64.tar.gz"
      echo "linux-x64-appimage=$CLI-$v-linux-x64.AppImage"
      echo "linux-arm64-appimage=$CLI-$v-linux-arm64.AppImage"
      echo "linux-x64-deb=$CLI-$v-linux-x64.deb"
      echo "linux-arm64-deb=$CLI-$v-linux-arm64.deb"
      echo "linux-x64-rpm=$CLI-$v-linux-x64.rpm"
      echo "linux-arm64-rpm=$CLI-$v-linux-arm64.rpm"
      echo "windows-x64-setup=$CLI-setup-$v-windows-x64.exe"
      echo "windows-arm64-setup=$CLI-setup-$v-windows-arm64.exe"
      echo "windows-x64-portable=$CLI-$v-windows-x64-portable.exe"
      echo "windows-arm64-portable=$CLI-$v-windows-arm64-portable.exe"
      ;;
    cli)
      echo "macos-arm64=$CLI-$v-darwin-arm64.tar.gz"
      echo "macos-x64=$CLI-$v-darwin-x64.tar.gz"
      echo "linux-x64=$CLI-$v-linux-x64.tar.gz"
      echo "linux-arm64=$CLI-$v-linux-arm64.tar.gz"
      echo "linux-x64-musl=$CLI-$v-linux-x64-musl.tar.gz"
      echo "linux-arm64-musl=$CLI-$v-linux-arm64-musl.tar.gz"
      echo "windows-x64=$CLI-$v-windows-x64.exe"
      echo "windows-arm64=$CLI-$v-windows-arm64.exe"
      # What install.sh and install.ps1 read (they're published here too); the files they install
      # are in SHA256SUMS, at files/<sha256>/<name>.
      echo "sha256sums=SHA256SUMS"
      echo "sha256sums-sig=SHA256SUMS.sig"
      echo "sha256sums-sshsig=SHA256SUMS.sshsig"
      echo "install-sh=install.sh"
      echo "install-ps1=install.ps1"
      ;;
    *) die "Unknown artifact $1." ;;
  esac
}

publish() {
  local artifact=$1 dist=$2 notes_url=$3
  local args=() pair target name
  for pair in $(targets "$artifact"); do
    target=${pair%%=*}
    name=${pair#*=}
    [ -f "$dist/$name" ] || die "Missing $dist/$name for $artifact/$target."
    args+=(--target "$target=$dist/$name")
  done
  jq -n --arg channel "$channel" --arg version "$v" --arg notes_url "$notes_url" \
    '{channel: $channel, version: $version, notes_url: $notes_url, distributions: [{kind: "direct"}]}' > "$temporary/release.json"
  client publish --app "$app" --artifact "$artifact" --release "$temporary/release.json" \
    --out "$dist/manifest-$artifact.json" --verify-downloads "${args[@]}"
}

case "${1:-}" in
  publish)
    [ $# -eq 4 ] || die "Usage: $0 publish <artifact> <dist> <notes-url>"
    publish "$2" "$3" "$4"
    ;;
  *) die "Usage: $0 publish <artifact> <dist> <notes-url>" ;;
esac
