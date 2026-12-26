//! How a command reaches a module.
//!
//! A module that can be told to do something has one command type (an enum). Everybody who
//! may give it commands, the API or another module, holds a [`CommandSender`]; the module
//! gets the [`CommandReceiver`] and answers every [`Request`] with `accept` or `reject`.
//!
//! Accepting means "I have started", not "it worked": the result shows up in the section of
//! the module, like every other change. A module therefore answers right away and never
//! waits for the outcome.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::time::timeout;

/// How long the sender waits until the module has accepted or rejected a command.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// Commands that may wait in line for one module.
const QUEUE: usize = 8;

/// Why a command was not carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    /// The module cannot do this in its current state. The text is the module's own, in
    /// English, without secrets and without raw output of tools.
    Rejected(&'static str),
    /// The module did not answer, for example because it is being restarted.
    Unavailable,
}

/// One command on its way to a module.
pub struct Request<C> {
    pub command: C,
    answer: oneshot::Sender<Result<(), CommandError>>,
}

impl<C> Request<C> {
    /// The module carries out the command.
    pub fn accept(self) {
        let _ = self.answer.send(Ok(()));
    }

    /// The module does not carry out the command, for the given reason.
    pub fn reject(self, reason: &'static str) {
        let _ = self.answer.send(Err(CommandError::Rejected(reason)));
    }
}

/// Gives commands to one module. Cloning is cheap.
pub struct CommandSender<C> {
    queue: mpsc::Sender<Request<C>>,
}

// Written by hand: the derived version would ask for `C: Clone`.
impl<C> Clone for CommandSender<C> {
    fn clone(&self) -> Self {
        CommandSender {
            queue: self.queue.clone(),
        }
    }
}

impl<C> CommandSender<C> {
    /// Hands the command to the module and waits until it accepts or rejects it.
    pub async fn send(&self, command: C) -> Result<(), CommandError> {
        let (answer, answered) = oneshot::channel();
        let exchange = async {
            self.queue
                .send(Request { command, answer })
                .await
                .map_err(|_| CommandError::Unavailable)?;
            // An error here means that the module dropped the request, for example in a panic.
            answered.await.unwrap_or(Err(CommandError::Unavailable))
        };
        timeout(ANSWER_TIMEOUT, exchange)
            .await
            .unwrap_or(Err(CommandError::Unavailable))
    }
}

/// Receives the commands for one module. It can be cloned so that a module gets it again
/// after a restart; only one task may receive at a time.
pub struct CommandReceiver<C> {
    queue: Arc<Mutex<mpsc::Receiver<Request<C>>>>,
}

impl<C> Clone for CommandReceiver<C> {
    fn clone(&self) -> Self {
        CommandReceiver {
            queue: self.queue.clone(),
        }
    }
}

impl<C> CommandReceiver<C> {
    /// Waits for the next command. Can be used in `tokio::select!` without losing commands.
    ///
    /// Commands whose sender has given up in the meantime are skipped: whoever was told
    /// "unavailable" must not see the command happen later.
    pub async fn recv(&self) -> Request<C> {
        let mut queue = self.queue.lock().await;
        loop {
            match queue.recv().await {
                Some(request) if request.answer.is_closed() => continue,
                Some(request) => return request,
                // Nobody can give commands any more; the module goes on without them.
                None => std::future::pending().await,
            }
        }
    }
}

/// Creates the command channel of one module.
pub fn commands<C>() -> (CommandSender<C>, CommandReceiver<C>) {
    let (sender, receiver) = mpsc::channel(QUEUE);
    (
        CommandSender { queue: sender },
        CommandReceiver {
            queue: Arc::new(Mutex::new(receiver)),
        },
    )
}

/// Commands for the module `uplink`.
#[derive(Debug, Clone, PartialEq)]
pub enum UplinkCommand {
    Connect(ConnectRequest),
    Disconnect,
    Scan,
    Forget(ForgetRequest),
}

/// Commands for the module `firewall`.
#[derive(Debug, Clone, PartialEq)]
pub enum FirewallCommand {
    KillSwitch(KillSwitch),
    /// From the module `portal`: one device may log in at the hotel without the tunnel.
    #[allow(dead_code, reason = "the portal module does not exist yet")]
    StartLogin(Login),
    /// From the module `portal`: the login is done, or the user has given up.
    #[allow(dead_code, reason = "the portal module does not exist yet")]
    EndLogin,
}

/// The device for the login mode.
#[derive(Debug, Clone, PartialEq)]
pub struct Login {
    /// Hardware address, such as `02:00:00:00:00:01`.
    pub device: String,
    /// The kernel ends the login mode after this time, whatever else happens. At most 10
    /// minutes.
    pub duration: Duration,
}

/// Body of `POST /v0/firewall/kill_switch`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KillSwitch {
    pub enabled: bool,
}

/// Commands for the module `tunnel`.
#[derive(Debug, Clone, PartialEq)]
pub enum TunnelCommand {
    Connect(ConnectTunnel),
    Disconnect,
    AddProfile(AddProfile),
    RemoveProfile(RemoveProfile),
}

/// Body of `POST /v0/tunnel/add_profile`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddProfile {
    pub name: String,
    /// The WireGuard configuration file. It contains the private key.
    pub config: Secret,
}

/// Body of `POST /v0/tunnel/remove_profile`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveProfile {
    pub name: String,
}

/// Body of `POST /v0/tunnel/connect`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectTunnel {
    /// `None` for the profile that was used last.
    pub profile: Option<String>,
}

/// Body of `POST /v0/uplink/forget`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgetRequest {
    pub ssid: String,
}

impl ForgetRequest {
    pub fn check(&self) -> Result<(), &'static str> {
        check_ssid(&self.ssid)
    }
}

fn check_ssid(ssid: &str) -> Result<(), &'static str> {
    if ssid.is_empty() || ssid.len() > 32 {
        return Err("ssid must be 1 to 32 bytes long");
    }
    Ok(())
}

/// Body of `POST /v0/uplink/connect`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectRequest {
    pub ssid: String,
    /// `None` for an open network and for a stored one.
    pub password: Option<Secret>,
}

impl ConnectRequest {
    /// Checks the limits of the Wi-Fi standard: a name of 1 to 32 bytes, a password of 8 to
    /// 63 printable ASCII characters.
    pub fn check(&self) -> Result<(), &'static str> {
        check_ssid(&self.ssid)?;
        if let Some(password) = &self.password {
            let password = password.expose();
            let printable = password.bytes().all(|b| (b' '..=b'~').contains(&b));
            if !(8..=63).contains(&password.len()) || !printable {
                return Err("password must be 8 to 63 printable ASCII characters");
            }
        }
        Ok(())
    }
}

/// A secret value. It cannot be printed by accident: `Debug` hides it, and it does not
/// implement `Serialize`.
#[derive(Clone, PartialEq, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Self {
        Secret(value)
    }

    /// The value itself. Never log it and never put it into a section.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(hidden)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn connect(value: serde_json::Value) -> ConnectRequest {
        serde_json::from_value(value).unwrap()
    }

    #[tokio::test]
    async fn answer_of_the_module_reaches_the_sender() {
        let (sender, receiver) = commands::<u8>();
        tokio::spawn(async move {
            loop {
                let request = receiver.recv().await;
                match request.command {
                    1 => request.accept(),
                    _ => request.reject("not now"),
                }
            }
        });
        assert_eq!(sender.send(1).await, Ok(()));
        assert_eq!(sender.send(2).await, Err(CommandError::Rejected("not now")));
    }

    #[tokio::test]
    async fn dropped_request_is_unavailable() {
        let (sender, receiver) = commands::<u8>();
        tokio::spawn(async move { drop(receiver.recv().await) });
        assert_eq!(sender.send(1).await, Err(CommandError::Unavailable));
    }

    #[tokio::test(start_paused = true)]
    async fn expired_command_is_not_carried_out_later() {
        let (sender, receiver) = commands::<u8>();
        // Nobody receives, as while a module is restarted.
        assert_eq!(sender.send(1).await, Err(CommandError::Unavailable));

        let second = tokio::spawn(async move { sender.send(2).await });
        let request = receiver.recv().await;
        assert_eq!(request.command, 2);
        request.accept();
        assert_eq!(second.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn receiver_works_again_after_a_restart() {
        let (sender, receiver) = commands::<u8>();
        let first = receiver.clone();
        let task = tokio::spawn(async move {
            first.recv().await;
            panic!("test panic");
        });
        assert_eq!(sender.send(1).await, Err(CommandError::Unavailable));
        assert!(task.await.is_err());

        tokio::spawn(async move { receiver.recv().await.accept() });
        assert_eq!(sender.send(2).await, Ok(()));
    }

    #[test]
    fn connect_request_is_checked() {
        let ok = [
            json!({"ssid": "Hotel-Guest", "password": "made-up-password"}),
            json!({"ssid": "Open", "password": null}),
            json!({"ssid": "x".repeat(32), "password": "x".repeat(63)}),
        ];
        for value in ok {
            assert_eq!(connect(value).check(), Ok(()));
        }
        let bad = [
            json!({"ssid": "", "password": null}),
            json!({"ssid": "ü".repeat(17), "password": null}),
            json!({"ssid": "a", "password": "short"}),
            json!({"ssid": "a", "password": "x".repeat(64)}),
            json!({"ssid": "a", "password": "line\nbreak"}),
        ];
        for value in bad {
            assert!(connect(value.clone()).check().is_err(), "{value}");
        }
    }

    #[test]
    fn debug_output_hides_the_password() {
        let request = connect(json!({"ssid": "a", "password": "made-up-password"}));
        let text = format!("{:?}", UplinkCommand::Connect(request));
        assert!(!text.contains("made-up-password"), "{text}");
    }
}
