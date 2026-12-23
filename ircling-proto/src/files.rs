//! Files that only the user can read, and where they are.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::{env, fs};

fn folder(variable: &str, default: &str) -> io::Result<PathBuf> {
    match env::var_os(variable).map(PathBuf::from).filter(|path| path.is_absolute()) {
        Some(path) => Ok(path),
        None => {
            let home = env::var_os("HOME").ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "$HOME is not set"))?;
            Ok(PathBuf::from(home).join(default))
        }
    }
}

/// Configuration of the daemon.
pub fn daemon_config() -> io::Result<PathBuf> {
    Ok(folder("XDG_CONFIG_HOME", ".config")?.join("ircling"))
}

/// Folder with the log and the tokens of the daemon.
pub fn daemon_data() -> io::Result<PathBuf> {
    Ok(folder("XDG_DATA_HOME", ".local/share")?.join("ircling"))
}

/// The secret of the programs of this user in this computer, in the data folder of the daemon.
pub fn token(data: &Path) -> PathBuf {
    data.join("token")
}

/// Configuration of the terminal interface.
pub fn tui_config() -> io::Result<PathBuf> {
    Ok(folder("XDG_CONFIG_HOME", ".config")?.join("ircling-tui"))
}

/// Folder with the local copy of the log.
pub fn tui_cache() -> io::Result<PathBuf> {
    Ok(folder("XDG_CACHE_HOME", ".cache")?.join("ircling-tui"))
}

/// What was typed in the terminal interface.
pub fn tui_history() -> io::Result<PathBuf> {
    Ok(folder("XDG_STATE_HOME", ".local/state")?.join("ircling-tui").join("history.db"))
}

fn options() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    options.create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// Creates the file if needed, with its folder.
pub fn create_private(path: &Path) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    options().append(true).open(path)?;
    make_private(path)
}

/// Replaces the content at once, so that a failure can't leave half a file.
pub fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    // Keeps a symbolic link, common in configurations, pointing to the new content
    let path = &fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut temporary = path.clone().into_os_string();
    temporary.push(".new");
    let temporary = PathBuf::from(temporary);
    create_private(&temporary)?;
    let mut file = options().write(true).truncate(true).open(&temporary)?;
    file.write_all(content)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

#[cfg(unix)]
pub fn make_private(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
pub fn make_private(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn written_files_are_private() {
        let folder = env::temp_dir().join(format!("ircling-files-{}", std::process::id()));
        let path = folder.join("file");
        fs::create_dir_all(&folder).unwrap();
        fs::write(&path, "old and longer").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let link = folder.join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        write_private(&link, b"new").unwrap();
        let (content, mode) = (fs::read(&path).unwrap(), fs::metadata(&path).unwrap().permissions().mode());
        let is_link = fs::symlink_metadata(&link).unwrap().is_symlink();
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!((content.as_slice(), mode & 0o777, is_link), (b"new".as_slice(), 0o600, true));
    }
}
