//! Unpacks a Scarlet archive away from the window's thread.
//!
//! An archive can hold tens of thousands of files, and the window can't be
//! drawn while it is busy with one.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

pub struct ArchiveJob {
    archive: PathBuf,
    unpacked: Receiver<Result<PathBuf, String>>,
}

impl ArchiveJob {
    pub fn start(archive: PathBuf, data_dir: &Path) -> Self {
        let (sender, unpacked) = std::sync::mpsc::channel();
        let (source, data_dir) = (archive.clone(), data_dir.to_path_buf());
        std::thread::spawn(move || {
            let result = celeste_core::legacy_archive::prepare(&source, &data_dir)
                .map_err(|error| format!("Could not read {}: {error}", source.display()));
            if let Err(std::sync::mpsc::SendError(Ok(staged))) = sender.send(result) {
                // Nobody is waiting for it any more.
                celeste_core::legacy_archive::cleanup_staging(&staged, &data_dir);
            }
        });
        ArchiveJob { archive, unpacked }
    }

    /// The folder it was unpacked to and the archive it came from, once it
    /// is done.
    pub fn poll(&self) -> Option<Result<(PathBuf, PathBuf), String>> {
        match self.unpacked.try_recv() {
            Ok(result) => Some(result.map(|staged| (staged, self.archive.clone()))),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(format!("Reading {} stopped unexpectedly", self.archive.display()))),
        }
    }

    pub fn show(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Reading the archive. A large one can take a minute.");
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_archive_that_cannot_be_read_says_which() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("scarlet.zip");
        std::fs::write(&archive, "not a zip").unwrap();
        let job = ArchiveJob::start(archive.clone(), dir.path());
        let answer = loop {
            match job.poll() {
                Some(answer) => break answer,
                None => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        };
        assert!(answer.unwrap_err().contains(&archive.display().to_string()));
    }
}
