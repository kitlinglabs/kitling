//! Copies the user keeps where Kitling would deliver.
//!
//! Nothing records a taken copy: the app's detail read derives it from the Target's plan and
//! from a receipt observation found `Modified`. Replace, Use Kitling's version, and Use the
//! copy's version are applied as ordinary `Install`s, so the ledger and recovery see the same
//! operation as any install.

#[cfg(test)]
use super::CopySyncHookPoint;
use super::copy_files::{plan_artifact_root, read_raw_copy, same_path};
use super::{SqliteLibraryBackend, SqliteLibraryBackendError, sync_guard::SyncGuard};
use domain::{
    identifiers::{ResourceId, RevisionId, TargetId},
    installation::{HarnessTarget, InstallPlan, InstallationReceipt, InstallationStatus},
    library::LibrarySnapshot,
    lineage::Precondition,
    resource::{NativeSourceRef, Resource, ResourceKind, Scope, SourceStatus},
};
use engine::{
    applications::{MutationExecution, OperationResult},
    ids::LibraryId,
    mutations::{LibraryMutation, MutationOutcome},
    operation::OperationContext,
    read_models::{
        CopyVersion, InstructionOverride, OtherResource, ResourceDetail, TakenCopy,
        TakenCopyReason, TakenInstructionFile,
    },
    target_application::{TargetApplication, TargetApplicationError, TargetInstallPlan},
};
use std::path::{Path, PathBuf};

impl SqliteLibraryBackend {
    pub(super) fn taken_instruction_files(
        &self,
        detail: &ResourceDetail,
        active_harnesses: &[domain::harness::HarnessId],
    ) -> Vec<TakenInstructionFile> {
        if detail.resource.kind != ResourceKind::Instruction {
            return Vec::new();
        }
        detail
            .targets
            .iter()
            .filter(|target| {
                target.scope == Scope::User
                    && active_harnesses.contains(&target.harness)
                    && engine::target_application::automatic_target_is_eligible(detail, target)
                    && !detail
                        .installation_receipts
                        .iter()
                        .any(|receipt| receipt.target_id == target.id)
            })
            .filter_map(|target| {
                let plan = self
                    .plain_install_plan(
                        &detail.resource.id,
                        ResourceKind::Instruction,
                        target,
                        &detail.precondition(),
                    )
                    .ok()?;
                let path = plan.instruction_file_taken(detail.resource.kind)?;
                let file_name = Path::new(path).file_name()?.to_string_lossy().into_owned();
                Some(TakenInstructionFile {
                    target_id: target.id.to_string(),
                    file_name,
                })
            })
            .collect()
    }

    pub(super) fn exclude_target(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
        operation: &OperationContext,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        self.with_authoritative_index_store(|store| {
            store.exclude_delivery_targets(resource_id.as_str(), &[target_id.to_owned()])?;
            let mut snapshot = store.authoritative_metadata_snapshot()?;
            let receipt_count = snapshot.installation_receipts.len();
            snapshot.installation_receipts.retain(|receipt| {
                receipt.resource_id != *resource_id
                    || receipt.target_id.as_str() != target_id
                    || receipt.status != InstallationStatus::Modified
            });
            if snapshot.installation_receipts.len() != receipt_count {
                store.publish_authoritative_receipts(
                    &snapshot,
                    &format!("keep-theirs-{}", operation.ledger_id()),
                )?;
            }
            Ok(())
        })?;
        Ok(MutationOutcome::Resource {
            resource_id: resource_id.clone(),
        })
    }

    /// Applied as one `Install`, so the ledger records the exact plan recovery needs. Bytes the
    /// Library does not hold are saved first, matched against the plan's fingerprint so unsaved
    /// edits are never overwritten.
    pub(super) fn replace_instruction_file(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target_id: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let taken = self.inspect_taken_instruction(resource_id, target_id)?;
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterPlan);
        if !taken.delivered && !taken.adopted && !taken.kept_by_self {
            let raw = read_raw_copy(&taken.taken_path)?;
            let artifact_root = plan_artifact_root(&taken.plan, &taken.taken_path);
            if raw.target_fingerprint(&artifact_root).as_deref()
                != Some(taken.plan.expected_target_fingerprint())
                || !raw
                    .files
                    .iter()
                    .any(|file| file.manifest.digest == taken.digest)
            {
                return Err(SqliteLibraryBackendError::conflict(
                    "the instruction file changed before it could be saved",
                ));
            }
            let origin = target_copy_origin(
                &taken.taken_path,
                &taken.target,
                &taken.resource,
                &taken.digest,
            );
            let files = raw.into_copy_files(&taken.resource);
            self.save_copy_version(
                resource_id,
                &taken.head_revision_id,
                &origin,
                taken.target.harness,
                files,
            )?;
            let kept_by_self = self
                .with_index_store(|store| store.revision_holds_file(resource_id, &taken.digest))?;
            if !kept_by_self {
                return Err(SqliteLibraryBackendError::conflict(
                    "the instruction file's content is not in the Library yet, so it is not replaced",
                ));
            }
            #[cfg(test)]
            self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        }
        let plan = self.finalize_replace_instruction_plan(taken)?;
        self.execute_mutation(
            library,
            &LibraryMutation::Install {
                plan: Box::new(plan),
            },
            operation,
        )
    }

    #[cfg(test)]
    pub(super) fn replace_instruction_plan(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<InstallPlan, SqliteLibraryBackendError> {
        let taken = self.inspect_taken_instruction(resource_id, target_id)?;
        if !taken.delivered && !taken.adopted && !taken.kept_by_self {
            return Err(SqliteLibraryBackendError::conflict(
                "the instruction file's content is not in the Library yet, so it is not replaced",
            ));
        }
        self.finalize_replace_instruction_plan(taken)
    }

    pub(super) fn inspect_taken_instruction(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<TakenInstructionReplacement, SqliteLibraryBackendError> {
        let (mut snapshot, head) = self.with_projection_index_store(|store| {
            Ok((
                store.authoritative_metadata_snapshot()?,
                store.resource_head(resource_id)?,
            ))
        })?;
        self.apply_inventory(&mut snapshot);
        let resource = snapshot
            .resources
            .iter()
            .find(|resource| resource.id == *resource_id)
            .cloned()
            .ok_or_else(|| {
                SqliteLibraryBackendError::conflict("the Instruction is no longer in the Library")
            })?;
        let target = snapshot
            .targets
            .iter()
            .find(|target| target.id.as_str() == target_id)
            .filter(|target| target.scope == Scope::User)
            .cloned()
            .ok_or_else(|| {
                SqliteLibraryBackendError::conflict("the AI harness is no longer available")
            })?;
        let head = head.ok_or_else(|| {
            SqliteLibraryBackendError::conflict("the Instruction has no current version")
        })?;
        let plan = self.plain_install_plan(
            resource_id,
            ResourceKind::Instruction,
            &target,
            &Precondition::HeadAndBundle {
                head: head.revision_id.clone(),
                bundle_digest: resource.bundle_digest.clone(),
            },
        )?;
        let taken = plan
            .plan
            .changes
            .iter()
            .find(|change| Some(change.path.as_str()) == plan.instruction_file_taken(resource.kind))
            .ok_or_else(|| {
                SqliteLibraryBackendError::conflict("the instruction file is no longer taken")
            })?;
        let taken_path = PathBuf::from(&taken.path);
        let digest = taken.before_digest.clone().ok_or_else(|| {
            SqliteLibraryBackendError::conflict("the instruction file is no longer taken")
        })?;
        let delivered = snapshot.installation_receipts.iter().any(|receipt| {
            receipt.resource_id != *resource_id
                && receipt.target_id == target.id
                && receipt.files.iter().any(|file| {
                    file.digest == digest && same_path(Path::new(&file.absolute_path), &taken_path)
                })
        });
        // The file was moved into a Resource whose content, now or in a recoverable revision,
        // holds exactly these bytes.
        let adopted = snapshot.resources.iter().any(|other| {
            other.sources.iter().any(|source| {
                same_path(Path::new(&source.logical_path), &taken_path)
                    || same_path(Path::new(&source.real_path), &taken_path)
            }) && (other.files.iter().any(|file| file.digest == digest)
                || self
                    .with_index_store(|store| store.revision_holds_file(&other.id, &digest))
                    .unwrap_or(false))
        });
        let kept_by_self = resource.files.iter().any(|file| file.digest == digest)
            || self
                .with_index_store(|store| store.revision_holds_file(resource_id, &digest))
                .unwrap_or(false);
        Ok(TakenInstructionReplacement {
            snapshot,
            resource,
            target,
            head_revision_id: head.revision_id,
            plan,
            taken_path,
            digest,
            delivered,
            adopted,
            kept_by_self,
        })
    }

    fn finalize_replace_instruction_plan(
        &self,
        taken: TakenInstructionReplacement,
    ) -> Result<InstallPlan, SqliteLibraryBackendError> {
        let resource_id = &taken.resource.id;
        // Where automatic delivery would link to the Codex copy, Replace links too, giving up
        // exactly the file reviewed here.
        let linked = self
            .with_index_store(|store| {
                store.delivery_resource_with_files(&crate::RULES, resource_id.as_str())
            })?
            .and_then(|delivery| {
                let link = self.in_sync_owner_link(
                    &taken.snapshot,
                    &delivery.resource,
                    &delivery.bundle,
                    &taken.target,
                )?;
                harnesses::linked_delivery::plan_linked_replacement(
                    &delivery.resource,
                    &delivery.bundle,
                    &taken.target,
                    &self.harness_environment,
                    link,
                    &taken.digest,
                )
                .ok()
            });
        Ok(linked.unwrap_or_else(|| taken.plan.into_plan()))
    }

    /// The Target's plan as a plain write, never a link: what automatic delivery checks for a
    /// taken copy, and what Replace applies when no owner copy can be linked.
    pub(super) fn plain_install_plan(
        &self,
        resource_id: &ResourceId,
        kind: ResourceKind,
        target: &HarnessTarget,
        precondition: &Precondition,
    ) -> Result<TargetInstallPlan, SqliteLibraryBackendError> {
        TargetApplication::new(
            super::repository::TargetRepository::new(self, None),
            self.harness_target_gateway.clone(),
        )
        .prepare_install_plan(
            resource_id,
            target.id.as_str(),
            &target.install_root(kind).to_string_lossy(),
            precondition,
        )
        .map_err(SqliteLibraryBackendError::Target)
    }
}

pub(super) fn instruction_overrides(
    detail: &ResourceDetail,
    active_harnesses: &[domain::harness::HarnessId],
) -> Vec<InstructionOverride> {
    if detail.resource.kind != ResourceKind::Instruction {
        return Vec::new();
    }
    detail
        .targets
        .iter()
        .filter(|target| {
            target.scope == Scope::User
                && active_harnesses.contains(&target.harness)
                && engine::target_application::automatic_target_is_eligible(detail, target)
        })
        .filter_map(|target| {
            let file_name = harnesses::spec::spec(target.harness).instruction_user_override()?;
            // Codex skips an override with nothing but whitespace in it.
            let path = target
                .install_root(ResourceKind::Instruction)
                .join(file_name);
            let content = engine::folder_access::refuse_waiting(&path)
                .and_then(|()| std::fs::read(&path))
                .ok()?;
            content
                .iter()
                .any(|byte| !byte.is_ascii_whitespace())
                .then(|| InstructionOverride {
                    target_id: target.id.to_string(),
                    file_name: file_name.to_owned(),
                })
        })
        .collect()
}

impl SqliteLibraryBackend {
    /// Copies of `detail`'s Resource that automatic sync left alone. Targets that write one
    /// folder share one entry, and so do folders that hold the same version. Inspects the files on disk, so only the app's detail read asks.
    pub(super) fn taken_copies(
        &self,
        detail: &ResourceDetail,
        active_harnesses: &[domain::harness::HarnessId],
    ) -> Vec<TakenCopy> {
        if detail.resource.kind == ResourceKind::Instruction {
            return Vec::new();
        }
        let edits = match self.waiting_edits(detail) {
            Ok(edits) => edits,
            Err(error) => {
                tracing::warn!(
                    resource_id = %detail.resource.id,
                    %error,
                    "could not review the copies a harness has"
                );
                return Vec::new();
            }
        };
        let mut copies = Vec::<TakenCopy>::new();
        for target in detail.targets.iter().filter(|target| {
            active_harnesses.contains(&target.harness)
                && (target.scope == Scope::User
                    || edited_receipt(detail, target.id.as_str()).is_some())
        }) {
            let Some((path, reason)) = self.residual_taken_copy(detail, target, &edits) else {
                continue;
            };
            push_grouped_copy(&mut copies, target, path, reason);
        }
        let mut copies = self.merge_same_differences(detail, copies);
        for copy in &mut copies {
            if let TakenCopyReason::NameInUse(other) = &mut copy.reason {
                // Where the person took this one out, the other is all the harness has; and of two
                // that wait for each other, only one may go.
                let is_kept = !detail.excluded_target_ids.is_empty()
                    || (detail.resource.id.as_str() > other.resource_id.as_str()
                        && !self
                            .taken_names
                            .of(other.resource_id.as_str(), active_harnesses)
                            .is_empty());
                other.is_duplicate = !is_kept && self
                    .is_duplicate_of(&other.resource_id, &detail.resource)
                    .unwrap_or_else(|error| {
                        tracing::warn!(resource_id = %other.resource_id, %error, "could not compare two items");
                        false
                    });
            }
        }
        copies
    }

    /// Whether deleting `other` loses nothing: `resource` has its tags and files, apart from the
    /// name in its frontmatter, `other` never had another version, and no source updates it.
    fn is_duplicate_of(
        &self,
        other: &ResourceId,
        resource: &Resource,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let (other, is_followed, versions) = self.with_index_store(|store| {
            Ok((
                store.resource(other.as_str())?,
                store.upstream_member_ids()?.contains(other.as_str()),
                store.recoverable_bundle_digests(other)?,
            ))
        })?;
        let Some(other) = other.filter(|other| {
            other.kind == resource.kind
                && !is_followed
                && other.tags.iter().all(|tag| resource.tags.contains(tag))
                && versions
                    .iter()
                    .all(|version| *version == other.bundle_digest.as_str())
        }) else {
            return Ok(false);
        };
        let load = |resource: &Resource| storage::load_resource_files(&self.data_root, resource);
        let (theirs, ours) = (load(&other)?, load(resource)?);
        Ok(theirs
            .files()
            .iter()
            .filter(|file| !crate::edit_review::is_noise(&file.relative_path))
            .all(|file| {
                let is_entrypoint = file.relative_path == other.entrypoint_path;
                let path = if is_entrypoint {
                    &resource.entrypoint_path
                } else {
                    &file.relative_path
                };
                ours.files()
                    .iter()
                    .find(|ours| ours.relative_path == *path)
                    .is_some_and(|ours| {
                        file.executable == ours.executable
                            && if is_entrypoint {
                                without_name(&file.content) == without_name(&ours.content)
                            } else {
                                file.content == ours.content
                            }
                    })
            }))
    }

    /// One entry for each version the harnesses have and for each other item in the way, however
    /// many folders hold it.
    fn merge_same_differences(
        &self,
        detail: &ResourceDetail,
        copies: Vec<TakenCopy>,
    ) -> Vec<TakenCopy> {
        let mut merged = Vec::<TakenCopy>::new();
        for mut copy in copies {
            if matches!(copy.reason, TakenCopyReason::NameTaken { .. }) {
                copy.version = Self::copy_version(&detail.resource, Path::new(&copy.path));
            }
            let same = merged
                .iter_mut()
                .find(|known| match (&known.reason, &copy.reason) {
                    (TakenCopyReason::NameInUse(known), TakenCopyReason::NameInUse(other)) => {
                        known.resource_id == other.resource_id
                    }
                    (TakenCopyReason::NameTaken { .. }, TakenCopyReason::NameTaken { .. }) => {
                        matches!((&known.version, &copy.version), (Some(known), Some(other))
                            if known.digest == other.digest)
                    }
                    _ => false,
                });
            let Some(known) = same else {
                merged.push(copy);
                continue;
            };
            known.target_ids.append(&mut copy.target_ids);
            if let (Some(known), Some(other)) = (&mut known.version, copy.version) {
                known.edited_at_ms = known.edited_at_ms.max(other.edited_at_ms);
            }
        }
        let library_changed_at_ms = merged
            .iter()
            .any(|copy| copy.version.is_some())
            .then(|| self.version_made_at_ms(detail))
            .flatten();
        for copy in &mut merged {
            if let Some(version) = &mut copy.version {
                version.library_changed_at_ms = library_changed_at_ms;
            }
            copy.target_ids.sort_by_key(|id| {
                detail
                    .targets
                    .iter()
                    .position(|target| target.id.as_str() == id)
            });
        }
        merged
    }

    fn version_made_at_ms(&self, detail: &ResourceDetail) -> Option<i64> {
        let revisions = self
            .with_index_store(|store| store.resource_revisions(detail.resource.id.as_str(), 1))
            .ok()?;
        chrono::DateTime::parse_from_rfc3339(&revisions.first()?.created_at)
            .ok()
            .map(|made| made.timestamp_millis())
    }

    /// `None` when the copy can't be read.
    pub(super) fn copy_version(resource: &Resource, path: &Path) -> Option<CopyVersion> {
        let manifest = super::name_clash::copy_manifest(resource, path)?;
        Some(CopyVersion {
            digest: harnesses::fingerprint::bundle_fingerprint(&manifest),
            edited_at_ms: harnesses::folder_import::edited_at_ms(path),
            library_changed_at_ms: None,
            can_use: !path.is_file()
                || path.extension() == Path::new(&resource.entrypoint_path).extension(),
        })
    }

    /// The user Targets something else has the Resource's name at: the person's own copy with
    /// other content, or another item. The one rule the lists, the detail and Review follow.
    pub(super) fn names_taken(&self, detail: &ResourceDetail) -> super::taken_names::TakenAt {
        if detail.resource.kind == ResourceKind::Instruction {
            return super::taken_names::TakenAt::new();
        }
        detail
            .targets
            .iter()
            .filter(|target| target.scope == Scope::User)
            .filter(|target| self.name_waiting(detail, target).is_some())
            .map(|target| (target.id.to_string(), target.harness))
            .collect()
    }

    /// What has the Resource's name at `target`, unless something else keeps the Resource from
    /// it: an edit to Kitling's own copy, a plugin, a link, or the person's choice.
    fn name_waiting(
        &self,
        detail: &ResourceDetail,
        target: &HarnessTarget,
    ) -> Option<(String, TakenCopyReason)> {
        let target_id = target.id.as_str();
        if detail.permissions_unreadable
            || edited_receipt(detail, target_id).is_some()
            || !engine::target_application::automatic_target_is_eligible(detail, target)
            || (detail.own_copy_targets.iter().any(|id| id == target_id)
                && self.is_guard_blocked(detail, target))
            || self
                .target_link(target, &detail.resource, &detail.installation_receipts)
                .is_some()
        {
            return None;
        }
        self.name_clash(detail, target)
    }

    fn is_guard_blocked(&self, detail: &ResourceDetail, target: &HarnessTarget) -> bool {
        let now = self.edit_flow.now();
        self.sync_guard
            .is_blocked(&detail.resource.id, &target.id, now)
            || self
                .sync_guard
                .is_answering(&detail.resource.id, &target.id, now)
    }

    pub(super) fn settleable_copies(
        &self,
        detail: &ResourceDetail,
    ) -> Result<Vec<SyncableCopy>, SqliteLibraryBackendError> {
        if detail.resource.kind == ResourceKind::Instruction {
            return Ok(Vec::new());
        }
        let edits = self.waiting_edits(detail)?;
        let mut copies = Vec::<SyncableCopy>::new();
        for target in detail.targets.iter().filter(|target| {
            target.scope == Scope::User || edited_receipt(detail, target.id.as_str()).is_some()
        }) {
            let Some((path, reason)) = self.inspect_copy_for_settle(detail, target, &edits) else {
                continue;
            };
            push_grouped_syncable_copy(&mut copies, target, path, reason);
        }
        Ok(copies)
    }

    /// Where a residual line says the copy is: its source's path, else the Target's folder.
    fn taken_copy_path(&self, detail: &ResourceDetail, target: &HarnessTarget) -> String {
        self.copy_source(&detail.resource, target).map_or_else(
            || {
                target
                    .install_root(detail.resource.kind)
                    .display()
                    .to_string()
            },
            |source| source.logical_path.clone(),
        )
    }

    /// Whether Kitling's copy at `target` holds only leftovers or other line endings besides its
    /// files.
    fn holds_only_noise(detail: &ResourceDetail, target: &HarnessTarget) -> bool {
        detail.installation_receipts.iter().any(|receipt| {
            receipt.target_id == target.id
                && receipt.status == InstallationStatus::InSync
                && crate::edit_review::only_noise_changed(
                    Path::new(&receipt.artifact_root),
                    receipt,
                )
        })
    }

    /// Whether the copy `target` had before Kitling holds something else than when it was last
    /// read, other than what Kitling writes there.
    fn found_copy_changed(&self, detail: &ResourceDetail, target: &HarnessTarget) -> bool {
        detail
            .resource
            .sources
            .iter()
            .filter(|source| {
                source.harness == target.harness
                    && source.scope == target.scope
                    && source.project_id == target.project_id
            })
            .any(|source| {
                crate::copy_files::read_raw_copy(Path::new(&source.real_path)).is_ok_and(|copy| {
                    let digest = copy.into_copy_files(&detail.resource).copy_digest;
                    source.observed_digest.as_deref() != Some(digest.as_str())
                        && self
                            .rendered_head_digest(&detail.resource, target)
                            .is_some_and(|written| written != digest)
                })
            })
    }

    fn residual_taken_copy(
        &self,
        detail: &ResourceDetail,
        target: &HarnessTarget,
        edits: &crate::edit_review::EditReview,
    ) -> Option<(String, TakenCopyReason)> {
        let copy_path = || self.taken_copy_path(detail, target);
        let target_id = target.id.as_str();
        let kept = detail.excluded_target_ids.iter().any(|id| id == target_id);
        if detail.off || !target.available || kept {
            return None;
        }
        if let Some(provided) = detail.plugin_providing(target_id) {
            // Unedited copies there leave on their own; an edited one waits for the person.
            return edited_receipt(detail, target_id).map(|receipt| {
                (
                    receipt.artifact_root.clone(),
                    TakenCopyReason::EditedBesidePlugin {
                        plugin: provided.plugin.clone(),
                        installation_id: receipt.id.to_string(),
                    },
                )
            });
        }
        if let Some(receipt) = edited_receipt(detail, target_id) {
            if let Some(reason) = edits.residual_reason(receipt) {
                return Some((receipt.artifact_root.clone(), reason.clone()));
            }
            if self.is_guard_blocked(detail, target) {
                return Some((
                    receipt.artifact_root.clone(),
                    TakenCopyReason::CouldntUpdate(SyncGuard::blocked_reason(target.harness)),
                ));
            }
            return None;
        }
        if !engine::target_application::automatic_target_is_eligible(detail, target) {
            return None;
        }
        let guard_blocked = || self.is_guard_blocked(detail, target);
        if guard_blocked()
            && (detail.own_copy_targets.iter().any(|id| id == target_id)
                || self.found_copy_changed(detail, target))
        {
            return Some((
                copy_path(),
                TakenCopyReason::CouldntUpdate(SyncGuard::blocked_reason(target.harness)),
            ));
        }
        if let Some(link) =
            self.target_link(target, &detail.resource, &detail.installation_receipts)
        {
            return link.taken_copy();
        }
        if detail.permissions_unreadable {
            return None;
        }
        if let Some(waiting) = self.name_waiting(detail, target) {
            return Some(waiting);
        }
        match self.plain_install_plan(
            &detail.resource.id,
            detail.resource.kind,
            target,
            &detail.precondition(),
        ) {
            Ok(plan)
                if plan.replaces_unverified_files() && Self::holds_only_noise(detail, target) =>
            {
                None
            }
            Ok(plan) if plan.replaces_unverified_files() => self
                .other_holder(&detail.resource.id, &target.id, &plan.plan.changes)
                .map(|(path, other)| (path, TakenCopyReason::NameInUse(other)))
                .or_else(|| {
                    guard_blocked().then(|| {
                        (
                            copy_path(),
                            TakenCopyReason::CouldntUpdate(SyncGuard::blocked_reason(
                                target.harness,
                            )),
                        )
                    })
                }),
            Ok(_)
            | Err(SqliteLibraryBackendError::Target(TargetApplicationError::Stale { .. })) => None,
            Err(error) if error.is_permissions_unreadable() => None,
            Err(error) if changed_copy(&error).is_some() => guard_blocked().then(|| {
                (
                    copy_path(),
                    TakenCopyReason::CouldntUpdate(SyncGuard::blocked_reason(target.harness)),
                )
            }),
            Err(error) => Some((
                copy_path(),
                TakenCopyReason::CouldntUpdate(crate::harness_links::plain_update_reason(&error)),
            )),
        }
    }

    /// What already has the name `detail`'s Resource would be delivered under at `target`: another
    /// Resource first, since a copy of its is never the person's to replace.
    fn name_clash(
        &self,
        detail: &ResourceDetail,
        target: &HarnessTarget,
    ) -> Option<(String, TakenCopyReason)> {
        if let Some((path, other)) = self.other_kind_holder(&detail.resource, target) {
            return Some((path, TakenCopyReason::NameInUse(other)));
        }
        let taken = self.own_copy_that_differs(detail, target).or_else(|| {
            self.persons_copy_in_the_way(&detail.resource, target, &detail.installation_receipts)
        });
        let unclaimed =
            || self.unclaimed_copy(&detail.resource, target, &detail.installation_receipts);
        if let Some(path) = taken.clone().or_else(unclaimed)
            && let Some((path, other)) =
                self.other_holder_for_paths(&detail.resource.id, &target.id, &[&path])
        {
            return Some((path, TakenCopyReason::NameInUse(other)));
        }
        let taken = taken?;
        Some((
            taken.display().to_string(),
            TakenCopyReason::NameTaken {
                path: self.harness_environment.spelled_from_home(&taken),
            },
        ))
    }

    fn waiting_edits(
        &self,
        detail: &ResourceDetail,
    ) -> Result<crate::edit_review::EditReview, SqliteLibraryBackendError> {
        let receipts = detail
            .installation_receipts
            .iter()
            .filter(|receipt| receipt.status == InstallationStatus::Modified)
            .collect::<Vec<_>>();
        if receipts.is_empty() {
            return Ok(crate::edit_review::EditReview::default());
        }
        let (trusted, withheld) = self.with_index_store(|store| {
            Ok((
                store.trusted_project_ids()?,
                store.withholding_projects(&detail.resource)?,
            ))
        })?;
        Ok(self.review_edits(
            &detail.resource,
            &receipts,
            &crate::edit_review::ReviewContext {
                targets: &detail.targets,
                projects: &detail.projects,
                trusted: &trusted,
                withheld_by: withheld.first().map(String::as_str),
                own_copy: crate::edited_copies::holds_own_copy(
                    &detail.resource,
                    &[],
                    &self.sources_holding_a_rendering(
                        &detail.resource,
                        &detail.targets,
                        &detail.installation_receipts,
                    ),
                ),
                plugin_provided: &detail.plugin_provided,
            },
        ))
    }

    fn inspect_copy_for_settle(
        &self,
        detail: &ResourceDetail,
        target: &HarnessTarget,
        edits: &crate::edit_review::EditReview,
    ) -> Option<(String, SyncableReason)> {
        let copy_path = || self.taken_copy_path(detail, target);
        let target_id = target.id.as_str();
        let kept = detail.excluded_target_ids.iter().any(|id| id == target_id);
        if detail.off
            || detail.withheld_by_project
            || !target.available
            || kept
            || detail.plugin_providing(target_id).is_some()
            || detail.plugin_deferred.iter().any(|id| id == target_id)
        {
            return None;
        }
        if detail.own_copy_targets.iter().any(|own| own == target_id) {
            return Some((copy_path(), SyncableReason::Syncable));
        }
        if let Some(receipt) = edited_receipt(detail, target_id) {
            let reason = edits
                .residual_reason(receipt)
                .cloned()
                .map_or(SyncableReason::Syncable, SyncableReason::Residual);
            return Some((receipt.artifact_root.clone(), reason));
        }
        if !engine::target_application::automatic_target_is_eligible(detail, target) {
            return None;
        }
        match self.target_link(target, &detail.resource, &detail.installation_receipts) {
            Some(crate::harness_links::TargetLink::KitlingsCopy) => return None,
            Some(crate::harness_links::TargetLink::Elsewhere { link, reason }) => {
                return Some((link.display().to_string(), SyncableReason::Residual(reason)));
            }
            None => {}
        }
        if detail.permissions_unreadable {
            return None;
        }
        match self.name_clash(detail, target) {
            // The person asked for it (Replace, or Setup's choice): their content is saved first.
            Some((path, TakenCopyReason::NameTaken { .. })) => {
                return Some((path, SyncableReason::Syncable));
            }
            Some((path, reason)) => return Some((path, SyncableReason::Residual(reason))),
            None => {}
        }
        match self.plain_install_plan(
            &detail.resource.id,
            detail.resource.kind,
            target,
            &detail.precondition(),
        ) {
            Ok(plan)
                if plan.replaces_unverified_files() && Self::holds_only_noise(detail, target) =>
            {
                None
            }
            Ok(plan) if plan.replaces_unverified_files() => Some(
                self.other_holder(&detail.resource.id, &target.id, &plan.plan.changes)
                    .map_or_else(
                        || (copy_path(), SyncableReason::Syncable),
                        |(path, other)| {
                            (
                                path,
                                SyncableReason::Residual(TakenCopyReason::NameInUse(other)),
                            )
                        },
                    ),
            ),
            Ok(_)
            | Err(SqliteLibraryBackendError::Target(TargetApplicationError::Stale { .. })) => None,
            Err(error) if error.is_permissions_unreadable() => None,
            Err(error) if changed_copy(&error).is_some() => {
                Some((copy_path(), SyncableReason::Syncable))
            }
            Err(error) => Some((
                copy_path(),
                SyncableReason::Residual(TakenCopyReason::CouldntUpdate(
                    crate::harness_links::plain_update_reason(&error),
                )),
            )),
        }
    }

    pub(super) fn has_other_holder(
        &self,
        resource_id: &ResourceId,
        target_id: &TargetId,
        changes: &[domain::installation::FileChange],
    ) -> bool {
        self.other_holder(resource_id, target_id, changes).is_some()
    }

    /// Another Resource whose copy at `target_id` holds one of `changes`' files (delivered there,
    /// or adopted from there), with that copy's path: the two share a name, and Kitling never
    /// writes one over the other.
    pub(super) fn other_holder(
        &self,
        resource_id: &ResourceId,
        target_id: &TargetId,
        changes: &[domain::installation::FileChange],
    ) -> Option<(String, OtherResource)> {
        let paths = changes
            .iter()
            .map(|change| Path::new(change.path.as_str()))
            .collect::<Vec<_>>();
        self.other_holder_for_paths(resource_id, target_id, &paths)
    }

    /// Two Resources that point at the same path must never overwrite each other during
    /// automatic sync.
    pub(super) fn other_holder_for_receipt(
        &self,
        resource_id: &ResourceId,
        receipt: &InstallationReceipt,
    ) -> Option<(String, OtherResource)> {
        let mut paths = Vec::with_capacity(receipt.files.len() + 1);
        paths.push(Path::new(receipt.artifact_root.as_str()));
        paths.extend(
            receipt
                .files
                .iter()
                .map(|file| Path::new(file.absolute_path.as_str())),
        );
        self.other_holder_for_paths(resource_id, &receipt.target_id, &paths)
    }

    pub(super) fn other_holder_for_paths(
        &self,
        resource_id: &ResourceId,
        target_id: &TargetId,
        paths: &[&Path],
    ) -> Option<(String, OtherResource)> {
        let snapshot = self.library_metadata().ok()?;
        let holds = |root: &Path| {
            paths.iter().any(|path| {
                path.starts_with(root) || root.starts_with(path) || self.is_same_path(path, root)
            })
        };
        let delivered = snapshot.installation_receipts.iter().find_map(|receipt| {
            (receipt.resource_id != *resource_id
                && receipt.target_id == *target_id
                && (holds(Path::new(&receipt.artifact_root))
                    || receipt
                        .files
                        .iter()
                        .any(|file| holds(Path::new(&file.absolute_path)))))
            .then(|| (receipt.artifact_root.clone(), &receipt.resource_id))
        });
        let (path, holder) = delivered.or_else(|| {
            snapshot.resources.iter().find_map(|other| {
                let source = other.sources.iter().find(|source| {
                    other.id != *resource_id
                        && source.status != SourceStatus::Missing
                        && (holds(Path::new(&source.logical_path))
                            || holds(Path::new(&source.real_path)))
                })?;
                Some((source.logical_path.clone(), &other.id))
            })
        })?;
        let other = snapshot
            .resources
            .iter()
            .find(|resource| resource.id == *holder)?;
        Some((
            path,
            OtherResource {
                resource_id: other.id.clone(),
                name: other.name.clone(),
                kind: other.kind,
                is_duplicate: false,
            },
        ))
    }

    pub(super) fn copy_source<'a>(
        &self,
        resource: &'a Resource,
        target: &HarnessTarget,
    ) -> Option<&'a NativeSourceRef> {
        resource.sources.iter().find(|source| {
            source.harness == target.harness
                && source.scope == Scope::User
                && source.status != SourceStatus::Missing
                && !harnesses::kitling_plugin::is_in_kitling_folder(
                    &self.harness_environment,
                    Path::new(&source.logical_path),
                )
        })
    }
}

pub(super) struct TakenInstructionReplacement {
    pub(super) snapshot: LibrarySnapshot,
    pub(super) resource: Resource,
    target: HarnessTarget,
    head_revision_id: RevisionId,
    plan: TargetInstallPlan,
    pub(super) taken_path: PathBuf,
    digest: String,
    /// The file is as another Instruction's delivery left it.
    pub(super) delivered: bool,
    adopted: bool,
    kept_by_self: bool,
}

pub(super) struct SyncableCopy {
    pub(super) target_ids: Vec<String>,
    pub(super) path: String,
    pub(super) reason: SyncableReason,
}

pub(super) enum SyncableReason {
    Syncable,
    Residual(TakenCopyReason),
}

fn push_grouped_syncable_copy(
    copies: &mut Vec<SyncableCopy>,
    target: &HarnessTarget,
    path: String,
    reason: SyncableReason,
) {
    if let Some(copy) = copies
        .iter_mut()
        .find(|copy| same_path(Path::new(&copy.path), Path::new(&path)))
    {
        copy.target_ids.push(target.id.to_string());
    } else {
        copies.push(SyncableCopy {
            target_ids: vec![target.id.to_string()],
            path,
            reason,
        });
    }
}

pub(super) fn edited_receipt<'a>(
    detail: &'a ResourceDetail,
    target_id: &str,
) -> Option<&'a InstallationReceipt> {
    detail.installation_receipts.iter().find(|receipt| {
        receipt.resource_id == detail.resource.id
            && receipt.target_id.as_str() == target_id
            && receipt.status == InstallationStatus::Modified
    })
}

pub(super) fn target_copy_origin(
    path: &Path,
    target: &HarnessTarget,
    resource: &Resource,
    digest: &str,
) -> NativeSourceRef {
    let path = path.to_string_lossy().into_owned();
    NativeSourceRef {
        id: target.id.to_string(),
        harness: target.harness,
        scope: target.scope,
        project_id: target.project_id.clone(),
        logical_path: path.clone(),
        real_path: path,
        format: resource.format,
        adopted_digest: digest.to_owned(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::default(),
        approved_digest: None,
        observed_digest: None,
    }
}

/// The copy a plan refused to write over because it changed since Kitling adopted it.
pub(super) fn changed_copy(error: &SqliteLibraryBackendError) -> Option<&Path> {
    let SqliteLibraryBackendError::Target(TargetApplicationError::HarnessAdapter(source)) = error
    else {
        return None;
    };
    match source.downcast_ref::<harnesses::error::HarnessError>()? {
        harnesses::error::HarnessError::SourceChanged(path) => Some(path),
        _ => None,
    }
}

fn push_grouped_copy(
    copies: &mut Vec<TakenCopy>,
    target: &HarnessTarget,
    path: String,
    reason: TakenCopyReason,
) {
    if let Some(copy) = copies
        .iter_mut()
        .find(|copy| same_path(Path::new(&copy.path), Path::new(&path)))
    {
        copy.target_ids.push(target.id.to_string());
    } else {
        copies.push(TakenCopy {
            target_ids: vec![target.id.to_string()],
            path,
            reason,
            version: None,
        });
    }
}

/// `content` without the `name:` line of its frontmatter; as it is when it isn't text or has none.
fn without_name(content: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let named = std::str::from_utf8(content).ok().and_then(|text| {
        let header = text.strip_prefix("---\n")?;
        let end = header.find("\n---")? + "---\n".len() + 1;
        let mut start = "---\n".len();
        for line in text.get(start..end)?.split_inclusive('\n') {
            if line.starts_with("name:") {
                return Some([&content[..start], &content[start + line.len()..]].concat());
            }
            start += line.len();
        }
        None
    });
    named.map_or(std::borrow::Cow::Borrowed(content), std::borrow::Cow::Owned)
}
