//! The client against a scripted server on the loopback interface.

use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};

use rustls::crypto::aws_lc_rs;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};

use super::*;

const TIMEOUT: Duration = Duration::from_secs(5);

trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

struct Server {
    reader: BufReader<Box<dyn ReadWrite>>,
}

impl Server {
    fn send(&mut self, text: &str) {
        self.reader.get_mut().write_all(text.replace('\n', "\r\n").as_bytes()).unwrap();
    }

    /// Next line from the client, which is polled meanwhile.
    fn expect(&mut self, client: &mut Client, expected: &str) {
        let mut line = String::new();
        let start = Instant::now();
        while !line.ends_with('\n') {
            assert!(start.elapsed() < TIMEOUT, "expected {expected:?}, got {line:?}");
            let events = client.poll();
            client.events = events;
            match self.reader.read_line(&mut line) {
                Ok(0) => panic!("closed while waiting for {expected:?}"),
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => panic!("{e}"),
            }
        }
        assert_eq!(line.trim_end(), expected);
    }
}

fn new_client(alternatives: &[&str]) -> Client {
    let info = UserInfo::new("me".into(), "user".into(), "Real Name".into()).unwrap();
    Client::new(info, alternatives.iter().map(|s| s.to_string()).collect())
}

/// Connects without expecting anything.
fn accept(client: &mut Client) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    client.connect("127.0.0.1", listener.local_addr().unwrap().port()).unwrap();
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
    Server {
        reader: BufReader::new(Box::new(stream)),
    }
}

fn connect(client: &mut Client) -> Server {
    let mut server = accept(client);
    server.expect(client, "NICK me");
    server.expect(client, "USER user 0 * :Real Name");
    server
}

/// Polls until the condition holds and returns all events.
#[track_caller]
fn poll_until(client: &mut Client, done: impl Fn(&Client, &[Event]) -> bool) -> Vec<Event> {
    poll_both_until(client, None, done)
}

/// Also polls another client, whose lines may be waiting for the flood control.
#[track_caller]
fn poll_both_until(client: &mut Client, mut other: Option<&mut Client>, done: impl Fn(&Client, &[Event]) -> bool) -> Vec<Event> {
    let start = Instant::now();
    let mut events = Vec::new();
    loop {
        events.extend(client.poll());
        if let Some(other) = &mut other {
            other.poll();
        }
        if done(client, &events) {
            return events;
        }
        assert!(start.elapsed() < TIMEOUT, "condition not reached, events: {events:#?}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn joined() -> (Client, Server) {
    let mut client = new_client(&[]);
    let mut server = connect(&mut client);
    client.join("chan").unwrap(); // waits for the registration
    server.send(":srv 001 me :Welcome\n:srv 005 me PREFIX=(ov)@+ CHANTYPES=# :are supported\n");
    server.expect(&mut client, "JOIN #chan");
    server.send(":me!~user@my.host JOIN #chan\n:srv 332 me #chan :The topic\n");
    server.send(":srv 353 me = #chan :me @Op\n:srv 353 me = #chan :+other\n:srv 366 me #chan :End\n");
    server.expect(&mut client, "MODE #chan");
    server.send(":srv 324 me #chan +ntk key\n");
    poll_until(&mut client, |c, _| c.channel("#chan").is_some_and(|c| c.modes.len() == 3));
    (client, server)
}

#[test]
fn tracks_a_channel() {
    let (mut client, mut server) = joined();
    let channel = client.channel("#CHAN").unwrap();
    assert_eq!(channel.topic, "The topic");
    assert_eq!(channel.members().map(|m| m.nick.as_str()).collect::<Vec<_>>(), ["me", "Op", "other"]);
    assert_eq!(client.user_host.as_deref(), Some("~user@my.host"));

    server.send(":new!u@h JOIN #chan\n:Op!u@h MODE #chan +v new\n:Op!u@h NICK Boss\n:other!u@h QUIT :bye\n:Boss!u@h TOPIC #chan :Other\n");
    let events = poll_until(&mut client, |c, _| c.channel("#chan").unwrap().topic == "Other");
    let channel = client.channel("#chan").unwrap();
    assert_eq!(
        channel.members().map(|m| (m.nick.as_str(), m.modes.as_str())).collect::<Vec<_>>(),
        [("Boss", "o"), ("me", ""), ("new", "v")]
    );
    assert!(events
        .iter()
        .any(|e| matches!(e, Event::Message { message: ServerMessage::Quit { .. }, channels } if channels == &["#chan"])));

    server.send(":Boss!u@h KICK #chan me :out\n");
    poll_until(&mut client, |c, _| c.channels().count() == 0);
}

#[test]
fn follows_our_own_nick() {
    let (mut client, mut server) = joined();
    client.change_nick("you").unwrap();
    server.expect(&mut client, "NICK you");
    assert_eq!(client.nick(), "me");
    server.send(":me!u@h NICK :you\n");
    poll_until(&mut client, |c, _| c.nick() == "you");
    server.send(":you!u@h PART #chan\n");
    poll_until(&mut client, |c, _| c.channels().count() == 0);
}

#[test]
fn tries_other_nicks() {
    let mut client = new_client(&["second"]);
    let mut server = connect(&mut client);
    server.send(":srv 433 * me :In use\n");
    server.expect(&mut client, "NICK second");
    server.send(":srv 433 * second :In use\n");
    server.expect(&mut client, "NICK me1");
    server.send(":srv 001 me1 :Welcome\n");
    let events = poll_until(&mut client, |c, _| c.is_registered());
    assert!(events.contains(&Event::Registered { nick: "me1".into() }));
}

#[test]
fn answers_ping_and_ctcp() {
    let mut client = new_client(&[]);
    let mut server = connect(&mut client);
    server.send("PING :before registration\n");
    server.expect(&mut client, "PONG :before registration");
    server.send(":srv 001 me :Welcome\n:a!u@h PRIVMSG me :\x01PING 123\x01\n");
    server.expect(&mut client, "NOTICE a :\x01PING 123\x01");
}

#[test]
fn sends_and_echoes_messages() {
    let (mut client, mut server) = joined();
    client.send_message("#chan", "one\ntwo").unwrap();
    client.send_action("#chan", "waves").unwrap();
    let events = client.poll();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].to_string(), "[#chan] <me> one");
    assert!(matches!(&events[2], Event::Message { message: ServerMessage::Action { .. }, channels } if channels == &["#chan"]));
    server.expect(&mut client, "PRIVMSG #chan :one");
    server.expect(&mut client, "PRIVMSG #chan :two");
    server.expect(&mut client, "PRIVMSG #chan :\x01ACTION waves\x01");
}

#[test]
fn holds_a_flood() {
    let mut client = new_client(&[]);
    let mut server = connect(&mut client);
    server.send(":srv 001 me :Welcome\n");
    poll_until(&mut client, |c, _| c.is_registered());
    (0..8).for_each(|i| client.send_message("a", &i.to_string()).unwrap());
    client.poll();
    assert_eq!(client.queue.len(), 3);
}

#[test]
fn reports_the_end_of_the_connection() {
    let (mut client, mut server) = joined();
    server.send("ERROR :Closing link\n");
    drop(server);
    let events = poll_until(&mut client, |c, _| !c.is_connected());
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Message {
            message: ServerMessage::Error { .. },
            ..
        }
    )));
    assert!(matches!(events.last(), Some(Event::Disconnected { .. })));
    assert_eq!(client.channels().count(), 0);
    assert_eq!(client.join("chan"), Err(ClientError::NotConnected));
    connect(&mut client); // can be used again
}

#[test]
fn reports_a_refused_connection() {
    // Not a port that was just released, since another test may get it
    let port = 1;
    let mut client = new_client(&[]);
    client.connect("127.0.0.1", port).unwrap();
    assert_eq!(client.connect("127.0.0.1", port), Err(ClientError::AlreadyConnected));
    poll_until(&mut client, |_, events| matches!(events.last(), Some(Event::Disconnected { .. })));
}

#[test]
fn quits_when_dropped() {
    let (client, mut server) = joined();
    drop(client);
    let mut line = String::new();
    server.reader.read_line(&mut line).unwrap();
    assert_eq!(line, "QUIT\r\n");
}

#[test]
fn refuses_line_breaks_in_commands() {
    let (mut client, _server) = joined();
    assert!(client.join("a\r\nQUIT").is_err());
    assert!(client.set_topic("#chan", "a\nQUIT").is_err());
    assert!(client.send_message("a b", "text").is_err());
}

#[test]
fn splits_long_texts() {
    assert_eq!(split_text("hello big world", 9), ["hello", "big world"]);
    assert_eq!(split_text("ááá", 3), ["á", "á", "á"]);
    assert_eq!(split_text("á", 1), ["á"]);
    assert!(split_text("", 10).is_empty());
}

#[test]
fn decodes_latin1() {
    assert_eq!(decode(b"ol\xe1"), "olá");
    assert_eq!(decode("olá".as_bytes()), "olá");
}

/// Two clients on a real server: `CRUST_TEST_SERVER=host:port cargo test real_server -- --ignored`
#[test]
#[ignore]
fn real_server() {
    let addr = std::env::var("CRUST_TEST_SERVER").expect("CRUST_TEST_SERVER not set");
    let (host, port) = addr.split_once(':').unwrap();
    let port = port.parse().unwrap();
    let mut a = new_client(&[]);
    let mut b = new_client(&["crustb"]);

    a.connect(host, port).unwrap();
    poll_until(&mut a, |c, _| c.is_registered());
    a.join("crust-test").unwrap();
    poll_until(&mut a, |c, _| c.channel("#crust-test").is_some_and(|c| !c.modes.is_empty()));

    b.connect(host, port).unwrap();
    poll_until(&mut b, |c, _| c.is_registered());
    assert_eq!(b.nick(), "crustb");
    b.join("#crust-test").unwrap();
    poll_until(&mut b, |c, _| c.channel("#crust-test").is_some_and(|c| c.members().count() == 2));

    // Long enough to be split, and nothing may be cut on the way
    let text = "palavrão ".repeat(100);
    a.send_message("#crust-test", &text).unwrap();
    let received = |events: &[Event]| {
        let parts = events.iter().filter_map(|e| match e {
            Event::Message {
                message: ServerMessage::PrivMsg { message, .. },
                ..
            } => Some(message.trim()),
            _ => None,
        });
        parts.collect::<Vec<_>>().join(" ")
    };
    poll_both_until(&mut b, Some(&mut a), |_, events| received(events) == text.trim());

    a.set_mode("#crust-test", "+v", &["crustb"]).unwrap();
    poll_both_until(&mut b, Some(&mut a), |c, _| {
        c.channel("#crust-test").unwrap().member(c.features(), "crustb").unwrap().modes == "v"
    });

    a.quit("done").unwrap();
    poll_until(&mut a, |c, _| !c.is_connected());
    poll_until(&mut b, |c, _| c.channel("#crust-test").unwrap().members().count() == 1);
}

/// Client and server configurations with a new certificate for `localhost`, trusted by the client.
fn tls_configs() -> (Arc<ClientConfig>, Arc<ServerConfig>) {
    let certified = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certified.cert.der().clone()).unwrap();
    let key = PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der());
    let server = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key.into())
        .unwrap();
    (stream::config_with_roots(roots).unwrap(), Arc::new(server))
}

/// Serves one TLS connection on a thread, ignoring the content, and returns the port.
fn serve_tls(config: Arc<ServerConfig>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        let mut tls = StreamOwned::new(ServerConnection::new(config).unwrap(), tcp);
        let _ = io::copy(&mut tls, &mut io::sink());
    });
    port
}

#[track_caller]
fn expect_tls_failure(client: &mut Client, host: &str, port: u16, expected: &str) {
    client.connect_tls(host, port).unwrap();
    let events = poll_until(client, |_, events| matches!(events.last(), Some(Event::Disconnected { .. })));
    let reason = events.last().unwrap().to_string();
    assert!(reason.contains(expected), "{reason}");
}

/// Connects with TLS, without expecting anything.
fn accept_tls(client: &mut Client) -> Server {
    let (client_config, server_config) = tls_configs();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    client.set_tls_config(Some(client_config));
    client.connect_tls("localhost", listener.local_addr().unwrap().port()).unwrap();
    let (tcp, _) = listener.accept().unwrap();
    tcp.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
    let tls = StreamOwned::new(ServerConnection::new(server_config).unwrap(), tcp);
    Server {
        reader: BufReader::new(Box::new(tls)),
    }
}

#[test]
fn talks_over_tls() {
    let mut client = new_client(&[]);
    let mut server = accept_tls(&mut client);
    server.expect(&mut client, "NICK me");
    server.expect(&mut client, "USER user 0 * :Real Name");
    assert!(client.is_tls());

    // More than a TLS record and than one read
    let motd = format!(":srv 372 me :{}\n", "x".repeat(400)).repeat(100);
    server.send(&format!(":srv 001 me :Welcome\n{motd}"));
    poll_until(&mut client, |_, events| {
        events.iter().filter(|e| e.to_string().starts_with("xxx")).count() == 100
    });
    client.send_message("a", "secret").unwrap();
    server.expect(&mut client, "PRIVMSG a :secret");

    // Closing without the TLS goodbye is not an error
    drop(server);
    let events = poll_until(&mut client, |c, _| !c.is_connected());
    assert_eq!(events.last().unwrap().to_string(), "Disconnected: Connection closed by the server");
}

#[test]
fn refuses_an_untrusted_certificate() {
    let (_, server_config) = tls_configs();
    let port = serve_tls(server_config);
    // Default configuration: the authorities of the system
    expect_tls_failure(&mut new_client(&[]), "localhost", port, "certificate");
}

#[test]
fn refuses_a_certificate_for_another_host() {
    let (client_config, server_config) = tls_configs();
    let port = serve_tls(server_config);
    let mut client = new_client(&[]);
    client.set_tls_config(Some(client_config));
    expect_tls_failure(&mut client, "127.0.0.1", port, "certificate");
}

#[test]
fn reports_a_server_without_tls() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || listener.accept().unwrap().0.write_all(b"NOTICE * :Looking up your hostname\r\n"));
    expect_tls_failure(&mut new_client(&[]), "localhost", port, "TLS handshake failed");
    assert!(new_client(&[]).connect_tls("not a host", 1).is_err());
}

/// Only the handshake, nothing is sent: `CRUST_TEST_TLS_HOST=irc.libera.chat cargo test system_authorities -- --ignored`
#[test]
#[ignore]
fn system_authorities() {
    let host = std::env::var("CRUST_TEST_TLS_HOST").expect("CRUST_TEST_TLS_HOST not set");
    let name = ServerName::try_from(host.clone()).unwrap();
    assert!(Stream::open_tls((host, 6697), name, None).unwrap().is_tls());
}

fn auth(method: AuthMethod) -> Auth {
    Auth {
        method,
        account: "fishking".into(),
        password: "ZZZZZZZZZZ".into(),
    }
}

/// A client that offered SASL, up to the point where the server lists its capabilities.
fn connect_sasl() -> (Client, Server) {
    let mut client = new_client(&[]);
    client.add_auth("LocalHost", auth(AuthMethod::Sasl)).unwrap();
    let mut server = accept_tls(&mut client);
    server.expect(&mut client, "CAP LS 302");
    server.expect(&mut client, "NICK me");
    server.expect(&mut client, "USER user 0 * :Real Name");
    (client, server)
}

#[track_caller]
fn expect_auth_failure(client: &mut Client, expected: &str) {
    poll_until(client, |_, events| {
        events.iter().any(|e| matches!(e, Event::AuthFailed { reason } if reason.contains(expected)))
    });
}

#[test]
fn logs_in_with_sasl() {
    let (mut client, mut server) = connect_sasl();
    server.send(":srv CAP * LS * :multi-prefix sasl=EXTERNAL,PLAIN\n:srv CAP * LS :server-time\n");
    server.expect(&mut client, "CAP REQ :sasl");
    server.send(":srv CAP me ACK :sasl\n");
    server.expect(&mut client, "AUTHENTICATE PLAIN");
    server.send("AUTHENTICATE +\n");
    server.expect(&mut client, "AUTHENTICATE AGZpc2hraW5nAFpaWlpaWlpaWlo=");
    server.send(":srv 900 me me!u@h fishking :You are now logged in\n:srv 903 me :SASL authentication successful\n");
    server.expect(&mut client, "CAP END");
    server.send(":srv 001 me :Welcome\n");
    let events = poll_until(&mut client, |c, _| c.is_registered());
    assert!(events.contains(&Event::Authenticated { account: "fishking".into() }));
}

#[test]
fn goes_on_when_sasl_fails() {
    let (mut client, mut server) = connect_sasl();
    server.send(":srv CAP * LS :sasl\n");
    server.expect(&mut client, "CAP REQ :sasl");
    server.send(":srv CAP me ACK :sasl\n");
    server.expect(&mut client, "AUTHENTICATE PLAIN");
    server.send(":srv 904 me :SASL authentication failed\n");
    server.expect(&mut client, "CAP END");
    client.join("chan").unwrap();
    server.send(":srv 001 me :Welcome\n");
    server.expect(&mut client, "JOIN #chan");

    let (mut client, mut server) = connect_sasl();
    server.send(":srv CAP * LS :sasl=EXTERNAL\n");
    server.expect(&mut client, "CAP END");

    // A server so old that it ignores CAP
    let (mut client, mut server) = connect_sasl();
    server.send(":srv 421 me CAP :Unknown command\n:srv 001 me :Welcome\n");
    expect_auth_failure(&mut client, "doesn't support SASL");
}

#[test]
fn does_not_send_the_password_without_tls() {
    let mut client = new_client(&[]);
    client.add_auth("127.0.0.1", auth(AuthMethod::Sasl)).unwrap();
    connect(&mut client); // expects NICK as the first line
    expect_auth_failure(&mut client, "needs TLS");
}

fn connect_q() -> (Client, Server) {
    let mut client = new_client(&[]);
    client.add_auth("127.0.0.1", auth(AuthMethod::Q)).unwrap();
    let mut server = connect(&mut client);
    client.join("chan").unwrap();
    server.send(":srv 001 me :Welcome\n");
    server.expect(&mut client, "PRIVMSG Q@CServe.quakenet.org :CHALLENGE");
    (client, server)
}

const Q: &str = ":Q!TheQBot@CServe.quakenet.org NOTICE me";
const CHALLENGE: &str = "CHALLENGE 12345678901234567890123456789012 HMAC-MD5 HMAC-SHA-1 HMAC-SHA-256 LEGACY-MD5";
const Q_ANSWER: &str = "PRIVMSG Q@CServe.quakenet.org :CHALLENGEAUTH fishking 504056d53b2fc4fd783dc4f086dabc59f845d201e650b96dfa95dacc8cac2892 HMAC-SHA-256";

#[test]
fn logs_in_with_q_before_joining() {
    let (mut client, mut server) = connect_q();
    // An impostor gets no answer
    server.send(&format!(":Q!TheQBot@evil.example NOTICE me :CHALLENGE 666 HMAC-SHA-256\n{Q} :{CHALLENGE}\n"));
    server.expect(&mut client, Q_ANSWER);
    assert_eq!(client.queue.len(), 1);
    server.send(&format!("{Q} :You are now logged in as FishKing.\n"));
    server.expect(&mut client, "JOIN #chan");
    assert!(client.poll().contains(&Event::Authenticated { account: "fishking".into() }));
}

#[test]
fn joins_even_if_q_refuses() {
    let (mut client, mut server) = connect_q();
    server.send(&format!("{Q} :{CHALLENGE}\n"));
    server.expect(&mut client, Q_ANSWER);
    server.send(&format!("{Q} :Username or password incorrect.\n"));
    server.expect(&mut client, "JOIN #chan");
    expect_auth_failure(&mut client, "incorrect");
}

#[test]
fn joins_even_if_q_is_away() {
    let (mut client, mut server) = connect_q();
    client.login.as_mut().unwrap().1 -= LOGIN_TIMEOUT;
    server.expect(&mut client, "JOIN #chan");
    expect_auth_failure(&mut client, "No answer");
}

/// Registers an account with NickServ on Ergo and logs in by SASL. The server must use a certificate for
/// `localhost`, given as DER: `CRUST_TEST_ERGO_TLS=port CRUST_TEST_CERT=file cargo test real_sasl -- --ignored`
#[test]
#[ignore]
fn real_sasl() {
    let port = std::env::var("CRUST_TEST_ERGO_TLS").expect("CRUST_TEST_ERGO_TLS not set").parse().unwrap();
    let certificate = std::fs::read(std::env::var("CRUST_TEST_CERT").expect("CRUST_TEST_CERT not set")).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certificate.into()).unwrap();
    let config = stream::config_with_roots(roots).unwrap();
    let mut client = new_client(&[]);
    client.set_tls_config(Some(config));

    // The nick becomes the account
    let info = UserInfo::new("fishking".into(), "user".into(), "Real Name".into()).unwrap();
    let mut owner = Client::new(info, vec![]);
    owner.set_tls_config(client.tls_config.clone());
    owner.connect_tls("localhost", port).unwrap();
    poll_until(&mut owner, |c, _| c.is_registered());
    owner.send_message("NickServ", "REGISTER ZZZZZZZZZZ").unwrap();
    poll_until(&mut owner, |_, events| events.iter().any(|e| e.to_string().contains("Account created")));

    client.add_auth("localhost", auth(AuthMethod::Sasl)).unwrap();
    client.connect_tls("localhost", port).unwrap();
    let events = poll_until(&mut client, |c, _| c.is_registered());
    assert!(events.contains(&Event::Authenticated { account: "fishking".into() }), "{events:#?}");
    client.quit("").unwrap();
    poll_until(&mut client, |c, _| !c.is_connected());

    let wrong = Auth {
        password: "wrong".into(),
        ..auth(AuthMethod::Sasl)
    };
    client.add_auth("localhost", wrong).unwrap();
    client.connect_tls("localhost", port).unwrap();
    let events = poll_until(&mut client, |c, _| c.is_registered());
    assert!(events.iter().any(|e| matches!(e, Event::AuthFailed { .. })), "{events:#?}");
}

fn temp_folder(name: &str) -> std::path::PathBuf {
    let folder = std::env::temp_dir().join(format!("crust-test-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

#[test]
fn logs_all_the_traffic() {
    let folder = temp_folder("log");
    let path = folder.join("log.db");
    let mut client = new_client(&[]);
    client.set_log(Log::open(&path).unwrap());
    client.set_password(Some("secret".into())).unwrap();
    let mut server = accept(&mut client);
    server.expect(&mut client, "PASS :secret");
    server.expect(&mut client, "NICK me");
    server.expect(&mut client, "USER user 0 * :Real Name");
    client.set_password(None).unwrap();
    server.send("PING :1\n\n:srv CAP * LS :x\n:broken\n:srv 001 me :Welcome\n:a!u@h PRIVMSG me :hi\nunfinished");
    server.expect(&mut client, "PONG :1");
    client.send_message("friend", "hello").unwrap();
    client.send_message("NickServ", "IDENTIFY secret").unwrap();
    server.expect(&mut client, "PRIVMSG friend :hello");
    server.expect(&mut client, "PRIVMSG NickServ :IDENTIFY secret");
    drop(server);
    poll_until(&mut client, |c, _| !c.is_connected());

    // The same file again, now closed by us
    let mut server = connect(&mut client);
    server.send("NOTICE * :again\n");
    poll_until(&mut client, |_, events| events.iter().any(|e| e.to_string().contains("again")));
    drop(client);

    // Opening an existing log keeps what it has
    drop(Log::open(&path).unwrap());
    let db = rusqlite::Connection::open(&path).unwrap();
    let mut query = db
        .prepare("SELECT connection_id, line, complete FROM lines WHERE direction = 'in' ORDER BY id")
        .unwrap();
    let rows: Vec<(i64, String, bool)> = query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    let mut query = db
        .prepare("SELECT line, nick FROM lines WHERE direction = 'out' AND connection_id = 1 ORDER BY id")
        .unwrap();
    let sent: Vec<(String, String)> = query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    let last: String = db.query_row("SELECT line FROM lines ORDER BY id DESC LIMIT 1", [], |row| row.get(0)).unwrap();
    let mut query = db
        .prepare("SELECT reason FROM connections WHERE disconnected_at >= connected_at ORDER BY id")
        .unwrap();
    let reasons: Vec<String> = query.query_map([], |row| row.get(0)).unwrap().map(|row| row.unwrap()).collect();
    std::fs::remove_dir_all(&folder).unwrap();

    let expected = [
        (1, "PING :1", true),
        (1, "", true),
        (1, ":srv CAP * LS :x", true),
        (1, ":broken", true),
        (1, ":srv 001 me :Welcome", true),
        (1, ":a!u@h PRIVMSG me :hi", true),
        (1, "unfinished", false),
        (2, "NOTICE * :again", true),
    ];
    assert_eq!(rows, expected.map(|(id, line, complete)| (id, line.to_string(), complete)));
    let expected = [
        "PASS ***",
        "NICK me",
        "USER user 0 * :Real Name",
        "PONG :1",
        "PRIVMSG friend :hello",
        "PRIVMSG NickServ :IDENTIFY ***",
    ];
    assert_eq!(sent, expected.map(|line| (line.to_string(), "me".to_string())));
    assert_eq!(last, "QUIT");
    assert_eq!(reasons, ["Connection closed by the server", "Client closed"]);
}

#[test]
fn keeps_working_when_the_log_fails() {
    let folder = temp_folder("badlog");
    let path = folder.join("log.db");
    let mut client = new_client(&[]);
    client.set_log(Log::open(&path).unwrap());
    let mut server = connect(&mut client);
    rusqlite::Connection::open(&path).unwrap().execute_batch("DROP TABLE lines").unwrap();
    server.send("NOTICE * :one\n");
    let mut events = poll_until(&mut client, |_, events| events.iter().any(|e| e.to_string().contains("one")));
    // Having nothing to write is not a success
    client.poll();
    server.send("NOTICE * :two\n");
    events.extend(poll_until(&mut client, |_, events| events.iter().any(|e| e.to_string().contains("two"))));
    assert_eq!(events.iter().filter(|e| matches!(e, Event::LogFailed { .. })).count(), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}
