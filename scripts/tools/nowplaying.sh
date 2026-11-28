#!/bin/zsh
# Prints the Now Playing app (the one media keys go to); with an argument, sends it
# that command, e.g. `scripts/tools/nowplaying.sh 2` presses Play/Pause.
# Careful: with nothing registered, Play launches Music.
set -euo pipefail
cd "$(dirname "$0")/../.."
lib=build/tools/nowplaying.dylib
if [ ! -f "$lib" ] || [ scripts/tools/nowplaying.m -nt "$lib" ]; then
  mkdir -p build/tools
  clang -dynamiclib -framework Foundation scripts/tools/nowplaying.m -o "$lib"
  codesign -f -s - "$lib" 2>/dev/null
fi
PROBE_CMD="${1:-}" /usr/bin/perl -e 'use DynaLoader; DynaLoader::dl_load_file($ARGV[0])' "$PWD/$lib" | grep -v '^title='
