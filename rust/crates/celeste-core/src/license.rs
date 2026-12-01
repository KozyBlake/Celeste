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

const ACCEPTANCE_FILE: &str = "license-acceptance.json";
const LICENSE_COPY: &str = "LICENSE.txt";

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
/// on the machine and not only behind a link. Only written when missing or
/// out of date.
pub fn save_license_copy(data_dir: &Path) -> std::io::Result<PathBuf> {
    let path = data_dir.join(LICENSE_COPY);
    if std::fs::read_to_string(&path).ok().as_deref() != Some(LICENSE_TEXT) {
        crate::file_backups::write_keep(&path, LICENSE_TEXT, 0)?;
    }
    Ok(path)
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
        .map(|path| format!("\nA copy is saved at:\n{}\n", path.display()))
        .unwrap_or_default();
    format!(
        "Celeste is licensed under the PolyForm Shield License 1.0.0. You need to \
         agree to it to use Celeste.\n\
         \n\
         In short (the licence itself is what counts):\n\
         \u{2022} You may use, change and share Celeste for any purpose, including in \
         a business, except to provide a product that competes with Celeste.\n\
         \u{2022} If you share Celeste, include these terms (or their address) and the \
         \"Required Notice\" lines.\n\
         \u{2022} Celeste comes as is, without any warranty, and the author is not \
         liable for damages.\n\
         \n\
         Full licence:\n{url}\n{saved}\
         \n\
         About antivirus warnings: ClamAV flags Celeste's Windows builds as \
         \"Win.Trojan.ChaosBotDLL\". That is a false detection. Celeste is a Rust \
         program with a built-in Discord bot that uses Windows' speech engine through \
         PowerShell, the same broad shape as that malware, and the detection has been \
         reported. Celeste's source and builds are public at {repo}.\n\
         \n\
         Choose \"I agree\" to continue, or \"I don't agree\" to close Celeste.",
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
