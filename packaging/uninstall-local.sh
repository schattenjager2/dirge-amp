#!/bin/sh
# Undo install-local.sh.
data=${XDG_DATA_HOME:-$HOME/.local/share}
rm -f "$HOME/.local/bin/dirge-amp" "$data/applications/dirge-amp.desktop" "$data/icons/hicolor/256x256/apps/dirge-amp.png"
# (And under the deck's old name, dirge-viz.)
rm -f "$HOME/.local/bin/dirge-viz" "$data/applications/dirge-viz.desktop" "$data/icons/hicolor/256x256/apps/dirge-viz.png"
update-desktop-database "$data/applications" 2>/dev/null || true
echo "removed"
