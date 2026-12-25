#!/bin/sh
# Put dirge-viz in this user's desktop menu (and the file manager's
# "Open With"), running the release build in this checkout: rebuild with
# `cargo build --release` and the menu runs the new one. Nothing outside
# ~/.local is touched; packaging/uninstall-local.sh takes it back out.
set -e
here=$(cd "$(dirname "$0")/.." && pwd)
bin="$here/target/release/dirge-viz"
[ -x "$bin" ] || { echo "build it first: cargo build --release" >&2; exit 1; }
data=${XDG_DATA_HOME:-$HOME/.local/share}
mkdir -p "$HOME/.local/bin" "$data/applications" "$data/icons/hicolor/256x256/apps"
ln -sf "$bin" "$HOME/.local/bin/dirge-viz"
cp "$here/packaging/dirge-viz.desktop" "$data/applications/dirge-viz.desktop"
cp "$here/packaging/dirge-viz.png" "$data/icons/hicolor/256x256/apps/dirge-viz.png"
update-desktop-database "$data/applications" 2>/dev/null || true
gtk-update-icon-cache -q -t "$data/icons/hicolor" 2>/dev/null || true
echo "installed: menu entry, icon, ~/.local/bin/dirge-viz -> $bin"
