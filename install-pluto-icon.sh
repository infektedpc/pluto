#!/usr/bin/env bash
# Install Pluto's app icon + launcher on this machine.
# Run from the pluto repo root: ./install-pluto-icon.sh
# Installs into ~/.local/share (no root needed):
#   icon    -> ~/.local/share/icons/hicolor/512x512/apps/pluto.png
#   launcher-> ~/.local/share/applications/pluto.desktop
# The launcher's Exec points at the repo's debug binary when it
# exists (the `cargo run` workflow); otherwise it uses the
# installed `pluto-browser` name.
set -euo pipefail
REPO="$(cd "$(dirname "$0")" && pwd)"
ICON_SRC="$REPO/crates/pluto-browser/assets/pluto-icon.png"
DESKTOP_SRC="$REPO/pluto.desktop"
ICON_DIR="$HOME/.local/share/icons/hicolor/512x512/apps"
APP_DIR="$HOME/.local/share/applications"

# The PNG rides in the repo as base64 (the snapshot push cannot carry
# binary files); decode it on the fly if the PNG is absent or the
# base64 is newer (icon updated upstream, stale PNG on this machine).
if [ -f "$ICON_SRC.b64" ] && { [ ! -f "$ICON_SRC" ] || [ "$ICON_SRC.b64" -nt "$ICON_SRC" ]; }; then
    base64 -d "$ICON_SRC.b64" > "$ICON_SRC"
    echo "Decoded icon from base64: $ICON_SRC"
fi

[ -f "$ICON_SRC" ] || { echo "missing icon: $ICON_SRC"; exit 1; }
[ -f "$DESKTOP_SRC" ] || { echo "missing desktop file: $DESKTOP_SRC"; exit 1; }

mkdir -p "$ICON_DIR" "$APP_DIR"
cp "$ICON_SRC" "$ICON_DIR/pluto.png"

if [ -x "$REPO/target/debug/pluto-browser" ]; then
    sed "s|^Exec=.*|Exec=$REPO/target/debug/pluto-browser|" "$DESKTOP_SRC" > "$APP_DIR/pluto.desktop"
    echo "Exec points at the repo debug binary: $REPO/target/debug/pluto-browser"
else
    cp "$DESKTOP_SRC" "$APP_DIR/pluto.desktop"
    echo "Exec uses installed name: pluto-browser"
fi

command -v update-desktop-database >/dev/null && update-desktop-database "$APP_DIR" || true
command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true
command -v kbuildsycoca5 >/dev/null && kbuildsycoca5 >/dev/null 2>&1 || true
echo "Installed. Pluto should now show its icon in the launcher/taskbar."
