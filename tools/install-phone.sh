#!/bin/sh
# Installs the phone daemon as a root systemd service (root is used for
# /dev/uinput; it connects to the session Wayland socket through the env).
# Usage (on the phone, from the repo): sudo tools/install-phone.sh [BINARY] [UID]
#   BINARY defaults to target/release/usbcast-daemon
#   UID defaults to the owner of /home/coffee, else 1000
set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
bin=${1:-$here/target/release/usbcast-daemon}
uid=${2:-$(stat -c %u /home/coffee 2>/dev/null || echo 1000)}

[ -x "$bin" ] || { echo "usbcast: $bin is not built; run cargo build --release -p usbcast-daemon" >&2; exit 1; }

install -Dm755 "$bin" /usr/local/bin/usbcast-daemon
cat > /etc/systemd/system/usbcastd.service <<EOF
[Unit]
Description=usbcast phone screen stream daemon
After=graphical-session.target
Wants=graphical-session.target

[Service]
Type=simple
Environment=XDG_RUNTIME_DIR=/run/user/$uid
Environment=WAYLAND_DISPLAY=wayland-1
Environment=HOME=/home/$(getent passwd "$uid" | cut -d: -f1)
ExecStart=/usr/local/bin/usbcast-daemon --addr 0.0.0.0:27183 --fps 30 --bitrate 8M --downscale 2 --encoder auto
Restart=on-failure
RestartSec=2

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
systemctl enable --now usbcastd.service
echo "usbcastd.service installed and started; log: journalctl -u usbcastd -f"
