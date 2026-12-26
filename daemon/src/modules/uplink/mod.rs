//! Module `uplink`: the connection to the internet source (the upstream Wi-Fi on the USB
//! adapter). It reports the section `uplink`, keeps the list of networks and carries out the
//! commands connect, disconnect, scan and forget. NetworkManager does the actual work.
//!
//! The module reads the device right away, again on every state change NetworkManager
//! signals, and at the latest every 2 seconds (signal strength and connectivity check change
//! without a state change). See `README.md` in this folder.

mod networkmanager;
mod networks;
mod state;

use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

use crate::core::command::{CommandReceiver, ConnectRequest, Request, UplinkCommand};
use crate::core::reporter::Reporter;
use crate::core::status::{Section, UplinkNetworks, UplinkState, UplinkStatus};
use networkmanager::{Change, NetworkManager, Source};
use networks::Network;
use state::{DEVICE_FAILED, Device};

/// Interface of the USB Wi-Fi adapter on the development Pi.
pub const INTERFACE: &str = "wlan1";

/// Read the device at least this often, even without a state change.
const REFRESH: Duration = Duration::from_secs(2);
/// Pure changes of the signal strength are reported at most this often (TRA-21, TRA-22).
const SIGNAL_INTERVAL: Duration = Duration::from_secs(5);
/// Pause before trying again when NetworkManager cannot be reached; doubled up to the maximum.
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// A failure is shown at least this long. NetworkManager may go on to another stored network
/// at once, and the user would never see why the attempt failed.
const SHOW_FAILURE: Duration = Duration::from_secs(5);
/// A scan counts as finished after this time, even if NetworkManager does not say so.
const SCAN_LIMIT: Duration = Duration::from_secs(15);
/// Looking up the networks for a command must stay below the 5 seconds the core waits.
const LOOKUP_LIMIT: Duration = Duration::from_secs(4);

/// Error shown when NetworkManager does not answer.
const NOT_REACHABLE: &str = "NetworkManager not reachable";

/// Entry point started by the core.
pub async fn run(
    reporter: Reporter<UplinkStatus>,
    commands: CommandReceiver<UplinkCommand>,
    networks: watch::Sender<UplinkNetworks>,
) {
    let uplink = Uplink::new(reporter, networks, NetworkManager::default(), INTERFACE);
    uplink.run(commands).await;
}

struct Uplink<S> {
    source: S,
    interface: &'static str,
    reporter: Reporter<UplinkStatus>,
    throttle: Throttle,
    /// The device as it was read last.
    device: Option<Device>,
    /// Reason of the last failed attempt, kept until a new attempt starts.
    failure: Option<u32>,
    /// Until when the failure stays visible whatever the device does.
    show_failure_until: Option<Instant>,
    networks: watch::Sender<UplinkNetworks>,
    /// `last_scan` of the device when the list was read; `None` if it must be read again.
    listed_scan: Option<i64>,
    /// Start of the scan the user asked for, and `last_scan` at that time.
    scan: Option<(Instant, i64)>,
}

impl<S: Source> Uplink<S> {
    fn new(
        reporter: Reporter<UplinkStatus>,
        networks: watch::Sender<UplinkNetworks>,
        source: S,
        interface: &'static str,
    ) -> Self {
        Uplink {
            source,
            interface,
            reporter,
            throttle: Throttle::default(),
            device: None,
            failure: None,
            show_failure_until: None,
            networks,
            listed_scan: None,
            scan: None,
        }
    }

    async fn run(mut self, commands: CommandReceiver<UplinkCommand>) {
        let mut retry = RETRY_FIRST;
        loop {
            if let Err(error) = self.refresh().await {
                tracing::warn!(%error, "cannot read the uplink from NetworkManager");
                self.not_reachable();
                tokio::select! {
                    () = sleep(retry) => {}
                    () = reject_all(&commands) => {}
                }
                retry = (retry * 2).min(RETRY_MAX);
                continue;
            }
            retry = RETRY_FIRST;

            tokio::select! {
                change = self.source.wait_for_change(REFRESH) => {
                    if let Some(change) = change {
                        self.changed(change);
                    }
                }
                request = commands.recv() => self.carry_out(request).await,
            }
        }
    }

    /// Reads the device and brings the section and the list of networks up to date.
    async fn refresh(&mut self) -> Result<(), String> {
        self.device = self.source.read(self.interface).await?;

        let showing_failure = self
            .show_failure_until
            .is_some_and(|until| Instant::now() < until);
        if !showing_failure || self.device.is_none() {
            self.show_failure_until = None;
            if !still_failed(self.device.as_ref()) {
                self.failure = None;
            }
            self.report();
        }

        if let Some(device) = &self.device
            && state::map_state(device.state) == UplinkState::Connected
        {
            match self.source.keep_new_profile(self.interface).await {
                Ok(true) => self.listed_scan = None,
                Ok(false) => {}
                Err(error) => tracing::warn!(%error, "cannot store the network, trying again"),
            }
        }
        self.refresh_networks().await;
        Ok(())
    }

    fn report(&mut self) {
        let status = state::status(self.interface, self.device.as_ref(), self.failure);
        self.throttle.report(&self.reporter, status);
    }

    /// Reads the list again after a scan and after a change of the stored networks.
    async fn refresh_networks(&mut self) {
        let Some(last_scan) = self.device.as_ref().map(|d| d.last_scan) else {
            self.clear_networks();
            return;
        };
        self.scan = self
            .scan
            .filter(|(start, before)| last_scan == *before && start.elapsed() < SCAN_LIMIT);

        let mut next = self.networks.borrow().clone();
        next.scanning = self.scan.is_some();
        if self.listed_scan != Some(last_scan) {
            match self.source.networks(self.interface).await {
                Ok(networks) => {
                    next.networks = networks.iter().map(networks::to_api).collect();
                    self.listed_scan = Some(last_scan);
                }
                Err(error) => tracing::warn!(%error, "cannot list the networks, trying again"),
            }
        }
        self.networks.send_replace(next);
    }

    fn clear_networks(&mut self) {
        self.networks.send_replace(UplinkNetworks::default());
        self.listed_scan = None;
        self.scan = None;
    }

    fn not_reachable(&mut self) {
        self.device = None;
        self.clear_networks();
        self.reporter.set(UplinkStatus {
            state: UplinkState::Failed,
            error: Some(NOT_REACHABLE.into()),
            ..UplinkStatus::initial()
        });
    }

    /// Handles a state change signalled by NetworkManager. It is "failed" only for a moment,
    /// so that is reported right away with the reason from the signal, before the next read
    /// shows "disconnected" or a new attempt.
    fn changed(&mut self, change: Change) {
        if change.state == DEVICE_FAILED {
            self.failed(change.reason);
        }
    }

    fn failed(&mut self, reason: u32) {
        let Some(device) = &mut self.device else {
            return;
        };
        device.state = DEVICE_FAILED;
        self.failure = Some(reason);
        self.show_failure_until = Some(Instant::now() + SHOW_FAILURE);
        self.report();
    }

    fn clear_failure(&mut self) {
        self.failure = None;
        self.show_failure_until = None;
    }

    /// Carries out one command. It answers as soon as it is clear that the command is possible;
    /// the result shows up in the section or in the list of networks.
    async fn carry_out(&mut self, request: Request<UplinkCommand>) {
        match self.device.as_ref().map(|d| state::map_state(d.state)) {
            None => return request.reject("no Wi-Fi adapter"),
            Some(UplinkState::Unavailable) => return request.reject("Wi-Fi adapter is not ready"),
            Some(_) => {}
        }
        match request.command.clone() {
            UplinkCommand::Connect(connect) => self.connect(request, connect).await,
            UplinkCommand::Disconnect => {
                request.accept();
                self.clear_failure();
                if let Err(error) = self.source.disconnect(self.interface).await {
                    tracing::warn!(%error, "cannot disconnect");
                }
            }
            UplinkCommand::Scan => {
                request.accept();
                match self.source.scan(self.interface).await {
                    Ok(()) => {
                        let before = self.device.as_ref().map_or(-1, |d| d.last_scan);
                        self.scan = Some((Instant::now(), before));
                    }
                    Err(error) => tracing::warn!(%error, "cannot start a scan"),
                }
            }
            UplinkCommand::Forget(forget) => {
                let ssid = forget.ssid;
                match self.look_up().await {
                    Err(reason) => return request.reject(reason),
                    Ok(list) if !list.iter().any(|n| n.ssid == ssid && n.saved) => {
                        return request.reject("network is not stored");
                    }
                    Ok(_) => request.accept(),
                }
                if let Err(error) = self.source.forget(self.interface, &ssid).await {
                    tracing::warn!(%error, "cannot forget the network");
                }
                self.listed_scan = None;
            }
        }
    }

    async fn connect(&mut self, request: Request<UplinkCommand>, connect: ConnectRequest) {
        let plan = match self.look_up().await {
            Ok(list) => networks::plan(connect, &list),
            Err(reason) => Err(reason),
        };
        let plan = match plan {
            Ok(plan) => plan,
            Err(reason) => return request.reject(reason),
        };
        request.accept();
        self.clear_failure();
        if let Err(error) = self.source.connect(self.interface, &plan).await {
            tracing::warn!(%error, "cannot start connecting");
            // 0: no reason known, shown as "connection failed".
            self.failed(0);
        }
    }

    /// The networks as they are now, not as they were listed after the last scan.
    async fn look_up(&mut self) -> Result<Vec<Network>, &'static str> {
        match timeout(LOOKUP_LIMIT, self.source.networks(self.interface)).await {
            Ok(Ok(list)) => Ok(list),
            Ok(Err(error)) => {
                tracing::warn!(%error, "cannot look up the networks");
                Err(NOT_REACHABLE)
            }
            Err(_elapsed) => Err(NOT_REACHABLE),
        }
    }
}

/// Answers commands while NetworkManager cannot be reached. Never ends.
async fn reject_all(commands: &CommandReceiver<UplinkCommand>) {
    loop {
        commands.recv().await.reject(NOT_REACHABLE);
    }
}

/// A failure stays visible while the device is failed or disconnected, and ends as soon as
/// NetworkManager tries again, connects, or the adapter disappears.
fn still_failed(device: Option<&Device>) -> bool {
    device.is_some_and(|d| {
        matches!(
            state::map_state(d.state),
            UplinkState::Failed | UplinkState::Disconnected
        )
    })
}

/// Limits pure signal changes to one report every [`SIGNAL_INTERVAL`]. Every other change is
/// reported at once, with the current signal.
#[derive(Default)]
struct Throttle {
    last_report: Option<Instant>,
}

impl Throttle {
    fn report(&mut self, reporter: &Reporter<UplinkStatus>, next: UplinkStatus) {
        let current = reporter.current();
        if next == current {
            return;
        }
        let only_signal = UplinkStatus {
            signal: current.signal,
            ..next.clone()
        } == current;
        let too_soon = self
            .last_report
            .is_some_and(|at| at.elapsed() < SIGNAL_INTERVAL);
        if only_signal && too_soon {
            return;
        }
        reporter.set(next);
        self.last_report = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::networks::{Plan, Protection};
    use super::*;
    use crate::core::command::{CommandError, CommandSender, commands};
    use crate::core::reporter::channel;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::net::Ipv4Addr;
    use std::sync::{Arc, Mutex};
    use tokio::sync::watch;

    /// Stand-in for NetworkManager: answers from a script.
    struct Script {
        reads: VecDeque<Result<Option<Device>, String>>,
        changes: VecDeque<Option<Change>>,
        read_at: Arc<Mutex<Vec<Instant>>>,
        /// Answer to `networks`.
        list: Vec<Network>,
        /// What the module has asked for, in order.
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl Script {
        fn call(&self, text: String) -> Result<(), String> {
            self.calls.lock().unwrap().push(text);
            Ok(())
        }
    }

    impl Source for Script {
        async fn read(&mut self, _interface: &str) -> Result<Option<Device>, String> {
            self.read_at.lock().unwrap().push(Instant::now());
            // Give the test a chance to see each report.
            tokio::task::yield_now().await;
            match self.reads.pop_front() {
                Some(read) => read,
                None => std::future::pending().await,
            }
        }

        async fn wait_for_change(&mut self, limit: Duration) -> Option<Change> {
            tokio::task::yield_now().await;
            match self.changes.pop_front().flatten() {
                Some(change) => Some(change),
                None => {
                    sleep(limit).await;
                    None
                }
            }
        }

        async fn networks(&mut self, _interface: &str) -> Result<Vec<Network>, String> {
            Ok(self.list.clone())
        }

        async fn scan(&mut self, _interface: &str) -> Result<(), String> {
            self.call("scan".into())
        }

        async fn connect(&mut self, _interface: &str, plan: &Plan) -> Result<(), String> {
            match plan {
                Plan::Stored { ssid } => self.call(format!("connect stored {ssid}")),
                Plan::New(new) if new.ssid == "Broken" => Err("refused".into()),
                Plan::New(new) => self.call(format!("connect new {}", new.ssid)),
            }
        }

        async fn keep_new_profile(&mut self, _interface: &str) -> Result<bool, String> {
            Ok(false)
        }

        async fn disconnect(&mut self, _interface: &str) -> Result<(), String> {
            self.call("disconnect".into())
        }

        async fn forget(&mut self, _interface: &str, ssid: &str) -> Result<(), String> {
            self.list.retain(|n| n.ssid != ssid);
            self.call(format!("forget {ssid}"))
        }
    }

    fn device(state: u32, strength: u8) -> Device {
        Device {
            state,
            ssid: Some("Hotel-Guest".into()),
            strength: Some(strength),
            ipv4: Some(Ipv4Addr::new(192, 0, 2, 15)),
            connectivity: 4,
            last_scan: 1000,
        }
    }

    /// Starts the module with a script and returns everything it reports, in order.
    async fn reports(
        reads: Vec<Result<Option<Device>, String>>,
        changes: Vec<Option<Change>>,
        duration: Duration,
    ) -> (Vec<UplinkStatus>, Vec<Instant>) {
        let (reporter, mut receiver) = channel::<UplinkStatus>();
        let read_at = Arc::new(Mutex::new(Vec::new()));
        let script = Script {
            reads: reads.into(),
            changes: changes.into(),
            read_at: read_at.clone(),
            list: Vec::new(),
            calls: Arc::default(),
        };
        let (networks, _) = watch::channel(UplinkNetworks::default());
        let (_sender, receiver_commands) = commands();
        let uplink = Uplink::new(reporter, networks, script, "wlan1");
        let task = tokio::spawn(uplink.run(receiver_commands));
        let seen = collect(&mut receiver, duration).await;
        task.abort();
        let read_at = read_at.lock().unwrap().clone();
        (seen, read_at)
    }

    async fn collect(
        receiver: &mut watch::Receiver<UplinkStatus>,
        duration: Duration,
    ) -> Vec<UplinkStatus> {
        let mut seen = Vec::new();
        let end = sleep(duration);
        tokio::pin!(end);
        loop {
            tokio::select! {
                changed = receiver.changed() => {
                    if changed.is_err() { break; }
                    seen.push(receiver.borrow_and_update().clone());
                }
                () = &mut end => break,
            }
        }
        seen
    }

    #[tokio::test(start_paused = true)]
    async fn signal_alone_is_reported_at_most_every_5_seconds() {
        // Connected, then a new signal every 2 s: 70, 71, 72, 73, 74.
        let reads = (70..75).map(|s| Ok(Some(device(100, s)))).collect();
        let (seen, _) = reports(reads, vec![], Duration::from_secs(9)).await;
        let signals: Vec<_> = seen.iter().map(|s| s.signal).collect();
        // 70 at 0 s, 71 (2 s) and 72 (4 s) are too soon, 73 at 6 s is reported.
        assert_eq!(signals, [Some(70), Some(73)]);
    }

    #[tokio::test(start_paused = true)]
    async fn other_changes_are_reported_at_once() {
        let reads = vec![Ok(Some(device(100, 70))), Ok(Some(device(30, 71)))];
        let (seen, _) = reports(reads, vec![], Duration::from_secs(3)).await;
        let states: Vec<_> = seen.iter().map(|s| s.state).collect();
        assert_eq!(states, [UplinkState::Connected, UplinkState::Disconnected]);
    }

    #[tokio::test(start_paused = true)]
    async fn failure_from_the_signal_is_shown_for_5_seconds() {
        let reads = vec![
            Ok(Some(device(60, 70))), // need-auth: connecting
            Ok(Some(device(30, 70))), // disconnected after the failure
            Ok(Some(device(40, 70))), // 2 s: prepare, NetworkManager tries again
            Ok(Some(device(40, 70))), // 4 s
            Ok(Some(device(40, 70))), // 6 s: now it is shown
        ];
        let failed = Some(Change {
            state: DEVICE_FAILED,
            reason: 7,
        });
        let (early, _) = reports(reads.clone(), vec![failed], Duration::from_secs(5)).await;
        assert_eq!(early.last().unwrap().state, UplinkState::Failed);
        let (seen, _) = reports(reads, vec![failed], Duration::from_secs(7)).await;
        let states: Vec<_> = seen.iter().map(|s| (s.state, s.error.clone())).collect();
        let password = Some("wrong or missing password".to_string());
        assert_eq!(
            states,
            [
                (UplinkState::Connecting, None),
                (UplinkState::Failed, password),
                (UplinkState::Connecting, None),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn missing_networkmanager_is_retried_with_a_growing_pause() {
        let down = || Err("no bus".to_string());
        let reads = vec![down(), down(), down(), Ok(Some(device(30, 0)))];
        let (seen, read_at) = reports(reads, vec![], Duration::from_secs(40)).await;

        assert_eq!(seen[0].state, UplinkState::Failed);
        assert_eq!(seen[0].error.as_deref(), Some(NOT_REACHABLE));
        assert_eq!(seen.last().unwrap().state, UplinkState::Disconnected);

        let pauses: Vec<_> = read_at.windows(2).map(|w| w[1] - w[0]).collect();
        let secs = |s| Duration::from_secs(s);
        assert_eq!(pauses[..3], [secs(5), secs(10), secs(20)]);
    }

    struct Running {
        sender: CommandSender<UplinkCommand>,
        status: watch::Receiver<UplinkStatus>,
        networks: watch::Receiver<UplinkNetworks>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    /// Starts the module with a device that is read as given, the last value forever.
    fn start(reads: Vec<Option<Device>>) -> Running {
        let network = |ssid: &str, protection, saved| Network {
            ssid: ssid.into(),
            signal: Some(70),
            protection,
            saved,
        };
        let last = reads.last().unwrap().clone();
        let reads = reads.into_iter().chain(std::iter::repeat_n(last, 100));
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let script = Script {
            reads: reads.map(Ok).collect(),
            changes: VecDeque::new(),
            read_at: Arc::default(),
            list: vec![
                network("Home", Protection::Psk, true),
                network("Hotel-Guest", Protection::Psk, false),
            ],
            calls: calls.clone(),
        };
        let (reporter, status) = channel::<UplinkStatus>();
        let (networks_sender, networks) = watch::channel(UplinkNetworks::default());
        let (sender, receiver) = commands();
        let uplink = Uplink::new(reporter, networks_sender, script, "wlan1");
        tokio::spawn(uplink.run(receiver));
        Running {
            sender,
            status,
            networks,
            calls,
        }
    }

    fn connect(ssid: &str, password: Option<&str>) -> UplinkCommand {
        let body = json!({"ssid": ssid, "password": password});
        UplinkCommand::Connect(serde_json::from_value(body).unwrap())
    }

    fn forget(ssid: &str) -> UplinkCommand {
        UplinkCommand::Forget(serde_json::from_value(json!({"ssid": ssid})).unwrap())
    }

    #[tokio::test(start_paused = true)]
    async fn commands_reach_networkmanager() {
        let running = start(vec![Some(device(30, 0))]);
        sleep(Duration::from_secs(1)).await;
        for command in [
            connect("Home", None),
            connect("Hotel-Guest", Some("made-up-password")),
            UplinkCommand::Disconnect,
            forget("Home"),
        ] {
            assert_eq!(running.sender.send(command).await, Ok(()));
        }
        sleep(Duration::from_secs(1)).await;
        assert_eq!(
            *running.calls.lock().unwrap(),
            [
                "connect stored Home",
                "connect new Hotel-Guest",
                "disconnect",
                "forget Home"
            ]
        );
        // The list is read again after a network has been forgotten.
        let list = running.networks.borrow().networks.clone();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].ssid, "Hotel-Guest");
    }

    #[tokio::test(start_paused = true)]
    async fn impossible_commands_are_rejected() {
        let rejected = |reason| Err(CommandError::Rejected(reason));

        let running = start(vec![Some(device(30, 0))]);
        sleep(Duration::from_secs(1)).await;
        let answer = running.sender.send(connect("Hotel-Guest", None)).await;
        assert_eq!(answer, rejected("password needed"));
        let answer = running.sender.send(forget("Hotel-Guest")).await;
        assert_eq!(answer, rejected("network is not stored"));

        let unplugged = start(vec![None]);
        sleep(Duration::from_secs(1)).await;
        let answer = unplugged.sender.send(UplinkCommand::Scan).await;
        assert_eq!(answer, rejected("no Wi-Fi adapter"));
        assert!(unplugged.networks.borrow().networks.is_empty());

        for calls in [running.calls, unplugged.calls] {
            assert!(calls.lock().unwrap().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn refused_connection_is_shown_as_failed() {
        let running = start(vec![Some(device(30, 0))]);
        sleep(Duration::from_secs(1)).await;
        let command = connect("Broken", Some("made-up-password"));
        assert_eq!(running.sender.send(command).await, Ok(()));
        sleep(Duration::from_secs(1)).await;
        let status = running.status.borrow().clone();
        assert_eq!(status.state, UplinkState::Failed);
        assert_eq!(status.error.as_deref(), Some("connection failed"));
    }

    #[tokio::test(start_paused = true)]
    async fn scan_runs_until_networkmanager_has_finished_it() {
        let before = Some(device(100, 70));
        let after = Some(Device {
            last_scan: 2000,
            ..device(100, 70)
        });
        // Read at 0 s, right after the command, 2 s and 4 s later.
        let mut running = start(vec![before.clone(), before.clone(), before, after]);
        sleep(Duration::from_secs(1)).await;
        running.sender.send(UplinkCommand::Scan).await.unwrap();
        let started = Instant::now();
        running.networks.wait_for(|n| n.scanning).await.unwrap();
        running.networks.wait_for(|n| !n.scanning).await.unwrap();
        assert_eq!(started.elapsed(), Duration::from_secs(4));

        // NetworkManager never says that it has finished: give up after the limit.
        let mut silent = start(vec![Some(device(100, 70))]);
        sleep(Duration::from_secs(1)).await;
        silent.sender.send(UplinkCommand::Scan).await.unwrap();
        let started = Instant::now();
        silent.networks.wait_for(|n| n.scanning).await.unwrap();
        silent.networks.wait_for(|n| !n.scanning).await.unwrap();
        assert!(started.elapsed() >= SCAN_LIMIT);
        assert!(started.elapsed() <= SCAN_LIMIT + REFRESH);
    }
}
