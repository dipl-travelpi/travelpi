//! `travelpi`, the command-line client of `travelpid`.
//!
//! It uses the same API as the dashboard and knows no section by name, so a new section or
//! field shows up here without a change.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::UnixStream;

/// Socket path on the device, the same default as in `travelpid`.
const DEFAULT_SOCKET: &str = "/run/travelpid/api.sock";
/// Environment variable with another socket path, the same as for the dashboard.
const SOCKET_VARIABLE: &str = "TRAVELPID_SOCKET";

const USAGE: &str = "\
Usage: travelpi [--socket <path>] <command>

  status                 show the current state
  status --json          the same as JSON, for scripts
  watch                  show every change until Ctrl+C
  uplink connect <ssid>  connect to a Wi-Fi network; asks for the password,
                         or reads it from standard input (empty: open network)
  uplink disconnect      disconnect from the internet source

  --socket <path>        socket of travelpid
                         (default: $TRAVELPID_SOCKET or /run/travelpid/api.sock)
  --help                 show this text";

#[derive(Debug, PartialEq)]
enum Command {
    Help,
    Status { json: bool },
    Watch,
    UplinkConnect { ssid: String },
    UplinkDisconnect,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<(Option<PathBuf>, Command), String> {
    let mut socket = None;
    let mut words = Vec::new();
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => {
                let path = args.next().ok_or("--socket needs a path")?;
                socket = Some(PathBuf::from(path));
            }
            "--help" | "-h" => return Ok((None, Command::Help)),
            _ => words.push(arg),
        }
    }
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let command = match words.as_slice() {
        ["status"] => Command::Status { json: false },
        ["status", "--json"] => Command::Status { json: true },
        ["watch"] => Command::Watch,
        ["uplink", "connect", ssid] => Command::UplinkConnect {
            ssid: ssid.to_string(),
        },
        ["uplink", "disconnect"] => Command::UplinkDisconnect,
        [] => return Err(USAGE.to_string()),
        other => return Err(format!("unknown command: {}\n\n{USAGE}", other.join(" "))),
    };
    Ok((socket, command))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let result = match parse_args(std::env::args().skip(1)) {
        Ok((socket, command)) => {
            let socket = socket
                .or_else(|| std::env::var_os(SOCKET_VARIABLE).map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET));
            run(Client { socket }, command).await
        }
        Err(message) => Err(message),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

async fn run(client: Client, command: Command) -> Result<(), String> {
    match command {
        Command::Help => print(USAGE),
        Command::Status { json } => {
            let status = client.status().await?;
            if json {
                print(&format!("{status:#}"))
            } else {
                print(status_text(&status).trim_end())
            }
        }
        Command::Watch => client.watch().await,
        Command::UplinkConnect { ssid } => {
            let password = read_password()?;
            let body = json!({ "ssid": ssid, "password": password });
            client.command("/v0/uplink/connect", Some(body)).await
        }
        Command::UplinkDisconnect => client.command("/v0/uplink/disconnect", None).await,
    }
}

/// Prints a line. Unlike `println!` it does not panic when the reader is gone (`| head`).
fn print(text: &str) -> Result<(), String> {
    writeln!(std::io::stdout(), "{text}").map_err(|e| format!("cannot write: {e}"))
}

/// Never an argument: other users could see it in the list of processes, and it would stay
/// in the history of the shell.
fn read_password() -> Result<Option<String>, String> {
    let password = if std::io::stdin().is_terminal() {
        rpassword::prompt_password("Password (empty for an open network): ")
    } else {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map(|_| line)
    }
    .map_err(|e| format!("cannot read the password: {e}"))?;
    let password = password.trim_end_matches(['\r', '\n']);
    Ok((!password.is_empty()).then(|| password.to_string()))
}

struct Client {
    socket: PathBuf,
}

impl Client {
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Response<Incoming>, String> {
        let socket = self.socket.display();
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|e| format!("cannot reach travelpid at {socket}: {e}"))?;
        let failed = |e| format!("no valid answer from travelpid: {e}");
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(failed)?;
        tokio::spawn(connection);

        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost");
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let request = request
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| e.to_string())?;
        let response = sender.send_request(request).await.map_err(failed)?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        let error = read_json(response).await.unwrap_or_default();
        Err(error_text(status, &error))
    }

    async fn status(&self) -> Result<Value, String> {
        read_json(self.request(Method::GET, "/v0/status", None).await?).await
    }

    async fn command(&self, path: &str, body: Option<Value>) -> Result<(), String> {
        self.request(Method::POST, path, body).await?;
        print("Accepted. See the result with: travelpi watch")
    }

    async fn watch(&self) -> Result<(), String> {
        let response = self.request(Method::GET, "/v0/events", None).await?;
        let mut body = response.into_body();
        let mut buffer = Vec::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|e| format!("connection to travelpid lost: {e}"))?;
            if let Some(data) = frame.data_ref() {
                buffer.extend_from_slice(data);
            }
            for event in take_events(&mut buffer) {
                if let Some(line) = event_text(&event) {
                    print(&line)?;
                }
            }
        }
        Err("travelpid ended the connection".to_string())
    }
}

async fn read_json(response: Response<Incoming>) -> Result<Value, String> {
    let body = response
        .into_body()
        .collect()
        .await
        .map_err(|e| format!("connection to travelpid lost: {e}"))?;
    serde_json::from_slice(&body.to_bytes()).map_err(|_| "travelpid sent invalid JSON".to_string())
}

fn error_text(status: StatusCode, error: &Value) -> String {
    match (error["message"].as_str(), error["code"].as_str()) {
        (Some(message), Some(code)) => format!("{} ({})", printable(message), printable(code)),
        _ => format!("travelpid answered {status}"),
    }
}

/// Removes all complete events from the buffer. Events end with an empty line.
fn take_events(buffer: &mut Vec<u8>) -> Vec<String> {
    let mut events = Vec::new();
    while let Some(end) = buffer.windows(2).position(|w| w == b"\n\n") {
        let event: Vec<u8> = buffer.drain(..end + 2).collect();
        events.push(String::from_utf8_lossy(&event).into_owned());
    }
    events
}

/// One line for one event; `None` for comments such as keep-alive.
fn event_text(event: &str) -> Option<String> {
    let field = |name: &str| {
        event
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .map(str::trim_start)
    };
    let section: Value = serde_json::from_str(field("data")?).ok()?;
    let values: Vec<String> = section
        .as_object()?
        .iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(name, value)| format!("{name}={}", value_text(value)))
        .collect();
    Some(format!(
        "{}: {}",
        printable(field("event")?),
        values.join(" ")
    ))
}

/// The whole state, one block per section.
fn status_text(status: &Value) -> String {
    let mut text = String::new();
    for (name, section) in status.as_object().into_iter().flatten() {
        text.push_str(&format!("{}\n", printable(name)));
        for (field, value) in section.as_object().into_iter().flatten() {
            text.push_str(&format!("  {field:<12} {}\n", value_text(value)));
        }
    }
    text
}

fn value_text(value: &Value) -> String {
    match value {
        Value::Null => "-".to_string(),
        Value::String(text) => printable(text),
        other => other.to_string(),
    }
}

/// Network names come from strangers. Control characters in them could change what the
/// terminal shows, so they are written as escapes.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<(Option<PathBuf>, Command), String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn commands_are_recognized() {
        let command = |args: &[&str]| parse(args).unwrap().1;
        assert_eq!(command(&["status"]), Command::Status { json: false });
        assert_eq!(
            command(&["status", "--json"]),
            Command::Status { json: true }
        );
        assert_eq!(
            command(&["uplink", "connect", "Hotel Guest"]),
            Command::UplinkConnect {
                ssid: "Hotel Guest".into()
            }
        );
        let (socket, command) = parse(&["--socket", "/tmp/x.sock", "watch"]).unwrap();
        assert_eq!(socket, Some(PathBuf::from("/tmp/x.sock")));
        assert_eq!(command, Command::Watch);
    }

    #[test]
    fn wrong_arguments_are_rejected() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["fly"]).is_err());
        assert!(parse(&["uplink", "connect"]).is_err());
        assert!(parse(&["status", "--socket"]).is_err());
    }

    #[test]
    fn events_are_read_across_chunks() {
        let mut buffer = b": keep-alive\n\nevent: uplink\ndata: {\"state\":\"conn".to_vec();
        let events = take_events(&mut buffer);
        assert_eq!(events.len(), 1);
        assert_eq!(event_text(&events[0]), None);

        buffer.extend_from_slice(b"ected\",\"ssid\":\"Cafe\",\"error\":null}\n\n");
        let events = take_events(&mut buffer);
        assert!(buffer.is_empty());
        assert_eq!(
            event_text(&events[0]).as_deref(),
            Some("uplink: state=connected ssid=Cafe")
        );
    }

    #[test]
    fn control_characters_do_not_reach_the_terminal() {
        let status = json!({"uplink": {"ssid": "evil\u{1b}[2J", "signal": 70, "ipv4": null}});
        let text = status_text(&status);
        assert!(!text.contains('\u{1b}'));
        assert!(text.contains("signal       70"));
        assert!(text.contains("ipv4         -"));
    }
}
