//! Reads and fills the sets of the ruleset with `nft`.

use std::future::Future;
use std::net::Ipv4Addr;
use std::time::Duration;

use serde_json::Value;

use crate::modules::tool::run;

/// The ruleset on the device. `nftables.service` loads it at boot.
const RULESET: &str = "/etc/nftables.conf";
/// Our own table. Nothing outside of it is touched.
const TABLE: &str = "inet travelpi";

/// What the kernel uses right now.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Loaded {
    /// Traffic may leave without the tunnel: the kill switch is off.
    pub open_exit: bool,
    /// One device may log in at the hotel without the tunnel.
    pub login: bool,
}

/// What the module needs from nftables; a stand-in replaces it in tests.
pub trait Nft: Send {
    /// Reads the sets. An error means that the ruleset is not loaded.
    fn read(&mut self) -> impl Future<Output = Result<Loaded, String>> + Send;

    /// Runs a script as one change: all of it or nothing.
    fn apply(&mut self, script: String) -> impl Future<Output = Result<(), String>> + Send;

    /// Loads the ruleset from the disk again.
    fn reload(&mut self) -> impl Future<Output = Result<(), String>> + Send;
}

#[derive(Default)]
pub struct Kernel;

impl Nft for Kernel {
    async fn read(&mut self) -> Result<Loaded, String> {
        let args = [&["-j", "list", "table"][..], &table()].concat();
        parse(&run("nft", &args, None).await?)
    }

    async fn apply(&mut self, script: String) -> Result<(), String> {
        run("nft", &["-f", "-"], Some(&script)).await.map(|_| ())
    }

    async fn reload(&mut self) -> Result<(), String> {
        let text = std::fs::read_to_string(RULESET).map_err(|error| error.to_string())?;
        // Debian installs its own file there. It would delete all rules.
        if !text.contains("table inet travelpi {") {
            return Err(format!("{RULESET} is not the ruleset of TravelPi"));
        }
        run("nft", &["-f", RULESET], None).await.map(|_| ())
    }
}

fn table() -> Vec<&'static str> {
    TABLE.split(' ').collect()
}

fn parse(json: &str) -> Result<Loaded, String> {
    let json: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let objects = json["nftables"].as_array().ok_or("unexpected output")?;
    // Whether a set has elements; an error if there is no such set.
    let filled = |name: &str| {
        objects
            .iter()
            .map(|object| &object["set"])
            .find(|set| set["name"] == name)
            .map(|set| set["elem"].as_array().is_some_and(|e| !e.is_empty()))
            .ok_or_else(|| format!("the ruleset has no set {name}"))
    };
    Ok(Loaded {
        open_exit: filled("open_exit")?,
        login: filled("login_device")?,
    })
}

/// Script that switches the kill switch. `exits` are the interfaces towards the internet.
pub fn kill_switch(enabled: bool, exits: &[&str]) -> String {
    let mut script = format!("flush set {TABLE} open_exit\n");
    if !enabled {
        let exits = exits.join(", ");
        script += &format!("add element {TABLE} open_exit {{ {exits} }}\n");
    }
    script
}

/// Script that ends the login mode.
pub fn end_login() -> String {
    format!("flush set {TABLE} login_device\nflush map {TABLE} login_dns\n")
}

/// Script that starts the login mode for one device and ends it for any other. `mac` is its
/// hardware address, `dns` the DNS server of the hotel. `None` if the address is not valid.
pub fn start_login(mac: &str, dns: Option<Ipv4Addr>, duration: Duration) -> Option<String> {
    let mut parts = 0;
    let valid = mac.split(':').all(|part| {
        parts += 1;
        part.len() == 2 && part.chars().all(|c| c.is_ascii_hexdigit())
    });
    if !valid || parts != 6 {
        return None;
    }
    let seconds = duration.as_secs();
    let mut script = end_login();
    script += &format!("add element {TABLE} login_device {{ {mac} timeout {seconds}s }}\n");
    if let Some(dns) = dns {
        script +=
            &format!("add element {TABLE} login_dns {{ {mac} timeout {seconds}s : {dns} }}\n");
    }
    Some(script)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_are_read() {
        let output = |elements: &str, device: &str| {
            format!(
                r#"{{"nftables": [{{"metainfo": {{"version": "1.1.3"}}}},
                {{"table": {{"family": "inet", "name": "travelpi", "handle": 1}}}},
                {{"set": {{"family": "inet", "name": "open_exit", "table": "travelpi",
                  "type": "ifname", "handle": 1{elements}}}}},
                {{"set": {{"family": "inet", "name": "login_device", "table": "travelpi",
                  "type": "ether_addr", "handle": 2, "flags": ["timeout"]{device}}}}}]}}"#
            )
        };
        let loaded = |open_exit, login| Ok(Loaded { open_exit, login });
        assert_eq!(parse(&output("", "")), loaded(false, false));
        let open = r#", "elem": ["wlan1"]"#;
        assert_eq!(parse(&output(open, "")), loaded(true, false));
        let device = r#", "elem": [{"elem": {"val": "02:00:00:00:00:01", "timeout": 300}}]"#;
        assert_eq!(parse(&output("", device)), loaded(false, true));
        // Another ruleset, or none: never taken for a kill switch that is on.
        assert!(parse(r#"{"nftables": []}"#).is_err());
        assert!(parse("").is_err());
    }

    #[test]
    fn login_is_for_one_device_and_has_an_end() {
        let dns = Some(Ipv4Addr::new(192, 0, 2, 1));
        let limit = Duration::from_secs(300);
        assert_eq!(
            start_login("02:00:00:00:00:01", dns, limit).unwrap(),
            "flush set inet travelpi login_device\n\
             flush map inet travelpi login_dns\n\
             add element inet travelpi login_device { 02:00:00:00:00:01 timeout 300s }\n\
             add element inet travelpi login_dns { 02:00:00:00:00:01 timeout 300s : 192.0.2.1 }\n"
        );
        for bad in [
            "",
            "02:00:00:00:00",
            "02:00:00:00:00:0g",
            "x }; flush ruleset",
        ] {
            assert_eq!(start_login(bad, dns, limit), None, "{bad}");
        }
    }

    #[test]
    fn kill_switch_empties_or_fills_the_set() {
        assert_eq!(
            kill_switch(true, &["wlan1"]),
            "flush set inet travelpi open_exit\n"
        );
        assert_eq!(
            kill_switch(false, &["wlan1", "eth0"]),
            "flush set inet travelpi open_exit\n\
             add element inet travelpi open_exit { wlan1, eth0 }\n"
        );
    }
}
