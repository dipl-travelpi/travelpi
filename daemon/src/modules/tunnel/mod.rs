//! Module `tunnel`: the encrypted WireGuard tunnel all traffic of the devices goes through.
//!
//! It connects with the profile that was used last as soon as the daemon starts, and keeps
//! trying until the server answers. WireGuard itself knows no "disconnected"; the time of the
//! last handshake shows whether the server is still there. See `README.md` in this folder.
//!
//! The module protects nothing: that no packet leaves without the tunnel is the job of the
//! firewall, which does not depend on this module.

mod dns;
mod profile;
mod store;
mod wireguard;

pub use dns::network_server as network_dns_server;

use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use crate::core::command::{CommandReceiver, Request, TunnelCommand};
use crate::core::reporter::Reporter;
use crate::core::status::{
    FirewallStatus, TunnelProfile, TunnelProfiles, TunnelState, TunnelStatus, UplinkStatus,
};
use profile::Profile;
use store::Store;
use wireguard::{System, WireGuard};

/// How often the handshake is read while waiting for the server, and once it has answered.
const WATCH_CONNECTING: Duration = Duration::from_secs(1);
const WATCH_CONNECTED: Duration = Duration::from_secs(5);
/// If the server has not answered after this time, that is shown (/LL020/). WireGuard goes on
/// trying.
const ANSWER_LIMIT: Duration = Duration::from_secs(15);
/// After this time without a new handshake, WireGuard itself accepts no more packets
/// (Reject-After-Time). With a server that answers, a handshake is at most about 145 s old.
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(180);
/// Set the tunnel up again if the server does not answer for this long: its name may have a
/// new address.
const REBUILD_AFTER: Duration = Duration::from_secs(60);
/// Pause before trying again when the tunnel cannot be set up; doubled up to the maximum.
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(60);

const NO_ANSWER: &str = "no answer from the VPN server";
const SERVER_NOT_FOUND: &str = "VPN server not found";
const NOT_SET_UP: &str = "tunnel could not be set up";
const NOT_READABLE: &str = "profile cannot be read";

/// Entry point started by the core.
pub async fn run(
    reporter: Reporter<TunnelStatus>,
    commands: CommandReceiver<TunnelCommand>,
    uplink: watch::Receiver<UplinkStatus>,
    firewall: watch::Receiver<FirewallStatus>,
    profiles: watch::Sender<TunnelProfiles>,
) {
    let sections = Sections { uplink, firewall };
    let tunnel = Tunnel::new(reporter, sections, profiles, Store::default(), WireGuard);
    tunnel.run(commands).await;
}

/// The sections of other modules this one looks at.
struct Sections {
    uplink: watch::Receiver<UplinkStatus>,
    firewall: watch::Receiver<FirewallStatus>,
}

struct Tunnel<S> {
    system: S,
    store: Store,
    reporter: Reporter<TunnelStatus>,
    sections: Sections,
    profiles: watch::Sender<TunnelProfiles>,
    /// The profile the tunnel is to be connected with; `None` if it is switched off.
    wanted: Option<(String, Profile)>,
    phase: Phase,
    retry: Duration,
    /// What dnsmasq has been told; `None` if it must be told again.
    dns: Option<String>,
}

enum Phase {
    /// There is no tunnel interface. It is set up at this time.
    Down { next_try: Instant },
    /// The tunnel interface exists since `since`.
    Up {
        since: Instant,
        /// The handshake seen last and when it was seen. The time of day is not used to find
        /// out its age: the Pi has no clock of its own, the time jumps after a start.
        handshake: Option<(u64, Instant)>,
    },
}

impl<S: System> Tunnel<S> {
    fn new(
        reporter: Reporter<TunnelStatus>,
        sections: Sections,
        profiles: watch::Sender<TunnelProfiles>,
        store: Store,
        system: S,
    ) -> Self {
        Tunnel {
            system,
            store,
            reporter,
            sections,
            profiles,
            wanted: None,
            phase: Phase::Down {
                next_try: Instant::now(),
            },
            retry: RETRY_FIRST,
            dns: None,
        }
    }

    async fn run(mut self, commands: CommandReceiver<TunnelCommand>) {
        // A tunnel of an earlier run of the daemon is not taken over.
        self.take_down().await;
        self.list_profiles();
        self.start_last_used();
        let mut address = self.sections.uplink.borrow_and_update().ipv4;
        loop {
            // Finding the server can take longer than a command may wait, so a command
            // interrupts the step. The next round starts it again from the beginning.
            let next = tokio::select! {
                next = self.step() => next,
                request = commands.recv() => {
                    self.carry_out(request).await;
                    continue;
                }
            };
            self.update_dns().await;
            tokio::select! {
                () = sleep_until(next) => {}
                Ok(()) = self.sections.uplink.changed() => {
                    let now = self.sections.uplink.borrow_and_update().ipv4;
                    if now.is_some() && now != address {
                        // A new internet connection: do not wait for the next attempt.
                        self.start_over();
                    }
                    address = now;
                }
                // The kill switch decides about DNS without a tunnel.
                Ok(()) = self.sections.firewall.changed() => {}
                request = commands.recv() => self.carry_out(request).await,
            }
        }
    }

    async fn update_dns(&mut self) {
        let kill_switch = self.sections.firewall.borrow_and_update().kill_switch;
        let profile = self.wanted.as_ref().map(|(_, profile)| profile);
        let servers = dns::servers(profile, kill_switch == Some(false));
        if self.dns.as_ref() == Some(&servers) {
            return;
        }
        match self.system.set_dns(&servers).await {
            Ok(()) => self.dns = Some(servers),
            Err(error) => tracing::warn!(%error, "cannot tell dnsmasq the DNS servers"),
        }
    }

    /// The tunnel starts by itself with the profile that was used last (/LF160/).
    fn start_last_used(&mut self) {
        match self.store.last_used() {
            Ok(None) => self.report(TunnelState::Stopped, None),
            Ok(Some(name)) => match self.load(&name) {
                Ok(profile) => self.wanted = Some((name, profile)),
                Err(reason) => {
                    tracing::warn!(reason, "cannot use the last profile");
                    self.report(TunnelState::Failed, Some(reason));
                }
            },
            Err(error) => {
                tracing::warn!(%error, "cannot read the last profile");
                self.report(TunnelState::Failed, Some(NOT_READABLE));
            }
        }
    }

    fn list_profiles(&self) {
        let names = self.store.names().unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot list the profiles");
            Vec::new()
        });
        let entry = |name: String| {
            let endpoint = self.load(&name).ok().map(|profile| profile.endpoint);
            TunnelProfile {
                name,
                server: endpoint.map(|e| format!("{}:{}", e.host, e.port)),
            }
        };
        self.profiles.send_replace(TunnelProfiles {
            profiles: names.into_iter().map(entry).collect(),
        });
    }

    /// Checks and stores a new profile.
    fn add_profile(&self, name: &str, text: &str) -> Result<(), &'static str> {
        if !store::valid_name(name) {
            return Err(
                "the name may have up to 32 letters, digits, spaces and the characters - _ .",
            );
        }
        profile::parse(text)?;
        if !matches!(self.store.read(name), Ok(None)) {
            return Err("there is already a profile with this name");
        }
        self.store.write_profile(name, text).map_err(|error| {
            tracing::warn!(%error, "cannot store a profile");
            "the profile could not be stored"
        })
    }

    fn remove_profile(&self, name: &str) -> Result<(), &'static str> {
        if self.wanted.as_ref().is_some_and(|(used, _)| used == name) {
            return Err("the profile is in use");
        }
        if !matches!(self.store.read(name), Ok(Some(_))) {
            return Err("no such profile");
        }
        self.store.remove(name).map_err(|error| {
            tracing::warn!(%error, "cannot delete a profile");
            "the profile could not be deleted"
        })
    }

    fn load(&self, name: &str) -> Result<Profile, &'static str> {
        match self.store.read(name) {
            Ok(Some(text)) => profile::parse(&text),
            Ok(None) => Err("no such profile"),
            Err(error) => {
                tracing::warn!(%error, "cannot read a profile");
                Err(NOT_READABLE)
            }
        }
    }

    fn report(&self, state: TunnelState, error: Option<&str>) {
        self.reporter.set(TunnelStatus {
            state,
            profile: self.wanted.as_ref().map(|(name, _)| name.clone()),
            error: error.map(String::from),
        });
    }

    fn start_over(&mut self) {
        self.retry = RETRY_FIRST;
        self.phase = Phase::Down {
            next_try: Instant::now(),
        };
    }

    async fn take_down(&mut self) {
        if let Err(error) = self.system.down().await {
            tracing::warn!(%error, "cannot remove the tunnel");
        }
    }

    /// Does what is due now and returns when there is something to do again.
    async fn step(&mut self) -> Instant {
        let now = Instant::now();
        let Some((_, profile)) = self.wanted.clone() else {
            return now + RETRY_MAX;
        };
        match self.phase {
            Phase::Down { next_try } if now < next_try => next_try,
            Phase::Down { .. } => {
                // After a failure the error stays visible until the server answers.
                if self.reporter.current().state != TunnelState::Failed {
                    self.report(TunnelState::Connecting, None);
                }
                if let Err(reason) = self.set_up(&profile).await {
                    self.report(TunnelState::Failed, Some(reason));
                    let next_try = Instant::now() + self.retry;
                    self.phase = Phase::Down { next_try };
                    self.retry = (self.retry * 2).min(RETRY_MAX);
                    return next_try;
                }
                // dnsmasq still holds on to the interface from before.
                self.dns = None;
                self.phase = Phase::Up {
                    since: Instant::now(),
                    handshake: None,
                };
                Instant::now() + WATCH_CONNECTING
            }
            Phase::Up { since, handshake } => self.watch(since, handshake).await,
        }
    }

    async fn set_up(&mut self, profile: &Profile) -> Result<(), &'static str> {
        let server = match self.system.look_up(&profile.endpoint).await {
            Ok(server) => server,
            Err(error) => {
                tracing::warn!(%error, "cannot find the VPN server");
                return Err(SERVER_NOT_FOUND);
            }
        };
        self.system.up(profile, server).await.map_err(|error| {
            tracing::warn!(%error, "cannot set up the tunnel");
            NOT_SET_UP
        })
    }

    /// Looks at the last handshake of the tunnel.
    async fn watch(&mut self, since: Instant, seen: Option<(u64, Instant)>) -> Instant {
        let now = Instant::now();
        let time = match self.system.last_handshake().await {
            Ok(time) => time,
            Err(error) => {
                // Somebody has removed the interface.
                tracing::warn!(%error, "the tunnel is gone, setting it up again");
                self.start_over();
                return now;
            }
        };
        let handshake = match seen {
            Some((last, _)) if last == time => seen,
            _ if time == 0 => None,
            _ => Some((time, now)),
        };
        self.phase = Phase::Up { since, handshake };

        let alive_until = handshake.map(|(_, at)| at + HANDSHAKE_LIMIT);
        if alive_until.is_some_and(|until| now < until) {
            self.retry = RETRY_FIRST;
            self.report(TunnelState::Connected, None);
            return now + WATCH_CONNECTED;
        }
        let silent_since = alive_until.unwrap_or(since);
        if alive_until.is_some() || now >= since + ANSWER_LIMIT {
            self.report(TunnelState::Failed, Some(NO_ANSWER));
        }
        if now >= silent_since + REBUILD_AFTER {
            self.start_over();
            return now;
        }
        now + WATCH_CONNECTING
    }

    async fn carry_out(&mut self, request: Request<TunnelCommand>) {
        match request.command.clone() {
            TunnelCommand::Connect(connect) => {
                let name = match connect.profile {
                    Some(name) => name,
                    None => match self.store.last_used() {
                        Ok(Some(name)) => name,
                        _ => return request.reject("no profile has been used yet"),
                    },
                };
                let profile = match self.load(&name) {
                    Ok(profile) => profile,
                    Err(reason) => return request.reject(reason),
                };
                request.accept();
                if let Err(error) = self.store.set_last_used(&name) {
                    tracing::warn!(%error, "cannot remember the profile");
                }
                self.take_down().await;
                self.wanted = Some((name, profile));
                self.start_over();
                self.report(TunnelState::Connecting, None);
            }
            TunnelCommand::Disconnect => {
                request.accept();
                self.take_down().await;
                self.wanted = None;
                self.start_over();
                self.report(TunnelState::Stopped, None);
            }
            // These two are done before the answer, so the answer is the result.
            TunnelCommand::AddProfile(add) => {
                match self.add_profile(&add.name, add.config.expose()) {
                    Ok(()) => request.accept(),
                    Err(reason) => request.reject(reason),
                }
                self.list_profiles();
            }
            TunnelCommand::RemoveProfile(remove) => {
                match self.remove_profile(&remove.name) {
                    Ok(()) => request.accept(),
                    Err(reason) => request.reject(reason),
                }
                self.list_profiles();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::profile::{Endpoint, tests::EXAMPLE};
    use super::store::tests::store_with;
    use super::*;
    use crate::core::command::{
        AddProfile, CommandError, CommandSender, ConnectTunnel, RemoveProfile, Secret, commands,
    };
    use crate::core::reporter::channel;
    use crate::core::status::Section;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::sync::{Arc, Mutex};
    use tokio::time::sleep;

    /// Stand-in for the system. The test changes it while the module runs.
    #[derive(Default)]
    struct Fake {
        name_known: bool,
        /// The server answers this long after the interface has been set up.
        answers_after: Option<Duration>,
        up_since: Option<Instant>,
        ups: usize,
        /// What dnsmasq has been told, in order.
        dns: Vec<String>,
        look_up_takes: Duration,
    }

    impl System for Arc<Mutex<Fake>> {
        async fn look_up(&mut self, endpoint: &Endpoint) -> Result<SocketAddrV4, String> {
            let delay = self.lock().unwrap().look_up_takes;
            sleep(delay).await;
            match self.lock().unwrap().name_known {
                true => Ok(SocketAddrV4::new(
                    Ipv4Addr::new(192, 0, 2, 1),
                    endpoint.port,
                )),
                false => Err("unknown".into()),
            }
        }

        async fn up(&mut self, _: &Profile, _: SocketAddrV4) -> Result<(), String> {
            let mut fake = self.lock().unwrap();
            fake.up_since = Some(Instant::now());
            fake.ups += 1;
            Ok(())
        }

        async fn down(&mut self) -> Result<(), String> {
            self.lock().unwrap().up_since = None;
            Ok(())
        }

        async fn last_handshake(&mut self) -> Result<u64, String> {
            let fake = self.lock().unwrap();
            let age = fake.up_since.ok_or("no interface")?.elapsed();
            Ok(match fake.answers_after {
                // A new handshake every 120 s.
                Some(after) if age >= after => 1 + (age - after).as_secs() / 120,
                _ => 0,
            })
        }

        async fn set_dns(&mut self, servers: &str) -> Result<(), String> {
            self.lock().unwrap().dns.push(servers.to_string());
            Ok(())
        }
    }

    struct Running {
        fake: Arc<Mutex<Fake>>,
        sender: CommandSender<TunnelCommand>,
        status: watch::Receiver<TunnelStatus>,
        uplink: Reporter<UplinkStatus>,
        profiles: watch::Receiver<TunnelProfiles>,
    }

    fn start(fake: Fake, last_used: Option<&str>) -> Running {
        let store = store_with("Home", EXAMPLE);
        if let Some(name) = last_used {
            store.set_last_used(name).unwrap();
        }
        let fake = Arc::new(Mutex::new(fake));
        let (reporter, status) = channel::<TunnelStatus>();
        let (uplink, uplink_section) = channel::<UplinkStatus>();
        let (sender, receiver) = commands();
        let (list, profiles) = watch::channel(TunnelProfiles::default());
        let sections = Sections {
            uplink: uplink_section,
            firewall: channel().1,
        };
        let tunnel = Tunnel::new(reporter, sections, list, store, fake.clone());
        tokio::spawn(tunnel.run(receiver));
        Running {
            fake,
            sender,
            status,
            uplink,
            profiles,
        }
    }

    fn answering(seconds: u64) -> Fake {
        Fake {
            name_known: true,
            answers_after: Some(Duration::from_secs(seconds)),
            ..Fake::default()
        }
    }

    fn connect(profile: Option<&str>) -> TunnelCommand {
        TunnelCommand::Connect(ConnectTunnel {
            profile: profile.map(String::from),
        })
    }

    async fn state_after(running: &Running, seconds: u64) -> (TunnelState, Option<String>) {
        sleep(Duration::from_secs(seconds)).await;
        let status = running.status.borrow();
        (status.state, status.error.clone())
    }

    #[tokio::test(start_paused = true)]
    async fn last_profile_starts_by_itself_and_stays_connected() {
        let running = start(answering(1), Some("Home"));
        assert_eq!(
            state_after(&running, 3).await,
            (TunnelState::Connected, None)
        );
        assert_eq!(running.status.borrow().profile.as_deref(), Some("Home"));
        // Hours later, with regular new handshakes, nothing has been set up again.
        assert_eq!(
            state_after(&running, 7200).await,
            (TunnelState::Connected, None)
        );
        assert_eq!(running.fake.lock().unwrap().ups, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn commands_start_and_stop_the_tunnel() {
        let running = start(answering(1), None);
        assert_eq!(state_after(&running, 3).await, (TunnelState::Stopped, None));
        let rejected = |reason| Err(CommandError::Rejected(reason));
        assert_eq!(
            running.sender.send(connect(None)).await,
            rejected("no profile has been used yet")
        );
        assert_eq!(
            running.sender.send(connect(Some("Other"))).await,
            rejected("no such profile")
        );

        running.sender.send(connect(Some("Home"))).await.unwrap();
        assert_eq!(
            state_after(&running, 3).await,
            (TunnelState::Connected, None)
        );
        running
            .sender
            .send(TunnelCommand::Disconnect)
            .await
            .unwrap();
        assert_eq!(
            state_after(&running, 300).await,
            (TunnelState::Stopped, None)
        );
        assert!(running.fake.lock().unwrap().up_since.is_none());
        assert_eq!(
            running.fake.lock().unwrap().dns,
            ["", "server=10.2.0.1@wg0\n", ""]
        );
        // The profile is remembered.
        running.sender.send(connect(None)).await.unwrap();
        assert_eq!(
            state_after(&running, 3).await,
            (TunnelState::Connected, None)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn profiles_are_added_and_removed() {
        let running = start(answering(1), Some("Home"));
        state_after(&running, 3).await;
        let add = |name: &str, text: &str| {
            running.sender.send(TunnelCommand::AddProfile(AddProfile {
                name: name.into(),
                config: Secret::new(text.into()),
            }))
        };
        let remove = |name: &str| {
            let name = name.to_string();
            running
                .sender
                .send(TunnelCommand::RemoveProfile(RemoveProfile { name }))
        };
        let names = || -> Vec<String> {
            let list = running.profiles.borrow();
            list.profiles.iter().map(|p| p.name.clone()).collect()
        };

        assert_eq!(add("Work", EXAMPLE).await, Ok(()));
        assert_eq!(names(), ["Home", "Work"]);
        let server = running.profiles.borrow().profiles[1].server.clone();
        assert_eq!(server.as_deref(), Some("vpn.example.org:51820"));

        // An existing profile is not replaced by accident, and a wrong one is not stored.
        assert!(add("Home", EXAMPLE).await.is_err());
        assert!(add("Bad", "text").await.is_err());
        assert!(add("../Bad", EXAMPLE).await.is_err());
        let in_use = Err(CommandError::Rejected("the profile is in use"));
        assert_eq!(remove("Home").await, in_use);
        assert_eq!(remove("Work").await, Ok(()));
        assert!(remove("Work").await.is_err());
        assert_eq!(names(), ["Home"]);
    }

    #[tokio::test(start_paused = true)]
    async fn silent_server_is_shown_and_tried_again() {
        let mut fake = answering(0);
        fake.answers_after = None;
        let running = start(fake, Some("Home"));
        assert_eq!(
            state_after(&running, 10).await,
            (TunnelState::Connecting, None)
        );
        let failed = (TunnelState::Failed, Some(NO_ANSWER.to_string()));
        assert_eq!(state_after(&running, 10).await, failed);
        // It is set up again, without flickering between the states.
        let mut seen = running.status.clone();
        seen.mark_unchanged();
        assert_eq!(state_after(&running, 300).await, failed);
        assert!(!seen.has_changed().unwrap());
        assert!(running.fake.lock().unwrap().ups > 3);

        running.fake.lock().unwrap().answers_after = Some(Duration::ZERO);
        assert_eq!(
            state_after(&running, 3).await,
            (TunnelState::Connected, None)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn commands_do_not_wait_for_the_dns_server() {
        let mut fake = answering(0);
        fake.name_known = false;
        fake.look_up_takes = Duration::from_secs(60);
        let running = start(fake, Some("Home"));
        sleep(Duration::from_secs(1)).await;
        let asked = Instant::now();
        let answer = running.sender.send(TunnelCommand::Disconnect).await;
        assert_eq!(answer, Ok(()));
        assert!(asked.elapsed() < Duration::from_secs(1));
        assert_eq!(
            state_after(&running, 120).await,
            (TunnelState::Stopped, None)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn server_that_disappears_is_noticed() {
        let running = start(answering(0), Some("Home"));
        state_after(&running, 3).await;
        running.fake.lock().unwrap().answers_after = None;
        let (state, error) = state_after(&running, 200).await;
        assert_eq!(state, TunnelState::Failed);
        assert_eq!(error.as_deref(), Some(NO_ANSWER));
    }

    #[tokio::test(start_paused = true)]
    async fn new_internet_connection_starts_the_tunnel_at_once() {
        let mut fake = answering(0);
        fake.name_known = false;
        let running = start(fake, Some("Home"));
        // Without internet the name of the server is unknown.
        let (state, error) = state_after(&running, 600).await;
        assert_eq!(state, TunnelState::Failed);
        assert_eq!(error.as_deref(), Some(SERVER_NOT_FOUND));

        running.fake.lock().unwrap().name_known = true;
        running.uplink.set(UplinkStatus {
            ipv4: Some(Ipv4Addr::new(192, 0, 2, 15)),
            ..UplinkStatus::initial()
        });
        assert_eq!(
            state_after(&running, 2).await,
            (TunnelState::Connected, None)
        );
    }
}
