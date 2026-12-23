use crate::tui::constants::MIN_BUFFER_LIST_WIDTH;
use crate::tui::links::{self, mark_urls, Mark, Target};
use crate::tui::position::{Point, Size};
use crate::tui::traits::Draw;
use crate::{impl_dirty, impl_resize};
use crossterm::cursor::MoveTo;
use crossterm::style::{Color, SetBackgroundColor};
use crossterm::QueueableCommand;
use std::io;
use std::ops::Range;

pub struct Topic {
    pub pos: Point,
    pub size: Size,
    text: String,
    marks: Vec<Mark>,
    /// The columns under the mouse, if there is something to click
    hovered: Option<Range<usize>>,
    dirty: bool,
}

impl Topic {
    pub fn new(width: u16, _height: u16) -> Self {
        Self {
            pos: (MIN_BUFFER_LIST_WIDTH + 1, 0).into(),
            size: (width.saturating_sub(MIN_BUFFER_LIST_WIDTH + 1), 1).into(),
            text: String::new(),
            marks: Vec::new(),
            hovered: None,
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
        match &self.mark_at(x, y)?.target {
            Target::Url { url, .. } => Some(url),
            Target::Nick(_) => None,
        }
    }

    fn mark_at(&self, x: u16, y: u16) -> Option<&Mark> {
        let column = x.checked_sub(self.pos.x).filter(|x| *x < self.size.width && y == self.pos.y)? as usize;
        self.marks.iter().find(|mark| mark.columns.contains(&column))
    }

    /// Shows what is under the mouse, and tells if there is something.
    pub fn hover(&mut self, x: u16, y: u16) -> bool {
        let hovered = self.mark_at(x, y).map(|mark| mark.columns.clone());
        self.dirty |= self.hovered != hovered;
        self.hovered = hovered;
        self.hovered.is_some()
    }
}

impl Draw for Topic {
    fn draw(&mut self, out: &mut impl QueueableCommand) -> io::Result<()> {
        if self.dirty {
            self.dirty = false;
            out.queue(MoveTo(self.pos.x, self.pos.y))?;
            out.queue(SetBackgroundColor(Color::Blue))?;
            links::draw(out, &self.text, self.size.width as usize, Color::White, &self.marks, self.hovered.as_ref())?;
        }
        Ok(())
    }
}

impl_resize!(for Topic);
impl_dirty!(for Topic);
