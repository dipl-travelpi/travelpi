//! Simulation mode (`--simulate`): made-up values for every section, so that the dashboard
//! and the API can be used on a laptop without the real hardware.
//!
//! These two tasks are also the example of how a module looks: an async function that gets
//! a `Reporter` for its section and reports the whole section whenever something changes.
//! `uplink` also shows how a module takes commands.

use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::sleep;

use crate::core::command::{
    CommandReceiver, ConnectRequest, FirewallCommand, Request, TunnelCommand, UplinkCommand,
};
use crate::core::reporter::Reporter;
use crate::core::status::{
    ApState, ApStatus, FirewallState, FirewallStatus, Section, Security, TunnelProfile,
    TunnelProfiles, TunnelState, TunnelStatus, UplinkNetwork, UplinkNetworks, UplinkState,
    UplinkStatus,
};

/// Simulated own Wi-Fi: starts, then runs with a number of devices that changes every 10 s.
pub async fn ap(reporter: Reporter<ApStatus>) {
    reporter.set(ApStatus {
        interface: Some("wlan0".into()),
        state: ApState::Starting,
        ..ApStatus::initial()
    });
    sleep(Duration::from_secs(2)).await;

    let running = ApStatus {
        interface: Some("wlan0".into()),
        state: ApState::Running,
        ssid: Some("TravelPi".into()),
        channel: Some(6),
        subnet: Some("10.157.1.0/24".into()),
        clients: Some(0),
        error: None,
    };
    for clients in [0, 1, 2, 3, 2, 1].into_iter().cycle() {
        reporter.set(ApStatus {
            clients: Some(clients),
            ..running.clone()
        });
        sleep(Duration::from_secs(10)).await;
    }
}

/// With this password the simulated uplink fails to connect.
const WRONG_PASSWORD: &str = "wrong-password";

/// Simulated internet source. It goes through all five states by itself until the first
/// command to connect or disconnect arrives; from then on it does only what it is told.
pub async fn uplink(
    reporter: Reporter<UplinkStatus>,
    commands: CommandReceiver<UplinkCommand>,
    networks: watch::Sender<UplinkNetworks>,
) {
    networks.send_replace(simulated_networks());
    let mut request = tokio::select! {
        request = connection_command(&reporter, &commands, &networks) => request,
        () = uplink_demo(&reporter) => return,
    };
    loop {
        // A new command interrupts the one before.
        let command = accept(request);
        let next = connection_command(&reporter, &commands, &networks);
        tokio::pin!(next);
        request = tokio::select! {
            request = &mut next => request,
            () = follow(&reporter, &networks, command) => next.await,
        };
    }
}

/// Waits for the next command to connect or disconnect, and meanwhile takes care of the list of
/// networks. Without an adapter the module can do nothing.
async fn connection_command(
    reporter: &Reporter<UplinkStatus>,
    commands: &CommandReceiver<UplinkCommand>,
    networks: &watch::Sender<UplinkNetworks>,
) -> Request<UplinkCommand> {
    loop {
        let request = commands.recv().await;
        if reporter.current().state == UplinkState::Unavailable {
            request.reject("Wi-Fi adapter is not ready");
            continue;
        }
        match request.command.clone() {
            UplinkCommand::Connect(_) | UplinkCommand::Disconnect => return request,
            UplinkCommand::Scan => {
                request.accept();
                networks.send_modify(|n| n.scanning = true);
                let networks = networks.clone();
                tokio::spawn(async move {
                    sleep(Duration::from_secs(3)).await;
                    networks.send_modify(|n| n.scanning = false);
                });
            }
            UplinkCommand::Forget(forget) => {
                if set_saved(networks, &forget.ssid, false) {
                    request.accept();
                } else {
                    request.reject("network is not stored");
                }
            }
        }
    }
}

/// Made-up networks, one of every kind.
fn simulated_networks() -> UplinkNetworks {
    let network = |ssid: &str, signal, security, saved| UplinkNetwork {
        ssid: ssid.into(),
        signal,
        security,
        saved,
    };
    UplinkNetworks {
        scanning: false,
        networks: vec![
            network("Hotel-Guest", Some(70), Security::Password, true),
            network("Cafe", Some(52), Security::Password, false),
            network("Airport-Free", Some(38), Security::Open, false),
            network("University", Some(21), Security::Unsupported, false),
            network("Phone-Hotspot", None, Security::Password, true),
        ],
    }
}

/// Changes `saved` of one network. Returns whether there was something to change.
fn set_saved(networks: &watch::Sender<UplinkNetworks>, ssid: &str, saved: bool) -> bool {
    networks.send_if_modified(|list| {
        let entry = list.networks.iter_mut().find(|n| n.ssid == ssid);
        match entry {
            Some(network) if network.saved != saved => {
                network.saved = saved;
                true
            }
            _ => false,
        }
    })
}

fn accept(request: Request<UplinkCommand>) -> UplinkCommand {
    let command = request.command.clone();
    request.accept();
    command
}

/// Carries out one command. The result is visible in the section only.
async fn follow(
    reporter: &Reporter<UplinkStatus>,
    networks: &watch::Sender<UplinkNetworks>,
    command: UplinkCommand,
) {
    let ConnectRequest { ssid, password } = match command {
        UplinkCommand::Connect(request) => request,
        UplinkCommand::Disconnect => return reporter.set(uplink_base()),
        // Answered in `connection_command`.
        UplinkCommand::Scan | UplinkCommand::Forget(_) => return,
    };
    let connecting = UplinkStatus {
        state: UplinkState::Connecting,
        ssid: Some(ssid),
        signal: Some(70),
        ..uplink_base()
    };
    reporter.set(connecting.clone());
    sleep(Duration::from_secs(3)).await;

    if password.is_some_and(|p| p.expose() == WRONG_PASSWORD) {
        reporter.set(UplinkStatus {
            state: UplinkState::Failed,
            error: Some("wrong password".into()),
            ..uplink_base()
        });
        return;
    }
    let connected = UplinkStatus {
        state: UplinkState::Connected,
        ipv4: Some(ADDRESS),
        ..connecting
    };
    if let Some(ssid) = &connected.ssid {
        set_saved(networks, ssid, true);
    }
    reporter.set(connected.clone());
    sleep(Duration::from_secs(1)).await;
    reporter.set(UplinkStatus {
        internet: Some(true),
        ..connected
    });
}

/// Address from the range reserved for documentation (RFC 5737).
const ADDRESS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 15);

/// The adapter is ready and not connected.
fn uplink_base() -> UplinkStatus {
    UplinkStatus {
        interface: Some("wlan1".into()),
        state: UplinkState::Disconnected,
        ..UplinkStatus::initial()
    }
}

/// The adapter becomes ready, it connects, stays connected for a while with a changing
/// signal, loses the network and connects again.
async fn uplink_demo(reporter: &Reporter<UplinkStatus>) {
    let base = uplink_base();
    let ssid = Some("Hotel-Guest".to_string());

    reporter.set(UplinkStatus {
        interface: Some("wlan1".into()),
        ..UplinkStatus::initial()
    });
    sleep(Duration::from_secs(2)).await;

    loop {
        reporter.set(base.clone());
        sleep(Duration::from_secs(2)).await;

        reporter.set(UplinkStatus {
            state: UplinkState::Connecting,
            ssid: ssid.clone(),
            signal: Some(70),
            ..base.clone()
        });
        sleep(Duration::from_secs(3)).await;

        let connected = UplinkStatus {
            state: UplinkState::Connected,
            ssid: ssid.clone(),
            signal: Some(70),
            ipv4: Some(ADDRESS),
            ..base.clone()
        };
        reporter.set(connected.clone());
        sleep(Duration::from_secs(1)).await;

        // Signal changes are reported at most every 5 s, as agreed for `uplink`.
        for signal in [72, 74, 71, 68, 66, 69, 73, 75, 72, 70, 67, 71] {
            reporter.set(UplinkStatus {
                signal: Some(signal),
                internet: Some(true),
                ..connected.clone()
            });
            sleep(Duration::from_secs(5)).await;
        }

        reporter.set(UplinkStatus {
            state: UplinkState::Failed,
            error: Some("network not found".into()),
            internet: Some(false),
            ..base.clone()
        });
        sleep(Duration::from_secs(5)).await;
    }
}

/// Name of the simulated profile whose server never answers.
const SILENT_PROFILE: &str = "Broken";

/// Simulated tunnel: connects with the profile used last, then does what it is told.
pub async fn tunnel(
    reporter: Reporter<TunnelStatus>,
    commands: CommandReceiver<TunnelCommand>,
    profiles: watch::Sender<TunnelProfiles>,
) {
    let entry = |name: &str| TunnelProfile {
        name: name.into(),
        server: Some("vpn.example.org:51820".into()),
    };
    profiles.send_replace(TunnelProfiles {
        profiles: vec![entry(SILENT_PROFILE), entry("Home")],
    });
    let known = |name: &str| profiles.borrow().profiles.iter().any(|p| p.name == name);
    let mut profile = Some("Home".to_string());
    let mut last_used = "Home".to_string();
    loop {
        let request = tokio::select! {
            request = commands.recv() => request,
            () = tunnel_state(&reporter, profile.clone()) => commands.recv().await,
        };
        match request.command.clone() {
            TunnelCommand::Connect(connect) => {
                let name = connect.profile.unwrap_or(last_used.clone());
                if !known(&name) {
                    request.reject("no such profile");
                    continue;
                }
                last_used = name;
                profile = Some(last_used.clone());
            }
            TunnelCommand::Disconnect => profile = None,
            TunnelCommand::AddProfile(add) => {
                if known(&add.name) {
                    request.reject("there is already a profile with this name");
                    continue;
                }
                profiles.send_modify(|list| list.profiles.push(entry(&add.name)));
            }
            TunnelCommand::RemoveProfile(remove) => {
                if profile.as_ref() == Some(&remove.name) {
                    request.reject("the profile is in use");
                    continue;
                }
                profiles.send_modify(|list| list.profiles.retain(|p| p.name != remove.name));
            }
        }
        request.accept();
    }
}

async fn tunnel_state(reporter: &Reporter<TunnelStatus>, profile: Option<String>) {
    let status = |state, error: Option<&str>| TunnelStatus {
        state,
        profile: profile.clone(),
        error: error.map(String::from),
    };
    if profile.is_none() {
        return reporter.set(status(TunnelState::Stopped, None));
    }
    reporter.set(status(TunnelState::Connecting, None));
    sleep(Duration::from_secs(2)).await;
    if profile.as_deref() == Some(SILENT_PROFILE) {
        let error = Some("no answer from the VPN server");
        return reporter.set(status(TunnelState::Failed, error));
    }
    reporter.set(status(TunnelState::Connected, None));
}

/// Simulated firewall: the kill switch is on until it is switched off.
pub async fn firewall(
    reporter: Reporter<FirewallStatus>,
    commands: CommandReceiver<FirewallCommand>,
) {
    let mut kill_switch = true;
    let mut login_mode = false;
    loop {
        reporter.set(FirewallStatus {
            state: FirewallState::Active,
            kill_switch: Some(kill_switch),
            login_mode: Some(login_mode),
            error: None,
        });
        let request = commands.recv().await;
        match &request.command {
            FirewallCommand::KillSwitch(switch) => kill_switch = switch.enabled,
            FirewallCommand::StartLogin(_) => login_mode = true,
            FirewallCommand::EndLogin => login_mode = false,
        }
        request.accept();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::command::{CommandError, ForgetRequest, commands};
    use crate::core::reporter::{channel, spawn_module};
    use serde_json::json;

    fn connect(ssid: &str, password: &str) -> UplinkCommand {
        let body = json!({"ssid": ssid, "password": password});
        UplinkCommand::Connect(serde_json::from_value(body).unwrap())
    }

    #[tokio::test(start_paused = true)]
    async fn uplink_follows_commands() {
        let (reporter, mut status) = channel::<UplinkStatus>();
        let (sender, receiver) = commands();
        let (sender_networks, networks) = watch::channel(UplinkNetworks::default());
        spawn_module(reporter, move |reporter| {
            uplink(reporter, receiver.clone(), sender_networks.clone())
        });
        let saved = |ssid: &str| {
            let list = networks.borrow();
            list.networks.iter().any(|n| n.ssid == ssid && n.saved)
        };

        let too_early = sender.send(UplinkCommand::Disconnect).await;
        let reason = CommandError::Rejected("Wi-Fi adapter is not ready");
        assert_eq!(too_early, Err(reason));
        let ready = status.wait_for(|s| s.state != UplinkState::Unavailable);
        drop(ready.await.unwrap());

        sender
            .send(connect("Cafe", "made-up-password"))
            .await
            .unwrap();
        let connected = status.wait_for(|s| s.internet == Some(true)).await;
        assert_eq!(connected.unwrap().ssid.as_deref(), Some("Cafe"));

        assert!(saved("Cafe"));
        let forget = ForgetRequest {
            ssid: "Cafe".into(),
        };
        sender
            .send(UplinkCommand::Forget(forget.clone()))
            .await
            .unwrap();
        assert!(!saved("Cafe"));
        assert!(sender.send(UplinkCommand::Forget(forget)).await.is_err());

        sender.send(UplinkCommand::Scan).await.unwrap();
        assert!(networks.borrow().scanning);
        sleep(Duration::from_secs(4)).await;
        assert!(!networks.borrow().scanning);

        // It stays that way: the demo has ended.
        sleep(Duration::from_secs(600)).await;
        assert_eq!(status.borrow().state, UplinkState::Connected);

        sender.send(connect("Cafe", WRONG_PASSWORD)).await.unwrap();
        let failed = status.wait_for(|s| s.state == UplinkState::Failed).await;
        assert_eq!(failed.unwrap().error.as_deref(), Some("wrong password"));

        // A command in the middle of connecting replaces the first one.
        sender
            .send(connect("Cafe", "made-up-password"))
            .await
            .unwrap();
        sender.send(UplinkCommand::Disconnect).await.unwrap();
        sleep(Duration::from_secs(60)).await;
        assert_eq!(*status.borrow(), uplink_base());
    }
}
