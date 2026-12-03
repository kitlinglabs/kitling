//! Copies the user keeps where Kitling would deliver: a global instruction file taken by
//! content Kitling did not write for an Instruction, and any other Resource's own copy in a
//! harness folder (edited since it was adopted, a delivered copy edited in its harness that
//! Kitling did not adopt on its own, beside Kitling's plugin, or one Kitling could not update).
//!
//! Nothing records a taken copy: the app's detail read derives it from the Target's plan (no
//! receipt of this Instruction there, and a plain write would replace a file Kitling did not
//! write for it; a copy the plan refuses to write over) and from a receipt observation found
//! `Modified`. Keep records a delivery exclusion, as a Target deselected at install, and
//! forgets an edited copy's receipt. Replace, Use Kitling's version, and Use the copy's version
//! are planned here and applied as ordinary `Install`s, so the ledger and recovery see the same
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
use storage::LibraryError;
use storage::authoring::CopyOrigin;

impl SqliteLibraryBackend {
    /// The Targets of `detail` whose instruction file is taken: each user Target automatic
    /// delivery would reach, without this Instruction's receipt, whose plan names a taken file.
    /// Inspects the files on disk, so only the app's detail read asks.
    pub(super) fn taken_instruction_files(
        &self,
        detail: &ResourceDetail,
    ) -> Vec<TakenInstructionFile> {
        if detail.resource.kind != ResourceKind::Instruction {
            return Vec::new();
        }
        detail
            .targets
            .iter()
            .filter(|target| {
                target.scope == Scope::User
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
                let path = plan.instruction_file_taken(&detail.resource)?;
                let file_name = Path::new(path).file_name()?.to_string_lossy().into_owned();
                Some(TakenInstructionFile {
                    target_id: target.id.to_string(),
                    file_name,
                })
            })
            .collect()
    }

    /// Keep: automatic delivery skips `target_id` for this Resource from now on. A copy there
    /// Kitling delivered and the user edited since (its receipt `Modified`) is theirs from now
    /// on: the receipt is forgotten and the files stay as they are.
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

    /// Replace, planned now and applied as the one `Install` it is, so the ledger records the
    /// exact plan recovery needs. When the Library does not already hold the taken file's bytes,
    /// they are saved as a saved copy of this Instruction first, matched against the plan's
    /// fingerprint so unsaved edits are never overwritten. The copies it replaced stop being
    /// delivered there, so two Instructions never write the file in turn.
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
                return Err(refused(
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
                return Err(refused(
                    "the instruction file's content is not in the Library yet, so it is not replaced",
                ));
            }
            #[cfg(test)]
            self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        }
        let (plan, replaced_copies) = self.finalize_replace_instruction_plan(taken)?;
        let installed = self.execute_mutation(
            library,
            &LibraryMutation::Install {
                plan: Box::new(plan),
            },
            operation,
        )?;
        if matches!(installed, OperationResult::Completed(_)) {
            let target_ids = [target_id.to_owned()];
            for other in &replaced_copies {
                self.with_index_store(|store| {
                    store.exclude_delivery_targets(other.as_str(), &target_ids)
                })?;
            }
        }
        Ok(installed)
    }

    /// Replace: the plan that writes this Instruction over the taken file at `target_id` (a
    /// link to the owner's copy when automatic delivery would link there), and the other
    /// Resources whose copy it replaces. Refused when the file is not taken, or when
    /// the Library does not keep what is in it now: a Resource adopted from the file whose
    /// content, now or in a recoverable revision, holds exactly these bytes, another
    /// Resource's delivered copy of them, or a recoverable revision of this Instruction.
    #[cfg(test)]
    pub(super) fn replace_instruction_plan(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<(InstallPlan, Vec<ResourceId>), SqliteLibraryBackendError> {
        let taken = self.inspect_taken_instruction(resource_id, target_id)?;
        if taken.copies.is_empty() && !taken.adopted && !taken.kept_by_self {
            return Err(refused(
                "the instruction file's content is not in the Library yet, so it is not replaced",
            ));
        }
        self.finalize_replace_instruction_plan(taken)
    }

    /// Plans the plain replacement of a taken instruction file and inspects whether the Library
    /// already holds its bytes.
    fn inspect_taken_instruction(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<TakenInstructionReplacement, SqliteLibraryBackendError> {
        let mut snapshot = self.with_authoritative_index_store(|store| {
            storage::library_store::LibraryStore::authoritative_snapshot(store)
        })?;
        self.apply_inventory(&mut snapshot);
        let resource = snapshot
            .resources
            .iter()
            .find(|resource| resource.id == *resource_id)
            .cloned()
            .ok_or_else(|| refused("the Instruction is no longer in the Library"))?;
        let target = snapshot
            .targets
            .iter()
            .find(|target| target.id.as_str() == target_id)
            .filter(|target| target.scope == Scope::User)
            .cloned()
            .ok_or_else(|| refused("the AI harness is no longer available"))?;
        let head = self
            .with_index_store(|store| store.resource_head(resource_id))?
            .ok_or_else(|| refused("the Instruction has no current version"))?;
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
            .find(|change| Some(change.path.as_str()) == plan.instruction_file_taken(&resource))
            .ok_or_else(|| refused("the instruction file is no longer taken"))?;
        let taken_path = PathBuf::from(&taken.path);
        let digest = taken
            .before_digest
            .clone()
            .ok_or_else(|| refused("the instruction file is no longer taken"))?;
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

    /// Converts an inspected taken instruction replacement into a linked replacement plan (where
    /// automatic delivery would link to the owner's copy) or the plain install plan.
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

/// Whether two paths name one file or folder, textually or once resolved.
pub(super) fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (left.canonicalize(), right.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
}

/// The user Targets this Instruction is delivered to whose Harness reads its override file
/// instead.
pub(super) fn instruction_overrides(detail: &ResourceDetail) -> Vec<InstructionOverride> {
    if detail.resource.kind != ResourceKind::Instruction {
        return Vec::new();
    }
    detail
        .targets
        .iter()
        .filter(|target| {
            target.scope == Scope::User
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
    /// Residual copies of `detail`'s Resource that automatic sync left alone (errors, fight-guard
    /// holds, another Resource's name, unreadable frontmatter, or untrusted Projects). Differing
    /// user/harness copies that automatic sync backs up and overwrites are no longer listed here.
    /// Targets that write one folder share one entry. Inspects the files on disk, so only the
    /// app's detail read asks.
    pub(super) fn taken_copies(&self, detail: &ResourceDetail) -> Vec<TakenCopy> {
        if detail.resource.kind == ResourceKind::Instruction {
            return Vec::new();
        }
        let edits = self.waiting_edits(detail);
        let mut copies = Vec::<TakenCopy>::new();
        for target in detail.targets.iter().filter(|target| {
            target.scope == Scope::User || edited_receipt(detail, target.id.as_str()).is_some()
        }) {
            let Some((path, reason)) = self.residual_taken_copy(detail, target, &edits) else {
                continue;
            };
            push_grouped_copy(&mut copies, target, path, reason);
        }
        copies
    }

    /// All differing copies of `detail`'s Resource (including those automatic sync handles) for
    /// internal settlement via [`Self::take_over_copies`] and [`Self::use_copy_version`].
    fn settleable_copies(&self, detail: &ResourceDetail) -> Vec<TakenCopy> {
        if detail.resource.kind == ResourceKind::Instruction {
            return Vec::new();
        }
        let edits = self.waiting_edits(detail);
        let mut copies = Vec::<TakenCopy>::new();
        for target in detail.targets.iter().filter(|target| {
            target.scope == Scope::User || edited_receipt(detail, target.id.as_str()).is_some()
        }) {
            let Some((path, reason)) = self.inspect_copy_for_settle(detail, target, &edits) else {
                continue;
            };
            push_grouped_copy(&mut copies, target, path, reason);
        }
        copies
    }

    /// Residual Not-synced reason for `target`, or `None` when automatic sync handles it (or
    /// nothing would be delivered). Only returns `CouldntUpdate`, `NameInUse`, `Unreadable`, or
    /// `UntrustedProject`.
    fn residual_taken_copy(
        &self,
        detail: &ResourceDetail,
        target: &HarnessTarget,
        edits: &crate::edit_review::EditReview,
    ) -> Option<(String, TakenCopyReason)> {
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
        if detail.off || !target.available || kept || detail.plugin_providing(target_id).is_some() {
            return None;
        }
        if let Some(receipt) = edited_receipt(detail, target_id) {
            if let Some(
                reason
                @ (TakenCopyReason::UntrustedProject { .. } | TakenCopyReason::Unreadable(_)),
            ) = edits.question(receipt)
            {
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
            Err(error) if changed_copy(&error).is_some() => guard_blocked().then(|| {
                (
                    copy_path(),
                    TakenCopyReason::CouldntUpdate(SyncGuard::blocked_reason(target.harness)),
                )
            }),
            Err(error) => Some((
                copy_path(),
                TakenCopyReason::CouldntUpdate(error.to_string()),
            )),
        }
    }

    /// What the edits to `detail`'s copies that wait for the user ask (receipts `Modified`).
    fn waiting_edits(&self, detail: &ResourceDetail) -> crate::edit_review::EditReview {
        let receipts = detail
            .installation_receipts
            .iter()
            .filter(|receipt| receipt.status == InstallationStatus::Modified)
            .collect::<Vec<_>>();
        if receipts.is_empty() {
            return crate::edit_review::EditReview::default();
        }
        let trusted = self
            .with_index_store(|store| store.trusted_project_ids())
            .unwrap_or_default();
        let withheld = self
            .with_index_store(|store| store.withholding_projects(&detail.resource))
            .unwrap_or_default();
        self.review_edits(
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
        )
    }

    /// Internal inspection of `target` for [`Self::settle_copies`], returning differing copies
    /// including beside-plugin, unmanaged, `SourceChanged`, and `Modified` receipts.
    fn inspect_copy_for_settle(
        &self,
        detail: &ResourceDetail,
        target: &HarnessTarget,
        edits: &crate::edit_review::EditReview,
    ) -> Option<(String, TakenCopyReason)> {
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
            return Some((copy_path(), TakenCopyReason::OwnEdits));
        }
        if let Some(receipt) = edited_receipt(detail, target_id) {
            let reason = edits
                .question(receipt)
                .cloned()
                .unwrap_or(TakenCopyReason::OwnEdits);
            return Some((receipt.artifact_root.clone(), reason));
        }
        if !engine::target_application::automatic_target_is_eligible(detail, target) {
            return None;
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
                        || (copy_path(), TakenCopyReason::OwnEdits),
                        |(path, other)| (path, TakenCopyReason::NameInUse(other)),
                    ),
            ),
            Ok(_)
            | Err(SqliteLibraryBackendError::Target(TargetApplicationError::Stale { .. })) => None,
            Err(error) if changed_copy(&error).is_some() => {
                Some((copy_path(), TakenCopyReason::OwnEdits))
            }
            Err(error) => Some((
                copy_path(),
                TakenCopyReason::CouldntUpdate(error.to_string()),
            )),
        }
    }

    /// Whether another Resource's receipt or live native source holds any path in `changes` at
    /// `target_id` (`NameInUse`, or another Instruction's copy under D8).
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
        let snapshot = self
            .with_authoritative_index_store(|store| {
                storage::library_store::LibraryStore::authoritative_snapshot(store)
            })
            .ok()?;
        let holds = |root: &Path| {
            changes.iter().any(|change| {
                let path = Path::new(&change.path);
                path.starts_with(root) || same_path(path, root)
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

    /// The live copy `resource` was adopted from in `target`'s harness folder, outside
    /// Kitling's plugin.
    fn copy_source<'a>(
        &self,
        resource: &'a Resource,
        target: &HarnessTarget,
    ) -> Option<&'a NativeSourceRef> {
        let spec = harnesses::spec::spec(target.harness);
        resource.sources.iter().find(|source| {
            source.harness == target.harness
                && source.scope == Scope::User
                && source.status != SourceStatus::Missing
                && !spec.is_in_plugin(&self.harness_environment, Path::new(&source.logical_path))
        })
    }

    /// Use Kitling's version at each of `target_ids`: every taken copy there is kept as a
    /// version unless the Library already holds its bytes (the head stays the head), becomes
    /// Kitling's to update (a copy beside Kitling's plugin moves into the plugin), and gets the
    /// Library's version through the `Install`s planned for its Targets; a delivered copy the
    /// user edited is written over through its receipt, which is then in sync. Refused, before
    /// anything is written, when another Resource's copy holds the place.
    pub(super) fn take_over_copies(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target_ids: &[String],
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        self.settle_copies(
            library,
            resource_id,
            target_ids,
            CopyChoice::KitlingsVersion,
            operation,
        )
    }

    /// Use the copy's version at `target_ids`: the one taken copy there becomes the head,
    /// adopted from it (the old head stays in the history), and is Kitling's to update again: a
    /// tracked copy takes the new head as its baseline (one beside Kitling's plugin moves into
    /// the plugin), and a delivered copy's receipt is refreshed by installing the new head
    /// there, so it reads in sync. Automatic delivery takes the new head everywhere else.
    /// Refused, before anything is written, when the copy is no longer taken, the Targets name
    /// more than one copy, another Resource's copy holds the place, or the copy cannot be read.
    pub(super) fn use_copy_version(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target_ids: &[String],
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        self.settle_copies(
            library,
            resource_id,
            target_ids,
            CopyChoice::CopysVersion,
            operation,
        )
    }

    /// Settles the differing copies at `target_ids` as `choice` says: see
    /// [`Self::take_over_copies`] and [`Self::use_copy_version`].
    fn settle_copies(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target_ids: &[String],
        choice: CopyChoice,
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let OperationResult::Completed(detail) =
            engine::applications::LibraryBackend::read_resource(
                self,
                library,
                resource_id,
                true,
                operation,
            )?
        else {
            return Ok(OperationResult::Cancelled);
        };
        if detail.resource.kind == ResourceKind::Instruction
            && choice == CopyChoice::KitlingsVersion
        {
            return self.auto_sync_instruction_targets(library, &detail, target_ids, operation);
        }
        let all_copies = self.settleable_copies(&detail);
        let copies = all_copies
            .iter()
            .filter(|copy| copy.target_ids.iter().any(|id| target_ids.contains(id)))
            .collect::<Vec<_>>();
        if copies.is_empty() {
            return Err(refused("the copy is no longer the user's own"));
        }
        if let Some(other) = copies.iter().find_map(|copy| match &copy.reason {
            TakenCopyReason::NameInUse(other) => Some(other),
            _ => None,
        }) {
            return Err(refused(&format!(
                "the {} “{}” already uses this name there",
                other.kind.wire_value(),
                other.name
            )));
        }
        if choice == CopyChoice::KitlingsVersion {
            self.refuse_non_syncable_copies(&detail, &copies)?;
        }
        if choice == CopyChoice::CopysVersion && copies.len() > 1 {
            return Err(refused("only one copy can become the Library's version"));
        }
        // Keeping one of the copies edited differently keeps the others as versions, then
        // writes the kept one over them.
        let differing = if choice == CopyChoice::CopysVersion {
            all_copies
                .iter()
                .filter(|other| {
                    matches!(other.reason, TakenCopyReason::EditedDifferently { .. })
                        && !copies.iter().any(|copy| copy.path == other.path)
                })
                .flat_map(|other| other.target_ids.clone())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut last = None;
        for copy in copies {
            let settled = match choice {
                CopyChoice::KitlingsVersion => {
                    self.take_over_copy(library, &detail, copy, operation)?
                }
                CopyChoice::CopysVersion => {
                    self.adopt_taken_copy(library, &detail, copy, operation)?
                }
            };
            if let Some(result) = settled {
                last = Some(result);
            }
        }
        if !differing.is_empty() {
            last = Some(self.take_over_copies(library, resource_id, &differing, operation)?);
        }
        last.ok_or_else(|| refused("the copy already holds Kitling's version"))
    }

    /// Refuses automatic sync for any copy that must never be backed up or overwritten:
    /// untrusted Projects (D6), unreadable frontmatter (D7), planning errors (symlinks, special
    /// files, committed files, I/O errors), or Targets held back by the fight guard.
    fn refuse_non_syncable_copies(
        &self,
        detail: &ResourceDetail,
        copies: &[&TakenCopy],
    ) -> Result<(), SqliteLibraryBackendError> {
        let now = self.edit_flow.now();
        for copy in copies {
            match &copy.reason {
                TakenCopyReason::UntrustedProject { project, .. } => {
                    return Err(refused(&format!(
                        "the copy is in {project}, which this Mac doesn't trust"
                    )));
                }
                TakenCopyReason::Unreadable(why) => {
                    return Err(refused(&format!("the copy can't be read: {why}")));
                }
                TakenCopyReason::CouldntUpdate(why) => {
                    return Err(refused(why));
                }
                _ => {}
            }
            for target in matching_targets(detail, copy) {
                if self
                    .sync_guard
                    .is_blocked(&detail.resource.id, &target.id, now)
                {
                    return Err(refused(&SyncGuard::blocked_reason(target.harness)));
                }
            }
        }
        Ok(())
    }

    /// Automatic backup-and-sync for user-scope global instruction files held by the user's own
    /// content (never another Instruction's copy, D8).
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
                return Err(refused(
                    "this AI harness is not eligible for automatic sync",
                ));
            }
            if self
                .sync_guard
                .is_blocked(resource_id, &target.id, self.edit_flow.now())
            {
                return Err(refused(&SyncGuard::blocked_reason(target.harness)));
            }
            let taken = self.inspect_taken_instruction(resource_id, target_id)?;
            if !taken.copies.is_empty()
                || other_instruction_holds_path(resource_id, &taken.snapshot, &taken.taken_path)
            {
                return Err(refused(
                    "another Instruction already holds this instruction file",
                ));
            }
            let raw = read_raw_copy(&taken.taken_path)?;
            if let Err(why) = crate::edit_review::check_copy_readable(
                &raw.files,
                raw.single_file,
                &taken.resource,
            ) {
                return Err(refused(&format!(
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
        last.ok_or_else(|| refused("the instruction file is no longer taken"))
    }

    /// Use Kitling's version for one taken copy: saves its bytes as a saved copy without moving
    /// the head, matched against the install plan's fingerprint so unsaved edits are never
    /// overwritten, then applies the planned install (or removes a copy beside Kitling's plugin
    /// before delivering into the plugin).
    fn take_over_copy(
        &mut self,
        library: &LibraryId,
        detail: &ResourceDetail,
        copy: &TakenCopy,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let resource_id = &detail.resource.id;
        let sources = matching_sources(&detail.resource, Path::new(&copy.path));
        let targets = matching_targets(detail, copy);
        let edited = matching_edited_receipt(detail, &targets, Path::new(&copy.path));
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
            if matches!(copy.reason, TakenCopyReason::Unreadable(_)) {
                return Err(refused(
                    "an unreadable copy is left alone until it is fixed",
                ));
            }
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

    /// Saves a single edited delivered copy into Version history and overwrites it with the head,
    /// recording the overwrite in the fight guard. Returns `Ok(true)` when overwritten, or
    /// `Ok(false)` when held back by the fight guard or already in sync.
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

    /// Saves a tracked copy that did not fast-forward into Version history and overwrites it with
    /// the head, recording the overwrite in the fight guard. Returns `Ok(true)` when overwritten,
    /// or `Ok(false)` when held back by the fight guard or already in sync.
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

    /// Use the copy's version for one taken copy: records the copy as the new head and installs
    /// it across its Targets.
    fn adopt_taken_copy(
        &mut self,
        library: &LibraryId,
        detail: &ResourceDetail,
        copy: &TakenCopy,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let resource_id = &detail.resource.id;
        let sources = matching_sources(&detail.resource, Path::new(&copy.path));
        let targets = matching_targets(detail, copy);
        let edited = matching_edited_receipt(detail, &targets, Path::new(&copy.path));
        let mut last = None;
        if !sources.is_empty() {
            if let Some(removed) =
                self.adopt_tracked_copy(library, resource_id, &sources, operation)?
            {
                last = Some(removed);
            }
        } else if let Some((receipt, target)) = edited {
            let resource = self.current_resource(resource_id)?;
            let artifact = Path::new(&receipt.artifact_root);
            // The edit as the Library keeps it: what the copy can't hold is kept.
            let files = match self.copy_edit(&resource, receipt, &detail.targets) {
                Some(files) => files,
                None => read_copy_files(artifact, &resource)?,
            };
            if let Some(installed) =
                self.adopt_delivered_copy(library, &resource, receipt, target, files, operation)?
            {
                last = Some(installed);
            }
        } else {
            return Err(refused("the copy could not be read"));
        }
        let copy_kept = !sources.is_empty() || edited.is_some();
        if let Some(installed) =
            self.install_targets(library, resource_id, &targets, copy_kept, operation)?
        {
            last = Some(installed);
        }
        Ok(last)
    }

    /// Takes over a delivered copy whose receipt is `Modified`: plans `Install` first, reads the
    /// copy once, requires the read bytes to match the plan's fingerprint, saves the Library-form
    /// edit (falling back to raw) as a saved copy, then applies that exact plan.
    fn take_over_delivered_copy(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        targets: &[&HarnessTarget],
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let resource = self.current_resource(resource_id)?;
        let head = self.current_head_revision(resource_id)?;
        let plan = self.plain_install_plan(
            resource_id,
            resource.kind,
            target,
            &Precondition::HeadAndBundle {
                head: head.clone(),
                bundle_digest: resource.bundle_digest.clone(),
            },
        )?;
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterPlan);
        let artifact = Path::new(&receipt.artifact_root);
        let artifact_root = plan_artifact_root(&plan, artifact);
        let raw = read_raw_copy(artifact)?;
        if raw.target_fingerprint(&artifact_root).as_deref()
            != Some(plan.expected_target_fingerprint())
        {
            return Err(refused("the copy changed before it could be saved"));
        }
        if let Err(why) =
            crate::edit_review::check_copy_readable(&raw.files, raw.single_file, &resource)
        {
            return Err(refused(&format!("the copy can't be read: {why}")));
        }
        let files = self
            .copy_edit_from_raw(&resource, receipt, target, &raw.files, raw.single_file)
            .unwrap_or_else(|| raw.into_copy_files(&resource));
        let origin = delivered_copy_origin(receipt, target, &resource);
        self.save_copy_version(resource_id, &head, &origin, target.harness, files)?;
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        let mut last = self.apply_planned_install(library, &resource, plan, true, operation)?;
        if matches!(last, Some(OperationResult::Completed(_))) {
            self.sync_guard
                .record_overwrite(resource_id, &target.id, self.edit_flow.now());
        }
        for other in targets.iter().filter(|other| other.id != target.id) {
            if let Some(installed) =
                self.install_current(library, resource_id, other, true, operation)?
            {
                if matches!(installed, OperationResult::Completed(_)) {
                    self.sync_guard
                        .record_overwrite(resource_id, &other.id, self.edit_flow.now());
                }
                last = Some(installed);
            }
        }
        Ok(last)
    }

    /// Takes over an unmanaged copy at the primary Target: plans `Install` first, reads the copy
    /// on disk, verifies its fingerprint against the plan, saves it as a saved copy, and applies
    /// that exact plan.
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
        let resource = self.current_resource(resource_id)?;
        let head = self.current_head_revision(resource_id)?;
        let plan = self.plain_install_plan(
            resource_id,
            resource.kind,
            first,
            &Precondition::HeadAndBundle {
                head: head.clone(),
                bundle_digest: resource.bundle_digest.clone(),
            },
        )?;
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterPlan);
        if plan.replaces_unverified_files() {
            if let Some((_, other)) = self.other_holder(resource_id, &first.id, &plan.plan.changes)
            {
                return Err(refused(&format!(
                    "the {} “{}” already uses this name there",
                    other.kind.wire_value(),
                    other.name
                )));
            }
            let rendered_root = self
                .rendered_artifact_root(resource_id, first)?
                .ok_or_else(|| refused("the copy could not be read"))?;
            let artifact_root = plan_artifact_root(&plan, &rendered_root);
            let raw = read_raw_copy(&artifact_root)?;
            if raw.target_fingerprint(&artifact_root).as_deref()
                != Some(plan.expected_target_fingerprint())
            {
                return Err(refused("the copy changed before it could be saved"));
            }
            if let Err(why) =
                crate::edit_review::check_copy_readable(&raw.files, raw.single_file, &resource)
            {
                return Err(refused(&format!("the copy can't be read: {why}")));
            }
            let files = raw.into_copy_files(&resource);
            let origin = target_copy_origin(&artifact_root, first, &resource, &files.copy_digest);
            self.save_copy_version(resource_id, &head, &origin, first.harness, files)?;
            #[cfg(test)]
            self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        }
        let mut last = self.apply_planned_install(library, &resource, plan, true, operation)?;
        if matches!(last, Some(OperationResult::Completed(_))) {
            self.sync_guard
                .record_overwrite(resource_id, &first.id, self.edit_flow.now());
        }
        for &other in targets.iter().skip(1) {
            if let Some(installed) =
                self.install_current(library, resource_id, other, true, operation)?
            {
                if matches!(installed, OperationResult::Completed(_)) {
                    self.sync_guard
                        .record_overwrite(resource_id, &other.id, self.edit_flow.now());
                }
                last = Some(installed);
            }
        }
        Ok(last)
    }

    /// Takes over a tracked copy for Kitling's version: saves it as a saved copy (leaving the
    /// head untouched), then removes a copy beside Kitling's plugin via `RemoveAvailability` or
    /// records the tracked-source baseline and applies the fingerprint-matched `Install` plan.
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
        let resource = self.current_resource(resource_id)?;
        let head = self.current_head_revision(resource_id)?;
        // Beside Kitling's plugin (a folder Claude Code and Cursor may both read): the copy
        // leaves its folder as one availability group, and the plugin's copy and each other
        // Harness's own take its place.
        if let Some(plugin_source) = self.beside_plugin_source(&resource, sources) {
            let precondition = Precondition::HeadAndBundle {
                head: head.clone(),
                bundle_digest: resource.bundle_digest.clone(),
            };
            for target in targets {
                if let Ok(plan) =
                    self.plain_install_plan(resource_id, resource.kind, target, &precondition)
                    && plan.replaces_unverified_files()
                    && let Some((_, other)) =
                        self.other_holder(resource_id, &target.id, &plan.plan.changes)
                {
                    return Err(refused(&format!(
                        "the {} “{}” already uses this name there",
                        other.kind.wire_value(),
                        other.name
                    )));
                }
            }
            let raw = read_raw_copy(Path::new(&plugin_source.real_path))?;
            if let Err(why) =
                crate::edit_review::check_copy_readable(&raw.files, raw.single_file, &resource)
            {
                return Err(refused(&format!("the copy can't be read: {why}")));
            }
            let files = raw.into_copy_files(&resource);
            self.save_copy_version(
                resource_id,
                &head,
                plugin_source,
                plugin_source.harness,
                files,
            )?;
            #[cfg(test)]
            self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
            let plan = self
                .native_copy_removal(resource_id, &plugin_source.id)?
                .ok_or_else(|| refused("the copy changed while it was taken over"))?;
            let removed = self.execute_mutation(
                library,
                &LibraryMutation::RemoveAvailability {
                    plan: Box::new(plan),
                },
                &operation.ledger_step(),
            )?;
            let installed = self.install_targets(library, resource_id, targets, true, operation)?;
            let outcome = installed.or(Some(removed));
            if matches!(outcome, Some(OperationResult::Completed(_))) {
                let now = self.edit_flow.now();
                for target in targets {
                    self.sync_guard
                        .record_overwrite(resource_id, &target.id, now);
                }
            }
            return Ok(outcome);
        }
        let Some(&first) = targets.first() else {
            return Ok(None);
        };
        let source = sources
            .iter()
            .find(|source| source.harness == first.harness)
            .unwrap_or(source);
        let precondition = Precondition::HeadAndBundle {
            head: head.clone(),
            bundle_digest: resource.bundle_digest.clone(),
        };
        let plan = match self.plain_install_plan(resource_id, resource.kind, first, &precondition) {
            Ok(plan) => {
                #[cfg(test)]
                self.run_copy_sync_hook(CopySyncHookPoint::AfterPlan);
                let artifact_root = plan_artifact_root(&plan, Path::new(&source.real_path));
                let raw = read_raw_copy(Path::new(&source.real_path))?;
                if raw.target_fingerprint(&artifact_root).as_deref()
                    != Some(plan.expected_target_fingerprint())
                {
                    return Err(refused("the copy changed before it could be saved"));
                }
                if let Err(why) =
                    crate::edit_review::check_copy_readable(&raw.files, raw.single_file, &resource)
                {
                    return Err(refused(&format!("the copy can't be read: {why}")));
                }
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
                let raw = read_raw_copy(Path::new(&source.real_path))?;
                if let Err(why) =
                    crate::edit_review::check_copy_readable(&raw.files, raw.single_file, &resource)
                {
                    return Err(refused(&format!("the copy can't be read: {why}")));
                }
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
                    return Err(refused("the copy changed before it could be saved"));
                }
                plan
            }
            Err(error) => return Err(error),
        };
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        let current = self.current_resource(resource_id)?;
        let mut last = self.apply_planned_install(library, &current, plan, true, operation)?;
        if matches!(last, Some(OperationResult::Completed(_))) {
            self.sync_guard
                .record_overwrite(resource_id, &first.id, self.edit_flow.now());
        }
        for &other in targets.iter().skip(1) {
            if let Some(installed) =
                self.install_current(library, resource_id, other, true, operation)?
            {
                if matches!(installed, OperationResult::Completed(_)) {
                    self.sync_guard
                        .record_overwrite(resource_id, &other.id, self.edit_flow.now());
                }
                last = Some(installed);
            }
        }
        Ok(last)
    }

    /// Adopts the copy tracked as `sources` as the new head, then moves a copy beside Kitling's
    /// plugin into the plugin or updates the tracked sources' baseline.
    fn adopt_tracked_copy(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        sources: &[NativeSourceRef],
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let Some(source) = sources.first() else {
            return Ok(None);
        };
        let resource = self.current_resource(resource_id)?;
        let files = read_copy_files(Path::new(&source.real_path), &resource)?;
        let copy_digest = files.copy_digest.clone();
        self.use_copy_as_head(&resource, files, (source, CopyOrigin::Adopted))?;
        if let Some(plugin_source) = self.beside_plugin_source(&resource, sources) {
            let plan = self
                .native_copy_removal(resource_id, &plugin_source.id)?
                .ok_or_else(|| refused("the copy changed while it was taken over"))?;
            return Ok(Some(self.execute_mutation(
                library,
                &LibraryMutation::RemoveAvailability {
                    plan: Box::new(plan),
                },
                &operation.ledger_step(),
            )?));
        }
        let bundle_digest = self.current_resource(resource_id)?.bundle_digest.clone();
        self.record_sources_taken_over(resource_id, bundle_digest.as_str(), sources, &copy_digest)?;
        Ok(None)
    }

    fn beside_plugin_source<'a>(
        &self,
        resource: &Resource,
        sources: &'a [NativeSourceRef],
    ) -> Option<&'a NativeSourceRef> {
        sources.iter().find(|source| {
            let spec = harnesses::spec::spec(source.harness);
            spec.installs_into_plugin(Scope::User, resource.kind)
                && !spec.is_in_plugin(&self.harness_environment, Path::new(&source.logical_path))
                && !self.harness_environment.is_harness_managed_source(source)
                && !std::fs::symlink_metadata(&source.logical_path)
                    .is_ok_and(|metadata| metadata.file_type().is_symlink())
        })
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

    /// Makes the delivered copy `receipt` names at `target`, read as `files`, the head of
    /// `resource` ("Edited in <harness>"; the old head stays in the history), then installs
    /// the new head there so the receipt reads in sync. Use the copy's version and an edit
    /// observation takes in on its own both come here. `None` when the Target already held it.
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
        self.use_copy_as_head(resource, files, (&origin, CopyOrigin::EditedInHarness))?;
        self.install_current(library, &resource.id, target, true, operation)
    }

    /// Saves a copy's `files` into Version history as a saved copy on `expected_head`, leaving
    /// `resources`, the canonical bundle, and the Resource head untouched. `AlreadyKept` is a
    /// no-op; a newly saved copy increments the one-time automatic-sync notice counter (D1).
    fn save_copy_version(
        &self,
        resource_id: &ResourceId,
        expected_head: &RevisionId,
        source: &NativeSourceRef,
        harness: HarnessId,
        files: CopyFiles,
    ) -> Result<(), SqliteLibraryBackendError> {
        let outcome = storage::authoring::ResourceAuthoring::default().save_copy_revision(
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
        if matches!(outcome, storage::authoring::SavedCopyOutcome::Saved(_)) {
            let _ = self.with_index_store(|store| store.record_auto_sync_notice_copy());
        }
        Ok(())
    }

    /// Records a copy's `files` as the new head of `resource`, from `origin`, unless they
    /// already are the head. Refused when the Resource changed since it was read.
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
    /// `None` when the Target already holds it. Files Kitling holds no receipt for are written
    /// over only when `copy_kept` (the copy there is already kept as a version).
    pub(super) fn install_current(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target: &HarnessTarget,
        copy_kept: bool,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let resource = self.current_resource(resource_id)?;
        let head = self.current_head_revision(resource_id)?;
        let plan = self.plain_install_plan(
            resource_id,
            resource.kind,
            target,
            &Precondition::HeadAndBundle {
                head,
                bundle_digest: resource.bundle_digest.clone(),
            },
        )?;
        self.apply_planned_install(library, &resource, plan, copy_kept, operation)
    }

    fn apply_planned_install(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        plan: TargetInstallPlan,
        copy_kept: bool,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let delivers = plan.needs_automatic_delivery(resource)
            || (copy_kept && plan.replaces_unverified_files());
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

    fn install_targets(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        targets: &[&HarnessTarget],
        copy_kept: bool,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let mut last = None;
        for target in targets {
            if let Some(installed) =
                self.install_current(library, resource_id, target, copy_kept, operation)?
            {
                last = Some(installed);
            }
        }
        Ok(last)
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

    fn current_head_revision(
        &self,
        resource_id: &ResourceId,
    ) -> Result<RevisionId, SqliteLibraryBackendError> {
        self.with_index_store(|store| store.resource_head(resource_id))?
            .map(|head| head.revision_id)
            .ok_or_else(|| refused("the Resource has no current version"))
    }

    pub(super) fn current_resource(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Resource, SqliteLibraryBackendError> {
        self.with_index_store(|store| store.resource_metadata(resource_id.as_str()))?
            .ok_or_else(|| refused("the Resource is no longer in the Library"))
    }
}

/// An inspected taken instruction file ready for backup (when needed) and finalization into a
/// linked or plain `InstallPlan`.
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

fn refused(reason: &str) -> SqliteLibraryBackendError {
    SqliteLibraryBackendError::Index(LibraryError::Conflict(reason.to_owned()))
}

/// What the user chose for a taken copy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CopyChoice {
    /// Use Kitling's version: the copy is kept as a version, then the head is written over it.
    KitlingsVersion,
    /// Use the copy's version: the copy becomes the head.
    CopysVersion,
}

/// A copy's files as the Library keeps them: a skill folder, or an agent's or command's one
/// file kept as the Resource's entrypoint.
#[derive(Clone, Debug)]
pub(super) struct CopyFiles {
    /// The copy's bundle digest as discovery reads it, the baseline a tracked copy records.
    pub(super) copy_digest: String,
    /// The bundle digest of `files`, comparable with the Resource's.
    pub(super) kept_digest: String,
    pub(super) files: Vec<domain::discovery::DiscoveryFile>,
}

/// The raw files read from a copy on disk before any Library-form conversion, together with
/// whether the copy is a single file.
struct RawCopyFiles {
    single_file: bool,
    files: Vec<domain::discovery::DiscoveryFile>,
}

/// Lightweight manifest snapshot of a [`RawCopyFiles`] read, retaining enough metadata to
/// verify `expected_target_fingerprint` after `RawCopyFiles` has been consumed.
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

/// Reads the raw copy at `path` before any Library-form conversion. Refused when it cannot be read.
fn read_raw_copy(path: &Path) -> Result<RawCopyFiles, SqliteLibraryBackendError> {
    let single_file = path.is_file();
    let files = harnesses::folder_import::read_copy(path)
        .map_err(|_| refused("the copy could not be read"))?;
    Ok(RawCopyFiles { single_file, files })
}

/// Reads the copy at `path` as `resource` would keep it. Refused when it cannot be read.
pub(super) fn read_copy_files(
    path: &Path,
    resource: &Resource,
) -> Result<CopyFiles, SqliteLibraryBackendError> {
    Ok(read_raw_copy(path)?.into_copy_files(resource))
}

/// The exact `artifact_root` path string `plan` used when computing
/// `plan.expected_target_fingerprint()`, matched against `copy_path`.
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

fn matching_targets<'a>(detail: &'a ResourceDetail, copy: &TakenCopy) -> Vec<&'a HarnessTarget> {
    detail
        .targets
        .iter()
        .filter(|target| copy.target_ids.contains(&target.id.to_string()))
        .collect()
}

/// The edited receipt for `copy_path` among `targets`, preferring a non-linked owner receipt.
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

/// The receipt at `target_id` of `detail`'s Resource whose copy the user edited in its harness.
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

/// The origin a revision kept from the delivered copy `receipt` names at `target` records: the
/// copy's folder or file, in the Target's scope and Project. Only its path, scope, and Project
/// are read; the Resource tracks no such source.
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

/// The origin a saved copy records for an unmanaged or taken file at `path` for `target`.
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
fn changed_copy(error: &SqliteLibraryBackendError) -> Option<&Path> {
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

/// Whether another Resource in `snapshot` holds `taken_path` via a live native source or receipt
/// (D8: two Library Instructions conflicting over the same global instruction file stay manual).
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
