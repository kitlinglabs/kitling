//! Turn off (docs/library-control-plan.md, Phase 2): once the Resources are recorded off, all
//! in one step, every copy Kitling wrote of each leaves its harness folder through the
//! receipt-checked removal `RemoveAvailability` uses, each journaled as its own availability
//! removal. A copy changed in the harness, one Kitling cannot check, and the user's own copy
//! stay, and the outcome names them. Automatic delivery skips an Off Resource, so nothing
//! writes them back. The status is read once, after the last removal.

use std::collections::HashSet;

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::identifiers::ResourceId;
use domain::resource::SourceStatus;
use engine::applications::{MutationExecution, OperationResult};
use engine::ids::LibraryId;
use engine::insights::deletion::AvailabilityRemovalPlan;
use engine::mutations::{CopyLeft, CopyLeftReason, LibraryMutation, MutationOutcome};
use engine::operation::OperationContext;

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
            for resource in turned_off {
                resource.removed = self.remove_copies_of_off(&resource.resource_id, operation)?;
                resource.left = self.copies_left(&resource.resource_id)?;
            }
        }
        Ok(OperationResult::Completed(MutationExecution {
            read_model: self.committed_read_model(library, operation)?,
            outcome,
        }))
    }

    /// Removes the copies Kitling wrote of the Off `resource_id`, linked aliases before the
    /// copies they point at, and returns how many went. A removal that fails leaves its copy
    /// where it is, reported with the rest; Off itself stands.
    fn remove_copies_of_off(
        &self,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<usize, SqliteLibraryBackendError> {
        let mut removed = 0;
        let mut tried = HashSet::new();
        while let Some((receipt_id, removal)) = self.next_off_removal(resource_id, &tried)? {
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

    /// The next copy Kitling wrote that its receipt alone accounts for and that is still what
    /// Kitling wrote, as a reviewed removal, skipping receipts already `tried`. A linked alias
    /// comes first: the copy it points at is shared with it until the link is gone.
    fn next_off_removal(
        &self,
        resource_id: &ResourceId,
        tried: &HashSet<String>,
    ) -> Result<Option<(String, AvailabilityRemovalPlan)>, SqliteLibraryBackendError> {
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata(resource_id)?;
        let mut candidates = installations
            .iter()
            .filter(|receipt| !tried.contains(&receipt.id.to_string()))
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Ok(None);
        }
        candidates.sort_by_key(|receipt| receipt.linked_alias.is_none());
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
