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
pub(crate) mod created_delivery;
pub mod harness_reconciliation;
pub(crate) mod in_sync_memo;
pub mod maintenance;
pub mod reads;
pub mod source_check;
#[cfg(test)]
mod tests;
pub mod writes;

pub enum ExecutionOutcome {
    Read(ReadOutcome),
    Content(ContentOutcome),
    Write(WriteOutcome),
    Maintenance(MaintenanceOutcome),
    Reconciliation(ReconciliationOutcome),
    Superseded,
    Panicked,
}

impl ExecutionOutcome {
    #[must_use]
    pub const fn is_activity(&self) -> bool {
        matches!(self, Self::Maintenance(MaintenanceOutcome::Activity { .. }))
    }
}

pub struct OneShotResponse(Box<dyn FnOnce() + Send>);

impl OneShotResponse {
    fn new<T: Send + 'static, E: Send + 'static>(
        responder: Responder<T, E>,
        response: Result<T, E>,
    ) -> Self {
        Self(Box::new(move || answer(responder, response)))
    }

    fn to_all<T: Clone + Send + 'static, E: Clone + Send + 'static>(
        responders: Responders<T, E>,
        response: Result<T, E>,
    ) -> Self {
        Self(Box::new(move || responders.respond(response)))
    }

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
    pub(crate) source_references: Arc<crate::sources::SourceReferences>,
    pub(crate) library_root: std::path::PathBuf,
    /// How recent a delivered copy's stat may be and still be remembered in sync
    /// ([`in_sync_memo::RACY_WINDOW`]; tests shorten it).
    pub(crate) in_sync_racy_window: std::time::Duration,
    /// The harnesses found installed, and when: every automatic delivery step asks, and
    /// detection stats each harness's folders and looks for its command.
    pub(crate) installed_harnesses: Arc<Mutex<Option<InstalledHarnesses>>>,
}

/// The harnesses found installed, and when.
type InstalledHarnesses = (std::time::Instant, Vec<domain::harness::HarnessId>);

/// How long a detection of installed harnesses answers automatic delivery steps.
const INSTALLED_HARNESSES_FRESH_FOR: std::time::Duration = std::time::Duration::from_secs(1);

impl LaneRuntime {
    /// The harnesses automatic delivery writes to, from a detection at most
    /// [`INSTALLED_HARNESSES_FRESH_FOR`] old unless `fresh`. Enabling, disabling, and holding a
    /// harness always apply at once; only installing or removing one is seen up to that late.
    pub(crate) fn delivery_harnesses(&self, fresh: bool) -> Vec<domain::harness::HarnessId> {
        let now = std::time::Instant::now();
        let mut cached = self
            .installed_harnesses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let detected = match cached.as_ref() {
            Some((at, detected))
                if !fresh && now.duration_since(*at) < INSTALLED_HARNESSES_FRESH_FOR =>
            {
                detected.clone()
            }
            _ => {
                let detected = harnesses::inventory::supported_harnesses()
                    .into_iter()
                    .filter(|&harness| self.harness_environment.is_installed(harness))
                    .collect::<Vec<_>>();
                *cached = Some((now, detected.clone()));
                detected
            }
        };
        drop(cached);
        self.harness_configuration
            .delivery_harnesses_among(&detected)
    }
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
    Nothing,
    Mutation {
        result_sender: Sender<LibraryMutationUpdate>,
        journal_id: Option<ResourceMutationId>,
    },
    ReconciliationStep {
        next: Option<HarnessReconciliationRequest>,
    },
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
    pub(crate) static PANICKING_JOBS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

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
