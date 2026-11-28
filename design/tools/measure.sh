#!/bin/zsh
# Layout measurement of the real app: launches the Debug build as a throwaway second
# instance (muted, no session saving), waits, dumps its accessibility tree and captures
# its window, then kills only that PID. Cleaning into measurements JSON is
# design/tools/clean_ax.py.
#
#   design/tools/measure.sh likes-1200x800 1200x800 [extra launch args…]
#   design/tools/measure.sh likes-dark-1200x800 1200x800 -NCDebugAppearance dark
#   (-NCDebugAppearance light|dark sets NSApp.appearance; -AppleInterfaceStyle has no effect)
#
# Raw dumps land in build/measurements/<name>.ax.json, screenshots in
# design/measurements/<name>.png. Never pass -offline.root (see AGENTS.md).
set -euo pipefail
# The SwiftUI reference is the classic app in its own repo (SWIFTCLOUD_CLASSIC, default
# ../NativeCloud), under its old name.
cd "$(dirname "$0")/../.."
classic=${SWIFTCLOUD_CLASSIC:-$PWD/../NativeCloud}
name="$1"; size="$2"; shift 2
app="$classic/build/DebugDerivedData/Build/Products/Debug/UnboundCloud.app/Contents/MacOS/UnboundCloud"
[ -x "$app" ] || { echo "no classic Debug build: run scripts/dev-build.sh in $classic" >&2; exit 1; }
mkdir -p build/tools build/measurements design/measurements
[ -x build/tools/winpid ] || swiftc scripts/tools/winpid.swift -o build/tools/winpid
[ -x build/tools/axdump ] || swiftc -O scripts/tools/axdump.swift -o build/tools/axdump
"$app" -NCDebugSecondInstance YES -NCDebugMute YES -NCOpen likes -NCDebugWindow "$size" "$@" \
  > "build/measurements/$name.log" 2>&1 &
pid=$!
trap 'kill -9 $pid 2>/dev/null || true' EXIT
sleep "${MEASURE_WAIT:-10}"
# Bounded: a stuck AX walk must not keep the test instance alive.
build/tools/axdump "$pid" "build/measurements/$name.ax.json" &
ax=$!
( sleep "${AX_TIMEOUT:-90}"; kill $ax 2>/dev/null ) &
watchdog=$!
wait $ax || echo "axdump failed or timed out (accessibility not granted?)" >&2
kill $watchdog 2>/dev/null || true
win=$(build/tools/winpid "$pid" || true)
if [ -n "$win" ]; then screencapture -x -o -l "$win" "design/measurements/$name.png"; echo "design/measurements/$name.png"
else echo "no window" >&2; fi
