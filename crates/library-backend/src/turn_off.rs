//! Turn off (docs/library-control-plan.md, Phase 2): once the Resource is recorded off, every
//! copy Kitling wrote leaves its harness folder through the receipt-checked removal
//! `RemoveAvailability` uses, each journaled as its own availability removal. A copy changed in
//! the harness, one Kitling cannot check, and the user's own copy stay, and the outcome names
//! them. Automatic delivery skips an Off Resource, so nothing writes them back.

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
    /// Removes the copies Kitling wrote of the Off `resource_id`, linked aliases before the
    /// copies they point at, and reports what stayed in `execution`'s outcome. A removal that
    /// fails leaves its copy where it is, reported with the rest; Off itself stands.
    pub(super) fn remove_copies_of_off(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        mut execution: MutationExecution,
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let mut removed = 0;
        let mut tried = HashSet::new();
        while let Some((receipt_id, removal)) = self.next_off_removal(resource_id, &tried)? {
            tried.insert(receipt_id);
            let mutation = LibraryMutation::RemoveAvailability {
                plan: Box::new(removal),
            };
            match self.execute_mutation(library, &mutation, &operation.ledger_step()) {
                Ok(OperationResult::Completed(removal)) => {
                    removed += 1;
                    execution.read_model = removal.read_model;
                }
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
        execution.outcome = MutationOutcome::TurnedOff {
            resource_id: resource_id.clone(),
            removed,
            left: self.copies_left(resource_id)?,
        };
        Ok(OperationResult::Completed(execution))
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
