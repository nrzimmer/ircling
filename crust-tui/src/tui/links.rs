//! What can be clicked in a text: finding it, drawing it and opening it.

use std::io;
use std::ops::Range;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::thread;

use crossterm::style::{Color, Print, ResetColor, SetForegroundColor};
use crossterm::QueueableCommand;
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

/// The nick, or something like it, in a column of a text.
pub fn word_at(text: &str, column: usize) -> Option<&str> {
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
    Some(&text[start..end])
}

/// Draws a text in exactly `width` columns. Its links are told to the terminal, which can open them by itself
/// and has no other way to know the whole address of one that is broken in rows or cut.
pub fn draw(out: &mut impl QueueableCommand, text: &str, width: usize, color: Color, marks: &[Mark]) -> io::Result<()> {
    out.queue(SetForegroundColor(color))?;
    let mut rest = fit(text, width);
    let mut column = 0;
    for mark in marks {
        let Target::Url { id, url } = &mark.target else { continue };
        let after = rest.split_off(byte_of(&rest, mark.columns.start.saturating_sub(column)));
        out.queue(Print(rest))?;
        rest = after;
        let after = rest.split_off(byte_of(&rest, mark.columns.len()));
        if !rest.is_empty() {
            out.queue(Print(format!("\x1b]8;id={id};{}\x1b\\{rest}\x1b]8;;\x1b\\", encode(url))))?;
        }
        rest = after;
        column = mark.columns.end;
    }
    out.queue(Print(rest))?;
    out.queue(ResetColor)?;
    Ok(())
}

fn byte_of(text: &str, column: usize) -> usize {
    let mut used = 0;
    let found = text.char_indices().find(|(_, ch)| {
        let start = used;
        used += ch.width().unwrap_or(0);
        start >= column
    });
    found.map_or(text.len(), |(i, _)| i)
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
        }
    };
    find_urls(text).into_iter().enumerate().map(mark).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::text::wrap;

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
        assert_eq!(word_at(text, 1), Some("é"));
        assert_eq!(word_at(text, 0), None);
        assert_eq!((word_at(text, 4), word_at(text, 8)), (Some("[a]_b"), Some("[a]_b")));
        assert_eq!((word_at(text, 9), word_at(text, 14), word_at(text, 50)), (None, Some("x"), None));
    }

    #[test]
    fn draws_links() {
        let text = "a http://b/é c";
        let mut out = Vec::new();
        draw(&mut out, text, 16, Color::Reset, &mark_urls(text, "1")).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("a \x1b]8;id=1-0;http://b/%C3%A9\x1b\\http://b/é\x1b]8;;\x1b\\ c  "), "{out:?}");
        // Cut in the middle, still has the whole address
        let mut out = Vec::new();
        draw(&mut out, text, 7, Color::Reset, &mark_urls(text, "1")).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains(";http://b/%C3%A9\x1b\\http:\x1b]8;;"), "{out:?}");
    }
}
