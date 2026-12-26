//! Tells dnsmasq which DNS servers it may ask, so that DNS goes through the tunnel as well.
//!
//! dnsmasq reads them from a file of its own (`servers-file`), again after the signal SIGHUP.

use std::net::Ipv4Addr;
use std::path::Path;

use super::profile::Profile;
use super::wireguard::INTERFACE;
use crate::modules::tool::run;

const FOLDER: &str = "/run/travelpi";
const FILE: &str = "dns-servers.conf";
/// The DNS servers of the internet source, written by NetworkManager.
const NETWORK_SERVERS: &str = "/run/NetworkManager/resolv.conf";
/// Used through the tunnel if the profile names no DNS server (Quad9).
const DEFAULT_SERVER: Ipv4Addr = Ipv4Addr::new(9, 9, 9, 9);

/// Content of the file for the current situation.
///
/// With a tunnel only the servers behind it are asked. The interface is part of each entry, so
/// a request cannot take another way. Without a tunnel nobody is asked, unless the kill switch
/// is off: then it is the servers of the hotel.
pub fn servers(tunnel: Option<&Profile>, kill_switch_off: bool) -> String {
    match tunnel {
        Some(profile) if profile.dns.is_empty() => through_tunnel(&[DEFAULT_SERVER]),
        Some(profile) => through_tunnel(&profile.dns),
        None if kill_switch_off => network_servers()
            .iter()
            .map(|server| format!("server={server}\n"))
            .collect(),
        None => String::new(),
    }
}

fn through_tunnel(servers: &[Ipv4Addr]) -> String {
    servers
        .iter()
        .map(|server| format!("server={server}@{INTERFACE}\n"))
        .collect()
}

/// The first DNS server of the internet source. The firewall needs it for the login mode.
pub fn network_server() -> Option<Ipv4Addr> {
    network_servers().first().copied()
}

fn network_servers() -> Vec<Ipv4Addr> {
    name_servers(&std::fs::read_to_string(NETWORK_SERVERS).unwrap_or_default())
}

/// The IPv4 servers in a file like `/etc/resolv.conf`.
fn name_servers(resolv_conf: &str) -> Vec<Ipv4Addr> {
    resolv_conf
        .lines()
        .filter_map(|line| line.strip_prefix("nameserver")?.trim().parse().ok())
        .collect()
}

/// Writes the file and lets dnsmasq read it. dnsmasq also forgets the answers it has kept.
pub async fn write(servers: &str) -> Result<(), String> {
    let folder = Path::new(FOLDER);
    let new = folder.join("dns-servers.new");
    // Not secret: dnsmasq reads the file as its own user.
    std::fs::create_dir_all(folder)
        .and_then(|()| std::fs::write(&new, servers))
        .and_then(|()| std::fs::rename(&new, folder.join(FILE)))
        .map_err(|error| error.to_string())?;
    // An error means that dnsmasq is not running; it reads the file when it starts.
    let _ = run("pkill", &["-HUP", "-x", "dnsmasq"], None).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::profile::{parse, tests::EXAMPLE};
    use super::*;

    #[test]
    fn servers_depend_on_the_tunnel() {
        let mut profile = parse(EXAMPLE).unwrap();
        for kill_switch_off in [false, true] {
            let text = servers(Some(&profile), kill_switch_off);
            assert_eq!(text, "server=10.2.0.1@wg0\n");
        }
        profile.dns.clear();
        assert_eq!(servers(Some(&profile), false), "server=9.9.9.9@wg0\n");
        assert_eq!(servers(None, false), "");
    }

    #[test]
    fn name_servers_are_read() {
        let text = "# made by NetworkManager\nsearch hotel.example\n\
                    nameserver 192.0.2.1\nnameserver fd00::1\n";
        assert_eq!(name_servers(text), [Ipv4Addr::new(192, 0, 2, 1)]);
    }
}
