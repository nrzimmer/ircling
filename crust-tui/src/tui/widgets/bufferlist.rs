use std::io;

use crossterm::cursor::MoveTo;
use crossterm::style::{Color, Print, Stylize};
use crossterm::QueueableCommand;

use crate::tui::constants::MIN_BUFFER_LIST_WIDTH;
use crate::tui::position::{Point, Size};
use crate::tui::text::fit;
use crate::tui::traits::Draw;
use crate::{impl_dirty, impl_resize};

pub struct BufferList {
    pub pos: Point,
    pub size: Size,
    list: Vec<(Color, String)>,
    dirty: bool,
}

impl BufferList {
    pub fn new(_width: u16, height: u16) -> Self {
        BufferList {
            pos: (0, 0).into(),
            size: (MIN_BUFFER_LIST_WIDTH, height).into(),
            list: Vec::new(),
            dirty: true,
        }
    }

    pub fn set(&mut self, list: Vec<(Color, String)>) {
        self.dirty |= self.list != list;
        self.list = list;
    }
}

impl Draw for BufferList {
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

impl_resize!(for BufferList);
impl_dirty!(for BufferList);
