#!/bin/zsh
# Side-by-side check of the Slint UI against a SwiftUI reference capture.
#
#   desktop/tools/compare.sh <name> [--ship] [extra swiftcloud args…]
#   desktop/tools/compare.sh likes-1200x800
#   desktop/tools/compare.sh likes-dark-900x700 --ship
#
# <name> is a capture in design/measurements (likes-1200x800, likes-dark-1200x800,
# likes-900x700, likes-dark-900x700, likes-sidebar-medium-1200x800); its window size,
# appearance and sidebar size are derived from the name. Parity mode unless --ship.
#
# Starts swiftcloud as a background process (it never takes focus, so the capture shows
# the inactive window like the reference), captures only its window at 2x, then kills that
# PID only. Writes to build/compare/:
#   <out>-slint.png    the Slint capture
#   <out>-sbs.png      reference | Slint
#   <out>-diff.png     amplified absolute difference (white = equal)
#   <out>-overlay.png  reference ink magenta, Slint ink green, shared ink dark
#   <out>-report.json  per-region mean difference + ink probes (positions in pt)
# and prints the summary. <out> = <name> or <name>-ship.
set -euo pipefail
cd "$(dirname "$0")/../.."
name="$1"; shift
ref="design/measurements/$name.png"
meas="design/measurements/$name.json"
[ -f "$ref" ] && [ -f "$meas" ] || { echo "no capture $name in design/measurements" >&2; exit 1; }

mode=(--parity); out="$name"
extra=()
for a in "$@"; do
  if [ "$a" = "--ship" ]; then mode=(--ship); out="$name-ship"; else extra+=("$a"); fi
done
size=$(print -r -- "$name" | grep -oE '[0-9]+x[0-9]+')
args=(--window "$size" "${mode[@]}" --unfocused)
[[ "$name" == *dark* ]] && args+=(--dark)
if [[ "$name" == *sidebar-medium* ]]; then args+=(--sidebar medium); else args+=(--sidebar large); fi

mkdir -p build/compare build/tools
[ -x build/tools/winpid ] || swiftc scripts/tools/winpid.swift -o build/tools/winpid
if [ ! -x build/tools/swiftcloud-imgtool ] || [ desktop/tools/imgtool.swift -nt build/tools/swiftcloud-imgtool ]; then
  swiftc -O desktop/tools/imgtool.swift -o build/tools/swiftcloud-imgtool
fi
(cd desktop && cargo build --quiet)
bin=desktop/target/debug/swiftcloud

"$bin" "${args[@]}" "${extra[@]}" > "build/compare/$out.log" 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
win=""
for _ in {1..40}; do
  sleep 0.25
  win=$(build/tools/winpid "$pid" 2>/dev/null || true)
  [ -n "$win" ] && break
done
[ -n "$win" ] || { echo "no window (see build/compare/$out.log)" >&2; exit 1; }
sleep "${COMPARE_WAIT:-1.5}"   # images, first frames
screencapture -x -o -l "$win" "build/compare/$out-slint.png"
kill $pid 2>/dev/null || true
trap - EXIT

python3 -I desktop/tools/compare_spec.py spec "$meas" > "build/compare/$out-spec.json"
build/tools/swiftcloud-imgtool compare "$ref" "build/compare/$out-slint.png" "build/compare/$out" "build/compare/$out-spec.json" \
  > "build/compare/$out-report.json"
echo "== $out (${args[*]})"
python3 -I desktop/tools/compare_spec.py report "build/compare/$out-report.json"
echo "images: build/compare/$out-{slint,sbs,diff,overlay}.png"
