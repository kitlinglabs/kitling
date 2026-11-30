//! The Evals page's reads and the Library side of its runs (docs/evals-plan.md, Engine and
//! Runtime).
//!
//! The overview is an interactive read beside the query store (`runtime::evals::read_overview`):
//! storage lists the skills and each one's newest arms, each head Revision is read once for its
//! suite, Quality checks and committed results, and the engine builds the cards
//! (`engine::eval_overview`). A run is the runtime's eval service (`runtime::evals`): planned off
//! the foreground, then run on its own thread in the Library's eval lane and recorded whole; the
//! Library head never moves. Who runs what, and when, is `crate::eval_runs`.

use std::collections::BTreeMap;

use super::proposals::execute_direct;
use super::{LibraryRequestHandle, SupervisorRequestError};
use async_channel::Receiver;
use domain::eval_run::EvalRunId;
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::commands::{CommandResult, LibraryCommand};
use engine::eval_checks::EvalRunStart;
use engine::eval_estimate::PlannedWork;
use engine::eval_overview::EvalOverview;
use engine::eval_records::{EvalRevision, EvalRunRecord};
use engine::mutations::LibraryMutation;
use gpui::{App, AppContext as _, Task};
use runtime::evals::waits::RunBudget;
use runtime::evals::{
    EvalEnvironment, EvalRunEvent, EvalRunFailure, EvalRunFailureKind, SkippedHarness, WhenBusy,
};
use runtime::outcomes::LibraryMutationUpdate;
use runtime::preferences::eval_setup::EvalSetup;
use runtime::scheduling::eval_lane::RunningRun;

/// A run the Library started, or queued behind the run going.
pub struct StartedEvalRun {
    pub run_id: EvalRunId,
    /// Chosen harnesses that can't run here, and why.
    pub skipped: Vec<SkippedHarness>,
    /// Its first pass as planned: what it is expected to take while it waits its turn.
    pub first_pass: PlannedWork,
    /// Progress in order, ending with `EvalRunEvent::Finished`; nothing arrives while it is
    /// queued.
    pub events: Receiver<EvalRunEvent>,
    /// Closes once the run's thread is done.
    pub done: Receiver<()>,
}

impl LibraryRequestHandle {
    /// Reads everything the Evals page shows, with what a next run runs on (`context`) and the
    /// Library's loads up to `now_ms`.
    pub fn read_eval_overview(
        &self,
        baselines: BTreeMap<ResourceId, RevisionId>,
        context: engine::eval_reuse::RunContext,
        now_ms: i64,
        cx: &App,
    ) -> Task<Result<EvalOverview, SupervisorRequestError>> {
        let Some(runtime) = self.handle.registered_runtime(&self.library) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            runtime::evals::read_overview(&runtime, &baselines, &context, now_ms)
                .map_err(|error| SupervisorRequestError::Failed(error.to_string()))
        })
    }

    /// The harness Usage saw used most since `since_ms`; `None` when it saw none. Set up evals
    /// ticks it first.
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

    /// Plans `start` off the foreground (reading its versions and probing its harnesses), then
    /// starts it in the Library's eval lane, on a thread of its own, or queues it there behind
    /// the run going. Each harness runs on the eval's model for it, else `setup`'s; `budget` is
    /// the run's token budget, which may be raised while it goes.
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
            let plan = runtime::evals::plan_library(&runtime, &start, &setup, &environment)?;
            let skipped = plan.skipped.clone();
            let first_pass = plan.work.clone();
            let handle = runtime::evals::start(runtime, plan, environment, WhenBusy::Queue)?;
            Ok(StartedEvalRun {
                run_id: handle.run_id,
                skipped,
                first_pass,
                events: handle.events,
                done: handle.done,
            })
        })
    }

    /// Asks the Library's run `run_id` to stop, or takes it out of the queue; `false` when the
    /// lane neither runs nor queues it.
    #[must_use]
    pub fn cancel_eval_run(&self, run_id: &EvalRunId) -> bool {
        self.handle
            .registered_runtime(&self.library)
            .is_some_and(|runtime| runtime::evals::cancel(&runtime, run_id))
    }

    /// The run holding the Library's eval lane, whoever started it.
    #[must_use]
    pub fn running_eval_run(&self) -> Option<RunningRun> {
        self.handle
            .registered_runtime(&self.library)
            .and_then(|runtime| runtime.scheduler().eval_lane().current())
    }

    /// Wakes whenever a run of the Library starts, reaches a trial, or ends; closes once the
    /// Library closes.
    #[must_use]
    pub fn watch_eval_lane(&self) -> Option<Receiver<()>> {
        self.handle
            .registered_runtime(&self.library)
            .map(|runtime| runtime.scheduler().eval_lane().watch())
    }

    /// Admits a stand-in run, labelled `label`, to the Library's eval lane, as if an agent's run
    /// held it: verify scenarios show an agent's run in progress without running a harness.
    /// The lane is held until the admission drops.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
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

    /// What `revision_id` of `resource_id` changed from the version before it (Version
    /// history's open version).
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

    /// The newest recorded runs of `resource_id`, newest first.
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

    /// The tokens every agent's eval runs spent today, the user's local day.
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

    /// Submits what a finished check decided through the Library's write lane.
    #[must_use]
    pub fn submit_eval_follow_up(
        &self,
        mutation: LibraryMutation,
    ) -> Option<Receiver<LibraryMutationUpdate>> {
        self.handle.submit_mutation(&self.library, mutation)
    }

    /// Wakes whenever the Library changed; closes once it is no longer registered.
    #[must_use]
    pub fn watch_library_changes(&self) -> Option<Receiver<()>> {
        self.handle.watch_library_changes(&self.library)
    }

    /// Records the person's checks for `resource_id`.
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

    /// Reads the Revision `revision_id` of `resource_id` with its verified bytes: what the Add
    /// eval sheet drafts from and saves on top of.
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

    /// Deletes every eval result and transcript; check choices stay.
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
