use std::net::IpAddr;
use std::path::Path;
use std::{fs, io};

use ircling_proto::{files, DEFAULT_PORT};
use serde::Deserialize;
use tungstenite::http::Uri;

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address of the daemon: `ws://`, or `wss://` if it is behind a proxy with TLS
    pub url: String,
    /// Made by `irclingd access add`. Without it, uses the one of a daemon in this computer.
    pub token: Option<String>,
    /// How many days of the log to load on start
    pub days: u32,
    /// How many more lines to load when going back past what is loaded
    pub page: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            url: format!("ws://127.0.0.1:{DEFAULT_PORT}/ws"),
            token: None,
            days: 7,
            page: 200,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let config: Config = match fs::read_to_string(path) {
            Ok(content) => serde_json::from_str(&content).map_err(|e| format!("Invalid config in {}: {e}", path.display()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("Failed to read {}: {e}", path.display())),
        };
        if config.page == 0 {
            return Err(format!("Invalid config in {}: page must be at least 1", path.display()));
        }
        check_url(&config.url).map_err(|e| format!("Invalid config in {}: {e}", path.display()))?;
        // It may have the token
        let _ = files::make_private(path);
        Ok(config)
    }

    /// Read again in each connection, since the daemon creates it when it first runs.
    pub fn token(&self) -> Result<String, String> {
        if let Some(token) = &self.token {
            return Ok(token.clone());
        }
        let path = files::token(&files::daemon_data().map_err(|e| e.to_string())?);
        let token =
            fs::read_to_string(&path).map_err(|e| format!("no token in the config (irclingd access add makes one), and can't read {}: {e}", path.display()))?;
        Ok(token.trim().to_string())
    }
}

/// The token can only leave this computer encrypted.
fn check_url(url: &str) -> Result<(), String> {
    let uri: Uri = url.parse().map_err(|e| format!("url: {e}"))?;
    let host = uri.host().unwrap_or_default().trim_matches(['[', ']']);
    let is_here = host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    match uri.scheme_str() {
        Some("wss") => Ok(()),
        Some("ws") if is_here => Ok(()),
        Some("ws") => Err(format!(
            "url: {host} is another computer, so it needs wss://, or the token would pass without encryption"
        )),
        _ => Err("url must start with wss:// or ws://".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_encryption_to_other_computers() {
        for url in ["ws://127.0.0.1:7667/ws", "ws://localhost/ws", "ws://[::1]:7667/ws", "wss://irc.example.org/ws"] {
            assert_eq!(check_url(url), Ok(()), "{url}");
        }
        for url in [
            "ws://irc.example.org/ws",
            "ws://192.168.0.2:7667/ws",
            "ws://localhost.example.org/ws",
            "ws://localhost@example.org/ws",
            "http://localhost/",
            "/ws",
        ] {
            assert!(check_url(url).is_err(), "{url}");
        }
    }
}
