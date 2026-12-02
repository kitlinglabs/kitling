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
use engine::operation::Actor;
use eval_runner::arm::{
    SkillLoadError, SkillUnderEval, from_revision, revision_arm_and_suite, revision_facts,
};
pub use eval_runner::catalog::CatalogModel;
use eval_runner::catalog::{CatalogError, model_catalog};
use eval_runner::probe::{HarnessSetup, ProbeError, probe};
use eval_runner::runner::{ConfirmChanged, EvalProgress, EvalRunRequest, run_eval};
use eval_runner::trial::ArmInput;
use harnesses::trial::Env;

use crate::library::LibraryRuntime;
use crate::preferences::eval_setup::{EvalModel, EvalSetup};
use crate::scheduling::eval_lane::{EvalLaneRefusal, RunLabel};
use waits::{RunBudget, RunWaiter, SignedOutRuns, WaitSeams};

pub mod most_used;
pub mod waits;

/// Reads one environment variable.
type Lookup = dyn Fn(&str) -> Option<OsString> + Send + Sync;

/// How a harness is probed: `probe` with the environment's lookup in production.
type Probe = dyn Fn(HarnessId, Env<'_>) -> Result<HarnessSetup, ProbeError> + Send + Sync;

/// How a probed harness's model catalog is read: `model_catalog` in production.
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

    /// This environment with the run's token budget: raising it while the run waits on it lets
    /// the run go on.
    #[must_use]
    pub fn with_run_budget(mut self, budget: RunBudget) -> Self {
        self.budget = budget;
        self
    }

    /// This environment with another clock, sleep and sign-in check, for tests.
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

/// A harness's probe answer and when it was asked.
type HeldProbe = (std::time::Instant, Result<HarnessSetup, ProbeError>);

impl ProbeCache {
    /// This process's cache, which [`EvalEnvironment::of_process`] probes through.
    pub fn of_process() -> &'static Self {
        static PROCESS: std::sync::OnceLock<ProbeCache> = std::sync::OnceLock::new();
        PROCESS.get_or_init(Self::default)
    }

    /// `harness`'s answer: the one held while it is fresh, else `probe`'s, which is kept. The
    /// lock isn't held while `probe` runs, so two callers may both probe a stale harness; the
    /// later answer is kept.
    ///
    /// # Errors
    ///
    /// Returns why the harness can't run trials, as `probe` answered.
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

    /// Forgets every answer: the next probe of each harness runs its version command.
    pub fn forget(&self) {
        self.held().clear();
    }

    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<HarnessId, HeldProbe>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Forgets this process's harness probes (Settings › Evals' Refresh): the next probe of each
/// harness asks it again.
pub fn forget_harness_probes() {
    ProbeCache::of_process().forget();
}

/// Why a run can't be planned or started.
#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    /// The version under test has no `evals/` cases.
    #[error("this version has no cases: add them under evals/")]
    NoTests,
    /// A chosen case isn't in the suite.
    #[error("there is no case {0}")]
    UnknownCase(CaseId),
    /// No chosen harness can run trials here; each says why.
    #[error("no harness here can run the cases")]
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
    /// The run began, then the Library refused one of its writes: it stopped there, keeping
    /// what it had stored.
    #[error("the run's results couldn't be saved: {0}")]
    NotSaved(String),
    /// A run is already going for this Library, or it closed.
    #[error(transparent)]
    Lane(#[from] EvalLaneRefusal),
    /// The plan has no Library skill to record (a folder plan); folder plans run with [`run`].
    #[error("a folder plan has no Library to record into")]
    NotALibraryRun,
    /// Every cell already ran under what the run would run on: nothing starts.
    #[error("up to date: every case already ran on this version")]
    UpToDate,
    /// A harness doesn't know the model the run asked it for: the run stopped at its first
    /// trial there.
    #[error("{} doesn't know the model {}", crate::harness_catalog::display_name(.0.harness), .0.model)]
    ModelRefused(ModelRefusal),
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
    /// The model each harness runs on when the eval names none for it: Set up evals' choice,
    /// or `kitling eval --model`. The eval's own `[models]` always wins.
    pub models: BTreeMap<HarnessId, EvalModel>,
    /// The effort each harness runs at with [`Self::models`]' model, when the eval names no
    /// model or effort for it: Set up evals' choice, or `kitling eval --effort`.
    pub efforts: BTreeMap<HarnessId, EvalEffort>,
    /// Models and efforts for this run only, per harness: each wins over the eval's own
    /// `[models]` and `[efforts]` (`EvalRunStart::models`, the Run popover's model menu).
    pub this_run: ModelPins,
    /// The model Claude Code judges task results on (Set up evals' drafting and judging model).
    pub judge_model: EvalModel,
    /// The tests to run; empty runs every test.
    pub cases: Vec<CaseId>,
    /// How many trials each case gets.
    pub depth: RunDepth,
    pub timeout: Duration,
    /// The most a trial may spend, in USD, for a harness with a spending cap.
    pub budget_usd: Option<String>,
    /// How many trials go at once in each harness (Set up evals' "trials at once"); harnesses
    /// always run side by side.
    pub parallelism: Parallelism,
}

/// One AI harness evals can run in, as Set up evals lists it.
#[derive(Clone, Debug)]
pub struct EvalHarness {
    pub harness: HarnessId,
    /// The version installed here, or why it can't run evals.
    pub probed: Result<String, ProbeError>,
    /// The models the harness itself offers, in its order: empty when it lists none (its spec
    /// has no `model_catalog`), isn't installed, or couldn't be asked.
    pub models: Vec<CatalogModel>,
}

impl EvalHarness {
    /// `harness` as installed at `version`, or not installed (`None`), listing no models: how a
    /// sandbox without harnesses answers a probe.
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

    /// This harness listing `models`, as a sandbox's fixed probe answers.
    #[must_use]
    pub fn with_models(mut self, models: Vec<CatalogModel>) -> Self {
        self.models = models;
        self
    }

    /// Whether the harness takes a reasoning effort at all (its spec's `effort_args`).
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

    /// The efforts `model` takes: its catalog entry's, else the harness's
    /// [`effort_levels`](Self::effort_levels); none when the harness takes no effort.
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

/// Every built-in harness with a headless mode, in the built-in order: the harnesses evals can
/// run in.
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
        // Collected so every catalog starts before any is joined (they run side by side).
        #[allow(clippy::needless_collect)]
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
    /// What the first pass runs, counted per harness, model and kind of trial, with its judge
    /// calls and the confirm trials a comparison can add: what estimates are made from.
    pub work: PlannedWork,
    /// Where the run is recorded; `None` for a folder run.
    pub library: Option<LibraryRun>,
    /// A before-update check of an update that carries its own cases: they run after the
    /// check, as their own run, once the check lets the update apply. They never decide it.
    pub own_cases: Option<OwnCases>,
    /// How a Library plan was made, so a run queued behind another is planned again once it
    /// has the lane ([`start`]): what that run stored meanwhile is reused, not run twice.
    pub replan: Option<Replan>,
}

/// What a Library plan was made from ([`plan_library`]).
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

    /// Whether every cell already ran under what the run would run on: nothing to start
    /// ("Up to date").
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
///
/// # Errors
///
/// Returns why the run can't go: a version the Library can't read or that isn't a skill, no
/// tests, no waiting update, or no harness that can run.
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
                // A baseline that delivers what the head does (an eval-only save) has nothing
                // to compare: the head runs alone.
                if baseline.arm.delivered_digest() != head.arm.delivered_digest() {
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

/// The run of the update's own cases: `incoming` alone, on its own suite. `None` when it
/// carries no cases.
fn own_cases(incoming: SkillUnderEval) -> Option<(EvalSuite, Vec<ArmInput>)> {
    Some((incoming.suite?, vec![incoming.arm]))
}

/// Plans [`OwnCases`] now (after its check stored its trials): `None` when the update
/// carries no cases, or every one already ran on it.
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

/// How `start` runs `cases` at `depth`: on its harnesses, each on the eval's model for it (or
/// the run's own), else `setup`'s; `setup`'s drafting model judges.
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
        judge_model: setup.drafting_model().clone(),
        cases,
        depth,
        timeout: eval_runner::runner::DEFAULT_TRIAL_TIMEOUT,
        budget_usd: None,
        parallelism: setup.parallelism(),
    }
}

/// The skill's stored results `start` may reuse: none for Run again, which runs every planned
/// trial.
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

/// The models of `choices`: each harness that has one, for estimates and the runner.
#[must_use]
pub fn chosen_models(choices: &BTreeMap<HarnessId, ModelChoice>) -> BTreeMap<HarnessId, String> {
    choices
        .iter()
        .filter_map(|(harness, choice)| Some((*harness, choice.model.clone()?)))
        .collect()
}

/// Probes each of `harnesses` in turn: those ready to run, and why each other was skipped.
/// [`EvalError::NoHarness`] names why each failed when none can run.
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

/// What each harness runs on now, its probed version and `choices`' model and effort: a stored
/// result on the same is reused.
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
    let judge = judge(&suite, &options.judge_model, environment, &lookup);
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

/// Whether a run confirms changes, the trials it runs, and the work they make.
///
/// `to_run` are the cells left once reused trials are taken out; when nothing is reused the
/// run's own `cells` are run as asked.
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

/// What a run produced, and how it ended.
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

/// What a run on a Library sends, in order: each trial as it starts and once it is stored,
/// then how the run ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalRunEvent {
    /// The run is recorded as started, at this time: its time left counts from here.
    Begun { started_at_ms: i64 },
    /// A pass planned its trials: the first pass, tie breaks, or confirm trials. They add to
    /// the run's one count.
    Planned(PlannedPass),
    /// "Trial 7 of 20 · Codex", counted across the whole run.
    TrialStarted {
        /// 1-based, across the whole run: it never restarts at 1.
        number: usize,
        /// Trials planned so far, across the whole run.
        total: usize,
        harness: HarnessId,
        case_id: CaseId,
    },
    /// A trial ended and is stored: what the run strip counts as it goes.
    TrialFinished(FinishedTrial),
    /// The run waits, for this reason, before its next trial; the trial that met a limit or a
    /// sign-out runs again once it goes on. `at_ms` is when it paused, on the run's clock.
    Paused { pause: RunPause, at_ms: i64 },
    /// The run goes on after a pause, at `at_ms`: its time left leaves the pause out.
    Resumed { at_ms: i64 },
    /// The run ended; the channel closes after this.
    Finished(Result<EvalRunFinished, EvalRunFailure>),
}

/// One pass of a running run, as planned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedPass {
    pub pass: RunPass,
    /// The cases it runs: "Confirming 2 changed cases".
    pub cases: usize,
    /// Its trials per harness, model and kind.
    pub work: PlannedWork,
}

/// One stored trial of a running run, as the run strip counts it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FinishedTrial {
    pub arm: Arm,
    pub harness: HarnessId,
    pub case_id: CaseId,
    pub trial_no: u32,
    /// What kind of trial it was: trigger trials and task trials are counted apart.
    pub kind: TrialKind,
    pub outcome: TrialOutcome,
    /// Input and output tokens together; `None` when the harness reported none.
    pub tokens: Option<u64>,
    pub duration_ms: u64,
    /// What it did, as stored: what See trial shows before the run ends.
    pub steps: Vec<TryStep>,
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
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalRunFailureKind {
    /// Another run held the lane, or the lane closed.
    Busy,
    /// The Library refused a read before the run began.
    Library,
    /// The run began, then the Library refused one of its writes: it stopped there.
    NotSaved,
    /// The version's files or cases couldn't be loaded.
    Skill,
    /// The run's thread couldn't start, or ended without saying how.
    Stopped,
    /// The plan or its cases couldn't run.
    Plan,
    /// No chosen harness can run here: why each can't, in a sentence ("Codex isn't
    /// installed").
    NoHarness { reasons: Vec<String> },
    /// A harness doesn't know the model the run asked it for (Change model).
    ModelRefused(ModelRefusal),
    /// Every case already ran on what the run would run on: nothing started.
    UpToDate,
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

/// How a run on a Library ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EvalRunFinished {
    pub status: EvalRunStatus,
    /// Trials that ran, a cancelled one included.
    pub trials: usize,
    pub check: CheckResult,
    /// What was tested, for the check's follow-up (`CheckResult::follow_up`).
    pub subject: RunSubject,
    /// From its start to its end, and the tokens its trials used: "Took 9 min · 130k tokens".
    pub took: RunTook,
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

/// What [`start`] does while another run of the Library goes or waits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WhenBusy {
    /// Refuse it ([`EvalError::Lane`]): an agent's run, told whose run holds the lane.
    Refuse,
    /// Queue it behind the others: it starts once every run before it ended (the person's
    /// runs and automatic runs). Cancelling it takes it out of the queue.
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
///
/// # Errors
///
/// Returns [`EvalError::UpToDate`] when every cell already ran (nothing starts),
/// [`EvalError::Lane`] while another run of the Library goes (when refusing) or once it closed,
/// [`EvalError::NotALibraryRun`] for a folder plan, or [`EvalError::Thread`].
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

/// `plan` made again from what it was made from, now its run has the lane; a plan that
/// reuses no stored result (Run again, a folder plan) is kept as it is.
///
/// # Errors
///
/// Returns why it can't go now: [`EvalError::UpToDate`] when the run before it stored every
/// trial it would run, or why the plan can't be made any more.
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

/// A run admitted at once, or waiting its turn.
enum Admitting {
    Now(crate::scheduling::eval_lane::EvalAdmission),
    Queued(crate::scheduling::eval_lane::QueuedRun),
}

/// A run thread's lane admission, progress channel and environment: what each run it records
/// reports to.
struct Going<'a> {
    runtime: &'a LibraryRuntime,
    environment: &'a EvalEnvironment,
    signed_out: SignedOutRuns,
    admission: &'a crate::scheduling::eval_lane::EvalAdmission,
    sender: &'a async_channel::Sender<EvalRunEvent>,
}

/// Whether a run says it has begun: the first run of a thread does; the update's own cases
/// that follow its check go on in the same strip.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Announce {
    Begun,
    Quietly,
}

impl Going<'_> {
    /// Records `plan` on `target` as `run_id` and runs it, reporting each event.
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

    /// Plans and runs the update's own cases after its check, as their own run. Whatever
    /// happens to it is logged: the check already decided.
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

/// A Library error once a run began: its results couldn't be saved.
fn not_saved(error: EvalError) -> EvalError {
    match error {
        EvalError::Library(detail) => EvalError::NotSaved(detail),
        other => other,
    }
}

/// Asks the Library's run `run_id` to stop (`CancelEvalRun`); `false` when it isn't the run
/// going.
#[must_use]
pub fn cancel(runtime: &LibraryRuntime, run_id: &EvalRunId) -> bool {
    runtime.scheduler().eval_lane().cancel(run_id)
}

/// Records a run on its Library as it goes: begun before its first trial (`BeginEvalRun`),
/// each trial as it ends (`RecordEvalTrial`), and its end (`FinishEvalRun`).
struct RunRecorder<'a> {
    runtime: &'a LibraryRuntime,
    plan: &'a EvalRunPlan,
    target: &'a LibraryRun,
    run_id: EvalRunId,
    started_at_ms: i64,
    /// What each of the plan's arms delivers, in the plan's order.
    delivered: Vec<(Arm, DeliveredDigest)>,
    /// The first trial the Library refused; the run stops there and ends with it.
    failed: Option<EvalError>,
    /// The tokens the trials' model judges used: counted in what the run took.
    judge_tokens: std::cell::Cell<u64>,
}

impl<'a> RunRecorder<'a> {
    /// Records the run as started now, with the trials its first pass plans.
    fn begin(
        runtime: &'a LibraryRuntime,
        plan: &'a EvalRunPlan,
        target: &'a LibraryRun,
        run_id: EvalRunId,
    ) -> Result<Self, EvalError> {
        let started_at_ms = now_ms();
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

    /// Stores `trial` with its `transcript`, then says what the run strip counts of it: its
    /// tokens with its judges' (`judge_tokens`), as the budget counts them.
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
            ended_at_ms: now_ms().max(self.started_at_ms),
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

    /// Records how the run ended; a run that stored no trial leaves nothing.
    fn finish(self, outcome: &EvalRunOutcome) -> Result<EvalRunFinished, EvalError> {
        let finished_at_ms = now_ms().max(self.started_at_ms);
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

/// The Evals overview's loaded heads and baselines, by Revision.
///
/// A Revision never changes, so one read (and its bytes verified) once is not read again
/// while it stays a head or a baseline; only those of the latest overview are kept.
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
/// Library's loads in the 7 and 30 days up to `now_ms`, with `baselines` the person chose and
/// what a next run runs on (`context`, [`run_context`]).
///
/// # Errors
///
/// Returns why the Library couldn't answer the listing, the runs or the loads. A head that
/// can't be read is that skill's card's error instead.
pub fn read_overview(
    runtime: &LibraryRuntime,
    baselines: &BTreeMap<ResourceId, RevisionId>,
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
    let mut loaded = BTreeMap::new();
    let mut versions = BTreeMap::new();
    let mut kept: BTreeSet<&RevisionId> = BTreeSet::new();
    // Every skill's head is read: a skill with runs but no tests still has a Quality score, a
    // skill with tests a suite, and a skill with neither, which is only offered an eval, the
    // Quality checks the picker suggests from. A listed skill's baseline is read too: what it
    // delivers decides whether there is anything to compare, and its cases which of the
    // head's changed.
    for skill in &skills {
        let Some(head) = skill.head() else {
            continue;
        };
        let read = |revision_id: &RevisionId| {
            cache.loaded(revision_id, || {
                read_revision(runtime, &skill.resource_id, revision_id)
            })
        };
        loaded.insert(skill.resource_id.clone(), read(&head.revision_id));
        kept.insert(&head.revision_id);
        if !skill.listed() {
            continue;
        }
        let baseline = baselines
            .get(&skill.resource_id)
            .and_then(|chosen| {
                skill
                    .versions
                    .iter()
                    .skip(1)
                    .find(|version| version.revision_id == *chosen)
            })
            .or_else(|| skill.previous());
        if let Some(baseline) = baseline {
            versions.insert(baseline.revision_id.clone(), read(&baseline.revision_id));
            kept.insert(&baseline.revision_id);
        }
    }
    cache.keep_only(&kept);
    Ok(EvalOverview {
        trial_stats: read_trial_stats(runtime)?,
        loads: read_recent_loads(runtime, now_ms)?,
        ..build_overview(&skills, &results, &loaded, &versions, baselines, context)
    })
}

/// Each Resource's loads in the 7 and 30 days up to `now_ms` (`ReadRecentLoads`).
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

/// Each skill's newest results per cell and newest run (`ReadEvalLatestResults`).
fn latest_results(runtime: &LibraryRuntime) -> Result<LatestEvalResults, EvalError> {
    match execute(runtime, |generation| {
        LibraryCommand::ReadEvalLatestResults { generation }
    })? {
        CommandResult::EvalLatestResults { results } => Ok(results),
        _ => Err(unexpected("an eval read")),
    }
}

/// Every skill's measured trials (`ReadEvalTrialStats`): what run estimates are made from.
///
/// # Errors
///
/// Returns [`EvalError::Library`] when the trials cannot be read.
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
///
/// # Errors
///
/// Returns why nothing was drafted: Claude Code can't run here, or its run failed, was
/// cancelled, or answered without the schema.
pub fn draft_cases(
    environment: &EvalEnvironment,
    model: &EvalModel,
    source: &DraftSource,
    cancel: &AtomicBool,
) -> Result<Vec<DraftCase>, EvalError> {
    let lookup = environment.lookup();
    let helper = claude_helper(environment, model.as_str(), &lookup)?;
    Ok(eval_runner::draft::draft_tests(
        &helper, source, &lookup, cancel,
    )?)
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

/// The model judge a suite needs, in Claude Code on `model`: `None` when no case is
/// model-judged, or when Claude Code can't run (its graders then stay ungraded). The judge
/// never follows the trials' model.
fn judge(
    suite: &EvalSuite,
    model: &EvalModel,
    environment: &EvalEnvironment,
    lookup: Env<'_>,
) -> Option<eval_runner::helper::ClaudeHelper> {
    if !suite.cases().iter().any(EvalCase::is_model_judged) {
        return None;
    }
    claude_helper(environment, model.as_str(), lookup)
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
        delivered: Some(arm.delivered_digest()),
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
