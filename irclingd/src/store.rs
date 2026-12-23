//! The log: all the traffic with the servers, in a SQLite database, organized in conversations.
//!
//! Each conversation numbers its lines 1, 2, 3... and a numbered line never changes. That is what lets
//! clients keep copies and check them.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use ircling_irc::{Client, Traffic, UserInfo};
use ircling_proto::{Checksum, Direction, Kind, Line, Log, Range, BLOCK};
use rusqlite::{params, Connection, OptionalExtension, Result, Row, Transaction, TransactionBehavior};

const VERSION: i64 = 2;
/// Counting unread messages stops here.
const MAX_UNREAD: u64 = 1000;

/// Times are in milliseconds since 1970, in UTC.
const SCHEMA_1: &str = "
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

const SCHEMA_2: &str = "
CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE networks (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE
);
ALTER TABLE connections ADD COLUMN network_id INTEGER REFERENCES networks (id);
CREATE TABLE conversations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    network_id INTEGER NOT NULL REFERENCES networks (id),
    key TEXT NOT NULL,         -- name in lower case, by the rules of the network
    kind TEXT NOT NULL CHECK (kind IN ('server', 'channel', 'private')),
    name TEXT NOT NULL,
    open INTEGER NOT NULL DEFAULT 1,
    last_seq INTEGER NOT NULL DEFAULT 0,
    read_seq INTEGER NOT NULL DEFAULT 0,
    wanted INTEGER NOT NULL DEFAULT 0, -- 1 to join it again in the next connection
    join_key TEXT,
    UNIQUE (network_id, key)
);
-- A line may be in many conversations, as when someone quits
CREATE TABLE conversation_lines (
    conversation_id INTEGER NOT NULL REFERENCES conversations (id),
    seq INTEGER NOT NULL,
    line_id INTEGER NOT NULL REFERENCES lines (id),
    at INTEGER NOT NULL,
    PRIMARY KEY (conversation_id, seq)
) WITHOUT ROWID;
CREATE INDEX conversation_lines_by_time ON conversation_lines (conversation_id, at);
-- Checksums of full blocks
CREATE TABLE blocks (
    conversation_id INTEGER NOT NULL REFERENCES conversations (id),
    first_seq INTEGER NOT NULL,
    checksum TEXT NOT NULL,
    PRIMARY KEY (conversation_id, first_seq)
) WITHOUT ROWID;
";

/// Something to write in the log.
#[derive(Debug, Clone)]
pub enum Record {
    Connected { host: String, port: u16, tls: bool, at: i64 },
    Line(Traffic),
    Disconnected { reason: String, at: i64 },
}

/// A conversation as it is in the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub id: u64,
    pub network: String,
    pub key: String,
    pub kind: Kind,
    pub name: String,
    pub open: bool,
    pub last: u64,
    pub read: u64,
    pub wanted: bool,
    pub join_key: Option<String>,
}

/// What a write changed.
#[derive(Debug, Default)]
pub struct Written {
    /// New lines by conversation
    pub lines: Vec<(u64, Vec<Line>)>,
    /// Conversations that were created or opened again
    pub opened: Vec<u64>,
}

pub struct Store {
    db: Connection,
    network_id: Option<i64>,
    /// Row of the current connection
    connection_id: Option<i64>,
}

impl Store {
    /// Opens the database, creating or converting it if needed. `network_of` gives the network of an
    /// address, for old databases.
    pub fn open(path: &Path, network_of: impl Fn(&str) -> String) -> Result<Self> {
        Self::prepare(Connection::open(path)?, network_of)
    }

    fn prepare(mut db: Connection, network_of: impl Fn(&str) -> String) -> Result<Self> {
        db.busy_timeout(Duration::from_secs(1))?;
        // Doesn't wait for the disk on every write. A power failure may lose the last lines, but not
        // corrupt the file.
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.set_prepared_statement_cache_capacity(64);

        let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut version = transaction.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
        if version == 0 {
            transaction.execute_batch(SCHEMA_1)?;
            version = 1;
        }
        if version == 1 {
            transaction.execute_batch(SCHEMA_2)?;
            transaction.execute("INSERT INTO meta VALUES ('database', lower(hex(randomblob(16))))", [])?;
            convert_1(&transaction, network_of)?;
            transaction.pragma_update(None, "user_version", VERSION)?;
        } else if version != VERSION {
            let message = format!("unknown log version {version}");
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                Some(message),
            ));
        }
        transaction.commit()?;
        Ok(Self {
            db,
            network_id: None,
            connection_id: None,
        })
    }

    /// Identifies this database, so that clients know if their copy is of another one.
    pub fn database(&self) -> Result<String> {
        Ok(self.meta("database")?.unwrap_or_default())
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        self.db.query_row("SELECT value FROM meta WHERE key = ?", [key], |row| row.get(0)).optional()
    }

    pub fn set_meta(&self, key: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(value) => self.db.execute("INSERT OR REPLACE INTO meta VALUES (?, ?)", [key, value])?,
            None => self.db.execute("DELETE FROM meta WHERE key = ?", [key])?,
        };
        Ok(())
    }

    /// The network of what is written from now on.
    pub fn set_network(&mut self, name: &str) -> Result<()> {
        self.network_id = Some(network(&self.db, name)?);
        Ok(())
    }

    /// Writes everything, or nothing if it fails. `fold` gives the lower case form of names.
    pub fn write(&mut self, records: &[Record], fold: impl Fn(&str) -> String) -> Result<Written> {
        let Some(network_id) = self.network_id else { return Ok(Written::default()) };
        let mut connection_id = self.connection_id;
        let mut lines: Vec<(u64, Vec<Line>)> = Vec::new();
        let mut opened = Vec::new();

        let transaction = self.db.transaction()?;
        for record in records {
            match record {
                Record::Connected { host, port, tls, at } => {
                    transaction.execute(
                        "INSERT INTO connections (network_id, host, port, tls, connected_at) VALUES (?, ?, ?, ?, ?)",
                        params![network_id, host, port, tls, at],
                    )?;
                    connection_id = Some(transaction.last_insert_rowid());
                }
                Record::Disconnected { reason, at } => {
                    if let Some(id) = connection_id.take() {
                        transaction.execute("UPDATE connections SET disconnected_at = ?, reason = ? WHERE id = ?", params![at, reason, id])?;
                    }
                }
                Record::Line(traffic) => {
                    let Some(connection_id) = connection_id else { continue };
                    let line = Line::new(0, traffic.at, traffic.direction, traffic.complete, traffic.sender.as_deref(), &traffic.bytes);
                    let line_id = insert_line(&transaction, connection_id, &line, &traffic.bytes)?;
                    let affected = conversations_of(&transaction, network_id, &traffic.affected, &fold, &mut opened)?;
                    for id in affected {
                        let line = Line {
                            seq: append(&transaction, id, line_id, line.at)?,
                            ..line.clone()
                        };
                        match lines.iter_mut().find(|(conversation, _)| *conversation == id) {
                            Some((_, lines)) => lines.push(line),
                            None => lines.push((id, vec![line])),
                        }
                    }
                }
            }
        }
        transaction.commit()?;
        self.connection_id = connection_id;
        opened.sort_unstable();
        opened.dedup();
        Ok(Written { lines, opened })
    }

    pub fn conversations(&self) -> Result<Vec<Stored>> {
        let mut query = self
            .db
            .prepare_cached(&format!("{SELECT_CONVERSATION} ORDER BY n.id, c.kind = 'server' DESC, c.key"))?;
        let rows = query.query_map([], stored)?;
        rows.collect()
    }

    pub fn conversation(&self, id: u64) -> Result<Option<Stored>> {
        let mut query = self.db.prepare_cached(&format!("{SELECT_CONVERSATION} WHERE c.id = ?"))?;
        query.query_row([id], stored).optional()
    }

    /// Finds or creates a conversation of the current network, and opens it.
    pub fn open_conversation(&mut self, name: &str, kind: Kind, fold: impl Fn(&str) -> String) -> Result<Option<u64>> {
        let Some(network_id) = self.network_id else { return Ok(None) };
        let transaction = self.db.transaction()?;
        let id = conversation(&transaction, network_id, &fold(name), name, kind, &mut Vec::new())?;
        transaction.commit()?;
        Ok(Some(id))
    }

    pub fn find(&self, key: &str) -> Result<Option<u64>> {
        match self.network_id {
            Some(network_id) => find(&self.db, network_id, key),
            None => Ok(None),
        }
    }

    pub fn close(&self, id: u64) -> Result<()> {
        self.db.execute("UPDATE conversations SET open = 0 WHERE id = ?", [id])?;
        Ok(())
    }

    /// Sets whether to join a channel again in the next connection.
    pub fn set_wanted(&self, id: u64, wanted: bool, join_key: Option<&str>) -> Result<()> {
        self.db
            .execute("UPDATE conversations SET wanted = ?, join_key = ? WHERE id = ?", params![wanted, join_key, id])?;
        Ok(())
    }

    /// Marks as read up to a line and returns the last one marked. Never goes back.
    pub fn mark_read(&self, id: u64, seq: u64) -> Result<Option<u64>> {
        self.db
            .query_row(
                "UPDATE conversations SET read_seq = max(read_seq, min(?, last_seq)) WHERE id = ? RETURNING read_seq",
                params![seq.min(i64::MAX as u64), id],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn unread(&self, conversation: &Stored) -> Result<u64> {
        if conversation.kind == Kind::Server || conversation.read >= conversation.last {
            return Ok(0);
        }
        let mut query = self.db.prepare_cached(
            "SELECT count(*) FROM (
                 SELECT 1 FROM conversation_lines c JOIN lines l ON l.id = c.line_id
                 WHERE c.conversation_id = ? AND c.seq > ? AND l.command = 'PRIVMSG' AND l.direction = 'in'
                 LIMIT ?
             )",
        )?;
        query.query_row(params![conversation.id, conversation.read, MAX_UNREAD], |row| row.get(0))
    }

    /// Reads the log, up to `max` lines. If there are more, returns the newest ones.
    pub fn log(&self, conversation: &Stored, range: Range, limit: Option<u64>, max: u64) -> Result<Log> {
        let last = conversation.last;
        let (from, to) = match range {
            Range::Since(time) => (self.first_since(conversation, time)?, last),
            Range::Before(seq) => (1, last.min(seq.saturating_sub(1))),
            Range::After(seq) => (seq.saturating_add(1), last),
            Range::Between { from, to } => (from.max(1), last.min(to)),
        };
        let matching = (to + 1).saturating_sub(from);
        let wanted = limit.unwrap_or(matching);
        let count = matching.min(wanted).min(max);
        let first = to + 1 - count;
        let lines = if count > 0 { self.lines(conversation.id, first, to)? } else { Vec::new() };
        Ok(Log {
            limited: wanted > max && count == max,
            max_lines: max,
            end: if count > 0 { first == 1 } else { last == 0 || to == 0 },
            lines,
        })
    }

    /// The first line from a time on, or the one that would come next if there are none.
    pub fn first_since(&self, conversation: &Stored, time: i64) -> Result<u64> {
        let mut query = self
            .db
            .prepare_cached("SELECT seq FROM conversation_lines WHERE conversation_id = ? AND at >= ? ORDER BY at, seq LIMIT 1")?;
        let seq = query.query_row(params![conversation.id, time], |row| row.get(0)).optional()?;
        Ok(seq.unwrap_or(conversation.last + 1))
    }

    fn lines(&self, conversation: u64, from: u64, to: u64) -> Result<Vec<Line>> {
        let mut lines = Vec::new();
        self.each_line(conversation, from, to, |line| lines.push(line))?;
        Ok(lines)
    }

    fn each_line(&self, conversation: u64, from: u64, to: u64, mut action: impl FnMut(Line)) -> Result<()> {
        let mut query = self.db.prepare_cached(
            "SELECT c.seq, l.at, l.direction, l.complete, l.nick, l.line, l.raw
             FROM conversation_lines c JOIN lines l ON l.id = c.line_id
             WHERE c.conversation_id = ? AND c.seq BETWEEN ? AND ? ORDER BY c.seq",
        )?;
        let mut rows = query.query(params![conversation, from, to])?;
        while let Some(row) = rows.next()? {
            let direction = direction(row, 2)?;
            let nick: Option<String> = row.get(4)?;
            let sender = nick.as_deref().filter(|_| direction == Direction::Out);
            let text: String = row.get(5)?;
            let bytes = row.get::<_, Option<Vec<u8>>>(6)?.unwrap_or_else(|| text.into_bytes());
            action(Line::new(row.get(0)?, row.get(1)?, direction, row.get(3)?, sender, &bytes));
        }
        Ok(())
    }

    /// The checksum of an interval, which must exist. The ones of full blocks are calculated only once.
    pub fn checksum(&self, conversation: u64, from: u64, to: u64) -> Result<String> {
        let is_block = from % BLOCK == 1 && to == from + BLOCK - 1;
        if is_block {
            let mut query = self
                .db
                .prepare_cached("SELECT checksum FROM blocks WHERE conversation_id = ? AND first_seq = ?")?;
            if let Some(checksum) = query.query_row([conversation, from], |row| row.get(0)).optional()? {
                return Ok(checksum);
            }
        }
        let mut checksum = Checksum::default();
        self.each_line(conversation, from, to, |line| checksum.add(&line))?;
        let checksum = checksum.finish();
        if is_block {
            self.db
                .execute("INSERT OR REPLACE INTO blocks VALUES (?, ?, ?)", params![conversation, from, checksum])?;
        }
        Ok(checksum)
    }
}

const SELECT_CONVERSATION: &str = "
    SELECT c.id, n.name, c.key, c.kind, c.name, c.open, c.last_seq, c.read_seq, c.wanted, c.join_key
    FROM conversations c JOIN networks n ON n.id = c.network_id";

fn stored(row: &Row) -> Result<Stored> {
    Ok(Stored {
        id: row.get(0)?,
        network: row.get(1)?,
        key: row.get(2)?,
        kind: match row.get_ref(3)?.as_str()? {
            "channel" => Kind::Channel,
            "private" => Kind::Private,
            _ => Kind::Server,
        },
        name: row.get(4)?,
        open: row.get(5)?,
        last: row.get(6)?,
        read: row.get(7)?,
        wanted: row.get(8)?,
        join_key: row.get(9)?,
    })
}

fn direction(row: &Row, column: usize) -> Result<Direction> {
    Ok(Direction::parse(row.get_ref(column)?.as_str()?).unwrap_or(Direction::In))
}

fn network(db: &Connection, name: &str) -> Result<i64> {
    db.execute("INSERT OR IGNORE INTO networks (name) VALUES (?)", [name])?;
    db.query_row("SELECT id FROM networks WHERE name = ?", [name], |row| row.get(0))
}

fn find(db: &Connection, network_id: i64, key: &str) -> Result<Option<u64>> {
    let mut query = db.prepare_cached("SELECT id FROM conversations WHERE network_id = ? AND key = ?")?;
    query.query_row(params![network_id, key], |row| row.get(0)).optional()
}

/// Finds or creates a conversation, and opens it.
fn conversation(db: &Transaction, network_id: i64, key: &str, name: &str, kind: Kind, opened: &mut Vec<u64>) -> Result<u64> {
    if let Some(id) = find(db, network_id, key)? {
        let mut open = db.prepare_cached("UPDATE conversations SET open = 1 WHERE id = ? AND open = 0")?;
        if open.execute([id])? > 0 {
            opened.push(id);
        }
        return Ok(id);
    }
    let kind = match kind {
        Kind::Server => "server",
        Kind::Channel => "channel",
        Kind::Private => "private",
    };
    db.execute(
        "INSERT INTO conversations (network_id, key, kind, name) VALUES (?, ?, ?, ?)",
        params![network_id, key, kind, name],
    )?;
    let id = db.last_insert_rowid() as u64;
    opened.push(id);
    Ok(id)
}

/// The conversations of a line. What is in no other one goes to the one of the server, whose key is empty.
fn conversations_of(
    db: &Transaction,
    network_id: i64,
    affected: &ircling_irc::Affected,
    fold: &impl Fn(&str) -> String,
    opened: &mut Vec<u64>,
) -> Result<Vec<u64>> {
    let mut ids = Vec::new();
    for (names, kind) in [(&affected.channels, Kind::Channel), (&affected.private, Kind::Private)] {
        for name in names.iter().filter(|name| !name.is_empty()) {
            ids.push(conversation(db, network_id, &fold(name), name, kind, opened)?);
        }
    }
    for nick in affected.known.iter().filter(|nick| !nick.is_empty()) {
        ids.extend(find(db, network_id, &fold(nick))?);
    }
    if ids.is_empty() {
        ids.push(conversation(db, network_id, "", "", Kind::Server, opened)?);
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

fn insert_line(db: &Transaction, connection_id: i64, line: &Line, bytes: &[u8]) -> Result<i64> {
    // Many SQLite functions stop at a NUL, so keep the bytes in that case too
    let raw = (line.raw.is_some() || bytes.contains(&0)).then_some(bytes);
    let mut insert = db.prepare_cached(
        "INSERT INTO lines (connection_id, at, direction, line, raw, complete, nick, user, host, command, params)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?;
    insert.execute(params![
        connection_id,
        line.at,
        line.direction.as_str(),
        line.text,
        raw,
        line.complete,
        line.nick,
        line.user,
        line.host,
        line.command,
        line.command.as_ref().map(|_| serde_json::json!(line.params).to_string()),
    ])?;
    Ok(db.last_insert_rowid())
}

/// Puts a line at the end of a conversation and returns its number.
fn append(db: &Transaction, conversation: u64, line_id: i64, at: i64) -> Result<u64> {
    let seq = db
        .prepare_cached("UPDATE conversations SET last_seq = last_seq + 1 WHERE id = ? RETURNING last_seq")?
        .query_row([conversation], |row| row.get(0))?;
    db.prepare_cached("INSERT INTO conversation_lines VALUES (?, ?, ?, ?)")?
        .execute(params![conversation, seq, line_id, at])?;
    Ok(seq)
}

/// Version 1 had only the lines. Finds their conversations by following again what happened.
fn convert_1(db: &Transaction, network_of: impl Fn(&str) -> String) -> Result<()> {
    let mut connections = HashMap::new();
    let mut query = db.prepare("SELECT id, host FROM connections")?;
    for row in query.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))? {
        let (id, host) = row?;
        let network_id = network(db, &network_of(&host))?;
        db.execute("UPDATE connections SET network_id = ? WHERE id = ?", [network_id, id])?;
        let user = UserInfo::new("*".into(), "*".into(), "*".into()).expect("valid user");
        connections.insert(id, (network_id, Client::new(user, vec![])));
    }

    let mut query = db.prepare("SELECT id, connection_id, at, direction, line, raw FROM lines ORDER BY id")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let Some((network_id, client)) = connections.get_mut(&row.get(1)?) else {
            continue;
        };
        let text: String = row.get(4)?;
        let bytes = row.get::<_, Option<Vec<u8>>>(5)?.unwrap_or_else(|| text.into_bytes());
        let affected = client.replay(direction(row, 3)?, &bytes);
        let fold = |name: &str| client.features().fold(name);
        for id in conversations_of(db, *network_id, &affected, &fold, &mut Vec::new())? {
            append(db, id, row.get(0)?, row.get(2)?)?;
        }
    }
    // Nobody wants to see all the past as new
    db.execute("UPDATE conversations SET read_seq = last_seq", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ircling_irc::Affected;

    fn fold(name: &str) -> String {
        name.to_lowercase()
    }

    fn store() -> Store {
        let mut store = Store::prepare(Connection::open_in_memory().unwrap(), |host| host.to_string()).unwrap();
        store.set_network("net").unwrap();
        store
    }

    fn connected() -> Record {
        Record::Connected {
            host: "host".into(),
            port: 6667,
            tls: false,
            at: 0,
        }
    }

    /// `(time, conversations, text)`, where channels start with `#` and known nicks with `?`
    fn line(at: i64, names: &str, text: &str) -> Record {
        let mut affected = Affected::default();
        for name in names.split_whitespace() {
            match name.strip_prefix('?') {
                Some(nick) => affected.known.push(nick.to_string()),
                None if name.starts_with('#') => affected.channels.push(name.to_string()),
                None => affected.private.push(name.to_string()),
            }
        }
        Record::Line(Traffic {
            at,
            direction: Direction::In,
            bytes: text.as_bytes().to_vec(),
            complete: true,
            sender: None,
            affected,
        })
    }

    fn get(store: &Store, key: &str) -> Stored {
        store.conversation(store.find(key).unwrap().unwrap()).unwrap().unwrap()
    }

    #[test]
    fn numbers_lines_by_conversation() {
        let mut store = store();
        let records = [
            connected(),
            line(1, "", "PING :1"),
            line(2, "#A", ":x!u@h PRIVMSG #A :1"),
            line(3, "#a x", ":x!u@h QUIT"),
            line(4, "?x ?nobody", ":x!u@h NICK nobody"),
            line(5, "?nobody", ":nobody!u@h QUIT"),
        ];
        let written = store.write(&records, fold).unwrap();
        assert_eq!(written.opened.len(), 3);
        let texts = |key: &str| {
            let log = store.log(&get(&store, key), Range::Since(0), None, 100).unwrap();
            log.lines.iter().map(|line| (line.seq, line.text.clone())).collect::<Vec<_>>()
        };
        assert_eq!(texts("#a"), [(1, ":x!u@h PRIVMSG #A :1".to_string()), (2, ":x!u@h QUIT".to_string())]);
        assert_eq!(texts("x"), [(1, ":x!u@h QUIT".to_string()), (2, ":x!u@h NICK nobody".to_string())]);
        assert_eq!(texts(""), [(1, "PING :1".to_string()), (2, ":nobody!u@h QUIT".to_string())]);
        assert_eq!(get(&store, "#a").name, "#A");

        // Closed conversations come back, but only when they really continue
        let x = get(&store, "x").id;
        store.close(x).unwrap();
        assert!(store.write(&[line(6, "?x", "NOTICE")], fold).unwrap().opened.is_empty());
        assert_eq!(store.write(&[line(7, "x", "PRIVMSG")], fold).unwrap().opened, [x]);
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let mut store = store();
        store.write(&[connected(), line(1, "#a", "one")], fold).unwrap();
        store.db.execute_batch("ALTER TABLE lines RENAME TO hidden").unwrap();
        assert!(store.write(&[line(2, "#a", "two")], fold).is_err());
        store.db.execute_batch("ALTER TABLE hidden RENAME TO lines").unwrap();
        let written = store.write(&[line(2, "#a", "two")], fold).unwrap();
        assert_eq!(written.lines[0].1[0].seq, 2);
    }

    #[test]
    fn limits_the_log() {
        let mut store = store();
        store.write(&[connected()], fold).unwrap();
        let records: Vec<Record> = (1..=20).map(|i| line(i * 10, "#a", &format!("line {i}"))).collect();
        store.write(&records, fold).unwrap();
        let a = get(&store, "#a");
        // Results as (first, last, limited, end), with at most 10 lines
        let read = |range, limit| {
            let log = store.log(&a, range, limit, 10).unwrap();
            let seq = |line: Option<&Line>| line.map_or(0, |line| line.seq);
            (seq(log.lines.first()), seq(log.lines.last()), log.limited, log.end)
        };
        assert_eq!(read(Range::Since(155), None), (16, 20, false, false));
        assert_eq!(read(Range::Since(0), None), (11, 20, true, false));
        assert_eq!(read(Range::Since(999), None), (0, 0, false, false));
        assert_eq!(read(Range::Before(15), Some(4)), (11, 14, false, false));
        assert_eq!(read(Range::Before(15), Some(50)), (5, 14, true, false));
        assert_eq!(read(Range::Before(11), Some(50)), (1, 10, true, true));
        assert_eq!(read(Range::Before(9), Some(50)), (1, 8, false, true));
        assert_eq!(read(Range::Before(1), Some(5)), (0, 0, false, true));
        assert_eq!(read(Range::After(17), None), (18, 20, false, false));
        assert_eq!(read(Range::After(u64::MAX), None), (0, 0, false, false));
        assert_eq!(read(Range::Between { from: 3, to: 5 }, None), (3, 5, false, false));
        assert_eq!(read(Range::Between { from: 9, to: 3 }, None), (0, 0, false, false));
        assert_eq!(read(Range::Before(15), Some(0)), (0, 0, false, false));
    }

    #[test]
    fn stores_the_checksum_of_full_blocks() {
        let mut store = store();
        store.write(&[connected()], fold).unwrap();
        let records: Vec<Record> = (1..=300).map(|i| line(i, "#a", &format!("line {i}"))).collect();
        store.write(&records, fold).unwrap();
        let a = get(&store, "#a");
        let expected = |from: usize, to: usize| {
            let lines = store
                .log(
                    &a,
                    Range::Between {
                        from: from as u64,
                        to: to as u64,
                    },
                    None,
                    1000,
                )
                .unwrap()
                .lines;
            Checksum::of(&lines)
        };
        for (from, to) in [(1, 256), (257, 300), (100, 280)] {
            assert_eq!(store.checksum(a.id, from as u64, to as u64).unwrap(), expected(from, to));
        }
        let blocks: u64 = store.db.query_row("SELECT count(*) FROM blocks", [], |row| row.get(0)).unwrap();
        assert_eq!(blocks, 1);
        assert_eq!(store.checksum(a.id, 1, 256).unwrap(), expected(1, 256));
    }

    #[test]
    fn counts_unread_messages() {
        let mut store = store();
        let records = [
            connected(),
            line(1, "#a", ":x!u@h PRIVMSG #a :1"),
            line(2, "#a", ":x!u@h JOIN #a"),
            line(3, "#a", ":x!u@h PRIVMSG #a :2"),
        ];
        store.write(&records, fold).unwrap();
        let a = get(&store, "#a");
        assert_eq!(store.unread(&a).unwrap(), 2);
        assert_eq!(store.mark_read(a.id, 1).unwrap(), Some(1));
        assert_eq!(store.unread(&get(&store, "#a")).unwrap(), 1);
        assert_eq!(store.mark_read(a.id, 99).unwrap(), Some(3));
        assert_eq!(store.mark_read(a.id, 2).unwrap(), Some(3));
        assert_eq!(store.mark_read(99, 2).unwrap(), None);
    }

    #[test]
    fn converts_the_first_version() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA_1).unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        db.execute_batch(
            "INSERT INTO connections VALUES (1, 'irc.net', 6667, 0, 1, 9, 'x');
             INSERT INTO lines (connection_id, at, direction, line, complete, nick) VALUES
                 (1, 1, 'out', 'NICK me', 1, 'me'),
                 (1, 2, 'in', ':srv 001 me :Welcome', 1, 'srv'),
                 (1, 3, 'in', ':me!u@h JOIN #Chan', 1, 'me'),
                 (1, 4, 'in', ':srv 353 me = #Chan :me a', 1, 'srv'),
                 (1, 5, 'in', ':srv 366 me #Chan :End', 1, 'srv'),
                 (1, 6, 'out', 'PRIVMSG a :hi', 1, 'me'),
                 (1, 7, 'in', ':a!u@h QUIT :bye', 1, 'a');",
        )
        .unwrap();
        let mut store = Store::prepare(db, |host| format!("name of {host}")).unwrap();
        store.set_network("name of irc.net").unwrap();
        let summary = |key: &str| {
            let conversation = get(&store, key);
            let log = store.log(&conversation, Range::Since(0), None, 100).unwrap();
            (conversation.name, conversation.kind, log.lines.iter().map(|line| line.at).collect::<Vec<_>>())
        };
        assert_eq!(summary(""), ("".to_string(), Kind::Server, vec![1, 2]));
        assert_eq!(summary("#chan"), ("#Chan".to_string(), Kind::Channel, vec![3, 4, 5, 7]));
        assert_eq!(summary("a"), ("a".to_string(), Kind::Private, vec![6, 7]));
        assert_eq!(store.unread(&get(&store, "#chan")).unwrap(), 0);
        assert_eq!(store.database().unwrap().len(), 32);
    }

    #[test]
    fn refuses_a_newer_version() {
        let db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "user_version", VERSION + 1).unwrap();
        assert!(Store::prepare(db, |host| host.to_string()).is_err());
    }
}
