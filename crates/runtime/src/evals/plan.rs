//! Plans a run: which versions, arms, harnesses and trials, before anything starts.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use domain::eval_result::Arm;
use domain::eval_run::EvalTrigger;
use domain::eval_suite::{
    CaseId, DeliveredDigest, EvalCase, EvalEffort, EvalSuite, ModelChoice, ModelPins,
};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::commands::{CommandResult, LibraryCommand};
use engine::eval_checks::{CheckResult, EvalRunStart, RunSubject, run_check};
use engine::eval_estimate::{CaseShape, Parallelism, PlannedWork, RunArms};
use engine::eval_records::LatestEvalArm;
use engine::eval_reuse::Reusable;
use engine::eval_run::{EvalCell, EvalRunReport, RunCells, RunDepth, TrialRecord, compared_arms};
use engine::eval_statistics::RunOn;
use engine::eval_summary::{EvalSummary, SummaryInput, case_measures, summarize};
use eval_runner::arm::{SkillUnderEval, from_revision, revision_facts};
use eval_runner::probe::{HarnessSetup, ProbeError};
use eval_runner::runner::{ConfirmChanged, EvalRunRequest};
use eval_runner::trial::ArmInput;
use harnesses::trial::Env;

use super::drafting::eval_helper;
use super::environment::EvalEnvironment;
use super::{EvalError, execute, read_incoming, read_revision, unexpected};
use crate::library::LibraryRuntime;
use crate::preferences::eval_setup::{EvalModel, EvalSetup};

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
    pub(super) start: EvalRunStart,
    pub(super) suite_from: Option<RevisionId>,
    pub(super) setup: EvalSetup,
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

pub(super) fn plan_library_from(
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
pub(super) fn update_check(
    head: SkillUnderEval,
    incoming: SkillUnderEval,
) -> (Option<EvalSuite>, Vec<ArmInput>) {
    (head.suite, vec![head.arm, incoming.arm])
}

pub(super) fn own_cases(incoming: SkillUnderEval) -> Option<(EvalSuite, Vec<ArmInput>)> {
    Some((incoming.suite?, vec![incoming.arm]))
}

pub(super) fn plan_own_cases(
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

pub(super) fn run_options(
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
pub(super) fn plan_arms(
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
            run_budget_usd_micros: None,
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

/// The model judge a suite needs, on the setup's enabled `harness` and `model`: `None` when no
/// case is model-judged, or when the harness can't run (its graders then stay ungraded). The
/// judge never follows the trials' model.
pub(super) fn judge(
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
