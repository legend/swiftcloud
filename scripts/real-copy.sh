#!/bin/zsh
# Run the Rust desktop on a fresh copy of the user's real library, saving into the copy
# like the real app would, but unable to touch anything real:
#   - the database is a `.backup` copy, opened in place (writes reach the copy only);
#   - both login refreshes point at a dead address, so no refresh token is spent (a refresh
#     saved only in a copy would sign the real app out);
#   - downloads and caches (artwork, waveforms, streams) go to scratch folders; audio goes
#     nowhere (--null-audio);
#   - no browser is ever read or closed (an empty browser home).
#
#   scripts/real-copy.sh [--shot out.png] [swiftcloud args…]      e.g. --open unavailable
#
# With --shot it waits SHOT_WAIT seconds (default 15), captures the window, quits; otherwise it
# runs until the window is closed. SWIFTCLOUD_PROFILE picks the build (default: fast, else release).
# The copy lives in $TMPDIR and is removed afterwards unless KEEP=1.
set -euo pipefail
cd "$(dirname "$0")/.."
shot=""
if [ "${1:-}" = "--shot" ]; then shot="$2"; shift 2; fi
profile=${SWIFTCLOUD_PROFILE:-fast}
bin="desktop/target/$profile/swiftcloud"
[ -x "$bin" ] || bin="desktop/target/release/swiftcloud"
[ -x "$bin" ] || { echo "build it first: cd desktop && cargo build --profile fast" >&2; exit 1; }
real="$HOME/Library/Application Support/SwiftCloud/db.sqlite"
# Before the first launch moves it, the library is still in the old NativeCloud folder.
[ -f "$real" ] || real="$HOME/Library/Application Support/NativeCloud/db.sqlite"
dir=$(mktemp -d "${TMPDIR:-/tmp}/swiftcloud-real-copy.XXXXXX")
mkdir -p "$dir/downloads"
sqlite3 -readonly "$real" ".backup '$dir/db.sqlite'"
cleanup() { [ "${KEEP:-0}" = 1 ] && echo "kept: $dir" || rm -rf "$dir"; }
trap cleanup EXIT
export SWIFTCLOUD_DB="$dir/db.sqlite" SWIFTCLOUD_DB_INPLACE=1
export SWIFTCLOUD_AUTH_BROKER=http://127.0.0.1:9/ SWIFTCLOUD_SESSION_TOKEN_URL=http://127.0.0.1:9/oauth/token
# An in-place run on a copy still counts as the real library to the app, so its artwork,
# waveform and stream caches would land in the real ~/Library/Caches/NativeCloud: scratch ones.
mkdir -p "$dir/caches"
export SWIFTCLOUD_CACHES_DIR="$dir/caches"
# The person's browsers stay out of it: an expired session makes the app read them once a
# run, and that read closes a Chromium browser for a moment. An empty home has none.
mkdir -p "$dir/no-browsers"
export SWIFTCLOUD_BROWSER_HOME="$dir/no-browsers"
args=(--downloads "$dir/downloads" --null-audio "$@")
if [ -z "$shot" ]; then
  "$bin" "${args[@]}"
  exit
fi
tool="build/tools/winpid"
[ -x "$tool" ] || { mkdir -p build/tools; swiftc scripts/tools/winpid.swift -o "$tool"; }
"$bin" "${args[@]}" > "$dir/log" 2>&1 &
pid=$!
sleep "${SHOT_WAIT:-15}"
win=$("$tool" "$pid" || true)
if [ -n "$win" ]; then screencapture -x -o -l "$win" "$shot"; echo "$shot"; else echo "no window" >&2; fi
kill "$pid" 2>/dev/null || true
sleep 1; kill -9 "$pid" 2>/dev/null || true
grep -viE "token|oauth|cookie" "$dir/log" | tail -20 || true
