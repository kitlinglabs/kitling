//! When file approvals are recorded and pruned around mutations, and the approval mutations.
//!
//! The user's own files are approved as they arrive: a native copy adopted from a harness folder
//! (its executables and capability fields, since the user made them so), a Project's files when
//! the user trusts it, what the user writes in the app (an edited entrypoint, a restored
//! revision), what the user allows on review, and the permissions an agent asked for once the
//! user allows them. Nothing an agent or the command line writes is approved anew here (an
//! agent's edit only keeps the approval of values it left as they were). What the user declines is
//! remembered the same way, so it stops waiting. Every Resource change prunes approvals and
//! declines whose digest is no longer current.

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::{
    discovery::DiscoveryCandidate,
    identifiers::ResourceId,
    trust::{ApprovalKind, FileApproval},
};
use engine::{
    install_preview::ApprovalReview,
    mutations::{LibraryMutation, MutationOutcome},
    operation::{ActorKind, OperationContext},
};
use harnesses::{
    capabilities::Capabilities,
    file_approvals::needs_approvals,
    trust_flags::{entrypoint_capabilities, file_capabilities},
};
use storage::{LibraryError, library_store::file_approvals::now_ms};

/// The capability values of a Resource's current entrypoint.
fn entrypoint_values(resource: &domain::resource::Resource) -> Capabilities {
    entrypoint_capabilities(resource.kind, &resource.entrypoint_content)
}

impl SqliteLibraryBackend {
    /// Approves the files of `resource_id` that `candidate` (a native copy the user made) holds
    /// at the same digest, executable natively for an executable. A Resource withheld by an
    /// untrusted Project gets no approvals.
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

    /// [`Self::approve_native_files`] for a Resource native adoption just returned, with its
    /// entrypoint loaded. A Resource whose delivery depends on no approval (no executable, no
    /// entrypoint capability fields or unreadable frontmatter, no capability file, by its
    /// manifest and entrypoint) has nothing to approve: it is only pruned, without reading and
    /// verifying its files.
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

    /// Approves, for each Resource, the approvable files `made_by_user` accepts, and prunes.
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

    /// The approved permission values of the Resource an app or agent edit is about to change,
    /// so the edit can carry that approval to its new bytes when it leaves the values as they
    /// were (an agent's edit holds back any it adds; see `agent_changes`). `None` for anything
    /// else, or a Resource whose permissions are not approved.
    pub(super) fn approved_permissions_before(
        &self,
        mutation: &LibraryMutation,
        operation: &OperationContext,
    ) -> Option<Capabilities> {
        let LibraryMutation::UpdateResource { input, .. } = mutation else {
            return None;
        };
        if operation.actor().kind() == ActorKind::Cli {
            return None;
        }
        self.with_projection_index_store(|store| {
            let Some((resource, bundle)) = store.resource_with_files(input.id.as_str())? else {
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
                .map(|file| file.content.as_slice())
                .unwrap_or_default();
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

    /// Records the approvals a committed mutation implies and prunes superseded ones. A failure
    /// is logged, not returned: a missing approval only withholds (fails closed), and a stale
    /// one names a digest that no longer exists.
    ///
    /// Nothing an edit or restore writes is approved anew, even in the app, because the app also
    /// saves agent proposals and restores revisions an agent may have written. An app edit that
    /// leaves already approved permission values as they were carries their approval to the new
    /// entrypoint (`approved_before`); a restore keeps the approvals its files already had.
    /// Everything else waits for the approval review on the Resource page.
    pub(super) fn settle_file_approvals(
        &self,
        mutation: &LibraryMutation,
        outcome: &MutationOutcome,
        approved_before: Option<&Capabilities>,
    ) {
        let written = |outcome: &MutationOutcome| match outcome {
            MutationOutcome::Resource { resource_id }
            | MutationOutcome::ResourceCommitted { resource_id, .. } => {
                vec![resource_id.clone()]
            }
            _ => Vec::new(),
        };
        let result =
            match mutation {
                LibraryMutation::CreateResource { .. }
                | LibraryMutation::CreateHarnessInstruction { .. }
                | LibraryMutation::UpdateResource { .. }
                | LibraryMutation::ImportResource { .. }
                | LibraryMutation::RestoreRevision { .. } => {
                    self.approve_written(&written(outcome), |resource, approval| {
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
                // A resolve (or taking an update it did not take) records what was allowed in its
                // own transaction; afterwards only approvals for bytes no longer present go.
                LibraryMutation::ResolveUpstream { .. }
                | LibraryMutation::UseSourceVersion { .. } => match outcome {
                    MutationOutcome::UpstreamCommitted { resource_ids, .. } => {
                        self.approve_written(resource_ids, |_, _| false)
                    }
                    _ => Ok(()),
                },
                // Allow approves the entrypoint permissions it just wrote, the user's own yes.
                LibraryMutation::AllowRequestedPermissions { .. } => self
                    .approve_written(&written(outcome), super::agent_changes::allowed_by_request),
                LibraryMutation::TrustProject { .. } => match outcome {
                    MutationOutcome::ProjectTrusted { resource_ids, .. } => {
                        self.approve_written(resource_ids, |_, _| true)
                    }
                    _ => Ok(()),
                },
                _ => Ok(()),
            };
        if let Err(error) = result {
            tracing::warn!(error = %error, "file approvals could not be settled after a mutation");
        }
    }

    /// Approves files of one Resource at their reviewed digests, consuming the command-line
    /// trust request it answers.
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

    /// Remembers the user's Don't allow for files of one Resource at their current digests,
    /// taking back any approval of the same files.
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

    /// The files of one Resource that wait for the user's approval.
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

    /// Lets automatic delivery reach a Target the user deselected at install again.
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
