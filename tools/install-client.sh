#!/bin/sh
# Installs the GPUI client for the current user, with a desktop launcher.
# Usage: tools/install-client.sh [BINARY] [ADDRESS]
#   BINARY defaults to target/release/usbcast-client
#   ADDRESS defaults to 10.77.71.2:27183 (the phone's USB ECM address)
set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
bin=${1:-$here/target/release/usbcast-client}
addr=${2:-10.77.71.2:27183}

[ -x "$bin" ] || { echo "usbcast: $bin is not built; run cargo build --release -p usbcast-client" >&2; exit 1; }

install -Dm755 "$bin" "$HOME/.local/bin/usbcast-client"
install -Dm644 "$here/assets/usbcast.svg" "$HOME/.local/share/icons/hicolor/scalable/apps/usbcast.svg"
mkdir -p "$HOME/.local/share/applications"
cat > "$HOME/.local/share/applications/io.github.coffeecode3d.Usbcast.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=usbcast
Comment=Stream the phone screen over USB
Exec=$HOME/.local/bin/usbcast-client $addr
Icon=usbcast
Terminal=false
Categories=Network;RemoteAccess;
StartupNotify=true
EOF
update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
gtk-update-icon-cache "$HOME/.local/share/icons/hicolor" >/dev/null 2>&1 || true
echo "installed usbcast-client to $HOME/.local/bin/usbcast-client"
echo "launcher: $HOME/.local/share/applications/io.github.coffeecode3d.Usbcast.desktop ($addr)"
