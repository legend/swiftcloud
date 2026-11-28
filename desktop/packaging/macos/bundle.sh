#!/bin/sh
# Wraps the release binary into build/SwiftCloud.app so macOS knows the swiftcloud://
# URL scheme (Info.plist), shows the icon and category, and sends the browser sign-in's link
# to it. Run on the Mac:
#   cd desktop && cargo build --release && packaging/macos/bundle.sh
# then `open ../build/SwiftCloud.app`. The first launch registers the scheme; if the
# SwiftUI app is the registered handler, force it with lsregister (CoreServices' LaunchServices
# Support folder) -f <app>, or open the Rust app once.
#
# Layout:
#   SwiftCloud.app/Contents/Info.plist          (versions filled in from Cargo.toml)
#   SwiftCloud.app/Contents/PkgInfo             APPL????
#   SwiftCloud.app/Contents/MacOS/swiftcloud
#   SwiftCloud.app/Contents/Resources/SwiftCloud.icns
#
# Signing seals the Info.plist with the binary (Apple Silicon refuses unsigned code). It uses
# the first "Apple Development" identity in the keychain when there is one, else ad hoc;
# CODESIGN_IDENTITY overrides it ("-" forces ad hoc). The certificate matters for privacy
# grants: macOS keys a switch like Files & Folders › <Browser> to the app's designated
# requirement, which for an ad-hoc signature is the build's hash, so every rebuild is a new
# app and loses the grant. With a certificate it is the bundle id + certificate, stable.
# SWIFTCLOUD_BUNDLE_OUT overrides the output folder (tests).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
out=${SWIFTCLOUD_BUNDLE_OUT:-$root/build}
app="$out/SwiftCloud.app"
bin=${SWIFTCLOUD_BUNDLE_BIN:-$root/desktop/target/release/swiftcloud}
[ -x "$bin" ] || { echo "build it first: cd desktop && cargo build --release" >&2; exit 1; }
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/desktop/Cargo.toml" | head -1)
[ -n "$version" ] || { echo "no version in desktop/Cargo.toml" >&2; exit 1; }
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/swiftcloud"
chmod 755 "$app/Contents/MacOS/swiftcloud"
sed "s/@VERSION@/$version/g" "$here/Info.plist" > "$app/Contents/Info.plist"
cp "$here/SwiftCloud.icns" "$app/Contents/Resources/SwiftCloud.icns"
printf 'APPL????' > "$app/Contents/PkgInfo"
# SWIFTCLOUD_APPLE_GLYPHS=1: this Mac's own build with the Apple look (SF Pro, read from the system,
# and the SF Symbol renders from build/sf-symbols, copied in). Apple's licence allows them on
# Apple platforms only: a bundle made this way is for this Mac and must never be distributed.
if [ "${SWIFTCLOUD_APPLE_GLYPHS:-0}" = 1 ]; then
  [ -f "$root/build/sf-symbols/manifest.json" ] || { echo "no build/sf-symbols: run design/tools/refresh.sh" >&2; exit 1; }
  cp -R "$root/build/sf-symbols" "$app/Contents/Resources/sf-symbols"
fi
if command -v plutil >/dev/null 2>&1; then
  plutil -lint "$app/Contents/Info.plist" >/dev/null
fi
if command -v codesign >/dev/null 2>&1; then
  identity=${CODESIGN_IDENTITY:-}
  if [ -z "$identity" ]; then
    # The SHA-1 column: unambiguous even with several certificates of the same name.
    identity=$(security find-identity -v -p codesigning 2>/dev/null |
      awk '/"Apple Development: / { print $2; exit }')
  fi
  codesign --force --sign "${identity:--}" "$app" >/dev/null
  codesign -dvv "$app" 2>&1 | sed -n 's/^Authority=\(Apple Development: .*\)/signed: \1/p; s/^Signature=adhoc/signed: ad hoc (privacy grants reset on every rebuild)/p' >&2
else
  echo "(codesign not found: the bundle is unsigned)" >&2
fi
echo "$app"
