//! Module `ap`: the own Wi-Fi that devices connect to (hostapd and dnsmasq on `wlan0`).
//!
//! For now the module only observes. hostapd and dnsmasq are started by
//! `setup/ap/start-dev.sh`; starting and stopping them from here comes later. Every
//! [`POLL`] the module reads the state of hostapd through its control socket and the address
//! of the interface, and reports the whole `ap` section. The core sends an event only when
//! something changed.

use std::net::Ipv4Addr;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use tokio::time::{sleep, timeout};

use crate::core::reporter::Reporter;
use crate::core::status::{ApState, ApStatus, Section};

/// Interface of the access point: the onboard Wi-Fi (decision 0008).
const INTERFACE: &str = "wlan0";
/// Folder of hostapd's control sockets (`ctrl_interface` in `setup/ap/hostapd.conf`).
const CONTROL_DIR: &str = "/run/hostapd";
/// How often the state is read while everything works.
const POLL: Duration = Duration::from_secs(2);
/// Pauses after an error: 5 s, doubled up to 60 s, so that tools are not called in a loop.
const ERROR_PAUSE_FIRST: Duration = Duration::from_secs(5);
const ERROR_PAUSE_MAX: Duration = Duration::from_secs(60);
/// Longest wait for an answer of `hostapd_cli` or `ip`.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

pub async fn run(reporter: Reporter<ApStatus>) {
    let mut error_pause = ERROR_PAUSE_FIRST;
    loop {
        let status = read_status().await;
        let failed = status.state == ApState::Failed;
        reporter.set(status);

        if failed {
            sleep(error_pause).await;
            error_pause = (error_pause * 2).min(ERROR_PAUSE_MAX);
        } else {
            error_pause = ERROR_PAUSE_FIRST;
            sleep(POLL).await;
        }
    }
}

/// Reads the current state from the system.
async fn read_status() -> ApStatus {
    let interface_exists = Path::new("/sys/class/net").join(INTERFACE).exists();
    let hostapd_running = Path::new(CONTROL_DIR).join(INTERFACE).exists();

    let hostapd = if interface_exists && hostapd_running {
        Some(
            run_command(
                "hostapd_cli",
                &["-p", CONTROL_DIR, "-i", INTERFACE, "status"],
            )
            .await,
        )
    } else {
        None
    };
    let address = if interface_exists {
        run_command("ip", &["-o", "-4", "addr", "show", "dev", INTERFACE])
            .await
            .ok()
    } else {
        None
    };

    build_status(interface_exists, hostapd, address.as_deref())
}

/// Runs a command and returns its standard output, or `Err` if it fails or takes too long.
async fn run_command(program: &'static str, args: &[&str]) -> Result<String, ()> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let call = tokio::task::spawn_blocking(move || Command::new(program).args(&args).output());
    match timeout(COMMAND_TIMEOUT, call).await {
        Ok(Ok(Ok(output))) if output.status.success() => {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }
        _ => Err(()),
    }
}

/// Builds the section from what was read. `hostapd` is `None` when hostapd is not running,
/// `address` is the output of `ip -o -4 addr show dev <interface>`.
fn build_status(
    interface_exists: bool,
    hostapd: Option<Result<String, ()>>,
    address: Option<&str>,
) -> ApStatus {
    let base = ApStatus {
        interface: Some(INTERFACE.to_string()),
        ..ApStatus::initial()
    };
    if !interface_exists {
        return ApStatus {
            state: ApState::Unavailable,
            error: Some(format!("{INTERFACE} not found")),
            ..base
        };
    }
    let Some(hostapd) = hostapd else {
        return ApStatus {
            state: ApState::Stopped,
            ..base
        };
    };
    let Ok(output) = hostapd else {
        return ApStatus {
            state: ApState::Failed,
            error: Some("hostapd does not answer".to_string()),
            ..base
        };
    };

    let info = parse_hostapd_status(&output);
    let state = match info.state.as_deref() {
        Some("ENABLED") => ApState::Running,
        Some("DISABLED") => ApState::Stopped,
        Some("UNINITIALIZED" | "COUNTRY_UPDATE" | "ACS" | "HT_SCAN" | "DFS") => ApState::Starting,
        _ => ApState::Failed,
    };
    let error = (state == ApState::Failed).then(|| "unexpected state of hostapd".to_string());
    let running = state == ApState::Running;

    ApStatus {
        state,
        ssid: info.ssid.filter(|_| running),
        channel: info.channel.filter(|_| running),
        subnet: address.and_then(subnet_from_ip_output).filter(|_| running),
        clients: info.clients.filter(|_| running),
        error,
        ..base
    }
}

/// The values of `hostapd_cli status` the module uses.
#[derive(Debug, Default, PartialEq)]
struct HostapdInfo {
    state: Option<String>,
    ssid: Option<String>,
    channel: Option<u32>,
    clients: Option<u32>,
}

/// Parses the `key=value` lines of `hostapd_cli status`. Only the first network (`[0]`) is
/// used; TravelPi runs one.
fn parse_hostapd_status(output: &str) -> HostapdInfo {
    let mut info = HostapdInfo::default();
    for line in output.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "state" => info.state = Some(value.to_string()),
            "ssid[0]" => info.ssid = Some(value.to_string()),
            "channel" => info.channel = value.parse().ok(),
            "num_sta[0]" => info.clients = value.parse().ok(),
            _ => {}
        }
    }
    info
}

/// Turns the first address in the output of `ip -o -4 addr show` (for example
/// `10.157.1.1/24`) into its network (`10.157.1.0/24`).
fn subnet_from_ip_output(output: &str) -> Option<String> {
    let address = output
        .split_whitespace()
        .skip_while(|word| *word != "inet")
        .nth(1)?;
    let (ip, prefix) = address.split_once('/')?;
    let ip: Ipv4Addr = ip.parse().ok()?;
    let prefix: u32 = prefix.parse().ok().filter(|p| *p <= 32)?;
    let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
    Some(format!("{}/{prefix}", Ipv4Addr::from(u32::from(ip) & mask)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Output of `hostapd_cli status` on the development Pi (2026-11-13), shortened.
    const HOSTAPD_RUNNING: &str = "\
state=ENABLED
phy=phy0
freq=2437
num_sta_non_erp=0
channel=6
ssid[0]=TravelPi
num_sta[0]=2
";
    const IP_OUTPUT: &str = "4: wlan0    inet 10.157.1.1/24 scope global wlan0\\       \
valid_lft forever preferred_lft forever\n";

    #[test]
    fn running_access_point_is_reported_with_all_fields() {
        let status = build_status(true, Some(Ok(HOSTAPD_RUNNING.into())), Some(IP_OUTPUT));
        assert_eq!(
            status,
            ApStatus {
                interface: Some("wlan0".into()),
                state: ApState::Running,
                ssid: Some("TravelPi".into()),
                channel: Some(6),
                subnet: Some("10.157.1.0/24".into()),
                clients: Some(2),
                error: None,
            }
        );
    }

    #[test]
    fn missing_interface_is_unavailable() {
        let status = build_status(false, None, None);
        assert_eq!(status.state, ApState::Unavailable);
        assert_eq!(status.error.as_deref(), Some("wlan0 not found"));
    }

    #[test]
    fn hostapd_not_running_is_stopped_without_error() {
        let status = build_status(true, None, Some(IP_OUTPUT));
        assert_eq!(status.state, ApState::Stopped);
        assert_eq!(status.error, None);
        assert_eq!(status.subnet, None);
    }

    #[test]
    fn hostapd_not_answering_is_failed() {
        let status = build_status(true, Some(Err(())), Some(IP_OUTPUT));
        assert_eq!(status.state, ApState::Failed);
        assert_eq!(status.error.as_deref(), Some("hostapd does not answer"));
    }

    #[test]
    fn hostapd_states_are_mapped() {
        let state_of = |s: &str| build_status(true, Some(Ok(format!("state={s}\n"))), None).state;
        assert_eq!(state_of("ENABLED"), ApState::Running);
        assert_eq!(state_of("DISABLED"), ApState::Stopped);
        assert_eq!(state_of("COUNTRY_UPDATE"), ApState::Starting);
        assert_eq!(state_of("HT_SCAN"), ApState::Starting);
        assert_eq!(state_of("SOMETHING_NEW"), ApState::Failed);
    }

    #[test]
    fn fields_are_null_unless_running() {
        let starting = HOSTAPD_RUNNING.replace("state=ENABLED", "state=HT_SCAN");
        let status = build_status(true, Some(Ok(starting)), Some(IP_OUTPUT));
        assert_eq!(status.state, ApState::Starting);
        assert_eq!(
            (status.ssid, status.clients, status.subnet),
            (None, None, None)
        );
    }

    #[test]
    fn subnet_is_computed_from_the_address() {
        assert_eq!(
            subnet_from_ip_output(IP_OUTPUT).as_deref(),
            Some("10.157.1.0/24")
        );
        assert_eq!(
            subnet_from_ip_output("3: wlan0 inet 10.157.2.77/23 scope global").as_deref(),
            Some("10.157.2.0/23")
        );
        assert_eq!(subnet_from_ip_output(""), None);
        assert_eq!(subnet_from_ip_output("inet 10.157.1.1/40"), None);
    }
}
