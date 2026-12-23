//! Parsing of the IRC wire format: `[@tags] [:source] COMMAND params... [:trailing]`.

use std::fmt;

/// Who sent a message. For servers only `nick` is filled, with the server name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Source {
    pub nick: String,
    pub user: Option<String>,
    pub host: Option<String>,
}

impl Source {
    pub fn parse(text: &str) -> Self {
        let (rest, host) = match text.split_once('@') {
            Some((rest, host)) => (rest, Some(host.to_string())),
            None => (text, None),
        };
        let (nick, user) = match rest.split_once('!') {
            Some((nick, user)) => (nick, Some(user.to_string())),
            None => (rest, None),
        };
        Self {
            nick: nick.to_string(),
            user,
            host,
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", if self.nick.is_empty() { "*" } else { &self.nick })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMessage {
    pub tags: Vec<(String, String)>,
    pub source: Option<Source>,
    pub command: String,
    pub params: Vec<String>,
}

impl RawMessage {
    /// Parses one line, without the line terminator. Returns `None` if there is no command.
    pub fn parse(line: &str) -> Option<Self> {
        let mut rest = line.trim_start_matches(' ');

        let mut tags = Vec::new();
        if let Some(tagged) = rest.strip_prefix('@') {
            let (list, after) = tagged.split_once(' ')?;
            for tag in list.split(';').filter(|tag| !tag.is_empty()) {
                let (key, value) = tag.split_once('=').unwrap_or((tag, ""));
                tags.push((key.to_string(), unescape_tag(value)));
            }
            rest = after.trim_start_matches(' ');
        }

        let mut source = None;
        if let Some(sourced) = rest.strip_prefix(':') {
            let (text, after) = sourced.split_once(' ')?;
            source = Some(Source::parse(text));
            rest = after.trim_start_matches(' ');
        }

        let (command, mut rest) = rest.split_once(' ').unwrap_or((rest, ""));
        if command.is_empty() {
            return None;
        }

        let mut params = Vec::new();
        loop {
            rest = rest.trim_start_matches(' ');
            if rest.is_empty() {
                break;
            }
            if let Some(trailing) = rest.strip_prefix(':') {
                params.push(trailing.to_string());
                break;
            }
            let (param, after) = rest.split_once(' ').unwrap_or((rest, ""));
            params.push(param.to_string());
            rest = after;
        }

        Some(Self {
            tags,
            source,
            command: command.to_ascii_uppercase(),
            params,
        })
    }
}

fn unescape_tag(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.push(ch);
            continue;
        }
        match chars.next() {
            Some(':') => result.push(';'),
            Some('s') => result.push(' '),
            Some('r') => result.push('\r'),
            Some('n') => result.push('\n'),
            Some(other) => result.push(other),
            None => {}
        }
    }
    result
}

/// Splits a CTCP message in command and arguments.
pub fn parse_ctcp(text: &str) -> Option<(String, String)> {
    let body = text.strip_prefix('\x01')?;
    // Some clients leave out the closing delimiter
    let body = body.strip_suffix('\x01').unwrap_or(body);
    let (command, args) = body.split_once(' ').unwrap_or((body, ""));
    if command.is_empty() {
        return None;
    }
    Some((command.to_ascii_uppercase(), args.to_string()))
}

/// Removes mIRC formatting and every other control character, so that text from
/// the network can't send escape sequences to the terminal.
pub fn strip_formatting(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x03' {
            // Color: \x03[fg[,bg]], up to two digits each
            let mut digits = 0;
            while digits < 2 && chars.next_if(char::is_ascii_digit).is_some() {
                digits += 1;
            }
            let mut ahead = chars.clone();
            if digits > 0 && ahead.next() == Some(',') && ahead.next().is_some_and(|c| c.is_ascii_digit()) {
                chars.next();
                chars.next();
                chars.next_if(char::is_ascii_digit);
            }
        } else if !ch.is_control() && !reorders(ch) {
            result.push(ch);
        }
    }
    result
}

/// Characters that make the text around them be shown in another order, as in a file name with the end in the middle.
/// Languages written from right to left don't depend on them.
pub fn reorders(ch: char) -> bool {
    matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Characters that are not seen. Some languages and emojis need them, but they can make two names look the same.
pub fn is_invisible(ch: char) -> bool {
    matches!(ch,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{2065}' | '\u{206a}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}' | '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}')
}

/// A name with a dot in place of what can't be seen, so that it doesn't look like another one.
pub fn show_name(name: &str) -> String {
    name.chars().map(|ch| if reorders(ch) || is_invisible(ch) { '·' } else { ch }).collect()
}

/// A text with the codes of what can't be seen, except the formatting.
pub fn show_codes(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for ch in text.chars() {
        match reorders(ch) || is_invisible(ch) {
            true => result += &format!("<U+{:04X}>", ch as u32),
            false => result.push(ch),
        }
    }
    result
}

/// IRC doesn't define an encoding. What is not UTF-8 is most likely Latin-1.
pub fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|b| *b as char).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_what_deceives() {
        assert_eq!(strip_formatting("a_\u{202e}gpj.exe\u{2069} שלום 👩\u{200d}💻"), "a_gpj.exe שלום 👩\u{200d}💻");
        assert_eq!(show_name("an\u{200b}a\u{202e}é"), "an·a·é");
        assert_eq!(show_codes("a\u{202e}b\u{200b}\x02"), "a<U+202E>b<U+200B>\x02");
    }

    #[test]
    fn parses_every_part_of_a_line() {
        let raw = RawMessage::parse(r"@time=12:00;note=a\sb\:c;flag :nick!user@host privmsg  #chan :hello : world ").unwrap();
        assert_eq!(raw.tags[1], ("note".to_string(), "a b;c".to_string()));
        assert_eq!(raw.tags[2], ("flag".to_string(), String::new()));
        assert_eq!(raw.source.unwrap(), Source::parse("nick!user@host"));
        assert_eq!(raw.command, "PRIVMSG");
        assert_eq!(raw.params, ["#chan", "hello : world "]);
    }

    #[test]
    fn keeps_an_empty_trailing_param() {
        assert_eq!(RawMessage::parse("TOPIC #c :").unwrap().params, ["#c", ""]);
    }

    #[test]
    fn decodes_latin1() {
        assert_eq!(decode(b"ol\xe1"), "olá");
        assert_eq!(decode("olá".as_bytes()), "olá");
    }
}
