//! `travelpid`, the system daemon of TravelPi.

mod core;
mod modules;

use std::path::PathBuf;
use std::process::ExitCode;

use tokio::sync::watch;

use crate::core::api::{Api, Commands, Sections, router};
use crate::core::command::commands;
use crate::core::reporter::{channel, spawn_module};
use crate::core::status::{
    ApStatus, FirewallStatus, TunnelProfiles, TunnelStatus, UplinkNetworks, UplinkStatus,
};
use crate::core::{server, simulation};

/// Socket path on the device. The folder is created by systemd.
const DEFAULT_SOCKET: &str = "/run/travelpid/api.sock";
/// Socket path in simulation mode, in the current folder.
const SIMULATION_SOCKET: &str = "travelpid.sock";

const USAGE: &str = "\
Usage: travelpid [--simulate] [--socket <path>]

  --simulate       report made-up values instead of using the hardware
  --socket <path>  Unix socket to listen on
                   (default: /run/travelpid/api.sock, with --simulate: ./travelpid.sock)
  --help           show this text";

struct Options {
    simulate: bool,
    socket: PathBuf,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut simulate = false;
    let mut socket = None;
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--simulate" => simulate = true,
            "--socket" => {
                let path = args.next().ok_or("--socket needs a path")?;
                socket = Some(PathBuf::from(path));
            }
            "--help" | "-h" => return Err(USAGE.to_string()),
            other => return Err(format!("unknown argument: {other}\n\n{USAGE}")),
        }
    }
    let default = if simulate {
        SIMULATION_SOCKET
    } else {
        DEFAULT_SOCKET
    };
    Ok(Options {
        simulate,
        socket: socket.unwrap_or_else(|| PathBuf::from(default)),
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt().with_target(false).init();

    let options = match parse_args(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };

    let (ap_reporter, ap) = channel::<ApStatus>();
    let (uplink_reporter, uplink) = channel::<UplinkStatus>();
    let (tunnel_reporter, tunnel) = channel::<TunnelStatus>();
    let (firewall_reporter, firewall) = channel::<FirewallStatus>();

    // A section whose reporter is dropped would end the event stream, so the reporters
    // without a module are kept here until the daemon stops.
    let mut unused_reporters = None;
    let (networks_sender, networks) = watch::channel(UplinkNetworks::default());
    let (profiles_sender, profiles) = watch::channel(TunnelProfiles::default());
    let (uplink_commands, uplink_receiver) = commands();
    let (tunnel_commands, tunnel_receiver) = commands();
    let (firewall_commands, firewall_receiver) = commands();
    // Modules that take commands are entered here.
    let module_commands = Commands {
        uplink: Some(uplink_commands),
        tunnel: Some(tunnel_commands),
        firewall: Some(firewall_commands),
    };
    if options.simulate {
        tracing::info!("simulation mode");
        spawn_module(ap_reporter, simulation::ap);
        spawn_module(uplink_reporter, move |reporter| {
            simulation::uplink(reporter, uplink_receiver.clone(), networks_sender.clone())
        });
        spawn_module(tunnel_reporter, move |reporter| {
            simulation::tunnel(reporter, tunnel_receiver.clone(), profiles_sender.clone())
        });
        spawn_module(firewall_reporter, move |reporter| {
            simulation::firewall(reporter, firewall_receiver.clone())
        });
    } else {
        spawn_module(uplink_reporter, move |reporter| {
            modules::uplink::run(reporter, uplink_receiver.clone(), networks_sender.clone())
        });
        spawn_module(firewall_reporter, move |reporter| {
            modules::firewall::run(reporter, firewall_receiver.clone())
        });
        let uplink_section = uplink.clone();
        let firewall_section = firewall.clone();
        spawn_module(tunnel_reporter, move |reporter| {
            modules::tunnel::run(
                reporter,
                tunnel_receiver.clone(),
                uplink_section.clone(),
                firewall_section.clone(),
                profiles_sender.clone(),
            )
        });
        // The module ap (Lukas) is started here once it exists.
        unused_reporters = Some(ap_reporter);
    }

    let api = Api {
        sections: Sections {
            ap,
            uplink,
            tunnel,
            firewall,
        },
        commands: module_commands,
        networks,
        profiles,
    };
    let result = server::serve(router(api), &options.socket).await;
    drop(unused_reporters);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "could not serve the API");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Options, String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn default_socket_depends_on_mode() {
        assert_eq!(parse(&[]).unwrap().socket, PathBuf::from(DEFAULT_SOCKET));
        assert_eq!(
            parse(&["--simulate"]).unwrap().socket,
            PathBuf::from(SIMULATION_SOCKET)
        );
    }

    #[test]
    fn socket_can_be_set() {
        let options = parse(&["--socket", "/tmp/x.sock", "--simulate"]).unwrap();
        assert!(options.simulate);
        assert_eq!(options.socket, PathBuf::from("/tmp/x.sock"));
    }

    #[test]
    fn bad_arguments_are_rejected() {
        assert!(parse(&["--socket"]).is_err());
        assert!(parse(&["--fast"]).is_err());
    }
}
