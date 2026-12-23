//! The messages of a server, with a meaning.

use std::fmt;

use ircling_proto::raw::{parse_ctcp, strip_formatting, RawMessage, Source};

use crate::repliestypes::Replies;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerMessage {
    Ping {
        token: String,
    },
    Pong {
        token: String,
    },
    PrivMsg {
        from: Source,
        dest: String,
        message: String,
    },
    /// A `/me`, sent on the wire as a CTCP ACTION.
    Action {
        from: Source,
        dest: String,
        message: String,
    },
    Ctcp {
        from: Source,
        dest: String,
        command: String,
        args: String,
    },
    CtcpReply {
        from: Source,
        dest: String,
        command: String,
        args: String,
    },
    Notice {
        from: Source,
        dest: String,
        message: String,
    },
    Mode {
        from: Source,
        dest: String,
        mode: String,
        args: Vec<String>,
    },
    Join {
        who: Source,
        channel: String,
    },
    Part {
        who: Source,
        channel: String,
        message: String,
    },
    Quit {
        who: Source,
        message: String,
    },
    Nick {
        who: Source,
        new_nick: String,
    },
    Kick {
        from: Source,
        channel: String,
        nick: String,
        message: String,
    },
    Topic {
        from: Source,
        channel: String,
        topic: String,
    },
    Invite {
        from: Source,
        nick: String,
        channel: String,
    },
    Error {
        message: String,
    },
    /// Capability negotiation. `params` starts after the subcommand.
    Cap {
        subcommand: String,
        params: Vec<String>,
    },
    Authenticate {
        data: String,
    },
    /// `params[0]` is the target of the reply, normally our own nick.
    Numeric {
        number: u16,
        reply: Replies,
        params: Vec<String>,
    },
    /// Anything unknown or missing required parameters.
    Misc {
        data: String,
    },
}

impl ServerMessage {
    pub fn parse(line: &str) -> Self {
        RawMessage::parse(line)
            .and_then(Self::from_raw)
            .unwrap_or_else(|| ServerMessage::Misc { data: line.to_string() })
    }

    fn from_raw(raw: RawMessage) -> Option<Self> {
        let from = raw.source.unwrap_or_default();

        if raw.command.len() == 3 && raw.command.bytes().all(|b| b.is_ascii_digit()) {
            return Some(ServerMessage::Numeric {
                number: raw.command.parse().ok()?,
                reply: Replies::from_str(&raw.command),
                params: raw.params,
            });
        }

        let mut params = raw.params.into_iter();
        let message = match raw.command.as_str() {
            "PING" => ServerMessage::Ping { token: params.next()? },
            // PONG <server> <token>
            "PONG" => ServerMessage::Pong { token: params.last()? },
            "PRIVMSG" => {
                let dest = params.next()?;
                let message = params.next()?;
                match parse_ctcp(&message) {
                    Some((command, args)) if command == "ACTION" => ServerMessage::Action { from, dest, message: args },
                    Some((command, args)) => ServerMessage::Ctcp { from, dest, command, args },
                    None => ServerMessage::PrivMsg { from, dest, message },
                }
            }
            "NOTICE" => {
                let dest = params.next()?;
                let message = params.next()?;
                match parse_ctcp(&message) {
                    Some((command, args)) => ServerMessage::CtcpReply { from, dest, command, args },
                    None => ServerMessage::Notice { from, dest, message },
                }
            }
            "MODE" => ServerMessage::Mode {
                from,
                dest: params.next()?,
                mode: params.next()?,
                args: params.collect(),
            },
            "JOIN" => ServerMessage::Join {
                who: from,
                channel: params.next()?,
            },
            "PART" => ServerMessage::Part {
                who: from,
                channel: params.next()?,
                message: params.next().unwrap_or_default(),
            },
            "QUIT" => ServerMessage::Quit {
                who: from,
                message: params.next().unwrap_or_default(),
            },
            "NICK" => ServerMessage::Nick {
                who: from,
                new_nick: params.next()?,
            },
            "KICK" => ServerMessage::Kick {
                from,
                channel: params.next()?,
                nick: params.next()?,
                message: params.next().unwrap_or_default(),
            },
            "TOPIC" => ServerMessage::Topic {
                from,
                channel: params.next()?,
                topic: params.next().unwrap_or_default(),
            },
            "INVITE" => ServerMessage::Invite {
                from,
                nick: params.next()?,
                channel: params.next()?,
            },
            // CAP <nick> <subcommand> ...
            "CAP" => ServerMessage::Cap {
                subcommand: params.nth(1)?.to_ascii_uppercase(),
                params: params.collect(),
            },
            "AUTHENTICATE" => ServerMessage::Authenticate { data: params.next()? },
            "ERROR" => ServerMessage::Error {
                message: params.next().unwrap_or_default(),
            },
            _ => return None,
        };
        Some(message)
    }
}

/// Plain text form, safe to print.
impl fmt::Display for ServerMessage {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let reason = |text: &str| if text.is_empty() { String::new() } else { format!(" ({text})") };
        let text = match self {
            ServerMessage::Ping { token } => format!("PING {token}"),
            ServerMessage::Pong { token } => format!("PONG {token}"),
            ServerMessage::PrivMsg { from, dest, message } => format!("[{dest}] <{from}> {message}"),
            ServerMessage::Action { from, dest, message } => format!("[{dest}] * {from} {message}"),
            ServerMessage::Ctcp { from, command, args, .. } => format!("CTCP {command} from {from}: {args}"),
            ServerMessage::CtcpReply { from, command, args, .. } => format!("CTCP {command} reply from {from}: {args}"),
            ServerMessage::Notice { from, dest, message } => format!("[{dest}] -{from}- {message}"),
            ServerMessage::Mode { from, dest, mode, args } => format!("[{dest}] {from} sets mode {mode} {}", args.join(" ")),
            ServerMessage::Join { who, channel } => format!("[{channel}] {who} joined"),
            ServerMessage::Part { who, channel, message } => format!("[{channel}] {who} left{}", reason(message)),
            ServerMessage::Quit { who, message } => format!("{who} quit{}", reason(message)),
            ServerMessage::Nick { who, new_nick } => format!("{who} is now known as {new_nick}"),
            ServerMessage::Kick { from, channel, nick, message } => format!("[{channel}] {nick} was kicked by {from}{}", reason(message)),
            ServerMessage::Topic { from, channel, topic } => format!("[{channel}] {from} changed the topic to: {topic}"),
            ServerMessage::Invite { from, nick, channel } => format!("{from} invited {nick} to {channel}"),
            ServerMessage::Error { message } => format!("ERROR: {message}"),
            ServerMessage::Cap { subcommand, params } => format!("CAP {subcommand} {}", params.join(" ")),
            ServerMessage::Authenticate { data } => format!("AUTHENTICATE {data}"),
            ServerMessage::Numeric { params, .. } => params.get(1..).unwrap_or_default().join(" "),
            ServerMessage::Misc { data } => format!("<<< {data}"),
        };
        f.write_str(&strip_formatting(&text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_lines_become_misc() {
        for line in ["", ":", ":source", "@tag", "PRIVMSG", "PRIVMSG #c", "KICK #c", "WHATEVER x"] {
            assert_eq!(ServerMessage::parse(line), ServerMessage::Misc { data: line.to_string() });
        }
    }

    #[test]
    fn recognizes_ctcp() {
        assert!(matches!(ServerMessage::parse(":a PRIVMSG #c :\x01ACTION waves\x01"),
            ServerMessage::Action { message, .. } if message == "waves"));
        assert!(matches!(ServerMessage::parse(":a PRIVMSG me :\x01VERSION\x01"),
            ServerMessage::Ctcp { command, .. } if command == "VERSION"));
    }

    #[test]
    fn display_has_no_control_characters() {
        let shown = ServerMessage::parse(":a PRIVMSG #c :\x02b\x02 \x0304,12red\x03 1\x1b[2J, \x033,x").to_string();
        assert_eq!(shown, "[#c] <a> b red 1[2J, ,x");
    }
}
