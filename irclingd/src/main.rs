use std::io::IsTerminal;
use std::process::ExitCode;

use ircling_proto::files;
use irclingd::config::{request_config, Config};
use irclingd::report::{self, say};
use irclingd::{admin, Daemon, Place};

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
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        [] => {}
        ["access", ref command @ ..] => {
            let data = files::daemon_data().map_err(|e| e.to_string())?;
            println!("{}", admin::run(&data, command)?);
            return Ok(());
        }
        ["--help" | "-h" | "help"] => {
            println!("{}", admin::USAGE);
            return Ok(());
        }
        _ => return Err(admin::USAGE.to_string()),
    }

    let config_path = files::daemon_config().map_err(|e| e.to_string())?;
    let data = files::daemon_data().map_err(|e| e.to_string())?;

    if Config::load(&config_path)?.is_none() {
        if !std::io::stdin().is_terminal() {
            return Err(format!("{} doesn't exist. Run irclingd in a terminal to create it.", config_path.display()));
        }
        let config = request_config().ok_or("Invalid config provided")?;
        config
            .save(&config_path)
            .map_err(|e| format!("Failed to save {}: {e}", config_path.display()))?;
    }

    report::enable();
    say(format!("irclingd {}", env!("CARGO_PKG_VERSION")));
    let mut daemon = Daemon::start(config_path, &data, Place::from_env()?)?;
    say(format!("Listening on ws://{}/ws", daemon.address));
    say(format!(
        "Programs of this computer use the token in {}. For the others, see irclingd access",
        files::token(&data).display()
    ));
    let result = daemon.wait();
    say("Stopping");
    daemon.stop();
    say("Stopped");
    result
}
