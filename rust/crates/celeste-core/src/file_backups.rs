//! Port of `net.sybyline.scarlet.util.FileBackups`: crash-safe saves for
//! Celeste's small JSON data files (watched lists, settings, Discord
//! config, ...).
//!
//! [`write`] writes to a temporary sibling file, fsyncs it, and only then:
//! (1) copies the previous version into a `backups/` folder next to the
//! file, stamped with the current date-time and pruned to the newest `keep`
//! copies, then (2) renames the temp file into place (`rename` on the same
//! filesystem is atomic on both POSIX and Windows NTFS, matching Java's
//! `ATOMIC_MOVE` with a plain-rename fallback for the rare filesystem that
//! rejects it). If the write fails partway through, the original file is
//! untouched.
//!
//! Recovery is manual and simple by design: pick a dated file out of
//! `backups/` and copy it back — see [`backups_newest_first`].

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Default number of dated backups retained per file.
pub const DEFAULT_KEEP: usize = 10;

/// Writes `contents` to `target` via a temp-file-then-rename, backing up
/// the previous version first. See the module docs for the crash-safety
/// shape this preserves from the Java version.
pub fn write(target: &Path, contents: &str) -> io::Result<()> {
    write_keep(target, contents, DEFAULT_KEEP)
}

pub fn write_keep(target: &Path, contents: &str, keep: usize) -> io::Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    // A name of its own for every write. With one shared `<file>.tmp`, two
    // saves of the same file at the same moment wrote into the same
    // temporary file, and the first rename could move the second writer's
    // half-written contents into place.
    static WRITE_NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        "{}.{}-{}.tmp",
        target.file_name().and_then(|n| n.to_str()).unwrap_or("celeste"),
        std::process::id(),
        WRITE_NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    ));

    {
        let file = fs::File::create(&temp)?;
        use std::io::Write;
        let mut file = file;
        file.write_all(contents.as_bytes())?;
        // Force the temp file's bytes to disk before the swap. Without
        // this, a crash can complete the rename while the data blocks are
        // still only in the OS cache, leaving a zero-length target -- the
        // "settings reset themselves after a crash" bug. A failed fsync is
        // not fatal: a non-durable write still beats no write.
        let _ = file.sync_all();
    }

    if target.is_file() {
        backup(target, keep);
    }
    if let Err(error) = fs::rename(&temp, target) {
        // Nothing reuses this name, so do not leave it behind.
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    fsync_dir(parent);
    Ok(())
}

fn fsync_dir(dir: &Path) {
    // Best-effort: fsync the containing directory so the rename itself is
    // durable across a crash. POSIX-only in practice -- opening a directory
    // for read and syncing it fails harmlessly on platforms that don't
    // support it (e.g. Windows), matching the Java version's ignore-and-move-on.
    if let Ok(dir_handle) = fs::File::open(dir) {
        let _ = dir_handle.sync_all();
    }
}

fn backup(target: &Path, keep: usize) {
    if keep == 0 {
        return;
    }
    let parent = match target.parent() {
        Some(p) => p,
        None => return,
    };
    let dir = parent.join("backups");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let name = match target.file_name().and_then(|n| n.to_str()) {
        Some(n) => n.to_string(),
        None => return,
    };
    let stamped = format!("{name}.{}.bak", chrono::Local::now().format("%Y%m%d-%H%M%S"));
    if let Err(err) = fs::copy(target, dir.join(&stamped)) {
        // A failed backup must never block the save itself.
        tracing::warn!("Could not back up {}: {}", target.display(), err);
        return;
    }
    prune(&dir, &name, keep);
}

/// How many days before the kept backups still have one.
const DAYS_KEPT: usize = 7;

/// Keeps the newest `keep`, and one from each of the days before those. A
/// busy minute can fill all of the first group, and then nothing from before
/// it would be left to go back to.
fn prune(dir: &Path, base_name: &str, keep: usize) {
    let backups = list_backups(dir, base_name);
    let mut days: Vec<_> = backups.iter().take(keep).filter_map(|path| backup_time(path)).map(|time| time.date()).collect();
    let recent = days.len();
    for old in backups.iter().skip(keep) {
        if let Some(day) = backup_time(old).filter(|time| !is_ahead(*time)).map(|time| time.date()) {
            if !days.contains(&day) && days.len() < recent + DAYS_KEPT {
                days.push(day);
                continue;
            }
        }
        if fs::remove_file(old).is_err() {
            tracing::debug!("Could not prune old backup {}", old.display());
        }
    }
}

/// When a backup was made, from its name.
fn backup_time(path: &Path) -> Option<chrono::NaiveDateTime> {
    let stamp = path.file_name()?.to_str()?.strip_suffix(".bak")?.rsplit('.').next()?;
    chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d-%H%M%S").ok()
}

/// Made while the clock was ahead of where it is now.
fn is_ahead(time: chrono::NaiveDateTime) -> bool {
    time > chrono::Local::now().naive_local() + chrono::Duration::minutes(1)
}

/// The backups of `base_name`, newest first. One made while the clock was
/// ahead goes last: it would otherwise look newer than every real one, and
/// push each new backup out as soon as it was made.
fn list_backups(dir: &Path, base_name: &str) -> Vec<PathBuf> {
    let prefix = format!("{base_name}.");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut backups: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".bak"))
        })
        .collect();
    // The timestamp sorts lexically.
    backups.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    backups.sort_by_key(|path| backup_time(path).is_some_and(is_ahead));
    backups
}

/// Dated backups for `target` (from the sibling `backups/` folder), newest
/// first. Empty when none exist.
pub fn backups_newest_first(target: &Path) -> Vec<PathBuf> {
    let Some(parent) = target.parent() else {
        return Vec::new();
    };
    let dir = parent.join("backups");
    let Some(name) = target.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    list_backups(&dir, name)
}

/// `bytes` as text, without the mark some Windows editors put at the start,
/// which no JSON reader accepts.
pub fn plain_text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    Some(text.strip_prefix('\u{feff}').unwrap_or(text))
}

/// Reads `target` with `parse`, or `None` when there is no such file.
///
/// A file that is there but damaged is not the same as an empty one:
/// starting blank would drop the settings in it, and the next save would
/// then write that blank over them. The damaged file is kept under another
/// name and the newest backup that still reads takes its place.
pub fn read_or_recover<T>(target: &Path, parse: impl Fn(&str) -> Option<T>) -> Option<T> {
    let read = |path: &Path| fs::read(path).map(|bytes| plain_text(&bytes).and_then(&parse));
    let problem = match read(target) {
        Ok(Some(value)) => return Some(value),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => format!("could not be read ({error})"),
        Ok(None) => "is damaged".to_string(),
    };
    let mut aside = target.as_os_str().to_owned();
    aside.push(chrono::Utc::now().format(".unreadable-%Y%m%dT%H%M%SZ").to_string());
    match fs::rename(target, &aside) {
        Ok(()) => tracing::error!("{} {problem}; kept as {}", target.display(), Path::new(&aside).display()),
        Err(error) => tracing::error!("{} {problem}, and could not be set aside: {error}", target.display()),
    }
    recover(target, parse)
}

/// The newest backup of `target` that still reads, put back in its place.
pub fn recover<T>(target: &Path, parse: impl Fn(&str) -> Option<T>) -> Option<T> {
    let read = |path: &Path| fs::read(path).map(|bytes| plain_text(&bytes).and_then(&parse));
    for backup in backups_newest_first(target) {
        if let Ok(Some(value)) = read(&backup) {
            tracing::warn!("Using the backup {} in place of {}", backup.display(), target.display());
            if !target.exists() {
                if let Err(error) = fs::copy(&backup, target) {
                    tracing::warn!("Could not put the backup in place: {error}");
                }
            }
            return Some(value);
        }
    }
    tracing::error!("No usable backup of {}; starting without it", target.display());
    None
}

/// Reads a JSON list, returning the entries it understands and, as they
/// were written, the ones it doesn't.
///
/// One entry from a newer version, or edited by hand, must not cost the
/// whole list. The caller writes the ones it can't use back out with the
/// rest, so they aren't lost either.
pub fn read_list<T: serde::de::DeserializeOwned>(target: &Path) -> (Vec<T>, Vec<serde_json::Value>) {
    use serde_json::Value;
    let entries: Vec<Value> = read_or_recover(target, |text| serde_json::from_str(text).ok()).unwrap_or_default();
    let mut known = Vec::with_capacity(entries.len());
    let mut unknown = Vec::new();
    for entry in entries.into_iter().filter(|entry| !entry.is_null()) {
        match T::deserialize(&entry) {
            Ok(value) => known.push(value),
            Err(error) => {
                tracing::warn!("Leaving out an entry in {} that Celeste doesn't understand: {error}", target.display());
                unknown.push(entry);
            }
        }
    }
    (known, unknown)
}

/// `known` as JSON, followed by the entries [`read_list`] couldn't use.
pub fn list_json<T: serde::Serialize>(known: &[T], unknown: &[serde_json::Value]) -> serde_json::Result<String> {
    let mut entries = known.iter().map(serde_json::to_value).collect::<Result<Vec<_>, _>>()?;
    entries.extend_from_slice(unknown);
    serde_json::to_string_pretty(&entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_celeste_does_not_know_neither_empties_the_list_nor_gets_lost() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("watched_groups.json");
        fs::write(&target, r#"[{"id":"grp_a"},{"id":"grp_b","type":"FROM_THE_FUTURE"},null]"#).unwrap();
        let groups = crate::watched_groups::WatchedGroups::open(dir.path(), "watched_groups.json");
        assert_eq!(groups.get_all().len(), 1);
        groups.add_watched_group(crate::watched_groups::WatchedGroup::new("grp_c"));
        let saved = fs::read_to_string(&target).unwrap();
        assert!(["grp_a", "FROM_THE_FUTURE", "grp_c"].iter().all(|text| saved.contains(text)), "{saved}");
    }

    #[test]
    fn a_damaged_list_comes_back_from_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let staff = crate::staff_list::StaffList::open(dir.path(), "staff_list.json");
        staff.add_id("usr_a");
        // A backup is the version before a save, so the newest one here
        // lacks only the last change.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        staff.add_id("usr_b");
        fs::write(dir.path().join("staff_list.json"), "[\"usr_").unwrap();
        let staff = crate::staff_list::StaffList::open(dir.path(), "staff_list.json");
        assert!(staff.is_id("usr_a"));
    }

    #[test]
    fn a_damaged_file_is_kept_and_replaced_by_the_newest_good_backup() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("perms.json");
        let number = |text: &str| text.parse::<i32>().ok();
        assert_eq!(read_or_recover(&target, number), None);
        assert!(!target.exists());

        fs::create_dir(dir.path().join("backups")).unwrap();
        for (stamp, text) in [("20260101-000000", "1"), ("20260102-000000", "2"), ("20260103-000000", "half")] {
            fs::write(dir.path().join("backups").join(format!("perms.json.{stamp}.bak")), text).unwrap();
        }
        fs::write(&target, "{dama").unwrap();
        assert_eq!(read_or_recover(&target, number), Some(2));
        assert_eq!(fs::read_to_string(&target).unwrap(), "2");
        let kept = fs::read_dir(dir.path()).unwrap().flatten()
            .find(|entry| entry.file_name().to_string_lossy().contains(".unreadable-")).unwrap();
        assert_eq!(fs::read_to_string(kept.path()).unwrap(), "{dama");
    }

    #[test]
    fn writes_and_reads_back_content() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("settings.json");
        write(&target, "{\"a\":1}").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"a\":1}");
    }

    #[test]
    fn backs_up_the_previous_version_before_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("settings.json");
        write(&target, "v1").unwrap();
        write(&target, "v2").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "v2");
        let backups = backups_newest_first(&target);
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), "v1");
    }

    #[test]
    fn prunes_to_the_keep_limit() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("settings.json");
        for i in 0..3 {
            write_keep(&target, &format!("v{i}"), 1).unwrap();
            // Ensure distinct timestamps for the backup filename stamp.
            std::thread::sleep(std::time::Duration::from_millis(1100));
        }
        let backups = backups_newest_first(&target);
        assert!(backups.len() <= 1, "expected at most 1 backup, got {}", backups.len());
    }

    fn days_ago(days: i64, second: u32) -> String {
        let day = chrono::Local::now().date_naive() - chrono::Duration::days(days);
        format!("s.json.{}-0000{second:02}.bak", day.format("%Y%m%d"))
    }

    /// Dragging one slider used up every backup there was.
    #[test]
    fn a_burst_of_saves_leaves_a_backup_from_each_earlier_day() {
        let dir = tempfile::tempdir().unwrap();
        let backups = dir.path().join("backups");
        fs::create_dir(&backups).unwrap();
        for day in 1..=12 {
            for second in [1, 2] {
                fs::write(backups.join(days_ago(day, second)), "old").unwrap();
            }
        }
        let target = dir.path().join("s.json");
        for number in 0..3 {
            write_keep(&target, &number.to_string(), 1).unwrap();
        }
        let left = backups_newest_first(&target);
        assert_eq!(left.len(), 1 + DAYS_KEPT);
        assert_eq!(left[1], backups.join(days_ago(1, 2)), "the day's last one");
        assert_eq!(left[DAYS_KEPT], backups.join(days_ago(7, 2)));
    }

    #[test]
    fn backups_made_while_the_clock_was_ahead_come_last() {
        let dir = tempfile::tempdir().unwrap();
        let backups = dir.path().join("backups");
        fs::create_dir(&backups).unwrap();
        for second in 0..10 {
            fs::write(backups.join(days_ago(-400, second)), "\"ahead\"").unwrap();
        }
        let target = dir.path().join("s.json");
        write(&target, "\"first\"").unwrap();
        write(&target, "\"second\"").unwrap();
        assert_eq!(fs::read_to_string(&backups_newest_first(&target)[0]).unwrap(), "\"first\"");
        fs::write(&target, "dam").unwrap();
        let recovered: String = read_or_recover(&target, |text| serde_json::from_str(text).ok()).unwrap();
        assert_eq!(recovered, "first");
    }

    #[test]
    fn a_file_saved_by_a_windows_editor_still_reads() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("s.json");
        fs::write(&target, "\u{feff}[1, 2]").unwrap();
        let numbers: Vec<i32> = read_or_recover(&target, |text| serde_json::from_str(text).ok()).unwrap();
        assert_eq!(numbers, [1, 2]);
    }

    #[test]
    fn no_backups_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nonexistent.json");
        assert!(backups_newest_first(&target).is_empty());
    }
}
