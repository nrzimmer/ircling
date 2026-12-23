//! The local copy of the log, so as not to ask for it every time.
//!
//! It has only what the checksums cover. The rest is read again from the lines.

use std::path::Path;
use std::time::Duration;

use ircling_proto::{files, Direction, Line};
use rusqlite::{params, Connection, OptionalExtension, Result, Row};

const VERSION: i64 = 1;
const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE lines (
    conversation INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    at INTEGER NOT NULL,
    direction TEXT NOT NULL,
    complete INTEGER NOT NULL,
    sender TEXT,
    bytes BLOB NOT NULL,
    PRIMARY KEY (conversation, seq)
) WITHOUT ROWID;
";
const COLUMNS: &str = "seq, at, direction, complete, sender, bytes";

pub struct Cache {
    db: Connection,
}

impl Cache {
    pub fn open(path: &Path) -> std::result::Result<Self, String> {
        files::create_private(path)
            .map_err(|e| e.to_string())
            .and_then(|()| Connection::open(path).and_then(Self::prepare).map_err(|e| e.to_string()))
            // Everything in it is also in the daemon
            .map_err(|e| format!("Failed to open {}: {e}. It is only a copy, so it can be deleted.", path.display()))
    }

    fn prepare(db: Connection) -> Result<Self> {
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        let mut cache = Self { db };
        let transaction = cache.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version = transaction.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
        if version != VERSION {
            transaction.execute_batch("DROP TABLE IF EXISTS meta; DROP TABLE IF EXISTS lines;")?;
            transaction.execute_batch(SCHEMA)?;
            transaction.pragma_update(None, "user_version", VERSION)?;
        }
        transaction.commit()?;
        Ok(cache)
    }

    /// Forgets everything if it is a copy of another log, and tells if it was.
    pub fn use_database(&mut self, database: &str) -> Result<bool> {
        let transaction = self.db.transaction()?;
        let current: Option<String> = transaction
            .query_row("SELECT value FROM meta WHERE key = 'database'", [], |row| row.get(0))
            .optional()?;
        let is_other = current.as_deref() != Some(database);
        if is_other {
            transaction.execute("DELETE FROM lines", [])?;
            transaction.execute("INSERT OR REPLACE INTO meta VALUES ('database', ?)", [database])?;
        }
        transaction.commit()?;
        Ok(is_other && current.is_some())
    }

    /// The number of the last line.
    pub fn last(&self, conversation: u64) -> Result<Option<u64>> {
        let mut query = self.db.prepare_cached("SELECT max(seq) FROM lines WHERE conversation = ?")?;
        query.query_row([conversation], |row| row.get(0))
    }

    /// The first line from a time on.
    pub fn first_since(&self, conversation: u64, time: i64) -> Result<Option<u64>> {
        let mut query = self.db.prepare_cached("SELECT min(seq) FROM lines WHERE conversation = ? AND at >= ?")?;
        query.query_row(params![conversation, time], |row| row.get(0))
    }

    /// Up to `count` lines without gaps, ending in the newest one, or in the newest up to `until`.
    pub fn tail(&self, conversation: u64, until: Option<u64>, count: u64) -> Result<Vec<Line>> {
        let mut query = self.db.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM lines WHERE conversation = ? AND seq <= ? ORDER BY seq DESC LIMIT ?"
        ))?;
        let mut rows = query.query([conversation, until.unwrap_or(i64::MAX as u64), count])?;
        let mut lines: Vec<Line> = Vec::new();
        while let Some(row) = rows.next()? {
            let line = read(row)?;
            if lines.last().is_some_and(|next| next.seq != line.seq + 1) {
                break;
            }
            lines.push(line);
        }
        lines.reverse();
        Ok(lines)
    }

    /// The lines of an interval that are here, which may have gaps.
    pub fn get(&self, conversation: u64, from: u64, to: u64) -> Result<Vec<Line>> {
        let mut query = self.db.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM lines WHERE conversation = ? AND seq BETWEEN ? AND ? ORDER BY seq"
        ))?;
        let rows = query.query_map([conversation, from, to], read)?;
        rows.collect()
    }

    pub fn insert(&mut self, conversation: u64, lines: &[Line]) -> Result<()> {
        self.replace(conversation, 1, 0, lines)
    }

    /// Takes out an interval and puts in the lines.
    pub fn replace(&mut self, conversation: u64, from: u64, to: u64, lines: &[Line]) -> Result<()> {
        let transaction = self.db.transaction()?;
        transaction.execute("DELETE FROM lines WHERE conversation = ? AND seq BETWEEN ? AND ?", [conversation, from, to])?;
        {
            let mut insert = transaction.prepare_cached(&format!("INSERT OR REPLACE INTO lines (conversation, {COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?)"))?;
            for line in lines {
                insert.execute(params![
                    conversation,
                    line.seq,
                    line.at,
                    line.direction.as_str(),
                    line.complete,
                    line.sender(),
                    line.bytes()
                ])?;
            }
        }
        transaction.commit()
    }

    pub fn forget(&mut self, conversation: u64) -> Result<()> {
        self.db.execute("DELETE FROM lines WHERE conversation = ?", [conversation])?;
        Ok(())
    }
}

fn read(row: &Row) -> Result<Line> {
    let direction = Direction::parse(row.get_ref(2)?.as_str()?).unwrap_or(Direction::In);
    let sender: Option<String> = row.get(4)?;
    // Text or not, the checksum tells if it is right
    let bytes = row.get_ref(5)?.as_bytes()?;
    Ok(Line::new(row.get(0)?, row.get(1)?, direction, row.get(3)?, sender.as_deref(), bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(seq: u64) -> Line {
        Line::new(seq, seq as i64 * 10, Direction::Out, true, Some("me"), b"PRIVMSG #c :ol\xe1")
    }

    fn seqs(lines: &[Line]) -> Vec<u64> {
        lines.iter().map(|line| line.seq).collect()
    }

    #[test]
    fn stops_at_gaps() {
        let mut cache = Cache::prepare(Connection::open_in_memory().unwrap()).unwrap();
        cache.use_database("a").unwrap();
        assert_eq!(cache.last(1).unwrap(), None);
        cache.insert(1, &[line(1), line(2), line(5), line(6), line(7)]).unwrap();
        cache.insert(2, &[line(1)]).unwrap();
        assert_eq!(cache.get(1, 5, 5).unwrap(), [line(5)]);
        assert_eq!(seqs(&cache.tail(1, None, 10).unwrap()), [5, 6, 7]);
        assert_eq!(seqs(&cache.tail(1, None, 2).unwrap()), [6, 7]);
        assert_eq!(seqs(&cache.tail(1, Some(6), 10).unwrap()), [5, 6]);
        assert_eq!(seqs(&cache.tail(1, Some(2), 10).unwrap()), [1, 2]);
        assert_eq!(cache.first_since(1, 45).unwrap(), Some(5));
        cache.replace(1, 2, 5, &[line(3), line(4), line(5)]).unwrap();
        assert_eq!(seqs(&cache.get(1, 1, 9).unwrap()), [1, 3, 4, 5, 6, 7]);

        cache.use_database("a").unwrap();
        assert_eq!(cache.last(1).unwrap(), Some(7));
        cache.forget(1).unwrap();
        assert_eq!((cache.last(1).unwrap(), cache.last(2).unwrap()), (None, Some(1)));
        cache.use_database("b").unwrap();
        assert_eq!(cache.last(2).unwrap(), None);
    }
}
