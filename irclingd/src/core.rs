//! The heart of the daemon: one thread that owns the IRC connection and the log.
//!
//! Requests of all the clients pass through here, in order, and so do the answers and events. That way
//! what a client receives in the greeting and what comes after it never have gaps or repetitions.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ircling_irc::{AuthMethod, Client, ClientError, Event as IrcEvent, ServerFeatures, Traffic, UserInfo};
use ircling_proto::raw::RawMessage;
use ircling_proto::{
    lasted, Command, Connection, Conversation, ErrorCode, Event, Hello, Kind, Log, Member, Members, Message, Network, Range, Response, Status, BLOCK, VERSION,
};
use tokio::sync::mpsc::Sender;

use crate::config::Config;
use crate::disk::Disk;
use crate::report::say;
use crate::store::{Record, Store, Stored};

/// How often the IRC connection is checked.
const TICK: Duration = Duration::from_millis(20);
const IDLE_TICK: Duration = Duration::from_millis(500);
const MIN_RETRY: Duration = Duration::from_secs(5);
/// Between attempts to go back to channels that refused us. It doubles each time.
const MIN_REJOIN: Duration = Duration::from_secs(5);
const MAX_REJOIN: Duration = Duration::from_secs(600);
const MAX_RETRY: Duration = Duration::from_secs(300);
/// A connection that lasted this long was fine, so the next retry is quick again.
const STABLE: Duration = Duration::from_secs(60);
/// How long to wait for the server to close the connection after QUIT.
const QUIT_WAIT: Duration = Duration::from_secs(2);
/// The most lines in the intervals of a checksum request.
const MAX_CHECKSUM_LINES: u64 = 256 * BLOCK;
/// Between attempts of a login that is required. It doubles each time.
const MIN_LOGIN_RETRY: Duration = Duration::from_secs(5);
const MAX_LOGIN_RETRY: Duration = Duration::from_secs(600);
/// What waits in memory when the log can't be written, enough for a short problem. The rest is lost.
const MAX_PENDING_LINES: usize = 1000;
const MAX_PENDING_BYTES: usize = 1024 * 1024;
/// How long to tell that lines were lost, for who was not looking.
const TELL_LOSS: Duration = Duration::from_secs(24 * 3600);
/// Channels in the same JOIN, which must fit in a line.
const MAX_JOIN: usize = 400;

pub enum Input {
    /// A client that already proved who it is. It receives the greeting and all the events.
    Open {
        session: u64,
        id: u64,
        output: Sender<Arc<str>>,
    },
    Request {
        session: u64,
        id: u64,
        command: Command,
    },
    Closed {
        session: u64,
    },
    Shutdown,
}

type Failure = (ErrorCode, String);

struct Active {
    client: Client,
    /// When the server accepted us
    online_since: Option<Instant>,
    /// Without a login we stay out of the channels
    auth_required: Option<AuthMethod>,
    login_retry: Option<Instant>,
    login_wait: Duration,
}

/// What the clients know about a channel we are in.
#[derive(Default, PartialEq)]
struct View {
    topic: String,
    modes: String,
    members: BTreeMap<String, Option<char>>,
}

pub struct Core {
    config_path: PathBuf,
    max_lines: u64,
    store: Store,
    sessions: HashMap<u64, Sender<Arc<str>>>,

    status: Status,
    active: Option<Active>,
    retry: Option<Instant>,
    retry_wait: Duration,
    /// When to try again the channels we should be in and are not
    rejoin: Option<Instant>,
    rejoin_wait: Duration,
    /// We are leaving because we want to
    leaving: bool,
    /// Traffic not yet in the log. Normally empty, it only accumulates if writing fails, and up to a limit.
    pending: Vec<Record>,
    pending_lines: usize,
    pending_bytes: usize,
    log_retry: Option<Instant>,
    /// Lines that were lost since writing the log failed
    lost: u64,
    disk: Disk,
    /// The warnings of the clients: of the disk, of the log that can't be written and of what was already lost
    disk_warning: Option<String>,
    log_warning: Option<String>,
    loss: Option<(String, Instant)>,
    /// Joined channels by conversation
    views: HashMap<u64, View>,
    /// Keys of the channels being joined, by folded name
    join_keys: HashMap<String, String>,
}

impl Core {
    pub fn new(config_path: PathBuf, max_lines: u64, store: Store, disk: Disk) -> rusqlite::Result<Self> {
        // Goes back to where it was, or to the first network if no client ever chose. Empty is to stay disconnected.
        let network = match store.meta("network")? {
            Some(network) => Some(network).filter(|network| !network.is_empty()),
            None => Config::load(&config_path)
                .ok()
                .flatten()
                .and_then(|config| Some(config.servers.first()?.name.clone())),
        };
        let status = Status { network, ..Default::default() };
        Ok(Self {
            config_path,
            max_lines,
            store,
            sessions: HashMap::new(),
            retry: status.network.is_some().then(Instant::now),
            status,
            active: None,
            retry_wait: MIN_RETRY,
            rejoin: None,
            rejoin_wait: MIN_REJOIN,
            leaving: false,
            pending: Vec::new(),
            pending_lines: 0,
            pending_bytes: 0,
            log_retry: None,
            lost: 0,
            disk,
            disk_warning: None,
            log_warning: None,
            loss: None,
            views: HashMap::new(),
            join_keys: HashMap::new(),
        })
    }

    pub fn run(mut self, input: Receiver<Input>) {
        loop {
            let tick = if self.active.is_some() { TICK } else { IDLE_TICK };
            let mut next = input.recv_timeout(tick);
            // Several at a time, but without forgetting the connection
            for _ in 0..100 {
                match next {
                    Ok(Input::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                        self.hang_up();
                        return;
                    }
                    Ok(input) => self.handle(input),
                    Err(RecvTimeoutError::Timeout) => break,
                }
                next = input.recv_timeout(Duration::ZERO);
            }
            self.work();
        }
    }

    fn work(&mut self) {
        if self.retry.is_some_and(|at| at <= Instant::now()) {
            self.retry = None;
            if let Err((_, problem)) = self.start() {
                say(format!("Failed to connect: {problem}"));
                self.update_status(|status| status.problem = Some(problem));
                self.schedule_retry();
            }
        }
        if self.rejoin.is_some_and(|at| at <= Instant::now()) {
            self.rejoin();
        }
        self.log_in_again();
        if let Some(warning) = self.disk.check() {
            say(warning.as_deref().unwrap_or("The disk of the log has room again"));
            self.disk_warning = warning;
            self.update_status(|_| {});
        }
        if self.loss.as_ref().is_some_and(|(_, since)| since.elapsed() > TELL_LOSS) {
            self.loss = None;
            self.update_status(|_| {});
        }
        if let Some(active) = &mut self.active {
            let events = active.client.poll();
            self.process(events);
        } else {
            // What could not be written before the connection ended
            self.write_log();
        }
    }

    // Clients

    fn send(&mut self, session: u64, message: &Message) {
        let Some(output) = self.sessions.get(&session) else { return };
        // If a client is too slow, drop it: when it comes back it asks for what it missed
        if output.try_send(encode(message)).is_err() {
            say(format!("Client {session} is too slow, or gone. Dropping it"));
            self.sessions.remove(&session);
        }
    }

    fn broadcast(&mut self, event: Event) {
        if self.sessions.is_empty() {
            return;
        }
        let text = encode(&Message::Event { event });
        self.sessions.retain(|session, output| {
            let sent = output.try_send(text.clone()).is_ok();
            if !sent {
                say(format!("Client {session} is too slow, or gone. Dropping it"));
            }
            sent
        });
    }

    fn handle(&mut self, input: Input) {
        let (session, id, result) = match input {
            Input::Open { session, id, output } => {
                self.sessions.insert(session, output);
                (session, id, self.hello().map(Response::Hello).map_err(internal))
            }
            Input::Request { session, id, command } => {
                if !self.sessions.contains_key(&session) {
                    return;
                }
                match &command {
                    Command::Connect { network } => say(format!("Client {session} asked to connect to {network}")),
                    Command::Disconnect => say(format!("Client {session} asked to disconnect from the network")),
                    _ => {}
                }
                (session, id, self.execute(command))
            }
            Input::Closed { session } => {
                self.sessions.remove(&session);
                return;
            }
            Input::Shutdown => return,
        };
        let message = match result {
            Ok(response) => Message::Response { id, response },
            Err((code, message)) => Message::Error { id: Some(id), code, message },
        };
        self.send(session, &message);
    }

    fn hello(&self) -> rusqlite::Result<Hello> {
        let mut conversations = Vec::new();
        for stored in self.store.conversations()? {
            conversations.push(self.describe(stored)?);
        }
        let members = self.views.iter().map(|(id, view)| difference(*id, &BTreeMap::new(), &view.members)).collect();
        Ok(Hello {
            version: VERSION,
            database: self.store.database()?,
            block: BLOCK,
            max_lines: self.max_lines,
            status: self.status.clone(),
            // An invalid file is reported when it is needed
            networks: self.load_config().map(|config| networks(&config)).unwrap_or_default(),
            conversations,
            members,
        })
    }

    fn describe(&self, stored: Stored) -> rusqlite::Result<Conversation> {
        let unread = self.store.unread(&stored)?;
        let view = self.views.get(&stored.id);
        Ok(Conversation {
            id: stored.id,
            name: if stored.kind == Kind::Server { stored.network.clone() } else { stored.name },
            network: stored.network,
            kind: stored.kind,
            open: stored.open,
            joined: view.is_some(),
            topic: view.map(|view| view.topic.clone()).unwrap_or_default(),
            modes: view.map(|view| view.modes.clone()).unwrap_or_default(),
            last: stored.last,
            read: stored.read,
            unread,
        })
    }

    fn broadcast_conversation(&mut self, id: u64) -> rusqlite::Result<()> {
        if self.sessions.is_empty() {
            return Ok(());
        }
        if let Some(stored) = self.store.conversation(id)? {
            let conversation = self.describe(stored)?;
            self.broadcast(Event::Conversation { conversation });
        }
        Ok(())
    }

    fn update_status(&mut self, change: impl FnOnce(&mut Status)) {
        let mut status = self.status.clone();
        change(&mut status);
        let warnings = [self.log_warning.as_ref(), self.disk_warning.as_ref(), self.loss.as_ref().map(|(text, _)| text)];
        let warnings: Vec<&str> = warnings.into_iter().flatten().map(String::as_str).collect();
        status.warning = Some(warnings.join(". ")).filter(|text| !text.is_empty());
        if status != self.status {
            self.status = status.clone();
            self.broadcast(Event::Status { status });
        }
    }

    // Requests

    fn execute(&mut self, command: Command) -> Result<Response, Failure> {
        match command {
            Command::Hello { .. } => return Err((ErrorCode::Invalid, "Already greeted".to_string())),
            // Answered before arriving here
            Command::Sessions { .. } | Command::LogOutPages { .. } => return Err((ErrorCode::Invalid, "Not about IRC".to_string())),
            Command::Connect { network } => self.connect(&network)?,
            Command::Disconnect => {
                self.store.set_meta("network", Some("")).map_err(internal)?;
                self.hang_up();
                self.retry = None;
                self.update_status(|status| *status = Status::default());
            }
            Command::SetNetwork { network } => self.set_network(network)?,
            Command::Join { channel, key } => {
                self.check_login()?;
                let client = self.client()?;
                match &key {
                    Some(key) => client.join_with_key(&channel, key),
                    None => client.join(&channel),
                }
                .map_err(client_error)?;
                if let Some(key) = key {
                    let name = if client.features().is_channel(&channel) {
                        channel
                    } else {
                        format!("#{channel}")
                    };
                    let name = client.features().fold(&name);
                    self.join_keys.insert(name, key);
                }
            }
            Command::Part { conversation, reason } => {
                let conversation = self.online(conversation)?;
                self.client()?.part(&conversation.name, &reason).map_err(client_error)?;
            }
            Command::Query { nick } => {
                let features = self.client()?.features().clone();
                if nick.is_empty() || nick.contains([' ', ',', '\r', '\n', '\0', ':']) || features.is_channel(&nick) {
                    return Err((ErrorCode::Invalid, format!("Invalid nick: {nick:?}")));
                }
                let id = self
                    .store
                    .open_conversation(&nick, Kind::Private, |name| features.fold(name))
                    .map_err(internal)?;
                let conversation = id.ok_or_else(not_connected)?;
                self.broadcast_conversation(conversation).map_err(internal)?;
                return Ok(Response::Query { conversation });
            }
            Command::Close { conversation } => {
                let conversation = self.conversation(conversation)?;
                if self.views.contains_key(&conversation.id) {
                    return Err((ErrorCode::Invalid, "Leave the channel first".to_string()));
                }
                self.store.close(conversation.id).map_err(internal)?;
                self.store.set_wanted(conversation.id, false, None).map_err(internal)?;
                self.broadcast_conversation(conversation.id).map_err(internal)?;
            }
            Command::Send { conversation, text, action } => {
                let conversation = self.online(conversation)?;
                if conversation.kind == Kind::Server {
                    return Err((ErrorCode::Invalid, "This conversation has nobody to receive it".to_string()));
                }
                let client = self.client()?;
                match action {
                    true => client.send_action(&conversation.name, &text),
                    false => client.send_message(&conversation.name, &text),
                }
                .map_err(client_error)?;
            }
            Command::Nick { nick } => self.client()?.change_nick(&nick).map_err(client_error)?,
            Command::Topic { conversation, topic } => {
                let conversation = self.online(conversation)?;
                self.client()?.set_topic(&conversation.name, &topic).map_err(client_error)?;
            }
            Command::Raw { line } if RawMessage::parse(&line).is_some_and(|message| message.command == "JOIN") => {
                self.check_login()?;
                self.client()?.send_raw(&line).map_err(client_error)?;
            }
            Command::Raw { line } => self.client()?.send_raw(&line).map_err(client_error)?,
            Command::Log { conversation, range, limit } => {
                let conversation = self.conversation(conversation)?;
                return self.log(&conversation, range, limit).map(Response::Log);
            }
            Command::Sync {
                conversation,
                from,
                to,
                checksum,
                since,
            } => return self.sync(conversation, from, to, checksum, since),
            Command::Checksum { conversation, ranges } => {
                let conversation = self.conversation(conversation)?;
                let mut lines = 0;
                for &(from, to) in &ranges {
                    check_interval(&conversation, from, to)?;
                    lines += to - from + 1;
                }
                if lines > MAX_CHECKSUM_LINES {
                    return Err((ErrorCode::Invalid, format!("More than {MAX_CHECKSUM_LINES} lines")));
                }
                let checksums = ranges.iter().map(|&(from, to)| self.store.checksum(conversation.id, from, to));
                let checksums = checksums.collect::<Result<_, _>>().map_err(internal)?;
                return Ok(Response::Checksum { checksums });
            }
            Command::MarkRead { conversation, seq } => {
                let before = self.conversation(conversation)?.read;
                let seq = self.store.mark_read(conversation, seq).map_err(internal)?.unwrap_or(before);
                if seq != before {
                    self.broadcast(Event::Read { conversation, seq });
                }
            }
        }
        Ok(Response::Ok)
    }

    /// Whether we are out of the channels because of a login that is required.
    fn needs_login(&self) -> bool {
        self.status.account.is_none() && self.active.as_ref().is_some_and(|active| active.auth_required.is_some())
    }

    fn check_login(&self) -> Result<(), Failure> {
        if self.needs_login() {
            let message = "Not logged in yet, and this network has auth_required, so staying out of the channels";
            return Err((ErrorCode::Invalid, message.to_string()));
        }
        Ok(())
    }

    fn log_in_again(&mut self) {
        let is_online = self.status.connection == Connection::Online;
        let Some(active) = self.active.as_mut().filter(|_| is_online) else { return };
        if active.login_retry.is_some_and(|at| at <= Instant::now()) {
            active.login_retry = None;
            say("Trying to log in again");
            let _ = active.client.log_in();
        }
    }

    fn client(&mut self) -> Result<&mut Client, Failure> {
        match &mut self.active {
            Some(active) if active.client.is_connected() => Ok(&mut active.client),
            _ => Err(not_connected()),
        }
    }

    fn conversation(&self, id: u64) -> Result<Stored, Failure> {
        let conversation = self.store.conversation(id).map_err(internal)?;
        conversation.ok_or_else(|| (ErrorCode::NotFound, format!("No conversation {id}")))
    }

    /// A conversation of the network we are connected to.
    fn online(&self, id: u64) -> Result<Stored, Failure> {
        let conversation = self.conversation(id)?;
        match &self.status.network {
            Some(network) if network.eq_ignore_ascii_case(&conversation.network) => Ok(conversation),
            _ => Err(not_connected()),
        }
    }

    fn log(&self, conversation: &Stored, range: Range, limit: Option<u64>) -> Result<Log, Failure> {
        self.store.log(conversation, range, limit, self.max_lines).map_err(internal)
    }

    fn sync(&self, id: u64, from: u64, to: u64, checksum: String, since: Option<i64>) -> Result<Response, Failure> {
        let conversation = self.conversation(id)?;
        check_interval(&conversation, from, to)?;
        if to - from >= MAX_CHECKSUM_LINES {
            return Err((ErrorCode::Invalid, format!("More than {MAX_CHECKSUM_LINES} lines")));
        }
        let valid = self.store.checksum(id, from, to).map_err(internal)? == checksum;
        let first = match (valid, since) {
            (false, _) => from,
            (true, None) => to + 1,
            (true, Some(time)) => self.store.first_since(&conversation, time).map_err(internal)?.max(to + 1),
        };
        let range = Range::Between {
            from: first,
            to: conversation.last,
        };
        let log = self.log(&conversation, range, None)?;
        Ok(Response::Sync { valid, log })
    }

    fn load_config(&self) -> Result<Config, Failure> {
        match Config::load(&self.config_path) {
            Ok(Some(config)) => Ok(config),
            Ok(None) => Err((ErrorCode::Internal, format!("{} doesn't exist", self.config_path.display()))),
            Err(e) => Err((ErrorCode::Internal, e)),
        }
    }

    fn set_network(&mut self, network: Network) -> Result<(), Failure> {
        let valid = |text: &str| !text.is_empty() && !text.contains(char::is_control);
        if !valid(network.name.trim()) || !valid(&network.address) || network.address.contains(' ') || network.port == 0 {
            return Err((ErrorCode::Invalid, "Invalid network".to_string()));
        }
        // Read again, not to lose what was edited by hand
        let mut config = self.load_config()?;
        config.set_network(network);
        config.save(&self.config_path).map_err(internal)?;
        self.broadcast(Event::Networks { networks: networks(&config) });
        Ok(())
    }

    // Connection

    fn connect(&mut self, network: &str) -> Result<(), Failure> {
        let config = self.load_config()?;
        let Some(server) = config.server(network) else {
            return Err((ErrorCode::NotFound, format!("No network {network:?}")));
        };
        let name = server.name.clone();
        self.hang_up();
        self.retry_wait = MIN_RETRY;
        self.store.set_meta("network", Some(&name)).map_err(internal)?;
        self.update_status(|status| {
            *status = Status {
                network: Some(name),
                ..Default::default()
            }
        });
        self.start()
    }

    /// Connects to the network of the status, with the current configuration.
    fn start(&mut self) -> Result<(), Failure> {
        let config = self.load_config()?;
        let name = self.status.network.clone().unwrap_or_default();
        let server = config
            .server(&name)
            .ok_or_else(|| (ErrorCode::NotFound, format!("No network {name:?} in the configuration")))?;

        server.check_auth().map_err(|e| (ErrorCode::Invalid, e))?;

        let user = &config.user;
        let info = UserInfo::new(user.nicknames[0].clone(), user.username.clone(), user.realname.clone()).map_err(client_error)?;
        let mut client = Client::new(info, user.nicknames[1..].to_vec());
        if let Some(auth) = &server.auth {
            client.add_auth(&server.address, auth.clone()).map_err(client_error)?;
        }
        self.store.set_network(&server.name).map_err(internal)?;
        match server.tls {
            true => client.connect_tls(&server.address, server.port),
            false => client.connect(&server.address, server.port),
        }
        .map_err(client_error)?;

        let tls = if server.tls { " with TLS" } else { "" };
        say(format!("Connecting to {name} ({}:{}{tls})", server.address, server.port));
        self.retry = None;
        self.active = Some(Active {
            client,
            online_since: None,
            auth_required: server.auth.as_ref().filter(|_| server.auth_required).map(|auth| auth.method),
            login_retry: None,
            login_wait: MIN_LOGIN_RETRY,
        });
        self.update_status(|status| {
            status.connection = Connection::Connecting;
            status.retry_at = None;
        });
        Ok(())
    }

    /// Says goodbye and waits for the connection to end, so that the log is complete.
    fn hang_up(&mut self) {
        let Some(active) = &mut self.active else { return };
        let _ = active.client.quit("");
        self.leaving = true;
        let start = Instant::now();
        while let Some(active) = &mut self.active {
            let events = active.client.poll();
            if start.elapsed() > QUIT_WAIT {
                self.process(events);
                self.process(vec![IrcEvent::Disconnected { reason: "Quit".to_string() }]);
                break;
            }
            self.process(events);
            thread::sleep(Duration::from_millis(5));
        }
        self.leaving = false;
        self.retry = None;
        self.update_status(|status| status.retry_at = None);
    }

    fn schedule_retry(&mut self) {
        if !self.leaving {
            say(format!("Trying again in {}", lasted(self.retry_wait)));
        }
        self.retry = Some(Instant::now() + self.retry_wait);
        let retry_at = now() + self.retry_wait.as_millis() as i64;
        self.retry_wait = (self.retry_wait * 2).min(MAX_RETRY);
        self.update_status(|status| status.retry_at = Some(retry_at));
    }

    fn process(&mut self, events: Vec<IrcEvent>) {
        let mut ended = None;
        for event in events {
            match event {
                IrcEvent::Traffic(traffic) => self.keep(traffic),
                IrcEvent::Connected { host, port, tls } => self.pending.push(Record::Connected { host, port, tls, at: now() }),
                IrcEvent::Registered { nick } => {
                    say(format!("Online on {} as {nick}", self.status.network.as_deref().unwrap_or_default()));
                    if let Some(active) = &mut self.active {
                        active.online_since = Some(Instant::now());
                    }
                    let needs_login = self.needs_login();
                    self.update_status(|status| {
                        status.connection = Connection::Online;
                        status.nick = Some(nick);
                        // Unless it is about the login, which with SASL comes before
                        if !needs_login {
                            status.problem = None;
                        }
                    });
                    if let Err(e) = self.want_configured_channels() {
                        say(format!("Failed to prepare the channels: {e}"));
                    }
                    self.rejoin_wait = MIN_REJOIN;
                    self.rejoin();
                }
                IrcEvent::Authenticated { account } => {
                    say(format!("Logged in as {account}"));
                    let was_needed = self.needs_login();
                    self.update_status(|status| {
                        status.account = Some(account);
                        if was_needed {
                            status.problem = None;
                        }
                    });
                    if was_needed && self.status.connection == Connection::Online {
                        self.rejoin_wait = MIN_REJOIN;
                        self.rejoin();
                    }
                }
                IrcEvent::AuthFailed { reason } => {
                    say(format!("Login failed: {reason}"));
                    let mut problem = format!("Login failed: {reason}");
                    if let Some(active) = self.active.as_mut().filter(|active| active.auth_required.is_some()) {
                        problem += &format!(". Staying out of the channels, and trying again in {}", lasted(active.login_wait));
                        active.login_retry = Some(Instant::now() + active.login_wait);
                        active.login_wait = (active.login_wait * 2).min(MAX_LOGIN_RETRY);
                    }
                    self.update_status(|status| status.problem = Some(problem));
                }
                IrcEvent::Disconnected { reason } => {
                    self.pending.push(Record::Disconnected {
                        reason: reason.clone(),
                        at: now(),
                    });
                    ended = Some(reason);
                }
                // The lines already have it
                IrcEvent::Connecting | IrcEvent::Message { .. } => {}
            }
        }

        let had_traffic = !self.pending.is_empty();
        self.write_log();
        if had_traffic && ended.is_none() {
            if let Err(e) = self.update_channels() {
                say(format!("Failed to update the channels: {e}"));
            }
        }
        if let Some(reason) = ended {
            self.ended(reason);
        }
    }

    fn ended(&mut self, reason: String) {
        let online = self.active.take().and_then(|active| active.online_since).map(|since| since.elapsed());
        let network = self.status.network.as_deref().unwrap_or_default();
        match online {
            Some(time) if self.leaving => say(format!("Left {network} after {}", lasted(time))),
            Some(time) => say(format!("Lost the connection to {network} after {}: {reason}", lasted(time))),
            None => say(format!("Failed to connect to {network}: {reason}")),
        }
        if online.is_some_and(|time| time > STABLE) {
            self.retry_wait = MIN_RETRY;
        }
        self.join_keys.clear();
        self.rejoin = None;
        for id in std::mem::take(&mut self.views).into_keys() {
            if let Err(e) = self.broadcast_conversation(id) {
                say(format!("Failed to read a conversation: {e}"));
            }
        }
        self.update_status(|status| {
            status.connection = Connection::Disconnected;
            status.nick = None;
            status.account = None;
            status.problem = Some(reason);
        });
        self.schedule_retry();
    }

    /// The channels in the configuration are joined in every connection, even if we had left them.
    fn want_configured_channels(&mut self) -> rusqlite::Result<()> {
        let config = match self.load_config() {
            Ok(config) => config,
            // Already reported when connecting
            Err(_) => return Ok(()),
        };
        let network = self.status.network.clone().unwrap_or_default();
        let (Some(server), Some(active)) = (config.server(&network), &self.active) else {
            return Ok(());
        };
        let features = active.client.features().clone();
        for channel in &server.channels {
            let mut words = channel.split_whitespace();
            let Some(name) = words.next() else { continue };
            let name = if features.is_channel(name) { name.to_string() } else { format!("#{name}") };
            let Some(id) = self.store.open_conversation(&name, Kind::Channel, |name| features.fold(name))? else {
                continue;
            };
            let old_key = self.store.conversation(id)?.and_then(|conversation| conversation.join_key);
            self.store.set_wanted(id, true, words.next().or(old_key.as_deref()))?;
            self.broadcast_conversation(id)?;
        }
        Ok(())
    }

    /// Joins again the channels we were in, and keeps trying the ones that refuse.
    fn rejoin(&mut self) {
        self.rejoin = None;
        if self.needs_login() {
            return;
        }
        let conversations = match self.store.conversations() {
            Ok(conversations) => conversations,
            Err(e) => return say(format!("Failed to read the channels: {e}")),
        };
        let Some(active) = &mut self.active else { return };
        if active.auth_required == Some(AuthMethod::Q) {
            // In QuakeNet, it is this mode that hides the address of who is logged in
            let nick = active.client.nick().to_string();
            let _ = active.client.set_mode(&nick, "+x", &[]);
        }
        let network = self.status.network.as_deref().unwrap_or_default();
        let mut names = String::new();
        let mut refused = Vec::new();
        let missing = |c: &&Stored| c.wanted && c.network.eq_ignore_ascii_case(network) && !self.views.contains_key(&c.id);
        for channel in conversations.iter().filter(missing) {
            self.rejoin = Some(Instant::now() + self.rejoin_wait);
            refused.push(channel.name.as_str());
            if let Some(key) = &channel.join_key {
                self.join_keys.insert(channel.key.clone(), key.clone());
                let _ = active.client.join_with_key(&channel.name, key);
                continue;
            }
            if names.len() + channel.name.len() > MAX_JOIN {
                let _ = active.client.join(&std::mem::take(&mut names));
            }
            if !names.is_empty() {
                names.push(',');
            }
            names.push_str(&channel.name);
        }
        if !names.is_empty() {
            let _ = active.client.join(&names);
        }
        if self.rejoin_wait > MIN_REJOIN && !refused.is_empty() {
            say(format!("Still out of {}. Trying to join again", refused.join(", ")));
        }
        self.rejoin_wait = (self.rejoin_wait * 2).min(MAX_REJOIN);
    }

    /// Leaves a line to be written. If that is failing for too long, it is lost: the memory is not for the log.
    fn keep(&mut self, traffic: Traffic) {
        // One poll may have more than the limit, and is not a problem
        if self.log_retry.is_some() && (self.pending_lines >= MAX_PENDING_LINES || self.pending_bytes >= MAX_PENDING_BYTES) {
            self.lost += 1;
            return;
        }
        self.pending_lines += 1;
        self.pending_bytes += traffic.bytes.len();
        self.pending.push(Record::Line(traffic));
    }

    fn write_log(&mut self) {
        if self.pending.is_empty() || self.log_retry.is_some_and(|at| at > Instant::now()) {
            return;
        }
        let features = self.active.as_ref().map(|active| active.client.features().clone()).unwrap_or_default();
        match self.store.write(&self.pending, |name| features.fold(name)) {
            Ok(written) => {
                self.pending.clear();
                (self.pending_lines, self.pending_bytes) = (0, 0);
                if self.log_retry.take().is_some() {
                    say("Writing the log again");
                    self.log_warning = None;
                    let lost = std::mem::take(&mut self.lost);
                    if lost > 0 {
                        let time = chrono::Local::now().format("%Y-%m-%d %H:%M");
                        let text = format!("{lost} lines were lost until {time}, because the log could not be written");
                        say(&text);
                        self.loss = Some((text, Instant::now()));
                    }
                    self.update_status(|_| {});
                }
                for id in written.opened {
                    if let Err(e) = self.broadcast_conversation(id) {
                        say(format!("Failed to read a conversation: {e}"));
                    }
                }
                for (conversation, lines) in written.lines {
                    self.broadcast(Event::Lines { conversation, lines });
                }
            }
            Err(e) => {
                if self.log_retry.is_none() {
                    say(format!("Failed to write the log: {e}. Keeping up to {MAX_PENDING_LINES} lines in memory"));
                }
                self.log_retry = Some(Instant::now() + Duration::from_secs(1));
                let consequence = match self.lost {
                    0 => format!("After {MAX_PENDING_LINES} lines, the new ones will be lost"),
                    // Not the number, which would be another warning for each line
                    _ => "New messages are being lost".to_string(),
                };
                self.log_warning = Some(format!("The log can't be written ({e}), so new messages are not shown. {consequence}"));
                self.update_status(|_| {});
            }
        }
    }

    fn name_of(&self, id: u64) -> rusqlite::Result<String> {
        Ok(self.store.conversation(id)?.map(|conversation| conversation.name).unwrap_or_default())
    }

    /// Tells the clients what changed in the channels.
    fn update_channels(&mut self) -> rusqlite::Result<()> {
        let Some(active) = &self.active else { return Ok(()) };
        let nick = active.client.nick().to_string();
        let features: &ServerFeatures = active.client.features();
        let mut current = HashMap::new();
        let mut keys = HashMap::new();
        for channel in active.client.channels() {
            let key = features.fold(&channel.name);
            // Not there yet if writing the log failed
            let Some(id) = self.store.find(&key)? else { continue };
            let letters: String = channel.modes.keys().collect();
            let view = View {
                topic: channel.topic.clone(),
                modes: if letters.is_empty() { letters } else { format!("+{letters}") },
                members: channel.members().map(|member| (member.nick.clone(), features.symbol_of(member))).collect(),
            };
            keys.insert(id, key);
            current.insert(id, view);
        }

        if self.status.connection == Connection::Online {
            self.update_status(|status| status.nick = Some(nick));
        }
        let old = std::mem::replace(&mut self.views, current);
        for id in old.keys().filter(|id| !self.views.contains_key(id)).copied().collect::<Vec<_>>() {
            self.store.set_wanted(id, false, None)?;
            self.broadcast_conversation(id)?;
            say(format!("Out of {}", self.name_of(id)?));
        }
        for id in self.views.keys().copied().collect::<Vec<_>>() {
            let before = old.get(&id);
            if before.is_none() {
                let key = self.join_keys.remove(&keys[&id]);
                self.store.set_wanted(id, true, key.as_deref())?;
                say(format!("Joined {}", self.name_of(id)?));
            }
            let view = &self.views[&id];
            let members = difference(id, before.map_or(&BTreeMap::new(), |view| &view.members), &view.members);
            if before.is_none_or(|before| before.topic != view.topic || before.modes != view.modes) {
                self.broadcast_conversation(id)?;
            }
            if !members.set.is_empty() || !members.removed.is_empty() {
                self.broadcast(Event::Members(members));
            }
        }
        Ok(())
    }
}

fn encode(message: &Message) -> Arc<str> {
    serde_json::to_string(message).expect("messages are valid JSON").into()
}

fn networks(config: &Config) -> Vec<Network> {
    config.servers.iter().map(|server| server.public()).collect()
}

fn difference(conversation: u64, old: &BTreeMap<String, Option<char>>, new: &BTreeMap<String, Option<char>>) -> Members {
    let changed = new.iter().filter(|(nick, symbol)| old.get(*nick) != Some(symbol));
    Members {
        conversation,
        set: changed
            .map(|(nick, symbol)| Member {
                nick: nick.clone(),
                symbol: *symbol,
            })
            .collect(),
        removed: old.keys().filter(|nick| !new.contains_key(*nick)).cloned().collect(),
    }
}

fn check_interval(conversation: &Stored, from: u64, to: u64) -> Result<(), Failure> {
    if from == 0 || from > to || to > conversation.last {
        let message = format!("There are no lines {from} to {to}, the last one is {}", conversation.last);
        return Err((ErrorCode::NotFound, message));
    }
    Ok(())
}

fn internal(error: impl std::fmt::Display) -> Failure {
    (ErrorCode::Internal, error.to_string())
}

fn not_connected() -> Failure {
    (ErrorCode::NotConnected, "Not connected".to_string())
}

fn client_error(error: ClientError) -> Failure {
    let code = match error {
        ClientError::NotConnected => ErrorCode::NotConnected,
        _ => ErrorCode::Invalid,
    };
    (code, error.to_string())
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}
