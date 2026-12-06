//! GPUI lane drivers for a registration's `LibraryRuntime`.
//!
//! One controller task runs per execution class. For every scheduled job the task admits the
//! job's query read, executes the job on the background executor through the runtime, settles the
//! query admission, records source-check telemetry, and publishes the outcome into the registry.
//! Execution itself, and the scheduler follow-ups each outcome implies, belong to the runtime.

use super::{SupervisorHandle, registry::LibraryRegistry};
use crate::diagnostics::{self, Milestone};
use engine::ids::LibraryId;
use engine::library_runtime::{
    BackgroundLibraryMaintenance, InteractiveLibraryRead, SerializedLibraryWrite,
};
use gpui::{App, AsyncApp, BackgroundExecutor, Task};
use publication::Publication;
use query_admission::{QueryAdmission, QuerySettlement};
use runtime::{
    execution::{ExecutionOutcome, log_rejected_admission, source_check::SourceCheck},
    library::LibraryRuntime,
    scheduling::{
        Delay, LibraryExecutionClass, MutationRequest, ScheduledLibraryWork, delay_unless_shutdown,
    },
};
use std::{cell::RefCell, rc::Weak, sync::Arc, time::Instant};

mod publication;
mod query_admission;

/// Everything one controller task needs for its execution class.
pub(super) struct ControllerLane {
    pub(super) state: Weak<RefCell<LibraryRegistry>>,
    pub(super) library: LibraryId,
    pub(super) runtime: Arc<LibraryRuntime>,
    pub(super) execution_class: LibraryExecutionClass,
}

#[allow(clippy::too_many_lines)]
pub(super) fn spawn_controller_task(cx: &App, lane: ControllerLane) -> Task<()> {
    App::spawn(cx, async move |cx| {
        let executor = cx.background_executor().clone();
        let scheduler = lane.runtime.scheduler().clone();
        let shutdown = scheduler.shutdown_signal();
        let wake = lane.runtime.wake(lane.execution_class);
        // The first usage observation of a lane may initialize token footprints under the
        // storage write session; later observations only commit through SQLite.
        let mut activity_initialized = false;
        while wake.recv().await.is_ok() {
            while let Some(work) = scheduler.take_next_scheduled(lane.execution_class) {
                let query = match lane.admit_query(&work) {
                    QueryAdmission::Proceed(query) => query,
                    QueryAdmission::Stop => return,
                };
                #[cfg(any(test, feature = "test-support", feature = "verify"))]
                if let Some(admission) = &query
                    && let Some(settlement) = lane.fault_query(admission, cx)
                {
                    match settlement {
                        QuerySettlement::Stop => return,
                        QuerySettlement::Publish | QuerySettlement::Settled => continue,
                    }
                }
                #[cfg(any(test, feature = "test-support", feature = "verify"))]
                let Some(work) = lane.fault_work(work, cx) else {
                    continue;
                };
                let source_check = SourceCheck::begin(&scheduler, &work);
                let work_span = scheduler.work_span(lane.execution_class);
                if let Some(source_check) = &source_check {
                    source_check.record_on(&work_span);
                }
                let is_activity = matches!(
                    &work,
                    ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Activity(_))
                );
                let outcome = lane
                    .execute(&executor, work, work_span.clone(), activity_initialized)
                    .await;
                activity_initialized |= is_activity && outcome.is_activity();
                if let Some(admission) = &query {
                    match lane.settle_query(admission, &outcome) {
                        QuerySettlement::Publish => {}
                        QuerySettlement::Settled => continue,
                        QuerySettlement::Stop => return,
                    }
                }
                if let Some(source_check) = source_check {
                    source_check.finish(&scheduler, &work_span, &outcome);
                }
                match work_span.in_scope(|| lane.publisher(query.as_ref()).publish(outcome)) {
                    Publication::Delivered => {
                        lane.read_stale_sources(cx);
                        lane.sync_project_source_roots(cx);
                    }
                    Publication::RegistryGone => return,
                    Publication::RetryAfter { request, delay } => {
                        // A pending retry must not outlive supervisor shutdown.
                        let timer = executor.timer(delay);
                        if delay_unless_shutdown(&shutdown, timer).await == Delay::Shutdown {
                            return;
                        }
                        log_rejected_admission(
                            scheduler.enqueue_harness_reconciliation_request(request),
                            "reconciliation_retry",
                        );
                    }
                    Publication::PluginRetryAfter { delay } => {
                        lane.sync_project_source_roots(cx);
                        let timer = executor.timer(delay);
                        if delay_unless_shutdown(&shutdown, timer).await == Delay::Shutdown {
                            return;
                        }
                        runtime::execution::maintenance::requeue_plugin_observation(&scheduler);
                    }
                    Publication::SourceRetryAfter { superseded, delay } => {
                        let timer = executor.timer(delay);
                        if delay_unless_shutdown(&shutdown, timer).await == Delay::Shutdown {
                            return;
                        }
                        runtime::execution::maintenance::requeue_source_observation(
                            &scheduler, superseded,
                        );
                    }
                    Publication::PluginFallbackRetryAfter { delay } => {
                        lane.sync_project_source_roots(cx);
                        // The slow retry waits off the lane, so other maintenance keeps running.
                        let timer = executor.timer(delay);
                        let retry_scheduler = scheduler.clone();
                        let retry_shutdown = shutdown.clone();
                        executor
                            .spawn(async move {
                                if delay_unless_shutdown(&retry_shutdown, timer).await
                                    == Delay::Elapsed
                                {
                                    runtime::execution::maintenance::requeue_plugin_fallback_retry(
                                        &retry_scheduler,
                                    );
                                }
                            })
                            .detach();
                    }
                    Publication::EditsSettleAfter { superseded, delay } => {
                        lane.sync_project_source_roots(cx);
                        // Edits to Kitling's copies wait for their quiet period off the lane,
                        // then the copies are observed again and taken in.
                        let timer = executor.timer(delay);
                        let settle_scheduler = scheduler.clone();
                        let settle_shutdown = shutdown.clone();
                        executor
                            .spawn(async move {
                                if delay_unless_shutdown(&settle_shutdown, timer).await
                                    == Delay::Elapsed
                                {
                                    runtime::execution::maintenance::requeue_source_observation(
                                        &settle_scheduler,
                                        superseded,
                                    );
                                }
                            })
                            .detach();
                    }
                }
            }
        }
    })
}

impl ControllerLane {
    /// Starts reading the sources again once a publication made the ones the store holds
    /// stale, instead of waiting for a window to ask: every window shows them current sooner,
    /// and a change waiting for them settles. A read that failed is not stale, so it is never
    /// tried again here.
    fn read_stale_sources(&self, cx: &AsyncApp) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let sources_stale =
            state
                .borrow()
                .libraries
                .get(&self.library)
                .is_some_and(|registration| {
                    registration
                        .queries
                        .load_state(&crate::library_queries::LibraryQueryKey::Sources)
                        == crate::query_state::QueryLoadState::Stale
                });
        if sources_stale {
            let handle = SupervisorHandle { state };
            cx.update(|cx| handle.request_sources(&self.library, cx));
        }
    }

    /// Writes and maintenance can change the Project catalog; after publishing one, the
    /// registration re-derives its watched source roots from the Library's Projects.
    fn sync_project_source_roots(&self, cx: &AsyncApp) {
        if matches!(self.execution_class, LibraryExecutionClass::InteractiveRead) {
            return;
        }
        cx.update(|cx| {
            if let Some(state) = self.state.upgrade() {
                let handle = SupervisorHandle { state };
                handle
                    .state
                    .borrow_mut()
                    .sync_project_source_roots(&handle, cx, &self.library);
            }
        });
    }

    /// Answers a version list or files read, a Library refresh, or a window's change to the
    /// Library, that a verify scenario faults (`crate::verify_faults`) instead of running it:
    /// the read's own reply carries the busy or failed error (a held one is kept unanswered),
    /// the refresh publishes the error as its status, as a failed reconcile does (a held one
    /// publishes nothing), and the change is refused as a write that failed is (a held one
    /// stays submitted, so its expected result keeps showing). `None` when the fault answered;
    /// otherwise the work, to run as usual.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    fn fault_work(
        &self,
        work: ScheduledLibraryWork,
        cx: &AsyncApp,
    ) -> Option<ScheduledLibraryWork> {
        use engine::commands::OperationKind;
        use runtime::execution::{maintenance::MaintenanceOutcome, writes::WriteOutcome};
        use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate, LibraryStatusUpdate};

        let read =
            match &work {
                ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::RevisionFiles(_)) => {
                    OperationKind::ReadRevisionFiles
                }
                ScheduledLibraryWork::InteractiveRead(
                    InteractiveLibraryRead::ResourceRevisions(_),
                ) => OperationKind::ReadResourceRevisions,
                ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Reconcile(
                    request,
                )) if request.refresh => OperationKind::Refresh,
                ScheduledLibraryWork::SerializedWrite(SerializedLibraryWrite::Mutation(
                    MutationRequest::Library { .. },
                )) => OperationKind::Mutate,
                _ => return Some(work),
            };
        let Some(answer) = cx
            .update(|cx| crate::verify_faults::VerifyFaults::current(cx))
            .and_then(|faults| faults.answer(read))
        else {
            return Some(work);
        };
        let error = answer.request_error();
        match work {
            ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::RevisionFiles(
                request,
            )) => {
                let (_, _, responders) = request.into_parts();
                answer_faulted(responders, error, cx);
            }
            ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::ResourceRevisions(
                request,
            )) => {
                let (_, _, responders) = request.into_parts();
                answer_faulted(responders, error, cx);
            }
            ScheduledLibraryWork::SerializedWrite(SerializedLibraryWrite::Mutation(
                MutationRequest::Library {
                    result_sender,
                    journal_id,
                    ..
                },
            )) => match answer.mutation_failure() {
                Some(failure) => {
                    let _ = self.publisher(None).publish(ExecutionOutcome::Write(
                        WriteOutcome::Mutation {
                            result_sender,
                            update: LibraryMutationUpdate::Error(LibraryMutationError::rejected(
                                failure,
                            )),
                            journal_id,
                            inline_delivery: false,
                        },
                    ));
                }
                None => cx
                    .background_executor()
                    .spawn(async move {
                        let _held = result_sender;
                        std::future::pending::<()>().await;
                    })
                    .detach(),
            },
            _ => {
                if let Some(error) = error {
                    // A registry that is gone stops the lane at its next admission.
                    let _ = self.publisher(None).publish(ExecutionOutcome::Maintenance(
                        MaintenanceOutcome::Reconciled {
                            read_model: Some(LibraryStatusUpdate::Error(error)),
                            source: None,
                            plugin_failed: false,
                        },
                    ));
                }
            }
        }
        None
    }

    /// Runs `work` through the runtime on the background executor.
    fn execute(
        &self,
        executor: &BackgroundExecutor,
        work: ScheduledLibraryWork,
        span: tracing::Span,
        activity_initialized: bool,
    ) -> Task<ExecutionOutcome> {
        let runtime = Arc::clone(&self.runtime);
        let class = self.execution_class;
        executor.spawn(async move {
            let _span = span.entered();
            let started = Instant::now();
            tracing::debug!("work execution started");
            let _interval = diagnostics::interval(work_milestone(&work));
            let outcome = runtime.execute_scheduled(class, work, activity_initialized);
            tracing::debug!(
                elapsed_us = started.elapsed().as_micros(),
                "work execution finished"
            );
            outcome
        })
    }
}

/// The local performance milestone a job's execution measures.
const fn work_milestone(work: &ScheduledLibraryWork) -> Milestone {
    match work {
        ScheduledLibraryWork::InteractiveRead(read) => match read {
            InteractiveLibraryRead::Page(_) => Milestone::ResourcePage,
            InteractiveLibraryRead::Resource(_) => Milestone::ResourceRead,
            InteractiveLibraryRead::ResourceRevisions(_)
            | InteractiveLibraryRead::ResourceHeads(_) => Milestone::RevisionsRead,
            InteractiveLibraryRead::ResourceDeletionPlans(_) => Milestone::DeletionPlansRead,
            InteractiveLibraryRead::ResourceDraft(_) | InteractiveLibraryRead::RevisionFiles(_) => {
                Milestone::LaneWork
            }
        },
        ScheduledLibraryWork::Maintenance(maintenance) => match maintenance {
            BackgroundLibraryMaintenance::Reconcile(request) => {
                if request.refresh {
                    Milestone::Reconcile
                } else {
                    Milestone::SourceObservation
                }
            }
            BackgroundLibraryMaintenance::Activity(_) => Milestone::ActivityObservation,
            BackgroundLibraryMaintenance::AdoptPlugins => Milestone::LaneWork,
        },
        ScheduledLibraryWork::SerializedWrite(SerializedLibraryWrite::Mutation(
            MutationRequest::Library { .. },
        )) => Milestone::ResourceMutation,
        ScheduledLibraryWork::SerializedWrite(_) | ScheduledLibraryWork::ContentRead(_) => {
            Milestone::LaneWork
        }
        ScheduledLibraryWork::HarnessReconciliation(_) => Milestone::HarnessReconciliation,
        ScheduledLibraryWork::AutomaticHarnessMutation(_) => Milestone::AutomaticHarnessMutation,
    }
}

/// Answers a faulted read through its callers' own replies: with `error`, or, for a held fault
/// (`None`), never, so its readers wait without ever being woken.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
fn answer_faulted<T: Clone + Send + 'static>(
    responders: engine::responder::Responders<T>,
    error: Option<engine::errors::RequestError>,
    cx: &AsyncApp,
) {
    match error {
        Some(error) => responders.respond(Err(error)),
        None => cx
            .background_executor()
            .spawn(async move {
                let _held = responders;
                std::future::pending::<()>().await;
            })
            .detach(),
    }
}
