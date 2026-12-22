//! What we know about the server and the channels we are in.

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaseMapping {
    Ascii,
    Rfc1459,
    StrictRfc1459,
}

/// Server features announced in reply 005 (ISUPPORT).
#[derive(Debug, Clone)]
pub struct ServerFeatures {
    case_mapping: CaseMapping,
    /// Channel types, such as `#` and `&`
    chan_types: String,
    /// Membership (mode, symbol) pairs, highest rank first
    prefixes: Vec<(char, char)>,
    /// CHANMODES groups: A = lists, B = always has a parameter, C = parameter only when set, D = never
    chan_modes: [String; 4],
}

impl Default for ServerFeatures {
    fn default() -> Self {
        Self {
            case_mapping: CaseMapping::Rfc1459,
            chan_types: "#&".to_string(),
            prefixes: vec![('o', '@'), ('v', '+')],
            chan_modes: ["beI", "k", "l", "imnpst"].map(String::from),
        }
    }
}

impl ServerFeatures {
    pub fn apply(&mut self, token: &str) {
        let (key, value) = token.split_once('=').unwrap_or((token, ""));
        match key {
            "CASEMAPPING" => {
                self.case_mapping = match value {
                    "ascii" => CaseMapping::Ascii,
                    "strict-rfc1459" => CaseMapping::StrictRfc1459,
                    _ => CaseMapping::Rfc1459,
                }
            }
            "CHANTYPES" => self.chan_types = value.to_string(),
            "PREFIX" => {
                if value.is_empty() {
                    self.prefixes.clear();
                } else if let Some((modes, symbols)) = value.strip_prefix('(').and_then(|v| v.split_once(')')) {
                    self.prefixes = modes.chars().zip(symbols.chars()).collect();
                }
            }
            "CHANMODES" => {
                let mut groups = value.split(',');
                self.chan_modes = std::array::from_fn(|_| groups.next().unwrap_or_default().to_string());
            }
            _ => {}
        }
    }

    /// Canonical form of a nick or channel name, for comparisons.
    pub fn fold(&self, name: &str) -> String {
        name.chars()
            .map(|ch| match (ch, self.case_mapping) {
                (_, CaseMapping::Ascii) => ch.to_ascii_lowercase(),
                ('[', _) => '{',
                (']', _) => '}',
                ('\\', _) => '|',
                ('~', CaseMapping::Rfc1459) => '^',
                _ => ch.to_ascii_lowercase(),
            })
            .collect()
    }

    pub fn is_channel(&self, name: &str) -> bool {
        name.starts_with(|ch| self.chan_types.contains(ch))
    }

    /// The channel a message was sent to, if any. `@#chan` (only to operators) counts as `#chan`.
    pub fn channel_of<'a>(&self, dest: &'a str) -> Option<&'a str> {
        if self.is_channel(dest) {
            return Some(dest);
        }
        let stripped = dest.trim_start_matches(|ch| self.prefixes.iter().any(|(_, symbol)| *symbol == ch));
        self.is_channel(stripped).then_some(stripped)
    }

    /// Splits an entry of the NAMES reply, such as `@+nick`.
    fn parse_member(&self, entry: &str) -> Member {
        let mut modes = String::new();
        let mut nick = entry;
        while let Some(ch) = nick.chars().next() {
            let Some((mode, _)) = self.prefixes.iter().find(|(_, symbol)| *symbol == ch) else {
                break;
            };
            modes.push(*mode);
            nick = &nick[ch.len_utf8()..];
        }
        Member { nick: nick.to_string(), modes }
    }

    /// Symbol of the highest rank of a member, such as `@`.
    pub fn symbol_of(&self, member: &Member) -> Option<char> {
        self.prefixes.iter().find(|(mode, _)| member.modes.contains(*mode)).map(|(_, symbol)| *symbol)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub nick: String,
    /// Membership modes, such as `o` and `v`
    pub modes: String,
}

#[derive(Debug, Clone, Default)]
pub struct Channel {
    pub name: String,
    pub topic: String,
    /// Channel modes and their parameters. Lists, such as bans, are not kept.
    pub modes: BTreeMap<char, Option<String>>,
    /// Members by folded nick
    members: BTreeMap<String, Member>,
    /// NAMES reply being received
    incoming_names: BTreeMap<String, Member>,
}

impl Channel {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            ..Default::default()
        }
    }

    pub fn members(&self) -> impl Iterator<Item = &Member> {
        self.members.values()
    }

    pub fn member(&self, features: &ServerFeatures, nick: &str) -> Option<&Member> {
        self.members.get(&features.fold(nick))
    }

    pub fn add(&mut self, features: &ServerFeatures, nick: &str) {
        let member = Member {
            nick: nick.to_string(),
            modes: String::new(),
        };
        self.members.insert(features.fold(nick), member);
    }

    pub fn remove(&mut self, features: &ServerFeatures, nick: &str) -> bool {
        self.members.remove(&features.fold(nick)).is_some()
    }

    pub fn rename(&mut self, features: &ServerFeatures, old: &str, new: &str) -> bool {
        match self.members.remove(&features.fold(old)) {
            Some(mut member) => {
                member.nick = new.to_string();
                self.members.insert(features.fold(new), member);
                true
            }
            None => false,
        }
    }

    pub fn names_reply(&mut self, features: &ServerFeatures, names: &str) {
        for entry in names.split_whitespace() {
            let member = features.parse_member(entry);
            self.incoming_names.insert(features.fold(&member.nick), member);
        }
    }

    pub fn end_of_names(&mut self) {
        if !self.incoming_names.is_empty() {
            self.members = std::mem::take(&mut self.incoming_names);
        }
    }

    pub fn apply_modes(&mut self, features: &ServerFeatures, modes: &str, args: &[String]) {
        let mut args = args.iter();
        let mut adding = true;
        let [lists, always, when_set, _] = &features.chan_modes;
        for mode in modes.chars() {
            match mode {
                '+' => adding = true,
                '-' => adding = false,
                _ if features.prefixes.iter().any(|(m, _)| *m == mode) => {
                    let Some(member) = args.next().and_then(|nick| self.members.get_mut(&features.fold(nick))) else {
                        continue;
                    };
                    member.modes.retain(|m| m != mode);
                    if adding {
                        member.modes.push(mode);
                    }
                }
                _ if lists.contains(mode) => {
                    args.next();
                }
                _ => {
                    let has_arg = always.contains(mode) || (adding && when_set.contains(mode));
                    let arg = if has_arg { args.next().cloned() } else { None };
                    if adding {
                        self.modes.insert(mode, arg);
                    } else {
                        self.modes.remove(&mode);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_mapping() {
        let mut features = ServerFeatures::default();
        assert_eq!(features.fold("Nick[]\\~"), "nick{}|^");
        features.apply("CASEMAPPING=ascii");
        assert_eq!(features.fold("Nick[]\\~"), "nick[]\\~");
    }

    #[test]
    fn mode_parameters_go_to_the_right_mode() {
        let mut features = ServerFeatures::default();
        features.apply("PREFIX=(qov)~@+");
        let mut channel = Channel::new("#c");
        channel.names_reply(&features, "~@Boss +voiced plain");
        channel.end_of_names();
        assert_eq!(features.symbol_of(channel.member(&features, "boss").unwrap()), Some('~'));

        let args = ["*!*@bad", "plain", "secret", "10", "voiced"].map(String::from);
        channel.apply_modes(&features, "+bokl-v+n", &args);
        assert_eq!(channel.member(&features, "plain").unwrap().modes, "o");
        assert_eq!(channel.member(&features, "voiced").unwrap().modes, "");
        assert_eq!(channel.modes[&'k'].as_deref(), Some("secret"));
        assert_eq!(channel.modes[&'l'].as_deref(), Some("10"));
        assert_eq!(channel.modes[&'n'], None);

        channel.apply_modes(&features, "-lk", &["*".to_string()]);
        assert_eq!(channel.modes.keys().collect::<String>(), "n");
    }

    #[test]
    fn finds_the_channel_of_a_target() {
        let features = ServerFeatures::default();
        assert_eq!(features.channel_of("@#ops"), Some("#ops"));
        assert_eq!(features.channel_of("nick"), None);
    }
}
