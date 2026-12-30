use crate::history::{self, History};
use crate::link::{Incoming, Link, Outgoing};
use crate::model::{Model, SYSTEM};
use crate::tui::colors::nick_color;
use crate::tui::commands::{CmdErr, CmdOk};
use crate::tui::completion::Completion;
use crate::tui::constants::{MIN_CHAT_WIDTH, MIN_HEIGHT, MIN_NICK_LIST_WIDTH};
use crate::tui::traits::{Dirty, Draw, Resize};
use crate::tui::widgets::bufferlist::{BufferList, Item};
use crate::tui::widgets::chat::message::local_time;
use crate::tui::widgets::chat::{Chat, Goal, Progress};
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
use ircling_proto::raw::{show_name, strip_formatting};
use ircling_proto::{Connection, Conversation, Kind};
use std::io;
use std::io::Write;
use std::time::{Duration, Instant};

mod clipboard;
mod colors;
mod commands;
mod completion;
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
/// Time for each row that moves while selecting past the start or the end of the screen
const SELECTION_SCROLL: Duration = Duration::from_millis(50);

pub struct Window {
    buffer_list: BufferList,
    topic: Topic,
    chat: Chat,
    /// In place of the chat, when it is open: the help, or who is connected
    help: Option<Chat>,
    /// What is in it, with its name
    page: (&'static str, Vec<(String, String)>),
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
    history: History,
    /// The names to choose from, after Tab
    completion: Option<Completion>,
    /// The address of the daemon
    url: String,
    /// The conversation in `chat`
    shown: Option<u64>,
    raw: bool,
    /// Where to go to in the log as soon as it is loaded
    goal: Option<Goal>,
    /// The last nick clicked, to know when it is a double click
    clicked: Option<(Instant, String)>,
    /// The last time that the selection moved the log
    selection_scrolled: Instant,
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
    pub fn new(width: u16, height: u16, link: Link, model: Model, history: History, url: String) -> Self {
        let mut result = Self {
            buffer_list: BufferList::new(width, height),
            topic: Topic::new(width, height),
            chat: Chat::new(width, height),
            help: None,
            page: Default::default(),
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
            history,
            completion: None,
            url,
            shown: None,
            raw: false,
            goal: None,
            clicked: None,
            selection_scrolled: Instant::now(),
            mouse_at: None,
            is_clickable: false,
        };
        result.resize(width, height);
        result
    }

    fn can_draw(&self) -> bool {
        let needed_width = self.buffer_list.size.width + self.nicks.size.width + MIN_CHAT_WIDTH + self.left_bar.size.width + self.right_bar.size.width;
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

    fn resize(&mut self, width: u16, height: u16) {
        self.width = width;
        self.height = height;
        self.arrange();
        let _ = self.out.queue(Clear(ClearType::All));
        self.model.changed = true;
    }

    /// Only channels have a list of nicks.
    fn has_nicks(&self) -> bool {
        self.model.current().is_some_and(|chat| chat.info.kind == Kind::Channel)
    }

    /// Calculates the position of everything. Each size is limited, since the terminal may be tiny.
    fn arrange(&mut self) {
        let (width, height) = (self.width, self.height);
        let log_height = height.saturating_sub(3); // topic + status + prompt
                                                   // Without the list, it and its bar take no space
        let (nicks_width, bar_width) = if self.has_nicks() { (MIN_NICK_LIST_WIDTH, 1) } else { (0, 0) };

        self.buffer_list.resize(self.buffer_list.pos, self.buffer_list.size.set_height(height));

        self.left_bar
            .resize(self.left_bar.pos.set_x(self.buffer_list.size.width), self.left_bar.size.set_height(height));

        self.topic.resize(
            self.topic.pos.set_x(self.left_bar.pos.x + 1),
            self.topic.size.set_width(width.saturating_sub(self.left_bar.pos.x + 1)),
        );

        self.nicks
            .resize(self.nicks.pos.set_x(width.saturating_sub(nicks_width)), (nicks_width, log_height).into());

        self.right_bar.resize(
            self.right_bar.pos.set_x(self.nicks.pos.x.saturating_sub(bar_width)),
            (bar_width, log_height).into(),
        );

        // The rows are not the same
        self.chat.clear_selection();
        self.chat.resize(
            self.chat.pos.set_x(self.topic.pos.x),
            (self.right_bar.pos.x.saturating_sub(self.chat.pos.x), log_height).into(),
        );

        if self.help.is_some() {
            self.open_page();
        }

        self.status.resize(
            (self.chat.pos.x, height.saturating_sub(2)).into(),
            self.status.size.set_width(self.topic.size.width),
        );

        self.prompt.resize(
            (self.chat.pos.x, height.saturating_sub(1)).into(),
            self.prompt.size.set_width(self.status.size.width),
        );

        set_all_dirty!(self);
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

            self.scroll_selection();
            self.receive().map_err(cache_error)?;
            if self.model.changed {
                self.model.changed = false;
                redraw = true;
                self.update();
            }
            if self.can_draw() && self.help.is_none() {
                redraw |= self.pursue_goal().map_err(cache_error)?;
                if self.chat.needs_newer() {
                    self.model.newer().map_err(cache_error)?;
                }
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
                Incoming::Connecting => self.model.connecting(&self.url),
                Incoming::Lost { reason, retry } => self.model.lost(reason, retry),
            }
        }
        Ok(())
    }

    /// Remembers the place in the conversation that is shown, or shows the one that was just chosen. Has to be done
    /// before anything that may change either.
    fn sync(&mut self) {
        if self.shown == self.model.current {
            self.model.set_place(self.chat.place());
        } else {
            self.update();
        }
    }

    /// Returns whether to quit.
    fn key(&mut self, key: KeyEvent) -> rusqlite::Result<bool> {
        self.sync();
        self.scrolled().clear_selection();
        match (key.code, self.completion.take()) {
            (KeyCode::Tab | KeyCode::BackTab, completion) => {
                self.complete(completion, key.code == KeyCode::Tab);
                return Ok(false);
            }
            // As in zsh, it only accepts the name
            (KeyCode::Enter, Some(completion)) if completion.has_choices() && completion.chosen.is_some() => {
                self.model.changed = true;
                return Ok(false);
            }
            (KeyCode::Esc, Some(completion)) => {
                completion.undo(&mut self.prompt);
                self.model.changed = true;
                return Ok(false);
            }
            (_, Some(_)) => self.model.changed = true,
            _ => {}
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::F(1) if self.help.is_none() => self.open_help(),
            KeyCode::F(1) | KeyCode::Esc => self.close_help(),
            KeyCode::Char('c') if control => return Ok(true),
            KeyCode::Home if control => self.go_to_goal(Some(Goal::Start)),
            KeyCode::End if control => self.go_to_end()?,
            KeyCode::PageUp if control => {
                let goal = self.scrolled().day_start();
                self.go_to_goal(goal);
            }
            KeyCode::PageDown if control => {
                let goal = self.scrolled().day_end();
                self.go_to_goal(goal);
            }
            KeyCode::Char('n') if control => self.change_conversation(1)?,
            KeyCode::Char('p') if control => self.change_conversation(-1)?,
            KeyCode::Down if alt => self.change_conversation(1)?,
            KeyCode::Up if alt => self.change_conversation(-1)?,
            KeyCode::Char('0') if alt => {
                self.close_help();
                self.model.show(SYSTEM)?;
            }
            KeyCode::Char(digit @ '1'..='9') if alt => {
                let i = digit as usize - '1' as usize;
                // The log of the interface is after the conversations, and only has its own shortcut
                if i + 1 < self.model.list().len() {
                    self.go_to(i)?;
                }
            }
            KeyCode::Char('a') if alt => self.go_to_unread()?,
            // The status also tells the position
            KeyCode::PageUp => {
                self.goal = None;
                self.scrolled().page_up();
                self.model.changed = true;
            }
            KeyCode::PageDown => {
                self.goal = None;
                self.scrolled().page_down();
                self.model.changed = true;
            }
            KeyCode::Up | KeyCode::Down => {
                let typed = self.history_key();
                let prompt = self.prompt.text();
                let text = match key.code {
                    KeyCode::Up => self.history.older(&typed, &prompt),
                    _ => self.history.newer(&typed, &prompt),
                };
                if let Some(text) = self.check_history(text).flatten() {
                    self.prompt.set_text(&text);
                }
            }
            _ => {
                if let Some(text) = self.prompt.key_press(key) {
                    return self.run_command(&text);
                }
            }
        }
        Ok(false)
    }

    /// Completes the name before the cursor, or goes to the next one.
    fn complete(&mut self, completion: Option<Completion>, forward: bool) {
        self.model.changed = true;
        if let Some(mut completion) = completion {
            completion.go(&mut self.prompt, forward);
            self.completion = Some(completion);
            return;
        }
        let Some(current) = self.model.current() else { return };
        let info = &current.info;
        let is_here = |other: &Conversation| info.id == SYSTEM || other.network == info.network;
        let others = || self.model.chats.values().map(|chat| &chat.info).filter(|other| is_here(other));
        let channels = others().filter(|other| other.kind == Kind::Channel).map(|other| other.name.clone());
        let queries = others().filter(|other| other.kind == Kind::Private && (other.open || other.id == info.id));
        let nicks = current.members.keys().cloned().chain(queries.map(|other| other.name.clone()));
        let nicks = nicks.chain(self.model.status.nick.clone()).collect();
        let suffix = if info.kind == Kind::Channel { ": " } else { " " };
        self.completion = Completion::start(&mut self.prompt, nicks, channels.collect(), suffix);
        if let Some(completion) = self.completion.as_mut().filter(|_| !forward) {
            completion.go(&mut self.prompt, false);
        }
    }

    fn history_key(&self) -> history::Key {
        let info = self.model.current().map(|chat| &chat.info);
        info.map(|info| (info.network.to_lowercase(), info.name.to_lowercase())).unwrap_or_default()
    }

    /// It is not worth closing the interface if it fails.
    fn check_history<T>(&mut self, result: rusqlite::Result<T>) -> Option<T> {
        result
            .map_err(|e| self.model.note(format!("Failed to use the history of what was typed: {e}")))
            .ok()
    }

    fn mouse(&mut self, mouse: MouseEvent) -> rusqlite::Result<()> {
        if !matches!(mouse.kind, MouseEventKind::Moved) {
            self.sync();
        }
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
                self.scrolled().press(mouse.column, mouse.row);
                self.model.changed = true;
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
            MouseEventKind::Drag(MouseButton::Left) => {
                self.scrolled().select_to(mouse.column, mouse.row);
                self.model.changed = true;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(text) = self.scrolled().release() {
                    // If the terminal can't be used, drawing will tell
                    let _ = clipboard::copy(&mut self.out, &text);
                    self.model.changed = true;
                }
            }
            MouseEventKind::ScrollUp => {
                self.goal = None;
                self.scrolled().scroll_up(WHEEL_ROWS);
                self.model.changed = true;
            }
            MouseEventKind::ScrollDown => {
                self.goal = None;
                self.scrolled().scroll_down(WHEEL_ROWS);
                self.model.changed = true;
            }
            _ => {}
        }
        Ok(())
    }

    /// Moves the log while something is being selected and the mouse is above or below it.
    fn scroll_selection(&mut self) {
        let Some((x, y)) = self.mouse_at.filter(|_| self.scrolled().is_pressed()) else {
            return;
        };
        let (top, height) = (self.chat.pos.y, self.chat.size.height);
        if (top..top + height).contains(&y) || self.selection_scrolled.elapsed() < SELECTION_SCROLL {
            return;
        }
        self.selection_scrolled = Instant::now();
        self.sync();
        self.goal = None;
        let chat = self.scrolled();
        match y < top {
            true => chat.scroll_up(1),
            false => chat.scroll_down(1),
        }
        chat.select_to(x, y);
        self.model.changed = true;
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
        self.page = ("Help", commands::manual());
        self.open_page();
    }

    fn open_page(&mut self) {
        let mut help = Chat::new(self.width, self.height);
        help.resize(self.chat.pos, self.chat.size);
        help.set_manual(&self.page.1);
        self.help = Some(help);
        self.model.changed = true;
    }

    fn close_help(&mut self) {
        if self.help.take().is_some() {
            self.chat.dirty();
            self.model.changed = true;
        }
    }

    fn go_to_goal(&mut self, goal: Option<Goal>) {
        self.model.changed = true;
        match (&mut self.help, goal) {
            (Some(help), Some(goal)) => {
                help.go_to(goal);
            }
            _ => self.goal = goal,
        }
    }

    fn go_to_end(&mut self) -> rusqlite::Result<()> {
        self.goal = None;
        self.scrolled().to_bottom();
        self.model.changed = true;
        if self.help.is_none() {
            self.model.set_place(None);
            self.model.go_to_end()?;
        }
        Ok(())
    }

    /// Goes to the goal, or asks for what is missing to get there. Returns whether it moved.
    fn pursue_goal(&mut self) -> rusqlite::Result<bool> {
        // After a change, only when the widget has it
        let Some(goal) = self.goal.filter(|_| !self.model.changed) else {
            return Ok(false);
        };
        let progress = self.chat.go_to(goal);
        let lines = self.model.current().map(|chat| chat.lines.as_slice()).unwrap_or_default();
        let next = match progress {
            Progress::NeedsNewer => lines.last().map_or(0, |line| line.seq + 1),
            _ if goal == Goal::Start => 1,
            _ => lines.first().map_or(0, |line| line.seq.saturating_sub(1)),
        };
        match progress {
            Progress::Arrived => {
                self.goal = None;
                // The status tells the position
                self.model.changed = true;
            }
            _ if !self.model.connected && !self.model.has_line(next)? => {
                self.goal = None;
                self.model.note("Not connected to the daemon, and the rest of the log is not here".to_string());
            }
            Progress::NeedsOlder if goal == Goal::Start => self.model.go_to_start()?,
            Progress::NeedsOlder => self.model.more()?,
            Progress::NeedsNewer => self.model.newer()?,
        }
        Ok(progress == Progress::Arrived)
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
        let typed = self.history_key();
        let is_secret = commands::has_password(&self.model, text);
        let added = self.history.add(&typed, text, is_secret);
        self.check_history(added);
        // Without losing the place here when going to another conversation
        if !commands::goes_elsewhere(text) {
            self.go_to_end()?;
        }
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
        if let Some(sessions) = self.model.sessions.take() {
            self.page = ("Sessions", commands::describe_sessions(&sessions, chrono::Utc::now().timestamp_millis()));
            self.open_page();
            // It is being shown now
            self.model.changed = false;
        }
        if self.shown != self.model.current {
            self.shown = self.model.current;
            self.goal = None;
            self.completion = None;
            self.history.leave();
            self.chat.clear_selection();
            self.chat.set_place(self.model.current().and_then(|chat| chat.place));
        }
        if self.has_nicks() != (self.nicks.size.width > 0) {
            self.arrange();
        }
        let chat = self.model.current();
        match self.model.current {
            Some(SYSTEM) => self.chat.set_log(&self.model.log),
            _ => self.chat.set(chat, self.raw),
        }

        let list = self.model.list().into_iter().enumerate().map(|(i, chat)| {
            let info = &chat.info;
            let digit = if info.id == SYSTEM { Some('0') } else { char::from_digit(i as u32 + 1, 10) };
            let color = match () {
                _ if Some(info.id) == self.model.current => Color::White,
                _ if info.unread > 0 => Color::Yellow,
                _ if info.kind == Kind::Channel && !info.joined => Color::DarkGrey,
                _ => Color::DarkCyan,
            };
            Item {
                digit,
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
            .map(|(nick, symbol)| (nick_color(nick), format!("{}{nick}", symbol.unwrap_or(' '))));
        self.nicks.set(nicks.collect());

        let topic = chat.filter(|_| self.help.is_none()).map(|chat| match chat.info.topic.as_str() {
            "" => chat.info.name.clone(),
            topic => format!("{}: {topic}", chat.info.name),
        });
        self.topic.set(links::show_urls(&strip_formatting(&topic.unwrap_or_default())));

        self.status.set(self.describe_status());
        let choices = self.completion.as_ref().filter(|completion| completion.has_choices());
        self.status
            .set_choices(choices.map(|completion| (completion.names.iter().map(|name| show_name(name)).collect(), completion.chosen)));
        self.prompt
            .set(self.model.status.nick.as_ref().map(|nick| format!("[{nick}]")).unwrap_or_default());
    }

    fn describe_status(&self) -> String {
        if let Some(help) = &self.help {
            let more = if help.is_at_bottom() { "" } else { " | Page Down for more" };
            return format!(" {} - F1 or Esc to close{more}", self.page.0);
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
        text += &problem(&status.warning);
        text += &problem(&status.problem);
        if let Some(at) = status.retry_at {
            text += &format!(" - trying again at {}", local_time(at).format("%H:%M:%S"));
        }
        if let Some(chat) = self.model.current() {
            if !chat.info.modes.is_empty() {
                text += &format!(" | {} {}", show_name(&chat.info.name), chat.info.modes);
            }
            if chat.is_loading() || self.goal.is_some() {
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
