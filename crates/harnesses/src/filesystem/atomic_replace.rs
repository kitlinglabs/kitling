//! Journaled staging, exchange, rollback, and quarantine of rendered artifacts.

use super::artifact_files::{existing_mode, reject_non_files, validate_shape, write_new_file};
use super::confinement::{
    confined_create_dir, confined_exchange, confined_hard_link, confined_rename,
    confined_rename_unflushed, confined_unlink, ensure_parent_directories, metadata_if_present,
    safe_relative, sync_parent, validate_existing_ancestors,
};
use super::inspection::{
    InspectBudget, check_depth, confined_file_digest, is_executable, list_confined_directory,
    path_string,
};
use super::journal::{Sidecars, journal_for, sidecar_fingerprint, sidecars, write_journal};
use super::{JournalPhase, inspect_artifact};
use crate::catalog::TargetArtifact;
use crate::error::{HarnessError, Result};
use crate::fingerprint::{TargetArtifactEntry, sha256, target_fingerprint};
use std::collections::HashSet;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Crash injection for tests: a test names a step and the transaction panics right after it,
/// leaving the disk exactly as a crash at that point would. Outside tests it does nothing.
pub(super) mod crash {
    #[cfg(test)]
    thread_local! {
        pub(in crate::filesystem) static AT: std::cell::Cell<Option<&'static str>> =
            const { std::cell::Cell::new(None) };
        pub(in crate::filesystem) static NO_EXCHANGE: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// Every step this thread passed, in order, so a sweep crashes only at reachable ones.
        pub(in crate::filesystem) static REACHED: std::cell::RefCell<Vec<&'static str>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    #[cfg(test)]
    pub(in crate::filesystem) fn point(step: &'static str) {
        REACHED.with_borrow_mut(|reached| reached.push(step));
        assert!(AT.get() != Some(step), "simulated crash after {step}");
    }

    #[cfg(not(test))]
    pub(in crate::filesystem) const fn point(_step: &'static str) {}

    #[cfg(test)]
    pub(in crate::filesystem) fn exchange_disabled() -> bool {
        NO_EXCHANGE.get()
    }

    #[cfg(not(test))]
    pub(in crate::filesystem) const fn exchange_disabled() -> bool {
        false
    }
}

pub(super) fn remove_created_tree(root: &Path, path: &Path) -> Result<()> {
    remove_created_tree_at(root, path, 0)
}

pub(super) fn remove_created_tree_at(root: &Path, path: &Path, depth: usize) -> Result<()> {
    let Some(metadata) = metadata_if_present(path)? else {
        return Ok(());
    };
    if metadata.file_type().is_symlink() {
        return Err(HarnessError::SymbolicLink(path.to_path_buf()));
    }
    if metadata.is_file() {
        return confined_unlink(root, path, false);
    }
    if !metadata.is_dir() {
        return Err(HarnessError::SpecialFile(path.to_path_buf()));
    }
    check_depth(path, depth)?;
    for child in list_confined_directory(root, path, &metadata)? {
        remove_created_tree_at(root, &path.join(child), depth + 1)?;
    }
    confined_unlink(root, path, true)
}

pub(super) fn remap_entries(
    entries: &[TargetArtifactEntry],
    from: &Path,
    to: &Path,
) -> Result<Vec<TargetArtifactEntry>> {
    entries
        .iter()
        .map(|entry| {
            let suffix = Path::new(&entry.path).strip_prefix(from).map_err(|_| {
                HarnessError::PathEscapesRoot {
                    root: from.to_path_buf(),
                    path: PathBuf::from(&entry.path),
                }
            })?;
            let mut mapped = entry.clone();
            mapped.path = if suffix.as_os_str().is_empty() {
                path_string(to)?
            } else {
                path_string(&to.join(suffix))?
            };
            Ok(mapped)
        })
        .collect()
}

pub(super) fn remove_verified_tree(
    root: &Path,
    path: &Path,
    expected: &std::collections::HashMap<PathBuf, (String, bool)>,
    budget: &mut InspectBudget,
    depth: usize,
) -> Result<()> {
    let Some(metadata) = metadata_if_present(path)? else {
        return Err(HarnessError::UnsafeRemoval(path.to_path_buf()));
    };
    if metadata.file_type().is_symlink() {
        return Err(HarnessError::SymbolicLink(path.to_path_buf()));
    }
    if metadata.is_file() {
        let Some((digest, expected_executable)) = expected.get(path) else {
            return Err(HarnessError::UnsafeRemoval(path.to_path_buf()));
        };
        if confined_file_digest(root, path, &metadata, budget)? != *digest
            || is_executable(&metadata) != *expected_executable
        {
            return Err(HarnessError::UnsafeRemoval(path.to_path_buf()));
        }
        confined_unlink(root, path, false)?;
        crash::point("removed-a-file");
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err(HarnessError::SpecialFile(path.to_path_buf()));
    }
    check_depth(path, depth)?;
    for child in list_confined_directory(root, path, &metadata)? {
        remove_verified_tree(root, &path.join(child), expected, budget, depth + 1)?;
    }
    confined_unlink(root, path, true)
}

pub(super) fn rollback(root: &Path, sidecars: &Sidecars, had_current: bool) -> Result<()> {
    if metadata_if_present(&sidecars.artifact)?.is_some() {
        remove_created_tree(root, &sidecars.artifact)?;
    }
    if had_current {
        confined_rename(root, &sidecars.backup, &sidecars.artifact)?;
    }
    remove_created_tree(root, &sidecars.stage)?;
    if metadata_if_present(&sidecars.journal)?.is_some() {
        confined_unlink(root, &sidecars.journal, false)?;
        sync_parent(root, &sidecars.journal)?;
    }
    Ok(())
}

pub(super) fn verify_backup(
    transaction: &Sidecars,
    artifact_root: &Path,
    expected_current: &[TargetArtifactEntry],
) -> Result<Vec<TargetArtifactEntry>> {
    let backup_entries = inspect_artifact(&transaction.parent, &transaction.backup)?;
    reject_non_files(&backup_entries)?;
    let remapped = remap_entries(&backup_entries, &transaction.backup, artifact_root)?;
    if target_fingerprint(&remapped) != target_fingerprint(expected_current) {
        return Err(HarnessError::TargetChanged(artifact_root.to_path_buf()));
    }
    Ok(backup_entries)
}

pub(super) fn remove_verified_entries(
    confinement_root: &Path,
    tree_root: &Path,
    entries: &[TargetArtifactEntry],
) -> Result<()> {
    let expected = entries
        .iter()
        .map(|entry| {
            (
                PathBuf::from(&entry.path),
                (entry.digest.clone(), entry.executable),
            )
        })
        .collect();
    remove_verified_tree(
        confinement_root,
        tree_root,
        &expected,
        &mut InspectBudget::default(),
        0,
    )
}

pub(super) fn stage_rendered(
    root: &Path,
    sidecars: &Sidecars,
    rendered: &TargetArtifact,
) -> Result<()> {
    if rendered.directory {
        confined_create_dir(
            root,
            &sidecars.stage,
            existing_mode(&sidecars.artifact, true)?,
        )?;
        let mut targets = HashSet::new();
        for file in &rendered.files {
            let relative = safe_relative(&file.target_relative_path)?;
            if !targets.insert(relative.clone()) {
                return Err(HarnessError::DuplicateTargetPath(
                    file.target_relative_path.clone(),
                ));
            }
            let previous_mode = existing_mode(&sidecars.artifact.join(&relative), false)?;
            let destination = sidecars.stage.join(relative);
            ensure_parent_directories(&sidecars.stage, &destination)?;
            write_new_file(&sidecars.stage, &destination, file, previous_mode)?;
        }
    } else {
        let [file] = rendered.files.as_slice() else {
            return Err(HarnessError::InvalidFileBundle);
        };
        let previous_mode = existing_mode(&sidecars.artifact, false)?;
        write_new_file(root, &sidecars.stage, file, previous_mode)?;
    }
    Ok(())
}

pub(super) fn verify_staged(sidecars: &Sidecars, rendered: &TargetArtifact) -> Result<()> {
    let staged = inspect_artifact(&sidecars.parent, &sidecars.stage)?;
    reject_non_files(&staged)?;
    let mut expected = rendered
        .files
        .iter()
        .map(|file| {
            (
                if rendered.directory {
                    file.target_relative_path.clone()
                } else {
                    String::new()
                },
                sha256(&file.content),
            )
        })
        .collect::<Vec<_>>();
    expected.sort_by(|left, right| left.0.cmp(&right.0));
    let mut actual = staged
        .iter()
        .map(|entry| {
            let relative = Path::new(&entry.path)
                .strip_prefix(&sidecars.stage)
                .map_err(|_| HarnessError::RenderedResourceChanged)?;
            Ok((path_string(relative)?, entry.digest.clone()))
        })
        .collect::<Result<Vec<_>>>()?;
    actual.sort_by(|left, right| left.0.cmp(&right.0));
    if expected == actual {
        Ok(())
    } else {
        Err(HarnessError::RenderedResourceChanged)
    }
}

/// Names a new transaction, refusing if any of its sidecars already exists.
fn fresh_sidecars(artifact_root: &Path) -> Result<Sidecars> {
    let transaction = sidecars(artifact_root, Uuid::new_v4())?;
    for path in [
        &transaction.stage,
        &transaction.backup,
        &transaction.journal,
        &transaction.discard,
    ] {
        if metadata_if_present(path)?.is_some() {
            return Err(HarnessError::TransactionSidecarExists(path.clone()));
        }
    }
    Ok(transaction)
}

/// Checks the target still matches the review, then returns the fingerprints the journal records:
/// the previous tree's and the staged tree's, each as it would read at the artifact path.
fn staged_fingerprints(
    root: &Path,
    artifact_root: &Path,
    transaction: &Sidecars,
    expected_current: &[TargetArtifactEntry],
) -> Result<(String, String)> {
    let current = inspect_artifact(root, artifact_root)?;
    reject_non_files(&current)?;
    let previous = target_fingerprint(&current);
    if previous != target_fingerprint(expected_current) {
        return Err(HarnessError::TargetChanged(artifact_root.to_path_buf()));
    }
    let desired = sidecar_fingerprint(transaction, &transaction.stage, artifact_root)?;
    Ok((previous, desired))
}

pub(crate) fn apply_rendered(
    root: &Path,
    artifact_root: &Path,
    rendered: &TargetArtifact,
    expected_current: &[TargetArtifactEntry],
) -> Result<Vec<TargetArtifactEntry>> {
    if rendered.files.is_empty() {
        return Err(HarnessError::EmptyBundle);
    }
    validate_existing_ancestors(root, artifact_root)?;
    ensure_parent_directories(root, artifact_root)?;
    validate_shape(artifact_root, rendered.directory)?;
    let transaction = fresh_sidecars(artifact_root)?;
    if let Err(error) = stage_rendered(root, &transaction, rendered) {
        remove_created_tree(root, &transaction.stage)?;
        return Err(error);
    }
    if let Err(error) = verify_staged(&transaction, rendered) {
        remove_created_tree(root, &transaction.stage)?;
        return Err(error);
    }

    let (previous, desired) =
        match staged_fingerprints(root, artifact_root, &transaction, expected_current) {
            Ok(fingerprints) => fingerprints,
            Err(error) => {
                remove_created_tree(root, &transaction.stage)?;
                return Err(error);
            }
        };
    let fingerprints = (previous.as_str(), desired.as_str());

    crash::point("staged");
    let had_current = metadata_if_present(artifact_root)?.is_some();
    let staged_journal = journal_for(
        &transaction,
        had_current,
        rendered.directory,
        JournalPhase::Staged,
        fingerprints,
    )?;
    write_journal(root, &transaction.journal, &staged_journal, true)?;
    crash::point("journaled");
    if had_current && rendered.directory && !crash::exchange_disabled() {
        // Directories are swapped atomically where the filesystem supports it (`renamex_np`
        // with `RENAME_SWAP` on macOS, `RENAME_EXCHANGE` on Linux). Filesystems without swap
        // support fall back to the rename-based replacement below, which briefly leaves the
        // artifact path absent between the backup rename and the stage rename; the journal
        // makes that window recoverable.
        match confined_exchange(root, &transaction.stage, artifact_root) {
            Ok(true) => {
                crash::point("exchanged");
                return finish_exchanged_directory(
                    root,
                    artifact_root,
                    &transaction,
                    expected_current,
                    fingerprints,
                );
            }
            Ok(false) => {}
            Err(error) => {
                remove_created_tree(root, &transaction.stage)?;
                confined_unlink(root, &transaction.journal, false)?;
                return Err(error);
            }
        }
    }
    if had_current {
        // A file backup is a second hard link, so the artifact keeps its current bytes until the
        // stage is atomically renamed over it and the path is never missing.
        let backed_up = if rendered.directory {
            confined_rename(root, artifact_root, &transaction.backup)
        } else {
            confined_hard_link(root, artifact_root, &transaction.backup)
        };
        if let Err(error) = backed_up {
            remove_created_tree(root, &transaction.stage)?;
            confined_unlink(root, &transaction.journal, false)?;
            return Err(error);
        }
        crash::point("backed-up");
    }
    let backed_up = journal_for(
        &transaction,
        had_current,
        rendered.directory,
        JournalPhase::BackedUp,
        fingerprints,
    )?;
    if let Err(error) = write_journal(root, &transaction.journal, &backed_up, false) {
        rollback(root, &transaction, had_current)?;
        return Err(error);
    }
    crash::point("backup-journaled");
    if had_current && verify_backup(&transaction, artifact_root, expected_current).is_err() {
        rollback(root, &transaction, true)?;
        return Err(HarnessError::TargetChanged(artifact_root.to_path_buf()));
    }
    if let Err(error) = confined_rename(root, &transaction.stage, artifact_root) {
        rollback(root, &transaction, had_current)?;
        return Err(error);
    }
    crash::point("swapped");
    commit_and_finalize(
        root,
        artifact_root,
        &transaction,
        had_current,
        rendered.directory,
        expected_current,
        fingerprints,
    )
}

/// Completes a directory replacement after an atomic swap left the previous tree at the stage
/// name. The previous tree is moved to the backup name so journal recovery sees the same
/// committed layout as the rename-based path.
pub(super) fn finish_exchanged_directory(
    root: &Path,
    artifact_root: &Path,
    transaction: &Sidecars,
    expected_current: &[TargetArtifactEntry],
    fingerprints: (&str, &str),
) -> Result<Vec<TargetArtifactEntry>> {
    if let Err(error) = confined_rename(root, &transaction.stage, &transaction.backup) {
        if confined_exchange(root, &transaction.stage, artifact_root)? {
            remove_created_tree(root, &transaction.stage)?;
            confined_unlink(root, &transaction.journal, false)?;
        }
        return Err(error);
    }
    crash::point("exchange-backed-up");
    if verify_backup(transaction, artifact_root, expected_current).is_err() {
        rollback(root, transaction, true)?;
        return Err(HarnessError::TargetChanged(artifact_root.to_path_buf()));
    }
    commit_and_finalize(
        root,
        artifact_root,
        transaction,
        true,
        true,
        expected_current,
        fingerprints,
    )
}

pub(super) fn commit_and_finalize(
    root: &Path,
    artifact_root: &Path,
    transaction: &Sidecars,
    had_current: bool,
    directory: bool,
    expected_current: &[TargetArtifactEntry],
    fingerprints: (&str, &str),
) -> Result<Vec<TargetArtifactEntry>> {
    let committed = journal_for(
        transaction,
        had_current,
        directory,
        JournalPhase::Committed,
        fingerprints,
    )?;
    if let Err(error) = write_journal(root, &transaction.journal, &committed, false) {
        rollback(root, transaction, had_current)?;
        return Err(error);
    }
    crash::point("committed");
    let installed = inspect_artifact(root, artifact_root)?;
    reject_non_files(&installed)?;
    if had_current {
        if verify_backup(transaction, artifact_root, expected_current).is_err() {
            rollback(root, transaction, true)?;
            return Err(HarnessError::TargetChanged(artifact_root.to_path_buf()));
        }
        discard_tree(root, transaction, &transaction.backup)?;
        crash::point("backup-removed");
    }
    confined_unlink(root, &transaction.journal, false)?;
    sync_parent(root, &transaction.journal)?;
    Ok(installed)
}

/// Deletes an identified tree by first renaming it to the transaction's discard name, so a crash
/// part-way through leaves only garbage that recovery may finish deleting.
pub(super) fn discard_tree(root: &Path, transaction: &Sidecars, path: &Path) -> Result<()> {
    finish_discard(root, transaction)?;
    confined_rename(root, path, &transaction.discard)?;
    crash::point("discard-renamed");
    finish_discard(root, transaction)
}

/// Finishes deleting whatever the transaction moved to its discard name.
pub(super) fn finish_discard(root: &Path, transaction: &Sidecars) -> Result<()> {
    if metadata_if_present(&transaction.discard)?.is_none() {
        return Ok(());
    }
    let entries = inspect_artifact(&transaction.parent, &transaction.discard)?;
    reject_non_files(&entries)?;
    remove_verified_entries(root, &transaction.discard, &entries)
}

pub(crate) fn quarantine_and_remove(
    root: &Path,
    artifact_root: &Path,
    expected: &[TargetArtifactEntry],
) -> Result<()> {
    let quarantine = quarantine_path(root, artifact_root)?;
    confined_rename(root, artifact_root, &quarantine)?;
    remove_quarantined(root, artifact_root, &quarantine, expected)
}

/// Moves `artifact_root` aside to its quarantine name without flushing its folder, and returns
/// that name. Nothing may be removed from the quarantine before its folder is flushed
/// ([`sync_parent`]), so a crash leaves the artifact whole under one name or the other.
pub(crate) fn quarantine_unflushed(root: &Path, artifact_root: &Path) -> Result<PathBuf> {
    let quarantine = quarantine_path(root, artifact_root)?;
    confined_rename_unflushed(root, artifact_root, &quarantine)?;
    Ok(quarantine)
}

/// The hidden sibling `artifact_root` is moved to before its removal, in the same folder.
fn quarantine_path(root: &Path, artifact_root: &Path) -> Result<PathBuf> {
    validate_existing_ancestors(root, artifact_root)?;
    let parent = artifact_root
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(artifact_root.to_path_buf()))?;
    let name = artifact_root
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| HarnessError::TargetShape(artifact_root.to_path_buf()))?;
    Ok(parent.join(format!(".{name}.kitling-{}.remove", Uuid::new_v4())))
}

/// Verifies the artifact quarantined at `quarantine` again and removes it; when anything fails
/// and it is still as reviewed, it goes back to `artifact_root`.
pub(crate) fn remove_quarantined(
    root: &Path,
    artifact_root: &Path,
    quarantine: &Path,
    expected: &[TargetArtifactEntry],
) -> Result<()> {
    let result = check_quarantined(quarantine, artifact_root, expected)
        .and_then(|quarantined| remove_verified_entries(root, quarantine, &quarantined));

    if result.is_err() && metadata_if_present(quarantine)?.is_some() {
        restore_quarantine_if_unchanged(root, quarantine, artifact_root, expected)?;
    }
    result
}

/// Verifies the artifact quarantined at `quarantine` (moved from `artifact_root`) is still
/// exactly `expected`, and returns what it holds.
pub(crate) fn check_quarantined(
    quarantine: &Path,
    artifact_root: &Path,
    expected: &[TargetArtifactEntry],
) -> Result<Vec<TargetArtifactEntry>> {
    let parent = quarantine
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(quarantine.to_path_buf()))?;
    let quarantined = inspect_artifact(parent, quarantine)?;
    reject_non_files(&quarantined)?;
    let remapped = remap_entries(&quarantined, quarantine, artifact_root)?;
    if crate::fingerprint::target_fingerprint(&remapped)
        != crate::fingerprint::target_fingerprint(expected)
    {
        return Err(HarnessError::UnsafeRemoval(artifact_root.to_path_buf()));
    }
    Ok(quarantined)
}

pub(super) fn restore_quarantine_if_unchanged(
    root: &Path,
    quarantine: &Path,
    artifact_root: &Path,
    expected: &[TargetArtifactEntry],
) -> Result<()> {
    if metadata_if_present(artifact_root)?.is_some() {
        return Err(HarnessError::UnsafeRemoval(quarantine.to_path_buf()));
    }
    let parent = quarantine
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(quarantine.to_path_buf()))?;
    let quarantined = inspect_artifact(parent, quarantine)
        .map_err(|_| HarnessError::UnsafeRemoval(quarantine.to_path_buf()))?;
    reject_non_files(&quarantined)
        .map_err(|_| HarnessError::UnsafeRemoval(quarantine.to_path_buf()))?;
    let remapped = remap_entries(&quarantined, quarantine, artifact_root)?;
    if target_fingerprint(&remapped) != target_fingerprint(expected) {
        return Err(HarnessError::UnsafeRemoval(quarantine.to_path_buf()));
    }
    confined_rename(root, quarantine, artifact_root)
}
