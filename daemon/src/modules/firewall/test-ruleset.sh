#!/bin/sh
# Tests travelpi.nft with real packets, without root and without touching this computer.
#
# Three network namespaces stand for a device in the own Wi-Fi, the Pi and a computer in the
# upstream network; virtual cables named wlan0 and wlan1 replace the two Wi-Fi adapters, and a
# third one named wg0 the tunnel. The VPN server is the computer in the upstream network.
# Needs: unshare, nsenter, ip, sysctl, nft, ping, socat.
set -eu

if [ "${1:-}" != inside ]; then
	exec unshare --user --map-root-user --net --mount --pid --fork --kill-child \
		--mount-proc "$0" inside
fi

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failures=0

# --- network ---------------------------------------------------------------------------
unshare --net sleep 1000 &
device=$!
unshare --net sleep 1000 &
upstream=$!
sleep 0.5
on_device() { nsenter --target "$device" --net "$@"; }
on_upstream() { nsenter --target "$upstream" --net "$@"; }

ip link add wlan0 type veth peer name dev0 netns "$device"
ip link add wlan1 type veth peer name up0 netns "$upstream"
ip link set lo up
ip addr add 10.157.1.1/24 dev wlan0
ip addr add 192.0.2.15/24 dev wlan1
ip -6 addr add fd00:1::1/64 dev wlan0 nodad
ip -6 addr add fd00:2::15/64 dev wlan1 nodad
ip link set wlan0 up
ip link set wlan1 up
on_device ip addr add 10.157.1.100/24 dev dev0
on_device ip -6 addr add fd00:1::100/64 dev dev0 nodad
on_device ip link set dev0 up
on_device ip route add default via 10.157.1.1
on_device ip -6 route add default via fd00:1::1
on_upstream ip addr add 192.0.2.1/24 dev up0
on_upstream ip -6 addr add fd00:2::1/64 dev up0 nodad
on_upstream ip link set up0 up
tunnel_up() {
	ip link add wg0 type veth peer name vpn0 netns "$upstream"
	ip addr add 10.2.0.2/24 dev wg0
	ip link set wg0 up
	on_upstream ip addr add 10.2.0.1/24 dev vpn0
	on_upstream ip link set vpn0 up
	# Something on the internet, reached through the tunnel or, without it, directly.
	ip route replace 198.51.100.0/24 via 10.2.0.1 dev wg0
}
tunnel_down() {
	ip link delete wg0
	ip route replace 198.51.100.0/24 via 192.0.2.1 dev wlan1
}
on_upstream ip addr add 198.51.100.1/32 dev lo
on_upstream ip link set lo up
# A route into the own Wi-Fi, as an attacker in the upstream network would set it.
on_upstream ip route add 10.157.1.0/24 via 192.0.2.15
on_upstream ip -6 route add fd00:1::/64 via fd00:2::15
sysctl -qw net.ipv4.ip_forward=1
# On the Pi this is off; here it is on, so that the rules are tested and not the setting.
sysctl -qw net.ipv6.conf.all.forwarding=1

# --- services that answer with "yes" ---------------------------------------------------
tcp_service() { "$@" & }
for port in 22 53 80 443 3000 8080; do
	tcp_service socat "TCP6-LISTEN:$port,fork,reuseaddr,ipv6only=0" SYSTEM:"echo yes" 2>/dev/null
done
tcp_service socat UDP6-RECVFROM:53,fork,ipv6only=0 SYSTEM:"echo yes" 2>/dev/null
tcp_service socat UDP4-RECVFROM:67,fork SYSTEM:"echo yes" 2>/dev/null
tcp_service on_device socat TCP6-LISTEN:80,fork,ipv6only=0 SYSTEM:"echo yes" 2>/dev/null
tcp_service on_upstream socat TCP6-LISTEN:80,fork,ipv6only=0 SYSTEM:"echo yes" 2>/dev/null
# Shows the address a connection comes from.
# shellcheck disable=SC2016
tcp_service on_upstream socat TCP4-LISTEN:81,fork SYSTEM:'echo $SOCAT_PEERADDR' 2>/dev/null
# IPv6 checks its own addresses for duplicates first, which takes up to two seconds.
tcp_service on_upstream socat -u TCP4-LISTEN:82,fork OPEN:/dev/null 2>/dev/null
tcp_service on_upstream socat TCP4-LISTEN:443,fork SYSTEM:"echo yes" 2>/dev/null
tcp_service on_upstream socat -u TCP4-LISTEN:8080,fork OPEN:/dev/null 2>/dev/null
tcp_service on_upstream socat UDP4-RECVFROM:53,fork SYSTEM:"echo hotel" 2>/dev/null
sleep 3

# --- checks ----------------------------------------------------------------------------
report() { # name, expected, actual
	if [ "$2" = "$3" ]; then
		echo "ok    $1"
	else
		echo "FAIL  $1 (expected: $2, got: $3)"
		failures=$((failures + 1))
	fi
}
# Prints what the service at the address answers, or "no".
ask() { # side, socat address
	answer=$("$1" timeout 2 socat -T1 - "$2" </dev/null 2>/dev/null) || true
	echo "${answer:-no}"
}
ask_udp() { # side, socat address
	answer=$(echo hello | "$1" timeout 2 socat -t1 -T1 - "$2" 2>/dev/null | head -n 1) || true
	echo "${answer:-no}"
}
can_ping() { # side, address
	if "$1" ping -c1 -W1 "$2" >/dev/null 2>&1; then echo yes; else echo no; fi
}
on_pi() { "$@"; }
internet=TCP4:198.51.100.1:80,connect-timeout=1
# Packets of the devices that have left the Pi without the tunnel, for a connection that is
# kept open. Counted by a table of its own behind our rules.
leaked() { nft list counter inet test leaked | sed -n 's/.*packets \([0-9]*\).*/\1/p'; }

echo "# without rules everything must work, otherwise the checks below prove nothing"
report "device -> Pi, port 8080" yes "$(ask on_device TCP4:10.157.1.1:8080,connect-timeout=1)"
report "device -> Pi over IPv6" yes "$(ask on_device 'TCP6:[fd00:1::1]:80,connect-timeout=1')"
report "device -> upstream over IPv6" yes "$(ask on_device 'TCP6:[fd00:2::1]:80,connect-timeout=1')"
report "upstream -> Pi, port 443" yes "$(ask on_upstream TCP4:192.0.2.15:443,connect-timeout=1)"
report "upstream -> Pi, DNS" yes "$(ask_udp on_upstream UDP4:192.0.2.15:53)"
report "upstream -> device" yes "$(ask on_upstream TCP4:10.157.1.100:80,connect-timeout=1)"

nft -f "$here/travelpi.nft"
nft -f "$here/travelpi.nft" # loading it again must work as well

echo "# device in the own Wi-Fi -> Pi"
for port in 53 80 443; do
	report "TCP port $port is open" yes "$(ask on_device "TCP4:10.157.1.1:$port,connect-timeout=1")"
done
for port in 22 3000 8080; do
	report "TCP port $port is closed" no "$(ask on_device "TCP4:10.157.1.1:$port,connect-timeout=1")"
done
report "DNS over UDP" yes "$(ask_udp on_device UDP4:10.157.1.1:53)"
report "DHCP" yes "$(ask_udp on_device UDP4:10.157.1.1:67,sourceport=68)"
report "ping" yes "$(can_ping on_device 10.157.1.1)"
report "no IPv6" no "$(ask on_device 'TCP6:[fd00:1::1]:80,connect-timeout=1')"
on_device ip addr add 172.16.0.9/24 dev dev0
ip route add 172.16.0.0/24 dev wlan0
report "foreign source address is dropped" no \
	"$(ask on_device TCP4:10.157.1.1:80,bind=172.16.0.9,connect-timeout=1)"

echo "# kill switch"
report "no tunnel yet, no internet" no "$(ask on_device TCP4:192.0.2.1:80,connect-timeout=1)"
tunnel_up
report "internet through the tunnel" yes "$(ask on_device "$internet")"
report "with the address of the tunnel" 10.2.0.2 "$(ask on_device TCP4:198.51.100.1:81,connect-timeout=1)"
report "not next to the tunnel" no "$(ask on_device TCP4:192.0.2.1:80,connect-timeout=1)"

nft -f - <<-END
	table inet test {
		counter leaked { }
		chain postrouting {
			type filter hook postrouting priority 300;
			oifname "wlan1" ct original ip saddr 10.157.1.0/24 counter name leaked
		}
	}
END
# A connection that sends all the time while the tunnel breaks down.
on_device sh -c 'while :; do echo x; sleep 0.05; done | socat - TCP4:198.51.100.1:82' &
sleep 1
tunnel_down
sleep 2
report "tunnel gone, no packet leaves" 0 "$(leaked)"
report "tunnel gone, no internet" no "$(ask on_device "$internet")"

nft add element inet travelpi open_exit '{ wlan1 }'
report "switched off: internet without the tunnel" yes "$(ask on_device "$internet")"
report "with the address of the Pi" 192.0.2.15 "$(ask on_device TCP4:192.0.2.1:81,connect-timeout=1)"
on_device sh -c 'while :; do echo x; sleep 0.05; done | socat - TCP4:198.51.100.1:82' &
sleep 1
nft flush set inet travelpi open_exit
before=$(leaked)
report "the counter works" yes "$([ "$before" -gt 5 ] && echo yes || echo no)"
sleep 2
report "switched on again: open connection stops at once" "$before" "$(leaked)"
report "switched on again: no internet" no "$(ask on_device "$internet")"

echo "# login mode"
mac=$(on_device ip -brief link show dev0 | awk '{ print $3 }')
allow() { # hardware address, seconds
	nft -f - <<-END
		add element inet travelpi login_device { $1 timeout $2s }
		add element inet travelpi login_dns { $1 timeout $2s : 192.0.2.1 }
	END
}
allow 02:00:00:00:00:99 60
report "not for another device" no "$(ask on_device "$internet")"
allow "$mac" 7
report "web page" yes "$(ask on_device "$internet")"
report "DNS goes to the server of the hotel" hotel "$(ask_udp on_device UDP4:10.157.1.1:53)"
report "nothing else" no "$(ask on_device TCP4:198.51.100.1:81,connect-timeout=1)"
report "the dashboard stays reachable" yes "$(ask on_device TCP4:10.157.1.1:80,connect-timeout=1)"
on_device sh -c 'while :; do echo x; sleep 0.05; done | socat - TCP4:198.51.100.1:8080' &
sleep 8
before=$(leaked)
sleep 2
report "time is up: open connection stops at once" "$before" "$(leaked)"
report "time is up: no web page" no "$(ask on_device "$internet")"
report "time is up: DNS of the Pi again" yes "$(ask_udp on_device UDP4:10.157.1.1:53)"
tunnel_up
report "tunnel is back" yes "$(ask on_device "$internet")"

echo "# through the Pi"
report "device -> upstream not over IPv6" no "$(ask on_device 'TCP6:[fd00:2::1]:80,connect-timeout=1')"
report "upstream -> device is closed" no "$(ask on_upstream TCP4:10.157.1.100:80,connect-timeout=1)"

echo "# upstream network -> Pi"
for port in 22 53 80 443; do
	report "TCP port $port is closed" no "$(ask on_upstream "TCP4:192.0.2.15:$port,connect-timeout=1")"
done
report "DNS over UDP is closed" no "$(ask_udp on_upstream UDP4:192.0.2.15:53)"
report "own Wi-Fi address is closed" no "$(ask on_upstream TCP4:10.157.1.1:80,connect-timeout=1)"
report "no ping" no "$(can_ping on_upstream 192.0.2.15)"
report "no IPv6" no "$(ask on_upstream 'TCP6:[fd00:2::15]:80,connect-timeout=1')"

echo "# the Pi itself"
report "root: connectivity check" yes "$(ask on_pi TCP4:192.0.2.1:80,connect-timeout=1)"
report "root: DNS" hotel "$(ask_udp on_pi UDP4:192.0.2.1:53)"
report "nothing else next to the tunnel" no "$(ask on_pi TCP4:192.0.2.1:443,connect-timeout=1)"
report "not over IPv6" no "$(ask on_pi 'TCP6:[fd00:2::1]:80,connect-timeout=1')"
report "everything through the tunnel" yes "$(ask on_pi TCP4:198.51.100.1:443,connect-timeout=1)"
report "loopback" yes "$(ask on_pi TCP4:127.0.0.1:8080,connect-timeout=1)"

echo "# with the files for development"
mkdir "$work/output"
sed "s#/etc/travelpi/firewall.d#$work#" "$here/travelpi.nft" >"$work/ruleset"
sed 's/"eth0"/"wlan1"/' "$here/development-output.nft" >"$work/output/development-output.nft"
cp "$here/development.nft" "$work/development.nft"
nft -f "$work/ruleset"
report "SSH from the upstream side is open" yes "$(ask on_upstream TCP4:192.0.2.15:22,connect-timeout=1)"
report "port 3000 for devices is open" yes "$(ask on_device TCP4:10.157.1.1:3000,connect-timeout=1)"
report "port 3000 from the upstream side is closed" no \
	"$(ask on_upstream TCP4:192.0.2.15:3000,connect-timeout=1)"
report "the Pi may use the cable freely" yes "$(ask on_pi TCP4:192.0.2.1:443,connect-timeout=1)"
report "the devices may not" no "$(ask on_device TCP4:192.0.2.1:80,connect-timeout=1)"

echo
if [ "$failures" -ne 0 ]; then
	echo "$failures checks failed"
	exit 1
fi
echo "all checks passed"
