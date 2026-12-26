//! Talks to NetworkManager over D-Bus (system bus).
//!
//! It reads the uplink device (state, network, address, connectivity), lists the networks in
//! range and the stored profiles, and carries out the commands: connect, disconnect, scan,
//! forget. NetworkManager keeps the passwords and connects to stored networks by itself.
//!
//! D-Bus interfaces used (all from `org.freedesktop.NetworkManager`):
//! https://networkmanager.dev/docs/api/latest/spec.html

use std::collections::HashMap;
use std::future::Future;
use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::time::{sleep, timeout};
use tokio_stream::StreamExt;
use zbus::proxy::{Builder, CacheProperties};
use zbus::{Connection, Proxy, proxy::SignalStream};
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use crate::core::command::Secret;

use super::networks::{self, AccessPoint, Network, NewProfile, Plan, Profile};
use super::state::Device;

const SERVICE: &str = "org.freedesktop.NetworkManager";
const MANAGER_PATH: &str = "/org/freedesktop/NetworkManager";
const MANAGER: &str = "org.freedesktop.NetworkManager";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
const IP4_CONFIG: &str = "org.freedesktop.NetworkManager.IP4Config";
const ACTIVE_CONNECTION: &str = "org.freedesktop.NetworkManager.Connection.Active";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const PROFILE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
/// Error of `Disconnect` if the device is not connected.
const NOT_ACTIVE: &str = "org.freedesktop.NetworkManager.Device.NotActive";
/// Bits of a profile (`NMSettingsConnectionFlags`) that exists only while it is in use:
/// volatile and external.
const TEMPORARY: u32 = 0x4 | 0x8;
/// `Update2` flag: write the profile to disk.
const TO_DISK: u32 = 0x1;
/// Error NetworkManager returns if no device has this interface name.
const UNKNOWN_DEVICE: &str = "org.freedesktop.NetworkManager.UnknownDevice";
/// Object path NetworkManager uses for "none".
const NONE: &str = "/";

/// A change of the device state, as sent by NetworkManager in the signal `StateChanged`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Change {
    pub state: u32,
    /// Why the state changed (`NMDeviceStateReason`), for example 7 for "no secrets".
    pub reason: u32,
}

/// Where the module gets the device from. NetworkManager on the Pi; a stand-in in tests.
pub trait Source: Send {
    /// Reads the device with this interface name. `Ok(None)` if there is no such device.
    fn read(
        &mut self,
        interface: &str,
    ) -> impl Future<Output = Result<Option<Device>, String>> + Send;

    /// Waits until the device state changes, but at most `limit`.
    fn wait_for_change(&mut self, limit: Duration) -> impl Future<Output = Option<Change>> + Send;

    /// Lists the networks in range and the stored ones.
    fn networks(
        &mut self,
        interface: &str,
    ) -> impl Future<Output = Result<Vec<Network>, String>> + Send;

    /// Asks for a new scan. It is finished when `Device::last_scan` changes.
    fn scan(&mut self, interface: &str) -> impl Future<Output = Result<(), String>> + Send;

    /// Starts connecting. A new profile is only on trial until `keep_new_profile`.
    fn connect(
        &mut self,
        interface: &str,
        plan: &Plan,
    ) -> impl Future<Output = Result<(), String>> + Send;

    /// Stores the profile that is on trial if the device is connected with it now, and deletes
    /// older profiles of the same network. Returns whether it did so.
    fn keep_new_profile(
        &mut self,
        interface: &str,
    ) -> impl Future<Output = Result<bool, String>> + Send;

    /// Ends the connection or the attempt. NetworkManager then stays disconnected.
    fn disconnect(&mut self, interface: &str) -> impl Future<Output = Result<(), String>> + Send;

    /// Deletes all stored profiles of this network.
    fn forget(
        &mut self,
        interface: &str,
        ssid: &str,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

/// NetworkManager on the system bus.
#[derive(Default)]
pub struct NetworkManager {
    connection: Option<Connection>,
    /// Device whose `StateChanged` signal is being received, and the signal stream.
    watched: Option<(OwnedObjectPath, SignalStream<'static>)>,
    /// New profile that has not been connected yet, and its network name. NetworkManager
    /// deletes it by itself if the attempt fails.
    trial: Option<(OwnedObjectPath, String)>,
}

/// A stored profile and where it is.
struct StoredProfile {
    path: OwnedObjectPath,
    profile: Profile,
    /// When it was last connected, in seconds since 1970; 0 for never.
    last_used: u64,
}

impl Source for NetworkManager {
    async fn read(&mut self, interface: &str) -> Result<Option<Device>, String> {
        let result = self.read_device(interface).await;
        if result.is_err() {
            // Start over with a new connection next time, NetworkManager may have restarted.
            self.connection = None;
            self.watched = None;
        }
        result.map_err(|error| error.to_string())
    }

    async fn wait_for_change(&mut self, limit: Duration) -> Option<Change> {
        let Some((_, signals)) = &mut self.watched else {
            sleep(limit).await;
            return None;
        };
        match timeout(limit, signals.next()).await {
            Ok(Some(message)) => {
                // StateChanged(new state, old state, reason)
                let (state, _old, reason): (u32, u32, u32) = message.body().deserialize().ok()?;
                Some(Change { state, reason })
            }
            Ok(None) => {
                self.watched = None;
                None
            }
            Err(_elapsed) => None,
        }
    }

    async fn networks(&mut self, interface: &str) -> Result<Vec<Network>, String> {
        let access_points = self.access_points(interface).await.map_err(text)?;
        let stored = self.stored_profiles(interface).await.map_err(text)?;
        let profiles: Vec<Profile> = stored.into_iter().map(|s| s.profile).collect();
        Ok(networks::merge(access_points, &profiles))
    }

    async fn scan(&mut self, interface: &str) -> Result<(), String> {
        let wireless = self.device(interface, WIRELESS).await.map_err(text)?;
        let options: HashMap<&str, Variant> = HashMap::new();
        wireless
            .call("RequestScan", &(options,))
            .await
            .map_err(text)
    }

    async fn connect(&mut self, interface: &str, plan: &Plan) -> Result<(), String> {
        self.trial = None;
        match plan {
            Plan::Stored { ssid } => self.connect_stored(interface, ssid).await,
            Plan::New(new) => self.connect_new(interface, new).await,
        }
        .map_err(text)
    }

    async fn keep_new_profile(&mut self, interface: &str) -> Result<bool, String> {
        let Some((path, ssid)) = self.trial.clone() else {
            return Ok(false);
        };
        let active = self.active_profile(interface).await.map_err(text)?;
        if active.as_ref() != Some(&path) {
            return Ok(false);
        }
        // Empty settings mean: keep the current ones, including the password.
        let settings: HashMap<&str, HashMap<&str, Variant>> = HashMap::new();
        let options: HashMap<&str, Variant> = HashMap::new();
        let profile = self.proxy(path.to_string(), PROFILE).await.map_err(text)?;
        let _: HashMap<String, OwnedVariant> = profile
            .call("Update2", &(settings, TO_DISK, options))
            .await
            .map_err(text)?;
        self.trial = None;
        self.delete_profiles(interface, &ssid, Some(&path))
            .await
            .map_err(text)?;
        Ok(true)
    }

    async fn disconnect(&mut self, interface: &str) -> Result<(), String> {
        self.trial = None;
        let device = self.device(interface, DEVICE).await.map_err(text)?;
        match device.call("Disconnect", &()).await {
            Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == NOT_ACTIVE => Ok(()),
            result => result.map_err(text),
        }
    }

    async fn forget(&mut self, interface: &str, ssid: &str) -> Result<(), String> {
        self.delete_profiles(interface, ssid, None)
            .await
            .map_err(text)
    }
}

fn text(error: zbus::Error) -> String {
    error.to_string()
}

impl NetworkManager {
    /// The connection to the system bus, opened when it is needed first.
    async fn bus(&mut self) -> zbus::Result<Connection> {
        if let Some(connection) = &self.connection {
            return Ok(connection.clone());
        }
        let connection = Connection::system().await?;
        self.connection = Some(connection.clone());
        Ok(connection)
    }

    async fn proxy(
        &mut self,
        path: String,
        interface: &'static str,
    ) -> zbus::Result<Proxy<'static>> {
        proxy(&self.bus().await?, path, interface).await
    }

    async fn device_path(&mut self, interface: &str) -> zbus::Result<OwnedObjectPath> {
        let manager = self.proxy(MANAGER_PATH.to_string(), MANAGER).await?;
        manager.call("GetDeviceByIpIface", &(interface,)).await
    }

    /// The device with this interface name, seen through one of its D-Bus interfaces.
    async fn device(
        &mut self,
        interface: &str,
        dbus_interface: &'static str,
    ) -> zbus::Result<Proxy<'static>> {
        let path = self.device_path(interface).await?;
        self.proxy(path.to_string(), dbus_interface).await
    }

    /// The access points of the last scan. Without those that hide their name, those whose name
    /// is not valid text, and the own Wi-Fi of the Pi.
    async fn access_points(&mut self, interface: &str) -> zbus::Result<Vec<AccessPoint>> {
        let own = own_addresses();
        let wireless = self.device(interface, WIRELESS).await?;
        let paths: Vec<OwnedObjectPath> = wireless.call("GetAllAccessPoints", &()).await?;
        let mut found = Vec::new();
        for path in paths {
            // An access point can disappear while the list is being read.
            match self.access_point(path).await {
                Ok((address, ap)) if !ap.ssid.is_empty() && !own.contains(&address) => {
                    found.push(ap);
                }
                Ok(_) => {}
                Err(error) => tracing::debug!(%error, "cannot read an access point"),
            }
        }
        Ok(found)
    }

    /// One access point with its hardware address.
    async fn access_point(&mut self, path: OwnedObjectPath) -> zbus::Result<(String, AccessPoint)> {
        let ap = self.proxy(path.to_string(), ACCESS_POINT).await?;
        let ssid: Vec<u8> = ap.get_property("Ssid").await?;
        let address: String = ap.get_property("HwAddress").await?;
        let strength: u8 = ap.get_property("Strength").await?;
        let flags: u32 = ap.get_property("Flags").await?;
        let wpa: u32 = ap.get_property("WpaFlags").await?;
        let rsn: u32 = ap.get_property("RsnFlags").await?;
        let ap = AccessPoint {
            ssid: String::from_utf8(ssid).unwrap_or_default(),
            strength,
            protection: networks::protection(flags, wpa | rsn),
        };
        Ok((address.to_lowercase(), ap))
    }

    /// The Wi-Fi profiles on disk that this interface can use.
    async fn stored_profiles(&mut self, interface: &str) -> zbus::Result<Vec<StoredProfile>> {
        let settings = self.proxy(SETTINGS_PATH.to_string(), SETTINGS).await?;
        let paths: Vec<OwnedObjectPath> = settings.call("ListConnections", &()).await?;
        let mut stored = Vec::new();
        for path in paths {
            let profile = self.proxy(path.to_string(), PROFILE).await?;
            let flags: u32 = profile.get_property("Flags").await?;
            if flags & TEMPORARY != 0 {
                continue;
            }
            let settings: ProfileSettings = profile.call("GetSettings", &()).await?;
            if let Some((profile, last_used)) = read_profile(&settings, interface) {
                stored.push(StoredProfile {
                    path,
                    profile,
                    last_used,
                });
            }
        }
        Ok(stored)
    }

    async fn connect_stored(&mut self, interface: &str, ssid: &str) -> zbus::Result<()> {
        let device = self.device_path(interface).await?;
        let stored = self.stored_profiles(interface).await?;
        let profile = stored
            .into_iter()
            .filter(|s| s.profile.ssid == ssid)
            .max_by_key(|s| s.last_used)
            .ok_or_else(|| zbus::Error::Failure("profile is gone".into()))?;
        let manager = self.proxy(MANAGER_PATH.to_string(), MANAGER).await?;
        let any_access_point = ObjectPath::try_from(NONE)?;
        let _active: OwnedObjectPath = manager
            .call(
                "ActivateConnection",
                &(profile.path, device, any_access_point),
            )
            .await?;
        Ok(())
    }

    async fn connect_new(&mut self, interface: &str, new: &NewProfile) -> zbus::Result<()> {
        let device = self.device_path(interface).await?;
        let manager = self.proxy(MANAGER_PATH.to_string(), MANAGER).await?;
        let any_access_point = ObjectPath::try_from(NONE)?;
        // "volatile": NetworkManager deletes the profile when it is no longer in use, so a
        // wrong password is never stored.
        let options = HashMap::from([("persist", Variant::from("volatile"))]);
        let (profile, _active, _result): (
            OwnedObjectPath,
            OwnedObjectPath,
            HashMap<String, OwnedVariant>,
        ) = manager
            .call(
                "AddAndActivateConnection2",
                &(
                    new_settings(interface, new),
                    device,
                    any_access_point,
                    options,
                ),
            )
            .await?;
        self.trial = Some((profile, new.ssid.clone()));
        Ok(())
    }

    /// The profile the device is connected or connecting with.
    async fn active_profile(&mut self, interface: &str) -> zbus::Result<Option<OwnedObjectPath>> {
        let device = self.device(interface, DEVICE).await?;
        let active: OwnedObjectPath = device.get_property("ActiveConnection").await?;
        if active.as_str() == NONE {
            return Ok(None);
        }
        let active = self.proxy(active.to_string(), ACTIVE_CONNECTION).await?;
        Ok(Some(active.get_property("Connection").await?))
    }

    /// Deletes the stored profiles of a network, except `keep`.
    async fn delete_profiles(
        &mut self,
        interface: &str,
        ssid: &str,
        keep: Option<&OwnedObjectPath>,
    ) -> zbus::Result<()> {
        for stored in self.stored_profiles(interface).await? {
            if stored.profile.ssid == ssid && Some(&stored.path) != keep {
                let profile = self.proxy(stored.path.to_string(), PROFILE).await?;
                profile.call::<_, _, ()>("Delete", &()).await?;
            }
        }
        Ok(())
    }

    async fn read_device(&mut self, interface: &str) -> zbus::Result<Option<Device>> {
        let connection = self.bus().await?;

        let manager = proxy(&connection, MANAGER_PATH.to_string(), MANAGER).await?;
        let path: OwnedObjectPath = match manager.call("GetDeviceByIpIface", &(interface,)).await {
            Ok(path) => path,
            Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == UNKNOWN_DEVICE => {
                self.watched = None;
                return Ok(None);
            }
            Err(error) => return Err(error),
        };

        let device = proxy(&connection, path.to_string(), DEVICE).await?;
        if self.watched.as_ref().map(|(watched, _)| watched) != Some(&path) {
            let signals = device.receive_signal("StateChanged").await?;
            self.watched = Some((path.clone(), signals));
        }

        let state: u32 = device.get_property("State").await?;
        let connectivity: u32 = device.get_property("Ip4Connectivity").await?;

        let wireless = proxy(&connection, path.to_string(), WIRELESS).await?;
        let last_scan: i64 = wireless.get_property("LastScan").await?;
        let access_point: OwnedObjectPath = wireless.get_property("ActiveAccessPoint").await?;
        let (ssid, strength) = if access_point.as_str() == NONE {
            (None, None)
        } else {
            let ap = proxy(&connection, access_point.to_string(), ACCESS_POINT).await?;
            let ssid: Vec<u8> = ap.get_property("Ssid").await?;
            let strength: u8 = ap.get_property("Strength").await?;
            (
                Some(String::from_utf8_lossy(&ssid).into_owned()),
                Some(strength),
            )
        };

        let ip4_config: OwnedObjectPath = device.get_property("Ip4Config").await?;
        let ipv4 = if ip4_config.as_str() == NONE {
            None
        } else {
            let config = proxy(&connection, ip4_config.to_string(), IP4_CONFIG).await?;
            let addresses: Vec<HashMap<String, OwnedVariant>> =
                config.get_property("AddressData").await?;
            first_address(&addresses)
        };

        Ok(Some(Device {
            state,
            ssid,
            strength,
            ipv4,
            connectivity,
            last_scan,
        }))
    }
}

/// A proxy that always asks NetworkManager, without a cache, so every read is current.
async fn proxy(
    connection: &Connection,
    path: String,
    interface: &'static str,
) -> zbus::Result<Proxy<'static>> {
    Builder::<Proxy>::new(connection)
        .destination(SERVICE)
        .path(path)
        .interface(interface)
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

/// Settings of a profile as NetworkManager returns them: section, key, value. Passwords are
/// not included.
type ProfileSettings = HashMap<String, HashMap<String, OwnedVariant>>;

/// Reads network name, protection and last use. `None` if the profile is not for a Wi-Fi
/// network or belongs to another interface.
fn read_profile(settings: &ProfileSettings, interface: &str) -> Option<(Profile, u64)> {
    let value = |section: &str, key: &str| settings.get(section)?.get(key);
    let text = |section: &str, key: &str| <&str>::try_from(value(section, key)?).ok();

    if text("connection", "type") != Some("802-11-wireless")
        || text("802-11-wireless", "mode").is_some_and(|mode| mode != "infrastructure")
        || text("connection", "interface-name").is_some_and(|name| name != interface)
    {
        return None;
    }
    let ssid = value("802-11-wireless", "ssid")?.try_clone().ok()?;
    let ssid = String::from_utf8(Vec::<u8>::try_from(ssid).ok()?).ok()?;
    let key_mgmt = text("802-11-wireless-security", "key-mgmt");
    let last_used = value("connection", "timestamp").and_then(|v| u64::try_from(v).ok());
    let profile = Profile {
        ssid,
        protection: networks::profile_protection(key_mgmt),
    };
    Some((profile, last_used.unwrap_or(0)))
}

/// Settings of a new profile. NetworkManager adds everything that is not given here.
fn new_settings<'a>(
    interface: &'a str,
    new: &'a NewProfile,
) -> HashMap<&'static str, HashMap<&'static str, Variant<'a>>> {
    let mut settings = HashMap::from([
        (
            "connection",
            HashMap::from([
                ("id", Variant::from(new.ssid.as_str())),
                ("type", Variant::from("802-11-wireless")),
                // Never use the profile on the adapter of the own Wi-Fi.
                ("interface-name", Variant::from(interface)),
                ("autoconnect", Variant::from(true)),
            ]),
        ),
        (
            "802-11-wireless",
            HashMap::from([
                ("ssid", Variant::from(new.ssid.as_bytes())),
                ("mode", Variant::from("infrastructure")),
                ("hidden", Variant::from(new.hidden)),
            ]),
        ),
        // TravelPi uses no IPv6: the firewall drops it.
        (
            "ipv6",
            HashMap::from([("method", Variant::from("disabled"))]),
        ),
    ]);
    if let Some((password, key_mgmt)) = &new.key {
        settings.insert("802-11-wireless-security", security(password, key_mgmt));
    }
    settings
}

fn security<'a>(password: &'a Secret, key_mgmt: &'a str) -> HashMap<&'static str, Variant<'a>> {
    HashMap::from([
        ("key-mgmt", Variant::from(key_mgmt)),
        ("psk", Variant::from(password.expose())),
    ])
}

/// Hardware addresses of this computer, in lower case. The adapter also sees the own Wi-Fi of
/// the Pi; connecting to it makes no sense.
fn own_addresses() -> Vec<String> {
    let Ok(interfaces) = std::fs::read_dir("/sys/class/net") else {
        return Vec::new();
    };
    interfaces
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("address")).ok())
        .map(|address| address.trim().to_lowercase())
        .collect()
}

/// `AddressData` is a list of entries like `{"address": "192.0.2.15", "prefix": 24}`.
fn first_address(addresses: &[HashMap<String, OwnedVariant>]) -> Option<Ipv4Addr> {
    addresses
        .iter()
        .filter_map(|entry| entry.get("address"))
        .filter_map(|value| <&str>::try_from(value).ok())
        .find_map(|text| text.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::uplink::networks::Protection;

    fn owned(value: Variant) -> OwnedVariant {
        value.try_to_owned().unwrap()
    }

    fn new_profile() -> NewProfile {
        let password: Secret = serde_json::from_value("made-up-password".into()).unwrap();
        NewProfile {
            ssid: "Hotel-Guest".into(),
            key: Some((password, "wpa-psk")),
            hidden: false,
        }
    }

    /// What NetworkManager would return for the settings of `new_profile`.
    fn stored_settings() -> ProfileSettings {
        let new = new_profile();
        new_settings("wlan1", &new)
            .into_iter()
            .map(|(section, values)| {
                let values = values
                    .into_iter()
                    .map(|(key, value)| (key.to_string(), owned(value)))
                    .collect();
                (section.to_string(), values)
            })
            .collect()
    }

    #[test]
    fn own_profile_is_recognized_again() {
        let expected = Profile {
            ssid: "Hotel-Guest".into(),
            protection: Protection::Psk,
        };
        assert_eq!(
            read_profile(&stored_settings(), "wlan1"),
            Some((expected, 0))
        );
    }

    #[test]
    fn profiles_of_others_are_left_alone() {
        assert_eq!(read_profile(&stored_settings(), "wlan0"), None);
        let mut hotspot = stored_settings();
        let wireless = hotspot.get_mut("802-11-wireless").unwrap();
        wireless.insert("mode".into(), owned(Variant::from("ap")));
        assert_eq!(read_profile(&hotspot, "wlan1"), None);
    }

    #[test]
    fn open_network_has_no_security_settings() {
        let new = NewProfile {
            key: None,
            ..new_profile()
        };
        assert!(!new_settings("wlan1", &new).contains_key("802-11-wireless-security"));
    }
}
