use std::io::IsTerminal;
use std::process::ExitCode;

use crust_proto::files;
use crustd::config::{request_config, Config};
use crustd::report::{self, say};
use crustd::{Daemon, LISTEN};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let config_path = files::daemon_config().map_err(|e| e.to_string())?;
    let data = files::daemon_data().map_err(|e| e.to_string())?;

    if Config::load(&config_path)?.is_none() {
        if !std::io::stdin().is_terminal() {
            return Err(format!("{} doesn't exist. Run crustd in a terminal to create it.", config_path.display()));
        }
        let config = request_config().ok_or("Invalid config provided")?;
        config
            .save(&config_path)
            .map_err(|e| format!("Failed to save {}: {e}", config_path.display()))?;
    }

    let listen = match std::env::var(LISTEN) {
        Ok(address) => Some(address.parse().map_err(|_| format!("{LISTEN} is not an address with a port: {address:?}"))?),
        Err(_) => None,
    };

    report::enable();
    say(format!("crustd {}", env!("CARGO_PKG_VERSION")));
    let mut daemon = Daemon::start(config_path, &data, listen)?;
    say(format!("Listening on ws://{}/ws", daemon.address));
    say(format!("Clients need the token in {}", files::token(&data).display()));
    let result = daemon.wait();
    say("Stopping");
    daemon.stop();
    say("Stopped");
    result
}
