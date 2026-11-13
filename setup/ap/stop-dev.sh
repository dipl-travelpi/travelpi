#!/usr/bin/env bash
# Stop the own Wi-Fi started by start-dev.sh and give wlan0 back to NetworkManager.
# Keeps the installed packages and the passphrase. Safe to run more than once.
#
# Run on the Pi as root:
#   sudo bash setup/ap/stop-dev.sh

set -uo pipefail

AP_IF=wlan0
RUN_DIR=/run/travelpi

[ "$(id -u)" -eq 0 ] || { printf 'ERROR: run as root (sudo)\n' >&2; exit 1; }

for name in dnsmasq hostapd; do
    pid_file="$RUN_DIR/$name.pid"
    if [ -e "$pid_file" ]; then
        pid=$(cat "$pid_file")
        if kill -0 "$pid" 2>/dev/null; then
            kill "$pid"
            printf '==> Stopped %s\n' "$name"
        fi
        rm -f "$pid_file"
    fi
done

rm -f "$RUN_DIR/hostapd.conf"
ip addr flush dev "$AP_IF"
nmcli device set "$AP_IF" managed yes
printf '==> %s is managed by NetworkManager again\n' "$AP_IF"
