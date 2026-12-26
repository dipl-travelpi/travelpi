//! Which networks there are, and what to do when the user picks one.
//!
//! Everything here is a plain function without D-Bus, so it can be tested on any computer.

use crate::core::command::{ConnectRequest, Secret};
use crate::core::status::{Security, UplinkNetwork};

/// How a network is protected, as far as it matters for connecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    Open,
    /// WPA2, or WPA2 and WPA3 together.
    Psk,
    /// WPA3 only.
    Sae,
    /// User name or certificate (802.1X), WEP, Enhanced Open: not supported.
    Unsupported,
}

/// One access point from the last scan.
#[derive(Debug, Clone, PartialEq)]
pub struct AccessPoint {
    pub ssid: String,
    pub strength: u8,
    pub protection: Protection,
}

/// One stored profile of NetworkManager.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub ssid: String,
    pub protection: Protection,
}

/// A network the user can pick: all access points with the same name, or a stored profile.
#[derive(Debug, Clone, PartialEq)]
pub struct Network {
    pub ssid: String,
    /// `None` if the network is stored but was not found by the last scan.
    pub signal: Option<u8>,
    pub protection: Protection,
    pub saved: bool,
}

// Bits of `NM80211ApFlags` and `NM80211ApSecurityFlags`.
// https://networkmanager.dev/docs/api/latest/nm-dbus-types.html#NM80211ApSecurityFlags
const PRIVACY: u32 = 0x1;
const KEY_PSK: u32 = 0x100;
const KEY_802_1X: u32 = 0x200;
const KEY_SAE: u32 = 0x400;
const KEY_OWE: u32 = 0x800;
const KEY_SUITE_B_192: u32 = 0x2000;

/// Reads the protection from the flags of an access point. `security` holds the WPA and the
/// RSN flags together.
pub fn protection(flags: u32, security: u32) -> Protection {
    if security & KEY_PSK != 0 {
        Protection::Psk
    } else if security & KEY_SAE != 0 {
        Protection::Sae
    } else if security & (KEY_802_1X | KEY_OWE | KEY_SUITE_B_192) != 0 || flags & PRIVACY != 0 {
        // The privacy bit without any key management is WEP.
        Protection::Unsupported
    } else {
        Protection::Open
    }
}

/// Reads the protection from `key-mgmt` of a stored profile (`None`: no security settings).
pub fn profile_protection(key_mgmt: Option<&str>) -> Protection {
    match key_mgmt {
        None => Protection::Open,
        Some("wpa-psk") => Protection::Psk,
        Some("sae") => Protection::Sae,
        Some(_) => Protection::Unsupported,
    }
}

/// Puts access points and stored profiles together: one entry per name, with the values of the
/// strongest access point; the strongest network first, stored ones out of range last.
pub fn merge(mut access_points: Vec<AccessPoint>, profiles: &[Profile]) -> Vec<Network> {
    access_points.sort_by(|a, b| b.strength.cmp(&a.strength).then(a.ssid.cmp(&b.ssid)));
    let mut networks: Vec<Network> = Vec::new();
    for ap in access_points {
        if networks.iter().all(|n| n.ssid != ap.ssid) {
            networks.push(Network {
                saved: profiles.iter().any(|p| p.ssid == ap.ssid),
                ssid: ap.ssid,
                signal: Some(ap.strength.min(100)),
                protection: ap.protection,
            });
        }
    }
    for profile in profiles {
        if networks.iter().all(|n| n.ssid != profile.ssid) {
            networks.push(Network {
                ssid: profile.ssid.clone(),
                signal: None,
                protection: profile.protection,
                saved: true,
            });
        }
    }
    networks
}

/// The entry of `GET /v0/uplink/networks`.
pub fn to_api(network: &Network) -> UplinkNetwork {
    UplinkNetwork {
        ssid: network.ssid.clone(),
        signal: network.signal,
        security: match network.protection {
            Protection::Open => Security::Open,
            Protection::Psk | Protection::Sae => Security::Password,
            Protection::Unsupported => Security::Unsupported,
        },
        saved: network.saved,
    }
}

/// What to tell NetworkManager for a connect command.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// Use the stored profile of this network.
    Stored { ssid: String },
    /// Create a new profile. It is stored only once the connection works.
    New(NewProfile),
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewProfile {
    pub ssid: String,
    /// Password and `key-mgmt` for NetworkManager; `None` for an open network.
    pub key: Option<(Secret, &'static str)>,
    /// The scan did not find it, so NetworkManager has to ask for it by name.
    pub hidden: bool,
}

/// Decides how to carry out a connect command, or why it cannot be carried out.
///
/// The password decides: without one, a stored network is used as it is stored; with one, a
/// new profile replaces the stored one, for example after the hotel has changed its password.
pub fn plan(request: ConnectRequest, networks: &[Network]) -> Result<Plan, &'static str> {
    let ConnectRequest { ssid, password } = request;
    let known = networks.iter().find(|n| n.ssid == ssid);
    let in_range = known.filter(|n| n.signal.is_some());

    let key = match (password, in_range.map(|n| n.protection)) {
        (None, _) if known.is_some_and(|n| n.saved) => return Ok(Plan::Stored { ssid }),
        (_, Some(Protection::Unsupported)) => return Err("this type of network is not supported"),
        (None, Some(Protection::Psk | Protection::Sae)) => return Err("password needed"),
        // Never connect to an open network when the user expects a protected one: it could be
        // a copy with the same name.
        (Some(_), Some(Protection::Open)) => return Err("network is open, it has no password"),
        (None, _) => None,
        (Some(password), Some(Protection::Sae)) => Some((password, "sae")),
        (Some(password), _) => Some((password, "wpa-psk")),
    };
    Ok(Plan::New(NewProfile {
        ssid,
        key,
        hidden: in_range.is_none(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ap(ssid: &str, strength: u8, protection: Protection) -> AccessPoint {
        AccessPoint {
            ssid: ssid.into(),
            strength,
            protection,
        }
    }

    fn profile(ssid: &str) -> Profile {
        Profile {
            ssid: ssid.into(),
            protection: Protection::Psk,
        }
    }

    fn networks() -> Vec<Network> {
        merge(
            vec![
                ap("Airport-Free", 40, Protection::Open),
                ap("Hotel-Guest", 55, Protection::Psk),
                ap("Hotel-Guest", 80, Protection::Psk),
                ap("New-Hotel", 60, Protection::Sae),
                ap("University", 30, Protection::Unsupported),
                ap("Home", 20, Protection::Psk),
            ],
            &[profile("Home"), profile("Far-Away")],
        )
    }

    fn connect(ssid: &str, password: Option<&str>) -> Result<Plan, &'static str> {
        let request = json!({"ssid": ssid, "password": password});
        plan(serde_json::from_value(request).unwrap(), &networks())
    }

    #[test]
    fn protection_is_read_from_the_flags() {
        let cases = [
            (0, 0, Protection::Open),
            (1, 0, Protection::Unsupported), // WEP
            (1, 0x188, Protection::Psk),
            (1, 0x588, Protection::Psk), // WPA2 and WPA3
            (1, 0x488, Protection::Sae),
            (1, 0x288, Protection::Unsupported), // 802.1X
            (0, 0x888, Protection::Unsupported), // Enhanced Open
        ];
        for (flags, security, expected) in cases {
            assert_eq!(protection(flags, security), expected, "{security:#x}");
        }
    }

    #[test]
    fn one_entry_per_name_strongest_first() {
        let list: Vec<_> = networks()
            .into_iter()
            .map(|n| (n.ssid, n.signal, n.saved))
            .collect();
        let entry = |ssid: &str, signal, saved| (ssid.to_string(), signal, saved);
        assert_eq!(
            list,
            [
                entry("Hotel-Guest", Some(80), false),
                entry("New-Hotel", Some(60), false),
                entry("Airport-Free", Some(40), false),
                entry("University", Some(30), false),
                entry("Home", Some(20), true),
                entry("Far-Away", None, true),
            ]
        );
    }

    #[test]
    fn stored_network_needs_no_password() {
        for ssid in ["Home", "Far-Away"] {
            let stored = Plan::Stored { ssid: ssid.into() };
            assert_eq!(connect(ssid, None), Ok(stored));
        }
    }

    #[test]
    fn new_password_replaces_the_stored_one() {
        let Ok(Plan::New(new)) = connect("Home", Some("made-up-password")) else {
            panic!("a new profile is needed");
        };
        assert_eq!(new.key.unwrap().1, "wpa-psk");
        assert!(!new.hidden);
    }

    #[test]
    fn protection_decides_about_the_password() {
        let new = |ssid, password| match connect(ssid, password) {
            Ok(Plan::New(new)) => (new.key.map(|(_, key_mgmt)| key_mgmt), new.hidden),
            other => panic!("{ssid}: {other:?}"),
        };
        let password = Some("made-up-password");
        assert_eq!(new("Airport-Free", None), (None, false));
        assert_eq!(new("Hotel-Guest", password), (Some("wpa-psk"), false));
        assert_eq!(new("New-Hotel", password), (Some("sae"), false));
        // Not found by the scan: a hidden network.
        assert_eq!(new("Hidden", password), (Some("wpa-psk"), true));
        assert_eq!(new("Hidden", None), (None, true));

        assert_eq!(connect("Hotel-Guest", None), Err("password needed"));
        assert!(connect("Airport-Free", password).is_err());
        assert!(connect("University", password).is_err());
    }
}
