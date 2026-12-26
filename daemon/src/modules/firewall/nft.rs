//! Reads and fills the sets of the ruleset with `nft`.

use std::future::Future;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_are_read() {
        let output = |elements: &str| {
            format!(
                r#"{{"nftables": [{{"metainfo": {{"version": "1.1.3"}}}},
                {{"table": {{"family": "inet", "name": "travelpi", "handle": 1}}}},
                {{"set": {{"family": "inet", "name": "open_exit", "table": "travelpi",
                  "type": "ifname", "handle": 1{elements}}}}}]}}"#
            )
        };
        assert_eq!(parse(&output("")), Ok(Loaded { open_exit: false }));
        let open = output(r#", "elem": ["wlan1"]"#);
        assert_eq!(parse(&open), Ok(Loaded { open_exit: true }));
        // Another ruleset, or none: never taken for a kill switch that is on.
        assert!(parse(r#"{"nftables": []}"#).is_err());
        assert!(parse("").is_err());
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
