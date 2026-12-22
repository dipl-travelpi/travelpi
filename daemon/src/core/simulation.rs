//! Simulation mode (`--simulate`): made-up values for every section, so that the dashboard
//! and the API can be used on a laptop without the real hardware.
//!
//! These two tasks are also the example of how a module looks: an async function that gets
//! a `Reporter` for its section and reports the whole section whenever something changes.
//! `uplink` also shows how a module takes commands.

use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::time::sleep;

use crate::core::command::{CommandReceiver, ConnectRequest, Request, UplinkCommand};
use crate::core::reporter::Reporter;
use crate::core::status::{ApState, ApStatus, Section, UplinkState, UplinkStatus};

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
/// command arrives; from then on it does only what it is told.
pub async fn uplink(reporter: Reporter<UplinkStatus>, commands: CommandReceiver<UplinkCommand>) {
    let mut request = tokio::select! {
        request = first_command(&reporter, &commands) => request,
        () = uplink_demo(&reporter) => return,
    };
    loop {
        // A new command interrupts the one before.
        let command = accept(request);
        request = tokio::select! {
            request = commands.recv() => request,
            () = follow(&reporter, command) => commands.recv().await,
        };
    }
}

/// Waits for the first command the module can carry out. Without an adapter it can do nothing.
async fn first_command(
    reporter: &Reporter<UplinkStatus>,
    commands: &CommandReceiver<UplinkCommand>,
) -> Request<UplinkCommand> {
    loop {
        let request = commands.recv().await;
        if reporter.current().state != UplinkState::Unavailable {
            return request;
        }
        request.reject("Wi-Fi adapter is not ready");
    }
}

fn accept(request: Request<UplinkCommand>) -> UplinkCommand {
    let command = request.command.clone();
    request.accept();
    command
}

/// Carries out one command. The result is visible in the section only.
async fn follow(reporter: &Reporter<UplinkStatus>, command: UplinkCommand) {
    let ConnectRequest { ssid, password } = match command {
        UplinkCommand::Connect(request) => request,
        UplinkCommand::Disconnect => return reporter.set(uplink_base()),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::command::{CommandError, commands};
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
        spawn_module(reporter, move |reporter| uplink(reporter, receiver.clone()));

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
