//! The Evals page's read model: one card per listed skill, built from storage's rows and each
//! skill's head (docs/evals-plan.md, Desktop).
//!
//! The desktop reads the rows (each skill's newest trial per (delivered files, harness, case,
//! trial number), and its newest run), the head Revisions and their baselines; everything
//! decided from them (the baseline, the latest results per harness, the score's history,
//! which tests a check runs, whether the skill needs the person, what a stopped run is
//! missing, what a next run would reuse, and whether a result is stale) is here. Words are
//! the presenter's.
//!
//! Results are read by content, cell by cell: a version shows the trials of every run whose
//! arm delivered the same files (an eval-only save shows its earlier version's), a run that
//! stopped after some cases shows those and older runs still show the rest, as long as they
//! ran under the same model and harness version as the newest. Only trials of the case as it
//! is now count. Trials of a run that is running, was cancelled or was interrupted count for
//! the cells they finished.

use std::collections::{BTreeMap, BTreeSet};

use domain::eval_result::{Arm, CaseCounts, EvalResultV1, TrialOutcome};
use domain::eval_run::{EvalRunId, EvalRunStatus};
use domain::eval_suite::{
    CaseDigest, CaseId, DeliveredDigest, EvalEffort, EvalSuite, ModelPins, TrialKind,
};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};

use crate::eval_checks::{UnfinishedTrials, failing_update_cases, unfinished_update_trials};
use crate::eval_estimate::{CaseShape, TrialStats};
use crate::eval_records::{
    EvalArmRecord, EvalChecks, EvalSkill, EvalTrialRecord, LatestEvalArm, LatestEvalResults,
    LatestEvalRun,
};
use crate::eval_reuse::{Reusable, RunContext};
use crate::eval_run::EvalCell;
use crate::eval_scoring::{QualityResult, RevisionFacts, SecurityLevel, Uplift};
use crate::eval_statistics::{
    ChangeVerdict, ComparisonKey, Measure, RunOn, is_regression_case, is_stale,
};
use crate::eval_summary::{
    ArmCounts, CaseMeasures, EvalSummary, HarnessRun, SummaryInput, case_measures, score_of,
    summarize,
};
use crate::eval_trial::TryStep;
use crate::upstream::PauseReason;

/// The Evals page's data.
#[derive(Clone, Debug, Default)]
pub struct EvalOverview {
    pub skills: Vec<EvalSkillCard>,
    /// The skills with no eval and no runs, by name: what an eval can be added to.
    pub untested: Vec<UntestedSkill>,
    /// How often the Library saw each skill loaded before the overview was read; a skill
    /// with no load in the last 30 days is left out.
    pub loads: BTreeMap<ResourceId, RecentLoads>,
    /// Every skill's measured trials: what each card's next run is estimated from.
    pub trial_stats: TrialStats,
    /// What a next run runs on: what each card's reuse and staleness were decided against.
    pub context: RunContext,
}

/// What a finished run took: from its start to its end, and the tokens its trials used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunTook {
    pub duration_ms: u64,
    pub tokens: u64,
}

/// The newest run of a skill's head: how far it got, and what it is missing once it stopped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LatestRunState {
    pub run_id: EvalRunId,
    /// `Running`, or `Cancelled`/`Interrupted` for a run that stopped ("Stopped at 7 of 13").
    pub status: EvalRunStatus,
    /// Trials it recorded.
    pub finished: u32,
    /// Trials it planned at its start (the first pass).
    pub planned: u32,
    /// The planned trials it never recorded, in plan order: what Finish run runs. Empty
    /// unless it stopped.
    pub missing: Vec<EvalCell>,
    /// Its head's trigger trials so far ("Triggers 5 of 6 so far").
    pub triggers: CaseCounts,
    /// Its head's task trials so far ("Task 1 of 1 so far").
    pub tasks: CaseCounts,
}

/// How many times the Library saw a Resource loaded (`resource_activity_events`) in the 7 and
/// the 30 days up to a moment: the picker's "Used 41 times this week".
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RecentLoads {
    /// Loads in the last 7 days.
    pub week: u32,
    /// Loads in the last 30 days, the week's included.
    pub month: u32,
}

/// A skill with no `evals/` cases and no runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UntestedSkill {
    pub resource_id: ResourceId,
    pub name: String,
    /// The head Revision and its version number, which an added eval builds on.
    pub head: Option<(RevisionId, u32)>,
    /// The head's Quality checks, in [`crate::eval_scoring::QualityCheck::ALL`] order; empty
    /// when the head wasn't read or isn't a skill.
    pub quality: Vec<QualityResult>,
}

/// One failing test on one harness: the first try that didn't pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalFailure {
    pub case_id: CaseId,
    pub harness: HarnessId,
    /// A failure or an infrastructure failure, never a pass.
    pub outcome: TrialOutcome,
}

/// Which harness ran, as the inspector names it ("Claude Code 2.1.330 · haiku").
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRanOn {
    pub harness: HarnessId,
    pub version: String,
    /// The model the trials ran on.
    pub model: String,
    /// The effort the trials were asked to run at; `None` for the harness's or model's default.
    pub effort: Option<EvalEffort>,
}

/// A result on one harness that ran on another harness version or model than a run would now:
/// "Ran on Claude Code 2.1.329, now 2.1.331."
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StaleResult {
    pub harness: HarnessId,
    pub ran: RunOn,
    pub now: RunOn,
}

/// One skill on the Evals page.
#[derive(Clone, Debug)]
pub struct EvalSkillCard {
    pub resource_id: ResourceId,
    pub name: String,
    pub head: Option<(RevisionId, u32)>,
    /// The baseline: the version before, or the one the person chose with Compare with.
    pub previous: Option<(RevisionId, u32)>,
    /// Every listed version, newest first, for Compare with.
    pub versions: Vec<(RevisionId, u32)>,
    /// The person's checks.
    pub checks: EvalChecks,
    /// Why a waiting update from the skill's source waits, when one does.
    pub update_waiting: Option<PauseReason>,
    /// Whether any run tested the head.
    pub head_tested: bool,
    /// The tests the baseline passed every time: what an on-save check runs.
    pub baseline_regression_cases: Vec<CaseId>,
    /// The tests the head passed every time: what a before-update check runs.
    pub head_regression_cases: Vec<CaseId>,
    /// Each failing test's tries, beside the baseline's, for the try viewer.
    pub tries: Vec<TryComparison>,
    /// Results committed to the skill's repository (`evals/results/*.json`), never blended
    /// with this Mac's.
    pub repository: Vec<RepositoryResult>,
    /// The head Revision's cases, as a run plans them.
    pub cases: Vec<CaseShape>,
    /// Each of the head Revision's cases with its prompt, in case order, so the page names a
    /// case by what it asks rather than by its id.
    pub prompts: Vec<(CaseId, String)>,
    /// The models the head's eval names per harness (`evals/config.toml`).
    pub models: ModelPins,
    /// Why the suite can't be read, when it can't.
    pub suite_error: Option<SuiteError>,
    /// Whether the skill came from a source; see [`EvalSkill::from_source`].
    pub from_source: bool,
    pub summary: EvalSummary,
    pub quality: Vec<QualityResult>,
    /// (version, score) oldest first, for the sparkline and the chart.
    pub history: Vec<(u32, u32)>,
    pub ran_on: Vec<EvalRanOn>,
    /// What the baseline's results ran on, on each harness the head ran: "not compared with
    /// sonnet runs" when its model differs.
    pub previous_ran_on: Vec<EvalRanOn>,
    /// When the latest run of the head finished.
    pub ran_at_ms: Option<i64>,
    /// The first failure per (harness, test), in that order.
    pub failures: Vec<EvalFailure>,
    /// The agent that started the run that last tested the head (`agent:<name>`), with the
    /// tokens that run spent; `None` when the user started it or nothing tested the head.
    pub started_by_agent: Option<(String, u64)>,
    /// What the latest run of the head took.
    pub took: Option<RunTook>,
    /// The newest run of the head, whatever its status; `None` when none tested it.
    pub latest_run: Option<LatestRunState>,
    /// The waiting update's trials that never finished in the skill's newest run, when that
    /// run was its before-update check ("Update waits: 3 trials timed out.").
    pub update_check_unfinished: Option<UnfinishedTrials>,
    /// The cases the head passed every time that the waiting update failed in the skill's
    /// newest run, when that run was its before-update check ("1 case v5 passed every time now
    /// fails.").
    pub update_check_failing: Option<u32>,
    /// What the head delivers (its files without `evals/`), when its files were read.
    pub delivered: Option<DeliveredDigest>,
    /// What the baseline (`previous`) delivers, when known. The same as `delivered`: there is
    /// nothing to compare, and a run tests the head alone.
    pub previous_delivered: Option<DeliveredDigest>,
    /// What each installed harness a run offers would run on for this eval.
    pub run_on: BTreeMap<HarnessId, RunOn>,
    /// The stored trials a next run reuses ([`crate::eval_reuse::cells_to_run`]).
    pub reusable: Reusable,
    /// The head's results on a harness version or model other than a run's now.
    pub stale: Vec<StaleResult>,
    /// The head's cases that failed in its latest result, in case order.
    pub failed_cases: Vec<CaseId>,
    /// The head's cases that are new or changed since the baseline's, in case order; empty
    /// when the baseline's cases weren't read.
    pub changed_cases: Vec<CaseId>,
}

impl EvalSkillCard {
    /// Whether the head delivers the same files as its baseline (an eval-only save): nothing
    /// to compare, so a run tests the head alone.
    #[must_use]
    pub fn delivers_as_baseline(&self) -> bool {
        self.delivered.is_some() && self.delivered == self.previous_delivered
    }

    /// Whether the head tested worse than its baseline (or a tradeoff), or a measure moved down
    /// too close to call (updates stay safe: the person decides), and the person hasn't chosen
    /// to keep it: they decide between going back and keeping it.
    #[must_use]
    pub fn awaiting_decision(&self) -> bool {
        let worse = matches!(
            self.summary.comparison.verdict(),
            Some(ChangeVerdict::Worse | ChangeVerdict::Tradeoff(_))
        ) || matches!(
            crate::eval_checks::check_result(&self.summary),
            crate::eval_checks::CheckResult::TooCloseDown { .. }
        );
        let kept = self.head.as_ref().map(|(head, _)| head) == self.checks.kept_revision.as_ref();
        worse && !kept
    }

    /// Whether the skill needs the person: worse than before and not kept, an update its check
    /// held as worse, too close to call, or unfinished, a suite that can't be read, a run that
    /// couldn't finish, or a skill that makes results worse.
    #[must_use]
    pub fn needs_you(&self) -> bool {
        self.awaiting_decision()
            || matches!(
                self.update_waiting,
                Some(PauseReason::Regressed | PauseReason::Unfinished | PauseReason::TooClose)
            )
            || (self.suite_error.is_some() && !self.from_source)
            || (self.summary.scored.is_none() && self.summary.infrastructure_failures > 0)
            || self.summary.uplift.is_some_and(Uplift::makes_worse)
    }
}

/// One try as the try viewer shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TryView {
    pub trial_no: u32,
    pub outcome: TrialOutcome,
    pub steps: Vec<TryStep>,
}

/// A failing test's tries in the current version and in the baseline, side by side.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TryComparison {
    pub case_id: CaseId,
    pub harness: HarnessId,
    /// The test's prompt, when the suite could be read.
    pub prompt: Option<String>,
    /// What the test passes on, in words ("Passes when the skill loads."), when the suite
    /// could be read.
    pub criterion: Option<String>,
    pub current: Vec<TryView>,
    pub baseline: Vec<TryView>,
}

/// One committed result, as the inspector names it ("v5 tested in the repository: 92").
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepositoryResult {
    pub version: u32,
    pub harness: HarnessId,
    pub harness_version: String,
    pub model: String,
    pub score: Option<u32>,
    /// The file it was read from, relative to the skill.
    pub path: String,
    pub ran_at: String,
}

/// What the desktop read from a skill's head Revision (or its baseline's).
#[derive(Clone, Debug, Default)]
pub struct LoadedHead {
    /// `None` when the head has no `evals/` cases.
    pub suite: Option<EvalSuite>,
    /// Why the head's `evals/` cases can't be read, when they can't; the facts still are.
    pub suite_error: Option<SuiteError>,
    /// `None` when the head isn't a skill.
    pub facts: Option<RevisionFacts>,
    /// The results committed in its files, each with the file it came from.
    pub committed: Vec<(String, EvalResultV1)>,
    /// What it delivers to a harness: its files without `evals/`.
    pub delivered: Option<DeliveredDigest>,
}

/// Why a skill's head couldn't be read for the overview: a plain sentence to show, and the
/// reader's own text for a Details disclosure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SuiteError {
    /// A plain sentence, ending in a period, that says what is wrong.
    pub message: String,
    /// The reader's raw error text.
    pub detail: String,
}

/// A skill's head as read for the overview, or why it couldn't be.
pub type LoadedSkill = Result<LoadedHead, SuiteError>;

/// The first try that didn't pass, per (harness, test), in that order.
#[must_use]
pub fn first_failures<'a>(
    trials: impl IntoIterator<Item = (HarnessId, &'a CaseId, &'a TrialOutcome)>,
) -> Vec<EvalFailure> {
    let mut failures: BTreeMap<(HarnessId, &CaseId), &TrialOutcome> = BTreeMap::new();
    for (harness, case_id, outcome) in trials {
        if *outcome != TrialOutcome::Pass {
            failures.entry((harness, case_id)).or_insert(outcome);
        }
    }
    failures
        .into_iter()
        .map(|((harness, case_id), outcome)| EvalFailure {
            case_id: case_id.clone(),
            harness,
            outcome: outcome.clone(),
        })
        .collect()
}

/// Builds the overview from storage's newest results.
///
/// Also from each skill's loaded head (`loaded`, by skill; an untested skill's gives its Quality
/// checks) and baseline (`versions`, by Revision; any other version may be left out), the
/// baselines the person chose, and what a next run runs on (`context`). The Library's
/// [`RecentLoads`] are the caller's to add.
#[must_use]
pub fn build_overview(
    skills: &[EvalSkill],
    results: &LatestEvalResults,
    loaded: &BTreeMap<ResourceId, LoadedSkill>,
    versions: &BTreeMap<RevisionId, LoadedSkill>,
    baselines: &BTreeMap<ResourceId, RevisionId>,
    context: &RunContext,
) -> EvalOverview {
    let mut latest: BTreeMap<&ResourceId, LatestArms<'_>> = BTreeMap::new();
    let mut by_resource: BTreeMap<&ResourceId, Vec<&LatestEvalArm>> = BTreeMap::new();
    let mut run_tokens: BTreeMap<&EvalRunId, u64> = BTreeMap::new();
    for arm in &results.arms {
        latest.entry(&arm.resource_id).or_default().add(arm);
        by_resource.entry(&arm.resource_id).or_default().push(arm);
        let (input, output) = arm.arm.tokens();
        *run_tokens.entry(&arm.run_id).or_default() += input + output;
    }
    let none = LatestArms::default();
    let cards = skills
        .iter()
        .filter(|skill| skill.listed())
        .map(|skill| {
            let arms = by_resource
                .get(&skill.resource_id)
                .map_or(&[][..], Vec::as_slice);
            let mut card = card(
                skill,
                latest.get(&skill.resource_id).unwrap_or(&none),
                arms,
                loaded.get(&skill.resource_id),
                versions,
                baselines.get(&skill.resource_id),
                context,
            );
            if let Some(newest) = card
                .head
                .as_ref()
                .and_then(|(head, _)| newest_head_arm(arms, head, card.delivered.as_ref()))
            {
                let tokens = run_tokens.get(&newest.run_id).copied().unwrap_or(0);
                card.started_by_agent = newest.started_by.clone().map(|agent| (agent, tokens));
                card.took = Some(RunTook {
                    duration_ms: u64::try_from(newest.finished_at_ms - newest.started_at_ms)
                        .unwrap_or(0),
                    tokens,
                });
            }
            let newest_run = results
                .runs
                .iter()
                .find(|run| run.resource_id == skill.resource_id);
            card.latest_run = card
                .head
                .as_ref()
                .and_then(|(head, _)| latest_run_state(newest_run?, arms, head, &card.versions));
            card.update_check_unfinished =
                newest_run.and_then(|run| unfinished_update_trials(run, arms, &card.versions));
            card.update_check_failing = newest_run.and_then(|run| {
                failing_update_cases(run, arms, &card.versions, &card.head_regression_cases)
            });
            card
        })
        .collect();
    let untested = skills
        .iter()
        .filter(|skill| !skill.listed())
        .map(|skill| UntestedSkill {
            resource_id: skill.resource_id.clone(),
            name: skill.name.clone(),
            head: skill
                .head()
                .map(|head| (head.revision_id.clone(), head.number)),
            quality: loaded
                .get(&skill.resource_id)
                .and_then(|loaded| loaded.as_ref().ok()?.facts.as_ref())
                .map_or_default(|facts| facts.quality.clone()),
        })
        .collect();
    EvalOverview {
        skills: cards,
        untested,
        loads: BTreeMap::new(),
        trial_stats: TrialStats::default(),
        context: context.clone(),
    }
}

/// The newest of a skill's `arms` to test `head` (or, when known, what it delivers): its run
/// is the one the inspector describes (who started it, what it took), with the tokens every
/// arm of that run still listed spent.
fn newest_head_arm<'a>(
    arms: &[&'a LatestEvalArm],
    head: &RevisionId,
    delivered: Option<&DeliveredDigest>,
) -> Option<&'a LatestEvalArm> {
    arms.iter()
        .copied()
        .filter(|latest| match (&latest.arm.arm, delivered) {
            (Arm::Revision(_), Some(delivered)) => latest.arm.delivered_digest == *delivered,
            (Arm::Revision(revision), None) => revision == head,
            (Arm::NoSkill, _) => false,
        })
        .max_by_key(|latest| latest.finished_at_ms)
}

/// `run`, a skill's newest run, as its head's latest run: `None` when it didn't test `head`, or
/// tested a version the skill doesn't list (a waiting update). `arms` are the skill's newest
/// trials; those of `run` are all it recorded, since it is the newest.
fn latest_run_state(
    run: &LatestEvalRun,
    arms: &[&LatestEvalArm],
    head: &RevisionId,
    versions: &[(RevisionId, u32)],
) -> Option<LatestRunState> {
    let tests_head = run
        .planned
        .iter()
        .any(|cell| matches!(&cell.arm, Arm::Revision(revision) if revision == head));
    let listed = run.planned.iter().all(|cell| match &cell.arm {
        Arm::Revision(revision) => versions.iter().any(|(listed, _)| listed == revision),
        Arm::NoSkill => true,
    });
    if !tests_head || !listed {
        return None;
    }
    let recorded: Vec<&LatestEvalArm> = arms
        .iter()
        .copied()
        .filter(|latest| latest.run_id == run.run_id)
        .collect();
    let mut triggers = CaseCounts::default();
    let mut tasks = CaseCounts::default();
    for latest in recorded
        .iter()
        .filter(|latest| matches!(&latest.arm.arm, Arm::Revision(revision) if revision == head))
    {
        for trial in &latest.arm.trials {
            match trial.kind {
                TrialKind::ShouldLoad | TrialKind::ShouldNotLoad => triggers.record(&trial.outcome),
                TrialKind::Task => tasks.record(&trial.outcome),
            }
        }
    }
    let missing = if run.status.is_stopped() {
        let done: BTreeSet<(&Arm, HarnessId, &CaseId, u32)> = recorded
            .iter()
            .flat_map(|latest| {
                latest.arm.trials.iter().map(|trial| {
                    (
                        &latest.arm.arm,
                        latest.arm.harness,
                        &trial.case_id,
                        trial.trial_no,
                    )
                })
            })
            .collect();
        run.planned
            .iter()
            .filter(|cell| !done.contains(&(&cell.arm, cell.harness, &cell.case_id, cell.trial_no)))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    Some(LatestRunState {
        run_id: run.run_id.clone(),
        status: run.status,
        finished: run.recorded,
        planned: u32::try_from(run.planned.len()).unwrap_or(u32::MAX),
        missing,
        triggers,
        tasks,
    })
}

/// How `candidate` did in one run against the run's other version.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunComparison {
    pub verdict: ChangeVerdict,
    /// The other version the run tested.
    pub baseline: RevisionId,
    /// The other version's score out of 100, then the candidate's, when both were graded.
    pub scores: Option<(u32, u32)>,
}

/// The verdict of `candidate` in `run`, against the run's other version.
///
/// Per harness, the candidate's cases are compared with the baseline's under each arm's own
/// key. `None` when the run tested no other version, or no harness could be compared. Quality
/// is left out, so a tradeoff is decided from the cases' cost alone.
#[must_use]
pub fn run_verdict(
    run: &crate::eval_records::EvalRunRecord,
    candidate: &RevisionId,
) -> Option<ChangeVerdict> {
    run_comparison(run, candidate).map(|compared| compared.verdict)
}

/// [`run_verdict`] with the version it compared against and both scores.
#[must_use]
pub fn run_comparison(
    run: &crate::eval_records::EvalRunRecord,
    candidate: &RevisionId,
) -> Option<RunComparison> {
    let is_candidate = |arm: &Arm| matches!(arm, Arm::Revision(revision) if revision == candidate);
    let is_baseline = |arm: &Arm| matches!(arm, Arm::Revision(revision) if revision != candidate);
    let runs = run
        .arms
        .iter()
        .filter(|arm| is_candidate(&arm.arm))
        .map(|current| HarnessRun {
            key: key(current),
            current: counts(current),
            baseline: run
                .arms
                .iter()
                .find(|arm| arm.harness == current.harness && is_baseline(&arm.arm))
                .map(|arm| (key(arm), counts(arm))),
            without_skill: None,
        })
        .collect();
    let baseline = run.arms.iter().find_map(|arm| match &arm.arm {
        Arm::Revision(revision) if revision != candidate => Some(revision.clone()),
        _ => None,
    })?;
    let summary = summarize(&SummaryInput {
        quality: Vec::new(),
        security: SecurityLevel::None,
        idle_tokens: None,
        baseline_idle_tokens: None,
        runs,
        measures: trial_measures(run.arms.iter().flat_map(|arm| &arm.trials)),
        initial_trials: crate::eval_run::RunDepth::Standard.most_per_case(),
    });
    Some(RunComparison {
        verdict: summary.comparison.verdict()?,
        baseline,
        scores: summary.baseline_score.zip(summary.score()),
    })
}

/// One (delivered files, harness)'s newest trials, cell by cell: the newest recorded arm,
/// which keys them, with when its run finished, and the newest trial of each case and trial
/// number recorded under that key.
#[derive(Clone)]
struct Recorded<'a> {
    newest: &'a EvalArmRecord,
    finished_at_ms: i64,
    /// By case, then trial number.
    trials: Vec<&'a EvalTrialRecord>,
}

impl<'a> Recorded<'a> {
    fn of(latest: &'a LatestEvalArm) -> Self {
        Self {
            newest: &latest.arm,
            finished_at_ms: latest.finished_at_ms,
            trials: latest.arm.trials.iter().collect(),
        }
    }

    /// Adds `latest`'s trials of the (case, trial number) cells this doesn't hold yet; when
    /// `latest` is newer, its own trials win and it keys the rest. Trials under another key
    /// (model or harness version) than the newest's are left out: they measured something
    /// else.
    fn merge(&mut self, latest: &'a LatestEvalArm) {
        let same_key = self.newest.model == latest.arm.model
            && self.newest.harness_version == latest.arm.harness_version;
        let older = if latest.finished_at_ms > self.finished_at_ms {
            let older = std::mem::replace(&mut self.trials, latest.arm.trials.iter().collect());
            self.newest = &latest.arm;
            self.finished_at_ms = latest.finished_at_ms;
            older
        } else {
            latest.arm.trials.iter().collect()
        };
        if !same_key {
            return;
        }
        let held: BTreeSet<(&CaseId, u32)> = self
            .trials
            .iter()
            .map(|trial| (&trial.case_id, trial.trial_no))
            .collect();
        let added: Vec<&EvalTrialRecord> = older
            .into_iter()
            .filter(|trial| !held.contains(&(&trial.case_id, trial.trial_no)))
            .collect();
        self.trials.extend(added);
        self.trials.sort_by(|left, right| {
            (&left.case_id, left.trial_no).cmp(&(&right.case_id, right.trial_no))
        });
    }

    /// Only the trials of the cases as they are now (`digests`; every trial when the suite
    /// isn't known): a trial of an edited or removed case measured something else. `None` when
    /// none is left.
    fn current(&self, digests: Option<&BTreeMap<CaseId, CaseDigest>>) -> Option<Self> {
        let Some(digests) = digests else {
            return Some(self.clone());
        };
        let trials: Vec<&'a EvalTrialRecord> = self
            .trials
            .iter()
            .copied()
            .filter(|trial| digests.get(&trial.case_id) == Some(&trial.case_digest))
            .collect();
        (!trials.is_empty()).then(|| Self {
            trials,
            ..self.clone()
        })
    }

    /// Counts per case, infrastructure failures kept apart.
    fn case_counts(&self) -> BTreeMap<CaseId, CaseCounts> {
        let mut counts: BTreeMap<CaseId, CaseCounts> = BTreeMap::new();
        for trial in &self.trials {
            counts
                .entry(trial.case_id.clone())
                .or_default()
                .record(&trial.outcome);
        }
        counts
    }

    fn counts(&self) -> ArmCounts {
        arm_counts(self.trials.iter().copied())
    }
}

/// One skill's newest trials per (delivered files, harness), cell by cell, and what each
/// tested Revision delivered.
#[derive(Default)]
struct LatestArms<'a> {
    by_content: BTreeMap<DeliveredDigest, BTreeMap<HarnessId, Recorded<'a>>>,
    delivered: BTreeMap<RevisionId, DeliveredDigest>,
}

impl<'a> LatestArms<'a> {
    /// Adds `latest`'s trials: the newest per cell win.
    fn add(&mut self, latest: &'a LatestEvalArm) {
        if let Arm::Revision(revision) = &latest.arm.arm {
            self.delivered
                .insert(revision.clone(), latest.arm.delivered_digest.clone());
        }
        let harnesses = self
            .by_content
            .entry(latest.arm.delivered_digest.clone())
            .or_default();
        match harnesses.get_mut(&latest.arm.harness) {
            Some(held) => held.merge(latest),
            None => {
                harnesses.insert(latest.arm.harness, Recorded::of(latest));
            }
        }
    }

    /// What `revision` delivers: `known` (read from its files) when given, else what its own
    /// arms recorded.
    fn delivered_by(
        &self,
        revision: &RevisionId,
        known: Option<&DeliveredDigest>,
    ) -> Option<DeliveredDigest> {
        known.or_else(|| self.delivered.get(revision)).cloned()
    }

    /// The newest trials per harness of whatever delivered `delivered`.
    fn content(
        &self,
        delivered: Option<&DeliveredDigest>,
    ) -> Option<&BTreeMap<HarnessId, Recorded<'a>>> {
        self.by_content.get(delivered?)
    }
}

fn counts(arm: &EvalArmRecord) -> ArmCounts {
    arm_counts(&arm.trials)
}

/// The counts of `trials`, with whether the skill loaded in each.
fn arm_counts<'t>(trials: impl IntoIterator<Item = &'t EvalTrialRecord>) -> ArmCounts {
    let mut counts = ArmCounts::default();
    for trial in trials {
        counts.record(
            &trial.case_id,
            &trial.outcome,
            &trial.metrics,
            trial.skill_load(),
        );
    }
    counts
}

fn key(arm: &EvalArmRecord) -> ComparisonKey {
    ComparisonKey {
        harness: arm.harness,
        model: arm.model.clone(),
        effort: arm.asked_effort.clone(),
        harness_version: arm.harness_version.clone(),
    }
}

/// The head's latest runs, read harness by harness.
#[derive(Default)]
struct HeadRuns {
    runs: Vec<HarnessRun>,
    ran_on: Vec<EvalRanOn>,
    previous_ran_on: Vec<EvalRanOn>,
    ran_at_ms: Option<i64>,
    failures: Vec<EvalFailure>,
    tries: Vec<TryComparison>,
    stale: Vec<StaleResult>,
}

/// The head's newest trials on each harness (what it delivers: `head`) against the
/// baseline's (`baseline`; `None` when it delivers the same files or isn't known) and the run
/// without the skill, only of the cases as they are now (`digests`). A harness whose results
/// ran on another version or model than a run would now (`run_on`) is stale.
fn head_runs(
    latest: &LatestArms<'_>,
    head: Option<&DeliveredDigest>,
    baseline: Option<&DeliveredDigest>,
    digests: Option<&BTreeMap<CaseId, CaseDigest>>,
    suite: Option<&EvalSuite>,
    run_on: &BTreeMap<HarnessId, RunOn>,
) -> HeadRuns {
    let mut read = HeadRuns::default();
    let Some(current) = latest.content(head) else {
        return read;
    };
    let baseline = latest.content(baseline);
    let baseline_on = |harness: &HarnessId| {
        baseline
            .and_then(|arms| arms.get(harness))
            .and_then(|recorded| recorded.current(digests))
    };
    let nothing = DeliveredDigest::nothing();
    let without = latest.content(Some(&nothing));
    let mut failing = Vec::new();
    for (&harness, recorded) in current {
        let Some(recorded) = recorded.current(digests) else {
            continue;
        };
        let arm = recorded.newest;
        read.ran_at_ms = read.ran_at_ms.max(Some(recorded.finished_at_ms));
        read.ran_on.push(EvalRanOn {
            harness,
            version: arm.harness_version.clone(),
            model: arm.model.clone(),
            effort: arm.asked_effort.clone(),
        });
        let ran = RunOn {
            harness_version: arm.harness_version.clone(),
            model: arm.asked_model.clone(),
            effort: arm.asked_effort.clone(),
        };
        if let Some(now) = run_on.get(&harness)
            && is_stale(&ran, now)
        {
            read.stale.push(StaleResult {
                harness,
                ran,
                now: now.clone(),
            });
        }
        failing.extend(
            recorded
                .trials
                .iter()
                .map(|trial| (harness, &trial.case_id, &trial.outcome)),
        );
        let baseline = baseline_on(&harness);
        if let Some(baseline) = &baseline {
            read.previous_ran_on.push(EvalRanOn {
                harness,
                version: baseline.newest.harness_version.clone(),
                model: baseline.newest.model.clone(),
                effort: baseline.newest.asked_effort.clone(),
            });
        }
        read.tries.extend(try_comparisons(
            &recorded,
            baseline.as_ref(),
            harness,
            suite,
        ));
        read.runs.push(HarnessRun {
            key: key(arm),
            current: recorded.counts(),
            baseline: baseline.map(|baseline| (key(baseline.newest), baseline.counts())),
            without_skill: without
                .and_then(|arms| arms.get(&harness))
                .and_then(|recorded| recorded.current(digests))
                .map(|recorded| recorded.counts()),
        });
    }
    read.failures = first_failures(failing);
    read
}

/// The baseline: an earlier version the person chose, else the one before the head.
fn baseline_version(
    skill: &EvalSkill,
    versions: &[(RevisionId, u32)],
    chosen: Option<&RevisionId>,
) -> Option<(RevisionId, u32)> {
    chosen
        .and_then(|chosen| {
            versions
                .iter()
                .skip(1)
                .find(|(id, _)| id == chosen)
                .cloned()
        })
        .or_else(|| {
            skill
                .previous()
                .map(|version| (version.revision_id.clone(), version.number))
        })
}

/// Each tested version's score, oldest first; the head's point is the summary's own score, so
/// the chart and the number agree. A version reads the results of whatever delivered what it
/// delivers (`delivered`).
fn history(
    skill: &EvalSkill,
    latest: &LatestArms<'_>,
    delivered: &dyn Fn(&RevisionId) -> Option<DeliveredDigest>,
    head: Option<(u32, u32)>,
) -> Vec<(u32, u32)> {
    let mut history: Vec<(u32, u32)> = skill
        .versions
        .iter()
        .rev()
        .filter_map(|version| {
            let recorded = latest.content(delivered(&version.revision_id).as_ref())?;
            let measures = trial_measures(
                recorded
                    .values()
                    .flat_map(|recorded| recorded.trials.iter().copied()),
            );
            let counts: Vec<(CaseId, CaseCounts)> =
                recorded.values().flat_map(Recorded::case_counts).collect();
            score_of(counts.iter().map(|(id, counts)| (id, *counts)), &measures)
                .map(|score| (version.number, score))
        })
        .collect();
    if let Some((number, score)) = head
        && let Some(point) = history.iter_mut().find(|(version, _)| *version == number)
    {
        point.1 = score;
    }
    history
}

/// The measure each case of `trials` counts toward, by the kind each was recorded as.
fn trial_measures<'t>(trials: impl IntoIterator<Item = &'t EvalTrialRecord>) -> CaseMeasures {
    trials
        .into_iter()
        .map(|trial| (trial.case_id.clone(), Measure::of(trial.kind)))
        .collect()
}

/// The tests the latest results of what delivered `delivered` passed every time, on any
/// harness, sorted.
fn passed_every_time(latest: &LatestArms<'_>, delivered: Option<&DeliveredDigest>) -> Vec<CaseId> {
    let cases: BTreeSet<CaseId> = latest
        .content(delivered)
        .into_iter()
        .flat_map(BTreeMap::values)
        .flat_map(Recorded::case_counts)
        .filter(|(_, counts)| is_regression_case(*counts))
        .map(|(case_id, _)| case_id)
        .collect();
    cases.into_iter().collect()
}

/// The cases of `suite` that `before` doesn't have as they are: new or changed, in case order.
fn changed_cases(suite: &EvalSuite, before: &EvalSuite) -> Vec<CaseId> {
    suite
        .cases()
        .iter()
        .filter(|case| {
            before
                .case(&case.id)
                .is_none_or(|earlier| earlier.digest() != case.digest())
        })
        .map(|case| case.id.clone())
        .collect()
}

#[expect(
    clippy::too_many_lines,
    reason = "assembles every field of the card from one read of the skill's results"
)]
fn card(
    skill: &EvalSkill,
    latest: &LatestArms<'_>,
    arms: &[&LatestEvalArm],
    loaded: Option<&LoadedSkill>,
    loaded_versions: &BTreeMap<RevisionId, LoadedSkill>,
    chosen_baseline: Option<&RevisionId>,
    context: &RunContext,
) -> EvalSkillCard {
    let head = skill
        .head()
        .map(|version| (version.revision_id.clone(), version.number));
    let versions: Vec<(RevisionId, u32)> = skill
        .versions
        .iter()
        .map(|version| (version.revision_id.clone(), version.number))
        .collect();
    let previous = baseline_version(skill, &versions, chosen_baseline);
    let (loaded, suite_error) = match loaded {
        Some(Ok(loaded)) => (Some(loaded), loaded.suite_error.clone()),
        Some(Err(error)) => (None, Some(error.clone())),
        None => (None, None),
    };
    let loaded_previous = previous
        .as_ref()
        .and_then(|(revision, _)| loaded_versions.get(revision))
        .and_then(|loaded| loaded.as_ref().ok());
    let suite = loaded.and_then(|loaded| loaded.suite.as_ref());
    let facts = loaded.and_then(|loaded| loaded.facts.as_ref());
    let quality = facts.map_or_default(|facts| facts.quality.clone());
    let delivered = head.as_ref().and_then(|(head, _)| {
        latest.delivered_by(head, loaded.and_then(|loaded| loaded.delivered.as_ref()))
    });
    let previous_delivered = previous.as_ref().and_then(|(previous, _)| {
        latest.delivered_by(
            previous,
            loaded_previous.and_then(|loaded| loaded.delivered.as_ref()),
        )
    });
    let delivered_by = |revision: &RevisionId| {
        if head.as_ref().is_some_and(|(head, _)| head == revision) {
            delivered.clone()
        } else if previous
            .as_ref()
            .is_some_and(|(previous, _)| previous == revision)
        {
            previous_delivered.clone()
        } else {
            latest.delivered_by(revision, None)
        }
    };
    let digests: Option<BTreeMap<CaseId, CaseDigest>> = suite.map(|suite| {
        suite
            .cases()
            .iter()
            .map(|case| (case.id.clone(), case.digest()))
            .collect()
    });
    let no_pins = ModelPins::default();
    let run_on = context.run_on(suite.map_or(&no_pins, EvalSuite::pins));
    // A baseline that delivers what the head does has nothing to compare.
    let compared = previous_delivered
        .as_ref()
        .filter(|previous| Some(*previous) != delivered.as_ref());
    let read = head_runs(
        latest,
        delivered.as_ref(),
        compared,
        digests.as_ref(),
        suite,
        &run_on,
    );
    // Each case's measure by the kind its trials were recorded as, the suite's own where it
    // has the case.
    let mut measures = trial_measures(arms.iter().flat_map(|latest| latest.arm.trials.iter()));
    if let Some(suite) = suite {
        measures.extend(case_measures(suite.cases()));
    }
    let summary = summarize(&SummaryInput {
        quality: quality.clone(),
        security: facts.map_or(SecurityLevel::None, |facts| facts.security),
        idle_tokens: facts.and_then(|facts| facts.idle_tokens),
        baseline_idle_tokens: None,
        runs: read.runs,
        measures: measures.clone(),
        initial_trials: crate::eval_run::RunDepth::Standard.most_per_case(),
    });
    let head_point = head
        .as_ref()
        .zip(summary.score())
        .map(|((_, number), score)| (*number, score));
    let failed: BTreeSet<&CaseId> = read
        .failures
        .iter()
        .map(|failure| &failure.case_id)
        .collect();
    let failed_cases = suite.map_or_else(Vec::new, |suite| {
        suite
            .cases()
            .iter()
            .filter(|case| failed.contains(&case.id))
            .map(|case| case.id.clone())
            .collect()
    });
    let changed = suite
        .zip(loaded_previous.and_then(|loaded| loaded.suite.as_ref()))
        .map_or_else(Vec::new, |(suite, before)| changed_cases(suite, before));
    let reusable = suite.map_or_else(Reusable::default, |suite| {
        let cases: Vec<&domain::eval_suite::EvalCase> = suite.cases().iter().collect();
        Reusable::index(arms, &run_on, context.judge_model.as_deref(), &cases)
    });

    EvalSkillCard {
        checks: skill.checks.clone(),
        update_waiting: skill.update_waiting,
        head_tested: latest.content(delivered.as_ref()).is_some(),
        baseline_regression_cases: passed_every_time(latest, previous_delivered.as_ref()),
        head_regression_cases: passed_every_time(latest, delivered.as_ref()),
        resource_id: skill.resource_id.clone(),
        name: skill.name.clone(),
        history: history(skill, latest, &delivered_by, head_point),
        repository: loaded.map_or_else(Vec::new, |loaded| {
            repository_results(&loaded.committed, &versions, &measures)
        }),
        head,
        previous,
        versions,
        cases: suite.map_or_else(Vec::new, |suite| {
            suite.cases().iter().map(CaseShape::of).collect()
        }),
        prompts: suite.map_or_else(Vec::new, |suite| {
            suite
                .cases()
                .iter()
                .map(|case| (case.id.clone(), case.prompt.clone()))
                .collect()
        }),
        models: suite.map_or_else(ModelPins::default, |suite| suite.pins().clone()),
        suite_error,
        from_source: skill.from_source,
        summary,
        quality,
        ran_on: read.ran_on,
        previous_ran_on: read.previous_ran_on,
        ran_at_ms: read.ran_at_ms,
        failures: read.failures,
        tries: read.tries,
        started_by_agent: None,
        took: None,
        latest_run: None,
        update_check_unfinished: None,
        update_check_failing: None,
        delivered,
        previous_delivered,
        run_on,
        reusable,
        stale: read.stale,
        failed_cases,
        changed_cases: changed,
    }
}

/// The committed results that name one of the skill's listed versions, each case under its
/// measure in `measures`.
fn repository_results(
    committed: &[(String, EvalResultV1)],
    versions: &[(RevisionId, u32)],
    measures: &CaseMeasures,
) -> Vec<RepositoryResult> {
    committed
        .iter()
        .filter_map(|(path, record)| {
            let (_, version) = versions.iter().find(|(id, _)| *id == record.revision_id)?;
            Some(RepositoryResult {
                version: *version,
                harness: record.harness,
                harness_version: record.harness_version.clone(),
                model: record.model.clone(),
                score: score_of(
                    record.cases.iter().map(|(id, counts)| (id, *counts)),
                    measures,
                ),
                path: path.clone(),
                ran_at: record.ran_at.clone(),
            })
        })
        .collect()
}

/// What `case` passes on, in words.
///
/// "Passes when the skill loads." for a trigger case, and each grader for a task, a model judge
/// by its own criterion ("Passes when: `report.md` exists; The reply names the trade-off.").
#[must_use]
pub fn case_criterion(case: &domain::eval_suite::EvalCase) -> String {
    use domain::eval_suite::{CaseKind, Grader, TriggerExpectation};
    let mut line = match &case.kind {
        CaseKind::Trigger {
            expect: TriggerExpectation::ShouldLoad,
        } => "Passes when the skill loads".to_owned(),
        CaseKind::Trigger {
            expect: TriggerExpectation::ShouldNotLoad,
        } => "Passes when the skill doesn't load".to_owned(),
        CaseKind::Task { graders } => format!(
            "Passes when: {}",
            graders
                .iter()
                .map(|grader| match grader {
                    Grader::Judge { criterion } =>
                        criterion.trim().trim_end_matches('.').to_owned(),
                    other => other.describe(),
                })
                .collect::<Vec<_>>()
                .join("; ")
        ),
    };
    if !line.ends_with('.') {
        line.push('.');
    }
    line
}

/// The tries of every test that failed at least once in `arm`, in test order, with the
/// baseline's.
fn try_comparisons(
    arm: &Recorded<'_>,
    baseline: Option<&Recorded<'_>>,
    harness: HarnessId,
    suite: Option<&EvalSuite>,
) -> Vec<TryComparison> {
    let views = |arm: &Recorded<'_>, case_id: &CaseId| -> Vec<TryView> {
        arm.trials
            .iter()
            .filter(|trial| &trial.case_id == case_id)
            .map(|trial| TryView {
                trial_no: trial.trial_no,
                outcome: trial.outcome.clone(),
                steps: trial.steps.clone(),
            })
            .collect()
    };
    let failing: BTreeSet<&CaseId> = arm
        .trials
        .iter()
        .filter(|trial| trial.outcome != TrialOutcome::Pass)
        .map(|trial| &trial.case_id)
        .collect();
    failing
        .into_iter()
        .map(|case_id| TryComparison {
            case_id: case_id.clone(),
            harness,
            prompt: suite
                .and_then(|suite| suite.case(case_id))
                .map(|case| case.prompt.clone()),
            criterion: suite
                .and_then(|suite| suite.case(case_id))
                .map(case_criterion),
            current: views(arm, case_id),
            baseline: baseline.map_or_default(|arm| views(arm, case_id)),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval_records::{EvalRunRecord, EvalTrialRecord, EvalVersion, Transcript};
    use crate::eval_summary::SummaryStatus;
    use domain::eval_result::{CaseCounts, GraderFailure, Provenance, TrialMetrics};
    use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger};
    use domain::eval_suite::SuiteDigest;

    fn revision(letter: char) -> RevisionId {
        RevisionId::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
            .unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn case_id(id: &str) -> CaseId {
        CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn failed() -> TrialOutcome {
        TrialOutcome::Fail {
            failed: vec![GraderFailure {
                check: "the skill loads".to_owned(),
                observed: "the skill didn't load".to_owned(),
            }],
        }
    }

    /// What `arm` delivers in these tests: each Revision its own files, named by its id.
    fn delivered(arm: &Arm) -> domain::eval_suite::DeliveredDigest {
        match arm {
            Arm::Revision(revision) => {
                domain::eval_suite::DeliveredDigest::try_new(revision.as_str())
                    .unwrap_or_else(|error| panic!("{error:?}: valid"))
            }
            Arm::NoSkill => domain::eval_suite::DeliveredDigest::nothing(),
        }
    }

    fn arm_on(arm: Arm, harness: HarnessId, outcomes: &[(&str, bool)]) -> EvalArmRecord {
        EvalArmRecord {
            asked_effort: None,
            delivered_digest: delivered(&arm),
            arm,
            harness,
            model: "claude-haiku-4-5".to_owned(),
            asked_model: Some("haiku".to_owned()),
            harness_version: "2.1.330".to_owned(),
            suite_digest: SuiteDigest::try_new(format!("sha256:{}", "d".repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}: valid")),
            trials: outcomes
                .iter()
                .enumerate()
                .map(|(index, (case, passed))| EvalTrialRecord {
                    effort: None,
                    case_id: case_id(case),
                    kind: domain::eval_suite::TrialKind::Task,
                    trial_no: u32::try_from(index).unwrap_or_else(|error| panic!("{error}")) + 1,
                    outcome: if *passed {
                        TrialOutcome::Pass
                    } else {
                        failed()
                    },
                    metrics: TrialMetrics::default(),
                    transcript: Transcript::NotKept,
                    steps: Vec::new(),
                    case_digest: domain::eval_suite::CaseDigest::try_new(format!(
                        "sha256:{}",
                        "c".repeat(64)
                    ))
                    .unwrap_or_else(|error| panic!("{error:?}: valid")),
                    model: Some("claude-haiku-4-5".to_owned()),
                    judge_model: None,
                })
                .collect(),
        }
    }

    fn arm(revision_id: &RevisionId, outcomes: &[(&str, bool)]) -> EvalArmRecord {
        arm_on(
            Arm::Revision(revision_id.clone()),
            HarnessId::ClaudeCode,
            outcomes,
        )
    }

    fn run(
        resource_id: &ResourceId,
        finished_at_ms: i64,
        arms: Vec<EvalArmRecord>,
    ) -> EvalRunRecord {
        EvalRunRecord {
            run_id: EvalRunId::try_new(format!("run-{finished_at_ms}"))
                .unwrap_or_else(|error| panic!("{error}")),
            resource_id: resource_id.clone(),
            started_at_ms: 1,
            finished_at_ms,
            trigger: EvalTrigger::Manual,
            started_by: None,
            status: EvalRunStatus::Done,
            arms,
            reused: Vec::new(),
        }
    }

    /// A skill with `versions` revisions, newest first, numbered down to 1.
    fn skill(name: &str, versions: &[RevisionId]) -> EvalSkill {
        let count = u32::try_from(versions.len()).unwrap_or_else(|error| panic!("{error}"));
        EvalSkill {
            resource_id: ResourceId::try_new(name).unwrap_or_else(|error| panic!("{error}")),
            name: name.to_owned(),
            has_suite: true,
            ran: false,
            checks: EvalChecks::default(),
            update_waiting: None,
            from_source: false,
            versions: versions
                .iter()
                .zip((1..=count).rev())
                .map(|(revision_id, number)| EvalVersion {
                    revision_id: revision_id.clone(),
                    number,
                })
                .collect(),
        }
    }

    /// Every arm of `runs`, as storage would list them were each the newest.
    fn arms_of(runs: &[EvalRunRecord]) -> Vec<LatestEvalArm> {
        runs.iter()
            .flat_map(|run| {
                run.arms.iter().map(|arm| LatestEvalArm {
                    resource_id: run.resource_id.clone(),
                    run_id: run.run_id.clone(),
                    started_by: run.started_by.clone(),
                    started_at_ms: run.started_at_ms,
                    finished_at_ms: run.finished_at_ms,
                    arm: arm.clone(),
                })
            })
            .collect()
    }

    fn overview(skill: &EvalSkill, runs: &[EvalRunRecord]) -> EvalSkillCard {
        build_overview(
            std::slice::from_ref(skill),
            &LatestEvalResults {
                arms: arms_of(runs),
                runs: Vec::new(),
                running: Vec::new(),
            },
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &crate::eval_reuse::RunContext::default(),
        )
        .skills
        .remove(0)
    }

    /// Six task cases, the fewest a measure's test can call better or worse, each run
    /// `trials` times passing or not.
    fn six(trials: usize, passed: bool) -> Vec<(&'static str, bool)> {
        ["a", "b", "c", "d", "e", "f"]
            .into_iter()
            .flat_map(|case| std::iter::repeat_n((case, passed), trials))
            .collect()
    }

    /// An attempt's verdict is its cases against the run's other version; a run that tested
    /// no other version has none.
    #[test]
    fn a_run_verdict_compares_the_candidate_with_the_other_version() {
        let (published, attempt) = (revision('a'), revision('b'));
        let resource = ResourceId::try_new("haiku").unwrap_or_else(|error| panic!("{error}"));
        let better = run(
            &resource,
            2,
            vec![
                arm(&published, &six(8, false)),
                arm(&attempt, &six(8, true)),
            ],
        );
        assert_eq!(run_verdict(&better, &attempt), Some(ChangeVerdict::Better));
        assert_eq!(run_verdict(&better, &published), Some(ChangeVerdict::Worse));
        let alone = run(&resource, 3, vec![arm(&attempt, &six(8, true))]);
        assert_eq!(run_verdict(&alone, &attempt), None);
        assert_eq!(run_verdict(&better, &revision('c')), None);
        // One case alone can't decide a measure.
        let one = run(
            &resource,
            4,
            vec![
                arm(&published, &[("asks", false); 8]),
                arm(&attempt, &[("asks", true); 8]),
            ],
        );
        assert_eq!(run_verdict(&one, &attempt), Some(ChangeVerdict::TooClose));
    }

    /// A run's comparison names the version the candidate was compared with and both scores,
    /// the other version's first.
    #[test]
    fn a_run_comparison_names_the_other_version_and_both_scores() {
        let (published, attempt) = (revision('a'), revision('b'));
        let resource = ResourceId::try_new("haiku").unwrap_or_else(|error| panic!("{error}"));
        let mut outcomes = six(8, true);
        outcomes[0].1 = false;
        let better = run(
            &resource,
            2,
            vec![arm(&published, &six(8, false)), arm(&attempt, &outcomes)],
        );
        let compared = run_comparison(&better, &attempt);
        assert_eq!(
            compared
                .as_ref()
                .map(|compared| (compared.verdict, &compared.baseline)),
            Some((ChangeVerdict::Better, &published))
        );
        // 47 of 48 task trials (98) against none.
        assert_eq!(compared.and_then(|compared| compared.scores), Some((0, 98)));
        let alone = run(&resource, 3, vec![arm(&attempt, &six(8, true))]);
        assert_eq!(run_comparison(&alone, &attempt), None);
    }

    /// The card names the agent that started the run that tested the head, with what that run
    /// spent; the user's own runs name no one.
    #[test]
    fn a_card_names_the_agent_that_ran_the_head_and_its_spend() {
        let (old, new) = (revision('a'), revision('b'));
        let skill = skill("haiku", &[new.clone(), old.clone()]);
        let mut agent_run = run(
            &skill.resource_id,
            2,
            vec![
                arm(&old, &[("asks", true); 2]),
                arm(&new, &[("asks", true); 2]),
            ],
        );
        agent_run.started_by = Some("agent:claude-code".to_owned());
        for arm in &mut agent_run.arms {
            for trial in &mut arm.trials {
                trial.metrics.input_tokens = Some(1_000);
                trial.metrics.output_tokens = Some(500);
            }
        }
        assert_eq!(
            overview(&skill, std::slice::from_ref(&agent_run)).started_by_agent,
            Some(("agent:claude-code".to_owned(), 6_000))
        );
        agent_run.started_by = None;
        assert_eq!(overview(&skill, &[agent_run]).started_by_agent, None);
    }

    #[test]
    fn the_overview_compares_the_head_with_the_version_before() {
        let (old, new) = (revision('a'), revision('b'));
        let skill = skill("haiku", &[new.clone(), old.clone()]);
        let runs = [run(
            &skill.resource_id,
            2,
            vec![arm(&old, &six(8, true)), arm(&new, &six(8, false))],
        )];
        let card = overview(&skill, &runs);
        assert_eq!(card.previous, Some((old, 1)));
        assert_eq!(card.summary.status(), SummaryStatus::Down { points: 100 });
        assert!(card.awaiting_decision());
        assert!(card.needs_you());
        assert_eq!(card.history, [(1, 100), (2, 0)]);
        assert_eq!(card.failures.len(), 6, "each failing case once");
        assert_eq!(
            card.failures[0],
            EvalFailure {
                case_id: case_id("a"),
                harness: HarnessId::ClaudeCode,
                outcome: failed(),
            }
        );
        assert_eq!(card.tries.len(), 6, "each failing case, with its tries");
        assert_eq!(
            (card.tries[0].current.len(), card.tries[0].baseline.len()),
            (8, 8)
        );
    }

    #[test]
    fn a_kept_head_no_longer_awaits_a_decision() {
        let (old, new) = (revision('a'), revision('b'));
        let mut skill = skill("haiku", &[new.clone(), old.clone()]);
        skill.checks.kept_revision = Some(new.clone());
        let runs = [run(
            &skill.resource_id,
            2,
            vec![arm(&old, &six(8, true)), arm(&new, &six(8, false))],
        )];
        let card = overview(&skill, &runs);
        assert_eq!(card.summary.status(), SummaryStatus::Down { points: 100 });
        assert!(!card.awaiting_decision());
        assert!(!card.needs_you());
    }

    #[test]
    fn a_skill_without_runs_has_no_score() {
        let card = overview(&skill("new", &[revision('c')]), &[]);
        assert_eq!(card.summary.scored, None);
        assert_eq!(card.summary.status(), SummaryStatus::NotRunYet);
        assert!(!card.head_tested);
        assert!(!card.needs_you());
    }

    #[test]
    fn a_chosen_baseline_replaces_the_version_before() {
        let versions = [revision('c'), revision('b'), revision('a')];
        let skill = skill("haiku", &versions);
        let default = build_overview(
            std::slice::from_ref(&skill),
            &LatestEvalResults::default(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &crate::eval_reuse::RunContext::default(),
        );
        assert_eq!(default.skills[0].previous, Some((versions[1].clone(), 2)));
        let chosen = BTreeMap::from([(skill.resource_id.clone(), versions[2].clone())]);
        let overview = build_overview(
            &[skill],
            &LatestEvalResults::default(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &chosen,
            &crate::eval_reuse::RunContext::default(),
        );
        assert_eq!(overview.skills[0].previous, Some((versions[2].clone(), 1)));
        assert_eq!(overview.skills[0].versions.len(), 3);
    }

    #[test]
    fn the_newest_run_of_each_arm_counts_whatever_order_the_rows_come_in() {
        let head = revision('a');
        let skill = skill("haiku", std::slice::from_ref(&head));
        let older = run(
            &skill.resource_id,
            5,
            vec![arm(&head, &[("asks", false); 3])],
        );
        let newer = run(
            &skill.resource_id,
            9,
            vec![arm(&head, &[("asks", true); 3])],
        );
        for runs in [[newer.clone(), older.clone()], [older, newer]] {
            let card = overview(&skill, &runs);
            assert_eq!(card.ran_at_ms, Some(9));
            // Every trial passed: 100, whatever Quality says (none was read).
            assert_eq!(card.summary.score(), Some(100));
            assert!(card.failures.is_empty());
            assert_eq!(card.head_regression_cases, [case_id("asks")]);
        }
    }

    #[test]
    fn a_partial_newer_run_shows_its_cells_and_keeps_the_older_ones() {
        let head = revision('a');
        let skill = skill("haiku", std::slice::from_ref(&head));
        let older = run(
            &skill.resource_id,
            5,
            vec![arm(
                &head,
                &[
                    ("asks", false),
                    ("asks", false),
                    ("writes", true),
                    ("writes", true),
                ],
            )],
        );
        let partial = run(
            &skill.resource_id,
            9,
            vec![arm(&head, &[("asks", true), ("asks", true)])],
        );
        for runs in [
            [partial.clone(), older.clone()],
            [older.clone(), partial.clone()],
        ] {
            let card = overview(&skill, &runs);
            assert_eq!(card.ran_at_ms, Some(9));
            assert!(
                card.failures.is_empty(),
                "the newer passes replace the older fails"
            );
            assert_eq!(
                card.head_regression_cases,
                [case_id("asks"), case_id("writes")],
                "writes still counts from the older run"
            );
        }

        let mut on_another_model = partial;
        on_another_model.arms[0].model = "sonnet".to_owned();
        let card = overview(&skill, &[older, on_another_model]);
        assert_eq!(
            card.head_regression_cases,
            [case_id("asks")],
            "results on another model aren't blended in"
        );
    }

    #[test]
    fn regression_cases_are_the_tests_passed_every_time_on_any_harness_each_once() {
        let (old, new) = (revision('a'), revision('b'));
        let skill = skill("haiku", &[new, old.clone()]);
        let runs = [run(
            &skill.resource_id,
            2,
            vec![
                arm(
                    &old,
                    &[("b-writes", true), ("a-asks", true), ("c-fails", false)],
                ),
                arm_on(
                    Arm::Revision(old.clone()),
                    HarnessId::Codex,
                    &[("a-asks", true), ("c-fails", true)],
                ),
            ],
        )];
        let card = overview(&skill, &runs);
        assert_eq!(
            card.baseline_regression_cases,
            [case_id("a-asks"), case_id("b-writes"), case_id("c-fails")],
            "c-fails passed every time on Codex"
        );
        assert_eq!(card.head_regression_cases, Vec::<CaseId>::new());
        assert!(!card.head_tested);
    }

    #[test]
    fn each_failing_test_is_compared_once_in_test_order_with_its_first_failure() {
        let head = revision('a');
        let skill = skill("haiku", std::slice::from_ref(&head));
        let runs = [run(
            &skill.resource_id,
            2,
            vec![arm(
                &head,
                &[("b", false), ("a", true), ("b", false), ("a", false)],
            )],
        )];
        let card = overview(&skill, &runs);
        let tried: Vec<(&str, usize)> = card
            .tries
            .iter()
            .map(|tries| (tries.case_id.as_str(), tries.current.len()))
            .collect();
        assert_eq!(tried, [("a", 2), ("b", 2)]);
        let failed: Vec<&str> = card
            .failures
            .iter()
            .map(|failure| failure.case_id.as_str())
            .collect();
        assert_eq!(failed, ["a", "b"]);
    }

    #[test]
    fn first_failures_keep_the_first_try_that_did_not_pass_per_harness_and_test() {
        let (a, b) = (case_id("a"), case_id("b"));
        let infrastructure = TrialOutcome::Infrastructure {
            reason: domain::eval_result::InfrastructureReason::NotLoggedIn,
        };
        let fail = failed();
        let trials = [
            (HarnessId::Codex, &b, &infrastructure),
            (HarnessId::ClaudeCode, &a, &TrialOutcome::Pass),
            (HarnessId::Codex, &b, &fail),
            (HarnessId::ClaudeCode, &a, &fail),
        ];
        let failures = first_failures(trials);
        assert_eq!(
            failures,
            [
                EvalFailure {
                    case_id: a.clone(),
                    harness: HarnessId::ClaudeCode,
                    outcome: failed(),
                },
                EvalFailure {
                    case_id: b.clone(),
                    harness: HarnessId::Codex,
                    outcome: infrastructure.clone(),
                },
            ]
        );
    }

    #[test]
    fn committed_results_score_only_listed_versions() {
        let (listed, unlisted) = (revision('a'), revision('z'));
        let skill = skill("haiku", std::slice::from_ref(&listed));
        let record = |revision_id: &RevisionId| EvalResultV1 {
            effort: None,
            revision_id: revision_id.clone(),
            suite_digest: SuiteDigest::try_new(format!("sha256:{}", "b".repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}: valid")),
            harness: HarnessId::Codex,
            harness_version: "0.140.0".to_owned(),
            model: "gpt".to_owned(),
            kitling_version: "0.1.0".to_owned(),
            cases: BTreeMap::from([(
                case_id("asks"),
                CaseCounts::try_new(3, 3, 0).unwrap_or_else(|error| panic!("{error}")),
            )]),
            input_tokens: 1,
            output_tokens: 1,
            ran_at: "2026-11-22T00:00:00Z".to_owned(),
            provenance: Provenance::ThisMac,
        };
        let loaded = BTreeMap::from([(
            skill.resource_id.clone(),
            Ok(LoadedHead {
                suite: None,
                suite_error: None,
                facts: None,
                committed: vec![
                    ("evals/results/a.json".to_owned(), record(&listed)),
                    ("evals/results/z.json".to_owned(), record(&unlisted)),
                ],
                delivered: None,
            }),
        )]);
        let card = build_overview(
            &[skill],
            &LatestEvalResults::default(),
            &loaded,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &crate::eval_reuse::RunContext::default(),
        )
        .skills
        .remove(0);
        assert_eq!(
            card.repository,
            [RepositoryResult {
                version: 1,
                harness: HarnessId::Codex,
                harness_version: "0.140.0".to_owned(),
                model: "gpt".to_owned(),
                score: Some(100),
                path: "evals/results/a.json".to_owned(),
                ran_at: "2026-11-22T00:00:00Z".to_owned(),
            }]
        );
    }

    /// An eval that can't be read in a skill from a source is the source's own format, not a
    /// problem for the person; the same in their own skill needs them. Either way the head's
    /// Quality and Security, read from the skill's files, still show.
    #[test]
    fn an_unreadable_eval_from_a_source_is_not_needs_you() {
        let head = revision('a');
        let error = SuiteError {
            message: "The tests under evals/ can't be read.".to_owned(),
            detail: "case asks: unknown grader".to_owned(),
        };
        let facts = RevisionFacts {
            quality: vec![QualityResult {
                check: crate::eval_scoring::QualityCheck::LowIdleCost,
                passed: true,
            }],
            security: SecurityLevel::None,
            idle_tokens: Some(40),
        };
        let card_of = |from_source: bool| {
            let mut skill = skill("haiku", std::slice::from_ref(&head));
            skill.from_source = from_source;
            let loaded = BTreeMap::from([(
                skill.resource_id.clone(),
                Ok(LoadedHead {
                    suite: None,
                    suite_error: Some(error.clone()),
                    facts: Some(facts.clone()),
                    committed: Vec::new(),
                    delivered: None,
                }),
            )]);
            build_overview(
                &[skill],
                &LatestEvalResults::default(),
                &loaded,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &crate::eval_reuse::RunContext::default(),
            )
            .skills
            .remove(0)
        };
        let sourced = card_of(true);
        assert_eq!(sourced.suite_error, Some(error.clone()));
        assert!(sourced.from_source);
        assert!(
            !sourced.needs_you(),
            "a source's eval format isn't the person's to fix"
        );
        assert_eq!(
            sourced.quality, facts.quality,
            "Quality stays when the suite fails"
        );
        assert!(
            card_of(false).needs_you(),
            "their own unreadable eval needs them"
        );
    }

    /// A skill with no eval carries its head's Quality checks, for the picker's suggestions;
    /// one whose head wasn't read carries none.
    #[test]
    fn an_untested_skill_carries_its_heads_quality() {
        let quality = vec![QualityResult {
            check: crate::eval_scoring::QualityCheck::SaysWhen,
            passed: false,
        }];
        let untested = |name: &str| EvalSkill {
            has_suite: false,
            ..skill(name, &[revision('a')])
        };
        let read = untested("haiku");
        let loaded = BTreeMap::from([(
            read.resource_id.clone(),
            Ok(LoadedHead {
                facts: Some(RevisionFacts {
                    quality: quality.clone(),
                    security: SecurityLevel::None,
                    idle_tokens: None,
                }),
                ..LoadedHead::default()
            }),
        )]);
        let overview = build_overview(
            &[read, untested("unread")],
            &LatestEvalResults::default(),
            &loaded,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &crate::eval_reuse::RunContext::default(),
        );
        let qualities: Vec<(&str, &[QualityResult])> = overview
            .untested
            .iter()
            .map(|skill| (skill.name.as_str(), skill.quality.as_slice()))
            .collect();
        assert_eq!(
            qualities,
            [("haiku", quality.as_slice()), ("unread", &[][..])]
        );
    }
}
