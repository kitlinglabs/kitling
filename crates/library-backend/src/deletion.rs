//! Availability removal and resource deletion, including tracked source aliases.
//!
//! # A Delete run
//!
//! [`SqliteLibraryBackend::delete_resources`] deletes several Resources under one admission and
//! one write session, each recorded as its own `delete-resource` operation. A failure that
//! belongs to one Resource skips it and the run carries on; only a failure of the whole run
//! stops it:
//!
//! | Failure | Kind | What the run does |
//! |---|---|---|
//! | Plan too old, or the Resource changed since the plan | That Resource | Skips it; nothing was touched |
//! | A copy changed in a harness at the first check | That Resource | Skips it; its copies already aside go back |
//! | A copy changed between its quarantine rename and the second check | That Resource | Puts its copies back, flushes, records `Failed`, skips it |
//! | A rename, flush, check or delete fails with an I/O error | The run | Stops: what is still aside goes back; nothing after it is deleted |
//! | Putting a copy back fails | The run | That Resource is `RecoveryRequired`; the run stops |
//! | Deleting a Resource's copies fails, or the publication fails | The run | That Resource (all, for the publication) is `RecoveryRequired`; the run stops |
//!
//! Its order, so that nothing irreversible happens before every Resource is decided:
//!
//! 1. For each Resource in order: its plan checked under the session, its linked aliases
//!    checked, its intent recorded (`TargetWritten`), and its copies moved to their quarantine
//!    names without a flush. A linked alias stays in place: while its owner is aside it points
//!    at nothing, and it points at the owner again if the owner goes back.
//! 2. Each folder flushed once.
//! 3. Every quarantined copy checked again, before anything is deleted or unlinked.
//! 4. The copies of every Resource that failed after moving any aside renamed back, each folder
//!    flushed once, and its operation recorded `Failed`.
//! 5. The rest, in order: linked aliases unlinked first, then the quarantined copies deleted;
//!    then one publication removes every deleted Resource's metadata
//!    (`remove_canonical_resources`).
//!
//! A Resource with a changed copy the person confirmed sends it to the Trash, which can't be
//! put back, so it is deleted on its own after step 5, as a lone deletion removes its copies,
//! and joins the same publication.
//!
//! ## Durability
//!
//! A lone deletion records its intent before it touches a copy, makes each copy's quarantine
//! rename durable (its folder flushed) before it unlinks anything, and publishes only after
//! every copy is gone. A run keeps that order for every Resource, as Turn off's runs do
//! (`turn_off.rs`): every rename of a folder happens before that folder's one flush, and nothing
//! is unlinked, deleted or published until every folder of the run is flushed and every copy
//! checked again; so for each Resource it is intent journaled → renames durable → unlinks →
//! publication. SQLite's commits are as they were (WAL, `synchronous = NORMAL`).
//!
//! What recovery reads after a crash, for each Resource (each its own operation, inspected as a
//! lone deletion is):
//!
//! - Before the flush, or between the flush and the second checks: the Resource is listed, its
//!   operation `TargetWritten`, and each copy whole under its own or its quarantine name (a
//!   rename not yet flushed may or may not have reached the disk). Inspection asks for review,
//!   as for a lone deletion interrupted after its rename. A Resource after the crash point has
//!   no operation and was never touched.
//! - During the put-back: a skipped Resource's copies are renamed back but maybe not durably,
//!   so each is whole under one name or the other, and its operation is still `TargetWritten`
//!   (review), never `Failed`: `TargetWritten → Failed` is written only once the renames back
//!   are flushed. That is what makes it safe: the flushed rename back proves its copies whole
//!   under their own names, and its linked aliases were never touched (they leave only in
//!   step 5), so the Resource is exactly as it was and "nothing was done" is true.
//! - After the deletes, before the publication: the copies are gone and the Resources still
//!   listed, each `TargetWritten`; inspection asks for review, as for a lone deletion
//!   interrupted before its publication.
//! - After the publication: each Resource is gone and no other operation deletes it, which
//!   proves its deletion (Complete).
//!
//! A put-back that can't be proven (a rename back or its flush failed) leaves that Resource
//! `RecoveryRequired`, as a lone deletion's failed restore does.

#[cfg(test)]
use super::FailurePoint;
use super::{
    SqliteLibraryBackend, SqliteLibraryBackendError, physical_path_or_original,
    physical_receipt_fingerprint,
};
use chrono::Utc;
use domain::identifiers::ResourceId;
use domain::{
    installation::{HarnessTarget, InstallationStatus},
    resource::{NativeSourceRef, SourceStatus},
};
use engine::ports::HarnessTargetGateway as _;
use engine::{
    insights::deletion::{
        AvailabilityRemovalPlan, DeletionArtifactState, DeletionBlock, ResourceDeletionPlan,
    },
    mutations::{DeletedResource, DeletionSkip, MutationOutcome, SkippedDeletion, StoppedDeletion},
    operation::OperationContext,
};
use harnesses::{
    filesystem::{FlushedQuarantine, QuarantinedArtifact},
    fingerprint::sha256,
    inventory::native_source_removal_roots,
};
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fs;
use std::path::{Path, PathBuf};
use storage::{
    LibraryError,
    authoring::LibraryWriteSession,
    library_store::{LibraryStore, OperationLedgerState},
};

/// How much a review state stops a deletion: Blocked over Modified over Clean over Missing. A
/// review never finds a confirmed changed copy (the person confirms a plan afterwards); it ranks
/// as the change it was.
const fn deletion_state_rank(state: DeletionArtifactState) -> u8 {
    match state {
        DeletionArtifactState::Blocked => 3,
        DeletionArtifactState::Modified | DeletionArtifactState::ConfirmedChanged => 2,
        DeletionArtifactState::Clean => 1,
        DeletionArtifactState::Missing => 0,
    }
}

const fn merge_deletion_review(
    artifact: &mut engine::insights::deletion::DeletionArtifactPlan,
    state: DeletionArtifactState,
    reason: Option<DeletionBlock>,
) {
    let current = deletion_state_rank(artifact.state);
    let next = deletion_state_rank(state);
    if next > current {
        artifact.state = state;
        artifact.reason = reason;
    } else if next == current && artifact.reason.is_none() {
        artifact.reason = reason;
    }
}

/// Two contributors to one artifact expect different content, so neither can vouch for it.
fn block_disagreeing_artifact(artifact: &mut engine::insights::deletion::DeletionArtifactPlan) {
    if artifact.state != DeletionArtifactState::Blocked {
        artifact.state = DeletionArtifactState::Blocked;
        artifact.reason = Some(DeletionBlock::CantInspect);
    }
}

mod sources;
#[cfg(test)]
pub(super) use sources::source_location_is_allowed;
use sources::{
    add_compatible_artifact_harnesses, alias_path, remove_source_aliases,
    reviewed_source_alias_removal,
};
pub(super) use sources::{rendered_copy_digest, source_deletion_view, tracked_source_alias};

type ResourceDeletionMetadata = (
    domain::resource::Resource,
    Vec<domain::library::Project>,
    Vec<domain::installation::HarnessTarget>,
    Vec<domain::installation::InstallationReceipt>,
);

/// A provided copy's status as the detail view's review found it: a changed copy is `Modified`
/// and a copy that matches what Kitling installed is `InSync` again, whatever was stored, so a
/// stale stored `Modified` never hides a copy that can be removed. Anything else the review did
/// not decide (missing, blocked) and `Outdated` keep the stored status.
const fn reviewed_status(
    stored: InstallationStatus,
    reviewed: engine::insights::deletion::DeletionArtifactState,
) -> InstallationStatus {
    match (stored, reviewed) {
        (_, DeletionArtifactState::Modified) => InstallationStatus::Modified,
        (InstallationStatus::Modified, DeletionArtifactState::Clean) => InstallationStatus::InSync,
        (stored, _) => stored,
    }
}

impl SqliteLibraryBackend {
    pub(super) fn load_resource_deletion_metadata(
        &self,
        resource_id: &ResourceId,
    ) -> Result<ResourceDeletionMetadata, SqliteLibraryBackendError> {
        self.with_projection_index_store(|store| {
            Self::read_resource_deletion_metadata(store, resource_id)
        })
    }

    pub(super) fn load_resource_deletion_metadata_locked(
        &self,
        resource_id: &ResourceId,
    ) -> Result<ResourceDeletionMetadata, SqliteLibraryBackendError> {
        self.with_authoritative_index_store_locked(|store| {
            Self::read_resource_deletion_metadata(store, resource_id)
        })
    }

    pub(super) fn resource_deletion_plan(
        &self,
        resource: &domain::resource::Resource,
        head_revision_id: domain::identifiers::RevisionId,
        projects: &[domain::library::Project],
        targets: &[HarnessTarget],
        installations: &[domain::installation::InstallationReceipt],
    ) -> ResourceDeletionPlan {
        let _span = tracing::debug_span!(
            "library.resource_deletion_plan",
            resource_id = %resource.id,
        )
        .entered();
        ResourceDeletionPlan {
            resource_id: resource.id.clone(),
            precondition: domain::lineage::Precondition::HeadAndBundle {
                head: head_revision_id,
                bundle_digest: resource.bundle_digest.clone(),
            },
            artifacts: self.resource_deletion_artifacts(resource, projects, targets, installations),
            linked_aliases: self.linked_alias_artifacts(resource, targets, installations),
            created_at_ms: Utc::now().timestamp_millis(),
        }
    }

    /// Reviews Kitling's copies at plugin-provided Targets as a deletion plan would, and returns
    /// the Targets whose copy [`ResourceDeletionPlan::receipt_removal`] can remove now (the same
    /// rule, over the same plan, that the removal is checked against). Each such receipt's status
    /// is set from what the review found, in both directions: a copy the user changed is
    /// `Modified`, one that matches again is `InSync`. Reconciliation skips a provided Target, so
    /// its stored status is never refreshed there: an edit must stay visible, and a stale
    /// `Modified` must not hide a copy that can be removed. The plan is built only when a
    /// provided Target still has Kitling's copy, and only for the app's detail view.
    pub(super) fn review_provided_copies(
        &self,
        resource: &domain::resource::Resource,
        head_revision_id: &domain::identifiers::RevisionId,
        receipts: &mut [domain::installation::InstallationReceipt],
        provided: &[engine::read_models::PluginProvidedTarget],
    ) -> Result<Vec<String>, SqliteLibraryBackendError> {
        let is_provided = |receipt: &domain::installation::InstallationReceipt| {
            provided
                .iter()
                .any(|provided| provided.target_id == receipt.target_id.as_str())
        };
        if !receipts.iter().any(is_provided) {
            return Ok(Vec::new());
        }
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata(&resource.id)?;
        let plan = self.resource_deletion_plan(
            &resource,
            head_revision_id.clone(),
            &projects,
            &targets,
            &installations,
        );
        let mut removable = Vec::new();
        for receipt in receipts.iter_mut().filter(|receipt| is_provided(receipt)) {
            let id = receipt.id.to_string();
            if plan
                .receipt_removal(&id)
                .is_some_and(|removal| removal.is_executable())
            {
                removable.push(receipt.target_id.to_string());
            }
            let artifacts = if receipt.linked_alias.is_some() {
                &plan.linked_aliases
            } else {
                &plan.artifacts
            };
            if let Some(artifact) = artifacts
                .iter()
                .find(|artifact| artifact.installation_ids.contains(&id))
            {
                receipt.status = reviewed_status(receipt.status, artifact.state);
            }
        }
        Ok(removable)
    }

    fn receipt_artifact_review(
        &self,
        resource: &domain::resource::Resource,
        targets: &[HarnessTarget],
        installation: &domain::installation::InstallationReceipt,
    ) -> (DeletionArtifactState, Option<DeletionBlock>) {
        targets
            .iter()
            .find(|target| target.id == installation.target_id)
            .map_or(
                (
                    DeletionArtifactState::Blocked,
                    Some(DeletionBlock::CantInspect),
                ),
                |target| match self.harness_target_gateway.inspect(
                    resource,
                    target,
                    Some(installation),
                ) {
                    Ok(InstallationStatus::InSync) => (DeletionArtifactState::Clean, None),
                    Ok(InstallationStatus::Missing | InstallationStatus::NotInstalled) => {
                        (DeletionArtifactState::Missing, None)
                    }
                    Ok(InstallationStatus::Modified | InstallationStatus::Outdated) => (
                        DeletionArtifactState::Modified,
                        Some(DeletionBlock::ChangedInHarness),
                    ),
                    Ok(InstallationStatus::Blocked) | Err(_) => (
                        DeletionArtifactState::Blocked,
                        Some(DeletionBlock::CantInspect),
                    ),
                },
            )
    }

    fn receipt_project_id(
        targets: &[HarnessTarget],
        installation: &domain::installation::InstallationReceipt,
    ) -> Option<domain::identifiers::ProjectId> {
        targets
            .iter()
            .find(|target| target.id == installation.target_id)
            .and_then(|target| target.project_id.as_deref())
            .and_then(|id| domain::identifiers::ProjectId::try_new(id).ok())
    }

    /// The alias side of each linked pair as its own artifact: the link at the alias's own
    /// path (never resolved to the copy it points at), authorised by the alias's receipt alone,
    /// and clean only while the link is exactly the reviewed one.
    pub(super) fn linked_alias_artifacts(
        &self,
        resource: &domain::resource::Resource,
        targets: &[HarnessTarget],
        installations: &[domain::installation::InstallationReceipt],
    ) -> Vec<engine::insights::deletion::DeletionArtifactPlan> {
        installations
            .iter()
            .filter(|installation| installation.linked_alias.is_some())
            .map(|alias| {
                let (state, reason) = self.receipt_artifact_review(resource, targets, alias);
                let display_path = alias_path(Path::new(&alias.artifact_root))
                    .to_string_lossy()
                    .into_owned();
                engine::insights::deletion::DeletionArtifactPlan {
                    artifact_id: sha256(format!("linked-alias\0{display_path}").as_bytes()),
                    display_path,
                    harnesses: vec![alias.harness],
                    scopes: vec![alias.scope],
                    installation_ids: vec![alias.id.to_string()],
                    source_ids: Vec::new(),
                    source_paths: Vec::new(),
                    source_aliases: Vec::new(),
                    project_ids: Self::receipt_project_id(targets, alias)
                        .into_iter()
                        .collect(),
                    state,
                    reason,
                    expected_fingerprint: Some(alias.digest.clone()),
                }
            })
            .collect()
    }

    pub(super) fn recoverable_digests(&self, resource: &domain::resource::Resource) -> Vec<String> {
        self.recoverable_content(resource).0
    }

    fn recoverable_content(
        &self,
        resource: &domain::resource::Resource,
    ) -> (
        Vec<String>,
        Option<engine::canonical_bundle::CanonicalBundle>,
    ) {
        let mut digests = self
            .with_index_store(|store| store.recoverable_bundle_digests(&resource.id))
            .unwrap_or_else(|error| {
                tracing::warn!(resource_id = %resource.id, error = %error, "could not read revisions");
                Vec::new()
            });
        let bundle = self.rendering_bundle(resource);
        if let Some(bundle) = &bundle {
            digests.extend(
                resource
                    .sources
                    .iter()
                    .filter_map(|source| rendered_copy_digest(resource, bundle, source)),
            );
        }
        (digests, bundle)
    }

    pub(super) fn rendering_bundle(
        &self,
        resource: &domain::resource::Resource,
    ) -> Option<engine::canonical_bundle::CanonicalBundle> {
        if resource.sources.is_empty() {
            return None;
        }
        storage::load_resource_files(&self.data_root, resource)
            .inspect_err(|error| {
                tracing::warn!(resource_id = %resource.id, error = %error, "could not read files");
            })
            .ok()
    }

    pub(super) fn source_copy_state(
        &self,
        resource: &domain::resource::Resource,
        source: &NativeSourceRef,
        projects: &[domain::library::Project],
        recoverable: &[String],
    ) -> engine::insights::deletion::DeletionArtifactState {
        let allowed_roots =
            native_source_removal_roots(&self.harness_environment, projects, source);
        source_deletion_view(
            recoverable,
            None,
            resource,
            source,
            &allowed_roots,
            projects,
            &self.harness_environment,
        )
        .state
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn resource_deletion_artifacts(
        &self,
        resource: &domain::resource::Resource,
        projects: &[domain::library::Project],
        targets: &[domain::installation::HarnessTarget],
        installations: &[domain::installation::InstallationReceipt],
    ) -> Vec<engine::insights::deletion::DeletionArtifactPlan> {
        let mut artifacts: Vec<engine::insights::deletion::DeletionArtifactPlan> = Vec::new();
        let mut artifact_indices: HashMap<String, usize> = HashMap::new();
        for installation in installations {
            let (state, reason) = self.receipt_artifact_review(resource, targets, installation);
            let project_id = Self::receipt_project_id(targets, installation);
            let artifact_root = physical_path_or_original(Path::new(&installation.artifact_root))
                .to_string_lossy()
                .into_owned();
            let artifact_id = sha256(artifact_root.as_bytes());
            let expected_fingerprint = physical_receipt_fingerprint(installation)
                .unwrap_or_else(|| installation.digest.clone());
            if let Some(&index) = artifact_indices.get(&artifact_id) {
                let existing = &mut artifacts[index];
                if existing.expected_fingerprint != Some(expected_fingerprint) {
                    block_disagreeing_artifact(existing);
                }
                merge_deletion_review(existing, state, reason);
                existing.project_ids.extend(project_id);
                existing.harnesses.push(installation.harness);
                existing.scopes.push(installation.scope);
                existing.installation_ids.push(installation.id.to_string());
                continue;
            }
            artifact_indices.insert(artifact_id.clone(), artifacts.len());
            artifacts.push(engine::insights::deletion::DeletionArtifactPlan {
                artifact_id,
                display_path: artifact_root,
                harnesses: vec![installation.harness],
                scopes: vec![installation.scope],
                installation_ids: vec![installation.id.to_string()],
                source_ids: Vec::new(),
                source_paths: Vec::new(),
                source_aliases: Vec::new(),
                project_ids: project_id.into_iter().collect(),
                state,
                reason,
                expected_fingerprint: Some(expected_fingerprint),
            });
        }
        // A changed copy is described by its own bytes, as a changed source copy is, so deleting
        // it anyway moves exactly what the person was shown to the Trash. A copy that cannot be
        // read that way is blocked.
        let targets_by_id: HashMap<&str, &domain::installation::HarnessTarget> = targets
            .iter()
            .map(|target| (target.id.as_str(), target))
            .collect();
        let owners_by_id: HashMap<&str, &domain::installation::InstallationReceipt> = installations
            .iter()
            .filter(|installation| installation.linked_alias.is_none())
            .map(|installation| (installation.id.as_str(), installation))
            .collect();
        for artifact in &mut artifacts {
            if artifact.state != DeletionArtifactState::Modified {
                continue;
            }
            let Some((target, owner)) = artifact
                .installation_ids
                .iter()
                .find_map(|id| owners_by_id.get(id.as_str()).copied())
                .and_then(|owner| {
                    targets_by_id
                        .get(owner.target_id.as_str())
                        .copied()
                        .map(|target| (target, owner))
                })
            else {
                continue;
            };
            if let Ok(fingerprint) = harnesses::workflow::changed_copy_fingerprint(target, owner) {
                artifact.expected_fingerprint = Some(fingerprint);
            } else {
                artifact.state = DeletionArtifactState::Blocked;
                artifact.reason = Some(DeletionBlock::CantInspect);
            }
        }
        let (recoverable, library) = self.recoverable_content(resource);
        for source in &resource.sources {
            let allowed_roots =
                native_source_removal_roots(&self.harness_environment, projects, source);
            let view = source_deletion_view(
                &recoverable,
                library.as_ref(),
                resource,
                source,
                &allowed_roots,
                projects,
                &self.harness_environment,
            );
            let artifact_id = sha256(view.artifact_root.to_string_lossy().as_bytes());
            let project_id = source
                .project_id
                .as_deref()
                .and_then(|id| domain::identifiers::ProjectId::try_new(id).ok());
            if let Some(&index) = artifact_indices.get(&artifact_id) {
                let existing = &mut artifacts[index];
                if existing.expected_fingerprint != view.expected_fingerprint {
                    block_disagreeing_artifact(existing);
                }
                merge_deletion_review(existing, view.state, view.reason);
                existing.project_ids.extend(project_id);
                existing.harnesses.push(source.harness);
                existing.scopes.push(source.scope);
                existing.source_ids.push(source.id.clone());
                existing.source_paths.push(source.logical_path.clone());
                existing
                    .source_aliases
                    .push(tracked_source_alias(source).is_some());
            } else {
                artifact_indices.insert(artifact_id.clone(), artifacts.len());
                artifacts.push(engine::insights::deletion::DeletionArtifactPlan {
                    artifact_id,
                    display_path: view.artifact_root.to_string_lossy().into_owned(),
                    harnesses: vec![source.harness],
                    scopes: vec![source.scope],
                    installation_ids: Vec::new(),
                    source_ids: vec![source.id.clone()],
                    source_paths: vec![source.logical_path.clone()],
                    source_aliases: vec![tracked_source_alias(source).is_some()],
                    project_ids: project_id.into_iter().collect(),
                    state: view.state,
                    reason: view.reason,
                    expected_fingerprint: view.expected_fingerprint,
                });
            }
        }
        for artifact in &mut artifacts {
            add_compatible_artifact_harnesses(
                &self.harness_environment,
                resource,
                targets,
                artifact,
            );
        }
        artifacts.sort_by(|left, right| left.display_path.cmp(&right.display_path));
        artifacts
    }

    fn read_resource_deletion_metadata(
        store: &LibraryStore,
        resource_id: &ResourceId,
    ) -> Result<ResourceDeletionMetadata, LibraryError> {
        let resource = store.resource(resource_id.as_str())?.ok_or_else(|| {
            LibraryError::Invalid(format!("resource {} was not found", resource_id.as_str()))
        })?;
        let projects = store.projects()?;
        let targets = store.targets()?;
        let installations = store.installations_for_resource(resource_id.as_str())?;
        Ok((resource, projects, targets, installations))
    }

    fn begin_reviewed_deletion(
        &self,
        plan_validation: Result<(), engine::insights::deletion::ResourceDeletionPlanError>,
        resource_id: &ResourceId,
        precondition: &domain::lineage::Precondition,
    ) -> Result<(LibraryWriteSession, ResourceDeletionMetadata), SqliteLibraryBackendError> {
        let session = LibraryWriteSession::acquire(&self.data_root)?;
        let metadata = self.review_deletion_locked(plan_validation, resource_id, precondition)?;
        Ok((session, metadata))
    }

    fn review_deletion_locked(
        &self,
        plan_validation: Result<(), engine::insights::deletion::ResourceDeletionPlanError>,
        resource_id: &ResourceId,
        precondition: &domain::lineage::Precondition,
    ) -> Result<ResourceDeletionMetadata, SqliteLibraryBackendError> {
        plan_validation.map_err(|error| {
            SqliteLibraryBackendError::Index(LibraryError::Validation(Box::new(error)))
        })?;
        let metadata = self.load_resource_deletion_metadata_locked(resource_id)?;
        self.check_resource_precondition_locked(&metadata.0, precondition)?;
        Ok(metadata)
    }

    pub(super) fn checkpoint_external_effect(
        &self,
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            store
                .update_operation(
                    operation.ledger_id(),
                    OperationLedgerState::TargetWritten,
                    None,
                )
                .map(|_| ())
        })?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::TargetWritten)?;
        Ok(())
    }

    pub(super) fn record_deletion_metadata<E>(
        &self,
        operation: &OperationContext,
        publication: Result<impl Sized, E>,
    ) -> Result<(), SqliteLibraryBackendError>
    where
        E: std::fmt::Display + Into<SqliteLibraryBackendError>,
    {
        if let Err(error) = publication {
            self.require_operation_recovery(operation, &error.to_string());
            return Err(error.into());
        }
        self.with_index_store(|store| {
            store
                .update_operation(
                    operation.ledger_id(),
                    OperationLedgerState::ReceiptRecorded,
                    None,
                )
                .map(|_| ())
        })?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::ReceiptRecorded)?;
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn remove_availability(
        &self,
        plan: &AvailabilityRemovalPlan,
        operation: &OperationContext,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let (_session, (resource, projects, targets, installations)) = self
            .begin_reviewed_deletion(
                plan.validate(
                    Utc::now().timestamp_millis(),
                    engine::insights::deletion::DEFAULT_DELETION_PLAN_MAX_AGE_MS,
                ),
                &plan.resource_id,
                &plan.precondition,
            )?;
        let current_artifact = self
            .resource_deletion_artifacts(&resource, &projects, &targets, &installations)
            .into_iter()
            .chain(self.linked_alias_artifacts(&resource, &targets, &installations))
            .find(|artifact| artifact.artifact_id == plan.artifact.artifact_id)
            .ok_or_else(|| {
                SqliteLibraryBackendError::Index(LibraryError::Conflict(
                    "availability changed after removal was prepared".to_owned(),
                ))
            })?;
        if current_artifact != plan.artifact {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                "availability changed after removal was prepared".to_owned(),
            )));
        }

        let selected_receipts = installations
            .iter()
            .filter(|installation| {
                plan.artifact
                    .installation_ids
                    .iter()
                    .any(|id| *id == installation.id)
            })
            .cloned()
            .collect::<Vec<_>>();
        let selected_sources = resource
            .sources
            .iter()
            .filter(|source| plan.artifact.source_ids.contains(&source.id))
            .cloned()
            .collect::<Vec<_>>();
        if selected_receipts.len() != plan.artifact.installation_ids.len()
            || selected_sources.len() != plan.artifact.source_ids.len()
        {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                "availability contributors changed after removal was prepared".to_owned(),
            )));
        }

        let (recoverable, library) = self.recoverable_content(&resource);
        let mut source_alias_removals = Vec::new();
        for source in &selected_sources {
            let allowed_roots =
                native_source_removal_roots(&self.harness_environment, &projects, source);
            let view = source_deletion_view(
                &recoverable,
                library.as_ref(),
                &resource,
                source,
                &allowed_roots,
                &projects,
                &self.harness_environment,
            );
            source_alias_removals.extend(reviewed_source_alias_removal(
                &plan.artifact,
                source,
                &allowed_roots,
                view.alias_target(),
                "availability removal",
            )?);
        }

        let source_removal = selected_sources.iter().find_map(|source| {
            let allowed_roots =
                native_source_removal_roots(&self.harness_environment, &projects, source);
            let view = source_deletion_view(
                &recoverable,
                library.as_ref(),
                &resource,
                source,
                &allowed_roots,
                &projects,
                &self.harness_environment,
            );
            matches!(
                view.state,
                engine::insights::deletion::DeletionArtifactState::Clean
            )
            .then_some((view.target?, view.installation?))
        });
        let mut receipt_removals = selected_receipts
            .iter()
            .filter(|installation| installation.linked_alias.is_some())
            .filter_map(|installation| {
                targets
                    .iter()
                    .find(|target| target.id == installation.target_id)
                    .cloned()
                    .map(|target| (target, installation.clone()))
            })
            .collect::<Vec<_>>();
        if let Some(installation) = selected_receipts
            .iter()
            .find(|installation| installation.linked_alias.is_none())
            && let Some(target) = targets
                .iter()
                .find(|target| target.id == installation.target_id)
        {
            receipt_removals.push((target.clone(), installation.clone()));
        }
        if matches!(
            plan.artifact.state,
            engine::insights::deletion::DeletionArtifactState::Clean
        ) && source_removal.is_none()
            && receipt_removals.is_empty()
            && source_alias_removals.is_empty()
        {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                "availability removal target is unavailable".to_owned(),
            )));
        }

        self.checkpoint_external_effect(operation)?;
        if matches!(
            plan.artifact.state,
            engine::insights::deletion::DeletionArtifactState::Clean
        ) {
            if !receipt_removals.is_empty() {
                for (target, installation) in &receipt_removals {
                    self.harness_target_gateway.remove(target, installation)?;
                }
            } else if let Some((target, installation)) = source_removal {
                harnesses::workflow::remove_installation(&target, &installation)?;
            }
            #[cfg(test)]
            self.maybe_inject_failure(FailurePoint::NativeArtifactRemoved)?;
        }
        if matches!(
            plan.artifact.state,
            engine::insights::deletion::DeletionArtifactState::Clean
                | engine::insights::deletion::DeletionArtifactState::Missing
        ) {
            remove_source_aliases(&source_alias_removals)?;
        }

        let metadata_result = self.with_authoritative_index_store_locked(|store| {
            // Publication re-verifies changed canonical bundles; no entrypoint content is needed.
            let mut snapshot = store.authoritative_metadata_snapshot()?;
            let resource = snapshot
                .resources
                .iter_mut()
                .find(|resource| resource.id == plan.resource_id.as_str())
                .ok_or_else(|| {
                    LibraryError::Invalid("availability Resource is missing".to_owned())
                })?;
            if plan
                .precondition
                .bundle_digest()
                .is_none_or(|expected| *expected != resource.bundle_digest)
            {
                return Err(LibraryError::Conflict(
                    "resource changed while availability was being removed".to_owned(),
                ));
            }
            for expected in &selected_receipts {
                let current = snapshot
                    .installation_receipts
                    .iter()
                    .find(|installation| installation.id == expected.id)
                    .ok_or_else(|| {
                        LibraryError::Invalid(format!(
                            "installation receipt {} disappeared during removal",
                            expected.id
                        ))
                    })?;
                if !current.receipt_matches(expected) {
                    return Err(LibraryError::Conflict(format!(
                        "installation receipt {} changed during removal",
                        expected.id
                    )));
                }
            }
            snapshot.installation_receipts.retain(|installation| {
                !plan
                    .artifact
                    .installation_ids
                    .iter()
                    .any(|id| *id == installation.id)
            });
            // Kitling took these copies away, so nothing is missing: their records go. Only a
            // copy still on disk (one this removal left alone) or a Project's last copy stays,
            // as Missing: a Project's keeps the Resource that Project's (`resource_is_global`,
            // project trust).
            let copy_is_gone = matches!(
                plan.artifact.state,
                engine::insights::deletion::DeletionArtifactState::Clean
                    | engine::insights::deletion::DeletionArtifactState::Missing
            );
            let mut source_changes = Vec::new();
            let mut forgotten = Vec::new();
            for expected in &selected_sources {
                let current = resource
                    .sources
                    .iter()
                    .find(|source| source.id == expected.id)
                    .ok_or_else(|| {
                        LibraryError::Invalid(format!(
                            "native source {} disappeared during removal",
                            expected.id
                        ))
                    })?;
                if current != expected {
                    return Err(LibraryError::Conflict(format!(
                        "native source {} changed during removal",
                        expected.id
                    )));
                }
                let projects_last_copy = expected.scope == domain::resource::Scope::Project
                    && !resource.sources.iter().any(|other| {
                        other.project_id == expected.project_id
                            && !selected_sources
                                .iter()
                                .any(|selected| selected.id == other.id)
                    });
                if copy_is_gone && !projects_last_copy {
                    forgotten.push(expected.id.as_str());
                } else if current.status != SourceStatus::Missing {
                    source_changes.push((expected.id.as_str(), SourceStatus::Missing));
                }
            }
            if !source_changes.is_empty() || !forgotten.is_empty() {
                for source_id in forgotten {
                    resource
                        .remove_source(source_id)
                        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
                }
                let transition = resource
                    .transition_source_statuses(
                        source_changes,
                        Some(storage::utc_timestamp(Utc::now())),
                    )
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?;
                let (next_resource, effect) = transition.into_parts();
                if effect.is_some() {
                    return Err(LibraryError::Invalid(
                        "source status transition changed Target artifact inputs".to_owned(),
                    ));
                }
                *resource = next_resource;
            }
            snapshot.history.insert(
                0,
                availability_removal_history(
                    operation,
                    plan,
                    &resource.name,
                    selected_receipts.first().map(|receipt| &receipt.target_id),
                ),
            );
            // Only this Resource's metadata changed: the rest of the Library is published as
            // stored, without verifying every other Resource's files again.
            store.publish_authoritative_resource(
                &snapshot,
                plan.resource_id.as_str(),
                &format!("availability-removal-{}", operation.ledger_id()),
            )
        });
        self.record_deletion_metadata(operation, metadata_result)?;
        Ok(MutationOutcome::AvailabilityRemoved {
            resource_id: plan.resource_id.clone(),
            affected_harnesses: plan.artifact.harnesses.clone(),
        })
    }

    #[allow(clippy::too_many_lines)]
    fn prepare_resource_deletion_locked(
        &self,
        plan: &ResourceDeletionPlan,
    ) -> Result<PreparedDeletion, SqliteLibraryBackendError> {
        let (resource, projects, targets, installations) = self.review_deletion_locked(
            plan.validate(
                Utc::now().timestamp_millis(),
                engine::insights::deletion::DEFAULT_DELETION_PLAN_MAX_AGE_MS,
            ),
            &plan.resource_id,
            &plan.precondition,
        )?;

        // Kitling's own delivery adopted back by mistake leaves without its sources: they are
        // another Resource's delivered copy (or Kitling's plugin folder), so only the metadata
        // that tracked them goes. Only such an echo may be deleted by a plan without them.
        let (recoverable, library) = self.recoverable_content(&resource);
        let detach_sources = !resource.sources.is_empty()
            && plan
                .artifacts
                .iter()
                .all(|artifact| artifact.source_ids.is_empty())
            && self.is_own_delivery_echo(&resource)?;
        let source_views = resource
            .sources
            .iter()
            .filter(|_| !detach_sources)
            .map(|source| {
                let allowed_roots =
                    native_source_removal_roots(&self.harness_environment, &projects, source);
                let view = source_deletion_view(
                    &recoverable,
                    library.as_ref(),
                    &resource,
                    source,
                    &allowed_roots,
                    &projects,
                    &self.harness_environment,
                );
                (source, allowed_roots, view)
            })
            .collect::<Vec<_>>();
        // Receipts grouped by physical artifact root, in first-seen order.
        let mut grouped = Vec::<(String, Vec<domain::installation::InstallationReceipt>)>::new();
        let mut group_index = HashMap::<String, usize>::new();
        for installation in installations {
            let artifact_root = physical_path_or_original(Path::new(&installation.artifact_root))
                .to_string_lossy()
                .into_owned();
            match group_index.entry(artifact_root) {
                Entry::Occupied(entry) => grouped[*entry.get()].1.push(installation),
                Entry::Vacant(entry) => {
                    grouped.push((entry.key().clone(), vec![installation]));
                    entry.insert(grouped.len() - 1);
                }
            }
        }
        let mut actual_roots = grouped
            .iter()
            .map(|(artifact_root, _)| artifact_root.clone())
            .collect::<HashSet<_>>();
        for (_, _, view) in &source_views {
            actual_roots.insert(view.artifact_root.to_string_lossy().into_owned());
        }
        if actual_roots.len() != plan.artifacts.len() {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                "native artifacts changed after deletion was prepared".to_owned(),
            )));
        }

        let mut removed_roots = HashSet::with_capacity(actual_roots.len());
        let mut receipt_removals =
            Vec::<(HarnessTarget, domain::installation::InstallationReceipt)>::new();
        let mut source_removals =
            Vec::<(HarnessTarget, domain::installation::InstallationReceipt)>::new();
        let mut source_alias_removals = Vec::<(PathBuf, PathBuf, PathBuf)>::new();
        // Copies that changed in a harness and that the person confirmed deleting anyway: each
        // goes to the Trash with the fingerprint the plan recorded, and the links of a linked
        // pair that lead to one leave without their own content check.
        let mut trash_moves = Vec::<(
            HarnessTarget,
            domain::installation::InstallationReceipt,
            String,
        )>::new();
        let mut changed_copy_links =
            Vec::<(HarnessTarget, domain::installation::InstallationReceipt)>::new();
        for (artifact_root, receipts) in &grouped {
            let artifact_id = sha256(artifact_root.as_bytes());
            let planned = plan
                .artifacts
                .iter()
                .find(|artifact| artifact.artifact_id == artifact_id)
                .ok_or_else(|| {
                    SqliteLibraryBackendError::Index(LibraryError::Conflict(
                        "native artifact changed after deletion was prepared".to_owned(),
                    ))
                })?;
            let receipt_fingerprint = physical_receipt_fingerprint(&receipts[0])
                .unwrap_or_else(|| receipts[0].digest.clone());
            if planned.display_path != *artifact_root {
                return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                    "native artifact fingerprint changed after deletion was prepared".to_owned(),
                )));
            }
            if receipts
                .iter()
                .filter_map(physical_receipt_fingerprint)
                .any(|fingerprint| fingerprint != receipt_fingerprint)
            {
                return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                    "multiple installation receipts disagree about one native artifact".to_owned(),
                )));
            }
            let artifact_path = Path::new(artifact_root);
            let artifact_exists = match fs::symlink_metadata(artifact_path) {
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => {
                    return Err(SqliteLibraryBackendError::Authoring(
                        storage::authoring::AuthoringError::Io {
                            operation: "inspect resource deletion artifact",
                            path: artifact_path.to_path_buf(),
                            source: error,
                        },
                    ));
                }
            };
            if artifact_exists {
                if matches!(
                    planned.state,
                    engine::insights::deletion::DeletionArtifactState::Missing
                ) {
                    return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                        "native artifact appeared after deletion was prepared".to_owned(),
                    )));
                }
                let confirmed_change = planned.state == DeletionArtifactState::ConfirmedChanged;
                if !confirmed_change
                    && planned.expected_fingerprint.as_deref() != Some(receipt_fingerprint.as_str())
                {
                    return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                        "native artifact fingerprint changed after deletion was prepared"
                            .to_owned(),
                    )));
                }
                let mut aliases = Vec::new();
                for receipt in receipts
                    .iter()
                    .filter(|receipt| receipt.linked_alias.is_some())
                {
                    let alias_target = targets
                        .iter()
                        .find(|target| target.id == receipt.target_id)
                        .ok_or_else(|| {
                            SqliteLibraryBackendError::Index(LibraryError::Invalid(
                                "linked alias target is no longer available".to_owned(),
                            ))
                        })?;
                    aliases.push((alias_target.clone(), (*receipt).clone()));
                }
                let owner = receipts
                    .iter()
                    .find(|receipt| receipt.linked_alias.is_none())
                    .ok_or_else(|| {
                        SqliteLibraryBackendError::Index(LibraryError::Invalid(
                            "linked installation has no regular owner".to_owned(),
                        ))
                    })?;
                let owner_target = targets
                    .iter()
                    .find(|target| target.id == owner.target_id)
                    .ok_or_else(|| {
                        SqliteLibraryBackendError::Index(LibraryError::Invalid(
                            "linked owner target is no longer available".to_owned(),
                        ))
                    })?;
                if confirmed_change {
                    // The first verification: the copy still holds the changed bytes the person
                    // confirmed, or nothing of the Resource is removed.
                    let current =
                        harnesses::workflow::changed_copy_fingerprint(owner_target, owner).ok();
                    let Some(expected) = planned
                        .expected_fingerprint
                        .clone()
                        .filter(|expected| current.as_ref() == Some(expected))
                    else {
                        return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                            "native artifact changed after deletion was prepared".to_owned(),
                        )));
                    };
                    changed_copy_links.extend(aliases);
                    trash_moves.push((owner_target.clone(), (*owner).clone(), expected));
                } else {
                    receipt_removals.extend(aliases);
                    receipt_removals.push((owner_target.clone(), (*owner).clone()));
                }
            }
            removed_roots.insert(artifact_root.clone());
        }

        for (source, allowed_roots, view) in &source_views {
            let allowed_roots = allowed_roots.as_slice();
            let artifact_root = view.artifact_root.to_string_lossy().into_owned();
            let artifact_id = sha256(artifact_root.as_bytes());
            let planned = plan
                .artifacts
                .iter()
                .find(|artifact| artifact.artifact_id == artifact_id)
                .ok_or_else(|| {
                    SqliteLibraryBackendError::Index(LibraryError::Conflict(
                        "native source changed after deletion was prepared".to_owned(),
                    ))
                })?;
            // A confirmed changed copy must still be the change the plan recorded: the view's
            // fingerprint is the copy's bytes now.
            let states_agree = match planned.state {
                DeletionArtifactState::Clean | DeletionArtifactState::Missing => true,
                DeletionArtifactState::ConfirmedChanged => {
                    view.state == DeletionArtifactState::Modified
                }
                DeletionArtifactState::Modified | DeletionArtifactState::Blocked => false,
            };
            if planned.display_path != artifact_root
                || planned.expected_fingerprint != view.expected_fingerprint
                || !states_agree
            {
                return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                    "native source changed after deletion was prepared".to_owned(),
                )));
            }
            source_alias_removals.extend(reviewed_source_alias_removal(
                planned,
                source,
                allowed_roots,
                view.alias_target(),
                "deletion",
            )?);
            if removed_roots.contains(&artifact_root) {
                continue;
            }
            match view.state {
                engine::insights::deletion::DeletionArtifactState::Missing => {}
                // A link to files outside Kitling's folders: the link alone leaves, above.
                engine::insights::deletion::DeletionArtifactState::Clean
                    if view.link_only_target.is_some() => {}
                engine::insights::deletion::DeletionArtifactState::Clean => {
                    let target = view.target.as_ref().ok_or_else(|| {
                        SqliteLibraryBackendError::Index(LibraryError::Invalid(
                            "native source target is unavailable".to_owned(),
                        ))
                    })?;
                    let installation = view.installation.as_ref().ok_or_else(|| {
                        SqliteLibraryBackendError::Index(LibraryError::Invalid(
                            "native source fingerprint is unavailable".to_owned(),
                        ))
                    })?;
                    source_removals.push((target.clone(), installation.clone()));
                }
                engine::insights::deletion::DeletionArtifactState::Modified
                    if planned.state == DeletionArtifactState::ConfirmedChanged =>
                {
                    let (Some(target), Some(installation), Some(expected)) = (
                        view.target.as_ref(),
                        view.installation.as_ref(),
                        view.expected_fingerprint.as_ref(),
                    ) else {
                        return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                            "changed native source is unavailable".to_owned(),
                        )));
                    };
                    trash_moves.push((target.clone(), installation.clone(), expected.clone()));
                }
                engine::insights::deletion::DeletionArtifactState::Modified
                | engine::insights::deletion::DeletionArtifactState::ConfirmedChanged
                | engine::insights::deletion::DeletionArtifactState::Blocked => {
                    return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                        "native source is not safe to remove".to_owned(),
                    )));
                }
            }
            removed_roots.insert(artifact_root);
        }

        if !trash_moves.is_empty() && !self.trash.is_available() {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                "there is no Trash to move the changed copies to on this system".to_owned(),
            )));
        }
        Ok(PreparedDeletion {
            bundle_digest: resource.bundle_digest.as_str().to_owned(),
            trash_moves,
            receipt_removals,
            source_removals,
            changed_copy_links,
            source_alias_removals,
        })
    }

    fn remove_prepared_natives(
        &self,
        prepared: &PreparedDeletion,
    ) -> Result<(), SqliteLibraryBackendError> {
        for (target, installation, expected) in &prepared.trash_moves {
            harnesses::workflow::trash_changed_copy(target, installation, expected, |path| {
                self.trash.move_item(path)
            })?;
            #[cfg(test)]
            self.maybe_inject_failure(FailurePoint::NativeArtifactRemoved)?;
        }
        for (target, installation) in &prepared.receipt_removals {
            self.harness_target_gateway.remove(target, installation)?;
            #[cfg(test)]
            self.maybe_inject_failure(FailurePoint::NativeArtifactRemoved)?;
        }
        for (target, installation) in &prepared.source_removals {
            harnesses::workflow::remove_installation(target, installation)?;
            #[cfg(test)]
            self.maybe_inject_failure(FailurePoint::NativeArtifactRemoved)?;
        }
        for (target, receipt) in &prepared.changed_copy_links {
            harnesses::linked_delivery::remove_link_to_changed_copy(target, receipt)?;
        }
        remove_source_aliases(&prepared.source_alias_removals)?;
        Ok(())
    }

    pub(super) fn delete_resource(
        &self,
        plan: &ResourceDeletionPlan,
        operation: &OperationContext,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let mut session = LibraryWriteSession::acquire(&self.data_root)?;
        let prepared = self.prepare_resource_deletion_locked(plan)?;
        // Persist the external-effect intent before touching the first native root. If a later
        // adapter call fails (or the process crashes), the mutation is already past the safe
        // terminal-failure checkpoint and recovery can inspect the bounded operation details.
        self.checkpoint_external_effect(operation)?;
        self.remove_prepared_natives(&prepared)?;
        self.record_deletion_metadata(
            operation,
            session.remove_canonical_resource(plan.resource_id.as_str(), &prepared.bundle_digest),
        )?;
        Ok(MutationOutcome::ResourceDeleted {
            resource_id: plan.resource_id.clone(),
            native_artifact_count: prepared.native_artifact_count(),
        })
    }

    /// [`engine::mutations::LibraryMutation::DeleteResources`]: the Resources of `plans`, under
    /// one admission and one write session, each recorded as its own `delete-resource`
    /// operation so recovery reads it as a lone deletion, in the order the module docs give
    /// (every Resource checked and its copies moved aside; each folder flushed once; every copy
    /// checked again; the copies of Resources that changed put back; then the rest deleted and
    /// published together). A failure that belongs to one Resource (it changed since its plan,
    /// or its plan is too old) skips it, left as it was with its operation `Failed`; a failure
    /// of the whole run (I/O, storage, recovery) stops it, and nothing is deleted after it. A
    /// Resource with a changed copy the person confirmed (it goes to the Trash) is deleted on
    /// its own after the rest. With none deleted, the stop's error, or else the first skip's,
    /// is the mutation's. `written` are the harness folders its plans name, read before it
    /// applies.
    pub(super) fn delete_resources(
        &mut self,
        library: &engine::ids::LibraryId,
        plans: &[ResourceDeletionPlan],
        written: Vec<std::path::PathBuf>,
        operation: &OperationContext,
    ) -> Result<
        engine::applications::OperationResult<engine::applications::MutationExecution>,
        SqliteLibraryBackendError,
    > {
        use engine::applications::{MutationExecution, OperationResult};
        let _span = tracing::info_span!(
            "library.delete_resources",
            library_id = %library,
            generation = operation.generation().get(),
            resources = plans.len(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let admission = self.acquire_admission()?;
        let mut session = LibraryWriteSession::acquire(&self.data_root)?;
        let mut run = RunEnd::default();
        // A Trash move can't be put back, so a Resource that makes one never waits in the run.
        let (trashed, batched): (Vec<_>, Vec<_>) = plans
            .iter()
            .enumerate()
            .partition(|(_, plan)| goes_to_trash(plan));
        self.delete_in_run(batched, &mut run, operation);
        for (index, plan) in trashed {
            // Only closing the Library cancels: what already went is still published.
            if run.stopped.is_some() || operation.is_cancelled() {
                break;
            }
            let step = operation.ledger_step();
            match self.remove_deletion_step(&step, plan) {
                Ok(prepared) => run.deleted.push(RunMember {
                    index,
                    step,
                    plan,
                    prepared,
                }),
                Err(error) => run.fail(index, &plan.resource_id, error),
            }
        }
        run.deleted.sort_by_key(|member| member.index);
        if !run.deleted.is_empty() {
            let removals = run
                .deleted
                .iter()
                .map(|member| {
                    (
                        member.plan.resource_id.as_str(),
                        member.prepared.bundle_digest.as_str(),
                    )
                })
                .collect::<Vec<_>>();
            if let Err(error) = session.remove_canonical_resources(&removals) {
                let message = error.to_string();
                for member in &run.deleted {
                    self.require_operation_recovery(&member.step, &message);
                }
                return Err(error.into());
            }
            for member in &run.deleted {
                self.record_deletion_metadata(
                    &member.step,
                    Ok::<(), SqliteLibraryBackendError>(()),
                )?;
            }
        }
        drop(session);
        self.own_harness_writes
            .record(written, std::time::Instant::now());
        if run.deleted.is_empty() {
            return run.into_error().map_or(Ok(OperationResult::Cancelled), Err);
        }
        let indexed_model = self.indexed_read_model()?;
        self.ensure_catalog_runtime_evidence();
        for member in &run.deleted {
            self.with_index_store(|store| {
                store
                    .update_operation(
                        member.step.ledger_id(),
                        OperationLedgerState::Complete,
                        None,
                    )
                    .map(|_| ())
            })?;
        }
        drop(admission);
        let read_model = super::resource_queries::compact_read_model(
            library,
            operation.generation(),
            indexed_model,
            &self.harness_environment,
            &self.harness_configuration,
            &self.runtime_evidence,
        );
        Ok(OperationResult::Completed(MutationExecution {
            read_model,
            outcome: run.outcome(),
        }))
    }

    fn delete_in_run<'a>(
        &self,
        members: Vec<(usize, &'a ResourceDeletionPlan)>,
        run: &mut RunEnd<'a>,
        operation: &OperationContext,
    ) {
        // 1. Each Resource checked, its intent recorded, its copies moved aside unflushed. Its
        //    linked aliases stay in place.
        let mut taken = Vec::new();
        let mut aside = Vec::new();
        for (index, plan) in members {
            if run.stopped.is_some() || operation.is_cancelled() {
                break;
            }
            match self.take_run_member(index, plan, operation) {
                Ok(member) => taken.push(member),
                Err(untaken) => match *untaken {
                    Untaken::Untouched(error) => run.fail(index, &plan.resource_id, error),
                    Untaken::Aside(member, quarantined, error) => {
                        let message = error.to_string();
                        run.fail(index, &plan.resource_id, error);
                        aside.push((*member, quarantined, message));
                    }
                },
            }
        }
        if run.stopped.is_some() {
            self.put_back_after_stop(aside, taken, run);
            return;
        }
        #[cfg(test)]
        self.maybe_crash(FailurePoint::RunQuarantined);

        // 2. Each folder flushed once.
        let (members, quarantines): (Vec<_>, Vec<_>) = taken.into_iter().unzip();
        let counts = quarantines.iter().map(Vec::len).collect::<Vec<_>>();
        let flushed = match harnesses::filesystem::flush_quarantines(
            quarantines.into_iter().flatten().collect(),
        ) {
            Ok(flushed) => regroup(flushed, &counts),
            Err(failed) => {
                if let Some(first) = members.first() {
                    run.stop(&first.plan.resource_id, failed.error.into());
                }
                let taken = members
                    .into_iter()
                    .zip(regroup(failed.artifacts, &counts))
                    .collect();
                self.put_back_after_stop(aside, taken, run);
                return;
            }
        };
        #[cfg(test)]
        {
            self.run_copy_sync_hook(super::CopySyncHookPoint::RunFlushed);
            self.maybe_crash(FailurePoint::RunFlushed);
        }

        // 3. Every copy checked again, before anything is deleted or unlinked.
        let mut ready = Vec::with_capacity(members.len());
        for (member, flushed) in members.into_iter().zip(flushed) {
            match flushed.iter().try_for_each(FlushedQuarantine::check) {
                Ok(()) => ready.push((member, flushed)),
                Err(error) => {
                    let error = SqliteLibraryBackendError::from(error);
                    let message = error.to_string();
                    run.fail(member.index, &member.plan.resource_id, error);
                    aside.push((member, unflushed(flushed), message));
                }
            }
        }
        if run.stopped.is_some() {
            let ready = ready
                .into_iter()
                .map(|(member, flushed)| (member, unflushed(flushed)))
                .collect();
            self.put_back_after_stop(aside, ready, run);
            return;
        }

        // 4. The copies of every Resource skipped once its copies were aside go back.
        self.put_back(aside, run);
        if run.stopped.is_some() {
            let ready = ready
                .into_iter()
                .map(|(member, flushed)| (member, unflushed(flushed)))
                .collect();
            self.put_back_after_stop(Vec::new(), ready, run);
            return;
        }

        // 5. The rest, in order: linked aliases unlinked first, then the copies deleted.
        let mut ready = ready.into_iter();
        while let Some((member, flushed)) = ready.next() {
            if let Err(error) = member.finish(flushed) {
                let message = error.to_string();
                self.require_operation_recovery(&member.step, &message);
                run.stop(
                    &member.plan.resource_id,
                    SqliteLibraryBackendError::RecoveryRequired {
                        operation_id: member.step.ledger_id().to_owned(),
                        message,
                    },
                );
                let rest = ready
                    .map(|(member, flushed)| (member, unflushed(flushed)))
                    .collect();
                self.put_back_after_stop(Vec::new(), rest, run);
                return;
            }
            run.deleted.push(member);
        }
        #[cfg(test)]
        self.maybe_crash(FailurePoint::RunDeleted);
    }

    fn take_run_member<'a>(
        &self,
        index: usize,
        plan: &'a ResourceDeletionPlan,
        operation: &OperationContext,
    ) -> Result<(RunMember<'a>, Vec<QuarantinedArtifact>), Box<Untaken<'a>>> {
        let untouched = |error| Box::new(Untaken::Untouched(error));
        let step = operation.ledger_step();
        let (kind, details) = super::recovery::deletion_ledger_details(plan).map_err(untouched)?;
        self.begin_admitted_operation_locked(&step, kind, &details)
            .map_err(untouched)?;
        let checked = self
            .prepare_resource_deletion_locked(plan)
            .and_then(|prepared| {
                self.check_linked_aliases(&prepared)?;
                // As a lone deletion: the intent is durable before the first copy moves.
                self.checkpoint_external_effect(&step)?;
                Ok(prepared)
            });
        let prepared = match checked {
            Ok(prepared) => prepared,
            Err(error) => {
                self.fail_operation_ledger(step.ledger_id(), &error.to_string());
                return Err(untouched(error));
            }
        };
        let member = RunMember {
            index,
            step,
            plan,
            prepared,
        };
        let mut quarantined = Vec::new();
        #[cfg(test)]
        if let Err(error) = self.maybe_inject_io_failure(FailurePoint::RunQuarantineIo(index)) {
            return Err(Box::new(Untaken::Aside(
                Box::new(member),
                quarantined,
                error,
            )));
        }
        match member.prepared.quarantine_copies(&mut quarantined) {
            Ok(()) => Ok((member, quarantined)),
            Err(error) => Err(Box::new(Untaken::Aside(
                Box::new(member),
                quarantined,
                error,
            ))),
        }
    }

    fn check_linked_aliases(
        &self,
        prepared: &PreparedDeletion,
    ) -> Result<(), SqliteLibraryBackendError> {
        for (target, receipt) in prepared.linked_aliases() {
            match harnesses::linked_delivery::inspect_linked_installation(
                target,
                &self.harness_environment,
                receipt,
            )? {
                harnesses::workflow::TargetObservation::InSync
                | harnesses::workflow::TargetObservation::Missing => {}
                harnesses::workflow::TargetObservation::Modified => {
                    return Err(SqliteLibraryBackendError::Harness(
                        harnesses::error::HarnessError::TargetChanged(PathBuf::from(
                            &receipt.artifact_root,
                        )),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Step 4: puts every copy of `aside` back under its own name (each renamed back, then each
    /// folder flushed once) and records each Resource's deletion `Failed` with its message. A
    /// Resource whose copies can't all be proven back is left for recovery and stops the run.
    fn put_back(&self, aside: Vec<Aside<'_>>, run: &mut RunEnd<'_>) {
        if aside.is_empty() {
            return;
        }
        let counts = aside
            .iter()
            .map(|(_, quarantined, _)| quarantined.len())
            .collect::<Vec<_>>();
        let (members, quarantines): (Vec<_>, Vec<_>) = aside
            .into_iter()
            .map(|(member, quarantined, message)| ((member, message), quarantined))
            .unzip();
        let renamed =
            harnesses::filesystem::rename_back(quarantines.into_iter().flatten().collect());
        #[cfg(test)]
        self.maybe_crash(FailurePoint::RunRenamedBack);
        let back = match renamed.flush() {
            Ok(()) => vec![true; counts.iter().sum()],
            Err(failed) => {
                tracing::warn!(error = %failed.error, "a deleted Resource's copy could not be put back");
                failed.back
            }
        };
        for ((member, message), back) in members.into_iter().zip(regroup(back, &counts)) {
            if back.iter().all(|back| *back) {
                // The flushed renames back prove its copies whole under their own names, and
                // its linked aliases were never touched: nothing of it was removed.
                self.record_put_back(&member.step, &message);
            } else {
                let message = format!("{message}; its copies could not all be put back");
                self.require_operation_recovery(&member.step, &message);
                run.stop(
                    &member.plan.resource_id,
                    SqliteLibraryBackendError::RecoveryRequired {
                        operation_id: member.step.ledger_id().to_owned(),
                        message,
                    },
                );
            }
        }
    }

    fn put_back_after_stop<'a>(
        &self,
        mut aside: Vec<Aside<'a>>,
        taken: Vec<(RunMember<'a>, Vec<QuarantinedArtifact>)>,
        run: &mut RunEnd<'a>,
    ) {
        let stop = run.stopped.as_ref().map_or_else(String::new, |(_, error)| {
            format!("the deletion run stopped before it: {error}")
        });
        aside.extend(
            taken
                .into_iter()
                .map(|(member, quarantined)| (member, quarantined, stop.clone())),
        );
        self.put_back(aside, run);
    }

    /// Records that the deletion `step` removed nothing: its copies are back under their own
    /// names, flushed.
    fn record_put_back(&self, step: &OperationContext, message: &str) {
        if let Err(error) = self.with_index_store(|store| {
            store
                .update_operation(
                    step.ledger_id(),
                    OperationLedgerState::Failed,
                    Some(message),
                )
                .map(|_| ())
        }) {
            tracing::error!(
                operation_id = step.ledger_id(),
                error = %error,
                original_error = message,
                "operation ledger could not record a deletion put back"
            );
        }
    }

    fn remove_deletion_step(
        &self,
        step: &OperationContext,
        plan: &ResourceDeletionPlan,
    ) -> Result<PreparedDeletion, SqliteLibraryBackendError> {
        let (kind, details) = super::recovery::deletion_ledger_details(plan)?;
        self.begin_admitted_operation_locked(step, kind, &details)?;
        let result = self
            .prepare_resource_deletion_locked(plan)
            .and_then(|prepared| {
                // As a lone deletion: the intent is durable before the first native root changes.
                self.checkpoint_external_effect(step)?;
                self.remove_prepared_natives(&prepared)?;
                Ok(prepared)
            });
        if let Err(error) = &result {
            let message = error.to_string();
            if self.fail_operation_ledger(step.ledger_id(), &message)
                == Some(OperationLedgerState::RecoveryRequired)
            {
                return Err(SqliteLibraryBackendError::RecoveryRequired {
                    operation_id: step.ledger_id().to_owned(),
                    message,
                });
            }
        }
        result
    }
}

pub(super) fn availability_removal_history(
    operation: &OperationContext,
    plan: &AvailabilityRemovalPlan,
    resource_name: &str,
    target_id: Option<&domain::identifiers::TargetId>,
) -> domain::library::HistoryEntry {
    let harnesses = plan
        .artifact
        .harnesses
        .iter()
        .map(|harness| harnesses::spec::display_name(*harness))
        .collect::<Vec<_>>()
        .join(", ");
    domain::library::HistoryEntry {
        id: format!("availability-removal-{}", operation.ledger_id()),
        resource_id: plan.resource_id.to_string(),
        target_id: target_id.map_or_else(|| "availability".to_owned(), ToString::to_string),
        action: domain::installation::ChangeKind::Remove,
        path: plan.artifact.display_path.clone(),
        timestamp: storage::utc_timestamp(Utc::now()),
        summary: format!("Removed {resource_name} from {harnesses}"),
    }
}

struct PreparedDeletion {
    bundle_digest: String,
    trash_moves: Vec<(
        HarnessTarget,
        domain::installation::InstallationReceipt,
        String,
    )>,
    receipt_removals: Vec<(HarnessTarget, domain::installation::InstallationReceipt)>,
    source_removals: Vec<(HarnessTarget, domain::installation::InstallationReceipt)>,
    changed_copy_links: Vec<(HarnessTarget, domain::installation::InstallationReceipt)>,
    source_alias_removals: Vec<(PathBuf, PathBuf, PathBuf)>,
}

impl PreparedDeletion {
    fn native_artifact_count(&self) -> usize {
        self.receipt_removals
            .iter()
            .filter(|(_, installation)| {
                !installation
                    .linked_alias
                    .as_ref()
                    .is_some_and(|link| link.through_folder)
            })
            .count()
            + self.source_removals.len()
            + self.trash_moves.len()
    }

    fn linked_aliases(
        &self,
    ) -> impl Iterator<Item = &(HarnessTarget, domain::installation::InstallationReceipt)> {
        self.receipt_removals
            .iter()
            .filter(|(_, receipt)| receipt.linked_alias.is_some())
    }

    /// The copies Kitling wrote that it removes (never a linked alias).
    fn owner_receipts(
        &self,
    ) -> impl Iterator<Item = &(HarnessTarget, domain::installation::InstallationReceipt)> {
        self.receipt_removals
            .iter()
            .filter(|(_, receipt)| receipt.linked_alias.is_none())
    }

    fn copies(
        &self,
    ) -> impl Iterator<Item = &(HarnessTarget, domain::installation::InstallationReceipt)> {
        self.owner_receipts().chain(&self.source_removals)
    }

    fn quarantine_copies(
        &self,
        quarantined: &mut Vec<QuarantinedArtifact>,
    ) -> Result<(), SqliteLibraryBackendError> {
        for (target, receipt) in self.owner_receipts() {
            quarantined.push(harnesses::workflow::quarantine_installation(
                target, receipt,
            )?);
        }
        for (target, copy) in &self.source_removals {
            quarantined.push(harnesses::workflow::quarantine_copy(target, copy)?);
        }
        Ok(())
    }
}

fn goes_to_trash(plan: &ResourceDeletionPlan) -> bool {
    plan.artifacts
        .iter()
        .any(|artifact| artifact.state == DeletionArtifactState::ConfirmedChanged)
}

/// Whether `error` belongs to one Resource of a Delete run, which the run skips (it changed
/// since its plan, a copy changed in a harness, or its plan is too old), rather than to the
/// whole run, which stops it (I/O, storage, recovery).
fn deletion_skip(error: &SqliteLibraryBackendError) -> Option<DeletionSkip> {
    use SqliteLibraryBackendError as Error;
    match error {
        Error::Index(LibraryError::Validation(source)) => Some(
            if matches!(
                source.downcast_ref::<engine::insights::deletion::ResourceDeletionPlanError>(),
                Some(engine::insights::deletion::ResourceDeletionPlanError::Expired { .. })
            ) {
                DeletionSkip::PlanExpired
            } else {
                DeletionSkip::Changed
            },
        ),
        Error::StaleResource(_)
        | Error::Index(
            LibraryError::Conflict(_) | LibraryError::Invalid(_) | LibraryError::NotFound(_),
        )
        | Error::Target(engine::target_application::TargetApplicationError::Stale { .. }) => {
            Some(DeletionSkip::Changed)
        }
        Error::Library(_)
        | Error::Index(_)
        | Error::Usage(_)
        | Error::IndexPoisoned
        | Error::Authoring(_)
        | Error::Harness(harnesses::error::HarnessError::Io { .. })
        | Error::Target(_)
        | Error::RecoveryRequired { .. }
        | Error::MutationPayloadRequired
        | Error::LibraryFile(_) => None,
        Error::Harness(_) => Some(DeletionSkip::Changed),
    }
}

fn regroup<T>(items: Vec<T>, counts: &[usize]) -> Vec<Vec<T>> {
    let mut items = items.into_iter();
    counts
        .iter()
        .map(|count| items.by_ref().take(*count).collect())
        .collect()
}

/// Flushed quarantines as they were before the flush, to be put back.
fn unflushed(flushed: Vec<FlushedQuarantine>) -> Vec<QuarantinedArtifact> {
    flushed.into_iter().map(QuarantinedArtifact::from).collect()
}

struct RunMember<'a> {
    index: usize,
    step: OperationContext,
    plan: &'a ResourceDeletionPlan,
    prepared: PreparedDeletion,
}

impl RunMember<'_> {
    /// Step 5 for this Resource: its linked aliases unlinked first (each must still lead to its
    /// owner, whose content steps 1 and 3 checked), then each copy, `flushed`, checked once
    /// more and deleted.
    fn finish(&self, flushed: Vec<FlushedQuarantine>) -> Result<(), SqliteLibraryBackendError> {
        for (target, receipt) in self.prepared.linked_aliases() {
            harnesses::linked_delivery::remove_link_to_changed_copy(target, receipt)?;
        }
        remove_source_aliases(&self.prepared.source_alias_removals)?;
        for ((target, receipt), flushed) in self.prepared.copies().zip(flushed) {
            harnesses::workflow::remove_quarantined_installation(target, receipt, flushed)?;
        }
        Ok(())
    }
}

type Aside<'a> = (RunMember<'a>, Vec<QuarantinedArtifact>, String);

enum Untaken<'a> {
    Untouched(SqliteLibraryBackendError),
    Aside(
        Box<RunMember<'a>>,
        Vec<QuarantinedArtifact>,
        SqliteLibraryBackendError,
    ),
}

#[derive(Default)]
struct RunEnd<'a> {
    deleted: Vec<RunMember<'a>>,
    skipped: Vec<(usize, ResourceId, DeletionSkip, SqliteLibraryBackendError)>,
    stopped: Option<(ResourceId, SqliteLibraryBackendError)>,
}

impl RunEnd<'_> {
    /// The Resource at `index` failed with `error`: skipped when the failure is its own, the
    /// run's stop otherwise.
    fn fail(&mut self, index: usize, resource_id: &ResourceId, error: SqliteLibraryBackendError) {
        match deletion_skip(&error) {
            Some(reason) => self
                .skipped
                .push((index, resource_id.clone(), reason, error)),
            None => self.stop(resource_id, error),
        }
    }

    fn stop(&mut self, resource_id: &ResourceId, error: SqliteLibraryBackendError) {
        if self.stopped.is_none() {
            self.stopped = Some((resource_id.clone(), error));
        }
    }

    fn into_error(self) -> Option<SqliteLibraryBackendError> {
        let mut skipped = self.skipped;
        skipped.sort_by_key(|(index, ..)| *index);
        self.stopped
            .map(|(_, error)| error)
            .or_else(|| skipped.into_iter().next().map(|(.., error)| error))
    }

    fn outcome(self) -> MutationOutcome {
        let mut skipped = self.skipped;
        skipped.sort_by_key(|(index, ..)| *index);
        MutationOutcome::ResourcesDeleted {
            deleted: self
                .deleted
                .iter()
                .map(|member| DeletedResource {
                    resource_id: member.plan.resource_id.clone(),
                    native_artifact_count: member.prepared.native_artifact_count(),
                })
                .collect(),
            skipped: skipped
                .into_iter()
                .map(|(_, resource_id, reason, _)| SkippedDeletion {
                    resource_id,
                    reason,
                })
                .collect(),
            stopped: self.stopped.map(|(resource_id, error)| StoppedDeletion {
                resource_id,
                reason: error.to_string(),
            }),
        }
    }
}

#[cfg(test)]
mod reviewed_status_tests {
    use super::reviewed_status;
    use domain::installation::InstallationStatus;
    use engine::insights::deletion::DeletionArtifactState;

    #[test]
    fn a_review_sets_the_status_both_ways() {
        assert_eq!(
            reviewed_status(InstallationStatus::Modified, DeletionArtifactState::Clean),
            InstallationStatus::InSync
        );
        assert_eq!(
            reviewed_status(InstallationStatus::InSync, DeletionArtifactState::Modified),
            InstallationStatus::Modified
        );
        assert_eq!(
            reviewed_status(InstallationStatus::InSync, DeletionArtifactState::Clean),
            InstallationStatus::InSync
        );
        assert_eq!(
            reviewed_status(InstallationStatus::Outdated, DeletionArtifactState::Clean),
            InstallationStatus::Outdated,
            "an older revision Kitling installed stays outdated"
        );
        assert_eq!(
            reviewed_status(InstallationStatus::Modified, DeletionArtifactState::Missing),
            InstallationStatus::Modified
        );
    }
}
