#!/usr/bin/env bash
# windows-setup.sh <unpack|pack|verify> ...: unpacks the unsigned Windows setup's payload so
# release.yml can sign every inner PE before repacking, repacks the signed payload onto the
# unsigned setup stub, and verifies the finished signed setup's extracted payload byte for byte.
#
# Everything here is data: nothing from the build is ever run.
#
# Environment: RELEASE_VERSION, PLATFORM (windows-x64 or windows-arm64).
. "$(dirname "$0")/lib.sh"

: "${RELEASE_VERSION:?Set RELEASE_VERSION}"
case "${PLATFORM:-}" in
  windows-x64 | windows-arm64) ;;
  *) die "PLATFORM must be windows-x64 or windows-arm64." ;;
esac

here=$(cd "$(dirname "$0")" && pwd)
lower=$(printf '%s' "$NAME" | tr '[:upper:]' '[:lower:]')
v=$RELEASE_VERSION
cli_name="$CLI-$v-$PLATFORM.exe"
portable_name="$CLI-$v-$PLATFORM-portable.exe"
setup_name="$CLI-setup-$v-$PLATFORM.exe"
app_rel="$lower-desktop.exe"
shell_rel="$lower-shell.dll"
cli_rel="bin/$CLI.exe"
uninstall_rel="uninstall.exe"
expected=("$app_rel" "$shell_rel" "$cli_rel" "$uninstall_rel")

native_path() {
  if command -v cygpath > /dev/null; then cygpath -w "$1"; else printf '%s' "$1"; fi
}

if command -v python > /dev/null && python -I -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)' 2>/dev/null; then
  PYTHON=python
elif command -v python3 > /dev/null; then
  PYTHON=python3
else
  die "Python 3 is required."
fi

digest() {
  sha256 "$1" | cut -c1-64
}

same_bytes() {
  local a=$1 b=$2 label=$3
  [ "$(digest "$a")" = "$(digest "$b")" ] || die "$label: SHA-256 mismatch between $a and $b."
}

expect_args=()
for rel in "${expected[@]}"; do
  expect_args+=(--expect "$rel")
done

cmd=${1:-}
case "$cmd" in
  unpack)
    [ $# -eq 3 ] || die "Usage: $0 unpack <build-dir> <work-dir>"
    build=$(posix "$2")
    work=$(posix "$3")
    for f in "$cli_name" "$portable_name" "$setup_name"; do
      [ -f "$build/$f" ] && [ ! -L "$build/$f" ] || die "Missing $f in $build."
    done
    rm -rf "$work"
    mkdir -p "$work/payload"
    "$PYTHON" -I "$(native_path "$here/setup-payload.py")" unpack \
      "$(native_path "$build/$setup_name")" \
      "$(native_path "$work/payload")" \
      --stub "$(native_path "$work/stub.exe")" \
      --require-unsigned \
      "${expect_args[@]}"
    # The setup stub is the payload-less reader-setup.exe, and the standalone downloads are the
    # same builds as the inner app and CLI. Confirm before signing once and reusing the signed files.
    same_bytes "$work/stub.exe" "$work/payload/$uninstall_rel" "setup stub vs uninstall.exe"
    same_bytes "$build/$portable_name" "$work/payload/$app_rel" "portable vs inner desktop"
    same_bytes "$build/$cli_name" "$work/payload/$cli_rel" "standalone CLI vs inner CLI"
    ;;
  pack)
    [ $# -eq 3 ] || die "Usage: $0 pack <work-dir> <out-dir>"
    work=$(posix "$2")
    out=$(posix "$3")
    rm -rf "$work/setup" "$out"
    mkdir -p "$work/setup" "$out"
    # Reuse the signed inner desktop and CLI as the standalone downloads so their SHA-256 digests
    # (including RFC 3161 timestamps) match the installed files byte for byte.
    cp "$work/payload/$app_rel" "$out/$portable_name"
    cp "$work/payload/$cli_rel" "$out/$cli_name"
    "$PYTHON" -I "$(native_path "$here/setup-payload.py")" pack \
      "$(native_path "$work/stub.exe")" \
      "$(native_path "$work/payload")" \
      "$(native_path "$work/setup/$setup_name")"
    ;;
  verify)
    [ $# -eq 3 ] || die "Usage: $0 verify <work-dir> <out-dir>"
    work=$(posix "$2")
    out=$(posix "$3")
    [ -f "$work/setup/$setup_name" ] || die "Missing signed $setup_name."
    cp "$work/setup/$setup_name" "$out/$setup_name"
    rm -rf "$work/verified-payload"
    mkdir -p "$work/verified-payload"
    "$PYTHON" -I "$(native_path "$here/setup-payload.py")" unpack \
      "$(native_path "$out/$setup_name")" \
      "$(native_path "$work/verified-payload")" \
      --require-signed \
      "${expect_args[@]}"
    for rel in "${expected[@]}"; do
      same_bytes "$work/payload/$rel" "$work/verified-payload/$rel" "extracted $rel"
    done
    same_bytes "$out/$portable_name" "$work/verified-payload/$app_rel" "signed portable vs extracted desktop"
    same_bytes "$out/$cli_name" "$work/verified-payload/$cli_rel" "signed CLI vs extracted CLI"
    actual_out=$(cd "$out" && find . -type f | sed 's|^\./||' | LC_ALL=C sort)
    expected_out=$(printf '%s\n' "$cli_name" "$portable_name" "$setup_name" | LC_ALL=C sort)
    [ "$actual_out" = "$expected_out" ] || die "Unexpected files in $out: $actual_out"
    ;;
  *)
    die "Usage: $0 <unpack|pack|verify> ..."
    ;;
esac
