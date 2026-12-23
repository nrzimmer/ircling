use crate::tui::constants::MIN_NICK_LIST_WIDTH;
use crate::tui::links;
use crate::tui::position::{Point, Size};
use crate::tui::traits::Draw;
use crate::{impl_dirty, impl_resize};
use crossterm::cursor::MoveTo;
use crossterm::style::Color;
use crossterm::QueueableCommand;
use ircling_proto::raw::show_name;
use std::io;
use unicode_width::UnicodeWidthStr;

pub struct NickList {
    pub pos: Point,
    pub size: Size,
    list: Vec<(Color, String)>,
    /// The row under the mouse, if there is someone to click
    hovered: Option<u16>,
    dirty: bool,
}

impl NickList {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            pos: (width.saturating_sub(MIN_NICK_LIST_WIDTH), 1).into(),
            size: (MIN_NICK_LIST_WIDTH, height.saturating_sub(3)).into(),
            list: Vec::new(),
            hovered: None,
            dirty: true,
        }
    }

    /// The nick at this point of the screen.
    pub fn at(&self, x: u16, y: u16) -> Option<&str> {
        x.checked_sub(self.pos.x).filter(|x| *x < self.size.width)?;
        let i = y.checked_sub(self.pos.y).filter(|y| *y < self.size.height)?;
        let (_, text) = self.list.get(i as usize)?;
        // After the symbol, or the space in its place
        let mut chars = text.chars();
        chars.next();
        Some(chars.as_str())
    }

    /// Shows who is under the mouse, except `own`, and tells if there is someone.
    pub fn hover(&mut self, x: u16, y: u16, own: &str) -> bool {
        let is_other = self.at(x, y).is_some_and(|nick| !nick.eq_ignore_ascii_case(own));
        let hovered = is_other.then(|| y - self.pos.y);
        self.dirty |= self.hovered != hovered;
        self.hovered = hovered;
        self.hovered.is_some()
    }

    pub fn set(&mut self, list: Vec<(Color, String)>) {
        self.dirty |= self.list != list;
        self.list = list;
    }
}

impl Draw for NickList {
    fn draw(&mut self, out: &mut impl QueueableCommand) -> io::Result<()> {
        if self.dirty {
            self.dirty = false;
            for i in 0..self.size.height {
                let (color, text) = self.list.get(i as usize).map_or((Color::Reset, ""), |(color, text)| (*color, text));
                out.queue(MoveTo(self.pos.x, self.pos.y + i))?;
                let text = &show_name(text);
                // After the symbol
                let nick = 1..text.width();
                let hovered = Some(&nick).filter(|_| self.hovered == Some(i));
                links::draw(out, text, self.size.width as usize, color, &[], hovered)?;
            }
        }
        Ok(())
    }
}

impl_resize!(for NickList);
impl_dirty!(for NickList);
