#!/usr/bin/env bash
# Build and install the applet for the current user (no sudo needed).
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release
install -Dm755 target/release/cosmic-applet-pixelbuds "$HOME/.local/bin/cosmic-applet-pixelbuds"
sed "s|@BIN@|$HOME/.local/bin/cosmic-applet-pixelbuds|" data/io.github.pixelbuds.CosmicApplet.desktop \
  > "$HOME/.local/share/applications/io.github.pixelbuds.CosmicApplet.desktop"
echo "Installed. Add it via Settings → Desktop → Panel → Configure panel applets → Add applet → 'Pixel Buds'."
echo "If it's already on the panel, reload it with: pkill -f cosmic-applet-pixelbuds"
