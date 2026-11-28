#!/bin/sh
# The macOS release: a universal (Apple Silicon + Intel) SwiftCloud.app, signed with Developer
# ID and the hardened runtime, notarized and stapled, zipped for download and for the updater:
#
#   build/macos/SwiftCloud-<version>-macos.zip     for the updater and the release page
#   build/macos/SwiftCloud-<version>-macos.dmg    for the release page (drag to /Applications)
#
#   scripts/release-macos.sh
#
# The zip is made with `ditto -c -k --keepParent`, which keeps the bundle's symlinks and extended
# attributes: the code signature covers them, and the updater unzips it with ditto again
# (swiftcloud_core::update::install). Nothing touches the bundle after it is signed.
#
# Environment:
#   MACOS_SIGN_IDENTITY   "Developer ID Application: Name (TEAMID)" (or its SHA-1). Unset: ad
#                         hoc, which runs only after the user allows it in Privacy & Security.
#   Notarization (needs the identity), either
#     NOTARY_KEY_PATH + NOTARY_KEY_ID + NOTARY_ISSUER   an App Store Connect API key (CI), or
#     NOTARY_PROFILE      a `xcrun notarytool store-credentials` profile (this Mac).
#   Neither: not notarized (Gatekeeper refuses a downloaded copy until the user allows it).
#
# The build is a release build (SWIFTCLOUD_RELEASE=1): it looks for updates. It never carries
# the SF Pro / SF Symbol files (SWIFTCLOUD_APPLE_GLYPHS): they are for this Mac's own builds.
set -eu
cd "$(dirname "$0")/.."
root=$(pwd)

[ "${SWIFTCLOUD_APPLE_GLYPHS:-0}" = 1 ] && { echo "SWIFTCLOUD_APPLE_GLYPHS=1 builds must never be distributed" >&2; exit 1; }
version=$(sed -n 's/^version = "\(.*\)"/\1/p' desktop/Cargo.toml | head -1)
out=$root/build/macos
rm -rf "$out"
mkdir -p "$out"

echo "▸ Building $version (arm64 + x86_64)"
for target in aarch64-apple-darwin x86_64-apple-darwin; do
  (cd desktop && SWIFTCLOUD_RELEASE=1 cargo build --release --locked --target "$target")
done
lipo -create -output "$out/swiftcloud" \
  desktop/target/aarch64-apple-darwin/release/swiftcloud \
  desktop/target/x86_64-apple-darwin/release/swiftcloud

identity=${MACOS_SIGN_IDENTITY:--}
SWIFTCLOUD_BUNDLE_BIN="$out/swiftcloud" SWIFTCLOUD_BUNDLE_OUT="$out" CODESIGN_IDENTITY="$identity" \
  desktop/packaging/macos/bundle.sh >/dev/null
app=$out/SwiftCloud.app

if [ "$identity" != "-" ]; then
  echo "▸ Signing (Developer ID, hardened runtime)"
  # Notarization requires the hardened runtime and a secure timestamp; bundle.sh signs without.
  codesign --force --options runtime --timestamp --sign "$identity" "$app"
fi
codesign --verify --deep --strict --verbose=2 "$app"

if [ "$identity" != "-" ] && { [ -n "${NOTARY_KEY_ID:-}" ] || [ -n "${NOTARY_PROFILE:-}" ]; }; then
  echo "▸ Notarizing"
  ditto -c -k --keepParent "$app" "$out/notarize.zip"
  if [ -n "${NOTARY_KEY_ID:-}" ]; then
    xcrun notarytool submit "$out/notarize.zip" --wait \
      --key "$NOTARY_KEY_PATH" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER"
  else
    xcrun notarytool submit "$out/notarize.zip" --wait --keychain-profile "$NOTARY_PROFILE"
  fi
  rm "$out/notarize.zip"
  # The ticket goes into the bundle, so Gatekeeper needn't ask Apple on first launch.
  xcrun stapler staple "$app"
  spctl --assess --type execute --verbose=2 "$app"
else
  echo "• not notarized (no identity or notary credentials)"
fi

zip=$out/SwiftCloud-$version-macos.zip
ditto -c -k --keepParent "$app" "$zip"
echo "✓ $zip"

# A drag-to-install disk image for people downloading by hand: the app next to a link to
# /Applications. The updater keeps using the zip (it unpacks that itself); this one is only
# for the release page, like the Linux debs.
echo "▸ Disk image"
dmg=$out/SwiftCloud-$version-macos.dmg
dmgstage=$out/dmg
mkdir -p "$dmgstage"
cp -R "$app" "$dmgstage/"
ln -s /Applications "$dmgstage/Applications"
hdiutil create -volname SwiftCloud -srcfolder "$dmgstage" -format UDZO -ov "$dmg" >/dev/null
rm -rf "$dmgstage"
echo "✓ $dmg"
