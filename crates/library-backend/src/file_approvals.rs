//! When file approvals are recorded and pruned around mutations, and the approval mutations.
//!
//! The user's own files are approved as they arrive. Nothing an agent or the command line writes
//! is approved anew.

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::{
    discovery::DiscoveryCandidate,
    identifiers::ResourceId,
    trust::{ApprovalKind, FileApproval},
};
use engine::{
    install_preview::ApprovalReview,
    mutation_effects::{MutationEffects, SettledApprovals},
    mutations::{LibraryMutation, MutationOutcome},
    operation::{ActorKind, OperationContext},
};
use harnesses::{
    capabilities::Capabilities,
    file_approvals::needs_approvals,
    trust_flags::{entrypoint_capabilities, file_capabilities},
};
use storage::{LibraryError, library_store::file_approvals::now_ms};

fn entrypoint_values(resource: &domain::resource::Resource) -> Capabilities {
    entrypoint_capabilities(resource.kind, &resource.entrypoint_content)
}

impl SqliteLibraryBackend {
    /// `candidate` is a native copy the user made. A Resource withheld by an untrusted Project
    /// gets no approvals.
    pub(super) fn approve_native_files(
        &self,
        resource_id: &ResourceId,
        candidate: &DiscoveryCandidate,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            let Some((resource, bundle)) = store.resource_with_files(resource_id.as_str())? else {
                return Ok(());
            };
            if !store.withholding_projects(&resource)?.is_empty() {
                return store.prune_file_approvals(&resource);
            }
            store.approve_user_files(&crate::RULES, &resource, &bundle, |approval| {
                candidate.item.files.iter().any(|file| {
                    (file.relative_path.as_str(), file.digest.as_str())
                        == (approval.path.as_str(), approval.digest.as_str())
                        && (approval.kind == ApprovalKind::Permissions || file.executable)
                })
            })
        })?;
        Ok(())
    }

    pub(super) fn approve_adopted_files(
        &self,
        resource: &domain::resource::Resource,
        candidate: &DiscoveryCandidate,
    ) -> Result<(), SqliteLibraryBackendError> {
        if needs_approvals(resource) {
            return self.approve_native_files(&resource.id, candidate);
        }
        self.with_index_store(|store| store.prune_file_approvals(resource))?;
        Ok(())
    }

    fn approve_written(
        &self,
        resource_ids: &[ResourceId],
        made_by_user: impl Fn(&domain::resource::Resource, &FileApproval) -> bool,
    ) -> Result<(), SqliteLibraryBackendError> {
        for resource_id in resource_ids {
            self.with_index_store(|store| {
                let Some((resource, bundle)) = store.resource_with_files(resource_id.as_str())?
                else {
                    return Ok(());
                };
                store.approve_user_files(&crate::RULES, &resource, &bundle, |approval| {
                    made_by_user(&resource, approval)
                })
            })?;
        }
        Ok(())
    }

    pub(super) fn approved_permissions_before(
        &self,
        mutation: &LibraryMutation,
        operation: &OperationContext,
    ) -> Option<Capabilities> {
        let resource_id = match mutation {
            LibraryMutation::UpdateResource { input, .. } => &input.id,
            LibraryMutation::UseHarnessCopy { resource_id, .. } => resource_id,
            _ => return None,
        };
        if operation.actor().kind() == ActorKind::Cli {
            return None;
        }
        self.with_projection_index_store(|store| {
            let Some((resource, bundle)) = store.resource_with_files(resource_id.as_str())? else {
                return Ok(None);
            };
            let Some(manifest) = resource
                .files
                .iter()
                .find(|file| file.relative_path == resource.entrypoint_path)
            else {
                return Ok(None);
            };
            let approved = store.file_approvals(resource.id.as_str())?.approves(
                &manifest.relative_path,
                &manifest.digest,
                ApprovalKind::Permissions,
            );
            let content = bundle
                .files()
                .iter()
                .find(|file| file.relative_path == resource.entrypoint_path)
                .map_or_default(|file| file.content.as_slice());
            let values = file_capabilities(
                resource.kind,
                &resource.entrypoint_path,
                &resource.entrypoint_path,
                content,
            );
            Ok(approved.then_some(values))
        })
        .ok()
        .flatten()
    }

    /// A failure is logged, not returned: a missing approval only withholds (fails closed), and a
    /// stale one names a digest that no longer exists.
    ///
    /// Nothing an edit or restore writes is approved anew, even in the app, because the app also
    /// saves agent proposals and restores revisions an agent may have written.
    pub(super) fn settle_file_approvals(
        &self,
        mutation: &LibraryMutation,
        effects: &MutationEffects,
        approved_before: Option<&Capabilities>,
    ) {
        let written = &effects.approvals;
        let result = match mutation.settled_approvals() {
            SettledApprovals::Unchanged => Ok(()),
            SettledApprovals::CarriedWhenUnchanged => {
                self.approve_written(written, |resource, approval| {
                    approved_before.is_some_and(|before| {
                        approval.kind == ApprovalKind::Permissions
                            && approval.path == resource.entrypoint_path
                            // Values compare in full (`CapabilityField::canonical`); unreadable
                            // text has no value to compare, so it never carries.
                            && *before != Capabilities::Unreadable
                            && entrypoint_values(resource) == *before
                    })
                })
            }
            // A resolve (or taking an update it did not take) records what was allowed in its own
            // transaction; afterwards only approvals for bytes no longer present go.
            SettledApprovals::Pruned => self.approve_written(written, |_, _| false),
            // Allow approves the entrypoint permissions it just wrote, the user's own yes.
            SettledApprovals::AllowedByRequest => {
                self.approve_written(written, super::agent_changes::allowed_by_request)
            }
            SettledApprovals::All => self.approve_written(written, |_, _| true),
        };
        if let Err(error) = result {
            tracing::warn!(error = %error, "file approvals could not be settled after a mutation");
        }
    }

    pub(super) fn approve_files(
        &self,
        resource_id: &ResourceId,
        approvals: &[FileApproval],
        request_id: Option<&str>,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            let (resource, bundle) = store
                .resource_with_files(resource_id.as_str())?
                .ok_or_else(|| {
                    LibraryError::NotFound(format!("resource {resource_id} was not found"))
                })?;
            store.approve_files(
                &crate::RULES,
                &resource,
                &bundle,
                approvals,
                now_ms(),
                request_id,
            )
        })?;
        Ok(MutationOutcome::Resource {
            resource_id: resource_id.clone(),
        })
    }

    /// Takes back any approval of the same files.
    pub(super) fn decline_files(
        &self,
        resource_id: &ResourceId,
        declines: &[FileApproval],
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            let (resource, bundle) = store
                .resource_with_files(resource_id.as_str())?
                .ok_or_else(|| {
                    LibraryError::NotFound(format!("resource {resource_id} was not found"))
                })?;
            store.decline_files(&crate::RULES, &resource, &bundle, declines, now_ms())
        })?;
        Ok(MutationOutcome::Resource {
            resource_id: resource_id.clone(),
        })
    }

    pub(super) fn approval_review(
        &self,
        resource_id: &ResourceId,
    ) -> Result<ApprovalReview, SqliteLibraryBackendError> {
        self.with_projection_index_store(|store| {
            let (resource, bundle) = store
                .resource_with_files(resource_id.as_str())?
                .ok_or_else(|| {
                    LibraryError::NotFound(format!("resource {resource_id} was not found"))
                })?;
            let decisions = store.awaiting_approval(&crate::RULES, &resource, &bundle)?;
            Ok(ApprovalReview {
                resource_id: resource.id.clone(),
                name: resource.name.clone(),
                bundle_digest: resource.bundle_digest.clone(),
                decisions,
            })
        })
    }

    pub(super) fn include_target(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            store.include_delivery_target(resource_id.as_str(), target_id)
        })?;
        Ok(MutationOutcome::Resource {
            resource_id: resource_id.clone(),
        })
    }
}
