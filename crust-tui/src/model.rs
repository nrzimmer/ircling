//! What the interface knows, and how the local copy of the log is kept equal to the one of the daemon.
//!
//! It neither draws nor talks to the network: it receives messages and leaves requests in a list.

use std::collections::{BTreeMap, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

use crust_proto::{
    Checksum, Command, Conversation, ErrorCode, Event, Hello, Kind, Line, Log, Members, Message, Network, Range, Request, Response, Status, BLOCK,
};
use rusqlite::Result;

use crate::cache::Cache;
use crate::ranges::Ranges;

const DAY: i64 = 24 * 60 * 60 * 1000;
/// Intervals in each checksum request. Each has at most one block.
const MAX_INTERVALS: usize = 200;

/// Why a request was made, to know what to do with the answer.
#[derive(Debug, Clone, PartialEq)]
enum Purpose {
    /// The last days of a conversation we have nothing of
    Initial {
        conversation: u64,
    },
    /// The end of our copy, with these lines, and what came later
    Resume {
        conversation: u64,
        from: u64,
        to: u64,
    },
    /// More lines, to see what is older
    Older {
        conversation: u64,
    },
    /// Lines that are wrong or missing in our copy
    Repair {
        conversation: u64,
        from: u64,
        to: u64,
    },
    /// Intervals of our copy and their checksums
    Verify {
        conversation: u64,
        intervals: Vec<(u64, u64)>,
        checksums: Vec<String>,
    },
    /// Something the user asked for
    Action,
    /// Opening a private conversation, and what to say in it
    Query {
        text: Option<String>,
    },
    /// Changing a network, to connect to it next
    ConnectTo {
        network: String,
    },
    Quiet,
}

pub struct Chat {
    pub info: Conversation,
    pub members: BTreeMap<String, Option<char>>,
    /// The end of the log, without gaps. Empty until the conversation is shown.
    pub lines: Vec<Line>,
    /// Messages of the interface itself, each after a line
    pub notes: Vec<(u64, String)>,
    /// How many lines we want to have in `lines`
    wanted: u64,
    /// The last line that came from the daemon. `info.last` may be ahead of it, if the line is on its way.
    received: u64,
    /// Lines that came from the daemon in this connection, or were checked
    trusted: Ranges,
    /// The first request about the log was not answered yet
    resuming: bool,
    /// Waiting for older lines
    loading: bool,
}

impl Chat {
    fn new(info: Conversation, page: u64) -> Self {
        Self {
            info,
            members: BTreeMap::new(),
            lines: Vec::new(),
            notes: Vec::new(),
            wanted: page,
            received: 0,
            trusted: Ranges::default(),
            resuming: false,
            loading: false,
        }
    }

    #[cfg(test)]
    pub fn with_lines(info: Conversation, lines: Vec<Line>) -> Self {
        Self { lines, ..Self::new(info, 1) }
    }

    pub fn is_loading(&self) -> bool {
        self.loading || self.resuming
    }

    /// Whether there is nothing older than `lines`.
    pub fn is_complete(&self) -> bool {
        self.info.last == 0 || self.lines.first().is_some_and(|line| line.seq == 1)
    }
}

pub struct Model {
    cache: Cache,
    days: u32,
    page: u64,
    next_id: u64,
    pending: HashMap<u64, Purpose>,
    /// Requests to send
    pub requests: Vec<Request>,
    /// Connected to the daemon
    pub connected: bool,
    /// Why not
    pub problem: Option<String>,
    pub status: Status,
    pub networks: Vec<Network>,
    pub chats: BTreeMap<u64, Chat>,
    pub current: Option<u64>,
    /// A channel to show as soon as we are in it
    awaited: Option<String>,
    /// Something changed since the last time it was drawn
    pub changed: bool,
}

impl Model {
    pub fn new(cache: Cache, days: u32, page: u64) -> Self {
        Self {
            cache,
            days,
            page,
            next_id: 1,
            pending: HashMap::new(),
            requests: Vec::new(),
            connected: false,
            problem: None,
            status: Status::default(),
            networks: Vec::new(),
            chats: BTreeMap::new(),
            current: None,
            awaited: None,
            changed: true,
        }
    }

    fn request(&mut self, request: Command, purpose: Purpose) {
        if !self.connected {
            if !matches!(purpose, Purpose::Quiet) {
                self.note("Not connected to the daemon".to_string());
            }
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, purpose);
        self.requests.push(Request { id, request });
    }

    /// Asks for something on behalf of the user.
    pub fn act(&mut self, command: Command) {
        self.request(command, Purpose::Action);
    }

    pub fn current(&self) -> Option<&Chat> {
        self.chats.get(self.current.as_ref()?)
    }

    /// Conversations in the order of the list.
    pub fn list(&self) -> Vec<&Chat> {
        let mut list: Vec<&Chat> = self
            .chats
            .values()
            .filter(|chat| chat.info.open || Some(chat.info.id) == self.current)
            .collect();
        list.sort_by_key(|chat| {
            let info = &chat.info;
            (
                info.network.to_lowercase(),
                info.kind != Kind::Server,
                info.kind == Kind::Private,
                info.name.to_lowercase(),
            )
        });
        list
    }

    /// Shows a message in the current conversation.
    pub fn note(&mut self, text: String) {
        if let Some(chat) = self.current.and_then(|id| self.chats.get_mut(&id)) {
            let after = chat.lines.last().map_or(0, |line| line.seq);
            chat.notes.push((after, text));
        } else {
            self.problem = Some(text);
        }
        self.changed = true;
    }

    pub fn lost(&mut self, reason: String) {
        self.connected = false;
        self.pending.clear();
        self.requests.clear();
        self.problem = Some(reason);
        for chat in self.chats.values_mut() {
            chat.loading = false;
            chat.resuming = false;
        }
        self.changed = true;
    }

    pub fn greeted(&mut self, hello: Hello) -> Result<()> {
        self.cache.use_database(&hello.database)?;
        self.connected = true;
        self.problem = None;
        self.pending.clear();
        self.requests.clear();
        self.status = hello.status;
        self.networks = hello.networks;
        let mut old = std::mem::take(&mut self.chats);
        for info in hello.conversations {
            let id = info.id;
            let mut chat = Chat::new(info, self.page);
            if let Some(old) = old.remove(&id) {
                chat.notes = old.notes;
                chat.wanted = old.wanted;
            }
            self.chats.insert(id, chat);
        }
        for members in hello.members {
            self.update_members(members);
        }
        for id in self.chats.keys().copied().collect::<Vec<_>>() {
            self.resume(id)?;
        }
        if self.current.is_none_or(|id| !self.chats.contains_key(&id)) {
            let list = self.list();
            let first = list.iter().find(|chat| chat.info.kind != Kind::Server).or(list.first());
            self.current = first.map(|chat| chat.info.id);
        }
        if let Some(id) = self.current {
            self.show(id)?;
        }
        self.changed = true;
        Ok(())
    }

    // The log

    /// Brings what is missing at the end of our copy, and checks what we have of the last days.
    fn resume(&mut self, id: u64) -> Result<()> {
        let since = now() - i64::from(self.days) * DAY;
        let Some(chat) = self.chats.get_mut(&id) else { return Ok(()) };
        if chat.info.last == 0 {
            return self.cache.forget(id);
        }
        chat.resuming = true;
        let last = match self.cache.last(id)? {
            Some(last) if last <= chat.info.last => last,
            local => {
                if local.is_some() {
                    // Lines that the daemon doesn't know. The copy can't be right.
                    self.cache.forget(id)?;
                }
                let command = Command::Log {
                    conversation: id,
                    range: Range::Since(since),
                    limit: None,
                };
                self.request(command, Purpose::Initial { conversation: id });
                return Ok(());
            }
        };

        let block = first_of_block(last);
        let end = without_gaps(self.cache.get(id, block, last)?).pop().unwrap_or_default();
        let from = end.first().map_or(last, |line| line.seq);
        let command = Command::Sync {
            conversation: id,
            from,
            to: last,
            checksum: Checksum::of(&end),
            since: Some(since),
        };
        self.request(
            command,
            Purpose::Resume {
                conversation: id,
                from,
                to: last,
            },
        );

        if let Some(first) = self.cache.first_since(id, since)? {
            if first < from {
                self.verify(id, first_of_block(first), from - 1)?;
            }
        }
        Ok(())
    }

    /// Checks the lines of an interval that we have and were not checked in this connection.
    fn verify(&mut self, id: u64, from: u64, to: u64) -> Result<()> {
        let Some(chat) = self.chats.get_mut(&id) else { return Ok(()) };
        let mut intervals = Vec::new();
        let mut checksums = Vec::new();
        for (from, to) in chat.trusted.missing(from, to) {
            let mut start = from;
            while start <= to {
                let end = to.min(first_of_block(start) + BLOCK - 1);
                for lines in without_gaps(self.cache.get(id, start, end)?) {
                    intervals.push((lines[0].seq, lines[lines.len() - 1].seq));
                    checksums.push(Checksum::of(&lines));
                }
                start = end + 1;
            }
        }
        for &(from, to) in &intervals {
            // Not to ask again. If it is wrong, it will be replaced.
            chat.trusted.add(from, to);
        }
        while !intervals.is_empty() {
            let count = intervals.len().min(MAX_INTERVALS);
            let ranges: Vec<_> = intervals.drain(..count).collect();
            let command = Command::Checksum {
                conversation: id,
                ranges: ranges.clone(),
            };
            let purpose = Purpose::Verify {
                conversation: id,
                intervals: ranges,
                checksums: checksums.drain(..count).collect(),
            };
            self.request(command, purpose);
        }
        Ok(())
    }

    fn repair(&mut self, id: u64, from: u64, to: u64) {
        let command = Command::Log {
            conversation: id,
            range: Range::Between { from, to },
            limit: None,
        };
        self.request(command, Purpose::Repair { conversation: id, from, to });
    }

    /// Puts in our copy lines that came from the daemon.
    fn add(&mut self, id: u64, lines: &[Line]) -> Result<()> {
        self.cache.insert(id, lines)?;
        self.trust(id, lines);
        Ok(())
    }

    /// The same, in place of the ones in an interval.
    fn store(&mut self, id: u64, from: u64, to: u64, lines: &[Line]) -> Result<()> {
        self.cache.replace(id, from, to, lines)?;
        self.trust(id, lines);
        Ok(())
    }

    fn trust(&mut self, id: u64, lines: &[Line]) {
        if let (Some(chat), Some(first), Some(last)) = (self.chats.get_mut(&id), lines.first(), lines.last()) {
            chat.trusted.add(first.seq, last.seq);
        }
    }

    /// Reads again the lines of a conversation that is being shown.
    fn reload(&mut self, id: u64) -> Result<()> {
        if self.current != Some(id) {
            return Ok(());
        }
        let Some(chat) = self.chats.get_mut(&id) else { return Ok(()) };
        chat.lines = self.cache.tail(id, chat.wanted)?;
        self.changed = true;
        let interval = chat.lines.first().zip(chat.lines.last()).map(|(first, last)| (first.seq, last.seq));
        // The end is already being checked
        if let (Some((from, to)), false, true) = (interval, chat.resuming, self.connected) {
            self.verify(id, from, to)?;
        }
        Ok(())
    }

    /// Makes a conversation the current one.
    pub fn show(&mut self, id: u64) -> Result<()> {
        if let Some(old) = self.current.filter(|old| *old != id).and_then(|old| self.chats.get_mut(&old)) {
            old.lines = Vec::new();
            old.wanted = self.page;
        }
        self.current = Some(id);
        self.reload(id)
    }

    /// Gets a page of older lines for the current conversation, from our copy or from the daemon.
    pub fn more(&mut self) -> Result<()> {
        let Some(id) = self.current else { return Ok(()) };
        let Some(chat) = self.chats.get_mut(&id) else { return Ok(()) };
        if chat.is_loading() || chat.is_complete() {
            return Ok(());
        }
        let first = chat.lines.first().map_or(chat.info.last + 1, |line| line.seq);
        let is_here = !self.cache.get(id, first - 1, first - 1)?.is_empty();
        if is_here || self.connected {
            chat.wanted = chat.lines.len() as u64 + self.page;
        }
        if is_here {
            self.reload(id)?;
        } else if self.connected {
            chat.loading = true;
            self.changed = true;
            let command = Command::Log {
                conversation: id,
                range: Range::Before(first),
                limit: Some(self.page),
            };
            self.request(command, Purpose::Older { conversation: id });
        }
        Ok(())
    }

    /// The user saw the end of the current conversation.
    pub fn seen(&mut self) {
        let Some(chat) = self.current.and_then(|id| self.chats.get_mut(&id)) else {
            return;
        };
        let Some(last) = chat.lines.last().map(|line| line.seq) else { return };
        if !self.connected || chat.info.read >= last {
            return;
        }
        chat.info.read = last;
        chat.info.unread = 0;
        self.changed = true;
        let conversation = chat.info.id;
        self.request(Command::MarkRead { conversation, seq: last }, Purpose::Quiet);
    }

    // Messages

    pub fn receive(&mut self, message: Message) -> Result<()> {
        self.changed = true;
        match message {
            Message::Event { event } => self.event(event),
            Message::Response { id, response } => match self.pending.remove(&id) {
                Some(purpose) => self.answer(purpose, response),
                None => Ok(()),
            },
            Message::Error { id, code, message } => {
                let purpose = id.and_then(|id| self.pending.remove(&id));
                self.failed(purpose, code, message)
            }
        }
    }

    fn answer(&mut self, purpose: Purpose, response: Response) -> Result<()> {
        match (purpose, response) {
            (Purpose::Initial { conversation }, Response::Log(log)) => {
                self.add(conversation, &log.lines)?;
                self.resumed(conversation)
            }
            (Purpose::Resume { conversation, from, to }, Response::Sync { valid, log }) => {
                if valid {
                    self.add(conversation, &log.lines)?;
                    if let Some(chat) = self.chats.get_mut(&conversation) {
                        chat.trusted.add(from, to);
                    }
                } else {
                    self.store(conversation, from, to, &log.lines)?;
                }
                self.resumed(conversation)
            }
            (Purpose::Older { conversation }, Response::Log(Log { lines, .. })) => {
                self.add(conversation, &lines)?;
                if let Some(chat) = self.chats.get_mut(&conversation) {
                    // Without lines there is no reason to try again
                    chat.loading = lines.is_empty();
                }
                self.reload(conversation)
            }
            (Purpose::Repair { conversation, from, to }, Response::Log(log)) => {
                let first = log.lines.first().map_or(from, |line| line.seq);
                self.store(conversation, first, to, &log.lines)?;
                if first > from {
                    // The daemon limited the lines
                    self.repair(conversation, from, first - 1);
                }
                self.reload(conversation)
            }
            (
                Purpose::Verify {
                    conversation,
                    intervals,
                    checksums,
                },
                Response::Checksum { checksums: right },
            ) => {
                for ((&(from, to), checksum), right) in intervals.iter().zip(&checksums).zip(&right) {
                    if checksum != right {
                        self.repair(conversation, from, to);
                    }
                }
                Ok(())
            }
            (Purpose::Query { text }, Response::Query { conversation }) => {
                if let Some(text) = text {
                    self.act(Command::Send {
                        conversation,
                        text,
                        action: false,
                    });
                }
                if self.chats.contains_key(&conversation) {
                    self.show(conversation)?;
                }
                Ok(())
            }
            (Purpose::ConnectTo { network }, Response::Ok) => {
                self.act(Command::Connect { network });
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn resumed(&mut self, id: u64) -> Result<()> {
        let last = self.cache.last(id)?.unwrap_or_default();
        if let Some(chat) = self.chats.get_mut(&id) {
            chat.resuming = false;
            chat.received = chat.received.max(last);
        }
        self.reload(id)
    }

    fn failed(&mut self, purpose: Option<Purpose>, code: ErrorCode, message: String) -> Result<()> {
        if let (Some(Purpose::Resume { conversation, .. }), ErrorCode::NotFound) = (&purpose, code) {
            // Our copy doesn't make sense to the daemon
            self.cache.forget(*conversation)?;
            return self.resume(*conversation);
        }
        self.note(message);
        Ok(())
    }

    fn event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Status { status } => {
                if let Some(problem) = status.problem.clone().filter(|_| status.problem != self.status.problem) {
                    self.note(problem);
                }
                self.status = status;
            }
            Event::Networks { networks } => self.networks = networks,
            Event::Conversation { conversation: info } => {
                let id = info.id;
                let awaited = info.joined && self.awaited.as_deref().is_some_and(|name| name.eq_ignore_ascii_case(&info.name));
                match self.chats.get_mut(&id) {
                    Some(chat) => {
                        if !info.joined {
                            chat.members.clear();
                        }
                        chat.info = info;
                    }
                    None => {
                        self.chats.insert(id, Chat::new(info, self.page));
                        // It may already have lines, if it is an old one that we didn't know
                        self.resume(id)?;
                    }
                }
                if awaited {
                    self.awaited = None;
                }
                if awaited || self.current.is_none() {
                    self.show(id)?;
                }
            }
            Event::Members(members) => self.update_members(members),
            Event::Lines { conversation, lines } => self.new_lines(conversation, lines)?,
            Event::Read { conversation, seq } => {
                let Some(chat) = self.chats.get_mut(&conversation) else { return Ok(()) };
                chat.info.read = chat.info.read.max(seq);
                let unread = self.cache.get(conversation, chat.info.read + 1, chat.info.last)?;
                chat.info.unread = unread.iter().filter(|line| line.is_message()).count() as u64;
            }
        }
        Ok(())
    }

    fn new_lines(&mut self, id: u64, lines: Vec<Line>) -> Result<()> {
        let (Some(first), Some(last)) = (lines.first().map(|line| line.seq), lines.last().map(|line| line.seq)) else {
            return Ok(());
        };
        self.add(id, &lines)?;
        let Some(chat) = self.chats.get_mut(&id) else { return Ok(()) };
        let expected = chat.received + 1;
        let has_gap = first > expected && !chat.resuming;
        chat.received = chat.received.max(last);
        let known = chat.info.last;
        chat.info.last = chat.info.last.max(last);
        if chat.info.kind != Kind::Server {
            chat.info.unread += lines.iter().filter(|line| line.seq > known && line.is_message()).count() as u64;
        }
        if has_gap {
            // The numbers tell that something was lost
            self.repair(id, expected, first - 1);
        }
        let Some(chat) = self.chats.get_mut(&id) else { return Ok(()) };
        if chat.lines.last().is_some_and(|line| line.seq + 1 == first) {
            chat.wanted += lines.len() as u64;
            chat.lines.extend(lines);
            Ok(())
        } else {
            self.reload(id)
        }
    }

    fn update_members(&mut self, members: Members) {
        let Some(chat) = self.chats.get_mut(&members.conversation) else { return };
        for nick in members.removed {
            chat.members.remove(&nick);
        }
        for member in members.set {
            chat.members.insert(member.nick, member.symbol);
        }
    }

    // Actions that take more than a request

    /// Enters a channel and shows it.
    pub fn join(&mut self, channel: String, key: Option<String>) -> Result<()> {
        let first = channel.split(',').next().unwrap_or_default();
        let name = if first.starts_with(['#', '&', '+', '!']) {
            first.to_string()
        } else {
            format!("#{first}")
        };
        let network = self.status.network.clone().unwrap_or_default();
        let known = self
            .chats
            .values()
            .find(|chat| chat.info.joined && chat.info.network.eq_ignore_ascii_case(&network) && chat.info.name.eq_ignore_ascii_case(&name))
            .map(|chat| chat.info.id);
        if let Some(id) = known {
            return self.show(id);
        }
        self.awaited = Some(name);
        self.act(Command::Join { channel, key });
        Ok(())
    }

    /// Takes a conversation out of the list, going to another one.
    pub fn close(&mut self, id: u64) -> Result<()> {
        if self.chats.get(&id).is_some_and(|chat| chat.info.joined) {
            self.note("Leave the channel first, with /part".to_string());
            return Ok(());
        }
        self.act(Command::Close { conversation: id });
        let next = self.list().iter().map(|chat| chat.info.id).find(|other| *other != id);
        match next {
            Some(next) if self.connected && self.current == Some(id) => self.show(next),
            _ => Ok(()),
        }
    }

    /// Opens a private conversation and shows it, saying something if there is a text.
    pub fn query(&mut self, nick: String, text: Option<String>) {
        self.request(Command::Query { nick }, Purpose::Query { text });
    }

    /// Connects to a network, adding it to the configuration of the daemon if it is new or different.
    pub fn connect(&mut self, network: Network) {
        if self.networks.contains(&network) {
            return self.act(Command::Connect { network: network.name });
        }
        let name = network.name.clone();
        self.request(Command::SetNetwork { network }, Purpose::ConnectTo { network: name });
    }
}

fn first_of_block(seq: u64) -> u64 {
    (seq - 1) / BLOCK * BLOCK + 1
}

/// Separates lines where numbers are missing.
fn without_gaps(lines: Vec<Line>) -> Vec<Vec<Line>> {
    let mut parts: Vec<Vec<Line>> = Vec::new();
    for line in lines {
        match parts.last_mut() {
            Some(part) if part.last().is_some_and(|last| last.seq + 1 == line.seq) => part.push(line),
            _ => parts.push(vec![line]),
        }
    }
    parts
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

#[cfg(test)]
mod tests;
