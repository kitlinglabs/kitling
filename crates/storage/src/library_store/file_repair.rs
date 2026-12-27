//! Silent repair of Library files that went missing from disk.
//!
//! Missing canonical files come back from the head revision's pinned files while those are whole.
//! An OS cleaner can also empty a Library kept under a temporary folder: every file goes, folders
//! stay, and `SQLite` still records each Resource's manifest. A tracked harness copy whose files
//! match that manifest byte for byte then restores the missing canonical files and the head
//! revision's missing files. A copy that differs is never used here; it is the user's.
//! Present files are never replaced.

use super::SqliteResultExt as _;
use super::revisions::{
    ensure_revision_directory_tree, revision_confined_destination, sync_revision_directory,
    verify_pinned_revision, write_revision_file,
};
use super::{LibraryError, LibraryStore};
use crate::authoring::{CANONICAL_DIR, RESOURCES_DIR};
use crate::{CanonicalFileExpectation, VerifiedCanonicalFile, verify_canonical_files};
use domain::{
    identifiers::RevisionId,
    resource::{Resource, ResourceFile},
    revision::ResourceRevision,
};
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};
use rusqlite::{OptionalExtension as _, params};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

impl LibraryStore {
    /// Reports whether any canonical file of `resource`, or any file of its head revision, is
    /// absent from disk.
    ///
    /// Only stats files, so it is cheap enough to run for every Resource on a full scan.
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

    /// `resource_id` with its current version's files read from that version's saved copy, for
    /// showing a Resource whose own files are damaged. `None` when the saved copy is not of
    /// what the Resource records; an error when it is damaged too.
    pub fn resource_with_pinned_files(
        &self,
        resource_id: &str,
    ) -> Result<Option<(Resource, CanonicalBundle, RevisionId)>, LibraryError> {
        let Some(mut resource) = self.resource_metadata(resource_id)? else {
            return Ok(None);
        };
        let Some(revision) = self.head_revision_with_content(&resource)? else {
            return Ok(None);
        };
        if revision.files != resource.files {
            return Ok(None);
        }
        let files = self
            .revision_file_bytes(&revision)?
            .into_iter()
            .map(|(file, content)| CanonicalBundleFile {
                relative_path: file.relative_path,
                content,
                executable: file.executable,
                media_type: file.media_type,
            })
            .collect::<Vec<_>>();
        let Some(entrypoint) = files
            .iter()
            .find(|file| file.relative_path == resource.entrypoint_path)
            .and_then(|file| String::from_utf8(file.content.clone()).ok())
        else {
            return Ok(None);
        };
        resource
            .hydrate_entrypoint_content(entrypoint)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let bundle = CanonicalBundle::from_verified_files(files)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        Ok(Some((resource, bundle, revision.revision_id().clone())))
    }

    /// Puts the current version's saved files over the canonical files of `resource` that are
    /// missing or changed. Returns whether any was. Only for the person's own choice: what a
    /// changed file held is gone. The caller holds the library write session.
    pub(crate) fn replace_damaged_files(&self, resource: &Resource) -> Result<bool, LibraryError> {
        let canonical_root = self.canonical_root(resource);
        let damaged = resource
            .files
            .iter()
            .filter(|file| {
                verify_canonical_files(&canonical_root, resource.id.as_str(), &[expectation(file)])
                    .is_err()
            })
            .collect::<Vec<_>>();
        if damaged.is_empty() {
            return Ok(false);
        }
        let Some((_, saved, _)) = self.resource_with_pinned_files(resource.id.as_str())? else {
            return Ok(false);
        };
        for file in &damaged {
            let Some(saved) = saved
                .files()
                .iter()
                .find(|saved| saved.relative_path == file.relative_path)
            else {
                return Ok(false);
            };
            let destination = revision_confined_destination(&canonical_root, &file.relative_path)?;
            write_beside(
                &self.data_root,
                &destination,
                file,
                &saved.content,
                |stage| fs::rename(stage, &destination),
            )?;
        }
        crate::load_resource_files(&self.data_root, resource)?;
        tracing::info!(
            resource_id = %resource.id,
            canonical_files = damaged.len(),
            "replaced damaged Library files with the current version's"
        );
        Ok(true)
    }

    /// Fills the missing canonical files of `resource` from its head revision's pinned files.
    /// Returns whether the bundle is whole again.
    ///
    /// Nothing is written when a present file disagrees with its manifest or the pinned files
    /// are not whole. The caller holds the library write session.
    pub(super) fn fill_from_pinned_head(&self, resource: &Resource) -> Result<bool, LibraryError> {
        let canonical_root = self.canonical_root(resource);
        let missing = missing_files(&canonical_root, &resource.files)?;
        if missing.is_empty() || !present_files_match(&canonical_root, resource, &resource.files) {
            return Ok(false);
        }
        let Some(revision) = self.head_revision_with_content(resource)? else {
            return Ok(false);
        };
        let Ok(pinned) = self.revision_file_bytes(&revision) else {
            return Ok(false);
        };
        let Some(found) = missing
            .into_iter()
            .map(|file| {
                pinned
                    .iter()
                    .find(|(pin, _)| {
                        pin.relative_path == file.relative_path && pin.digest == file.digest
                    })
                    .map(|(_, bytes)| (file, bytes))
            })
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(false);
        };
        for (file, bytes) in &found {
            restore_file(&self.data_root, &canonical_root, file, bytes)?;
        }
        crate::load_resource_files(&self.data_root, resource)?;
        tracing::info!(
            resource_id = %resource.id,
            canonical_files = found.len(),
            "restored missing Library files from the current version"
        );
        Ok(true)
    }

    /// Restores the missing canonical files of `resource` from its head revision's pinned files,
    /// or, when those are missing too, both from the first tracked source folder whose files
    /// match the manifest exactly.
    ///
    /// Nothing is written when no source matches or a present file disagrees with its manifest.
    /// The caller holds the library write session.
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
        if revision_missing.is_empty() && self.fill_from_pinned_head(resource)? {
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
            .context("read Resource head for file repair")?
        else {
            return Ok(None);
        };
        let revision_id = RevisionId::try_new(revision_id)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let revision = self.resource_revision(&revision_id)?;
        Ok(revision.content_available.then_some(revision))
    }
}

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
    write_beside(data_root, &destination, file, bytes, |stage| {
        let linked = fs::hard_link(stage, &destination);
        fs::remove_file(stage)?;
        linked
    })
}

/// Writes `bytes` to a synced hidden sibling of `destination`, which `place` then moves there.
fn write_beside(
    data_root: &Path,
    destination: &Path,
    file: &ResourceFile,
    bytes: &[u8],
    place: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), LibraryError> {
    let parent = destination.parent().ok_or_else(|| {
        LibraryError::Invalid(format!(
            "restored file has no parent: {}",
            destination.display()
        ))
    })?;
    ensure_revision_directory_tree(parent, data_root)?;
    let stage = parent.join(format!(".restore.{}.tmp", Uuid::new_v4()));
    write_revision_file(&stage, bytes, file.executable)?;
    place(&stage).map_err(|source| LibraryError::Write {
        path: destination.to_path_buf(),
        source,
    })?;
    sync_revision_directory(parent)
}
