//! Port of `net.sybyline.scarlet.ScarletStaffList` and
//! `CelesteSecretStaffList` -- a small JSON-file-backed set of VRChat user
//! ids. Java implements these as two near-identical hand-copied classes
//! (`staff_list.json` / `secret_staff_list.json`, `getStaffIds`/
//! `getSecretStaffIds`, etc., every method body byte-for-byte the same);
//! since the behavior is genuinely identical, this port gives them one
//! generic type instead and lets callers construct two independent
//! instances (`StaffList::open(dir, "staff_list.json")` /
//! `StaffList::open(dir, "secret_staff_list.json")`) -- a Rust-idiomatic
//! consolidation, not a behavior change.
//!
//! Backed by [`crate::file_backups::write`] for the same crash-safe
//! temp-file-then-rename save Java gets from `FileBackups.writer`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct StaffList {
    file: PathBuf,
    ids: Mutex<HashSet<String>>,
    /// The display name each listed account was last seen with, kept in a
    /// file of its own beside the list (`staff_list.names.json`) so the list
    /// itself keeps the plain format Java reads. Used to spot someone
    /// joining with a name made to look like a staff member's.
    names: Mutex<HashMap<String, String>>,
}

fn names_path(file: &Path) -> PathBuf {
    file.with_extension("names.json")
}

impl StaffList {
    /// Port of the constructor + `load()`: reads `dir/file_name` if it
    /// exists (a plain JSON array of strings), or starts empty and writes
    /// an empty file, matching Java's `if (!file.isFile()) { save(); }`.
    pub fn open(dir: &Path, file_name: &str) -> Self {
        let file = dir.join(file_name);
        let ids: HashSet<String> = match std::fs::read_to_string(&file) {
            Ok(contents) => match serde_json::from_str::<Vec<Option<String>>>(&contents) {
                Ok(loaded) => loaded.into_iter().flatten().collect(),
                Err(err) => {
                    tracing::error!("Exception loading staff list {}: {}", file.display(), err);
                    HashSet::new()
                }
            },
            Err(_) => HashSet::new(),
        };
        let names: HashMap<String, String> = std::fs::read_to_string(names_path(&file))
            .ok()
            .and_then(|contents| serde_json::from_str(&contents).ok())
            .unwrap_or_default();
        let list = StaffList { file, ids: Mutex::new(ids), names: Mutex::new(names) };
        if !list.file.is_file() {
            list.save();
        }
        list
    }

    fn save(&self) {
        // One save at a time, each reading the list after it has the turn,
        // so a later save can never write an older list over a newer one.
        static SAVING: Mutex<()> = Mutex::new(());
        let _one_at_a_time = SAVING.lock().unwrap_or_else(|e| e.into_inner());
        let ids = self.get_ids();
        match serde_json::to_string_pretty(&ids) {
            Ok(json) => {
                if let Err(err) = crate::file_backups::write(&self.file, &json) {
                    tracing::error!("Exception saving staff list {}: {}", self.file.display(), err);
                }
            }
            Err(err) => tracing::error!("Exception serializing staff list {}: {}", self.file.display(), err),
        }
    }

    pub fn get_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.ids.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect();
        ids.sort();
        ids
    }

    pub fn is_id(&self, user_id: &str) -> bool {
        self.ids.lock().unwrap_or_else(|e| e.into_inner()).contains(user_id)
    }

    /// Returns `false` (and does not save) if `user_id` was already present,
    /// matching Java's `Set::add`-return-value gate.
    pub fn add_id(&self, user_id: &str) -> bool {
        let added = self.ids.lock().unwrap_or_else(|e| e.into_inner()).insert(user_id.to_string());
        if added {
            self.save();
        }
        added
    }

    /// Remembers the name a listed account was seen with. Accounts not on
    /// the list are ignored, and nothing is written unless the name changed.
    pub fn record_name(&self, user_id: &str, display_name: &str) {
        if display_name.is_empty() || !self.is_id(user_id) {
            return;
        }
        let snapshot = {
            let mut names = self.names.lock().unwrap_or_else(|e| e.into_inner());
            if names.get(user_id).map(String::as_str) == Some(display_name) {
                return;
            }
            names.insert(user_id.to_string(), display_name.to_string());
            names.clone()
        };
        let path = names_path(&self.file);
        match serde_json::to_string_pretty(&snapshot) {
            Ok(json) => {
                if let Err(err) = crate::file_backups::write(&path, &json) {
                    tracing::error!("Could not save staff names {}: {}", path.display(), err);
                }
            }
            Err(err) => tracing::error!("Could not serialize staff names: {}", err),
        }
    }

    /// The last-seen name of each account still on the list.
    pub fn known_names(&self) -> Vec<(String, String)> {
        let ids = self.ids.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(id, _)| ids.contains(*id))
            .map(|(id, name)| (id.clone(), name.clone()))
            .collect()
    }

    /// Returns `false` (and does not save) if `user_id` was not present.
    pub fn remove_id(&self, user_id: &str) -> bool {
        let removed = self.ids.lock().unwrap_or_else(|e| e.into_inner()).remove(user_id);
        if removed {
            self.save();
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_staff_names_beside_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let list = StaffList::open(dir.path(), "staff_list.json");
        list.add_id("usr_staff");
        list.record_name("usr_staff", "Church");
        list.record_name("usr_someone", "Stranger");
        assert_eq!(list.known_names(), vec![("usr_staff".to_string(), "Church".to_string())]);
        // The list file keeps Java's plain format.
        let raw = std::fs::read_to_string(dir.path().join("staff_list.json")).unwrap();
        assert!(serde_json::from_str::<Vec<String>>(&raw).is_ok());
        let reopened = StaffList::open(dir.path(), "staff_list.json");
        assert_eq!(reopened.known_names().len(), 1);
        reopened.remove_id("usr_staff");
        assert!(reopened.known_names().is_empty());
    }

    #[test]
    fn starts_empty_and_creates_the_file_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let list = StaffList::open(dir.path(), "staff_list.json");
        assert!(list.get_ids().is_empty());
        assert!(dir.path().join("staff_list.json").is_file());
    }

    #[test]
    fn add_then_remove_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let list = StaffList::open(dir.path(), "staff_list.json");
        assert!(list.add_id("usr_1"));
        assert!(list.is_id("usr_1"));
        assert_eq!(list.get_ids(), vec!["usr_1".to_string()]);
        assert!(list.remove_id("usr_1"));
        assert!(!list.is_id("usr_1"));
    }

    #[test]
    fn adding_a_duplicate_id_returns_false() {
        let dir = tempfile::tempdir().unwrap();
        let list = StaffList::open(dir.path(), "staff_list.json");
        assert!(list.add_id("usr_1"));
        assert!(!list.add_id("usr_1"));
    }

    #[test]
    fn removing_a_missing_id_returns_false() {
        let dir = tempfile::tempdir().unwrap();
        let list = StaffList::open(dir.path(), "staff_list.json");
        assert!(!list.remove_id("usr_missing"));
    }

    #[test]
    fn persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        {
            let list = StaffList::open(dir.path(), "staff_list.json");
            list.add_id("usr_1");
            list.add_id("usr_2");
        }
        let reopened = StaffList::open(dir.path(), "staff_list.json");
        assert_eq!(reopened.get_ids(), vec!["usr_1".to_string(), "usr_2".to_string()]);
    }

    #[test]
    fn two_instances_with_different_file_names_are_independent() {
        let dir = tempfile::tempdir().unwrap();
        let staff = StaffList::open(dir.path(), "staff_list.json");
        let secret = StaffList::open(dir.path(), "secret_staff_list.json");
        staff.add_id("usr_1");
        assert!(staff.is_id("usr_1"));
        assert!(!secret.is_id("usr_1"));
    }

    #[test]
    fn ignores_null_entries_in_a_loaded_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("staff_list.json");
        std::fs::write(&file, r#"["usr_1", null, "usr_2"]"#).unwrap();
        let list = StaffList::open(dir.path(), "staff_list.json");
        assert_eq!(list.get_ids(), vec!["usr_1".to_string(), "usr_2".to_string()]);
    }
}
