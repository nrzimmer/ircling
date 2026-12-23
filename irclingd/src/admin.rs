//! The commands of `irclingd access`. They work with the daemon running or stopped, and need its files.

use std::io::{stdin, IsTerminal};
use std::path::Path;

use chrono::{DateTime, Local};

use crate::access::{Access, LOCAL, MIN_PASSWORD};
use crate::server::now;

pub const USAGE: &str = "Usage:
  irclingd                         Runs the daemon
  irclingd access list             Lists who may use it
  irclingd access add <name>       Creates a token, for an interface in another computer
  irclingd access revoke <name>    Takes a name out of the list and disconnects it
  irclingd access password         Changes the password of the web interface";

/// Runs a command, without the `access`, and returns what to print.
pub fn run(data: &Path, arguments: &[&str]) -> Result<String, String> {
    match arguments {
        ["list"] => list(&Access::open(data)?),
        ["add", name] => {
            let token = Access::open(data)?.add(name, now())?;
            Ok(format!(
                "Put this in ~/.config/ircling-tui, in the other computer. It can't be seen again:\n  \"token\": \"{token}\""
            ))
        }
        ["revoke", name] => match Access::open(data)?.revoke(name)? {
            true if name.eq_ignore_ascii_case(LOCAL) => Ok("There is a new token in the file. Who used the old one is out".to_string()),
            true => Ok(format!("Revoked {name}")),
            false => Err(format!("There is no {name}. See the names with: irclingd access list")),
        },
        ["password"] => {
            Access::open(data)?.set_password(&ask_password()?)?;
            Ok("The password was changed. Every browser has to log in with it".to_string())
        }
        _ => Err(USAGE.to_string()),
    }
}

fn list(access: &Access) -> Result<String, String> {
    let time = |at: Option<i64>| {
        let at = at.and_then(DateTime::from_timestamp_millis);
        at.map_or("-".to_string(), |at| at.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
    };
    let mut rows = vec![["NAME", "CREATED", "LAST USED", "FROM", "WHAT"].map(String::from)];
    rows.push([LOCAL, "-", "-", "-", "Token of the file, for this computer"].map(String::from));
    for entry in access.list(now())? {
        let what = if entry.detail.is_empty() { "Token".to_string() } else { entry.detail };
        let address = entry.address.unwrap_or_else(|| "-".to_string());
        rows.push([entry.name, time(Some(entry.created_at)), time(entry.used_at), address, what]);
    }
    let widths: Vec<usize> = (0..5).map(|i| rows.iter().map(|row| row[i].len()).max().unwrap_or(0)).collect();
    let lines = rows.iter().map(|row| {
        let cells: Vec<String> = row.iter().zip(&widths).map(|(cell, width)| format!("{cell:width$}")).collect();
        cells.join("  ").trim_end().to_string()
    });
    let mut text = lines.collect::<Vec<_>>().join("\n");
    if access.password()?.is_none() {
        text += "\n\nThe web interface has no password yet. Create it with: irclingd access password";
    }
    Ok(text)
}

/// Asks without showing it, or reads a line if it comes from another program.
fn ask_password() -> Result<String, String> {
    if !stdin().is_terminal() {
        let mut line = String::new();
        stdin().read_line(&mut line).map_err(|e| e.to_string())?;
        return Ok(line.trim_end_matches(['\r', '\n']).to_string());
    }
    let ask = |prompt: &str| rpassword::prompt_password(prompt).map_err(|e| format!("Failed to read the password: {e}"));
    let password = ask(&format!("New password, with at least {MIN_PASSWORD} characters: "))?;
    match ask("Again: ")? == password {
        true => Ok(password),
        false => Err("They are not the same. Nothing was changed".to_string()),
    }
}
