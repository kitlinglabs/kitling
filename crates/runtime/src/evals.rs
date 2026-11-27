//! Eval runs as one application service (docs/evals-plan.md, "Plan, then command" and Runtime).
//!
//! The desktop and `kitling eval` both run evals through here, so neither orchestrates a run:
//!
//! - **Plan** ([`plan_library`] for a Library's skill, the `PlanEvalRun` step; [`plan_folder`]
//!   for skill folders): reads the versions, builds the arms, probes the harnesses (one that
//!   can't run is listed in [`EvalRunPlan::skipped`], never silently dropped), sets up the
//!   model judge, and counts the trials of the first pass.
//! - **Start** ([`start`], `StartEvalRun`): admits the plan to the Library's eval lane
//!   (`scheduling::eval_lane`, one run per Library), then runs it on a thread of its own, never on
//!   an executor worker: a scratch folder deleted afterwards, every trial one at a time, the
//!   trials grouped into stored arms, the check result from the engine
//!   (`engine::eval_checks::run_check`), and the run recorded with `RecordEvalRun`. Progress
//!   arrives in order on the run's channel, which ends with [`EvalRunEvent::Finished`] and
//!   closes once the thread is done.
//! - **Cancel** ([`cancel`], `CancelEvalRun`): sets the run's flag in the lane; the run kills
//!   its current trial and records what finished as cancelled. Closing the Library cancels too.
//! - **Overview** ([`read_overview`]): the Evals page's cards, from the listed skills, each
//!   skill's newest arms, and each head Revision ([`loaded_head`]), read once per head.
//! - **Folder runs** ([`run`]) execute a plan on the caller's thread with nothing recorded:
//!   `kitling eval <folder>` has no Library. [`write_results`] writes its counts-only records.
//!
//! These are runtime operations rather than rows of the engine's command table: a command runs
//! inside the coordinator against the storage Adapter, which cannot reach the headless runner,
//! and a run of several minutes would hold one of the coordinator's per-lane admissions. The
//! same holds for git source checks (`crate::sources`). The protocol reaches them through the
//! host's eval requests (`crate::host`, `eval_*`), which start a run and long-poll it rather
//! than stream its progress.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use domain::eval_result::{Arm, EvalResultV1, TrialOutcome};
use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger};
use domain::eval_suite::{CaseId, EvalCase, EvalSuite, SuiteDigest};
use domain::eval_suite_reader::{DraftCase, DraftKind};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::commands::{CommandResult, LibraryCommand};
use engine::eval_checks::{CheckResult, EvalRunStart, RunSubject, run_check};
use engine::eval_overview::{EvalOverview, LoadedHead, LoadedSkill, SuiteError, build_overview};
use engine::eval_records::{
    EvalArmRecord, EvalRevision, EvalRunRecord, EvalTrialRecord, Transcript,
};
use engine::eval_run::{EvalRunReport, TrialRecord, compared_arms};
use engine::eval_summary::{EvalSummary, SummaryInput, summarize};
use engine::operation::Actor;
use eval_runner::arm::{
    SkillLoadError, SkillUnderEval, from_revision, revision_arm_and_suite, revision_facts,
};
use eval_runner::probe::{HarnessSetup, ProbeError, probe};
use eval_runner::runner::{ConfirmChanged, EvalProgress, EvalRunRequest, run_eval};
use eval_runner::trial::ArmInput;
use harnesses::trial::Env;

use crate::library::LibraryRuntime;
use crate::scheduling::eval_lane::EvalLaneRefusal;

/// Reads one environment variable.
type Lookup = dyn Fn(&str) -> Option<OsString> + Send + Sync;

/// How a harness is probed: `probe` with the environment's lookup in production.
type Probe = dyn Fn(HarnessId, Env<'_>) -> Result<HarnessSetup, ProbeError> + Send + Sync;

/// What a run reads from the machine: environment variables (the child's allowlist, `PATH` and
/// `HOME` for finding harnesses), how harnesses are probed, and where scratch folders go.
#[derive(Clone)]
pub struct EvalEnvironment {
    lookup: Arc<Lookup>,
    probe: Arc<Probe>,
    scratch_root: PathBuf,
}

impl EvalEnvironment {
    /// This process's environment and temporary folder.
    #[must_use]
    pub fn of_process() -> Self {
        Self {
            lookup: Arc::new(|name| std::env::var_os(name)),
            probe: Arc::new(probe),
            scratch_root: std::env::temp_dir(),
        }
    }

    /// An environment whose harnesses are `setups` (any other is not installed), with no
    /// variables but `PATH`, and scratch folders under `scratch_root`: how tests and embedders
    /// run trials against stand-in harnesses.
    #[must_use]
    pub fn with_harnesses(setups: Vec<HarnessSetup>, scratch_root: PathBuf) -> Self {
        Self {
            lookup: Arc::new(|name| (name == "PATH").then(|| "/usr/bin:/bin".into())),
            probe: Arc::new(move |harness, _| {
                setups
                    .iter()
                    .find(|setup| setup.harness == harness)
                    .cloned()
                    .ok_or_else(|| ProbeError::NotInstalled {
                        harness,
                        command: harness.wire_value().to_owned(),
                    })
            }),
            scratch_root,
        }
    }

    fn lookup(&self) -> impl Fn(&str) -> Option<OsString> + '_ {
        |name| (self.lookup)(name)
    }
}

/// Why a run can't be planned or started.
#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    /// The version under test has no `evals/` cases.
    #[error("this version has no tests: add cases under evals/")]
    NoTests,
    /// A chosen case isn't in the suite.
    #[error("there is no case {0}")]
    UnknownCase(CaseId),
    /// No chosen harness can run trials here; each says why.
    #[error("no harness here can run the tests")]
    NoHarness { skipped: Vec<SkippedHarness> },
    /// A before-update check found no update waiting.
    #[error("no update waits for this skill")]
    NoIncomingUpdate,
    /// A version's files don't make a skill, or its tests can't be read.
    #[error(transparent)]
    Skill(#[from] SkillLoadError),
    /// The Library refused a read or the record.
    #[error("{0}")]
    Library(String),
    /// A run is already going for this Library, or it closed.
    #[error(transparent)]
    Lane(#[from] EvalLaneRefusal),
    /// The plan has no Library skill to record (a folder plan); folder plans run with [`run`].
    #[error("a folder plan has no Library to record into")]
    NotALibraryRun,
    /// The run's thread couldn't start.
    #[error("the run couldn't start: {0}")]
    Thread(String),
    /// Claude Code, which drafts cases, can't run here.
    #[error(transparent)]
    Probe(#[from] ProbeError),
    /// Claude Code didn't draft cases.
    #[error(transparent)]
    Draft(#[from] eval_runner::helper::HelperError),
}

/// A harness that can't run trials here, and why.
#[derive(Clone, Debug)]
pub struct SkippedHarness {
    pub harness: HarnessId,
    pub reason: ProbeError,
}

/// What a run tests besides the versions: shared by both kinds of plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRunOptions {
    pub harnesses: Vec<HarnessId>,
    /// The tests to run; empty runs every test.
    pub cases: Vec<CaseId>,
    pub trials: NonZeroU32,
    pub timeout: Duration,
    /// The most a trial may spend, in USD, for a harness with a spending cap.
    pub budget_usd: Option<String>,
}

/// The Library skill a plan runs, and how its record is labelled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryRun {
    pub resource_id: ResourceId,
    pub trigger: EvalTrigger,
    /// The agent that started it (`agent:<name>`); `None` for the user's runs.
    pub started_by: Option<String>,
    pub subject: RunSubject,
}

/// A run, ready to start: `PlanEvalRun`'s answer.
pub struct EvalRunPlan {
    /// What the runner executes: the suite, the arms (baseline first), the harnesses that can
    /// run, the cases, trials, timeout, budget and judge.
    pub request: EvalRunRequest,
    /// Chosen harnesses that can't run here, and why.
    pub skipped: Vec<SkippedHarness>,
    /// Trials in the first pass; a changed case gets confirm trials on top.
    pub first_pass_trials: usize,
    /// Where the run is recorded; `None` for a folder run.
    pub library: Option<LibraryRun>,
}

impl EvalRunPlan {
    /// The arms as stored.
    #[must_use]
    pub fn stored_arms(&self) -> Vec<Arm> {
        self.request.arms.iter().map(ArmInput::arm).collect()
    }

    /// The version under test: the later of the two compared versions, else the first
    /// version.
    #[must_use]
    pub fn subject(&self) -> Option<&ArmInput> {
        let mut revisions = self
            .request
            .arms
            .iter()
            .filter(|arm| matches!(arm, ArmInput::Revision { .. }));
        let first = revisions.next();
        revisions.next().or(first)
    }

    /// The version `subject` is compared with, when the run compares two.
    #[must_use]
    pub fn baseline(&self) -> Option<&ArmInput> {
        let mut revisions = self
            .request
            .arms
            .iter()
            .filter(|arm| matches!(arm, ArmInput::Revision { .. }));
        let first = revisions.next();
        revisions.next().and(first)
    }

    fn harness_ids(&self) -> Vec<HarnessId> {
        self.request
            .harnesses
            .iter()
            .map(|setup| setup.harness)
            .collect()
    }

    /// What `report` says about the subject: its score, Quality, Security, uplift and, when
    /// two versions ran, each case's change.
    #[must_use]
    pub fn summary(&self, report: &EvalRunReport) -> EvalSummary {
        let subject = self.subject();
        let baseline = self.baseline();
        let subject_arm = subject.map_or(Arm::NoSkill, ArmInput::arm);
        let baseline_arm = baseline.map(ArmInput::arm);
        let facts = subject.and_then(revision_facts);
        let baseline_facts = baseline.and_then(revision_facts);
        summarize(&SummaryInput {
            quality: facts
                .as_ref()
                .map(|facts| facts.quality.clone())
                .unwrap_or_default(),
            baseline_quality: baseline_facts.as_ref().map(|facts| facts.quality.clone()),
            security: facts
                .as_ref()
                .map_or(engine::eval_scoring::SecurityLevel::None, |facts| {
                    facts.security
                }),
            idle_tokens: facts.as_ref().and_then(|facts| facts.idle_tokens),
            baseline_idle_tokens: baseline_facts.as_ref().and_then(|facts| facts.idle_tokens),
            runs: report.harness_runs(
                &self.harness_ids(),
                &subject_arm,
                baseline_arm.as_ref(),
                self.request.suite.digest(),
            ),
            initial_trials: self.request.trials,
        })
    }

    /// Whether the run found a regression ([`run_check`]).
    #[must_use]
    pub fn check(&self, report: &EvalRunReport) -> CheckResult {
        run_check(
            report,
            &self.stored_arms(),
            &self.harness_ids(),
            self.request.suite.digest(),
            self.request.trials,
        )
    }
}

/// Plans a run of skill folders: `current`, against `baseline` when given, and without the
/// skill when `uplift`.
///
/// # Errors
///
/// Returns why the run can't go: no tests, a case the suite doesn't have, or no harness that
/// can run.
pub fn plan_folder(
    current: &SkillUnderEval,
    baseline: Option<&SkillUnderEval>,
    uplift: bool,
    options: &EvalRunOptions,
    environment: &EvalEnvironment,
) -> Result<EvalRunPlan, EvalError> {
    let suite = current.suite.clone().ok_or(EvalError::NoTests)?;
    if let Some(missing) = options.cases.iter().find(|case| suite.case(case).is_none()) {
        return Err(EvalError::UnknownCase(missing.clone()));
    }
    let mut arms: Vec<ArmInput> = baseline.iter().map(|skill| skill.arm.clone()).collect();
    arms.push(current.arm.clone());
    if uplift {
        arms.push(ArmInput::NoSkill);
    }
    plan_arms(suite, arms, options, None, environment)
}

/// Plans `start` on a Library skill (`PlanEvalRun`): its head against its baseline, or its
/// waiting update against its head. Cases the suite no longer has are left out.
///
/// # Errors
///
/// Returns why the run can't go: a version the Library can't read or that isn't a skill, no
/// tests, no waiting update, or no harness that can run.
pub fn plan_library(
    runtime: &LibraryRuntime,
    start: &EvalRunStart,
    environment: &EvalEnvironment,
) -> Result<EvalRunPlan, EvalError> {
    plan_library_from(runtime, start, None, environment)
}

/// Plans `start` as [`plan_library`] does, on the cases of `suite_from`.
///
/// `suite_from` is the published version: whatever the version under test carries, an
/// agent's attempt is graded on the published version's suite, and both versions run the same
/// cases (docs/mcp-agent-ux-plan.md, 5.3).
///
/// # Errors
///
/// Returns why the run can't go, as [`plan_library`] does; [`EvalError::NoTests`] when
/// `suite_from` has no cases.
pub fn plan_library_with_suite_of(
    runtime: &LibraryRuntime,
    start: &EvalRunStart,
    suite_from: &RevisionId,
    environment: &EvalEnvironment,
) -> Result<EvalRunPlan, EvalError> {
    plan_library_from(runtime, start, Some(suite_from), environment)
}

fn plan_library_from(
    runtime: &LibraryRuntime,
    start: &EvalRunStart,
    suite_from: Option<&RevisionId>,
    environment: &EvalEnvironment,
) -> Result<EvalRunPlan, EvalError> {
    let head = from_revision(read_revision(runtime, &start.resource_id, &start.head)?)?;
    let mut arms = Vec::new();
    let suite = match start.subject {
        RunSubject::Head => {
            if let Some(baseline) = &start.baseline {
                let baseline =
                    from_revision(read_revision(runtime, &start.resource_id, baseline)?)?;
                arms.push(baseline.arm);
            }
            let suite = head.suite.clone();
            arms.push(head.arm);
            suite
        }
        RunSubject::IncomingUpdate => {
            let incoming = read_incoming(runtime, &start.resource_id, &head)?;
            // The update's own tests decide, as they will once it applies.
            let suite = incoming.suite.clone().or_else(|| head.suite.clone());
            arms.push(head.arm);
            arms.push(incoming.arm);
            suite
        }
    };
    let suite = match suite_from {
        Some(revision) if *revision == start.head => suite,
        Some(revision) => {
            from_revision(read_revision(runtime, &start.resource_id, revision)?)?.suite
        }
        None => suite,
    }
    .ok_or(EvalError::NoTests)?;
    if start.uplift {
        arms.push(ArmInput::NoSkill);
    }
    let options = EvalRunOptions {
        harnesses: start.harnesses.clone(),
        cases: start
            .cases
            .iter()
            .filter(|case| suite.case(case).is_some())
            .cloned()
            .collect(),
        trials: NonZeroU32::new(start.trials).unwrap_or(NonZeroU32::MIN),
        timeout: eval_runner::runner::DEFAULT_TRIAL_TIMEOUT,
        budget_usd: None,
    };
    let library = LibraryRun {
        resource_id: start.resource_id.clone(),
        trigger: start.trigger,
        started_by: None,
        subject: start.subject,
    };
    plan_arms(suite, arms, &options, Some(library), environment)
}

fn plan_arms(
    suite: EvalSuite,
    arms: Vec<ArmInput>,
    options: &EvalRunOptions,
    library: Option<LibraryRun>,
    environment: &EvalEnvironment,
) -> Result<EvalRunPlan, EvalError> {
    let lookup = environment.lookup();
    let mut harnesses = Vec::new();
    let mut skipped = Vec::new();
    for &harness in &options.harnesses {
        match (environment.probe)(harness, &lookup) {
            Ok(setup) => harnesses.push(setup),
            Err(reason) => skipped.push(SkippedHarness { harness, reason }),
        }
    }
    if harnesses.is_empty() {
        return Err(EvalError::NoHarness { skipped });
    }
    let stored: Vec<Arm> = arms.iter().map(ArmInput::arm).collect();
    let selected: Vec<&EvalCase> = suite
        .cases()
        .iter()
        .filter(|case| options.cases.is_empty() || options.cases.contains(&case.id))
        .collect();
    let trials = options.trials.get();
    let first_pass_trials =
        engine::eval_run::plan(harnesses.len(), &stored, &selected, 1, trials).len();
    let judge = judge(&suite, environment, &lookup);
    Ok(EvalRunPlan {
        request: EvalRunRequest {
            arms,
            harnesses,
            cases: options.cases.clone(),
            trials,
            confirm: if compared_arms(&stored).is_some() {
                ConfirmChanged::Yes
            } else {
                ConfirmChanged::No
            },
            timeout: options.timeout,
            budget_usd: options.budget_usd.clone(),
            scratch: environment
                .scratch_root
                .join(format!("kitling-eval-{}", uuid::Uuid::new_v4().simple())),
            judge,
            suite,
        },
        skipped,
        first_pass_trials,
        library,
    })
}

/// What a run produced, and how it ended.
#[derive(Clone, Debug)]
pub struct EvalRunOutcome {
    pub report: EvalRunReport,
    pub status: EvalRunStatus,
}

/// Runs `plan` on the calling thread until done or `cancel` is set, reporting each trial to
/// `progress`. Its scratch folder is deleted afterwards. Nothing is recorded.
pub fn run(
    plan: &EvalRunPlan,
    environment: &EvalEnvironment,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(EvalProgress<'_>),
) -> EvalRunOutcome {
    let lookup = environment.lookup();
    let report = run_eval(&plan.request, &lookup, cancel, progress);
    if let Err(error) = std::fs::remove_dir_all(&plan.request.scratch)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove an eval scratch folder");
    }
    let status = if report.cancelled || cancel.load(Ordering::Relaxed) {
        EvalRunStatus::Cancelled
    } else if report
        .trials
        .iter()
        .all(|trial| matches!(trial.outcome, TrialOutcome::Infrastructure { .. }))
    {
        EvalRunStatus::Failed
    } else {
        EvalRunStatus::Done
    };
    EvalRunOutcome { report, status }
}

/// What a run on a Library sends, in order: each trial as it starts, then how the run ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalRunEvent {
    /// "Try 7 of 20 · Codex".
    TrialStarted {
        /// 1-based within its pass.
        number: usize,
        total: usize,
        harness: HarnessId,
        case_id: CaseId,
    },
    /// The run ended; the channel closes after this.
    Finished(Result<EvalRunFinished, EvalRunFailure>),
}

/// Why a run on a Library ended without a result. `Clone`, so every follower of the run sees
/// it; [`kind`](Self::kind) says what failed and the message is the [`EvalError`]'s.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{detail}")]
pub struct EvalRunFailure {
    pub kind: EvalRunFailureKind,
    pub detail: String,
}

/// What kind of failure ended a run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvalRunFailureKind {
    /// Another run held the lane, or the lane closed.
    Busy,
    /// The Library refused a read or the record.
    Library,
    /// The version's files or tests couldn't be loaded.
    Skill,
    /// The run's thread couldn't start, or ended without saying how.
    Stopped,
    /// The plan, its cases, or its harnesses couldn't run.
    Plan,
}

impl EvalRunFailure {
    /// A run that stopped without saying how it ended.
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
            EvalError::Library(_) => EvalRunFailureKind::Library,
            EvalError::Skill(_) => EvalRunFailureKind::Skill,
            EvalError::Thread(_) => EvalRunFailureKind::Stopped,
            EvalError::NoTests
            | EvalError::UnknownCase(_)
            | EvalError::NoHarness { .. }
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

/// How a run on a Library ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EvalRunFinished {
    pub status: EvalRunStatus,
    /// Trials that ran, a cancelled one included.
    pub trials: usize,
    pub check: CheckResult,
    /// What was tested, for the check's follow-up (`CheckResult::follow_up`).
    pub subject: RunSubject,
}

/// A started run on a Library.
pub struct EvalRunHandle {
    pub run_id: EvalRunId,
    /// Progress in order, ending with [`EvalRunEvent::Finished`]. It closes once the run's
    /// thread is done.
    pub events: async_channel::Receiver<EvalRunEvent>,
    /// Never carries a message; it closes once the run's thread is done, so a host can wait for
    /// the run to end (on quit) without taking its progress.
    pub done: async_channel::Receiver<()>,
}

/// Starts `plan` on its Library (`StartEvalRun`): admits it to the eval lane and runs it on a
/// thread of its own, then records it.
///
/// # Errors
///
/// Returns [`EvalError::Lane`] while another run of the Library goes or once it closed,
/// [`EvalError::NotALibraryRun`] for a folder plan, or [`EvalError::Thread`].
pub fn start(
    runtime: Arc<LibraryRuntime>,
    plan: EvalRunPlan,
    environment: EvalEnvironment,
) -> Result<EvalRunHandle, EvalError> {
    let Some(target) = plan.library.clone() else {
        return Err(EvalError::NotALibraryRun);
    };
    let run_id = EvalRunId::try_new(uuid::Uuid::new_v4().to_string())
        .map_err(|error| EvalError::Library(error.message))?;
    let label = crate::scheduling::eval_lane::RunLabel {
        started_by: target.started_by.clone(),
        skill: match plan.subject() {
            Some(ArmInput::Revision { resource, .. }) => resource.slug.as_str().to_owned(),
            _ => String::new(),
        },
        resource_id: Some(target.resource_id.clone()),
    };
    let admission = runtime
        .scheduler()
        .eval_lane()
        .admit(run_id.clone(), label)?;
    let (sender, events) = async_channel::unbounded();
    let (thread_done, done) = async_channel::bounded::<()>(1);
    let thread_run_id = run_id.clone();
    std::thread::Builder::new()
        .name("kitling-eval-run".to_owned())
        .spawn(move || {
            // Dropped when the thread ends, however it ends, which closes `done`.
            let _done = thread_done;
            let started_at_ms = now_ms();
            let outcome = run(&plan, &environment, admission.cancel_flag(), &mut |event| {
                if let EvalProgress::TrialStarted {
                    number,
                    total,
                    case_id,
                    harness,
                } = event
                {
                    admission.reached((number, total), harness, case_id);
                    let _ = sender.try_send(EvalRunEvent::TrialStarted {
                        number,
                        total,
                        harness,
                        case_id: case_id.clone(),
                    });
                }
            });
            let finished = record(
                &runtime,
                &plan,
                &target,
                thread_run_id,
                started_at_ms,
                outcome,
            );
            // The lane frees before the last event, so whoever reads it can start the next run.
            drop(admission);
            let _ = sender.try_send(EvalRunEvent::Finished(
                finished.map_err(EvalRunFailure::from),
            ));
        })
        .map_err(|error| EvalError::Thread(error.to_string()))?;
    Ok(EvalRunHandle {
        run_id,
        events,
        done,
    })
}

/// Asks the Library's run `run_id` to stop (`CancelEvalRun`); `false` when it isn't the run
/// going.
#[must_use]
pub fn cancel(runtime: &LibraryRuntime, run_id: &EvalRunId) -> bool {
    runtime.scheduler().eval_lane().cancel(run_id)
}

/// Records `outcome` with `RecordEvalRun`, unless no trial ran.
fn record(
    runtime: &LibraryRuntime,
    plan: &EvalRunPlan,
    target: &LibraryRun,
    run_id: EvalRunId,
    started_at_ms: i64,
    outcome: EvalRunOutcome,
) -> Result<EvalRunFinished, EvalError> {
    let finished = EvalRunFinished {
        status: outcome.status,
        trials: outcome.report.trials.len(),
        check: plan.check(&outcome.report),
        subject: target.subject,
    };
    if finished.trials == 0 {
        return Ok(finished);
    }
    let record = EvalRunRecord {
        run_id,
        resource_id: target.resource_id.clone(),
        started_at_ms,
        finished_at_ms: now_ms().max(started_at_ms),
        trigger: target.trigger,
        started_by: target.started_by.clone(),
        status: outcome.status,
        arms: arm_records(outcome.report.trials, plan.request.suite.digest()),
    };
    match execute(runtime, |generation| LibraryCommand::RecordEvalRun {
        generation,
        record: Box::new(record),
    })? {
        CommandResult::EvalRunRecorded { .. } => Ok(finished),
        _ => Err(unexpected("an eval write")),
    }
}

/// Groups a run's trials into stored arms, one per (arm, harness), in the order the run first
/// reached each: the baseline before the head, as the run tested them.
fn arm_records(trials: Vec<TrialRecord>, suite_digest: &SuiteDigest) -> Vec<EvalArmRecord> {
    let mut arms: Vec<EvalArmRecord> = Vec::new();
    for trial in trials {
        let index = arms
            .iter()
            .position(|arm| arm.arm == trial.arm && arm.harness == trial.harness)
            .unwrap_or_else(|| {
                arms.push(EvalArmRecord {
                    arm: trial.arm.clone(),
                    harness: trial.harness,
                    model: trial.model.clone(),
                    harness_version: trial.harness_version.clone(),
                    suite_digest: suite_digest.clone(),
                    trials: Vec::new(),
                });
                arms.len() - 1
            });
        arms[index].trials.push(EvalTrialRecord {
            steps: engine::eval_trial::try_steps(&trial.events),
            case_id: trial.case_id,
            trial_no: trial.trial_no,
            outcome: trial.outcome,
            metrics: trial.metrics,
            transcript: Transcript::recorded(trial.transcript),
        });
    }
    arms
}

/// Writes `report`'s counts-only records into `folder`'s `evals/results/`, one file per
/// Revision, each an array of canonical records. Returns the files written.
///
/// # Errors
///
/// Returns the first file that couldn't be written.
pub fn write_results(
    folder: &Path,
    plan: &EvalRunPlan,
    report: &EvalRunReport,
) -> std::io::Result<Vec<PathBuf>> {
    let ran_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let results = folder.join("evals/results");
    std::fs::create_dir_all(&results)?;
    let mut by_revision: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for record in report.results(
        plan.request.suite.digest(),
        &ran_at,
        env!("CARGO_PKG_VERSION"),
    ) {
        by_revision
            .entry(record.revision_id.as_str().replace(':', "-"))
            .or_default()
            .push(record.canonical().encode());
    }
    let mut written = Vec::new();
    for (revision, records) in by_revision {
        let path = results.join(format!("{revision}.json"));
        let mut text = String::from("[\n");
        for (index, record) in records.iter().enumerate() {
            let separator = if index + 1 < records.len() { "," } else { "" };
            let _ = writeln!(text, "  {record}{separator}");
        }
        text.push_str("]\n");
        std::fs::write(&path, text)?;
        written.push(path);
    }
    Ok(written)
}

/// The Evals overview's loaded heads, by Revision.
///
/// A Revision never changes, so a head read (and its bytes verified) once is not read again
/// while it stays a head; only the heads of the latest overview are kept.
#[derive(Default)]
pub struct HeadCache(Mutex<BTreeMap<RevisionId, LoadedSkill>>);

impl HeadCache {
    /// `revision_id` as loaded, read with `read` only when it isn't held. A read the Library
    /// couldn't answer (busy, closed, or refused) is not kept, so the next overview tries again.
    fn loaded(
        &self,
        revision_id: &RevisionId,
        read: impl FnOnce() -> Result<EvalRevision, EvalError>,
    ) -> LoadedSkill {
        if let Some(held) = self.heads().get(revision_id) {
            return held.clone();
        }
        let revision = match read() {
            Ok(revision) => revision,
            Err(error) => return Err(suite_error(&error)),
        };
        let loaded = loaded_head(revision).map_err(|error| skill_load_error(&error));
        self.heads().insert(revision_id.clone(), loaded.clone());
        loaded
    }

    /// Forgets every Revision but `heads`.
    fn keep_only(&self, heads: &BTreeSet<&RevisionId>) {
        self.heads()
            .retain(|revision_id, _| heads.contains(revision_id));
    }

    fn heads(&self) -> std::sync::MutexGuard<'_, BTreeMap<RevisionId, LoadedSkill>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Why a head couldn't be read, as a plain sentence with the raw text kept as detail.
fn suite_error(error: &EvalError) -> SuiteError {
    match error {
        EvalError::Skill(error) => skill_load_error(error),
        error => SuiteError {
            message: "Kitling couldn't read this version from your Library.".to_owned(),
            detail: error.to_string(),
        },
    }
}

/// A [`SkillLoadError`] as a plain sentence, with the raw text kept as detail.
fn skill_load_error(error: &SkillLoadError) -> SuiteError {
    let message = match error {
        SkillLoadError::Folder(_) => "Kitling couldn't read the skill's files.".to_owned(),
        SkillLoadError::NoEntrypoint => {
            "The skill has no SKILL.md, or SKILL.md isn't text.".to_owned()
        }
        SkillLoadError::Invalid(_) | SkillLoadError::Bundle(_) => {
            "The skill's files don't make a valid skill.".to_owned()
        }
        // The reader's own words stay under Details; the sentence names only the test.
        SkillLoadError::Suite(error) => error.case.as_ref().map_or_else(
            || "The tests under evals/ aren't in a form Kitling reads.".to_owned(),
            |case| format!("The test “{case}” under evals/ isn't in a form Kitling reads."),
        ),
    };
    SuiteError {
        message,
        detail: error.to_string(),
    }
}

/// Reads everything the Evals page shows: the listed skills, each one's newest arms, and each
/// head Revision (once per head, [`HeadCache`]), with `baselines` the person chose.
///
/// # Errors
///
/// Returns why the Library couldn't answer the listing or the runs. A head that can't be read
/// is that skill's card's error instead.
pub fn read_overview(
    runtime: &LibraryRuntime,
    baselines: &BTreeMap<ResourceId, RevisionId>,
) -> Result<EvalOverview, EvalError> {
    let CommandResult::EvalSkills { skills } = execute(runtime, |generation| {
        LibraryCommand::ReadEvalSkills { generation }
    })?
    else {
        return Err(unexpected("an eval read"));
    };
    let CommandResult::EvalLatestArms { arms } = execute(runtime, |generation| {
        LibraryCommand::ReadEvalLatestArms { generation }
    })?
    else {
        return Err(unexpected("an eval read"));
    };
    let cache = runtime.eval_heads();
    let mut loaded = BTreeMap::new();
    // Every listed skill's head is read: a skill with runs but no tests still has a Quality
    // score, and a skill with tests a suite. A skill with neither is only offered an eval.
    for skill in skills.iter().filter(|skill| skill.listed()) {
        let Some(head) = skill.head() else {
            continue;
        };
        let result = cache.loaded(&head.revision_id, || {
            read_revision(runtime, &skill.resource_id, &head.revision_id)
        });
        loaded.insert(skill.resource_id.clone(), result);
    }
    cache.keep_only(
        &skills
            .iter()
            .filter(|skill| skill.listed())
            .filter_map(|skill| skill.head().map(|head| &head.revision_id))
            .collect(),
    );
    Ok(build_overview(&skills, &arms, &loaded, baselines))
}

/// Drafts cases for the skill `name` from its `description`, for the Add eval sheet.
///
/// A read-only Claude Code run with no tools (`eval_runner::draft`) writes prompts that should
/// and shouldn't load the skill, and tasks each with one judged sentence. Every case is new
/// (`id: None`), for the person to edit before anything is saved. It blocks for up to a few
/// minutes: call it on a thread of its own; `cancel` stops it.
///
/// # Errors
///
/// Returns why nothing was drafted: Claude Code can't run here, or its run failed, was
/// cancelled, or answered without the schema.
pub fn draft_cases(
    environment: &EvalEnvironment,
    name: &str,
    description: &str,
    cancel: &AtomicBool,
) -> Result<Vec<DraftCase>, EvalError> {
    let lookup = environment.lookup();
    let helper = claude_helper(
        environment,
        eval_runner::judge::DEFAULT_JUDGE_MODEL,
        &lookup,
    )?;
    let drafted = eval_runner::draft::draft_tests(&helper, name, description, &lookup, cancel)?;
    let case = |prompt: &str, kind| DraftCase {
        id: None,
        prompt: prompt.to_owned(),
        kind,
    };
    let mut cases: Vec<DraftCase> = drafted
        .should
        .iter()
        .map(|prompt| case(prompt, DraftKind::ShouldLoad))
        .collect();
    cases.extend(
        drafted
            .should_not
            .iter()
            .map(|prompt| case(prompt, DraftKind::ShouldNotLoad)),
    );
    cases.extend(drafted.tasks.iter().map(|task| {
        case(
            &task.prompt,
            DraftKind::Task {
                passes_when: Some(task.passes_when.clone()),
            },
        )
    }));
    Ok(cases)
}

/// Claude Code on `model` for a question (a model judge, drafted cases), found the way the
/// environment finds harnesses, so a stand-in environment never reaches the real one.
fn claude_helper(
    environment: &EvalEnvironment,
    model: &str,
    lookup: Env<'_>,
) -> Result<eval_runner::helper::ClaudeHelper, ProbeError> {
    let setup = (environment.probe)(HarnessId::ClaudeCode, lookup)?;
    Ok(eval_runner::helper::ClaudeHelper {
        command: setup.command,
        model: model.to_owned(),
    })
}

/// The model judge a suite needs: `None` when no case is model-judged, or when Claude Code
/// can't run (its graders then stay ungraded).
fn judge(
    suite: &EvalSuite,
    environment: &EvalEnvironment,
    lookup: Env<'_>,
) -> Option<eval_runner::helper::ClaudeHelper> {
    if !suite.cases().iter().any(EvalCase::is_model_judged) {
        return None;
    }
    let model = suite
        .pins()
        .model_for(HarnessId::ClaudeCode)
        .unwrap_or(eval_runner::judge::DEFAULT_JUDGE_MODEL);
    claude_helper(environment, model, lookup)
        .inspect_err(|error| tracing::warn!(%error, "no model judge: llm graders stay ungraded"))
        .ok()
}

/// What the Evals overview shows of a skill's head Revision.
///
/// That is its suite, its Quality checks, Security level and idle cost, and the results
/// committed in its files. Tests that can't be read leave the rest: they are reported beside it.
///
/// # Errors
///
/// Returns why the Revision's files don't make a skill.
pub fn loaded_head(revision: EvalRevision) -> Result<LoadedHead, SkillLoadError> {
    let (arm, suite) = revision_arm_and_suite(revision)?;
    let committed = match &arm {
        ArmInput::Revision { bundle, .. } => {
            let files: Vec<(String, &[u8])> = bundle
                .files()
                .iter()
                .map(|file| (file.relative_path.clone(), file.content.as_slice()))
                .collect();
            committed_results(&files)
        }
        ArmInput::NoSkill => Vec::new(),
    };
    let (suite, suite_error) = match suite {
        Ok(suite) => (suite, None),
        Err(error) => (None, Some(skill_load_error(&SkillLoadError::Suite(error)))),
    };
    Ok(LoadedHead {
        facts: revision_facts(&arm),
        suite,
        suite_error,
        committed,
    })
}

/// The committed results in a skill's files: `evals/results/*.json`, each a record or an array
/// of records. A record that isn't a valid `EvalResultV1` is skipped, never trusted.
fn committed_results(files: &[(String, &[u8])]) -> Vec<(String, EvalResultV1)> {
    let mut records = Vec::new();
    for (path, bytes) in files {
        let Some(name) = path.strip_prefix("evals/results/") else {
            continue;
        };
        if name.contains('/')
            || !Path::new(name)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            continue;
        };
        let values = match value {
            serde_json::Value::Array(values) => values,
            single => vec![single],
        };
        records.extend(values.into_iter().filter_map(|value| {
            EvalResultV1::from_json(&value.to_string())
                .ok()
                .map(|record| (path.clone(), record))
        }));
    }
    records
}

/// Runs one command at the runtime's current generation, as the app.
/// Runs one direct Library command for the eval service, as the app.
pub(crate) fn execute(
    runtime: &LibraryRuntime,
    command: impl FnOnce(engine::ids::Generation) -> LibraryCommand,
) -> Result<CommandResult, EvalError> {
    let generation = runtime
        .coordinator()
        .current_generation()
        .map_err(|error| EvalError::Library(error.to_string()))?;
    runtime
        .execute_direct(command(generation), Actor::app())
        .map_err(|failure| EvalError::Library(failure.detail))
}

pub(crate) fn unexpected(what: &str) -> EvalError {
    EvalError::Library(format!("the Library answered {what} with another result"))
}

fn read_revision(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    revision_id: &RevisionId,
) -> Result<EvalRevision, EvalError> {
    match execute(runtime, |generation| LibraryCommand::ReadEvalRevision {
        generation,
        resource_id: resource_id.clone(),
        revision_id: revision_id.clone(),
    })? {
        CommandResult::EvalRevision { revision } => Ok(*revision),
        _ => Err(unexpected("a revision read")),
    }
}

/// A followed skill's waiting update as a skill under eval, under an id derived from its files
/// (it has no Revision until it applies).
fn read_incoming(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    head: &SkillUnderEval,
) -> Result<SkillUnderEval, EvalError> {
    let CommandResult::EvalIncoming { incoming } =
        execute(runtime, |generation| LibraryCommand::ReadEvalIncoming {
            generation,
            resource_id: resource_id.clone(),
        })?
    else {
        return Err(unexpected("an update read"));
    };
    let incoming = incoming.ok_or(EvalError::NoIncomingUpdate)?;
    let ArmInput::Revision { resource, .. } = &head.arm else {
        return Err(EvalError::NoIncomingUpdate);
    };
    Ok(eval_runner::arm::from_upstream(
        resource_id,
        resource.slug.as_str(),
        incoming.baseline_digest.as_str(),
        &incoming.files,
    )?)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
mod tests;
