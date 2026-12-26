//! HTTP routes of `api/openapi.yaml`, version 0.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use tokio::sync::watch;
use tokio_stream::wrappers::WatchStream;
use tokio_stream::{Stream, StreamExt};

use crate::core::command::{
    AddProfile, CommandError, CommandSender, ConnectRequest, ConnectTunnel, FirewallCommand,
    ForgetRequest, KillSwitch, RemoveProfile, TunnelCommand, UplinkCommand,
};
use crate::core::status::{
    ApStatus, ErrorBody, FirewallStatus, Section, Status, TunnelProfiles, TunnelStatus,
    UplinkNetworks, UplinkStatus,
};

/// Interval of the `: keep-alive` comment in the event stream.
const KEEP_ALIVE: Duration = Duration::from_secs(30);

/// Everything the routes need. Cloning is cheap; every request gets its own copy.
#[derive(Clone)]
pub struct Api {
    pub sections: Sections,
    pub commands: Commands,
    /// Networks the uplink can connect to. Read on request only, not part of the status.
    pub networks: watch::Receiver<UplinkNetworks>,
    /// Stored VPN profiles, without their keys.
    pub profiles: watch::Receiver<TunnelProfiles>,
}

/// Latest value of every section.
#[derive(Clone)]
pub struct Sections {
    pub ap: watch::Receiver<ApStatus>,
    pub uplink: watch::Receiver<UplinkStatus>,
    pub tunnel: watch::Receiver<TunnelStatus>,
    pub firewall: watch::Receiver<FirewallStatus>,
}

/// Where the commands of each module go. `None` if the module takes no commands yet.
#[derive(Clone, Default)]
pub struct Commands {
    pub uplink: Option<CommandSender<UplinkCommand>>,
    pub tunnel: Option<CommandSender<TunnelCommand>>,
    pub firewall: Option<CommandSender<FirewallCommand>>,
}

pub fn router(api: Api) -> Router {
    Router::new()
        .route("/v0/status", get(get_status))
        .route("/v0/events", get(get_events))
        .route("/v0/uplink/connect", post(connect_uplink))
        .route("/v0/uplink/disconnect", post(disconnect_uplink))
        .route("/v0/uplink/networks", get(get_networks))
        .route("/v0/uplink/scan", post(scan_uplink))
        .route("/v0/uplink/forget", post(forget_uplink))
        .route("/v0/tunnel/connect", post(connect_tunnel))
        .route("/v0/tunnel/disconnect", post(disconnect_tunnel))
        .route("/v0/tunnel/profiles", get(get_profiles))
        .route("/v0/tunnel/add_profile", post(add_profile))
        .route("/v0/tunnel/remove_profile", post(remove_profile))
        .route("/v0/firewall/kill_switch", post(switch_kill_switch))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .with_state(api)
}

async fn get_status(State(Api { sections, .. }): State<Api>) -> Json<Status> {
    Json(Status {
        ap: sections.ap.borrow().clone(),
        uplink: sections.uplink.borrow().clone(),
        tunnel: sections.tunnel.borrow().clone(),
        firewall: sections.firewall.borrow().clone(),
    })
}

/// Server-Sent Events. `WatchStream::new` yields the current value first and then every
/// change, so a client gets the whole state right after connecting.
async fn get_events(
    State(Api { sections, .. }): State<Api>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let ap = WatchStream::new(sections.ap).map(to_event);
    let uplink = WatchStream::new(sections.uplink).map(to_event);
    let tunnel = WatchStream::new(sections.tunnel).map(to_event);
    let firewall = WatchStream::new(sections.firewall).map(to_event);
    Sse::new(ap.merge(uplink).merge(tunnel).merge(firewall))
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE).text(" keep-alive"))
}

fn to_event<T: Section>(section: T) -> Result<Event, Infallible> {
    let event = Event::default()
        .event(T::NAME)
        .json_data(&section)
        .unwrap_or_else(|error| {
            tracing::error!(section = T::NAME, %error, "could not serialize section");
            Event::default().comment(" serialization failed")
        });
    Ok(event)
}

async fn connect_uplink(
    State(api): State<Api>,
    body: Result<Json<ConnectRequest>, JsonRejection>,
) -> Response {
    // The text of the rejection is not passed on: it could quote parts of the body.
    let Ok(Json(request)) = body else {
        return invalid_request("The body does not fit this endpoint");
    };
    if let Err(reason) = request.check() {
        return invalid_request(reason);
    }
    give(api.commands.uplink, UplinkCommand::Connect(request)).await
}

async fn disconnect_uplink(State(api): State<Api>) -> Response {
    give(api.commands.uplink, UplinkCommand::Disconnect).await
}

async fn get_networks(State(api): State<Api>) -> Json<UplinkNetworks> {
    Json(api.networks.borrow().clone())
}

async fn scan_uplink(State(api): State<Api>) -> Response {
    give(api.commands.uplink, UplinkCommand::Scan).await
}

async fn forget_uplink(
    State(api): State<Api>,
    body: Result<Json<ForgetRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = body else {
        return invalid_request("The body does not fit this endpoint");
    };
    if let Err(reason) = request.check() {
        return invalid_request(reason);
    }
    give(api.commands.uplink, UplinkCommand::Forget(request)).await
}

async fn connect_tunnel(
    State(api): State<Api>,
    body: Result<Json<ConnectTunnel>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = body else {
        return invalid_request("The body does not fit this endpoint");
    };
    give(api.commands.tunnel, TunnelCommand::Connect(request)).await
}

async fn disconnect_tunnel(State(api): State<Api>) -> Response {
    give(api.commands.tunnel, TunnelCommand::Disconnect).await
}

async fn get_profiles(State(api): State<Api>) -> Json<TunnelProfiles> {
    Json(api.profiles.borrow().clone())
}

async fn add_profile(
    State(api): State<Api>,
    body: Result<Json<AddProfile>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = body else {
        return invalid_request("The body does not fit this endpoint");
    };
    give(api.commands.tunnel, TunnelCommand::AddProfile(request)).await
}

async fn remove_profile(
    State(api): State<Api>,
    body: Result<Json<RemoveProfile>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = body else {
        return invalid_request("The body does not fit this endpoint");
    };
    give(api.commands.tunnel, TunnelCommand::RemoveProfile(request)).await
}

async fn switch_kill_switch(
    State(api): State<Api>,
    body: Result<Json<KillSwitch>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = body else {
        return invalid_request("The body does not fit this endpoint");
    };
    give(api.commands.firewall, FirewallCommand::KillSwitch(request)).await
}

/// Hands a command to its module and turns the answer into a response.
async fn give<C>(module: Option<CommandSender<C>>, command: C) -> Response {
    let Some(module) = module else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "not_implemented",
            "This module takes no commands yet",
        );
    };
    match module.send(command).await {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(CommandError::Rejected(reason)) => error(StatusCode::CONFLICT, "not_possible", reason),
        Err(CommandError::Unavailable) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "module_unavailable",
            "The module does not answer, try again in a moment",
        ),
    }
}

fn invalid_request(message: &'static str) -> Response {
    error(StatusCode::BAD_REQUEST, "invalid_request", message)
}

async fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found", "No such endpoint")
}

async fn method_not_allowed() -> Response {
    error(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "Method not allowed for this endpoint",
    )
}

fn error(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    (status, Json(ErrorBody { code, message })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::command::commands;
    use crate::core::reporter::channel;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn test_router() -> (Router, crate::core::reporter::Reporter<ApStatus>) {
        let (ap_reporter, ap) = channel::<ApStatus>();
        let sections = Sections { ap, ..sections() };
        let commands = Commands::default();
        let networks = no_networks();
        let api = Api {
            sections,
            commands,
            networks,
            profiles: watch::channel(TunnelProfiles::default()).1,
        };
        (router(api), ap_reporter)
    }

    /// Every section in its initial state.
    fn sections() -> Sections {
        Sections {
            ap: channel().1,
            uplink: channel().1,
            tunnel: channel().1,
            firewall: channel().1,
        }
    }

    fn no_networks() -> watch::Receiver<UplinkNetworks> {
        watch::channel(UplinkNetworks::default()).1
    }

    /// A router whose uplink module answers every command with `answer`.
    fn command_router(answer: Result<(), &'static str>) -> Router {
        let (sender, receiver) = commands::<UplinkCommand>();
        tokio::spawn(async move {
            loop {
                let request = receiver.recv().await;
                match answer {
                    Ok(()) => request.accept(),
                    Err(reason) => request.reject(reason),
                }
            }
        });
        router(Api {
            sections: sections(),
            commands: Commands {
                uplink: Some(sender),
                ..Commands::default()
            },
            networks: no_networks(),
            profiles: watch::channel(TunnelProfiles::default()).1,
        })
    }

    async fn post_json(app: Router, path: &str, body: &str) -> Response {
        let request = Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        app.oneshot(request).await.unwrap()
    }

    const CONNECT: &str = r#"{"ssid":"Hotel-Guest","password":"made-up-password"}"#;

    #[tokio::test]
    async fn accepted_command_has_no_body() {
        for (path, body) in [
            ("/v0/uplink/connect", CONNECT),
            ("/v0/uplink/disconnect", ""),
            ("/v0/uplink/scan", ""),
            ("/v0/uplink/forget", r#"{"ssid":"Hotel-Guest"}"#),
        ] {
            let response = post_json(command_router(Ok(())), path, body).await;
            assert_eq!(response.status(), StatusCode::ACCEPTED, "{path}");
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert!(bytes.is_empty());
        }
    }

    #[tokio::test]
    async fn rejected_command_says_why() {
        let app = command_router(Err("no adapter"));
        let response = post_json(app, "/v0/uplink/connect", CONNECT).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = body_json(response).await;
        assert_eq!(body["code"], "not_possible");
        assert_eq!(body["message"], "no adapter");
    }

    #[tokio::test]
    async fn module_without_commands_is_not_implemented() {
        let (app, _reporter) = test_router();
        let response = post_json(app, "/v0/uplink/connect", CONNECT).await;
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body_json(response).await["code"], "not_implemented");
    }

    #[tokio::test]
    async fn bad_body_is_an_invalid_request_and_is_not_repeated() {
        for body in [
            "",
            "not json",
            r#"{"ssid":"a","password":12345678}"#,
            r#"{"ssid":"a","password":"secret"}"#,
            r#"{"ssid":"a","password":null,"secret":1}"#,
        ] {
            let app = command_router(Ok(()));
            let response = post_json(app, "/v0/uplink/connect", body).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
            let answer = body_json(response).await;
            assert_eq!(answer["code"], "invalid_request");
            let message = answer["message"].as_str().unwrap();
            assert!(!message.contains("secret") && !message.contains("12345678"));
        }
    }

    #[tokio::test]
    async fn networks_can_be_read() {
        let (app, _) = test_router();
        let request = Request::get("/v0/uplink/networks")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let expected = serde_json::json!({"scanning": false, "networks": []});
        assert_eq!(body_json(response).await, expected);
    }

    async fn body_json(response: Response) -> serde_json::Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn status_shows_reported_values() {
        let (app, ap_reporter) = test_router();
        ap_reporter.set(ApStatus {
            state: crate::core::status::ApState::Running,
            ..ApStatus::initial()
        });

        let request = Request::get("/v0/status").body(Body::empty()).unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = body_json(response).await;
        assert_eq!(body["ap"]["state"], "running");
        assert_eq!(body["uplink"]["state"], "unavailable");
    }

    #[tokio::test]
    async fn unknown_path_gives_error_body() {
        let (app, _) = test_router();
        let request = Request::get("/v0/nothing").body(Body::empty()).unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(body_json(response).await["code"], "not_found");
    }

    #[tokio::test]
    async fn wrong_method_gives_error_body() {
        let (app, _) = test_router();
        let request = Request::post("/v0/status").body(Body::empty()).unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(body_json(response).await["code"], "method_not_allowed");
    }

    #[tokio::test]
    async fn events_start_with_every_section() {
        let (app, _) = test_router();
        let request = Request::get("/v0/events").body(Body::empty()).unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.headers()["content-type"], "text/event-stream");

        let mut body = response.into_body();
        let mut text = String::new();
        while !(text.contains("event: ap") && text.contains("event: uplink")) {
            let frame = body.frame().await.unwrap().unwrap();
            text.push_str(std::str::from_utf8(frame.data_ref().unwrap()).unwrap());
        }
        assert!(text.contains(r#""state":"unavailable""#));
    }
}
