#!/bin/sh
# Install wasabi from this folder, for you alone (~/.local) or under PREFIX.
#   ./install.sh                         install
#   ./install.sh --uninstall             remove it again; chats are kept
#   sudo PREFIX=/usr/local ./install.sh  install for everyone
set -eu
here=$(cd "$(dirname "$0")" && pwd)
prefix=${PREFIX:-$HOME/.local}
files="bin/wasabi
lib/wasabi/ffmpeg
lib/wasabi/ffprobe
lib/wasabi/uninstall.sh
share/applications/wasabi.desktop
share/icons/hicolor/scalable/apps/wasabi.svg
share/icons/hicolor/128x128/apps/wasabi.png"

case "${1:-}" in
"")
    for f in $files; do
        mode=644
        case $f in bin/* | lib/*) mode=755 ;; esac
        # install replaces the file, so updating works while wasabi runs.
        install -Dm"$mode" "$here/$f" "$prefix/$f"
    done
    # Launchers don't always have ~/.local/bin on their PATH.
    sed "s|^Exec=wasabi\$|Exec=\"$prefix/bin/wasabi\"|" \
        "$here/share/applications/wasabi.desktop" \
        >"$prefix/share/applications/wasabi.desktop"
    echo "Installed $prefix/bin/wasabi"
    ;;
--uninstall)
    for f in $files; do rm -f "$prefix/$f"; done
    rmdir "$prefix/lib/wasabi" 2>/dev/null || true
    echo "Removed wasabi from $prefix. Your chats are still in ~/.local/share/wasabi"
    ;;
*)
    sed -n '2,5s/^# *//p' "$0" >&2
    exit 2
    ;;
esac

# Menus and icon themes are cached on some desktops.
if command -v update-desktop-database >/dev/null; then
    update-desktop-database -q "$prefix/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null; then
    gtk-update-icon-cache -qtf "$prefix/share/icons/hicolor" || true
fi
