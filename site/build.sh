#!/usr/bin/env bash
# The site, into dist/darkline. The web app goes to dist/darkline/app/ when there is one to copy:
#   WEB_APP_DIR=/tmp/web-app bash site/build.sh   # a folder scripts/web.sh already built
#   bash site/build.sh --with-app                 # build it now (slow: the whole app, for wasm)
# Without either, the pages are built on their own in a second or two and nothing links to /app/.
set -euo pipefail
cd "$(dirname "$0")"
SITE_URL="${SITE_URL:-https://anoma.ly/darkline}"
SITE_URL="${SITE_URL%/}"
RELEASE_CHANNEL="${RELEASE_CHANNEL:-$([ "$SITE_URL" = "https://anoma.ly/darkline" ] && echo stable || echo dev)}"
APP_VERSION="${APP_VERSION:-$(sed -n 's/^version = "\([^"]*\)"/\1/p' ../apps/desktop/Cargo.toml | head -n 1)}"
OUT="dist/darkline"
APP="${WEB_APP_DIR:-}"
for a in "$@"; do
  if [ "$a" = --with-app ]; then
    APP=../target/web
    (cd .. && bash scripts/web.sh --opt --out target/web)
  fi
done
rm -rf dist
mkdir -p \
  "$OUT/features" \
  "$OUT/edit-pdf" \
  "$OUT/redact-pdf" \
  "$OUT/ocr-pdf" \
  "$OUT/cli-mcp" \
  "$OUT/security" \
  "$OUT/privacy" \
  "$OUT/merge-pdf" \
  "$OUT/split-pdf" \
  "$OUT/compress-pdf" \
  "$OUT/sign-pdf" \
  "$OUT/pdf-to-word" \
  "$OUT/pdf-to-excel" \
  "$OUT/check-redaction" \
  "$OUT/compare-pdf"

# Real brand icons from apps/desktop/assets/icon (one source of truth)
cp ../apps/desktop/assets/icon/icon.svg "$OUT/icon.svg"
cp ../apps/desktop/assets/icon/favicon.svg "$OUT/favicon.svg"
cp ../apps/desktop/assets/icon/png/icon-32.png "$OUT/favicon-32.png"
cp ../apps/desktop/assets/icon/png/apple-touch-icon.png "$OUT/apple-touch-icon.png"
cp ../apps/desktop/assets/icon/png/icon-256.png "$OUT/icon-256.png"
cp ../apps/desktop/assets/icon/png/icon-512.png "$OUT/icon-512.png"
cp download.js "$OUT/download.js"
cp boot.js "$OUT/boot.js"
cp og.png "$OUT/og.png"
cp -R brand js models audio "$OUT/"

# What only the web app can answer goes between <!--app--> and <!--/app-->: with no app in this
# build, the pages drop it rather than link to a page that isn't there. The two lines go either
# way: in Markdown and llms.txt they would be text, not comments.
app=(-e '/<!--app-->/d' -e '/<!--\/app-->/d')
[ -n "$APP" ] || app=(-e '/<!--app-->/,/<!--\/app-->/d')
render() {
  sed "${app[@]}" -e "s|%SITE_URL%|$SITE_URL|g" -e "s|%RELEASE_CHANNEL%|$RELEASE_CHANNEL|g" -e "s|%APP_VERSION%|$APP_VERSION|g" "$1" > "$2"
}

render index.html "$OUT/index.html"
render 404.html "$OUT/404.html"
render features.html "$OUT/features/index.html"
render edit-pdf.html "$OUT/edit-pdf/index.html"
render redact-pdf.html "$OUT/redact-pdf/index.html"
render ocr-pdf.html "$OUT/ocr-pdf/index.html"
render cli-mcp.html "$OUT/cli-mcp/index.html"
render security.html "$OUT/security/index.html"
render privacy.html "$OUT/privacy/index.html"
render merge-pdf.html "$OUT/merge-pdf/index.html"
render split-pdf.html "$OUT/split-pdf/index.html"
render compress-pdf.html "$OUT/compress-pdf/index.html"
render sign-pdf.html "$OUT/sign-pdf/index.html"
render pdf-to-word.html "$OUT/pdf-to-word/index.html"
render pdf-to-excel.html "$OUT/pdf-to-excel/index.html"
render check-redaction.html "$OUT/check-redaction/index.html"
render compare-pdf.html "$OUT/compare-pdf/index.html"
render index.md "$OUT/index.md"
render llms.txt "$OUT/llms.txt"
render llms-full.txt "$OUT/llms-full.txt"
render site.webmanifest "$OUT/site.webmanifest"

# The sizes of the downloads the page offers first, and the dev build they're from, as the release
# service has them now. Best effort: when it can't be reached, the page leaves them out.
release=https://anoma.ly/release/darkline/desktop/$RELEASE_CHANNEL
fill=()
for target in $(grep -o '%SIZE:[a-z0-9-]*%' index.html || true | sed 's/%SIZE:\(.*\)%/\1/' | sort -u); do
  bytes=$(curl -fsIL --max-time 10 "$release/$target" 2>/dev/null | tr -d '\r' | awk 'tolower($1) == "content-length:" { n = $2 } END { print n }') || bytes=
  size=
  [ -z "$bytes" ] || size="$(((bytes + 500000) / 1000000)) MB"
  fill+=(-e "s|%SIZE:$target%|$size|g")
done
if grep -q '%BUILD%' index.html; then
  build=$(curl -fsI --max-time 10 "$release/macos-arm64-dmg" 2>/dev/null | tr -d '\r' | sed -n 's/^[Ll]ocation:.*-dev-\([0-9][0-9]*\)-.*/\1/p') || build=
  fill+=(-e "s|%BUILD%|$build|g")
fi
if [ ${#fill[@]} -gt 0 ]; then
  sed -i.bak "${fill[@]}" "$OUT/index.html"
  rm "$OUT/index.html.bak"
fi

if [ -n "$APP" ]; then
  wasm_src=$(find "$APP/wasm" -mindepth 2 -maxdepth 2 -name app_bg.wasm -size +0c 2>/dev/null | head -n 1 || true)
  [ -s "$APP/index.html" ] && [ -n "$wasm_src" ] || { echo "no web app build in $APP (run scripts/web.sh --opt --out $APP)" >&2; exit 1; }
  mkdir -p "$OUT/app"
  cp -R "$APP"/. "$OUT/app/"
  # wasm-bindgen's declarations are for a bundler, and --watch's two files are for a local page.
  rm -f "$OUT/app"/*.d.ts "$OUT/app/reload.js" "$OUT/app/.stamp"
  # When deploying to Cloudflare, move wasm/<sha256>/app_bg.wasm out of Workers Static Assets
  # into WASM_R2_OUT so deploy.yml uploads it to R2 and the Worker serves it at the same URL.
  if [ -n "${WASM_R2_OUT:-}" ]; then
    rm -rf "$WASM_R2_OUT/wasm"
    mkdir -p "$WASM_R2_OUT"
    mv "$OUT/app/wasm" "$WASM_R2_OUT/wasm"
    # Every file remaining in Workers Static Assets must stay under 25 MiB.
    big=$(find "$OUT/app" -type f -size +26214400c)
    [ -z "$big" ] || { echo "over the 25 MiB a static asset may have: $big" >&2; exit 1; }
  fi
  app_path="/${OUT#dist/}/app"
fi

# Every page the host serves carries a CSP that allows nothing but this build's own files
# ('wasm-unsafe-eval' is WebAssembly compile, not JS eval — used by the landing page's meshopt
# decoder and the web app's wasm) and may not be framed. The host applies matching paths in sorted
# order and joins a header set twice, so the app's block unsets the pages' policy before setting
# its own (a second policy would enforce both). The app's also lets in Google's sign-in script and
# Drive's API, which only a launch from Google Drive loads (apps/desktop/src/drive).
site_path="/${OUT#dist/}"
{
  printf '%s/*\n  Content-Security-Policy: %s\n' "$site_path" "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self' blob:; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'unsafe-inline'; connect-src 'self' data: blob:; frame-ancestors 'none'"
  if [ -n "$APP" ]; then
    printf '%s/*\n  ! Content-Security-Policy\n  Content-Security-Policy: %s\n' "$app_path" "default-src 'self'; script-src 'self' 'wasm-unsafe-eval' https://accounts.google.com/gsi/client; worker-src 'self'; img-src 'self' data:; media-src 'self' blob:; style-src 'unsafe-inline'; connect-src 'self' https://anoma.ly https://accounts.google.com/gsi/ https://www.googleapis.com; frame-src https://accounts.google.com/gsi/; frame-ancestors 'none'"
  fi
} > "$OUT/_headers"

if [ -n "$APP" ]; then
  # The page and its service worker are asked of the server each time (deploy.yml puts this file
  # at the root of what's served): a worker the browser kept for hours would bring each new build
  # that much later. The rest of the build's files carry their SHA-256 in the worker, which checks
  # what it fetches.
  {
    for path in / /index.html /sw.js; do
      printf '%s%s\n  Cache-Control: no-cache\n' "$app_path" "$path"
    done
  } >> "$OUT/_headers"
fi

LASTMOD="${SITE_LASTMOD:-$(git -C .. log -1 --format=%cs -- site 2>/dev/null || true)}"
[ -n "$LASTMOD" ] || LASTMOD="$(date -u +%Y-%m-%d)"

{
  echo '<?xml version="1.0" encoding="UTF-8"?>'
  echo '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">'
  echo "  <url><loc>$SITE_URL/</loc><lastmod>$LASTMOD</lastmod></url>"
  [ -z "$APP" ] || echo "  <url><loc>$SITE_URL/app/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/features/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/edit-pdf/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/redact-pdf/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/ocr-pdf/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/cli-mcp/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/security/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/privacy/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/merge-pdf/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/split-pdf/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/compress-pdf/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/sign-pdf/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/pdf-to-word/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/pdf-to-excel/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/check-redaction/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo "  <url><loc>$SITE_URL/compare-pdf/</loc><lastmod>$LASTMOD</lastmod></url>"
  echo '</urlset>'
} > "$OUT/sitemap.xml"

{
  echo 'User-agent: *'
  echo 'Allow: /'
  echo ''
  echo "Sitemap: $SITE_URL/sitemap.xml"
} > "$OUT/robots.txt"

grep -q "frame-ancestors 'none'" "$OUT/_headers" || { echo "no CSP in $OUT/_headers" >&2; exit 1; }
