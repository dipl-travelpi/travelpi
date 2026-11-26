# Setup

Everything that turns a fresh Raspberry Pi OS image into a TravelPi: the first-boot
configuration (cloud-init), the setup script and the systemd units.

## Base image

Every TravelPi, and every development device, starts from this one image, so that everybody
works on the same base. Do not use a newer release until this section is updated.

| | |
|---|---|
| System | Raspberry Pi OS Lite, 64-bit (arm64), based on Debian 13 "Trixie", no desktop |
| Release | 2026-10-06 |
| File | `2026-10-06-raspios-trixie-arm64-lite.img.xz` |
| Download | <https://downloads.raspberrypi.com/raspios_lite_arm64/images/raspios_lite_arm64-2026-10-06/2026-10-06-raspios-trixie-arm64-lite.img.xz> |
| SHA-256 | `483db18a48da399b5b7022ffae9a07bc6d99daab30e593aedac09b69ff422843` |
| Device | Raspberry Pi 3 Model B (not 3 B+), microSD card of at least 8 GB |
| Wi-Fi | onboard Wi-Fi for the own network, a USB Wi-Fi adapter for the upstream connection |
| Power | a 5.1 V / 2.5 A micro-USB power supply. A computer's USB port is not enough: the device may reboot under load |

Raspberry Pi Imager only offers the latest release in its list, so download the file above and
use it as a custom image.

### 1. Download and verify

```bash
curl -LO https://downloads.raspberrypi.com/raspios_lite_arm64/images/raspios_lite_arm64-2026-10-06/2026-10-06-raspios-trixie-arm64-lite.img.xz
echo "483db18a48da399b5b7022ffae9a07bc6d99daab30e593aedac09b69ff422843  2026-10-06-raspios-trixie-arm64-lite.img.xz" | sha256sum -c
```

On macOS use `shasum -a 256 -c` instead of `sha256sum -c`. On Windows (PowerShell), compare the
output of `Get-FileHash 2026-10-06-raspios-trixie-arm64-lite.img.xz` with the value above. The
check must print `OK` (or the same value). If it does not, delete the file and download it again.

### 2. Flash with Raspberry Pi Imager

Choose the device "Raspberry Pi 3", then "Use custom" with the downloaded file, then the SD card.
Apply these settings when Imager offers to customise the image:

| Setting | Value |
|---|---|
| Hostname | `pi` (the name `travelpi` comes with the hostname feature) |
| Time zone | `Europe/Vienna` |
| User | `pi`, with a password of your own (needed for `sudo`) |
| SSH | on, public-key authentication only; paste the public keys of everybody who works on this device |
| Wi-Fi | only for development, see below |
| Wi-Fi country | `AT` (needed later for the access point) |

Never write a password or Wi-Fi credentials into a file in this repository.

**Wi-Fi during development.** Until the own Wi-Fi exists, the device can join a known Wi-Fi
with the onboard adapter (`wlan0`) so that it is reachable over SSH. The onboard adapter later
becomes the access point. Before that, connect the USB adapter (`wlan1`) to the known Wi-Fi and
check SSH over it, otherwise access is lost.

### 3. First boot and check

Insert the card, connect the USB Wi-Fi adapter and the power supply. The first boot takes a few
minutes. Find the address in the device list of your router, or try `ping pi.local`. Then, from
the root of this repository:

```bash
ssh pi@<address> 'bash -s' < setup/check-base.sh
```

`check-base.sh` only reads the system and changes nothing. Every line starts with `OK`, `WARN`
or `FAIL`. The device is a valid base when there is no `FAIL`; the exit code is then `0`.

## Own Wi-Fi during development

`ap/` holds the configuration of the own Wi-Fi: `hostapd.conf` (access point on `wlan0`, SSID
`TravelPi`, WPA2) and `dnsmasq.conf` (addresses `10.157.1.100` to `10.157.1.199`, the Pi is
`10.157.1.1`, DNS, IPv4 only). Later the `ap` module of `travelpid` starts the own Wi-Fi; until
then two scripts start and stop it by hand.

Connect over the USB Wi-Fi adapter (`wlan1`) or a cable first, never over `wlan0`: the script
refuses to run otherwise. Copy the folder to the device and start it:

```bash
scp -r setup/ap pi@<address>:
ssh pi@<address> sudo bash ap/start-dev.sh
```

The first run installs `hostapd` and `dnsmasq` and creates a random Wi-Fi password in
`/etc/travelpi/ap-passphrase` (root only; it is printed once). hostapd logs to
`/run/travelpi/hostapd.log`, dnsmasq to the journal (`journalctl -t dnsmasq-dhcp`). Nothing starts at boot, and
`wlan0` is released from NetworkManager only until the next reboot, so a reboot always brings
back the previous state. `sudo bash ap/stop-dev.sh` stops the own Wi-Fi without a reboot.

Where to look when something goes wrong (all paths on the device):

| What | Path | How to read it |
|---|---|---|
| hostapd configuration in use (with the password) | `/run/travelpi/hostapd.conf` | root only; built by `start-dev.sh` from `ap/hostapd.conf` |
| hostapd log | `/run/travelpi/hostapd.log` | `sudo tail -f /run/travelpi/hostapd.log` |
| hostapd control interface | `/run/hostapd/wlan0` | `sudo hostapd_cli -i wlan0 status`; without a command it prints events live |
| dnsmasq configuration | `ap/dnsmasq.conf` in the copied folder | read directly from there |
| dnsmasq log | journal | `journalctl -t dnsmasq -t dnsmasq-dhcp` |
| Wi-Fi password | `/etc/travelpi/ap-passphrase` | root only; never copy it into the repository |
