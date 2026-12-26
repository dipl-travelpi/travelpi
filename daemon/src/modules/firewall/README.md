# Firewall

All nftables rules of TravelPi live here. The base ruleset drops everything that it does not
allow (default deny), for IPv4 and IPv6. There is no tunnel and no kill switch yet; those follow
in later issues.

## Files

| File | Goes to | What it does |
|---|---|---|
| `travelpi.nft` | `/etc/nftables.conf` | The ruleset, see below |
| `travelpi-forward.conf` | `/etc/sysctl.d/` | Turns on IPv4 forwarding in the kernel. Without it, the Pi does not pass packets between interfaces at all. |
| `development.nft` | `/etc/travelpi/firewall.d/` | **Development Pi only:** SSH on every interface and port 3000 for the own Wi-Fi |
| `test-ruleset.sh` | – | Tests the ruleset with real packets on a development computer |

## What is allowed

| From | To | Allowed |
|---|---|---|
| own Wi-Fi (`wlan0`, `10.157.1.0/24`) | the Pi | DHCP, DNS (53), mDNS for `travelpi.local` (5353), dashboard (80, 443), ping |
| own Wi-Fi | uplink (`wlan1`) | everything over IPv4, with the address of the Pi (masquerade) |
| uplink | the Pi | nothing, only answers to connections of the Pi and of a DHCP server |
| uplink | own Wi-Fi | only answers |
| the Pi | anywhere | everything (restricted together with the kill switch) |
| anywhere, IPv6 | anywhere | nothing into or through the Pi, only on the loopback interface |

SSH is closed on a normal device. Another module that needs an open port asks for a rule here.

Interface names and the address range are variables at the top of `travelpi.nft`. The names are
the ones found on the development Pi (onboard chip `wlan0`, USB adapter `wlan1`); check them with
`ip link` before relying on them.

The ruleset only touches its own table `inet travelpi`. Loading the file again replaces that
table in one step and leaves rules of other programs alone. It does not depend on `travelpid`:
`nftables.service` loads it at boot, before the network is up.

## Test on a development computer

No root needed: the script builds a small network of three namespaces (a device, the Pi, the
upstream network) and sends real packets through the ruleset. It first shows that everything is
reachable without rules, so a closed port really is the work of the ruleset.

```sh
./test-ruleset.sh
```

Only the syntax:

```sh
unshare -rn nft -c -f travelpi.nft
```

## Install on the Pi

The package `nftables` must be installed. On the current Raspberry Pi OS Lite image it is already
there, but `nftables.service` is disabled, so no rules are loaded at boot until it is enabled.

**On the development Pi, copy `development.nft` first.** Without it the ruleset closes SSH on every
interface, and nobody can reach the Pi any more.

```sh
sudo install -D -m 644 development.nft /etc/travelpi/firewall.d/development.nft
```

Try the ruleset until the next reboot, with a safety net that removes it after five minutes:

```sh
sudo systemd-run --on-active=5min nft delete table inet travelpi
sudo nft -c -f travelpi.nft && sudo nft -f travelpi.nft
```

Open a **second** SSH connection to see that new connections still work. Only then install it for
good:

```sh
sudo cp travelpi.nft /etc/nftables.conf
sudo cp travelpi-forward.conf /etc/sysctl.d/
sudo sysctl --system
sudo systemctl enable --now nftables.service
```

`nftables.service` loads `/etc/nftables.conf` at every boot, so the rules are active before any
traffic is forwarded. Copying the file replaces the default `/etc/nftables.conf` of the system.

## Test on the Pi

1. `sysctl net.ipv4.ip_forward` shows `1`.
2. `sudo nft list ruleset` shows the table `inet travelpi` with the rules above.
3. The Pi is connected to an upstream Wi-Fi on `wlan1`, and the own Wi-Fi runs on `wlan0`.
4. A phone joins the own Wi-Fi, gets an address from `10.157.1.0/24` and can open a website.
5. From a computer in the upstream network, `nmap -Pn <address of wlan1>` shows no open port
   (with `development.nft`: only 22).
6. An IPv6 test page on the phone shows no working IPv6 through the Pi.
7. After `sudo reboot`, steps 1, 2 and 4 still work without doing anything by hand.
