//! Eval runs as one application service.
//!
//! The desktop and `kitling eval` both run evals through here, so neither orchestrates a run:
//!
//! - **Plan** ([`plan_library`] for a Library's skill, the `PlanEvalRun` step; [`plan_folder`]
//!   for skill folders): reads the versions, builds the arms, probes the harnesses (one that
//!   can't run is listed in [`EvalRunPlan::skipped`], never silently dropped), sets up the
//!   model judge, and counts the trials of the first pass.
//! - **Start** ([`start`], `StartEvalRun`): admits the plan to the Library's eval lane
//!   (`scheduling::eval_lane`, one run per Library), then runs it on a thread of its own, never on
//!   an executor worker: a scratch folder deleted afterwards, every harness side by side with up
//!   to Set up evals' trials at once each (`eval_runner::runner`), and the check result from the
//!   engine (`engine::eval_checks::run_check`). The run is recorded as it goes: `BeginEvalRun`
//!   before its first trial, `RecordEvalTrial` as each ends, and `FinishEvalRun` at its end, so a
//!   quit or crash loses no finished trial. Progress arrives in order on the run's channel (its
//!   start, each pass as planned, each trial as it starts and once stored, counted once across
//!   the run), which ends with [`EvalRunEvent::Finished`] and closes once the thread is done.
//! - **Cancel** ([`cancel`], `CancelEvalRun`): sets the run's flag in the lane; the run kills
//!   every trial going and records what finished as cancelled. Closing the Library cancels too.
//! - **Overview** ([`read_overview`]): the Evals page's cards, from the listed skills, each
//!   skill's newest results per (arm, harness, case) and newest run, and each head Revision
//!   ([`loaded_head`]), read once per head. A run found still running that the lane doesn't
//!   record now is marked interrupted there.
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
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use domain::eval_drafting::DraftSource;
use domain::eval_result::{Arm, EvalResultV1, TrialOutcome};
use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger};
use domain::eval_suite::{
    CaseId, DeliveredDigest, EvalCase, EvalEffort, EvalSuite, ModelChoice, ModelPins, TrialKind,
};
use domain::eval_suite_reader::DraftCase;
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::commands::{CommandResult, LibraryCommand};
use engine::errors::FailureClass;
use engine::eval_checks::{CheckResult, EvalRunStart, RunSubject, run_check};
use engine::eval_estimate::{CaseShape, Parallelism, PlannedWork, RunArms, TrialStats};
use engine::eval_overview::{
    EvalOverview, LoadedHead, LoadedSkill, RunTook, SuiteError, build_overview,
};
use engine::eval_records::{
    EvalArmKey, EvalRevision, EvalRunBegin, EvalRunEnd, EvalTrialRecord, EvalTrialWrite,
    LatestEvalArm, LatestEvalResults, Transcript,
};
use engine::eval_reuse::{Reusable, RunContext};
use engine::eval_run::{
    EvalCell, EvalRunReport, ModelRefusal, RunCells, RunDepth, RunPass, RunPause, TrialRecord,
    compared_arms,
};
use engine::eval_statistics::RunOn;
use engine::eval_summary::{EvalSummary, SummaryInput, case_measures, summarize};
use engine::eval_trial::TryStep;
use eval_runner::arm::{
    SkillLoadError, SkillUnderEval, from_revision, revision_arm_and_suite, revision_facts,
};
pub use eval_runner::catalog::CatalogModel;
use eval_runner::catalog::{CatalogError, model_catalog};
use eval_runner::probe::{HarnessSetup, ProbeError, probe};
use eval_runner::runner::{ConfirmChanged, EvalProgress, EvalRunRequest, run_eval};
use eval_runner::trial::ArmInput;
use harnesses::trial::Env;

use crate::errors::CommandFailure;
use crate::library::LibraryRuntime;
use crate::preferences::eval_setup::{EvalModel, EvalSetup};
use crate::scheduling::eval_lane::{EvalLaneRefusal, RunLabel};
use waits::{RunBudget, RunWaiter, SignedOutRuns, WaitSeams};

pub mod most_used;
pub mod waits;

type Lookup = dyn Fn(&str) -> Option<OsString> + Send + Sync;

type Probe = dyn Fn(HarnessId, Env<'_>) -> Result<HarnessSetup, ProbeError> + Send + Sync;

type Catalog =
    dyn Fn(&HarnessSetup, Env<'_>) -> Result<Vec<CatalogModel>, CatalogError> + Send + Sync;

/// What a run reads from the machine.
///
/// Environment variables (the child's allowlist, `PATH` and `HOME` for finding harnesses), how
/// harnesses are probed, where scratch folders go, how a paused run waits ([`WaitSeams`]), and
/// the run's token budget.
#[derive(Clone)]
pub struct EvalEnvironment {
    lookup: Arc<Lookup>,
    probe: Arc<Probe>,
    catalog: Arc<Catalog>,
    scratch_root: PathBuf,
    waits: WaitSeams,
    budget: RunBudget,
}

impl EvalEnvironment {
    /// This process's environment, temporary folder and clock, with no token budget. Its
    /// harnesses are probed through this process's [`ProbeCache`], so Set up evals, planning
    /// and the model judge share one answer per harness while it is fresh.
    #[must_use]
    pub fn of_process() -> Self {
        Self {
            lookup: Arc::new(|name| std::env::var_os(name)),
            probe: Arc::new(|harness, env| ProbeCache::of_process().probe(harness, env, probe)),
            catalog: Arc::new(model_catalog),
            scratch_root: std::env::temp_dir(),
            waits: WaitSeams::of_process(),
            budget: RunBudget::default(),
        }
    }

    /// An environment whose harnesses are `setups` (any other is not installed), listing no
    /// models, with no variables but `PATH`, and scratch folders under `scratch_root`: how tests
    /// and embedders run trials against stand-in harnesses.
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
            catalog: Arc::new(|_, _| Ok(Vec::new())),
            scratch_root,
            waits: WaitSeams::of_process(),
            budget: RunBudget::default(),
        }
    }

    #[must_use]
    pub fn with_run_budget(mut self, budget: RunBudget) -> Self {
        self.budget = budget;
        self
    }

    #[must_use]
    pub fn with_wait_seams(mut self, waits: WaitSeams) -> Self {
        self.waits = waits;
        self
    }

    fn lookup(&self) -> impl Fn(&str) -> Option<OsString> + Sync + '_ {
        |name| (self.lookup)(name)
    }
}

/// How long a harness's probe answer serves before the harness is probed again: an install or
/// upgrade shows within it, or at once with [`forget_harness_probes`] (Settings › Evals'
/// Refresh).
pub const PROBE_FRESH_FOR: Duration = Duration::from_mins(5);

/// Harness probe answers, each kept for [`PROBE_FRESH_FOR`]: a probe starts the harness's
/// version command, which can take seconds, and every run start, judge and Set up evals asked
/// for one before.
#[derive(Default)]
pub struct ProbeCache(Mutex<BTreeMap<HarnessId, HeldProbe>>);

type HeldProbe = (std::time::Instant, Result<HarnessSetup, ProbeError>);

impl ProbeCache {
    pub fn of_process() -> &'static Self {
        static PROCESS: std::sync::OnceLock<ProbeCache> = std::sync::OnceLock::new();
        PROCESS.get_or_init(Self::default)
    }

    /// `harness`'s answer: the one held while it is fresh, else `probe`'s, which is kept. The
    /// lock isn't held while `probe` runs, so two callers may both probe a stale harness; the
    /// later answer is kept.
    pub fn probe(
        &self,
        harness: HarnessId,
        env: Env<'_>,
        probe: impl FnOnce(HarnessId, Env<'_>) -> Result<HarnessSetup, ProbeError>,
    ) -> Result<HarnessSetup, ProbeError> {
        self.probe_at(harness, env, std::time::Instant::now(), probe)
    }

    fn probe_at(
        &self,
        harness: HarnessId,
        env: Env<'_>,
        now: std::time::Instant,
        probe: impl FnOnce(HarnessId, Env<'_>) -> Result<HarnessSetup, ProbeError>,
    ) -> Result<HarnessSetup, ProbeError> {
        if let Some((at, answer)) = self.held().get(&harness)
            && now.saturating_duration_since(*at) < PROBE_FRESH_FOR
        {
            return answer.clone();
        }
        let answer = probe(harness, env);
        self.held().insert(harness, (now, answer.clone()));
        answer
    }

    pub fn forget(&self) {
        self.held().clear();
    }

    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<HarnessId, HeldProbe>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub fn forget_harness_probes() {
    ProbeCache::of_process().forget();
}

/// Why a run can't be planned or started.
#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    #[error("this version has no cases: add them under evals/")]
    NoTests,
    #[error("there is no case {0}")]
    UnknownCase(CaseId),
    #[error("no harness here can run the cases")]
    NoHarness { skipped: Vec<SkippedHarness> },
    #[error("no update waits for this skill")]
    NoIncomingUpdate,
    /// A version's files don't make a skill, or its tests can't be read.
    #[error(transparent)]
    Skill(#[from] SkillLoadError),
    #[error("{0}")]
    Library(String),
    /// The Library had no room for a command: asked again, it answers.
    #[error("{0}")]
    LibraryBusy(String),
    #[error("the run's results couldn't be saved: {0}")]
    NotSaved(String),
    #[error(transparent)]
    Lane(#[from] EvalLaneRefusal),
    #[error("a folder plan has no Library to record into")]
    NotALibraryRun,
    #[error("up to date: every case already ran on this version")]
    UpToDate,
    /// A harness doesn't know the model the run asked it for: the run stopped at its first
    /// trial there.
    #[error("{} doesn't know the model {}", crate::harness_catalog::display_name(.0.harness), .0.model)]
    ModelRefused(ModelRefusal),
    #[error("the run couldn't start: {0}")]
    Thread(String),
    /// Claude Code, which drafts cases, can't run here.
    #[error(transparent)]
    Probe(#[from] ProbeError),
    #[error(transparent)]
    Draft(#[from] eval_runner::helper::HelperError),
}

impl From<CommandFailure> for EvalError {
    fn from(failure: CommandFailure) -> Self {
        match failure.class {
            FailureClass::Busy => Self::LibraryBusy(failure.detail),
            _ => Self::Library(failure.detail),
        }
    }
}

/// A harness that can't run trials here, and why.
#[derive(Clone, Debug)]
pub struct SkippedHarness {
    pub harness: HarnessId,
    pub reason: ProbeError,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRunOptions {
    pub harnesses: Vec<HarnessId>,
    pub models: BTreeMap<HarnessId, EvalModel>,
    pub efforts: BTreeMap<HarnessId, EvalEffort>,
    pub this_run: ModelPins,
    pub judge_harness: HarnessId,
    pub judge_model: EvalModel,
    pub judge_effort: Option<EvalEffort>,
    pub cases: Vec<CaseId>,
    pub depth: RunDepth,
    pub timeout: Duration,
    pub budget_usd: Option<String>,
    pub parallelism: Parallelism,
}

#[derive(Clone, Debug)]
pub struct EvalHarness {
    pub harness: HarnessId,
    /// The version installed here, or why it can't run evals.
    pub probed: Result<String, ProbeError>,
    pub models: Vec<CatalogModel>,
}

impl EvalHarness {
    #[must_use]
    pub fn of(harness: HarnessId, version: Option<String>) -> Self {
        Self {
            harness,
            probed: version.ok_or_else(|| ProbeError::NotInstalled {
                harness,
                command: harness.wire_value().to_owned(),
            }),
            models: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_models(mut self, models: Vec<CatalogModel>) -> Self {
        self.models = models;
        self
    }

    #[must_use]
    pub fn takes_effort(&self) -> bool {
        headless_spec(self.harness).is_some_and(|headless| !headless.effort_args.is_empty())
    }

    /// The effort levels the harness takes, lowest first (its spec's `effort_levels`): what a
    /// model its catalog doesn't describe, or a typed model id, is offered.
    #[must_use]
    pub fn effort_levels(&self) -> Vec<EvalEffort> {
        headless_spec(self.harness)
            .into_iter()
            .flat_map(|headless| &headless.effort_levels)
            .filter_map(|level| EvalEffort::new(level.as_str()).ok())
            .collect()
    }

    #[must_use]
    pub fn efforts_for(&self, model: &str) -> Vec<EvalEffort> {
        if !self.takes_effort() {
            return Vec::new();
        }
        self.models
            .iter()
            .find(|listed| listed.id == model)
            .and_then(|listed| listed.efforts.clone())
            .unwrap_or_else(|| self.effort_levels())
    }
}

fn headless_spec(harness: HarnessId) -> Option<&'static harnesses::spec::HeadlessSpec> {
    harnesses::spec::spec(harness).headless.as_ref()
}

pub fn headless_harnesses() -> impl Iterator<Item = HarnessId> {
    HarnessId::BUILT_IN
        .into_iter()
        .filter(|harness| harnesses::spec::spec(*harness).headless.is_some())
}

/// Every harness evals can run in, each probed for its version and, once found, its models.
///
/// It starts each harness's version and catalog commands (each bounded by its own timeout, the
/// catalogs side by side), so it runs off the UI thread. A catalog that can't be read lists no
/// models.
#[must_use]
pub fn eval_harnesses(environment: &EvalEnvironment) -> Vec<EvalHarness> {
    let lookup = environment.lookup();
    let probed: Vec<_> = headless_harnesses()
        .map(|harness| (harness, (environment.probe)(harness, &lookup)))
        .collect();
    let listed: Vec<Vec<CatalogModel>> = std::thread::scope(|scope| {
        #[expect(
            clippy::needless_collect,
            reason = "every catalog starts before any is joined, so they run side by side"
        )]
        let listing: Vec<_> = probed
            .iter()
            .map(|(_, setup)| {
                setup.as_ref().ok().map(|setup| {
                    let lookup = &lookup;
                    scope.spawn(move || (environment.catalog)(setup, lookup))
                })
            })
            .collect();
        listing
            .into_iter()
            .zip(&probed)
            .map(
                |(listing, (harness, _))| match listing.map(std::thread::ScopedJoinHandle::join) {
                    None => Vec::new(),
                    Some(Ok(Ok(models))) => models,
                    Some(Ok(Err(error))) => {
                        tracing::warn!(?harness, %error, "the harness's models couldn't be listed");
                        Vec::new()
                    }
                    Some(Err(_)) => {
                        tracing::warn!(?harness, "listing the harness's models panicked");
                        Vec::new()
                    }
                },
            )
            .collect()
    });
    probed
        .into_iter()
        .zip(listed)
        .map(|((harness, setup), models)| EvalHarness {
            harness,
            probed: setup.map(|setup| setup.version),
            models,
        })
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryRun {
    pub resource_id: ResourceId,
    pub trigger: EvalTrigger,
    pub started_by: Option<String>,
    pub subject: RunSubject,
}

pub struct EvalRunPlan {
    pub request: EvalRunRequest,
    /// Chosen harnesses that can't run here, and why.
    pub skipped: Vec<SkippedHarness>,
    pub work: PlannedWork,
    pub library: Option<LibraryRun>,
    /// A before-update check of an update that carries its own cases: they run after the
    /// check, as their own run, once the check lets the update apply. They never decide it.
    pub own_cases: Option<OwnCases>,
    pub replan: Option<Replan>,
}

#[derive(Clone, Debug)]
pub struct Replan {
    start: EvalRunStart,
    suite_from: Option<RevisionId>,
    setup: EvalSetup,
}

/// The waiting update's own cases (its `evals/`), run after its before-update check.
///
/// They are planned once the check's trials are stored, so those already run are reused: a
/// quick check of the update alone on its own suite, recorded as its own run. Once the update
/// applies those trials are the new head's results, shown as its own.
#[derive(Clone, Debug)]
pub struct OwnCases {
    start: EvalRunStart,
    setup: EvalSetup,
}

impl EvalRunPlan {
    #[must_use]
    pub fn stored_arms(&self) -> Vec<Arm> {
        self.request.arms.iter().map(ArmInput::arm).collect()
    }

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

    /// The first pass's trials that run, each (arm, harness, case, trial), as the runner plans
    /// them (the reused ones left out): what a run records it plans at its start, so a stopped
    /// run knows what it is missing.
    #[must_use]
    pub fn planned_cells(&self) -> Vec<EvalCell> {
        let arms = self.stored_arms();
        let harnesses = self.harness_ids();
        let cases: Vec<&EvalCase> = self
            .request
            .suite
            .cases()
            .iter()
            .filter(|case| self.request.cases.is_empty() || self.request.cases.contains(&case.id))
            .collect();
        engine::eval_run::plan(
            &harnesses,
            &arms,
            &cases,
            1,
            self.request.depth.first_pass(),
            &self.request.cells,
        )
        .iter()
        .map(|trial| trial.cell(&arms, &harnesses))
        .collect()
    }

    #[must_use]
    pub fn summary(&self, report: &EvalRunReport) -> EvalSummary {
        let subject = self.subject();
        let baseline = self.baseline();
        let subject_arm = subject.map_or(Arm::NoSkill, ArmInput::arm);
        let baseline_arm = baseline.map(ArmInput::arm);
        let facts = subject.and_then(revision_facts);
        let baseline_facts = baseline.and_then(revision_facts);
        summarize(&SummaryInput {
            quality: facts.as_ref().map_or_default(|facts| facts.quality.clone()),
            security: facts
                .as_ref()
                .map_or(engine::eval_scoring::SecurityLevel::None, |facts| {
                    facts.security
                }),
            idle_tokens: facts.as_ref().and_then(|facts| facts.idle_tokens),
            baseline_idle_tokens: baseline_facts.as_ref().and_then(|facts| facts.idle_tokens),
            runs: report.harness_runs(&self.harness_ids(), &subject_arm, baseline_arm.as_ref()),
            measures: case_measures(self.request.suite.cases()),
            initial_trials: self.request.depth.most_per_case(),
        })
    }

    /// Whether the run found a regression ([`run_check`]).
    #[must_use]
    pub fn check(&self, report: &EvalRunReport) -> CheckResult {
        run_check(
            report,
            &self.stored_arms(),
            &self.harness_ids(),
            &case_measures(self.request.suite.cases()),
            self.request.depth.most_per_case(),
        )
    }

    #[must_use]
    pub fn is_up_to_date(&self) -> bool {
        matches!(&self.request.cells, RunCells::Only(cells) if cells.is_empty())
    }

    /// How many stored trials the run reuses instead of running.
    #[must_use]
    pub const fn reused_trials(&self) -> usize {
        self.request.reused.len()
    }
}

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
    plan_arms(suite, arms, options, &RunCells::All, None, &[], environment)
}

/// Plans `start` on a Library skill (`PlanEvalRun`).
///
/// It runs the head against its baseline, or the waiting update against its head on the
/// head's cases (its before-update check; the update's own cases run after it, as
/// [`OwnCases`], and never decide it). Cases the suite no longer has are left out. Each
/// harness runs on the eval's model for it, else `setup`'s; `setup`'s drafting model judges. A
/// baseline that delivers the head's files isn't run, and every cell whose result is stored
/// under what it would run on now is reused ([`engine::eval_reuse`]): a plan whose cells all
/// ran runs nothing ([`EvalRunPlan::is_up_to_date`]).
pub fn plan_library(
    runtime: &LibraryRuntime,
    start: &EvalRunStart,
    setup: &EvalSetup,
    environment: &EvalEnvironment,
) -> Result<EvalRunPlan, EvalError> {
    plan_library_from(runtime, start, None, setup, environment)
}

/// Plans `start` as [`plan_library`] does, on the cases of `suite_from`.
///
/// `suite_from` is the published version: whatever the version under test carries, an
/// agent's attempt is graded on the published version's suite, and both versions run the same
/// cases.
pub fn plan_library_with_suite_of(
    runtime: &LibraryRuntime,
    start: &EvalRunStart,
    suite_from: &RevisionId,
    setup: &EvalSetup,
    environment: &EvalEnvironment,
) -> Result<EvalRunPlan, EvalError> {
    plan_library_from(runtime, start, Some(suite_from), setup, environment)
}

fn plan_library_from(
    runtime: &LibraryRuntime,
    start: &EvalRunStart,
    suite_from: Option<&RevisionId>,
    setup: &EvalSetup,
    environment: &EvalEnvironment,
) -> Result<EvalRunPlan, EvalError> {
    let head = from_revision(read_revision(runtime, &start.resource_id, &start.head)?)?;
    let mut own_cases = None;
    let (suite, mut arms) = match start.subject {
        RunSubject::Head => {
            let mut arms = Vec::new();
            if let Some(baseline) = &start.baseline {
                let baseline =
                    from_revision(read_revision(runtime, &start.resource_id, baseline)?)?;
                let baseline_delivers_something_else =
                    baseline.arm.delivered_digest() != head.arm.delivered_digest();
                if baseline_delivers_something_else {
                    arms.push(baseline.arm);
                }
            }
            arms.push(head.arm);
            (head.suite, arms)
        }
        RunSubject::IncomingUpdate => {
            let incoming = read_incoming(runtime, &start.resource_id, &head)?;
            if incoming.suite.is_some() {
                own_cases = Some(OwnCases {
                    start: start.clone(),
                    setup: setup.clone(),
                });
            }
            update_check(head, incoming)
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
    let cases = start
        .cases
        .iter()
        .filter(|case| suite.case(case).is_some())
        .cloned()
        .collect();
    let options = run_options(start, setup, cases, start.depth);
    let library = LibraryRun {
        resource_id: start.resource_id.clone(),
        trigger: start.trigger,
        started_by: None,
        subject: start.subject,
    };
    let stored = stored_results(runtime, start)?;
    let plan = plan_arms(
        suite,
        arms,
        &options,
        &start.cells,
        Some(library),
        &stored,
        environment,
    )?;
    Ok(EvalRunPlan {
        own_cases,
        replan: Some(Replan {
            start: start.clone(),
            suite_from: suite_from.cloned(),
            setup: setup.clone(),
        }),
        ..plan
    })
}

/// A before-update check of `incoming` against `head`: both run the head's suite, so the
/// update is asked what the head passes. The update's own `evals/` never decide its check
/// ([`own_cases`] run them after). Returns the suite and the arms, the head first.
fn update_check(
    head: SkillUnderEval,
    incoming: SkillUnderEval,
) -> (Option<EvalSuite>, Vec<ArmInput>) {
    (head.suite, vec![head.arm, incoming.arm])
}

fn own_cases(incoming: SkillUnderEval) -> Option<(EvalSuite, Vec<ArmInput>)> {
    Some((incoming.suite?, vec![incoming.arm]))
}

fn plan_own_cases(
    runtime: &LibraryRuntime,
    own: &OwnCases,
    environment: &EvalEnvironment,
) -> Result<Option<EvalRunPlan>, EvalError> {
    let start = &own.start;
    let head = from_revision(read_revision(runtime, &start.resource_id, &start.head)?)?;
    let Some((suite, arms)) = own_cases(read_incoming(runtime, &start.resource_id, &head)?) else {
        return Ok(None);
    };
    let options = run_options(start, &own.setup, Vec::new(), RunDepth::QuickCheck);
    let library = LibraryRun {
        resource_id: start.resource_id.clone(),
        trigger: start.trigger,
        started_by: None,
        subject: RunSubject::IncomingUpdate,
    };
    let stored = stored_results(runtime, start)?;
    let plan = plan_arms(
        suite,
        arms,
        &options,
        &RunCells::All,
        Some(library),
        &stored,
        environment,
    )?;
    Ok((!plan.is_up_to_date()).then_some(plan))
}

fn run_options(
    start: &EvalRunStart,
    setup: &EvalSetup,
    cases: Vec<CaseId>,
    depth: RunDepth,
) -> EvalRunOptions {
    EvalRunOptions {
        harnesses: start.harnesses.clone(),
        models: setup.models().clone(),
        efforts: setup.efforts().clone(),
        this_run: start.models.clone(),
        judge_harness: setup.drafting_harness(),
        judge_model: setup.drafting_model().clone(),
        judge_effort: setup.drafting_effort().cloned(),
        cases,
        depth,
        timeout: eval_runner::runner::DEFAULT_TRIAL_TIMEOUT,
        budget_usd: None,
        parallelism: setup.parallelism(),
    }
}

fn stored_results(
    runtime: &LibraryRuntime,
    start: &EvalRunStart,
) -> Result<Vec<LatestEvalArm>, EvalError> {
    match start.stored {
        engine::eval_checks::StoredResults::Reuse => match execute(runtime, |generation| {
            LibraryCommand::ReadEvalStoredResults {
                generation,
                resource_id: start.resource_id.clone(),
            }
        })? {
            CommandResult::EvalStoredResults { arms } => Ok(arms),
            _ => Err(unexpected("an eval read")),
        },
        engine::eval_checks::StoredResults::RunAgain => Ok(Vec::new()),
    }
}

/// The model and effort each of `harnesses` runs on, as one choice.
///
/// The eval's own (`pins`, already overridden by this run's) when it names a model or effort for
/// the harness, else `fallback_models`' and `fallback_efforts`' (Set up evals,
/// `kitling eval --model/--effort`). A harness with neither is left out and runs on its own
/// default.
#[must_use]
pub fn run_models(
    pins: &ModelPins,
    harnesses: &[HarnessId],
    fallback_models: &BTreeMap<HarnessId, EvalModel>,
    fallback_efforts: &BTreeMap<HarnessId, EvalEffort>,
) -> BTreeMap<HarnessId, ModelChoice> {
    harnesses
        .iter()
        .filter_map(|&harness| {
            let choice = pins.choice_for(harness).unwrap_or_else(|| ModelChoice {
                model: fallback_models
                    .get(&harness)
                    .map(|model| model.as_str().to_owned()),
                effort: fallback_efforts.get(&harness).cloned(),
            });
            (choice != ModelChoice::default()).then_some((harness, choice))
        })
        .collect()
}

#[must_use]
pub fn chosen_models(choices: &BTreeMap<HarnessId, ModelChoice>) -> BTreeMap<HarnessId, String> {
    choices
        .iter()
        .filter_map(|(harness, choice)| Some((*harness, choice.model.clone()?)))
        .collect()
}

fn probe_harnesses(
    harnesses: &[HarnessId],
    environment: &EvalEnvironment,
    lookup: Env<'_>,
) -> Result<(Vec<HarnessSetup>, Vec<SkippedHarness>), EvalError> {
    let mut ready = Vec::new();
    let mut skipped = Vec::new();
    for &harness in harnesses {
        match (environment.probe)(harness, lookup) {
            Ok(setup) => ready.push(setup),
            Err(reason) => skipped.push(SkippedHarness { harness, reason }),
        }
    }
    if ready.is_empty() {
        return Err(EvalError::NoHarness { skipped });
    }
    Ok((ready, skipped))
}

fn run_on(
    harnesses: &[HarnessSetup],
    choices: &BTreeMap<HarnessId, ModelChoice>,
) -> BTreeMap<HarnessId, RunOn> {
    harnesses
        .iter()
        .map(|setup| {
            let choice = choices.get(&setup.harness);
            (
                setup.harness,
                RunOn {
                    harness_version: setup.version.clone(),
                    model: choice.and_then(|choice| choice.model.clone()),
                    effort: choice.and_then(|choice| choice.effort.clone()),
                },
            )
        })
        .collect()
}

/// Plans `arms` on `suite`, running only the cells of `cells` that `stored` (the skill's
/// stored results, [`engine::eval_reuse`]) doesn't fill: those are reused.
fn plan_arms(
    suite: EvalSuite,
    arms: Vec<ArmInput>,
    options: &EvalRunOptions,
    cells: &RunCells,
    library: Option<LibraryRun>,
    stored: &[LatestEvalArm],
    environment: &EvalEnvironment,
) -> Result<EvalRunPlan, EvalError> {
    let lookup = environment.lookup();
    let (harnesses, skipped) = probe_harnesses(&options.harnesses, environment, &lookup)?;
    let stored_arms: Vec<Arm> = arms.iter().map(ArmInput::arm).collect();
    let harness_ids: Vec<HarnessId> = harnesses.iter().map(|setup| setup.harness).collect();
    let selected: Vec<&EvalCase> = suite
        .cases()
        .iter()
        .filter(|case| options.cases.is_empty() || options.cases.contains(&case.id))
        .collect();
    let depth = options.depth;
    let judge = judge(
        &suite,
        options.judge_harness,
        &options.judge_model,
        options.judge_effort.as_ref(),
        environment,
        &lookup,
    );
    let choices = run_models(
        &suite.pins().overridden_by(&options.this_run),
        &options.harnesses,
        &options.models,
        &options.efforts,
    );
    let models = chosen_models(&choices);
    let efforts: BTreeMap<HarnessId, EvalEffort> = choices
        .iter()
        .filter_map(|(harness, choice)| Some((*harness, choice.effort.clone()?)))
        .collect();
    let shapes: Vec<CaseShape> = selected.iter().map(|case| CaseShape::of(case)).collect();
    let harness_models: Vec<(HarnessId, Option<String>)> = harnesses
        .iter()
        .map(|setup| (setup.harness, models.get(&setup.harness).cloned()))
        .collect();
    let run_on = run_on(&harnesses, &choices);
    let stored: Vec<&LatestEvalArm> = stored.iter().collect();
    let reusable = Reusable::index(
        &stored,
        &run_on,
        judge.as_ref().map(|judge| judge.model.as_str()),
        &selected,
    );
    let delivered: Vec<(Arm, DeliveredDigest)> = arms
        .iter()
        .map(|arm| (arm.arm(), arm.delivered_digest()))
        .collect();
    let planned = engine::eval_run::plan(
        &harness_ids,
        &stored_arms,
        &selected,
        1,
        depth.first_pass(),
        cells,
    )
    .iter()
    .map(|trial| trial.cell(&stored_arms, &harness_ids))
    .collect::<Vec<_>>();
    let split = engine::eval_reuse::split(planned, &delivered, &reusable);
    let reused: Vec<TrialRecord> = split
        .reused
        .iter()
        .map(|(cell, trial)| trial.record(&cell.arm))
        .collect();
    let (confirm, cells, work) = run_work(
        cells,
        reused.is_empty(),
        split.to_run,
        &stored_arms,
        &harness_models,
        &shapes,
        depth,
    );
    Ok(EvalRunPlan {
        request: EvalRunRequest {
            arms,
            harnesses,
            models,
            efforts,
            cases: options.cases.clone(),
            depth,
            cells,
            reused,
            confirm,
            timeout: options.timeout,
            budget_usd: options.budget_usd.clone(),
            parallelism: options.parallelism,
            scratch: environment
                .scratch_root
                .join(format!("kitling-eval-{}", uuid::Uuid::new_v4().simple())),
            judge,
            suite,
            expected_trial_tokens: None,
        },
        skipped,
        work,
        library,
        own_cases: None,
        replan: None,
    })
}

fn run_work(
    cells: &RunCells,
    nothing_reused: bool,
    to_run: BTreeSet<EvalCell>,
    stored_arms: &[Arm],
    harness_models: &[(HarnessId, Option<String>)],
    shapes: &[CaseShape],
    depth: RunDepth,
) -> (ConfirmChanged, RunCells, PlannedWork) {
    // A run of only some trials (Finish run) compares nothing on its own; one whose other
    // trials are reused still does.
    let confirm = if compared_arms(stored_arms).is_some() && *cells == RunCells::All {
        ConfirmChanged::Yes
    } else {
        ConfirmChanged::No
    };
    if nothing_reused {
        let work = match cells {
            RunCells::All => {
                PlannedWork::new(harness_models, RunArms::of(stored_arms), shapes, depth)
            }
            RunCells::Only(cells) => PlannedWork::of_cells(harness_models, shapes, cells),
        };
        return (confirm, cells.clone(), work);
    }
    let mut work = PlannedWork::of_cells(harness_models, shapes, &to_run);
    // Tie breaks and confirm trials follow a whole run, never one of only some trials.
    if *cells == RunCells::All && !to_run.is_empty() {
        work.confirm_up_to =
            PlannedWork::new(harness_models, RunArms::of(stored_arms), shapes, depth).confirm_up_to;
    }
    (confirm, RunCells::Only(to_run), work)
}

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
    } else if report.cancelled || cancel.load(Ordering::Relaxed) {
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
            EvalError::Thread(_) => EvalRunFailureKind::Stopped,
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
/// later ([`read_overview`]). A queued run sends nothing until it has the lane
/// ([`EvalRunEvent::Begun`]); one cancelled while queued ends with a [`EvalRunFailureKind::Busy`]
/// failure and records nothing. A usage limit, a sign-out (the person's runs only) and the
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
fn expected_trial_tokens(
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

struct Going<'a> {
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
                    judge_tokens,
                } => {
                    match recorder.record(record, transcript, judge_tokens) {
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

struct RunRecorder<'a> {
    runtime: &'a LibraryRuntime,
    plan: &'a EvalRunPlan,
    target: &'a LibraryRun,
    run_id: EvalRunId,
    started_at_ms: i64,
    delivered: Vec<(Arm, DeliveredDigest)>,
    failed: Option<EvalError>,
    judge_tokens: std::cell::Cell<u64>,
}

impl<'a> RunRecorder<'a> {
    fn begin(
        runtime: &'a LibraryRuntime,
        plan: &'a EvalRunPlan,
        target: &'a LibraryRun,
        run_id: EvalRunId,
    ) -> Result<Self, EvalError> {
        let started_at_ms = crate::now_ms();
        let begin = EvalRunBegin {
            run_id: run_id.clone(),
            resource_id: target.resource_id.clone(),
            started_at_ms,
            trigger: target.trigger,
            started_by: target.started_by.clone(),
            planned: plan.planned_cells(),
            reused: plan.request.reused.iter().map(TrialRecord::cell).collect(),
        };
        match execute(runtime, |generation| LibraryCommand::BeginEvalRun {
            generation,
            begin: Box::new(begin),
        })? {
            CommandResult::EvalRunBegun { .. } => Ok(Self {
                runtime,
                plan,
                target,
                run_id,
                started_at_ms,
                delivered: plan
                    .request
                    .arms
                    .iter()
                    .map(|arm| (arm.arm(), arm.delivered_digest()))
                    .collect(),
                failed: None,
                judge_tokens: std::cell::Cell::new(0),
            }),
            _ => Err(unexpected("an eval write")),
        }
    }

    fn record(
        &self,
        trial: &TrialRecord,
        transcript: Vec<u8>,
        judge_tokens: u64,
    ) -> Result<FinishedTrial, EvalError> {
        let suite = &self.plan.request.suite;
        let kind = suite
            .case(&trial.case_id)
            .map_or(TrialKind::Task, TrialKind::of);
        let delivered_digest = self
            .delivered
            .iter()
            .find(|(arm, _)| *arm == trial.arm)
            .map_or_else(DeliveredDigest::nothing, |(_, digest)| digest.clone());
        let steps = engine::eval_trial::try_steps(&trial.events);
        let write = EvalTrialWrite {
            run_id: self.run_id.clone(),
            ended_at_ms: crate::now_ms().max(self.started_at_ms),
            arm: EvalArmKey {
                arm: trial.arm.clone(),
                harness: trial.harness,
                model: trial.keyed_model(),
                asked_model: trial.model.clone(),
                asked_effort: trial.effort.clone(),
                harness_version: trial.harness_version.clone(),
                suite_digest: suite.digest().clone(),
                delivered_digest,
            },
            trial: EvalTrialRecord {
                case_id: trial.case_id.clone(),
                kind,
                trial_no: trial.trial_no,
                outcome: trial.outcome.clone(),
                metrics: trial.metrics,
                transcript: Transcript::recorded(transcript),
                steps: steps.clone(),
                case_digest: trial.case_digest.clone(),
                model: trial.ran_on.clone(),
                effort: trial.effort.clone(),
                judge_model: trial.judge_model.clone(),
            },
        };
        match execute(self.runtime, |generation| LibraryCommand::RecordEvalTrial {
            generation,
            trial: Box::new(write),
        })? {
            CommandResult::EvalTrialRecorded {} => Ok(FinishedTrial {
                arm: trial.arm.clone(),
                harness: trial.harness,
                case_id: trial.case_id.clone(),
                trial_no: trial.trial_no,
                kind,
                outcome: trial.outcome.clone(),
                tokens: {
                    self.judge_tokens
                        .set(self.judge_tokens.get() + judge_tokens);
                    (trial.metrics.input_tokens.is_some()
                        || trial.metrics.output_tokens.is_some()
                        || judge_tokens > 0)
                        .then(|| {
                            trial.metrics.input_tokens.unwrap_or(0)
                                + trial.metrics.output_tokens.unwrap_or(0)
                                + judge_tokens
                        })
                },
                duration_ms: trial.metrics.duration_ms,
                steps,
            }),
            _ => Err(unexpected("an eval write")),
        }
    }

    fn finish(self, outcome: &EvalRunOutcome) -> Result<EvalRunFinished, EvalError> {
        let finished_at_ms = crate::now_ms().max(self.started_at_ms);
        let ran = outcome.report.ran();
        let finished = EvalRunFinished {
            status: outcome.status,
            trials: ran.len(),
            check: self.plan.check(&outcome.report),
            subject: self.target.subject,
            took: RunTook {
                duration_ms: u64::try_from(finished_at_ms - self.started_at_ms).unwrap_or(0),
                tokens: ran.iter().fold(self.judge_tokens.get(), |sum, trial| {
                    sum + trial.metrics.input_tokens.unwrap_or(0)
                        + trial.metrics.output_tokens.unwrap_or(0)
                }),
            },
        };
        let end = EvalRunEnd {
            run_id: self.run_id,
            finished_at_ms,
            status: outcome.status,
        };
        let ended = match execute(self.runtime, |generation| LibraryCommand::FinishEvalRun {
            generation,
            end,
        })? {
            CommandResult::EvalRunEnded {} => Ok(finished),
            _ => Err(unexpected("an eval write")),
        };
        let ended = match outcome.report.model_refusal() {
            Some(refusal) => ended.and(Err(EvalError::ModelRefused(refusal))),
            None => ended,
        };
        self.failed.map_or(ended, Err)
    }
}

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

/// The Evals overview's loaded heads and baselines, by Revision.
///
/// A Revision never changes, so one read (and its bytes verified) once is not read again
/// while it stays a head or a baseline; only those of the latest overview are kept.
#[derive(Default)]
pub struct HeadCache(Mutex<BTreeMap<RevisionId, (LoadedSkill, bool)>>);

impl HeadCache {
    fn get(&self, revision_id: &RevisionId, need_full: bool) -> Option<LoadedSkill> {
        let heads = self.heads();
        heads
            .get(revision_id)
            .filter(|(_, is_full)| !need_full || *is_full)
            .map(|(loaded, _)| loaded.clone())
    }

    /// Loads every `(resource_id, revision_id, full)` not already held in the cache in one
    /// batched Library read, then parses and hashes them in parallel.
    fn load_missing(
        &self,
        runtime: &LibraryRuntime,
        requests: &[(ResourceId, RevisionId, bool)],
    ) -> Result<(), EvalError> {
        let needed = self.missing_revisions(requests);
        if needed.is_empty() {
            return Ok(());
        }
        let batch_keys: Vec<(ResourceId, RevisionId)> = needed
            .iter()
            .map(|(revision_id, (resource_id, _))| (resource_id.clone(), revision_id.clone()))
            .collect();
        let fetched = read_revisions(runtime, batch_keys)?;
        let work: Vec<RevisionWork> = fetched
            .into_iter()
            .map(|(revision_id, result)| {
                let full = needed.get(&revision_id).is_some_and(|(_, full)| *full);
                RevisionWork {
                    revision_id,
                    full,
                    result,
                }
            })
            .collect();
        let parsed = parse_revisions_parallel(work);
        self.insert_parsed(parsed);
        Ok(())
    }

    fn missing_revisions(
        &self,
        requests: &[(ResourceId, RevisionId, bool)],
    ) -> BTreeMap<RevisionId, (ResourceId, bool)> {
        let mut needed: BTreeMap<RevisionId, (ResourceId, bool)> = BTreeMap::new();
        let heads = self.heads();
        for (resource_id, revision_id, full) in requests {
            let cached_ok = heads
                .get(revision_id)
                .is_some_and(|(_, is_full)| !*full || *is_full);
            if cached_ok {
                continue;
            }
            needed
                .entry(revision_id.clone())
                .and_modify(|(_, existing_full)| *existing_full |= *full)
                .or_insert_with(|| (resource_id.clone(), *full));
        }
        drop(heads);
        needed
    }

    fn insert_parsed(&self, parsed: Vec<(RevisionId, bool, Option<LoadedSkill>)>) {
        let mut heads = self.heads();
        for (revision_id, full, outcome) in parsed {
            if let Some(loaded) = outcome {
                heads.insert(revision_id, (loaded, full));
            }
        }
        drop(heads);
    }

    #[cfg(test)]
    fn loaded(
        &self,
        revision_id: &RevisionId,
        read: impl FnOnce() -> Result<EvalRevision, EvalError>,
    ) -> LoadedSkill {
        if let Some(held) = self.get(revision_id, true) {
            return held;
        }
        let revision = match read() {
            Ok(revision) => revision,
            Err(error) => return Err(suite_error(&error)),
        };
        let loaded = loaded_head(revision).map_err(|error| skill_load_error(&error));
        self.heads()
            .insert(revision_id.clone(), (loaded.clone(), true));
        loaded
    }

    fn keep_only(&self, heads: &BTreeSet<&RevisionId>) {
        self.heads()
            .retain(|revision_id, _| heads.contains(revision_id));
    }

    fn heads(&self) -> std::sync::MutexGuard<'_, BTreeMap<RevisionId, (LoadedSkill, bool)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct RevisionWork {
    revision_id: RevisionId,
    full: bool,
    result: Result<EvalRevision, String>,
}

fn parse_revisions_parallel(
    work: Vec<RevisionWork>,
) -> Vec<(RevisionId, bool, Option<LoadedSkill>)> {
    let parse_one = |item: RevisionWork| {
        // A read the Library couldn't answer is not cached, so the next overview tries again.
        let loaded = item.result.ok().map(|revision| {
            let parsed = if item.full {
                loaded_head(revision)
            } else {
                loaded_baseline(revision)
            };
            parsed.map_err(|error| skill_load_error(&error))
        });
        (item.revision_id, item.full, loaded)
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(work.len());
    if workers <= 1 {
        return work.into_iter().map(parse_one).collect();
    }
    let chunk_size = work.len().div_ceil(workers);
    let mut chunks: Vec<Vec<RevisionWork>> = Vec::with_capacity(workers);
    let mut iter = work.into_iter();
    loop {
        let chunk: Vec<_> = iter.by_ref().take(chunk_size).collect();
        if chunk.is_empty() {
            break;
        }
        chunks.push(chunk);
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| scope.spawn(move || chunk.into_iter().map(parse_one).collect::<Vec<_>>()))
            .collect();
        let mut results = Vec::new();
        for handle in handles {
            if let Ok(part) = handle.join() {
                results.extend(part);
            }
        }
        results
    })
}

#[cfg(test)]
fn suite_error(error: &EvalError) -> SuiteError {
    match error {
        EvalError::Skill(error) => skill_load_error(error),
        error => SuiteError {
            message: "Kitling couldn't read this version from your Library.".to_owned(),
            detail: error.to_string(),
        },
    }
}

fn skill_load_error(error: &SkillLoadError) -> SuiteError {
    let message = match error {
        SkillLoadError::Folder(_) => "Kitling couldn't read the skill's files.".to_owned(),
        SkillLoadError::NoEntrypoint => {
            "The skill has no SKILL.md, or SKILL.md isn't text.".to_owned()
        }
        SkillLoadError::Invalid(_) | SkillLoadError::Bundle(_) => {
            "The skill's files don't make a valid skill.".to_owned()
        }
        // The reader's own words stay under Details; the sentence names only the case.
        SkillLoadError::Suite(error) => error.case.as_ref().map_or_else(
            || "The cases under evals/ aren't in a form Kitling reads.".to_owned(),
            |case| format!("The case “{case}” under evals/ isn't in a form Kitling reads."),
        ),
    };
    SuiteError {
        message,
        detail: error.to_string(),
    }
}

/// What a next run of a skill on the Evals page runs on.
///
/// `setup`'s harnesses in order, each at its version in `probed` (Set up evals' cached probe),
/// on `setup`'s models, judged on its drafting model. Without a setup nothing runs, so nothing
/// is reused or stale.
#[must_use]
pub fn run_context(setup: Option<&EvalSetup>, probed: &[EvalHarness]) -> RunContext {
    let Some(setup) = setup else {
        return RunContext::default();
    };
    RunContext {
        harnesses: setup
            .harnesses()
            .map(|harness| {
                let version = probed
                    .iter()
                    .find(|probe| probe.harness == harness)
                    .and_then(|probe| probe.probed.as_ref().ok())
                    .cloned();
                (harness, version)
            })
            .collect(),
        models: setup
            .models()
            .iter()
            .map(|(harness, model)| (*harness, model.as_str().to_owned()))
            .collect(),
        efforts: setup.efforts().clone(),
        judge_model: Some(setup.drafting_model().as_str().to_owned()),
    }
}

/// Reads everything the Evals page shows.
///
/// The skills, each one's newest arms, each head Revision (an untested skill's too, for its
/// Quality checks) and each listed skill's baseline (once per Revision, [`HeadCache`]), and the
/// Library's loads in the 7 and 30 days up to `now_ms`, and what a next run runs on (`context`,
/// [`run_context`]). A skill's baseline is always the version before its head.
pub fn read_overview(
    runtime: &LibraryRuntime,
    context: &RunContext,
    now_ms: i64,
) -> Result<EvalOverview, EvalError> {
    let CommandResult::EvalSkills { skills } = execute(runtime, |generation| {
        LibraryCommand::ReadEvalSkills { generation }
    })?
    else {
        return Err(unexpected("an eval read"));
    };
    let results = latest_results(runtime)?;
    // Read after the results: a run they show running that the lane doesn't run now was cut
    // short by a quit or crash, and its trials count as an interrupted run's.
    // Every id the run going records counts as live: a check's admission records the update's
    // own cases under an id of their own ([`Going::run_own_cases`]).
    let live = runtime.scheduler().eval_lane().recording();
    let stale: Vec<EvalRunId> = results
        .running
        .iter()
        .filter(|run_id| !live.contains(run_id))
        .cloned()
        .collect();
    let results = if stale.is_empty() {
        results
    } else {
        match execute(runtime, |generation| LibraryCommand::InterruptEvalRuns {
            generation,
            runs: stale,
        })? {
            CommandResult::EvalRunsInterrupted { .. } => latest_results(runtime)?,
            _ => return Err(unexpected("an eval write")),
        }
    };
    let cache = runtime.eval_heads();
    let any_listed = skills.iter().any(engine::eval_records::EvalSkill::listed);
    let mut requests: Vec<(ResourceId, RevisionId, bool)> = Vec::new();
    let mut head_targets: Vec<(&ResourceId, &RevisionId)> = Vec::new();
    let mut baseline_targets: Vec<&RevisionId> = Vec::new();
    let mut kept: BTreeSet<&RevisionId> = BTreeSet::new();
    // Only read untested skills' bundles when no listed skills exist (the empty-state picker
    // page needs their Quality checks to suggest skills). When listed skills exist, skipping
    // untested skills avoids reading and hashing every skill in the Library on first load.
    for skill in &skills {
        let Some(head) = skill.head() else {
            continue;
        };
        if any_listed && !skill.listed() {
            continue;
        }
        requests.push((skill.resource_id.clone(), head.revision_id.clone(), true));
        head_targets.push((&skill.resource_id, &head.revision_id));
        kept.insert(&head.revision_id);
        if !skill.listed() {
            continue;
        }
        if let Some(baseline) = skill.previous() {
            requests.push((
                skill.resource_id.clone(),
                baseline.revision_id.clone(),
                false,
            ));
            baseline_targets.push(&baseline.revision_id);
            kept.insert(&baseline.revision_id);
        }
    }
    cache.load_missing(runtime, &requests)?;
    let mut loaded = BTreeMap::new();
    for (resource_id, revision_id) in head_targets {
        let entry = cache.get(revision_id, true).unwrap_or_else(|| {
            Err(SuiteError {
                message: "Kitling couldn't read this version from your Library.".to_owned(),
                detail: format!("revision {revision_id} was not available"),
            })
        });
        loaded.insert(resource_id.clone(), entry);
    }
    let mut versions = BTreeMap::new();
    for revision_id in baseline_targets {
        if let Some(entry) = cache.get(revision_id, false) {
            versions.insert(revision_id.clone(), entry);
        }
    }
    cache.keep_only(&kept);
    let loads = if any_listed {
        BTreeMap::new()
    } else {
        read_recent_loads(runtime, now_ms)?
    };
    Ok(EvalOverview {
        trial_stats: read_trial_stats(runtime)?,
        loads,
        ..build_overview(&skills, &results, &loaded, &versions, context)
    })
}

fn read_recent_loads(
    runtime: &LibraryRuntime,
    now_ms: i64,
) -> Result<BTreeMap<ResourceId, engine::eval_overview::RecentLoads>, EvalError> {
    match execute(runtime, |generation| LibraryCommand::ReadRecentLoads {
        generation,
        now_ms,
    })? {
        CommandResult::RecentLoads { loads } => Ok(loads),
        _ => Err(unexpected("an activity read")),
    }
}

fn latest_results(runtime: &LibraryRuntime) -> Result<LatestEvalResults, EvalError> {
    match execute(runtime, |generation| {
        LibraryCommand::ReadEvalLatestResults { generation }
    })? {
        CommandResult::EvalLatestResults { results } => Ok(results),
        _ => Err(unexpected("an eval read")),
    }
}

pub fn read_trial_stats(runtime: &LibraryRuntime) -> Result<TrialStats, EvalError> {
    match execute(runtime, |generation| LibraryCommand::ReadEvalTrialStats {
        generation,
    })? {
        CommandResult::EvalTrialStats { stats } => Ok(stats),
        _ => Err(unexpected("an eval read")),
    }
}

/// Drafts cases for the skill `source` describes, for the Add eval sheet, on `model` (Set up
/// evals' drafting and judging model).
///
/// A read-only Claude Code run with no tools (`eval_runner::draft`) reads the skill's
/// description, `SKILL.md` body and invocation policy, and writes prompts that should and
/// shouldn't load it, and tasks with the files they start from, one judged sentence and file
/// checks, tidied for review (`domain::eval_drafting::tidy_drafts`). Every case is new
/// (`id: None`), for the person to edit before anything is saved. It blocks for up to a few
/// minutes: call it on a thread of its own; `cancel` stops it.
pub fn draft_cases(
    environment: &EvalEnvironment,
    harness: HarnessId,
    model: &EvalModel,
    effort: Option<&EvalEffort>,
    source: &DraftSource,
    cancel: &AtomicBool,
) -> Result<Vec<DraftCase>, EvalError> {
    let lookup = environment.lookup();
    let helper = eval_helper(environment, harness, model.as_str(), effort, &lookup)?;
    Ok(eval_runner::draft::draft_tests(
        &helper, source, &lookup, cancel,
    )?)
}

/// One enabled harness on `model` for a question (a model judge, drafted cases), found the way
/// the environment finds harnesses, so a stand-in environment never reaches the real one.
fn eval_helper(
    environment: &EvalEnvironment,
    harness: HarnessId,
    model: &str,
    effort: Option<&EvalEffort>,
    lookup: Env<'_>,
) -> Result<eval_runner::helper::EvalHelper, ProbeError> {
    let setup = (environment.probe)(harness, lookup)?;
    Ok(eval_runner::helper::EvalHelper {
        harness,
        command: setup.command,
        model: model.to_owned(),
        effort: effort.map(|effort| effort.as_str().to_owned()),
    })
}

/// The model judge a suite needs, on the setup's enabled `harness` and `model`: `None` when no
/// case is model-judged, or when the harness can't run (its graders then stay ungraded). The
/// judge never follows the trials' model.
fn judge(
    suite: &EvalSuite,
    harness: HarnessId,
    model: &EvalModel,
    effort: Option<&EvalEffort>,
    environment: &EvalEnvironment,
    lookup: Env<'_>,
) -> Option<eval_runner::helper::EvalHelper> {
    if !suite.cases().iter().any(EvalCase::is_model_judged) {
        return None;
    }
    eval_helper(environment, harness, model.as_str(), effort, lookup)
        .inspect_err(|error| tracing::warn!(%error, "no model judge: llm graders stay ungraded"))
        .ok()
}

/// What the Evals overview shows of a skill's head Revision.
///
/// That is its suite, its Quality checks, Security level and idle cost, and the results
/// committed in its files. Tests that can't be read leave the rest: they are reported beside it.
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
        delivered: Some(arm.delivered_digest()),
        suite,
        suite_error,
        committed,
    })
}

/// Lightweight load for a baseline revision: skips Quality/Security facts and committed
/// `evals/results/*.json` scanning since `build_overview` only uses a baseline's delivered
/// digest and suite cases.
fn loaded_baseline(revision: EvalRevision) -> Result<LoadedHead, SkillLoadError> {
    let (arm, suite) = revision_arm_and_suite(revision)?;
    let (suite, suite_error) = match suite {
        Ok(suite) => (suite, None),
        Err(error) => (None, Some(skill_load_error(&SkillLoadError::Suite(error)))),
    };
    Ok(LoadedHead {
        facts: None,
        delivered: Some(arm.delivered_digest()),
        suite,
        suite_error,
        committed: Vec::new(),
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

pub(crate) fn execute(
    runtime: &LibraryRuntime,
    command: impl FnOnce(engine::ids::Generation) -> LibraryCommand,
) -> Result<CommandResult, EvalError> {
    runtime.execute_current(command).map_err(EvalError::from)
}

pub(crate) fn unexpected(what: &str) -> EvalError {
    EvalError::Library(crate::errors::CommandFailure::unexpected(what).detail)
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

fn read_revisions(
    runtime: &LibraryRuntime,
    revisions: Vec<(ResourceId, RevisionId)>,
) -> Result<engine::eval_records::EvalRevisionBatch, EvalError> {
    match execute(runtime, |generation| LibraryCommand::ReadEvalRevisions {
        generation,
        revisions,
    })? {
        CommandResult::EvalRevisions { revisions } => Ok(revisions),
        _ => Err(unexpected("a revision batch read")),
    }
}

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

#[cfg(test)]
mod tests;
