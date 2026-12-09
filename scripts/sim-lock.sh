#!/bin/sh
# sim-lock.sh COMMAND ARGS...: run COMMAND while holding the gate simulators' lock, so only one
# simulator test run uses them at a time: another run's install kills this one's test runner
# ("Test crashed with signal kill"). The full gate takes the same lock. It waits while
# /tmp/<lower-case name>-gate-sims.lock (scripts/brand.sh) names a live process; a dead holder's
# lock is taken over.
#   sh scripts/sim-lock.sh xcodebuild test -project apps/ios/Reader.xcodeproj ...
ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/brand.sh"
L=/tmp/$LOWER-gate-sims.lock
said=
while ! mkdir "$L" 2> /dev/null; do
  p=$(cat "$L/pid" 2> /dev/null)
  if [ -n "$p" ] && ! kill -0 "$p" 2> /dev/null; then
    rm -rf "$L"
    continue
  fi
  [ -n "$said" ] || { echo "sim-lock: waiting for the gate simulators (held by ${p:-?})" >&2; said=1; }
  sleep 5
done
echo $$ > "$L/pid"
trap 'rm -rf "$L"' EXIT
trap 'exit 130' INT TERM
"$@"
