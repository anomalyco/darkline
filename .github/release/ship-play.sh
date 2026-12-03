#!/usr/bin/env bash
# ship-play.sh <bundle.aab> <mapping.txt>: uploads the signed bundle to Google Play
# internal testing, then promotes to open testing (beta) when PLAY_OPEN_TESTING=true.
. "$(dirname "$0")/lib.sh"

[ $# -eq 2 ] || die "Usage: ship-play.sh <bundle> <mapping>"
package=$ID
name="$ANDROID_VERSION ($ANDROID_VERSION_CODE)"
promote="$(dirname "$0")/play-promote.sh"

bash "$promote" "$package" internal "$ANDROID_VERSION_CODE" "$name" "$1" "$2"
if [ "${PLAY_OPEN_TESTING:-}" = true ]; then
  bash "$promote" "$package" beta "$ANDROID_VERSION_CODE" "$name"
else
  echo "::notice::PLAY_OPEN_TESTING is not true; build stays on internal testing only."
fi
