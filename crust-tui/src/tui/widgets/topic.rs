use crate::tui::constants::MIN_BUFFER_LIST_WIDTH;
use crate::tui::position::{Point, Size};
use crate::tui::text::fit;
use crate::tui::traits::Draw;
use crate::{impl_dirty, impl_resize};
use crossterm::cursor::MoveTo;
use crossterm::style::{Color, Print, Stylize};
use crossterm::QueueableCommand;
use std::io;

pub struct Topic {
    pub pos: Point,
    pub size: Size,
    text: String,
    dirty: bool,
}

impl Topic {
    pub fn new(width: u16, _height: u16) -> Self {
        Self {
            pos: (MIN_BUFFER_LIST_WIDTH + 1, 0).into(),
            size: (width.saturating_sub(MIN_BUFFER_LIST_WIDTH + 1), 1).into(),
            text: String::new(),
            dirty: true,
        }
    }

    pub fn set(&mut self, text: String) {
        self.dirty |= self.text != text;
        self.text = text;
    }
}

impl Draw for Topic {
    fn draw(&mut self, out: &mut impl QueueableCommand) -> io::Result<()> {
        if self.dirty {
            self.dirty = false;
            let str = fit(&self.text, self.size.width as usize).with(Color::White).on(Color::Blue);
            out.queue(MoveTo(self.pos.x, self.pos.y))?;
            out.queue(Print(str))?;
        }
        Ok(())
    }
}

impl_resize!(for Topic);
impl_dirty!(for Topic);
