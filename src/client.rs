use std::{fmt, mem};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::ops::DerefMut;

use crate::client::repliestypes::Replies;

mod repliestypes;

#[derive(Debug)]
pub enum ClientError {
    NoNickDefined,
    NoUserDefined,
    NoNameDefined,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let text = match self {
            ClientError::NoNickDefined => "No nick was defined",
            ClientError::NoUserDefined => "No user was defined",
            ClientError::NoNameDefined => "No name was defined",
        };
        write!(f, "{text}")
    }
}

#[derive(Debug, Clone)]
pub struct UserInfo {
    nick: String,
    user: String,
    name: String,
}

impl UserInfo {
    pub fn new(nick: String, user: String, name: String) -> Result<Self, ClientError> {
        if nick.len() == 0 {
            return Err(ClientError::NoNickDefined);
        }
        if user.len() == 0 {
            return Err(ClientError::NoUserDefined);
        }
        if name.len() == 0 {
            return Err(ClientError::NoNameDefined);
        }
        Ok(UserInfo { nick, user, name })
    }

    fn get_user_msg(&self) -> String {
        format!("USER {} 0 * :{}", self.user, self.name).to_string()
    }

    fn get_nick_msg(&self) -> String {
        format!("NICK {}", self.nick).to_string()
    }
}

#[derive(Debug)]
pub struct MessageFromServer {
    source: String,
    reply_type: Replies,
    dest: String,
    content: String,
}

#[derive(Debug)]
pub struct Channel {
    name: String,
    topic: String,
    user_list: Vec<UserInfo>,
}

pub struct Client {
    stream: Option<TcpStream>,
    buffer: Vec<u8>,
    connected: bool,
    user_info: UserInfo,
    return_lines: Vec<String>,
}

macro_rules! chat_msg {
    ($chat:expr, $($arg:tt)*) => {
        $chat.push(format!($($arg)*));
    }
}

macro_rules! parse_error {
    ($chat:expr, $($arg:tt)*) => {
        $chat.push(format!($($arg)*));
    }
}

impl Client {
    pub fn new(user_info: UserInfo) -> Self {
        Client {
            stream: None,
            buffer: Vec::new(),
            connected: false,
            user_info,
            return_lines: Vec::new(),
        }
    }

    fn identify(&mut self) {
        self.send_string(self.user_info.get_nick_msg());
        self.send_string(self.user_info.get_user_msg());
    }

    pub fn join(&mut self, channel: &str) {
        self.send_string(format!("JOIN #{channel}"));
    }

    pub fn connect<A: ToSocketAddrs>(&mut self, addr: A) -> Result<(), String> {
        if self.stream.is_some() {
            return Err("Already connected".to_string());
        } else {
            match TcpStream::connect(addr) {
                Ok(stream) => match stream.set_nonblocking(true) {
                    Ok(_) => {
                        self.connected = true;
                        self.stream = Some(stream);
                        self.identify();
                    }
                    Err(e) => {
                        return Err(e.to_string());
                    }
                },
                Err(e) => {
                    return Err(e.to_string());
                }
            }
        }
        Ok(())
    }

    pub fn is_connected(&self) -> bool {
        match &self.stream {
            None => false,
            Some(stream) => {
                let mut buff = [0u8];
                match stream.peek(&mut buff) {
                    Ok(n) => n > 0,
                    Err(e) => e.kind() == ErrorKind::WouldBlock,
                }
            }
        }
    }

    pub fn poll(&mut self) -> Vec<String> {
        let mut read_buf: [u8; 512] = [0; 512];
        let mut new_data = false;
        if let Some(ref mut stream) = self.stream {
            let x = stream.read(&mut read_buf);
            match x {
                Ok(n) => {
                    if n > 0 {
                        new_data = true;
                        self.buffer.extend_from_slice(&read_buf[0..n]);
                    }
                }
                Err(e) => {
                    if e.kind() != ErrorKind::WouldBlock {
                        parse_error!(self.return_lines, "{}", e);
                        self.connected = false;
                    }
                }
            }
        }

        if new_data {
            self.split_messages_from_server();
        }

        std::mem::take(&mut self.return_lines)
    }

    fn split_messages_from_server(&mut self) {
        while let Some(up_to) = self.buffer.windows(2).position(|slice| slice == [13u8, 10u8]) {
            let remaining = self.buffer.split_off(up_to + 2);
            let message_bytes = mem::replace(&mut self.buffer, remaining);
            self.try_parse_server_data(String::from_utf8_lossy(&message_bytes).trim_end().to_string());
        }
    }

    fn try_parse_server_data(&mut self, message: String) {
        if self.process_ping(&message) {
            return;
        }
        if let Some((source, rest)) = message.strip_prefix(':').and_then(|m| m.split_once(' ')) {
            if let Some((msg_type, rest)) = rest.split_once(' ') {
                if msg_type.len() == 3 {
                    if let Some((dest, content)) = rest.split_once(' ') {
                        if self.try_parse_server_reply(source, Replies::from_str(msg_type), dest, content) {
                            return;
                        }
                    }
                } else {
                    if Self::try_parse_server_message(source, msg_type, rest) {
                        return;
                    }
                }
            }
        }

        parse_error!(self.return_lines, "<<< {message}");
    }

    fn process_ping(&mut self, message: &str) -> bool {
        if let Some(part) = message.strip_prefix("PING ") {
            if let Some(host) = part.split_whitespace().next() {
                chat_msg!(self.return_lines, "<<< {}", message);
                self.send_string(format!("PONG {}", host));
                return true;
            }
        }
        false
    }

    fn try_parse_server_message(_source: &str, _msg_type: &str, _rest: &str) -> bool {
        false
    }

    fn try_parse_server_reply(&mut self, _source: &str, msg_type: Replies, _dest: &str, content: &str) -> bool {
        match msg_type {
            Replies::RPL_WELCOME
            | Replies::RPL_YOURHOST
            | Replies::RPL_CREATED
            | Replies::RPL_MYINFO
            | Replies::RPL_BOUNCE
            | Replies::RPL_LUSERCLIENT
            | Replies::RPL_LUSERME
            | Replies::RPL_MOTDSTART
            | Replies::RPL_MOTD
            | Replies::RPL_ENDOFMOTD => {
                chat_msg!(self.return_lines, "{}", content.trim_start_matches([':', ' ']));
                true
            }
            _ => false,
        }
    }

    fn send_string(&mut self, command: String) {
        chat_msg!(self.return_lines, ">>> {command}");
        self.send_bytes(command.as_bytes());
    }

    #[inline]
    fn send_bytes(&mut self, command: &[u8]) {
        match self.stream {
            None => {}
            Some(ref mut stream) => {
                let _ = stream.write_all(command);
                let _ = stream.write_all(&[13u8, 10u8]);
            }
        }
    }

    pub fn send_message(&mut self, dest: String, msg: String) -> String {
        let msg = format!("PRIVMSG #{dest} :{msg}");
        self.send_bytes(msg.as_bytes());
        msg
    }
}
