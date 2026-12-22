//! The WebSocket where clients connect.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use axum::extract::ws::{Message as Frame, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use crust_proto::{lasted, Command, ErrorCode, Message, Request, VERSION};
use tokio::sync::mpsc::Receiver;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{interval, timeout, Instant};

use crate::core::Input;
use crate::report::say;

/// The largest request. IRC lines are small, but a pasted text becomes many of them.
const MAX_REQUEST: usize = 64 * 1024;
/// Connections that did not say who they are yet. Anyone can open them, so they can't be many.
pub const MAX_STRANGERS: usize = 32;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(30);
/// Without an answer to the pings for this long, the client is gone.
const PING_TIMEOUT: Duration = Duration::from_secs(75);
/// Messages waiting for a slow client.
const QUEUE: usize = 4096;

pub struct Shared {
    pub token: String,
    pub allowed_origins: Vec<String>,
    pub core: mpsc::Sender<Input>,
    pub sessions: AtomicU64,
    /// Clients connected now
    pub connected: AtomicUsize,
    /// Room for the connections that did not say hello yet
    pub strangers: Arc<Semaphore>,
}

pub fn router(shared: Arc<Shared>) -> Router {
    Router::new().route("/ws", get(upgrade)).with_state(shared)
}

async fn upgrade(State(shared): State<Arc<Shared>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
    // A proxy tells who is behind it. It is only informative, since anyone can send it.
    let forwarded = headers.get("x-forwarded-for").and_then(|value| value.to_str().ok());
    let address = match forwarded.and_then(|list| list.split(',').next_back()?.trim().parse::<IpAddr>().ok()) {
        Some(real) => format!("{real} through {}", peer.ip()),
        None => peer.to_string(),
    };
    // Browsers let any page connect to any address, but tell which page it is. Other programs don't.
    if let Some(origin) = headers.get(header::ORIGIN) {
        if !shared.allowed_origins.iter().any(|allowed| origin == allowed.as_str()) {
            say(format!("Refused a page of {} from {address}", String::from_utf8_lossy(origin.as_bytes())));
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let Ok(place) = shared.strangers.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // The frame too: its size is reserved as soon as its header arrives, and the default is 16 MiB
    upgrade
        .max_message_size(MAX_REQUEST)
        .max_frame_size(MAX_REQUEST)
        .on_upgrade(move |socket| serve(socket, shared, address, place))
}

async fn serve(mut socket: WebSocket, shared: Arc<Shared>, address: String, place: OwnedSemaphorePermit) {
    let greeting = greet(&mut socket, &shared.token).await;
    drop(place);
    let id = match greeting {
        Ok(id) => id,
        Err(Some(refusal)) => {
            if let Message::Error { message, .. } = &refusal {
                say(format!("Refused a client from {address}: {message}"));
            }
            let _ = send(&mut socket, &refusal).await;
            let _ = socket.send(Frame::Close(None)).await;
            return;
        }
        Err(None) => {
            say(format!("A connection from {address} ended without saying hello"));
            return;
        }
    };
    let session = shared.sessions.fetch_add(1, Ordering::Relaxed);
    let (output, messages) = tokio::sync::mpsc::channel(QUEUE);
    if shared.core.send(Input::Open { session, id, output }).is_err() {
        return;
    }
    let since = Instant::now();
    let count = shared.connected.fetch_add(1, Ordering::Relaxed) + 1;
    say(format!("Client {session} connected from {address}. {count} connected"));

    let reason = relay(&mut socket, session, messages, &shared).await;

    let _ = shared.core.send(Input::Closed { session });
    let count = shared.connected.fetch_sub(1, Ordering::Relaxed) - 1;
    say(format!("Client {session} {reason}, after {}. {count} connected", lasted(since.elapsed())));
}

/// Passes messages both ways until the connection ends, and tells how it did.
async fn relay(socket: &mut WebSocket, session: u64, mut messages: Receiver<Arc<str>>, shared: &Shared) -> String {
    let mut ping = interval(PING_INTERVAL);
    let mut last_received = Instant::now();
    loop {
        tokio::select! {
            message = messages.recv() => match message {
                Some(text) => {
                    let sent = timeout(PING_TIMEOUT, socket.send(Frame::Text(Utf8Bytes::from(&*text)))).await;
                    match sent {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => return format!("was lost ({e})"),
                        Err(_) => return "was lost (stopped receiving)".to_string(),
                    }
                }
                // The core gave up on us, or is shutting down
                None => {
                    let _ = timeout(HELLO_TIMEOUT, socket.send(Frame::Close(None))).await;
                    return "was disconnected by the daemon".to_string();
                }
            },
            frame = socket.recv() => {
                last_received = Instant::now();
                let text = match frame {
                    Some(Ok(Frame::Text(text))) => text,
                    Some(Ok(Frame::Ping(_) | Frame::Pong(_))) => continue,
                    Some(Ok(_)) => return "disconnected".to_string(),
                    Some(Err(e)) => return format!("was lost ({e})"),
                    None => return "was lost".to_string(),
                };
                let input = match serde_json::from_str::<Request>(&text) {
                    Ok(Request { id, request }) => Input::Request { session, id, command: request },
                    Err(e) => {
                        // Still uses the id if there is one, so that the client knows which request it was
                        let id = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|value| value["id"].as_u64());
                        if send(socket, &error(id, ErrorCode::Invalid, e.to_string())).await.is_err() {
                            return "was lost".to_string();
                        }
                        continue;
                    }
                };
                if shared.core.send(input).is_err() {
                    return "was disconnected by the daemon".to_string();
                }
            }
            _ = ping.tick() => {
                if last_received.elapsed() > PING_TIMEOUT {
                    return "was lost (stopped answering)".to_string();
                }
                if let Err(e) = socket.send(Frame::Ping(Default::default())).await {
                    return format!("was lost ({e})");
                }
            }
        }
    }
}

/// Waits for a valid `hello` and returns its id, or what to answer before closing.
async fn greet(socket: &mut WebSocket, token: &str) -> Result<u64, Option<Message>> {
    let first = timeout(HELLO_TIMEOUT, async {
        loop {
            match socket.recv().await {
                Some(Ok(Frame::Text(text))) => return Some(text),
                Some(Ok(Frame::Ping(_) | Frame::Pong(_))) => {}
                _ => return None,
            }
        }
    });
    let text = first.await.ok().flatten().ok_or(None)?;
    match serde_json::from_str::<Request>(&text) {
        Ok(Request {
            id,
            request: Command::Hello { version, token: given },
        }) => {
            if aws_lc_rs::constant_time::verify_slices_are_equal(given.as_bytes(), token.as_bytes()).is_err() {
                return Err(Some(error(Some(id), ErrorCode::Unauthorized, "Wrong token".to_string())));
            }
            if version != VERSION {
                let message = format!("The daemon uses version {VERSION} of the protocol");
                return Err(Some(error(Some(id), ErrorCode::Version, message)));
            }
            Ok(id)
        }
        _ => Err(Some(error(None, ErrorCode::Unauthorized, "Expected hello".to_string()))),
    }
}

fn error(id: Option<u64>, code: ErrorCode, message: String) -> Message {
    Message::Error { id, code, message }
}

async fn send(socket: &mut WebSocket, message: &Message) -> Result<(), axum::Error> {
    let text = serde_json::to_string(message).expect("messages are valid JSON");
    socket.send(Frame::Text(text.into())).await
}
