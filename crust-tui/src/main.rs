use crate::client::Client;
use crossterm::cursor::MoveTo;
use crossterm::{terminal, QueueableCommand};
use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;

// Kept until the interface talks to the daemon
#[allow(dead_code)]
mod client;
#[allow(dead_code)]
mod tui;

pub fn main() -> Result<(), usize> {
    let (w, h) = terminal::size().unwrap();
    for _ in 0..h {
        println!();
    }

    let client = Rc::new(RefCell::new(Client::default()));

    let _ = terminal::enable_raw_mode();

    let mut frame = tui::Window::new(w, h, client);
    if let Err(e) = frame.run() {
        finalize(h);
        println!("{e}");
        return Err(3);
    }

    finalize(h);
    Ok(())
}

fn finalize(h: u16) {
    let mut out = std::io::stdout();
    let _ = out.queue(MoveTo(0, h + 1));
    let _ = out.flush();
    let _ = terminal::disable_raw_mode();
}
