//! The Evals page's reads and the Library side of its runs.
//!
//! The overview is an interactive read beside the query store. A run is planned off the
//! foreground, then run on its own thread in the Library's eval lane and recorded whole; the
//! Library head never moves.

use super::proposals::execute_direct;
use super::{LibraryRequestHandle, SupervisorRequestError};
use async_channel::Receiver;
use domain::eval_run::EvalRunId;
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
#[cfg(any(test, feature = "test-support"))]
use engine::commands::OperationKind;
use engine::commands::{CommandResult, LibraryCommand};
use engine::errors::FailureClass;
use engine::eval_checks::EvalRunStart;
use engine::eval_estimate::PlannedWork;
use engine::eval_overview::EvalOverview;
use engine::eval_records::{EvalRevision, EvalRunRecord};
use engine::mutations::LibraryMutation;
use gpui::{App, AppContext as _, Task};
use runtime::errors::CommandFailure;
use runtime::evals::EvalError;
use runtime::evals::environment::EvalEnvironment;
use runtime::evals::plan::SkippedHarness;
use runtime::evals::run::{EvalRunEvent, EvalRunFailure, EvalRunFailureKind, WhenBusy};
use runtime::evals::waits::RunBudget;
use runtime::outcomes::LibraryMutationUpdate;
use runtime::preferences::eval_setup::EvalSetup;
use runtime::scheduling::eval_lane::RunningRun;

pub struct StartedEvalRun {
    pub run_id: EvalRunId,
    pub skipped: Vec<SkippedHarness>,
    pub first_pass: PlannedWork,
    pub events: Receiver<EvalRunEvent>,
    pub done: Receiver<()>,
}

/// A busy Library keeps its class, so the page asks again instead of showing an error.
fn read_error(error: EvalError) -> SupervisorRequestError {
    match error {
        EvalError::LibraryBusy(detail) => SupervisorRequestError::Command(CommandFailure {
            class: FailureClass::Busy,
            detail,
        }),
        error => SupervisorRequestError::Failed(error.to_string()),
    }
}

impl LibraryRequestHandle {
    pub fn read_eval_overview(
        &self,
        context: engine::eval_reuse::RunContext,
        now_ms: i64,
        cx: &App,
    ) -> Task<Result<EvalOverview, SupervisorRequestError>> {
        let Some(reads) = self.handle.direct_reads(&self.library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            // The overview is several commands; a verify scenario faults it by its first.
            #[cfg(any(test, feature = "test-support"))]
            if let Some(answer) = reads
                .faults
                .as_ref()
                .and_then(|faults| faults.answer(OperationKind::ReadEvalSkills))
            {
                return Err(read_error(answer.failure().await.into()));
            }
            runtime::evals::overview::read_overview(&reads.runtime, &context, now_ms)
                .map_err(read_error)
        })
    }

    pub fn read_most_used_harness(
        &self,
        since_ms: i64,
        cx: &App,
    ) -> Task<Result<Option<HarnessId>, SupervisorRequestError>> {
        let Some(runtime) = self.handle.registered_runtime(&self.library) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            runtime::evals::most_used::most_used_harness(&runtime, since_ms)
                .map_err(|error| SupervisorRequestError::Failed(error.to_string()))
        })
    }

    /// Each harness runs on the eval's model for it, else `setup`'s; `budget` may be raised while
    /// the run goes.
    pub fn start_eval_run(
        &self,
        start: EvalRunStart,
        setup: EvalSetup,
        budget: RunBudget,
        cx: &App,
    ) -> Task<Result<StartedEvalRun, EvalRunFailure>> {
        let Some(runtime) = self.handle.registered_runtime(&self.library) else {
            return Task::ready(Err(EvalRunFailure {
                kind: EvalRunFailureKind::Library,
                detail: SupervisorRequestError::NotOpen.to_string(),
            }));
        };
        cx.background_spawn(async move {
            let environment = EvalEnvironment::of_process().with_run_budget(budget);
            let plan = runtime::evals::plan::plan_library(&runtime, &start, &setup, &environment)?;
            let skipped = plan.skipped.clone();
            let first_pass = plan.work.clone();
            let handle = runtime::evals::run::start(runtime, plan, environment, WhenBusy::Queue)?;
            Ok(StartedEvalRun {
                run_id: handle.run_id,
                skipped,
                first_pass,
                events: handle.events,
                done: handle.done,
            })
        })
    }

    #[must_use]
    pub fn cancel_eval_run(&self, run_id: &EvalRunId) -> bool {
        self.handle
            .registered_runtime(&self.library)
            .is_some_and(|runtime| runtime::evals::run::cancel(&runtime, run_id))
    }

    #[must_use]
    pub fn running_eval_run(&self) -> Option<RunningRun> {
        self.handle
            .registered_runtime(&self.library)
            .and_then(|runtime| runtime.scheduler().eval_lane().current())
    }

    #[must_use]
    pub fn watch_eval_lane(&self) -> Option<Receiver<()>> {
        self.handle
            .registered_runtime(&self.library)
            .map(|runtime| runtime.scheduler().eval_lane().watch())
    }

    /// Holds the lane as an agent's run would, without running a harness, until the admission
    /// drops.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn hold_eval_lane(
        &self,
        run_id: EvalRunId,
        label: runtime::scheduling::eval_lane::RunLabel,
    ) -> Option<runtime::scheduling::eval_lane::EvalAdmission> {
        self.handle
            .registered_runtime(&self.library)
            .and_then(|runtime| runtime.scheduler().eval_lane().admit(run_id, label).ok())
    }

    pub fn read_revision_changes(
        &self,
        resource_id: ResourceId,
        revision_id: RevisionId,
        cx: &App,
    ) -> Task<Result<engine::revision_changes::RevisionChanges, SupervisorRequestError>> {
        let Some(reads) = self.handle.direct_reads(&self.library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadRevisionChanges {
                generation,
                resource_id,
                revision_id,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::RevisionChanges { changes } => Ok(*changes),
                _ => Err(SupervisorRequestError::Mismatched("a version's changes")),
            }
        })
    }

    /// What a harness's copy that Kitling left alone says instead of the Library's version.
    pub fn read_taken_copy_changes(
        &self,
        resource_id: ResourceId,
        target_id: String,
        cx: &App,
    ) -> Task<Result<engine::revision_changes::RevisionChanges, SupervisorRequestError>> {
        let Some(reads) = self.handle.direct_reads(&self.library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadTakenCopyChanges {
                generation,
                resource_id,
                target_id,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::RevisionChanges { changes } => Ok(*changes),
                _ => Err(SupervisorRequestError::Mismatched("a copy's changes")),
            }
        })
    }

    /// What the Library finds of a change Kitling stopped partway through.
    pub fn inspect_recovery(
        &self,
        operation_id: String,
        cx: &App,
    ) -> Task<Result<engine::recovery::RecoveryInspection, SupervisorRequestError>> {
        let Some(reads) = self.handle.direct_reads(&self.library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::InspectRecovery {
                generation,
                operation_id,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::RecoveryInspection { inspection, .. } => Ok(inspection),
                _ => Err(SupervisorRequestError::Mismatched("an inspection")),
            }
        })
    }

    pub fn read_eval_runs(
        &self,
        resource_id: ResourceId,
        limit: usize,
        cx: &App,
    ) -> Task<Result<Vec<EvalRunRecord>, SupervisorRequestError>> {
        let Some(reads) = self.handle.direct_reads(&self.library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadEvalRuns {
                generation,
                resource_id: Some(resource_id),
                limit,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::EvalRuns { runs } => Ok(runs),
                _ => Err(SupervisorRequestError::Mismatched("a run read")),
            }
        })
    }

    pub fn read_agent_eval_spent_today(
        &self,
        cx: &App,
    ) -> Task<Result<u64, SupervisorRequestError>> {
        let Some(runtime) = self.handle.registered_runtime(&self.library) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            runtime::agent_spend::spent_today(&runtime, &chrono::Local::now())
                .map(|spent| spent.tokens)
                .map_err(|error| SupervisorRequestError::Failed(error.to_string()))
        })
    }

    #[must_use]
    pub fn submit_eval_follow_up(
        &self,
        mutation: LibraryMutation,
    ) -> Option<Receiver<LibraryMutationUpdate>> {
        self.handle.submit_mutation(&self.library, mutation)
    }

    #[must_use]
    pub fn watch_library_changes(&self) -> Option<Receiver<()>> {
        self.handle.watch_library_changes(&self.library)
    }

    pub fn set_eval_checks(
        &self,
        resource_id: ResourceId,
        checks: engine::eval_records::EvalChecks,
        cx: &App,
    ) -> Task<Result<(), SupervisorRequestError>> {
        let Some(reads) = self.handle.direct_reads(&self.library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::SetEvalChecks {
                generation,
                resource_id,
                checks,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::EvalChecksRecorded {} => Ok(()),
                _ => Err(SupervisorRequestError::Mismatched("a checks write")),
            }
        })
    }

    pub fn read_eval_revision(
        &self,
        resource_id: ResourceId,
        revision_id: RevisionId,
        cx: &App,
    ) -> Task<Result<EvalRevision, SupervisorRequestError>> {
        let Some(reads) = self.handle.direct_reads(&self.library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadEvalRevision {
                generation,
                resource_id,
                revision_id,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::EvalRevision { revision } => Ok(*revision),
                _ => Err(SupervisorRequestError::Mismatched("a revision read")),
            }
        })
    }

    pub fn clear_eval_results(&self, cx: &App) -> Task<Result<usize, SupervisorRequestError>> {
        let Some(reads) = self.handle.direct_reads(&self.library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ClearEvalResults {
                generation,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::EvalResultsCleared { removed } => Ok(removed),
                _ => Err(SupervisorRequestError::Mismatched("an eval write")),
            }
        })
    }
}
