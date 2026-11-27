//! Shared skills (`.zip`) opened for the Install sheet.
//!
//! Each zip is unpacked into its own private folder under
//! `<support>/cache/opened-archives/<id>` ([`harnesses::skill_archive`] enforces the rules), so
//! the Install sheet reads and installs it as a folder. The folder lives as long as its
//! [`OpenedArchive`]: the sheet drops it when it closes. Folders a crash or quit left behind are
//! swept when the next zip opens, once they are an hour old (younger ones may belong to another
//! running Kitling).

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use harnesses::bundle_entries::BundleLimits;
use harnesses::skill_archive::{SkillArchiveError, SkillArchiveRefusal, unpack_skill_archive};

/// How old a left-behind folder must be before it is swept.
const STALE_AFTER: Duration = Duration::from_hours(1);

/// The opened-archive folders under a Kitling support directory.
#[must_use]
pub fn archives_directory(support_directory: &Path) -> PathBuf {
    support_directory.join("cache").join("opened-archives")
}

/// One unpacked zip, removed from disk when dropped.
#[derive(Debug)]
pub struct OpenedArchive {
    archive: PathBuf,
    /// This open's own folder, removed whole.
    root: PathBuf,
    folder: PathBuf,
}

impl OpenedArchive {
    /// The zip it was unpacked from.
    #[must_use]
    pub fn archive(&self) -> &Path {
        &self.archive
    }

    /// The skill folder to read and install.
    #[must_use]
    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

impl Drop for OpenedArchive {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "an opened zip's folder could not be removed");
        }
    }
}

/// Why a zip could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum OpenArchiveError {
    /// The zip breaks a rule; the sheet says which.
    #[error(transparent)]
    Refused(SkillArchiveRefusal),
    /// It could not be read or unpacked.
    #[error("{0}")]
    Failed(String),
}

/// Unpacks the zip at `archive` into a new private folder under `directory`
/// ([`archives_directory`]), sweeping folders left behind first.
///
/// # Errors
///
/// [`OpenArchiveError::Refused`] for a zip that breaks a rule, [`OpenArchiveError::Failed`]
/// when it cannot be read or written. Nothing is left behind either way.
pub fn open_archive(directory: &Path, archive: &Path) -> Result<OpenedArchive, OpenArchiveError> {
    crate::private_fs::private_directory(directory, "opened zips")
        .map_err(|error| OpenArchiveError::Failed(error.to_string()))?;
    sweep_stale(directory, SystemTime::now());
    let root = directory.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&root).map_err(|error| OpenArchiveError::Failed(error.to_string()))?;
    let mut opened = OpenedArchive {
        archive: archive.to_path_buf(),
        folder: root.clone(),
        root,
    };
    match unpack_skill_archive(archive, &opened.root, BundleLimits::STANDARD) {
        Ok(folder) => {
            opened.folder = folder;
            Ok(opened)
        }
        Err(SkillArchiveError::Refused(refusal)) => Err(OpenArchiveError::Refused(refusal)),
        Err(SkillArchiveError::Harness(error)) => Err(OpenArchiveError::Failed(error.to_string())),
    }
}

/// Removes the folders under `directory` last changed more than [`STALE_AFTER`] before `now`.
fn sweep_stale(directory: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > STALE_AFTER);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip_with(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write as _;
        let mut zip =
            zip::ZipWriter::new(std::fs::File::create(path).unwrap_or_else(|e| panic!("{e}")));
        for (name, content) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap_or_else(|e| panic!("{e}"));
            zip.write_all(content).unwrap_or_else(|e| panic!("{e}"));
        }
        zip.finish().unwrap_or_else(|e| panic!("{e}"));
    }

    /// The folder lives while the open does; a refused zip leaves nothing behind.
    #[test]
    fn an_opened_zip_is_removed_when_dropped_and_a_refused_one_leaves_nothing() {
        let temp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let directory = archives_directory(temp.path());
        let archive = temp.path().join("Code Review.zip");
        zip_with(
            &archive,
            &[("code-review/SKILL.md", b"---\nname: Code Review\n---\n")],
        );
        let opened = open_archive(&directory, &archive).unwrap_or_else(|e| panic!("{e}"));
        assert!(opened.folder().join("SKILL.md").is_file());
        assert!(opened.folder().starts_with(&directory));
        drop(opened);
        assert_eq!(
            std::fs::read_dir(&directory).map(Iterator::count).ok(),
            Some(0)
        );

        let two = temp.path().join("Two.zip");
        zip_with(&two, &[("a/SKILL.md", b"a"), ("b/SKILL.md", b"b")]);
        let refused = open_archive(&directory, &two);
        assert!(
            matches!(
                refused,
                Err(OpenArchiveError::Refused(
                    SkillArchiveRefusal::SeveralFolders { count: 2 }
                ))
            ),
            "{refused:?}"
        );
        assert_eq!(
            std::fs::read_dir(&directory).map(Iterator::count).ok(),
            Some(0)
        );
    }

    /// Only folders older than an hour are swept.
    #[test]
    fn only_stale_folders_are_swept() {
        let temp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir(temp.path().join("left-behind")).unwrap_or_else(|e| panic!("{e}"));
        sweep_stale(temp.path(), SystemTime::now());
        assert!(temp.path().join("left-behind").is_dir());
        sweep_stale(
            temp.path(),
            SystemTime::now() + STALE_AFTER + Duration::from_secs(1),
        );
        assert!(!temp.path().join("left-behind").exists());
    }
}
