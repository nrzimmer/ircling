//! What the daemon and its clients say to each other, as JSON over a WebSocket. See PROTOCOL.md.

use std::fmt;

use serde::{Deserialize, Serialize};

pub use duration::lasted;
pub use line::{Checksum, Direction, Line};

mod duration;
pub mod files;
mod line;
pub mod passwords;
pub mod raw;

/// Changes when a client made for the previous version would stop working.
pub const VERSION: u32 = 1;
/// The daemon keeps the checksum of each full block of lines: 1 to 256, 257 to 512...
pub const BLOCK: u64 = 256;
pub const DEFAULT_PORT: u16 = 7667;

/// What a client sends. The daemon answers each one with the same `id`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Request {
    pub id: u64,
    pub request: Command,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// Must be the first one.
    Hello {
        version: u32,
        /// Of a program. Pages don't send it, since they have the cookie of the login.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },

    /// Connects to a network of the configuration, leaving the current one.
    Connect {
        network: String,
    },
    Disconnect,
    /// Adds a network, or changes the one with the same name.
    SetNetwork {
        network: Network,
    },

    Join {
        channel: String,
        key: Option<String>,
    },
    Part {
        conversation: u64,
        reason: String,
    },
    /// Opens a private conversation.
    Query {
        nick: String,
    },
    /// Takes a conversation out of the list, without erasing anything. It comes back with a new message.
    Close {
        conversation: u64,
    },
    /// Sends a message, or a `/me` if `action`.
    Send {
        conversation: u64,
        text: String,
        #[serde(default)]
        action: bool,
    },
    Nick {
        nick: String,
    },
    Topic {
        conversation: u64,
        topic: String,
    },
    /// Sends a line to the server exactly as given.
    Raw {
        line: String,
    },

    /// Reads the log of a conversation. If the lines are more than the limit, returns the newest ones.
    Log {
        conversation: u64,
        range: Range,
        limit: Option<u64>,
    },
    /// Checks the lines that the client has at the end of its copy, and brings what came later.
    Sync {
        conversation: u64,
        from: u64,
        to: u64,
        checksum: String,
        since: Option<i64>,
    },
    /// The checksums of several intervals, inclusive.
    Checksum {
        conversation: u64,
        ranges: Vec<(u64, u64)>,
    },
    MarkRead {
        conversation: u64,
        seq: u64,
    },

    /// Who is connected to the daemon and who was before. Pages have to give the password again.
    Sessions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
    },
    /// Ends the sessions of all the browsers, even of the one that asks. Pages have to give the password again.
    LogOutPages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
    },
}

/// Leaves out the secrets, since requests may be printed.
impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let json = match self {
            Command::Hello { .. } => return write!(f, "Hello"),
            Command::Raw { .. } => return write!(f, "Raw"),
            Command::Sessions { .. } => return write!(f, "Sessions"),
            Command::LogOutPages { .. } => return write!(f, "LogOutPages"),
            _ => serde_json::to_string(self).unwrap_or_default(),
        };
        f.write_str(&json)
    }
}

/// Which lines to read from the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Range {
    /// From a time on, in milliseconds since 1970
    Since(i64),
    /// Before a line
    Before(u64),
    /// After a line
    After(u64),
    Between {
        from: u64,
        to: u64,
    },
}

/// What the daemon sends.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Response {
        id: u64,
        response: Response,
    },
    /// `id` is null if the request could not be read.
    Error {
        id: Option<u64>,
        code: ErrorCode,
        message: String,
    },
    Event {
        event: Event,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Wrong token, no session, or no `hello`. The daemon closes the connection.
    Unauthorized,
    /// Not the version of the daemon. It closes the connection.
    Version,
    /// Malformed request or parameter
    Invalid,
    NotFound,
    /// The password that a request needs is wrong or missing, or there were too many wrong ones
    Password,
    /// There is no connection to the network of the conversation
    NotConnected,
    /// Something failed in the daemon
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Hello(Hello),
    /// Done, or accepted: what it causes on IRC arrives as events.
    Ok,
    Query {
        conversation: u64,
    },
    Log(Log),
    Sync {
        /// Whether the checksum matches. If not, `log` starts at `from`, to replace what the client has.
        valid: bool,
        log: Log,
    },
    Checksum {
        checksums: Vec<String>,
    },
    Sessions(Sessions),
    LoggedOut {
        /// How many browsers
        count: u64,
    },
}

/// The connections to the daemon, the newest ones first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Sessions {
    pub connected: Vec<Visit>,
    /// The last ones that ended
    pub history: Vec<Visit>,
}

/// A connection of a client to the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Visit {
    /// The one of `irclingd access list`
    pub name: String,
    /// What it is, such as the browser
    pub what: String,
    /// Where it came from
    pub address: String,
    pub since: i64,
    /// When it ended. Not known if the daemon stopped before it.
    pub until: Option<i64>,
    /// It is the client that asked
    #[serde(default)]
    pub own: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Hello {
    pub version: u32,
    /// Changes if the log is replaced by another one, which makes all the copies useless
    pub database: String,
    /// Lines in each block with a stored checksum
    pub block: u64,
    /// The most lines in a response
    pub max_lines: u64,
    pub status: Status,
    pub networks: Vec<Network>,
    pub conversations: Vec<Conversation>,
    pub members: Vec<Members>,
}

/// Lines in order and without gaps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Log {
    pub lines: Vec<Line>,
    /// There are fewer lines than requested because of `max_lines`
    pub limited: bool,
    pub max_lines: u64,
    /// There is nothing older than these lines
    pub end: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Status {
        status: Status,
    },
    Networks {
        networks: Vec<Network>,
    },
    /// New or changed conversation. If it is not `joined`, it no longer has members.
    Conversation {
        conversation: Conversation,
    },
    Members(Members),
    Lines {
        conversation: u64,
        lines: Vec<Line>,
    },
    Read {
        conversation: u64,
        seq: u64,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Connection {
    #[default]
    Disconnected,
    Connecting,
    /// Accepted by the server
    Online,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Status {
    /// The network we want to be connected to
    pub network: Option<String>,
    pub connection: Connection,
    pub nick: Option<String>,
    /// The account we are logged in to
    pub account: Option<String>,
    /// What is wrong, such as why the connection ended or the login failed
    pub problem: Option<String>,
    /// What may make the log lose lines, or already did. Unlike a problem, it has nothing to do with the network
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// When the daemon will try to connect again
    pub retry_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Network {
    pub name: String,
    pub address: String,
    pub port: u16,
    pub tls: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// What is only between us and the server
    Server,
    Channel,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Conversation {
    pub id: u64,
    pub network: String,
    pub kind: Kind,
    /// Channel or nick. For the server, the network.
    pub name: String,
    /// Should be in the list
    pub open: bool,
    /// We are in the channel now
    pub joined: bool,
    pub topic: String,
    /// Channel modes, as in `+nt`
    pub modes: String,
    /// The last line, 0 if there are none
    pub last: u64,
    /// The last line marked as read
    pub read: u64,
    /// Messages after `read`, at most 1000
    pub unread: u64,
}

/// Changes in the members of a channel. In the greeting, all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Members {
    pub conversation: u64,
    /// New or changed
    pub set: Vec<Member>,
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Member {
    pub nick: String,
    /// Highest rank, such as `@`
    pub symbol: Option<char>,
}

impl Line {
    /// Whether it counts as unread.
    pub fn is_message(&self) -> bool {
        self.direction == Direction::In && self.command.as_deref() == Some("PRIVMSG")
    }
}
