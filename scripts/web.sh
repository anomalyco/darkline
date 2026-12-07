#!/usr/bin/env bash
# The browser build: the desktop app through Rune's web target, with what a browser can't do
# turned off (apps/desktop/Cargo.toml's features: --no-default-features). Runs Rune's own build
# script from the revision the app pins, so the two never drift. A static folder, served as is.
#   scripts/web.sh                 # release, into target/web
#   scripts/web.sh --dev --out D   # Rune's web-build.sh options pass through
#   scripts/web.sh --opt           # smallest wasm: what the site deploys
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
cargo=${CARGO:-$(rustup which cargo 2>/dev/null || command -v cargo)}
manifest=$("$cargo" metadata --format-version 1 | python3 -c 'import json,sys; print(next(p["manifest_path"] for p in json.load(sys.stdin)["packages"] if p["name"] == "rune"))')
rune=$(dirname "$(dirname "$(dirname "$manifest")")")
out=target/web given=false watch=false dev=false opt=false names=false
args=()
while (($#)); do
  case $1 in
    --out) out=${2:?--out needs a directory}; given=true; args+=(--out "$2"); shift 2 ;;
    --watch) watch=true; args+=(--watch); shift ;;
    --dev) dev=true; args+=(--dev); shift ;;
    --names) names=true; args+=(--names); shift ;;
    # wasm-opt runs below instead of inside web-build.sh, which calls it without
    # --enable-exception-handling: wasm-bindgen 0.2.130 writes a `try_table` into its glue, and
    # wasm-opt refuses to validate a module using a feature it wasn't told about.
    --opt) opt=true; shift ;;
    *) args+=("$1"); shift ;;
  esac
done
$given || args+=(--out "$out")
build=(bash "$rune/scripts/web-build.sh" reader-desktop --no-default-features)
# --watch rebuilds until stopped, so its page stays Rune's own: no icon, titled Rune.
$watch && exec "${build[@]}" "${args[@]}"
# The page is this script's (apps/desktop/assets/web): the loading screen, the title and the icons.
build+=(--no-html)
# app_bg.wasm is the whole app, and the site's host refuses a file over 25 MiB, so a release build
# takes the slower link for the smaller module. Measured on Linux with wasm-opt -Oz:
# thin LTO 22,301,521 bytes, fat 20,808,929 (1.4 MiB less, about 80 s more).
$dev || export CARGO_PROFILE_RELEASE_LTO=${CARGO_PROFILE_RELEASE_LTO:-fat}
"${build[@]}" "${args[@]}"
if $opt; then
  # The pinned binaryen (scripts/install-binaryen.sh), not whatever wasm-opt is on PATH: an older
  # one doesn't know the features this module uses and refuses it. Set WASM_OPT to choose one.
  wasm_opt=${WASM_OPT:-$(bash scripts/install-binaryen.sh)/wasm-opt}
  keep=()
  $names && keep=(-g)
  "$wasm_opt" -Oz ${keep[@]+"${keep[@]}"} --enable-bulk-memory --enable-nontrapping-float-to-int \
    --enable-sign-ext --enable-reference-types --enable-exception-handling --enable-multivalue \
    --enable-mutable-globals "$out/app_bg.wasm" -o "$out/app_bg.wasm.opt"
  mv "$out/app_bg.wasm.opt" "$out/app_bg.wasm"
fi
# The app's name and icon on the tab and the home screen, and the loading screen's own icon inline
# so it is there on the first frame (apps/desktop/assets/icon).
ROOT=$PWD
. scripts/brand.sh
icons=apps/desktop/assets/icon/png
cp "$icons/icon-16.png" "$icons/icon-32.png" "$icons/apple-touch-icon.png" "$out/"
cp apps/desktop/assets/web/boot.js "$out/"
dev=$dev python3 - "$out" apps/desktop/assets/web/index.html "$icons/icon-128.png" "$NAME" <<'PY'
import base64, gzip, html, os, pathlib, sys
out, template, icon, name = sys.argv[1:]
out = pathlib.Path(out)
wasm = (out / "app_bg.wasm").read_bytes()
page = pathlib.Path(template).read_text(encoding="utf-8")
page = page.replace("%NAME%", html.escape(name))
page = page.replace("%ICON%", "data:image/png;base64," + base64.b64encode(pathlib.Path(icon).read_bytes()).decode())
page = page.replace("%WASM_BYTES%", str(len(wasm)))
(out / "index.html").write_text(page, encoding="utf-8")
if os.environ["dev"] == "true":
    sys.exit()
# Cloudflare Workers Assets, which serves the site, refuses a file over 25 MiB.
limit = 25 * 1024 * 1024
print(f"{out}/app_bg.wasm: {len(wasm):,} bytes raw, {len(gzip.compress(wasm, mtime=0)):,} bytes gzip"
      f", {len(wasm) * 100 / limit:.0f}% of the 25 MiB a file may have")
if len(wasm) > limit:
    sys.exit(f"app_bg.wasm is over the 25 MiB the site's host allows for one file")
PY
