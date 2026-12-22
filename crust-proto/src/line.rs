//! A line of the log and the checksum of several of them.

use base64::prelude::{Engine, BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::raw::{decode, RawMessage};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    In,
    Out,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::In => "in",
            Direction::Out => "out",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "in" => Some(Direction::In),
            "out" => Some(Direction::Out),
            _ => None,
        }
    }
}

/// A line as it was on the network, plus what can be read from it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Line {
    /// Position in the conversation: 1, 2, 3...
    pub seq: u64,
    /// Milliseconds since 1970, in UTC
    pub at: i64,
    pub direction: Direction,
    /// False if the connection ended in the middle of the line
    pub complete: bool,
    pub text: String,
    /// The original bytes in base64, only if they are not `text` in UTF-8
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,

    /// Who sent it: a user, the server or, in what we sent, our nick at that time
    pub nick: Option<String>,
    pub user: Option<String>,
    pub host: Option<String>,
    /// `None` if the line is malformed
    pub command: Option<String>,
    pub params: Vec<String>,
}

impl Line {
    /// `sender` is our nick, in what we sent.
    pub fn new(seq: u64, at: i64, direction: Direction, complete: bool, sender: Option<&str>, bytes: &[u8]) -> Self {
        let text = decode(bytes);
        let raw = (text.as_bytes() != bytes).then(|| BASE64_STANDARD.encode(bytes));
        let message = RawMessage::parse(&text);
        let (source, command, params) = match message {
            Some(message) => (message.source.unwrap_or_default(), Some(message.command), message.params),
            None => Default::default(),
        };
        let nick = match direction {
            Direction::In => Some(source.nick).filter(|nick| !nick.is_empty()),
            Direction::Out => sender.map(String::from),
        };
        Self {
            seq,
            at,
            direction,
            complete,
            text,
            raw,
            nick,
            user: source.user,
            host: source.host,
            command,
            params,
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        let raw = self.raw.as_ref().and_then(|raw| BASE64_STANDARD.decode(raw).ok());
        raw.unwrap_or_else(|| self.text.clone().into_bytes())
    }

    /// Our nick, in what we sent. With the other arguments of [`Line::new`], makes the same line.
    pub fn sender(&self) -> Option<&str> {
        match self.direction {
            Direction::In => None,
            Direction::Out => self.nick.as_deref(),
        }
    }
}

/// SHA-256, in hexadecimal, of the concatenation of this for each line, in order:
///
/// `<seq> <at> <in|out> <1 if complete, else 0> <our nick if out, else -> <number of bytes>\n<bytes>\n`
#[derive(Default)]
pub struct Checksum(Sha256);

impl Checksum {
    pub fn add(&mut self, line: &Line) {
        let bytes = line.bytes();
        let Line { seq, at, complete, .. } = line;
        let direction = line.direction.as_str();
        let sender = line.sender().unwrap_or("-");
        self.0.update(format!("{seq} {at} {direction} {} {sender} {}\n", *complete as u8, bytes.len()));
        self.0.update(bytes);
        self.0.update("\n");
    }

    pub fn finish(self) -> String {
        self.0.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn of<'a>(lines: impl IntoIterator<Item = &'a Line>) -> String {
        let mut checksum = Self::default();
        lines.into_iter().for_each(|line| checksum.add(line));
        checksum.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_original_bytes() {
        for bytes in [b":a!u@h PRIVMSG #c :ol\xe1".as_slice(), "olá".as_bytes(), b"a\0b", b"", b":broken"] {
            let line = Line::new(1, 2, Direction::In, true, None, bytes);
            assert_eq!(line.bytes(), bytes);
            let json = serde_json::to_string(&line).unwrap();
            assert_eq!(serde_json::from_str::<Line>(&json).unwrap(), line);
        }
        let line = Line::new(1, 2, Direction::In, true, None, b":a!u@h PRIVMSG #c :ol\xe1");
        assert_eq!(line.params, ["#c", "olá"]);
        assert_eq!(line.nick.as_deref(), Some("a"));
    }

    #[test]
    fn checksum_sees_every_field() {
        let base = Line::new(1, 2, Direction::Out, true, Some("me"), b"NICK x");
        // printf '1 2 out 1 me 6\nNICK x\n' | sha256sum
        assert_eq!(Checksum::of([&base]), "07025e758fc45b2cd803c37734b9c3310fa6e39616fc740ada49672530d573d1");
        let changed = [
            Line::new(2, 2, Direction::Out, true, Some("me"), b"NICK x"),
            Line::new(1, 3, Direction::Out, true, Some("me"), b"NICK x"),
            Line::new(1, 2, Direction::In, true, None, b"NICK x"),
            Line::new(1, 2, Direction::Out, false, Some("me"), b"NICK x"),
            Line::new(1, 2, Direction::Out, true, Some("you"), b"NICK x"),
            Line::new(1, 2, Direction::Out, true, Some("me"), b"NICK y"),
        ];
        for line in changed {
            assert_ne!(Checksum::of([&line]), Checksum::of([&base]));
        }
    }
}
