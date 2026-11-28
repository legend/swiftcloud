#!/usr/bin/env bash
# Package the Slint desktop app (desktop/, swiftcloud) for Linux into build/linux/:
#   swiftcloud_<version>_<arch>.deb   always (dpkg-deb)
#   swiftcloud-<version>-<arch>.tar.gz   always: a prefix tree plus install.sh, which installs
#                                     into ~/.local (no root) and registers the swiftcloud://
#                                     scheme handler for the browser sign-in
#   SwiftCloud-<version>-<arch>.AppImage   when appimagetool is installed or can be
#                                     fetched (skipped with a note otherwise)
#
# The .desktop file declares MimeType=x-scheme-handler/swiftcloud; the .deb's install triggers
# (desktop-file-utils) put it in the MIME cache, install.sh does the same for the tarball.
#
#   scripts/package-linux.sh [--no-build] [--no-appimage]
#
# Another architecture: TARGET=aarch64-unknown-linux-gnu scripts/package-linux.sh --no-appimage
# cross-compiles (the caller provides the toolchain and the target's system libraries; CI's
# linux workflow shows the full setup).
#
# Build deps (Debian/Ubuntu): build-essential pkg-config libasound2-dev
#   libfontconfig1-dev libfreetype-dev libxkbcommon-dev libwayland-dev
#
# Runtime deps (the .deb's Depends). The font (SF Pro) and icons (Lucide stand-ins) are compiled
# into the binary, and Skia renders on the CPU, so no GPU stack is needed:
#   libasound2        ALSA output (cpal); PulseAudio/PipeWire through their ALSA plugins
#   libfontconfig1, libfreetype6   font fallback for glyphs SF Pro doesn't cover
#   libxkbcommon0, libxkbcommon-x11-0   keyboard (Wayland / X11)
#   libx11-6, libx11-xcb1, libxcursor1, libxi6, libxrandr2   X11 (winit loads them at runtime)
#   libwayland-client0, libwayland-cursor0   Wayland (likewise; either display server works)
#   libstdc++6 (Skia), libgcc-s1, libc6
set -euo pipefail
cd "$(dirname "$0")/.."

BUILD=1
APPIMAGE=1
for a in "$@"; do
  case "$a" in
    --no-build) BUILD=0 ;;
    --no-appimage) APPIMAGE=0 ;;
    *) echo "usage: $0 [--no-build] [--no-appimage]" >&2; exit 2 ;;
  esac
done

NAME=swiftcloud
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' desktop/Cargo.toml | head -1)
# Cross-compiling: set TARGET (e.g. aarch64-unknown-linux-gnu) and let the caller provide the
# toolchain and the target's system libraries (CI installs gcc-aarch64-linux-gnu and the :arm64
# packages; pkg-config finds them with PKG_CONFIG_PATH=/usr/lib/aarch64-linux-gnu/pkgconfig).
# Unset: a native build of this machine's architecture.
TARGET=${TARGET:-}
if [ -n "$TARGET" ]; then
  case "$TARGET" in
    *aarch64*) ARCH=arm64; UNAME_ARCH=aarch64 ;;
    *x86_64*)  ARCH=amd64; UNAME_ARCH=x86_64 ;;
    *) echo "✗ TARGET=$TARGET is not one this script knows" >&2; exit 1 ;;
  esac
  BIN=desktop/target/$TARGET/release/swiftcloud
else
  ARCH=$(dpkg --print-architecture 2>/dev/null || echo amd64)
  UNAME_ARCH=$(uname -m)
  BIN=desktop/target/release/swiftcloud
fi
OUT=build/linux
PKG=desktop/packaging/linux

if [ "$BUILD" = 1 ]; then
  echo "▸ Building release"
  (cd desktop && cargo build --release --locked ${TARGET:+--target "$TARGET"})
fi
[ -x "$BIN" ] || { echo "✗ $BIN missing (build first)"; exit 1; }

# Clear this architecture's outputs and the shared staging dirs, but leave any other
# architecture's packages: the cross-compile run (CI builds arm64 after x64) must not
# delete them.
rm -rf "$OUT"/deb "$OUT"/tarball "$OUT"/SwiftCloud.AppDir "$OUT"/tools
rm -f "$OUT/${NAME}_${VERSION}_${ARCH}.deb" "$OUT/${NAME}-${VERSION}-${UNAME_ARCH}.tar.gz" \
      "$OUT/SwiftCloud-$VERSION-${UNAME_ARCH}.AppImage" "$OUT/appimagetool.log"
mkdir -p "$OUT"

# Shared file layout (deb root and AppDir/usr).
stage() {
  local root=$1
  install -Dm755 "$BIN" "$root/usr/bin/$NAME"
  strip --strip-unneeded "$root/usr/bin/$NAME" 2>/dev/null || true
  install -Dm644 "$PKG/$NAME.desktop" "$root/usr/share/applications/$NAME.desktop"
  install -Dm644 "$PKG/$NAME.png" "$root/usr/share/icons/hicolor/256x256/apps/$NAME.png"
  install -Dm644 "$PKG/$NAME.svg" "$root/usr/share/icons/hicolor/scalable/apps/$NAME.svg"
  install -Dm644 desktop/packaging/linux/LICENSE-SF-Pro.txt "$root/usr/share/doc/$NAME/LICENSE-SF-Pro.txt"
  install -Dm644 design/icons/lucide/LICENSE "$root/usr/share/doc/$NAME/LICENSE-Lucide"
  install -Dm644 "$PKG/copyright" "$root/usr/share/doc/$NAME/copyright"
}

# --- .deb
echo "▸ .deb"
DEB_ROOT=$OUT/deb
stage "$DEB_ROOT"
mkdir -p "$DEB_ROOT/DEBIAN"
SIZE=$(du -sk "$DEB_ROOT/usr" | cut -f1)
cat > "$DEB_ROOT/DEBIAN/control" <<EOF
Package: $NAME
Version: $VERSION
Section: sound
Priority: optional
Architecture: $ARCH
Maintainer: SwiftCloud <noreply@swiftcloud.invalid>
Installed-Size: $SIZE
Depends: libc6, libgcc-s1, libstdc++6, libasound2 | libasound2t64, libfontconfig1, libfreetype6, libxkbcommon0, libxkbcommon-x11-0, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxrandr2, libwayland-client0, libwayland-cursor0
Description: Native SoundCloud client
 SwiftCloud's desktop app (Slint UI on the Rust playback engine).
EOF
DEB=$OUT/${NAME}_${VERSION}_${ARCH}.deb
dpkg-deb --root-owner-group --build "$DEB_ROOT" "$DEB" >/dev/null
echo "✓ $DEB"

# --- tarball (no root needed)
echo "▸ tarball"
TAR_NAME=${NAME}-${VERSION}-${UNAME_ARCH}
TAR_ROOT=$OUT/tarball/$TAR_NAME
stage "$TAR_ROOT"
install -m755 "$PKG/install.sh" "$TAR_ROOT/install.sh"
TARBALL=$OUT/$TAR_NAME.tar.gz
tar -C "$OUT/tarball" --owner=0 --group=0 -czf "$TARBALL" "$TAR_NAME"
echo "✓ $TARBALL"

# --- AppImage (optional)
if [ "$APPIMAGE" = 1 ]; then
  TOOL=$(command -v appimagetool || true)
  if [ -z "$TOOL" ]; then
    TOOL=$OUT/tools/appimagetool
    mkdir -p "$OUT/tools"
    URL="https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${UNAME_ARCH}.AppImage"
    if curl -fsSL --retry 2 -o "$TOOL" "$URL"; then
      chmod +x "$TOOL"
    else
      echo "• AppImage skipped: appimagetool not installed and couldn't be fetched"
      TOOL=
    fi
  fi
  if [ -n "$TOOL" ]; then
    echo "▸ AppImage"
    APPDIR=$OUT/SwiftCloud.AppDir
    stage "$APPDIR"
    cp "$PKG/$NAME.desktop" "$APPDIR/$NAME.desktop"
    cp "$PKG/$NAME.png" "$APPDIR/$NAME.png"
    ln -sf "$NAME.png" "$APPDIR/.DirIcon"
    cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
# System libraries (the .deb's Depends) are used as they are; nothing is bundled.
HERE=$(dirname "$(readlink -f "$0")")
exec "$HERE/usr/bin/swiftcloud" "$@"
EOF
    chmod +x "$APPDIR/AppRun"
    IMG=$OUT/SwiftCloud-$VERSION-${UNAME_ARCH}.AppImage
    # Extract-and-run: works without FUSE (containers, CI).
    if APPIMAGE_EXTRACT_AND_RUN=1 ARCH=$UNAME_ARCH "$TOOL" --no-appstream "$APPDIR" "$IMG" >"$OUT/appimagetool.log" 2>&1; then
      echo "✓ $IMG"
    else
      echo "• AppImage skipped: appimagetool failed (see $OUT/appimagetool.log)"
    fi
  fi
fi
