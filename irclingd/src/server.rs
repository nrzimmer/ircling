//! Where clients connect: the WebSocket, and the login of the page.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::ws::{Message as Frame, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use ircling_proto::{lasted, Command, ErrorCode, Message, Request, Response as Answer, Sessions, Visit, VERSION};
use tokio::sync::mpsc::Receiver;
use tokio::sync::Mutex;
use tokio::time::{interval, timeout, Instant};

use crate::access::{Access, Pass};
use crate::core::Input;
use crate::login::{self, group, Attempts};
use crate::report::say;

/// The largest request. IRC lines are small, but a pasted text becomes many of them.
const MAX_REQUEST: usize = 64 * 1024;
/// Connections that did not say who they are yet. Anyone can open them, so they can't be many.
const MAX_STRANGERS: usize = 32;
/// The ones of each address, so that one can't take all the room.
const MAX_STRANGERS_OF_ADDRESS: usize = 4;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(30);
/// Without an answer to the pings for this long, the client is gone.
const PING_TIMEOUT: Duration = Duration::from_secs(75);
/// How often to see if a client was revoked.
const CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// Messages waiting for a slow client.
const QUEUE: usize = 4096;

pub struct Shared {
    pub access: Access,
    /// Wrong passwords
    pub attempts: Mutex<Attempts>,
    pub allowed_origins: Vec<String>,
    pub core: mpsc::Sender<Input>,
    pub sessions: AtomicU64,
    /// Clients connected now, by session, with their numbers in the history if it could be written
    pub connected: std::sync::Mutex<BTreeMap<u64, (Option<i64>, Visit)>>,
    /// Room for the connections that did not say hello yet
    pub strangers: Arc<Strangers>,
}

/// How many connections did not say hello yet, by address.
#[derive(Default)]
pub struct Strangers(std::sync::Mutex<HashMap<IpAddr, usize>>);

/// The room that a connection takes, until this is dropped.
pub struct Place {
    strangers: Arc<Strangers>,
    address: IpAddr,
}

impl Strangers {
    /// `None` if there is no room, for this address or for anyone.
    pub fn enter(self: &Arc<Self>, address: IpAddr) -> Option<Place> {
        let address = group(address);
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let count = counts.get(&address).copied().unwrap_or(0);
        if count >= MAX_STRANGERS_OF_ADDRESS || counts.values().sum::<usize>() >= MAX_STRANGERS {
            return None;
        }
        counts.insert(address, count + 1);
        Some(Place {
            strangers: self.clone(),
            address,
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut counts = self.strangers.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.address) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.address);
            }
        }
    }
}

impl Shared {
    /// Browsers let any page connect to any address, but tell which page it is.
    pub fn allows(&self, origin: &str) -> bool {
        self.allowed_origins.iter().any(|allowed| origin == allowed)
    }

    fn connected(&self) -> MutexGuard<'_, BTreeMap<u64, (Option<i64>, Visit)>> {
        self.connected.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a client to the ones that are connected. Returns how many there are.
    fn entered(&self, client: &Visitor) -> usize {
        let visit = Visit {
            name: client.pass.name().to_string(),
            what: client.pass.what().to_string(),
            address: client.peer.address.to_canonical().to_string(),
            since: now(),
            until: None,
            own: false,
        };
        let id = self.access.entered(&visit);
        let id = id.map_err(|e| say(format!("Failed to write the history of connections: {e}"))).ok();
        let mut connected = self.connected();
        connected.insert(client.session, (id, visit));
        connected.len()
    }

    fn left(&self, session: u64) -> usize {
        let (visit, count) = {
            let mut connected = self.connected();
            (connected.remove(&session), connected.len())
        };
        if let Some((Some(id), _)) = visit {
            if let Err(e) = self.access.left(id, now()) {
                say(format!("Failed to write the history of connections: {e}"));
            }
        }
        count
    }

    fn sessions(&self, own: u64) -> Result<Sessions, String> {
        let connected = self.connected().clone();
        let ids: Vec<i64> = connected.values().filter_map(|(id, _)| *id).collect();
        let connected = connected.into_iter().rev().map(|(session, (_, visit))| Visit { own: session == own, ..visit });
        Ok(Sessions {
            connected: connected.collect(),
            history: self.access.history(&ids)?,
        })
    }
}

/// The page that is making a request. Other programs don't send it. If it can't be read, it is empty.
pub fn origin_of(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::ORIGIN).map(|origin| origin.to_str().unwrap_or_default())
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Who is in the other side. A proxy tells who is behind it, at the end of the list. Without a proxy anyone can send
/// that, but then it is someone of this computer.
pub struct Peer {
    pub address: IpAddr,
    direct: SocketAddr,
}

impl Peer {
    pub fn new(direct: SocketAddr, headers: &HeaderMap) -> Self {
        let forwarded = headers.get_all("x-forwarded-for").iter().next_back().and_then(|value| value.to_str().ok());
        let real = forwarded.and_then(|list| list.split(',').next_back()?.trim().parse().ok());
        Self {
            address: real.unwrap_or(direct.ip()),
            direct,
        }
    }
}

impl fmt::Display for Peer {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.address == self.direct.ip() {
            return write!(f, "{}", self.direct);
        }
        write!(f, "{} through {}", self.address, self.direct.ip())
    }
}

/// What a connection has to prove who it is.
enum Credential {
    /// Another program, that sends its token in `hello`
    Token,
    /// A page, with the cookie of its session if it has one. It doesn't use tokens, which last forever and scripts
    /// could read.
    Session(Option<String>),
}

pub fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/ws", get(upgrade))
        .route("/login", post(login::log_in))
        .route("/logout", post(login::log_out))
        .with_state(shared)
}

/// A client that already proved who it is.
struct Visitor {
    session: u64,
    pass: Pass,
    peer: Peer,
    /// It is a page, where someone else may have found it open
    is_page: bool,
}

async fn upgrade(State(shared): State<Arc<Shared>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
    let peer = Peer::new(peer, &headers);
    let credential = match origin_of(&headers) {
        Some(origin) if !shared.allows(origin) => {
            say(format!("Refused a page of {origin} from {peer}"));
            return StatusCode::FORBIDDEN.into_response();
        }
        Some(origin) => Credential::Session(login::session(&headers, origin).map(String::from)),
        None => Credential::Token,
    };
    let Some(place) = shared.strangers.enter(peer.address) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let renewed = match (&credential, origin_of(&headers)) {
        (Credential::Session(Some(secret)), Some(origin)) => {
            let is_valid = matches!(shared.access.check_session(secret, peer.address, now()), Ok(Some(_)));
            is_valid.then(|| login::renewed_cookie(origin, secret))
        }
        _ => None,
    };
    // The frame too: its size is reserved as soon as its header arrives, and the default is 16 MiB
    let mut response = upgrade
        .max_message_size(MAX_REQUEST)
        .max_frame_size(MAX_REQUEST)
        .on_upgrade(move |socket| serve(socket, shared, peer, credential, place));
    if let Some(cookie) = renewed {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    response
}

async fn serve(mut socket: WebSocket, shared: Arc<Shared>, peer: Peer, credential: Credential, place: Place) {
    let is_page = matches!(credential, Credential::Session(_));
    let greeting = greet(&mut socket, &shared.access, credential, peer.address).await;
    drop(place);
    let (id, pass) = match greeting {
        Ok(greeted) => greeted,
        Err(Some(refusal)) => {
            if let Message::Error { message, .. } = &refusal {
                say(format!("Refused a client from {peer}: {message}"));
            }
            let _ = send(&mut socket, &refusal).await;
            let _ = socket.send(Frame::Close(None)).await;
            return;
        }
        Err(None) => {
            say(format!("A connection from {peer} ended without saying hello"));
            return;
        }
    };
    let session = shared.sessions.fetch_add(1, Ordering::Relaxed);
    let (output, messages) = tokio::sync::mpsc::channel(QUEUE);
    if shared.core.send(Input::Open { session, id, output }).is_err() {
        return;
    }
    let since = Instant::now();
    let client = Visitor { session, pass, peer, is_page };
    let count = shared.entered(&client);
    say(format!(
        "Client {session} connected from {} as {}. {count} connected",
        client.peer,
        client.pass.name()
    ));

    let reason = relay(&mut socket, &client, messages, &shared).await;

    let _ = shared.core.send(Input::Closed { session });
    let count = shared.left(session);
    say(format!("Client {session} {reason}, after {}. {count} connected", lasted(since.elapsed())));
}

/// Passes messages both ways until the connection ends, and tells how it did.
async fn relay(socket: &mut WebSocket, client: &Visitor, mut messages: Receiver<Arc<str>>, shared: &Shared) -> String {
    let session = client.session;
    let mut ping = interval(PING_INTERVAL);
    let mut check = interval(CHECK_INTERVAL);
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
                    Ok(Request {
                        id,
                        request: request @ (Command::Sessions { .. } | Command::LogOutPages { .. }),
                    }) => {
                        let answer = match about_sessions(request, client, shared).await {
                            Ok(response) => Message::Response { id, response },
                            Err((code, message)) => error(Some(id), code, message),
                        };
                        if send(socket, &answer).await.is_err() {
                            return "was lost".to_string();
                        }
                        // Checking the password may have waited for others
                        last_received = Instant::now();
                        continue;
                    }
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
            _ = check.tick() => {
                if !shared.access.is_valid(&client.pass, now()) {
                    let _ = timeout(HELLO_TIMEOUT, socket.send(Frame::Close(None))).await;
                    return "was revoked".to_string();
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

/// The requests that are about the clients, and not about IRC.
async fn about_sessions(command: Command, client: &Visitor, shared: &Shared) -> Result<Answer, (ErrorCode, String)> {
    let is_log_out = matches!(command, Command::LogOutPages { .. });
    if client.is_page {
        let (Command::Sessions { password } | Command::LogOutPages { password }) = command else {
            return Err((ErrorCode::Invalid, "Not about the sessions".to_string()));
        };
        let password = password.ok_or((ErrorCode::Password, "The password is needed".to_string()))?;
        let checked = login::check_password(shared, &client.peer, password).await;
        checked.map_err(|refusal| (ErrorCode::Password, refusal.to_string()))?;
    }
    let internal = |e| (ErrorCode::Internal, e);
    if !is_log_out {
        return shared.sessions(client.session).map(Answer::Sessions).map_err(internal);
    }
    let count = shared.access.close_sessions().map_err(internal)?;
    say(format!("Client {} ended the sessions of all the browsers. There were {count}", client.session));
    Ok(Answer::LoggedOut { count })
}

/// Waits for a valid `hello` and returns its id and who it is, or what to answer before closing.
async fn greet(socket: &mut WebSocket, access: &Access, credential: Credential, address: IpAddr) -> Result<(u64, Pass), Option<Message>> {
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
            let (pass, refusal) = match credential {
                Credential::Token => (access.check_token(&given.unwrap_or_default(), address, now()), "Wrong token"),
                Credential::Session(Some(secret)) => (access.check_session(&secret, address, now()), "The session ended"),
                Credential::Session(None) => (Ok(None), "Not logged in"),
            };
            let pass = match pass {
                Ok(Some(pass)) => pass,
                Ok(None) => return Err(Some(error(Some(id), ErrorCode::Unauthorized, refusal.to_string()))),
                Err(e) => return Err(Some(error(Some(id), ErrorCode::Internal, format!("Failed to check who is entering: {e}")))),
            };
            if version != VERSION {
                let message = format!("The daemon uses version {VERSION} of the protocol");
                return Err(Some(error(Some(id), ErrorCode::Version, message)));
            }
            Ok((id, pass))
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
