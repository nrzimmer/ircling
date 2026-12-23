use std::io::stdout;
use std::process::ExitCode;

use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, ExecutableCommand};
use ircling_proto::files;

use crate::cache::Cache;
use crate::config::Config;
use crate::history::History;
use crate::link::Link;
use crate::model::Model;

mod cache;
mod config;
mod history;
mod link;
mod model;
mod ranges;
mod tui;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let config = Config::load(&files::tui_config().map_err(|e| e.to_string())?)?;
    let cache = Cache::open(&files::tui_cache().map_err(|e| e.to_string())?.join("log.db"))?;
    let history = History::open(&files::tui_history().map_err(|e| e.to_string())?)?;
    let model = Model::new(cache, config.days, config.page);
    let url = config.url.clone();
    let link = Link::start(config);

    let (width, height) = terminal::size().map_err(|e| format!("Not in a terminal: {e}"))?;
    // Also gives the terminal back if there is a panic, before its message
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        default_hook(info);
    }));
    terminal::enable_raw_mode().map_err(|e| format!("Failed to use the terminal: {e}"))?;
    let _ = stdout().execute(EnterAlternateScreen);
    let _ = stdout().execute(EnableMouseCapture);
    let result = tui::Window::new(width, height, link, model, history, url).run();
    restore();
    result
}

fn restore() {
    let _ = stdout().execute(DisableMouseCapture);
    let _ = tui::links::set_pointer(&mut stdout(), false);
    let _ = stdout().execute(LeaveAlternateScreen);
    let _ = stdout().execute(cursor::Show);
    let _ = terminal::disable_raw_mode();
}
