use std::path::Path;
use std::{fs, io};

use crust_proto::{files, DEFAULT_PORT};
use serde::Deserialize;

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address of the daemon: `ws://`, or `wss://` if it is behind a proxy with TLS
    pub url: String,
    /// Secret of the daemon. Without it, uses the one of a daemon in this computer.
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
        let token = fs::read_to_string(&path).map_err(|e| format!("no token in the config, and can't read {}: {e}", path.display()))?;
        Ok(token.trim().to_string())
    }
}
