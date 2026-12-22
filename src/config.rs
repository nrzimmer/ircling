use std::io::Write;
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::app;
use crate::client::Auth;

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

    pub fn clean(&self) -> Self {
        Self {
            nicknames: self
                .nicknames
                .iter()
                .map(|nick| nick.trim().to_string())
                .filter(|nick| !nick.is_empty())
                .collect::<Vec<_>>(),
            username: self.username.trim().to_string(),
            realname: self.realname.trim().to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Server {
    last_nickname: Option<String>,
    name: String,
    pub address: String,
    port: u16,
    /// Account to log in to when connecting to this address
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
}

impl Server {
    pub fn new(name: String, address: String, port: u16) -> Self {
        Self {
            last_nickname: None,
            name,
            address,
            port,
            auth: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Config {
    pub user: Option<User>,
    pub servers: Option<Vec<Server>>,
}

impl Config {
    pub fn new(user: User, servers: Option<Vec<Server>>) -> Option<Self> {
        if user.nicknames.len() > 0 {
            Some(Self { user: Some(user), servers })
        } else {
            None
        }
    }

    pub fn save(&self) {
        let file_path = Self::config_file_path();
        match serde_json::to_string_pretty(self) {
            Ok(json) => match write_private(&file_path, json.as_bytes()) {
                Ok(_) => {
                    return;
                }
                Err(e) => {
                    eprintln!("Failed to save the configuration. Error: {e}.");
                }
            },
            Err(e) => {
                eprintln!("Failed to serialize the configuration. Error: {e}.");
            }
        }
    }

    /// Fails if the file exists but is invalid, so that it is not replaced by a new one.
    pub fn load() -> Result<Option<Self>, String> {
        let file_path = Self::config_file_path();

        if let Ok(content) = fs::read_to_string(&file_path) {
            let mut config = serde_json::from_str::<Config>(&content).map_err(|e| format!("Invalid config in {file_path}: {e}"))?;
            if let Some(ref mut user) = config.user {
                let clean = user.clean();

                let cleaned = clean.ne(user);

                if cleaned {
                    *user = clean;
                }

                if !user.realname.is_empty() && !user.username.is_empty() && user.nicknames.len() > 0 {
                    if cleaned {
                        config.save();
                    }
                    if config.servers.iter().flatten().any(|server| server.auth.is_some()) {
                        // It has passwords, and was probably edited by hand
                        let _ = make_private(&file_path);
                    }
                    return Ok(Some(config));
                }
            }
        }

        Ok(None)
    }

    fn config_file_path() -> String {
        format!(
            "{home}/.config/{app_name}",
            home = match std::env::var("HOME") {
                Ok(path) => path,
                Err(_) => {
                    panic!("Could not find current user home folder! $HOME variable not set!")
                }
            },
            app_name = app::name()
        )
    }
}

/// Writes a file that only the user can read.
fn write_private(path: &str, content: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    make_private(path)?;
    file.write_all(content)
}

#[cfg(unix)]
fn make_private(path: &str) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn make_private(_path: &str) -> io::Result<()> {
    Ok(())
}

fn request_input(what: &'static str) -> Option<String> {
    let mut value = String::new();
    loop {
        print!("Provide yor {what}: ");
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
    println!("To start using {} we need to know your username, real name and nickname.", app::Name());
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

    Config::new(user, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::AuthMethod;

    #[test]
    fn reads_servers_with_and_without_auth() {
        let json = r#"{"user": null, "servers": [
            {"name": "QuakeNet", "address": "irc.quakenet.org", "port": 6667, "auth": {"method": "q", "account": "me", "password": "secret"}},
            {"last_nickname": null, "name": "Old", "address": "old", "port": 6667}
        ]}"#;
        let config: Config = serde_json::from_str(json).unwrap();
        let servers = config.servers.as_ref().unwrap();
        assert_eq!(servers[0].auth.as_ref().unwrap().method, AuthMethod::Q);
        assert_eq!(servers[1].auth, None);
        assert!(!format!("{config:?}").contains("secret"));
    }

    #[cfg(unix)]
    #[test]
    fn config_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("crust-test-{}", std::process::id()));
        fs::write(&path, "old and longer").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_private(path.to_str().unwrap(), b"new").unwrap();
        let (content, mode) = (fs::read(&path).unwrap(), fs::metadata(&path).unwrap().permissions().mode());
        fs::remove_file(&path).unwrap();
        assert_eq!((content.as_slice(), mode & 0o777), (b"new".as_slice(), 0o600));
    }
}
