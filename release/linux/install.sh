#!/bin/sh
# Installs tvlink, or removes it with --uninstall. Run as root.
set -eu
[ "$(id -u)" = 0 ] || { echo "Run this with sudo." >&2; exit 1; }
cd "$(dirname "$0")"
unit=/etc/systemd/system/tvlink.service
entry=/usr/share/applications/tvlink.desktop
if [ "${1:-}" = --uninstall ]; then
    systemctl disable --now tvlink.service || true
    rm -f /usr/local/bin/tvlink /usr/local/bin/tvlinkd /usr/local/bin/tvlink-app "$unit" "$entry"
    systemctl daemon-reload
    echo "Removed. The pairing is still in /var/lib/tvlink."
    exit
fi
install -m 755 tvlink tvlinkd tvlink-app /usr/local/bin/
install -m 644 tvlink.service "$unit"
install -D -m 644 tvlink.desktop "$entry"
systemctl daemon-reload
systemctl enable tvlink.service
systemctl restart tvlink.service
echo "Installed. Open tvlink from the applications menu."
