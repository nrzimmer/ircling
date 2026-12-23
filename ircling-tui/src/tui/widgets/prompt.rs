use std::cmp::max;
use std::io;
use std::ops::{AddAssign, Range, SubAssign};

use crossterm::cursor::MoveTo;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use crossterm::style::{Color, Print, Stylize};
use crossterm::QueueableCommand;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::tui::constants::MIN_BUFFER_LIST_WIDTH;
use crate::tui::position::{Point, Size};
use crate::tui::text::fit;
use crate::tui::traits::Draw;
use crate::{impl_dirty, impl_resize};

struct Cursor {
    pos: usize,
    dirty: bool,
}

impl AddAssign<usize> for Cursor {
    fn add_assign(&mut self, rhs: usize) {
        self.pos += rhs;
        self.dirty = true;
    }
}

impl SubAssign<usize> for Cursor {
    fn sub_assign(&mut self, rhs: usize) {
        if self.pos > 0 {
            self.pos -= rhs;
        }
        self.dirty = true;
    }
}

impl Cursor {
    fn sync(&mut self, len: usize) {
        if self.pos > len {
            self.pos = len;
            self.dirty = true;
        }
    }

    fn set(&mut self, pos: usize) {
        self.pos = pos;
        self.dirty = true;
    }

    fn isize(&self) -> isize {
        self.pos as isize
    }
}

pub struct Prompt {
    pos: Point,
    pub size: Size,
    text: String,
    dirty: bool,
    buffer: Vec<char>,
    cursor: Cursor,
    // scroll: u16,
}

impl Prompt {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            pos: (MIN_BUFFER_LIST_WIDTH + 1, height.saturating_sub(1)).into(),
            size: (width.saturating_sub(MIN_BUFFER_LIST_WIDTH + 1), 1).into(),
            text: String::new(),
            dirty: true,
            buffer: Vec::with_capacity(1024),
            cursor: Cursor { pos: 0, dirty: true },
            // scroll: 0,
        }
    }

    /// What goes before the text.
    pub fn set(&mut self, label: String) {
        self.dirty |= self.text != label;
        self.text = label;
    }

    pub fn text(&self) -> String {
        self.buffer.iter().collect()
    }

    /// Changes all the text, and goes to its end.
    pub fn set_text(&mut self, text: &str) {
        self.replace(0..self.buffer.len(), text);
    }

    pub fn before_cursor(&self) -> String {
        self.buffer[..self.cursor.pos.min(self.buffer.len())].iter().collect()
    }

    pub fn has_space_at(&self, position: usize) -> bool {
        self.buffer.get(position).is_some_and(|ch| ch.is_whitespace())
    }

    /// Changes a part of the text, and goes to the end of the new one.
    pub fn replace(&mut self, part: Range<usize>, text: &str) {
        let start = part.start;
        self.buffer.splice(part, text.chars());
        self.cursor.set(start + text.chars().count());
        self.dirty = true;
    }

    #[cfg(test)]
    pub fn go_to(&mut self, position: usize) {
        self.cursor.set(position);
    }

    pub fn key_press(&mut self, event: KeyEvent) -> Option<String> {
        match event.code {
            KeyCode::Char(ch) if !event.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                self.dirty = true;
                self.buffer.insert(self.cursor.pos, ch);
                self.cursor += 1;
            }
            KeyCode::Left => {
                self.key_left(event);
            }
            KeyCode::Right => {
                self.key_right(event);
            }
            KeyCode::Backspace => {
                self.key_backspace();
            }
            KeyCode::Delete => {
                self.key_delete(event);
            }
            KeyCode::Home => {
                self.cursor.set(0);
            }
            KeyCode::End => {
                self.cursor.set(self.buffer.len());
            }
            KeyCode::Enter => {
                let result = self.buffer.iter().collect::<String>();
                self.buffer.clear();
                self.cursor.set(0);
                self.dirty = true;
                return Some(result);
            }
            _ => {}
        }
        None
    }

    fn key_delete(&mut self, event: KeyEvent) {
        fn remove_chars(prompt: &mut Prompt, when: impl Fn(char) -> bool) {
            while prompt.cursor.pos < prompt.buffer.len() && when(prompt.safe_at(prompt.cursor.isize())) {
                prompt.buffer.remove(prompt.cursor.pos);
            }
        }

        if event.modifiers.contains(KeyModifiers::CONTROL) {
            self.dirty = true;
            let before = self.buffer.len();
            remove_chars(self, |c| !c.is_whitespace());
            if before == self.buffer.len() {
                remove_chars(self, |c| c.is_whitespace());
            }
            return;
        }

        if self.cursor.pos < self.buffer.len() {
            self.dirty = true;
            self.buffer.remove(self.cursor.pos);
        }
    }

    fn key_backspace(&mut self) {
        // if event.modifiers.contains(KeyModifiers::CONTROL) { DOES NOT WORK
        if self.cursor.pos > 0 {
            self.dirty = true;
            self.cursor -= 1;
            self.buffer.remove(self.cursor.pos);
        }
    }

    fn key_right(&mut self, event: KeyEvent) {
        if event.modifiers.contains(KeyModifiers::CONTROL) {
            while self.cursor.pos < self.buffer.len() && self.safe_at(self.cursor.isize()).is_whitespace() {
                self.cursor += 1;
            }
            while self.cursor.pos < self.buffer.len() && !self.safe_at(self.cursor.isize()).is_whitespace() {
                self.cursor += 1;
            }
        }
        self.cursor += 1;
    }

    fn key_left(&mut self, event: KeyEvent) {
        if event.modifiers.contains(KeyModifiers::CONTROL) {
            while self.cursor.pos > 0 && self.safe_at(self.cursor.isize() - 1).is_whitespace() {
                self.cursor -= 1;
            }
            while self.cursor.pos > 0 && !self.safe_at(self.cursor.isize() - 1).is_whitespace() {
                self.cursor -= 1;
            }
        } else {
            self.cursor -= 1;
        }
    }

    fn safe_at(&self, idx: isize) -> char {
        let idx = max(idx, 0) as usize;
        *self.buffer.get(idx).unwrap_or(&' ')
    }
}

impl Draw for Prompt {
    fn draw(&mut self, out: &mut impl QueueableCommand) -> io::Result<()> {
        self.cursor.sync(self.buffer.len());
        let label = if self.text.is_empty() { String::new() } else { format!("{} ", self.text) };
        let room = (self.size.width as usize).saturating_sub(label.width());
        // The part of the text that has the cursor
        let columns = |chars: &[char]| chars.iter().map(|ch| ch.width().unwrap_or(0)).sum::<usize>();
        let mut start = 0;
        while start < self.cursor.pos && columns(&self.buffer[start..self.cursor.pos]) + 1 > room {
            start += 1;
        }
        if self.dirty || self.cursor.dirty {
            self.dirty = false;
            self.cursor.dirty = false;
            out.queue(MoveTo(self.pos.x, self.pos.y))?;
            out.queue(Print(label.clone().with(Color::DarkGreen)))?;
            out.queue(Print(fit(&self.buffer[start..].iter().collect::<String>(), room)))?;
        }
        // Always, since the other widgets move it
        let column = label.width() + columns(&self.buffer[start..self.cursor.pos]);
        out.queue(MoveTo(self.pos.x + column as u16, self.pos.y))?;
        Ok(())
    }
}

impl_resize!(for Prompt);
impl_dirty!(for Prompt);

#[cfg(test)]
mod tests {
    use super::*;

    fn press(prompt: &mut Prompt, code: KeyCode) -> Option<String> {
        prompt.key_press(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn keeps_a_long_text_in_its_row() {
        let mut prompt = Prompt::new(37, 10); // 20 columns
        prompt.set("[me]".into());
        for ch in "a text much longer than the screen, até o fim".chars() {
            press(&mut prompt, KeyCode::Char(ch));
        }
        let mut out = Vec::new();
        prompt.draw(&mut out).unwrap();
        let shown = String::from_utf8(out).unwrap();
        assert!(shown.contains("reen, até o fim"[1..].trim_start()), "{shown:?}");
        assert!(!shown.contains("a text"));
        assert!(shown.ends_with("\x1b[10;37H"), "{shown:?}");
        press(&mut prompt, KeyCode::Home);
        let mut out = Vec::new();
        prompt.draw(&mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("a text much lo"));
        assert_eq!(press(&mut prompt, KeyCode::Enter).unwrap(), "a text much longer than the screen, até o fim");
    }
}
