//! Echoes: Resources adopted by mistake from Kitling's own delivered copies.
//!
//! Before discovery hid a delivered copy from every Harness that reads its folder (Cursor, Pi
//! and `DeepSeek` read Codex's `~/.agents/skills`), such a copy could be adopted back as a new
//! Resource (`agent-browser-2`), which was then delivered again. A strict pass after each
//! observation removes those echoes: their own deliveries leave, while their sources (another
//! Resource's delivered copy, or Kitling's plugin folder) stay on disk and only stop being
//! tracked.

use std::path::Path;

use domain::{
    installation::InstallationReceipt,
    reconciliation::receipt_holds_manifest,
    resource::{Resource, ResourceOrigin},
};
use engine::{
    applications::OperationResult, ids::LibraryId, insights::deletion::DeletionArtifactState,
    insights::deletion::ResourceDeletionPlan, mutations::LibraryMutation,
    operation::OperationContext,
};
use harnesses::{inventory::HarnessEnvironment, spec::registry::HarnessRegistry};

use super::{SqliteLibraryBackend, SqliteLibraryBackendError, source_reconciliation};

/// Whether `resource` is an echo of another Resource's delivery: adopted from a harness and
/// never changed since, with its files exactly what Kitling delivered for another Resource,
/// and every source at that other Resource's delivered copy or inside Kitling's plugin folder.
/// `recoverable_digests` are the bundle digests of its revisions.
pub(crate) fn is_delivery_echo(
    resource: &Resource,
    receipts: &[InstallationReceipt],
    environment: &HarnessEnvironment,
    recoverable_digests: &[String],
) -> bool {
    resource.origin == ResourceOrigin::AdoptedFromHarness
        && !resource.sources.is_empty()
        && recoverable_digests
            .iter()
            .all(|digest| digest == resource.bundle_digest.as_str())
        && echo_shape(resource, receipts, environment)
}

/// The checks of [`is_delivery_echo`] that need no revision history.
fn echo_shape(
    resource: &Resource,
    receipts: &[InstallationReceipt],
    environment: &HarnessEnvironment,
) -> bool {
    if resource.origin != ResourceOrigin::AdoptedFromHarness || resource.sources.is_empty() {
        return false;
    }
    let delivered = receipts
        .iter()
        .filter(|receipt| {
            receipt.resource_id != resource.id && receipt_holds_manifest(receipt, &resource.files)
        })
        .collect::<Vec<_>>();
    if delivered.is_empty() {
        return false;
    }
    resource.sources.iter().all(|source| {
        let logical = source_reconciliation::logical_artifact_path(&source.logical_path);
        delivered.iter().any(|receipt| {
            source_reconciliation::logical_artifact_path(&receipt.artifact_root) == logical
        }) || in_kitling_plugin(environment, Path::new(&logical))
            || in_kitling_plugin(environment, Path::new(&source.real_path))
    })
}

fn in_kitling_plugin(environment: &HarnessEnvironment, path: &Path) -> bool {
    HarnessRegistry::current()
        .specs()
        .any(|spec| spec.is_in_plugin(environment, path))
}

impl SqliteLibraryBackend {
    /// Whether `resource` is an echo now, read under the deletion's write session.
    pub(super) fn is_own_delivery_echo(
        &self,
        resource: &Resource,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let receipts = self.with_authoritative_index_store_locked(|store| {
            store
                .authoritative_metadata_snapshot()
                .map(|snapshot| snapshot.installation_receipts)
        })?;
        if !echo_shape(resource, &receipts, &self.harness_environment) {
            return Ok(false);
        }
        let digests = self.with_authoritative_index_store_locked(|store| {
            store.recoverable_bundle_digests(&resource.id)
        })?;
        Ok(is_delivery_echo(
            resource,
            &receipts,
            &self.harness_environment,
            &digests,
        ))
    }

    /// Removes every echo whose own deliveries can leave as reviewed, each as its own Resource
    /// deletion that leaves its sources' files alone. Returns whether any was removed.
    pub(super) fn remove_delivery_echoes(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let snapshot = self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        let mut removed = false;
        let candidates = snapshot
            .resources
            .iter()
            .filter(|resource| {
                echo_shape(
                    resource,
                    &snapshot.installation_receipts,
                    &self.harness_environment,
                )
            })
            .collect::<Vec<_>>();
        for resource in candidates {
            let digests =
                self.with_index_store(|store| store.recoverable_bundle_digests(&resource.id))?;
            if !is_delivery_echo(
                resource,
                &snapshot.installation_receipts,
                &self.harness_environment,
                &digests,
            ) {
                continue;
            }
            let Some(plan) = self.echo_deletion_plan(resource)? else {
                continue;
            };
            let deletion = LibraryMutation::DeleteResource {
                plan: Box::new(plan),
            };
            match self.execute_mutation(library, &deletion, &operation.ledger_step()) {
                Ok(OperationResult::Completed(_)) => {
                    tracing::info!(
                        resource_id = %resource.id,
                        slug = %resource.slug,
                        "removed a Resource adopted from Kitling's own delivered copy"
                    );
                    removed = true;
                }
                Ok(OperationResult::Cancelled) => return Ok(removed),
                Err(error) => tracing::warn!(
                    resource_id = %resource.id,
                    error = %error,
                    "could not remove a Resource adopted from Kitling's own delivered copy"
                ),
            }
        }
        Ok(removed)
    }

    /// The deletion of an echo that removes only its own delivered copies, or `None` while one
    /// of them cannot leave as reviewed (the user changed it, say).
    fn echo_deletion_plan(
        &self,
        resource: &Resource,
    ) -> Result<Option<ResourceDeletionPlan>, SqliteLibraryBackendError> {
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata(&resource.id)?;
        let Some(head) = self.with_index_store(|store| store.resource_head(&resource.id))? else {
            return Ok(None);
        };
        let mut plan = self.resource_deletion_plan(
            &resource,
            head.revision_id,
            &projects,
            &targets,
            &installations,
        );
        if plan.artifacts.iter().any(|artifact| {
            !artifact.source_ids.is_empty() && !artifact.installation_ids.is_empty()
        }) {
            return Ok(None);
        }
        plan.artifacts
            .retain(|artifact| artifact.source_ids.is_empty());
        let removable = plan
            .artifacts
            .iter()
            .chain(&plan.linked_aliases)
            .all(|artifact| {
                matches!(
                    artifact.state,
                    DeletionArtifactState::Clean | DeletionArtifactState::Missing
                )
            });
        Ok(removable.then_some(plan))
    }
}
