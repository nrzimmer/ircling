// The initial version of this file is "heavily based on"/"copied from" Tsoding 4at chat client.
// Project: https://github.com/tsoding/4at
// File: https://github.com/tsoding/4at/blob/789976acf2764bd4733b05f7d06f2cc889c1cc4c/src/client.rs
//
// For more information:
//
// Youtube playlist about the project: https://www.youtube.com/watch?v=qmmQAAJzM54&list=PLpM-Dvs8t0VZ1tPn-Qqdro3p_5s1HuMyF
// Twitch: https://www.twitch.tv/tsoding

use crust_proto::{Command as Request, Kind, Network};

use crate::model::Model;
use crate::tui::commands::CmdErr::*;
use crate::tui::commands::CmdOk::*;

#[derive(Debug, PartialEq)]
pub enum CmdOk {
    Ran,
    Print(Vec<String>),
    /// Shows or hides what is normally not shown
    ToggleRaw,
    Help,
    Quit,
}

#[derive(Debug)]
pub enum CmdErr {
    InvalidCommand(String),
    /// With the right way to use it
    InvalidParameters(&'static str),
    /// The command needs a channel or private conversation
    WrongConversation,
    Cache(rusqlite::Error),
}

impl From<rusqlite::Error> for CmdErr {
    fn from(error: rusqlite::Error) -> Self {
        Cache(error)
    }
}

pub type CommandResult = Result<CmdOk, CmdErr>;
type CommandFunc = fn(&mut Model, &str) -> CommandResult;

struct Command {
    names: &'static [&'static str],
    description: &'static str,
    signature: &'static str,
    run: CommandFunc,
}

const COMMANDS: &[Command] = &[
    Command {
        names: &["connect"],
        description: "Connect to a network, or to a server. With + before the port, uses TLS",
        signature: "/connect <network> | <host> [+]<port>",
        run: connect,
    },
    Command {
        names: &["c"],
        description: "Connect to QuakeNet",
        signature: "/c",
        run: connect_quakenet,
    },
    Command {
        names: &["disconnect"],
        description: "Leave the network",
        signature: "/disconnect",
        run: |model, _| {
            model.act(Request::Disconnect);
            Ok(Ran)
        },
    },
    Command {
        names: &["networks"],
        description: "List the networks",
        signature: "/networks",
        run: networks,
    },
    Command {
        names: &["join", "j"],
        description: "Join a channel",
        signature: "/join <channel> [key]",
        run: join,
    },
    Command {
        names: &["part", "leave"],
        description: "Leave this channel",
        signature: "/part [reason]",
        run: part,
    },
    Command {
        names: &["query", "msg"],
        description: "Open a private conversation",
        signature: "/query <nick> [message]",
        run: query,
    },
    Command {
        names: &["close"],
        description: "Take this conversation out of the list. Nothing is erased",
        signature: "/close",
        run: close,
    },
    Command {
        names: &["me"],
        description: "Say what you are doing",
        signature: "/me <action>",
        run: me,
    },
    Command {
        names: &["nick"],
        description: "Change your nick",
        signature: "/nick <nick>",
        run: nick,
    },
    Command {
        names: &["topic"],
        description: "Change the topic of this channel",
        signature: "/topic <topic>",
        run: topic,
    },
    Command {
        names: &["raw", "quote"],
        description: "Send a line to the server as it is",
        signature: "/raw <line>",
        run: raw,
    },
    Command {
        names: &["log"],
        description: "Show every line as it was on the network, or go back to normal",
        signature: "/log",
        run: |_, _| Ok(ToggleRaw),
    },
    Command {
        names: &["help", "h"],
        description: "Open this help, or explain a command",
        signature: "/help [command]",
        run: help,
    },
    Command {
        names: &["quit", "q"],
        description: "Close the interface. You stay connected to the network",
        signature: "/quit",
        run: |_, _| Ok(Quit),
    },
];

/// Runs a command, or says something in the current conversation.
pub fn try_run(model: &mut Model, prompt: &str) -> CommandResult {
    match prompt.strip_prefix('/') {
        // To say something that starts with /
        Some(text) if text.starts_with('/') => say(model, text, false),
        None => say(model, prompt, false),
        Some(text) => {
            let (name, argument) = text.split_once(' ').unwrap_or((text, ""));
            match find_command(name) {
                Some(command) => (command.run)(model, argument.trim()),
                None => Err(InvalidCommand(format!("/{name}"))),
            }
        }
    }
}

fn find_command(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.names.contains(&name))
}

fn usage(name: &str) -> CmdErr {
    InvalidParameters(find_command(name).map_or("", |command| command.signature))
}

/// The current conversation, if there is someone in it.
fn conversation(model: &Model) -> Result<u64, CmdErr> {
    match model.current() {
        Some(chat) if chat.info.kind != Kind::Server => Ok(chat.info.id),
        _ => Err(WrongConversation),
    }
}

fn channel(model: &Model) -> Result<u64, CmdErr> {
    match model.current() {
        Some(chat) if chat.info.kind == Kind::Channel => Ok(chat.info.id),
        _ => Err(WrongConversation),
    }
}

fn say(model: &mut Model, text: &str, action: bool) -> CommandResult {
    if text.trim().is_empty() {
        return Ok(Ran);
    }
    let conversation = conversation(model)?;
    model.act(Request::Send {
        conversation,
        text: text.to_string(),
        action,
    });
    Ok(Ran)
}

fn connect(model: &mut Model, argument: &str) -> CommandResult {
    let chunks: Vec<&str> = argument.split_whitespace().collect();
    match chunks[..] {
        [name] => model.act(Request::Connect { network: name.to_string() }),
        [host, port] => {
            let (tls, port) = match port.strip_prefix('+') {
                Some(port) => (true, port),
                None => (false, port),
            };
            let port = port.parse().ok().filter(|port| *port > 0).ok_or_else(|| usage("connect"))?;
            // The configuration may have a better name for it
            let known = model.networks.iter().find(|network| network.address.eq_ignore_ascii_case(host));
            let name = known.map_or(host, |network| &network.name).to_string();
            model.connect(Network {
                name,
                address: host.to_string(),
                port,
                tls,
            });
        }
        _ => return Err(usage("connect")),
    }
    Ok(Ran)
}

fn connect_quakenet(model: &mut Model, _: &str) -> CommandResult {
    match model.networks.iter().find(|network| network.name.eq_ignore_ascii_case("quakenet")).cloned() {
        Some(network) => model.connect(network),
        None => model.connect(Network {
            name: "QuakeNet".to_string(),
            address: "irc.quakenet.org".to_string(),
            port: 6667,
            tls: false,
        }),
    }
    Ok(Ran)
}

fn networks(model: &mut Model, _: &str) -> CommandResult {
    let list = model.networks.iter().map(|network| {
        let tls = if network.tls { "+" } else { "" };
        format!("{}: {} {tls}{}", network.name, network.address, network.port)
    });
    Ok(Print(list.collect()))
}

fn join(model: &mut Model, argument: &str) -> CommandResult {
    let chunks: Vec<&str> = argument.split_whitespace().collect();
    match chunks[..] {
        [channel] => model.join(channel.to_string(), None)?,
        [channel, key] => model.join(channel.to_string(), Some(key.to_string()))?,
        _ => return Err(usage("join")),
    }
    Ok(Ran)
}

fn part(model: &mut Model, argument: &str) -> CommandResult {
    let conversation = channel(model)?;
    model.act(Request::Part {
        conversation,
        reason: argument.to_string(),
    });
    Ok(Ran)
}

fn query(model: &mut Model, argument: &str) -> CommandResult {
    let (nick, text) = argument.split_once(' ').unwrap_or((argument, ""));
    if nick.is_empty() {
        return Err(usage("query"));
    }
    let text = Some(text.trim().to_string()).filter(|text| !text.is_empty());
    model.query(nick.to_string(), text);
    Ok(Ran)
}

fn close(model: &mut Model, _: &str) -> CommandResult {
    let conversation = model.current().ok_or(WrongConversation)?.info.id;
    model.close(conversation)?;
    Ok(Ran)
}

fn me(model: &mut Model, argument: &str) -> CommandResult {
    if argument.is_empty() {
        return Err(usage("me"));
    }
    say(model, argument, true)
}

fn nick(model: &mut Model, argument: &str) -> CommandResult {
    if argument.is_empty() || argument.contains(' ') {
        return Err(usage("nick"));
    }
    model.act(Request::Nick { nick: argument.to_string() });
    Ok(Ran)
}

fn topic(model: &mut Model, argument: &str) -> CommandResult {
    let conversation = channel(model)?;
    if argument.is_empty() {
        return Err(usage("topic"));
    }
    model.act(Request::Topic {
        conversation,
        topic: argument.to_string(),
    });
    Ok(Ran)
}

fn raw(model: &mut Model, argument: &str) -> CommandResult {
    if argument.is_empty() {
        return Err(usage("raw"));
    }
    model.act(Request::Raw { line: argument.to_string() });
    Ok(Ran)
}

const KEYS: &[(&str, &str)] = &[
    ("F1", "Open or close this help. Esc also closes it"),
    ("Click", "Go to a conversation of the list"),
    ("Double click", "On a nick, open a private conversation"),
    ("Shift+click", "Open a link in the browser"),
    ("Alt+1 ... Alt+0", "Go to the conversation with this number"),
    ("Alt+Up, Alt+Down", "Previous and next conversation. Also Ctrl+P and Ctrl+N"),
    ("Alt+A", "Next conversation with unread messages"),
    ("Page Up, Page Down", "Move in the log. Also the mouse wheel"),
    ("Left, Right", "Move in the text. With Ctrl, by words"),
    ("Home, End", "Start and end of the text"),
    ("Ctrl+Delete", "Delete the next word"),
    ("Shift+mouse", "Select text, in most terminals"),
    ("Ctrl+C", "Close the interface, like /quit"),
];

/// Everything that can be done, as pairs with what it does. Titles have nothing in the second.
pub fn manual() -> Vec<(String, String)> {
    let title = |text: &str| (text.to_string(), String::new());
    let mut manual = vec![title("KEYS")];
    manual.extend(KEYS.iter().map(|(key, description)| (key.to_string(), description.to_string())));
    manual.push(title(""));
    manual.push(title("COMMANDS"));
    manual.extend(COMMANDS.iter().map(|command| {
        let others: Vec<String> = command.names[1..].iter().map(|name| format!("/{name}")).collect();
        let others = if others.is_empty() {
            String::new()
        } else {
            format!(". Also {}", others.join(", "))
        };
        (command.signature.to_string(), format!("{}{others}", command.description))
    }));
    manual.push(title(""));
    manual.push(title(
        "Anything else you type is said in the conversation. To say something that starts with /, type // instead.",
    ));
    manual
}

fn help(_: &mut Model, argument: &str) -> CommandResult {
    let describe = |command: &Command| format!("{} - {}", command.signature, command.description);
    if argument.is_empty() {
        return Ok(Help);
    }
    let name = argument.trim_start_matches('/');
    let command = find_command(name).ok_or_else(|| InvalidCommand(format!("/{name}")))?;
    Ok(Print(vec![describe(command)]))
}
