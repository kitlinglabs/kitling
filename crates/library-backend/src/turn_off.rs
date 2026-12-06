//! Turn off (docs/library-control-plan.md, Phase 2): once the Resources are recorded off, all
//! in one step, every copy Kitling wrote of each leaves its harness folder through the
//! receipt-checked removal `RemoveAvailability` uses, each journaled as its own availability
//! removal. A copy changed in the harness, one Kitling cannot check, and the user's own copy
//! stay, and the outcome names them. Automatic delivery skips an Off Resource, so nothing
//! writes them back. The status is read once, after the last removal.
//!
//! The copies go in runs ([`MAX_REMOVALS_PER_RUN`] at most), each under one write session:
//! every removal of a run is journaled and its copy checked and moved aside into a quarantine
//! name in its folder; each folder is then flushed once; each quarantined copy is checked again
//! and removed; and one publication records every receipt the run removed, with one history
//! entry per removal. That keeps a lone removal's durability order for each copy (its intent
//! recorded, then the rename durable, then the unlinks, then the publication) with one flush
//! per folder instead of one per copy, and one publication instead of one per copy: the
//! flushes a lone removal makes per copy are covered by its folder's one flush before anything
//! is unlinked or published. Recovery reads each removal as it reads a lone one: a crash
//! before the publication leaves each journaled at its external-effect checkpoint, with the
//! copy whole, quarantined, or gone; after it, each one's history entry proves its publication.
//! Linked aliases go first, one at a time as `RemoveAvailability`: the copy each points at is
//! shared with it until the link is gone.

use std::collections::{HashMap, HashSet};

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::identifiers::ResourceId;
use domain::installation::{HarnessTarget, InstallationReceipt};
use domain::resource::SourceStatus;
use engine::applications::{MutationExecution, OperationResult};
use engine::ids::LibraryId;
use engine::insights::deletion::{AvailabilityRemovalPlan, DeletionArtifactState};
use engine::mutations::{CopyLeft, CopyLeftReason, LibraryMutation, MutationOutcome};
use engine::operation::OperationContext;
use harnesses::filesystem::QuarantinedArtifact;
use storage::LibraryError;

/// The most copies one run removes and publishes. Each removal's history entry is its
/// evidence for recovery, so every entry of a run must still be in the bounded history
/// ([`storage::library_store::MAX_HISTORY_ROWS`]) when its removal's checkpoint is recorded.
const MAX_REMOVALS_PER_RUN: usize = 64;
const _: () = assert!(MAX_REMOVALS_PER_RUN < storage::library_store::MAX_HISTORY_ROWS);

/// A copy of an Off Resource a run removes: its receipt alone accounts for it, and the review
/// under the run's write session found it as Kitling wrote it (or already gone).
struct OffRemoval {
    resource_name: String,
    receipt: InstallationReceipt,
    target: HarnessTarget,
    plan: AvailabilityRemovalPlan,
}

/// A removal of a run past its external-effect checkpoint: its copy quarantined (as nothing for
/// a copy already gone) and waiting for its folder's flush.
struct StartedRemoval {
    step: OperationContext,
    removal: OffRemoval,
    quarantined: QuarantinedArtifact,
}

impl SqliteLibraryBackend {
    /// [`LibraryMutation::TurnOff`]: records every Resource it can turn off as off, then removes
    /// the copies Kitling wrote of each and reports, per Resource, what stayed.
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
            for resource in turned_off {
                resource.removed = removed.get(&resource.resource_id).copied().unwrap_or(0);
                resource.left = self.copies_left(&resource.resource_id)?;
            }
        }
        Ok(OperationResult::Completed(MutationExecution {
            read_model: self.committed_read_model(library, operation)?,
            outcome,
        }))
    }

    /// Removes the copies Kitling wrote of the Off `resource_ids`, linked aliases first, and
    /// returns how many went of each. A removal that fails leaves its copy where it is (or
    /// leaves its operation for recovery once its copy was touched), reported with the rest;
    /// Off itself stands.
    fn remove_copies_of_off(
        &self,
        resource_ids: &[ResourceId],
        operation: &OperationContext,
    ) -> Result<HashMap<ResourceId, usize>, SqliteLibraryBackendError> {
        let mut removed = HashMap::new();
        for resource_id in resource_ids {
            let aliases = self.remove_linked_aliases_of_off(resource_id, operation)?;
            *removed.entry(resource_id.clone()).or_default() += aliases;
        }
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

    /// Removes the linked aliases among the copies Kitling wrote of the Off `resource_id`, one
    /// `RemoveAvailability` each, and returns how many went.
    fn remove_linked_aliases_of_off(
        &self,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<usize, SqliteLibraryBackendError> {
        let mut removed = 0;
        let mut tried = HashSet::new();
        while let Some((receipt_id, removal)) = self.next_alias_removal(resource_id, &tried)? {
            tried.insert(receipt_id);
            let mutation = LibraryMutation::RemoveAvailability {
                plan: Box::new(removal),
            };
            match self.commit_step(&mutation, &operation.ledger_step()) {
                Ok(OperationResult::Completed(_)) => removed += 1,
                Ok(OperationResult::Cancelled) => break,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        resource_id = %resource_id,
                        "a copy of a Resource turned off could not be removed; it stays"
                    );
                }
            }
        }
        Ok(removed)
    }

    /// The next linked alias Kitling wrote of `resource_id` that its receipt alone accounts for
    /// and that is still what Kitling wrote, as a reviewed removal, skipping receipts already
    /// `tried`.
    fn next_alias_removal(
        &self,
        resource_id: &ResourceId,
        tried: &HashSet<String>,
    ) -> Result<Option<(String, AvailabilityRemovalPlan)>, SqliteLibraryBackendError> {
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata(resource_id)?;
        let candidates = installations
            .iter()
            .filter(|receipt| receipt.linked_alias.is_some())
            .filter(|receipt| !tried.contains(&receipt.id.to_string()))
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Ok(None);
        }
        let Some(head) = self.with_index_store(|store| store.resource_head(resource_id))? else {
            return Ok(None);
        };
        let plan = self.resource_deletion_plan(
            &resource,
            head.revision_id,
            &projects,
            &targets,
            &installations,
        );
        Ok(candidates.into_iter().find_map(|receipt| {
            let id = receipt.id.to_string();
            plan.receipt_removal(&id)
                .filter(AvailabilityRemovalPlan::is_executable)
                .map(|removal| (id, removal))
        }))
    }

    /// One run under one admission and write session: the copies of the Resources `resources`
    /// yields, until it holds [`MAX_REMOVALS_PER_RUN`] (a Resource whose copies don't all fit
    /// stays in `resources` for the next run), each journaled, checked and quarantined, then
    /// finished ([`Self::finish_removal_run`]). `tried` names every receipt a run already took,
    /// so a copy that could not go is not taken again. Returns the Resource of each copy that
    /// went.
    fn remove_copies_in_run<'a>(
        &self,
        resources: &mut std::iter::Peekable<impl Iterator<Item = &'a ResourceId>>,
        tried: &mut HashSet<String>,
        operation: &OperationContext,
    ) -> Result<Vec<ResourceId>, SqliteLibraryBackendError> {
        let _admission = self.acquire_admission()?;
        let _session = storage::authoring::LibraryWriteSession::acquire(&self.data_root)?;
        let mut run = Vec::new();
        while let Some(resource_id) = resources.peek() {
            if operation.is_cancelled() {
                break;
            }
            let removals = match self.off_removals_locked(resource_id, tried) {
                Ok(removals) => removals,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        resource_id = %resource_id,
                        "the copies of a Resource turned off could not be reviewed; they stay"
                    );
                    Vec::new()
                }
            };
            let room = MAX_REMOVALS_PER_RUN - run.len();
            let fits = removals.len() <= room;
            for removal in removals.into_iter().take(room) {
                tried.insert(removal.receipt.id.to_string());
                if let Some(started) = self.start_removal(removal, operation) {
                    run.push(started);
                }
            }
            if !fits {
                break;
            }
            resources.next();
            if run.len() == MAX_REMOVALS_PER_RUN {
                break;
            }
        }
        Ok(self.finish_removal_run(run, operation))
    }

    /// The copies of the Off `resource_id` a run removes, reviewed under its write session:
    /// each receipt not `tried` yet that alone accounts for its copy (never a linked alias:
    /// those went first) and whose copy is still what Kitling wrote, or already gone.
    fn off_removals_locked(
        &self,
        resource_id: &ResourceId,
        tried: &HashSet<String>,
    ) -> Result<Vec<OffRemoval>, SqliteLibraryBackendError> {
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata_locked(resource_id)?;
        if installations.iter().all(|receipt| {
            receipt.linked_alias.is_some() || tried.contains(&receipt.id.to_string())
        }) {
            return Ok(Vec::new());
        }
        let Some(head) =
            self.with_authoritative_index_store_locked(|store| store.resource_head(resource_id))?
        else {
            return Ok(Vec::new());
        };
        let plan = self.resource_deletion_plan(
            &resource,
            head.revision_id,
            &projects,
            &targets,
            &installations,
        );
        Ok(installations
            .iter()
            .filter(|receipt| receipt.linked_alias.is_none())
            .filter(|receipt| !tried.contains(&receipt.id.to_string()))
            .filter_map(|receipt| {
                let plan = plan
                    .receipt_removal(&receipt.id)
                    .filter(AvailabilityRemovalPlan::is_executable)?;
                let target = targets
                    .iter()
                    .find(|target| target.id == receipt.target_id)?
                    .clone();
                Some(OffRemoval {
                    resource_name: resource.name.clone(),
                    receipt: receipt.clone(),
                    target,
                    plan,
                })
            })
            .collect())
    }

    /// Journals `removal` as its own `RemoveAvailability` operation, records its external-effect
    /// checkpoint, and moves its copy aside (a copy already gone has nothing to move). `None`
    /// when it can't start; its operation then ends failed, or needs recovery once its copy may
    /// have been touched.
    fn start_removal(
        &self,
        removal: OffRemoval,
        operation: &OperationContext,
    ) -> Option<StartedRemoval> {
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
                if removal.plan.artifact.state == DeletionArtifactState::Clean {
                    Ok(harnesses::workflow::quarantine_installation(
                        &removal.target,
                        &removal.receipt,
                    )?)
                } else {
                    Ok(QuarantinedArtifact::absent())
                }
            });
        match started {
            Ok(quarantined) => Some(StartedRemoval {
                step,
                removal,
                quarantined,
            }),
            Err(error) => {
                self.fail_removal(&step, &error);
                None
            }
        }
    }

    /// Finishes a run: each folder flushed once, each quarantined copy checked again and
    /// removed, then one publication of every receipt whose copy went (one history entry per
    /// removal), and each removal recorded complete. Returns the Resource of each copy that went.
    fn finish_removal_run(
        &self,
        run: Vec<StartedRemoval>,
        operation: &OperationContext,
    ) -> Vec<ResourceId> {
        if run.is_empty() {
            return Vec::new();
        }
        let (removals, quarantined): (Vec<_>, Vec<_>) = run
            .into_iter()
            .map(|started| ((started.step, started.removal), started.quarantined))
            .unzip();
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

    /// The one publication of a run: every receipt in `gone` leaves the Library, each with its
    /// removal's history entry, the Resources as they are. Checked as a lone removal's
    /// publication is: each Resource still at the reviewed version and each receipt unchanged.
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

    /// Records that the run removal `step` failed with `error`: failed outright before its
    /// copy was touched, for recovery after.
    fn fail_removal(&self, step: &OperationContext, error: &SqliteLibraryBackendError) {
        tracing::warn!(
            %error,
            "a copy of a Resource turned off could not be removed; it stays"
        );
        self.fail_operation_ledger(step.ledger_id(), &error.to_string());
    }

    /// The copies of `resource_id` still in harness folders: a receipt Turn off could not remove
    /// (changed in the harness, or out of reach), and each present copy of the user's own.
    fn copies_left(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Vec<CopyLeft>, SqliteLibraryBackendError> {
        let (resource, _, _, installations) = self.load_resource_deletion_metadata(resource_id)?;
        let mut left = Vec::new();
        let copies = installations
            .iter()
            .map(|receipt| CopyLeft {
                harness: receipt.harness,
                reason: CopyLeftReason::Changed,
            })
            .chain(
                resource
                    .sources
                    .iter()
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
