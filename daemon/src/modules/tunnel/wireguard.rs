//! Sets up the tunnel interface with `ip` and `wg`.

use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use tokio::time::timeout;

use super::dns;
use super::profile::{Endpoint, Profile};
use crate::modules::tool::run;

/// Name of the tunnel interface. The firewall relies on it.
pub const INTERFACE: &str = "wg0";
/// Interface of the own Wi-Fi: what comes from there goes into the tunnel.
const OWN_WIFI: &str = "wlan0";
/// Mark on the encrypted packets WireGuard itself sends. The firewall relies on it.
const MARK: &str = "0x5450";
/// Routing table for everything that goes into the tunnel.
const TABLE: &str = "5450";
/// Mark on the packets of a device in the login mode, set by the firewall. They go past the
/// tunnel.
const LOGIN_MARK: &str = "0x5451";
/// How long looking up the name of the server may take.
const LOOKUP_LIMIT: Duration = Duration::from_secs(5);

/// What the module needs from the system; a stand-in replaces it in tests.
pub trait System: Send {
    /// Finds the address of the server.
    fn look_up(
        &mut self,
        endpoint: &Endpoint,
    ) -> impl Future<Output = Result<SocketAddrV4, String>> + Send;

    /// Creates the tunnel interface. An existing one is replaced.
    fn up(
        &mut self,
        profile: &Profile,
        server: SocketAddrV4,
    ) -> impl Future<Output = Result<(), String>> + Send;

    /// Removes the tunnel interface. It is fine if there is none.
    fn down(&mut self) -> impl Future<Output = Result<(), String>> + Send;

    /// Time of the last handshake with the server in seconds since 1970; 0 for never.
    fn last_handshake(&mut self) -> impl Future<Output = Result<u64, String>> + Send;

    /// Gives dnsmasq the servers it may ask.
    fn set_dns(&mut self, servers: &str) -> impl Future<Output = Result<(), String>> + Send;
}

#[derive(Default)]
pub struct WireGuard;

impl System for WireGuard {
    async fn look_up(&mut self, endpoint: &Endpoint) -> Result<SocketAddrV4, String> {
        let name = (endpoint.host.as_str(), endpoint.port);
        let addresses = timeout(LOOKUP_LIMIT, tokio::net::lookup_host(name))
            .await
            .map_err(|_| "no answer from the DNS server".to_string())?
            .map_err(|error| error.to_string())?;
        addresses
            .into_iter()
            .find_map(|address| match address {
                SocketAddr::V4(address) => Some(address),
                SocketAddr::V6(_) => None,
            })
            .ok_or_else(|| "the server has no IPv4 address".to_string())
    }

    async fn up(&mut self, profile: &Profile, server: SocketAddrV4) -> Result<(), String> {
        self.down().await?;
        ip(&["link", "add", INTERFACE, "type", "wireguard"]).await?;
        let result = configure(profile, server).await;
        if result.is_err() {
            // Leave nothing half finished behind.
            let _ = self.down().await;
        }
        result
    }

    async fn down(&mut self) -> Result<(), String> {
        if ip(&["link", "show", INTERFACE]).await.is_err() {
            return Ok(());
        }
        // The routes in the table go with the interface.
        ip(&["link", "delete", INTERFACE]).await
    }

    async fn last_handshake(&mut self) -> Result<u64, String> {
        let text = run("wg", &["show", INTERFACE, "latest-handshakes"], None).await?;
        // One line per server: public key, tab, time.
        text.split_whitespace()
            .nth(1)
            .and_then(|time| time.parse().ok())
            .ok_or_else(|| "wg shows no server".to_string())
    }

    async fn set_dns(&mut self, servers: &str) -> Result<(), String> {
        dns::write(servers).await
    }
}

async fn ip(args: &[&str]) -> Result<(), String> {
    run("ip", args, None).await.map(|_| ())
}

async fn configure(profile: &Profile, server: SocketAddrV4) -> Result<(), String> {
    // Through standard input: arguments and files could be read by others.
    let settings = settings(profile, server);
    run("wg", &["setconf", INTERFACE, "/dev/stdin"], Some(&settings)).await?;
    for address in &profile.addresses {
        ip(&["-4", "address", "add", address, "dev", INTERFACE]).await?;
    }
    let mtu = profile.mtu.to_string();
    ip(&["link", "set", INTERFACE, "mtu", &mtu, "up"]).await?;

    // Only traffic of the devices, and what is sent through the tunnel on purpose, uses the
    // table. The Pi itself keeps its own way out: it has to reach the server, the time server
    // and the login page of the hotel without the tunnel.
    ip(&[
        "-4", "route", "add", "default", "dev", INTERFACE, "table", TABLE,
    ])
    .await?;
    for rule in [
        ["fwmark", LOGIN_MARK, "lookup", "main", "priority", "5449"],
        ["iif", OWN_WIFI, "lookup", TABLE, "priority", TABLE],
        ["oif", INTERFACE, "lookup", TABLE, "priority", TABLE],
    ] {
        // Without the tunnel the table is empty and the rules do nothing, so they stay.
        // Remove them first, otherwise they would be there twice.
        let _ = ip(&[&["-4", "rule", "delete"][..], &rule].concat()).await;
        ip(&[&["-4", "rule", "add"][..], &rule].concat()).await?;
    }
    Ok(())
}

/// The settings in the format of `wg setconf`.
fn settings(profile: &Profile, server: SocketAddrV4) -> String {
    let preshared = match &profile.preshared_key {
        Some(key) => format!("PresharedKey = {}\n", key.expose()),
        None => String::new(),
    };
    format!(
        "[Interface]\nPrivateKey = {}\nFwMark = {MARK}\n\
         [Peer]\nPublicKey = {}\n{preshared}Endpoint = {server}\n\
         AllowedIPs = {}/0\nPersistentKeepalive = {}\n",
        profile.private_key.expose(),
        profile.public_key,
        Ipv4Addr::UNSPECIFIED,
        profile.keepalive,
    )
}

#[cfg(test)]
mod tests {
    use super::super::profile::{parse, tests::EXAMPLE};
    use super::*;

    #[test]
    fn settings_have_no_ipv6_and_no_commands() {
        let server = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 51820);
        let text = settings(&parse(EXAMPLE).unwrap(), server);
        assert!(text.contains("Endpoint = 192.0.2.1:51820\n"));
        assert!(text.contains("AllowedIPs = 0.0.0.0/0\n"));
        assert!(text.contains("FwMark = 0x5450\n"));
        assert!(!text.contains("::") && !text.contains("PostUp"));
        assert!(!text.contains("PresharedKey"));
    }

    #[tokio::test]
    async fn address_needs_no_dns_server() {
        let endpoint = Endpoint {
            host: "192.0.2.1".into(),
            port: 51820,
        };
        let server = WireGuard.look_up(&endpoint).await.unwrap();
        assert_eq!(server.to_string(), "192.0.2.1:51820");
    }
}
