#!/bin/sh
# Installs tvlink, or removes it with --uninstall. Run as root.
set -eu
[ "$(id -u)" = 0 ] || { echo "Run this with sudo." >&2; exit 1; }
cd "$(dirname "$0")"
plist=/Library/LaunchDaemons/com.tvlink.daemon.plist
launchctl bootout system "$plist" 2>/dev/null || true
if [ "${1:-}" = --uninstall ]; then
    rm -rf /usr/local/bin/tvlink /usr/local/bin/tvlinkd /Applications/tvlink.app "$plist"
    echo "Removed. The pairing is still in /Library/Application Support/tvlink."
    exit
fi
mkdir -p /usr/local/bin
install -m 755 -o root -g wheel tvlink tvlinkd /usr/local/bin/
install -m 644 -o root -g wheel com.tvlink.daemon.plist "$plist"
rm -rf /Applications/tvlink.app
cp -R tvlink.app /Applications/
launchctl bootstrap system "$plist"
echo "Installed. Open tvlink from Applications."
