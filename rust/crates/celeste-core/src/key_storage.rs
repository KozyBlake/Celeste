//! Where the key that unlocks the saved logins is kept.
//!
//! The VRChat login, the authenticator secret and the Discord token are
//! encrypted in `secure-prefs.json`. The key for that used to sit right
//! beside it in `global-prefs.key`, so anything that copied the data folder
//! (a backup, a synced folder, an accidental share) carried away both the
//! lock and the key. When the computer has a system keyring (the Secret
//! Service behind GNOME Keyring or KWallet on Linux, Credential Manager on
//! Windows, the Keychain on macOS), the key now lives there instead, and a
//! copied data folder is useless on its own.
//!
//! The one failure that must never happen is opening the store with the
//! wrong key: the store would set every saved secret aside and start over.
//! So the move is ordered so that a correct key always exists somewhere:
//!
//! 1. The key file is written first, exactly as before.
//! 2. The key is stored in the keyring and read back, through a fresh entry,
//!    and must match exactly.
//! 3. Only then is a marker written (`global-prefs.keyring`, which holds the
//!    keyring entry's name and nothing secret).
//! 4. Only then is the key file deleted.
//!
//! A failure at any step leaves the key file in place. Once the marker
//! exists and the keyring can't be read (locked, or no desktop session),
//! Celeste refuses to start rather than ever making a new key.
//!
//! `CELESTE_KEY_STORAGE=file` keeps the key in the file, for a headless
//! server with no keyring, and moves a key already in the keyring back out.
//! `CELESTE_GLOBAL_PW` still overrides everything.

use std::path::{Path, PathBuf};

/// The keyring service name every entry is filed under.
const SERVICE: &str = "Celeste";
/// The marker saying the key is in the keyring, beside the data files.
const MARKER_FILE: &str = "global-prefs.keyring";
/// The old home of the key.
const KEY_FILE: &str = "global-prefs.key";
/// How long a keyring may take to answer. Some show an unlock prompt and
/// wait for it, which must not hang Celeste's start forever.
const KEYRING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// One keyring entry: the place a key is kept.
pub(crate) trait KeyVault: Send + Sync {
    /// The stored key, `Ok(None)` when there is none.
    fn read(&self) -> Result<Option<String>, String>;
    fn write(&self, key: &str) -> Result<(), String>;
}

/// Makes the vault for a named entry. A fresh one per call, so a read-back
/// goes through an entry that did not do the writing.
pub(crate) type VaultFor<'a> = &'a dyn Fn(&str) -> Option<Box<dyn KeyVault>>;

/// The key for `data_dir`, or why it can't be had.
///
/// `Err` means the key is in a keyring that can't be read right now. The
/// caller must not open the encrypted store at all in that case.
pub fn resolve(data_dir: &Path) -> Result<String, String> {
    if let Some(password) = password_from_environment() {
        return Ok(password);
    }
    let file_only = std::env::var("CELESTE_KEY_STORAGE").is_ok_and(|value| value.trim().eq_ignore_ascii_case("file"));
    resolve_with(data_dir, &system_vault, file_only)
}

/// `CELESTE_GLOBAL_PW`, or its old name. Set to nothing is the same as not
/// set: opening the store with an empty password would put every saved login
/// aside.
pub(crate) fn password_from_environment() -> Option<String> {
    ["CELESTE_GLOBAL_PW", "SCARLET_GLOBAL_PW"].iter().find_map(|name| usable_password(std::env::var(name).ok()))
}

fn usable_password(value: Option<String>) -> Option<String> {
    value.filter(|password| !password.trim().is_empty())
}

/// Whether this data folder's key has been moved into the keyring.
pub fn key_is_in_keyring(data_dir: &Path) -> bool {
    read_marker(&data_dir.join(MARKER_FILE)).is_some()
}

pub(crate) fn resolve_with(data_dir: &Path, vault_for: VaultFor<'_>, file_only: bool) -> Result<String, String> {
    let marker = data_dir.join(MARKER_FILE);
    let key_file = data_dir.join(KEY_FILE);

    if let Some(account) = read_marker(&marker) {
        let from_keyring = vault_for(&account)
            .ok_or_else(|| "this build of Celeste has no system keyring support".to_string())
            .and_then(|vault| vault.read())
            .and_then(|key| key.ok_or_else(|| "the system keyring has no entry for this data folder".to_string()));
        return match from_keyring {
            Ok(key) => {
                if file_only {
                    move_back_to_file(&key, &key_file, &marker);
                } else if key_file.exists() {
                    // Left behind by a move that couldn't finish deleting it.
                    finish_move(&key, &key_file);
                }
                Ok(key)
            }
            Err(reason) => match read_key_file(&key_file) {
                // The move never got as far as deleting the file, and that
                // copy is the same key: carry on with it.
                Some(key) => {
                    tracing::warn!("The system keyring can't be read ({reason}); using the key file that is still in place");
                    Ok(key)
                }
                None => Err(format!(
                    "The key to your saved logins is in the system keyring, and it can't be read right now: {reason}. \
                     Unlock your keyring (logging in to your desktop usually does) and start Celeste again. \
                     Nothing has been changed."
                )),
            },
        };
    }

    // A key file that is there but can't be read is not a missing one.
    // Making a new key over it would lose every saved login for good.
    if let Err(error) = std::fs::read_to_string(&key_file) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(format!(
                "The key to your saved logins, {}, can't be read: {error}. Nothing has been changed.",
                key_file.display()
            ));
        }
    }

    // Step 1: the file, as it always was.
    let key = match read_key_file(&key_file) {
        Some(key) => key,
        None => {
            let key = new_key();
            let _ = std::fs::create_dir_all(data_dir);
            if let Err(error) = crate::secure_store::write_private(&key_file, key.as_bytes()) {
                tracing::error!("Failed to persist local fallback encryption password at {}: {error}", key_file.display());
            }
            key
        }
    };
    if file_only {
        return Ok(key);
    }

    // Steps 2 to 4.
    let account = account_for(data_dir);
    let Some(vault) = vault_for(&account) else { return Ok(key) };
    if let Err(reason) = vault.write(&key) {
        tracing::info!("No usable system keyring ({reason}); the key to your saved logins stays in {KEY_FILE}");
        return Ok(key);
    }
    let read_back = vault_for(&account).map(|fresh| fresh.read());
    if !matches!(&read_back, Some(Ok(Some(stored))) if *stored == key) {
        tracing::warn!("The system keyring did not give the key back unchanged; it stays in {KEY_FILE}");
        return Ok(key);
    }
    if let Err(error) = crate::secure_store::write_private(&marker, account.as_bytes()) {
        tracing::warn!("Could not record that the key is in the system keyring ({error}); it stays in {KEY_FILE} too");
        return Ok(key);
    }
    finish_move(&key, &key_file);
    Ok(key)
}

/// Deletes the key file once the keyring holds the same key.
fn finish_move(key: &str, key_file: &Path) {
    if read_key_file(key_file).as_deref() != Some(key) {
        // Not the same key: never delete something that isn't a copy.
        tracing::warn!("{} holds a different key from the system keyring; leaving it alone", key_file.display());
        return;
    }
    match std::fs::remove_file(key_file) {
        Ok(()) => tracing::info!("Moved the key to your saved logins into the system keyring"),
        Err(error) => tracing::warn!("The key is in the system keyring, but {KEY_FILE} could not be deleted: {error}"),
    }
}

/// `CELESTE_KEY_STORAGE=file` with the key in the keyring: write the file,
/// check it, and only then drop the marker. The keyring entry is left as a
/// spare copy.
fn move_back_to_file(key: &str, key_file: &Path, marker: &Path) {
    if read_key_file(key_file).as_deref() != Some(key) {
        if let Err(error) = crate::secure_store::write_private(key_file, key.as_bytes()) {
            tracing::error!("Could not move the key back to {KEY_FILE}: {error}");
            return;
        }
    }
    if read_key_file(key_file).as_deref() == Some(key) {
        let _ = std::fs::remove_file(marker);
        tracing::info!("Moved the key to your saved logins back into {KEY_FILE}");
    }
}

fn read_key_file(path: &Path) -> Option<String> {
    crate::secure_store::restrict_to_owner(path);
    let contents = std::fs::read_to_string(path).ok()?;
    let trimmed = contents.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn read_marker(path: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(path).ok()?;
    let trimmed = contents.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn new_key() -> String {
    use base64::Engine;
    use rand::RngCore;
    let mut secret = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut secret);
    base64::engine::general_purpose::STANDARD.encode(secret)
}

/// The keyring entry name for a data folder: stable for that folder, and
/// different for every other folder, so two Celeste setups never share a
/// key. The marker records it, so moving the folder later still finds it.
fn account_for(data_dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let path: PathBuf = std::fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let digest = Sha256::digest(path.to_string_lossy().as_bytes());
    let hex: String = digest.iter().take(8).map(|byte| format!("{byte:02x}")).collect();
    format!("saved-logins-{hex}")
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn system_vault(account: &str) -> Option<Box<dyn KeyVault>> {
    Some(Box::new(SystemKeyring { account: account.to_string() }))
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
fn system_vault(_account: &str) -> Option<Box<dyn KeyVault>> {
    None
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
struct SystemKeyring {
    account: String,
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
impl SystemKeyring {
    /// Runs one keyring call on a thread of its own, with a time limit. A
    /// keyring can wait on an unlock prompt indefinitely, and some keyring
    /// clients don't tolerate being called from inside an async runtime.
    fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(keyring::Entry) -> Result<T, keyring::Error> + Send + 'static,
    ) -> Result<T, String> {
        let account = self.account.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("celeste-keyring".into())
            .spawn(move || {
                let result = keyring::Entry::new(SERVICE, &account).and_then(work);
                let _ = tx.send(result);
            })
            .map_err(|error| format!("could not start the keyring thread: {error}"))?;
        match rx.recv_timeout(KEYRING_TIMEOUT) {
            Ok(result) => result.map_err(|error| error.to_string()),
            Err(_) => Err("the system keyring did not answer in time".to_string()),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
impl KeyVault for SystemKeyring {
    fn read(&self) -> Result<Option<String>, String> {
        self.call(|entry| match entry.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error),
        })
    }

    fn write(&self, key: &str) -> Result<(), String> {
        let key = key.to_string();
        self.call(move |entry| entry.set_password(&key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    /// A keyring for tests: shared storage, a switch to make it unusable,
    /// and an option to hand back something other than what was stored.
    #[derive(Clone, Default)]
    struct FakeKeyring {
        entries: Arc<Mutex<HashMap<String, String>>>,
        broken: Arc<Mutex<bool>>,
        forgetful: bool,
    }

    struct FakeEntry {
        account: String,
        keyring: FakeKeyring,
    }

    impl KeyVault for FakeEntry {
        fn read(&self) -> Result<Option<String>, String> {
            if *self.keyring.broken.lock().unwrap() {
                return Err("locked".into());
            }
            if self.keyring.forgetful {
                return Ok(None);
            }
            Ok(self.keyring.entries.lock().unwrap().get(&self.account).cloned())
        }
        fn write(&self, key: &str) -> Result<(), String> {
            if *self.keyring.broken.lock().unwrap() {
                return Err("locked".into());
            }
            self.keyring.entries.lock().unwrap().insert(self.account.clone(), key.to_string());
            Ok(())
        }
    }

    impl FakeKeyring {
        fn vault_for(&self) -> impl Fn(&str) -> Option<Box<dyn KeyVault>> + '_ {
            move |account: &str| -> Option<Box<dyn KeyVault>> {
                Some(Box::new(FakeEntry { account: account.to_string(), keyring: self.clone() }))
            }
        }
        fn break_it(&self) {
            *self.broken.lock().unwrap() = true;
        }
    }

    #[test]
    fn an_empty_password_is_no_password() {
        assert_eq!(usable_password(Some(String::new())), None);
        assert_eq!(usable_password(Some("  ".into())), None);
        assert_eq!(usable_password(Some(" spaced ".into())).as_deref(), Some(" spaced "));
        assert_eq!(usable_password(None), None);
    }

    #[test]
    fn an_existing_key_moves_into_the_keyring_and_the_file_goes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(KEY_FILE), "the-old-key").unwrap();
        let keyring = FakeKeyring::default();
        let key = resolve_with(dir.path(), &keyring.vault_for(), false).unwrap();
        assert_eq!(key, "the-old-key", "the same key, so the store still opens");
        assert!(!dir.path().join(KEY_FILE).exists());
        assert!(dir.path().join(MARKER_FILE).exists());
        // Next start reads it from the keyring.
        assert_eq!(resolve_with(dir.path(), &keyring.vault_for(), false).unwrap(), "the-old-key");
    }

    #[test]
    fn a_locked_keyring_is_never_answered_with_a_new_key() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(KEY_FILE), "the-old-key").unwrap();
        let keyring = FakeKeyring::default();
        resolve_with(dir.path(), &keyring.vault_for(), false).unwrap();
        keyring.break_it();
        let refused = resolve_with(dir.path(), &keyring.vault_for(), false).unwrap_err();
        assert!(refused.contains("can't be read"), "{refused}");
        assert!(!dir.path().join(KEY_FILE).exists(), "no new key file was made");
    }

    #[test]
    fn with_no_usable_keyring_the_key_stays_in_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let keyring = FakeKeyring::default();
        keyring.break_it();
        let key = resolve_with(dir.path(), &keyring.vault_for(), false).unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join(KEY_FILE)).unwrap(), key);
        assert!(!dir.path().join(MARKER_FILE).exists());
        assert_eq!(resolve_with(dir.path(), &keyring.vault_for(), false).unwrap(), key, "and it is the same next time");
    }

    #[test]
    fn a_keyring_that_does_not_keep_the_key_is_not_trusted_with_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(KEY_FILE), "the-old-key").unwrap();
        let keyring = FakeKeyring { forgetful: true, ..FakeKeyring::default() };
        assert_eq!(resolve_with(dir.path(), &keyring.vault_for(), false).unwrap(), "the-old-key");
        assert!(dir.path().join(KEY_FILE).exists(), "the file is kept");
        assert!(!dir.path().join(MARKER_FILE).exists());
    }

    #[test]
    fn a_key_file_left_behind_is_still_used_when_the_keyring_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(KEY_FILE), "the-old-key").unwrap();
        std::fs::write(dir.path().join(MARKER_FILE), "saved-logins-test").unwrap();
        let keyring = FakeKeyring::default();
        keyring.break_it();
        assert_eq!(resolve_with(dir.path(), &keyring.vault_for(), false).unwrap(), "the-old-key");
    }

    #[test]
    fn file_storage_moves_the_key_back_out() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(KEY_FILE), "the-old-key").unwrap();
        let keyring = FakeKeyring::default();
        resolve_with(dir.path(), &keyring.vault_for(), false).unwrap();
        assert_eq!(resolve_with(dir.path(), &keyring.vault_for(), true).unwrap(), "the-old-key");
        assert_eq!(std::fs::read_to_string(dir.path().join(KEY_FILE)).unwrap(), "the-old-key");
        assert!(!dir.path().join(MARKER_FILE).exists());
        keyring.break_it();
        assert_eq!(resolve_with(dir.path(), &keyring.vault_for(), true).unwrap(), "the-old-key");
    }

    #[test]
    fn a_different_key_file_is_never_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let keyring = FakeKeyring::default();
        std::fs::write(dir.path().join(MARKER_FILE), "saved-logins-test").unwrap();
        keyring.entries.lock().unwrap().insert("saved-logins-test".into(), "keyring-key".into());
        std::fs::write(dir.path().join(KEY_FILE), "some-other-key").unwrap();
        assert_eq!(resolve_with(dir.path(), &keyring.vault_for(), false).unwrap(), "keyring-key");
        assert!(dir.path().join(KEY_FILE).exists());
    }
}
