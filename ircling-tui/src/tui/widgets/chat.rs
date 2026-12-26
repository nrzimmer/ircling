use crate::model::{Chat as ChatModel, Entry};
use crate::tui::colors::nick_color;
use crate::tui::constants::{MIN_BUFFER_LIST_WIDTH, MIN_NICK_LIST_WIDTH};
use crate::tui::links::{self, find_urls, locate, word_at, Mark, Target};
use crate::tui::position::{Point, Size};
use crate::tui::text::{fit, fitting_indent, lost_spaces, wrap};
use crate::tui::traits::Draw;
use crate::{impl_dirty, impl_resize};
use crossterm::cursor::MoveTo;
use crossterm::style::Color;
use crossterm::QueueableCommand;
use ircling_proto::raw::{reorders, show_name};
use message::{local_time, ChatMessage};
use std::io;
use std::ops::Range;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub mod message;

/// `12:34:56 `
const TIME_WIDTH: usize = 9;
const TIME_FORMAT: &str = "%H:%M:%S ";

/// A row of the screen, and where it comes from: a line, the position of a note after it, or 0 for the line
/// itself, and the part of the wrapped text.
#[derive(Clone)]
struct Row {
    key: (u64, usize, usize),
    color: Color,
    text: String,
    marks: Vec<Mark>,
    /// Where a day starts
    is_day: bool,
    /// If it continues the row before
    joint: Option<Joint>,
}

/// What wrapping a text changed where it was broken.
#[derive(Clone, Copy)]
struct Joint {
    lost_spaces: usize,
    indent: usize,
}

/// The number of a line, the position of a note after it, and the part.
pub type Key = (u64, usize, usize);

/// A row and a column of it.
type Cell = (Key, usize);

/// Somewhere to go to, that may not be loaded yet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Goal {
    Start,
    /// The start of the day of the row before this one
    DayStart(Key),
    /// The end of the day of the row after this one
    DayEnd(Key),
}

/// What happened when trying to go to a goal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Progress {
    Arrived,
    NeedsOlder,
    NeedsNewer,
}

pub struct Chat {
    pub pos: Point,
    pub size: Size,
    rows: Vec<Row>,
    /// The row at the bottom, or `None` to follow the newest
    anchor: Option<(u64, usize, usize)>,
    /// Rows of the screen and their columns under the mouse, if there is something to click. A link may have more
    /// than one.
    hovered: Vec<(usize, Range<usize>)>,
    /// Where the button of the mouse was pressed, while it is
    pressed: Option<Cell>,
    /// Where the selection started and where it goes to, both included. The second may be before the first.
    selection: Option<(Cell, Cell)>,
    /// Whether the rows have the start and the end of the log
    has_start: bool,
    has_end: bool,
    dirty: bool,
}

impl Chat {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            pos: (MIN_BUFFER_LIST_WIDTH + 1, 1).into(),
            size: (width.saturating_sub(MIN_BUFFER_LIST_WIDTH + MIN_NICK_LIST_WIDTH + 2), height.saturating_sub(3)).into(),
            rows: Vec::new(),
            anchor: None,
            hovered: Vec::new(),
            pressed: None,
            selection: None,
            has_start: true,
            has_end: true,
            dirty: true,
        }
    }

    /// Prepares what to show. With `raw`, shows every line exactly as it was.
    pub fn set(&mut self, chat: Option<&ChatModel>, raw: bool) {
        self.dirty = true;
        self.rows.clear();
        self.has_start = chat.is_none_or(|chat| chat.is_complete());
        self.has_end = chat.is_none_or(|chat| chat.has_end());
        let Some(chat) = chat else { return };
        let mut notes = chat.notes.iter().peekable();
        let first = chat.lines.first().map_or(0, |line| line.seq);
        let mut day = None;
        // Notes about lines that are not loaded come back with them
        while notes.next_if(|(after, _)| *after < first && first > 1).is_some() {}
        while let Some((after, text)) = notes.next_if(|(after, _)| *after < first || chat.lines.is_empty()) {
            self.add((*after, 1, 0), None, &ChatMessage::Note { message: text.clone() });
        }
        for line in &chat.lines {
            let message = match raw {
                true => Some(ChatMessage::Raw {
                    direction: line.direction,
                    text: line.text.clone(),
                }),
                false => ChatMessage::new(line, chat.info.kind),
            };
            if let Some(message) = message {
                let time = local_time(line.at);
                if day.replace(time.date_naive()) != Some(time.date_naive()) {
                    self.add((line.seq, 0, 0), None, &ChatMessage::ChangeDay { date: time.date_naive() });
                }
                self.add((line.seq, 0, 1), Some(time.format(TIME_FORMAT).to_string()), &message);
            }
            let mut position = 0;
            while let Some((_, text)) = notes.next_if(|(after, _)| *after <= line.seq) {
                position += 1;
                self.add((line.seq, position, 0), None, &ChatMessage::Note { message: text.clone() });
            }
        }
    }

    /// Prepares the log of the interface.
    pub fn set_log<'a>(&mut self, entries: impl IntoIterator<Item = &'a Entry>) {
        self.dirty = true;
        self.rows.clear();
        (self.has_start, self.has_end) = (true, true);
        let mut day = None;
        for entry in entries {
            let time = local_time(entry.at);
            if day.replace(time.date_naive()) != Some(time.date_naive()) {
                self.add((entry.number, 0, 0), None, &ChatMessage::ChangeDay { date: time.date_naive() });
            }
            let message = entry.text.clone();
            let message = match entry.is_problem {
                true => ChatMessage::Note { message },
                false => ChatMessage::Info { message },
            };
            self.add((entry.number, 0, 1), Some(time.format(TIME_FORMAT).to_string()), &message);
        }
    }

    /// Shows pairs of texts in two columns, from the start. The ones without the second are titles.
    pub fn set_manual(&mut self, manual: &[(String, String)]) {
        const COLUMN: usize = 24;
        self.dirty = true;
        self.rows.clear();
        for (i, (left, right)) in manual.iter().enumerate() {
            let is_title = right.is_empty();
            let texts = match left.width() {
                _ if is_title => vec![left.clone()],
                // Doesn't fit in the column
                width if width + 2 >= COLUMN => vec![format!("  {left}"), format!("{}{right}", " ".repeat(COLUMN))],
                _ => vec![format!("{}{right}", fit(&format!("  {left}"), COLUMN))],
            };
            let indent = if is_title { 0 } else { COLUMN };
            let width = self.size.width.max(1) as usize;
            let mut part = 0;
            for (text, joint) in texts.iter().flat_map(|text| wrap_with_joints(text, width, indent)) {
                part += 1;
                self.rows.push(Row {
                    key: (i as u64, 0, part - 1),
                    color: if is_title { Color::Yellow } else { Color::Reset },
                    text,
                    marks: Vec::new(),
                    is_day: false,
                    joint,
                });
            }
        }
        let bottom = self.rows.get((self.size.height as usize).saturating_sub(1));
        self.anchor = bottom.filter(|_| self.rows.len() > self.size.height as usize).map(|row| row.key);
    }

    fn add(&mut self, key: (u64, usize, usize), time: Option<String>, message: &ChatMessage) {
        let (color, text) = message.render();
        let text = format!("{}{text}", time.unwrap_or_else(|| " ".repeat(TIME_WIDTH)));
        let width = self.size.width.max(1) as usize;
        let (rows, joints): (Vec<_>, Vec<_>) = wrap_with_joints(&text, width, TIME_WIDTH).into_iter().unzip();

        let mut parts = Vec::new();
        let mut start = TIME_WIDTH;
        // Only of who is talking, so that the rest is not distracting
        let is_speech = matches!(message, ChatMessage::FromUser { .. } | ChatMessage::Action { .. } | ChatMessage::Notice { .. });
        for nick in message.nicks() {
            let shown = show_name(nick);
            if let Some(i) = text[start..].find(&shown) {
                parts.push((
                    start + i..start + i + shown.len(),
                    Target::Nick(nick.into()),
                    is_speech.then(|| nick_color(nick)),
                ));
                start += i + shown.len();
            }
        }
        for (i, part) in find_urls(&text).into_iter().enumerate() {
            let id = format!("{}-{}-{}-{i}", key.0, key.1, key.2);
            let url = text[part.clone()].into();
            parts.push((part, Target::Url { id, url }, None));
        }
        let mut marks = vec![Vec::new(); rows.len()];
        for (part, target, color) in parts {
            for (row, columns) in locate(&text, &rows, fitting_indent(width, TIME_WIDTH), &part) {
                let target = target.clone();
                marks[row].push(Mark { columns, target, color });
            }
        }

        for (i, ((text, marks), joint)) in rows.into_iter().zip(marks).zip(joints).enumerate() {
            self.rows.push(Row {
                key: (key.0, key.1, key.2 + i),
                color,
                text,
                marks,
                is_day: i == 0 && matches!(message, ChatMessage::ChangeDay { .. }),
                joint,
            });
        }
    }

    /// The row at this point of the screen and the column in it.
    fn at(&self, x: u16, y: u16) -> Option<(&Row, usize)> {
        let column = x.checked_sub(self.pos.x).filter(|column| *column < self.size.width)?;
        let row = self.visible().get(y.checked_sub(self.pos.y)? as usize)?;
        Some((row, column as usize))
    }

    /// The address at this point of the screen.
    pub fn url_at(&self, x: u16, y: u16) -> Option<&str> {
        match &self.mark_at(x, y)?.target {
            Target::Url { url, .. } => Some(url),
            Target::Nick(_) => None,
        }
    }

    fn mark_at(&self, x: u16, y: u16) -> Option<&Mark> {
        let (row, column) = self.at(x, y)?;
        row.marks.iter().find(|mark| mark.columns.contains(&column))
    }

    /// The nick at this point of the screen: of who did something, or a word that is one, as told by `is_nick`.
    pub fn nick_at(&self, x: u16, y: u16, is_nick: impl Fn(&str) -> bool) -> Option<&str> {
        self.nick_and_columns(x, y, is_nick).map(|(nick, _)| nick)
    }

    fn nick_and_columns(&self, x: u16, y: u16, is_nick: impl Fn(&str) -> bool) -> Option<(&str, Range<usize>)> {
        match self.mark_at(x, y) {
            Some(mark) => match &mark.target {
                Target::Nick(nick) => Some((nick, mark.columns.clone())),
                Target::Url { .. } => None,
            },
            None => {
                let (row, column) = self.at(x, y)?;
                word_at(&row.text, column).filter(|(word, _)| is_nick(word))
            }
        }
    }

    /// Shows what is under the mouse, except `own`, and tells if there is something.
    pub fn hover(&mut self, x: u16, y: u16, own: &str, is_nick: impl Fn(&str) -> bool) -> bool {
        let mut hovered = Vec::new();
        let url = self.mark_at(x, y).filter(|mark| matches!(mark.target, Target::Url { .. }));
        if let Some(mark) = url {
            // All the rows of the link
            for (i, row) in self.visible().iter().enumerate() {
                let parts = row.marks.iter().filter(|other| other.target == mark.target);
                hovered.extend(parts.map(|part| (i, part.columns.clone())));
            }
        } else if let Some((nick, columns)) = self.nick_and_columns(x, y, is_nick) {
            if !nick.eq_ignore_ascii_case(own) {
                hovered.push(((y - self.pos.y) as usize, columns));
            }
        }
        self.dirty |= self.hovered != hovered;
        self.hovered = hovered;
        !self.hovered.is_empty()
    }

    /// The button of the mouse was pressed here. Forgets what was selected.
    pub fn press(&mut self, x: u16, y: u16) {
        self.clear_selection();
        self.pressed = self.at(x, y).map(|(row, column)| (row.key, column));
    }

    /// Whether the button was pressed in the log and not released yet.
    pub fn is_pressed(&self) -> bool {
        self.pressed.is_some()
    }

    /// Selects from where the button was pressed to this point of the screen, or the closest one.
    pub fn select_to(&mut self, x: u16, y: u16) {
        let Some(start) = self.pressed else { return };
        let visible = self.visible();
        let last = visible.len().saturating_sub(1);
        let Some(row) = visible.get((y.saturating_sub(self.pos.y) as usize).min(last)) else {
            return;
        };
        let column = x.saturating_sub(self.pos.x).min(self.size.width.saturating_sub(1));
        let end = (row.key, column as usize);
        // A click that didn't move selects nothing
        if self.selection.is_some() || start != end {
            self.dirty |= self.selection != Some((start, end));
            self.selection = Some((start, end));
        }
    }

    /// The button was released. Returns what was selected.
    pub fn release(&mut self) -> Option<String> {
        self.pressed.take()?;
        Some(self.selected_text()).filter(|text| !text.is_empty())
    }

    pub fn clear_selection(&mut self) {
        self.pressed = None;
        self.dirty |= self.selection.take().is_some();
    }

    /// The columns of a row that are selected.
    fn selected_columns(&self, row: &Row) -> Option<Range<usize>> {
        let (a, b) = self.selection?;
        let (first, last) = (a.min(b), a.max(b));
        if row.key < first.0 || row.key > last.0 {
            return None;
        }
        let start = if row.key == first.0 { first.1 } else { 0 };
        let end = if row.key == last.0 { last.1 + 1 } else { usize::MAX };
        Some(start..end.min(row.text.width()))
    }

    /// As it was before being wrapped, with a line for each message.
    fn selected_text(&self) -> String {
        let mut result = String::new();
        let mut is_first = true;
        for row in &self.rows {
            let Some(columns) = self.selected_columns(row) else { continue };
            let mut skipped = 0;
            if !std::mem::take(&mut is_first) {
                match row.joint {
                    Some(joint) => result.extend(std::iter::repeat_n(' ', joint.lost_spaces)),
                    None => {
                        result.truncate(result.trim_end_matches(' ').len());
                        result.push('\n');
                    }
                }
            }
            if let Some(joint) = row.joint {
                skipped = joint.indent;
            }
            let mut column = 0;
            for ch in row.text.chars().filter(|ch| !ch.is_control() && !reorders(*ch)) {
                if column >= skipped && columns.contains(&column) {
                    result.push(ch);
                }
                column += ch.width().unwrap_or(0);
            }
        }
        result.truncate(result.trim_end_matches(' ').len());
        result
    }

    /// Number of rows up to the bottom of the screen.
    fn end(&self) -> usize {
        match self.anchor {
            Some(anchor) => self.rows.partition_point(|row| row.key <= anchor),
            None => self.rows.len(),
        }
    }

    /// The last row on the screen, if it is not the end of the log.
    pub fn place(&self) -> Option<Key> {
        self.anchor
    }

    pub fn set_place(&mut self, place: Option<Key>) {
        self.anchor = place;
        self.dirty = true;
    }

    pub fn is_at_bottom(&self) -> bool {
        self.anchor.is_none()
    }

    /// Whether older lines are needed to fill the screen, with one more screen in advance.
    pub fn needs_more(&self) -> bool {
        self.end() < self.size.height as usize * 2
    }

    /// The same for newer lines, when the end is not here.
    pub fn needs_newer(&self) -> bool {
        !self.has_end && self.rows.len() - self.end() < self.size.height as usize
    }

    /// The start of the day of the first row on the screen, or of the previous day if it is already there.
    pub fn day_start(&self) -> Option<Goal> {
        self.visible().first().map(|row| Goal::DayStart(row.key))
    }

    /// The end of the day of the last row on the screen, or of the next day if it is already there.
    pub fn day_end(&self) -> Option<Goal> {
        self.visible().last().map(|row| Goal::DayEnd(row.key))
    }

    pub fn go_to(&mut self, goal: Goal) -> Progress {
        match goal {
            Goal::Start if self.has_start => self.put_first(0),
            Goal::Start => return Progress::NeedsOlder,
            Goal::DayStart(key) => {
                let before = self.rows.partition_point(|row| row.key < key);
                let start = self.rows[..before].iter().rposition(|row| row.is_day);
                match start {
                    // The first one may be in the middle of its day
                    Some(i) if self.has_start || self.rows[..i].iter().any(|row| row.is_day) => self.put_first(i),
                    _ if self.has_start => self.put_first(0),
                    _ => return Progress::NeedsOlder,
                }
            }
            Goal::DayEnd(key) => {
                // If the next row starts a day, it is the end of that one
                let after = (self.rows.partition_point(|row| row.key <= key) + 1).min(self.rows.len());
                match self.rows[after..].iter().position(|row| row.is_day) {
                    Some(i) => self.put_last(after + i),
                    None if self.has_end => self.to_bottom(),
                    None => return Progress::NeedsNewer,
                }
            }
        }
        Progress::Arrived
    }

    /// Puts a row at the top of the screen, or as close to it as possible.
    fn put_first(&mut self, row: usize) {
        self.put_last(row + self.size.height as usize);
    }

    /// Puts this number of rows up to the bottom of the screen.
    fn put_last(&mut self, end: usize) {
        let end = end.max(self.size.height as usize).min(self.rows.len());
        // Without the end of the log, there is nothing to follow
        let is_end = end == self.rows.len() && self.has_end;
        self.anchor = self.rows[..end].last().filter(|_| !is_end).map(|row| row.key);
        self.dirty = true;
    }

    pub fn page_up(&mut self) {
        self.scroll_up((self.size.height as usize).saturating_sub(1));
    }

    pub fn page_down(&mut self) {
        self.scroll_down((self.size.height as usize).saturating_sub(1));
    }

    pub fn scroll_up(&mut self, rows: usize) {
        let height = self.size.height as usize;
        let end = self.end().saturating_sub(rows).max(height.min(self.rows.len()));
        if end < self.rows.len() && end > 0 {
            self.anchor = Some(self.rows[end - 1].key);
        }
        self.dirty = true;
    }

    pub fn scroll_down(&mut self, rows: usize) {
        self.put_last(self.end() + rows);
    }

    pub fn to_bottom(&mut self) {
        self.anchor = None;
        self.dirty = true;
    }

    /// The rows on the screen.
    fn visible(&self) -> &[Row] {
        let end = self.end();
        &self.rows[end.saturating_sub(self.size.height as usize)..end]
    }
}

/// The rows of a text, and how each one continues the one before.
fn wrap_with_joints(text: &str, width: usize, indent: usize) -> Vec<(String, Option<Joint>)> {
    let rows = wrap(text, width, indent);
    let indent = fitting_indent(width, indent);
    let lost = lost_spaces(text, &rows, indent);
    let joint = |(i, lost_spaces)| (i > 0).then_some(Joint { lost_spaces, indent });
    let joints: Vec<_> = lost.into_iter().enumerate().map(joint).collect();
    rows.into_iter().zip(joints).collect()
}

impl Draw for Chat {
    fn draw(&mut self, out: &mut impl QueueableCommand) -> io::Result<()> {
        if self.dirty {
            self.dirty = false;
            let visible = self.visible();
            for i in 0..self.size.height {
                out.queue(MoveTo(self.pos.x, self.pos.y + i))?;
                let (color, text, marks) = match visible.get(i as usize) {
                    Some(row) => (row.color, row.text.as_str(), row.marks.as_slice()),
                    None => (Color::Reset, "", Default::default()),
                };
                let hovered = self.hovered.iter().find(|(row, _)| *row == i as usize).map(|(_, columns)| columns);
                let selected = visible.get(i as usize).and_then(|row| self.selected_columns(row));
                links::draw_selected(out, text, self.size.width as usize, color, marks, hovered, selected.as_ref())?;
            }
        }
        Ok(())
    }
}

impl_resize!(for Chat);
impl_dirty!(for Chat);

#[cfg(test)]
mod tests {
    use super::*;
    use ircling_proto::{Conversation, Direction, Kind, Line};

    fn model(from: u64, to: u64) -> ChatModel {
        let info = Conversation {
            id: 1,
            network: "net".into(),
            kind: Kind::Channel,
            name: "#c".into(),
            open: true,
            joined: true,
            topic: String::new(),
            modes: String::new(),
            last: to,
            read: 0,
            unread: 0,
        };
        let text = |seq| format!(":a!u@h PRIVMSG #c :message {seq}");
        ChatModel::with_lines(
            info,
            (from..=to)
                .map(|seq| Line::new(seq, 0, Direction::In, true, None, text(seq).as_bytes()))
                .collect(),
        )
    }

    #[test]
    fn goes_to_days() {
        const DAY: i64 = 24 * 3600 * 1000;
        // Lines 1 to 60, with 20 in each day. The first ones are not loaded.
        let mut model = model(11, 60);
        for line in &mut model.lines {
            line.at = (line.seq as i64 - 1) / 20 * DAY + DAY;
        }
        let mut chat = Chat::new(80, 13); // 10 rows
        chat.set(Some(&model), false);
        let top = |chat: &Chat| (chat.visible()[0].key.0, chat.visible()[0].is_day);
        let up = |chat: &mut Chat| chat.go_to(chat.day_start().unwrap());
        let down = |chat: &mut Chat| chat.go_to(chat.day_end().unwrap());
        assert_eq!((up(&mut chat), top(&chat)), (Progress::Arrived, (41, true)));
        assert_eq!((up(&mut chat), top(&chat)), (Progress::Arrived, (21, true)));
        let goal = chat.day_start().unwrap();
        assert_eq!((chat.go_to(goal), top(&chat)), (Progress::NeedsOlder, (21, true)));
        assert_eq!(chat.go_to(Goal::Start), Progress::NeedsOlder);
        for seq in (1..11).rev() {
            let text = b":a!u@h PRIVMSG #c :older";
            model.lines.insert(0, Line::new(seq, DAY, Direction::In, true, None, text));
        }
        chat.set(Some(&model), false);
        assert_eq!((chat.go_to(goal), top(&chat)), (Progress::Arrived, (1, true)));
        assert_eq!((up(&mut chat), top(&chat)), (Progress::Arrived, (1, true)));
        assert_eq!((down(&mut chat), last_shown(&chat)), (Progress::Arrived, 20));
        assert_eq!((down(&mut chat), last_shown(&chat)), (Progress::Arrived, 40));
        // The end is not here
        chat.has_end = false;
        assert_eq!((down(&mut chat), last_shown(&chat)), (Progress::NeedsNewer, 40));
        chat.scroll_down(500);
        assert!(!chat.is_at_bottom() && chat.needs_newer());
        chat.has_end = true;
        assert_eq!(down(&mut chat), Progress::Arrived);
        assert!(chat.is_at_bottom());
        assert_eq!((chat.go_to(Goal::Start), top(&chat)), (Progress::Arrived, (1, true)));
    }

    fn last_shown(chat: &Chat) -> u64 {
        chat.visible().last().unwrap().key.0
    }

    #[test]
    fn stays_in_place_when_lines_arrive() {
        let mut chat = Chat::new(80, 13); // 10 rows
        chat.set(Some(&model(50, 100)), false);
        assert_eq!((last_shown(&chat), chat.visible().len()), (100, 10));
        chat.page_up();
        assert_eq!(last_shown(&chat), 91);
        chat.set(Some(&model(20, 130)), false);
        assert_eq!(last_shown(&chat), 91);
        assert!(!chat.needs_more());
        for _ in 0..50 {
            chat.page_up();
        }
        assert_eq!((chat.visible()[0].key.0, chat.visible().len()), (20, 10));
        assert!(chat.needs_more());
        for _ in 0..50 {
            chat.page_down();
        }
        assert!(chat.is_at_bottom());
        assert_eq!(last_shown(&chat), 130);
    }

    #[test]
    fn finds_what_was_clicked() {
        let mut chat = Chat::new(60, 13);
        chat.resize((10, 1).into(), (30, 10).into());
        let mut model = model(1, 1);
        let text = ":b!u@h PRIVMSG #c :a: see https://example.org/a/long/address/here";
        model.lines.push(Line::new(2, 0, Direction::In, true, None, text.as_bytes()));
        chat.set(Some(&model), false);
        // Day, message 1, and in the third one: `00:00:00 <b> a: see `
        let is_nick = |word: &str| word == "a";
        let nick = |x, y| chat.nick_at(x, y, is_nick);
        assert_eq!((nick(20, 2), nick(19, 2), nick(22, 2)), (Some("a"), None, None));
        assert_eq!((nick(20, 3), nick(23, 3), nick(26, 3)), (Some("b"), Some("a"), None));
        let url = Some("https://example.org/a/long/address/here");
        let rows: Vec<_> = (1..11).filter(|y| chat.url_at(20, *y) == url).collect();
        assert_eq!(rows, [4, 5], "{:?}", chat.rows.iter().map(|row| &row.text).collect::<Vec<_>>());
        assert!(chat.hover(20, 5, "", is_nick));
        let hovered: Vec<_> = chat.hovered.iter().map(|(row, _)| *row).collect();
        assert_eq!(hovered, [3, 4]);
        assert!(chat.hover(20, 3, "", is_nick));
        assert_eq!(chat.hovered, [(2, 10..11)]);
        assert!(!chat.hover(20, 3, "B", is_nick) && chat.hovered.is_empty());
        assert_eq!(
            (chat.url_at(9, 4), chat.url_at(15, 4), chat.url_at(40, 4), chat.url_at(20, 0)),
            (None, None, None, None)
        );
    }

    #[test]
    fn colors_who_is_talking() {
        let mut chat = Chat::new(80, 13);
        let mut model = model(1, 1);
        for (seq, text) in [(2, ":b!u@h PRIVMSG #c :\x01ACTION waves\x01"), (3, ":a!u@h JOIN #c")] {
            model.lines.push(Line::new(seq, 0, Direction::In, true, None, text.as_bytes()));
        }
        chat.set(Some(&model), false);
        let colors: Vec<_> = chat.rows[1..].iter().map(|row| row.marks[0].color).collect();
        assert_eq!(colors, [Some(nick_color("a")), Some(nick_color("b")), None]);
        assert_ne!(colors[0], colors[1]);
    }

    #[test]
    fn selects() {
        let mut chat = Chat::new(60, 13);
        chat.resize((10, 1).into(), (30, 10).into());
        let mut model = model(1, 1);
        let text = ":b!u@h PRIVMSG #c :one two three four https://example.org/a/long/address/here 漢字 end";
        model.lines.push(Line::new(2, 0, Direction::In, true, None, text.as_bytes()));
        chat.set(Some(&model), false);
        let mut select = |from: (u16, u16), to: (u16, u16)| {
            chat.press(from.0, from.1);
            chat.select_to(to.0, to.1);
            chat.release()
        };
        // Day, message 1, and the third one in many rows
        assert_eq!(select((23, 2), (29, 2)).as_deref(), Some("message"));
        assert_eq!(select((29, 2), (23, 2)).as_deref(), Some("message"));
        assert_eq!(select((23, 2), (23, 2)), None);
        // To the end, from a point out of the log and below what there is. Without the breaks of the rows.
        let all = select((23, 2), (200, 200)).unwrap();
        let (first, second) = all.split_once('\n').unwrap();
        assert_eq!(first, "message 1");
        assert_eq!(&second[TIME_WIDTH..], "<b> one two three four https://example.org/a/long/address/here 漢字 end");
        // The button was pressed out of the log
        assert_eq!(select((5, 2), (29, 2)), None);

        // It stays in the same text when lines arrive
        chat.press(23, 2);
        chat.select_to(29, 2);
        model.lines.push(Line::new(3, 0, Direction::In, true, None, b":b!u@h PRIVMSG #c :new"));
        chat.set(Some(&model), false);
        assert_eq!(chat.release().as_deref(), Some("message"));
        chat.clear_selection();
        assert_eq!((chat.selected_text(), chat.is_pressed()), (String::new(), false));
    }

    #[test]
    fn shows_notes_where_they_happened() {
        let mut chat = Chat::new(80, 13);
        let mut model = model(1, 3);
        model.notes = vec![(0, "first".into()), (2, "second".into()), (3, "third".into())];
        chat.set(Some(&model), false);
        let texts: Vec<_> = chat.rows.iter().map(|row| row.text[TIME_WIDTH..].to_string()).collect();
        assert_eq!(texts[0], "! first");
        assert_eq!(texts[2..], ["<a> message 1", "<a> message 2", "! second", "<a> message 3", "! third"]);
        chat.set(None, false);
        assert!(chat.visible().is_empty() && chat.is_at_bottom());
    }
}
