//! Who may use the daemon: the tokens of the programs, and the password and the sessions of the browsers.
//!
//! The database has only hashes, so reading it is not enough to enter. The commands of `irclingd access` change it
//! while the daemon runs, so nothing of it is kept in memory.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use std::{fs, io};

use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::Argon2;
use aws_lc_rs::{constant_time, digest, rand};
use ircling_proto::{files, Visit};
use rusqlite::{params, Connection, OptionalExtension};

use crate::login::group;

/// The name of the token in the file, for the programs of the same user in this computer.
pub const LOCAL: &str = "local";
const WEB: &str = "web-";
pub const MIN_PASSWORD: usize = 12;
/// Only so that calculating the hash of a request is quick.
const MAX_PASSWORD: usize = 1024;
/// A browser that doesn't come back for this long has to log in again.
const SESSION_LIFE: i64 = 30 * 24 * 60 * 60 * 1000;
/// How old the time of the last use can be.
const USE_PRECISION: i64 = 60 * 60 * 1000;
const VERSION: i64 = 1;
/// How many connections to remember, and how many of them to tell.
const MAX_VISITS: i64 = 1000;
const MAX_HISTORY: i64 = 200;

/// Times are in milliseconds since 1970, in UTC.
const SCHEMA: &str = "
CREATE TABLE settings (
    key TEXT PRIMARY KEY,      -- only 'password' for now, with its Argon2 hash
    value TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE access (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL CHECK (kind IN ('token', 'web')),
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    hash BLOB NOT NULL UNIQUE, -- SHA-256 of the secret, which is random and long
    detail TEXT NOT NULL,      -- the browser
    created_at INTEGER NOT NULL,
    used_at INTEGER,
    address TEXT               -- of the last use
);
";

/// Not in the schema above, so that versions that don't know it can still use the file.
const VISITS: &str = "
CREATE TABLE IF NOT EXISTS visits (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,        -- the one in access, which may no longer be there
    detail TEXT NOT NULL,
    address TEXT NOT NULL,
    since INTEGER NOT NULL,
    until INTEGER              -- null while connected, or if the daemon stopped before
);
";

/// How a client proved that it may enter.
pub enum Pass {
    /// With the token of the file, which is this one
    Local(String),
    Stored {
        id: i64,
        name: String,
        /// The browser, or nothing for a program
        detail: String,
    },
}

impl Pass {
    pub fn name(&self) -> &str {
        match self {
            Pass::Local(_) => LOCAL,
            Pass::Stored { name, .. } => name,
        }
    }

    /// What is using it.
    pub fn what(&self) -> &str {
        match self {
            Pass::Local(_) => "Token of the file",
            Pass::Stored { detail, .. } if detail.is_empty() => "Token",
            Pass::Stored { detail, .. } => detail,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub detail: String,
    pub created_at: i64,
    pub used_at: Option<i64>,
    pub address: Option<String>,
}

pub struct Access {
    db: Mutex<Connection>,
    token_path: PathBuf,
}

impl Access {
    /// Opens the database in the folder `data`, creating it and the token of the file if needed.
    pub fn open(data: &Path) -> Result<Self, String> {
        let token_path = files::token(data);
        load_token(&token_path).map_err(|e| format!("Failed to create the token: {e}"))?;
        let path = data.join("access.db");
        files::create_private(&path)
            .map_err(|e| e.to_string())
            .and_then(|()| Connection::open(&path).and_then(prepare).map_err(|e| e.to_string()))
            .map(|db| Self {
                db: Mutex::new(db),
                token_path,
            })
            .map_err(|e| format!("Failed to open {}: {e}", path.display()))
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The token of the file.
    pub fn local_token(&self) -> io::Result<String> {
        Ok(fs::read_to_string(&self.token_path)?.trim().to_string())
    }

    /// Checks the token of a program.
    pub fn check_token(&self, token: &str, address: IpAddr, now: i64) -> Result<Option<Pass>, String> {
        if self.local_token().is_ok_and(|local| is_same(&local, token)) {
            return Ok(Some(Pass::Local(token.to_string())));
        }
        self.check("token", token, address, now)
    }

    /// Checks the cookie of a browser.
    pub fn check_session(&self, secret: &str, address: IpAddr, now: i64) -> Result<Option<Pass>, String> {
        self.check("web", secret, address, now)
    }

    fn check(&self, kind: &str, secret: &str, address: IpAddr, now: i64) -> Result<Option<Pass>, String> {
        let db = self.db();
        let found = db
            .query_row(
                "SELECT id, name, detail FROM access WHERE kind = ?1 AND hash = ?2 AND (kind = 'token' OR used_at > ?3)",
                params![kind, hash(secret), now - SESSION_LIFE],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((id, name, detail)) = found else { return Ok(None) };
        // With the disk full it can't be written, but that is when entering matters the most
        let _ = db.execute("UPDATE access SET used_at = ?, address = ? WHERE id = ?", params![now, address.to_string(), id]);
        Ok(Some(Pass::Stored { id, name, detail }))
    }

    /// Whether someone who is connected may still be. Also keeps the time of the last use.
    pub fn is_valid(&self, pass: &Pass, now: i64) -> bool {
        let id = match pass {
            // If the file can't be read now, it doesn't mean that the token changed
            Pass::Local(token) => {
                return self
                    .local_token()
                    .map_or_else(|e| e.kind() != io::ErrorKind::NotFound, |local| is_same(&local, token))
            }
            Pass::Stored { id, .. } => id,
        };
        let db = self.db();
        let used: rusqlite::Result<Option<Option<i64>>> = db.query_row("SELECT used_at FROM access WHERE id = ?", [id], |row| row.get(0)).optional();
        match used {
            Ok(Some(used)) => {
                if used.is_none_or(|used| now - used > USE_PRECISION) {
                    let _ = db.execute("UPDATE access SET used_at = ? WHERE id = ?", params![now, id]);
                }
                true
            }
            Ok(None) => false,
            Err(_) => true,
        }
    }

    /// Whether the last use of some token or session, not long ago, was from this address.
    pub fn is_known(&self, address: IpAddr, now: i64) -> Result<bool, String> {
        let db = self.db();
        let read = || {
            let mut query = db.prepare("SELECT address FROM access WHERE used_at > ? AND address IS NOT NULL")?;
            let rows = query.query_map([now - SESSION_LIFE], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        };
        let known = read().map_err(|e: rusqlite::Error| e.to_string())?;
        Ok(known.iter().filter_map(|known| known.parse().ok()).any(|known| group(known) == group(address)))
    }

    /// Creates a token for a program and returns it. It can't be seen again.
    pub fn add(&self, name: &str, now: i64) -> Result<String, String> {
        let is_simple = |ch: char| ch.is_ascii_alphanumeric() || "-_.".contains(ch);
        if name.is_empty() || name.len() > 32 || name.starts_with('-') || !name.chars().all(is_simple) {
            return Err("The name must have up to 32 letters, digits, or any of - _ .".to_string());
        }
        let lower = name.to_ascii_lowercase();
        if lower == LOCAL || lower.starts_with(WEB) {
            return Err(format!("{name} is a name that irclingd uses. Choose another"));
        }
        let token = secret()?;
        let added = self
            .db()
            .execute(
                "INSERT OR IGNORE INTO access (kind, name, hash, detail, created_at) VALUES ('token', ?, ?, '', ?)",
                params![name, hash(&token), now],
            )
            .map_err(|e| e.to_string())?;
        match added {
            0 => Err(format!("There is already a {name}. Revoke it first, or choose another name")),
            _ => Ok(token),
        }
    }

    /// Returns whether there was one with this name. Who is using it is disconnected by the daemon.
    pub fn revoke(&self, name: &str) -> Result<bool, String> {
        if name.eq_ignore_ascii_case(LOCAL) {
            return new_token(&self.token_path).map(|_| true).map_err(|e| e.to_string());
        }
        let revoked = self.db().execute("DELETE FROM access WHERE name = ?", [name]).map_err(|e| e.to_string())?;
        Ok(revoked > 0)
    }

    /// The tokens and then the browsers, without the token of the file.
    pub fn list(&self, now: i64) -> Result<Vec<Entry>, String> {
        let db = self.db();
        let read = || {
            let mut query = db.prepare(
                "SELECT name, detail, created_at, used_at, address FROM access
                 WHERE kind = 'token' OR used_at > ? ORDER BY kind, id",
            )?;
            let rows = query.query_map([now - SESSION_LIFE], |row| {
                Ok(Entry {
                    name: row.get(0)?,
                    detail: row.get(1)?,
                    created_at: row.get(2)?,
                    used_at: row.get(3)?,
                    address: row.get(4)?,
                })
            })?;
            rows.collect::<rusqlite::Result<_>>()
        };
        read().map_err(|e: rusqlite::Error| e.to_string())
    }

    /// Changes the password of the page, and ends the sessions made with the old one.
    pub fn set_password(&self, password: &str) -> Result<(), String> {
        if password.chars().count() < MIN_PASSWORD || password.len() > MAX_PASSWORD {
            return Err(format!("The password must have at least {MIN_PASSWORD} characters"));
        }
        let hash = Argon2::default().hash_password(password.as_bytes()).map_err(|e| e.to_string())?.to_string();
        let mut db = self.db();
        let write = || {
            let transaction = db.transaction()?;
            transaction.execute("INSERT OR REPLACE INTO settings VALUES ('password', ?)", [hash])?;
            transaction.execute("DELETE FROM access WHERE kind = 'web'", [])?;
            transaction.commit()
        };
        write().map_err(|e| e.to_string())
    }

    /// The hash of the password, if there is one already.
    pub fn password(&self) -> Result<Option<String>, String> {
        let db = self.db();
        let password = db.query_row("SELECT value FROM settings WHERE key = 'password'", [], |row| row.get(0));
        password.optional().map_err(|e| e.to_string())
    }

    /// Creates the session of a browser that gave the password with this hash. Returns its name and its secret, or
    /// `None` if the password was changed meanwhile.
    pub fn open_session(&self, password: &str, browser: &str, address: IpAddr, now: i64) -> Result<Option<(String, String)>, String> {
        self.start_session(password, browser, address, now, None)
    }

    /// The same, but ends all the other sessions. The one with the secret `old`, of the same browser, gives its name to
    /// the new one but also ends, so that a copy of its cookie is worth nothing, even if it is being used now.
    pub fn open_only_session(&self, password: &str, browser: &str, address: IpAddr, now: i64, old: &str) -> Result<Option<(String, String)>, String> {
        self.start_session(password, browser, address, now, Some(old))
    }

    fn start_session(&self, password: &str, browser: &str, address: IpAddr, now: i64, only_after: Option<&str>) -> Result<Option<(String, String)>, String> {
        let secret = secret()?;
        let hash = hash(&secret);
        let mut db = self.db();
        let mut write = || {
            let transaction = db.transaction()?;
            transaction.execute("DELETE FROM access WHERE kind = 'web' AND used_at <= ?", [now - SESSION_LIFE])?;
            let mut old_name = None;
            if let Some(old) = only_after {
                let mut query = transaction.prepare("SELECT name FROM access WHERE kind = 'web' AND hash = ?")?;
                old_name = query.query_row([self::hash(old)], |row| row.get::<_, String>(0)).optional()?;
                transaction.execute("DELETE FROM access WHERE kind = 'web'", [])?;
            }
            // The name has the id, which is only known afterwards
            let added = transaction.execute(
                "INSERT INTO access (kind, name, hash, detail, created_at, used_at, address)
                 SELECT 'web', hex(?1), ?1, ?2, ?3, ?3, ?4 FROM settings WHERE key = 'password' AND value = ?5",
                params![hash, browser, now, address.to_string(), password],
            )?;
            if added == 0 {
                return Ok(None);
            }
            let id = transaction.last_insert_rowid();
            let name = old_name.unwrap_or_else(|| format!("{WEB}{id}"));
            transaction.execute("UPDATE access SET name = ? WHERE id = ?", params![name, id])?;
            transaction.commit()?;
            Ok(Some(name))
        };
        let name = write().map_err(|e: rusqlite::Error| e.to_string())?;
        Ok(name.map(|name| (name, secret)))
    }

    /// Ends the sessions of all the browsers. Returns how many there were.
    pub fn close_sessions(&self) -> Result<u64, String> {
        let closed = self.db().execute("DELETE FROM access WHERE kind = 'web'", []).map_err(|e| e.to_string())?;
        Ok(closed as u64)
    }

    /// Remembers that a client connected, and forgets the oldest ones. Returns the number to tell when it leaves.
    pub fn entered(&self, visit: &Visit) -> Result<i64, String> {
        let db = self.db();
        let write = || {
            db.execute(
                "INSERT INTO visits (name, detail, address, since) VALUES (?, ?, ?, ?)",
                params![visit.name, visit.what, visit.address, visit.since],
            )?;
            let id = db.last_insert_rowid();
            db.execute("DELETE FROM visits WHERE id <= ?", [id - MAX_VISITS])?;
            Ok(id)
        };
        write().map_err(|e: rusqlite::Error| e.to_string())
    }

    pub fn left(&self, id: i64, now: i64) -> Result<(), String> {
        let updated = self.db().execute("UPDATE visits SET until = ? WHERE id = ?", [now, id]);
        updated.map(|_| ()).map_err(|e| e.to_string())
    }

    /// The last connections, from the newest one, without the ones with these numbers.
    pub fn history(&self, connected: &[i64]) -> Result<Vec<Visit>, String> {
        let db = self.db();
        let read = || {
            let mut query = db.prepare("SELECT id, name, detail, address, since, until FROM visits ORDER BY id DESC LIMIT ?")?;
            let rows = query.query_map([MAX_HISTORY + connected.len() as i64], |row| {
                let visit = Visit {
                    name: row.get(1)?,
                    what: row.get(2)?,
                    address: row.get(3)?,
                    since: row.get(4)?,
                    until: row.get(5)?,
                    own: false,
                };
                Ok((row.get::<_, i64>(0)?, visit))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        };
        let visits = read().map_err(|e: rusqlite::Error| e.to_string())?;
        let ended = visits.into_iter().filter(|(id, _)| !connected.contains(id)).map(|(_, visit)| visit);
        Ok(ended.take(MAX_HISTORY as usize).collect())
    }

    /// Ends the session of a browser, given its cookie. Returns its name if there was one.
    pub fn close_session(&self, secret: &str) -> Result<Option<String>, String> {
        let db = self.db();
        let name = db.query_row("DELETE FROM access WHERE kind = 'web' AND hash = ? RETURNING name", [hash(secret)], |row| {
            row.get(0)
        });
        name.optional().map_err(|e| e.to_string())
    }
}

fn prepare(mut db: Connection) -> rusqlite::Result<Connection> {
    db.busy_timeout(Duration::from_secs(1))?;
    let transaction = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    match transaction.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))? {
        0 => {
            transaction.execute_batch(SCHEMA)?;
            transaction.pragma_update(None, "user_version", VERSION)?;
        }
        VERSION => {}
        version => {
            let error = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR);
            return Err(rusqlite::Error::SqliteFailure(error, Some(format!("unknown version {version}"))));
        }
    }
    transaction.execute_batch(VISITS)?;
    transaction.commit()?;
    Ok(db)
}

/// Slow on purpose, so that guessing passwords is too.
pub fn is_password(password: &str, hash: &str) -> bool {
    password.len() <= MAX_PASSWORD && Argon2::default().verify_password(password.as_bytes(), hash).is_ok()
}

fn is_same(a: &str, b: &str) -> bool {
    !a.is_empty() && constant_time::verify_slices_are_equal(a.as_bytes(), b.as_bytes()).is_ok()
}

fn hash(secret: &str) -> Vec<u8> {
    digest::digest(&digest::SHA256, secret.as_bytes()).as_ref().to_vec()
}

fn secret() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes).map_err(|_| "no random numbers")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Creates the token of the file if there is none.
fn load_token(path: &Path) -> io::Result<()> {
    match fs::read_to_string(path) {
        Ok(token) if !token.trim().is_empty() => files::make_private(path),
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => new_token(path),
    }
}

fn new_token(path: &Path) -> io::Result<()> {
    let token = secret().map_err(io::Error::other)?;
    files::create_private(path)?;
    files::write_private(path, format!("{token}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    const DAY: i64 = 24 * 60 * 60 * 1000;

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn access(name: &str) -> (Folder, Access) {
        let folder = Folder(std::env::temp_dir().join(format!("ircling-access-{name}-{}", std::process::id())));
        let access = Access::open(&folder.0).unwrap();
        (folder, access)
    }

    #[test]
    fn each_program_has_its_token() {
        let (folder, access) = access("tokens");
        let (one, two) = (access.add("one", 1).unwrap(), access.add("two", 1).unwrap());
        for name in ["ONE", "local", "web-9", "", "a b", "-x", "\u{202e}"] {
            assert!(access.add(name, 1).is_err(), "{name}");
        }
        let pass = access.check_token(&one, HOME, 5).unwrap().unwrap();
        assert_eq!(pass.name(), "one");
        assert!(access.check_session(&one, HOME, 5).unwrap().is_none());
        assert_eq!(access.list(5).unwrap()[0].used_at, Some(5));
        let other = IpAddr::from([192, 0, 2, 1]);
        assert!(access.is_known(HOME, 6).unwrap() && !access.is_known(other, 6).unwrap() && !access.is_known(HOME, 31 * DAY).unwrap());
        // Tokens don't expire
        assert!(access.check_token(&two, HOME, 1000 * DAY).unwrap().is_some());

        assert!(access.revoke("one").unwrap() && !access.revoke("one").unwrap());
        assert!(!access.is_valid(&pass, 6));
        assert!(access.check_token(&one, HOME, 6).unwrap().is_none());
        assert!(access.check_token(&two, HOME, 6).unwrap().is_some());

        let local = access.local_token().unwrap();
        let pass = access.check_token(&local, HOME, 6).unwrap().unwrap();
        assert!(access.is_valid(&pass, 6) && access.revoke(LOCAL).unwrap() && !access.is_valid(&pass, 6));
        assert!(access.check_token(&local, HOME, 6).unwrap().is_none());
        assert!(access.check_token("", HOME, 6).unwrap().is_none());

        // The secrets are not in the file
        let content = fs::read(folder.0.join("access.db")).unwrap();
        assert!(!content.windows(two.len()).any(|bytes| bytes == two.as_bytes()));
    }

    #[test]
    fn remembers_the_last_connections() {
        let (_folder, access) = access("visits");
        let visit = |since| Visit {
            name: "web-1".into(),
            what: "Firefox".into(),
            address: "192.0.2.1".into(),
            since,
            until: None,
            own: false,
        };
        let ids: Vec<i64> = (0..MAX_VISITS + 5).map(|i| access.entered(&visit(i)).unwrap()).collect();
        let (last, before) = (ids[ids.len() - 1], ids[ids.len() - 2]);
        access.left(before, 5000).unwrap();
        let history = access.history(&[last]).unwrap();
        assert_eq!((history.len() as i64, history[0].until, history[1].until), (MAX_HISTORY, Some(5000), None));
        assert_eq!(history[0].since, MAX_VISITS + 3);
        let count: i64 = access.db().query_row("SELECT count(*) FROM visits", [], |row| row.get(0)).unwrap();
        assert_eq!(count, MAX_VISITS);
    }

    #[test]
    fn sessions_expire_without_use() {
        let (_folder, access) = access("sessions");
        assert_eq!(access.password().unwrap(), None);
        assert!(access.set_password("too short").is_err());
        access.set_password("a good password").unwrap();
        let hash = access.password().unwrap().unwrap();
        assert!(hash.starts_with("$argon2id$") && is_password("a good password", &hash) && !is_password("a good passwore", &hash));

        let open = |hash: &str, now| access.open_session(hash, "Firefox", HOME, now).unwrap();
        let (name, secret) = open(&hash, 0).unwrap();
        assert_eq!(name, "web-1");
        assert!(access.check_token(&secret, HOME, 1).unwrap().is_none());
        let pass = access.check_session(&secret, HOME, 29 * DAY).unwrap().unwrap();
        // Being connected is using it
        assert!(access.is_valid(&pass, 58 * DAY));
        assert!(access.check_session(&secret, HOME, 87 * DAY).unwrap().is_some());
        assert!(access.check_session(&secret, HOME, 117 * DAY).unwrap().is_none());
        assert!(access.list(117 * DAY).unwrap().is_empty());

        // Names are not used again
        let (name, secret) = open(&hash, 117 * DAY).unwrap();
        assert_eq!((name.as_str(), access.list(117 * DAY).unwrap().len()), ("web-2", 1));
        assert_eq!(access.close_session(&secret).unwrap().as_deref(), Some("web-2"));
        assert_eq!(access.close_session(&secret).unwrap(), None);

        // The only session has the name of the old one of the same browser, but neither its secret nor its connections
        let (name, old) = open(&hash, 0).unwrap();
        let (_, other) = open(&hash, 0).unwrap();
        let connected = access.check_session(&old, HOME, 1).unwrap().unwrap();
        assert_eq!(access.open_only_session("another hash", "Firefox", HOME, 1, &old).unwrap(), None);
        assert!(access.check_session(&other, HOME, 1).unwrap().is_some());
        let (new_name, new) = access.open_only_session(&hash, "Firefox", HOME, 1, &old).unwrap().unwrap();
        assert_eq!((&new_name, access.list(1).unwrap().len()), (&name, 1));
        assert!(!access.is_valid(&connected, 1) && access.check_session(&new, HOME, 1).unwrap().is_some());
        assert!([&old, &other].iter().all(|secret| access.check_session(secret, HOME, 1).unwrap().is_none()));

        // Another password ends the sessions, and who was entering with the old one doesn't
        let (_, secret) = open(&hash, 0).unwrap();
        access.add("tui", 0).unwrap();
        access.set_password("another password").unwrap();
        assert!(access.check_session(&secret, HOME, 1).unwrap().is_none());
        assert_eq!(open(&hash, 0), None);
        assert_eq!(access.list(1).unwrap().len(), 1);
    }
}
