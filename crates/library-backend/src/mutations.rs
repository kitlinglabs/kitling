//! Mutation ledger encoding and execution for the `SQLite` backend.

use domain::identifiers::ResourceId;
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

pub(crate) const fn mutation_name(mutation: &LibraryMutation) -> &'static str {
    match mutation {
        LibraryMutation::CreateHarnessInstruction { .. } => "create_harness_instruction",
        LibraryMutation::CreateResource { .. } => "create_resource",
        LibraryMutation::UpdateResource { .. } => "update_resource",
        LibraryMutation::RestoreRevision { .. } => "restore_revision",
        LibraryMutation::SaveAttempt { .. } => "save_attempt",
        LibraryMutation::PublishAttempt { .. } => "publish_attempt",
        LibraryMutation::SaveEvalSuite { .. } => "save_eval_suite",
        LibraryMutation::ImportResource { .. } => "import_resource",
        LibraryMutation::AddProject { .. } => "add_project",
        LibraryMutation::RemoveProject { .. } => "remove_project",
        LibraryMutation::TrustProject { .. } => "trust_project",
        LibraryMutation::AdoptNativeResources { .. } => "adopt_native_resources",
        LibraryMutation::Install { .. } => "install",
        LibraryMutation::InstallLinkedGroup { .. } => "install_linked_group",
        LibraryMutation::RemoveAvailability { .. } => "remove_availability",
        LibraryMutation::DeleteResource { .. } => "delete_resource",
        LibraryMutation::DeleteResources { .. } => "delete_resources",
        LibraryMutation::ResolveRecovery { .. } => "resolve_recovery",
        LibraryMutation::ExportPortablePackage { .. } => "export_portable_package",
        LibraryMutation::ImportPortablePackage { .. } => "import_portable_package",
        LibraryMutation::ClearActivityHistory { .. } => "clear_activity_history",
        LibraryMutation::KeepResources { .. } => "keep_resources",
        LibraryMutation::UnkeepResources { .. } => "unkeep_resources",
        LibraryMutation::TurnOff { .. } => "turn_off",
        LibraryMutation::TurnOn { .. } => "turn_on",
        LibraryMutation::ImportFolder { .. } => "import_folder",
        LibraryMutation::ReplaceWithFolder { .. } => "replace_with_folder",
        LibraryMutation::ApproveFiles { .. } => "approve_files",
        LibraryMutation::DeclineFiles { .. } => "decline_files",
        LibraryMutation::IncludeTarget { .. } => "include_target",
        LibraryMutation::ExcludeTarget { .. } => "exclude_target",
        LibraryMutation::ReplaceInstructionFile { .. } => "replace_instruction_file",
        LibraryMutation::SyncCopies { .. } => "sync_copies",
        LibraryMutation::DismissAutoSyncNotice => "dismiss_auto_sync_notice",
        LibraryMutation::InstallFromUpstream { .. } => "install_from_upstream",
        LibraryMutation::ResolveUpstream { .. } => "resolve_upstream",
        LibraryMutation::AddUpstreamMembers { .. } => "add_upstream_members",
        LibraryMutation::StopUpstreamUpdates { .. } => "stop_upstream_updates",
        LibraryMutation::SetUpstreamUpdates { .. } => "set_upstream_updates",
        LibraryMutation::UseSourceVersion { .. } => "use_source_version",
        LibraryMutation::RemoveUpstreamSource { .. } => "remove_upstream_source",
        LibraryMutation::AllowRequestedPermissions { .. } => "allow_requested_permissions",
        LibraryMutation::ChangeTags { .. } => "change_tags",
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) fn mutation_ledger_details(
    mutation: &LibraryMutation,
) -> Result<(&'static str, String), SqliteLibraryBackendError> {
    let (kind, value) = match mutation {
        LibraryMutation::CreateHarnessInstruction { harness, .. } => (
            operation_kinds::CREATE_RESOURCE,
            serde_json::json!({
                "mutation": operation_kinds::CREATE_HARNESS_INSTRUCTION,
                "harness": harness
            }),
        ),
        LibraryMutation::CreateResource { project_id, .. } => (
            operation_kinds::CREATE_RESOURCE,
            serde_json::json!({
                "mutation": "create-resource",
                "projectId": project_id,
            }),
        ),
        LibraryMutation::UpdateResource { .. } => (
            operation_kinds::UPDATE_RESOURCE,
            serde_json::json!({"mutation": "update-resource"}),
        ),
        LibraryMutation::RestoreRevision {
            resource_id,
            revision_id,
            expected_head_revision_id,
        } => (
            operation_kinds::RESTORE_REVISION,
            serde_json::json!({
                "mutation": "restore-revision",
                "resourceId": resource_id.as_str(),
                "revisionId": revision_id.as_str(),
                "expectedHeadRevisionId": expected_head_revision_id.as_str(),
            }),
        ),
        LibraryMutation::SaveAttempt { input, .. } => (
            operation_kinds::SAVE_ATTEMPT,
            serde_json::json!({"mutation": "save-attempt", "resourceId": input.id.as_str()}),
        ),
        LibraryMutation::PublishAttempt {
            resource_id,
            revision_id,
            ..
        } => (
            operation_kinds::PUBLISH_ATTEMPT,
            serde_json::json!({
                "mutation": "publish-attempt",
                "resourceId": resource_id.as_str(),
                "revisionId": revision_id.as_str(),
            }),
        ),
        LibraryMutation::SaveEvalSuite {
            resource_id, files, ..
        } => (
            operation_kinds::UPDATE_RESOURCE,
            serde_json::json!({
                "mutation": "save-eval-suite",
                "resourceId": resource_id.as_str(),
                "files": files.len(),
            }),
        ),
        LibraryMutation::ImportResource { .. } => (
            operation_kinds::IMPORT_RESOURCE,
            serde_json::json!({"mutation": "import-resource"}),
        ),
        LibraryMutation::AddProject { .. } => (
            operation_kinds::ADD_PROJECT,
            serde_json::json!({"mutation": "add-project"}),
        ),
        LibraryMutation::RemoveProject { project_id } => (
            operation_kinds::REMOVE_PROJECT,
            serde_json::json!({"mutation": "remove-project", "projectId": project_id}),
        ),
        LibraryMutation::TrustProject {
            project_id,
            resources,
            scripts,
        } => (
            operation_kinds::TRUST_PROJECT,
            serde_json::json!({
                "mutation": "trust-project",
                "projectId": project_id,
                "resourceCount": resources.len(),
                "scriptCount": scripts.len(),
            }),
        ),
        LibraryMutation::AdoptNativeResources { .. } => (
            operation_kinds::ADOPT_NATIVE_RESOURCES,
            serde_json::json!({"mutation": "adopt-native-resources"}),
        ),
        LibraryMutation::Install { plan } => (
            operation_kinds::INSTALL,
            serde_json::json!({"mutation": "install", "plan": plan}),
        ),
        LibraryMutation::InstallLinkedGroup { plan } => (
            operation_kinds::INSTALL_LINKED_GROUP,
            serde_json::json!({"mutation": "install-linked-group", "plan": plan}),
        ),
        LibraryMutation::RemoveAvailability { .. } | LibraryMutation::DeleteResource { .. } => {
            return super::recovery::removal_ledger_details(mutation)?.ok_or_else(|| {
                super::recovery::invalid_recovery_details("removal evidence is missing")
            });
        }
        LibraryMutation::ResolveRecovery { .. } => (
            operation_kinds::RESOLVE_RECOVERY,
            serde_json::json!({"mutation": "resolve-recovery"}),
        ),
        LibraryMutation::ExportPortablePackage { .. } => (
            operation_kinds::EXPORT_PORTABLE_PACKAGE,
            serde_json::json!({"mutation": "export-portable-package"}),
        ),
        LibraryMutation::ImportPortablePackage { .. } => (
            operation_kinds::IMPORT_PORTABLE_PACKAGE,
            serde_json::json!({"mutation": "import-portable-package"}),
        ),
        LibraryMutation::ClearActivityHistory { effective_at_ms } => (
            operation_kinds::CLEAR_ACTIVITY_HISTORY,
            serde_json::json!({
                "mutation": "clear-activity-history",
                "effectiveAtMs": effective_at_ms,
            }),
        ),
        LibraryMutation::KeepResources { resources } => (
            operation_kinds::INCLUDE_TARGET,
            serde_json::json!({
                "mutation": operation_kinds::KEEP_RESOURCE,
                "resources": resources
                    .iter()
                    .map(|kept| serde_json::json!({
                        "resourceId": kept.resource_id.as_str(),
                        "bundleDigest": kept.bundle_digest.as_str(),
                    }))
                    .collect::<Vec<_>>(),
            }),
        ),
        LibraryMutation::UnkeepResources { resource_ids } => (
            operation_kinds::INCLUDE_TARGET,
            serde_json::json!({
                "mutation": operation_kinds::UNKEEP_RESOURCE,
                "resourceIds": resource_ids.iter().map(ResourceId::as_str).collect::<Vec<_>>(),
            }),
        ),
        LibraryMutation::TurnOff { resource_ids } => (
            operation_kinds::TURN_OFF,
            serde_json::json!({
                "mutation": "turn-off",
                "resourceIds": resource_ids.iter().map(ResourceId::as_str).collect::<Vec<_>>(),
            }),
        ),
        LibraryMutation::TurnOn { resource_ids } => (
            operation_kinds::TURN_ON,
            serde_json::json!({
                "mutation": "turn-on",
                "resourceIds": resource_ids.iter().map(ResourceId::as_str).collect::<Vec<_>>(),
            }),
        ),
        LibraryMutation::ImportFolder { reviewed, .. } => (
            operation_kinds::IMPORT_FOLDER,
            serde_json::json!({
                "mutation": "import-folder",
                "allowedCount": reviewed.allowed.len(),
                "declinedCount": reviewed.declined.len(),
            }),
        ),
        LibraryMutation::ReplaceWithFolder {
            resource_id,
            reviewed,
            ..
        } => (
            operation_kinds::IMPORT_FOLDER,
            serde_json::json!({
                "mutation": "replace-with-folder",
                "resourceId": resource_id.as_str(),
                "allowedCount": reviewed.allowed.len(),
                "declinedCount": reviewed.declined.len(),
            }),
        ),
        LibraryMutation::ApproveFiles {
            resource_id,
            approvals,
            ..
        } => (
            operation_kinds::APPROVE_FILES,
            serde_json::json!({
                "mutation": "approve-files",
                "resourceId": resource_id.as_str(),
                "fileCount": approvals.len(),
            }),
        ),
        // Don't allow answers the same questions as Allow, recorded under the same kind.
        LibraryMutation::DeclineFiles {
            resource_id,
            declines,
        } => (
            operation_kinds::APPROVE_FILES,
            serde_json::json!({
                "mutation": operation_kinds::DECLINE_FILES,
                "resourceId": resource_id.as_str(),
                "fileCount": declines.len(),
            }),
        ),
        LibraryMutation::IncludeTarget { resource_id, .. } => (
            operation_kinds::INCLUDE_TARGET,
            serde_json::json!({"mutation": "include-target", "resourceId": resource_id.as_str()}),
        ),
        // Keep is the other half of a delivery choice, recorded under the same kind.
        LibraryMutation::ExcludeTarget { resource_id, .. } => (
            operation_kinds::INCLUDE_TARGET,
            serde_json::json!({
                "mutation": operation_kinds::EXCLUDE_TARGET,
                "resourceId": resource_id.as_str()
            }),
        ),
        // `execute_mutation` applies Replace as the `Install` it plans, never under its own kind.
        LibraryMutation::ReplaceInstructionFile { .. } => {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                "a replaced instruction file is recorded as its install".into(),
            )));
        }
        // SyncCopies is recorded as the saved copy and installs it applies.
        LibraryMutation::SyncCopies { .. } => {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                "a synced copy is recorded as its installs".into(),
            )));
        }
        // A deletion run records each of its Resources as its own deletion.
        LibraryMutation::DeleteResources { .. } => {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                "a deletion run is recorded as each Resource's deletion".into(),
            )));
        }
        LibraryMutation::DismissAutoSyncNotice => (
            operation_kinds::INCLUDE_TARGET,
            serde_json::json!({"mutation": "dismiss-auto-sync-notice"}),
        ),
        // Ledger details name the source by its identity (host and owner/repository) and the
        // reviewed commit, never fetched text.
        LibraryMutation::InstallFromUpstream {
            kind,
            snapshot,
            reviewed,
        } => (
            operation_kinds::INSTALL_FROM_UPSTREAM,
            serde_json::json!({
                "mutation": "install-from-upstream",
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
        ),
        LibraryMutation::ResolveUpstream {
            source_id,
            snapshot,
            members,
            ..
        } => (
            operation_kinds::RESOLVE_UPSTREAM,
            serde_json::json!({
                "mutation": "resolve-upstream",
                "sourceId": source_id.as_str(),
                "commit": snapshot.commit.as_str(),
                "upstreamDigest": snapshot.upstream_digest.as_str(),
                "memberCount": members.len(),
            }),
        ),
        LibraryMutation::AddUpstreamMembers {
            source_id,
            snapshot,
            reviewed,
        } => (
            operation_kinds::RESOLVE_UPSTREAM,
            serde_json::json!({
                "mutation": operation_kinds::ADD_UPSTREAM_MEMBERS,
                "sourceId": source_id.as_str(),
                "commit": snapshot.commit.as_str(),
                "upstreamDigest": snapshot.upstream_digest.as_str(),
                "memberCount": reviewed.members.len(),
            }),
        ),
        LibraryMutation::StopUpstreamUpdates { resource_id } => (
            operation_kinds::STOP_UPSTREAM_UPDATES,
            serde_json::json!({
                "mutation": "stop-upstream-updates",
                "resourceId": resource_id.as_str(),
            }),
        ),
        LibraryMutation::SetUpstreamUpdates {
            resource_id,
            updates,
        } => (
            operation_kinds::STOP_UPSTREAM_UPDATES,
            serde_json::json!({
                "mutation": operation_kinds::SET_UPSTREAM_UPDATES,
                "resourceId": resource_id.as_str(),
                "updates": match updates {
                    engine::upstream::FollowUpdates::Following => "following",
                    engine::upstream::FollowUpdates::Paused => "paused",
                    engine::upstream::FollowUpdates::HeldForCheck => "held-for-check",
                    engine::upstream::FollowUpdates::Regressed => "regressed",
                    engine::upstream::FollowUpdates::Unfinished => "unfinished",
                    engine::upstream::FollowUpdates::TooClose => "too-close",
                },
            }),
        ),
        LibraryMutation::UseSourceVersion { resource_id } => (
            operation_kinds::RESOLVE_UPSTREAM,
            serde_json::json!({
                "mutation": operation_kinds::USE_SOURCE_VERSION,
                "resourceId": resource_id.as_str(),
            }),
        ),
        LibraryMutation::RemoveUpstreamSource { source_id } => (
            operation_kinds::REMOVE_UPSTREAM_SOURCE,
            serde_json::json!({
                "mutation": "remove-upstream-source",
                "sourceId": source_id.as_str(),
            }),
        ),
        LibraryMutation::AllowRequestedPermissions { request_id } => (
            operation_kinds::APPROVE_FILES,
            serde_json::json!({
                "mutation": operation_kinds::ALLOW_REQUESTED_PERMISSIONS,
                "requestId": request_id,
            }),
        ),
        LibraryMutation::ChangeTags { change } => (
            operation_kinds::TAG_RESOURCES,
            match change {
                TagChange::Add { tag, resource_ids } => serde_json::json!({
                    "mutation": operation_kinds::TAG_RESOURCES,
                    "tag": tag,
                    "resourceIds": resource_ids.iter().map(ResourceId::as_str).collect::<Vec<_>>(),
                }),
                TagChange::Remove { tag, resource_ids } => serde_json::json!({
                    "mutation": operation_kinds::UNTAG_RESOURCES,
                    "tag": tag,
                    "resourceIds": resource_ids.iter().map(ResourceId::as_str).collect::<Vec<_>>(),
                }),
                TagChange::Rename { tag, to } => serde_json::json!({
                    "mutation": operation_kinds::RENAME_TAG,
                    "tag": tag,
                    "to": to,
                }),
                TagChange::Delete { tag } => serde_json::json!({
                    "mutation": operation_kinds::REMOVE_TAG,
                    "tag": tag,
                }),
            },
        ),
    };
    serde_json::to_string(&value)
        .map(|details| (kind, details))
        .map_err(|source| {
            super::recovery::invalid_recovery_details(&format!(
                "could not encode ledger details: {source}"
            ))
        })
}

/// Splits the per-Resource `results` of an action on several Resources, in the order of
/// `resource_ids`, into the Resources it changed and those it left, each with why. With none
/// changed, the first refusal is the action's error, as a lone Resource's is.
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

/// Digest of a create payload, so a reused idempotency key with other content is detectable.
fn create_request_digest(
    input: &domain::inputs::CreateResourceInput,
    project_id: Option<&str>,
) -> Result<String, SqliteLibraryBackendError> {
    let encoded = serde_json::to_vec(&serde_json::json!({"input": input, "projectId": project_id}))
        .map_err(|source| {
            SqliteLibraryBackendError::Index(LibraryError::Invalid(format!(
                "could not encode create request: {source}"
            )))
        })?;
    Ok(domain::digest::sha256_hex(encoded))
}

impl SqliteLibraryBackend {
    #[allow(clippy::too_many_lines)]
    pub(super) fn apply_mutation(
        &self,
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
                    SqliteLibraryBackendError::Index(LibraryError::Invalid(
                        "an attempt was saved without the head it was tried on".into(),
                    ))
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
                // A reviewed plan applied later is checked again (`install_apply_plan`).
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
                    return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                        "activity history baseline must not be negative".into(),
                    )));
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
                        })
                        .collect(),
                    refused,
                }
            }
            LibraryMutation::TurnOn { resource_ids } => {
                let results = self.with_index_store(|store| store.turn_on(resource_ids))?;
                let (turned_on, refused) = each_resource(resource_ids.iter(), results)?;
                MutationOutcome::TurnedOn { turned_on, refused }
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
            LibraryMutation::ReplaceInstructionFile { .. } => {
                return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                    "a replaced instruction file is applied as its install".into(),
                )));
            }
            LibraryMutation::SyncCopies { .. } => {
                return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                    "a synced copy is applied as its installs".into(),
                )));
            }
            LibraryMutation::DeleteResources { .. } => {
                return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                    "a deletion run is applied as each Resource's deletion".into(),
                )));
            }
            LibraryMutation::DismissAutoSyncNotice => {
                self.with_index_store(|store| store.dismiss_auto_sync_notice())?;
                MutationOutcome::Completed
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
            // Tags are content: each Resource the change alters gets a new version, all in one
            // authority commit, recorded as who asked for it.
            LibraryMutation::ChangeTags { change } => MutationOutcome::Retagged {
                resource_ids: ResourceAuthoring::default()
                    .change_tags(&self.data_root, change, revision_origin(operation.actor()))?
                    .into_boxed_slice(),
            },
        };
        Ok(outcome)
    }

    /// Follows the marketplace a just-installed plugin came from,
    /// unless it is already followed. Best effort: the install stands either way.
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

    /// Answers a retried create from its recorded key without creating anything.
    fn replayed_create(
        &self,
        existing: CreateIdempotencyRecord,
        request_digest: &str,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        if existing.request_digest != request_digest {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                "idempotency key was already used for a different create request".into(),
            )));
        }
        let resource_id =
            domain::identifiers::ResourceId::try_new(existing.resource_id).map_err(|error| {
                SqliteLibraryBackendError::Index(LibraryError::Validation(Box::new(error)))
            })?;
        let exists =
            self.with_index_store(|store| Ok(store.resource_head(&resource_id)?.is_some()))?;
        if !exists {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                "the Resource created with this idempotency key no longer exists".into(),
            )));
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
                    engine::read_models::ProjectFolder::observe(Path::new(&project.path)),
                )),
            })
            .ok_or_else(|| {
                SqliteLibraryBackendError::Index(LibraryError::Invalid(
                    "project mutation committed without a matching catalogue entry".into(),
                ))
            })
    }
}
