//! Warns, with time to do something, that the disk of the log is getting full.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(60);
const MIB: u64 = 1024 * 1024;

pub struct Disk {
    folder: PathBuf,
    /// Bytes
    limit: u64,
    next: Instant,
    /// How many times the limit was halved to be below the free space. Zero is without a warning.
    level: u32,
}

impl Disk {
    /// `limit` is in MiB.
    pub fn new(folder: &Path, limit: u64) -> Self {
        Self {
            folder: folder.to_path_buf(),
            limit: limit.saturating_mul(MIB),
            next: Instant::now(),
            level: 0,
        }
    }

    /// Looks at the disk from time to time. Returns the new warning, or that it ended, only when it changes.
    pub fn check(&mut self) -> Option<Option<String>> {
        if self.next > Instant::now() {
            return None;
        }
        self.next = Instant::now() + INTERVAL;
        let free = free(&self.folder)?;
        self.update(free)
    }

    fn update(&mut self, free: u64) -> Option<Option<String>> {
        let level = (0..=16).take_while(|halves| free < self.limit >> halves).count() as u32;
        // Tells again each time that half of it is gone, and not on every small change
        if level > self.level {
            self.level = level;
            let free = free / MIB;
            return Some(Some(format!(
                "Only {free} MiB free in the disk of the log. When it is full, new messages will be lost. Nothing is deleted by itself: make room"
            )));
        }
        // With some margin, not to come and go
        if self.level > 0 && free > self.limit.saturating_add(self.limit / 10) {
            self.level = 0;
            return Some(None);
        }
        None
    }
}

#[cfg(unix)]
fn free(folder: &Path) -> Option<u64> {
    let disk = rustix::fs::statvfs(folder).ok()?;
    Some(disk.f_bavail.saturating_mul(disk.f_frsize))
}

#[cfg(not(unix))]
fn free(_folder: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_each_time_half_is_gone() {
        let mut disk = Disk::new(Path::new("/"), 1000);
        let mut update = |free: u64| disk.update(free * MIB).map(|warning| warning.map(|text| text[..12].to_string()));
        assert_eq!(update(1000), None);
        assert_eq!(update(900), Some(Some("Only 900 MiB".into())));
        assert_eq!(update(501), None);
        assert_eq!(update(400), Some(Some("Only 400 MiB".into())));
        assert_eq!(update(1050), None);
        assert_eq!(update(1200), Some(None));
        assert_eq!(update(5000), None);
        assert!(update(0).is_some());
        assert_eq!(update(0), None);
        assert!(free(Path::new("/")).unwrap() > 0);
    }
}
