//! What the daemon tells about itself on the standard output. The conversations are never here, only in the log.

use std::fmt::Display;
use std::io::{stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use ircling_proto::raw::strip_formatting;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans() {
        assert_eq!(clean("a\n\x1b[2Jb\x02c"), "a[2Jbc");
    }
}
