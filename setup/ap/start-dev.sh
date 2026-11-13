#!/usr/bin/env bash
# Start the own Wi-Fi for development: hostapd and dnsmasq on wlan0, address 10.157.1.1/24.
#
# Everything lasts only until the next reboot: nothing is set to start at boot, and wlan0 is
# released from NetworkManager only for now. stop-dev.sh undoes it. Later the ap module of
# travelpid starts the own Wi-Fi; these files are its starting point.
#
# Run on the Pi as root, over a connection that does not use wlan0 (for example over wlan1):
#   sudo bash setup/ap/start-dev.sh

set -euo pipefail

AP_IF=wlan0
AP_ADDR=10.157.1.1/24
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
RUN_DIR=/run/travelpi
PASS_FILE=/etc/travelpi/ap-passphrase

die() { printf 'ERROR: %s\n' "$1" >&2; exit 1; }
step() { printf '==> %s\n' "$1"; }
trap 'printf "Start failed. Run stop-dev.sh to undo what was done.\n" >&2' ERR

[ "$(id -u)" -eq 0 ] || die "run as root (sudo)"
[ -e "/sys/class/net/$AP_IF" ] || die "$AP_IF not found"

# Prints the local address of the SSH session this script runs in, or nothing.
# sudo removes SSH_CONNECTION from the environment, so it is looked up in the parent
# processes: the shell that sshd started still has it.
ssh_server_ip() {
    local pid=$$ connection
    while [ "$pid" -gt 1 ]; do
        connection=$(tr '\0' '\n' < "/proc/$pid/environ" 2>/dev/null | sed -n 's/^SSH_CONNECTION=//p')
        if [ -n "$connection" ]; then
            printf '%s\n' "$connection" | awk '{print $3}'
            return 0
        fi
        pid=$(ps -o ppid= -p "$pid" | tr -d ' ')
        [ -n "$pid" ] || return 0
    done
}

# Refuse when this SSH session runs over wlan0: releasing wlan0 would cut it off.
server_ip=$(ssh_server_ip)
if [ -n "$server_ip" ] && ip -o addr show dev "$AP_IF" | grep -qF " $server_ip/"; then
    die "this SSH session uses $AP_IF ($server_ip); connect over another interface first"
fi

if [ -e "$RUN_DIR/hostapd.pid" ] && kill -0 "$(cat "$RUN_DIR/hostapd.pid")" 2>/dev/null; then
    die "the own Wi-Fi is already running; run stop-dev.sh first"
fi

step "Packages"
missing=()
for package in hostapd dnsmasq; do
    status=$(dpkg-query -W -f='${Status}' "$package" 2>/dev/null || true)
    [ "$status" = "install ok installed" ] || missing+=("$package")
done
if [ "${#missing[@]}" -gt 0 ]; then
    apt-get update
    DEBIAN_FRONTEND=noninteractive apt-get install -y "${missing[@]}"
fi
# The packages bring their own services; TravelPi starts the programs itself.
systemctl stop hostapd dnsmasq 2>/dev/null || true
systemctl disable hostapd dnsmasq 2>/dev/null || true

step "Passphrase"
if [ ! -s "$PASS_FILE" ]; then
    install -d -m 0750 "$(dirname "$PASS_FILE")"
    pass=""
    while [ "${#pass}" -lt 16 ]; do
        pass+=$(LC_ALL=C tr -dc 'A-Za-z0-9' < <(head -c 64 /dev/urandom))
    done
    pass=${pass:0:16}
    (umask 077 && printf '%s\n' "$pass" > "$PASS_FILE")
    printf 'New Wi-Fi password created: %s\n' "$pass"
    printf 'Read it again later with: sudo cat %s\n' "$PASS_FILE"
fi
pass=$(head -n 1 "$PASS_FILE")
[ "${#pass}" -ge 8 ] && [ "${#pass}" -le 63 ] || die "the passphrase in $PASS_FILE must have 8 to 63 characters"

install -d -m 0700 "$RUN_DIR"
(umask 077 && { cat "$HERE/hostapd.conf"; printf 'wpa_passphrase=%s\n' "$pass"; } > "$RUN_DIR/hostapd.conf")

step "Release $AP_IF from NetworkManager (until reboot)"
nmcli device set "$AP_IF" managed no
ip addr flush dev "$AP_IF"
ip link set "$AP_IF" up
ip addr add "$AP_ADDR" dev "$AP_IF"

step "Start hostapd (log: $RUN_DIR/hostapd.log)"
# Right after wlan0 is released, NetworkManager may still hold it for a moment, and hostapd
# fails. So try a few times.
for attempt in 1 2 3; do
    if hostapd -B -t -f "$RUN_DIR/hostapd.log" -P "$RUN_DIR/hostapd.pid" "$RUN_DIR/hostapd.conf"; then
        break
    fi
    [ "$attempt" -lt 3 ] || die "hostapd did not start; see $RUN_DIR/hostapd.log"
    sleep 2
done

step "Start dnsmasq"
dnsmasq --conf-file="$HERE/dnsmasq.conf" --pid-file="$RUN_DIR/dnsmasq.pid"

trap - ERR
printf '\nOwn Wi-Fi "%s" is running on %s with %s.\n' \
    "$(sed -n 's/^ssid=//p' "$HERE/hostapd.conf")" "$AP_IF" "$AP_ADDR"
