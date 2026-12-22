use crate::link::{Incoming, Link, Outgoing};
use crate::model::Model;
use crate::tui::commands::{CmdErr, CmdOk};
use crate::tui::constants::{MIN_CHAT_WIDTH, MIN_HEIGHT};
use crate::tui::traits::{Dirty, Draw, Resize};
use crate::tui::widgets::bufferlist::BufferList;
use crate::tui::widgets::chat::message::local_time;
use crate::tui::widgets::chat::Chat;
use crate::tui::widgets::nicklist::NickList;
use crate::tui::widgets::prompt::Prompt;
use crate::tui::widgets::status::Status;
use crate::tui::widgets::topic::Topic;
use crate::tui::widgets::vertbar::{VertBar, VertBarType};
use crossterm::cursor::MoveTo;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::{Color, Print, Stylize};
use crossterm::terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate};
use crossterm::{event, QueueableCommand};
use crust_proto::raw::strip_formatting;
use crust_proto::{Connection, Kind};
use std::io;
use std::io::Write;
use std::time::Duration;

mod commands;
mod constants;
mod position;
mod text;
mod traits;
mod widgets;

/// Lines to load by itself to fill the screen
const MAX_AUTOMATIC: usize = 5000;

pub struct Window {
    buffer_list: BufferList,
    topic: Topic,
    chat: Chat,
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
        self.chat.draw(&mut self.out)?;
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
            let mut wait = Duration::from_millis(16);
            while event::poll(wait).map_err(screen_error)? {
                wait = Duration::ZERO;
                redraw = true;
                match event::read().map_err(screen_error)? {
                    Event::Resize(width, height) => self.resize(width, height),
                    Event::Key(key) if key.kind != KeyEventKind::Release && self.key(key).map_err(cache_error)? => return Ok(()),
                    _ => {}
                }
            }

            self.receive().map_err(cache_error)?;
            if self.model.changed {
                self.model.changed = false;
                redraw = true;
                self.update();
            }
            if self.can_draw() {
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
        match key.code {
            KeyCode::Char('c') if control => return Ok(true),
            KeyCode::Char('n') if control => self.change_conversation(1)?,
            KeyCode::Char('p') if control => self.change_conversation(-1)?,
            // The status also tells the position
            KeyCode::PageUp => {
                self.chat.page_up();
                self.model.changed = true;
            }
            KeyCode::PageDown => {
                self.chat.page_down();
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

    fn change_conversation(&mut self, step: isize) -> rusqlite::Result<()> {
        let list: Vec<u64> = self.model.list().iter().map(|chat| chat.info.id).collect();
        if list.is_empty() {
            return Ok(());
        }
        let position = list.iter().position(|id| Some(*id) == self.model.current).unwrap_or(0) as isize;
        self.model.show(list[(position + step).rem_euclid(list.len() as isize) as usize])
    }

    fn run_command(&mut self, text: &str) -> rusqlite::Result<bool> {
        self.chat.to_bottom();
        self.model.changed = true;
        match commands::try_run(&mut self.model, text) {
            Ok(CmdOk::Ran) => {}
            Ok(CmdOk::Print(lines)) => lines.into_iter().for_each(|line| self.model.note(line)),
            Ok(CmdOk::ToggleRaw) => {
                self.raw = !self.raw;
            }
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
            let mark = if Some(info.id) == self.model.current { '›' } else { ' ' };
            let unread = if info.unread > 0 { format!("{} ", info.unread) } else { String::new() };
            (color, format!("{mark}{unread}{}", info.name))
        });
        self.buffer_list.set(list.collect());

        let rank = |symbol: &Option<char>| symbol.map_or(usize::MAX, |symbol| "~&@%+".find(symbol).unwrap_or(5));
        let mut members: Vec<_> = chat.map(|chat| chat.members.iter().collect()).unwrap_or_default();
        members.sort_by_key(|(nick, symbol)| (rank(symbol), nick.to_lowercase()));
        let nicks = members
            .into_iter()
            .map(|(nick, symbol)| (Color::Cyan, format!("{}{nick}", symbol.unwrap_or(' '))));
        self.nicks.set(nicks.collect());

        let topic = chat.map(|chat| match chat.info.topic.as_str() {
            "" => chat.info.name.clone(),
            topic => format!("{}: {topic}", chat.info.name),
        });
        self.topic.set(strip_formatting(&topic.unwrap_or_default()));

        self.status.set(self.describe_status());
        self.prompt
            .set(self.model.status.nick.as_ref().map(|nick| format!("[{nick}]")).unwrap_or_default());
    }

    fn describe_status(&self) -> String {
        let problem = |text: &Option<String>| text.as_ref().map(|text| format!(" - {}", strip_formatting(text))).unwrap_or_default();
        if !self.model.connected {
            return format!(" Not connected to the daemon{}", problem(&self.model.problem));
        }
        let status = &self.model.status;
        let network = status.network.as_deref().unwrap_or_default();
        let mut text = match status.connection {
            Connection::Online => format!(" {network}"),
            Connection::Connecting => format!(" Connecting to {network}..."),
            Connection::Disconnected if network.is_empty() => " Not connected. Use /connect, or /help".to_string(),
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
        text
    }
}
