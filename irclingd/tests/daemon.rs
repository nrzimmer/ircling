//! The whole daemon, between a scripted IRC server and real clients.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command as Process;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use std::{fs, thread};

use ircling_proto::{Checksum, Command, Connection, Conversation, ErrorCode, Event, Hello, Kind, Log, Message, Network, Range, Request, Response, VERSION};
use irclingd::{Daemon, Place};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message as Frame, WebSocket};

const TIMEOUT: Duration = Duration::from_secs(8);

/// A temporary folder with the files of a daemon.
struct Home(PathBuf);

impl Home {
    fn new(irc_port: u16, max_lines: u64) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!("irclingd-test-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder).unwrap();
        let config = serde_json::json!({
            "user": {"nicknames": ["me"], "username": "user", "realname": "Real Name"},
            "servers": [{"name": "Net", "address": "127.0.0.1", "port": irc_port}],
            "listen": "127.0.0.1:0",
            "max_lines": max_lines,
        });
        fs::write(folder.join("config"), config.to_string()).unwrap();
        Self(folder)
    }

    fn start(&self) -> Daemon {
        Daemon::start(self.0.join("config"), &self.0, Place::default()).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Irc(BufReader<TcpStream>);

impl Irc {
    fn accept(listener: &TcpListener) -> Self {
        listener.set_nonblocking(true).unwrap();
        let start = Instant::now();
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock && start.elapsed() < TIMEOUT => thread::sleep(Duration::from_millis(2)),
                Err(e) => panic!("no connection from the daemon: {e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut irc = Self(BufReader::new(stream));
        irc.expect("NICK me");
        irc.expect("USER user 0 * :Real Name");
        irc
    }

    fn send(&mut self, text: &str) {
        self.0.get_mut().write_all(text.replace('\n', "\r\n").as_bytes()).unwrap();
    }

    #[track_caller]
    fn expect(&mut self, expected: &str) {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), expected);
    }

    fn welcome(&mut self) {
        self.send(":srv 001 me :Welcome\n:srv 005 me PREFIX=(ov)@+ CHANTYPES=# :are supported\n");
    }

    fn accept_join(&mut self, channel: &str) {
        self.expect(&format!("JOIN {channel}"));
        self.send(&format!(
            ":me!u@h JOIN {channel}\n:srv 332 me {channel} :Topic\n:srv 353 me = {channel} :me @op\n:srv 366 me {channel} :End\n"
        ));
        self.expect(&format!("MODE {channel}"));
        self.send(&format!(":srv 324 me {channel} +nt\n"));
    }
}

struct Client {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    events: Vec<Event>,
}

impl Client {
    fn open(daemon: &Daemon) -> Self {
        let (socket, _) = tungstenite::connect(format!("ws://{}/ws", daemon.address)).unwrap();
        if let MaybeTlsStream::Plain(stream) = socket.get_ref() {
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        }
        Self {
            socket,
            next_id: 1,
            events: Vec::new(),
        }
    }

    fn connect(daemon: &Daemon) -> (Self, Hello) {
        let mut client = Self::open(daemon);
        let command = Command::Hello {
            version: VERSION,
            token: Some(daemon.token.clone()),
        };
        match client.request(command) {
            Ok(Response::Hello(hello)) => (client, hello),
            other => panic!("{other:?}"),
        }
    }

    fn receive(&mut self) -> Message {
        loop {
            match self.socket.read().unwrap() {
                Frame::Text(text) => return serde_json::from_str(&text).unwrap(),
                Frame::Close(_) => panic!("closed by the daemon"),
                _ => {}
            }
        }
    }

    fn request(&mut self, request: Command) -> Result<Response, ErrorCode> {
        let id = self.next_id;
        self.next_id += 1;
        let text = serde_json::to_string(&Request { id, request }).unwrap();
        self.socket.send(Frame::text(text)).unwrap();
        loop {
            match self.receive() {
                Message::Response { id: answered, response } if answered == id => return Ok(response),
                Message::Error { id: answered, code, .. } if answered == Some(id) => return Err(code),
                Message::Event { event } => self.events.push(event),
                other => panic!("{other:?}"),
            }
        }
    }

    /// Reads events until one that satisfies the condition, and returns it.
    #[track_caller]
    fn wait<T>(&mut self, find: impl Fn(&Event) -> Option<T>) -> T {
        loop {
            while !self.events.is_empty() {
                if let Some(found) = find(&self.events.remove(0)) {
                    return found;
                }
            }
            match self.receive() {
                Message::Event { event } => self.events.push(event),
                other => panic!("{other:?}"),
            }
        }
    }

    #[track_caller]
    fn wait_text(&mut self, text: &str) -> u64 {
        self.wait(|event| match event {
            Event::Lines { conversation, lines } if lines.iter().any(|line| line.text.contains(text)) => Some(*conversation),
            _ => None,
        })
    }

    #[track_caller]
    fn wait_conversation(&mut self, condition: impl Fn(&Conversation) -> bool) -> Conversation {
        self.wait(|event| match event {
            Event::Conversation { conversation } if condition(conversation) => Some(conversation.clone()),
            _ => None,
        })
    }

    fn log(&mut self, conversation: u64, range: Range, limit: Option<u64>) -> Log {
        match self.request(Command::Log { conversation, range, limit }) {
            Ok(Response::Log(log)) => log,
            other => panic!("{other:?}"),
        }
    }
}

fn listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// A daemon in `#chan`, with a client.
fn joined(home: &Home, listener: &TcpListener) -> (Daemon, Irc, Client, u64) {
    let daemon = home.start();
    let (mut client, _) = Client::connect(&daemon);
    let mut irc = Irc::accept(listener);
    irc.welcome();
    let join = Command::Join {
        channel: "chan".into(),
        key: None,
    };
    client.request(join).unwrap();
    irc.accept_join("#chan");
    let channel = client.wait_conversation(|c| c.name == "#chan" && c.modes == "+nt");
    (daemon, irc, client, channel.id)
}

#[test]
fn relays_everything_to_every_client() {
    let (listener, port) = listener();
    let home = Home::new(port, 1000);
    let (daemon, mut irc, mut first, chan) = joined(&home, &listener);

    let (mut second, hello) = Client::connect(&daemon);
    assert_eq!(hello.status.connection, Connection::Online);
    assert_eq!(hello.status.nick.as_deref(), Some("me"));
    let channel = hello.conversations.iter().find(|c| c.id == chan).unwrap();
    assert_eq!((channel.topic.as_str(), channel.joined, channel.kind), ("Topic", true, Kind::Channel));
    let members: Vec<_> = hello.members[0].set.iter().map(|m| (m.nick.as_str(), m.symbol)).collect();
    assert_eq!(members, [("me", None), ("op", Some('@'))]);
    assert!(hello.conversations.iter().any(|c| c.kind == Kind::Server && c.name == "Net"));

    let send = |conversation, text: &str| Command::Send {
        conversation,
        text: text.into(),
        action: false,
    };
    second.request(send(chan, "hello")).unwrap();
    irc.expect("PRIVMSG #chan :hello");
    irc.send(":op!u@h PRIVMSG me :psst\n:op!u@h NICK boss\n");
    for client in [&mut first, &mut second] {
        assert_eq!(client.wait_text("PRIVMSG #chan :hello"), chan);
        let private = client.wait_conversation(|c| c.kind == Kind::Private);
        assert_eq!(private.name, "op");
        let (set, removed) = client.wait(|event| match event {
            Event::Members(members) => Some((members.set.clone(), members.removed.clone())),
            _ => None,
        });
        assert_eq!((set[0].nick.as_str(), set[0].symbol, removed), ("boss", Some('@'), vec!["op".to_string()]));
    }

    // Read marks are shared
    let last = first.log(chan, Range::Since(0), None).lines.last().unwrap().seq;
    first.request(Command::MarkRead { conversation: chan, seq: last }).unwrap();
    let read = second.wait(|event| match event {
        Event::Read { conversation, seq } if *conversation == chan => Some(*seq),
        _ => None,
    });
    assert_eq!(read, last);

    // The server conversation has nobody to talk to, and errors say why
    let server = hello.conversations.iter().find(|c| c.kind == Kind::Server).unwrap().id;
    assert_eq!(first.request(send(server, "x")), Err(ErrorCode::Invalid));
    assert_eq!(first.request(send(999, "x")), Err(ErrorCode::NotFound));
    daemon.stop();
    irc.expect("QUIT");
}

#[test]
fn resumes_without_gaps() {
    let (listener, port) = listener();
    let home = Home::new(port, 50);
    let (daemon, mut irc, mut client, chan) = joined(&home, &listener);
    let copy = client.log(chan, Range::Since(0), None).lines;
    drop(client);

    for i in 0..120 {
        irc.send(&format!(":op!u@h PRIVMSG #chan :message {i}\n"));
    }
    // Lines that arrive while the client is catching up
    let writer = thread::spawn(move || {
        for i in 120..200 {
            irc.send(&format!(":op!u@h PRIVMSG #chan :message {i}\n"));
            thread::sleep(Duration::from_micros(300));
        }
        irc
    });
    let (mut client, _) = Client::connect(&daemon);
    let last = copy.last().unwrap().seq;
    let sync = |checksum: String| Command::Sync {
        conversation: chan,
        from: 1,
        to: last,
        checksum,
        since: None,
    };
    let Ok(Response::Sync { valid: true, log }) = client.request(sync(Checksum::of(&copy))) else {
        panic!("the copy should be valid")
    };
    let mut lines = log.lines;
    // More than the daemon sends at once, so ask for what is before
    while lines.first().is_some_and(|line| line.seq > last + 1) {
        let older = client.log(
            chan,
            Range::Between {
                from: last + 1,
                to: lines[0].seq - 1,
            },
            None,
        );
        lines.splice(0..0, older.lines);
    }
    while !lines.last().is_some_and(|line| line.text.ends_with("message 199")) {
        let new = client.wait(|event| match event {
            Event::Lines { conversation, lines } if *conversation == chan => Some(lines.clone()),
            _ => None,
        });
        // Events from before the answer are already in it
        lines.extend(
            new.into_iter()
                .filter(|line| line.seq > lines.last().map_or(last, |line| line.seq))
                .collect::<Vec<_>>(),
        );
    }
    let _irc = writer.join().unwrap();
    let expected: Vec<u64> = (last + 1..=last + 200).collect();
    assert_eq!(lines.iter().map(|line| line.seq).collect::<Vec<_>>(), expected);

    // A wrong copy is replaced
    match client.request(sync("bad".into())) {
        Ok(Response::Sync { valid: false, log }) => assert!(log.limited && log.max_lines == 50 && !log.end),
        other => panic!("{other:?}"),
    }
    let all: Vec<_> = [copy, lines].concat();
    let ranges = vec![(1, 150), (3, 3)];
    match client.request(Command::Checksum { conversation: chan, ranges }) {
        Ok(Response::Checksum { checksums }) => assert_eq!(checksums, [Checksum::of(&all[..150]), Checksum::of(&all[2..3])]),
        other => panic!("{other:?}"),
    }
    let ranges = vec![(1, 9999)];
    assert_eq!(client.request(Command::Checksum { conversation: chan, ranges }), Err(ErrorCode::NotFound));
    daemon.stop();
}

#[test]
fn goes_back_to_the_channels_after_a_restart() {
    let (listener, port) = listener();
    let home = Home::new(port, 1000);
    let (daemon, mut irc, mut client, chan) = joined(&home, &listener);
    for (channel, key) in [("other", None), ("secret", Some("key".to_string()))] {
        let line = format!("JOIN #{channel}{}", key.as_ref().map(|key| format!(" {key}")).unwrap_or_default());
        client.request(Command::Join { channel: channel.into(), key }).unwrap();
        irc.expect(&line);
        irc.send(&format!(":me!u@h JOIN #{channel}\n"));
        irc.expect(&format!("MODE #{channel}"));
    }
    let other = client.wait_conversation(|c| c.name == "#other" && c.joined).id;
    let leave = Command::Part {
        conversation: other,
        reason: "bye".into(),
    };
    client.request(leave).unwrap();
    irc.expect("PART #other :bye");
    irc.send(":me!u@h PART #other :bye\n");
    client.wait_conversation(|c| c.name == "#other" && !c.joined);
    daemon.stop();
    drop(irc);

    // Without any client asking
    let daemon = home.start();
    let mut irc = Irc::accept(&listener);
    irc.welcome();
    irc.expect("JOIN #secret key");
    irc.expect("JOIN #chan");
    let (_, hello) = Client::connect(&daemon);
    let channel = hello.conversations.iter().find(|c| c.id == chan).unwrap();
    assert!(channel.open && !channel.joined && channel.last > 0);
    daemon.stop();
}

#[test]
fn follows_the_configuration_without_clients() {
    let (listener, port) = listener();
    let home = Home::new(port, 1000);
    let path = home.0.join("config");
    let mut config: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    config["servers"][0]["channels"] = serde_json::json!(["#chan", "secret key"]);
    fs::write(&path, config.to_string()).unwrap();

    let daemon = home.start();
    let mut irc = Irc::accept(&listener);
    irc.welcome();
    irc.expect("JOIN #secret key");
    irc.accept_join("#chan");
    let (mut client, hello) = Client::connect(&daemon);
    let id = hello.conversations.iter().find(|c| c.name == "#chan").unwrap().id;
    // Leaving is only until the next connection
    let leave = Command::Part {
        conversation: id,
        reason: String::new(),
    };
    client.request(leave).unwrap();
    irc.expect("PART #chan");
    irc.send(":me!u@h PART #chan\n");
    client.wait_conversation(|c| c.id == id && !c.joined);
    drop(irc);
    let mut irc = Irc::accept(&listener);
    irc.welcome();
    irc.expect("JOIN #secret key");
    irc.expect("JOIN #chan");

    // Who disconnects wants to stay so, even after a restart
    client.request(Command::Disconnect).unwrap();
    daemon.stop();
    let daemon = home.start();
    let (_, hello) = Client::connect(&daemon);
    assert_eq!(hello.status, Default::default());
    daemon.stop();
}

struct Running(std::process::Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[cfg(unix)]
fn tells_what_happens() {
    let (listener, port) = listener();
    let home = Home::new(port, 1000);
    fs::create_dir(home.0.join("etc")).unwrap();
    fs::rename(home.0.join("config"), home.0.join("etc/ircling")).unwrap();
    let mut process = Process::new(env!("CARGO_BIN_EXE_irclingd"))
        .env("XDG_CONFIG_HOME", home.0.join("etc"))
        .env("XDG_DATA_HOME", &home.0)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let output = BufReader::new(process.stdout.take().unwrap());
    // Ends with the test, even if it fails
    let process = Running(process);
    let (sender, lines) = std::sync::mpsc::channel();
    thread::spawn(move || output.lines().map_while(Result::ok).try_for_each(|line| sender.send(line)));
    let mut all = String::new();
    // Waits for a line with this text, and returns what comes after it
    let mut until = |text: &str| loop {
        let line = lines.recv_timeout(TIMEOUT).unwrap_or_else(|_| panic!("no {text:?} in:\n{all}"));
        all += &format!("{line}\n");
        if let Some((_, rest)) = line.split_once(text) {
            break rest.trim().to_string();
        }
    };
    let url = until("Listening on ");
    let mut irc = Irc::accept(&listener);
    irc.welcome();
    until("Online on Net as me");
    irc.send(":me!u@h JOIN #chan\n:op!u@h PRIVMSG #chan :a secret\n");
    until("Joined #chan");
    irc.send(":op!u@h KICK #chan me :out\n");
    let token = fs::read_to_string(home.0.join("ircling/token")).unwrap().trim().to_string();
    until("Out of #chan");

    let hello = |token: &str| serde_json::json!({"id": 1, "request": {"type": "hello", "version": VERSION, "token": token}}).to_string();
    let open = |token: &str| {
        let (mut socket, _) = tungstenite::connect(&url).unwrap();
        socket.send(Frame::text(hello(token))).unwrap();
        socket.read().unwrap();
        socket
    };
    open("wrong");
    until("Refused a client from 127.0.0.1:");
    let mut first = open(&token);
    until("Client 1 connected from 127.0.0.1:");
    let second = open(&token);
    until("Client 2 connected from 127.0.0.1:");
    first.close(None).unwrap();
    until("Client 1 disconnected, after 0 s. 1 connected");
    drop(second);
    until("Client 2 was lost (");
    drop(irc);
    until("Lost the connection to Net after ");
    until("Trying again in 5 s");
    Process::new("kill").arg(process.0.id().to_string()).status().unwrap();
    until("Stopped");
    assert!(!all.contains("secret") && !all.contains(&token), "{all}");
    println!("{all}");
}

#[test]
fn insists_on_channels_that_refuse() {
    let (listener, port) = listener();
    let home = Home::new(port, 1000);
    let (daemon, irc, mut client, chan) = joined(&home, &listener);
    drop(irc);
    let mut irc = Irc::accept(&listener);
    irc.welcome();
    irc.expect("JOIN #chan");
    irc.send(":srv 474 me #chan :Cannot join channel (+b)\n");
    // After MIN_REJOIN
    irc.accept_join("#chan");
    client.wait_conversation(|c| c.id == chan && c.joined);
    daemon.stop();
}

#[test]
fn connects_again_when_the_connection_ends() {
    let (listener, port) = listener();
    let home = Home::new(port, 1000);
    let (daemon, irc, mut client, _) = joined(&home, &listener);
    drop(irc);
    let status = client.wait(|event| match event {
        Event::Status { status } if status.retry_at.is_some() => Some(status.clone()),
        _ => None,
    });
    assert_eq!(status.connection, Connection::Disconnected);
    assert_eq!(status.problem.as_deref(), Some("Connection closed by the server"));
    // After MIN_RETRY
    Irc::accept(&listener);
    client.request(Command::Disconnect).unwrap();
    let (_, hello) = Client::connect(&daemon);
    assert_eq!(hello.status, Default::default());
    daemon.stop();
}

#[test]
fn changes_the_networks() {
    let (listener, port) = listener();
    let home = Home::new(1, 1000);
    let daemon = home.start();
    let (mut client, hello) = Client::connect(&daemon);
    assert_eq!(hello.networks.len(), 1);
    let mut network = Network {
        name: "New".into(),
        address: "127.0.0.1".into(),
        port,
        tls: false,
    };
    client.request(Command::SetNetwork { network: network.clone() }).unwrap();
    client.request(Command::Connect { network: "new".into() }).unwrap();
    let _irc = Irc::accept(&listener);
    network.port = 0;
    assert_eq!(client.request(Command::SetNetwork { network }), Err(ErrorCode::Invalid));
    assert_eq!(client.request(Command::Connect { network: "none".into() }), Err(ErrorCode::NotFound));
    let chan = Command::Join {
        channel: "a\r\nQUIT".into(),
        key: None,
    };
    assert_eq!(client.request(chan), Err(ErrorCode::Invalid));
    daemon.stop();
}

#[test]
fn only_talks_to_who_has_the_token() {
    let home = Home::new(1, 1000);
    let daemon = home.start();
    let hello = |version, token: &str| Command::Hello {
        version,
        token: Some(token.into()),
    };
    assert_eq!(Client::open(&daemon).request(hello(VERSION, "wrong")), Err(ErrorCode::Unauthorized));
    assert_eq!(Client::open(&daemon).request(hello(VERSION + 1, &daemon.token)), Err(ErrorCode::Version));
    let mut client = Client::open(&daemon);
    client.socket.send(Frame::text(r#"{"id":1,"request":{"type":"disconnect"}}"#)).unwrap();
    assert!(matches!(
        client.receive(),
        Message::Error {
            code: ErrorCode::Unauthorized,
            ..
        }
    ));

    // A page of another site is refused before anything, a local one is not
    let from = |origin: &str| {
        let mut request = format!("ws://{}/ws", daemon.address).into_client_request().unwrap();
        request.headers_mut().insert("Origin", origin.parse().unwrap());
        tungstenite::connect(request).is_ok()
    };
    assert!(!from("https://evil.example"));
    assert!(!from("null"));
    assert!(from(&format!("http://{}", daemon.address)));

    // A malformed request is answered, and doesn't end the connection
    let (mut client, _) = Client::connect(&daemon);
    client.socket.send(Frame::text(r#"{"id":77,"request":{"type":"dance"}}"#)).unwrap();
    let answer = loop {
        // The daemon is also trying to connect
        match client.receive() {
            Message::Event { .. } => {}
            answer => break answer,
        }
    };
    assert!(matches!(
        answer,
        Message::Error {
            id: Some(77),
            code: ErrorCode::Invalid,
            ..
        }
    ));
    client.request(Command::Disconnect).unwrap();
    daemon.stop();

    #[cfg(unix)]
    for file in ["token", "config", "log.db", "access.db"] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(home.0.join(file)).unwrap().permissions().mode() & 0o777, 0o600, "{file}");
    }
}

/// Sends a request to the daemon as a page would, and returns the status, the cookie and the body.
fn post(daemon: &Daemon, path: &str, headers: &str, body: &str) -> (u16, Option<String>, String) {
    let mut stream = TcpStream::connect(daemon.address).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let length = body.len();
    let head = format!("POST {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {length}\r\n{headers}\r\n");
    stream.write_all((head + body).as_bytes()).unwrap();
    let mut answer = String::new();
    std::io::Read::read_to_string(&mut stream, &mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    let cookie = head.lines().find_map(|line| line.strip_prefix("set-cookie: ")).map(String::from);
    (head.split(' ').nth(1).unwrap().parse().unwrap(), cookie, body.to_string())
}

/// Waits for the daemon to close a connection.
fn wait_closed(client: &mut Client) {
    loop {
        match client.socket.read() {
            Ok(Frame::Close(_)) | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::Protocol(_)) => return,
            Ok(_) => {}
            Err(e) => panic!("{e}"),
        }
    }
}

#[test]
fn pages_enter_with_the_password() {
    let home = Home::new(1, 100);
    let path = home.0.join("config");
    let config = fs::read_to_string(&path)
        .unwrap()
        .replacen('{', "{\"allowed_origins\": [\"https://irc.example.org\"],", 1);
    fs::write(&path, config).unwrap();
    let daemon = home.start();
    let page = "Origin: https://irc.example.org\r\nUser-Agent: X (Linux) Firefox/1\r\nX-Forwarded-For: 192.0.2.7\r\n";
    let body = |password: &str| serde_json::json!({ "password": password }).to_string();
    let right = body("a good password");
    let access = |arguments: &[&str]| irclingd::admin::run(&home.0, arguments);

    assert_eq!(post(&daemon, "/login", page, &right).0, 409);
    set_password(&home, "a good password");
    // Only pages that are allowed, even with the right password
    assert_eq!(post(&daemon, "/login", "", &right).0, 403);
    assert_eq!(post(&daemon, "/login", "Origin: https://evil.example\r\n", &right).0, 403);
    assert_eq!(post(&daemon, "/login", page, "{}").0, 400);
    assert_eq!(post(&daemon, "/login", page, &"x".repeat(9000)).0, 400);
    let (status, cookie, text) = post(&daemon, "/login", page, &body("wrong"));
    assert_eq!((status, cookie, text.as_str()), (401, None, "Wrong password"));

    let (status, cookie, _) = post(&daemon, "/login", page, &right);
    let cookie = cookie.unwrap();
    assert_eq!(status, 204);
    let (secret, attributes) = cookie.split_once("; ").unwrap();
    assert!(secret.starts_with("__Host-ircling="));
    assert_eq!(attributes, "Path=/; Max-Age=34560000; HttpOnly; SameSite=Strict; Secure");

    let open = |cookie: &str, token: Option<String>| {
        let mut request = format!("ws://{}/ws", daemon.address).into_client_request().unwrap();
        request.headers_mut().insert("Origin", "https://irc.example.org".parse().unwrap());
        request.headers_mut().insert("Cookie", cookie.parse().unwrap());
        request.headers_mut().insert("X-Forwarded-For", "192.0.2.7".parse().unwrap());
        let (socket, _) = tungstenite::connect(request).unwrap();
        let mut client = Client {
            socket,
            next_id: 1,
            events: Vec::new(),
        };
        let answer = client.request(Command::Hello { version: VERSION, token });
        (client, answer)
    };
    let (mut first, answer) = open(secret, None);
    assert!(matches!(answer, Ok(Response::Hello(_))));
    // Neither a wrong cookie nor a token are good for a page, and a cookie is not good for a program
    assert_eq!(open("__Host-ircling=0", None).1, Err(ErrorCode::Unauthorized));
    assert_eq!(open("a=b", Some(daemon.token.clone())).1, Err(ErrorCode::Unauthorized));
    let token = secret.split_once('=').unwrap().1.to_string();
    let hello = |token| Command::Hello { version: VERSION, token };
    assert_eq!(Client::open(&daemon).request(hello(Some(token))), Err(ErrorCode::Unauthorized));
    assert_eq!(Client::open(&daemon).request(hello(None)), Err(ErrorCode::Unauthorized));

    let list = access(&["list"]).unwrap();
    assert!(
        list.contains("web-1") && list.contains("192.0.2.7") && list.contains("Firefox in Linux"),
        "{list}"
    );

    // Logging out ends only that session
    let (_, other, _) = post(&daemon, "/login", page, &right);
    let other = other.unwrap().split(';').next().unwrap().to_string();
    let (mut second, _) = open(&other, None);
    let (status, cookie, _) = post(&daemon, "/logout", &format!("{page}Cookie: {secret}\r\n"), "");
    assert_eq!(status, 204);
    assert!(cookie.unwrap().starts_with("__Host-ircling=; Path=/; Max-Age=0;"));
    wait_closed(&mut first);
    assert_eq!(open(secret, None).1, Err(ErrorCode::Unauthorized));
    let (mut third, answer) = open(&other, None);
    assert!(answer.is_ok());
    access(&["revoke", "web-2"]).unwrap();
    wait_closed(&mut second);
    wait_closed(&mut third);

    // Who guesses has to wait, even if then it is right, but not the others
    for _ in 0..5 {
        assert_eq!(post(&daemon, "/login", page, &body("wrong")).0, 401);
    }
    let (status, _, text) = post(&daemon, "/login", page, &right);
    assert_eq!((status, text.as_str()), (429, "Too many wrong passwords. Try again in 1 min"));
    assert_eq!(post(&daemon, "/login", &page.replace("192.0.2.7", "192.0.2.8"), &right).0, 204);
    daemon.stop();
}

#[test]
fn tells_who_is_connected_and_logs_out_the_pages() {
    let home = Home::new(1, 100);
    let daemon = home.start();
    set_password(&home, "a good password");
    let origin = format!("http://{}", daemon.address);
    let page = format!("Origin: {origin}\r\nUser-Agent: X (Linux) Firefox/1\r\nX-Forwarded-For: 192.0.2.7\r\n");
    let (_, cookie, _) = post(&daemon, "/login", &page, r#"{"password":"a good password"}"#);
    let cookie = cookie.unwrap();
    let open = |secret: &str| {
        let mut request = format!("ws://{}/ws", daemon.address).into_client_request().unwrap();
        request.headers_mut().insert("Origin", origin.parse().unwrap());
        request.headers_mut().insert("Cookie", secret.parse().unwrap());
        request.headers_mut().insert("X-Forwarded-For", "192.0.2.7".parse().unwrap());
        let (socket, response) = tungstenite::connect(request).unwrap();
        let mut client = Client {
            socket,
            next_id: 1,
            events: Vec::new(),
        };
        let hello = client.request(Command::Hello { version: VERSION, token: None });
        let renewed = response.headers().get("Set-Cookie").map(|cookie| cookie.to_str().unwrap().to_string());
        (client, hello.is_ok(), renewed)
    };
    let secret = cookie.split(';').next().unwrap();
    let (mut browser, true, renewed) = open(secret) else { panic!() };
    // The life of the cookie starts again, but only if it is good
    assert_eq!(renewed.as_deref(), Some(cookie.as_str()));
    assert!(matches!(open("ircling=0"), (_, false, None)));
    let (mut program, _) = Client::connect(&daemon);
    drop(Client::connect(&daemon));

    // A page has to give the password, and a program doesn't
    let password = |text: &str| Some(text.to_string());
    for wrong in [None, password("wrong")] {
        assert_eq!(browser.request(Command::Sessions { password: wrong.clone() }), Err(ErrorCode::Password));
        assert_eq!(browser.request(Command::LogOutPages { password: wrong }), Err(ErrorCode::Password));
    }
    let start = Instant::now();
    let sessions = loop {
        let Ok(Response::Sessions(sessions)) = program.request(Command::Sessions { password: None }) else {
            panic!()
        };
        if sessions.history.len() == 1 {
            break sessions;
        }
        assert!(start.elapsed() < TIMEOUT);
        thread::sleep(Duration::from_millis(20));
    };
    let connected: Vec<_> = sessions
        .connected
        .iter()
        .map(|visit| (visit.name.as_str(), visit.address.as_str(), visit.own))
        .collect();
    assert_eq!(connected, [("local", "127.0.0.1", true), ("web-1", "192.0.2.7", false)]);
    assert_eq!(sessions.connected[1].what, "Firefox in Linux");
    assert!(sessions.history[0].name == "local" && sessions.history[0].until.is_some());
    let Ok(Response::Sessions(sessions)) = browser.request(Command::Sessions {
        password: password("a good password"),
    }) else {
        panic!()
    };
    assert!(sessions.connected[1].own);

    // Only this browser stays, with another cookie. A copy of the old one is out, even if it is connected
    let (mut thief, true, _) = open(secret) else { panic!() };
    let with_cookie = format!("{page}Cookie: {secret}\r\n");
    assert_eq!(post(&daemon, "/login", &with_cookie, r#"{"password":"wrong","only":true}"#).0, 401);
    assert!(open(secret).1);
    let (status, cookie, _) = post(&daemon, "/login", &with_cookie, r#"{"password":"a good password","only":true}"#);
    assert_eq!(status, 204);
    wait_closed(&mut thief);
    wait_closed(&mut browser);
    assert!(!open(secret).1);
    let cookie = cookie.unwrap();
    let secret = cookie.split(';').next().unwrap();
    let (mut browser, true, _) = open(secret) else { panic!() };
    program.request(Command::Sessions { password: None }).unwrap();

    let answer = browser.request(Command::LogOutPages {
        password: password("a good password"),
    });
    assert_eq!(answer, Ok(Response::LoggedOut { count: 1 }));
    wait_closed(&mut browser);
    assert!(!open(secret).1);
    // The programs stay, and can do the same without the password
    assert_eq!(post(&daemon, "/login", &page, r#"{"password":"a good password"}"#).0, 204);
    assert_eq!(program.request(Command::LogOutPages { password: None }), Ok(Response::LoggedOut { count: 1 }));
    daemon.stop();
}

/// As a person does, with another process.
fn set_password(home: &Home, password: &str) {
    let data = home.0.join("ircling");
    // The program uses a folder inside of XDG_DATA_HOME
    #[cfg(unix)]
    std::os::unix::fs::symlink(&home.0, &data).unwrap();
    let mut process = Process::new(env!("CARGO_BIN_EXE_irclingd"))
        .args(["access", "password"])
        .env("XDG_DATA_HOME", &home.0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    process.stdin.take().unwrap().write_all(format!("{password}\n").as_bytes()).unwrap();
    assert!(process.wait().unwrap().success());
    fs::remove_file(data).unwrap();
}

#[test]
fn revokes_the_token_of_a_program() {
    let home = Home::new(1, 100);
    let daemon = home.start();
    let access = |arguments: &[&str]| irclingd::admin::run(&home.0, arguments);
    let token = |name| access(&["add", name]).unwrap().rsplit('"').nth(1).unwrap().to_string();
    let (one, two) = (token("one"), token("two"));
    let enter = |token: &str| {
        let mut client = Client::open(&daemon);
        let hello = Command::Hello {
            version: VERSION,
            token: Some(token.to_string()),
        };
        let answer = client.request(hello);
        (client, answer.is_ok())
    };
    let ((mut first, true), (mut second, true)) = (enter(&one), enter(&two)) else {
        panic!()
    };
    let (mut local, _) = Client::connect(&daemon);

    access(&["revoke", "one"]).unwrap();
    wait_closed(&mut first);
    assert!(!enter(&one).1);
    access(&["revoke", "local"]).unwrap();
    wait_closed(&mut local);
    assert!(!enter(&daemon.token).1);
    // Nothing happened to the other
    second.request(Command::Disconnect).unwrap();
    assert!(enter(&two).1);

    assert!(access(&["revoke", "one"]).is_err() && access(&["add", "two"]).is_err() && access(&["dance"]).is_err());
    daemon.stop();
}

/// The protocol must work in a browser, so a client in JavaScript reads the log and checks it.
#[test]
fn limits_who_did_not_say_hello() {
    let (_listener, port) = listener();
    let home = Home::new(port, 100);
    let daemon = home.start();

    // The size of a frame is refused by its header, without waiting for the rest
    let mut stranger = Client::open(&daemon);
    let MaybeTlsStream::Plain(stream) = stranger.socket.get_mut() else { panic!() };
    let mut header = vec![0x81, 0xff];
    header.extend((1u64 << 20).to_be_bytes());
    header.extend([0; 4]);
    stream.write_all(&header).unwrap();
    let start = Instant::now();
    assert!(!matches!(stranger.socket.read(), Ok(Frame::Text(_))));
    assert!(start.elapsed() < Duration::from_secs(5));

    let (mut friend, _) = Client::connect(&daemon);
    let connect = |address: &str| {
        let mut request = format!("ws://{}/ws", daemon.address).into_client_request().unwrap();
        request.headers_mut().insert("X-Forwarded-For", address.parse().unwrap());
        tungstenite::connect(request).map(|(socket, _)| socket)
    };
    let is_refused = |address: &str| matches!(connect(address), Err(tungstenite::Error::Http(response)) if response.status() == 503);
    // Each address has little room, and so do the ones of the same IPv6 network
    let mut strangers: Vec<_> = (1..=4).map(|i| connect(&format!("2001:db8::{i}")).unwrap()).collect();
    assert!(is_refused("2001:db8::5"));
    for i in 0..28 {
        strangers.push(connect(&format!("192.0.2.{}", i / 4)).unwrap());
    }
    // And there is a limit for all of them
    assert!(is_refused("192.0.2.200"));
    // Who already said it is not affected, and there is room again when the others leave
    assert_eq!(friend.request(Command::MarkRead { conversation: 999, seq: 1 }).err(), Some(ErrorCode::NotFound));
    drop(strangers);
    let start = Instant::now();
    while connect("2001:db8::5").is_err() {
        assert!(start.elapsed() < TIMEOUT);
        thread::sleep(Duration::from_millis(20));
    }
    daemon.stop();
}

#[test]
fn stays_out_of_the_channels_without_the_login() {
    let (listener, port) = listener();
    let home = Home::new(port, 1000);
    let path = home.0.join("config");
    let mut config: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    config["servers"][0]["auth"] = serde_json::json!({"method": "q", "account": "me", "password": "secret"});
    config["servers"][0]["auth_required"] = true.into();
    config["servers"][0]["channels"] = serde_json::json!(["#chan"]);
    fs::write(&path, config.to_string()).unwrap();
    let daemon = home.start();
    let (mut client, _) = Client::connect(&daemon);
    let mut irc = Irc::accept(&listener);
    irc.welcome();
    irc.expect("PRIVMSG Q@CServe.quakenet.org :CHALLENGE");
    irc.send(":Q!TheQBot@CServe.quakenet.org NOTICE me :Not now.\n");
    let problem = client.wait(|event| match event {
        Event::Status { status } => status.problem.clone(),
        _ => None,
    });
    assert_eq!(problem, "Login failed: Not now.. Staying out of the channels, and trying again in 5 s");
    let join = Command::Join {
        channel: "chan".into(),
        key: None,
    };
    assert_eq!(client.request(join), Err(ErrorCode::Invalid));
    assert_eq!(client.request(Command::Raw { line: "join #chan".into() }), Err(ErrorCode::Invalid));

    // Nothing else arrives before the next attempt
    irc.expect("PRIVMSG Q@CServe.quakenet.org :CHALLENGE");
    irc.send(":Q!TheQBot@CServe.quakenet.org NOTICE me :CHALLENGE 123 HMAC-SHA-256\n");
    let mut answer = String::new();
    irc.0.read_line(&mut answer).unwrap();
    assert!(answer.contains(":CHALLENGEAUTH me "), "{answer}");
    irc.send(":Q!TheQBot@CServe.quakenet.org NOTICE me :You are now logged in as me.\n");
    irc.expect("MODE me +x");
    irc.accept_join("#chan");
    client.wait_conversation(|c| c.name == "#chan" && c.joined);
    daemon.stop();
}

#[test]
fn warns_when_the_log_can_not_be_written() {
    let (listener, port) = listener();
    let home = Home::new(port, 5000);
    let (daemon, mut irc, mut client, chan) = joined(&home, &listener);
    let warning = |status: &ircling_proto::Status, text: &str| status.warning.clone().filter(|warning| warning.contains(text));
    let wait = |client: &mut Client, text: &str| {
        client.wait(|event| match event {
            Event::Status { status } => warning(status, text),
            _ => None,
        })
    };

    // Another program holds the database, as if the disk was full
    let other = rusqlite::Connection::open(home.0.join("log.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    irc.send(":op!u@h PRIVMSG #chan :first\n");
    wait(&mut client, "After 1000 lines, the new ones will be lost");
    let many: String = (0..3000).map(|i| format!(":op!u@h PRIVMSG #chan :line {i}\n")).collect();
    irc.send(&many);
    wait(&mut client, "New messages are being lost");
    let (_, hello) = Client::connect(&daemon);
    assert!(warning(&hello.status, "being lost").is_some());
    other.execute_batch("ROLLBACK").unwrap();

    let told = wait(&mut client, "lines were lost until");
    let lost: usize = told.split(' ').next().unwrap().parse().unwrap();
    client.wait_text("PRIVMSG #chan :first");
    irc.send(":op!u@h PRIVMSG #chan :the end\n");
    client.wait_text("the end");
    let lines = client.log(chan, Range::Since(0), None).lines;
    let kept = lines.iter().filter(|line| line.text.contains(":line ")).count();
    // It is at least the limit, and one more poll may fit
    assert!((900..2500).contains(&kept), "{kept}");
    assert_eq!(kept + lost, 3000);
    daemon.stop();
}

#[test]
fn warns_when_the_disk_is_getting_full() {
    let home = Home::new(1, 100);
    let path = home.0.join("config");
    let config = fs::read_to_string(&path)
        .unwrap()
        .replacen('{', &format!("{{\"disk_warning\": {},", u64::MAX >> 1), 1);
    fs::write(&path, config).unwrap();
    let daemon = home.start();
    let start = Instant::now();
    let warning = loop {
        let (_, hello) = Client::connect(&daemon);
        if let Some(warning) = hello.status.warning {
            break warning;
        }
        assert!(start.elapsed() < TIMEOUT);
        thread::sleep(Duration::from_millis(50));
    };
    assert!(warning.contains("free in the disk of the log"), "{warning}");
    daemon.stop();
}

#[test]
fn only_listens_to_this_computer() {
    let home = Home::new(1, 100);
    let path = home.0.join("config");
    let config = fs::read_to_string(&path).unwrap().replace("127.0.0.1:0", "0.0.0.0:0");
    fs::write(&path, config).unwrap();
    let error = Daemon::start(path.clone(), &home.0, Place::default()).err().unwrap();
    assert!(error.contains("Refusing to listen on 0.0.0.0:0"), "{error}");
    let daemon = Daemon::start(
        path,
        &home.0,
        Place {
            listen: Some(([0, 0, 0, 0], 0).into()),
            origins: vec!["https://other.example".into()],
        },
    )
    .unwrap();
    // The origin of the place is allowed too
    let from = |origin: &str| post(&daemon, "/logout", &format!("Origin: {origin}\r\n"), "").0;
    assert_eq!((from("https://other.example"), from("https://evil.example")), (204, 403));
    assert!(daemon.address.ip().is_unspecified());
    daemon.stop();
}

#[test]
fn works_from_javascript() {
    if Process::new("node").arg("--version").output().is_err() {
        eprintln!("SKIPPED: node is not installed");
        return;
    }
    let (listener, port) = listener();
    let home = Home::new(port, 1000);
    let (daemon, mut irc, mut client, _) = joined(&home, &listener);
    let latin1: &[u8] = b":op!u@h PRIVMSG #chan :ol\xe1\r\n";
    irc.0.get_mut().write_all(latin1).unwrap();
    irc.send(":op!u@h PRIVMSG #chan :olá 🦀\n");
    client.wait_text("🦀");
    let output = Process::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/client.mjs"))
        .args([format!("ws://{}/ws", daemon.address), daemon.token.clone()])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    daemon.stop();
}
