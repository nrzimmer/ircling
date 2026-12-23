use crate::tui::completion;
use crate::tui::constants::MIN_BUFFER_LIST_WIDTH;
use crate::tui::position::{Point, Size};
use crate::tui::text::fit;
use crate::tui::traits::Draw;
use crate::{impl_dirty, impl_resize};
use crossterm::cursor::MoveTo;
use crossterm::style::{Color, Print, Stylize};
use crossterm::QueueableCommand;
use std::io;
use unicode_width::UnicodeWidthStr;

pub struct Status {
    pos: Point,
    pub size: Size,
    text: String,
    /// Shown in place of the text, with the chosen one
    choices: Option<(Vec<String>, Option<usize>)>,
    dirty: bool,
}

impl Status {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            pos: (MIN_BUFFER_LIST_WIDTH + 1, height.saturating_sub(2)).into(),
            size: (width.saturating_sub(MIN_BUFFER_LIST_WIDTH + 1), 1).into(),
            text: String::new(),
            choices: None,
            dirty: true,
        }
    }

    pub fn set(&mut self, text: String) {
        self.dirty |= self.text != text;
        self.text = text;
    }

    pub fn set_choices(&mut self, choices: Option<(Vec<String>, Option<usize>)>) {
        self.dirty |= self.choices != choices;
        self.choices = choices;
    }
}

impl Draw for Status {
    fn draw(&mut self, out: &mut impl QueueableCommand) -> io::Result<()> {
        if self.dirty {
            self.dirty = false;
            let width = self.size.width as usize;
            out.queue(MoveTo(self.pos.x, self.pos.y))?;
            let (before, chosen, after) = match &self.choices {
                Some((names, chosen)) => completion::row(names, *chosen, width),
                None => (self.text.clone(), String::new(), String::new()),
            };
            let mut room = width;
            for (text, is_chosen) in [(before, false), (chosen, true), (after, false)] {
                let columns = text.width().min(room);
                let color = if is_chosen { Color::DarkYellow } else { Color::Blue };
                out.queue(Print(fit(&text, columns).with(Color::White).on(color)))?;
                room -= columns;
            }
            out.queue(Print(" ".repeat(room).on(Color::Blue)))?;
        }
        Ok(())
    }
}

impl_resize!(for Status);
impl_dirty!(for Status);
