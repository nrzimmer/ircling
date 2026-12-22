use crate::client::{Client, Event, Log, UserInfo};
use crate::config::Config;
use std::thread;
use std::time::Duration;

mod app;
// Not everything the client offers is used yet
#[allow(dead_code, unused_imports)]
mod client;
mod config;

/// For now, connects to the server given as `<host> [+]<port>` and prints what happens.
pub fn main() -> Result<(), usize> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (host, tls, port) = match parse_server(&args) {
        Some(server) => server,
        None => {
            eprintln!("Usage: {} <host> [+]<port>  (+ for TLS)", app::name());
            return Err(2);
        }
    };

    let config = match Config::load() {
        Err(e) => {
            eprintln!("{e}");
            return Err(1);
        }
        Ok(Some(config)) => {
            println!("{config:?}");
            config
        }
        Ok(None) => match config::request_config() {
            Some(config) => {
                config.save();
                config
            }
            None => {
                eprintln!("Invalid config provided");
                return Err(1);
            }
        },
    };

    let ref user = config.user.unwrap();
    let user_info = match UserInfo::new(user.nicknames[0].clone(), user.username.clone(), user.realname.clone()) {
        Ok(user_info) => user_info,
        Err(e) => {
            eprintln!("Invalid config provided: {e}");
            return Err(1);
        }
    };
    let mut client = Client::new(user_info, user.nicknames[1..].to_vec());
    let log = Config::log_file_path().map_err(|e| e.to_string());
    match log.and_then(|path| Log::open(&path).map_err(|e| format!("{}: {e}", path.display()))) {
        Ok(log) => client.set_log(log),
        Err(e) => {
            eprintln!("Failed to open the log: {e}");
            return Err(1);
        }
    }
    for server in config.servers.iter().flatten() {
        if let Some(auth) = &server.auth {
            if let Err(e) = client.add_auth(&server.address, auth.clone()) {
                eprintln!("Invalid login for {}: {e}", server.address);
                return Err(1);
            }
        }
    }

    let result = if tls { client.connect_tls(host, port) } else { client.connect(host, port) };
    if let Err(e) = result {
        eprintln!("{e}");
        return Err(1);
    }
    loop {
        for event in client.poll() {
            println!("{event}");
            if let Event::Disconnected { .. } = event {
                return Ok(());
            }
        }
        thread::sleep(Duration::from_millis(16));
    }
}

fn parse_server(args: &[String]) -> Option<(&str, bool, u16)> {
    let [host, port] = args else { return None };
    let (tls, port) = match port.strip_prefix('+') {
        Some(port) => (true, port),
        None => (false, port.as_str()),
    };
    Some((host, tls, port.parse().ok()?))
}
