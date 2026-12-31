//! Settles copies that differ from Kitling's version.
//!
//! A copy is taken over or becomes the Resource's version, and each one is checked again right
//! before it is written (`sync_guard`), so an edit made meanwhile stays.

#[cfg(test)]
use super::CopySyncHookPoint;
use super::copy_files::{
    CopyFiles, RawCopyFiles, plan_artifact_root, read_raw_copy, read_readable_copy,
    read_verified_copy, same_path,
};
use super::taken_instruction::{
    SyncableCopy, SyncableReason, changed_copy, edited_receipt, target_copy_origin,
};
use super::{SqliteLibraryBackend, SqliteLibraryBackendError, sync_guard::SyncGuard};
use domain::{
    harness::HarnessId,
    identifiers::{ResourceId, RevisionId},
    installation::{HarnessTarget, InstallationReceipt, InstallationStatus},
    library::LibrarySnapshot,
    lineage::Precondition,
    resource::{NativeSourceRef, Resource, ResourceKind, SourceStatus},
};
use engine::{
    applications::{MutationExecution, OperationResult},
    ids::LibraryId,
    mutations::{LibraryMutation, MutationOutcome},
    operation::OperationContext,
    read_models::{OtherResource, ResourceDetail, TakenCopyReason},
    target_application::{TargetApplicationError, TargetInstallPlan},
};
use std::path::{Path, PathBuf};
use storage::authoring::CopyOrigin;

impl SqliteLibraryBackend {
    pub(super) fn sync_copies(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target_ids: &[String],
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let OperationResult::Completed(detail) =
            self.read_reviewed_detail(library, resource_id, operation)?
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
                last = Some(result);
            }
        }
        // The lists are read again before anything else looks at these Targets.
        self.read_reviewed_detail(library, resource_id, operation)?;
        last.ok_or_else(|| {
            SqliteLibraryBackendError::conflict("the copy already holds Kitling's version")
        })
    }

    /// Use the harness's version: its content becomes the Library's, then each folder the copies
    /// hold it in is brought to what Kitling keeps there, as [`Self::sync_copies`] does.
    pub(super) fn use_harness_copy(
        &mut self,
        library: &LibraryId,
        mutation: &LibraryMutation,
        (resource_id, digest): (&ResourceId, &str),
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let OperationResult::Completed(mut taken) =
            self.execute_mutation(library, mutation, operation)?
        else {
            return Ok(OperationResult::Cancelled);
        };
        // The version is in the Library whatever happens here: a copy left differing keeps its
        // line, and the person can settle it there.
        match self.settle_copies_holding(library, resource_id, digest, operation) {
            Ok(Some(settled)) => taken.read_model = settled.read_model,
            Ok(None) => {}
            Err(error) => tracing::warn!(
                resource_id = %resource_id,
                %error,
                "could not settle a harness copy whose version the Library took"
            ),
        }
        Ok(OperationResult::Completed(taken))
    }

    fn settle_copies_holding(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        digest: &str,
        operation: &OperationContext,
    ) -> Result<Option<MutationExecution>, SqliteLibraryBackendError> {
        let step = operation.ledger_step();
        let OperationResult::Completed(detail) =
            self.read_reviewed_detail(library, resource_id, &step)?
        else {
            return Ok(None);
        };
        let Some(copy) = detail.taken_copies.iter().find(|copy| {
            copy.version
                .as_ref()
                .is_some_and(|version| version.digest == digest)
        }) else {
            return Ok(None);
        };
        Ok(
            match self.sync_copies(library, resource_id, &copy.target_ids, &step)? {
                OperationResult::Completed(settled) => Some(settled),
                OperationResult::Cancelled => None,
            },
        )
    }

    /// Records the person's own copy at `target_id` as the Library's new version.
    pub(super) fn take_harness_copy(
        &self,
        library: &LibraryId,
        resource_id: &ResourceId,
        (target_id, digest): (&str, &str),
        expected_head: &RevisionId,
        operation: &OperationContext,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let OperationResult::Completed(detail) =
            self.read_reviewed_detail(library, resource_id, operation)?
        else {
            return Err(SqliteLibraryBackendError::conflict(
                "the Library closed before the copy was read",
            ));
        };
        if detail.head_revision_id != *expected_head {
            return Err(SqliteLibraryBackendError::conflict(
                "the Library has a newer version than the one compared",
            ));
        }
        let changed =
            || SqliteLibraryBackendError::conflict("the copy changed since it was compared");
        let copy = detail
            .taken_copies
            .iter()
            .find(|copy| copy.target_ids.iter().any(|id| id == target_id))
            .ok_or_else(changed)?;
        let version = copy.version.as_ref().ok_or_else(changed)?;
        if version.digest != digest {
            return Err(changed());
        }
        if !version.can_use {
            return Err(SqliteLibraryBackendError::conflict(
                "the harness keeps it in another file format",
            ));
        }
        let resource = &detail.resource;
        let target = detail
            .targets
            .iter()
            .find(|target| target.id.as_str() == target_id)
            .ok_or_else(changed)?;
        let path = Path::new(&copy.path);
        let raw = read_readable_copy(path, resource)?;
        if harnesses::fingerprint::bundle_fingerprint(&raw.manifest(resource)) != digest {
            return Err(changed());
        }
        let files = self
            .library_form_of_copy(resource, target, &raw.files, raw.single_file)
            .ok_or_else(|| {
                SqliteLibraryBackendError::conflict(
                    "the copy can't be compared with the Library's version",
                )
            })?;
        let sources = matching_sources(resource, path);
        let origin = sources
            .first()
            .cloned()
            .unwrap_or_else(|| target_copy_origin(path, target, resource, &files.copy_digest));
        self.use_copy_as_head(resource, files, (&origin, CopyOrigin::EditedInHarness))?;
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::AfterSave);
        let head = self.current_resource(resource_id)?;
        self.record_sources_holding(&head, digest)?;
        self.committed_resource_outcome(&head)
    }

    /// Every tracked copy that holds `digest` now has the bytes read there as its baseline: what
    /// it holds is in the Library.
    fn record_sources_holding(
        &self,
        resource: &Resource,
        digest: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        let mut settled = Vec::<&str>::new();
        for source in &resource.sources {
            if source.status == SourceStatus::Missing
                || settled.contains(&source.real_path.as_str())
            {
                continue;
            }
            settled.push(&source.real_path);
            let path = Path::new(&source.real_path);
            let Ok(raw) = read_raw_copy(path) else {
                continue;
            };
            if harnesses::fingerprint::bundle_fingerprint(&raw.manifest(resource)) != digest {
                continue;
            }
            let copy_digest = raw.into_copy_files(resource).copy_digest;
            self.record_sources_taken_over(
                &resource.id,
                resource.bundle_digest.as_str(),
                &matching_sources(resource, path),
                &copy_digest,
            )?;
        }
        Ok(())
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
            if taken.delivered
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
            let is_kitlings = self.is_a_rendering(&resource, first, &raw.manifest(&resource));
            let files = raw.into_copy_files(&resource);
            let origin = target_copy_origin(&artifact_root, first, &resource, &files.copy_digest);
            if !is_kitlings {
                self.save_copy_version(resource_id, &head, &origin, first.harness, files)?;
            }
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
            let installations =
                self.with_index_store(|store| store.installations_for_resource(resource_id))?;
            self.record_before_take_over(source, &installations)?;
            #[cfg(test)]
            self.run_copy_sync_hook(CopySyncHookPoint::OriginalRecorded);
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
            self.record_taken_over(source)?;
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
        #[cfg(test)]
        self.run_copy_sync_hook(CopySyncHookPoint::BeforePlan);
        let plan = match self.plain_install_plan(resource_id, resource.kind, first, &precondition) {
            Ok(plan) => {
                #[cfg(test)]
                self.run_copy_sync_hook(CopySyncHookPoint::AfterPlan);
                let raw = read_verified_copy(Path::new(&source.real_path), &plan, &resource)?;
                // Bytes Kitling wrote hold nothing of the person's to keep.
                let is_kitlings = self.is_a_rendering(&resource, first, &raw.manifest(&resource));
                let files = raw.into_copy_files(&resource);
                let copy_digest = files.copy_digest.clone();
                if !is_kitlings {
                    self.save_copy_version(resource_id, &head, source, source.harness, files)?;
                }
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
                let is_kitlings = self.is_a_rendering(&resource, first, &raw.manifest(&resource));
                let files = raw.into_copy_files(&resource);
                let copy_digest = files.copy_digest.clone();
                if !is_kitlings {
                    self.save_copy_version(resource_id, &head, source, source.harness, files)?;
                }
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

    /// Writes the head in Kitling's own form over `source`'s copy, whose edit was just taken in as
    /// that head, so its next edit is told from what Kitling writes there. A copy that changed
    /// since is left for the next observation.
    pub(super) fn write_head_over_adopted(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        source: &NativeSourceRef,
        snapshot: &LibrarySnapshot,
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        let (resource, _, precondition) = self.current_with_precondition(resource_id)?;
        let Some(target) = snapshot.targets.iter().find(|target| {
            target.harness == source.harness
                && target.scope == source.scope
                && target.project_id == source.project_id
        }) else {
            return Ok(());
        };
        let taken = resource
            .sources
            .iter()
            .find(|current| current.id == source.id)
            .map(|current| current.adopted_digest.clone());
        let plan = self.plain_install_plan(resource_id, resource.kind, target, &precondition)?;
        let files = read_verified_copy(Path::new(&source.real_path), &plan, &resource)?
            .into_copy_files(&resource);
        if taken.as_deref() != Some(files.copy_digest.as_str()) {
            return Ok(());
        }
        self.apply_planned_install(library, &resource, plan, operation)?;
        Ok(())
    }

    /// Records that `link`, which leads to the copy the head was just taken from, holds the head.
    /// Writes the link alone, never what it leads to; anything else found there stays.
    pub(super) fn record_link_to_head(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        link: &InstallationReceipt,
        snapshot: &LibrarySnapshot,
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        let target = crate::target_of(&snapshot.targets, link).ok_or_else(|| {
            SqliteLibraryBackendError::conflict("the AI harness is no longer available")
        })?;
        let (resource, _, precondition) = self.current_with_precondition(resource_id)?;
        let plan = self.plain_install_plan(resource_id, resource.kind, target, &precondition)?;
        if plan.plan.linked_alias.is_none() || plan.replaces_unverified_files() {
            return Err(SqliteLibraryBackendError::conflict(
                "the link to the copy changed since its edit was taken in",
            ));
        }
        self.apply_planned_install(library, &resource, plan, operation)?;
        Ok(())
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

    pub(super) fn save_copy_version(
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

fn name_taken(other: &OtherResource) -> SqliteLibraryBackendError {
    SqliteLibraryBackendError::conflict(format!(
        "the {} “{}” already uses this name there",
        other.kind.wire_value(),
        other.name
    ))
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
