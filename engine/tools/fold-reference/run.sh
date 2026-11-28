#!/bin/sh
# Mac only. Writes engine/target/swift-fold.tsv (ignored by git, ~20 MB): Foundation's
# folding (TextQuery's options) of every scalar and of base + mark pairs.
# `cargo test -p swiftcloud-core unicode` then compares `unicode::fold` against it (without the
# file that test is skipped).
set -e
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
swiftc -O -o "$tmp/foldref" "$here/main.swift"
mkdir -p "$here/../../target"
"$tmp/foldref" > "$here/../../target/swift-fold.tsv"
echo "wrote engine/target/swift-fold.tsv ($(wc -l < "$here/../../target/swift-fold.tsv") lines)"
