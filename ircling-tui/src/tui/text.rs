//! Text measured in columns of the terminal.

use ircling_proto::raw::reorders;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Cuts or fills the text to take exactly `width` columns.
pub fn fit(text: &str, width: usize) -> String {
    let mut result = String::with_capacity(width);
    let mut used = 0;
    for ch in text.chars().filter(|ch| !ch.is_control() && !reorders(*ch)) {
        let columns = ch.width().unwrap_or(0);
        if used + columns > width {
            break;
        }
        used += columns;
        result.push(ch);
    }
    result.extend(std::iter::repeat_n(' ', width - used));
    result
}

/// The indent that [`wrap`] uses, since a narrow text has no room for it.
pub fn fitting_indent(width: usize, indent: usize) -> usize {
    if indent * 2 < width {
        indent
    } else {
        0
    }
}

/// Breaks the text in lines of up to `width` columns, at spaces if possible. The ones after the first start
/// with `indent` spaces.
pub fn wrap(text: &str, width: usize, indent: usize) -> Vec<String> {
    let indent = fitting_indent(width, indent);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in text.split_inclusive(' ') {
        // The space at the end may be lost in the margin
        if used > indent && used + word.trim_end().width() > width {
            lines.push(std::mem::replace(&mut line, " ".repeat(indent)));
            used = indent;
        }
        for ch in word.chars() {
            let columns = ch.width().unwrap_or(0);
            if used + columns > width {
                if ch == ' ' {
                    continue;
                }
                lines.push(std::mem::replace(&mut line, " ".repeat(indent)));
                used = indent;
            }
            line.push(ch);
            used += columns;
        }
    }
    lines.push(line);
    lines
}

/// How many spaces were lost in the margin before each of the rows of a text that was wrapped.
pub fn lost_spaces(text: &str, rows: &[String], indent: usize) -> Vec<usize> {
    let mut original = text.chars();
    let count = |(i, row): (usize, &String)| {
        let mut lost = 0;
        for (j, ch) in row.chars().skip(if i == 0 { 0 } else { indent }).enumerate() {
            let skipped = original.by_ref().take_while(|other| *other != ch).count();
            if j == 0 {
                lost = skipped;
            }
        }
        lost
    };
    rows.iter().enumerate().map(count).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits() {
        assert_eq!(fit("abc", 5), "abc  ");
        assert_eq!(fit("abcdef", 3), "abc");
        assert_eq!(fit("a漢字", 4), "a漢 ");
        assert_eq!(fit("a\x1b[2J", 5), "a[2J ");
    }

    #[test]
    fn wraps() {
        assert_eq!(wrap("one two three", 7, 0), ["one two", "three"]);
        assert_eq!(wrap("one two three", 8, 2), ["one two ", "  three"]);
        assert_eq!(wrap("abcdefgh", 3, 0), ["abc", "def", "gh"]);
        assert_eq!(wrap("漢字漢字", 5, 0), ["漢字", "漢字"]);
        assert_eq!(wrap("a  b", 10, 0), ["a  b"]);
        assert_eq!(wrap("", 10, 0), [""]);
        let lost = |text: &str, width, indent| lost_spaces(text, &wrap(text, width, indent), indent);
        assert_eq!(lost("one two three", 7, 0), [0, 1]);
        assert_eq!(lost("one two   three", 7, 2), [0, 3]);
        assert_eq!(lost("one two three", 8, 2), [0, 0]);
        assert_eq!(lost("abcdefgh", 3, 0), [0, 0, 0]);
        for width in 1..12 {
            for line in wrap("some words, a verylongword and 漢字", width.max(2), 3) {
                assert!(line.width() <= width.max(2), "{line:?} in {width}");
            }
        }
    }
}
