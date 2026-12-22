use crate::link::{Incoming, Link, Outgoing};
use crate::model::Model;
use crate::tui::commands::{CmdErr, CmdOk};
use crate::tui::constants::{MIN_CHAT_WIDTH, MIN_HEIGHT};
use crate::tui::traits::{Dirty, Draw, Resize};
use crate::tui::widgets::bufferlist::{BufferList, Item};
use crate::tui::widgets::chat::message::local_time;
use crate::tui::widgets::chat::Chat;
use crate::tui::widgets::nicklist::NickList;
use crate::tui::widgets::prompt::Prompt;
use crate::tui::widgets::status::Status;
use crate::tui::widgets::topic::Topic;
use crate::tui::widgets::vertbar::{VertBar, VertBarType};
use crossterm::cursor::MoveTo;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crossterm::style::{Color, Print, Stylize};
use crossterm::terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate};
use crossterm::{event, QueueableCommand};
use crust_proto::raw::strip_formatting;
use crust_proto::{Connection, Kind};
use std::io;
use std::io::Write;
use std::time::{Duration, Instant};

mod commands;
mod constants;
pub mod links;
mod position;
mod text;
mod traits;
mod widgets;

/// Lines to load by itself to fill the screen
const MAX_AUTOMATIC: usize = 5000;

const WHEEL_ROWS: usize = 3;
/// The most time between the clicks of a double click
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

pub struct Window {
    buffer_list: BufferList,
    topic: Topic,
    chat: Chat,
    /// In place of the chat, when it is open
    help: Option<Chat>,
    nicks: NickList,
    status: Status,
    prompt: Prompt,
    left_bar: VertBar,
    right_bar: VertBar,
    width: u16,
    height: u16,
    out: io::Stdout,
    link: Link,
    connection: u64,
    model: Model,
    /// The conversation in `chat`
    shown: Option<u64>,
    raw: bool,
    /// The last nick clicked, to know when it is a double click
    clicked: Option<(Instant, String)>,
    /// Where the mouse is, after it moved for the first time
    mouse_at: Option<(u16, u16)>,
    /// The mouse is over something to click
    is_clickable: bool,
}

macro_rules! set_all_dirty {
    ($self:ident) => {
        $self.buffer_list.dirty();
        $self.topic.dirty();
        $self.chat.dirty();
        $self.nicks.dirty();
        $self.status.dirty();
        $self.prompt.dirty();
        $self.left_bar.dirty();
        $self.right_bar.dirty();
    };
}

impl Window {
    pub fn new(width: u16, height: u16, link: Link, model: Model) -> Self {
        let mut result = Self {
            buffer_list: BufferList::new(width, height),
            topic: Topic::new(width, height),
            chat: Chat::new(width, height),
            help: None,
            nicks: NickList::new(width, height),
            status: Status::new(width, height),
            prompt: Prompt::new(width, height),
            left_bar: VertBar::new(width, height, VertBarType::Left),
            right_bar: VertBar::new(width, height, VertBarType::Right),
            width,
            height,
            out: std::io::stdout(),
            link,
            connection: 0,
            model,
            shown: None,
            raw: false,
            clicked: None,
            mouse_at: None,
            is_clickable: false,
        };
        result.resize(width, height);
        result
    }

    fn can_draw(&self) -> bool {
        let needed_width = self.buffer_list.size.width + self.nicks.size.width + MIN_CHAT_WIDTH + 2; // 2 - vertical bars
        self.width >= needed_width && self.height >= MIN_HEIGHT
    }

    fn draw_terminal_too_small(&mut self) -> io::Result<()> {
        let text = " Terminal too small ";
        self.out.queue(Clear(ClearType::All))?;
        self.out
            .queue(MoveTo((self.width / 2).saturating_sub(text.len() as u16 / 2), self.height / 2))?;
        self.out.queue(Print(text.on(Color::Red).with(Color::White).bold()))?;
        self.out.flush()
    }

    fn draw(&mut self) -> io::Result<()> {
        if !self.can_draw() {
            return self.draw_terminal_too_small();
        }
        self.out.queue(BeginSynchronizedUpdate)?;
        self.left_bar.draw(&mut self.out)?;
        self.right_bar.draw(&mut self.out)?;
        self.buffer_list.draw(&mut self.out)?;
        self.topic.draw(&mut self.out)?;
        self.help.as_mut().unwrap_or(&mut self.chat).draw(&mut self.out)?;
        self.nicks.draw(&mut self.out)?;
        self.status.draw(&mut self.out)?;
        self.prompt.draw(&mut self.out)?;
        self.out.queue(EndSynchronizedUpdate)?;
        self.out.flush()
    }

    /// Calculates the position of everything. Each size is limited, since the terminal may be tiny.
    fn resize(&mut self, width: u16, height: u16) {
        self.width = width;
        self.height = height;

        self.buffer_list.resize(self.buffer_list.pos, self.buffer_list.size.set_height(height));

        self.left_bar
            .resize(self.left_bar.pos.set_x(self.buffer_list.size.width), self.left_bar.size.set_height(height));

        self.topic.resize(
            self.topic.pos.set_x(self.left_bar.pos.x + 1),
            self.topic.size.set_width(width.saturating_sub(self.left_bar.pos.x + 1)),
        );

        self.nicks.resize(
            self.nicks.pos.set_x(width.saturating_sub(self.nicks.size.width)),
            self.nicks.size.set_height(height.saturating_sub(3)), // topic + status + prompt
        );

        self.right_bar.resize(
            self.right_bar.pos.set_x(self.nicks.pos.x.saturating_sub(1)),
            self.right_bar.size.set_height(self.nicks.size.height),
        );

        self.chat.resize(
            self.chat.pos.set_x(self.topic.pos.x),
            (self.right_bar.pos.x.saturating_sub(self.chat.pos.x), self.right_bar.size.height).into(),
        );

        if self.help.is_some() {
            self.open_help();
        }

        self.status.resize(
            (self.chat.pos.x, height.saturating_sub(2)).into(),
            self.status.size.set_width(self.topic.size.width),
        );

        self.prompt.resize(
            (self.chat.pos.x, height.saturating_sub(1)).into(),
            self.prompt.size.set_width(self.status.size.width),
        );

        let _ = self.out.queue(Clear(ClearType::All));
        set_all_dirty!(self);
        self.model.changed = true;
    }

    pub fn run(&mut self) -> Result<(), String> {
        let cache_error = |e: rusqlite::Error| format!("Failed to use the local copy of the log: {e}");
        let screen_error = |e: io::Error| format!("Failed to use the terminal: {e}");
        loop {
            // Also sets the pace
            let mut redraw = false;
            let mouse_before = self.mouse_at;
            let mut wait = Duration::from_millis(16);
            while event::poll(wait).map_err(screen_error)? {
                wait = Duration::ZERO;
                match event::read().map_err(screen_error)? {
                    Event::Resize(width, height) => {
                        redraw = true;
                        self.resize(width, height);
                    }
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        redraw = true;
                        if self.key(key).map_err(cache_error)? {
                            return Ok(());
                        }
                    }
                    Event::Mouse(mouse) => {
                        self.mouse_at = Some((mouse.column, mouse.row));
                        self.mouse(mouse).map_err(cache_error)?;
                    }
                    _ => {}
                }
            }

            self.receive().map_err(cache_error)?;
            if self.model.changed {
                self.model.changed = false;
                redraw = true;
                self.update();
            }
            if self.can_draw() && self.help.is_none() {
                if self.chat.is_at_bottom() {
                    self.model.seen();
                }
                // At the bottom there is a limit, since a conversation may have few lines to show, like the one of a
                // server that only sent pings for months
                let loaded = self.model.current().map_or(0, |chat| chat.lines.len());
                if self.chat.needs_more() && (loaded < MAX_AUTOMATIC || !self.chat.is_at_bottom()) {
                    self.model.more().map_err(cache_error)?;
                }
            }
            for request in self.model.requests.drain(..) {
                let connection = self.connection;
                // If the thread is gone, so is the program
                let _ = self.link.outgoing.send(Outgoing { connection, request });
            }
            // What is under the mouse also changes when the text moves
            if (redraw || self.mouse_at != mouse_before) && self.can_draw() {
                redraw |= self.hover().map_err(screen_error)?;
            }
            if redraw {
                self.draw().map_err(screen_error)?;
            }
        }
    }

    fn receive(&mut self) -> rusqlite::Result<()> {
        // Limited, so that a lot of messages can't freeze the keyboard
        for incoming in self.link.incoming.try_iter().take(200) {
            match incoming {
                Incoming::Greeting { connection, hello } => {
                    self.connection = connection;
                    self.model.greeted(hello)?;
                }
                Incoming::Message(message) => self.model.receive(message)?,
                Incoming::Lost { reason } => self.model.lost(reason),
            }
        }
        Ok(())
    }

    /// Returns whether to quit.
    fn key(&mut self, key: KeyEvent) -> rusqlite::Result<bool> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::F(1) if self.help.is_none() => self.open_help(),
            KeyCode::F(1) | KeyCode::Esc => self.close_help(),
            KeyCode::Char('c') if control => return Ok(true),
            KeyCode::Char('n') if control => self.change_conversation(1)?,
            KeyCode::Char('p') if control => self.change_conversation(-1)?,
            KeyCode::Down if alt => self.change_conversation(1)?,
            KeyCode::Up if alt => self.change_conversation(-1)?,
            KeyCode::Char(digit @ '0'..='9') if alt => {
                // In the order of the keyboard, where 0 is the last
                let i = (digit as usize - '0' as usize + 9) % 10;
                self.go_to(i)?;
            }
            KeyCode::Char('a') if alt => self.go_to_unread()?,
            // The status also tells the position
            KeyCode::PageUp => {
                self.scrolled().page_up();
                self.model.changed = true;
            }
            KeyCode::PageDown => {
                self.scrolled().page_down();
                self.model.changed = true;
            }
            _ => {
                if let Some(text) = self.prompt.key_press(key) {
                    return self.run_command(&text);
                }
            }
        }
        Ok(false)
    }

    fn mouse(&mut self, mouse: MouseEvent) -> rusqlite::Result<()> {
        if !self.can_draw() {
            return Ok(());
        }
        match mouse.kind {
            // Most terminals keep Shift for themselves, and open the links that were told to them
            MouseEventKind::Down(MouseButton::Left) if mouse.modifiers.contains(KeyModifiers::SHIFT) => {
                if let Some(Err(problem)) = self.url_at(mouse.column, mouse.row).map(links::open) {
                    self.model.note(problem);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(i) = self.buffer_list.at(mouse.column, mouse.row) {
                    self.go_to(i)?;
                }
                let nick = self.nick_at(mouse.column, mouse.row).map(String::from);
                match (nick, self.clicked.take()) {
                    (Some(nick), Some((when, before))) if nick == before && when.elapsed() < DOUBLE_CLICK => {
                        self.close_help();
                        self.model.query(nick, None);
                    }
                    (nick, _) => self.clicked = nick.map(|nick| (Instant::now(), nick)),
                }
            }
            MouseEventKind::ScrollUp => {
                self.scrolled().scroll_up(WHEEL_ROWS);
                self.model.changed = true;
            }
            MouseEventKind::ScrollDown => {
                self.scrolled().scroll_down(WHEEL_ROWS);
                self.model.changed = true;
            }
            _ => {}
        }
        Ok(())
    }

    /// Shows what can be clicked under the mouse. Returns whether something has to be drawn.
    fn hover(&mut self) -> io::Result<bool> {
        let Some((x, y)) = self.mouse_at else { return Ok(false) };
        let own = self.model.status.nick.as_deref().unwrap_or_default();
        let members = self.model.current().map(|chat| &chat.members);
        let is_member = |word: &str| members.is_some_and(|members| members.keys().any(|nick| nick.eq_ignore_ascii_case(word)));
        // All of them, since the one that the mouse left also changes
        let over = [
            self.buffer_list.hover(x, y),
            self.topic.hover(x, y),
            self.nicks.hover(x, y, own),
            self.chat.hover(x, y, own, is_member) && self.help.is_none(),
        ];
        let is_clickable = over.contains(&true);
        let has_changed = is_clickable != self.is_clickable;
        if has_changed {
            self.is_clickable = is_clickable;
            links::set_pointer(&mut self.out, is_clickable)?;
        }
        let is_chat_dirty = self.chat.is_dirty() && self.help.is_none();
        Ok(has_changed || is_chat_dirty || self.buffer_list.is_dirty() || self.topic.is_dirty() || self.nicks.is_dirty())
    }

    fn url_at(&self, x: u16, y: u16) -> Option<&str> {
        let chat = self.help.as_ref().unwrap_or(&self.chat);
        chat.url_at(x, y).or_else(|| self.topic.url_at(x, y))
    }

    /// Someone else that is at this point of the screen, in the log or in the list.
    fn nick_at(&self, x: u16, y: u16) -> Option<&str> {
        let model = self.model.current()?;
        let is_member = |word: &str| model.members.keys().any(|nick| nick.eq_ignore_ascii_case(word));
        let in_chat = || self.chat.nick_at(x, y, is_member).filter(|_| self.help.is_none());
        let nick = self.nicks.at(x, y).or_else(in_chat)?;
        let is_own = self.model.status.nick.as_ref().is_some_and(|own| own.eq_ignore_ascii_case(nick));
        (!is_own).then_some(nick)
    }

    fn open_help(&mut self) {
        let mut help = Chat::new(self.width, self.height);
        help.resize(self.chat.pos, self.chat.size);
        help.set_manual(&commands::manual());
        self.help = Some(help);
        self.model.changed = true;
    }

    fn close_help(&mut self) {
        if self.help.take().is_some() {
            self.chat.dirty();
            self.model.changed = true;
        }
    }

    /// What the keys and the wheel move.
    fn scrolled(&mut self) -> &mut Chat {
        self.help.as_mut().unwrap_or(&mut self.chat)
    }

    /// Shows the conversation in this position of the list, if there is one.
    fn go_to(&mut self, i: usize) -> rusqlite::Result<()> {
        self.close_help();
        let id = self.model.list().get(i).map(|chat| chat.info.id);
        id.map_or(Ok(()), |id| self.model.show(id))
    }

    /// Goes to the next conversation with something unread.
    fn go_to_unread(&mut self) -> rusqlite::Result<()> {
        let list = self.model.list();
        let current = list.iter().position(|chat| Some(chat.info.id) == self.model.current).unwrap_or(0);
        let next = (1..list.len()).map(|step| (current + step) % list.len()).find(|i| list[*i].info.unread > 0);
        next.map_or(Ok(()), |i| self.go_to(i))
    }

    fn change_conversation(&mut self, step: isize) -> rusqlite::Result<()> {
        self.close_help();
        let list: Vec<u64> = self.model.list().iter().map(|chat| chat.info.id).collect();
        if list.is_empty() {
            return Ok(());
        }
        let position = list.iter().position(|id| Some(*id) == self.model.current).unwrap_or(0) as isize;
        self.model.show(list[(position + step).rem_euclid(list.len() as isize) as usize])
    }

    fn run_command(&mut self, text: &str) -> rusqlite::Result<bool> {
        self.close_help();
        self.chat.to_bottom();
        self.model.changed = true;
        match commands::try_run(&mut self.model, text) {
            Ok(CmdOk::Ran) => {}
            Ok(CmdOk::Print(lines)) => lines.into_iter().for_each(|line| self.model.note(line)),
            Ok(CmdOk::ToggleRaw) => {
                self.raw = !self.raw;
            }
            Ok(CmdOk::Help) => self.open_help(),
            Ok(CmdOk::Quit) => return Ok(true),
            Err(CmdErr::InvalidCommand(name)) => self.model.note(format!("Unknown command {name}. Try /help")),
            Err(CmdErr::InvalidParameters(usage)) => self.model.note(format!("Usage: {usage}")),
            Err(CmdErr::WrongConversation) => self.model.note("This doesn't work in this conversation".to_string()),
            Err(CmdErr::Cache(e)) => return Err(e),
        }
        Ok(false)
    }

    /// Passes to the widgets what changed in the model.
    fn update(&mut self) {
        if self.shown != self.model.current {
            self.shown = self.model.current;
            self.chat.to_bottom();
        }
        let chat = self.model.current();
        self.chat.set(chat, self.raw);

        let list = self.model.list().into_iter().map(|chat| {
            let info = &chat.info;
            let color = match () {
                _ if Some(info.id) == self.model.current => Color::White,
                _ if info.unread > 0 => Color::Yellow,
                _ if info.kind == Kind::Channel && !info.joined => Color::DarkGrey,
                _ => Color::DarkCyan,
            };
            Item {
                name: info.name.clone(),
                color,
                unread: info.unread,
                current: Some(info.id) == self.model.current,
            }
        });
        self.buffer_list.set(list.collect());

        let rank = |symbol: &Option<char>| symbol.map_or(usize::MAX, |symbol| "~&@%+".find(symbol).unwrap_or(5));
        let mut members: Vec<_> = chat.map(|chat| chat.members.iter().collect()).unwrap_or_default();
        members.sort_by_key(|(nick, symbol)| (rank(symbol), nick.to_lowercase()));
        let nicks = members
            .into_iter()
            .map(|(nick, symbol)| (Color::Cyan, format!("{}{nick}", symbol.unwrap_or(' '))));
        self.nicks.set(nicks.collect());

        let topic = chat.filter(|_| self.help.is_none()).map(|chat| match chat.info.topic.as_str() {
            "" => chat.info.name.clone(),
            topic => format!("{}: {topic}", chat.info.name),
        });
        self.topic.set(strip_formatting(&topic.unwrap_or_default()));

        self.status.set(self.describe_status());
        self.prompt
            .set(self.model.status.nick.as_ref().map(|nick| format!("[{nick}]")).unwrap_or_default());
    }

    fn describe_status(&self) -> String {
        if let Some(help) = &self.help {
            let more = if help.is_at_bottom() { "" } else { " | Page Down for more" };
            return format!(" Help - F1 or Esc to close{more}");
        }
        let problem = |text: &Option<String>| text.as_ref().map(|text| format!(" - {}", strip_formatting(text))).unwrap_or_default();
        if !self.model.connected {
            return format!(" Not connected to the daemon{} | F1: help", problem(&self.model.problem));
        }
        let status = &self.model.status;
        let network = status.network.as_deref().unwrap_or_default();
        let mut text = match status.connection {
            Connection::Online => format!(" {network}"),
            Connection::Connecting => format!(" Connecting to {network}..."),
            Connection::Disconnected if network.is_empty() => " Not connected. Use /connect".to_string(),
            Connection::Disconnected => format!(" Disconnected from {network}"),
        };
        if let Some(account) = &status.account {
            text += &format!(" ({account})");
        }
        text += &problem(&status.problem);
        if let Some(at) = status.retry_at {
            text += &format!(" - trying again at {}", local_time(at).format("%H:%M:%S"));
        }
        if let Some(chat) = self.model.current() {
            if !chat.info.modes.is_empty() {
                text += &format!(" | {} {}", chat.info.name, chat.info.modes);
            }
            if chat.is_loading() {
                text += " | loading...";
            }
        }
        if self.raw {
            text += " | /log";
        }
        if !self.chat.is_at_bottom() {
            text += " | Page Down for more";
        }
        text + " | F1: help"
    }
}
