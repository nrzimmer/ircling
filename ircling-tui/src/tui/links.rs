//! What can be clicked in a text: finding it, drawing it and opening it.

use std::io;
use std::ops::Range;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::thread;

use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::QueueableCommand;
use ircling_proto::raw::is_invisible;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::tui::text::fit;

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// `id` is the same in all the parts of a link that was broken in rows
    Url {
        id: String,
        url: Rc<str>,
    },
    Nick(Rc<str>),
}

/// Columns of a row that lead somewhere.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub columns: Range<usize>,
    pub target: Target,
    /// If it is not the one of the rest of the text
    pub color: Option<Color>,
}

/// The addresses in a text, in bytes.
pub fn find_urls(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut position = 0;
    while let Some(i) = text[position..].find("://") {
        let separator = position + i;
        position = separator + 3;
        let before = &text.as_bytes()[..separator];
        let Some(scheme) = ["https", "http"]
            .into_iter()
            .find(|scheme| before.len() >= scheme.len() && before[before.len() - scheme.len()..].eq_ignore_ascii_case(scheme.as_bytes()))
        else {
            continue;
        };
        let start = separator - scheme.len();
        if text[..start].ends_with(char::is_alphanumeric) {
            continue;
        }
        let rest = &text[position..];
        let mut address = &rest[..rest.find(|ch: char| ch.is_whitespace() || "<>\"".contains(ch)).unwrap_or(rest.len())];
        // What closes a sentence or a parenthesis is not part of it
        while let Some(last) = address.chars().next_back() {
            let count = |ch| address.matches(ch).count();
            let is_unmatched = match last {
                ')' => count(')') > count('('),
                ']' => count(']') > count('['),
                _ => ".,;:!?'".contains(last),
            };
            if !is_unmatched {
                break;
            }
            address = &address[..address.len() - last.len_utf8()];
        }
        if !address.is_empty() {
            let end = position + address.len();
            found.push(start..end);
            position = end;
        }
    }
    found
}

/// Encodes what can't be seen in the addresses of a text. They still lead to the same place.
pub fn show_urls(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut end = 0;
    for part in find_urls(text) {
        result += &text[end..part.start];
        for ch in text[part.clone()].chars() {
            match is_invisible(ch) {
                true => result += &encode(ch.encode_utf8(&mut [0; 4])),
                false => result.push(ch),
            }
        }
        end = part.end;
    }
    result + &text[end..]
}

/// Finds where a part of a text went, after it was wrapped: the rows and their columns.
pub fn locate(text: &str, rows: &[String], indent: usize, part: &Range<usize>) -> Vec<(usize, Range<usize>)> {
    let mut found: Vec<(usize, Range<usize>)> = Vec::new();
    let mut original = text.char_indices();
    for (i, row) in rows.iter().enumerate() {
        let skipped = if i == 0 { 0 } else { indent };
        let mut column = skipped;
        for ch in row.chars().skip(skipped) {
            // Only spaces are lost in the margin
            let Some((position, _)) = original.find(|(_, other)| *other == ch) else {
                return found;
            };
            let end = column + ch.width().unwrap_or(0);
            if part.contains(&position) {
                match found.last_mut() {
                    Some((row, columns)) if *row == i => columns.end = end,
                    _ => found.push((i, column..end)),
                }
            }
            column = end;
        }
    }
    found
}

/// The nick, or something like it, in a column of a text, and all of its columns.
pub fn word_at(text: &str, column: usize) -> Option<(&str, Range<usize>)> {
    let is_nick = |ch: char| ch.is_alphanumeric() || "_-[]\\`^{}|".contains(ch);
    let mut used = 0;
    let (position, ch) = text.char_indices().find(|(_, ch)| {
        used += ch.width().unwrap_or(0);
        used > column
    })?;
    if !is_nick(ch) {
        return None;
    }
    let start = text[..position]
        .rfind(|ch| !is_nick(ch))
        .map_or(0, |i| i + text[i..].chars().next().map_or(0, char::len_utf8));
    let end = text[position..].find(|ch| !is_nick(ch)).map_or(text.len(), |i| position + i);
    let first = text[..start].width();
    let word = &text[start..end];
    Some((word, first..first + word.width()))
}

/// Draws a text in exactly `width` columns, with the ones in `hovered` underlined. Its links are told to the
/// terminal, which can open them by itself and has no other way to know the whole address of one that is broken
/// in rows or cut.
pub fn draw(out: &mut impl QueueableCommand, text: &str, width: usize, color: Color, marks: &[Mark], hovered: Option<&Range<usize>>) -> io::Result<()> {
    draw_selected(out, text, width, color, marks, hovered, None)
}

/// The same, with the columns in `selected` in reverse colors.
pub fn draw_selected(
    out: &mut impl QueueableCommand,
    text: &str,
    width: usize,
    color: Color,
    marks: &[Mark],
    hovered: Option<&Range<usize>>,
    selected: Option<&Range<usize>>,
) -> io::Result<()> {
    out.queue(SetForegroundColor(color))?;
    let mut color_now = color;
    let mut link = None;
    let mut underlined = false;
    let mut reversed = false;
    let mut part = String::new();
    let mut column = 0;
    for ch in fit(text, width).chars() {
        let link_here = marks.iter().find_map(|mark| match &mark.target {
            Target::Url { id, url } if mark.columns.contains(&column) => Some((id, url)),
            _ => None,
        });
        let color_here = marks
            .iter()
            .find_map(|mark| mark.color.filter(|_| mark.columns.contains(&column)))
            .unwrap_or(color);
        let underlined_here = hovered.is_some_and(|columns| columns.contains(&column));
        let reversed_here = selected.is_some_and(|columns| columns.contains(&column));
        if color_here != color_now || link_here != link || underlined_here != underlined || reversed_here != reversed {
            out.queue(Print(std::mem::take(&mut part)))?;
        }
        if color_here != color_now {
            color_now = color_here;
            out.queue(SetForegroundColor(color_now))?;
        }
        if link_here != link {
            link = link_here;
            out.queue(Print(link_sequence(link)))?;
        }
        if underlined_here != underlined {
            underlined = underlined_here;
            out.queue(SetAttribute(if underlined { Attribute::Underlined } else { Attribute::NoUnderline }))?;
        }
        if reversed_here != reversed {
            reversed = reversed_here;
            out.queue(SetAttribute(if reversed { Attribute::Reverse } else { Attribute::NoReverse }))?;
        }
        part.push(ch);
        column += ch.width().unwrap_or(0);
    }
    out.queue(Print(part))?;
    if link.is_some() {
        out.queue(Print(link_sequence(None)))?;
    }
    // Also the attributes
    out.queue(ResetColor)?;
    Ok(())
}

/// What starts a link, or ends it.
fn link_sequence(link: Option<(&String, &Rc<str>)>) -> String {
    match link {
        Some((id, url)) => format!("\x1b]8;id={id};{}\x1b\\", encode(url)),
        None => "\x1b]8;;\x1b\\".to_string(),
    }
}

/// Asks for a mouse pointer that tells that there is something to click, or for the normal one. Terminals that
/// don't know it, such as Alacritty, ignore it.
pub fn set_pointer(out: &mut impl QueueableCommand, is_clickable: bool) -> io::Result<()> {
    let shape = if is_clickable { "pointer" } else { "" };
    out.queue(Print(format!("\x1b]22;{shape}\x1b\\")))?;
    Ok(())
}

/// The escape sequence only accepts printable ASCII.
fn encode(url: &str) -> String {
    let mut result = String::with_capacity(url.len());
    for byte in url.bytes() {
        match byte {
            0x21..=0x7e => result.push(byte as char),
            _ => result += &format!("%{byte:02X}"),
        }
    }
    result
}

/// Opens an address in the browser. Only in X, for now.
pub fn open(url: &str) -> Result<(), String> {
    if std::env::var_os("DISPLAY").is_none_or(|display| display.is_empty()) {
        return Err("Links can only be opened in a graphical session".to_string());
    }
    let mut child = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to run xdg-open: {e}"))?;
    // It may last as long as the browser
    thread::spawn(move || child.wait());
    Ok(())
}

/// The marks of the links of a text that is not wrapped.
pub fn mark_urls(text: &str, id: &str) -> Vec<Mark> {
    let mark = |(i, part): (usize, Range<usize>)| {
        let start = text[..part.start].width();
        Mark {
            columns: start..start + text[part.clone()].width(),
            target: Target::Url {
                id: format!("{id}-{i}"),
                url: text[part].into(),
            },
            color: None,
        }
    };
    find_urls(text).into_iter().enumerate().map(mark).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::text::wrap;

    fn byte_of(text: &str, column: usize) -> usize {
        let mut used = 0;
        let found = text.char_indices().find(|(_, ch)| {
            let start = used;
            used += ch.width().unwrap_or(0);
            start >= column
        });
        found.map_or(text.len(), |(i, _)| i)
    }

    #[test]
    fn finds_urls() {
        let find = |text: &'static str| find_urls(text).into_iter().map(|part| &text[part]).collect::<Vec<_>>();
        assert_eq!(find("see (https://a.b/c_(d)), ok"), ["https://a.b/c_(d)"]);
        assert_eq!(find("á HTTP://a.b/?q=é. <https://c.d/>"), ["HTTP://a.b/?q=é", "https://c.d/"]);
        assert!(find("http:// xhttp://a ftp://a.b ://").is_empty());
    }

    #[test]
    fn locates_what_was_wrapped() {
        let text = "12:34 <a> 漢 https://example.org/long/address end";
        let rows = wrap(text, 20, 6);
        let part = find_urls(text).remove(0);
        let found = locate(text, &rows, 6, &part);
        assert!(found.len() > 1);
        // The columns lead to the same text again
        let again: String = found
            .iter()
            .map(|(row, columns)| &rows[*row][byte_of(&rows[*row], columns.start)..byte_of(&rows[*row], columns.end)])
            .collect();
        assert_eq!(again, "https://example.org/long/address");
        assert_eq!(locate(text, &rows, 6, &(7..8)), [(0, 7..8)]);
    }

    #[test]
    fn finds_words() {
        let text = "<é> [a]_b: 漢 x";
        assert_eq!(word_at(text, 1), Some(("é", 1..2)));
        assert_eq!(word_at(text, 0), None);
        assert_eq!((word_at(text, 4), word_at(text, 8)), (Some(("[a]_b", 4..9)), Some(("[a]_b", 4..9))));
        assert_eq!((word_at(text, 9), word_at(text, 14), word_at(text, 50)), (None, Some(("x", 14..15)), None));
        assert_eq!(word_at(text, 12), Some(("漢", 11..13)));
    }

    fn drawn(text: &str, width: usize, hovered: Option<Range<usize>>) -> String {
        let mut out = Vec::new();
        draw(&mut out, text, width, Color::Reset, &mark_urls(text, "1"), hovered.as_ref()).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn draws_links() {
        let text = "a http://b/é c";
        let out = drawn(text, 16, None);
        assert!(out.contains("a \x1b]8;id=1-0;http://b/%C3%A9\x1b\\http://b/é\x1b]8;;\x1b\\ c  "), "{out:?}");
        // Cut in the middle, still has the whole address
        let out = drawn(text, 7, None);
        assert!(out.contains(";http://b/%C3%A9\x1b\\http:\x1b]8;;"), "{out:?}");
        let out = drawn("ab 漢 c", 8, Some(3..5));
        assert!(out.contains("ab \x1b[4m漢\x1b[24m c "), "{out:?}");
    }

    #[test]
    fn draws_colors() {
        let mark = Mark {
            columns: 1..2,
            target: Target::Nick("a".into()),
            color: Some(Color::AnsiValue(99)),
        };
        let mut out = Vec::new();
        draw(&mut out, "<a> b", 5, Color::Reset, &[mark], None).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("<\x1b[38;5;99ma\x1b[39m> b"), "{out:?}");
    }
}
