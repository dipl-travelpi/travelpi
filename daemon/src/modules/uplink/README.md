# Uplink

The module `uplink` looks after the connection to the internet source: the upstream Wi-Fi that the
USB adapter (`wlan1`) is in. It fills the section `uplink` of `/v0/status`, keeps the list of
networks for `/v0/uplink/networks` and carries out the commands `connect`, `disconnect`, `scan` and
`forget` (all described in [`api/openapi.yaml`](../../../../api/openapi.yaml)).

NetworkManager does the actual work; the module talks to it over D-Bus. NetworkManager also stores
the passwords and connects to stored networks by itself, so this works without `travelpid`.

## Files

| File | Content |
|---|---|
| `mod.rs` | The module task: reads the device, reports the section, carries out commands, retries if NetworkManager is not reachable |
| `networks.rs` | Which networks there are and what a connect command means for each kind; plain functions, no D-Bus |
| `state.rs` | Maps what NetworkManager says onto the section; plain functions, no D-Bus |
| `networkmanager.rs` | Everything that goes over D-Bus (`zbus`), and the `Source` trait the tests replace |

## How it works

1. Ask NetworkManager for the device with the interface name `wlan1` (`GetDeviceByIpIface`).
   No such device: `state: unavailable`, `interface: null`.
2. Read the device state, the active access point (network name, signal), the IPv4 address
   and the connectivity check.
3. Map the thirteen device states of NetworkManager onto the five of the API:

   | NetworkManager | API |
   |---|---|
   | unknown, unmanaged, unavailable | `unavailable` |
   | disconnected, deactivating | `disconnected` |
   | prepare, config, need-auth, ip-config, ip-check, secondaries | `connecting` |
   | activated | `connected` |
   | failed | `failed` |

4. Wait for the next state change (D-Bus signal `StateChanged`), at most 2 seconds, then read
   again. Signal strength and the connectivity check change without a state change, so they are
   picked up by the 2-second refresh.

Details that are easy to get wrong:

- **Failed only lasts a moment.** NetworkManager goes from `failed` to `disconnected` right
  away and drops the reason, and may go on to another stored network. The module therefore takes
  the reason from the `StateChanged` signal, reports `failed` at once and shows it for at least
  5 seconds, then until NetworkManager starts a new attempt.
- **Own error texts only.** The reason code becomes a short text such as
  `wrong or missing password`, `network not found` or `no address received`, never raw output.
- **Signal limit.** A change of only `signal` is reported at most every 5 seconds; every other
  change is reported at once, with the current signal (agreed in TRA-21 and TRA-22).
- **`internet`** is the IPv4 connectivity check of NetworkManager for this device: `true` only
  with full access, `false` with none, limited or a captive portal, `null` while unknown or not
  connected. It is only meaningful if the check is enabled (see "Test on the Pi").
- **NetworkManager not reachable:** `state: failed`, `error: NetworkManager not reachable`, then
  a new try after 5 s, doubled up to 60 s.

## Connecting

What `connect` does depends on the network and on whether there is a password:

| Network | without password | with password |
|---|---|---|
| stored | uses the stored profile | tries the new password, then replaces the stored profile |
| open | new profile | rejected: it could be a copy of a protected network |
| WPA2, WPA3 | rejected: password needed | new profile |
| 802.1X, WEP, Enhanced Open | rejected | rejected |
| not found by the scan | new profile, hidden network | new profile, hidden network |

- **A wrong password is never stored.** A new profile starts as `volatile`: NetworkManager deletes
  it by itself when the attempt fails. Only when the device is connected with it, the module writes
  it to disk (`Update2`) and deletes older profiles of the same network. Until then the old
  password stays.
- **Profiles are tied to `wlan1`** and have IPv6 disabled. Profiles of other interfaces are neither
  listed nor deleted.
- **`disconnect` lasts** until the next `connect` or a restart: NetworkManager does not connect by
  itself after it.
- **Passwords** are in the files of NetworkManager, readable only by root. They are not encrypted;
  how they are covered by the boot lock is still open.
- **Rights:** `travelpid` must be allowed to change system connections in NetworkManager. As root
  it is; another user needs a polkit rule.

## Check on a development computer

```sh
cargo test uplink
```

The tests replace NetworkManager by a script (`Source` in `networkmanager.rs`) and run with a
paused clock, so they take no real time.

In simulation mode (`--simulate`) the commands work with made-up networks, for the dashboard.

Against the real NetworkManager of a Linux laptop: change `INTERFACE`
in `mod.rs` to the Wi-Fi interface of the laptop (`ip link`), then

```sh
cargo run -- --socket ./travelpid.sock
curl --unix-socket travelpid.sock http://localhost/v0/status
```

This reads only, but the commands really change the Wi-Fi connection of the laptop. Do not commit the
changed interface name.

## Test on the Pi

Needs the binary built for the Pi (see `daemon/README.md`).

1. Start `travelpid`. In a second terminal, follow the events:

   ```sh
   sudo ./travelpid
   sudo curl -N --unix-socket /run/travelpid/api.sock http://localhost/v0/events
   ```

2. Check that the connectivity check is enabled, otherwise `internet` stays meaningless:

   ```sh
   busctl get-property org.freedesktop.NetworkManager /org/freedesktop/NetworkManager \
     org.freedesktop.NetworkManager ConnectivityCheckAvailable ConnectivityCheckEnabled
   nmcli networking connectivity check
   ```

   The first command must print `b true` twice, the second `full` while the Pi has internet.
   With the check disabled, NetworkManager reports full connectivity whenever the device is
   connected (seen on a laptop with NetworkManager 1.5x), so `internet` would be `true` even
   behind a captive portal. Enabling the check is part of the setup.

3. Look for networks, then connect. `travelpi` asks for the password, so it does not end up in the
   shell history:

   ```sh
   sudo curl -X POST --unix-socket /run/travelpid/api.sock http://localhost/v0/uplink/scan
   sudo curl --unix-socket /run/travelpid/api.sock http://localhost/v0/uplink/networks
   sudo ./travelpi uplink connect "<network name>"
   ```

   Expected: `connecting`, then `connected` with the network name, a signal, the address of `wlan1`
   and `internet: true`. The network is `saved` in the list. The own Wi-Fi is not in the list.

4. Connect again with a wrong password: `failed` with `wrong or missing password`, then back to the
   network with the old password. Connect to a second network, then back to the first one with an
   empty password. Restart the Pi: it connects by itself.

5. Unplug the USB adapter: `unavailable`, `interface: null`. Plug it in again.

Careful on the shared Pi: if SSH runs over `wlan1`, steps 3 to 5 cut your own connection. Do
them only with another way to the Pi (for example `wlan0` in the home network, before the access
point is started).
