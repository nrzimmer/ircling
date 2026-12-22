use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::{fs, io};

use crust_irc::Auth;
use crust_proto::{files, Network, DEFAULT_PORT};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct User {
    pub nicknames: Vec<String>,
    pub username: String,
    pub realname: String,
}

impl User {
    pub fn new(nicknames: Vec<String>, username: String, realname: String) -> Self {
        Self { nicknames, username, realname }
    }

    fn clean(&mut self) {
        for text in self.nicknames.iter_mut().chain([&mut self.username, &mut self.realname]) {
            *text = text.trim().to_string();
        }
        self.nicknames.retain(|nick| !nick.is_empty());
    }

    fn is_complete(&self) -> bool {
        !self.nicknames.is_empty() && !self.username.is_empty() && !self.realname.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Server {
    pub name: String,
    pub address: String,
    pub port: u16,
    #[serde(default)]
    pub tls: bool,
    /// Account to log in to when connecting
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    /// Channels to join in every connection, besides the ones we were in. May have a key after a space.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
}

impl Server {
    pub fn public(&self) -> Network {
        Network {
            name: self.name.clone(),
            address: self.address.clone(),
            port: self.port,
            tls: self.tls,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Config {
    pub user: User,
    /// The daemon connects to the first one, until a client chooses another
    #[serde(default)]
    pub servers: Vec<Server>,
    /// Where clients connect. Put a proxy with TLS in front instead of opening it to the network.
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    /// The most log lines in a response
    #[serde(default = "default_max_lines")]
    pub max_lines: u64,
    /// Sites whose pages may connect, such as `https://irc.example.org`
    #[serde(default)]
    pub allowed_origins: Vec<String>,
}

fn default_listen() -> SocketAddr {
    ([127, 0, 0, 1], DEFAULT_PORT).into()
}

fn default_max_lines() -> u64 {
    1000
}

impl Config {
    pub fn new(mut user: User) -> Option<Self> {
        user.clean();
        user.is_complete().then(|| Self {
            user,
            servers: Vec::new(),
            listen: default_listen(),
            max_lines: default_max_lines(),
            allowed_origins: Vec::new(),
        })
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        files::write_private(path, serde_json::to_string_pretty(self)?.as_bytes())
    }

    /// `None` if the file doesn't exist. Fails if it is invalid, so that it is not replaced by a new one.
    pub fn load(path: &Path) -> Result<Option<Self>, String> {
        let content = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("Failed to read {}: {e}", path.display())),
        };
        let invalid = |reason: String| format!("Invalid config in {}: {reason}", path.display());
        let mut config: Config = serde_json::from_str(&content).map_err(|e| invalid(e.to_string()))?;
        config.user.clean();
        if !config.user.is_complete() {
            return Err(invalid("user needs a nickname, username and realname".to_string()));
        }
        if config.max_lines == 0 {
            return Err(invalid("max_lines must be at least 1".to_string()));
        }
        // It may have passwords, and was probably edited by hand
        let _ = files::make_private(path);
        Ok(Some(config))
    }

    pub fn server(&self, name: &str) -> Option<&Server> {
        self.servers.iter().find(|server| server.name.eq_ignore_ascii_case(name))
    }

    /// The network of an address, for what was recorded before networks had names.
    pub fn network_of(&self, address: &str) -> String {
        let server = self.servers.iter().find(|server| server.address.eq_ignore_ascii_case(address));
        server.map_or(address, |server| &server.name).to_string()
    }

    /// Adds a network or changes the one with this name. The login only stays for the same address.
    pub fn set_network(&mut self, network: Network) {
        let old = self.servers.iter().position(|server| server.name.eq_ignore_ascii_case(&network.name));
        let old_server = old.map(|i| self.servers.remove(i));
        let channels = old_server.as_ref().map(|old| old.channels.clone()).unwrap_or_default();
        let auth = old_server
            .filter(|old| old.address.eq_ignore_ascii_case(&network.address))
            .and_then(|old| old.auth);
        let server = Server {
            name: network.name,
            address: network.address,
            port: network.port,
            tls: network.tls,
            auth,
            channels,
        };
        self.servers.insert(old.unwrap_or(self.servers.len()), server);
    }
}

fn request_input(what: &'static str) -> Option<String> {
    let mut value = String::new();
    loop {
        print!("Provide your {what}: ");
        if let Err(e) = io::stdout().flush() {
            eprintln!("Failed to flush to stdout. Error: {e}.");
            return None;
        }
        match io::stdin().read_line(&mut value) {
            Ok(size) => {
                if size > 1 {
                    value = value.trim().to_string();
                    break;
                }
            }
            Err(e) => {
                eprintln!("Failed to read from input. Error: {e}.");
                return None;
            }
        }
        println!("Invalid {what}.");
    }

    Some(value)
}

pub fn request_config() -> Option<Config> {
    println!("To start using Crust we need to know your username, real name and nickname.");
    println!("Use CTRL+C to cancel.");
    let username: String;
    let realname: String;
    let mut nickname: String;
    let mut nicks: Vec<String> = Vec::<String>::new();

    match request_input("username") {
        None => {
            return None;
        }
        Some(value) => username = value,
    }

    match request_input("real name") {
        None => {
            return None;
        }
        Some(value) => realname = value,
    }

    loop {
        match request_input("nickname") {
            None => {
                return None;
            }
            Some(value) => nickname = value,
        }
        nicks.push(nickname);

        let mut yn = String::new();
        loop {
            print!("Do you want to provide any alternative nickname [y/n]? ");
            if let Err(e) = io::stdout().flush() {
                eprintln!("Failed to flush to stdout. Error: {e}.");
                return None;
            }
            match io::stdin().read_line(&mut yn) {
                Ok(size) => {
                    if size > 1 && size < 3 {
                        break;
                    }
                }
                Err(e) => {
                    eprintln!("Failed to read from input. Error: {e}.");
                    return None;
                }
            }
            println!("Invalid option.");
        }

        if yn.chars().next().unwrap().eq_ignore_ascii_case(&'n') {
            break;
        }
    }

    let user = User::new(nicks, username, realname);

    Config::new(user)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crust_irc::AuthMethod;

    #[test]
    fn reads_old_and_new_files() {
        let json = r#"{"user": {"nicknames": ["me"], "username": "u", "realname": "r"}, "servers": [
            {"name": "QuakeNet", "address": "irc.quakenet.org", "port": 6667, "auth": {"method": "q", "account": "me", "password": "secret"}},
            {"last_nickname": null, "name": "Libera", "address": "irc.libera.chat", "port": 6697, "tls": true}
        ]}"#;
        let mut config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.server("quakenet").unwrap().auth.as_ref().unwrap().method, AuthMethod::Q);
        assert!(config.server("Libera").unwrap().tls);
        assert_eq!((config.listen, config.max_lines), (default_listen(), 1000));
        assert!(!format!("{config:?}").contains("secret"));
        assert_eq!(config.network_of("IRC.libera.chat"), "Libera");

        let mut network = config.servers[0].public();
        network.tls = true;
        config.set_network(network.clone());
        assert!(config.servers[0].tls && config.servers[0].auth.is_some());
        network.address = "elsewhere".into();
        config.set_network(network);
        assert_eq!((config.servers.len(), &config.servers[0].auth), (2, &None));
    }
}
