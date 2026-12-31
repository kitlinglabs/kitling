//! Undo setup: what it needs is recorded before Kitling first writes at a path, so the harness
//! folders can be given back exactly, after a restart or a crash too.
//!
//! A file or folder that was at a path before Kitling is the person's. Before Kitling first
//! changes it, an exact copy goes to `setup-undo` in the Library folder. Undoing puts that copy
//! back, takes away the copies Kitling added, and leaves every copy the person has edited since:
//! the original such a copy replaced moves to `originals`, where nothing deletes or replaces it.
//! Each step can be done twice, so an undo that stopped finishes when asked again.

use std::path::{Path, PathBuf};

use super::copy_files::same_path;
use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::installation::{HarnessTarget, InstallPlan, InstallationReceipt};
use domain::library::LibrarySnapshot;
use domain::resource::{NativeSourceRef, Resource, Scope, SourceStatus};
use engine::applications::OperationResult;
use engine::insights::deletion::DeletionArtifactState;
use engine::operation::OperationContext;
use engine::ports::HarnessTargetGateway as _;
use engine::setup::{KeptCopy, SetupUndone};
use harnesses::workflow::TargetObservation;
use storage::LibraryError;
use storage::authoring::LibraryWriteSession;
use storage::library_store::SetupRecord;

const SAVED_FOLDER: &str = "setup-undo";
const ORIGINALS_FOLDER: &str = "originals";

impl SqliteLibraryBackend {
    /// Records what `plan` is about to do to the person's files, and copies them, before the
    /// first byte of it is written.
    pub(super) fn record_before_delivery(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        plan: &InstallPlan,
        existing: Option<&InstallationReceipt>,
    ) -> Result<(), SqliteLibraryBackendError> {
        // A folder of the person's own that already holds this version gets nothing written.
        if target.scope != Scope::User || (plan.shared_source.is_some() && plan.changes.is_empty())
        {
            return Ok(());
        }
        let Some(path) = delivered_at(resource, target, plan) else {
            return Ok(());
        };
        let key = path.to_string_lossy().into_owned();
        let before = self.with_index_store(|store| store.setup_record())?;
        let mut record = before.clone();
        if !plan.changes.is_empty() {
            record.edited.remove(&key);
        }
        if std::fs::symlink_metadata(&path).is_ok() {
            let kitlings = existing
                .is_some_and(|receipt| same_path(Path::new(&receipt.artifact_root), &path))
                && !resource
                    .sources
                    .iter()
                    .any(|source| is_own_source_at(source, &path));
            if !kitlings {
                let found = record.found.entry(key).or_default();
                // The copy is whole before the record says so, and both before the write.
                if !found.saved && (!plan.changes.is_empty() || plan.linked_alias.is_some()) {
                    storage::item_copy::save(&path, &self.saved_item(&path))
                        .map_err(|error| write_error(&path, error))?;
                    found.saved = true;
                }
            }
        } else {
            record.created_folders.extend(
                path.ancestors()
                    .skip(1)
                    .take_while(|folder| std::fs::symlink_metadata(folder).is_err())
                    .map(|folder| folder.to_string_lossy().into_owned()),
            );
        }
        if record != before {
            self.with_index_store(|store| store.record_setup(&record))?;
        }
        Ok(())
    }

    /// Copies the person's own file or folder `source` names, before Kitling takes it away on its
    /// own (a plugin takes the item over, or a copy in a former folder retires). Undoing Setup
    /// puts it back, also where Kitling delivers to that place later and finds nothing there.
    pub(super) fn record_before_removal(
        &self,
        source: &NativeSourceRef,
        installations: &[InstallationReceipt],
    ) -> Result<(), SqliteLibraryBackendError> {
        self.record_original(
            source,
            &crate::artifact_path(&source.logical_path),
            installations,
        )
    }

    /// [`Self::record_before_removal`] for the person's folder `source` names, which a
    /// replacement is about to move to the Trash. When an earlier try recorded it and stopped
    /// before the move, the folder is still theirs, so what it holds now is what counts.
    pub(super) fn record_before_take_over(
        &self,
        source: &NativeSourceRef,
        installations: &[InstallationReceipt],
    ) -> Result<(), SqliteLibraryBackendError> {
        let key = crate::artifact_path(&source.real_path);
        let path = Path::new(&key);
        let mut record = self.with_index_store(|store| store.setup_record())?;
        let is_edited = record.edited.contains(&key);
        if let Some(found) = record.found.get_mut(&key)
            && found.saved
            && !found.moved
            && !is_edited
            && source.delivered_bundle_digest.is_none()
            && !storage::item_copy::same(&self.saved_item(path), path)
                .map_err(|error| write_error(path, error))?
        {
            // Said first, so a stop while the copy is replaced never leaves the record naming one
            // that is not there.
            found.saved = false;
            self.with_index_store(|store| store.record_setup(&record))?;
        }
        self.record_original(source, &key, installations)
    }

    /// Records that the folder [`Self::record_before_take_over`] copied is in the Trash.
    pub(super) fn record_taken_over(
        &self,
        source: &NativeSourceRef,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            let mut record = store.setup_record()?;
            if let Some(found) = record
                .found
                .get_mut(&crate::artifact_path(&source.real_path))
                && !found.moved
            {
                found.moved = true;
                store.record_setup(&record)?;
            }
            Ok(())
        })
    }

    fn record_original(
        &self,
        source: &NativeSourceRef,
        key: &str,
        installations: &[InstallationReceipt],
    ) -> Result<(), SqliteLibraryBackendError> {
        // A preview takes nothing away.
        if source.scope != Scope::User || self.preview {
            return Ok(());
        }
        let path = Path::new(key);
        if std::fs::symlink_metadata(path).is_err() {
            return Ok(());
        }
        let mut record = self.with_index_store(|store| store.setup_record())?;
        // Kitling's own copy, at a place that held nothing before it.
        if !record.found.contains_key(key)
            && installations
                .iter()
                .any(|receipt| same_path(Path::new(&receipt.artifact_root), path))
        {
            return Ok(());
        }
        let found = record.found.entry(key.to_owned()).or_default();
        if found.saved {
            return Ok(());
        }
        storage::item_copy::save(path, &self.saved_item(path))
            .map_err(|error| write_error(path, error))?;
        found.saved = true;
        self.with_index_store(|store| store.record_setup(&record))?;
        Ok(())
    }

    /// Records that the copy at `path` holds the person's own edit, now in the Library too:
    /// undoing Setup leaves it.
    pub(super) fn record_edited_copy(&self, path: &str) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            let mut record = store.setup_record()?;
            if record.edited.insert(path.to_owned()) {
                store.record_setup(&record)?;
            }
            Ok(())
        })
    }

    /// Whether Kitling has a copy of its own, or has replaced one of the person's, in a harness's
    /// user folders.
    pub(super) fn has_setup_to_undo(&self) -> Result<bool, SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            Ok(store.setup_record()?.found.values().any(|item| item.saved)
                || store.has_user_installations()?)
        })
    }

    pub(super) fn undo_setup(
        &self,
        operation: &OperationContext,
    ) -> Result<OperationResult<SetupUndone>, SqliteLibraryBackendError> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let _session = LibraryWriteSession::acquire(&self.data_root)?;
        let mut record = self.with_index_store(|store| store.setup_record())?;
        let snapshot = self.with_authoritative_index_store_locked(|store| {
            store.authoritative_metadata_snapshot()
        })?;
        let mut current = snapshot.clone();
        self.apply_inventory(&mut current);
        let mut undone = SetupUndone::default();

        let mut receipts = snapshot
            .installation_receipts
            .iter()
            .filter(|receipt| receipt.scope == Scope::User)
            .collect::<Vec<_>>();
        // A link goes before the copy it names.
        receipts.sort_by_key(|receipt| receipt.linked_alias.is_none());
        for receipt in receipts {
            self.undo_delivery(receipt, &snapshot, &current, &mut record, &mut undone)?;
        }
        let replaced = record
            .found
            .iter()
            .filter(|(_, item)| item.saved)
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        for path in replaced {
            let item = Path::new(&path);
            let is_kept = record.found[&path].original.is_some();
            let restored = !is_kept
                && self.is_unedited_source(item, &snapshot, &record)?
                && self.restore_item(item, &mut undone, || {
                    self.is_unedited_source(item, &snapshot, &record)
                        .unwrap_or(false)
                })?;
            if !restored {
                self.keep(&path, &mut record, &mut undone)?;
            }
        }
        // The deepest first; a folder that holds anything stays.
        for folder in record.created_folders.iter().rev() {
            if let Err(error) = std::fs::remove_dir(folder) {
                tracing::debug!(%error, folder, "left a folder Kitling made");
            }
        }
        self.forget_deliveries(operation)?;
        self.with_index_store(|store| {
            store.forget_all_delivery_in_sync()?;
            store.record_setup_choices(&[])?;
            store.record_refused_setup_choices(&[])?;
            store.record_kept_versions(&[])?;
            store.record_setup(&SetupRecord::default())
        })?;
        let saved = self.data_root.join(SAVED_FOLDER);
        if let Err(error) = storage::item_copy::remove(&saved) {
            tracing::warn!(%error, "could not remove the copies kept for undoing Setup");
        }
        undone
            .kept
            .sort_by(|left, right| left.path.cmp(&right.path));
        Ok(OperationResult::Completed(undone))
    }

    /// Takes away the copy `receipt` records, or puts back what was there before it. An edited
    /// one stays and is named; a file that was the person's all along just stays.
    fn undo_delivery(
        &self,
        receipt: &InstallationReceipt,
        snapshot: &LibrarySnapshot,
        current: &LibrarySnapshot,
        record: &mut SetupRecord,
        undone: &mut SetupUndone,
    ) -> Result<(), SqliteLibraryBackendError> {
        let path = Path::new(&receipt.artifact_root);
        // A harness reading the copy through a folder link has nothing of its own there.
        if std::fs::symlink_metadata(path).is_err()
            || receipt
                .linked_alias
                .as_ref()
                .is_some_and(|link| link.through_folder)
        {
            return Ok(());
        }
        let found = record.found.get(&receipt.artifact_root);
        let replaced = found.is_some_and(|item| item.saved);
        // An undo that stopped has already moved its original away.
        let settled = found.is_some_and(|item| item.original.is_some());
        let person_has_it = found.is_some_and(|item| !item.saved)
            || (found.is_none()
                && snapshot
                    .resources
                    .iter()
                    .filter(|resource| resource.id == receipt.resource_id)
                    .flat_map(|resource| &resource.sources)
                    .any(|source| is_own_source_at(source, path)));
        if person_has_it {
            return Ok(());
        }
        let target = crate::target_of(&snapshot.targets, receipt).map(|target| {
            crate::installation::with_current_install_roots(
                target.clone(),
                crate::target_of(&current.targets, receipt),
            )
        });
        // The leftovers a copy came with go first, so the rest is judged and removed without them.
        let receipt = &harnesses::leftovers::receipt_without(receipt);
        let unedited = !settled
            && !record.edited.contains(&receipt.artifact_root)
            && target.as_ref().is_some_and(|target| {
                harnesses::leftovers::clear_copy(target, path);
                is_as_written(receipt, target)
            });
        let Some(target) = target.filter(|_| unedited) else {
            let as_it_was = replaced
                && storage::item_copy::same(&self.saved_item(path), path)
                    .map_err(|error| write_error(path, error))?;
            if !as_it_was {
                self.keep(&receipt.artifact_root, record, undone)?;
            }
            record.found.remove(&receipt.artifact_root);
            return Ok(());
        };
        if replaced {
            if !self.restore_item(path, undone, || is_as_written(receipt, &target))? {
                self.keep(&receipt.artifact_root, record, undone)?;
            }
            record.found.remove(&receipt.artifact_root);
            return Ok(());
        }
        if receipt.linked_alias.is_some() {
            // An edited copy it leads to stays; the link goes all the same.
            harnesses::linked_delivery::remove_link_to_changed_copy(&target, receipt)?;
        } else {
            self.harness_target_gateway.remove(&target, receipt)?;
        }
        undone.removed += 1;
        Ok(())
    }

    /// Leaves the edited copy at `path` and moves the original it replaced, if any, to where
    /// the person can get it. The place is recorded first, so an undo asked for again after it
    /// stopped names the same one.
    fn keep(
        &self,
        path: &str,
        record: &mut SetupRecord,
        undone: &mut SetupUndone,
    ) -> Result<(), SqliteLibraryBackendError> {
        let original = if record.found.get(path).is_some_and(|item| item.saved) {
            let place = if let Some(place) = record.found[path].original.clone() {
                place
            } else {
                let place = self.free_original(Path::new(path), record);
                self.with_index_store(|store| {
                    let mut stored = store.setup_record()?;
                    for record in [&mut stored, &mut *record] {
                        if let Some(item) = record.found.get_mut(path) {
                            item.original = Some(place.clone());
                        }
                    }
                    store.record_setup(&stored)
                })?;
                place
            };
            let saved = self.saved_item(Path::new(path));
            if std::fs::symlink_metadata(&saved).is_ok() {
                storage::item_copy::move_to(&saved, Path::new(&place))
                    .map_err(|error| write_error(Path::new(&place), error))?;
            }
            Some(place)
        } else {
            None
        };
        undone.kept.push(KeptCopy {
            path: path.to_owned(),
            original,
        });
        Ok(())
    }

    /// A place for the original of `path` that nothing has: `originals/deploy`, `deploy-2`.
    fn free_original(&self, path: &Path, record: &SetupRecord) -> String {
        let name = path
            .file_name()
            .map_or_else(|| "item".into(), |name| name.to_string_lossy());
        let folder = self.data_root.join(ORIGINALS_FOLDER);
        let taken = |place: &Path| {
            std::fs::symlink_metadata(place).is_ok()
                || record
                    .found
                    .values()
                    .any(|item| item.original.as_deref().map(Path::new) == Some(place))
        };
        let mut place = folder.join(&*name);
        let mut number = 2_usize;
        while taken(&place) {
            place = folder.join(format!("{name}-{number}"));
            number += 1;
        }
        place.to_string_lossy().into_owned()
    }

    /// Puts the original of `path` back unless it is there already. Returns whether it is there
    /// now: an item no longer `unedited` once the original is ready stays.
    fn restore_item(
        &self,
        path: &Path,
        undone: &mut SetupUndone,
        unedited: impl FnOnce() -> bool,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let saved = self.saved_item(path);
        if storage::item_copy::same(&saved, path).map_err(|error| write_error(path, error))? {
            return Ok(true);
        }
        let put_back = storage::item_copy::put_back(&saved, path, unedited)
            .map_err(|error| write_error(path, error))?;
        undone.restored += usize::from(put_back);
        Ok(put_back)
    }

    /// Whether the person's own file at `path`, which Kitling changed, holds nothing they wrote
    /// since: it is gone, as it was, or a version the Library has.
    fn is_unedited_source(
        &self,
        path: &Path,
        snapshot: &LibrarySnapshot,
        record: &SetupRecord,
    ) -> Result<bool, SqliteLibraryBackendError> {
        if std::fs::symlink_metadata(path).is_err()
            || storage::item_copy::same(&self.saved_item(path), path)
                .map_err(|error| write_error(path, error))?
        {
            return Ok(true);
        }
        if record
            .edited
            .iter()
            .any(|edited| edited == &*path.to_string_lossy())
        {
            return Ok(false);
        }
        Ok(snapshot.resources.iter().any(|resource| {
            resource
                .sources
                .iter()
                .filter(|source| is_own_source_at(source, path))
                .any(|source| {
                    self.source_copy_state(
                        resource,
                        source,
                        &snapshot.projects,
                        &self.recoverable_digests(resource),
                    ) == DeletionArtifactState::Clean
                })
        }))
    }

    /// The Library keeps every item and forgets the user folders it knew them from.
    fn forget_deliveries(
        &self,
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_authoritative_index_store_locked(|store| {
            let mut snapshot = store.authoritative_metadata_snapshot()?;
            snapshot
                .installation_receipts
                .retain(|receipt| receipt.scope != Scope::User);
            let mut changed = Vec::new();
            for resource in &mut snapshot.resources {
                let forgotten = resource
                    .sources
                    .iter()
                    .filter(|source| {
                        source.scope == Scope::User
                            && !self.harness_environment.is_harness_managed_source(source)
                    })
                    .map(|source| source.id.clone())
                    .collect::<Vec<_>>();
                if !forgotten.is_empty() {
                    changed.push(resource.id.clone());
                }
                for source in forgotten {
                    resource
                        .remove_source(&source)
                        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
                }
            }
            store.publish_authoritative_resources(
                &snapshot,
                &changed,
                &format!("undo-setup-{}", operation.operation_id().get()),
            )
        })
    }

    fn saved_item(&self, path: &Path) -> PathBuf {
        self.data_root
            .join(SAVED_FOLDER)
            .join(harnesses::fingerprint::sha256(
                path.as_os_str().as_encoded_bytes(),
            ))
            .join("item")
    }
}

/// Where `plan` writes: the item's folder or file at `target`.
fn delivered_at(
    resource: &Resource,
    target: &HarnessTarget,
    plan: &InstallPlan,
) -> Option<PathBuf> {
    plan.shared_source
        .as_ref()
        .map(|shared| PathBuf::from(&shared.artifact_path))
        .or_else(|| harnesses::catalog::delivery_path(resource, target))
        // An Instruction is one file.
        .or_else(|| {
            plan.changes
                .first()
                .map(|change| PathBuf::from(&change.path))
        })
}

fn is_as_written(receipt: &InstallationReceipt, target: &HarnessTarget) -> bool {
    receipt.linked_alias.as_ref().map_or_else(
        || {
            harnesses::workflow::inspect_installation(target, receipt)
                .is_ok_and(|state| state == TargetObservation::InSync)
        },
        |link| {
            std::fs::read_link(&receipt.artifact_root)
                .is_ok_and(|leads_to| leads_to == Path::new(&link.link_text))
        },
    )
}

/// Whether `source` is the person's own file or folder at `path`.
fn is_own_source_at(source: &NativeSourceRef, path: &Path) -> bool {
    source.scope == Scope::User
        && source.status != SourceStatus::Missing
        && crate::artifact_path(&source.logical_path)
            == crate::artifact_path(&path.to_string_lossy())
}

fn write_error(path: &Path, source: std::io::Error) -> SqliteLibraryBackendError {
    LibraryError::Write {
        path: path.to_path_buf(),
        source,
    }
    .into()
}
