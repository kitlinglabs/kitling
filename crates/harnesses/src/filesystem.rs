// Child modules expose crate-internal helpers as `pub(crate)` so sibling Modules import them
// from their owning file; the nursery lint misreads those as redundant.
#![allow(clippy::redundant_pub_crate)]

use std::collections::HashSet;
use std::fs;
#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::catalog::TargetArtifactFile;
use crate::error::IoContext;
use crate::error::{HarnessError, Result};
use crate::fingerprint::{TargetArtifactEntry, TargetEntryKind, target_fingerprint};

pub(crate) mod artifact_files;
pub(crate) mod atomic_replace;
pub(crate) mod confinement;
pub(crate) mod inspection;
pub(crate) mod journal;

use artifact_files::{
    canonicalize_parent_preserving_leaf, reject_non_files, resolve_symlink_target,
};
use atomic_replace::{
    check_quarantined, quarantine_and_remove, quarantine_unflushed, remove_quarantined,
    restore_quarantine_if_unchanged,
};
use confinement::{
    confined_rename, confined_rename_unflushed, confined_unlink, metadata_if_present, sync_parent,
    validate_confined_absolute, validate_existing_ancestors, validate_root,
};
use inspection::{InspectBudget, collect_observed_directory, collect_observed_file, inspect_one};
#[cfg(doc)]
use journal::inspect_transaction;
use journal::{
    classify, invalid_journal, parse_journal, recover_layout, resolve_inspected_transaction,
};

/// Observed artifacts are read with the bundle limits, so anything Kitling delivers can be read
/// back.
const MAX_OBSERVED_ARTIFACT_FILES: usize = crate::bundle_entries::MAX_BUNDLE_FILES;
const MAX_OBSERVED_ARTIFACT_FILE_BYTES: u64 = crate::bundle_entries::MAX_BUNDLE_FILE_BYTES;
const MAX_OBSERVED_ARTIFACT_TOTAL_BYTES: u64 = crate::bundle_entries::MAX_BUNDLE_TOTAL_BYTES;
/// Bounds for install/remove inspection. Content is hashed in a stream, so these limit time and
/// descriptor use rather than memory.
const MAX_INSPECTED_ENTRIES: usize = 10_000;
const MAX_INSPECTED_DEPTH: usize = 64;
const MAX_INSPECTED_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_INSPECTED_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
const MAX_JOURNAL_BYTES: u64 = 64 * 1024;
const READ_CHUNK_BYTES: usize = 64 * 1024;

/// The physical representation of an observed target artifact.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObservedArtifactRepresentation {
    Regular,
    Symlink,
}

/// A bounded, read-only observation of the files at one target artifact path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedArtifact {
    pub representation: ObservedArtifactRepresentation,
    pub files: Vec<TargetArtifactFile>,
    pub entries: Vec<TargetArtifactEntry>,
}

/// Whether two paths name the same location: equal as written, or equal once both resolve.
#[must_use]
pub fn paths_equivalent(left: &Path, right: &Path) -> bool {
    left == right
        || match (left.canonicalize(), right.canonicalize()) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
}

/// Inspects without following links. The allowed root and every existing ancestor are validated.
///
/// # Errors
///
/// Returns an error for an invalid confinement root, an escaping path, or an I/O failure.
pub fn inspect_artifact(root: &Path, artifact_root: &Path) -> Result<Vec<TargetArtifactEntry>> {
    validate_existing_ancestors(root, artifact_root)?;
    let mut entries = Vec::new();
    inspect_one(
        root,
        artifact_root,
        &mut entries,
        &mut InspectBudget::default(),
        0,
    )?;
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

/// Reads a target artifact without mutating it or following links below the artifact root.
///
/// A final artifact-root symlink is allowed only when its resolved path matches the explicitly
/// supplied native source location. This keeps shared resources readable while preserving the
/// stricter install and removal rules enforced by [`validate_shape`] and [`ReviewedArtifact`].
///
/// # Errors
///
/// Returns an error for an unsafe ancestor, an untrusted symlink, nested links, special files, or
/// an observed artifact that exceeds the bounded read limits.
pub fn read_artifact(
    root: &Path,
    artifact_root: &Path,
    directory: bool,
    allowed_link_target: Option<&Path>,
) -> Result<Option<ObservedArtifact>> {
    validate_confined_absolute(root, artifact_root)?;
    let parent = artifact_root
        .parent()
        .ok_or_else(|| HarnessError::PathEscapesRoot {
            root: root.to_path_buf(),
            path: artifact_root.to_path_buf(),
        })?;
    if parent == root {
        validate_root(root)?;
    } else {
        validate_existing_ancestors(root, parent)?;
    }
    let Some(metadata) = metadata_if_present(artifact_root)? else {
        return Ok(None);
    };

    let representation = if metadata.file_type().is_symlink() {
        let Some(allowed_link_target) = allowed_link_target else {
            return Err(HarnessError::SymbolicLink(artifact_root.to_path_buf()));
        };
        let resolved = fs::canonicalize(artifact_root).at(artifact_root)?;
        let expected = fs::canonicalize(allowed_link_target).at(allowed_link_target)?;
        if resolved != expected {
            return Err(HarnessError::SymbolicLink(artifact_root.to_path_buf()));
        }
        ObservedArtifactRepresentation::Symlink
    } else {
        ObservedArtifactRepresentation::Regular
    };

    let followed = fs::metadata(artifact_root).at(artifact_root)?;
    if (directory && !followed.is_dir()) || (!directory && !followed.is_file()) {
        return Err(HarnessError::TargetShape(artifact_root.to_path_buf()));
    }

    let mut files = Vec::new();
    let mut entries = Vec::new();
    let mut total_bytes = 0_u64;
    if directory {
        collect_observed_directory(
            artifact_root,
            artifact_root,
            &mut files,
            &mut entries,
            &mut total_bytes,
        )?;
    } else {
        collect_observed_file(
            artifact_root,
            artifact_root,
            &mut files,
            &mut entries,
            &mut total_bytes,
        )?;
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    files.sort_by(|left, right| left.target_relative_path.cmp(&right.target_relative_path));
    if representation == ObservedArtifactRepresentation::Symlink {
        let resolved = fs::canonicalize(artifact_root).at(artifact_root)?;
        let expected = fs::canonicalize(
            allowed_link_target
                .ok_or_else(|| HarnessError::SymbolicLink(artifact_root.to_path_buf()))?,
        )
        .at(artifact_root)?;
        if resolved != expected {
            return Err(HarnessError::SymbolicLink(artifact_root.to_path_buf()));
        }
    }
    Ok(Some(ObservedArtifact {
        representation,
        files,
        entries,
    }))
}

/// A filesystem artifact reviewed for exact, confined removal.
///
/// The paths and byte fingerprints are captured by a planning operation. The removal operation
/// revalidates them immediately before quarantine and once more after the quarantine rename. The
/// fields are private so callers cannot construct a plan that bypasses the initial path checks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewedArtifact {
    root: PathBuf,
    artifact_root: PathBuf,
    expected: Vec<TargetArtifactEntry>,
}

impl ReviewedArtifact {
    /// Creates a reviewed artifact from an allowed root, artifact path, and exact file entries.
    ///
    /// # Errors
    ///
    /// Returns an error when the root or artifact path is unsafe, an entry escapes the artifact,
    /// entries are duplicated, or an entry is not a regular file.
    pub fn new(
        root: impl Into<PathBuf>,
        artifact_root: impl Into<PathBuf>,
        expected: Vec<TargetArtifactEntry>,
    ) -> Result<Self> {
        let root = root.into();
        let artifact_root = artifact_root.into();
        validate_confined_absolute(&root, &artifact_root)?;
        if expected.is_empty() {
            return Err(HarnessError::EmptyBundle);
        }
        let mut seen = HashSet::with_capacity(expected.len());
        for entry in &expected {
            match entry.kind {
                TargetEntryKind::File => {}
                TargetEntryKind::Symlink => {
                    return Err(HarnessError::SymbolicLink(PathBuf::from(&entry.path)));
                }
                TargetEntryKind::Special => {
                    return Err(HarnessError::SpecialFile(PathBuf::from(&entry.path)));
                }
            }
            let path = PathBuf::from(&entry.path);
            validate_confined_absolute(&root, &path)?;
            if !path.starts_with(&artifact_root) {
                return Err(HarnessError::ReceiptTargetMismatch);
            }
            if !seen.insert(path.clone()) {
                return Err(HarnessError::UnsafeRemoval(path));
            }
        }
        Ok(Self {
            root,
            artifact_root,
            expected,
        })
    }

    /// Returns the confinement root used for the reviewed artifact.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the exact artifact root to quarantine and remove.
    #[must_use]
    pub fn artifact_root(&self) -> &Path {
        &self.artifact_root
    }

    /// Returns the reviewed entries, including their expected byte fingerprints.
    #[must_use]
    pub fn expected_entries(&self) -> &[TargetArtifactEntry] {
        &self.expected
    }
}

fn first_unexpected_entry(
    artifact_root: &Path,
    current: &[TargetArtifactEntry],
    expected: &[TargetArtifactEntry],
) -> PathBuf {
    current
        .iter()
        .find(|entry| {
            !expected.iter().any(|reviewed| {
                reviewed.path == entry.path
                    && reviewed.digest == entry.digest
                    && reviewed.executable == entry.executable
                    && reviewed.kind == entry.kind
            })
        })
        .map_or_else(
            || artifact_root.to_path_buf(),
            |entry| PathBuf::from(&entry.path),
        )
}

/// Removes a previously reviewed artifact after exact revalidation and quarantine.
///
/// This is the common primitive for user-requested native deletion and receipt cleanup. It
/// rejects links and special files, verifies the complete target fingerprint before renaming,
/// reinspects the quarantined tree, and restores the original artifact if verification or removal
/// fails. An already-absent artifact is treated as a successful idempotent removal.
///
/// # Errors
///
/// Returns an error when confinement, fingerprints, target shape, or quarantine removal cannot be
/// verified. The original artifact is restored when the quarantine remains intact.
pub fn remove_reviewed_artifact(reviewed: &ReviewedArtifact) -> Result<()> {
    validate_confined_absolute(reviewed.root(), reviewed.artifact_root())?;
    if metadata_if_present(reviewed.artifact_root())?.is_none() {
        return Ok(());
    }
    let current = inspect_artifact(reviewed.root(), reviewed.artifact_root())?;
    reject_non_files(&current)?;
    if target_fingerprint(&current) != target_fingerprint(reviewed.expected_entries()) {
        return Err(HarnessError::UnsafeRemoval(first_unexpected_entry(
            reviewed.artifact_root(),
            &current,
            reviewed.expected_entries(),
        )));
    }
    quarantine_and_remove(
        reviewed.root(),
        reviewed.artifact_root(),
        reviewed.expected_entries(),
    )
}

/// A reviewed artifact moved aside under a quarantine name in its own folder, after its first
/// verification, with that folder not flushed yet ([`quarantine_reviewed_artifact`]).
///
/// A run of removals quarantines every artifact first, flushes each folder once
/// ([`flush_quarantines`]), and only then verifies each again and removes it: the order a lone
/// [`remove_reviewed_artifact`] keeps (the rename is durable before anything is unlinked), with
/// one flush per folder instead of one per artifact. A crash before the flush leaves each
/// artifact whole, under its own name or its quarantine name.
#[derive(Debug)]
#[must_use = "a quarantined artifact is removed once its folder is flushed, or restored"]
pub struct QuarantinedArtifact {
    /// The review and the quarantine name; `None` for an artifact already gone, with nothing
    /// to flush or remove.
    moved: Option<(ReviewedArtifact, PathBuf)>,
}

/// A [`QuarantinedArtifact`] whose folder was flushed, so its quarantine name is durable and it
/// can be verified again and removed.
#[derive(Debug)]
#[must_use = "a flushed quarantine is removed"]
pub struct FlushedQuarantine(QuarantinedArtifact);

/// A folder flush of [`flush_quarantines`] failed: the error, and every artifact as it was, so
/// each can go back ([`QuarantinedArtifact::restore`]).
#[derive(Debug)]
pub struct QuarantineFlushError {
    pub error: HarnessError,
    pub artifacts: Vec<QuarantinedArtifact>,
}

/// [`remove_reviewed_artifact`]'s first half for a run of removals.
///
/// The artifact is verified against its review and moved aside within its folder, unflushed. An
/// already-absent artifact is quarantined as nothing, as its removal is idempotent.
///
/// # Errors
///
/// Returns an error when confinement, fingerprints, target shape, or the rename cannot be
/// verified; the artifact is then where it was.
pub fn quarantine_reviewed_artifact(reviewed: ReviewedArtifact) -> Result<QuarantinedArtifact> {
    validate_confined_absolute(reviewed.root(), reviewed.artifact_root())?;
    if metadata_if_present(reviewed.artifact_root())?.is_none() {
        return Ok(QuarantinedArtifact::absent());
    }
    let current = inspect_artifact(reviewed.root(), reviewed.artifact_root())?;
    reject_non_files(&current)?;
    if target_fingerprint(&current) != target_fingerprint(reviewed.expected_entries()) {
        return Err(HarnessError::UnsafeRemoval(first_unexpected_entry(
            reviewed.artifact_root(),
            &current,
            reviewed.expected_entries(),
        )));
    }
    let quarantine = quarantine_unflushed(reviewed.root(), reviewed.artifact_root())?;
    Ok(QuarantinedArtifact {
        moved: Some((reviewed, quarantine)),
    })
}

impl QuarantinedArtifact {
    /// An artifact already gone: nothing to flush, remove, or restore.
    pub const fn absent() -> Self {
        Self { moved: None }
    }

    /// Puts the artifact back under its own name while it is still as reviewed (its folder
    /// flushed again by the rename).
    ///
    /// # Errors
    ///
    /// Returns an error when the quarantine changed, its name is taken, or the rename fails; the
    /// quarantine then stays for recovery to review.
    pub fn restore(self) -> Result<()> {
        match &self.moved {
            Some((reviewed, quarantine)) if metadata_if_present(quarantine)?.is_some() => {
                restore_quarantine_if_unchanged(
                    reviewed.root(),
                    quarantine,
                    reviewed.artifact_root(),
                    reviewed.expected_entries(),
                )
            }
            _ => Ok(()),
        }
    }
}

/// Flushes each folder holding one of `artifacts` once, so every quarantine rename in it is
/// durable before any quarantined artifact is removed. The artifacts come back in order.
///
/// # Errors
///
/// Returns the first flush that fails, with every artifact unflushed, so the caller can restore
/// them rather than remove what may not be durably aside.
pub fn flush_quarantines(
    artifacts: Vec<QuarantinedArtifact>,
) -> std::result::Result<Vec<FlushedQuarantine>, QuarantineFlushError> {
    let mut folders = HashSet::new();
    let flushed = artifacts
        .iter()
        .filter_map(|artifact| artifact.moved.as_ref())
        .filter(|(reviewed, quarantine)| folders.insert((reviewed.root(), quarantine.parent())))
        .try_for_each(|(reviewed, quarantine)| sync_parent(reviewed.root(), quarantine));
    match flushed {
        Ok(()) => Ok(artifacts.into_iter().map(FlushedQuarantine).collect()),
        Err(error) => Err(QuarantineFlushError { error, artifacts }),
    }
}

impl FlushedQuarantine {
    /// Verifies the quarantined artifact again, without removing it: it still holds exactly
    /// what was reviewed. An artifact already gone has nothing to verify.
    ///
    /// # Errors
    ///
    /// Returns an error when the quarantine no longer matches the review or cannot be read.
    pub fn check(&self) -> Result<()> {
        match &self.0.moved {
            Some((reviewed, quarantine)) => check_quarantined(
                quarantine,
                reviewed.artifact_root(),
                reviewed.expected_entries(),
            )
            .map(|_| ()),
            None => Ok(()),
        }
    }

    /// Verifies the quarantined artifact again and removes it; when anything fails and it is
    /// still as reviewed, it goes back under its own name.
    ///
    /// # Errors
    ///
    /// Returns an error when the quarantine no longer matches the review or cannot be removed.
    pub fn remove(self) -> Result<()> {
        let Some((reviewed, quarantine)) = self.0.moved else {
            return Ok(());
        };
        remove_quarantined(
            reviewed.root(),
            reviewed.artifact_root(),
            &quarantine,
            reviewed.expected_entries(),
        )
    }
}

impl From<FlushedQuarantine> for QuarantinedArtifact {
    fn from(flushed: FlushedQuarantine) -> Self {
        flushed.0
    }
}

/// [`put_back_quarantines`] could not prove every artifact back under its own name.
#[derive(Debug)]
pub struct PutBackError {
    /// The first rename or flush that failed.
    pub error: HarnessError,
    /// For each artifact, in order, whether it is durably back (or was never moved).
    pub back: Vec<bool>,
}

/// Starts putting each of `artifacts` back under its own name, renamed back unflushed.
///
/// Whatever a quarantine holds now goes back as it is (a copy changed after its rename is the
/// person's). [`RenamedBack::flush`] then flushes each folder once, so every artifact is durably
/// back before the caller records that nothing was removed.
pub fn rename_back(artifacts: Vec<QuarantinedArtifact>) -> RenamedBack {
    let mut error = None;
    let renamed = artifacts
        .iter()
        .map(|artifact| {
            let renamed = artifact
                .moved
                .as_ref()
                .map_or(Ok(()), |(reviewed, quarantine)| {
                    put_back_unflushed(reviewed, quarantine)
                });
            match renamed {
                Ok(()) => true,
                Err(failed) => {
                    error.get_or_insert(failed);
                    false
                }
            }
        })
        .collect();
    RenamedBack {
        artifacts,
        renamed,
        error,
    }
}

/// Quarantined artifacts renamed back under their own names, not flushed yet ([`rename_back`]).
#[derive(Debug)]
#[must_use = "artifacts renamed back are durable only once their folders are flushed"]
pub struct RenamedBack {
    artifacts: Vec<QuarantinedArtifact>,
    /// For each artifact, whether its rename back succeeded (or it was never moved).
    renamed: Vec<bool>,
    /// The first rename back that failed.
    error: Option<HarnessError>,
}

impl RenamedBack {
    /// Flushes each folder an artifact was renamed back into, once.
    ///
    /// # Errors
    ///
    /// Returns which artifacts are durably back when a rename back failed (its own name was
    /// taken, or its quarantine is gone) or a folder flush fails; the others stay in quarantine
    /// for recovery.
    pub fn flush(self) -> std::result::Result<(), PutBackError> {
        let Self {
            artifacts,
            mut renamed,
            mut error,
        } = self;
        let mut flushed = HashSet::new();
        let mut failed = Vec::new();
        for (root, quarantine) in artifacts
            .iter()
            .zip(&renamed)
            .filter(|(_, renamed)| **renamed)
            .filter_map(|(artifact, _)| artifact.moved_to())
        {
            if !flushed.insert((root, quarantine.parent())) {
                continue;
            }
            if let Err(flush) = sync_parent(root, quarantine) {
                failed.push((root, quarantine.parent()));
                error.get_or_insert(flush);
            }
        }
        // Nothing renamed back into a folder whose flush failed is proven back.
        for (artifact, renamed) in artifacts.iter().zip(&mut renamed) {
            if artifact
                .moved_to()
                .is_some_and(|(root, quarantine)| failed.contains(&(root, quarantine.parent())))
            {
                *renamed = false;
            }
        }
        error.map_or(Ok(()), |error| {
            Err(PutBackError {
                error,
                back: renamed,
            })
        })
    }
}

impl QuarantinedArtifact {
    /// The confinement root and the quarantine name it was moved to; `None` for an artifact
    /// already gone.
    fn moved_to(&self) -> Option<(&Path, &Path)> {
        self.moved
            .as_ref()
            .map(|(reviewed, quarantine)| (reviewed.root(), quarantine.as_path()))
    }
}

/// Renames `quarantine` back to the reviewed artifact's own name, unflushed. An artifact
/// already back (a failed removal restored it) needs nothing.
fn put_back_unflushed(reviewed: &ReviewedArtifact, quarantine: &Path) -> Result<()> {
    let own = metadata_if_present(reviewed.artifact_root())?;
    match (metadata_if_present(quarantine)?, own) {
        (Some(_), None) => {
            confined_rename_unflushed(reviewed.root(), quarantine, reviewed.artifact_root())
        }
        (None, Some(_)) => Ok(()),
        (Some(_) | None, _) => Err(HarnessError::UnsafeRemoval(quarantine.to_path_buf())),
    }
}

/// Removes one tracked symlink alias after verifying its link target.
///
/// The alias itself is removed as a directory entry; the target is never opened or traversed.
/// Quarantining the alias gives the target check a second observation and restores the alias if
/// the link changed or cleanup failed.
///
/// # Errors
///
/// Rejects unconfined paths, changed link targets, non-link entries, and filesystem failures.
pub fn remove_symlink_alias(root: &Path, alias: &Path, expected_target: &Path) -> Result<()> {
    validate_symlink_alias(root, alias, expected_target)?;
    if metadata_if_present(alias)?.is_none() {
        return Ok(());
    }
    let expected_target = canonicalize_parent_preserving_leaf(expected_target)?;
    let parent = alias
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(alias.to_path_buf()))?;
    let name = alias
        .file_name()
        .ok_or_else(|| HarnessError::TargetShape(alias.to_path_buf()))?;
    let quarantine = parent.join(format!(
        ".{}.kitling-{}.alias",
        name.to_string_lossy(),
        Uuid::new_v4()
    ));
    confined_rename(root, alias, &quarantine)?;
    let result = (|| {
        let Some(metadata) = metadata_if_present(&quarantine)? else {
            return Err(HarnessError::UnsafeRemoval(alias.to_path_buf()));
        };
        if !metadata.file_type().is_symlink()
            || resolve_symlink_target(&quarantine)? != expected_target
        {
            return Err(HarnessError::UnsafeRemoval(alias.to_path_buf()));
        }
        confined_unlink(root, &quarantine, false)?;
        sync_parent(root, &quarantine)
    })();
    if result.is_err()
        && metadata_if_present(&quarantine)?.is_some()
        && metadata_if_present(alias)?.is_none()
    {
        confined_rename(root, &quarantine, alias)?;
    }
    result
}

/// The name Replace moves the reviewed file at `alias` to before linking: fixed by the plan's
/// id, which the ledger records, so recovery finds the file after an interrupted Replace.
///
/// # Errors
///
/// Rejects a plan id that is not a UUID and an alias without a parent or file name.
pub(crate) fn replacement_quarantine(alias: &Path, plan_id: &str) -> Result<PathBuf> {
    let id =
        Uuid::parse_str(plan_id).map_err(|_| HarnessError::TargetShape(alias.to_path_buf()))?;
    let parent = alias
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(alias.to_path_buf()))?;
    let name = alias
        .file_name()
        .ok_or_else(|| HarnessError::TargetShape(alias.to_path_buf()))?;
    Ok(parent.join(format!(".{}.kitling-{id}.remove", name.to_string_lossy())))
}

/// Replaces the reviewed regular file at `alias` with a symlink to `target`.
///
/// The file is first renamed to `quarantine` (see [`replacement_quarantine`]) and its digest
/// checked there, so only the exact bytes the plan reviewed are given up; anything else is put
/// back. The quarantined file is deleted once the link is in place, as a plain write discards
/// its backup after commit. A process that dies in between leaves the file at `quarantine`,
/// where recovery finishes the Replace ([`quarantine_holds`], [`discard_quarantine`]).
///
/// # Errors
///
/// Rejects unconfined paths, a changed file, an occupied destination or quarantine, and
/// filesystem failures.
pub(crate) fn replace_file_with_symlink_alias(
    root: &Path,
    alias: &Path,
    quarantine: &Path,
    expected_digest: &str,
    target: &Path,
    link_text: &Path,
) -> Result<()> {
    if metadata_if_present(quarantine)?.is_some() {
        return Err(HarnessError::TargetChanged(quarantine.to_path_buf()));
    }
    confined_rename(root, alias, quarantine)?;
    let result = (|| {
        if !quarantine_holds(root, quarantine, expected_digest)? {
            return Err(HarnessError::TargetChanged(alias.to_path_buf()));
        }
        artifact_files::create_symlink_alias(root, alias, target, link_text)
    })();
    if result.is_err() {
        if metadata_if_present(alias)?.is_none() {
            confined_rename(root, quarantine, alias)?;
        }
        return result;
    }
    confined_unlink(root, quarantine, false)?;
    sync_parent(root, quarantine)
}

/// Whether `quarantine` is a regular file holding exactly the reviewed `expected_digest`.
///
/// # Errors
///
/// Rejects unconfined paths and filesystem failures.
pub(crate) fn quarantine_holds(
    root: &Path,
    quarantine: &Path,
    expected_digest: &str,
) -> Result<bool> {
    let moved = inspection::inspect_final_alias(root, quarantine)?;
    Ok(moved.len() == 1
        && moved[0].kind == TargetEntryKind::File
        && moved[0].digest == expected_digest)
}

/// Deletes the file an interrupted Replace left at `quarantine`, only while it still holds
/// exactly the reviewed bytes. Anything else stays where it is.
///
/// # Errors
///
/// Rejects unconfined paths and filesystem failures.
pub(crate) fn discard_quarantine(
    root: &Path,
    quarantine: &Path,
    expected_digest: &str,
) -> Result<()> {
    if !quarantine_holds(root, quarantine, expected_digest)? {
        return Ok(());
    }
    confined_unlink(root, quarantine, false)?;
    sync_parent(root, quarantine)
}

/// Puts the file an interrupted Replace left at `quarantine` back at `alias`.
///
/// Only while it holds exactly the reviewed bytes and nothing is at `alias`. The file is linked
/// back under its name, which fails rather than overwrite anything that appears there, then the
/// quarantine name is removed.
///
/// # Errors
///
/// Rejects unconfined paths and filesystem failures; the quarantined file then stays.
pub(crate) fn restore_quarantine(
    root: &Path,
    alias: &Path,
    quarantine: &Path,
    expected_digest: &str,
) -> Result<()> {
    validate_root(root)?;
    validate_confined_absolute(root, alias)?;
    if metadata_if_present(alias)?.is_some()
        || !quarantine_holds(root, quarantine, expected_digest)?
    {
        return Ok(());
    }
    confinement::confined_hard_link(root, quarantine, alias)?;
    confined_unlink(root, quarantine, false)?;
    sync_parent(root, quarantine)
}

/// Validates one tracked symlink alias without changing the filesystem.
///
/// # Errors
///
/// Rejects unconfined paths, symlinked ancestors, unexpected link targets, and filesystem failures.
pub fn validate_symlink_alias(root: &Path, alias: &Path, expected_target: &Path) -> Result<()> {
    validate_root(root)?;
    let parent = alias
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(alias.to_path_buf()))?;
    if parent != root {
        validate_existing_ancestors(root, parent)?;
    }
    let Some(metadata) = metadata_if_present(alias)? else {
        return Ok(());
    };
    if !metadata.file_type().is_symlink() {
        return Err(HarnessError::UnsafeRemoval(alias.to_path_buf()));
    }
    let expected_target = canonicalize_parent_preserving_leaf(expected_target)?;
    if resolve_symlink_target(alias)? != expected_target {
        return Err(HarnessError::UnsafeRemoval(alias.to_path_buf()));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum JournalPhase {
    Staged,
    BackedUp,
    Committed,
}

/// Read-only classification of a transaction journal found beside a tracked artifact.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JournalObservation {
    None,
    Staged,
    BackedUp,
    Committed,
    Invalid,
    Ambiguous,
}

/// Safe next-step guidance for a journal inspection. This is a plan only; it never mutates files.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JournalRecoveryPlan {
    None,
    CleanupStaged,
    RestorePrevious,
    FinalizeCommitted,
    Review,
}

/// Bounded evidence for one native filesystem transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JournalInspection {
    pub observation: JournalObservation,
    pub phase: Option<JournalPhase>,
    pub plan: JournalRecoveryPlan,
}

/// Materializes a previously inspected journal plan after re-reading all sidecars and fingerprints.
///
/// This is deliberately narrower than the generic apply path: only the plan
/// [`inspect_transaction`] gives for the layout now on disk is accepted, and ambiguous or changed
/// states are rejected without guessing. Repeated calls after successful cleanup are harmless.
///
/// # Errors
///
/// Returns an error when the journal is malformed, ambiguous, changed since inspection, unsafe,
/// or cannot be finalized without losing external bytes.
pub fn resolve_transaction(
    root: &Path,
    artifact: &Path,
    expected_current_fingerprint: &str,
    expected_desired_fingerprint: &str,
    requested_plan: JournalRecoveryPlan,
) -> Result<()> {
    resolve_inspected_transaction(
        root,
        artifact,
        (expected_current_fingerprint, expected_desired_fingerprint),
        requested_plan,
    )
}

/// Recovers one explicitly supplied journal from the layout on disk. A layout whose trees can't
/// all be identified is left untouched.
///
/// # Errors
///
/// Returns an error if the journal is invalid, paths escape confinement, or recovery is ambiguous.
pub fn recover_interrupted_apply(root: &Path, journal_path: &Path) -> Result<()> {
    validate_confined_absolute(root, journal_path)?;
    let relative = journal_path
        .strip_prefix(root)
        .map_err(|_| invalid_journal(journal_path))?;
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(invalid_journal(journal_path));
    }
    validate_existing_ancestors(root, journal_path)?;
    let (journal, sidecars) = parse_journal(journal_path)?;
    for path in [&sidecars.artifact, &sidecars.stage, &sidecars.backup] {
        validate_confined_absolute(root, path)?;
        validate_existing_ancestors(root, path)?;
    }
    let layout = classify(&journal, &sidecars, journal_path, None)?;
    recover_layout(root, &journal, &sidecars, journal_path, layout)
}

#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod tests;
