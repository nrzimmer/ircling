use std::io;

use unicode_width::UnicodeWidthStr;

use crossterm::cursor::MoveTo;
use crossterm::style::Color;
use crossterm::QueueableCommand;
use ircling_proto::raw::show_name;

use crate::tui::constants::MIN_BUFFER_LIST_WIDTH;
use crate::tui::links;
use crate::tui::position::{Point, Size};
use crate::tui::text::fit;
use crate::tui::traits::Draw;
use crate::{impl_dirty, impl_resize};

pub struct BufferList {
    pub pos: Point,
    pub size: Size,
    list: Vec<Item>,
    /// The position in the list of what is under the mouse
    hovered: Option<usize>,
    dirty: bool,
}

#[derive(Clone, PartialEq)]
pub struct Item {
    /// The digit of its shortcut
    pub digit: Option<char>,
    pub name: String,
    pub color: Color,
    pub unread: u64,
    pub current: bool,
}

impl BufferList {
    pub fn new(_width: u16, height: u16) -> Self {
        BufferList {
            pos: (0, 0).into(),
            size: (MIN_BUFFER_LIST_WIDTH, height).into(),
            list: Vec::new(),
            hovered: None,
            dirty: true,
        }
    }

    pub fn set(&mut self, list: Vec<Item>) {
        self.dirty |= self.list != list;
        self.list = list;
    }

    /// The first one on the screen, so that the current one is visible when they don't fit.
    fn first(&self) -> usize {
        let height = self.size.height as usize;
        let current = self.list.iter().position(|item| item.current).unwrap_or(0);
        (current + 1).saturating_sub(height)
    }

    /// The position in the list of what is at this point of the screen.
    pub fn at(&self, x: u16, y: u16) -> Option<usize> {
        let inside = (self.pos.x..self.pos.x + self.size.width).contains(&x) && (self.pos.y..self.pos.y + self.size.height).contains(&y);
        let i = self.first() + y.checked_sub(self.pos.y)? as usize;
        (inside && i < self.list.len()).then_some(i)
    }

    /// Shows what is under the mouse, and tells if there is something.
    pub fn hover(&mut self, x: u16, y: u16) -> bool {
        let hovered = self.at(x, y);
        self.dirty |= self.hovered != hovered;
        self.hovered = hovered;
        self.hovered.is_some()
    }

    /// The number of its shortcut, the name and how many are unread.
    fn describe(&self, i: usize) -> String {
        let item = &self.list[i];
        let number = item.digit.unwrap_or(' ');
        let mark = if item.current { '›' } else { ' ' };
        let unread = if item.unread > 0 { format!(" {}", item.unread) } else { String::new() };
        let room = (self.size.width as usize).saturating_sub(unread.len());
        format!("{}{unread}", fit(&format!("{number}{mark}{}", show_name(&item.name)), room))
    }
}

impl Draw for BufferList {
    fn draw(&mut self, out: &mut impl QueueableCommand) -> io::Result<()> {
        if self.dirty {
            self.dirty = false;
            for i in 0..self.size.height {
                let i_list = self.first() + i as usize;
                let (color, text) = match self.list.get(i_list) {
                    Some(item) => (item.color, self.describe(i_list)),
                    None => (Color::Reset, String::new()),
                };
                out.queue(MoveTo(self.pos.x, self.pos.y + i))?;
                let name = 2..2 + self.list.get(i_list).map_or(0, |item| show_name(&item.name).width());
                let hovered = Some(&name).filter(|_| self.hovered == Some(i_list));
                links::draw(out, &text, self.size.width as usize, color, &[], hovered)?;
            }
        }
        Ok(())
    }
}

impl_resize!(for BufferList);
impl_dirty!(for BufferList);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_was_clicked() {
        let mut list = BufferList::new(80, 5);
        let items = |count: usize, current: usize| -> Vec<Item> {
            let item = |i| Item {
                digit: char::from_digit(i as u32 + 1, 10),
                name: format!("#channel-{i}-long"),
                color: Color::Reset,
                unread: if i == 1 { 12 } else { 0 },
                current: i == current,
            };
            (0..count).map(item).collect()
        };
        list.set(items(3, 0));
        assert_eq!((list.at(0, 0), list.at(15, 2)), (Some(0), Some(2)));
        assert_eq!((list.at(0, 3), list.at(16, 0)), (None, None));
        assert_eq!(list.describe(0), "1›#channel-0-lon");
        assert_eq!(list.describe(1), "2 #channel-1- 12");
        // More than the screen has
        list.set(items(12, 8));
        assert_eq!((list.at(0, 0), list.at(0, 4)), (Some(4), Some(8)));
        assert_eq!((&list.describe(8)[..1], &list.describe(9)[..2]), ("9", "  "));
    }
}
