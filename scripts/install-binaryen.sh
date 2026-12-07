#!/usr/bin/env bash
# wasm-opt, which scripts/web.sh --opt runs over the browser build: binaryen's own release,
# pinned and checked, kept under ~/.cache/binaryen (or BINARYEN_DIR). Prints the folder its
# programs are in, and does nothing when that version is already there.
#   PATH="$(scripts/install-binaryen.sh):$PATH"
# The version is pinned here, not taken from a package manager: Ubuntu's binaryen is older than
# the exception handling wasm-bindgen's glue uses, and wasm-opt refuses a module whose features
# it doesn't know.
set -euo pipefail
version=125
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) file=x86_64-linux; sum=7c3bc16599c8274a04d34a504fe4be2047884f900e0e2da2f6fb9cd667183be4 ;;
  Linux-aarch64) file=aarch64-linux; sum=d0382de3c189a7cbb9fdda93e2966f4557f6a00f201e2c4937c27ca01cead4fc ;;
  Darwin-arm64) file=arm64-macos; sum=28bab047c4ce845c5c1da111222ffee5fafcec0bbedd046ad8b3dcae0fd57076 ;;
  *) echo "no binaryen pinned for $(uname -s)-$(uname -m): install wasm-opt $version yourself" >&2; exit 2 ;;
esac
dir=${BINARYEN_DIR:-$HOME/.cache/binaryen}/version_$version
if [ ! -x "$dir/bin/wasm-opt" ]; then
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  curl --fail --silent --show-error --location --retry 3 --retry-all-errors -o "$tmp/binaryen.tar.gz" \
    "https://github.com/WebAssembly/binaryen/releases/download/version_$version/binaryen-version_$version-$file.tar.gz"
  check=$(command -v sha256sum || echo "shasum -a 256")
  echo "$sum  $tmp/binaryen.tar.gz" | $check --check --status -
  rm -rf "$dir"
  mkdir -p "$dir"
  tar -xzf "$tmp/binaryen.tar.gz" -C "$dir" --strip-components=1
fi
"$dir/bin/wasm-opt" --version | grep -qw "version_$version" || { echo "$dir/bin/wasm-opt is not binaryen $version" >&2; exit 2; }
echo "$dir/bin"
