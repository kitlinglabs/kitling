//! Serialized writes: Resource draft persistence and typed Library mutations.

use super::created_delivery::deliver_created_resource;
use super::harness_reconciliation::reconciliation_for_mutation;
use super::reads::execute_current;
use super::{
    ExecutionOutcome, LaneRuntime, OneShotResponse, answer, content, deliver_response,
    log_rejected_admission,
};
use crate::errors::CommandFailure;
use crate::outcomes::{
    CreatedResourceDelivery, LibraryMutationError, LibraryMutationUpdate, MutationAnswer,
};
use crate::reconciliation_request::HarnessReconciliationRequest;
use crate::scheduling::{LibraryScheduler, MutationRequest, ResourceMutationId};
use async_channel::Sender;
use domain::{
    draft::{ResourceDraft, ResourceDraftWriteOutcome},
    identifiers::DraftId,
};
use engine::{
    commands::{CommandResult, LibraryCommand},
    coordinator::LibraryCoordinator,
    errors::{AdmissionError, CoordinatorError},
    library_runtime::{ResourceDraftWriteRequest, SerializedLibraryWrite},
    mutations::{LibraryMutation, MutationOutcome},
    operation::Actor,
    read_models::LibraryStatusReadModel,
    responder::Responder,
};
use library_backend::{SqliteLibraryBackend, SqliteLibraryBackendError};

// Boxing the mutation would add an allocation per write; the outcome is moved once per job.
#[allow(clippy::large_enum_variant)]
pub enum WriteOutcome {
    /// A Resource draft persist or clear answering its one-shot channel.
    Response(OneShotResponse),
    /// A Library mutation submitted through the serialized lane.
    Mutation {
        result_sender: Sender<LibraryMutationUpdate>,
        update: LibraryMutationUpdate,
        journal_id: Option<ResourceMutationId>,
        /// Create-time delivery already reconciled this Resource's Harnesses.
        inline_delivery: bool,
    },
    /// A Library mutation submitted as an engine command by a synchronous host.
    Command {
        responder: Responder<MutationAnswer, CommandFailure>,
        /// Boxed: a full command result would otherwise widen every write outcome.
        result: Box<Result<CommandResult, CommandFailure>>,
        /// Create-time Harness delivery, when a committed create ran it inline.
        delivery: Option<CreatedResourceDelivery>,
        /// The Harness reconciliation the commit implies, when create-time delivery did not run.
        reconciliation: Option<HarnessReconciliationRequest>,
    },
}

pub(crate) fn execute_serialized_write(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    work: SerializedLibraryWrite<MutationRequest>,
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
) -> ExecutionOutcome {
    match work {
        SerializedLibraryWrite::ResourceDraft(request) => {
            execute_resource_draft_write(coordinator, request)
        }
        SerializedLibraryWrite::Mutation(MutationRequest::Library {
            mutation,
            result_sender,
            journal_id,
        }) => execute_submitted_mutation(
            coordinator,
            mutation,
            result_sender,
            journal_id,
            scheduler,
            runtime,
        ),
        SerializedLibraryWrite::Mutation(MutationRequest::Command {
            mutation,
            actor,
            responder,
        }) => execute_command_mutation(coordinator, mutation, actor, responder, scheduler, runtime),
        SerializedLibraryWrite::Mutation(MutationRequest::Prompt {
            mutation,
            actor,
            result_sender,
        }) => content::execute_prompt_mutation_request(runtime, &mutation, &actor, result_sender),
        SerializedLibraryWrite::Mutation(MutationRequest::Context {
            mutation,
            actor,
            result_sender,
        }) => content::execute_context_mutation_request(runtime, &mutation, &actor, result_sender),
    }
}

fn execute_resource_draft_write(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: ResourceDraftWriteRequest,
) -> ExecutionOutcome {
    match request {
        ResourceDraftWriteRequest::Persist { draft, response } => {
            execute_resource_draft_persist(coordinator, draft, response)
        }
        ResourceDraftWriteRequest::Clear { key, response } => {
            execute_resource_draft_clear(coordinator, key.draft_id().clone(), response)
        }
    }
}

fn execute_resource_draft_persist(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    draft: Box<ResourceDraft>,
    responder: Responder<ResourceDraftWriteOutcome>,
) -> ExecutionOutcome {
    let result = execute_current(
        coordinator,
        |generation| LibraryCommand::PersistResourceDraft { generation, draft },
        |result| match result {
            CommandResult::ResourceDraftPersisted { outcome, .. } => Some(outcome),
            _ => None,
        },
    );
    ExecutionOutcome::Write(WriteOutcome::Response(OneShotResponse::new(
        responder, result,
    )))
}

fn execute_resource_draft_clear(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    draft_id: DraftId,
    responder: Responder<()>,
) -> ExecutionOutcome {
    let result = execute_current(
        coordinator,
        |generation| LibraryCommand::ClearResourceDraft {
            generation,
            draft_id,
        },
        |result| match result {
            CommandResult::ResourceDraftCleared { .. } => Some(()),
            _ => None,
        },
    );
    ExecutionOutcome::Write(WriteOutcome::Response(OneShotResponse::new(
        responder, result,
    )))
}

/// Executes a submitted Library mutation. A committed create also delivers the new Resource to
/// active Harnesses inline, unless automatic work is paused; the reconciliation queued after the
/// mutation delivers it on resume instead. The reconciliation a commit implies is held until its
/// settlement queues it, and the commit's status already leaves the copies it will update out of
/// attention.
fn execute_submitted_mutation(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    mutation: LibraryMutation,
    result_sender: Sender<LibraryMutationUpdate>,
    journal_id: Option<ResourceMutationId>,
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
) -> ExecutionOutcome {
    let is_create = matches!(mutation, LibraryMutation::CreateResource { .. });
    let mut update = {
        let _commit = crate::timing::step(crate::timing::Step::Commit);
        execute_library_mutation(coordinator, mutation)
    };
    let mut inline_delivery = false;
    if let LibraryMutationUpdate::Completed {
        read_model,
        outcome,
        delivery: delivery_slot,
    } = &mut update
        && let Some(delivery) = deliver_created_inline(
            coordinator,
            is_create,
            outcome,
            // Not yet shared: the update was built just above.
            std::sync::Arc::make_mut(read_model),
            scheduler,
            runtime,
        )
    {
        inline_delivery = delivery.settled_inline();
        *delivery_slot = Some(Box::new(delivery));
    }
    // As soon after the commit as is known, so a status read meanwhile waits on it too.
    if let Some(reconciliation) = mutation_reconciliation(&update, inline_delivery)
        && let LibraryMutationUpdate::Completed { read_model, .. } = &mut update
    {
        // Not yet shared: the update was built just above.
        let read_model = std::sync::Arc::make_mut(read_model);
        await_committed_delivery(scheduler, runtime, &reconciliation, read_model);
    }
    if let LibraryMutationUpdate::Completed { outcome, .. } = &update {
        runtime
            .source_references
            .after_commit(coordinator, &runtime.library_root, outcome);
    }
    ExecutionOutcome::Write(WriteOutcome::Mutation {
        result_sender,
        update,
        journal_id,
        inline_delivery,
    })
}

/// Executes a submitted mutation as an engine command. A committed create delivers the new
/// Resource inline exactly as the FIFO mutation path does, and the commit's read model reflects
/// those installs, or leaves out of attention the copies the reconciliation it implies will
/// update.
fn execute_command_mutation(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    mutation: LibraryMutation,
    actor: Actor,
    responder: Responder<MutationAnswer, CommandFailure>,
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
) -> ExecutionOutcome {
    let is_create = matches!(mutation, LibraryMutation::CreateResource { .. });
    let mut result = {
        let _commit = crate::timing::step(crate::timing::Step::Commit);
        execute_mutation_command(coordinator, mutation, actor)
    };
    let delivery = match &mut result {
        Ok(CommandResult::Mutation {
            read_model,
            outcome,
            ..
        }) => deliver_created_inline(
            coordinator,
            is_create,
            outcome,
            read_model,
            scheduler,
            runtime,
        ),
        _ => None,
    };
    let inline_delivery = delivery
        .as_ref()
        .is_some_and(CreatedResourceDelivery::settled_inline);
    let reconciliation = match &result {
        Ok(CommandResult::Mutation { outcome, .. }) if !inline_delivery => {
            reconciliation_for_mutation(outcome)
        }
        _ => None,
    };
    // As soon after the commit as is known, so a status read meanwhile waits on it too.
    if let Some(reconciliation) = &reconciliation
        && let Ok(CommandResult::Mutation { read_model, .. }) = &mut result
    {
        await_committed_delivery(scheduler, runtime, reconciliation, read_model);
    }
    if let Ok(CommandResult::Mutation { outcome, .. }) = &result {
        runtime
            .source_references
            .after_commit(coordinator, &runtime.library_root, outcome);
    }
    ExecutionOutcome::Write(WriteOutcome::Command {
        responder,
        result: Box::new(result),
        delivery,
        reconciliation,
    })
}

/// Delivers a just-created Resource to active Harnesses inline, unless automatic work is paused.
/// Returns `None` when the mutation was not a committed create or delivery did not run.
fn deliver_created_inline(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    is_create: bool,
    outcome: &MutationOutcome,
    read_model: &mut LibraryStatusReadModel,
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
) -> Option<CreatedResourceDelivery> {
    if !is_create || scheduler.automatic_paused() {
        return None;
    }
    let MutationOutcome::Resource { resource_id } = outcome else {
        return None;
    };
    let started = std::time::Instant::now();
    let delivery = deliver_created_resource(coordinator, resource_id, read_model, runtime);
    tracing::debug!(
        elapsed_us = started.elapsed().as_micros(),
        "created Resource delivery finished"
    );
    Some(delivery)
}

/// Holds `reconciliation`, which the commit implies, in the scheduler until the commit's
/// settlement queues it, and recounts the commit's attention with it: the `Outdated` copies that
/// delivery will update do not need the person's attention. Only the attention is counted again,
/// not the rest of the status.
fn await_committed_delivery(
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
    reconciliation: &HarnessReconciliationRequest,
    read_model: &mut LibraryStatusReadModel,
) {
    scheduler.hold_committed_delivery(reconciliation);
    // With nothing counted, or no delivery to wait for (automatic work is paused), the count
    // stands.
    if read_model.attention_count == 0 || !scheduler.awaits_delivery() {
        return;
    }
    let attention = {
        let _recount = crate::timing::step(crate::timing::Step::AttentionRecount);
        runtime
            .content_backend
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attention()
    };
    match attention {
        Ok(attention) => {
            read_model.attention_count = attention.count;
            read_model.attention_names = attention.names;
            read_model.attention_resource_count = attention.resource_count;
            read_model.awaiting_delivery_count = attention.awaiting_delivery_count;
        }
        Err(error) => tracing::warn!(
            error = %error,
            "the committed status could not leave out the copies its delivery will update"
        ),
    }
}

/// Runs one mutation at the coordinator's current generation on behalf of `actor`.
fn execute_mutation_command(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    mutation: LibraryMutation,
    actor: Actor,
) -> Result<CommandResult, CommandFailure> {
    let generation = coordinator.current_generation()?;
    coordinator
        .execute_as(
            LibraryCommand::Mutate {
                generation,
                mutation,
            },
            actor,
        )
        .map_err(|error| CommandFailure::from_coordinator(&error))
}

pub(crate) fn execute_library_mutation(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    mutation: LibraryMutation,
) -> LibraryMutationUpdate {
    let generation = match coordinator.current_generation() {
        Ok(generation) => generation,
        Err(error) => {
            return LibraryMutationUpdate::Error(LibraryMutationError::rejected(error.to_string()));
        }
    };
    match coordinator.execute(LibraryCommand::Mutate {
        generation,
        mutation,
    }) {
        Ok(CommandResult::Mutation {
            read_model,
            outcome,
            ..
        }) => LibraryMutationUpdate::Completed {
            read_model: std::sync::Arc::new(read_model),
            outcome,
            delivery: None,
        },
        Ok(CommandResult::Stale | CommandResult::Cancelled)
        | Err(CoordinatorError::Admission(AdmissionError::StaleGeneration { .. })) => {
            LibraryMutationUpdate::Error(LibraryMutationError::rejected(
                "the library changed before the mutation could run; refresh and try again",
            ))
        }
        Ok(_) => LibraryMutationUpdate::Error(LibraryMutationError::outcome_unknown(
            "library mutation returned an unexpected result",
        )),
        Err(CoordinatorError::Backend {
            source:
                SqliteLibraryBackendError::RecoveryRequired {
                    operation_id,
                    message,
                },
            ..
        }) => LibraryMutationUpdate::Error(LibraryMutationError::recovery_required_with_operation(
            operation_id,
            message,
        )),
        Err(
            error @ CoordinatorError::Backend {
                source:
                    SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::Conflict(
                        _,
                    )),
                ..
            },
        ) => LibraryMutationUpdate::Error(LibraryMutationError::conflict(error.to_string())),
        Err(CoordinatorError::Backend {
            source:
                SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::Restore(
                    restore,
                )),
            ..
        }) => LibraryMutationUpdate::Error(LibraryMutationError::restore_rejected(restore)),
        Err(CoordinatorError::Backend {
            source:
                SqliteLibraryBackendError::Authoring(
                    storage::authoring::AuthoringError::SourceAlreadyAdded(already),
                ),
            ..
        }) => LibraryMutationUpdate::Error(LibraryMutationError::source_already_added(already)),
        Err(CoordinatorError::Backend {
            source:
                SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::NameTaken(
                    taken,
                )),
            ..
        }) => LibraryMutationUpdate::Error(LibraryMutationError::name_taken(*taken)),
        Err(CoordinatorError::Admission(error)) => {
            LibraryMutationUpdate::Error(LibraryMutationError::rejected(error.to_string()))
        }
        Err(
            error @ CoordinatorError::Backend {
                source:
                    SqliteLibraryBackendError::LibraryFile(_)
                    | SqliteLibraryBackendError::Authoring(
                        storage::authoring::AuthoringError::PackageTooNew { .. }
                        | storage::authoring::AuthoringError::LibraryNotEmpty
                        | storage::authoring::AuthoringError::PortableSchema(_),
                    ),
                ..
            },
        ) => {
            LibraryMutationUpdate::Error(LibraryMutationError::refused_for_person(error.message()))
        }
        Err(error) => {
            LibraryMutationUpdate::Error(LibraryMutationError::outcome_unknown(error.message()))
        }
    }
}

/// The Harness reconciliation a submitted mutation's outcome implies, if any. Create-time
/// delivery that already ran inline needs no follow-up pass.
#[must_use]
pub(crate) fn mutation_reconciliation(
    update: &LibraryMutationUpdate,
    inline_delivery: bool,
) -> Option<HarnessReconciliationRequest> {
    match update {
        LibraryMutationUpdate::Completed { outcome, .. } if !inline_delivery => {
            reconciliation_for_mutation(outcome)
        }
        LibraryMutationUpdate::Completed { .. } | LibraryMutationUpdate::Error(_) => None,
    }
}

/// Answers a submitted mutation and queues the reconciliation its commit implies, in place of
/// the hold its execution placed. Hosts call this after publishing the outcome to their own
/// observers.
pub fn settle_mutation(
    scheduler: &LibraryScheduler,
    result_sender: &Sender<LibraryMutationUpdate>,
    update: LibraryMutationUpdate,
    inline_delivery: bool,
) {
    let reconciliation = mutation_reconciliation(&update, inline_delivery);
    deliver_response(result_sender, update);
    log_rejected_admission(
        scheduler.queue_committed_delivery(reconciliation),
        "mutation_reconciliation",
    );
}

/// Answers an engine-command mutation and queues the reconciliation its commit implies, in place
/// of the hold its execution placed.
pub fn settle_command(
    scheduler: &LibraryScheduler,
    responder: Responder<MutationAnswer, CommandFailure>,
    result: Box<Result<CommandResult, CommandFailure>>,
    delivery: Option<CreatedResourceDelivery>,
    reconciliation: Option<HarnessReconciliationRequest>,
) {
    answer(
        responder,
        result.map(|result| MutationAnswer { result, delivery }),
    );
    log_rejected_admission(
        scheduler.queue_committed_delivery(reconciliation),
        "mutation_reconciliation",
    );
}
