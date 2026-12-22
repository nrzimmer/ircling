//! What the daemon tells about itself on the standard output. The conversations are never here, only in the log.

use std::fmt::Display;
use std::io::{stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crust_proto::raw::strip_formatting;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Without this nothing is written, as when the daemon is part of another program.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

/// Writes a line with the time.
pub fn say(text: impl Display) {
    if ENABLED.load(Ordering::Relaxed) {
        let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        // Parts of it come from the network. And if nobody is reading, unlike println!, goes on.
        let _ = writeln!(stdout(), "{time} {}", clean(&text.to_string()));
    }
}

fn clean(text: &str) -> String {
    strip_formatting(text).chars().filter(|ch| !ch.is_control()).collect()
}

/// How long something took, with the two largest units.
pub fn lasted(time: Duration) -> String {
    let seconds = time.as_secs();
    let units = [
        (seconds / 86400, "d"),
        (seconds / 3600 % 24, "h"),
        (seconds / 60 % 60, "min"),
        (seconds % 60, "s"),
    ];
    let first = units.iter().position(|(count, _)| *count > 0).unwrap_or(3);
    let parts = units[first..].iter().take(2).filter(|(count, _)| *count > 0);
    let text: Vec<String> = parts.map(|(count, unit)| format!("{count} {unit}")).collect();
    if text.is_empty() {
        "0 s".to_string()
    } else {
        text.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes() {
        for (seconds, text) in [
            (0, "0 s"),
            (59, "59 s"),
            (300, "5 min"),
            (3661, "1 h 1 min"),
            (90061, "1 d 1 h"),
            (86400, "1 d"),
        ] {
            assert_eq!(lasted(Duration::from_secs(seconds)), text);
        }
        assert_eq!(clean("a\n\x1b[2Jb\x02c"), "a[2Jbc");
    }
}
