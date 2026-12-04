#!/bin/sh
# Installs @NAME@: the desktop app and its CLI, @CLI@, from Anomaly's release service.
#
#   curl -fsSL @SERVICE@/cli/stable/install-sh | sh
#   curl -fsSL @SERVICE@/cli/stable/install-sh | sh -s -- uninstall
#
# (cli/dev/install-sh until there is a stable release.)
#
# READER_CHANNEL       stable or dev (the newest dev build); unset, stable, or dev while there is
#                      no stable release yet
# READER_VERSION       a stable version to install instead, from its GitHub release
# READER_INSTALL       directory for @CLI@ (and on Linux the app): default ~/.local/bin
# READER_APPLICATIONS  macOS: where @NAME@.app goes; default /Applications, or ~/Applications
#                      when that isn't writable
# READER_LIBC          Linux only: gnu or musl, instead of detecting it
# READER_RELEASE_URL   a URL (https://, http:// or file://) of a directory holding a release's
#                      files and SHA256SUMS, instead of the release service: a mirror, a local
#                      build, or a GitHub release fetched with `gh release download`
#
# Every download must match the release's SHA256SUMS. When this script carries a release key,
# SHA256SUMS must carry its ed25519 signature, checked with OpenSSL 3 (SHA256SUMS.sig) or, where
# there's none (stock macOS has LibreSSL, RHEL 8 OpenSSL 1.1), with ssh-keygen -Y verify from
# OpenSSH 8.1 or later (SHA256SUMS.sshsig). With neither, nothing is installed unless
# READER_ALLOW_UNVERIFIED=1 or --allow-unverified (sh -s -- --allow-unverified) says to go on
# with the checksums alone.
# Linux with glibc 2.28 or newer: @CLI@ and the app beside it, a desktop entry and icons in
# ~/.local/share; on musl (Alpine) or an older glibc, the static @CLI@ without the app.
# macOS: @NAME@.app in Applications, and @CLI@ in READER_INSTALL.
# Windows: the @CLI@-setup installer from the release.
set -eu

name="@NAME@"
id="@ID@"
cli="@CLI@"
repo="@REPO@"
service="@SERVICE@"
signing_key="@SIGNING_KEY@"
ssh_key="@SSH_KEY@"
app="$(printf '%s' "$name" | tr '[:upper:]' '[:lower:]')-desktop"

fail() {
  echo "$cli: $*" >&2
  exit 1
}

case "$(uname -s)" in
  Linux) os="linux" ;;
  Darwin) os="darwin" ;;
  *) fail "unsupported operating system $(uname -s); on Windows, run install.ps1 from $service/cli/stable/install-ps1" ;;
esac

case "$(uname -m)" in
  x86_64 | amd64) arch="x64" ;;
  arm64 | aarch64) arch="arm64" ;;
  *) fail "unsupported architecture $(uname -m)" ;;
esac

# glibc_at_least_2_28: whether this system's glibc can run the build with the app
# (`ldd --version` prints "ldd (GNU libc) 2.36" or similar).
glibc_at_least_2_28() {
  version="$(ldd --version 2>/dev/null | head -n 1 | sed -n 's/.* \([0-9][0-9]*\)\.\([0-9][0-9]*\)$/\1 \2/p')"
  [ -n "$version" ] || return 1
  # shellcheck disable=SC2086 # two numbers, split on purpose
  set -- $version
  [ "$1" -gt 2 ] || { [ "$1" -eq 2 ] && [ "$2" -ge 28 ]; }
}

libc=""
if [ "$os" = linux ]; then
  case "${READER_LIBC:-}" in
    gnu) ;;
    musl) libc="-musl" ;;
    "")
      if ls /lib/ld-musl-* >/dev/null 2>&1 || ldd --version 2>&1 | grep -qi musl || ! glibc_at_least_2_28; then
        libc="-musl"
      fi
      ;;
    *) fail "READER_LIBC must be gnu or musl, not $READER_LIBC" ;;
  esac
fi

dir="${READER_INSTALL:-$HOME/.local/bin}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
desktop="$data/applications/$id.desktop"
if [ -n "${READER_APPLICATIONS:-}" ]; then
  applications="$READER_APPLICATIONS"
elif [ -w /Applications ]; then
  applications="/Applications"
else
  applications="$HOME/Applications"
fi
bundle="$applications/$name.app"
# The desktop entry this script writes says so; it never removes one it didn't write.
marker="X-Reader-Installer=install.sh"
# Linux: the receipt the app's updater reads (Hex's install.json): the app here came from the
# release service's channel, so it may replace itself in this folder.
receipt="$data/$id/install.json"

# bundle_id <app>: the bundle identifier of a macOS app.
bundle_id() {
  /usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$1/Contents/Info.plist" 2>/dev/null || true
}

refresh_launcher() {
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$data/applications" >/dev/null 2>&1 || true
  fi
  # Touched, not cached: a cache in the user's theme would hide icons other apps add later (Hex's).
  if [ -d "$data/icons/hicolor" ]; then
    touch "$data/icons/hicolor" 2>/dev/null || true
  fi
}

uninstall() {
  for file in "$dir/$cli" "$dir/$app"; do
    if [ -f "$file" ] && [ ! -L "$file" ]; then
      rm -f "$file"
      echo "Removed $file"
    fi
  done
  if [ "$os" = linux ] && [ -f "$desktop" ] && grep -Fxq "$marker" "$desktop"; then
    rm -f "$desktop" "$data"/icons/hicolor/*/apps/"$id".png "$data/icons/hicolor/scalable/apps/$id.svg"
    refresh_launcher
    echo "Removed $desktop"
  fi
  [ "$os" != linux ] || rm -f "$receipt"
  if [ "$os" = darwin ] && [ -d "$bundle" ] && [ "$(bundle_id "$bundle")" = "$id" ]; then
    rm -rf "$bundle"
    echo "Removed $bundle"
  fi
  echo "Settings and the saved session stay where $name keeps them."
}

action=install
allow_unverified="${READER_ALLOW_UNVERIFIED:-}"
for arg in "$@"; do
  case "$arg" in
    install | uninstall) action="$arg" ;;
    --allow-unverified) allow_unverified=1 ;;
    *) fail "usage: install.sh [install|uninstall] [--allow-unverified]" ;;
  esac
done
if [ "$action" = uninstall ]; then
  uninstall
  exit 0
fi

if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  fail "sha256sum or shasum is required to verify the download"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# A file comes from $base/<name> (READER_RELEASE_URL or a GitHub release), else from the release
# service, which keeps every file at $service/files/<sha256>/<name>: the channel's manifest names
# SHA256SUMS and its signatures, and SHA256SUMS names the rest.
base=""
if [ -n "${READER_RELEASE_URL:-}" ]; then
  base="${READER_RELEASE_URL%/}"
  channel="${READER_CHANNEL:-local}"
elif [ -n "${READER_VERSION:-}" ]; then
  channel="stable"
  base="https://github.com/$repo/releases/download/v${READER_VERSION#v}"
else
  channel="${READER_CHANNEL:-}"
  case "$channel" in
    "" | stable | dev) ;;
    *) fail "READER_CHANNEL must be stable or dev, not $channel" ;;
  esac
  if [ "$channel" != dev ]; then
    status="$(curl -sSL -o "$tmp/manifest.json" -w '%{http_code}' "$service/cli/stable.json" 2>/dev/null || true)"
    case "$status" in
      200) channel="stable" ;;
      404)
        [ "$channel" != stable ] || fail "no stable release at $service yet"
        echo "$name has no stable release yet; installing the newest dev build (READER_CHANNEL=stable requires stable)." >&2
        channel="dev"
        ;;
      *) fail "could not read $service/cli/stable.json (HTTP ${status:-none})" ;;
    esac
  fi
  if [ "$channel" = dev ]; then
    curl -fsSL -o "$tmp/manifest.json" "$service/cli/dev.json" || fail "could not read $service/cli/dev.json"
  fi
fi
where="${base:-$service/cli/$channel.json}"

# fetch <name> <target>: SHA256SUMS or a signature of it into $tmp, from $base or as the manifest's
# <target> (its url is a path on the service's host; JSON read without jq, which few systems have).
fetch() {
  if [ -n "$base" ]; then
    curl -fsSL -o "$tmp/$1" "$base/$1"
  else
    url="$(tr -d ' \t\r\n' < "$tmp/manifest.json" | grep -o "\"$2\":{[^}]*}" | grep -o '"url":"/[^"]*"' | sed 's/^"url":"//; s/"$//')"
    [ -n "$url" ] && curl -fsSL -o "$tmp/$1" "${service%%/release/*}$url"
  fi
}

fetch SHA256SUMS sha256sums || fail "no SHA256SUMS at $where"
# Deadbolt's installer checks no signature and Hex's macOS install is the DMG alone, so neither
# checks one on stock macOS: its /usr/bin/openssl is LibreSSL, which has no ed25519. Hex's Linux
# installer requires OpenSSL 3, but this release runs on glibc 2.28 (RHEL 8, Ubuntu 20.04), which
# ship OpenSSL 1.1, so without OpenSSL 3 this installs on the checksums alone and says so.
# The signature: OpenSSL 3, else ssh-keygen; a check that runs and fails always stops the install.
verified=""
unverified=""
if [ -n "$signing_key" ]; then
  if command -v openssl >/dev/null 2>&1 && openssl pkeyutl -help 2>&1 | grep -q -- '-rawin'; then
    fetch SHA256SUMS.sig sha256sums-sig || fail "the release at $where is not signed (no SHA256SUMS.sig)"
    printf -- '-----BEGIN PUBLIC KEY-----\n%s\n-----END PUBLIC KEY-----\n' "$signing_key" > "$tmp/release.pub"
    openssl pkeyutl -verify -pubin -inkey "$tmp/release.pub" -rawin -in "$tmp/SHA256SUMS" -sigfile "$tmp/SHA256SUMS.sig" >/dev/null 2>&1 ||
      fail "SHA256SUMS does not carry the release key's signature; refusing to install"
    verified="OpenSSL"
  # OpenSSH before 8.1 has no -Y, and says so; any other failure is the signature's.
  elif [ -n "$ssh_key" ] && command -v ssh-keygen >/dev/null 2>&1 && ! ssh-keygen -Y verify </dev/null 2>&1 | grep -qi -e 'illegal option' -e 'unknown option' -e 'unsupported operation'; then
    fetch SHA256SUMS.sshsig sha256sums-sshsig || fail "the release at $where has no signature ssh-keygen reads (no SHA256SUMS.sshsig)"
    printf 'release namespaces="%s" ssh-ed25519 %s\n' "$id" "$ssh_key" > "$tmp/signers"
    ssh-keygen -Y verify -f "$tmp/signers" -I release -n "$id" -s "$tmp/SHA256SUMS.sshsig" < "$tmp/SHA256SUMS" >/dev/null 2>&1 ||
      fail "SHA256SUMS does not carry the release key's signature; refusing to install"
    verified="ssh-keygen"
  else
    unverified="$( (openssl version || echo "no openssl") 2>/dev/null | head -n 1), and no ssh-keygen with -Y verify"
    [ -n "$allow_unverified" ] ||
      fail "can't check the release's signature: that needs OpenSSL 3 or ssh-keygen from OpenSSH 8.1 or later, and this system has $unverified. Install one, or run again with READER_ALLOW_UNVERIFIED=1 (or sh -s -- --allow-unverified) to install on the checksums alone"
    echo "$cli: warning: the release's signature was NOT verified ($unverified); the downloads are checked against SHA256SUMS only, as you asked." >&2
  fi
fi
[ -z "$verified" ] || echo "Verified the release's signature ($verified)."

# release_file <pattern>: the release file named like <pattern> (an awk regex), from SHA256SUMS.
release_file() {
  awk -v re="$1" '$2 ~ re { print $2; exit }' "$tmp/SHA256SUMS"
}

# get <file>: downloads one release file into $tmp and checks it against SHA256SUMS.
get() {
  expected="$(awk -v f="$1" '$2 == f { print $1 }' "$tmp/SHA256SUMS")"
  [ -n "$expected" ] || fail "SHA256SUMS lists no $1"
  url="${base:-$service/files/$expected}/$1"
  curl -fsSL -o "$tmp/$1" "$url" || fail "could not download $url"
  actual="$(sha256 "$tmp/$1")"
  [ "$expected" = "$actual" ] || fail "checksum mismatch for $1 (expected $expected, got $actual)"
}

platform="$os-$arch$libc"
tarball="$(release_file "^$cli-.+-$platform\\.tar\\.gz\$")"
[ -n "$tarball" ] || fail "the release at $where has no $platform build"
version="${tarball#"$cli-"}"
version="${version%"-$platform.tar.gz"}"
echo "Downloading $name $version ($channel) for $platform..."
get "$tarball"
mkdir "$tmp/unpacked"
tar -xzf "$tmp/$tarball" -C "$tmp/unpacked"
mkdir -p "$dir"
for file in "$cli" "$app"; do
  if [ -f "$tmp/unpacked/$file" ]; then
    mv -f "$tmp/unpacked/$file" "$dir/$file"
    chmod 755 "$dir/$file"
  fi
done

# The app's launcher entry and icons, pointing at the app just installed.
if [ -f "$dir/$app" ] && [ -f "$tmp/unpacked/$id.desktop" ]; then
  if [ -f "$desktop" ] && ! grep -Fxq "$marker" "$desktop"; then
    echo "Left $desktop alone: this script didn't write it." >&2
  else
    mkdir -p "$(dirname "$desktop")" "$data/icons"
    (cd "$tmp/unpacked" && find icons -type f) | while IFS= read -r file; do
      mkdir -p "$data/$(dirname "$file")"
      cp "$tmp/unpacked/$file" "$data/$file"
      chmod 644 "$data/$file"
    done
    exec_path="$(printf '%s' "$dir/$app" | sed 's/[\\&|]/\\&/g')"
    { sed "s|^Exec=[^ ]*|Exec=\"$exec_path\"|" "$tmp/unpacked/$id.desktop"; echo "$marker"; } > "$tmp/$id.desktop"
    chmod 644 "$tmp/$id.desktop"
    mv -f "$tmp/$id.desktop" "$desktop"
    refresh_launcher
  fi
fi

# Only an install from a channel updates itself; one from elsewhere (READER_RELEASE_URL without
# READER_CHANNEL) drops an earlier receipt.
if [ "$os" = linux ] && [ -z "$libc" ] && [ -f "$dir/$app" ]; then
  case "$channel" in
    stable | dev)
      mkdir -p "$(dirname "$receipt")"
      root="$(cd "$dir" && pwd -P | sed 's/[\\"]/\\&/g')"
      printf '{"app":"%s","artifact":"desktop","channel":"%s","method":"direct","root":"%s"}\n' "$(printf '%s' "$name" | tr '[:upper:]' '[:lower:]')" "$channel" "$root" > "$receipt.next"
      mv -f "$receipt.next" "$receipt"
      ;;
    *) rm -f "$receipt" ;;
  esac
fi

if [ "$os" = darwin ]; then
  zip="$(release_file "^$name-.+-macos-universal\\.zip\$")"
  [ -n "$zip" ] || fail "the release at $where has no macOS app"
  get "$zip"
  /usr/bin/ditto -x -k "$tmp/$zip" "$tmp/app"
  [ "$(bundle_id "$tmp/app/$name.app")" = "$id" ] || fail "$zip does not hold $name.app ($id)"
  if [ -e "$bundle" ] && [ "$(bundle_id "$bundle")" != "$id" ]; then
    fail "refusing to replace $bundle: it is another app"
  fi
  mkdir -p "$applications"
  rm -rf "$applications/.$name.app.installing"
  /usr/bin/ditto "$tmp/app/$name.app" "$applications/.$name.app.installing"
  rm -rf "$bundle"
  mv "$applications/.$name.app.installing" "$bundle"
fi

echo "Installed $("$dir/$cli" --version) to $dir/$cli"
if [ -n "$unverified" ]; then
  echo "Signature NOT verified ($unverified)."
fi
case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "Add $dir to your PATH to run $cli, for example:"
     echo "  export PATH=\"$dir:\$PATH\"" ;;
esac
if [ "$os" = darwin ]; then
  echo "Installed $name.app to $applications: open it from there, or with 'open -a $name file.pdf'"
elif [ -f "$dir/$app" ]; then
  echo "Installed the app to $dir/$app: open $name from your launcher, or run $app file.pdf"
else
  echo "This is the static build for servers and containers, without the desktop app."
fi
