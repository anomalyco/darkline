#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
SITE_URL="${SITE_URL:-https://anoma.ly/darkline}"
SITE_URL="${SITE_URL%/}"
OUT="dist/darkline"
rm -rf dist
mkdir -p "$OUT/privacy"

# Real brand icons from apps/desktop/assets/icon (one source of truth)
cp ../apps/desktop/assets/icon/icon.svg "$OUT/icon.svg"
cp ../apps/desktop/assets/icon/png/icon-32.png "$OUT/favicon-32.png"
cp ../apps/desktop/assets/icon/png/apple-touch-icon.png "$OUT/apple-touch-icon.png"
cp ../apps/desktop/assets/icon/png/icon-256.png "$OUT/icon-256.png"
cp ../apps/desktop/assets/icon/png/icon-512.png "$OUT/icon-512.png"

render() {
  sed "s|%SITE_URL%|$SITE_URL|g" "$1" > "$2"
}

render index.html "$OUT/index.html"
render 404.html "$OUT/404.html"
render privacy.html "$OUT/privacy/index.html"
render index.md "$OUT/index.md"
render llms.txt "$OUT/llms.txt"
render site.webmanifest "$OUT/site.webmanifest"

cat > "$OUT/sitemap.xml" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
  <url><loc>$SITE_URL/</loc></url>
  <url><loc>$SITE_URL/privacy/</loc></url>
</urlset>
EOF
