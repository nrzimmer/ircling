//! Keeps passwords out of what we report and store.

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
        ] {
            assert_eq!(hide(line), line);
        }
    }
}
