#!/usr/bin/env bash
# android-plan.sh: plans an Android Play internal-track release from dev.
. "$(dirname "$0")/lib.sh"

OFFSET=100

skip() {
  echo "skip=true" >> "$GITHUB_OUTPUT"
  echo "Skipped: $*" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
  echo "::notice::$*"
  exit 0
}

[ "$REF_NAME" = dev ] || die "Android releases run from dev, not $REF_NAME."
case "$EVENT" in
  schedule)
    hour=$(TZ=America/Chicago date +%H)
    [ "$hour" = 12 ] || [ "$hour" = 18 ] || skip "Not a release hour in Chicago ($hour)."
    ;;
  workflow_dispatch) ;;
  *) die "Unexpected event $EVENT." ;;
esac

base=$(awk '/^\[package\]/ { p = 1; next } /^\[/ { p = 0 } p && /^version = "/ { gsub(/^version = "|"$/, ""); print; exit }' apps/desktop/Cargo.toml)
[ -n "$base" ] || base="0.1.0"
code=$((GITHUB_RUN_NUMBER + OFFSET))
version="$base-dev.$code"

{
  echo "skip=false"
  echo "version=$version"
  echo "code=$code"
} >> "$GITHUB_OUTPUT"
echo "Planning Android build $version (versionCode $code) from $GITHUB_SHA." >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
