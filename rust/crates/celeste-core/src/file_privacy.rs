//! Keeping Celeste's own files readable by the account that runs it and
//! nobody else.
//!
//! Celeste's data folder holds things other people on the same computer
//! have no business reading: aux webhook addresses with their tokens in
//! `discord_bot.json`, linked accounts, moderation records, watched lists,
//! their dated backups, and logs naming everyone Celeste saw. Every file was
//! created with the default permissions, which on Linux and macOS usually
//! let every account on the machine read it.
//!
//! Two steps fix that. [`private_by_default`] sets the process's file
//! creation mask, so everything Celeste (and anything it runs) creates from
//! then on is owner-only, whichever code path writes it. [`tighten_existing`]
//! closes up the files an earlier version already made. It touches only
//! Celeste's own files and folders, by name, never anything else that
//! happens to share the data folder, such as a source checkout.
//!
//! Windows already keeps a folder inside the user profile private to that
//! user; the saved-login files get their own protection there in
//! [`crate::secure_store`].

use std::path::Path;

/// Celeste's own top-level files in the data folder.
#[cfg(unix)]
const OWN_FILES: &[&str] = &[
    "settings.json",
    "registry.json",
    "live.json",
    "global.json",
    "secure-prefs.json",
    "global-prefs.key",
    "global-prefs.keyring",
    "running-run.json",
    "license-acceptance.json",
    "bot_bio_markers.json",
    "discord_bot.json",
    "discord_perms.json",
    "staff_list.json",
    "staff_list.names.json",
    "secret_staff_list.json",
    "secret_staff_list.names.json",
    "moderation_tags.json",
    "auto_ban_groups.json",
    "pending_moderation_actions.json",
    "managed_vrchat_clients.json",
    "good_pronoun.json",
    "bad_pronoun.json",
    "celeste.version",
];

/// Celeste's own top-level files whose names vary.
#[cfg(unix)]
fn is_own_file(name: &str) -> bool {
    OWN_FILES.contains(&name)
        || (name.starts_with("watched_") && name.ends_with(".json"))
        || name.starts_with("secure-prefs.")
        || name.contains(".unreadable-")
        || (name.ends_with(".tmp") && OWN_FILES.iter().any(|own| name.starts_with(own)))
}

/// Celeste's own folders in the data folder; everything inside them is
/// Celeste's.
#[cfg(unix)]
const OWN_FOLDERS: &[&str] = &["usr", "gaud", "ex", "raids", "logs", "backups", "caches"];

/// Makes every file and folder this process creates from now on readable
/// and writable by its owner only. Call once, early, before anything is
/// written. Does nothing on Windows.
pub fn private_by_default() {
    #[cfg(unix)]
    {
        // SAFETY: umask only changes the process's file creation mask and
        // cannot fail.
        let previous = unsafe { libc::umask(0o077) };
        let _ = ORIGINAL_UMASK.set(previous as u32);
    }
}

/// The mask in force before [`private_by_default`], for programs Celeste
/// starts on the user's behalf (Steam and VRChat), which should keep their
/// own behaviour rather than inherit Celeste's. `None` before it was set,
/// and always on Windows.
pub fn original_umask() -> Option<u32> {
    #[cfg(unix)]
    {
        ORIGINAL_UMASK.get().copied()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(unix)]
static ORIGINAL_UMASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

/// Closes up Celeste's files that already exist in `data_dir`, as left by
/// an earlier version. Returns how many were changed. Does nothing on
/// Windows.
pub fn tighten_existing(data_dir: &Path) -> usize {
    #[cfg(unix)]
    {
        let Ok(entries) = std::fs::read_dir(data_dir) else { return 0 };
        let mut changed = 0;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_file() && is_own_file(name) {
                changed += usize::from(restrict(&entry.path(), 0o600));
            } else if kind.is_dir() && OWN_FOLDERS.contains(&name) {
                changed += tighten_tree(&entry.path());
            }
        }
        changed
    }
    #[cfg(not(unix))]
    {
        let _ = data_dir;
        0
    }
}

#[cfg(unix)]
fn tighten_tree(dir: &Path) -> usize {
    let mut changed = usize::from(restrict(dir, 0o700));
    let Ok(entries) = std::fs::read_dir(dir) else { return changed };
    for entry in entries.flatten() {
        // Never follow a link out of Celeste's folders.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            changed += tighten_tree(&entry.path());
        } else if kind.is_file() {
            changed += usize::from(restrict(&entry.path(), 0o600));
        }
    }
    changed
}

/// Takes away every permission for group and others. Returns whether
/// anything changed.
#[cfg(unix)]
fn restrict(path: &Path, owner_only: u32) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if meta.file_type().is_symlink() || meta.permissions().mode() & 0o077 == 0 {
        return false;
    }
    let mode = (meta.permissions().mode() & 0o700) | (owner_only & 0o700);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).is_ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn closes_up_celestes_files_and_leaves_everything_else_alone() {
        let dir = tempfile::tempdir().unwrap();
        let open = |path: &Path, bits: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
        for name in ["discord_bot.json", "watched_users.json", "global.json.unreadable-20261219T000000Z", "Cargo.toml"] {
            std::fs::write(dir.path().join(name), "{}").unwrap();
            open(&dir.path().join(name), 0o644);
        }
        std::fs::create_dir_all(dir.path().join("usr")).unwrap();
        std::fs::write(dir.path().join("usr").join("usr_a"), "{}").unwrap();
        open(&dir.path().join("usr"), 0o755);
        open(&dir.path().join("usr").join("usr_a"), 0o644);
        std::fs::create_dir_all(dir.path().join("crates")).unwrap();
        std::fs::write(dir.path().join("crates").join("lib.rs"), "").unwrap();
        open(&dir.path().join("crates").join("lib.rs"), 0o644);

        assert_eq!(tighten_existing(dir.path()), 5);
        assert_eq!(mode(&dir.path().join("discord_bot.json")), 0o600);
        assert_eq!(mode(&dir.path().join("watched_users.json")), 0o600);
        assert_eq!(mode(&dir.path().join("global.json.unreadable-20261219T000000Z")), 0o600);
        assert_eq!(mode(&dir.path().join("usr")), 0o700);
        assert_eq!(mode(&dir.path().join("usr").join("usr_a")), 0o600);
        assert_eq!(mode(&dir.path().join("Cargo.toml")), 0o644, "not Celeste's");
        assert_eq!(mode(&dir.path().join("crates").join("lib.rs")), 0o644, "not Celeste's");
        assert_eq!(tighten_existing(dir.path()), 0, "nothing left to change");
    }
}
