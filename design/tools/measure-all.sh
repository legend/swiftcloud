#!/bin/zsh
# All layout captures of the real app (Liked Tracks): light/dark × 1200x800/900x700 plus the
# medium sidebar size, converted to sRGB and cleaned into design/measurements/*.json.
# Needs a Debug build (scripts/dev-build.sh) and the Accessibility permission for the
# terminal. Each capture is a throwaway, muted second instance killed by its own PID.
set -euo pipefail
cd "$(dirname "$0")/../.."
caps=(
  "likes-1200x800 1200x800 -NCDebugAppearance light"
  "likes-dark-1200x800 1200x800 -NCDebugAppearance dark"
  "likes-900x700 900x700 -NCDebugAppearance light"
  "likes-dark-900x700 900x700 -NCDebugAppearance dark"
  "likes-sidebar-medium-1200x800 1200x800 -NCDebugAppearance light -NSTableViewDefaultSizeMode 2"
)
names=()
for c in "${caps[@]}"; do
  args=(${=c})
  design/tools/measure.sh "${args[@]}"
  names+=("${args[1]}")
done
for n in "${names[@]}"; do
  sips -m "/System/Library/ColorSync/Profiles/sRGB Profile.icc" "design/measurements/$n.png" \
    --out "build/measurements/$n.srgb.png" >/dev/null
done
python3 -I design/tools/clean_ax.py "${names[@]}"
