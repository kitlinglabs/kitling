//! Silent repair of Library files that went missing from disk.
//!
//! An OS cleaner can empty a Library kept under a temporary folder: every file goes, folders
//! stay, and `SQLite` still records each Resource's manifest. A tracked harness copy whose files
//! match that manifest byte for byte restores the missing canonical files and the head
//! revision's missing files. A copy that differs is never used here; it is the user's.
//! Present files are never replaced.

use super::revisions::{
    ensure_revision_directory_tree, revision_confined_destination, sync_revision_directory,
    verify_pinned_revision, write_revision_file,
};
use super::{LibraryError, LibraryStore, resource_authority, sqlite_error};
use crate::authoring::{CANONICAL_DIR, RESOURCES_DIR};
use crate::{CanonicalFileExpectation, VerifiedCanonicalFile, verify_canonical_files};
use domain::{
    identifiers::RevisionId,
    resource::{Resource, ResourceFile},
    revision::ResourceRevision,
};
use rusqlite::{OptionalExtension as _, params};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

impl LibraryStore {
    /// Reports whether any canonical file of `resource`, or any file of its head revision, is
    /// absent from disk.
    ///
    /// Only stats files, so it is cheap enough to run for every Resource on a full scan.
    ///
    /// # Errors
    ///
    /// Returns a storage, validation, or filesystem error other than a missing file.
    pub fn resource_files_missing(&self, resource: &Resource) -> Result<bool, LibraryError> {
        if !missing_files(&self.canonical_root(resource), &resource.files)?.is_empty() {
            return Ok(true);
        }
        let Some(revision) = self.head_revision_with_content(resource)? else {
            return Ok(false);
        };
        let root =
            self.revision_files_root(resource.id.as_str(), revision.revision_id().as_str())?;
        Ok(!missing_files(&root, &revision.files)?.is_empty())
    }

    /// Restores the missing canonical files of `resource`, and its head revision's missing files,
    /// from the first tracked source folder whose files match the manifest exactly.
    ///
    /// Nothing is written when no source matches or a present file disagrees with its manifest.
    /// The caller holds the library write session.
    ///
    /// # Errors
    ///
    /// Returns a storage, validation, or filesystem error, or a verification error when the
    /// restored files still do not match their manifest.
    pub fn restore_missing_files(&self, resource: &Resource) -> Result<(), LibraryError> {
        let canonical_root = self.canonical_root(resource);
        let canonical_missing = missing_files(&canonical_root, &resource.files)?;
        let revision = self
            .head_revision_with_content(resource)?
            .map(|revision| {
                self.revision_files_root(resource.id.as_str(), revision.revision_id().as_str())
                    .map(|root| (revision, root))
            })
            .transpose()?;
        let revision_missing = match &revision {
            Some((revision, root)) => missing_files(root, &revision.files)?,
            None => Vec::new(),
        };
        if canonical_missing.is_empty() && revision_missing.is_empty() {
            return Ok(());
        }
        let present_match = present_files_match(&canonical_root, resource, &resource.files)
            && revision.as_ref().is_none_or(|(revision, root)| {
                present_files_match(root, resource, &revision.files)
            });
        if !present_match {
            tracing::info!(
                resource_id = %resource.id,
                "missing Library files left as they are: a present file disagrees with its manifest"
            );
            return Ok(());
        }
        let Some((source_id, verified)) = matching_source_files(resource) else {
            tracing::info!(
                resource_id = %resource.id,
                "missing Library files left as they are: no tracked copy matches the manifest"
            );
            return Ok(());
        };

        for file in &canonical_missing {
            let bytes = verified_bytes(&verified, file).ok_or_else(|| {
                LibraryError::Invalid(format!(
                    "resource {} canonical file {} has no verified source bytes",
                    resource.id, file.relative_path
                ))
            })?;
            restore_file(&self.data_root, &canonical_root, file, bytes)?;
        }
        if !canonical_missing.is_empty() {
            crate::load_resource_files(&self.data_root, resource)?;
        }
        // The head revision normally pins the same manifest; when the source did not verify the
        // bytes of every missing revision file, the revision is left as it is.
        let restore_revision = !revision_missing.is_empty()
            && revision_missing
                .iter()
                .all(|file| verified_bytes(&verified, file).is_some());
        if let Some((revision, root)) = revision.as_ref().filter(|_| restore_revision) {
            for file in &revision_missing {
                if let Some(bytes) = verified_bytes(&verified, file) {
                    restore_file(&self.data_root, root, file, bytes)?;
                }
            }
            verify_pinned_revision(&self.data_root, revision)?;
        }
        tracing::info!(
            resource_id = %resource.id,
            source_id = %source_id,
            canonical_files = canonical_missing.len(),
            revision_files = if restore_revision { revision_missing.len() } else { 0 },
            "restored missing Library files from a matching tracked copy"
        );
        Ok(())
    }

    fn canonical_root(&self, resource: &Resource) -> PathBuf {
        self.data_root
            .join(RESOURCES_DIR)
            .join(resource.id.as_str())
            .join(CANONICAL_DIR)
    }

    /// The selected head revision of `resource` when it pins local bytes, read without
    /// verifying them.
    fn head_revision_with_content(
        &self,
        resource: &Resource,
    ) -> Result<Option<ResourceRevision>, LibraryError> {
        let Some(revision_id) = self
            .connection
            .query_row(
                "SELECT revision_id FROM resource_heads WHERE resource_id = ?1",
                params![resource.id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| sqlite_error("read Resource head for file repair", source))?
        else {
            return Ok(None);
        };
        let revision_id = RevisionId::try_new(revision_id)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let revision = resource_authority::read_revision(self, &revision_id)?;
        Ok(revision.content_available.then_some(revision))
    }
}

/// The manifest files absent from `root`. A missing `root` leaves every file missing.
fn missing_files<'a>(
    root: &Path,
    files: &'a [ResourceFile],
) -> Result<Vec<&'a ResourceFile>, LibraryError> {
    let mut missing = Vec::new();
    for file in files {
        let path = revision_confined_destination(root, &file.relative_path)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing.push(file),
            Err(source) => return Err(LibraryError::Read { path, source }),
        }
    }
    Ok(missing)
}

/// Whether every manifest file still present under `root` has its recorded size and digest.
fn present_files_match(root: &Path, resource: &Resource, files: &[ResourceFile]) -> bool {
    let Ok(missing) = missing_files(root, files) else {
        return false;
    };
    let present = files
        .iter()
        .filter(|file| !missing.contains(file))
        .map(expectation)
        .collect::<Vec<_>>();
    present.is_empty() || verify_canonical_files(root, resource.id.as_str(), &present).is_ok()
}

/// The first tracked source folder holding every manifest file of `resource` with its recorded
/// size and digest, confined to that folder: its id, and each manifest entry with its bytes.
fn matching_source_files(
    resource: &Resource,
) -> Option<(&str, Vec<(&ResourceFile, VerifiedCanonicalFile)>)> {
    let expected = resource.files.iter().map(expectation).collect::<Vec<_>>();
    resource.sources.iter().find_map(|source| {
        let root = Path::new(&source.real_path);
        if !root.is_absolute() || !root.is_dir() {
            return None;
        }
        let verified = verify_canonical_files(root, resource.id.as_str(), &expected).ok()?;
        Some((
            source.id.as_str(),
            resource.files.iter().zip(verified).collect(),
        ))
    })
}

fn expectation(file: &ResourceFile) -> CanonicalFileExpectation<'_> {
    CanonicalFileExpectation {
        relative_path: &file.relative_path,
        digest: &file.digest,
        size: file.size,
    }
}

/// The verified bytes for `file`, when the manifest the source matched records the same path
/// with the same digest.
fn verified_bytes<'a>(
    verified: &'a [(&ResourceFile, VerifiedCanonicalFile)],
    file: &ResourceFile,
) -> Option<&'a [u8]> {
    verified
        .iter()
        .find(|(manifest, _)| {
            manifest.relative_path == file.relative_path && manifest.digest == file.digest
        })
        .map(|(_, verified)| verified.content.as_slice())
}

/// Writes one missing file under `root` without ever replacing a present one.
///
/// The bytes are written and synced to a hidden sibling, then hard-linked into place: the link
/// fails if a file appeared at the destination meanwhile, so nothing present is overwritten and
/// a crash never leaves a partial file at the destination.
fn restore_file(
    data_root: &Path,
    root: &Path,
    file: &ResourceFile,
    bytes: &[u8],
) -> Result<(), LibraryError> {
    let destination = revision_confined_destination(root, &file.relative_path)?;
    let parent = destination.parent().ok_or_else(|| {
        LibraryError::Invalid(format!(
            "restored file has no parent: {}",
            destination.display()
        ))
    })?;
    ensure_revision_directory_tree(parent, data_root)?;
    let stage = parent.join(format!(".restore.{}.tmp", Uuid::new_v4()));
    write_revision_file(&stage, bytes, file.executable)?;
    let linked = fs::hard_link(&stage, &destination).map_err(|source| LibraryError::Write {
        path: destination.clone(),
        source,
    });
    fs::remove_file(&stage).map_err(|source| LibraryError::Write {
        path: stage.clone(),
        source,
    })?;
    linked?;
    sync_revision_directory(parent)
}
