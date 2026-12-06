//! Lane execution of scheduled Library work.
//!
//! Every scheduled job runs synchronously against the coordinator and returns an
//! [`ExecutionOutcome`]. The host that drives a lane publishes the outcome to its own observers
//! and settles the scheduler follow-ups it implies through the helpers each lane module exposes:
//!
//! - `reads`: interactive reads and their one-shot replies.
//! - `content`: Prompt and Context commands and mutations on the shared content backend.
//! - `writes`: Resource drafts and serialized Library mutations.
//! - `created_delivery`: create-time Harness delivery run inside a Resource create.
//! - `maintenance`: indexed refresh, native-source observation, and usage activity.
//! - `harness_reconciliation`: automatic Harness delivery passes and their continuations.
//! - `source_check`: progress and telemetry of source-observing reconciles.

use crate::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use crate::reconciliation_request::HarnessReconciliationRequest;
use crate::scheduling::{
    LibraryScheduler, MutationRequest, ResourceMutationId, ScheduledLibraryWork,
};
use async_channel::Sender;
use content::ContentOutcome;
use engine::library_runtime::SerializedLibraryWrite;
use engine::{
    coordinator::LibraryCoordinator,
    responder::{Responder, Responders},
};
use harness_reconciliation::ReconciliationOutcome;
use harnesses::{configuration::HarnessConfiguration, inventory::HarnessEnvironment};
use library_backend::SqliteLibraryBackend;
use maintenance::MaintenanceOutcome;
use reads::ReadOutcome;
use std::sync::{Arc, Mutex};
use writes::WriteOutcome;

pub mod content;
pub mod created_delivery;
pub mod harness_reconciliation;
pub mod maintenance;
pub mod reads;
pub mod source_check;
#[cfg(test)]
mod tests;
pub mod writes;

/// The result of one scheduled job, grouped by the lane module that executed it.
pub enum ExecutionOutcome {
    Read(ReadOutcome),
    Content(ContentOutcome),
    Write(WriteOutcome),
    Maintenance(MaintenanceOutcome),
    Reconciliation(ReconciliationOutcome),
    /// The coordinator generation moved on before the job could run; nothing is published.
    Superseded,
    /// The job panicked and owed nothing beyond its one-shot responders, which were dropped. A
    /// job with a journal entry or a continuation settles through its own outcome instead; see
    /// [`PanicSettlement`].
    Panicked,
}

impl ExecutionOutcome {
    /// Whether this outcome is a completed usage-activity observation.
    #[must_use]
    pub const fn is_activity(&self) -> bool {
        matches!(self, Self::Maintenance(MaintenanceOutcome::Activity { .. }))
    }
}

/// A typed one-shot reply whose value type is erased, so every read or draft-write that answers
/// through its own responder shares one outcome variant.
pub struct OneShotResponse(Box<dyn FnOnce() + Send>);

impl OneShotResponse {
    fn new<T: Send + 'static, E: Send + 'static>(
        responder: Responder<T, E>,
        response: Result<T, E>,
    ) -> Self {
        Self(Box::new(move || answer(responder, response)))
    }

    /// Answers every caller of a read that identical requests joined with one result.
    fn to_all<T: Clone + Send + 'static, E: Clone + Send + 'static>(
        responders: Responders<T, E>,
        response: Result<T, E>,
    ) -> Self {
        Self(Box::new(move || responders.respond(response)))
    }

    /// Answers the request's own responder.
    pub fn deliver(self) {
        (self.0)();
    }
}

/// Lane-owned execution context.
///
/// The content backend is forked from the Library's backend so Prompt/Context work shares its
/// Harness environment, configuration, and one-time recovery admission instead of opening a fresh
/// adapter per request.
#[derive(Clone)]
pub(crate) struct LaneRuntime {
    pub(crate) content_backend: Arc<Mutex<SqliteLibraryBackend>>,
    pub(crate) harness_configuration: HarnessConfiguration,
    pub(crate) harness_environment: HarnessEnvironment,
    /// Rewrites the Library's git cache references after its sources change.
    pub(crate) source_references: Arc<crate::sources::SourceReferences>,
    pub(crate) library_root: std::path::PathBuf,
}

/// One-shot response channels have capacity for exactly one value, so publication never waits.
pub fn deliver_response<T>(sender: &Sender<T>, response: T) {
    let outcome = match sender.try_send(response) {
        Ok(()) => "delivered",
        Err(async_channel::TrySendError::Closed(_)) => "receiver_closed",
        Err(async_channel::TrySendError::Full(_)) => "receiver_full",
    };
    tracing::debug!(outcome, "work response publication finished");
}

/// Engine responders hold exactly one answer, so publication never waits.
pub fn answer<T, E>(responder: Responder<T, E>, response: Result<T, E>) {
    let outcome = responder.respond(response).as_str();
    tracing::debug!(outcome, "work response publication finished");
}

/// Continuations and replays must not disappear silently when a lane rejects them.
pub fn log_rejected_admission(admitted: bool, work: &'static str) {
    if !admitted {
        tracing::warn!(work, "follow-up Library work was not admitted");
    }
}

/// What a job still owes when it panics: the settlement its normal outcome would have made.
///
/// It is taken from the work before the work runs, because a panic consumes the work. A panic
/// decides whether a result applies, never whether settlement runs.
pub(crate) enum PanicSettlement {
    /// Nothing beyond its one-shot responders, which answer as cancelled once dropped.
    Nothing,
    /// A submitted Library mutation: the submitter and the Resource journal entry learn that
    /// the outcome is unknown, so the Resource is no longer busy.
    Mutation {
        result_sender: Sender<LibraryMutationUpdate>,
        journal_id: Option<ResourceMutationId>,
    },
    /// A reconciliation step: the pass resumes past the position that panicked, so a
    /// deterministic panic costs one Resource per step and the pass still ends. When the position
    /// is not yet known (its batch was unread) the pass ends; the next trigger starts a new one.
    ReconciliationStep {
        next: Option<HarnessReconciliationRequest>,
    },
    /// A queued automatic install: its pass resumes past the target, as after any failure.
    AutomaticMutation {
        resume: HarnessReconciliationRequest,
        target_id: String,
    },
}

impl PanicSettlement {
    pub(crate) fn for_work(work: &ScheduledLibraryWork) -> Self {
        match work {
            ScheduledLibraryWork::SerializedWrite(SerializedLibraryWrite::Mutation(
                MutationRequest::Library {
                    result_sender,
                    journal_id,
                    ..
                },
            )) => Self::Mutation {
                result_sender: result_sender.clone(),
                journal_id: *journal_id,
            },
            ScheduledLibraryWork::HarnessReconciliation(request) => Self::ReconciliationStep {
                next: request
                    .pending_resource_ids
                    .front()
                    .and_then(|resource_id| request.next_resource(resource_id.clone())),
            },
            ScheduledLibraryWork::AutomaticHarnessMutation(request) => Self::AutomaticMutation {
                resume: request.resume.clone(),
                target_id: request.target_id.clone(),
            },
            _ => Self::Nothing,
        }
    }

    fn into_outcome(self) -> ExecutionOutcome {
        let unknown = || {
            LibraryMutationUpdate::Error(LibraryMutationError::outcome_unknown(
                "the library mutation panicked",
            ))
        };
        match self {
            Self::Nothing => ExecutionOutcome::Panicked,
            Self::Mutation {
                result_sender,
                journal_id,
            } => ExecutionOutcome::Write(WriteOutcome::Mutation {
                result_sender,
                update: unknown(),
                journal_id,
                inline_delivery: false,
            }),
            Self::ReconciliationStep { next } => {
                ExecutionOutcome::Reconciliation(ReconciliationOutcome::Step { next })
            }
            Self::AutomaticMutation { resume, target_id } => {
                ExecutionOutcome::Reconciliation(ReconciliationOutcome::AutomaticMutation {
                    update: Box::new(unknown()),
                    resume,
                    target_id,
                })
            }
        }
    }
}

/// Runs one scheduled job, converting a storage or Harness panic into the outcome `on_panic`
/// settles, so a single failing job cannot take down the host process, silently stop its lane,
/// or strand the journal entry or continuation it owed.
pub(crate) fn execute_contained(
    on_panic: PanicSettlement,
    work: impl FnOnce() -> ExecutionOutcome,
) -> ExecutionOutcome {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<&str>()
            .map(|message| (*message).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-string panic payload".to_owned());
        tracing::error!(panic = %message, "scheduled Library work panicked");
        on_panic.into_outcome()
    })
}

#[cfg(test)]
thread_local! {
    /// How many of this thread's next jobs panic before running, as a storage or Harness bug
    /// would.
    pub(crate) static PANICKING_JOBS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Executes one scheduled job on the calling thread.
pub(crate) fn execute_scheduled_library_work(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    work: ScheduledLibraryWork,
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
) -> ExecutionOutcome {
    #[cfg(test)]
    assert!(
        PANICKING_JOBS.with(|jobs| jobs.replace(jobs.get().saturating_sub(1))) == 0,
        "injected job panic"
    );
    match work {
        ScheduledLibraryWork::InteractiveRead(work) => {
            reads::execute_interactive_read(coordinator, work)
        }
        ScheduledLibraryWork::SerializedWrite(work) => {
            writes::execute_serialized_write(coordinator, work, scheduler, runtime)
        }
        ScheduledLibraryWork::Maintenance(work) => {
            maintenance::execute_maintenance(coordinator, work, scheduler, runtime)
        }
        ScheduledLibraryWork::ContentRead(request) => {
            content::execute_content_read(runtime, request)
        }
        ScheduledLibraryWork::HarnessReconciliation(request) => {
            harness_reconciliation::execute_harness_reconciliation(
                coordinator,
                &request,
                scheduler,
                runtime,
            )
        }
        ScheduledLibraryWork::AutomaticHarnessMutation(request) => {
            harness_reconciliation::execute_automatic_harness_mutation(
                coordinator,
                request,
                scheduler,
            )
        }
    }
}
