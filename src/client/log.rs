//! Records all the traffic with the servers in a SQLite database, except for passwords.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, Result};

use crate::client::decode;
use crate::client::message::RawMessage;

const VERSION: i64 = 1;

/// Times are in milliseconds since 1970, in UTC.
const SCHEMA: &str = "
CREATE TABLE connections (
    id INTEGER PRIMARY KEY,
    host TEXT NOT NULL,
    port INTEGER NOT NULL,
    tls INTEGER NOT NULL,
    connected_at INTEGER NOT NULL,
    disconnected_at INTEGER,   -- NULL if open, or if the program was killed
    reason TEXT
);
CREATE TABLE lines (
    id INTEGER PRIMARY KEY,
    connection_id INTEGER NOT NULL REFERENCES connections (id),
    at INTEGER NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('in', 'out')),
    line TEXT NOT NULL,        -- without the line terminator, and with *** in place of passwords we sent
    raw BLOB,                  -- the original bytes, only if they are not the same as in line
    complete INTEGER NOT NULL, -- 0 if the connection ended in the middle of the line
    -- Parsed from the line, NULL if absent or malformed
    nick TEXT,                 -- or the name of the server. In what we sent, our nick.
    user TEXT,
    host TEXT,
    command TEXT,
    params TEXT                -- JSON array
);
CREATE INDEX lines_by_connection ON lines (connection_id);
";

/// A line as it was on the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Without the line terminator
    pub bytes: Vec<u8>,
    pub complete: bool,
}

pub struct Log {
    db: Connection,
    /// Row of the current connection
    connection_id: Option<i64>,
}

impl Log {
    /// Opens the database, creating it if needed.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::prepare(Connection::open(path)?)
    }

    fn prepare(mut db: Connection) -> Result<Self> {
        // Another instance may be writing. Short, because the interface waits for it.
        db.busy_timeout(Duration::from_secs(1))?;
        // Doesn't wait for the disk on every write. A power failure may lose the last lines, but not
        // corrupt the file.
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "foreign_keys", true)?;

        let transaction = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        match transaction.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))? {
            0 => {
                transaction.execute_batch(SCHEMA)?;
                transaction.pragma_update(None, "user_version", VERSION)?;
            }
            VERSION => {}
            version => {
                let message = format!("unknown log version {version}");
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                    Some(message),
                ));
            }
        }
        transaction.commit()?;
        Ok(Self { db, connection_id: None })
    }

    pub fn connected(&mut self, host: &str, port: u16, tls: bool) -> Result<()> {
        self.connection_id = None;
        self.db.execute(
            "INSERT INTO connections (host, port, tls, connected_at) VALUES (?, ?, ?, ?)",
            params![host, port, tls, now()],
        )?;
        self.connection_id = Some(self.db.last_insert_rowid());
        Ok(())
    }

    pub fn disconnected(&mut self, reason: &str) -> Result<()> {
        if let Some(id) = self.connection_id.take() {
            self.db.execute(
                "UPDATE connections SET disconnected_at = ?, reason = ? WHERE id = ?",
                params![now(), reason, id],
            )?;
        }
        Ok(())
    }

    pub fn received(&mut self, lines: &[Line]) -> Result<()> {
        self.write(lines, None)
    }

    /// `nick` is ours, since the lines we send don't have it.
    pub fn sent(&mut self, nick: &str, lines: &[String]) -> Result<()> {
        let lines: Vec<Line> = lines
            .iter()
            .map(|line| Line {
                bytes: hide_passwords(line).into_bytes(),
                complete: true,
            })
            .collect();
        self.write(&lines, Some(nick))
    }

    /// Writes all the lines, or none if it fails. They were sent by us if there is a `sender`.
    fn write(&mut self, lines: &[Line], sender: Option<&str>) -> Result<()> {
        let Some(connection_id) = self.connection_id else { return Ok(()) };
        if lines.is_empty() {
            return Ok(());
        }
        let at = now();
        let direction = if sender.is_some() { "out" } else { "in" };
        let transaction = self.db.transaction()?;
        {
            let mut insert = transaction.prepare_cached(
                "INSERT INTO lines (connection_id, at, direction, line, raw, complete, nick, user, host, command, params)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )?;
            for Line { bytes, complete } in lines {
                let line = decode(bytes);
                // Many SQLite functions stop at a NUL, so keep the bytes in that case too
                let raw = (line.as_bytes() != bytes.as_slice() || bytes.contains(&0)).then_some(bytes);
                let message = RawMessage::parse(&line);
                let source = message.as_ref().and_then(|m| m.source.as_ref());
                insert.execute(params![
                    connection_id,
                    at,
                    direction,
                    line,
                    raw,
                    complete,
                    source.map(|s| s.nick.as_str()).or(sender),
                    source.and_then(|s| s.user.as_ref()),
                    source.and_then(|s| s.host.as_ref()),
                    message.as_ref().map(|m| &m.command),
                    message.as_ref().map(|m| serde_json::json!(m.params).to_string()),
                ])?;
            }
        }
        transaction.commit()
    }
}

/// Services that take passwords in messages, and their commands that do.
const SERVICES: [&str; 8] = ["NICKSERV", "NS", "CHANSERV", "CS", "USERSERV", "AUTHSERV", "Q", "X"];
const PASSWORD_COMMANDS: [&str; 17] = [
    "IDENTIFY",
    "ID",
    "LOGIN",
    "AUTH",
    "REGISTER",
    "GHOST",
    "RECOVER",
    "REGAIN",
    "RELEASE",
    "GROUP",
    "DROP",
    "SET",
    "PASSWD",
    "NEWPASS",
    "SETPASS",
    "RESETPASS",
    "VERIFY",
];

/// Replaces what may be a password in a line we send with `***`.
fn hide_passwords(line: &str) -> String {
    let Some(message) = RawMessage::parse(line) else { return line.to_string() };
    let params: Vec<&str> = message.params.iter().map(String::as_str).collect();
    let is_service = |name: &str| {
        let name = name.split('@').next().unwrap_or_default().to_ascii_uppercase();
        SERVICES.contains(&name.as_str())
    };
    // What comes after a command that takes passwords, if it is one
    let service_text = |text: &str| {
        let command = text.split_whitespace().next()?;
        let secret = PASSWORD_COMMANDS.contains(&command.to_ascii_uppercase().as_str());
        (secret && text.trim() != command).then(|| format!("{command} ***"))
    };

    let command = &message.command;
    let hidden = match (command.as_str(), params.as_slice()) {
        ("PASS", _) => Some("PASS ***".to_string()),
        ("OPER", [name, ..]) => Some(format!("OPER {name} ***")),
        ("AUTHENTICATE", [data]) if !["PLAIN", "+", "*"].contains(data) => Some("AUTHENTICATE ***".to_string()),
        ("PRIVMSG" | "NOTICE" | "SQUERY", [dest, text, ..]) if dest.split(',').any(is_service) => {
            service_text(text).map(|text| format!("{command} {dest} :{text}"))
        }
        // The services as commands, as in NICKSERV IDENTIFY <password>
        (service, params) if is_service(service) => service_text(&params.join(" ")).map(|text| format!("{command} {text}")),
        _ => None,
    };
    hidden.unwrap_or_else(|| line.to_string())
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(bytes: &[u8]) -> Line {
        Line {
            bytes: bytes.to_vec(),
            complete: true,
        }
    }

    #[test]
    fn keeps_the_original_bytes() {
        let mut log = Log::prepare(Connection::open_in_memory().unwrap()).unwrap();
        log.connected("host", 6667, false).unwrap();
        let lines: [&[u8]; 5] = [b":a!u@h PRIVMSG #c :ol\xe1", "olá".as_bytes(), b"a\0b", b"", b":broken"];
        log.received(&lines.map(line)).unwrap();

        let mut query = log.db.prepare("SELECT line, raw, command, params FROM lines ORDER BY id").unwrap();
        let rows: Vec<(String, Option<Vec<u8>>, Option<String>, Option<String>)> = query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (row, original) in rows.iter().zip(lines) {
            assert_eq!(row.1.as_deref().unwrap_or(row.0.as_bytes()), original);
        }
        assert_eq!(rows[0].0, ":a!u@h PRIVMSG #c :olá");
        assert_eq!(rows[0].2.as_deref(), Some("PRIVMSG"));
        assert_eq!(rows[0].3.as_deref(), Some(r##"["#c","olá"]"##));
        assert_eq!(rows[1].1, None);
        assert_eq!((&rows[4].0, &rows[4].2), (&":broken".to_string(), &None));
    }

    #[test]
    fn hides_only_passwords() {
        for (line, expected) in [
            ("PASS :secret", "PASS ***"),
            ("OPER me secret", "OPER me ***"),
            ("AUTHENTICATE AGEAc2VjcmV0", "AUTHENTICATE ***"),
            ("PRIVMSG NickServ :identify me secret", "PRIVMSG NickServ :identify ***"),
            ("PRIVMSG Q@CServe.quakenet.org :AUTH me secret", "PRIVMSG Q@CServe.quakenet.org :AUTH ***"),
            ("privmsg #c,nickserv :IDENTIFY secret", "PRIVMSG #c,nickserv :IDENTIFY ***"),
            ("ns IDENTIFY secret", "NS IDENTIFY ***"),
            ("NICKSERV :IDENTIFY secret", "NICKSERV IDENTIFY ***"),
        ] {
            assert_eq!(hide_passwords(line), expected);
        }
        for line in [
            "AUTHENTICATE PLAIN",
            "AUTHENTICATE +",
            "PRIVMSG NickServ :INFO someone",
            "PRIVMSG Q@CServe.quakenet.org :CHALLENGE",
            "PRIVMSG #c :identify with your heart",
            "privmsg  friend :hi",
        ] {
            assert_eq!(hide_passwords(line), line);
        }
    }

    #[test]
    fn refuses_a_newer_version() {
        let db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "user_version", VERSION + 1).unwrap();
        assert!(Log::prepare(db).is_err());
    }
}
