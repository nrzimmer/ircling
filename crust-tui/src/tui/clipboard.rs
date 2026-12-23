//! Copying text, by asking the terminal to do it. This also works through SSH, with no other program.

use crossterm::style::Print;
use crossterm::QueueableCommand;
use std::io;

/// Copies to the clipboard, and to what the middle button pastes. Terminals that don't know how, or don't allow it,
/// ignore it.
pub fn copy(out: &mut impl QueueableCommand, text: &str) -> io::Result<()> {
    let text = base64(text.as_bytes());
    out.queue(Print(format!("\x1b]52;c;{text}\x1b\\\x1b]52;p;{text}\x1b\\")))?;
    Ok(())
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let byte = |i: usize| group.get(i).copied().unwrap_or(0) as usize;
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for i in 0..4 {
            let digit = DIGITS[bits >> (18 - 6 * i) & 63] as char;
            result.push(if i <= group.len() { digit } else { '=' });
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes() {
        let expected = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
            ("é漢?>", "w6nmvKI/Pg=="),
        ];
        for (text, encoded) in expected {
            assert_eq!(base64(text.as_bytes()), encoded);
        }
    }
}
