//! Copies an earlier Kitling delivered into a plugin folder of its own.
//!
//! Where a receipt says Kitling wrote one, delivery moves it: the new copy is written and
//! verified before the old one leaves (`harnesses::workflow`). A copy there the Library adopted
//! has no receipt, so this pass removes it once the item's plain-named copy is in sync, and only
//! while it holds what the Library can give back. An edited one stays until its edit is taken in.

use std::collections::HashMap;
use std::path::Path;

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::discovery::DiscoveryFile;
use domain::identifiers::ResourceId;
use domain::installation::{HarnessTarget, InstallationReceipt, InstallationStatus, ReceiptFile};
use domain::resource::{NativeSourceRef, Resource, Scope, SourceStatus};
use engine::applications::OperationResult;
use engine::ids::LibraryId;
use engine::insights::deletion::DeletionArtifactState;
use engine::mutations::LibraryMutation;
use engine::operation::OperationContext;
use harnesses::fingerprint::{TargetArtifactEntry, TargetEntryKind, target_fingerprint};
use harnesses::inventory::HarnessEnvironment;
use harnesses::kitling_plugin::is_in_kitling_folder;

impl SqliteLibraryBackend {
    /// Never fails the refresh that runs it: a failure is logged and the next refresh tries
    /// again, since each candidate is found afresh.
    pub(super) fn retire_former_copies(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) {
        let mut snapshot = match self
            .with_index_store(|store| store.authoritative_metadata_snapshot())
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(%error, "could not find copies in Kitling's former plugin folder");
                return;
            }
        };
        // Only a copy the Library can give back leaves: checking that one copy first keeps an
        // edited copy, which stays a candidate, from costing a whole removal plan each refresh.
        // A Resource's recoverable digests are read once for all its copies.
        let mut recoverable = HashMap::<&ResourceId, Vec<String>>::new();
        let candidates = snapshot
            .resources
            .iter()
            .flat_map(|resource| {
                resource
                    .sources
                    .iter()
                    .map(move |source| (resource, source))
            })
            .filter(|(resource, source)| {
                is_replaced_copy(
                    &self.harness_environment,
                    resource,
                    source,
                    &snapshot.installation_receipts,
                )
            })
            .filter(|(resource, source)| {
                let digests = recoverable
                    .entry(&resource.id)
                    .or_insert_with(|| self.recoverable_digests(resource));
                self.source_copy_state(resource, source, &snapshot.projects, digests)
                    == DeletionArtifactState::Clean
            })
            .map(|(resource, source)| (resource.id.clone(), source.clone()))
            .collect::<Vec<_>>();
        drop(recoverable);
        if candidates.is_empty() {
            return;
        }
        self.apply_inventory(&mut snapshot);
        for (resource_id, source) in candidates {
            if operation.is_cancelled() {
                return;
            }
            match self.retire_former_copy(library, operation, &resource_id, &source) {
                Ok(true) => {
                    let moved_from = Path::new(&source.logical_path);
                    if let Some(target) = snapshot.targets.iter().find(|target| {
                        target.harness == source.harness
                            && target.scope == Scope::User
                            && moved_from.starts_with(&target.root_path)
                    }) {
                        harnesses::kitling_plugin::retire_former_folder(target, moved_from);
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(
                        %error,
                        resource_id = %resource_id,
                        "could not remove a copy from Kitling's former plugin folder; the next refresh tries again"
                    );
                }
            }
        }
    }

    fn retire_former_copy(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
        resource_id: &ResourceId,
        source: &NativeSourceRef,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let Some(plan) = self.native_copy_removal(resource_id, &source.id)? else {
            // Edited since Kitling adopted it, or already gone.
            return Ok(false);
        };
        let (_, _, _, installations) = self.load_resource_deletion_metadata(resource_id)?;
        self.record_before_removal(source, &installations)?;
        let mutation = LibraryMutation::RemoveAvailability {
            plan: Box::new(plan),
        };
        match self.execute_mutation(library, &mutation, &operation.ledger_step())? {
            OperationResult::Completed(_) => Ok(true),
            OperationResult::Cancelled => Ok(false),
        }
    }

    /// Whether `receipt` records a copy under another name or folder than `resource` is delivered
    /// at `target` now.
    pub(super) fn is_former_copy(
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
    ) -> bool {
        receipt.linked_alias.is_none()
            && target.scope == Scope::User
            && harnesses::catalog::delivery_path(resource, target).is_some_and(|path| {
                !super::copy_files::same_path(&path, Path::new(&receipt.artifact_root))
            })
    }

    /// Records `saved`, the edited bytes of the former copy `receipt` just kept in the Library,
    /// as what that copy holds. It is Kitling's unedited copy again, so the delivery that follows
    /// writes the plain-named one and then removes exactly these bytes; interrupted, the next
    /// pass does the same.
    pub(super) fn settle_former_copy(
        &self,
        receipt: &InstallationReceipt,
        saved: &[DiscoveryFile],
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        let root = Path::new(&receipt.artifact_root);
        let single_file = receipt
            .files
            .first()
            .filter(|file| Path::new(&file.absolute_path) == root);
        let files = saved
            .iter()
            .filter(|file| !crate::edit_review::is_noise(&file.manifest.relative_path))
            .map(|file| {
                let relative_path =
                    single_file.map_or(&file.manifest.relative_path, |file| &file.relative_path);
                let path = if single_file.is_some() {
                    root.to_path_buf()
                } else {
                    root.join(relative_path)
                };
                ReceiptFile {
                    relative_path: relative_path.clone(),
                    absolute_path: path.to_string_lossy().into_owned(),
                    digest: file.manifest.digest.clone(),
                    executable: file.manifest.executable,
                }
            })
            .collect::<Vec<_>>();
        let digest = receipt_digest(&files);
        self.with_authoritative_index_store(|store| {
            let mut snapshot = store.authoritative_metadata_snapshot()?;
            if let Some(stored) = snapshot
                .installation_receipts
                .iter_mut()
                .find(|stored| stored.id == receipt.id)
            {
                stored.files.clone_from(&files);
                stored.digest.clone_from(&digest);
                stored.status = InstallationStatus::InSync;
            }
            store.publish_authoritative_receipts(
                &snapshot,
                &format!("former-copy-{}-{}", receipt.id, operation.ledger_id()),
            )
        })
        .map(drop)
    }
}

/// The digest a receipt of a copy holding `files` records.
pub(super) fn receipt_digest(files: &[ReceiptFile]) -> String {
    target_fingerprint(
        &files
            .iter()
            .map(|file| TargetArtifactEntry {
                path: file.absolute_path.clone(),
                digest: file.digest.clone(),
                executable: file.executable,
                kind: TargetEntryKind::File,
                size: 0,
            })
            .collect::<Vec<_>>(),
    )
}

/// Whether `source` is a real copy in Kitling's former plugin folder whose item the harness has
/// in sync outside it.
fn is_replaced_copy(
    environment: &HarnessEnvironment,
    resource: &Resource,
    source: &NativeSourceRef,
    receipts: &[InstallationReceipt],
) -> bool {
    source.scope == Scope::User
        && source.status != SourceStatus::Missing
        && is_in_kitling_folder(environment, Path::new(&source.logical_path))
        // The person's own link stays where they made it.
        && !std::fs::symlink_metadata(&source.logical_path)
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        && has_in_sync_copy(environment, resource, source, receipts)
}

fn has_in_sync_copy(
    environment: &HarnessEnvironment,
    resource: &Resource,
    source: &NativeSourceRef,
    receipts: &[InstallationReceipt],
) -> bool {
    let delivered = receipts.iter().any(|receipt| {
        receipt.resource_id == resource.id
            && (receipt.harness, receipt.scope) == (source.harness, Scope::User)
            && receipt.status == InstallationStatus::InSync
            && !is_in_kitling_folder(environment, Path::new(&receipt.artifact_root))
    });
    // A folder of the person's own delivered in place has no receipt: it is in sync once its
    // last delivery was the Resource as it is now.
    delivered
        || resource.sources.iter().any(|other| {
            other.harness == source.harness
                && other.scope == Scope::User
                && other.status != SourceStatus::Missing
                && other.delivered_bundle_digest.as_deref() == Some(resource.bundle_digest.as_str())
                && !is_in_kitling_folder(environment, Path::new(&other.logical_path))
        })
}
