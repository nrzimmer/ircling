//! The connection to the daemon, in its own thread, which connects again when needed.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use ircling_proto::{Command, Hello, Message, Request, Response, VERSION};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error, Message as Frame, WebSocket};

use crate::config::Config;

const POLL: Duration = Duration::from_millis(20);
const GREETING_TIMEOUT: Duration = Duration::from_secs(15);
/// The daemon sends a ping every 30 seconds.
const SILENCE_TIMEOUT: Duration = Duration::from_secs(75);
const MIN_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(30);

pub enum Incoming {
    /// Starting an attempt to connect
    Connecting,
    /// Connected. Requests must carry this `connection`.
    Greeting {
        connection: u64,
        hello: Hello,
    },
    Message(Message),
    /// The connection ended or could not be made.
    Lost {
        reason: String,
        /// How long until the next attempt
        retry: Duration,
    },
}

/// A request and the connection it was made for: in another one, it no longer makes sense.
pub struct Outgoing {
    pub connection: u64,
    pub request: Request,
}

pub struct Link {
    pub incoming: Receiver<Incoming>,
    pub outgoing: Sender<Outgoing>,
}

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

impl Link {
    pub fn start(config: Config) -> Self {
        let (to_interface, incoming) = mpsc::channel();
        let (outgoing, requests) = mpsc::channel();
        thread::spawn(move || {
            let mut retry = MIN_RETRY;
            for connection in 1.. {
                if to_interface.send(Incoming::Connecting).is_err() {
                    return;
                }
                let reason = match greet(&config) {
                    Ok((socket, hello)) => {
                        retry = MIN_RETRY;
                        if to_interface.send(Incoming::Greeting { connection, hello }).is_err() {
                            return;
                        }
                        match relay(socket, connection, &to_interface, &requests) {
                            Some(reason) => reason,
                            None => return,
                        }
                    }
                    Err(reason) => reason,
                };
                if to_interface.send(Incoming::Lost { reason, retry }).is_err() {
                    return;
                }
                thread::sleep(retry);
                retry = (retry * 2).min(MAX_RETRY);
            }
        });
        Self { incoming, outgoing }
    }
}

fn greet(config: &Config) -> Result<(Socket, Hello), String> {
    let token = config.token()?;
    let (mut socket, _) = tungstenite::connect(&config.url).map_err(|e| e.to_string())?;
    set_timeout(&mut socket, GREETING_TIMEOUT).map_err(|e| e.to_string())?;
    let request = Request {
        id: 0,
        request: Command::Hello {
            version: VERSION,
            token: Some(token),
        },
    };
    socket.send(encode(&request)).map_err(|e| e.to_string())?;
    let start = Instant::now();
    while start.elapsed() < GREETING_TIMEOUT {
        let Frame::Text(text) = socket.read().map_err(|e| e.to_string())? else {
            continue;
        };
        return match serde_json::from_str(&text) {
            Ok(Message::Response {
                response: Response::Hello(hello),
                ..
            }) => {
                set_timeout(&mut socket, POLL).map_err(|e| e.to_string())?;
                Ok((socket, hello))
            }
            Ok(Message::Error { message, .. }) => Err(message),
            Ok(_) => Err("unexpected answer from the daemon".to_string()),
            Err(e) => Err(format!("invalid answer from the daemon: {e}")),
        };
    }
    Err("no answer from the daemon".to_string())
}

/// Returns why the connection ended, or `None` if the interface is gone.
fn relay(mut socket: Socket, connection: u64, incoming: &Sender<Incoming>, requests: &Receiver<Outgoing>) -> Option<String> {
    let mut last_received = Instant::now();
    loop {
        loop {
            match requests.try_recv() {
                Ok(outgoing) if outgoing.connection == connection => {
                    if let Err(e) = socket.send(encode(&outgoing.request)) {
                        return Some(e.to_string());
                    }
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    let _ = socket.close(None);
                    let _ = socket.flush();
                    return None;
                }
            }
        }
        match socket.read() {
            Ok(frame) => {
                last_received = Instant::now();
                match frame {
                    Frame::Text(text) => match serde_json::from_str(&text) {
                        Ok(message) => incoming.send(Incoming::Message(message)).ok()?,
                        Err(e) => return Some(format!("invalid message from the daemon: {e}")),
                    },
                    Frame::Close(_) => return Some("closed by the daemon".to_string()),
                    // Sends the answer to a ping, that read() prepared
                    _ => {
                        let _ = socket.flush();
                    }
                }
            }
            Err(Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if last_received.elapsed() > SILENCE_TIMEOUT {
                    return Some("the daemon stopped answering".to_string());
                }
            }
            Err(e) => return Some(e.to_string()),
        }
    }
}

fn encode(request: &Request) -> Frame {
    Frame::text(serde_json::to_string(request).expect("requests are valid JSON"))
}

/// Limits reads. Writes get more time, since giving up in the middle of one breaks the connection.
fn set_timeout(socket: &mut Socket, timeout: Duration) -> std::io::Result<()> {
    let stream = match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => stream,
        MaybeTlsStream::Rustls(stream) => &mut stream.sock,
        _ => return Ok(()),
    };
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(GREETING_TIMEOUT))
}
