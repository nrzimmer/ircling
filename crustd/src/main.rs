use std::io::IsTerminal;
use std::process::ExitCode;

use crust_proto::files;
use crustd::config::{request_config, Config};
use crustd::Daemon;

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

    let mut daemon = Daemon::start(config_path, &data)?;
    println!("Listening on ws://{}/ws", daemon.address);
    println!("Clients need the token in {}", files::token(&data).display());
    let result = daemon.wait();
    daemon.stop();
    result
}
