//! One Celeste per data folder.
//!
//! Every store keeps its file in memory and writes it back whole, so two
//! Celestes on one folder undo each other's saves, and both post to
//! Discord. The operating system holds the lock on an open file and drops
//! it when the process ends however it ends, so a crash never leaves a
//! folder locked. Two Celestes with a data folder each are fine.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The locked file. Empty; only the lock on it means anything.
pub const LOCK_FILE: &str = "celeste.lock";

static HELD: Mutex<Option<File>> = Mutex::new(None);

/// Claims `data_dir` for this process, waiting up to `wait` for another
/// Celeste to let go of it (a restarting one is still closing when its
/// replacement starts). `false` means another Celeste is still using it.
///
/// A folder that can't be locked at all, as on some network drives, is
/// allowed: refusing to start there would be worse than not checking.
pub fn acquire(data_dir: &Path, wait: Duration) -> bool {
    match try_hold(data_dir, wait) {
        Ok(Some(file)) => {
            *HELD.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
            true
        }
        Ok(None) => false,
        Err(error) => {
            eprintln!("Could not check whether another Celeste is using {}: {error}", data_dir.display());
            true
        }
    }
}

/// Lets go of the folder, for a restart that starts the next Celeste
/// before this one has fully ended.
pub fn release() {
    *HELD.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn try_hold(data_dir: &Path, wait: Duration) -> std::io::Result<Option<File>> {
    // `read`, because Windows won't lock a file opened only for appending.
    let file = File::options().create(true).read(true).append(true).open(data_dir.join(LOCK_FILE))?;
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if Instant::now() >= deadline => return Ok(None),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(100)),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_held_by_one_celeste_until_it_lets_go() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let first = try_hold(dir.path(), Duration::ZERO).unwrap();
        assert!(first.is_some());
        assert!(try_hold(dir.path(), Duration::ZERO).unwrap().is_none());
        assert!(try_hold(other.path(), Duration::ZERO).unwrap().is_some(), "another folder is another Celeste");

        // A restart: the old one lets go while the new one waits.
        let closing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(first);
        });
        assert!(try_hold(dir.path(), Duration::from_secs(10)).unwrap().is_some());
        closing.join().unwrap();
    }
}
