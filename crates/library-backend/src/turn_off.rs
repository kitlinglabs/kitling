//! Turn off: once the Resources are recorded off, every copy Kitling wrote of each leaves its
//! harness folder, each journaled as its own availability removal.
//!
//! The copies go in runs ([`MAX_REMOVALS_PER_RUN`] at most) that keep a lone removal's
//! durability order for each copy (intent, durable rename, unlinks, publication) with one flush
//! per folder and one publication per run. Recovery reads each removal as a lone one. A Resource's
//! linked aliases are unlinked before its own copies move: the copy each points at is shared until
//! the link is gone, so a link that stays keeps its copy.

use std::collections::{HashMap, HashSet};

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::identifiers::{ResourceId, RevisionId};
use domain::installation::{HarnessTarget, InstallationReceipt};
use domain::library::Project;
use domain::resource::{Resource, SourceStatus};
use engine::applications::{MutationExecution, OperationResult};
use engine::ids::LibraryId;
use engine::insights::deletion::{AvailabilityRemovalPlan, DeletionArtifactState};
use engine::mutations::{CopyLeft, CopyLeftReason, LibraryMutation, MutationOutcome};
use engine::operation::OperationContext;
use engine::ports::HarnessTargetGateway as _;
use harnesses::filesystem::QuarantinedArtifact;
use storage::LibraryError;

const MAX_REMOVALS_PER_RUN: usize = 64;
const _: () = assert!(MAX_REMOVALS_PER_RUN < storage::library_store::MAX_HISTORY_ROWS);

struct OffRemoval {
    resource_name: String,
    receipt: InstallationReceipt,
    target: HarnessTarget,
    plan: AvailabilityRemovalPlan,
}

/// An Off Resource's copies as its turn in a run finds them.
struct OffResource {
    resource: Resource,
    head: RevisionId,
    projects: Vec<Project>,
    targets: Vec<HarnessTarget>,
    installations: Vec<InstallationReceipt>,
}

#[derive(Default)]
struct RemovalRun {
    /// Links, already gone from their folders for good.
    unlinked: Vec<(OperationContext, OffRemoval)>,
    /// Copies moved aside, not flushed yet.
    aside: Vec<((OperationContext, OffRemoval), QuarantinedArtifact)>,
}

impl RemovalRun {
    const fn is_full(&self) -> bool {
        self.unlinked.len() + self.aside.len() >= MAX_REMOVALS_PER_RUN
    }
}

impl SqliteLibraryBackend {
    pub(super) fn turn_off(
        &mut self,
        library: &LibraryId,
        mutation: &LibraryMutation,
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let _span = tracing::info_span!(
            "library.turn_off",
            library_id = %library,
            generation = operation.generation().get(),
        )
        .entered();
        let mut outcome = match self.commit_step(mutation, operation)? {
            OperationResult::Completed(outcome) => outcome,
            OperationResult::Cancelled => return Ok(OperationResult::Cancelled),
        };
        if let MutationOutcome::TurnedOff { turned_off, .. } = &mut outcome {
            let resource_ids = turned_off
                .iter()
                .map(|resource| resource.resource_id.clone())
                .collect::<Vec<_>>();
            let removed = self.remove_copies_of_off(&resource_ids, operation)?;
            for resource in turned_off.iter_mut() {
                resource.removed = removed.get(&resource.resource_id).copied().unwrap_or(0);
                resource.left = self.copies_left(&resource.resource_id)?;
            }
            let (resources, projects) = self.with_index_store(|store| {
                let resources = resource_ids
                    .iter()
                    .filter_map(|id| store.resource_metadata(id.as_str()).transpose())
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((resources, store.projects()?))
            })?;
            let loads = self.plugin_loads(&resources.iter().collect::<Vec<_>>(), &projects);
            for (resource, loads) in resources.iter().zip(loads) {
                if let Some(turned) = turned_off
                    .iter_mut()
                    .find(|turned| turned.resource_id == resource.id)
                {
                    turned.plugin_loads = loads;
                }
            }
        }
        Ok(OperationResult::Completed(MutationExecution {
            read_model: self.committed_read_model(library, operation)?,
            outcome,
        }))
    }

    fn remove_copies_of_off(
        &self,
        resource_ids: &[ResourceId],
        operation: &OperationContext,
    ) -> Result<HashMap<ResourceId, usize>, SqliteLibraryBackendError> {
        let mut removed = HashMap::new();
        let mut resources = resource_ids.iter().peekable();
        let mut tried = HashSet::new();
        while resources.peek().is_some() && !operation.is_cancelled() {
            for resource_id in self.remove_copies_in_run(&mut resources, &mut tried, operation)? {
                *removed.entry(resource_id).or_default() += 1;
            }
        }
        let footprints = removed
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(resource_id, _)| resource_id.clone())
            .collect::<HashSet<_>>();
        if let Err(error) = self.refresh_current_token_footprints(Some(&footprints)) {
            tracing::warn!(error = %error, "current Resource token footprints could not be refreshed");
        }
        Ok(removed)
    }

    /// Moves leftover on-disk harness copies (user copies and modified copies) of turned-off
    /// Resources to the Trash while keeping each Resource Off in the Library.
    pub(super) fn trash_off_copies(
        &self,
        resource_ids: &[ResourceId],
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        if !self.trash.is_available() {
            return Err(SqliteLibraryBackendError::invalid(
                "there is no Trash to move copies to on this system".to_owned(),
            ));
        }
        let mut session = storage::authoring::LibraryWriteSession::acquire(&self.data_root)?;
        let mut trashed = Vec::new();
        let mut refused = Vec::new();
        let mut trashed_paths: Vec<(String, Vec<String>)> = Vec::new();

        for resource_id in resource_ids {
            // Nothing of a Resource that can't be read moved: it is refused on its own, so what
            // moved before it is still recorded.
            let (gone, result) =
                self.trash_copies_of_off_locked(resource_id)
                    .unwrap_or_else(|error| {
                        (
                            Vec::new(),
                            Err(format!("Couldn’t move copy to Trash: {error}")),
                        )
                    });
            if !gone.is_empty() {
                trashed_paths.push((resource_id.as_str().to_owned(), gone));
            }
            match result {
                Ok(()) => trashed.push(resource_id.clone()),
                Err(reason) => refused.push(engine::mutations::RefusedResource {
                    resource_id: resource_id.clone(),
                    reason,
                }),
            }
        }

        if !trashed_paths.is_empty() {
            let borrowed = trashed_paths
                .iter()
                .map(|(id, paths)| (id.as_str(), paths.as_slice()))
                .collect::<Vec<_>>();
            session.record_copies_trashed(&borrowed)?;
            let footprints = trashed.iter().cloned().collect::<HashSet<_>>();
            if !footprints.is_empty()
                && let Err(error) = self.refresh_current_token_footprints(Some(&footprints))
            {
                tracing::warn!(
                    error = %error,
                    "current Resource token footprints could not be refreshed after trashing off copies"
                );
            }
        }

        Ok(MutationOutcome::OffCopiesTrashed { trashed, refused })
    }

    /// Moves every copy of the Off `resource_id` to the Trash, reviewed as a deletion's are: a
    /// link to files outside the folders Kitling may remove from leaves alone, and one copy that
    /// can't be moved safely keeps them all. Returns the recorded paths whose copy is gone, also
    /// after a move that failed part way, and why it stopped. An error means nothing moved.
    fn trash_copies_of_off_locked(
        &self,
        resource_id: &ResourceId,
    ) -> Result<(Vec<String>, Result<(), String>), SqliteLibraryBackendError> {
        let (is_off, known) = self.with_index_store(|store| {
            Ok((
                store.is_off(resource_id.as_str())?,
                store.resource_metadata(resource_id.as_str())?.is_some(),
            ))
        })?;
        if !is_off {
            let reason = "This Resource is not turned off.".to_owned();
            return Ok((Vec::new(), Err(reason)));
        }
        if !known {
            let reason = "This Resource is no longer in the Library.".to_owned();
            return Ok((Vec::new(), Err(reason)));
        }
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata(resource_id)?;
        let sources = resource
            .sources
            .iter()
            .filter(|source| source.status != SourceStatus::Missing)
            .collect::<Vec<_>>();
        if sources.is_empty() && installations.is_empty() {
            let reason = "No harness copy on disk to move to Trash.".to_owned();
            return Ok((Vec::new(), Err(reason)));
        }
        let Some(head) = self.with_index_store(|store| store.resource_head(resource_id))? else {
            let reason = "This Resource is no longer in the Library.".to_owned();
            return Ok((Vec::new(), Err(reason)));
        };
        let mut plan = self.resource_deletion_plan(
            &resource,
            head.revision_id,
            &projects,
            &targets,
            &installations,
        );
        plan.confirm_changed_copies();
        if let Some(blocked) = plan
            .artifacts
            .iter()
            .chain(&plan.linked_aliases)
            .find(|artifact| artifact.state == DeletionArtifactState::Blocked)
        {
            let reason = format!(
                "Kitling can’t move the copy at {} safely, so nothing was moved.",
                blocked.display_path
            );
            return Ok((Vec::new(), Err(reason)));
        }
        let result = self
            .prepare_resource_deletion_locked(&plan)
            .and_then(|prepared| self.trash_prepared_natives(&prepared))
            .map_err(|error| format!("Couldn’t move copy to Trash: {error}"));
        let is_gone = |path: &str| std::fs::symlink_metadata(path).is_err();
        let gone = sources
            .iter()
            .filter(|source| is_gone(&source.logical_path) || is_gone(&source.real_path))
            .map(|source| source.real_path.clone())
            .chain(
                installations
                    .iter()
                    .filter(|receipt| is_gone(&receipt.artifact_root))
                    .map(|receipt| receipt.artifact_root.clone()),
            )
            .collect();
        Ok((gone, result))
    }

    /// A Resource whose copies don't all fit stays in `resources` for the next run. `tried`
    /// names every receipt a run already took, so a copy that could not go is not taken again.
    /// Returns the Resource of each copy that went.
    fn remove_copies_in_run<'a>(
        &self,
        resources: &mut std::iter::Peekable<impl Iterator<Item = &'a ResourceId>>,
        tried: &mut HashSet<String>,
        operation: &OperationContext,
    ) -> Result<Vec<ResourceId>, SqliteLibraryBackendError> {
        let _admission = self.acquire_admission()?;
        let _session = storage::authoring::LibraryWriteSession::acquire(&self.data_root)?;
        let mut run = RemovalRun::default();
        while let Some(resource_id) = resources.peek() {
            if run.is_full() || operation.is_cancelled() {
                break;
            }
            match self.off_resource_locked(resource_id) {
                Ok(Some(off)) => {
                    if !self.take_copies_of_off(off, tried, &mut run, operation) {
                        break;
                    }
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    %error,
                    resource_id = %resource_id,
                    "the copies of a Resource turned off could not be reviewed; they stay"
                ),
            }
            resources.next();
        }
        Ok(self.finish_removal_run(run, operation))
    }

    /// `None` when Kitling wrote no copy of it.
    fn off_resource_locked(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<OffResource>, SqliteLibraryBackendError> {
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata_locked(resource_id)?;
        if installations.is_empty() {
            return Ok(None);
        }
        let head =
            self.with_authoritative_index_store_locked(|store| store.resource_head(resource_id))?;
        Ok(head.map(|head| OffResource {
            resource,
            head: head.revision_id,
            projects,
            targets,
            installations,
        }))
    }

    /// Unlinks the links of `off`, then moves its own copies aside. Returns whether they all fit
    /// in `run`.
    fn take_copies_of_off(
        &self,
        mut off: OffResource,
        tried: &mut HashSet<String>,
        run: &mut RemovalRun,
        operation: &OperationContext,
    ) -> bool {
        for link in self.off_removals(&off, tried, |receipt| receipt.linked_alias.is_some()) {
            if run.is_full() {
                return false;
            }
            tried.insert(link.receipt.id.to_string());
            let unlinked = self.start_removal(&link, operation, || {
                Ok(self
                    .harness_target_gateway
                    .remove(&link.target, &link.receipt)?)
            });
            if let Some((step, _)) = unlinked {
                // The copy it pointed at is no longer shared with it.
                off.installations
                    .retain(|receipt| receipt.id != link.receipt.id);
                run.unlinked.push((step, link));
            }
        }
        for removal in self.off_removals(&off, tried, |receipt| receipt.linked_alias.is_none()) {
            if run.is_full() {
                return false;
            }
            tried.insert(removal.receipt.id.to_string());
            let aside = self.start_removal(&removal, operation, || {
                Ok(harnesses::workflow::quarantine_installation(
                    &removal.target,
                    &removal.receipt,
                )?)
            });
            if let Some((step, quarantined)) = aside {
                let quarantined = quarantined.unwrap_or_else(QuarantinedArtifact::absent);
                run.aside.push(((step, removal), quarantined));
            }
        }
        true
    }

    /// The `wanted` copies of `off` a run removes, reviewed under its write session: each receipt
    /// not `tried` yet that alone accounts for its copy, whose copy is still what Kitling wrote,
    /// or already gone.
    fn off_removals(
        &self,
        off: &OffResource,
        tried: &HashSet<String>,
        wanted: impl Fn(&InstallationReceipt) -> bool,
    ) -> Vec<OffRemoval> {
        let receipts = off
            .installations
            .iter()
            .filter(|receipt| wanted(receipt) && !tried.contains(&receipt.id.to_string()))
            .collect::<Vec<_>>();
        if receipts.is_empty() {
            return Vec::new();
        }
        let plan = self.resource_deletion_plan(
            &off.resource,
            off.head.clone(),
            &off.projects,
            &off.targets,
            &off.installations,
        );
        receipts
            .into_iter()
            .filter_map(|receipt| {
                let plan = plan
                    .receipt_removal(&receipt.id)
                    .filter(AvailabilityRemovalPlan::is_executable)?;
                let target = crate::target_of(&off.targets, receipt)?.clone();
                Some(OffRemoval {
                    resource_name: off.resource.name.clone(),
                    receipt: receipt.clone(),
                    target,
                    plan,
                })
            })
            .collect()
    }

    /// Journals `removal` and takes its copy with `take`, unless the copy is already gone. `None`
    /// when it can't start; its operation then ends failed, or needs recovery once its copy may
    /// have been touched.
    fn start_removal<T>(
        &self,
        removal: &OffRemoval,
        operation: &OperationContext,
        take: impl FnOnce() -> Result<T, SqliteLibraryBackendError>,
    ) -> Option<(OperationContext, Option<T>)> {
        let step = operation.ledger_step();
        let mutation = LibraryMutation::RemoveAvailability {
            plan: Box::new(removal.plan.clone()),
        };
        let (kind, details) = match super::mutations::mutation_ledger_details(&mutation) {
            Ok(ledger) => ledger,
            Err(error) => {
                tracing::warn!(%error, "a copy of a Resource turned off could not be journaled; it stays");
                return None;
            }
        };
        let started = self
            .begin_admitted_operation_locked(&step, kind, &details)
            .and_then(|()| self.checkpoint_external_effect(&step))
            .and_then(|()| {
                (removal.plan.artifact.state == DeletionArtifactState::Clean)
                    .then(take)
                    .transpose()
            });
        match started {
            Ok(taken) => Some((step, taken)),
            Err(error) => {
                self.fail_removal(&step, &error);
                None
            }
        }
    }

    /// Returns the Resource of each copy that went.
    fn finish_removal_run(&self, run: RemovalRun, operation: &OperationContext) -> Vec<ResourceId> {
        let mut gone = run.unlinked;
        gone.extend(self.remove_copies_aside(run.aside));
        if gone.is_empty() {
            return Vec::new();
        }
        let written = gone
            .iter()
            .map(|(_, removal)| std::path::PathBuf::from(&removal.receipt.artifact_root))
            .collect::<Vec<_>>();
        self.own_harness_writes
            .record(written, std::time::Instant::now());
        #[cfg(test)]
        if let Err(error) = self.maybe_inject_failure(super::FailurePoint::NativeArtifactRemoved) {
            for (step, _) in &gone {
                self.fail_removal(step, &error);
            }
            return Vec::new();
        }
        if let Err(error) = self.publish_removal_run(&gone, operation) {
            let message = error.to_string();
            tracing::warn!(%error, "the copies a Turn off removed could not be recorded");
            for (step, _) in &gone {
                self.require_operation_recovery(step, &message);
            }
            return Vec::new();
        }
        #[cfg(test)]
        if let Err(error) = self.maybe_inject_failure(super::FailurePoint::RunPublished) {
            for (step, _) in &gone {
                self.fail_removal(step, &error);
            }
            return Vec::new();
        }
        gone.into_iter()
            .filter_map(|(step, removal)| {
                let recorded = self
                    .record_deletion_metadata(&step, Ok::<(), SqliteLibraryBackendError>(()))
                    .and_then(|()| self.complete_operation(&step));
                match recorded {
                    Ok(()) => Some(removal.plan.resource_id),
                    Err(error) => {
                        self.fail_removal(&step, &error);
                        None
                    }
                }
            })
            .collect()
    }

    /// Flushes each folder once, then deletes each copy moved aside. Returns the removals whose
    /// copy went.
    fn remove_copies_aside(
        &self,
        aside: Vec<((OperationContext, OffRemoval), QuarantinedArtifact)>,
    ) -> Vec<(OperationContext, OffRemoval)> {
        let (removals, quarantined): (Vec<_>, Vec<_>) = aside.into_iter().unzip();
        let flushed = match harnesses::filesystem::flush_quarantines(quarantined) {
            Ok(flushed) => flushed,
            Err(failed) => {
                let error = SqliteLibraryBackendError::from(failed.error);
                for artifact in failed.artifacts {
                    if let Err(error) = artifact.restore() {
                        tracing::warn!(%error, "a quarantined copy could not be put back");
                    }
                }
                for (step, _) in &removals {
                    self.fail_removal(step, &error);
                }
                return Vec::new();
            }
        };
        let mut gone = Vec::with_capacity(removals.len());
        for ((step, removal), flushed) in removals.into_iter().zip(flushed) {
            let removed = harnesses::workflow::remove_quarantined_installation(
                &removal.target,
                &removal.receipt,
                flushed,
            );
            match removed {
                Ok(()) => gone.push((step, removal)),
                Err(error) => self.fail_removal(&step, &error.into()),
            }
        }
        gone
    }

    fn publish_removal_run(
        &self,
        gone: &[(OperationContext, OffRemoval)],
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        if gone.is_empty() {
            return Ok(());
        }
        self.with_authoritative_index_store_locked(|store| {
            let mut snapshot = store.authoritative_metadata_snapshot()?;
            for (step, removal) in gone {
                let resource = snapshot
                    .resources
                    .iter()
                    .find(|resource| resource.id == removal.plan.resource_id.as_str())
                    .ok_or_else(|| {
                        LibraryError::Invalid("availability Resource is missing".to_owned())
                    })?;
                if removal
                    .plan
                    .precondition
                    .bundle_digest()
                    .is_none_or(|expected| *expected != resource.bundle_digest)
                {
                    return Err(LibraryError::Conflict(
                        "resource changed while availability was being removed".to_owned(),
                    ));
                }
                let index = snapshot
                    .installation_receipts
                    .iter()
                    .position(|receipt| receipt.id == removal.receipt.id)
                    .ok_or_else(|| {
                        LibraryError::Invalid(format!(
                            "installation receipt {} disappeared during removal",
                            removal.receipt.id
                        ))
                    })?;
                if !snapshot.installation_receipts[index].receipt_matches(&removal.receipt) {
                    return Err(LibraryError::Conflict(format!(
                        "installation receipt {} changed during removal",
                        removal.receipt.id
                    )));
                }
                snapshot.installation_receipts.remove(index);
                snapshot.history.insert(
                    0,
                    super::deletion::availability_removal_history(
                        step,
                        &removal.plan,
                        &removal.resource_name,
                        Some(&removal.receipt.target_id),
                    ),
                );
            }
            store.publish_authoritative_receipts(
                &snapshot,
                &format!("availability-removals-{}", operation.ledger_id()),
            )
        })
    }

    fn fail_removal(&self, step: &OperationContext, error: &SqliteLibraryBackendError) {
        tracing::warn!(
            %error,
            "a copy of a Resource turned off could not be removed; it stays"
        );
        self.fail_operation_ledger(step.ledger_id(), &error.to_string());
    }

    fn copies_left(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Vec<CopyLeft>, SqliteLibraryBackendError> {
        let (resource, installations) = self.with_index_store(|store| {
            Ok((
                store.resource_metadata(resource_id.as_str())?,
                store.installations_for_resource(resource_id.as_str())?,
            ))
        })?;
        let mut left = Vec::new();
        let copies = installations
            .iter()
            .map(|receipt| CopyLeft {
                harness: receipt.harness,
                reason: CopyLeftReason::Changed,
            })
            .chain(
                resource
                    .iter()
                    .flat_map(|resource| &resource.sources)
                    .filter(|source| source.status != SourceStatus::Missing)
                    .map(|source| CopyLeft {
                        harness: source.harness,
                        reason: CopyLeftReason::Own,
                    }),
            );
        for copy in copies {
            if !left.contains(&copy) {
                left.push(copy);
            }
        }
        Ok(left)
    }
}
