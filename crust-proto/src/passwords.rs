//! Keeps passwords, and the keys of channels, out of what we report and store.

use crate::raw::RawMessage;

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

/// Cuts a line after some of the parameters, and puts `***` in place of the others.
fn hide_after(line: &str, message: &RawMessage, params: usize) -> String {
    let before = usize::from(line.trim_start().starts_with('@')) + usize::from(message.source.is_some()) + 1;
    let mut end = 0;
    for _ in 0..before + params {
        let start = end + line[end..].len() - line[end..].trim_start_matches(' ').len();
        end = line[start..].find(' ').map_or(line.len(), |i| start + i);
    }
    format!("{} ***", &line[..end])
}

/// Hides the key in modes such as `+k key`. Which of the others have an argument depends on the server, so if
/// there are several all the arguments are hidden.
fn hide_key(line: &str, message: &RawMessage) -> Option<String> {
    let position = match message.command.as_str() {
        "MODE" => 1,
        // The answer with the modes of a channel
        "324" => 2,
        _ => return None,
    };
    let mut words = message.params.get(position..)?.iter().flat_map(|param| param.split_whitespace());
    let has_key = words.next()?.contains('k') && words.next().is_some();
    has_key.then(|| hide_after(line, message, position + 1))
}

/// Replaces the key of a channel in a line we received with `***`. `None` if there isn't one.
pub fn hide_received(line: &str) -> Option<String> {
    hide_key(line, &RawMessage::parse(line)?)
}

/// Replaces what may be a password in a line we send with `***`.
pub fn hide(line: &str) -> String {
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
        ("JOIN", [_, _, ..]) => Some(hide_after(line, &message, 1)),
        ("MODE", _) => hide_key(line, &message),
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

#[cfg(test)]
mod tests {
    use super::*;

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
            ("JOIN #a,#b secret,other", "JOIN #a,#b ***"),
            ("join  #a :secret", "join  #a ***"),
            ("MODE #a +k secret", "MODE #a +k ***"),
            ("MODE #a -k+o secret me", "MODE #a -k+o ***"),
        ] {
            assert_eq!(hide(line), expected);
        }
        for line in [
            "AUTHENTICATE PLAIN",
            "AUTHENTICATE +",
            "PRIVMSG NickServ :INFO someone",
            "PRIVMSG Q@CServe.quakenet.org :CHALLENGE",
            "PRIVMSG #c :identify with your heart",
            "privmsg  friend :hi",
            "JOIN #a,#b",
            "MODE #a +o k",
            "MODE #a +k",
        ] {
            assert_eq!(hide(line), line);
        }
    }

    #[test]
    fn hides_keys_in_what_we_receive() {
        for (line, expected) in [
            (":a!u@h MODE #c +k secret", ":a!u@h MODE #c +k ***"),
            ("@time=1 :a!u@h MODE #c +k :secret", "@time=1 :a!u@h MODE #c +k ***"),
            (":a!u@h MODE #c :+k secret", ":a!u@h MODE #c :+k ***"),
            (":srv 324 me #c +ntlk 10 secret", ":srv 324 me #c +ntlk ***"),
        ] {
            assert_eq!(hide_received(line).as_deref(), Some(expected));
        }
        for line in [
            ":srv 324 me #c +nt",
            ":a!u@h MODE #c +o kim",
            ":a!u@h JOIN #c account :Name",
            ":a!u@h PRIVMSG #c :MODE #c +k x",
            "",
        ] {
            assert_eq!(hide_received(line), None);
        }
    }
}
