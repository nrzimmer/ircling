//! IRC client, independent of the user interface.
//!
//! Nothing here blocks: call [`Client::poll`] often to move data and get the [`Event`]s.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::io::{self, ErrorKind, Read, Write};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::ClientConfig;

use stream::Stream;

use log::Line;

pub use auth::{Auth, AuthMethod};
pub use log::Log;
pub use message::{ServerMessage, Source};
pub use repliestypes::Replies;
pub use state::{Channel, Member, ServerFeatures};

mod auth;
mod log;
mod message;
mod repliestypes;
mod state;
mod stream;
#[cfg(test)]
mod tests;

/// Longest line allowed by the protocol, with the line terminator.
const MAX_LINE: usize = 512;
/// A server sending this much without a line break is not speaking IRC.
const MAX_PENDING_INPUT: usize = 64 * 1024;
/// Silence before we ask the server if it is alive, and how long it has to answer.
const IDLE_BEFORE_PING: Duration = Duration::from_secs(120);
const PING_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the server has to close the connection after QUIT.
const QUIT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the login may delay everything else.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(15);
/// Flood control, as in RFC 1459: each line costs 2s and we can be up to 10s ahead.
const LINE_COST: Duration = Duration::from_secs(2);
const MAX_AHEAD: Duration = Duration::from_secs(10);
/// CTCP requests are not answered while this many lines wait to be sent.
const MAX_QUEUE_FOR_CTCP: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    NoNickDefined,
    NoUserDefined,
    NoNameDefined,
    AlreadyConnected,
    NotConnected,
    InvalidParameter(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ClientError::NoNickDefined => write!(f, "No nick was defined"),
            ClientError::NoUserDefined => write!(f, "No user was defined"),
            ClientError::NoNameDefined => write!(f, "No name was defined"),
            ClientError::AlreadyConnected => write!(f, "Already connected"),
            ClientError::NotConnected => write!(f, "Not connected"),
            ClientError::InvalidParameter(param) => write!(f, "Invalid parameter: {param:?}"),
        }
    }
}

impl std::error::Error for ClientError {}

type Result<T = ()> = std::result::Result<T, ClientError>;

#[derive(Debug, Clone)]
pub struct UserInfo {
    nick: String,
    user: String,
    name: String,
}

impl UserInfo {
    pub fn new(nick: String, user: String, name: String) -> Result<Self> {
        if nick.is_empty() {
            return Err(ClientError::NoNickDefined);
        }
        if user.is_empty() {
            return Err(ClientError::NoUserDefined);
        }
        if name.is_empty() {
            return Err(ClientError::NoNameDefined);
        }
        check_word(&nick)?;
        check_word(&user)?;
        check_text(&name)?;
        Ok(UserInfo { nick, user, name })
    }
}

/// Something the user interface may want to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Connecting,
    /// The server accepted us. Lines requested before this were waiting for it.
    Registered {
        nick: String,
    },
    /// Logged in to the account configured for this server.
    Authenticated {
        account: String,
    },
    /// The automatic login failed. The connection goes on without it.
    AuthFailed {
        reason: String,
    },
    /// The traffic is not being recorded. Reported once, until it works again.
    LogFailed {
        reason: String,
    },
    /// The connection ended or could not be made.
    Disconnected {
        reason: String,
    },
    /// Received from the server, or sent by us in the case of PRIVMSG, ACTION and NOTICE.
    /// The state of the client already reflects it.
    Message {
        message: ServerMessage,
        /// The joined channels it concerns. For QUIT and NICK, the ones shared with that user.
        channels: Vec<String>,
    },
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Event::Connecting => write!(f, "Connecting..."),
            Event::Registered { nick } => write!(f, "Connected as {nick}"),
            Event::Authenticated { account } => write!(f, "Logged in as {account}"),
            Event::AuthFailed { reason } => write!(f, "Login failed: {}", message::strip_formatting(reason)),
            Event::LogFailed { reason } => write!(f, "Failed to write the log: {reason}"),
            Event::Disconnected { reason } => write!(f, "Disconnected: {}", message::strip_formatting(reason)),
            Event::Message { message, .. } => message.fmt(f),
        }
    }
}

struct Link {
    stream: Stream,
    input: Vec<u8>,
    output: Vec<u8>,
    /// Lines put in `output` and not yet in the log
    sent: Vec<String>,
    last_received: Instant,
    ping_sent: Option<Instant>,
    quit_sent: Option<Instant>,
}

impl Link {
    fn new(stream: Stream) -> io::Result<Self> {
        stream.set_nonblocking()?;
        Ok(Self {
            stream,
            input: Vec::new(),
            output: Vec::new(),
            sent: Vec::new(),
            last_received: Instant::now(),
            ping_sent: None,
            quit_sent: None,
        })
    }

    fn push_line(&mut self, line: &str) {
        self.output.extend_from_slice(line.as_bytes());
        self.output.extend_from_slice(b"\r\n");
        self.sent.push(line.to_string());
    }

    /// Writes as much as the socket takes.
    fn flush(&mut self) -> io::Result<()> {
        while !self.output.is_empty() {
            match self.stream.write(&self.output) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.output.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        match self.stream.flush() {
            Err(e) if !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Err(e),
            _ => Ok(()),
        }
    }

    /// Reads what is available. The lines are valid even when there is a reason to disconnect.
    fn read_lines(&mut self) -> (Vec<Line>, Option<String>) {
        let mut chunk = [0u8; 4096];
        let mut lines = Vec::new();
        // Limited, so that a fast server can't hold the caller here
        for _ in 0..16 {
            match self.stream.read(&mut chunk) {
                Ok(0) => return (lines, Some("Connection closed by the server".to_string())),
                Ok(n) => {
                    self.last_received = Instant::now();
                    self.ping_sent = None;
                    self.input.extend_from_slice(&chunk[..n]);
                    // The standard says \r\n, but some servers send only \n
                    while let Some(end) = self.input.iter().position(|b| *b == b'\n') {
                        let mut bytes: Vec<u8> = self.input.drain(..=end).collect();
                        bytes.pop();
                        if bytes.last() == Some(&b'\r') {
                            bytes.pop();
                        }
                        lines.push(Line { bytes, complete: true });
                    }
                    if self.input.len() > MAX_PENDING_INPUT {
                        return (lines, Some("Line too long received from the server".to_string()));
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return (lines, Some(e.to_string())),
            }
        }
        (lines, None)
    }

    /// Keeps the connection alive. Returns the reason to disconnect, if any.
    fn check_timeouts(&mut self) -> Option<String> {
        if self.quit_sent.is_some_and(|at| at.elapsed() > QUIT_TIMEOUT) {
            return Some("Quit".to_string());
        }
        match self.ping_sent {
            Some(at) if at.elapsed() > PING_TIMEOUT => return Some("Ping timeout".to_string()),
            None if self.last_received.elapsed() > IDLE_BEFORE_PING => {
                self.push_line("PING :crust");
                self.ping_sent = Some(Instant::now());
            }
            _ => {}
        }
        None
    }
}

enum Connection {
    Disconnected,
    Connecting(Receiver<io::Result<Stream>>),
    Open(Link),
}

/// What the automatic login is waiting for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Login {
    /// The list of capabilities, which may take several lines
    SaslOffer(String),
    SaslAccepted,
    SaslResult,
    QChallenge,
    QResult,
}

pub struct Client {
    connection: Connection,
    user_info: UserInfo,
    alternative_nicks: Vec<String>,
    password: Option<String>,
    tls_config: Option<Arc<ClientConfig>>,
    /// Accounts by host name
    auths: BTreeMap<String, Auth>,
    log: Option<Log>,
    log_failing: bool,

    // Everything below belongs to the current connection
    server: (String, u16),
    nick: String,
    /// `user@host` as others see us, known after the first JOIN
    user_host: Option<String>,
    nick_attempts: usize,
    registered: bool,
    auth: Option<Auth>,
    /// The login in progress and when it started
    login: Option<(Login, Instant)>,
    features: ServerFeatures,
    /// Joined channels by folded name
    channels: BTreeMap<String, Channel>,
    queue: VecDeque<String>,
    flood_clock: Instant,

    events: Vec<Event>,
}

impl Client {
    /// `alternative_nicks` are tried in order if the nick in `user_info` is refused.
    pub fn new(user_info: UserInfo, alternative_nicks: Vec<String>) -> Self {
        Client {
            connection: Connection::Disconnected,
            nick: user_info.nick.clone(),
            user_info,
            alternative_nicks,
            password: None,
            tls_config: None,
            auths: BTreeMap::new(),
            log: None,
            log_failing: false,
            server: Default::default(),
            user_host: None,
            nick_attempts: 0,
            registered: false,
            auth: None,
            login: None,
            features: ServerFeatures::default(),
            channels: BTreeMap::new(),
            queue: VecDeque::new(),
            flood_clock: Instant::now(),
            events: Vec::new(),
        }
    }

    /// Server password, used from the next connection on.
    pub fn set_password(&mut self, password: Option<String>) -> Result {
        if let Some(password) = &password {
            check_text(password)?;
        }
        self.password = password;
        Ok(())
    }

    /// Replaces the default TLS configuration, for example to trust a private authority.
    pub fn set_tls_config(&mut self, config: Option<Arc<ClientConfig>>) {
        self.tls_config = config;
    }

    /// Records all the traffic from now on, except for passwords.
    pub fn set_log(&mut self, log: Log) {
        self.log = Some(log);
    }

    /// Logs in automatically whenever we connect to `host`.
    pub fn add_auth(&mut self, host: &str, auth: Auth) -> Result {
        check_word(&auth.account)?;
        if auth.password.is_empty() || auth.password.contains('\0') {
            // Without the value, which would end up in a message
            return Err(ClientError::InvalidParameter("password".to_string()));
        }
        self.auths.insert(host.to_ascii_lowercase(), auth);
        Ok(())
    }

    /// Starts connecting, without encryption. The result arrives as [`Event::Registered`] or
    /// [`Event::Disconnected`].
    pub fn connect(&mut self, host: &str, port: u16) -> Result {
        let addr = (host.to_string(), port);
        self.start_connecting(host, port, move || Stream::open(addr))
    }

    /// Like [`Client::connect`], but with TLS. Fails if the certificate is not valid for `host`.
    pub fn connect_tls(&mut self, host: &str, port: u16) -> Result {
        let name = ServerName::try_from(host.to_string()).map_err(|_| ClientError::InvalidParameter(host.to_string()))?;
        let addr = (host.to_string(), port);
        let config = self.tls_config.clone();
        self.start_connecting(host, port, move || Stream::open_tls(addr, name, config))
    }

    fn start_connecting(&mut self, host: &str, port: u16, open: impl FnOnce() -> io::Result<Stream> + Send + 'static) -> Result {
        if !matches!(self.connection, Connection::Disconnected) {
            return Err(ClientError::AlreadyConnected);
        }
        self.nick = self.user_info.nick.clone();
        self.server = (host.to_string(), port);
        self.auth = self.auths.get(&host.to_ascii_lowercase()).cloned();
        self.user_host = None;
        self.nick_attempts = 0;
        self.features = ServerFeatures::default();
        self.flood_clock = Instant::now();

        // Name resolution, connect() and the TLS handshake block, so they get their own thread
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(open());
        });
        self.connection = Connection::Connecting(receiver);
        self.events.push(Event::Connecting);
        Ok(())
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.connection, Connection::Open(_))
    }

    /// Whether the current connection is encrypted.
    pub fn is_tls(&self) -> bool {
        matches!(&self.connection, Connection::Open(link) if link.stream.is_tls())
    }

    pub fn is_registered(&self) -> bool {
        self.registered
    }

    /// Our current nick.
    pub fn nick(&self) -> &str {
        &self.nick
    }

    pub fn features(&self) -> &ServerFeatures {
        &self.features
    }

    pub fn channels(&self) -> impl Iterator<Item = &Channel> {
        self.channels.values()
    }

    pub fn channel(&self, name: &str) -> Option<&Channel> {
        self.channels.get(&self.features.fold(name))
    }

    /// Moves data in both directions and returns what happened since the last call.
    pub fn poll(&mut self) -> Vec<Event> {
        self.finish_connecting();

        let mut end = None;
        if let Connection::Open(link) = &mut self.connection {
            let (lines, reason) = link.read_lines();
            end = reason.or_else(|| link.check_timeouts());
            // Before anything else, so that it has even what we ignore or can't handle
            if !lines.is_empty() {
                self.write_log(|log| log.received(&lines));
            }
            for line in lines {
                let line = decode(&line.bytes);
                let line = line.trim_end_matches('\r');
                if !line.is_empty() {
                    self.handle(ServerMessage::parse(line));
                }
            }
        }

        if self.login.as_ref().is_some_and(|(_, started)| started.elapsed() > LOGIN_TIMEOUT) {
            self.finish_login(Err("No answer".to_string()));
        }
        self.release_queue();
        self.log_sent();
        if let (None, Connection::Open(link)) = (&end, &mut self.connection) {
            end = link.flush().err().map(|e| e.to_string());
        }
        if let Some(reason) = end {
            self.disconnected(reason);
        }

        std::mem::take(&mut self.events)
    }

    fn write_log(&mut self, write: impl FnOnce(&mut Log) -> rusqlite::Result<()>) {
        let Some(log) = &mut self.log else { return };
        match write(log) {
            Ok(()) => self.log_failing = false,
            Err(e) => {
                if !std::mem::replace(&mut self.log_failing, true) {
                    self.events.push(Event::LogFailed { reason: e.to_string() });
                }
            }
        }
    }

    fn finish_connecting(&mut self) {
        let Connection::Connecting(receiver) = &self.connection else { return };
        let result = match receiver.try_recv() {
            Ok(result) => result.and_then(Link::new),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(io::Error::other("Failed to connect")),
        };
        match result {
            Ok(mut link) => {
                if self.auth.as_ref().is_some_and(|auth| auth.method == AuthMethod::Sasl) {
                    if link.stream.is_tls() {
                        // Holds the registration until CAP END
                        link.push_line("CAP LS 302");
                        self.login = Some((Login::SaslOffer(String::new()), Instant::now()));
                    } else {
                        let reason = "SASL needs TLS, to protect the password".to_string();
                        self.events.push(Event::AuthFailed { reason });
                    }
                }
                if let Some(password) = &self.password {
                    link.push_line(&format!("PASS :{password}"));
                }
                link.push_line(&format!("NICK {}", self.nick));
                link.push_line(&format!("USER {} 0 * :{}", self.user_info.user, self.user_info.name));
                let tls = link.stream.is_tls();
                self.connection = Connection::Open(link);
                let (host, port) = self.server.clone();
                self.write_log(|log| log.connected(&host, port, tls));
            }
            Err(e) => self.disconnected(e.to_string()),
        }
    }

    fn disconnected(&mut self, reason: String) {
        self.log_end(&reason);
        self.connection = Connection::Disconnected;
        self.registered = false;
        self.login = None;
        self.channels.clear();
        self.queue.clear();
        self.events.push(Event::Disconnected { reason });
    }

    fn log_sent(&mut self) {
        if let Connection::Open(link) = &mut self.connection {
            let lines = std::mem::take(&mut link.sent);
            if !lines.is_empty() {
                let nick = self.nick.clone();
                self.write_log(|log| log.sent(&nick, &lines));
            }
        }
    }

    /// Records the end of the connection and what was received of an unfinished line.
    fn log_end(&mut self, reason: &str) {
        self.log_sent();
        if let Connection::Open(link) = &mut self.connection {
            let bytes = std::mem::take(&mut link.input);
            if !bytes.is_empty() {
                self.write_log(|log| log.received(&[Line { bytes, complete: false }]));
            }
            self.write_log(|log| log.disconnected(reason));
        }
    }

    // Sending

    /// Sends right away, ahead of the queue.
    fn send_now(&mut self, line: &str) {
        if let Connection::Open(link) = &mut self.connection {
            link.push_line(line);
        }
    }

    /// Queues a line, which waits for the registration, the login and for the flood control.
    fn enqueue(&mut self, line: String) -> Result {
        match &self.connection {
            Connection::Open(link) if link.quit_sent.is_none() => {
                self.queue.push_back(line);
                Ok(())
            }
            _ => Err(ClientError::NotConnected),
        }
    }

    fn release_queue(&mut self) {
        if !self.registered || self.login.is_some() {
            return;
        }
        let now = Instant::now();
        self.flood_clock = self.flood_clock.max(now);
        while self.flood_clock + LINE_COST <= now + MAX_AHEAD {
            let Some(line) = self.queue.pop_front() else { break };
            self.send_now(&line);
            self.flood_clock += LINE_COST;
        }
    }

    /// Sends a line exactly as given, for commands without a method here.
    pub fn send_raw(&mut self, line: &str) -> Result {
        check_text(line)?;
        self.enqueue(line.to_string())
    }

    /// Joins one or more channels separated by commas. The `#` is optional.
    pub fn join(&mut self, channels: &str) -> Result {
        let names = self.channel_names(channels)?;
        self.enqueue(format!("JOIN {names}"))
    }

    pub fn join_with_key(&mut self, channel: &str, key: &str) -> Result {
        let name = self.channel_names(channel)?;
        check_word(key)?;
        self.enqueue(format!("JOIN {name} {key}"))
    }

    fn channel_names(&self, channels: &str) -> Result<String> {
        let mut names = Vec::new();
        for name in channels.split(',') {
            check_word(name)?;
            names.push(if self.features.is_channel(name) {
                name.to_string()
            } else {
                format!("#{name}")
            });
        }
        Ok(names.join(","))
    }

    pub fn part(&mut self, channel: &str, reason: &str) -> Result {
        check_word(channel)?;
        check_text(reason)?;
        self.enqueue(with_trailing(format!("PART {channel}"), reason))
    }

    /// Says goodbye. Lines still in the queue are dropped.
    pub fn quit(&mut self, reason: &str) -> Result {
        check_text(reason)?;
        self.queue.clear();
        match &mut self.connection {
            Connection::Open(link) => {
                if link.quit_sent.is_none() {
                    link.push_line(&with_trailing("QUIT".to_string(), reason));
                    link.quit_sent = Some(Instant::now());
                }
                Ok(())
            }
            Connection::Connecting(_) => {
                self.disconnected("Cancelled".to_string());
                Ok(())
            }
            Connection::Disconnected => Err(ClientError::NotConnected),
        }
    }

    /// Asks for a new nick. [`Client::nick`] changes when the server confirms it.
    pub fn change_nick(&mut self, nick: &str) -> Result {
        check_word(nick)?;
        self.enqueue(format!("NICK {nick}"))
    }

    pub fn set_topic(&mut self, channel: &str, topic: &str) -> Result {
        check_word(channel)?;
        check_text(topic)?;
        self.enqueue(format!("TOPIC {channel} :{topic}"))
    }

    /// Changes modes of a channel or of ourselves, as in `set_mode("#chan", "+o", &["nick"])`.
    pub fn set_mode(&mut self, target: &str, modes: &str, args: &[&str]) -> Result {
        let mut line = "MODE".to_string();
        for word in [target, modes].iter().chain(args) {
            check_word(word)?;
            line = format!("{line} {word}");
        }
        self.enqueue(line)
    }

    pub fn kick(&mut self, channel: &str, nick: &str, reason: &str) -> Result {
        check_word(channel)?;
        check_word(nick)?;
        check_text(reason)?;
        self.enqueue(with_trailing(format!("KICK {channel} {nick}"), reason))
    }

    pub fn invite(&mut self, nick: &str, channel: &str) -> Result {
        check_word(nick)?;
        check_word(channel)?;
        self.enqueue(format!("INVITE {nick} {channel}"))
    }

    pub fn whois(&mut self, nick: &str) -> Result {
        check_word(nick)?;
        self.enqueue(format!("WHOIS {nick}"))
    }

    /// Marks us as away, or as back if the message is empty.
    pub fn away(&mut self, message: &str) -> Result {
        check_text(message)?;
        self.enqueue(with_trailing("AWAY".to_string(), message))
    }

    /// Sends a message to a channel or nick. Line breaks and long texts become several messages.
    pub fn send_message(&mut self, dest: &str, text: &str) -> Result {
        self.send_text("PRIVMSG", dest, text, ("", ""), |from, dest, message| ServerMessage::PrivMsg {
            from,
            dest,
            message,
        })
    }

    pub fn send_notice(&mut self, dest: &str, text: &str) -> Result {
        self.send_text("NOTICE", dest, text, ("", ""), |from, dest, message| ServerMessage::Notice {
            from,
            dest,
            message,
        })
    }

    /// Sends a `/me`.
    pub fn send_action(&mut self, dest: &str, text: &str) -> Result {
        let wrap = ("\x01ACTION ", "\x01");
        self.send_text("PRIVMSG", dest, text, wrap, |from, dest, message| ServerMessage::Action { from, dest, message })
    }

    fn send_text(&mut self, command: &str, dest: &str, text: &str, (open, close): (&str, &str), echo: fn(Source, String, String) -> ServerMessage) -> Result {
        check_word(dest)?;
        if text.contains('\0') {
            return Err(ClientError::InvalidParameter(text.to_string()));
        }

        // The server puts our address in front when relaying, and the limit applies to that.
        // Until we know it, assume the usual maximums: 10 for the user and 63 for the host.
        let address = self.user_host.as_ref().map_or(10 + 1 + 63, String::len);
        let overhead = format!(":{}! {command} {dest} :{open}{close}\r\n", self.nick).len() + address;
        let max = MAX_LINE.saturating_sub(overhead).max(1);

        for part in text.split(['\r', '\n']).flat_map(|line| split_text(line, max)) {
            self.enqueue(format!("{command} {dest} :{open}{part}{close}"))?;
            let message = echo(self.own_source(), dest.to_string(), part.to_string());
            let channels = self.joined(dest);
            self.events.push(Event::Message { message, channels });
        }
        Ok(())
    }

    fn own_source(&self) -> Source {
        Source::parse(&match &self.user_host {
            Some(user_host) => format!("{}!{user_host}", self.nick),
            None => self.nick.clone(),
        })
    }

    // Receiving

    fn is_me(&self, nick: &str) -> bool {
        self.features.fold(nick) == self.features.fold(&self.nick)
    }

    /// The channel of a message target, if we are in it.
    fn joined(&self, dest: &str) -> Vec<String> {
        let channel = self.features.channel_of(dest).and_then(|name| self.channel(name));
        channel.map(|channel| channel.name.clone()).into_iter().collect()
    }

    fn channel_mut(&mut self, name: &str) -> Option<&mut Channel> {
        self.channels.get_mut(&self.features.fold(name))
    }

    /// Updates the state and reports the message.
    fn handle(&mut self, message: ServerMessage) {
        let features = self.features.clone();
        let mut channels = Vec::new();

        match &message {
            ServerMessage::Ping { token } => {
                self.send_now(&format!("PONG :{token}"));
                return;
            }
            ServerMessage::Cap { subcommand, params } => {
                self.handle_cap(subcommand, params);
                return;
            }
            ServerMessage::Authenticate { data } => {
                if data == "+" && self.login_is(&Login::SaslAccepted) {
                    self.login = Some((Login::SaslResult, Instant::now()));
                    for line in self.auth.iter().flat_map(Auth::sasl_plain).collect::<Vec<_>>() {
                        self.send_now(&line);
                    }
                }
                return;
            }
            ServerMessage::Notice { from, message, .. } if auth::is_q(from) && self.handle_q(message) => return,
            // Only answers our own keepalive
            ServerMessage::Pong { .. } => return,
            ServerMessage::PrivMsg { dest, .. }
            | ServerMessage::Action { dest, .. }
            | ServerMessage::Notice { dest, .. }
            | ServerMessage::CtcpReply { dest, .. } => channels = self.joined(dest),
            ServerMessage::Ctcp { from, dest, command, args } => {
                channels = self.joined(dest);
                self.answer_ctcp(&from.nick, command, args);
            }
            ServerMessage::Join { who, channel } => {
                if self.is_me(&who.nick) {
                    if let (Some(user), Some(host)) = (&who.user, &who.host) {
                        self.user_host = Some(format!("{user}@{host}"));
                    }
                    self.channels.insert(features.fold(channel), Channel::new(channel));
                    // The server sends the topic and the members by itself, but not the modes
                    let _ = self.enqueue(format!("MODE {channel}"));
                }
                if let Some(channel) = self.channel_mut(channel) {
                    channel.add(&features, &who.nick);
                }
                channels = self.joined(channel);
            }
            ServerMessage::Part { who, channel, .. } => {
                channels = self.joined(channel);
                self.left(channel, &who.nick);
            }
            ServerMessage::Kick { channel, nick, .. } => {
                channels = self.joined(channel);
                self.left(channel, nick);
            }
            ServerMessage::Quit { who, .. } => {
                for channel in self.channels.values_mut() {
                    if channel.remove(&features, &who.nick) {
                        channels.push(channel.name.clone());
                    }
                }
            }
            ServerMessage::Nick { who, new_nick } => {
                for channel in self.channels.values_mut() {
                    if channel.rename(&features, &who.nick, new_nick) {
                        channels.push(channel.name.clone());
                    }
                }
                if self.is_me(&who.nick) {
                    self.nick = new_nick.clone();
                }
            }
            ServerMessage::Mode { dest, mode, args, .. } => {
                channels = self.joined(dest);
                if let Some(channel) = self.channel_mut(dest) {
                    channel.apply_modes(&features, mode, args);
                }
            }
            ServerMessage::Topic { channel, topic, .. } => {
                channels = self.joined(channel);
                if let Some(channel) = self.channel_mut(channel) {
                    channel.topic = topic.clone();
                }
            }
            ServerMessage::Numeric { number, reply, params } => {
                if (900..=907).contains(number) {
                    self.handle_sasl_result(*number, params);
                }
                channels = self.handle_numeric(reply, params);
            }
            ServerMessage::Invite { .. } | ServerMessage::Error { .. } | ServerMessage::Misc { .. } => {}
        }

        self.events.push(Event::Message { message, channels });
    }

    fn left(&mut self, channel: &str, nick: &str) {
        let features = self.features.clone();
        if self.is_me(nick) {
            self.channels.remove(&features.fold(channel));
        } else if let Some(channel) = self.channel_mut(channel) {
            channel.remove(&features, nick);
        }
    }

    /// Returns the channels the reply concerns.
    fn handle_numeric(&mut self, reply: &Replies, params: &[String]) -> Vec<String> {
        let features = self.features.clone();
        let params: Vec<&str> = params.iter().map(String::as_str).collect();

        match (reply, params.as_slice()) {
            (Replies::RPL_WELCOME, [nick, ..]) => {
                // The server may have shortened the nick
                self.nick = nick.to_string();
                self.registered = true;
                self.events.push(Event::Registered { nick: nick.to_string() });
                if self.login.is_some() {
                    self.finish_login(Err("The server doesn't support SASL".to_string()));
                }
                if self.auth.as_ref().is_some_and(|auth| auth.method == AuthMethod::Q) {
                    self.send_now(&format!("PRIVMSG {} :CHALLENGE", auth::Q_ADDRESS));
                    self.login = Some((Login::QChallenge, Instant::now()));
                }
            }
            // 005 was RPL_BOUNCE in RFC 2812, but servers use it for ISUPPORT
            (Replies::RPL_BOUNCE, [_, tokens @ .., _]) => tokens.iter().for_each(|token| self.features.apply(token)),
            (Replies::ERR_NICKNAMEINUSE | Replies::ERR_ERRONEUSNICKNAME | Replies::ERR_NICKCOLLISION | Replies::ERR_UNAVAILRESOURCE, _) if !self.registered => {
                self.try_next_nick()
            }
            (Replies::RPL_TOPIC, [_, channel, topic, ..]) => {
                if let Some(channel) = self.channel_mut(channel) {
                    channel.topic = topic.to_string();
                }
            }
            (Replies::RPL_NOTOPIC, [_, channel, ..]) => {
                if let Some(channel) = self.channel_mut(channel) {
                    channel.topic.clear();
                }
            }
            (Replies::RPL_CHANNELMODEIS, [_, channel, modes, args @ ..]) => {
                if let Some(channel) = self.channel_mut(channel) {
                    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
                    channel.modes.clear();
                    channel.apply_modes(&features, modes, &args);
                }
            }
            (Replies::RPL_NAMREPLY, [_, _, channel, names, ..]) => {
                if let Some(channel) = self.channel_mut(channel) {
                    channel.names_reply(&features, names);
                }
            }
            (Replies::RPL_ENDOFNAMES, [_, channel, ..]) => {
                if let Some(channel) = self.channel_mut(channel) {
                    channel.end_of_names();
                }
            }
            _ => {}
        }

        // The last parameter is free text. NAMES has the channel in the third one.
        let middle = params.split_last().map_or(&[][..], |(_, middle)| middle);
        middle.iter().skip(1).take(2).find_map(|param| self.joined(param).pop()).into_iter().collect()
    }

    fn login_is(&self, step: &Login) -> bool {
        self.login.as_ref().is_some_and(|(current, _)| current == step)
    }

    /// Ends the login in progress and lets everything else go on.
    fn finish_login(&mut self, result: std::result::Result<(), String>) {
        if self.login.take().is_none() {
            return;
        }
        if !self.registered {
            self.send_now("CAP END");
        }
        let account = self.auth.as_ref().map(|auth| auth.account.clone()).unwrap_or_default();
        self.events.push(match result {
            Ok(()) => Event::Authenticated { account },
            Err(reason) => Event::AuthFailed { reason },
        });
    }

    fn handle_cap(&mut self, subcommand: &str, params: &[String]) {
        let Some((Login::SaslOffer(offer), _)) = &mut self.login else { return };
        match (subcommand, params) {
            // With "*", more lines follow
            ("LS", [more, list]) if more == "*" => {
                offer.push_str(list);
                offer.push(' ');
            }
            ("LS", [list, ..]) => {
                offer.push_str(list);
                // sasl[=MECHANISM,...]
                let plain = offer.split_whitespace().any(|capability| match capability.split_once('=') {
                    Some((name, mechanisms)) => name == "sasl" && mechanisms.split(',').any(|m| m == "PLAIN"),
                    None => capability == "sasl",
                });
                if plain {
                    self.send_now("CAP REQ :sasl");
                } else {
                    self.finish_login(Err("The server doesn't support SASL PLAIN".to_string()));
                }
            }
            ("ACK", _) => {
                self.login = Some((Login::SaslAccepted, Instant::now()));
                self.send_now("AUTHENTICATE PLAIN");
            }
            ("NAK", _) => self.finish_login(Err("The server refused SASL".to_string())),
            _ => {}
        }
    }

    fn handle_sasl_result(&mut self, number: u16, params: &[String]) {
        if !self.login_is(&Login::SaslAccepted) && !self.login_is(&Login::SaslResult) {
            return;
        }
        match number {
            903 | 907 => self.finish_login(Ok(())),
            902 | 904 | 905 | 906 => self.finish_login(Err(params.last().cloned().unwrap_or_default())),
            _ => {}
        }
    }

    /// Handles a notice from Q. Returns whether it only matters to the login.
    fn handle_q(&mut self, notice: &str) -> bool {
        let Some(auth) = &self.auth else { return false };
        if self.login_is(&Login::QChallenge) && notice.starts_with("CHALLENGE ") {
            match auth.q_answer(notice) {
                Some(answer) => {
                    self.send_now(&format!("PRIVMSG {} :{answer}", auth::Q_ADDRESS));
                    self.login = Some((Login::QResult, Instant::now()));
                }
                None => self.finish_login(Err("Q doesn't accept HMAC-SHA-256".to_string())),
            }
            return true;
        }
        if self.login.is_some() {
            // "You are now logged in as <account>.", which may be translated to the language of the account
            let logged_in = self.login_is(&Login::QResult)
                && notice
                    .split_whitespace()
                    .any(|word| word.trim_end_matches('.').eq_ignore_ascii_case(&auth.account));
            self.finish_login(if logged_in { Ok(()) } else { Err(notice.to_string()) });
        }
        false
    }

    fn try_next_nick(&mut self) {
        self.nick = match self.alternative_nicks.get(self.nick_attempts) {
            Some(nick) => nick.clone(),
            None => {
                // Out of options: number the first one. Servers may cut long nicks, so shorten it.
                let base: String = self.user_info.nick.chars().take(6).collect();
                format!("{base}{}", self.nick_attempts - self.alternative_nicks.len() + 1)
            }
        };
        self.nick_attempts += 1;
        if self.nick_attempts > self.alternative_nicks.len() + 20 {
            let _ = self.quit("");
            return;
        }
        self.send_now(&format!("NICK {}", self.nick));
    }

    fn answer_ctcp(&mut self, nick: &str, command: &str, args: &str) {
        let answer = match command {
            "VERSION" => concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION")),
            "PING" => args,
            _ => return,
        };
        if self.queue.len() < MAX_QUEUE_FOR_CTCP && check_word(nick).is_ok() {
            let _ = self.enqueue(format!("NOTICE {nick} :\x01{command} {answer}\x01"));
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Best effort, so that others don't see us leaving with an error
        let _ = self.quit("");
        if let Connection::Open(link) = &mut self.connection {
            let _ = link.flush();
        }
        self.log_end("Client closed");
    }
}

/// IRC doesn't define an encoding. What is not UTF-8 is most likely Latin-1.
fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|b| *b as char).collect(),
    }
}

/// Checks a parameter that can't be the last one in a line.
fn check_word(word: &str) -> Result {
    if word.is_empty() || word.starts_with(':') || word.contains([' ', '\r', '\n', '\0']) {
        return Err(ClientError::InvalidParameter(word.to_string()));
    }
    Ok(())
}

/// Checks free text, where a line break would start another command.
fn check_text(text: &str) -> Result {
    if text.contains(['\r', '\n', '\0']) {
        return Err(ClientError::InvalidParameter(text.to_string()));
    }
    Ok(())
}

fn with_trailing(line: String, text: &str) -> String {
    if text.is_empty() {
        line
    } else {
        format!("{line} :{text}")
    }
}

/// Splits in parts of at most `max` bytes, at a space if possible and never inside a character.
fn split_text(mut text: &str, max: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    while text.len() > max {
        let mut end = max;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            // Not even one character fits
            end = text.chars().next().map_or(text.len(), char::len_utf8);
        }
        match text[..end].rfind(' ') {
            Some(space) if space > 0 => {
                parts.push(&text[..space]);
                text = &text[space + 1..];
            }
            _ => {
                parts.push(&text[..end]);
                text = &text[end..];
            }
        }
    }
    if !text.is_empty() {
        parts.push(text);
    }
    parts
}
