#!/bin/sh
# Builds the Windows release for READER_WINDOWS_ARCH (x86_64, the default, or aarch64) from Git
# Bash on Windows, as the Release workflow's build-windows jobs publish it,
# into dist/ or <out>:
#   <cli>-setup-<v>-windows-<x64|arm64>.exe    the per-user setup (apps/setup), the app and CLI inside it
#   <cli>-<v>-windows-<x64|arm64>-portable.exe the same app alone, to run anywhere (src/portable.rs)
#   <cli>-<v>-windows-<x64|arm64>.exe          the CLI alone, for scripts and agents
#   install.sh, install.ps1, SHA256SUMS       the install scripts (macOS and Linux; Windows) and the checksums
# Unsigned: release.yml's sign-windows jobs unpack the setup, sign every inner PE, repack
# and sign the setup through Azure Artifact Signing. READER_VERSION stamps
# a release version first (scripts/set-crate-version.sh; CI does, and never commits it).
#
# Requires Python 3.9+ and the zstd CLI on PATH (for .github/release/setup-payload.py).
#
#   scripts/release-windows.sh [<out>]
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
case "$(uname -s)" in
  MINGW* | MSYS*) ;;
  *) echo "Windows releases are built from Git Bash on Windows." >&2; exit 1 ;;
esac
[ -z "${READER_VERSION:-}" ] || scripts/set-crate-version.sh "$ROOT" "$READER_VERSION"
. scripts/brand.sh
mkdir -p "${1:-dist}"
out=$(cd "${1:-dist}" && pwd)
PROFILE=${PROFILE:-dist}
v=$VERSION
arch=${READER_WINDOWS_ARCH:-x86_64}
case "$arch" in
  x86_64) label=x64 ;;
  aarch64) label=arm64 ;;
  *) echo "READER_WINDOWS_ARCH must be x86_64 or aarch64." >&2; exit 1 ;;
esac
triple="$arch-pc-windows-msvc"
cli="$out/$CLI-$v-windows-$label.exe"
setup="$out/$CLI-setup-$v-windows-$label.exe"
portable="$out/$CLI-$v-windows-$label-portable.exe"
rm -f "$cli" "$setup" "$portable" "$out/install.sh" "$out/install.ps1" "$out/SHA256SUMS"

rustup target add "$triple" >&2
# The app carries DXC (src/portable.rs), which DX12 compiles its shaders with (FXC otherwise,
# slower and wrong on some GPUs): the Windows SDK's, or READER_DXC's, signed by Microsoft. The CLI
# draws nothing on the GPU.
dxc=${READER_DXC:-"/c/Program Files (x86)/Windows Kits/10/Redist/D3D/$label/dxcompiler.dll"}
[ -f "$dxc" ] || { echo "No dxcompiler.dll at $dxc (the Windows SDK's; READER_DXC names another)." >&2; exit 1; }
signer=$(powershell.exe -NoProfile -Command "\$s = Get-AuthenticodeSignature '$(cygpath -w "$dxc")'; if (\$s.Status -eq 'Valid') { \$s.SignerCertificate.Subject }" | tr -d '\r')
case "$signer" in
  *"O=Microsoft Corporation"*) ;;
  *) echo "$dxc isn't validly signed by Microsoft." >&2; exit 1 ;;
esac
# reader-setup builds as a payload-less stub: it serves as uninstall.exe and as the setup stub.
SHELL_DLL="$LOWER-shell.dll"
READER_DXC=$(cygpath -w "$dxc") cargo build --locked --profile "$PROFILE" -p reader-desktop -p reader-cli -p reader-setup --target "$triple"
# Built separately so reader-win-shell's default engine feature does not unify into reader-setup's
# registry-only dependency (keeps uninstall.exe small and free of COM DLL exports).
cargo build --locked --profile "$PROFILE" -p reader-win-shell --target "$triple"
bin="$TARGET/$triple/$PROFILE"
stage=$(mktemp -d)
payload=$(mktemp -d)
trap 'rm -rf "$stage" "$payload"' EXIT
mkdir -p "$payload/bin"
cp "$bin/reader-setup.exe" "$payload/uninstall.exe"
cp "$bin/reader-desktop.exe" "$stage/$APP.exe"
cp "$bin/$CLI.exe" "$stage/$CLI.exe"
cp "$bin/reader_win_shell.dll" "$stage/$SHELL_DLL"
for exe in "$stage/$APP.exe" "$stage/$CLI.exe" "$stage/$SHELL_DLL"; do
  [ "$(head -c 2 "$exe")" = MZ ] || { echo "$exe is not a Windows executable." >&2; exit 1; }
done
# An executable for the other architecture cannot run here.
if [ "$(uname -m)" = "$arch" ] || { [ "$arch" = aarch64 ] && [ "$(uname -m)" = arm64 ]; }; then
  "$stage/$CLI.exe" --version | tr -d '\r' | grep -qxF "$CLI $v" || { echo "$CLI.exe is not version $v." >&2; exit 1; }
fi

cp "$stage/$CLI.exe" "$cli"
# The portable app is the app itself: a portable marker beside it makes it one.
cp "$stage/$APP.exe" "$portable"
# The setup: the install folder (the app, the shell DLL, the CLI in bin, the uninstaller),
# compressed and appended as a PE overlay so sign-windows can sign every inner PE before repacking.
cp "$stage/$APP.exe" "$payload/"
cp "$stage/$SHELL_DLL" "$payload/"
cp "$stage/$CLI.exe" "$payload/bin/"
if command -v python >/dev/null 2>&1 && python -I -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)' 2>/dev/null; then
  PYTHON=python
else
  PYTHON=python3
fi
"$PYTHON" -I "$(cygpath -w "$ROOT/.github/release/setup-payload.py")" pack \
  "$(cygpath -w "$bin/reader-setup.exe")" "$(cygpath -w "$payload")" "$(cygpath -w "$setup")"
# Installed and uninstalled as a user would, where it can run: a runner's profile, or when asked.
if { [ "${CI:-}" = true ] || [ "${READER_VERIFY_INSTALL:-}" = 1 ]; } && { [ "$(uname -m)" = "$arch" ] || { [ "$arch" = aarch64 ] && [ "$(uname -m)" = arm64 ]; }; }; then
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$ROOT/scripts/verify-windows-release.ps1")" \
    -Setup "$(cygpath -w "$setup")" -Version "$v" -Name "$NAME" -Id "$ID" -CliName "$CLI" >&2
fi

bash .github/release/render-install.sh "$out/install.sh"
bash .github/release/render-install.sh "$out/install.ps1"
sha256_sums "$out"
ls -l "$out" >&2
