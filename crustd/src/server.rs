//! The WebSocket where clients connect.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use axum::extract::ws::{Message as Frame, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use crust_proto::{Command, ErrorCode, Message, Request, VERSION};
use tokio::time::{interval, timeout, Instant};

use crate::core::Input;

/// The largest request. IRC lines are small, but a pasted text becomes many of them.
const MAX_REQUEST: usize = 64 * 1024;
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
}

pub fn router(shared: Arc<Shared>) -> Router {
    Router::new().route("/ws", get(upgrade)).with_state(shared)
}

async fn upgrade(State(shared): State<Arc<Shared>>, headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
    // Browsers let any page connect to any address, but tell which page it is. Other programs don't.
    if let Some(origin) = headers.get(header::ORIGIN) {
        if !shared.allowed_origins.iter().any(|allowed| origin == allowed.as_str()) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    upgrade.max_message_size(MAX_REQUEST).on_upgrade(move |socket| serve(socket, shared))
}

async fn serve(mut socket: WebSocket, shared: Arc<Shared>) {
    let id = match greet(&mut socket, &shared.token).await {
        Ok(id) => id,
        Err(Some(refusal)) => {
            let _ = send(&mut socket, &refusal).await;
            let _ = socket.send(Frame::Close(None)).await;
            return;
        }
        Err(None) => return,
    };
    let session = shared.sessions.fetch_add(1, Ordering::Relaxed);
    let (output, mut messages) = tokio::sync::mpsc::channel(QUEUE);
    if shared.core.send(Input::Open { session, id, output }).is_err() {
        return;
    }

    let mut ping = interval(PING_INTERVAL);
    let mut last_received = Instant::now();
    loop {
        tokio::select! {
            message = messages.recv() => match message {
                Some(text) => {
                    let sent = timeout(PING_TIMEOUT, socket.send(Frame::Text(Utf8Bytes::from(&*text)))).await;
                    if !matches!(sent, Ok(Ok(()))) {
                        break;
                    }
                }
                // The core gave up on us, or is shutting down
                None => {
                    let _ = timeout(HELLO_TIMEOUT, socket.send(Frame::Close(None))).await;
                    break;
                }
            },
            frame = socket.recv() => {
                last_received = Instant::now();
                let text = match frame {
                    Some(Ok(Frame::Text(text))) => text,
                    Some(Ok(Frame::Ping(_) | Frame::Pong(_))) => continue,
                    _ => break,
                };
                let input = match serde_json::from_str::<Request>(&text) {
                    Ok(Request { id, request }) => Input::Request { session, id, command: request },
                    Err(e) => {
                        // Still uses the id if there is one, so that the client knows which request it was
                        let id = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|value| value["id"].as_u64());
                        if send(&mut socket, &error(id, ErrorCode::Invalid, e.to_string())).await.is_err() {
                            break;
                        }
                        continue;
                    }
                };
                if shared.core.send(input).is_err() {
                    break;
                }
            }
            _ = ping.tick() => {
                if last_received.elapsed() > PING_TIMEOUT || socket.send(Frame::Ping(Default::default())).await.is_err() {
                    break;
                }
            }
        }
    }
    let _ = shared.core.send(Input::Closed { session });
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
