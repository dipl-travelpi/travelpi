//! Reads a WireGuard profile: the configuration file a VPN provider hands out.
//!
//! The format is that of `wg-quick`. Only what TravelPi needs is used. Commands in the file
//! (`PostUp` and the like) are never run.

use std::net::Ipv4Addr;

use crate::core::command::Secret;

const DEFAULT_MTU: u32 = 1420;
/// Seconds between keepalive packets if the profile does not say. They keep the way through the
/// NAT of the hotel open and make WireGuard renew the handshake, which shows that the server
/// is still there.
const DEFAULT_KEEPALIVE: u16 = 25;

#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub private_key: Secret,
    /// Addresses of the Pi in the tunnel, with prefix length.
    pub addresses: Vec<String>,
    /// DNS servers behind the tunnel. Can be empty.
    pub dns: Vec<Ipv4Addr>,
    pub mtu: u32,
    pub public_key: String,
    pub preshared_key: Option<Secret>,
    pub endpoint: Endpoint,
    pub keepalive: u16,
}

/// Address of the VPN server.
#[derive(Debug, Clone, PartialEq)]
pub struct Endpoint {
    /// IPv4 address or name.
    pub host: String,
    pub port: u16,
}

/// Reads the text of a profile. The error says what is wrong, without repeating any of it.
pub fn parse(text: &str) -> Result<Profile, &'static str> {
    let mut section = "";
    let mut private_key = None;
    let mut addresses = Vec::new();
    let mut dns = Vec::new();
    let mut mtu = DEFAULT_MTU;
    let mut peers = 0;
    let mut public_key = None;
    let mut preshared_key = None;
    let mut endpoint = None;
    let mut keepalive = DEFAULT_KEEPALIVE;
    let mut allowed: Vec<String> = Vec::new();

    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            section = match line.to_lowercase().as_str() {
                "[interface]" => "interface",
                "[peer]" => {
                    peers += 1;
                    "peer"
                }
                _ => return Err("not a WireGuard profile: unknown section"),
            };
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .ok_or("not a WireGuard profile: a line has no '='")?;
        let value = value.trim();
        let list = || value.split(',').map(str::trim).filter(|v| !v.is_empty());
        match (section, name.trim().to_lowercase().as_str()) {
            ("interface", "privatekey") => private_key = Some(key(value)?),
            ("interface", "address") => {
                // IPv6 addresses are left out: TravelPi uses no IPv6.
                for address in list().filter(|a| !a.contains(':')) {
                    addresses.push(ipv4_network(address).ok_or("Address is not valid")?);
                }
            }
            // Search domains and IPv6 servers are left out.
            ("interface", "dns") => dns.extend(list().filter_map(|v| v.parse::<Ipv4Addr>().ok())),
            ("interface", "mtu") => {
                mtu = value
                    .parse()
                    .ok()
                    .filter(|mtu| (576..=1500).contains(mtu))
                    .ok_or("MTU is not valid")?;
            }
            // Settings of `wg-quick` that TravelPi decides itself, and commands.
            (
                "interface",
                "listenport" | "fwmark" | "table" | "saveconfig" | "preup" | "postup" | "predown"
                | "postdown",
            ) => {}
            ("peer", "publickey") => public_key = Some(key(value)?),
            ("peer", "presharedkey") => preshared_key = Some(key(value)?),
            ("peer", "endpoint") => endpoint = Some(read_endpoint(value)?),
            ("peer", "allowedips") => allowed.extend(list().map(String::from)),
            ("peer", "persistentkeepalive") if value.eq_ignore_ascii_case("off") => {}
            ("peer", "persistentkeepalive") => {
                let seconds: u16 = value
                    .parse()
                    .map_err(|_| "PersistentKeepalive is not valid")?;
                if seconds > 0 {
                    keepalive = seconds.min(DEFAULT_KEEPALIVE);
                }
            }
            _ => return Err("the profile has a setting that is not supported"),
        }
    }

    if peers != 1 {
        return Err("the profile must have exactly one [Peer]");
    }
    if addresses.is_empty() {
        return Err("the profile has no IPv4 Address");
    }
    // Anything less would leave a part of the traffic without a way out.
    let has = |network: &str| allowed.iter().any(|a| a == network);
    let everything = has("0.0.0.0/0") || (has("0.0.0.0/1") && has("128.0.0.0/1"));
    if !everything {
        return Err("AllowedIPs must contain 0.0.0.0/0");
    }
    Ok(Profile {
        private_key: Secret::new(private_key.ok_or("the profile has no PrivateKey")?),
        addresses,
        dns,
        mtu,
        public_key: public_key.ok_or("the profile has no PublicKey")?,
        preshared_key: preshared_key.map(Secret::new),
        endpoint: endpoint.ok_or("the profile has no Endpoint")?,
        keepalive,
    })
}

/// A WireGuard key: 32 bytes in Base64, which is 43 characters and one '='.
fn key(value: &str) -> Result<String, &'static str> {
    let base64 = |c: char| c.is_ascii_alphanumeric() || c == '+' || c == '/';
    match value.strip_suffix('=') {
        Some(key) if key.len() == 43 && key.chars().all(base64) => Ok(value.to_string()),
        _ => Err("a key in the profile is not valid"),
    }
}

/// `10.2.0.2/32`; without a prefix length it is a single address.
fn ipv4_network(value: &str) -> Option<String> {
    let (address, prefix) = value.split_once('/').unwrap_or((value, "32"));
    let address: Ipv4Addr = address.parse().ok()?;
    let prefix: u8 = prefix.parse().ok().filter(|p| *p <= 32)?;
    Some(format!("{address}/{prefix}"))
}

fn read_endpoint(value: &str) -> Result<Endpoint, &'static str> {
    let (host, port) = value.rsplit_once(':').ok_or("Endpoint has no port")?;
    if host.contains(':') {
        return Err("Endpoint must be a name or an IPv4 address");
    }
    let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    if host.is_empty() || host.starts_with('-') || !host.chars().all(valid) {
        return Err("Endpoint is not valid");
    }
    match port.parse() {
        Ok(port) if port > 0 => Ok(Endpoint {
            host: host.to_string(),
            port,
        }),
        _ => Err("Endpoint is not valid"),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A profile as a provider would write it, with made-up keys.
    pub const EXAMPLE: &str = "\
# made-up example
[Interface]
PrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=
Address = 10.2.0.2/32, fd00::2/128
DNS = 10.2.0.1, fd00::1, example.org
PostUp = touch /tmp/never

[Peer]
PublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA=
AllowedIPs = 0.0.0.0/0, ::/0
Endpoint = vpn.example.org:51820
";

    #[test]
    fn profile_of_a_provider_is_read() {
        let profile = parse(EXAMPLE).unwrap();
        assert_eq!(profile.addresses, ["10.2.0.2/32"]);
        assert_eq!(profile.dns, [Ipv4Addr::new(10, 2, 0, 1)]);
        assert_eq!(profile.endpoint.host, "vpn.example.org");
        assert_eq!(profile.endpoint.port, 51820);
        assert_eq!((profile.mtu, profile.keepalive), (1420, 25));
        assert_eq!(profile.preshared_key, None);
        // Files from Windows end their lines differently.
        assert_eq!(parse(&EXAMPLE.replace('\n', "\r\n")).unwrap(), profile);
    }

    #[test]
    fn bad_profiles_are_refused() {
        let changed = |from: &str, to: &str| {
            assert!(EXAMPLE.contains(from));
            parse(&EXAMPLE.replace(from, to))
        };
        for (from, to) in [
            ("0.0.0.0/0, ", ""),
            ("[Peer]", "[Peer]\n[Peer]"),
            ("vpn.example.org:51820", "vpn.example.org"),
            ("vpn.example.org:51820", "[fd00::5]:51820"),
            ("vpn.example.org:51820", "vpn example:1"),
            ("AAA=", "="),
            ("10.2.0.2/32", "10.2.0.2/33"),
            ("10.2.0.2/32, ", ""),
            ("PostUp", "Unknown"),
            ("[Interface]", "[Something]"),
        ] {
            assert!(changed(from, to).is_err(), "{from} -> {to}");
        }
        assert!(parse("").is_err());
        assert!(parse("just text").is_err());
    }

    #[test]
    fn debug_output_hides_the_private_key() {
        let text = format!("{:?}", parse(EXAMPLE).unwrap());
        assert!(!text.contains("AAAAAAAA"));
    }
}
