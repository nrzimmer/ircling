//! Stands in for the connection to the daemon, which doesn't exist yet. Does nothing.

use std::fmt;

#[derive(Debug)]
pub enum ClientError {
    InvalidParameter(String),
    NotConnected,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ClientError::InvalidParameter(param) => write!(f, "Invalid parameter: {param:?}"),
            ClientError::NotConnected => write!(f, "Not connected"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UserInfo;

#[derive(Default)]
pub struct Client {
    events: Vec<String>,
}

impl Client {
    pub fn connect(&mut self, _host: &str, _port: u16) -> Result<(), ClientError> {
        self.events.push("Connecting is not implemented yet".to_string());
        Ok(())
    }

    pub fn connect_tls(&mut self, host: &str, port: u16) -> Result<(), ClientError> {
        self.connect(host, port)
    }

    pub fn is_connected(&self) -> bool {
        false
    }

    pub fn join(&mut self, _channel: &str) -> Result<(), ClientError> {
        Err(ClientError::NotConnected)
    }

    pub fn send_message(&mut self, _dest: &str, _text: &str) -> Result<(), ClientError> {
        Err(ClientError::NotConnected)
    }

    pub fn poll(&mut self) -> Vec<String> {
        std::mem::take(&mut self.events)
    }
}
