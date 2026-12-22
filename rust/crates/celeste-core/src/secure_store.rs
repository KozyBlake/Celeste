//! Port of `net.sybyline.scarlet.util.EncryptedPrefs`: an encrypted
//! key/value store for secrets (Discord bot token, VRChat username/
//! password/TOTP secret, session cookies).
//!
//! ## Scope decision: file-only, no OS "Preferences" backing
//!
//! The Java version's defining complexity is that it maintains **two**
//! stores in parallel — a `java.util.prefs.Preferences` node (on Windows,
//! the registry under `HKCU\...\JavaSoft\Prefs`) and a redundant encrypted
//! file in the data directory — with dual-writes, verified-read fallback,
//! self-healing reconstruction, quarantine of undecryptable bytes, and a
//! `repair(cutover)` operation to eventually retire the registry. All of
//! that exists *specifically* to route around Windows-registry corruption
//! (antivirus locking `NTUSER.DAT`, roaming/OneDrive-redirected profiles,
//! unclean shutdowns mid-flush) that made the registry-only design
//! unreliable in the field.
//!
//! Rust has no `java.util.prefs.Preferences` equivalent, and there's no
//! reason to invent a registry-backed store just to then build the same
//! workaround machinery around it: this port goes straight to what the Java
//! version was migrating *towards* — a single encrypted file as the one
//! source of truth. That removes the entire registry/file reconciliation
//! layer (~500 lines: `repair`, `importRegistryIntoMirror`, `primaryBytes`/
//! `secondaryBytes` direction-aware accessors, cutover bookkeeping) because
//! there's only one store to be consistent with itself.
//!
//! What's kept, because it's about protecting the data rather than about
//! the registry: AES-256-GCM encryption with PBKDF2-HMAC-SHA256 key
//! derivation at the same 100,000 iterations and 256-bit key size as the
//! Java version; SHA-256 key-name hashing so plaintext setting names don't
//! appear in the store file; and the "never destroy unreadable data"
//! principle — a corrupt entry is quarantined to a timestamped sibling file
//! and the store keeps running, rather than silently dropping or
//! overwriting it.
//!
//! ## Not attempted: reading an existing Java installation's `secure-prefs.dat`
//!
//! This uses its own file format (`secure-prefs.json`, a flat JSON object)
//! rather than Java's `java.util.Properties` text format, and does not
//! attempt byte-for-byte interop with a Java installation's store. Chasing
//! that would mean exactly reproducing `Preferences.userNodeForPackage(...)
//! .absolutePath()` as the PBKDF2 salt for the local password — getting
//! that string even slightly wrong wouldn't fail loudly, it would silently
//! decrypt to garbage, which is a worse outcome than plainly not claiming
//! compatibility. A dedicated one-time migration tool (given the exact
//! Java constant) is future work, not a hidden assumption baked in here.
//!
//! The crypto primitives are otherwise compatible in spirit: same
//! algorithm, same parameters, same "hash the key name, encrypt the value"
//! shape — so porting an import tool later is straightforward if ever
//! needed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};

const KEYGEN_ITERATIONS: u32 = 100_000;
const IV_LENGTH: usize = 12;
/// Identifies this application in the local-password key derivation, kept
/// as the same conceptual salt the Java version used
/// (`Preferences.userNodeForPackage(Scarlet.class).absolutePath()`) even
/// though this store's file format isn't interop-compatible with Java's —
/// see the module docs.
const IDENTITY_SALT: &str = "/net/sybyline/scarlet";
const FALLBACK_PREFIX: &str = "plain:";
const STORE_FILENAME: &str = "secure-prefs.json";
/// A second copy of the store, always written with it. It never lags
/// behind, so a login removed from one is gone from both.
const STORE_COPY_FILENAME: &str = "secure-prefs.copy.json";

fn b64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
fn b64_decode(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}

/// SHA-256 hex digest, matching `EncryptedPrefs.hash(String)`. Used to turn
/// a plaintext setting name into the key stored on disk.
fn hash_key(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn derive_key(password: &[u8], salt: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password, salt.as_bytes(), KEYGEN_ITERATIONS, &mut out);
    out
}

fn encrypt(key: &[u8; 32], value: &str) -> String {
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let mut iv = [0u8; IV_LENGTH];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let nonce = Nonce::from_slice(&iv);
    // AES-256-GCM with a fresh random 96-bit nonce cannot fail to encrypt.
    let ciphertext = cipher.encrypt(nonce, value.as_bytes()).expect("AES-GCM encryption is infallible for valid inputs");
    let mut combined = Vec::with_capacity(iv.len() + ciphertext.len());
    combined.extend_from_slice(&iv);
    combined.extend_from_slice(&ciphertext);
    b64_encode(&combined)
}

fn decrypt(key: &[u8; 32], combined_b64: &str) -> Option<String> {
    let combined = b64_decode(combined_b64)?;
    if combined.len() < IV_LENGTH {
        return None;
    }
    let (iv, ciphertext) = combined.split_at(IV_LENGTH);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let plaintext = cipher.decrypt(Nonce::from_slice(iv), ciphertext).ok()?;
    String::from_utf8(plaintext).ok()
}

fn timestamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect()
}

pub struct EncryptedPrefs {
    data_dir: PathBuf,
    store: Mutex<HashMap<String, String>>,
    key_cache: Mutex<HashMap<String, [u8; 32]>>,
    local_password: Vec<u8>,
    /// Set when the key could not be had (see [`crate::key_storage`]). The
    /// store on disk was never opened, holds nothing here, and is never
    /// written: saving anything would replace the real one.
    locked: Option<String>,
    /// What the user should be told about a store found damaged on opening.
    damage_notice: Option<String>,
}

impl EncryptedPrefs {
    /// Opens (or initializes) the encrypted store rooted at `data_dir`,
    /// deriving everything from `global_password` (see
    /// `Celeste::resolve_global_password` for how that's normally
    /// sourced: `CELESTE_GLOBAL_PW` (or legacy `SCARLET_GLOBAL_PW`), then a
    /// per-install random key file, matching the Java fallback chain).
    pub fn open(data_dir: &Path, global_password: &str) -> Self {
        // Files written by earlier versions were readable by every account
        // on the machine; close them up before anything else happens.
        restrict_to_owner(&store_path(data_dir));
        restrict_to_owner(&copy_path(data_dir));
        let (mut store, damage_notice) = match load_store(&store_path(data_dir)) {
            Loaded::Store(store) => {
                // A folder from before the copy existed, or one whose last
                // save was cut short between the two.
                if !matches!(load_store(&copy_path(data_dir)), Loaded::Store(copy) if copy == store) {
                    save_file(&copy_path(data_dir), &store);
                }
                (store, None)
            }
            Loaded::Missing => (HashMap::new(), None),
            Loaded::Damaged(bytes) => recover_damaged(data_dir, &bytes),
            // Not the same as empty: carrying on would save over logins
            // that are most likely still fine.
            Loaded::Unreadable(error) => {
                let reason = format!(
                    "Celeste could not read your saved logins in {}: {error}. Nothing has been changed.",
                    store_path(data_dir).display()
                );
                tracing::error!("{reason}");
                return Self::locked(data_dir, reason);
            }
        };
        let master_key = hash_key(&format!("local-password:{IDENTITY_SALT}"));
        let init_key = derive_key(global_password.as_bytes(), IDENTITY_SALT);

        let local_password = match store.get(&master_key).and_then(|blob| decrypt(&init_key, blob)) {
            Some(existing) => existing.into_bytes(),
            None => {
                if store.contains_key(&master_key) {
                    // A record exists but didn't decrypt: never destroy it
                    // silently. Snapshot everything, quarantine the bad
                    // record, then reseed so the store keeps working.
                    tracing::error!(
                        "secure store: local-password record exists but could not be decrypted; \
                         quarantining and reseeding. Existing secrets will need to be re-entered."
                    );
                    snapshot(data_dir, &store);
                    if let Some(bad) = store.get(&master_key) {
                        quarantine(data_dir, "localpw", bad);
                    }
                }
                let mut seed = [0u8; 32];
                rand::rngs::OsRng.fill_bytes(&mut seed);
                let local_password = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(seed);
                store.insert(master_key, encrypt(&init_key, &local_password));
                save_store(data_dir, &store);
                local_password.into_bytes()
            }
        };

        EncryptedPrefs {
            data_dir: data_dir.to_path_buf(),
            store: Mutex::new(store),
            key_cache: Mutex::new(HashMap::new()),
            local_password,
            locked: None,
            damage_notice,
        }
    }

    /// A store that could not be unlocked. It reads as empty and refuses
    /// every write, so the real store on disk is left exactly as it was.
    pub fn locked(data_dir: &Path, reason: String) -> Self {
        EncryptedPrefs {
            data_dir: data_dir.to_path_buf(),
            store: Mutex::new(HashMap::new()),
            key_cache: Mutex::new(HashMap::new()),
            local_password: Vec::new(),
            locked: Some(reason),
            damage_notice: None,
        }
    }

    /// Why the store could not be unlocked, if it couldn't.
    pub fn locked_reason(&self) -> Option<&str> {
        self.locked.as_deref()
    }

    /// What to tell the user when the store was found damaged on opening.
    pub fn damage_notice(&self) -> Option<&str> {
        self.damage_notice.as_deref()
    }

    fn refuse_while_locked(&self) -> bool {
        if self.locked.is_some() {
            tracing::error!("secure store: not saving, because the store is locked and saving would replace it");
        }
        self.locked.is_some()
    }

    fn get_or_derive(&self, salt: &str) -> [u8; 32] {
        let mut cache = self.key_cache.lock().unwrap_or_else(|e| e.into_inner());
        *cache.entry(salt.to_string()).or_insert_with(|| derive_key(&self.local_password, salt))
    }

    pub fn put(&self, key: &str, value: Option<&str>) {
        if self.refuse_while_locked() {
            return;
        }
        let Some(value) = value else {
            self.remove(key);
            return;
        };
        let bk = hash_key(key);
        let encrypted = encrypt(&self.get_or_derive(key), value);
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        store.remove(&format!("{FALLBACK_PREFIX}{bk}"));
        store.insert(bk, encrypted);
        save_store(&self.data_dir, &store);
    }

    pub fn get(&self, key: &str) -> Option<String> {
        let bk = hash_key(key);
        let blob = {
            let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.get(&bk).cloned()
        }?;
        let decrypted = decrypt(&self.get_or_derive(key), &blob);
        if decrypted.is_none() {
            tracing::warn!(
                "secure store: entry `{}` is unreadable (failed AEAD integrity check); \
                 the corrupt bytes were quarantined for manual recovery and None was returned.",
                bk
            );
            quarantine(&self.data_dir, &bk, &blob);
        }
        decrypted
    }

    pub fn remove(&self, key: &str) {
        if self.refuse_while_locked() {
            return;
        }
        let bk = hash_key(key);
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        store.remove(&bk);
        save_store(&self.data_dir, &store);
    }

    pub fn contains(&self, key: &str) -> bool {
        let bk = hash_key(key);
        self.store.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&bk)
    }
}

fn store_path(data_dir: &Path) -> PathBuf {
    data_dir.join(STORE_FILENAME)
}

fn copy_path(data_dir: &Path) -> PathBuf {
    data_dir.join(STORE_COPY_FILENAME)
}

enum Loaded {
    Store(HashMap<String, String>),
    Missing,
    /// Read, but not a store: cut short, emptied or scrambled.
    Damaged(Vec<u8>),
    /// There, but the system would not give it up.
    Unreadable(std::io::Error),
}

fn load_store(path: &Path) -> Loaded {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(store) => Loaded::Store(store),
            Err(_) => Loaded::Damaged(bytes),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Loaded::Missing,
        Err(error) => Loaded::Unreadable(error),
    }
}

/// Keeps the damaged store under another name and carries on from the
/// copy, or from nothing when that is no good either.
fn recover_damaged(data_dir: &Path, bytes: &[u8]) -> (HashMap<String, String>, Option<String>) {
    let aside = data_dir.join(format!("secure-prefs.unreadable-{}.json", timestamp()));
    let kept = match write_private(&aside, bytes) {
        Ok(()) => format!("The damaged file was kept as {}.", aside.display()),
        Err(error) => format!("The damaged file could not be kept ({error})."),
    };
    let (store, notice) = match load_store(&copy_path(data_dir)) {
        Loaded::Store(store) => {
            save_file(&store_path(data_dir), &store);
            (store, format!("The file holding your saved logins was damaged, so Celeste restored them from its own copy. {kept}"))
        }
        _ => (
            HashMap::new(),
            format!("The file holding your saved logins is damaged and there is no good copy, so you will need to enter your VRChat login and Discord token again. {kept}"),
        ),
    };
    tracing::error!("{notice}");
    (store, Some(notice))
}

fn save_store(data_dir: &Path, store: &HashMap<String, String>) {
    save_file(&store_path(data_dir), store);
    save_file(&copy_path(data_dir), store);
}

fn save_file(path: &Path, store: &HashMap<String, String>) {
    // Written beside it and renamed into place, so a crash part-way leaves
    // the previous file whole.
    let save = || -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(store).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        let result = write_private(&tmp, json.as_bytes()).and_then(|()| std::fs::rename(&tmp, path));
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    };
    if let Err(error) = save() {
        tracing::error!(
            "Your saved logins could NOT be saved to {}: {error}. A login entered just now will be asked for again next time",
            path.display()
        );
    }
}

fn snapshot(data_dir: &Path, store: &HashMap<String, String>) {
    let path = data_dir.join(format!("secure-prefs.snapshot-{}.json", timestamp()));
    if let Ok(json) = serde_json::to_string_pretty(store) {
        if write_private(&path, json.as_bytes()).is_ok() {
            tracing::warn!("secure store: wrote snapshot to {}", path.display());
        }
    }
}

fn quarantine(data_dir: &Path, name: &str, blob: &str) {
    let path = data_dir.join(format!("secure-prefs.quarantine-{}-{}.b64", timestamp(), safe_name(name)));
    if write_private(&path, blob.as_bytes()).is_ok() {
        tracing::warn!("secure store: quarantined unreadable record to {}", path.display());
    }
}

/// Writes a file only this user account can read.
///
/// The encrypted store and the key that opens it sit side by side in the
/// data folder, so anyone who can read both can decrypt the saved VRChat
/// login and Discord token. Both used to be written with default
/// permissions, which on Linux and macOS usually means readable by every
/// account on the machine. On Windows a data folder inside the user profile
/// is already private to that user; one elsewhere (`C:\Celeste`, say)
/// inherits permissions that let other accounts read it, so there the
/// files get an access list naming only the current account.
pub(crate) fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        // `mode` only applies when the file is created; an existing file
        // keeps whatever it had, so tighten that too.
        restrict_to_owner(path);
        std::io::Write::write_all(&mut file, contents)?;
        file.sync_all()
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, contents)?;
        restrict_to_owner(path);
        Ok(())
    }
}

/// Makes an existing file readable and writable by its owner only. Does
/// nothing when the file is missing, and nothing on Windows.
pub(crate) fn restrict_to_owner(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.permissions().mode() & 0o077 != 0 {
                if let Err(error) =
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                {
                    tracing::warn!(%error, path = %path.display(), "Could not make a private file owner-only");
                }
            }
        }
    }
    #[cfg(windows)]
    if std::fs::metadata(path).is_ok() && !windows_acl::inside_user_profile(path) {
        if let Err(error) = windows_acl::owner_only(path) {
            tracing::warn!(%error, path = %path.display(), "Could not make a private file owner-only");
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = path;
}

#[cfg(windows)]
mod windows_acl {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::Authorization::{SetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        AddAccessAllowedAce, GetLengthSid, GetTokenInformation, InitializeAcl, TokenUser, ACCESS_ALLOWED_ACE, ACL,
        ACL_REVISION, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// Every right on a file (`FILE_ALL_ACCESS`).
    const FILE_ALL_ACCESS: u32 = 0x001F_01FF;

    /// Whether `path` is inside the current user's profile folder, which
    /// Windows already keeps private to that user.
    pub(super) fn inside_user_profile(path: &Path) -> bool {
        let Some(profile) = std::env::var_os("USERPROFILE") else { return false };
        match (std::fs::canonicalize(profile), std::fs::canonicalize(path)) {
            (Ok(profile), Ok(path)) => path.starts_with(profile),
            _ => false,
        }
    }

    /// Replaces the file's access list with one entry: full control for the
    /// account Celeste runs as. Inherited entries are cut off, so the
    /// folder's permissions no longer reach it.
    pub(super) fn owner_only(path: &Path) -> std::io::Result<()> {
        // SAFETY: plain Win32 calls. Every buffer is sized from what Windows
        // reports and outlives the calls that read it, the token handle is
        // closed on every path, and the SID pointer points into `token_user`,
        // which lives until the end of the function.
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut needed = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
            // u64 storage keeps the buffer aligned for TOKEN_USER.
            let mut token_user = vec![0u64; (needed as usize).div_ceil(8).max(1)];
            let read = GetTokenInformation(
                token,
                TokenUser,
                token_user.as_mut_ptr().cast(),
                (token_user.len() * 8) as u32,
                &mut needed,
            );
            CloseHandle(token);
            if read == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let sid = (*(token_user.as_ptr() as *const TOKEN_USER)).User.Sid;

            let acl_size = std::mem::size_of::<ACL>() + std::mem::size_of::<ACCESS_ALLOWED_ACE>()
                - std::mem::size_of::<u32>()
                + GetLengthSid(sid) as usize;
            let mut acl_buffer = vec![0u64; acl_size.div_ceil(8)];
            let acl = acl_buffer.as_mut_ptr() as *mut ACL;
            if InitializeAcl(acl, (acl_buffer.len() * 8) as u32, ACL_REVISION) == 0
                || AddAccessAllowedAce(acl, ACL_REVISION, FILE_ALL_ACCESS, sid) == 0
            {
                return Err(std::io::Error::last_os_error());
            }

            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            let status = SetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl,
                std::ptr::null(),
            );
            if status != 0 {
                return Err(std::io::Error::from_raw_os_error(status as i32));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_store_never_touches_the_real_one() {
        let dir = tempfile::tempdir().unwrap();
        let real = EncryptedPrefs::open(dir.path(), "the-right-key");
        real.put("discord.token", Some("super-secret-token"));
        let before = std::fs::read_to_string(store_path(dir.path())).unwrap();

        let locked = EncryptedPrefs::locked(dir.path(), "keyring locked".into());
        assert_eq!(locked.get("discord.token"), None);
        locked.put("discord.token", Some("replacement"));
        locked.remove("discord.token");
        assert_eq!(std::fs::read_to_string(store_path(dir.path())).unwrap(), before);
        assert_eq!(EncryptedPrefs::open(dir.path(), "the-right-key").get("discord.token").as_deref(), Some("super-secret-token"));
    }

    #[test]
    fn a_damaged_store_is_restored_from_its_copy() {
        for damage in ["", "{\"half", "null"] {
            let dir = tempfile::tempdir().unwrap();
            EncryptedPrefs::open(dir.path(), "pw").put("discord.token", Some("secret"));
            std::fs::write(store_path(dir.path()), damage).unwrap();
            let reopened = EncryptedPrefs::open(dir.path(), "pw");
            assert_eq!(reopened.get("discord.token").as_deref(), Some("secret"), "{damage:?}");
            assert!(reopened.damage_notice().unwrap().contains("restored"));
            assert!(EncryptedPrefs::open(dir.path(), "pw").damage_notice().is_none(), "repaired for good");
        }
    }

    #[test]
    fn a_damaged_store_with_no_copy_is_kept_aside_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(store_path(dir.path()), "not a store").unwrap();
        let prefs = EncryptedPrefs::open(dir.path(), "pw");
        assert!(prefs.damage_notice().unwrap().contains("enter your VRChat login"));
        let kept = std::fs::read_dir(dir.path()).unwrap().flatten()
            .find(|entry| entry.file_name().to_string_lossy().contains("unreadable")).unwrap();
        assert_eq!(std::fs::read_to_string(kept.path()).unwrap(), "not a store");
    }

    #[test]
    fn a_store_that_cannot_be_read_is_locked_rather_than_replaced() {
        let dir = tempfile::tempdir().unwrap();
        // Reading a folder fails without being "not found".
        std::fs::create_dir(store_path(dir.path())).unwrap();
        let prefs = EncryptedPrefs::open(dir.path(), "pw");
        assert!(prefs.locked_reason().is_some());
        prefs.put("k", Some("v"));
        assert!(store_path(dir.path()).is_dir());
        assert!(!copy_path(dir.path()).exists());
    }

    #[test]
    fn a_removed_login_is_gone_from_the_copy_too() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = EncryptedPrefs::open(dir.path(), "pw");
        prefs.put("k", Some("v"));
        prefs.remove("k");
        std::fs::write(store_path(dir.path()), "").unwrap();
        assert_eq!(EncryptedPrefs::open(dir.path(), "pw").get("k"), None);
    }

    #[cfg(unix)]
    #[test]
    fn saved_secrets_are_readable_only_by_their_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = store_path(dir.path());
        // A store left behind by an older version, readable by everyone.
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let prefs = EncryptedPrefs::open(dir.path(), "test-global-password");
        prefs.put("discord.token", Some("super-secret-token"));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let key_dir = tempfile::tempdir().unwrap();
        // An override in the environment means no key file is written.
        if std::env::var_os("CELESTE_GLOBAL_PW").is_none() && std::env::var_os("SCARLET_GLOBAL_PW").is_none() {
            let _ = crate::settings::resolve_global_password(key_dir.path());
            let key = key_dir.path().join("global-prefs.key");
            let mode = std::fs::metadata(&key).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn round_trips_a_secret() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = EncryptedPrefs::open(dir.path(), "test-global-password");
        prefs.put("discord.token", Some("super-secret-token"));
        assert_eq!(prefs.get("discord.token").as_deref(), Some("super-secret-token"));
        assert!(prefs.contains("discord.token"));
    }

    #[test]
    fn survives_reopening_with_the_same_password() {
        let dir = tempfile::tempdir().unwrap();
        {
            let prefs = EncryptedPrefs::open(dir.path(), "pw");
            prefs.put("vrc:username", Some("someone@example.com"));
        }
        let prefs2 = EncryptedPrefs::open(dir.path(), "pw");
        assert_eq!(prefs2.get("vrc:username").as_deref(), Some("someone@example.com"));
    }

    #[test]
    fn remove_clears_the_value() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = EncryptedPrefs::open(dir.path(), "pw");
        prefs.put("k", Some("v"));
        prefs.remove("k");
        assert!(!prefs.contains("k"));
        assert_eq!(prefs.get("k"), None);
    }

    #[test]
    fn the_store_file_never_contains_the_plaintext_value() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = EncryptedPrefs::open(dir.path(), "pw");
        prefs.put("discord.token", Some("hunter2-super-secret"));
        let raw = std::fs::read_to_string(dir.path().join("secure-prefs.json")).unwrap();
        assert!(!raw.contains("hunter2-super-secret"));
    }

    #[test]
    fn wrong_global_password_cannot_read_existing_secrets() {
        let dir = tempfile::tempdir().unwrap();
        {
            let prefs = EncryptedPrefs::open(dir.path(), "correct-password");
            prefs.put("k", Some("secret-value"));
        }
        // A different password derives a different local password, which
        // fails to decrypt the master-key record, triggering reseed --
        // meaning the old secret becomes unreadable (expected: we don't
        // have the key), not silently returned.
        let prefs2 = EncryptedPrefs::open(dir.path(), "wrong-password");
        assert_ne!(prefs2.get("k").as_deref(), Some("secret-value"));
    }
}
