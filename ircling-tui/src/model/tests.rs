//! The model and the local copy against a real daemon, connected to a scripted IRC server.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use std::{fs, thread};

use irclingd::Daemon;

use super::*;
use crate::config::Config;
use crate::link::{Incoming, Link, Outgoing};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Setup {
    folder: PathBuf,
    daemon: Option<Daemon>,
    irc: BufReader<TcpStream>,
}

impl Setup {
    /// A daemon in `#chan`, with this limit of lines.
    fn new(max_lines: u64) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!("ircling-tui-test-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = serde_json::json!({
            "user": {"nicknames": ["me"], "username": "user", "realname": "Real Name"},
            "servers": [{"name": "Net", "address": "127.0.0.1", "port": listener.local_addr().unwrap().port()}],
            "listen": "127.0.0.1:0",
            "max_lines": max_lines,
        });
        fs::write(folder.join("config"), config.to_string()).unwrap();
        let daemon = Daemon::start(folder.join("config"), &folder, irclingd::Place::default()).unwrap();

        let mut tui = Tui::new(&folder, &daemon, 50);
        let irc = BufReader::new(listener.accept().unwrap().0);
        irc.get_ref().set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut setup = Self {
            folder,
            daemon: Some(daemon),
            irc,
        };
        setup.expect("NICK me");
        setup.expect("USER user 0 * :Real Name");
        setup.send(":srv 001 me :Welcome\n");
        tui.until(|model| model.status.connection == ircling_proto::Connection::Online);
        tui.model.join("chan".into(), None).unwrap();
        tui.flush();
        setup.expect("JOIN #chan");
        setup.send(":me!u@h JOIN #chan\n:srv 353 me = #chan :me @op\n:srv 366 me #chan :End\n");
        setup.expect("MODE #chan");
        // Joining also shows it
        tui.until(|model| model.current().is_some_and(|chat| chat.info.name == "#chan" && chat.members.len() == 2));
        setup
    }

    fn tui(&self, page: u64) -> Tui {
        Tui::new(&self.folder, self.daemon.as_ref().unwrap(), page)
    }

    fn send(&mut self, text: &str) {
        self.irc.get_mut().write_all(text.replace('\n', "\r\n").as_bytes()).unwrap();
    }

    fn say(&mut self, numbers: std::ops::Range<u32>) {
        numbers.for_each(|i| self.send(&format!(":op!u@h PRIVMSG #chan :message {i}\n")));
    }

    #[track_caller]
    fn expect(&mut self, expected: &str) {
        let mut line = String::new();
        self.irc.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), expected);
    }

    /// Changes the local copy behind the back of the interface.
    fn damage(&self, sql: &str) {
        let db = rusqlite::Connection::open(self.folder.join("cache.db")).unwrap();
        assert!(db.execute(sql, []).unwrap() > 0, "{sql}");
    }

    /// The lines of all the conversations in the daemon and in the local copy, which must be the same.
    fn compare(&self) {
        let read = |file: &str, sql: &str| -> Vec<(u64, u64, i64, Vec<u8>)> {
            let db = rusqlite::Connection::open(self.folder.join(file)).unwrap();
            let mut query = db.prepare(sql).unwrap();
            let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).unwrap();
            rows.map(|row| row.unwrap()).collect()
        };
        let daemon = read(
            "log.db",
            "SELECT conversation_id, seq, l.at, coalesce(raw, CAST(line AS BLOB)) FROM conversation_lines c
             JOIN lines l ON l.id = line_id ORDER BY 1, 2",
        );
        let local = read("cache.db", "SELECT conversation, seq, at, bytes FROM lines ORDER BY 1, 2");
        let show = |lines: &[(u64, u64, i64, Vec<u8>)], other: &[(u64, u64, i64, Vec<u8>)]| -> Vec<String> {
            let different = lines.iter().filter(|line| !other.contains(line)).take(10);
            different
                .map(|(id, seq, at, bytes)| format!("{id} {seq} {at} {}", String::from_utf8_lossy(bytes)))
                .collect()
        };
        assert!(
            daemon == local,
            "only in the daemon: {:#?}\nonly here: {:#?}",
            show(&daemon, &local),
            show(&local, &daemon)
        );
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            daemon.stop();
        }
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// The interface without the screen.
struct Tui {
    model: Model,
    link: Link,
    connection: u64,
    /// Lines received in answers about the log
    downloaded: usize,
    /// How many events with lines to lose
    lose: usize,
}

impl Tui {
    fn new(folder: &std::path::Path, daemon: &Daemon, page: u64) -> Self {
        let link = Link::start(Config {
            url: format!("ws://{}/ws", daemon.address),
            token: Some(daemon.token.clone()),
            ..Default::default()
        });
        let mut tui = Self {
            model: Model::new(Cache::open(&folder.join("cache.db")).unwrap(), 7, page),
            link,
            connection: 0,
            downloaded: 0,
            lose: 0,
        };
        tui.until(|model| model.connected);
        tui
    }

    fn flush(&mut self) {
        for request in self.model.requests.drain(..) {
            let connection = self.connection;
            self.link.outgoing.send(Outgoing { connection, request }).unwrap();
        }
    }

    #[track_caller]
    fn until(&mut self, done: impl Fn(&Model) -> bool) {
        let start = Instant::now();
        while !done(&self.model) {
            assert!(start.elapsed() < TIMEOUT, "condition not reached, problem: {:?}", self.model.problem);
            match self.link.incoming.recv_timeout(Duration::from_millis(5)) {
                Ok(Incoming::Greeting { connection, hello }) => {
                    self.connection = connection;
                    self.model.greeted(hello).unwrap();
                }
                Ok(Incoming::Message(Message::Event { event: Event::Lines { .. } })) if self.lose > 0 => self.lose -= 1,
                Ok(Incoming::Message(message)) => {
                    if let Message::Response {
                        response: Response::Log(log) | Response::Sync { log, .. },
                        ..
                    } = &message
                    {
                        self.downloaded += log.lines.len();
                    }
                    self.model.receive(message).unwrap();
                }
                Ok(Incoming::Connecting) => self.model.connecting("test"),
                Ok(Incoming::Lost { reason, retry }) => self.model.lost(reason, retry),
                Err(_) => {}
            }
            self.flush();
        }
    }

    /// Waits for the answers to everything.
    fn settle(&mut self) {
        self.until(|model| {
            let is_updated = model.chats.values().all(|chat| chat.received == chat.info.last);
            model.connected && model.pending.is_empty() && model.requests.is_empty() && is_updated
        });
    }

    /// Goes to the start of the current conversation.
    fn go_to_start(&mut self) {
        while !self.model.current().unwrap().is_complete() {
            self.model.more().unwrap();
            self.flush();
            self.settle();
        }
    }

    fn show(&mut self, name: &str) {
        let id = self.model.chats.values().find(|chat| chat.info.name == name).unwrap().info.id;
        self.model.show(id).unwrap();
        self.flush();
        self.settle();
    }

    fn read_everything(&mut self) {
        for name in ["Net", "#chan"] {
            self.show(name);
            self.go_to_start();
        }
    }

    fn last_text(&self) -> String {
        self.model
            .current()
            .and_then(|chat| chat.lines.last())
            .map(|line| line.text.clone())
            .unwrap_or_default()
    }
}

#[test]
fn follows_the_conversation() {
    let mut setup = Setup::new(1000);
    let mut tui = setup.tui(50);
    tui.settle();
    tui.show("Net");
    setup.say(0..3);
    let chan = tui.model.chats.values().find(|chat| chat.info.name == "#chan").unwrap().info.id;
    tui.until(|model| model.chats[&chan].info.unread == 3);
    tui.show("#chan");
    assert!(tui.last_text().ends_with("message 2"));
    tui.model.seen();
    tui.settle();

    // Another interface already knows that they were read
    let other = setup.tui(50);
    assert_eq!(other.model.chats[&chan].info.unread, 0);
    drop(other);

    tui.model.query("op".into(), Some("hi".into()));
    tui.until(|model| model.current().is_some_and(|chat| chat.info.name == "op" && !chat.lines.is_empty()));
    setup.expect("PRIVMSG op :hi");
    assert_eq!(tui.last_text(), "PRIVMSG op :hi");
    let id = tui.model.current.unwrap();
    tui.model.close(id).unwrap();
    tui.settle();
    assert!(tui.model.list().iter().all(|chat| chat.info.name != "op"));
    setup.send(":op!u@h PRIVMSG me :hello\n");
    tui.until(|model| model.list().iter().any(|chat| chat.info.name == "op" && chat.info.unread == 1));
    tui.settle();
    tui.read_everything();
    setup.compare();
}

#[test]
fn closes_from_a_conversation_down() {
    let setup = Setup::new(1000);
    let mut tui = setup.tui(50);
    tui.settle();
    for nick in ["a", "b", "c"] {
        tui.model.query(nick.into(), None);
        tui.until(|model| model.current().is_some_and(|chat| chat.info.name == nick));
    }
    let names = |model: &Model| model.list().iter().map(|chat| chat.info.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&tui.model), ["Net", "#chan", "a", "b", "c", "System"]);
    tui.show("b");
    let id = tui.model.current.unwrap();
    tui.model.close_below(id).unwrap();
    tui.until(|model| names(model) == ["Net", "#chan", "a", "System"]);
    assert_eq!(tui.model.current().unwrap().info.name, "a");
    // The channels we are in stay
    tui.show("#chan");
    let id = tui.model.current.unwrap();
    tui.model.close_below(id).unwrap();
    tui.until(|model| names(model) == ["Net", "#chan", "System"]);
    assert_eq!(tui.model.current, Some(id));
}

#[test]
fn only_downloads_what_is_missing() {
    let mut setup = Setup::new(1000);
    setup.say(0..600);
    let mut tui = setup.tui(50);
    tui.settle();
    tui.show("#chan");
    tui.until(|model| {
        model
            .current()
            .is_some_and(|chat| chat.lines.last().is_some_and(|line| line.text.ends_with(" 599")))
    });
    tui.read_everything();
    setup.compare();
    drop(tui);

    setup.say(600..610);
    thread::sleep(Duration::from_millis(200));
    let mut tui = setup.tui(50);
    tui.settle();
    tui.show("#chan");
    assert!(tui.last_text().ends_with("message 609"));
    tui.read_everything();
    assert_eq!(tui.downloaded, 10);
    setup.compare();
}

#[test]
fn notices_skipped_numbers() {
    let mut setup = Setup::new(1000);
    let mut tui = setup.tui(50);
    tui.settle();
    tui.show("#chan");
    tui.lose = 1;
    setup.say(0..1);
    let start = Instant::now();
    while tui.lose > 0 {
        assert!(start.elapsed() < TIMEOUT);
        // Any condition that takes one message
        let limit = Instant::now() + Duration::from_millis(20);
        tui.until(|_| Instant::now() > limit);
    }
    setup.say(1..2);
    tui.until(|model| {
        model
            .current()
            .is_some_and(|chat| chat.lines.iter().any(|line| line.text.ends_with("message 0")))
    });
    tui.read_everything();
    setup.compare();
}

#[test]
fn repairs_a_damaged_copy() {
    let mut setup = Setup::new(100);
    setup.say(0..900);
    thread::sleep(Duration::from_millis(300));
    let mut tui = setup.tui(70);
    tui.settle();
    tui.read_everything();
    setup.compare();
    drop(tui);

    let chan = "conversation = (SELECT conversation FROM lines GROUP BY 1 ORDER BY count(*) DESC LIMIT 1)";
    for damage in [
        // In a full block, in the last one, in several places, at the end and at the start
        format!("UPDATE lines SET bytes = 'x' WHERE {chan} AND seq = 300"),
        format!("UPDATE lines SET at = at + 1 WHERE {chan} AND seq = (SELECT max(seq) FROM lines WHERE {chan})"),
        format!("DELETE FROM lines WHERE {chan} AND seq IN (100, 400, 401, 850)"),
        format!("DELETE FROM lines WHERE {chan} AND seq > 700"),
        format!("DELETE FROM lines WHERE {chan} AND seq < 20"),
        // Old enough not to be checked on start
        format!("UPDATE lines SET at = 5 WHERE {chan} AND seq < 200"),
        // Lines that don't exist
        format!("INSERT INTO lines SELECT conversation, seq + 5000, at, direction, complete, sender, bytes FROM lines WHERE {chan}"),
        "DELETE FROM lines".to_string(),
        "UPDATE meta SET value = 'another'".to_string(),
    ] {
        setup.damage(&damage);
        let mut tui = setup.tui(70);
        tui.settle();
        tui.read_everything();
        tui.settle();
        setup.compare();
        drop(tui);
    }
}

#[test]
fn fills_the_gap_after_a_long_absence() {
    let mut setup = Setup::new(100);
    setup.say(0..30);
    thread::sleep(Duration::from_millis(100));
    let mut tui = setup.tui(40);
    tui.settle();
    tui.show("#chan");
    drop(tui);
    setup.say(30..500);
    thread::sleep(Duration::from_millis(200));

    // Only the last 100 come at first, so the copy has two parts
    let mut tui = setup.tui(40);
    tui.settle();
    tui.show("#chan");
    let seqs = |tui: &Tui| tui.model.current().unwrap().lines.iter().map(|line| line.seq).collect::<Vec<_>>();
    assert_eq!(seqs(&tui).len(), 40);
    tui.go_to_start();
    let all = seqs(&tui);
    assert_eq!(all, (1..=all.len() as u64).collect::<Vec<_>>());
    tui.read_everything();
    setup.compare();
}

#[test]
fn comes_back_after_losing_the_daemon() {
    let mut setup = Setup::new(1000);
    let mut tui = setup.tui(50);
    let entry = |tui: &Tui, i: usize| tui.model.log[tui.model.log.len() - i].text.clone();
    tui.settle();
    assert_eq!(tui.model.log[0].text, "Connecting to the daemon at test");
    assert!(entry(&tui, 1).starts_with("Up to date, with "));
    tui.show("#chan");
    tui.model.lost("test".into(), Duration::from_secs(4));
    assert_eq!(entry(&tui, 1), "Lost the connection to the daemon after 0 s: test. Trying again in 4 s");
    tui.model.act(Command::Disconnect);
    assert!(tui.model.requests.is_empty());
    setup.say(0..5);
    // The same port, for the interface to find it again
    let daemon = setup.daemon.take().unwrap();
    let path = setup.folder.join("config");
    let config = fs::read_to_string(&path).unwrap().replace("127.0.0.1:0", &daemon.address.to_string());
    fs::write(&path, config).unwrap();
    thread::sleep(Duration::from_millis(100));
    daemon.stop();
    setup.daemon = Some(Daemon::start(path, &setup.folder, irclingd::Place::default()).unwrap());
    tui.until(|model| {
        model.connected
            && model.pending.is_empty()
            && model
                .current()
                .is_some_and(|chat| chat.lines.iter().any(|line| line.text.ends_with("message 4")))
    });
    assert_eq!(tui.model.current().unwrap().info.name, "#chan");
}

#[test]
fn goes_to_the_start_and_comes_back() {
    let mut setup = Setup::new(1000);
    setup.say(0..300);
    let mut tui = setup.tui(50);
    tui.settle();
    tui.show("#chan");
    tui.until(|model| model.current().unwrap().lines.last().is_some_and(|line| line.text.ends_with("message 299")));
    let seqs = |tui: &Tui| tui.model.current().unwrap().lines.iter().map(|line| line.seq).collect::<Vec<_>>();
    let last = *seqs(&tui).last().unwrap();
    // As if only the end was here
    let id = tui.model.current.unwrap();
    tui.model.cache.replace(id, 1, last - 60, &[]).unwrap();
    tui.show("Net");
    tui.show("#chan");
    assert_eq!(seqs(&tui), (last - 49..=last).collect::<Vec<_>>());
    tui.model.go_to_start().unwrap();
    tui.flush();
    tui.settle();
    assert_eq!(seqs(&tui), (1..=50).collect::<Vec<_>>());
    assert!(!tui.model.current().unwrap().has_end());

    // What arrives is not shown there, nor read
    setup.say(300..301);
    tui.until(|model| model.current().unwrap().info.last == last + 1);
    tui.model.seen();
    tui.settle();
    assert_eq!((seqs(&tui).len(), tui.model.current().unwrap().info.unread > 0), (50, true));

    while !tui.model.current().unwrap().has_end() {
        tui.model.newer().unwrap();
        tui.flush();
        tui.settle();
    }
    assert_eq!(seqs(&tui), (1..=last + 1).collect::<Vec<_>>());
    setup.say(301..302);
    tui.until(|model| model.current().unwrap().lines.last().unwrap().seq == last + 2);

    tui.model.go_to_start().unwrap();
    assert!(tui.model.current().unwrap().has_end(), "everything was already here");
    tui.model.go_to_end().unwrap();
    // Without the daemon, a part is better than nothing
    tui.model.cache.replace(id, 31, 100, &[]).unwrap();
    tui.show("Net");
    tui.show("#chan");
    tui.model.lost("test".into(), Duration::from_secs(1));
    tui.model.go_to_start().unwrap();
    assert_eq!(seqs(&tui), (1..=30).collect::<Vec<_>>());
    tui.model.go_to_end().unwrap();
    assert_eq!(*seqs(&tui).last().unwrap(), last + 2);
}

#[test]
fn comes_back_to_the_same_place() {
    let mut setup = Setup::new(1000);
    setup.say(0..300);
    let mut tui = setup.tui(50);
    tui.settle();
    tui.show("#chan");
    tui.until(|model| model.current().unwrap().lines.last().is_some_and(|line| line.text.ends_with("message 299")));
    let seqs = |tui: &Tui| tui.model.current().unwrap().lines.iter().map(|line| line.seq).collect::<Vec<_>>();
    tui.model.more().unwrap();
    tui.flush();
    tui.settle();
    let before = seqs(&tui);
    let place = Some((before[20], 0, 1));
    tui.model.set_place(place);
    tui.show("Net");
    setup.say(300..400);
    let id = tui.model.chats.values().find(|chat| chat.info.name == "#chan").unwrap().info.id;
    let last = before.last().unwrap() + 100;
    tui.until(|model| model.chats[&id].info.last == last);
    tui.show("#chan");
    let chat = tui.model.current().unwrap();
    assert_eq!((seqs(&tui), chat.place, chat.has_end()), (before.clone(), place, false));

    // At the end, it follows what arrives
    tui.model.go_to_end().unwrap();
    tui.model.set_place(None);
    tui.show("Net");
    setup.say(400..401);
    tui.until(|model| model.chats[&id].info.last == last + 1);
    tui.show("#chan");
    assert_eq!((seqs(&tui).last(), tui.model.current().unwrap().has_end()), (Some(&(last + 1)), true));

    // If our copy was lost, there is nowhere to go back to
    tui.model.set_place(place);
    tui.show("Net");
    tui.model.cache.replace(id, 1, last - 10, &[]).unwrap();
    tui.model.chats.get_mut(&id).unwrap().until = Some(before[20]);
    tui.show("#chan");
    let chat = tui.model.current().unwrap();
    assert_eq!((chat.place, chat.has_end(), chat.lines.is_empty()), (None, true, false));
}
