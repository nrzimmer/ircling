use crate::tui::constants::MIN_BUFFER_LIST_WIDTH;
use crate::tui::links::{self, mark_urls, Mark, Target};
use crate::tui::position::{Point, Size};
use crate::tui::traits::Draw;
use crate::{impl_dirty, impl_resize};
use crossterm::cursor::MoveTo;
use crossterm::style::{Color, SetBackgroundColor};
use crossterm::QueueableCommand;
use std::io;

pub struct Topic {
    pub pos: Point,
    pub size: Size,
    text: String,
    marks: Vec<Mark>,
    dirty: bool,
}

impl Topic {
    pub fn new(width: u16, _height: u16) -> Self {
        Self {
            pos: (MIN_BUFFER_LIST_WIDTH + 1, 0).into(),
            size: (width.saturating_sub(MIN_BUFFER_LIST_WIDTH + 1), 1).into(),
            text: String::new(),
            marks: Vec::new(),
            dirty: true,
        }
    }

    pub fn set(&mut self, text: String) {
        self.dirty |= self.text != text;
        self.marks = mark_urls(&text, "topic");
        self.text = text;
    }

    /// The address at this point of the screen.
    pub fn url_at(&self, x: u16, y: u16) -> Option<&str> {
        let column = x.checked_sub(self.pos.x).filter(|x| *x < self.size.width && y == self.pos.y)? as usize;
        self.marks.iter().find_map(|mark| match &mark.target {
            Target::Url { url, .. } if mark.columns.contains(&column) => Some(&**url),
            _ => None,
        })
    }
}

impl Draw for Topic {
    fn draw(&mut self, out: &mut impl QueueableCommand) -> io::Result<()> {
        if self.dirty {
            self.dirty = false;
            out.queue(MoveTo(self.pos.x, self.pos.y))?;
            out.queue(SetBackgroundColor(Color::Blue))?;
            links::draw(out, &self.text, self.size.width as usize, Color::White, &self.marks)?;
        }
        Ok(())
    }
}

impl_resize!(for Topic);
impl_dirty!(for Topic);
