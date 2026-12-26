//! Module `firewall`: shows whether the ruleset is active, switches the kill switch and lets one
//! device log in at the hotel.
//!
//! The protection does not depend on this module. The ruleset `travelpi.nft` is loaded at boot
//! and works without `travelpid`; the module only fills sets in it. What it reports is read
//! from the kernel every time, never assumed. See `README.md` in this folder.

mod nft;

use std::time::Duration;

use tokio::time::sleep;

use crate::core::command::{CommandReceiver, FirewallCommand, Request};
use crate::core::reporter::Reporter;
use crate::core::status::{FirewallState, FirewallStatus};
use crate::modules::{tunnel, uplink};
use nft::{Kernel, Nft};

/// How often the rules in the kernel are looked at.
const REFRESH: Duration = Duration::from_secs(10);
/// The same during the login mode, whose end is decided by the kernel.
const REFRESH_LOGIN: Duration = Duration::from_secs(2);
/// Longest time for the login mode, whatever the portal module asks for.
const LOGIN_LIMIT: Duration = Duration::from_secs(600);
/// Interfaces towards the internet: the Wi-Fi adapter, a cable, a phone over USB.
const EXITS: [&str; 3] = [uplink::INTERFACE, "eth0", "usb0"];

const NOT_LOADED: &str = "ruleset is not loaded";
const NOT_CHANGED: &str = "ruleset could not be changed";

/// Entry point started by the core.
pub async fn run(reporter: Reporter<FirewallStatus>, commands: CommandReceiver<FirewallCommand>) {
    let firewall = Firewall {
        nft: Kernel,
        reporter,
    };
    firewall.run(commands).await;
}

struct Firewall<N> {
    nft: N,
    reporter: Reporter<FirewallStatus>,
}

impl<N: Nft> Firewall<N> {
    async fn run(mut self, commands: CommandReceiver<FirewallCommand>) {
        // An exception never survives a restart of the daemon.
        let script = nft::kill_switch(true, &EXITS) + &nft::end_login();
        if let Err(error) = self.nft.apply(script).await {
            tracing::warn!(%error, "cannot remove the exceptions");
        }
        loop {
            self.refresh().await;
            let login = self.reporter.current().login_mode == Some(true);
            tokio::select! {
                () = sleep(if login { REFRESH_LOGIN } else { REFRESH }) => {}
                request = commands.recv() => self.carry_out(request).await,
            }
        }
    }

    /// Reports what the kernel says. A missing ruleset is loaded again.
    async fn refresh(&mut self) {
        let mut loaded = self.nft.read().await;
        if let Err(error) = &loaded {
            tracing::error!(%error, "the ruleset is not loaded, loading it again");
            loaded = match self.nft.reload().await {
                Ok(()) => self.nft.read().await,
                Err(error) => Err(error),
            };
        }
        let status = match loaded {
            Ok(loaded) => FirewallStatus {
                state: FirewallState::Active,
                kill_switch: Some(!loaded.open_exit),
                login_mode: Some(loaded.login),
                error: None,
            },
            Err(error) => {
                tracing::error!(%error, "cannot load the ruleset");
                FirewallStatus {
                    state: FirewallState::Failed,
                    kill_switch: None,
                    login_mode: None,
                    error: Some(NOT_LOADED.into()),
                }
            }
        };
        self.reporter.set(status);
    }

    /// The change is done before the answer, so the answer is the result.
    async fn carry_out(&mut self, request: Request<FirewallCommand>) {
        let script = match &request.command {
            FirewallCommand::KillSwitch(switch) => nft::kill_switch(switch.enabled, &EXITS),
            FirewallCommand::StartLogin(login) => {
                let duration = login.duration.clamp(Duration::from_secs(1), LOGIN_LIMIT);
                let dns = tunnel::network_dns_server();
                match nft::start_login(&login.device, dns, duration) {
                    Some(script) => script,
                    None => return request.reject("not a hardware address"),
                }
            }
            FirewallCommand::EndLogin => nft::end_login(),
        };
        match self.nft.apply(script).await {
            Ok(()) => request.accept(),
            Err(error) => {
                tracing::error!(%error, "cannot change the ruleset");
                request.reject(NOT_CHANGED);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::nft::Loaded;
    use super::*;
    use crate::core::command::{CommandError, KillSwitch, Login, commands};
    use crate::core::reporter::channel;
    use std::sync::{Arc, Mutex};

    /// Stand-in for the kernel. `None`: the ruleset is not loaded.
    #[derive(Default)]
    struct Fake {
        loaded: Option<Loaded>,
        on_disk: bool,
    }

    impl Nft for Arc<Mutex<Fake>> {
        async fn read(&mut self) -> Result<Loaded, String> {
            self.lock().unwrap().loaded.ok_or("not loaded".into())
        }

        async fn apply(&mut self, script: String) -> Result<(), String> {
            let mut fake = self.lock().unwrap();
            let loaded = fake.loaded.as_mut().ok_or("not loaded")?;
            if script.contains("flush set inet travelpi open_exit") {
                loaded.open_exit = script.contains("add element inet travelpi open_exit");
            }
            if script.contains("flush set inet travelpi login_device") {
                loaded.login = script.contains("add element inet travelpi login_device");
            }
            Ok(())
        }

        async fn reload(&mut self) -> Result<(), String> {
            let mut fake = self.lock().unwrap();
            if !fake.on_disk {
                return Err("no file".into());
            }
            fake.loaded = Some(Loaded::default());
            Ok(())
        }
    }

    fn switch(enabled: bool) -> FirewallCommand {
        FirewallCommand::KillSwitch(KillSwitch { enabled })
    }

    #[tokio::test(start_paused = true)]
    async fn kill_switch_is_on_after_a_start_and_follows_commands() {
        let fake = Arc::new(Mutex::new(Fake {
            loaded: Some(Loaded {
                open_exit: true,
                login: true,
            }),
            on_disk: true,
        }));
        let (reporter, status) = channel::<FirewallStatus>();
        let (sender, receiver) = commands();
        // Nothing is claimed before the kernel has been asked.
        assert_eq!(status.borrow().kill_switch, None);
        let nft = fake.clone();
        tokio::spawn(Firewall { nft, reporter }.run(receiver));

        for (command, expected) in [(None, true), (Some(false), false), (Some(true), true)] {
            if let Some(enabled) = command {
                sender.send(switch(enabled)).await.unwrap();
            }
            sleep(Duration::from_secs(1)).await;
            assert_eq!(status.borrow().kill_switch, Some(expected));
        }

        // The login mode does not touch the kill switch.
        assert_eq!(status.borrow().login_mode, Some(false));
        let login = |device: &str| {
            FirewallCommand::StartLogin(Login {
                device: device.into(),
                duration: Duration::from_secs(300),
            })
        };
        sender.send(login("02:00:00:00:00:01")).await.unwrap();
        sleep(Duration::from_secs(1)).await;
        assert_eq!(status.borrow().login_mode, Some(true));
        assert_eq!(status.borrow().kill_switch, Some(true));
        assert!(sender.send(login("nonsense")).await.is_err());
        // The kernel ends it by itself; that is noticed.
        fake.lock().unwrap().loaded = Some(Loaded::default());
        sleep(REFRESH_LOGIN + Duration::from_secs(1)).await;
        assert_eq!(status.borrow().login_mode, Some(false));
        sender.send(login("02:00:00:00:00:01")).await.unwrap();
        sender.send(FirewallCommand::EndLogin).await.unwrap();
        sleep(Duration::from_secs(1)).await;
        assert_eq!(status.borrow().login_mode, Some(false));

        // Somebody removes the rules: they are loaded again.
        fake.lock().unwrap().loaded = None;
        sleep(REFRESH + Duration::from_secs(1)).await;
        assert_eq!(status.borrow().state, FirewallState::Active);
    }

    #[tokio::test(start_paused = true)]
    async fn missing_ruleset_is_never_shown_as_protected() {
        let (reporter, status) = channel::<FirewallStatus>();
        let (sender, receiver) = commands();
        let nft = Arc::new(Mutex::new(Fake::default()));
        tokio::spawn(Firewall { nft, reporter }.run(receiver));
        sleep(Duration::from_secs(1)).await;
        assert_eq!(status.borrow().state, FirewallState::Failed);
        assert_eq!(status.borrow().kill_switch, None);
        assert_eq!(
            sender.send(switch(true)).await,
            Err(CommandError::Rejected(NOT_CHANGED))
        );
    }
}
