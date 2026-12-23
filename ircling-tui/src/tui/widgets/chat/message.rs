use chrono::{DateTime, Local, NaiveDate};
use crossterm::style::Color;
use ircling_proto::raw::{parse_ctcp, show_codes, show_name, strip_formatting};
use ircling_proto::{Direction, Kind, Line};

use crate::tui::links::show_urls;

/// A line of the log as people read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatMessage {
    FromUser {
        nick: String,
        text: String,
        ours: bool,
    },
    Action {
        nick: String,
        text: String,
    },
    Notice {
        nick: String,
        text: String,
    },
    Join {
        nick: String,
    },
    Leave {
        nick: String,
        reason: String,
    },
    Quit {
        nick: String,
        reason: String,
    },
    Kick {
        nick: String,
        kicked_by: String,
        reason: String,
    },
    Nick {
        old: String,
        new: String,
    },
    Mode {
        mode: String,
        changed_by: String,
    },
    Topic {
        topic: String,
        changed_by: String,
    },
    ChangeDay {
        date: NaiveDate,
    },
    Info {
        message: String,
    },
    /// Of the interface itself
    Note {
        message: String,
    },
    /// Exactly as it was on the network
    Raw {
        direction: Direction,
        text: String,
    },
}

impl ChatMessage {
    /// `None` if the line is not interesting to people.
    pub fn new(line: &Line, kind: Kind) -> Option<Self> {
        let nick = line.nick.clone().unwrap_or_default();
        let param = |i: usize| line.params.get(i).cloned().unwrap_or_default();
        let from = |i: usize| line.params.get(i..).unwrap_or_default().join(" ");
        let sent = line.direction == Direction::Out;

        let command = line.command.as_deref().unwrap_or_default();
        let message = match command {
            "PRIVMSG" | "NOTICE" => match parse_ctcp(&param(1)) {
                Some((ctcp, text)) if ctcp == "ACTION" => ChatMessage::Action { nick, text },
                Some((ctcp, args)) => ChatMessage::Info {
                    message: format!("CTCP {ctcp} from {nick} {args}"),
                },
                None if command == "PRIVMSG" => ChatMessage::FromUser {
                    nick,
                    text: param(1),
                    ours: sent,
                },
                None => ChatMessage::Notice { nick, text: param(1) },
            },
            "PING" | "PONG" => return None,
            // The server confirms what we ask for
            _ if sent => return None,
            "JOIN" => ChatMessage::Join { nick },
            "PART" => ChatMessage::Leave { nick, reason: param(1) },
            "QUIT" => ChatMessage::Quit { nick, reason: param(0) },
            "KICK" => ChatMessage::Kick {
                nick: param(1),
                kicked_by: nick,
                reason: param(2),
            },
            "NICK" => ChatMessage::Nick { old: nick, new: param(0) },
            "MODE" => ChatMessage::Mode {
                mode: from(1),
                changed_by: nick,
            },
            "TOPIC" => ChatMessage::Topic {
                topic: param(1),
                changed_by: nick,
            },
            "332" if kind == Kind::Channel => ChatMessage::Info {
                message: format!("Topic: {}", param(2)),
            },
            // Topic author, creation time, modes and names, which are shown elsewhere
            "333" | "329" | "324" | "353" | "366" if kind == Kind::Channel => return None,
            _ if command.len() == 3 && command.bytes().all(|b| b.is_ascii_digit()) => ChatMessage::Info { message: from(1) },
            _ if line.text.is_empty() => return None,
            _ => ChatMessage::Info { message: line.text.clone() },
        };
        Some(message)
    }

    /// The people in the text, in the order they appear in it.
    pub fn nicks(&self) -> Vec<&str> {
        let nicks: &[&String] = match self {
            ChatMessage::FromUser { nick, .. } | ChatMessage::Action { nick, .. } | ChatMessage::Notice { nick, .. } => &[nick],
            ChatMessage::Join { nick } | ChatMessage::Leave { nick, .. } | ChatMessage::Quit { nick, .. } => &[nick],
            ChatMessage::Kick { nick, kicked_by, .. } => &[nick, kicked_by],
            ChatMessage::Nick { old, new } => &[old, new],
            ChatMessage::Mode { changed_by, .. } | ChatMessage::Topic { changed_by, .. } => &[changed_by],
            _ => &[],
        };
        // Servers have a dot, which nicks can't have
        let is_person = |nick: &&str| !nick.is_empty() && !nick.contains('.');
        nicks.iter().map(|nick| nick.as_str()).filter(is_person).collect()
    }

    /// Color and text, without control characters. The names are as [`show_name`] gives them.
    pub fn render(&self) -> (Color, String) {
        let reason = |text: &str| if text.is_empty() { String::new() } else { format!(" ({text})") };
        let (color, text) = match self {
            ChatMessage::FromUser { nick, text, ours: false } => (Color::Reset, format!("<{}> {text}", show_name(nick))),
            ChatMessage::FromUser { nick, text, ours: true } => (Color::Cyan, format!("<{}> {text}", show_name(nick))),
            ChatMessage::Action { nick, text } => (Color::Magenta, format!("* {} {text}", show_name(nick))),
            ChatMessage::Notice { nick, text } => (Color::Yellow, format!("-{}- {text}", show_name(nick))),
            ChatMessage::Join { nick } => (Color::DarkGreen, format!("→ {} joined", show_name(nick))),
            ChatMessage::Leave { nick, reason: text } => (Color::DarkGrey, format!("← {} left{}", show_name(nick), reason(text))),
            ChatMessage::Quit { nick, reason: text } => (Color::DarkGrey, format!("← {} quit{}", show_name(nick), reason(text))),
            ChatMessage::Kick { nick, kicked_by, reason: text } => (
                Color::Red,
                format!("← {} was kicked by {}{}", show_name(nick), show_name(kicked_by), reason(text)),
            ),
            ChatMessage::Nick { old, new } => (Color::DarkGreen, format!("{} is now known as {}", show_name(old), show_name(new))),
            ChatMessage::Mode { mode, changed_by } => (Color::DarkGrey, format!("{} sets mode {}", show_name(changed_by), show_name(mode))),
            ChatMessage::Topic { topic, changed_by } => (Color::DarkGreen, format!("{} changed the topic to: {topic}", show_name(changed_by))),
            ChatMessage::ChangeDay { date } => (Color::Blue, format!("── {} ──", date.format("%Y-%m-%d"))),
            ChatMessage::Info { message } => (Color::DarkGrey, message.clone()),
            ChatMessage::Note { message } => (Color::Red, format!("! {message}")),
            ChatMessage::Raw { direction, text } => {
                let (color, arrow) = match direction {
                    Direction::In => (Color::DarkGrey, "<<<"),
                    Direction::Out => (Color::Cyan, ">>>"),
                };
                (color, format!("{arrow} {}", show_codes(text)))
            }
        };
        (color, show_urls(&strip_formatting(&text)))
    }
}

pub fn local_time(at: i64) -> DateTime<Local> {
    DateTime::from_timestamp_millis(at).unwrap_or_default().with_timezone(&Local)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(direction: Direction, text: &str) -> Option<String> {
        let line = Line::new(1, 0, direction, true, Some("me"), text.as_bytes());
        ChatMessage::new(&line, Kind::Channel).map(|message| message.render().1)
    }

    #[test]
    fn describes_lines() {
        for (text, expected) in [
            (":a!u@h PRIVMSG #c :\x02hi\x02 \x1b[2Jthere", Some("<a> hi [2Jthere")),
            (":a!u@h PRIVMSG #c :\x01ACTION waves\x01", Some("* a waves")),
            (":a!u@h KICK #c b :out", Some("← b was kicked by a (out)")),
            (":a!u@h MODE #c +ov b c", Some("a sets mode +ov b c")),
            (":a!u@h PART #c", Some("← a left")),
            (":srv 372 me :- motd", Some("- motd")),
            (":srv 366 me #c :End", None),
            ("PING :1", None),
            ("", None),
            (":broken", Some(":broken")),
        ] {
            assert_eq!(show(Direction::In, text).as_deref(), expected, "{text}");
        }
        assert_eq!(show(Direction::Out, "PRIVMSG #c :hi").as_deref(), Some("<me> hi"));
        assert_eq!(show(Direction::Out, "MODE #c"), None);
        let deceiving = ":a\u{200b}!u@h PRIVMSG #c :\u{202e}x http://a/\u{200b}b \u{200b}";
        assert_eq!(show(Direction::In, deceiving).as_deref(), Some("<a·> x http://a/%E2%80%8Bb \u{200b}"));
    }
}
