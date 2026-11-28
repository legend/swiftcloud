#!/bin/sh
# Regenerates crates/swiftcloud-core/src/eq_swift_reference.rs from CoreKit's Equalizer.swift:
# compiles the model + math part of the Swift file (everything above the store) with
# main.swift, which prints Rust test assertions.
set -e
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
# CoreKit lives in the classic SwiftUI repo (SWIFTCLOUD_CLASSIC, default ../NativeCloud).
classic=${SWIFTCLOUD_CLASSIC:-$repo/../NativeCloud}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
sed -n '1,/MARK: - Store/p' "$classic/CoreKit/Sources/CoreKit/Audio/Equalizer.swift" > "$tmp/Equalizer.swift"
cp "$here/main.swift" "$tmp/main.swift"
swiftc -O -o "$tmp/eqref" "$tmp/Equalizer.swift" "$tmp/main.swift"
"$tmp/eqref" > "$repo/engine/crates/swiftcloud-core/src/eq_swift_reference.rs"
echo "wrote engine/crates/swiftcloud-core/src/eq_swift_reference.rs"
