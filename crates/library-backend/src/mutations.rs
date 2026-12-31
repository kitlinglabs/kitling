//! Mutation ledger encoding and execution for the `SQLite` backend.

use domain::identifiers::ResourceId;
use engine::ids::LibraryId;
use engine::mutations::{LibraryMutation, RefusedResource, TagChange};
use std::path::Path;
use storage::library_store::agent_lookup::CreateIdempotencyRecord;
use storage::{
    LibraryError,
    authoring::{IdempotentCreate, ResourceAuthoring, project_paths_equivalent},
};

use super::agent_changes::{hold_back_agent_create, revision_origin};
use super::{
    MutationOutcome, OperationContext, SqliteLibraryBackend, SqliteLibraryBackendError,
    operation_kinds,
};

#[derive(Clone, Copy)]
enum MutationLedgerSpec {
    Recorded {
        kind: &'static str,
        evidence: &'static str,
    },
    Removal,
    Composite(&'static str),
}

/// Single declaration of each [`LibraryMutation`]'s tracing name, ledger `kind`, and `"mutation"`
/// evidence tag. Every recorded variant names its strings through [`operation_kinds`], so kind
/// and evidence cannot drift apart.
#[expect(
    clippy::too_many_lines,
    reason = "exhaustive single-source table of all LibraryMutation variants"
)]
const fn mutation_meta(mutation: &LibraryMutation) -> (&'static str, MutationLedgerSpec) {
    use MutationLedgerSpec::{Composite, Recorded, Removal};
    use operation_kinds as ok;
    match mutation {
        LibraryMutation::CreateHarnessInstruction { .. } => (
            "create_harness_instruction",
            Recorded {
                kind: ok::CREATE_RESOURCE,
                evidence: ok::CREATE_HARNESS_INSTRUCTION,
            },
        ),
        LibraryMutation::CreateResource { .. } => (
            "create_resource",
            Recorded {
                kind: ok::CREATE_RESOURCE,
                evidence: ok::CREATE_RESOURCE,
            },
        ),
        LibraryMutation::UpdateResource { .. } => (
            "update_resource",
            Recorded {
                kind: ok::UPDATE_RESOURCE,
                evidence: ok::UPDATE_RESOURCE,
            },
        ),
        LibraryMutation::RestoreRevision { .. } => (
            "restore_revision",
            Recorded {
                kind: ok::RESTORE_REVISION,
                evidence: ok::RESTORE_REVISION,
            },
        ),
        LibraryMutation::SaveAttempt { .. } => (
            "save_attempt",
            Recorded {
                kind: ok::SAVE_ATTEMPT,
                evidence: ok::SAVE_ATTEMPT,
            },
        ),
        LibraryMutation::PublishAttempt { .. } => (
            "publish_attempt",
            Recorded {
                kind: ok::PUBLISH_ATTEMPT,
                evidence: ok::PUBLISH_ATTEMPT,
            },
        ),
        LibraryMutation::SaveEvalSuite { .. } => (
            "save_eval_suite",
            Recorded {
                kind: ok::UPDATE_RESOURCE,
                evidence: ok::SAVE_EVAL_SUITE,
            },
        ),
        LibraryMutation::ImportResource { .. } => (
            "import_resource",
            Recorded {
                kind: ok::IMPORT_RESOURCE,
                evidence: ok::IMPORT_RESOURCE,
            },
        ),
        LibraryMutation::AddProject { .. } => (
            "add_project",
            Recorded {
                kind: ok::ADD_PROJECT,
                evidence: ok::ADD_PROJECT,
            },
        ),
        LibraryMutation::RemoveProject { .. } => (
            "remove_project",
            Recorded {
                kind: ok::REMOVE_PROJECT,
                evidence: ok::REMOVE_PROJECT,
            },
        ),
        LibraryMutation::TrustProject { .. } => (
            "trust_project",
            Recorded {
                kind: ok::TRUST_PROJECT,
                evidence: ok::TRUST_PROJECT,
            },
        ),
        LibraryMutation::AdoptNativeResources { .. } => (
            "adopt_native_resources",
            Recorded {
                kind: ok::ADOPT_NATIVE_RESOURCES,
                evidence: ok::ADOPT_NATIVE_RESOURCES,
            },
        ),
        LibraryMutation::Install { .. } => (
            "install",
            Recorded {
                kind: ok::INSTALL,
                evidence: ok::INSTALL,
            },
        ),
        LibraryMutation::InstallLinkedGroup { .. } => (
            "install_linked_group",
            Recorded {
                kind: ok::INSTALL_LINKED_GROUP,
                evidence: ok::INSTALL_LINKED_GROUP,
            },
        ),
        LibraryMutation::RemoveAvailability { .. } => ("remove_availability", Removal),
        LibraryMutation::DeleteResource { .. } => ("delete_resource", Removal),
        LibraryMutation::DeleteResources { .. } => (
            "delete_resources",
            Composite("a deletion run is recorded as each Resource's deletion"),
        ),
        LibraryMutation::ResolveRecovery { .. } => (
            "resolve_recovery",
            Recorded {
                kind: ok::RESOLVE_RECOVERY,
                evidence: ok::RESOLVE_RECOVERY,
            },
        ),
        LibraryMutation::ExportPortablePackage { .. } => (
            "export_portable_package",
            Recorded {
                kind: ok::EXPORT_PORTABLE_PACKAGE,
                evidence: ok::EXPORT_PORTABLE_PACKAGE,
            },
        ),
        LibraryMutation::ImportPortablePackage { .. } => (
            "import_portable_package",
            Recorded {
                kind: ok::IMPORT_PORTABLE_PACKAGE,
                evidence: ok::IMPORT_PORTABLE_PACKAGE,
            },
        ),
        LibraryMutation::ClearActivityHistory { .. } => (
            "clear_activity_history",
            Recorded {
                kind: ok::CLEAR_ACTIVITY_HISTORY,
                evidence: ok::CLEAR_ACTIVITY_HISTORY,
            },
        ),
        LibraryMutation::KeepResources { .. } => (
            "keep_resources",
            Recorded {
                kind: ok::INCLUDE_TARGET,
                evidence: ok::KEEP_RESOURCE,
            },
        ),
        LibraryMutation::UnkeepResources { .. } => (
            "unkeep_resources",
            Recorded {
                kind: ok::INCLUDE_TARGET,
                evidence: ok::UNKEEP_RESOURCE,
            },
        ),
        LibraryMutation::TurnOff { .. } => (
            "turn_off",
            Recorded {
                kind: ok::TURN_OFF,
                evidence: ok::TURN_OFF,
            },
        ),
        LibraryMutation::TurnOn { .. } => (
            "turn_on",
            Recorded {
                kind: ok::TURN_ON,
                evidence: ok::TURN_ON,
            },
        ),
        LibraryMutation::TrashOffCopies { .. } => (
            "trash_off_copies",
            Recorded {
                kind: ok::TURN_OFF,
                evidence: ok::TRASH_OFF_COPIES,
            },
        ),
        LibraryMutation::ImportFolder { .. } => (
            "import_folder",
            Recorded {
                kind: ok::IMPORT_FOLDER,
                evidence: ok::IMPORT_FOLDER,
            },
        ),
        LibraryMutation::ReplaceWithFolder { .. } => (
            "replace_with_folder",
            Recorded {
                kind: ok::IMPORT_FOLDER,
                evidence: ok::REPLACE_WITH_FOLDER,
            },
        ),
        LibraryMutation::ApproveFiles { .. } => (
            "approve_files",
            Recorded {
                kind: ok::APPROVE_FILES,
                evidence: ok::APPROVE_FILES,
            },
        ),
        // Don't allow answers the same questions as Allow, recorded under the same kind.
        LibraryMutation::DeclineFiles { .. } => (
            "decline_files",
            Recorded {
                kind: ok::APPROVE_FILES,
                evidence: ok::DECLINE_FILES,
            },
        ),
        LibraryMutation::IncludeTarget { .. } => (
            "include_target",
            Recorded {
                kind: ok::INCLUDE_TARGET,
                evidence: ok::INCLUDE_TARGET,
            },
        ),
        // Keep is the other half of a delivery choice, recorded under the same kind.
        LibraryMutation::ExcludeTarget { .. } => (
            "exclude_target",
            Recorded {
                kind: ok::INCLUDE_TARGET,
                evidence: ok::EXCLUDE_TARGET,
            },
        ),
        LibraryMutation::RemoveLink { .. } => (
            "remove_link",
            Recorded {
                kind: ok::INCLUDE_TARGET,
                evidence: ok::REMOVE_LINK,
            },
        ),
        LibraryMutation::ReplaceInstructionFile { .. } => (
            "replace_instruction_file",
            Composite("a replaced instruction file is recorded as its install"),
        ),
        LibraryMutation::SyncCopies { .. } => (
            "sync_copies",
            Composite("a synced copy is recorded as its installs"),
        ),
        LibraryMutation::UseHarnessCopy { .. } => (
            "use_harness_copy",
            Recorded {
                kind: ok::UPDATE_RESOURCE,
                evidence: ok::USE_HARNESS_COPY,
            },
        ),
        LibraryMutation::InstallFromUpstream { .. } => (
            "install_from_upstream",
            Recorded {
                kind: ok::INSTALL_FROM_UPSTREAM,
                evidence: ok::INSTALL_FROM_UPSTREAM,
            },
        ),
        LibraryMutation::ResolveUpstream { .. } => (
            "resolve_upstream",
            Recorded {
                kind: ok::RESOLVE_UPSTREAM,
                evidence: ok::RESOLVE_UPSTREAM,
            },
        ),
        LibraryMutation::AddUpstreamMembers { .. } => (
            "add_upstream_members",
            Recorded {
                kind: ok::RESOLVE_UPSTREAM,
                evidence: ok::ADD_UPSTREAM_MEMBERS,
            },
        ),
        LibraryMutation::StopUpstreamUpdates { .. } => (
            "stop_upstream_updates",
            Recorded {
                kind: ok::STOP_UPSTREAM_UPDATES,
                evidence: ok::STOP_UPSTREAM_UPDATES,
            },
        ),
        LibraryMutation::SetUpstreamUpdates { .. } => (
            "set_upstream_updates",
            Recorded {
                kind: ok::STOP_UPSTREAM_UPDATES,
                evidence: ok::SET_UPSTREAM_UPDATES,
            },
        ),
        LibraryMutation::UseSourceVersion { .. } => (
            "use_source_version",
            Recorded {
                kind: ok::RESOLVE_UPSTREAM,
                evidence: ok::USE_SOURCE_VERSION,
            },
        ),
        LibraryMutation::RemoveUpstreamSource { .. } => (
            "remove_upstream_source",
            Recorded {
                kind: ok::REMOVE_UPSTREAM_SOURCE,
                evidence: ok::REMOVE_UPSTREAM_SOURCE,
            },
        ),
        LibraryMutation::AllowRequestedPermissions { .. } => (
            "allow_requested_permissions",
            Recorded {
                kind: ok::APPROVE_FILES,
                evidence: ok::ALLOW_REQUESTED_PERMISSIONS,
            },
        ),
        LibraryMutation::ChangeTags { change } => (
            "change_tags",
            Recorded {
                kind: ok::TAG_RESOURCES,
                evidence: match change {
                    TagChange::Add { .. } => ok::TAG_RESOURCES,
                    TagChange::Remove { .. } => ok::UNTAG_RESOURCES,
                    TagChange::Rename { .. } => ok::RENAME_TAG,
                    TagChange::Delete { .. } => ok::REMOVE_TAG,
                },
            },
        ),
    }
}

pub(crate) const fn mutation_name(mutation: &LibraryMutation) -> &'static str {
    mutation_meta(mutation).0
}

#[allow(clippy::too_many_lines)]
pub(crate) fn mutation_ledger_details(
    mutation: &LibraryMutation,
) -> Result<(&'static str, String), SqliteLibraryBackendError> {
    let (kind, evidence) = match mutation_meta(mutation).1 {
        MutationLedgerSpec::Recorded { kind, evidence } => (kind, evidence),
        MutationLedgerSpec::Removal => {
            return super::recovery::removal_ledger_details(mutation)?.ok_or_else(|| {
                super::recovery::invalid_recovery_details("removal evidence is missing")
            });
        }
        MutationLedgerSpec::Composite(reason) => {
            return Err(SqliteLibraryBackendError::invalid(reason));
        }
    };
    let value = match mutation {
        LibraryMutation::CreateHarnessInstruction { harness, .. } => serde_json::json!({
            "mutation": evidence,
            "harness": harness,
        }),
        LibraryMutation::CreateResource { project_id, .. } => serde_json::json!({
            "mutation": evidence,
            "projectId": project_id,
        }),
        LibraryMutation::UpdateResource { .. }
        | LibraryMutation::ImportResource { .. }
        | LibraryMutation::AddProject { .. }
        | LibraryMutation::AdoptNativeResources { .. }
        | LibraryMutation::ResolveRecovery { .. }
        | LibraryMutation::ExportPortablePackage { .. }
        | LibraryMutation::ImportPortablePackage { .. } => {
            serde_json::json!({ "mutation": evidence })
        }
        LibraryMutation::RestoreRevision {
            resource_id,
            revision_id,
            expected_head_revision_id,
        } => serde_json::json!({
            "mutation": evidence,
            "resourceId": resource_id.as_str(),
            "revisionId": revision_id.as_str(),
            "expectedHeadRevisionId": expected_head_revision_id.as_str(),
        }),
        LibraryMutation::UseHarnessCopy {
            resource_id,
            target_id,
            digest,
            expected_head_revision_id,
        } => serde_json::json!({
            "mutation": evidence,
            "resourceId": resource_id.as_str(),
            "targetId": target_id,
            "copyDigest": digest,
            "expectedHeadRevisionId": expected_head_revision_id.as_str(),
        }),
        LibraryMutation::SaveAttempt { input, .. } => serde_json::json!({
            "mutation": evidence,
            "resourceId": input.id.as_str(),
        }),
        LibraryMutation::PublishAttempt {
            resource_id,
            revision_id,
            ..
        } => serde_json::json!({
            "mutation": evidence,
            "resourceId": resource_id.as_str(),
            "revisionId": revision_id.as_str(),
        }),
        LibraryMutation::SaveEvalSuite {
            resource_id, files, ..
        } => serde_json::json!({
            "mutation": evidence,
            "resourceId": resource_id.as_str(),
            "files": files.len(),
        }),
        LibraryMutation::RemoveProject { project_id } => serde_json::json!({
            "mutation": evidence,
            "projectId": project_id,
        }),
        LibraryMutation::TrustProject {
            project_id,
            resources,
            scripts,
        } => serde_json::json!({
            "mutation": evidence,
            "projectId": project_id,
            "resourceCount": resources.len(),
            "scriptCount": scripts.len(),
        }),
        LibraryMutation::Install { plan } => serde_json::json!({
            "mutation": evidence,
            "plan": plan,
        }),
        LibraryMutation::InstallLinkedGroup { plan } => serde_json::json!({
            "mutation": evidence,
            "plan": plan,
        }),
        LibraryMutation::ClearActivityHistory { effective_at_ms } => serde_json::json!({
            "mutation": evidence,
            "effectiveAtMs": effective_at_ms,
        }),
        LibraryMutation::KeepResources { resources } => serde_json::json!({
            "mutation": evidence,
            "resources": resources
                .iter()
                .map(|kept| serde_json::json!({
                    "resourceId": kept.resource_id.as_str(),
                    "bundleDigest": kept.bundle_digest.as_str(),
                }))
                .collect::<Vec<_>>(),
        }),
        LibraryMutation::UnkeepResources { resource_ids }
        | LibraryMutation::TurnOff { resource_ids }
        | LibraryMutation::TurnOn { resource_ids }
        | LibraryMutation::TrashOffCopies { resource_ids } => serde_json::json!({
            "mutation": evidence,
            "resourceIds": resource_ids.iter().map(ResourceId::as_str).collect::<Vec<_>>(),
        }),
        LibraryMutation::ImportFolder { reviewed, .. } => serde_json::json!({
            "mutation": evidence,
            "allowedCount": reviewed.allowed.len(),
            "declinedCount": reviewed.declined.len(),
        }),
        LibraryMutation::ReplaceWithFolder {
            resource_id,
            reviewed,
            ..
        } => serde_json::json!({
            "mutation": evidence,
            "resourceId": resource_id.as_str(),
            "allowedCount": reviewed.allowed.len(),
            "declinedCount": reviewed.declined.len(),
        }),
        LibraryMutation::ApproveFiles {
            resource_id,
            approvals,
            ..
        } => serde_json::json!({
            "mutation": evidence,
            "resourceId": resource_id.as_str(),
            "fileCount": approvals.len(),
        }),
        LibraryMutation::DeclineFiles {
            resource_id,
            declines,
        } => serde_json::json!({
            "mutation": evidence,
            "resourceId": resource_id.as_str(),
            "fileCount": declines.len(),
        }),
        LibraryMutation::IncludeTarget { resource_id, .. }
        | LibraryMutation::ExcludeTarget { resource_id, .. }
        | LibraryMutation::RemoveLink { resource_id, .. }
        | LibraryMutation::StopUpstreamUpdates { resource_id }
        | LibraryMutation::UseSourceVersion { resource_id } => serde_json::json!({
            "mutation": evidence,
            "resourceId": resource_id.as_str(),
        }),
        // Ledger details name the source by its identity (host and owner/repository) and the
        // reviewed commit, never fetched text.
        LibraryMutation::InstallFromUpstream {
            kind,
            snapshot,
            reviewed,
        } => serde_json::json!({
            "mutation": evidence,
            "source": kind.identity(),
            "commit": snapshot.commit.as_str(),
            "upstreamDigest": snapshot.upstream_digest.as_str(),
            "memberCount": reviewed.members.len(),
            "allowedCount": reviewed
                .members
                .iter()
                .map(|member| member.review.allowed.len())
                .sum::<usize>(),
        }),
        LibraryMutation::ResolveUpstream {
            source_id,
            snapshot,
            members,
            ..
        } => serde_json::json!({
            "mutation": evidence,
            "sourceId": source_id.as_str(),
            "commit": snapshot.commit.as_str(),
            "upstreamDigest": snapshot.upstream_digest.as_str(),
            "memberCount": members.len(),
        }),
        LibraryMutation::AddUpstreamMembers {
            source_id,
            snapshot,
            reviewed,
        } => serde_json::json!({
            "mutation": evidence,
            "sourceId": source_id.as_str(),
            "commit": snapshot.commit.as_str(),
            "upstreamDigest": snapshot.upstream_digest.as_str(),
            "memberCount": reviewed.members.len(),
        }),
        LibraryMutation::SetUpstreamUpdates {
            resource_id,
            updates,
        } => serde_json::json!({
            "mutation": evidence,
            "resourceId": resource_id.as_str(),
            "updates": match updates {
                engine::upstream::FollowUpdates::Following => "following",
                engine::upstream::FollowUpdates::Paused => "paused",
                engine::upstream::FollowUpdates::HeldForCheck => "held-for-check",
                engine::upstream::FollowUpdates::CheckRemoved => "check-removed",
                engine::upstream::FollowUpdates::Regressed => "regressed",
                engine::upstream::FollowUpdates::Unfinished => "unfinished",
                engine::upstream::FollowUpdates::TooClose => "too-close",
            },
        }),
        LibraryMutation::RemoveUpstreamSource { source_id } => serde_json::json!({
            "mutation": evidence,
            "sourceId": source_id.as_str(),
        }),
        LibraryMutation::AllowRequestedPermissions { request_id } => serde_json::json!({
            "mutation": evidence,
            "requestId": request_id,
        }),
        LibraryMutation::ChangeTags { change } => match change {
            TagChange::Add { tag, resource_ids } | TagChange::Remove { tag, resource_ids } => {
                serde_json::json!({
                    "mutation": evidence,
                    "tag": tag,
                    "resourceIds": resource_ids.iter().map(ResourceId::as_str).collect::<Vec<_>>(),
                })
            }
            TagChange::Rename { tag, to } => serde_json::json!({
                "mutation": evidence,
                "tag": tag,
                "to": to,
            }),
            TagChange::Delete { tag } => serde_json::json!({
                "mutation": evidence,
                "tag": tag,
            }),
        },
        LibraryMutation::RemoveAvailability { .. }
        | LibraryMutation::DeleteResource { .. }
        | LibraryMutation::DeleteResources { .. }
        | LibraryMutation::ReplaceInstructionFile { .. }
        | LibraryMutation::SyncCopies { .. } => {
            unreachable!("handled by MutationLedgerSpec above")
        }
    };
    serde_json::to_string(&value)
        .map(|details| (kind, details))
        .map_err(|source| {
            super::recovery::invalid_recovery_details(&format!(
                "could not encode ledger details: {source}"
            ))
        })
}

fn each_resource<'id>(
    resource_ids: impl Iterator<Item = &'id ResourceId>,
    results: Vec<Result<(), LibraryError>>,
) -> Result<(Vec<ResourceId>, Vec<RefusedResource>), SqliteLibraryBackendError> {
    let mut changed = Vec::with_capacity(results.len());
    let mut refused = Vec::new();
    let mut first_refusal = None;
    for (resource_id, result) in resource_ids.zip(results) {
        match result {
            Ok(()) => changed.push(resource_id.clone()),
            Err(error) => {
                refused.push(RefusedResource {
                    resource_id: resource_id.clone(),
                    reason: error.to_string(),
                });
                first_refusal.get_or_insert(error);
            }
        }
    }
    match first_refusal {
        Some(error) if changed.is_empty() => Err(SqliteLibraryBackendError::Index(error)),
        _ => Ok((changed, refused)),
    }
}

fn create_request_digest(
    input: &domain::inputs::CreateResourceInput,
    project_id: Option<&str>,
) -> Result<String, SqliteLibraryBackendError> {
    let encoded = serde_json::to_vec(&serde_json::json!({"input": input, "projectId": project_id}))
        .map_err(|source| {
            SqliteLibraryBackendError::invalid(format!("could not encode create request: {source}"))
        })?;
    Ok(domain::digest::sha256_hex(encoded))
}

impl SqliteLibraryBackend {
    #[allow(clippy::too_many_lines)]
    pub(super) fn apply_mutation(
        &self,
        library: &LibraryId,
        mutation: &LibraryMutation,
        operation: &OperationContext,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let outcome = match mutation {
            LibraryMutation::CreateHarnessInstruction { harness, content } => {
                let resource = ResourceAuthoring::default().create_harness_instruction(
                    &crate::RULES,
                    &self.data_root,
                    *harness,
                    content.clone(),
                )?;
                MutationOutcome::Resource {
                    resource_id: resource.id.clone(),
                }
            }
            LibraryMutation::CreateResource {
                input,
                project_id,
                idempotency_key,
            } => {
                // The key identifies the request as sent, before any permissions are held back.
                let request_digest = create_request_digest(input, project_id.as_deref())?;
                let mut input = input.clone();
                let held =
                    hold_back_agent_create(operation.actor(), input.kind, &mut input.content)?;
                let authoring = ResourceAuthoring::default();
                let resource = if let Some(key) = idempotency_key {
                    match authoring.create_resource_idempotent(
                        &self.data_root,
                        input,
                        project_id.as_deref(),
                        revision_origin(operation.actor()),
                        key.as_str(),
                        &request_digest,
                    )? {
                        IdempotentCreate::Created(resource) => *resource,
                        IdempotentCreate::Replayed(existing) => {
                            return self.replayed_create(existing, &request_digest);
                        }
                    }
                } else {
                    authoring.create_resource_as(
                        &self.data_root,
                        input,
                        project_id.as_deref(),
                        revision_origin(operation.actor()),
                    )?
                };
                self.request_permissions(&resource, operation.actor(), held);
                MutationOutcome::Resource {
                    resource_id: resource.id.clone(),
                }
            }
            LibraryMutation::UpdateResource {
                input,
                precondition,
            } => {
                let mut input = input.clone();
                let held = self.hold_back_agent_update(operation.actor(), &mut input)?;
                let resource = ResourceAuthoring::default().update_resource_as(
                    &self.data_root,
                    input,
                    precondition,
                    revision_origin(operation.actor()),
                )?;
                self.request_permissions(&resource, operation.actor(), held);
                self.committed_resource_outcome(&resource)?
            }
            LibraryMutation::RestoreRevision {
                resource_id,
                revision_id,
                expected_head_revision_id,
            } => {
                self.refuse_agent_restore_adding_permissions(
                    operation.actor(),
                    resource_id,
                    revision_id,
                )?;
                let resource = ResourceAuthoring::default().restore_revision(
                    &self.data_root,
                    resource_id,
                    revision_id,
                    expected_head_revision_id,
                )?;
                self.drop_permission_requests(&resource);
                self.committed_resource_outcome(&resource)?
            }
            LibraryMutation::SaveAttempt {
                input,
                precondition,
            } => {
                let mut input = input.clone();
                // Permissions an attempt adds are held back as an update's are, so the version
                // that is evaluated is the version that would ship. No request is stored: an
                // attempt is not the Resource, and Allow applies to the published version.
                let _held = self.hold_back_agent_update(operation.actor(), &mut input)?;
                let attempt = ResourceAuthoring::default().save_attempt(
                    &self.data_root,
                    input,
                    precondition,
                    operation.actor().as_str(),
                )?;
                let resource_id = attempt.resource_id.clone();
                let head = attempt.parents.as_slice().first().cloned().ok_or_else(|| {
                    SqliteLibraryBackendError::invalid(
                        "an attempt was saved without the head it was tried on",
                    )
                })?;
                let current = self
                    .with_index_store(|store| store.resource(resource_id.as_str()))?
                    .ok_or_else(|| {
                        SqliteLibraryBackendError::Index(LibraryError::NotFound(format!(
                            "resource {resource_id} was not found"
                        )))
                    })?;
                MutationOutcome::AttemptSaved {
                    resource_id,
                    revision_id: Box::new(attempt.revision_id().clone()),
                    head_revision_id: Box::new(head),
                    authored_digest: Box::new(domain::lineage::AuthoredDigest::of(&current)),
                }
            }
            LibraryMutation::PublishAttempt {
                resource_id,
                revision_id,
                precondition,
            } => {
                let resource = ResourceAuthoring::default().publish_attempt(
                    &self.data_root,
                    resource_id,
                    revision_id,
                    precondition,
                )?;
                self.committed_resource_outcome(&resource)?
            }
            LibraryMutation::SaveEvalSuite {
                resource_id,
                files,
                expected_head_revision_id,
            } => {
                // An agent's suite save is the agent's change, labelled as such in history.
                let resource = ResourceAuthoring::default().save_eval_suite(
                    &self.data_root,
                    resource_id,
                    files,
                    expected_head_revision_id,
                    revision_origin(operation.actor()),
                )?;
                self.committed_resource_outcome(&resource)?
            }
            LibraryMutation::ImportResource { input } => {
                let resource =
                    ResourceAuthoring::default().import_resource(&self.data_root, input.clone())?;
                MutationOutcome::Resource {
                    resource_id: resource.id.clone(),
                }
            }
            LibraryMutation::AddProject { input } => self.committed_project_outcome(input)?,
            LibraryMutation::RemoveProject { project_id } => self.remove_project(project_id)?,
            LibraryMutation::TrustProject {
                project_id,
                resources,
                scripts,
            } => {
                let trusted_at_ms = chrono::Utc::now().timestamp_millis();
                let resource_ids = self.with_index_store(|store| {
                    store.trust_project(
                        &crate::RULES,
                        project_id,
                        resources,
                        scripts,
                        trusted_at_ms,
                    )?;
                    store
                        .project_source_resource_ids(project_id)?
                        .into_iter()
                        .map(|id| {
                            domain::identifiers::ResourceId::try_new(id)
                                .map_err(|error| LibraryError::Validation(Box::new(error)))
                        })
                        .collect::<Result<Vec<_>, _>>()
                })?;
                MutationOutcome::ProjectTrusted {
                    project_id: project_id.clone(),
                    resource_ids: resource_ids.into_boxed_slice(),
                }
            }
            LibraryMutation::AdoptNativeResources { candidates } => {
                self.adopt_native_resources(candidates)?
            }
            LibraryMutation::Install { plan } => {
                self.refuse_plugin_target(&plan.resource_id, plan.target_id.as_str(), None)?;
                self.install(plan, operation)?
            }
            LibraryMutation::InstallLinkedGroup { plan } => {
                self.install_linked_group(plan, operation)?
            }
            LibraryMutation::RemoveAvailability { plan } => {
                self.remove_availability(plan, operation)?
            }
            LibraryMutation::DeleteResource { plan } => self.delete_resource(plan, operation)?,
            LibraryMutation::ResolveRecovery {
                operation_id,
                resolution,
                reason,
            } => self.resolve_recovery(operation_id, *resolution, reason)?,
            LibraryMutation::ExportPortablePackage { destination } => {
                super::library_file::export_library_file(&self.data_root, destination)?;
                MutationOutcome::PackageExported {
                    destination: destination.display().to_string(),
                }
            }
            LibraryMutation::ImportPortablePackage { file } => {
                let imported = super::library_file::import_library_file(&self.data_root, file)?;
                MutationOutcome::PackageImported {
                    resources: imported.resources,
                    sources: imported.sources,
                }
            }
            LibraryMutation::ClearActivityHistory { effective_at_ms } => {
                if *effective_at_ms < 0 {
                    return Err(SqliteLibraryBackendError::invalid(
                        "activity history baseline must not be negative",
                    ));
                }
                let (events_removed, effective_at_ms) =
                    self.with_index_store(|store| store.clear_activity_history(*effective_at_ms))?;
                MutationOutcome::ActivityHistoryCleared {
                    events_removed,
                    effective_at_ms,
                }
            }
            LibraryMutation::KeepResources { resources } => {
                let kept_at_ms = storage::library_store::file_approvals::now_ms();
                let results =
                    self.with_index_store(|store| store.keep_resources(resources, kept_at_ms))?;
                let (kept, refused) =
                    each_resource(resources.iter().map(|kept| &kept.resource_id), results)?;
                MutationOutcome::ResourcesKept { kept, refused }
            }
            LibraryMutation::UnkeepResources { resource_ids } => {
                self.with_index_store(|store| store.unkeep_resources(resource_ids))?;
                MutationOutcome::ResourcesUnkept {
                    resource_ids: resource_ids.clone(),
                }
            }
            // The copies leave after this commits (`SqliteLibraryBackend::turn_off`), each as its
            // own availability removal.
            LibraryMutation::TurnOff { resource_ids } => {
                let results = self.with_index_store(|store| store.turn_off(resource_ids))?;
                let (turned_off, refused) = each_resource(resource_ids.iter(), results)?;
                MutationOutcome::TurnedOff {
                    turned_off: turned_off
                        .into_iter()
                        .map(|resource_id| engine::mutations::TurnedOffResource {
                            resource_id,
                            removed: 0,
                            left: Vec::new(),
                            plugin_loads: Vec::new(),
                        })
                        .collect(),
                    refused,
                }
            }
            LibraryMutation::TrashOffCopies { resource_ids } => {
                self.trash_off_copies(resource_ids)?
            }
            LibraryMutation::TurnOn { resource_ids } => {
                let results = self.with_index_store(|store| store.turn_on(resource_ids))?;
                let (turned_on, refused) = each_resource(resource_ids.iter(), results)?;
                let (resources, projects) = self.with_index_store(|store| {
                    let resources = turned_on
                        .iter()
                        .filter_map(|id| store.resource(id.as_str()).transpose())
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok((resources, store.projects()?))
                })?;
                let mut plugin_skills_off = Vec::new();
                for load in self
                    .plugin_loads(&resources.iter().collect::<Vec<_>>(), &projects)
                    .into_iter()
                    .flatten()
                    .filter(|load| !load.loads())
                {
                    if !plugin_skills_off.contains(&load) {
                        plugin_skills_off.push(load);
                    }
                }
                MutationOutcome::TurnedOn {
                    turned_on,
                    refused,
                    plugin_skills_off,
                }
            }
            LibraryMutation::ImportFolder {
                path,
                project_id,
                reviewed,
            } => self.import_folder(
                path,
                project_id.as_deref(),
                reviewed,
                operation.actor() == &engine::operation::Actor::app(),
            )?,
            LibraryMutation::ReplaceWithFolder {
                path,
                resource_id,
                reviewed,
            } => self.replace_with_folder(
                path,
                resource_id,
                reviewed,
                operation.actor() == &engine::operation::Actor::app(),
            )?,
            LibraryMutation::ApproveFiles {
                resource_id,
                approvals,
                request_id,
            } => self.approve_files(resource_id, approvals, request_id.as_deref())?,
            LibraryMutation::DeclineFiles {
                resource_id,
                declines,
            } => self.decline_files(resource_id, declines)?,
            LibraryMutation::IncludeTarget {
                resource_id,
                target_id,
            } => self.include_target(resource_id, target_id)?,
            LibraryMutation::ExcludeTarget {
                resource_id,
                target_id,
            } => self.exclude_target(resource_id, target_id, operation)?,
            LibraryMutation::RemoveLink {
                resource_id,
                target_id,
                points_to,
            } => self.remove_link(resource_id, target_id, points_to)?,
            LibraryMutation::ReplaceInstructionFile { .. } => {
                return Err(SqliteLibraryBackendError::invalid(
                    "a replaced instruction file is applied as its install",
                ));
            }
            LibraryMutation::SyncCopies { .. } => {
                return Err(SqliteLibraryBackendError::invalid(
                    "a synced copy is applied as its installs",
                ));
            }
            LibraryMutation::UseHarnessCopy {
                resource_id,
                target_id,
                digest,
                expected_head_revision_id,
            } => self.take_harness_copy(
                library,
                resource_id,
                (target_id, digest),
                expected_head_revision_id,
                operation,
            )?,
            LibraryMutation::DeleteResources { .. } => {
                return Err(SqliteLibraryBackendError::invalid(
                    "a deletion run is applied as each Resource's deletion",
                ));
            }
            LibraryMutation::InstallFromUpstream {
                kind,
                snapshot,
                reviewed,
            } => {
                let outcome = self.install_from_upstream(kind, snapshot, reviewed)?;
                // A plugin Kitling brought in from a harness on its own leaves its marketplace
                // unfollowed: following it would ask about every other plugin there.
                if reviewed.origin == engine::upstream::InstallOrigin::Reviewed {
                    self.follow_marketplace_of(kind);
                }
                outcome
            }
            LibraryMutation::ResolveUpstream {
                source_id,
                snapshot,
                members,
                reviewed,
            } => self.resolve_upstream(source_id, snapshot, members, reviewed)?,
            LibraryMutation::AddUpstreamMembers {
                source_id,
                snapshot,
                reviewed,
            } => self.add_upstream_members(source_id, snapshot, reviewed)?,
            LibraryMutation::StopUpstreamUpdates { resource_id } => {
                self.stop_upstream_updates(resource_id)?
            }
            LibraryMutation::SetUpstreamUpdates {
                resource_id,
                updates,
            } => self.set_upstream_updates(resource_id, *updates)?,
            LibraryMutation::UseSourceVersion { resource_id } => {
                self.use_source_version(resource_id)?
            }
            LibraryMutation::RemoveUpstreamSource { source_id } => {
                self.remove_upstream_source(source_id)?
            }
            LibraryMutation::AllowRequestedPermissions { request_id } => {
                self.allow_requested_permissions(request_id)?
            }
            // Tags are not content: the change rewrites each Resource it alters in one
            // authority commit and makes no version.
            LibraryMutation::ChangeTags { change } => MutationOutcome::Retagged {
                resource_ids: ResourceAuthoring::default()
                    .change_tags(&self.data_root, change)?
                    .into_boxed_slice(),
            },
        };
        Ok(outcome)
    }

    fn follow_marketplace_of(&self, kind: &domain::upstream::UpstreamSourceKind) {
        let domain::upstream::UpstreamSourceKind::Marketplace { catalog, .. } = kind else {
            return;
        };
        let write = engine::marketplace_follow::MarketplaceFollowWrite::Follow {
            catalog: catalog.clone(),
            at_ms: storage::library_store::file_approvals::now_ms(),
            read: None,
        };
        if let Err(error) = self.with_index_store(|store| store.record_marketplace_follow(&write)) {
            tracing::warn!(%error, "could not follow the marketplace of an installed plugin");
        }
    }

    fn replayed_create(
        &self,
        existing: CreateIdempotencyRecord,
        request_digest: &str,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        if existing.request_digest != request_digest {
            return Err(SqliteLibraryBackendError::conflict(
                "idempotency key was already used for a different create request",
            ));
        }
        let resource_id = domain::identifiers::ResourceId::try_new(existing.resource_id)
            .map_err(SqliteLibraryBackendError::validation)?;
        let exists =
            self.with_index_store(|store| Ok(store.resource_head(&resource_id)?.is_some()))?;
        if !exists {
            return Err(SqliteLibraryBackendError::conflict(
                "the Resource created with this idempotency key no longer exists",
            ));
        }
        Ok(MutationOutcome::Resource { resource_id })
    }

    fn committed_project_outcome(
        &self,
        input: &domain::inputs::AddProjectInput,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let requested_path = Path::new(input.path.trim()).to_path_buf();
        let snapshot = ResourceAuthoring::default().add_project(&self.data_root, input.clone())?;
        snapshot
            .projects
            .iter()
            .find(|project| project_paths_equivalent(Path::new(&project.path), &requested_path))
            .map(|project| MutationOutcome::Project {
                project_id: project.id.clone(),
                project: Box::new(engine::read_models::ProjectSummary::from_project(
                    project,
                    engine::folder_access::observe(Path::new(&project.path)),
                )),
            })
            .ok_or_else(|| {
                SqliteLibraryBackendError::invalid(
                    "project mutation committed without a matching catalogue entry",
                )
            })
    }
}
