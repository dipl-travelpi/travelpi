# Tunnel

The module `tunnel` builds the encrypted WireGuard tunnel `wg0` that all traffic of the devices goes
through. It fills the section `tunnel` of `/v0/status` and carries out the commands under
`/v0/tunnel/` (described in [`api/openapi.yaml`](../../../../api/openapi.yaml)).

**It does not protect anything.** That no packet leaves without the tunnel is the job of the
[firewall](../firewall/README.md), whose rules do not depend on this module or on `travelpid`.

## Files

| File | Content |
|---|---|
| `mod.rs` | The module task: starts the tunnel, watches the handshake, tries again, carries out commands |
| `profile.rs` | Reads and checks a WireGuard configuration file |
| `store.rs` | Where profiles are kept: `/etc/travelpi/tunnel/`, readable only by root |
| `dns.rs` | Tells dnsmasq which DNS servers it may ask |
| `wireguard.rs` | Sets up the interface with `ip` and `wg`, and the `System` trait the tests replace |

## How it works

1. At the start the module takes the profile that was used last. No action by the user is needed.
2. It looks up the address of the server, creates `wg0`, gives it the key, the address and the MTU of
   the profile, and adds the routes.
3. `connecting` becomes `connected` with the first handshake. After 15 seconds without one it shows
   `failed`, but WireGuard goes on trying. After another while the tunnel is set up again, in case
   the name of the server has a new address.
4. When the internet source gets an address (section `uplink`), the module starts at once instead
   of waiting for the next attempt.

**Is the server still there?** WireGuard has no state "disconnected". With a keepalive packet every
25 seconds a working tunnel renews its handshake at least about every 145 seconds, and after 180
seconds WireGuard itself refuses the old keys. An older handshake is therefore shown as `failed`. The
display can be three minutes late; the protection is not, because a packet that goes into a dead
tunnel is still encrypted.

**Routes.** Only what comes from the own Wi-Fi (`iif wlan0`), and what is bound to `wg0` on purpose,
uses the routing table `5450` with the tunnel as the only way out. The Pi itself keeps the normal
routes: it has to reach the VPN server, the time server and the login page of the hotel without a
tunnel. What it may send there is decided by the firewall. The encrypted packets of WireGuard carry
the mark `0x5450`.

## DNS

dnsmasq answers the devices, but has to ask somebody itself. The module writes the servers it may ask
to `/run/travelpi/dns-servers.conf` and sends dnsmasq a SIGHUP:

| Tunnel | Kill switch | dnsmasq asks |
|---|---|---|
| on | on or off | the DNS servers of the profile (or 9.9.9.9 if it names none), only over `wg0` |
| off | on | nobody |
| off | off | the DNS servers of the internet source |

The configuration of dnsmasq needs two lines for it, and no `resolv-file`:

```
no-resolv
servers-file=/run/travelpi/dns-servers.conf
```

Even with a wrong configuration no request of dnsmasq leaves next to the tunnel: the firewall drops
it. The devices would then have no DNS.

## Profiles

A profile is the usual WireGuard configuration file of a VPN provider or of an own server.

- It needs a `PrivateKey`, an IPv4 `Address`, exactly one `[Peer]` with an `Endpoint` (name or IPv4
  address), and `AllowedIPs` with `0.0.0.0/0`.
- IPv6 addresses are left out, because TravelPi uses no IPv6.
- Commands in the file (`PostUp` and the like) are never run.
- Keys are never logged and never returned. `wg` gets them through standard input.
- The files are **not encrypted yet**. That comes with the encrypted storage of `config`; only
  `store.rs` has to change for it.

## Test on the Pi

Needs `wireguard-tools`, a profile, and the ruleset of the firewall.

1. Put a profile on the Pi with `POST /v0/tunnel/add_profile` and connect with
   `POST /v0/tunnel/connect`. Expected: `connecting`, then `connected`.
2. `sudo wg show` shows a handshake and growing counters.
3. A phone in the own Wi-Fi opens a page that shows its address: it is that of the VPN server.
4. DNS: `sudo tcpdump -ni wlan1 port 53` shows no name that the phone opens, only those of the Pi
   itself (VPN server, time server, connectivity check).
5. Restart the Pi and measure the time until `connected` (/LL020/: under 15 seconds once there is an
   internet connection).
