//! Runs a plan: on the caller's thread, or in the Library's eval lane on one of its own.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use domain::eval_result::{Arm, TrialOutcome};
use domain::eval_run::{EvalRunId, EvalRunStatus};
use domain::eval_suite::{CaseId, TrialKind};
use domain::harness::HarnessId;
use engine::eval_checks::{CheckResult, RunSubject};
use engine::eval_estimate::PlannedWork;
use engine::eval_overview::RunTook;
use engine::eval_run::{EvalRunReport, ModelRefusal, RunPass, RunPause};
use engine::eval_trial::TryStep;
use eval_runner::probe::ProbeError;
use eval_runner::runner::{EvalProgress, run_eval};
use eval_runner::trial::ArmInput;

use super::EvalError;
use super::environment::EvalEnvironment;
use super::overview::read_trial_stats;
use super::plan::{
    EvalRunPlan, LibraryRun, OwnCases, SkippedHarness, plan_library_from, plan_own_cases,
};
use super::record::RunRecorder;
use super::waits::{RunWaiter, SignedOutRuns};
use crate::library::LibraryRuntime;
use crate::scheduling::eval_lane::RunLabel;

#[derive(Clone, Debug)]
pub struct EvalRunOutcome {
    pub report: EvalRunReport,
    pub status: EvalRunStatus,
}

/// Runs `plan` on the calling thread until done or `cancel` is set, reporting each trial to
/// `progress`. Its scratch folder is deleted afterwards. Nothing is recorded.
///
/// A usage limit or the environment's token budget pauses it until it may go on; a harness
/// that signs out pauses it too, or (`signed_out`) keeps that trial as "not logged in".
pub fn run(
    plan: &EvalRunPlan,
    environment: &EvalEnvironment,
    signed_out: SignedOutRuns,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(EvalProgress<'_>),
) -> EvalRunOutcome {
    let lookup = environment.lookup();
    let waiter = RunWaiter {
        seams: &environment.waits,
        env: &lookup,
        harnesses: &plan.request.harnesses,
        budget: &environment.budget,
        signed_out,
    };
    let report = run_eval(&plan.request, &lookup, &waiter, cancel, progress);
    if let Err(error) = std::fs::remove_dir_all(&plan.request.scratch)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove an eval scratch folder");
    }
    // A harness that refused its model fails every trial alike: the run failed.
    let status = if report.model_refusal().is_some() {
        EvalRunStatus::Failed
    } else if report.cancelled || report.out_of_dollars || cancel.load(Ordering::Relaxed) {
        EvalRunStatus::Cancelled
    } else if report
        .ran()
        .iter()
        .all(|trial| matches!(trial.outcome, TrialOutcome::Infrastructure { .. }))
    {
        EvalRunStatus::Failed
    } else {
        EvalRunStatus::Done
    };
    EvalRunOutcome { report, status }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalRunEvent {
    Begun {
        started_at_ms: i64,
    },
    Planned(PlannedPass),
    TrialStarted {
        /// 1-based, across the whole run: it never restarts at 1.
        number: usize,
        total: usize,
        harness: HarnessId,
        case_id: CaseId,
    },
    TrialFinished(FinishedTrial),
    Paused {
        pause: RunPause,
        at_ms: i64,
    },
    Resumed {
        at_ms: i64,
    },
    Finished(Result<EvalRunFinished, EvalRunFailure>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedPass {
    pub pass: RunPass,
    pub cases: usize,
    pub work: PlannedWork,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FinishedTrial {
    pub arm: Arm,
    pub harness: HarnessId,
    pub case_id: CaseId,
    pub trial_no: u32,
    pub kind: TrialKind,
    pub outcome: TrialOutcome,
    pub tokens: Option<u64>,
    /// What the harness said it cost, judges included.
    pub usd_micros: Option<u64>,
    pub duration_ms: u64,
    pub steps: Vec<TryStep>,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{detail}")]
pub struct EvalRunFailure {
    pub kind: EvalRunFailureKind,
    pub detail: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalRunFailureKind {
    Busy,
    Library,
    NotSaved,
    Skill,
    Stopped,
    Plan,
    NoHarness {
        reasons: Vec<String>,
    },
    /// A harness doesn't know the model the run asked it for (Change model).
    ModelRefused(ModelRefusal),
    UpToDate,
}

impl EvalRunFailure {
    #[must_use]
    pub fn stopped(detail: impl Into<String>) -> Self {
        Self {
            kind: EvalRunFailureKind::Stopped,
            detail: detail.into(),
        }
    }
}

impl From<EvalError> for EvalRunFailure {
    fn from(error: EvalError) -> Self {
        let kind = match &error {
            EvalError::Lane(_) => EvalRunFailureKind::Busy,
            EvalError::Library(_) | EvalError::LibraryBusy(_) => EvalRunFailureKind::Library,
            EvalError::NotSaved(_) => EvalRunFailureKind::NotSaved,
            EvalError::NoHarness { skipped } => EvalRunFailureKind::NoHarness {
                reasons: skipped.iter().map(cannot_run).collect(),
            },
            EvalError::Skill(_) => EvalRunFailureKind::Skill,
            EvalError::Thread(_) | EvalError::OutOfDollars => EvalRunFailureKind::Stopped,
            EvalError::UpToDate => EvalRunFailureKind::UpToDate,
            EvalError::ModelRefused(refusal) => EvalRunFailureKind::ModelRefused(refusal.clone()),
            EvalError::NoTests
            | EvalError::UnknownCase(_)
            | EvalError::NoIncomingUpdate
            | EvalError::NotALibraryRun
            | EvalError::Probe(_)
            | EvalError::Draft(_) => EvalRunFailureKind::Plan,
        };
        Self {
            kind,
            detail: error.to_string(),
        }
    }
}

/// Why `skipped` can't run here, as a sentence's clause: "Codex isn't installed".
fn cannot_run(skipped: &SkippedHarness) -> String {
    let name = crate::harness_catalog::display_name(skipped.harness);
    match &skipped.reason {
        ProbeError::NotInstalled { .. } => format!("{name} isn't installed"),
        ProbeError::TooOld { found, minimum, .. } => {
            format!("{name} {found} is older than {minimum}, the oldest version it runs on")
        }
        ProbeError::NoHeadlessMode { .. } => format!("{name} can't run evals yet"),
        ProbeError::VersionCommand { .. } | ProbeError::VersionUnreadable { .. } => {
            format!("{name}'s version couldn't be read")
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EvalRunFinished {
    pub status: EvalRunStatus,
    pub trials: usize,
    pub check: CheckResult,
    pub subject: RunSubject,
    pub took: RunTook,
}

pub struct EvalRunHandle {
    pub run_id: EvalRunId,
    pub events: async_channel::Receiver<EvalRunEvent>,
    /// Never carries a message; it closes once the run's thread is done, so a host can wait for
    /// the run to end (on quit) without taking its progress.
    pub done: async_channel::Receiver<()>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WhenBusy {
    Refuse,
    Queue,
}

/// Starts `plan` on its Library (`StartEvalRun`): admits it to the eval lane, or queues it
/// there (`when_busy`), and runs it on a thread of its own once it has the lane.
///
/// The run is recorded as it goes: `running` before the first trial, each trial as it ends
/// (then [`EvalRunEvent::TrialFinished`]), and its status at the end. A run the person cancels
/// keeps its finished trials; one cut short by a quit keeps them too and reads as interrupted
/// later ([`read_overview`](super::overview::read_overview)). A queued run sends nothing until it
/// has the lane ([`EvalRunEvent::Begun`]); one cancelled while queued ends with a
/// [`EvalRunFailureKind::Busy`] failure and records nothing. A usage limit, a sign-out (the person's runs only) and the
/// environment's token budget pause the run ([`EvalRunEvent::Paused`], also on the lane). A
/// before-update check that lets its update apply runs the update's [`OwnCases`] next, on the
/// same lane and progress, recorded as a run of their own; [`EvalRunEvent::Finished`] still
/// says what the check found.
pub fn start(
    runtime: Arc<LibraryRuntime>,
    plan: EvalRunPlan,
    environment: EvalEnvironment,
    when_busy: WhenBusy,
) -> Result<EvalRunHandle, EvalError> {
    let Some(target) = plan.library.clone() else {
        return Err(EvalError::NotALibraryRun);
    };
    if plan.is_up_to_date() {
        return Err(EvalError::UpToDate);
    }
    let mut plan = plan;
    if environment.budget.get().is_some() {
        plan.request.expected_trial_tokens = expected_trial_tokens(&runtime, &plan, &target);
    }
    let run_id = EvalRunId::try_new(uuid::Uuid::new_v4().to_string())
        .map_err(|error| EvalError::Library(error.message))?;
    let label = RunLabel {
        started_by: target.started_by.clone(),
        skill: match plan.subject() {
            Some(ArmInput::Revision { resource, .. }) => resource.slug.as_str().to_owned(),
            _ => String::new(),
        },
        resource_id: Some(target.resource_id.clone()),
    };
    let lane = runtime.scheduler().eval_lane().clone();
    let admitting = match when_busy {
        WhenBusy::Refuse => Admitting::Now(lane.admit(run_id.clone(), label)?),
        WhenBusy::Queue => {
            let queued = lane.enqueue(run_id.clone(), label)?;
            if lane.running().as_ref() == Some(&run_id) {
                Admitting::Now(queued.wait()?)
            } else {
                Admitting::Queued(queued)
            }
        }
    };
    // Nobody watches an agent's run closely enough to sign a harness in for it.
    let signed_out = if target.started_by.is_some() {
        SignedOutRuns::KeepTrial
    } else {
        SignedOutRuns::Pause
    };
    let (sender, events) = async_channel::unbounded();
    let (thread_done, done) = async_channel::bounded::<()>(1);
    let thread_run_id = run_id.clone();
    let spawned = std::thread::Builder::new()
        .name("kitling-eval-run".to_owned())
        .spawn(move || {
            // Dropped when the thread ends, however it ends, which closes `done`.
            let _done = thread_done;
            let (admission, plan) = match admitting {
                Admitting::Now(admission) => (admission, plan),
                Admitting::Queued(queued) => match queued.wait() {
                    // It waited behind another run, maybe of the same skill: planned again now,
                    // what that run stored is reused rather than run twice.
                    Ok(admission) => match replanned(&runtime, plan, &environment) {
                        Ok(plan) => (admission, plan),
                        Err(error) => {
                            drop(admission);
                            let _ = sender
                                .try_send(EvalRunEvent::Finished(Err(EvalRunFailure::from(error))));
                            return;
                        }
                    },
                    Err(refusal) => {
                        let _ = sender.try_send(EvalRunEvent::Finished(Err(EvalRunFailure::from(
                            EvalError::Lane(refusal),
                        ))));
                        return;
                    }
                },
            };
            let going = Going {
                runtime: &runtime,
                environment: &environment,
                signed_out,
                admission: &admission,
                sender: &sender,
            };
            let finished = going.run(&plan, &target, thread_run_id, Announce::Begun);
            // A check that lets its update apply runs the update's own cases next, as their
            // own run; what they find never decides it.
            if let (Ok(check), Some(own)) = (&finished, &plan.own_cases)
                && check.check.lets_update_apply(check.status)
                && !admission.cancel_flag().load(Ordering::Relaxed)
            {
                going.run_own_cases(own);
            }
            // The lane passes on before the last event, so the next queued run starts at once.
            drop(admission);
            let _ = sender.try_send(EvalRunEvent::Finished(
                finished.map_err(EvalRunFailure::from),
            ));
        });
    if let Err(error) = spawned {
        // A queued run whose thread never started must not hold its place.
        let _ = lane.cancel(&run_id);
        return Err(EvalError::Thread(error.to_string()));
    }
    Ok(EvalRunHandle {
        run_id,
        events,
        done,
    })
}

/// The tokens one of `plan`'s first-pass trials is expected to use, judges included, from the
/// Library's measured trials: what a trial reserves of a run's token budget before any of its
/// own has ended. `None` when the trials can't be read.
pub(super) fn expected_trial_tokens(
    runtime: &LibraryRuntime,
    plan: &EvalRunPlan,
    target: &LibraryRun,
) -> Option<u64> {
    let stats = read_trial_stats(runtime)
        .inspect_err(|error| tracing::warn!(%error, "no trial estimate for the token budget"))
        .ok()?;
    let estimate = engine::eval_estimate::estimate(
        &plan.work,
        &stats,
        &target.resource_id,
        plan.request.parallelism,
    );
    let trials = u64::from(estimate.trials).max(1);
    Some(estimate.tokens.low.midpoint(estimate.tokens.high) / trials)
}

fn replanned(
    runtime: &LibraryRuntime,
    plan: EvalRunPlan,
    environment: &EvalEnvironment,
) -> Result<EvalRunPlan, EvalError> {
    let Some(replan) = plan
        .replan
        .as_ref()
        .filter(|replan| replan.start.stored == engine::eval_checks::StoredResults::Reuse)
    else {
        return Ok(plan);
    };
    let again = plan_library_from(
        runtime,
        &replan.start,
        replan.suite_from.as_ref(),
        &replan.setup,
        environment,
    )?;
    if again.is_up_to_date() {
        return Err(EvalError::UpToDate);
    }
    // The run keeps its target (who started it and why) and what a trial is expected to use.
    let mut again = EvalRunPlan {
        library: plan.library,
        ..again
    };
    again.request.expected_trial_tokens = plan.request.expected_trial_tokens;
    Ok(again)
}

enum Admitting {
    Now(crate::scheduling::eval_lane::EvalAdmission),
    Queued(crate::scheduling::eval_lane::QueuedRun),
}

pub(super) struct Going<'a> {
    runtime: &'a LibraryRuntime,
    environment: &'a EvalEnvironment,
    signed_out: SignedOutRuns,
    admission: &'a crate::scheduling::eval_lane::EvalAdmission,
    sender: &'a async_channel::Sender<EvalRunEvent>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Announce {
    Begun,
    Quietly,
}

impl Going<'_> {
    fn run(
        &self,
        plan: &EvalRunPlan,
        target: &LibraryRun,
        run_id: EvalRunId,
        announce: Announce,
    ) -> Result<EvalRunFinished, EvalError> {
        let Self {
            runtime,
            environment,
            signed_out,
            admission,
            sender,
        } = *self;
        // Listed as live before it is recorded running, so an overview read meanwhile never
        // takes it for a run a quit left behind.
        admission.recording(&run_id);
        let mut recorder = RunRecorder::begin(runtime, plan, target, run_id)?;
        if announce == Announce::Begun {
            let _ = sender.try_send(EvalRunEvent::Begun {
                started_at_ms: recorder.started_at_ms,
            });
        }
        let cancel = admission.cancel_flag();
        let outcome = run(
            plan,
            environment,
            signed_out,
            cancel,
            &mut |event| match event {
                EvalProgress::Planned { pass, cases, work } => {
                    let _ =
                        sender.try_send(EvalRunEvent::Planned(PlannedPass { pass, cases, work }));
                }
                EvalProgress::TrialStarted {
                    number,
                    total,
                    case_id,
                    harness,
                } => {
                    admission.reached((number, total), harness, case_id);
                    let _ = sender.try_send(EvalRunEvent::TrialStarted {
                        number,
                        total,
                        harness,
                        case_id: case_id.clone(),
                    });
                }
                EvalProgress::TrialFinished {
                    record,
                    transcript,
                    spent,
                } => {
                    match recorder.record(record, transcript, spent) {
                        Ok(trial) => {
                            let _ = sender.try_send(EvalRunEvent::TrialFinished(trial));
                        }
                        // A run that can't keep its trials stops spending on them.
                        Err(error) => {
                            recorder.failed.get_or_insert_with(|| not_saved(error));
                            cancel.store(true, Ordering::Relaxed);
                        }
                    }
                }
                EvalProgress::Paused(pause) => {
                    admission.paused(Some(pause.clone()));
                    let _ = sender.try_send(EvalRunEvent::Paused {
                        pause,
                        at_ms: environment.waits.now_ms(),
                    });
                }
                EvalProgress::Resumed => {
                    admission.paused(None);
                    let _ = sender.try_send(EvalRunEvent::Resumed {
                        at_ms: environment.waits.now_ms(),
                    });
                }
            },
        );
        recorder.finish(&outcome).map_err(not_saved)
    }

    fn run_own_cases(&self, own: &OwnCases) {
        let ran = plan_own_cases(self.runtime, own, self.environment).and_then(|plan| {
            let Some((plan, target)) =
                plan.and_then(|plan| plan.library.clone().map(|target| (plan, target)))
            else {
                return Ok(());
            };
            let run_id = EvalRunId::try_new(uuid::Uuid::new_v4().to_string())
                .map_err(|error| EvalError::Library(error.message))?;
            self.run(&plan, &target, run_id, Announce::Quietly)
                .map(|_| ())
        });
        if let Err(error) = ran {
            tracing::warn!(%error, "the update's own cases couldn't run");
        }
    }
}

fn not_saved(error: EvalError) -> EvalError {
    match error {
        EvalError::Library(detail) | EvalError::LibraryBusy(detail) => EvalError::NotSaved(detail),
        other => other,
    }
}

#[must_use]
pub fn cancel(runtime: &LibraryRuntime, run_id: &EvalRunId) -> bool {
    runtime.scheduler().eval_lane().cancel(run_id)
}
