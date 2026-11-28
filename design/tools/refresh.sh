#!/bin/zsh
# Rebuilds every derived design artefact without launching the app:
#   system colours / text styles / control sizes → tokens.json   (design/tools/system-tokens.swift)
#   Inter ↔ SF Pro adjustments → tokens.json                       (design/tools/inter-match.swift)
#   observed colours from design/measurements/*.json → tokens.json
#   icons.json uses + Lucide SVGs, SF Symbol PNGs (build/sf-symbols, committed)
#   design/generated/theme.slint + Tokens.swift, then design/gen.py --check
# Downloads (into build/, gitignored) only when missing: Inter 4.1 from its GitHub
# release, lucide-static from npm. Run design/tools/measure-all.sh first for new captures.
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p build/tools build/fonts/dl build/lucide-dl
swiftc -O design/tools/system-tokens.swift -o build/tools/system-tokens
swiftc -O design/tools/inter-match.swift -o build/tools/inter-match
swiftc -O scripts/tools/sfsymbols.swift -o build/tools/sfsymbols
if [ ! -f build/fonts/dl/inter/InterVariable.ttf ]; then
  curl -fsSL -o build/fonts/dl/Inter-4.1.zip https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip
  unzip -o -q build/fonts/dl/Inter-4.1.zip -d build/fonts/dl/inter
fi
if [ ! -d build/lucide-dl/x/package/icons ]; then
  curl -fsSL -o build/lucide-dl/lucide-static.tgz https://registry.npmjs.org/lucide-static/-/lucide-static-1.61.0.tgz
  mkdir -p build/lucide-dl/x && tar -xzf build/lucide-dl/lucide-static.tgz -C build/lucide-dl/x
fi
build/tools/system-tokens > build/tools/system.json
build/tools/inter-match build/fonts/dl/inter/InterVariable.ttf > build/tools/inter.json
python3 -I design/gen.py --refresh-system build/tools/system.json --refresh-inter build/tools/inter.json --refresh-observed
python3 -I design/tools/scan_icons.py
build/tools/sfsymbols
python3 -I design/gen.py --check
