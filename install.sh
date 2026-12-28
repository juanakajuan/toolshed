#!/bin/sh
# Builds Toolshed and installs it for the current user.
set -eu
cd "$(dirname "$0")"
cargo build --release --locked
data="${XDG_DATA_HOME:-$HOME/.local/share}"
install -Dm755 target/release/toolshed "$HOME/.local/bin/toolshed"
install -Dm644 packaging/toolshed.svg "$data/icons/hicolor/scalable/apps/toolshed.svg"
install -Dm644 packaging/toolshed.desktop "$data/applications/toolshed.desktop"
sed -i "s|^Exec=.*|Exec=\"$HOME/.local/bin/toolshed\"|" "$data/applications/toolshed.desktop"
echo "Installed. Open Toolshed from the app menu, or run: $HOME/.local/bin/toolshed"
