use crate::client::{Client, Log, UserInfo};
use crate::config::Config;
use crossterm::cursor::MoveTo;
use crossterm::{terminal, QueueableCommand};
use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;
use std::thread;
use std::time::Duration;

mod app;
// The interface does not use everything the client offers yet
#[allow(dead_code, unused_imports)]
mod client;
mod config;
mod tui;

pub fn main() -> Result<(), usize> {
    let config = match Config::load() {
        Err(e) => {
            eprintln!("{e}");
            return Err(1);
        }
        Ok(Some(config)) => {
            println!("{config:?}");
            config
        }
        Ok(None) => match config::request_config() {
            Some(config) => {
                config.save();
                config
            }
            None => {
                eprintln!("Invalid config provided");
                return Err(1);
            }
        },
    };

    let ref user = config.user.unwrap();
    let user_info = match UserInfo::new(user.nicknames[0].clone(), user.username.clone(), user.realname.clone()) {
        Ok(user_info) => user_info,
        Err(e) => {
            eprintln!("Invalid config provided: {e}");
            return Err(1);
        }
    };
    let mut client = Client::new(user_info, user.nicknames[1..].to_vec());
    let log = Config::log_file_path().map_err(|e| e.to_string());
    match log.and_then(|path| Log::open(&path).map_err(|e| format!("{}: {e}", path.display()))) {
        Ok(log) => client.set_log(log),
        Err(e) => {
            eprintln!("Failed to open the log: {e}");
            return Err(1);
        }
    }
    for server in config.servers.iter().flatten() {
        if let Some(auth) = &server.auth {
            if let Err(e) = client.add_auth(&server.address, auth.clone()) {
                eprintln!("Invalid login for {}: {e}", server.address);
                return Err(1);
            }
        }
    }

    thread::sleep(Duration::from_millis(1000));
    let (w, h) = terminal::size().unwrap();
    for _ in 0..h {
        println!();
    }

    let client = Rc::new(RefCell::new(client));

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
