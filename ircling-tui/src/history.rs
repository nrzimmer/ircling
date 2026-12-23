//! What was typed in each conversation, to bring it back with the arrows. It is kept only in this computer.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use ircling_proto::files;
use rusqlite::{params, Connection, Result};

/// How many texts to keep in each conversation
const MAX: usize = 1000;
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS typed (
    id INTEGER PRIMARY KEY,
    network TEXT NOT NULL,
    name TEXT NOT NULL,
    text TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS typed_by_conversation ON typed (network, name, id);
";

/// The network and the name of a conversation. Its number would change with another log.
pub type Key = (String, String);

pub struct History {
    db: Connection,
    /// The ones already read, from the oldest
    typed: HashMap<Key, Vec<String>>,
    /// Which one is in the prompt
    position: Option<usize>,
    /// What was in the prompt before going to the old ones
    draft: String,
}

impl History {
    pub fn open(path: &Path) -> std::result::Result<Self, String> {
        files::create_private(path)
            .map_err(|e| e.to_string())
            .and_then(|()| Connection::open(path).and_then(Self::prepare).map_err(|e| e.to_string()))
            .map_err(|e| format!("Failed to open {}: {e}", path.display()))
    }

    fn prepare(db: Connection) -> Result<Self> {
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self {
            db,
            typed: HashMap::new(),
            position: None,
            draft: String::new(),
        })
    }

    fn typed(&mut self, key: &Key) -> Result<&mut Vec<String>> {
        if !self.typed.contains_key(key) {
            let mut query = self
                .db
                .prepare_cached("SELECT text FROM typed WHERE network = ? AND name = ? ORDER BY id DESC LIMIT ?")?;
            let rows = query.query_map(params![key.0, key.1, MAX as i64], |row| row.get(0))?;
            let mut texts = rows.collect::<Result<Vec<String>>>()?;
            texts.reverse();
            self.typed.insert(key.clone(), texts);
        }
        Ok(self.typed.entry(key.clone()).or_default())
    }

    /// Adds what was typed. A secret is only remembered until the interface is closed.
    pub fn add(&mut self, key: &Key, text: &str, is_secret: bool) -> Result<()> {
        self.leave();
        let typed = self.typed(key)?;
        if text.trim().is_empty() || typed.last().is_some_and(|last| last == text) {
            return Ok(());
        }
        typed.push(text.to_string());
        if typed.len() > MAX {
            typed.remove(0);
        }
        if !is_secret {
            self.db
                .execute("INSERT INTO typed (network, name, text) VALUES (?, ?, ?)", [&key.0, &key.1, text])?;
            self.db.execute(
                "DELETE FROM typed WHERE network = ?1 AND name = ?2 AND id <=
                 (SELECT id FROM typed WHERE network = ?1 AND name = ?2 ORDER BY id DESC LIMIT 1 OFFSET ?3)",
                params![key.0, key.1, MAX as i64],
            )?;
        }
        Ok(())
    }

    /// Goes back to the end, as when changing to another conversation.
    pub fn leave(&mut self) {
        self.position = None;
        self.draft.clear();
    }

    /// The text before the one in the prompt, if there is one.
    pub fn older(&mut self, key: &Key, prompt: &str) -> Result<Option<String>> {
        let position = self.position;
        let typed = self.typed(key)?;
        let Some(next) = position.unwrap_or(typed.len()).checked_sub(1) else {
            return Ok(None);
        };
        let text = typed[next].clone();
        let is_changed = position.is_none_or(|i| typed[i] != prompt);
        if is_changed {
            self.draft = prompt.to_string();
        }
        self.position = Some(next);
        Ok(Some(text))
    }

    /// The text after the one in the prompt. After the last one, what was being typed.
    pub fn newer(&mut self, key: &Key, prompt: &str) -> Result<Option<String>> {
        let Some(position) = self.position else { return Ok(None) };
        let typed = self.typed(key)?;
        let next = typed.get(position + 1).cloned();
        if typed[position] != prompt {
            self.draft = prompt.to_string();
        }
        self.position = next.is_some().then_some(position + 1);
        Ok(Some(next.unwrap_or_else(|| std::mem::take(&mut self.draft))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key {
        ("net".into(), name.into())
    }

    #[test]
    fn goes_through_what_was_typed() {
        let mut history = History::prepare(Connection::open_in_memory().unwrap()).unwrap();
        let (a, b) = (key("#a"), key("#b"));
        assert_eq!(history.older(&a, "x").unwrap(), None);
        for text in ["one", "two", "two", " ", "three"] {
            history.add(&a, text, false).unwrap();
        }
        history.add(&b, "other", false).unwrap();
        assert_eq!(history.newer(&a, "draft").unwrap(), None);
        for (prompt, expected) in [("draft", "three"), ("three", "two"), ("two", "one")] {
            assert_eq!(history.older(&a, prompt).unwrap().unwrap(), expected);
        }
        assert_eq!(history.older(&a, "one").unwrap(), None);
        for (prompt, expected) in [("one", "two"), ("two", "three"), ("three", "draft")] {
            assert_eq!(history.newer(&a, prompt).unwrap().unwrap(), expected);
        }
        assert_eq!(history.newer(&a, "draft").unwrap(), None);
        assert_eq!(history.older(&b, "").unwrap().unwrap(), "other");
    }

    #[test]
    fn keeps_it_except_secrets() {
        let mut history = History::prepare(Connection::open_in_memory().unwrap()).unwrap();
        let a = key("#a");
        for i in 0..MAX + 5 {
            history.add(&a, &format!("text {i}"), false).unwrap();
        }
        history.add(&a, "/msg Q AUTH me secret", true).unwrap();
        assert_eq!(history.older(&a, "").unwrap().unwrap(), "/msg Q AUTH me secret");

        // As if it was opened again
        let mut history = History::prepare(history.db).unwrap();
        assert_eq!(history.older(&a, "").unwrap().unwrap(), format!("text {}", MAX + 4));
        let typed = history.typed(&a).unwrap();
        assert_eq!((typed.len(), typed[0].as_str()), (MAX, "text 5"));
        let count: i64 = history.db.query_row("SELECT count(*) FROM typed", [], |row| row.get(0)).unwrap();
        assert_eq!(count, MAX as i64);
    }
}
