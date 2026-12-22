use crate::tui::constants::MIN_NICK_LIST_WIDTH;
use crate::tui::position::{Point, Size};
use crate::tui::text::fit;
use crate::tui::traits::Draw;
use crate::{impl_dirty, impl_resize};
use crossterm::cursor::MoveTo;
use crossterm::style::{Color, Print, Stylize};
use crossterm::QueueableCommand;
use std::io;

pub struct NickList {
    pub pos: Point,
    pub size: Size,
    list: Vec<(Color, String)>,
    dirty: bool,
}

impl NickList {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            pos: (width.saturating_sub(MIN_NICK_LIST_WIDTH), 1).into(),
            size: (MIN_NICK_LIST_WIDTH, height.saturating_sub(3)).into(),
            list: Vec::new(),
            dirty: true,
        }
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
                out.queue(Print(fit(text, self.size.width as usize).with(color)))?;
            }
        }
        Ok(())
    }
}

impl_resize!(for NickList);
impl_dirty!(for NickList);
