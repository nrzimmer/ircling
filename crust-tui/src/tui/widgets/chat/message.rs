use crate::client::UserInfo;

#[derive(Clone)]
pub enum ChatMessage {
    FromUser { user: UserInfo, text: String },
    Join { user: UserInfo },
    Leave { user: UserInfo, reason: String },
    Quick { user: UserInfo, kicked_by: UserInfo, reason: String },
    ChangeDay { date: time::Date },
    Mode { user: UserInfo, mode: String, changed_by: UserInfo },
    Info { message: String },
}

impl From<&str> for ChatMessage {
    fn from(value: &str) -> Self {
        ChatMessage::Info { message: value.to_string() }
    }
}

impl From<String> for ChatMessage {
    fn from(value: String) -> Self {
        ChatMessage::Info { message: value.to_string() }
    }
}
