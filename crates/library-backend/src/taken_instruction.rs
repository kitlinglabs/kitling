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

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::{
    identifiers::ResourceId,
    installation::{HarnessTarget, InstallPlan, InstallationReceipt, InstallationStatus},
    lineage::Precondition,
    resource::{NativeSourceRef, Resource, ResourceKind, Scope, SourceStatus},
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
use std::path::Path;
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
    /// exact plan recovery needs. The copies it replaced stop being delivered there, so two
    /// Instructions never write the file in turn.
    pub(super) fn replace_instruction_file(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target_id: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let (plan, replaced_copies) = self.replace_instruction_plan(resource_id, target_id)?;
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
    /// content, now or in a recoverable revision, holds exactly these bytes, or another
    /// Resource's delivered copy of them.
    pub(super) fn replace_instruction_plan(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<(InstallPlan, Vec<ResourceId>), SqliteLibraryBackendError> {
        let refused = |reason: &str| {
            SqliteLibraryBackendError::Index(LibraryError::Conflict(reason.to_owned()))
        };
        let mut snapshot = self.with_authoritative_index_store(|store| {
            storage::library_store::LibraryStore::authoritative_snapshot(store)
        })?;
        self.apply_inventory(&mut snapshot);
        let resource = snapshot
            .resources
            .iter()
            .find(|resource| resource.id == *resource_id)
            .ok_or_else(|| refused("the Instruction is no longer in the Library"))?;
        let target = snapshot
            .targets
            .iter()
            .find(|target| target.id.as_str() == target_id)
            .filter(|target| target.scope == Scope::User)
            .ok_or_else(|| refused("the AI harness is no longer available"))?;
        let head = self
            .with_index_store(|store| store.resource_head(resource_id))?
            .ok_or_else(|| refused("the Instruction has no current version"))?;
        let plan = self.plain_install_plan(
            resource_id,
            ResourceKind::Instruction,
            target,
            &Precondition::HeadAndBundle {
                head: head.revision_id,
                bundle_digest: resource.bundle_digest.clone(),
            },
        )?;
        let taken = plan
            .plan
            .changes
            .iter()
            .find(|change| Some(change.path.as_str()) == plan.instruction_file_taken(resource))
            .ok_or_else(|| refused("the instruction file is no longer taken"))?;
        let path = Path::new(&taken.path);
        let digest = taken
            .before_digest
            .as_deref()
            .ok_or_else(|| refused("the instruction file is no longer taken"))?;
        let copies = snapshot
            .installation_receipts
            .iter()
            .filter(|receipt| {
                receipt.resource_id != *resource_id
                    && receipt.target_id == target.id
                    && receipt.files.iter().any(|file| {
                        file.digest == digest && same_path(Path::new(&file.absolute_path), path)
                    })
            })
            .map(|receipt| receipt.resource_id.clone())
            .collect::<Vec<_>>();
        // The file was moved into a Resource whose content, now or in a recoverable revision,
        // holds exactly these bytes.
        let adopted = snapshot.resources.iter().any(|other| {
            other.sources.iter().any(|source| {
                same_path(Path::new(&source.logical_path), path)
                    || same_path(Path::new(&source.real_path), path)
            }) && (other.files.iter().any(|file| file.digest == digest)
                || self
                    .with_index_store(|store| store.revision_holds_file(&other.id, digest))
                    .unwrap_or(false))
        });
        if copies.is_empty() && !adopted {
            return Err(refused(
                "the instruction file's content is not in the Library yet, so it is not replaced",
            ));
        }
        // Where automatic delivery would link to the Codex copy, Replace links too, giving up
        // exactly the file reviewed here.
        let linked = self
            .with_index_store(|store| {
                store.delivery_resource_with_files(&crate::RULES, resource_id.as_str())
            })?
            .and_then(|delivery| {
                let link = self.in_sync_owner_link(
                    &snapshot,
                    &delivery.resource,
                    &delivery.bundle,
                    target,
                )?;
                harnesses::linked_delivery::plan_linked_replacement(
                    &delivery.resource,
                    &delivery.bundle,
                    target,
                    &self.harness_environment,
                    link,
                    digest,
                )
                .ok()
            });
        Ok((linked.unwrap_or_else(|| plan.into_plan()), copies))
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
    /// The user's own copies of `detail`'s Resource where automatic delivery would write: a
    /// copy beside Kitling's plugin, a delivered copy edited in its harness that waits for the
    /// user (its receipt `Modified`, at user scope or in a Project, with the question its edit
    /// asks: `crate::edit_review`), a copy the Target's plan refuses to write over (changed
    /// since it was adopted, or files Kitling holds no receipt for), and a Target whose plan
    /// failed. A Target the user chose Keep theirs for lists nothing. Targets that write one
    /// folder share one entry. Inspects the files on disk, so only the app's detail read asks.
    pub(super) fn taken_copies(&self, detail: &ResourceDetail) -> Vec<TakenCopy> {
        if detail.resource.kind == ResourceKind::Instruction {
            return Vec::new();
        }
        let edits = self.waiting_edits(detail);
        let mut copies = Vec::<TakenCopy>::new();
        for target in detail.targets.iter().filter(|target| {
            target.scope == Scope::User || edited_receipt(detail, target.id.as_str()).is_some()
        }) {
            let Some((path, reason)) = self.taken_copy(detail, target, &edits) else {
                continue;
            };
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
        copies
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

    /// The user's own copy at `target` and why it is theirs, or `None` when Kitling delivers
    /// there (or nothing would). `edits` says what the edited copies ask.
    fn taken_copy(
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
        if detail.own_copy_targets.iter().any(|own| own == target_id) {
            return (target.available && !kept).then(|| (copy_path(), TakenCopyReason::OwnEdits));
        }
        if let Some(receipt) = edited_receipt(detail, target_id) {
            let reason = edits
                .question(receipt)
                .cloned()
                .unwrap_or(TakenCopyReason::OwnEdits);
            return (target.available && !kept).then(|| (receipt.artifact_root.clone(), reason));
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
                self.other_holder(&detail.resource.id, target, &plan.plan.changes)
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

    /// Another Resource whose copy at `target` holds one of `changes`' files (delivered there,
    /// or adopted from there), with that copy's path: the two share a name, and Kitling never
    /// writes one over the other.
    fn other_holder(
        &self,
        resource_id: &ResourceId,
        target: &HarnessTarget,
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
                && receipt.target_id == target.id
                && holds(Path::new(&receipt.artifact_root)))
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

    /// Settles the taken copies at `target_ids` as `choice` says: see
    /// [`Self::take_over_copies`] and [`Self::use_copy_version`].
    #[allow(clippy::too_many_lines)]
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
        let copies = detail
            .taken_copies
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
        if choice == CopyChoice::CopysVersion && copies.len() > 1 {
            return Err(refused("only one copy can become the Library's version"));
        }
        // Keeping one of the copies edited differently keeps the others as versions, then
        // writes the kept one over them.
        let differing = if choice == CopyChoice::CopysVersion {
            detail
                .taken_copies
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
            let sources = detail
                .resource
                .sources
                .iter()
                .filter(|source| {
                    source.status != SourceStatus::Missing
                        && (same_path(Path::new(&source.logical_path), Path::new(&copy.path))
                            || same_path(Path::new(&source.real_path), Path::new(&copy.path)))
                })
                .cloned()
                .collect::<Vec<_>>();
            let targets = detail
                .targets
                .iter()
                .filter(|target| copy.target_ids.contains(&target.id.to_string()))
                .collect::<Vec<_>>();
            let edited = targets.iter().find_map(|target| {
                let receipt = edited_receipt(&detail, target.id.as_str())?;
                same_path(Path::new(&receipt.artifact_root), Path::new(&copy.path))
                    .then_some((receipt, *target))
            });
            if !sources.is_empty() {
                if let Some(removed) =
                    self.settle_tracked_copy(library, resource_id, &sources, choice, operation)?
                {
                    last = Some(removed);
                }
            } else if let Some((receipt, target)) = edited {
                let resource = self.current_resource(resource_id)?;
                let artifact = Path::new(&receipt.artifact_root);
                match choice {
                    // A copy that can't be read holds no version to keep: it goes to the Trash.
                    CopyChoice::KitlingsVersion
                        if matches!(copy.reason, TakenCopyReason::Unreadable(_)) =>
                    {
                        self.trash.move_item(artifact).map_err(|error| {
                            refused(&format!("the copy couldn't be moved to the Trash: {error}"))
                        })?;
                    }
                    CopyChoice::KitlingsVersion => {
                        let files = read_copy_files(artifact, &resource)?;
                        let origin = delivered_copy_origin(receipt, target, &resource);
                        self.keep_copy_as_version(
                            library,
                            &resource,
                            files,
                            (&origin, CopyOrigin::EditedInHarness),
                            operation,
                        )?;
                    }
                    CopyChoice::CopysVersion => {
                        // The edit as the Library keeps it: what the copy can't hold is kept.
                        let files = match self.copy_edit(&resource, receipt, &detail.targets) {
                            Some(files) => files,
                            None => read_copy_files(artifact, &resource)?,
                        };
                        if let Some(installed) = self.adopt_delivered_copy(
                            library, &resource, receipt, target, files, operation,
                        )? {
                            last = Some(installed);
                        }
                    }
                }
            } else if choice == CopyChoice::CopysVersion {
                return Err(refused("the copy could not be read"));
            }
            let copy_kept = !sources.is_empty() || edited.is_some();
            for target in targets {
                if let Some(installed) =
                    self.install_current(library, resource_id, target, copy_kept, operation)?
                {
                    last = Some(installed);
                }
            }
        }
        if !differing.is_empty() {
            last = Some(self.take_over_copies(library, resource_id, &differing, operation)?);
        }
        last.ok_or_else(|| refused("the copy already holds Kitling's version"))
    }

    /// Keeps or uses (as `choice` says) the copy tracked as `sources`, which then becomes
    /// Kitling's to update: one beside Kitling's plugin leaves its folder (the removal it
    /// applied is returned), any other takes the head as its baseline.
    fn settle_tracked_copy(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        sources: &[NativeSourceRef],
        choice: CopyChoice,
        operation: &OperationContext,
    ) -> Result<Option<OperationResult<MutationExecution>>, SqliteLibraryBackendError> {
        let Some(source) = sources.first() else {
            return Ok(None);
        };
        let resource = self.current_resource(resource_id)?;
        let files = read_copy_files(Path::new(&source.real_path), &resource)?;
        let copy_digest = files.copy_digest.clone();
        match choice {
            CopyChoice::KitlingsVersion => {
                self.keep_copy_as_version(
                    library,
                    &resource,
                    files,
                    (source, CopyOrigin::Adopted),
                    operation,
                )?;
            }
            CopyChoice::CopysVersion => {
                self.use_copy_as_head(&resource, files, (source, CopyOrigin::Adopted))?;
            }
        }
        // Beside Kitling's plugin (a folder Claude Code and Cursor may both read): the copy
        // leaves its folder as one availability group, and the plugin's copy and each other
        // Harness's own, installed by the caller, take its place.
        let beside_plugin = sources.iter().find(|source| {
            let spec = harnesses::spec::spec(source.harness);
            spec.installs_into_plugin(Scope::User, resource.kind)
                && !spec.is_in_plugin(&self.harness_environment, Path::new(&source.logical_path))
        });
        if let Some(source) = beside_plugin {
            let plan = self
                .native_copy_removal(resource_id, &source.id)?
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
        let source_ids = sources
            .iter()
            .map(|source| source.id.clone())
            .collect::<Vec<_>>();
        storage::authoring::LibraryWriteSession::acquire(&self.data_root)?
            .record_source_take_over(
                resource_id.as_str(),
                bundle_digest.as_str(),
                &source_ids,
                &copy_digest,
            )?;
        Ok(None)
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

    /// Saves a copy's `files` as a version of `resource` unless the Library already holds them,
    /// leaving the head as it was.
    fn keep_copy_as_version(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        files: CopyFiles,
        origin: (&NativeSourceRef, CopyOrigin),
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        if resource.bundle_digest == files.kept_digest
            || self
                .recoverable_digests(resource)
                .contains(&files.kept_digest)
        {
            return Ok(());
        }
        let head = self
            .with_index_store(|store| store.resource_head(&resource.id))?
            .ok_or_else(|| refused("the Resource has no current version"))?;
        self.use_copy_as_head(resource, files, origin)?;
        let recorded = self
            .with_index_store(|store| store.resource_head(&resource.id))?
            .ok_or_else(|| refused("the Resource has no current version"))?;
        self.execute_mutation(
            library,
            &LibraryMutation::RestoreRevision {
                resource_id: resource.id.clone(),
                revision_id: head.revision_id,
                expected_head_revision_id: recorded.revision_id,
            },
            &operation.ledger_step(),
        )?;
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
        let head = self
            .with_index_store(|store| store.resource_head(resource_id))?
            .ok_or_else(|| refused("the Resource has no current version"))?;
        let plan = self.plain_install_plan(
            resource_id,
            resource.kind,
            target,
            &Precondition::HeadAndBundle {
                head: head.revision_id,
                bundle_digest: resource.bundle_digest.clone(),
            },
        )?;
        let delivers = plan.needs_automatic_delivery(&resource)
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

    pub(super) fn current_resource(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Resource, SqliteLibraryBackendError> {
        self.with_index_store(|store| store.resource_metadata(resource_id.as_str()))?
            .ok_or_else(|| refused("the Resource is no longer in the Library"))
    }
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

/// Reads the copy at `path` as `resource` would keep it. Refused when it cannot be read.
pub(super) fn read_copy_files(
    path: &Path,
    resource: &Resource,
) -> Result<CopyFiles, SqliteLibraryBackendError> {
    let mut files = harnesses::folder_import::read_copy(path)
        .map_err(|_| refused("the copy could not be read"))?;
    let digest = |files: &[domain::discovery::DiscoveryFile]| {
        harnesses::fingerprint::bundle_fingerprint(
            &files
                .iter()
                .map(|file| file.manifest.clone())
                .collect::<Vec<_>>(),
        )
    };
    let copy_digest = digest(&files);
    if path.is_file() {
        for file in &mut files {
            file.manifest
                .relative_path
                .clone_from(&resource.entrypoint_path);
        }
    }
    Ok(CopyFiles {
        copy_digest,
        kept_digest: digest(&files),
        files,
    })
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
/// are read (`RevisionOrigin::AdoptedFromSource`); the Resource tracks no such source.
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
