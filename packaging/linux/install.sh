#!/usr/bin/env sh
# Installs Rustify for the current user (no root needed):
#   ~/.local/bin/rustify, a menu entry and the icon.
set -e
HERE="$(cd "$(dirname "$0")" && pwd)"
BIN="${HOME}/.local/bin"
APPS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
ICONS="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/256x256/apps"

mkdir -p "$BIN" "$APPS" "$ICONS"
install -m 755 "$HERE/rustify" "$BIN/rustify"
install -m 644 "$HERE/rustify.png" "$ICONS/rustify.png"
sed "s|^Exec=rustify|Exec=$BIN/rustify|" "$HERE/rustify.desktop" > "$APPS/rustify.desktop"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPS" || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q "${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor" || true

echo "Rustify installed. Start it from your app menu or run: $BIN/rustify"
echo "Put Soloist (the 'soloist' binary) into: ${XDG_CACHE_HOME:-$HOME/.cache}/rustify/soloist/"
