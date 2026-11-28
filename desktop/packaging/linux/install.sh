#!/bin/sh
# Installs SwiftCloud from the tarball for the current user (no root), or under PREFIX:
#
#   ./install.sh                     # ~/.local
#   PREFIX=/usr/local sudo -E ./install.sh
#   ./install.sh --uninstall
#
# It copies usr/ into PREFIX, points the .desktop file at the installed binary and registers
# SwiftCloud as the handler of swiftcloud:// links (the browser sign-in comes back through
# one), so "Continue with SoundCloud" finds its way back to the app.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
prefix=${PREFIX:-$HOME/.local}
app=$prefix/share/applications/swiftcloud.desktop

if [ "${1:-}" = "--uninstall" ]; then
  rm -f "$prefix/bin/swiftcloud" "$app" \
    "$prefix/share/icons/hicolor/256x256/apps/swiftcloud.png" \
    "$prefix/share/icons/hicolor/scalable/apps/swiftcloud.svg"
  rm -rf "$prefix/share/doc/swiftcloud"
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$prefix/share/applications" || true
  echo "SwiftCloud removed from $prefix"
  exit 0
fi

[ -x "$here/usr/bin/swiftcloud" ] || { echo "run this from the unpacked tarball" >&2; exit 1; }
mkdir -p "$prefix"
cp -R "$here/usr/." "$prefix/"
# An absolute Exec: ~/.local/bin isn't on every desktop session's PATH.
sed -i "s|^Exec=swiftcloud |Exec=$prefix/bin/swiftcloud |" "$app"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$prefix/share/applications" || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$prefix/share/icons/hicolor" 2>/dev/null || true
command -v xdg-mime >/dev/null 2>&1 && xdg-mime default swiftcloud.desktop x-scheme-handler/swiftcloud || \
  echo "(xdg-mime not found: set swiftcloud.desktop as the swiftcloud:// handler yourself)" >&2
echo "SwiftCloud installed in $prefix (run: $prefix/bin/swiftcloud)"
