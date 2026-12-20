//! The licence agreement every user accepts before Celeste starts.
//!
//! Celeste is licensed under PolyForm Shield 1.0.0, whose own terms say a
//! licence is only granted to someone who agrees to them. A licence file in
//! a repository nobody downloading a release ever opens does not make
//! anyone aware of that, so Celeste asks once, before any of it runs, and
//! closes if the answer is no.
//!
//! The acceptance is recorded in the data folder against the licence's
//! identifier, not against a Celeste version. Updating Celeste does not ask
//! again; changing the licence (and so [`LICENSE_ID`]) does, for everyone,
//! including people who accepted the old one.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The licence in force. Change this whenever the licence changes, so
/// everyone is asked to accept the new terms.
pub const LICENSE_ID: &str = "PolyForm-Shield-1.0.0";

/// The licence's full text, as shipped in the repository.
pub const LICENSE_TEXT: &str = include_str!("../../../../LICENSE");

/// Scarlet's MIT copyright and licence notice. Celeste is a rewrite of
/// Scarlet, and the MIT Licence asks for this notice to be kept with every
/// copy, so it is built into the program as well as kept in the repository.
pub const SCARLET_MIT_TEXT: &str = include_str!("../../../../LICENSES/Scarlet-MIT.txt");

const ACCEPTANCE_FILE: &str = "license-acceptance.json";
const LICENSE_COPY: &str = "LICENSE.txt";
const SCARLET_MIT_COPY: &str = "Scarlet-MIT.txt";

/// What a headless start needs instead of a dialog.
pub const ACCEPT_FLAG: &str = "--accept-license";
pub const ACCEPT_ENV: &str = "CELESTE_ACCEPT_LICENSE";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Acceptance {
    license: String,
    accepted_at: chrono::DateTime<chrono::Utc>,
    celeste_version: String,
    /// "dialog" or "command line", for anyone working out later how it
    /// was given.
    how: String,
}

fn acceptance_path(data_dir: &Path) -> PathBuf {
    data_dir.join(ACCEPTANCE_FILE)
}

/// Whether the licence now in force has been accepted for this data folder.
pub fn accepted(data_dir: &Path) -> bool {
    std::fs::read_to_string(acceptance_path(data_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Acceptance>(&text).ok())
        .is_some_and(|acceptance| acceptance.license == LICENSE_ID)
}

/// Records that the licence now in force was accepted, and how.
pub fn record_acceptance(data_dir: &Path, how: &str) -> std::io::Result<()> {
    let acceptance = Acceptance {
        license: LICENSE_ID.to_string(),
        accepted_at: chrono::Utc::now(),
        celeste_version: crate::identity::VERSION.to_string(),
        how: how.to_string(),
    };
    let json = serde_json::to_string_pretty(&acceptance).map_err(std::io::Error::other)?;
    crate::file_backups::write_keep(&acceptance_path(data_dir), &json, 0)
}

/// Keeps a copy of the full licence in the data folder, so the terms are
/// on the machine and not only behind a link, with Scarlet's MIT notice
/// beside it. Each is only written when missing or out of date. Returns
/// the path of Celeste's own licence.
pub fn save_license_copy(data_dir: &Path) -> std::io::Result<PathBuf> {
    let path = data_dir.join(LICENSE_COPY);
    keep_copy(&path, LICENSE_TEXT)?;
    keep_copy(&data_dir.join(SCARLET_MIT_COPY), SCARLET_MIT_TEXT)?;
    Ok(path)
}

fn keep_copy(path: &Path, text: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(path).ok().as_deref() != Some(text) {
        crate::file_backups::write_keep(path, text, 0)?;
    }
    Ok(())
}

/// Whether this start was told on the command line or in the environment
/// that the licence is accepted -- the only way to accept it with no
/// screen to show a dialog on.
pub fn accepted_on_command_line(
    mut args: impl Iterator<Item = std::ffi::OsString>,
    env_value: Option<std::ffi::OsString>,
) -> bool {
    let flag = args.any(|arg| arg == ACCEPT_FLAG);
    let env = env_value.is_some_and(|value| {
        matches!(
            value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
            "1" | "yes" | "true"
        )
    });
    flag || env
}

/// What the agreement says, for the dialog and for a headless console.
///
/// A plain-language summary with the full terms one step away, not in
/// place of them: the summary is there so people actually read something,
/// and it says that the licence itself is what counts.
pub fn agreement_text(license_copy: Option<&Path>) -> String {
    let saved = license_copy
        .map(|path| format!("A copy is saved at {}\n", path.display()))
        .unwrap_or_default();
    format!(
        "Celeste is licensed under the PolyForm Shield License 1.0.0. To use \
         Celeste, you need to agree to it.\n\
         \n\
         In short (the licence itself is what counts):\n\
         \u{2022} Use, change and share Celeste for any purpose, including in a \
         business, except to make a product that competes with it.\n\
         \u{2022} When sharing it, include these terms and the \"Required Notice\" lines.\n\
         \u{2022} It comes as is, with no warranty.\n\
         \n\
         Celeste is a rewrite of Scarlet by Vinyarion of the Sybyline Network, \
         used under the MIT License. Scarlet's notice is kept with Celeste's \
         licence and shown under Help, Credits / About Celeste.\n\
         \n\
         Full licence: {url}\n\
         {saved}\
         \n\
         About antivirus warnings: ClamAV flags Celeste for Windows as \
         \"Win.Trojan.ChaosBotDLL\". This is a false detection, and it has been \
         reported. Celeste is a Rust program with a Discord bot that speaks through \
         Windows' speech engine using PowerShell, which looks broadly like that \
         malware. The source is public at {repo}.",
        url = crate::identity::LICENSE_URL,
        repo = "https://github.com/KozyBlake/Celeste",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn nothing_is_accepted_until_it_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!accepted(dir.path()));
        record_acceptance(dir.path(), "dialog").unwrap();
        assert!(accepted(dir.path()));
    }

    #[test]
    fn accepting_a_different_licence_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(ACCEPTANCE_FILE),
            r#"{"license":"PolyForm-Noncommercial-1.0.0","acceptedAt":"2026-10-01T00:00:00Z","celesteVersion":"0.10.0","how":"dialog"}"#,
        )
        .unwrap();
        assert!(!accepted(dir.path()), "a changed licence must be asked about again");
        std::fs::write(dir.path().join(ACCEPTANCE_FILE), "not json").unwrap();
        assert!(!accepted(dir.path()));
    }

    #[test]
    fn the_shipped_licence_is_the_one_being_accepted() {
        assert!(LICENSE_TEXT.contains("PolyForm Shield License 1.0.0"));
        assert!(LICENSE_TEXT.contains("Required Notice"));
        let dir = tempfile::tempdir().unwrap();
        let copy = save_license_copy(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(copy).unwrap(), LICENSE_TEXT);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(SCARLET_MIT_COPY)).unwrap(),
            SCARLET_MIT_TEXT
        );
    }

    #[test]
    fn scarlets_mit_notice_is_carried_whole() {
        assert!(SCARLET_MIT_TEXT.starts_with("MIT License"));
        assert!(SCARLET_MIT_TEXT.contains("Copyright (c) 2025 Sybyline Network"));
        assert!(SCARLET_MIT_TEXT.contains(
            "The above copyright notice and this permission notice shall be included in all"
        ));
        assert!(LICENSE_TEXT.contains("LICENSES/Scarlet-MIT.txt"));
        assert!(agreement_text(None).contains("MIT License"));
    }

    #[test]
    fn a_headless_start_accepts_only_when_told_to() {
        let none = || std::iter::empty::<OsString>();
        assert!(!accepted_on_command_line(none(), None));
        assert!(accepted_on_command_line([OsString::from(ACCEPT_FLAG)].into_iter(), None));
        assert!(accepted_on_command_line(none(), Some(OsString::from("yes"))));
        assert!(accepted_on_command_line(none(), Some(OsString::from("1"))));
        assert!(!accepted_on_command_line(none(), Some(OsString::from("no"))));
        assert!(!accepted_on_command_line([OsString::from("--accept")].into_iter(), None));
    }

    #[test]
    fn the_agreement_names_the_licence_and_the_false_detection() {
        let text = agreement_text(None);
        assert!(text.contains("PolyForm Shield License 1.0.0"));
        assert!(text.contains(crate::identity::LICENSE_URL));
        assert!(text.contains("Win.Trojan.ChaosBotDLL"));
        assert!(text.contains("false detection"));
    }
}
