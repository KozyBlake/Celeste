//! Runtime-safe native dialogs.
//!
//! Celeste builds `rfd` with the XDG portal backend on Linux. That backend
//! is asynchronous and needs a Tokio reactor even when rfd's synchronous API
//! is called. Calling `FileDialog::pick_*` from egui's main thread therefore
//! panics inside zbus. Drive the async API in a small current-thread runtime
//! instead, and contain a backend panic so a broken portal cannot take down
//! the entire application.

use std::future::Future;
use std::path::{Path, PathBuf};

pub fn pick_folder(
    title: &str,
    directory: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
    if let Some(directory) = directory {
        dialog = dialog.set_directory(directory);
    }
    run(dialog.pick_folder()).map(|picked| picked.map(|folder| folder.path().to_path_buf()))
}

pub fn pick_archive(
    title: &str,
    directory: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title(title)
        .add_filter("Supported archives", celeste_core::legacy_archive::PICKER_EXTENSIONS)
        .add_filter("ZIP archives", &["zip"])
        .add_filter("7-Zip archives", &["7z"])
        .add_filter("TAR archives", &["tar", "tar.gz", "tgz", "tar.bz2", "tbz2", "tar.xz", "txz"]);
    if let Some(directory) = directory {
        dialog = dialog.set_directory(directory);
    }
    run(dialog.pick_file()).map(|picked| picked.map(|file| file.path().to_path_buf()))
}

/// Asks for an agreement with "I agree" / "I don't agree" buttons. Only
/// "I agree" counts as agreeing; closing the dialog does not.
pub fn agreement(title: &str, description: impl Into<String>) -> Result<bool, String> {
    platform_agreement(title, description.into())
}

const AGREE: &str = "I agree";
const DISAGREE: &str = "I don't agree";

// On Linux rfd draws this with zenity, with no way to set its width,
// so a page of text comes out as a narrow column taller than the
// screen, buttons off the bottom. With no zenity it answers "Cancel"
// without showing anything, which for an agreement would close Celeste
// on every launch unexplained. So Linux runs zenity itself, at a
// readable width, or KDE's kdialog where zenity is missing.
#[cfg(target_os = "linux")]
fn platform_agreement(title: &str, description: String) -> Result<bool, String> {
    let mut command = if on_path("zenity") {
        let mut command = std::process::Command::new("zenity");
        command.args([
            "--question",
            "--title",
            title,
            "--width=640",
            "--no-markup",
            "--icon=dialog-information",
            "--ok-label",
            AGREE,
            "--cancel-label",
            DISAGREE,
            "--text",
        ]);
        command
    } else if on_path("kdialog") {
        let mut command = std::process::Command::new("kdialog");
        command.args(["--title", title, "--yes-label", AGREE, "--no-label", DISAGREE, "--yesno"]);
        command
    } else {
        return Err("neither zenity nor kdialog is installed to show it".to_string());
    };
    // Both read their arguments in the locale's encoding. In the plain
    // "C" locale zenity rejects the bullets outright, with a misleading
    // "This option is not available", which would read as declining.
    if !locale_is_utf8() {
        command.env("LC_ALL", "C.UTF-8");
    }
    let status = command
        .arg(&description)
        .status()
        .map_err(|error| format!("the dialog could not be started: {error}"))?;
    Ok(status.success())
}

#[cfg(not(target_os = "linux"))]
fn platform_agreement(title: &str, description: String) -> Result<bool, String> {
    let answer = message(
        title,
        description,
        rfd::MessageButtons::OkCancelCustom(AGREE.to_string(), DISAGREE.to_string()),
        rfd::MessageLevel::Info,
    )?;
    Ok(match answer {
        rfd::MessageDialogResult::Custom(label) => label == AGREE,
        // Some backends report a custom first button as plain Ok.
        rfd::MessageDialogResult::Ok | rfd::MessageDialogResult::Yes => true,
        _ => false,
    })
}

#[cfg(target_os = "linux")]
fn locale_is_utf8() -> bool {
    // The first of these that is set decides the character encoding.
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
        .is_some_and(|value| {
            let value = value.to_ascii_lowercase();
            value.contains("utf-8") || value.contains("utf8")
        })
}

#[cfg(target_os = "linux")]
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

pub fn message(
    title: &str,
    description: impl Into<String>,
    buttons: rfd::MessageButtons,
    level: rfd::MessageLevel,
) -> Result<rfd::MessageDialogResult, String> {
    let dialog = rfd::AsyncMessageDialog::new()
        .set_title(title)
        .set_description(description)
        .set_buttons(buttons)
        .set_level(level);
    run(dialog.show())
}

pub fn error_message(title: &str, description: impl Into<String>) -> Result<(), String> {
    message(
        title,
        description,
        rfd::MessageButtons::Ok,
        rfd::MessageLevel::Error,
    )
    .map(|_| ())
}

pub fn info_message(title: &str, description: impl Into<String>) -> Result<(), String> {
    message(
        title,
        description,
        rfd::MessageButtons::Ok,
        rfd::MessageLevel::Info,
    )
    .map(|_| ())
}

fn run<F, T>(future: F) -> Result<T, String>
where
    F: Future<Output = T>,
{
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("could not start the native-dialog runtime: {error}"))?;
        Ok::<T, String>(runtime.block_on(future))
    }))
    .map_err(|_| {
        "the operating system's native dialog service failed; Celeste stayed open".to_string()
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_runtime_drives_async_work() {
        assert_eq!(run(async { 42 }).unwrap(), 42);
    }

    #[test]
    fn dialog_runtime_contains_panics() {
        let result = run(async { panic!("simulated portal failure") });
        assert!(result.is_err());
    }
}
