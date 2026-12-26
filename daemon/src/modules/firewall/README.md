# Firewall

All nftables rules of TravelPi live here. The ruleset drops everything that it does not allow
(default deny), for IPv4 and IPv6, and it is the kill switch: devices in the own Wi-Fi reach the
internet only through the tunnel.

## Files

| File | Goes to | What it does |
|---|---|---|
| `travelpi.nft` | `/etc/nftables.conf` | The ruleset, see below |
| `travelpi-forward.conf` | `/etc/sysctl.d/` | Turns on IPv4 forwarding in the kernel. Without it, the Pi does not pass packets between interfaces at all. |
| `time-sync.nft` | `/etc/travelpi/firewall.d/output/` | Lets the time service look up its servers. Only where `systemd-timesyncd` is installed: with an unknown user name nft refuses the whole ruleset. |
| `development.nft` | `/etc/travelpi/firewall.d/` | **Development Pi only:** SSH on every interface and port 3000 for the own Wi-Fi |
| `development-output.nft` | `/etc/travelpi/firewall.d/output/` | **Development Pi only:** the Pi itself may use the cable freely |
| `test-ruleset.sh` | – | Tests the ruleset with real packets on a development computer |
| `mod.rs`, `nft.rs` | – | The module `firewall` of `travelpid`: shows whether the rules are loaded and fills its sets |

## What is allowed

| From | To | Allowed |
|---|---|---|
| own Wi-Fi (`wlan0`, `10.157.1.0/24`) | the Pi | DHCP, DNS (53), mDNS for `travelpi.local` (5353), dashboard (80, 443), ping |
| own Wi-Fi | tunnel (`wg0`) | everything over IPv4, with the address of the tunnel (masquerade) |
| own Wi-Fi | anywhere else | nothing, unless the kill switch is off |
| outside | the Pi | nothing, only answers to connections of the Pi and of a DHCP server |
| outside | own Wi-Fi | only answers |
| the Pi | own Wi-Fi, tunnel | everything |
| the Pi | anywhere else | the packets of the tunnel (mark `0x5450`), DHCP, time (123); as root also DNS and port 80 for the connectivity check |
| anywhere, IPv6 | anywhere | nothing, only on the loopback interface |

SSH is closed on a normal device. Another module that needs an open port asks for a rule here.

## Login mode

Before the login at a hotel the tunnel cannot come up. For the login one device gets a narrow way past
it. The module `portal` starts it with the command `StartLogin` (hardware address of the device and a
duration of at most 10 minutes) and ends it with `EndLogin`.

- The device may use DNS and the web ports 80, 443, 8080 and 8443 without the tunnel, nothing else. For
  all other devices nothing changes.
- **The kernel ends the mode by itself** when the time is up (`timeout` of the set), also if
  `travelpid` has crashed. A restart of `travelpid` ends it too.
- Every packet is checked against the set, so an open connection ends together with the mode.
- DNS requests of the device go to the DNS server of the hotel (`dnat`), because dnsmasq only asks
  through the tunnel.
- A routing rule of the module `tunnel` sends the marked packets (`0x5451`) past the tunnel.

## The kill switch

- **It is a rule, not a reaction.** Without the tunnel there is no rule that lets a packet of a
  device out. It works without `travelpid` and from the first second after boot.
- **Every packet of a device is checked**, not only the first one of a connection. An open
  connection from the time before the kill switch stops at once.
- **dnsmasq is covered as well.** It asks on behalf of the devices, so its requests may only leave
  through the tunnel. This works because it does not run as root.
- **Switching it off** (/LF110/) adds the interfaces towards the internet to the set `open_exit`.
  Nothing else changes. After a restart of the Pi or of `travelpid` the set is empty again.
- **What the dashboard shows** is read from the kernel every 10 seconds. If the ruleset is missing,
  the module loads `/etc/nftables.conf` again; if that fails, it reports `failed`, never "on".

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

**On the development Pi, copy the two development files first.** Without them the ruleset closes SSH on every
interface, and nobody can reach the Pi any more.

```sh
sudo install -D -m 644 development.nft /etc/travelpi/firewall.d/development.nft
sudo install -D -m 644 development-output.nft /etc/travelpi/firewall.d/output/development-output.nft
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
4. A phone joins the own Wi-Fi and gets an address from `10.157.1.0/24`. It can open a website while
   the tunnel is up, and none without it.
5. From a computer in the upstream network, `nmap -Pn <address of wlan1>` shows no open port
   (with `development.nft`: only 22).
6. An IPv6 test page on the phone shows no working IPv6 through the Pi.
7. After `sudo reboot`, steps 1, 2 and 4 still work without doing anything by hand.
8. Kill switch (/LL040/), without `development-output.nft`: record on the uplink while a phone loads
   something, and take the tunnel away. Only packets to the VPN server may show up, and none of them
   readable:

   ```sh
   sudo tcpdump -ni wlan1 not port 51820
   sudo ip link delete wg0
   ```
