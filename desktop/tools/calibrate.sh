#!/bin/zsh
# Text width calibration for parity mode: draws sample strings in every size/weight the
# UI uses with Slint (swiftcloud --calibrate, no tracking corrections) and with CoreText
# (sf-render.swift, system font), then prints the per-glyph tracking that makes Slint's
# ink width equal CoreText's. Feeds Look.sf-tracking (ui/look.slint).
#   desktop/tools/calibrate.sh [--ship]
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p build/compare build/tools
mode=--parity; [ "${1:-}" = "--ship" ] && mode=--ship
python3 -I desktop/tools/calibrate.py rows $mode > build/compare/calib-rows.json
[ build/tools/sf-render -nt desktop/tools/sf-render.swift ] 2>/dev/null || swiftc -O desktop/tools/sf-render.swift -o build/tools/sf-render
[ -x build/tools/winpid ] || swiftc scripts/tools/winpid.swift -o build/tools/winpid
build/tools/sf-render build/compare/calib-rows.json build/compare/calib-coretext.png
(cd desktop && cargo build --quiet)
desktop/target/debug/swiftcloud $mode --calibrate build/compare/calib-rows.json > build/compare/calib.log 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
win=""
for _ in {1..40}; do sleep 0.25; win=$(build/tools/winpid "$pid" 2>/dev/null || true); [ -n "$win" ] && break; done
sleep 1.5
screencapture -x -o -l "$win" build/compare/calib-slint.png
kill $pid 2>/dev/null || true
trap - EXIT
python3 -I desktop/tools/calibrate.py spec build/compare/calib-rows.json > build/compare/calib-spec.json
build/tools/swiftcloud-imgtool compare build/compare/calib-coretext.png build/compare/calib-slint.png build/compare/calib build/compare/calib-spec.json > build/compare/calib-report.json
python3 -I desktop/tools/calibrate.py report build/compare/calib-rows.json build/compare/calib-report.json
