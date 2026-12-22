//! The client against a scripted server on the loopback interface.

use std::io::{BufRead, BufReader};
use std::net::TcpListener;

use super::*;

const TIMEOUT: Duration = Duration::from_secs(5);

struct Server {
    reader: BufReader<TcpStream>,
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

fn connect(client: &mut Client) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    client.connect(listener.local_addr().unwrap()).unwrap();
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
    let mut server = Server {
        reader: BufReader::new(stream),
    };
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
    let addr = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let mut client = new_client(&[]);
    client.connect(addr).unwrap();
    assert_eq!(client.connect(addr), Err(ClientError::AlreadyConnected));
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
    let mut a = new_client(&[]);
    let mut b = new_client(&["crustb"]);

    a.connect(addr.clone()).unwrap();
    poll_until(&mut a, |c, _| c.is_registered());
    a.join("crust-test").unwrap();
    poll_until(&mut a, |c, _| c.channel("#crust-test").is_some_and(|c| !c.modes.is_empty()));

    b.connect(addr).unwrap();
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
