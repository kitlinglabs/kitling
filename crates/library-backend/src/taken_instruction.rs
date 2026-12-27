//! Copies the user keeps where Kitling would deliver.
//!
//! Nothing records a taken copy: the app's detail read derives it from the Target's plan and
//! from a receipt observation found `Modified`. Replace, Use Kitling's version, and Use the
//! copy's version are applied as ordinary `Install`s, so the ledger and recovery see the same
//! operation as any install.

#[cfg(test)]
use super::CopySyncHookPoint;
use super::{SqliteLibraryBackend, SqliteLibraryBackendError, sync_guard::SyncGuard};
use domain::{
    harness::HarnessId,
    identifiers::{ResourceId, RevisionId, TargetId},
    installation::{HarnessTarget, InstallPlan, InstallationReceipt, InstallationStatus},
    library::LibrarySnapshot,
    lineage::Precondition,
    resource::{NativeSourceRef, Resource, ResourceFile, ResourceKind, Scope, SourceStatus},
};
use engine::{
    applications::{MutationExecution, OperationResult},
    ids::LibraryId,
    mutations::{LibraryMutation, MutationOutcome},
    operation::OperationContext,
    read_models::{
        InstructionOverride, OtherResource, ResourceDetail, TakenCopy, TakenCopyReason,
        TakenInstructionFile,
    },
    target_application::{TargetApplication, TargetApplicationError, TargetInstallPlan},
};
use std::path::{Path, PathBuf};
use storage::authoring::CopyOrigin;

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
                store.publish_authoritative_snapshot(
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
    /// edits are never overwritten. The copies it replaced stop being delivered there, so two
    /// Instructions never write the file in turn.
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
        if taken.copies.is_empty() && !taken.adopted && !taken.kept_by_self {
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
        let (plan, replaced_copies) = self.finalize_replace_instruction_plan(taken)?;
        let mut installed = self.execute_mutation(
            library,
            &LibraryMutation::Install {
                plan: Box::new(plan),
            },
            operation,
        )?;
        if let OperationResult::Completed(execution) = &mut installed {
            let target_ids = [target_id.to_owned()];
            for other in &replaced_copies {
                self.with_index_store(|store| {
                    store.exclude_delivery_targets(other.as_str(), &target_ids)
                })?;
            }
            if let MutationOutcome::Installed { replaced, .. } = &mut execution.outcome {
                *replaced = replaced_copies;
            }
        }
        Ok(installed)
    }

    #[cfg(test)]
    pub(super) fn replace_instruction_plan(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<(InstallPlan, Vec<ResourceId>), SqliteLibraryBackendError> {
        let taken = self.inspect_taken_instruction(resource_id, target_id)?;
        if taken.copies.is_empty() && !taken.adopted && !taken.kept_by_self {
            return Err(SqliteLibraryBackendError::conflict(
                "the instruction file's content is not in the Library yet, so it is not replaced",
            ));
        }
        self.finalize_replace_instruction_plan(taken)
    }

    fn inspect_taken_instruction(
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
        let copies = snapshot
            .installation_receipts
            .iter()
            .filter(|receipt| {
                receipt.resource_id != *resource_id
                    && receipt.target_id == target.id
                    && receipt.files.iter().any(|file| {
                        file.digest == digest
                            && same_path(Path::new(&file.absolute_path), &taken_path)
                    })
            })
            .map(|receipt| receipt.resource_id.clone())
            .collect::<Vec<_>>();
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
            copies,
            adopted,
            kept_by_self,
        })
    }

    fn finalize_replace_instruction_plan(
        &self,
        taken: TakenInstructionReplacement,
    ) -> Result<(InstallPlan, Vec<ResourceId>), SqliteLibraryBackendError> {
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
        Ok((
            linked.unwrap_or_else(|| taken.plan.into_plan()),
            taken.copies,
        ))
    }

    /// The Target's plan as a plain write, never a link: what automatic delivery checks for a
    /// taken copy, and what Replace applies when no owner copy can be linked.
    fn plain_install_plan(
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

pub(super) fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (left.canonicalize(), right.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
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
            let content = std::fs::read(
                target
                    .install_root(ResourceKind::Instruction)
                    .join(file_name),
            )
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
    /// folder share one entry. Inspects the files on disk, so only the app's detail read asks.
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
        copies
    }

    fn settleable_copies(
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
            if self
                .sync_guard
                .is_blocked(&detail.resource.id, &target.id, self.edit_flow.now())
            {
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
        let guard_blocked = || {
            self.sync_guard
                .is_blocked(&detail.resource.id, &target.id, self.edit_flow.now())
        };
        let only_noise = || {
            detail.installation_receipts.iter().any(|receipt| {
                receipt.target_id == target.id
                    && receipt.status == InstallationStatus::InSync
                    && crate::edit_review::only_noise_changed(
                        Path::new(&receipt.artifact_root),
                        receipt,
                    )
            })
        };
        if detail.own_copy_targets.iter().any(|id| id == target_id) && guard_blocked() {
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
        if let Some((path, reason)) = self.name_clash(detail, target) {
            return Some((path, reason));
        }
        match self.plain_install_plan(
            &detail.resource.id,
            detail.resource.kind,
            target,
            &detail.precondition(),
        ) {
            Ok(plan) if plan.replaces_unverified_files() && only_noise() => None,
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
        })?;
        if let Some((path, other)) =
            self.other_holder_for_paths(&detail.resource.id, &target.id, &[&taken])
        {
            return Some((path, TakenCopyReason::NameInUse(other)));
        }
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
                own_copy: crate::edited_copies::holds_own_copy(&detail.resource, &[]),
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
        let copy_path = || {
            self.copy_source(&detail.resource, target).map_or_else(
                || {
                    target
                        .install_root(detail.resource.kind)
                        .display()
                        .to_string()
                },
                |source| source.logical_path.clone(),
            )
        };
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
        // Kitling's copy there holds only leftovers or other line endings besides its files.
        let only_noise = || {
            detail.installation_receipts.iter().any(|receipt| {
                receipt.target_id == target.id
                    && receipt.status == InstallationStatus::InSync
                    && crate::edit_review::only_noise_changed(
                        Path::new(&receipt.artifact_root),
                        receipt,
                    )
            })
        };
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
            Ok(plan) if plan.replaces_unverified_files() && only_noise() => None,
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
    fn other_holder(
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

    fn other_holder_for_paths(
        &self,
        resource_id: &ResourceId,
        target_id: &TargetId,
        paths: &[&Path],
    ) -> Option<(String, OtherResource)> {
        let snapshot = self
            .with_projection_index_store(
                storage::library_store::LibraryStore::authoritative_metadata_snapshot,
            )
            .ok()?;
        let holds = |root: &Path| {
            paths.iter().any(|path| {
                path.starts_with(root) || root.starts_with(path) || same_path(path, root)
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

    pub(super) fn sync_copies(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target_ids: &[String],
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let OperationResult::Completed(detail) =
            engine::applications::LibraryResourcePort::read_resource(
                self,
                library,
                resource_id,
                true,
                operation,
            )?
        else {
            return Ok(OperationResult::Cancelled);
        };
        if detail.resource.kind == ResourceKind::Instruction {
            return self.auto_sync_instruction_targets(library, &detail, target_ids, operation);
        }
        let all_copies = self.settleable_copies(&detail)?;
        let copies = all_copies
            .iter()
            .filter(|copy| copy.target_ids.iter().any(|id| target_ids.contains(id)))
            .collect::<Vec<_>>();
        if copies.is_empty() {
            return Err(SqliteLibraryBackendError::conflict(
                "the copy is no longer differing",
            ));
        }
        self.refuse_non_syncable_copies(&detail, &copies)?;
        let mut last = None;
        for copy in copies {
            if let Some(result) = self.take_over_copy(library, &detail, copy, operation)? {
                if matches!(result, OperationResult::Completed(_)) {
                    // The lists are read again before anything plans or reviews these Targets.
                    for target in matching_syncable_targets(&detail, copy) {
                        self.taken_names.planned(
                            detail.resource.id.as_str(),
                            (target.id.as_str(), target.harness, target.scope),
                            false,
                        );
                    }
                }
                last = Some(result);
            }
        }
        last.ok_or_else(|| {
            SqliteLibraryBackendError::conflict("the copy already holds Kitling's version")
        })
    }

    /// Refuses automatic sync for any copy that must never be backed up or overwritten.
    fn refuse_non_syncable_copies(
        &self,
        detail: &ResourceDetail,
        copies: &[&SyncableCopy],
    ) -> Result<(), SqliteLibraryBackendError> {
        let now = self.edit_flow.now();
        for copy in copies {
            if let SyncableReason::Residual(reason) = &copy.reason {
                match reason {
                    TakenCopyReason::NameInUse(other) => return Err(name_taken(other)),
                    TakenCopyReason::UntrustedProject { project, .. } => {
                        return Err(SqliteLibraryBackendError::conflict(format!(
                            "the copy is in {project}, which this Mac doesn't trust"
                        )));
                    }
                    TakenCopyReason::Unreadable(why) => {
                        return Err(SqliteLibraryBackendError::conflict(format!(
                            "the copy can't be read: {why}"
                        )));
                    }
                    TakenCopyReason::CouldntUpdate(why) => {
                        return Err(SqliteLibraryBackendError::conflict(why));
                    }
                    TakenCopyReason::EditedBesidePlugin { plugin, .. } => {
                        return Err(SqliteLibraryBackendError::conflict(format!(
                            "plugin {plugin} gives the harness this item"
                        )));
                    }
                    TakenCopyReason::BrokenLink { .. } | TakenCopyReason::LinkOutside { .. } => {
                        return Err(SqliteLibraryBackendError::conflict(
                            "a link is there, and Kitling doesn't write through links",
                        ));
                    }
                    // Asked for: the person chose Replace.
                    TakenCopyReason::NameTaken { .. } => {}
                }
            }
            for target in matching_syncable_targets(detail, copy) {
                if self
                    .sync_guard
                    .is_blocked(&detail.resource.id, &target.id, now)
                {
                    return Err(SqliteLibraryBackendError::conflict(
                        SyncGuard::blocked_reason(target.harness),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Automatic backup-and-sync for user-scope global instruction files held by the user's own
    /// content (never another Instruction's copy).
    fn auto_sync_instruction_targets(
        &mut self,
        library: &LibraryId,
        detail: &ResourceDetail,
        target_ids: &[String],
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let resource_id = &detail.resource.id;
        let mut last = None;
        for target_id in target_ids {
            let Some(target) = detail
                .targets
                .iter()
                .find(|target| target.id.as_str() == target_id)
            else {
                continue;
            };
            if !engine::target_application::automatic_target_is_eligible(detail, target) {
                return Err(SqliteLibraryBackendError::conflict(
                    "this AI harness is not eligible for automatic sync",
                ));
            }
            if self
                .sync_guard
                .is_blocked(resource_id, &target.id, self.edit_flow.now())
            {
                return Err(SqliteLibraryBackendError::conflict(
                    SyncGuard::blocked_reason(target.harness),
                ));
            }
            let taken = self.inspect_taken_instruction(resource_id, target_id)?;
            if !taken.copies.is_empty()
                || other_instruction_holds_path(resource_id, &taken.snapshot, &taken.taken_path)
            {
                return Err(SqliteLibraryBackendError::conflict(
                    "another Instruction already holds this instruction file",
                ));
            }
            let raw = read_raw_copy(&taken.taken_path)?;
            if let Err(why) = crate::edit_review::check_copy_readable(
                &raw.files,
                raw.single_file,
                &taken.resource,
            ) {
                return Err(SqliteLibraryBackendError::conflict(format!(
                    "the instruction file can't be read: {why}"
                )));
            }
            drop(raw);
            let installed =
                self.replace_instruction_file(library, resource_id, target_id, operation)?;
            if matches!(installed, OperationResult::Completed(_)) {
                self.sync_guard
                    .record_overwrite(resource_id, &target.id, self.edit_flow.now());
            }
            last = Some(installed);
        }
        last.ok_or_else(|| {
            SqliteLibraryBackendError::conflict("the instruction file is no longer taken")
        })
    }

    /// Use Kitling's version: the copy's bytes are saved without moving the head, matched
    /// against the install plan's fingerprint so unsaved edits are never overwritten.
    fn take_over_copy(
        &mut self,
        library: &LibraryId,
        detail: &ResourceDetail,
        copy: &SyncableCopy,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let resource_id = &detail.resource.id;
        let sources = matching_sources(&detail.resource, Path::new(&copy.path));
        let targets = matching_syncable_targets(detail, copy);
        let edited = matching_edited_receipt(detail, &targets, Path::new(&copy.path));
        if let Some(source) = sources.first()
            && targets
                .iter()
                .any(|target| self.own_copy_that_differs(detail, target).is_some())
        {
            return self.take_over_own_folder(library, resource_id, source, &targets, operation);
        }
        if !sources.is_empty() {
            return self.take_over_tracked_copy(
                library,
                resource_id,
                &sources,
                &targets,
                operation,
            );
        }
        if let Some((receipt, target)) = edited {
            return self.take_over_delivered_copy(
                library,
                resource_id,
                receipt,
                target,
                &targets,
                operation,
            );
        }
        self.take_over_unmanaged_copy(library, resource_id, &targets, operation)
    }

    pub(super) fn sync_over_delivered_receipt(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        targets: &[&HarnessTarget],
        operation: &OperationContext,
    ) -> Result<bool, SqliteLibraryBackendError> {
        if self
            .sync_guard
            .is_blocked(resource_id, &target.id, self.edit_flow.now())
            || self
                .other_holder_for_receipt(resource_id, receipt)
                .is_some()
        {
            return Ok(false);
        }
        Ok(matches!(
            self.take_over_delivered_copy(
                library,
                resource_id,
                receipt,
                target,
                targets,
                operation
            )?,
            Some(OperationResult::Completed(_))
        ))
    }

    pub(super) fn sync_over_tracked_copy(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        sources: &[NativeSourceRef],
        targets: &[&HarnessTarget],
        operation: &OperationContext,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let now = self.edit_flow.now();
        if targets
            .iter()
            .any(|target| self.sync_guard.is_blocked(resource_id, &target.id, now))
        {
            return Ok(false);
        }
        Ok(matches!(
            self.take_over_tracked_copy(library, resource_id, sources, targets, operation)?,
            Some(OperationResult::Completed(_))
        ))
    }

    fn take_over_delivered_copy(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        targets: &[&HarnessTarget],
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let (resource, head, precondition) = self.current_with_precondition(resource_id)?;
        if Self::is_former_copy(&resource, receipt, target) {
            if let Some((_, other)) = self.other_holder_for_receipt(resource_id, receipt) {
                return Err(name_taken(&other));
            }
            let raw = read_readable_copy(Path::new(&receipt.artifact_root), &resource)?;
            let saved = raw.files.clone();
            let files = self
                .copy_edit_from_raw(&resource, receipt, target, &raw.files, raw.single_file)
                .unwrap_or_else(|| raw.into_copy_files(&resource));
            let origin = delivered_copy_origin(receipt, target, &resource);
            self.save_copy_version(resource_id, &head, &origin, target.harness, files)?;
            self.settle_former_copy(receipt, &saved, operation)?;
            return self.move_former_copy(library, resource_id, target, operation);
        }
        let plan = self.plain_install_plan(resource_id, resource.kind, target, &precondition)?;
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterPlan);
        if let Some((_, other)) = self
            .other_holder_for_receipt(resource_id, receipt)
            .or_else(|| self.other_holder(resource_id, &target.id, &plan.plan.changes))
        {
            return Err(name_taken(&other));
        }
        let raw = read_verified_copy(Path::new(&receipt.artifact_root), &plan, &resource)?;
        let files = self
            .copy_edit_from_raw(&resource, receipt, target, &raw.files, raw.single_file)
            .unwrap_or_else(|| raw.into_copy_files(&resource));
        let origin = delivered_copy_origin(receipt, target, &resource);
        self.save_copy_version(resource_id, &head, &origin, target.harness, files)?;
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        self.deliver_and_guard(library, &resource, plan, target, targets, operation)
    }

    fn take_over_unmanaged_copy(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        targets: &[&HarnessTarget],
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let Some(&first) = targets.first() else {
            return Ok(None);
        };
        let (resource, head, precondition) = self.current_with_precondition(resource_id)?;
        let plan = self.plain_install_plan(resource_id, resource.kind, first, &precondition)?;
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterPlan);
        if plan.replaces_unverified_files() {
            if let Some((_, other)) = self.other_holder(resource_id, &first.id, &plan.plan.changes)
            {
                return Err(name_taken(&other));
            }
            let rendered_root = self
                .rendered_artifact_root(resource_id, first)?
                .ok_or_else(|| SqliteLibraryBackendError::conflict("the copy could not be read"))?;
            let artifact_root = plan_artifact_root(&plan, &rendered_root);
            let raw = read_verified_copy(&artifact_root, &plan, &resource)?;
            let files = raw.into_copy_files(&resource);
            let origin = target_copy_origin(&artifact_root, first, &resource, &files.copy_digest);
            self.save_copy_version(resource_id, &head, &origin, first.harness, files)?;
            #[cfg(test)]
            self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        }
        self.deliver_and_guard(library, &resource, plan, first, targets, operation)
    }

    /// Replace for a copy in a folder Kitling doesn't deliver into: once its content is in
    /// Version history it goes to the Trash, so the harness never loads both, and the Library's
    /// version is delivered where Kitling keeps it.
    fn take_over_own_folder(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        source: &NativeSourceRef,
        targets: &[&HarnessTarget],
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        if !self.trash.is_available() {
            return Err(SqliteLibraryBackendError::invalid(
                "there is no Trash to move the copy to on this system".to_owned(),
            ));
        }
        let (resource, head, _) = self.current_with_precondition(resource_id)?;
        // Refused before anything moves: another item's copy is where this one would go.
        for target in targets {
            if let Some(path) = harnesses::catalog::delivery_path(&resource, target)
                && std::fs::symlink_metadata(&path).is_ok()
                && let Some((_, other)) =
                    self.other_holder_for_paths(resource_id, &target.id, &[&path])
            {
                return Err(name_taken(&other));
            }
        }
        let folder = Path::new(&source.real_path);
        let raw = read_readable_copy(folder, &resource)?;
        let saved = raw.target_fingerprint(folder);
        let files = raw.into_copy_files(&resource);
        self.save_copy_version(resource_id, &head, source, source.harness, files)?;
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        {
            let mut session = storage::authoring::LibraryWriteSession::acquire(&self.data_root)?;
            if saved.is_none() || read_raw_copy(folder)?.target_fingerprint(folder) != saved {
                return Err(SqliteLibraryBackendError::conflict(
                    "the copy changed before it could be replaced",
                ));
            }
            self.trash.move_item(folder).map_err(|error| {
                SqliteLibraryBackendError::conflict(format!(
                    "the copy couldn't be moved to the Trash: {error}"
                ))
            })?;
            session.record_copies_trashed(&[(
                resource_id.as_str(),
                std::slice::from_ref(&source.real_path),
            )])?;
        }
        let mut last = None;
        for target in targets {
            // A second folder of the person's may have the name there: it is saved first.
            let (resource, _, precondition) = self.current_with_precondition(resource_id)?;
            let plan =
                self.plain_install_plan(resource_id, resource.kind, target, &precondition)?;
            let installed = if plan.replaces_unverified_files() {
                self.take_over_unmanaged_copy(
                    library,
                    resource_id,
                    std::slice::from_ref(target),
                    operation,
                )?
            } else {
                self.apply_planned_install(library, &resource, plan, operation)?
            };
            if installed.is_some() {
                last = installed;
            }
        }
        Ok(last)
    }

    #[allow(clippy::too_many_lines)]
    fn take_over_tracked_copy(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        sources: &[NativeSourceRef],
        targets: &[&HarnessTarget],
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let Some(source) = sources.first() else {
            return Ok(None);
        };
        let (resource, head, precondition) = self.current_with_precondition(resource_id)?;
        let Some(&first) = targets.first() else {
            return Ok(None);
        };
        let source = sources
            .iter()
            .find(|source| source.harness == first.harness)
            .unwrap_or(source);
        let plan = match self.plain_install_plan(resource_id, resource.kind, first, &precondition) {
            Ok(plan) => {
                #[cfg(test)]
                self.run_copy_sync_hook(CopySyncHookPoint::AfterPlan);
                let raw = read_verified_copy(Path::new(&source.real_path), &plan, &resource)?;
                let files = raw.into_copy_files(&resource);
                let copy_digest = files.copy_digest.clone();
                self.save_copy_version(resource_id, &head, source, source.harness, files)?;
                self.record_sources_taken_over(
                    resource_id,
                    resource.bundle_digest.as_str(),
                    sources,
                    &copy_digest,
                )?;
                plan
            }
            // Shared Skills reject planning until the tracked source's baseline matches the
            // copy on disk: read, back up, update the baseline, then plan and verify the
            // plan's fingerprint matches the exact bytes just saved.
            Err(error) if changed_copy(&error).is_some() => {
                let raw = read_readable_copy(Path::new(&source.real_path), &resource)?;
                let snapshot = raw.fingerprint_snapshot();
                let files = raw.into_copy_files(&resource);
                let copy_digest = files.copy_digest.clone();
                self.save_copy_version(resource_id, &head, source, source.harness, files)?;
                self.record_sources_taken_over(
                    resource_id,
                    resource.bundle_digest.as_str(),
                    sources,
                    &copy_digest,
                )?;
                #[cfg(test)]
                self.run_copy_sync_hook(CopySyncHookPoint::AfterPlan);
                let plan =
                    self.plain_install_plan(resource_id, resource.kind, first, &precondition)?;
                let artifact_root = plan_artifact_root(&plan, Path::new(&source.real_path));
                if snapshot.target_fingerprint(&artifact_root).as_deref()
                    != Some(plan.expected_target_fingerprint())
                {
                    return Err(SqliteLibraryBackendError::conflict(
                        "the copy changed before it could be saved",
                    ));
                }
                plan
            }
            Err(error) => return Err(error),
        };
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        let current = self.current_resource(resource_id)?;
        self.deliver_and_guard(library, &current, plan, first, targets, operation)
    }

    fn deliver_and_guard(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        plan: TargetInstallPlan,
        first: &HarnessTarget,
        targets: &[&HarnessTarget],
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let resource_id = &resource.id;
        let mut last = self.apply_planned_install(library, resource, plan, operation)?;
        if matches!(last, Some(OperationResult::Completed(_))) {
            self.sync_guard
                .record_overwrite(resource_id, &first.id, self.edit_flow.now());
        }
        for &other in targets.iter().filter(|other| other.id != first.id) {
            if let Some(installed) = self.install_current(library, resource_id, other, operation)? {
                if matches!(installed, OperationResult::Completed(_)) {
                    self.sync_guard
                        .record_overwrite(resource_id, &other.id, self.edit_flow.now());
                }
                last = Some(installed);
            }
        }
        Ok(last)
    }

    fn record_sources_taken_over(
        &self,
        resource_id: &ResourceId,
        bundle_digest: &str,
        sources: &[NativeSourceRef],
        copy_digest: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        let source_ids = sources
            .iter()
            .map(|source| source.id.clone())
            .collect::<Vec<_>>();
        storage::authoring::LibraryWriteSession::acquire(&self.data_root)?
            .record_source_take_over(
                resource_id.as_str(),
                bundle_digest,
                &source_ids,
                copy_digest,
            )?;
        Ok(())
    }

    pub(super) fn adopt_delivered_copy(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        files: CopyFiles,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let origin = delivered_copy_origin(receipt, target, resource);
        let former = Self::is_former_copy(resource, receipt, target);
        // Read again, so exactly the bytes taken in are the ones replaced or removed below.
        let raw = self.read_edit_as(resource, receipt, target, &files.kept_digest)?;
        self.use_copy_as_head(resource, files, (&origin, CopyOrigin::EditedInHarness))?;
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        if former {
            self.settle_former_copy(receipt, &raw.files, operation)?;
            return self.move_former_copy(library, &resource.id, target, operation);
        }
        let read = raw.target_fingerprint(Path::new(&receipt.artifact_root));
        self.install_over_read_copy(library, &resource.id, target, read.as_deref(), operation)
    }

    /// The bytes at `receipt`'s copy, only while the edit in them is still the one that makes
    /// the version `kept`.
    fn read_edit_as(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        kept: &str,
    ) -> Result<RawCopyFiles, SqliteLibraryBackendError> {
        let raw = read_readable_copy(Path::new(&receipt.artifact_root), resource)?;
        let current =
            self.merged_edit_from_raw(resource, receipt, target, &raw.files, raw.single_file);
        if current.is_none_or(|current| current.kept_digest != kept) {
            return Err(SqliteLibraryBackendError::conflict(
                "the copy changed before it could be taken in",
            ));
        }
        Ok(raw)
    }

    /// What `receipt`'s copy may hold when the version `kept` replaces it: the delivered bytes,
    /// or the edit that made that version. `None` when no copy is there.
    pub(super) fn replaceable_fingerprint(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        kept: &str,
    ) -> Result<Option<String>, SqliteLibraryBackendError> {
        let path = Path::new(&receipt.artifact_root);
        // Read before the status, so an edit in between is found edited.
        let Ok(raw) = read_raw_copy(path) else {
            return Ok(None);
        };
        let status = crate::source_reconciliation::delivered_copy_status(
            &self.harness_target_gateway,
            resource,
            target,
            receipt,
        );
        let raw = if status == Some(InstallationStatus::Modified) {
            self.read_edit_as(resource, receipt, target, kept)?
        } else {
            raw
        };
        Ok(raw.target_fingerprint(path))
    }

    /// [`Self::install_current`] over a copy read as `read`: one that changed since then holds
    /// bytes the Library doesn't have, and stays.
    pub(super) fn install_over_read_copy(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target: &HarnessTarget,
        read: Option<&str>,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let (resource, _, precondition) = self.current_with_precondition(resource_id)?;
        let plan = self.plain_install_plan(resource_id, resource.kind, target, &precondition)?;
        if read.is_some_and(|read| read != plan.expected_target_fingerprint()) {
            return Err(SqliteLibraryBackendError::conflict(
                "the copy changed before it could be replaced",
            ));
        }
        self.apply_planned_install(library, &resource, plan, operation)
    }

    /// Delivers `resource_id` under the name it has now, which takes its settled former copy away
    /// once the new one is there. A path something else holds is left to the next pass, which
    /// says so.
    fn move_former_copy(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target: &HarnessTarget,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let (resource, _, precondition) = self.current_with_precondition(resource_id)?;
        let plan = self.plain_install_plan(resource_id, resource.kind, target, &precondition)?;
        if plan.replaces_unverified_files() {
            return Ok(None);
        }
        self.apply_planned_install(library, &resource, plan, operation)
    }

    fn save_copy_version(
        &self,
        resource_id: &ResourceId,
        expected_head: &RevisionId,
        source: &NativeSourceRef,
        harness: HarnessId,
        files: CopyFiles,
    ) -> Result<(), SqliteLibraryBackendError> {
        storage::authoring::ResourceAuthoring::default().save_copy_revision(
            &self.data_root,
            resource_id,
            expected_head,
            (source, harness),
            files
                .files
                .into_iter()
                .map(|file| storage::authoring::AdoptedResourceFile {
                    relative_path: file.manifest.relative_path,
                    content: file.content,
                    executable: file.manifest.executable,
                    media_type: file.manifest.media_type,
                })
                .collect(),
        )?;
        Ok(())
    }

    pub(super) fn use_copy_as_head(
        &self,
        resource: &Resource,
        files: CopyFiles,
        origin: (&NativeSourceRef, CopyOrigin),
    ) -> Result<(), SqliteLibraryBackendError> {
        if resource.bundle_digest == files.kept_digest {
            return Ok(());
        }
        storage::authoring::ResourceAuthoring::default().record_copy_revision(
            &self.data_root,
            resource.id.as_str(),
            resource.bundle_digest.as_str(),
            origin,
            files
                .files
                .into_iter()
                .map(|file| storage::authoring::AdoptedResourceFile {
                    relative_path: file.manifest.relative_path,
                    content: file.content,
                    executable: file.manifest.executable,
                    media_type: file.manifest.media_type,
                })
                .collect(),
        )?;
        Ok(())
    }

    /// Installs the Library's current version at `target` when its plan changes anything;
    /// `None` when the Target already holds it. Callers have already saved any unverified copy at
    /// `target` as a version, so replacing unverified files is allowed.
    pub(super) fn install_current(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target: &HarnessTarget,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let (resource, _, precondition) = self.current_with_precondition(resource_id)?;
        let plan = self.plain_install_plan(resource_id, resource.kind, target, &precondition)?;
        self.apply_planned_install(library, &resource, plan, operation)
    }

    fn apply_planned_install(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        plan: TargetInstallPlan,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let delivers = plan.needs_automatic_delivery(resource) || plan.replaces_unverified_files();
        if !delivers {
            return Ok(None);
        }
        Ok(Some(self.execute_mutation(
            library,
            &LibraryMutation::Install {
                plan: Box::new(plan.into_plan()),
            },
            &operation.ledger_step(),
        )?))
    }

    fn rendered_artifact_root(
        &self,
        resource_id: &ResourceId,
        target: &HarnessTarget,
    ) -> Result<Option<PathBuf>, SqliteLibraryBackendError> {
        let Some(delivery) = self.with_index_store(|store| {
            store.delivery_resource_with_files(&crate::RULES, resource_id.as_str())
        })?
        else {
            return Ok(None);
        };
        let rendered = harnesses::catalog::render(&delivery.resource, &delivery.bundle, target)
            .map_err(|error| {
                SqliteLibraryBackendError::Target(TargetApplicationError::HarnessAdapter(Box::new(
                    error,
                )))
            })?;
        Ok(Some(
            Path::new(&rendered.root_path).join(&rendered.artifact_relative_path),
        ))
    }

    fn current_with_precondition(
        &self,
        resource_id: &ResourceId,
    ) -> Result<(Resource, RevisionId, Precondition), SqliteLibraryBackendError> {
        let resource = self.current_resource(resource_id)?;
        let head = self.current_head_revision(resource_id)?;
        let precondition = Precondition::HeadAndBundle {
            head: head.clone(),
            bundle_digest: resource.bundle_digest.clone(),
        };
        Ok((resource, head, precondition))
    }

    fn current_head_revision(
        &self,
        resource_id: &ResourceId,
    ) -> Result<RevisionId, SqliteLibraryBackendError> {
        self.with_index_store(|store| store.resource_head(resource_id))?
            .map(|head| head.revision_id)
            .ok_or_else(|| {
                SqliteLibraryBackendError::conflict("the Resource has no current version")
            })
    }

    pub(super) fn current_resource(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Resource, SqliteLibraryBackendError> {
        self.with_index_store(|store| store.resource_metadata(resource_id.as_str()))?
            .ok_or_else(|| {
                SqliteLibraryBackendError::conflict("the Resource is no longer in the Library")
            })
    }
}

struct TakenInstructionReplacement {
    snapshot: LibrarySnapshot,
    resource: Resource,
    target: HarnessTarget,
    head_revision_id: RevisionId,
    plan: TargetInstallPlan,
    taken_path: PathBuf,
    digest: String,
    copies: Vec<ResourceId>,
    adopted: bool,
    kept_by_self: bool,
}

struct SyncableCopy {
    target_ids: Vec<String>,
    path: String,
    reason: SyncableReason,
}

enum SyncableReason {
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

fn matching_syncable_targets<'a>(
    detail: &'a ResourceDetail,
    copy: &SyncableCopy,
) -> Vec<&'a HarnessTarget> {
    detail
        .targets
        .iter()
        .filter(|target| copy.target_ids.iter().any(|id| id == target.id.as_str()))
        .collect()
}

#[derive(Clone, Debug)]
pub(super) struct CopyFiles {
    pub(super) copy_digest: String,
    pub(super) kept_digest: String,
    pub(super) files: Vec<domain::discovery::DiscoveryFile>,
}

struct RawCopyFiles {
    single_file: bool,
    files: Vec<domain::discovery::DiscoveryFile>,
}

struct RawFingerprintSnapshot {
    single_file: bool,
    manifests: Vec<ResourceFile>,
}

impl RawCopyFiles {
    fn target_fingerprint(&self, artifact_root: &Path) -> Option<String> {
        target_fingerprint_for_manifests(
            self.single_file,
            self.files.iter().map(|file| &file.manifest),
            artifact_root,
        )
    }

    fn fingerprint_snapshot(&self) -> RawFingerprintSnapshot {
        RawFingerprintSnapshot {
            single_file: self.single_file,
            manifests: self
                .files
                .iter()
                .map(|file| file.manifest.clone())
                .collect(),
        }
    }

    fn into_copy_files(self, resource: &Resource) -> CopyFiles {
        let digest = |files: &[domain::discovery::DiscoveryFile]| {
            harnesses::fingerprint::bundle_fingerprint(
                &files
                    .iter()
                    .map(|file| file.manifest.clone())
                    .collect::<Vec<_>>(),
            )
        };
        let copy_digest = digest(&self.files);
        let mut files = self.files;
        if self.single_file {
            for file in &mut files {
                file.manifest
                    .relative_path
                    .clone_from(&resource.entrypoint_path);
            }
        }
        CopyFiles {
            copy_digest,
            kept_digest: digest(&files),
            files,
        }
    }
}

impl RawFingerprintSnapshot {
    fn target_fingerprint(&self, artifact_root: &Path) -> Option<String> {
        target_fingerprint_for_manifests(self.single_file, self.manifests.iter(), artifact_root)
    }
}

fn target_fingerprint_for_manifests<'a>(
    single_file: bool,
    manifests: impl IntoIterator<Item = &'a ResourceFile>,
    artifact_root: &Path,
) -> Option<String> {
    let entries = manifests
        .into_iter()
        .map(|manifest| {
            let path = if single_file {
                artifact_root.to_path_buf()
            } else {
                let mut joined = artifact_root.to_path_buf();
                for component in manifest.relative_path.split('/') {
                    joined.push(component);
                }
                joined
            };
            Some(harnesses::fingerprint::TargetArtifactEntry {
                path: path.to_str()?.to_owned(),
                digest: manifest.digest.clone(),
                executable: manifest.executable,
                kind: harnesses::fingerprint::TargetEntryKind::File,
                size: manifest.size,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(harnesses::fingerprint::target_fingerprint(&entries))
}

fn name_taken(other: &OtherResource) -> SqliteLibraryBackendError {
    SqliteLibraryBackendError::conflict(format!(
        "the {} “{}” already uses this name there",
        other.kind.wire_value(),
        other.name
    ))
}

fn read_raw_copy(path: &Path) -> Result<RawCopyFiles, SqliteLibraryBackendError> {
    let single_file = path.is_file();
    let files = harnesses::folder_import::read_copy(path)
        .map_err(|_| SqliteLibraryBackendError::conflict("the copy could not be read"))?;
    Ok(RawCopyFiles { single_file, files })
}

fn read_readable_copy(
    path: &Path,
    resource: &Resource,
) -> Result<RawCopyFiles, SqliteLibraryBackendError> {
    let raw = read_raw_copy(path)?;
    if let Err(why) = crate::edit_review::check_copy_readable(&raw.files, raw.single_file, resource)
    {
        return Err(SqliteLibraryBackendError::conflict(format!(
            "the copy can't be read: {why}"
        )));
    }
    Ok(raw)
}

fn read_verified_copy(
    path: &Path,
    plan: &TargetInstallPlan,
    resource: &Resource,
) -> Result<RawCopyFiles, SqliteLibraryBackendError> {
    let artifact_root = plan_artifact_root(plan, path);
    let raw = read_raw_copy(path)?;
    if raw.target_fingerprint(&artifact_root).as_deref() != Some(plan.expected_target_fingerprint())
    {
        return Err(SqliteLibraryBackendError::conflict(
            "the copy changed before it could be saved",
        ));
    }
    if let Err(why) = crate::edit_review::check_copy_readable(&raw.files, raw.single_file, resource)
    {
        return Err(SqliteLibraryBackendError::conflict(format!(
            "the copy can't be read: {why}"
        )));
    }
    Ok(raw)
}

pub(super) fn read_copy_files(
    path: &Path,
    resource: &Resource,
) -> Result<CopyFiles, SqliteLibraryBackendError> {
    Ok(read_raw_copy(path)?.into_copy_files(resource))
}

fn plan_artifact_root(plan: &TargetInstallPlan, copy_path: &Path) -> PathBuf {
    if let Some(shared) = &plan.plan.shared_source {
        return PathBuf::from(&shared.artifact_path);
    }
    for change in &plan.plan.changes {
        for ancestor in Path::new(&change.path).ancestors() {
            if same_path(ancestor, copy_path) {
                return ancestor.to_path_buf();
            }
        }
    }
    copy_path.to_path_buf()
}

fn matching_sources(resource: &Resource, copy_path: &Path) -> Vec<NativeSourceRef> {
    resource
        .sources
        .iter()
        .filter(|source| {
            source.status != SourceStatus::Missing
                && (same_path(Path::new(&source.logical_path), copy_path)
                    || same_path(Path::new(&source.real_path), copy_path))
        })
        .cloned()
        .collect()
}

fn matching_edited_receipt<'a>(
    detail: &'a ResourceDetail,
    targets: &[&'a HarnessTarget],
    copy_path: &Path,
) -> Option<(&'a InstallationReceipt, &'a HarnessTarget)> {
    let matching = |prefer_owner: bool| {
        targets.iter().find_map(|target| {
            let receipt = edited_receipt(detail, target.id.as_str())?;
            let owner_ok = !prefer_owner || receipt.linked_alias.is_none();
            (owner_ok && same_path(Path::new(&receipt.artifact_root), copy_path))
                .then_some((receipt, *target))
        })
    };
    matching(true).or_else(|| matching(false))
}

fn edited_receipt<'a>(
    detail: &'a ResourceDetail,
    target_id: &str,
) -> Option<&'a InstallationReceipt> {
    detail.installation_receipts.iter().find(|receipt| {
        receipt.resource_id == detail.resource.id
            && receipt.target_id.as_str() == target_id
            && receipt.status == InstallationStatus::Modified
    })
}

fn delivered_copy_origin(
    receipt: &InstallationReceipt,
    target: &HarnessTarget,
    resource: &Resource,
) -> NativeSourceRef {
    NativeSourceRef {
        id: receipt.id.to_string(),
        harness: receipt.harness,
        scope: receipt.scope,
        project_id: target.project_id.clone(),
        logical_path: receipt.artifact_root.clone(),
        real_path: receipt.artifact_root.clone(),
        format: resource.format,
        adopted_digest: receipt.digest.clone(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::default(),
        approved_digest: None,
        observed_digest: None,
    }
}

fn target_copy_origin(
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
        });
    }
}

fn other_instruction_holds_path(
    resource_id: &ResourceId,
    snapshot: &LibrarySnapshot,
    taken_path: &Path,
) -> bool {
    let held_by_receipt = snapshot.installation_receipts.iter().any(|receipt| {
        receipt.resource_id != *resource_id
            && (same_path(Path::new(&receipt.artifact_root), taken_path)
                || receipt
                    .files
                    .iter()
                    .any(|file| same_path(Path::new(&file.absolute_path), taken_path)))
    });
    held_by_receipt
        || snapshot.resources.iter().any(|other| {
            other.id != *resource_id
                && other.sources.iter().any(|source| {
                    source.status != SourceStatus::Missing
                        && (same_path(Path::new(&source.logical_path), taken_path)
                            || same_path(Path::new(&source.real_path), taken_path))
                })
        })
}
