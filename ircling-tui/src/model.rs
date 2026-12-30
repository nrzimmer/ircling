//! What the interface knows, and how the local copy of the log is kept equal to the one of the daemon.
//!
//! It neither draws nor talks to the network: it receives messages and leaves requests in a list.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ircling_proto::{
    lasted, Checksum, Command, Conversation, ErrorCode, Event, Hello, Kind, Line, Log, Members, Message, Network, Range, Request, Response, Sessions, Status,
    BLOCK,
};
use rusqlite::Result;

use crate::cache::Cache;
use crate::ranges::Ranges;

/// The id of the log of the interface itself, in the place of a conversation. The ones of the daemon start at 1.
pub const SYSTEM: u64 = 0;
/// The most entries in it
const MAX_LOG: usize = 1000;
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
        since: Instant,
    },
    /// Lines to show, up to a line that may not be the last one
    Window {
        conversation: u64,
        from: u64,
        until: u64,
        since: Instant,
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
    /// To show who is connected to the daemon
    Sessions,
    Quiet,
}

pub struct Chat {
    pub info: Conversation,
    pub members: BTreeMap<String, Option<char>>,
    /// A part of the log without gaps, usually its end. Empty until the conversation is shown.
    pub lines: Vec<Line>,
    /// Messages of the interface itself, each after a line
    pub notes: Vec<(u64, String)>,
    /// How many lines we want to have in `lines`
    wanted: u64,
    /// Where `lines` end, if it is not the end of the log
    until: Option<u64>,
    /// The row that the user left at the bottom of the screen, if not at the end: a line, and a position after it
    pub place: Option<(u64, usize, usize)>,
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
            until: None,
            place: None,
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

    /// Whether `lines` go up to the end of the log.
    pub fn has_end(&self) -> bool {
        self.until.is_none()
    }

    /// Whether there is nothing older than `lines`.
    pub fn is_complete(&self) -> bool {
        self.info.last == 0 || self.lines.first().is_some_and(|line| line.seq == 1)
    }
}

/// Something that happened in the interface or in its connection to the daemon.
pub struct Entry {
    pub number: u64,
    pub at: i64,
    pub text: String,
    pub is_problem: bool,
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
    /// The conversation that is shown, or `SYSTEM`
    pub current: Option<u64>,
    /// Nobody chose what to show yet, so it goes to the first conversation that there is
    undecided: bool,
    /// Shown as a conversation, but has no lines: what it shows is `log`
    system: Chat,
    pub log: VecDeque<Entry>,
    /// Lines received since the greeting, until everything is up to date
    news: Option<usize>,
    online_since: Option<Instant>,
    /// A channel to show as soon as we are in it
    awaited: Option<String>,
    /// Who is connected to the daemon, to be shown as soon as it arrives
    pub sessions: Option<Sessions>,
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
            current: Some(SYSTEM),
            undecided: true,
            system: Chat::new(system_info(), page),
            log: VecDeque::new(),
            news: None,
            online_since: None,
            awaited: None,
            sessions: None,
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
        match self.current? {
            SYSTEM => Some(&self.system),
            id => self.chats.get(&id),
        }
    }

    /// Conversations in the order of the list. The last one is the log of the interface.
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
        list.push(&self.system);
        list
    }

    /// Writes in the log of the interface.
    fn record(&mut self, text: String, is_problem: bool) {
        if self.log.len() >= MAX_LOG {
            self.log.pop_front();
        }
        let number = self.log.back().map_or(1, |entry| entry.number + 1);
        self.log.push_back(Entry {
            number,
            at: now(),
            text,
            is_problem,
        });
        self.changed = true;
    }

    /// Shows a message in the current conversation.
    pub fn note(&mut self, text: String) {
        if self.current == Some(SYSTEM) {
            self.record(text, true);
        } else if let Some(chat) = self.current.and_then(|id| self.chats.get_mut(&id)) {
            let after = chat.lines.last().map_or(0, |line| line.seq);
            chat.notes.push((after, text));
        } else {
            self.problem = Some(text);
        }
        self.changed = true;
    }

    pub fn connecting(&mut self, url: &str) {
        self.system.info.topic = format!("connection to the daemon at {url}");
        self.record(format!("Connecting to the daemon at {url}"), false);
    }

    pub fn lost(&mut self, reason: String, retry: Duration) {
        let what = match self.online_since.take() {
            Some(since) => format!("Lost the connection to the daemon after {}", lasted(since.elapsed())),
            None => "Failed to connect to the daemon".to_string(),
        };
        self.record(format!("{what}: {reason}. Trying again in {}", lasted(retry)), true);
        self.news = None;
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
        let count = hello.conversations.len();
        self.record(
            format!("Connected to the daemon. Protocol {}, {count} conversations in the log", hello.version),
            false,
        );
        let is_other = self.cache.use_database(&hello.database)?;
        if is_other {
            let text = "The log of the daemon was replaced or had other logs imported. Downloading it again";
            self.record(text.to_string(), false);
        }
        self.online_since = Some(Instant::now());
        self.news = Some(0);
        self.connected = true;
        self.problem = None;
        self.pending.clear();
        self.requests.clear();
        if let Some(warning) = hello.status.warning.clone().filter(|_| hello.status.warning != self.status.warning) {
            self.record(warning, true);
        }
        self.status = hello.status;
        self.networks = hello.networks;
        let mut old = std::mem::take(&mut self.chats);
        if is_other {
            // The numbers are of other lines now
            old.clear();
        }
        for info in hello.conversations {
            let id = info.id;
            let mut chat = Chat::new(info, self.page);
            if let Some(old) = old.remove(&id) {
                chat.notes = old.notes;
                chat.wanted = old.wanted;
                chat.until = old.until;
                chat.place = old.place;
            }
            self.chats.insert(id, chat);
        }
        for members in hello.members {
            self.update_members(members);
        }
        for id in self.chats.keys().copied().collect::<Vec<_>>() {
            self.resume(id)?;
        }
        let is_missing = |id| id != SYSTEM && !self.chats.contains_key(&id);
        if self.undecided || self.current.is_none_or(is_missing) {
            let list = self.list();
            // Without any conversation, it is the log of the interface
            let first = list.iter().find(|chat| chat.info.kind != Kind::Server).or(list.first());
            self.current = first.map(|chat| chat.info.id);
            self.undecided = self.current == Some(SYSTEM);
        }
        if let Some(id) = self.chats.get(&self.current.unwrap_or(SYSTEM)).map(|chat| chat.info.id) {
            self.show(id)?;
        }
        self.check_news();
        self.changed = true;
        Ok(())
    }

    // The log

    fn name_of(&self, id: u64) -> &str {
        self.chats.get(&id).map_or("", |chat| &chat.info.name)
    }

    /// Writes in the log of the interface what came of the one of a conversation.
    fn record_lines(&mut self, id: u64, lines: &[Line], how: &str) {
        let (Some(first), Some(last)) = (lines.first(), lines.last()) else { return };
        let date = |line: &Line| {
            let time = chrono::DateTime::from_timestamp_millis(line.at).unwrap_or_default();
            time.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()
        };
        let name = self.name_of(id);
        let count = lines.len();
        let word = if count == 1 { "line" } else { "lines" };
        self.record(format!("Received {count} {word} of {name}, {} to {}{how}", date(first), date(last)), false);
    }

    /// Tells when all the conversations are up to date after connecting.
    fn check_news(&mut self) {
        if self.chats.values().any(|chat| chat.resuming) {
            return;
        }
        if let Some(count) = self.news.take() {
            let lines = if count == 1 { "line" } else { "lines" };
            self.record(format!("Up to date, with {count} new {lines}"), false);
        }
    }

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
        chat.lines = self.cache.tail(id, chat.until, chat.wanted)?;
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
            let lines = std::mem::take(&mut old.lines);
            // To come back to the same place, whatever arrives meanwhile
            (old.wanted, old.until) = match (old.place, lines.last()) {
                (Some(_), Some(last)) => (lines.len() as u64, Some(last.seq)),
                _ => (self.page, None),
            };
        }
        self.current = Some(id);
        self.undecided = false;
        self.changed = true;
        if let Some(chat) = self.chats.get_mut(&id) {
            // Nothing arrived meanwhile
            chat.until = chat.until.filter(|until| *until < chat.info.last);
        }
        self.reload(id)?;
        if let Some(chat) = self.chats.get_mut(&id).filter(|chat| chat.lines.is_empty() && chat.until.is_some()) {
            // They are not in our copy anymore
            (chat.wanted, chat.until, chat.place) = (self.page, None, None);
            self.reload(id)?;
        }
        Ok(())
    }

    /// Remembers where the user is in the current conversation.
    pub fn set_place(&mut self, place: Option<(u64, usize, usize)>) {
        match self.current {
            Some(SYSTEM) => self.system.place = place,
            Some(id) => {
                if let Some(chat) = self.chats.get_mut(&id) {
                    chat.place = place;
                }
            }
            None => {}
        }
    }

    /// Gets a page of older lines for the current conversation, from our copy or from the daemon.
    pub fn more(&mut self) -> Result<()> {
        let Some(id) = self.current else { return Ok(()) };
        let Some(chat) = self.chats.get_mut(&id) else { return Ok(()) };
        if chat.is_loading() || chat.is_complete() || (chat.lines.is_empty() && !chat.has_end()) {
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
            let name = self.name_of(id);
            self.record(
                format!("Older lines of {name} are not here. Asking for {} before line {first}", self.page),
                false,
            );
            let since = Instant::now();
            self.request(command, Purpose::Older { conversation: id, since });
        }
        Ok(())
    }

    /// Gets a page of newer lines, when the end of the log is not in `lines`.
    pub fn newer(&mut self) -> Result<()> {
        match self.current() {
            Some(chat) if !chat.has_end() && !chat.is_loading() => {
                let (Some(first), Some(last)) = (chat.lines.first(), chat.lines.last()) else {
                    return Ok(());
                };
                self.open_window(first.seq, last.seq + 1, last.seq + self.page)
            }
            _ => Ok(()),
        }
    }

    /// Whether our copy has a line of the current conversation.
    pub fn has_line(&self, seq: u64) -> Result<bool> {
        let Some(id) = self.current else { return Ok(false) };
        Ok(!self.cache.get(id, seq, seq)?.is_empty())
    }

    /// Goes to the first lines of the current conversation, without loading all the others.
    pub fn go_to_start(&mut self) -> Result<()> {
        match self.current() {
            Some(chat) if !chat.is_complete() && !chat.resuming => self.open_window(1, 1, self.page),
            _ => Ok(()),
        }
    }

    /// Goes back to the last lines of the current conversation.
    pub fn go_to_end(&mut self) -> Result<()> {
        let Some(chat) = self.current.and_then(|id| self.chats.get_mut(&id)) else {
            return Ok(());
        };
        if chat.has_end() {
            return Ok(());
        }
        chat.until = None;
        chat.wanted = self.page;
        let id = chat.info.id;
        self.reload(id)
    }

    /// Shows the lines from one to another in the current conversation. The ones before `missing` are already here.
    fn open_window(&mut self, from: u64, missing: u64, until: u64) -> Result<()> {
        let Some(chat) = self.current.and_then(|id| self.chats.get_mut(&id)) else {
            return Ok(());
        };
        let id = chat.info.id;
        let until = until.min(chat.info.last);
        let here = without_gaps(self.cache.get(id, missing, until)?).into_iter().next().unwrap_or_default();
        let here = here
            .first()
            .zip(here.last())
            .filter(|(first, _)| first.seq == missing)
            .map(|(_, last)| last.seq);
        if missing > until || here == Some(until) {
            return self.set_window(id, from, until);
        }
        if let (Some(last), false) = (here, self.connected) {
            // A part is better than nothing
            return self.set_window(id, from, last);
        }
        if self.connected {
            chat.loading = true;
            let name = self.name_of(id);
            self.record(format!("The lines {missing} to {until} of {name} are not here. Asking for them"), false);
            let command = Command::Log {
                conversation: id,
                range: Range::Between { from: missing, to: until },
                limit: None,
            };
            let purpose = Purpose::Window {
                conversation: id,
                from,
                until,
                since: Instant::now(),
            };
            self.request(command, purpose);
        }
        Ok(())
    }

    fn set_window(&mut self, id: u64, from: u64, until: u64) -> Result<()> {
        // The user may have gone to another one meanwhile
        if self.current != Some(id) {
            return Ok(());
        }
        let Some(chat) = self.chats.get_mut(&id) else { return Ok(()) };
        let last = chat.info.last.min(chat.received.max(until));
        // At the end, follows the new lines again
        chat.until = Some(until).filter(|until| *until < last);
        chat.wanted = chat.until.unwrap_or(last) + 1 - from;
        self.reload(id)
    }

    /// The user saw the end of the current conversation.
    pub fn seen(&mut self) {
        let Some(chat) = self.current.and_then(|id| self.chats.get_mut(&id)) else {
            return;
        };
        let Some(last) = chat.lines.last().map(|line| line.seq) else { return };
        if !self.connected || chat.info.read >= last || !chat.has_end() {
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
                self.news = self.news.map(|count| count + log.lines.len());
                self.record_lines(conversation, &log.lines, "");
                self.add(conversation, &log.lines)?;
                self.resumed(conversation)
            }
            (Purpose::Resume { conversation, from, to }, Response::Sync { valid, log }) => {
                self.news = self.news.map(|count| count + log.lines.len());
                let how = if valid { "" } else { ", in place of a wrong copy" };
                self.record_lines(conversation, &log.lines, how);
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
            (Purpose::Older { conversation, since }, Response::Log(Log { lines, .. })) => {
                self.record_lines(conversation, &lines, &format!(", in {} ms", since.elapsed().as_millis()));
                self.add(conversation, &lines)?;
                if let Some(chat) = self.chats.get_mut(&conversation) {
                    // Without lines there is no reason to try again
                    chat.loading = lines.is_empty();
                }
                self.reload(conversation)
            }
            (
                Purpose::Window {
                    conversation,
                    from,
                    until,
                    since,
                },
                Response::Log(log),
            ) => {
                self.record_lines(conversation, &log.lines, &format!(", in {} ms", since.elapsed().as_millis()));
                self.add(conversation, &log.lines)?;
                if let Some(chat) = self.chats.get_mut(&conversation) {
                    chat.loading = false;
                }
                self.set_window(conversation, from, until)
            }
            (Purpose::Repair { conversation, from, to }, Response::Log(log)) => {
                self.record_lines(conversation, &log.lines, "");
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
                        let name = self.name_of(conversation);
                        let text = format!("The copy of the lines {from} to {to} of {name} is wrong. Getting them again");
                        self.record(text, true);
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
            (Purpose::Sessions, Response::Sessions(sessions)) => {
                self.sessions = Some(sessions);
                Ok(())
            }
            (_, Response::LoggedOut { count }) => {
                self.note(match count {
                    0 => "No browser was logged in".to_string(),
                    1 => "1 browser was logged out".to_string(),
                    _ => format!("{count} browsers were logged out"),
                });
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
        self.check_news();
        self.reload(id)
    }

    fn failed(&mut self, purpose: Option<Purpose>, code: ErrorCode, message: String) -> Result<()> {
        if let (Some(Purpose::Resume { conversation, .. }), ErrorCode::NotFound) = (&purpose, code) {
            // Our copy doesn't make sense to the daemon
            self.cache.forget(*conversation)?;
            return self.resume(*conversation);
        }
        if self.current != Some(SYSTEM) {
            self.record(format!("The daemon refused a request: {message}"), true);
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
                if let Some(warning) = status.warning.clone().filter(|_| status.warning != self.status.warning) {
                    self.note(warning);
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
                if awaited || self.undecided {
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
            let name = &self.chats[&id].info.name;
            let text = format!("The lines {expected} to {} of {name} didn't arrive. Asking for them", first - 1);
            self.record(text, true);
            self.repair(id, expected, first - 1);
        }
        let Some(chat) = self.chats.get_mut(&id) else { return Ok(()) };
        if !chat.has_end() {
            // They are not in the part that is shown
            Ok(())
        } else if chat.lines.last().is_some_and(|line| line.seq + 1 == first) {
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

    /// Takes a conversation and the ones below it out of the list, except the channels we are in.
    pub fn close_below(&mut self, id: u64) -> Result<()> {
        if !self.connected {
            self.note("Not connected to the daemon".to_string());
            return Ok(());
        }
        let list: Vec<(u64, bool)> = self
            .list()
            .iter()
            .map(|chat| (chat.info.id, chat.info.joined))
            .filter(|(id, _)| *id != SYSTEM)
            .collect();
        let Some(start) = list.iter().position(|(other, _)| *other == id) else {
            return Ok(());
        };
        let closed: Vec<u64> = list[start..].iter().filter(|(_, joined)| !joined).map(|(id, _)| *id).collect();
        if closed.is_empty() {
            self.note("There is nothing to close from here down".to_string());
            return Ok(());
        }
        for conversation in &closed {
            self.act(Command::Close { conversation: *conversation });
        }
        if !self.current.is_some_and(|id| closed.contains(&id)) {
            return Ok(());
        }
        // The closest one that stays, first above
        let above = start.checked_sub(1).map(|i| list[i].0);
        let next = above.or_else(|| list.iter().map(|(id, _)| *id).find(|id| !closed.contains(id)));
        self.show(next.unwrap_or(SYSTEM))
    }

    /// Opens a private conversation and shows it, saying something if there is a text.
    pub fn query(&mut self, nick: String, text: Option<String>) {
        self.request(Command::Query { nick }, Purpose::Query { text });
    }

    /// Asks who is connected to the daemon, and who was.
    pub fn ask_sessions(&mut self) {
        self.request(Command::Sessions { password: None }, Purpose::Sessions);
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

fn system_info() -> Conversation {
    Conversation {
        id: SYSTEM,
        network: String::new(),
        kind: Kind::Server,
        name: "System".to_string(),
        open: true,
        joined: false,
        topic: String::new(),
        modes: String::new(),
        last: 0,
        read: 0,
        unread: 0,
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
