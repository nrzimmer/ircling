//! A color for each nick.

use crossterm::style::Color;

/// The same hues as in the web interface, in the same order. They are from the part of the 256 colors that themes
/// don't change, and can be read on both dark and light backgrounds.
const NICK_COLORS: [Color; 10] = [
    Color::AnsiValue(167), // red
    Color::AnsiValue(130), // orange
    Color::AnsiValue(136), // yellow
    Color::AnsiValue(64),  // green
    Color::AnsiValue(36),  // teal
    Color::AnsiValue(31),  // cyan
    Color::AnsiValue(68),  // blue
    Color::AnsiValue(99),  // violet
    Color::AnsiValue(134), // purple
    Color::AnsiValue(168), // pink
];

/// Always the same for a nick, and the one that `colorOf` chooses in the web interface.
pub fn nick_color(nick: &str) -> Color {
    let hash = nick.to_lowercase().chars().fold(0u32, |hash, ch| hash.wrapping_mul(31).wrapping_add(ch as u32));
    NICK_COLORS[hash as usize % NICK_COLORS.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooses_like_the_web() {
        // The positions are what `colorOf(nick, 10)` returns
        for (nick, position) in [("a", 7), ("Zimmer", 0), ("zimmer", 0), ("a_much_longer_nick[away]", 3), ("Élan漢", 8)] {
            assert_eq!(nick_color(nick), NICK_COLORS[position], "{nick}");
        }
    }
}
