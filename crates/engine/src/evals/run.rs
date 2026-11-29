//! A run's plan and its report: which trials run, which cases get confirm trials, and what the
//! finished trials count to (docs/evals-plan.md, Runner and Statistics).
//!
//! The runtime runs the planned trials one at a time and fills an [`EvalRunReport`]; everything
//! decided from the plan or the report is here, so it is tested without a harness.

use std::collections::{BTreeMap, BTreeSet};

use domain::eval_result::{Arm, CaseCounts, EvalResultV1, Provenance, TrialMetrics, TrialOutcome};
use domain::eval_suite::{CaseDigest, CaseId, EvalCase, EvalEffort, SuiteDigest, TrialKind};
use domain::harness::HarnessId;

use crate::eval_statistics::{ComparisonKey, Measure, PairedCase, can_still_flip};
use crate::eval_summary::{ArmCounts, HarnessRun, SkillLoad};
use crate::eval_trial::TrialEvent;

/// One finished trial.
#[derive(Clone, Debug)]
pub struct TrialRecord {
    pub arm: Arm,
    pub harness: HarnessId,
    pub case_id: CaseId,
    /// 1-based within its (arm, harness, case).
    pub trial_no: u32,
    pub outcome: TrialOutcome,
    pub metrics: TrialMetrics,
    /// The model the run asked for; `None` when the harness ran on its own default.
    pub model: Option<String>,
    /// The effort the run asked for; `None` for the harness's or model's own default.
    pub effort: Option<EvalEffort>,
    /// The model the trial ran on: the one the harness reported, else the one asked for;
    /// `None` when neither is known.
    pub ran_on: Option<String>,
    pub harness_version: String,
    /// The case as it ran.
    pub case_digest: CaseDigest,
    /// The model that judged it, for a model-judged case.
    pub judge_model: Option<String>,
    pub events: Vec<TrialEvent>,
}

/// What a run produced: the trials it reused from earlier runs first ([`Self::reused`] of
/// them), then those it ran.
#[derive(Clone, Debug, Default)]
pub struct EvalRunReport {
    pub trials: Vec<TrialRecord>,
    /// How many of the first `trials` were stored results the run reused instead of running.
    pub reused: usize,
    pub cancelled: bool,
}

/// A harness that refused the model a run asked it for: the run stopped at that trial
/// ("Claude Code doesn't know the model “sonet”").
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelRefusal {
    pub harness: HarnessId,
    /// The model asked for, as the run named it.
    pub model: String,
}

impl TrialRecord {
    /// The model results are compared on: the one the trial ran on, else `default`.
    #[must_use]
    pub fn keyed_model(&self) -> String {
        self.ran_on.clone().unwrap_or_else(|| "default".to_owned())
    }

    /// The cell the trial filled.
    #[must_use]
    pub fn cell(&self) -> EvalCell {
        EvalCell {
            arm: self.arm.clone(),
            harness: self.harness,
            case_id: self.case_id.clone(),
            trial_no: self.trial_no,
        }
    }
}

impl EvalRunReport {
    /// The trials this run ran itself, the reused ones left out.
    #[must_use]
    pub fn ran(&self) -> &[TrialRecord] {
        self.trials.get(self.reused..).unwrap_or_default()
    }

    /// The model a harness refused, when a trial this run ran was refused for its model
    /// ([`domain::eval_result::InfrastructureReason::UnknownModel`]): the runner stops there.
    #[must_use]
    pub fn model_refusal(&self) -> Option<ModelRefusal> {
        self.ran().iter().find_map(|trial| match &trial.outcome {
            TrialOutcome::Infrastructure {
                reason: domain::eval_result::InfrastructureReason::UnknownModel { .. },
            } => Some(ModelRefusal {
                harness: trial.harness,
                model: trial.model.clone().unwrap_or_default(),
            }),
            _ => None,
        })
    }

    /// Counts per (arm, harness, case).
    #[must_use]
    pub fn counts(&self) -> BTreeMap<(Arm, HarnessId, CaseId), CaseCounts> {
        let mut counts: BTreeMap<(Arm, HarnessId, CaseId), CaseCounts> = BTreeMap::new();
        for trial in &self.trials {
            counts
                .entry((trial.arm.clone(), trial.harness, trial.case_id.clone()))
                .or_default()
                .record(&trial.outcome);
        }
        counts
    }

    /// One counts-only record per Revision arm and harness that ran, made by Kitling
    /// `kitling_version`.
    #[must_use]
    pub fn results(
        &self,
        suite_digest: &SuiteDigest,
        ran_at: &str,
        kitling_version: &str,
    ) -> Vec<EvalResultV1> {
        let mut records: BTreeMap<(Arm, HarnessId), EvalResultV1> = BTreeMap::new();
        for trial in &self.trials {
            let Arm::Revision(revision_id) = &trial.arm else {
                continue;
            };
            let record = records
                .entry((trial.arm.clone(), trial.harness))
                .or_insert_with(|| EvalResultV1 {
                    revision_id: revision_id.clone(),
                    suite_digest: suite_digest.clone(),
                    harness: trial.harness,
                    harness_version: trial.harness_version.clone(),
                    model: trial.keyed_model(),
                    effort: trial.effort.clone(),
                    kitling_version: kitling_version.to_owned(),
                    cases: BTreeMap::new(),
                    input_tokens: 0,
                    output_tokens: 0,
                    ran_at: ran_at.to_owned(),
                    provenance: Provenance::ThisMac,
                });
            record
                .cases
                .entry(trial.case_id.clone())
                .or_default()
                .record(&trial.outcome);
            record.input_tokens += trial.metrics.input_tokens.unwrap_or(0);
            record.output_tokens += trial.metrics.output_tokens.unwrap_or(0);
        }
        records.into_values().collect()
    }

    /// `arm`'s counts and tokens on `harness`, when it ran any trial there.
    #[must_use]
    pub fn arm_counts(&self, arm: &Arm, harness: HarnessId) -> Option<ArmCounts> {
        let mut counts = ArmCounts::default();
        for trial in self
            .trials
            .iter()
            .filter(|trial| &trial.arm == arm && trial.harness == harness)
        {
            let load = if trial
                .events
                .iter()
                .any(|event| matches!(event, TrialEvent::SkillLoaded { .. }))
            {
                SkillLoad::Loaded
            } else {
                SkillLoad::NotLoaded
            };
            counts.record(&trial.case_id, &trial.outcome, &trial.metrics, load);
        }
        (!counts.cases.is_empty()).then_some(counts)
    }

    /// The run as the summary reads it: per harness, in `harnesses`' order, `current` against
    /// `baseline` and the run without the skill, each under its first trial's key: the model it
    /// ran on and the harness version.
    #[must_use]
    pub fn harness_runs(
        &self,
        harnesses: &[HarnessId],
        current: &Arm,
        baseline: Option<&Arm>,
    ) -> Vec<HarnessRun> {
        let key = |arm: &Arm, harness: HarnessId| {
            self.trials
                .iter()
                .find(|trial| trial.harness == harness && &trial.arm == arm)
                .map(|first| ComparisonKey {
                    harness,
                    model: first.keyed_model(),
                    effort: first.effort.clone(),
                    harness_version: first.harness_version.clone(),
                })
        };
        harnesses
            .iter()
            .filter_map(|&harness| {
                let current_key = key(current, harness)?;
                Some(HarnessRun {
                    current: self.arm_counts(current, harness)?,
                    baseline: baseline.and_then(|baseline| {
                        Some((key(baseline, harness)?, self.arm_counts(baseline, harness)?))
                    }),
                    without_skill: self.arm_counts(&Arm::NoSkill, harness),
                    key: current_key,
                })
            })
            .collect()
    }
}

/// The two versions a run compares, baseline first: its first two Revision arms. The run
/// without the skill is uplift, never a version to compare.
#[must_use]
pub fn compared_arms(arms: &[Arm]) -> Option<(&Arm, &Arm)> {
    let mut revisions = arms.iter().filter(|arm| matches!(arm, Arm::Revision(_)));
    Some((revisions.next()?, revisions.next()?))
}

/// One trial a run plans: its arm, harness, case and number. What a stopped run is missing, and
/// what a run of only some trials runs.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EvalCell {
    pub arm: Arm,
    pub harness: HarnessId,
    pub case_id: CaseId,
    /// 1-based within its (arm, harness, case).
    pub trial_no: u32,
}

/// Which of its planned trials a run runs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum RunCells {
    /// Every trial the plan makes.
    #[default]
    All,
    /// Only these, such as the trials a stopped run is missing (Finish run); a planned trial
    /// not among them is skipped, and nothing else is added.
    Only(BTreeSet<EvalCell>),
}

/// How many trials a run gives each planned (arm, harness, case) before any confirm trials
/// (docs/evals-plan.md, Engine: results 7).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunDepth {
    /// One trial per case. The person's quick check runs the head only, with no baseline and
    /// no run without the skill ([`crate::eval_checks::manual_run`]).
    QuickCheck,
    /// Two trials per case, plus a third where those two disagree ([`tie_breaks`]).
    Standard,
    /// Exactly this many per case: an agent's explicit `trials` over MCP, `kitling eval
    /// --trials`, or Finish run's missing trials.
    Trials(std::num::NonZeroU32),
}

/// The trial a [`RunDepth::Standard`] run adds where its first two disagree.
pub const TIE_BREAK_TRIAL: u32 = 3;

impl RunDepth {
    /// Trials per case in the first pass.
    #[must_use]
    pub const fn first_pass(self) -> u32 {
        match self {
            Self::QuickCheck => 1,
            Self::Standard => 2,
            Self::Trials(trials) => trials.get(),
        }
    }

    /// The most trials per case before confirm trials: the first pass plus a tie break. Confirm
    /// trials are numbered after it, and a case's change is certain only with this many plus
    /// [`crate::eval_statistics::CONFIRM_TRIALS`] in both versions.
    #[must_use]
    pub const fn most_per_case(self) -> u32 {
        match self {
            Self::Standard => TIE_BREAK_TRIAL,
            Self::QuickCheck | Self::Trials(_) => self.first_pass(),
        }
    }

    /// Whether a case whose first two trials disagree gets a third.
    #[must_use]
    pub const fn breaks_ties(self) -> bool {
        matches!(self, Self::Standard)
    }
}

/// The third trials a [`RunDepth::Standard`] run adds.
///
/// One for each (arm, harness, case) whose first two graded trials disagree (one passed, one
/// failed) in `report`, reused trials included. A cell `report` already holds a third trial of
/// is left out.
#[must_use]
pub fn tie_breaks(report: &EvalRunReport) -> BTreeSet<EvalCell> {
    let held: BTreeSet<EvalCell> = report.trials.iter().map(TrialRecord::cell).collect();
    report
        .counts()
        .into_iter()
        .filter(|(_, counts)| counts.tries() == 2 && counts.passes() == 1)
        .map(|((arm, harness, case_id), _)| EvalCell {
            arm,
            harness,
            case_id,
            trial_no: TIE_BREAK_TRIAL,
        })
        .filter(|cell| !held.contains(cell))
        .collect()
}

/// One trial to run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlannedTrial<'a> {
    /// Index into the run's harnesses.
    pub harness: usize,
    /// Index into the run's arms.
    pub arm: usize,
    pub case: &'a EvalCase,
    /// 1-based within its (arm, harness, case).
    pub trial_no: u32,
}

impl PlannedTrial<'_> {
    /// The trial as a cell of a run of `arms` on `harnesses`.
    #[must_use]
    pub fn cell(&self, arms: &[Arm], harnesses: &[HarnessId]) -> EvalCell {
        EvalCell {
            arm: arms[self.arm].clone(),
            harness: harnesses[self.harness],
            case_id: self.case.id.clone(),
            trial_no: self.trial_no,
        }
    }
}

/// Which pass of a run a set of trials belongs to: the run strip says "Confirming 2 changed
/// cases" for the last.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunPass {
    /// The trials every case gets ([`RunDepth::first_pass`]).
    First,
    /// A third trial where a case's first two disagree ([`tie_breaks`]).
    TieBreaks,
    /// Confirm trials for the cases whose counts moved between two versions ([`changed_cases`]).
    Confirm,
}

/// How long a run waits on a usage or rate limit whose harness gave no reset time
/// (docs/evals-plan.md, Engine: time 5).
pub const LIMIT_WAIT: std::time::Duration = std::time::Duration::from_mins(15);

/// Why a run waits before its next trial (docs/evals-plan.md, E7). The trial that met it isn't
/// a result: it runs again once the run goes on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunPause {
    /// A harness's usage or rate limit: the run goes on at `resumes_at_ms` (Unix milliseconds),
    /// the reset the harness gave, else [`LIMIT_WAIT`] after the limit was met.
    UsageLimit {
        harness: HarnessId,
        resumes_at_ms: i64,
    },
    /// A harness signed out mid-run: the run goes on once it is signed in again.
    SignedOut { harness: HarnessId },
    /// The run used `used` tokens, its whole budget (Settings › Evals): it goes on once the
    /// budget is raised past that.
    Budget { used: u64 },
}

impl RunPause {
    /// The pause a trial's `outcome` calls for, met at `now_ms`: a usage limit or a sign-out on
    /// `harness`; `None` for any other outcome.
    #[must_use]
    pub fn of_outcome(outcome: &TrialOutcome, harness: HarnessId, now_ms: i64) -> Option<Self> {
        let TrialOutcome::Infrastructure { reason } = outcome else {
            return None;
        };
        match reason {
            domain::eval_result::InfrastructureReason::UsageLimit { resets_at_ms } => {
                Some(Self::UsageLimit {
                    harness,
                    resumes_at_ms: resets_at_ms.filter(|at| *at > now_ms).unwrap_or_else(|| {
                        now_ms.saturating_add(
                            i64::try_from(LIMIT_WAIT.as_millis()).unwrap_or(i64::MAX),
                        )
                    }),
                })
            }
            domain::eval_result::InfrastructureReason::NotLoggedIn => {
                Some(Self::SignedOut { harness })
            }
            _ => None,
        }
    }
}

/// The trials numbered `first..=last` of every case in every arm on `harnesses`, of those
/// `cells` includes.
///
/// They interleave case, then trial, then arm, then harness (docs/evals-plan.md, Engine: time
/// 3), so a run cut short holds each case's versions and harnesses side by side and its partial
/// results compare like with like. A trigger case never runs without the skill: nothing can
/// load there, so it says nothing.
#[must_use]
pub fn plan<'a>(
    harnesses: &[HarnessId],
    arms: &[Arm],
    cases: &[&'a EvalCase],
    first: u32,
    last: u32,
    cells: &RunCells,
) -> Vec<PlannedTrial<'a>> {
    let mut planned = Vec::new();
    for case in cases {
        for trial_no in first..=last {
            for (index, arm) in arms.iter().enumerate() {
                if *arm == Arm::NoSkill && case.trigger().is_some() {
                    continue;
                }
                for harness in 0..harnesses.len() {
                    let trial = PlannedTrial {
                        harness,
                        arm: index,
                        case,
                        trial_no,
                    };
                    if let RunCells::Only(only) = cells
                        && !only.contains(&trial.cell(arms, harnesses))
                    {
                        continue;
                    }
                    planned.push(trial);
                }
            }
        }
    }
    planned
}

/// The cases that get confirm trials.
///
/// Those whose rate moved between the two compared versions ([`compared_arms`]) on any of
/// `harnesses` with room for more trials, in a measure (Triggers or Task) whose decision those
/// trials could still flip ([`crate::eval_statistics::can_still_flip`]). A measure already
/// decided either way, or one whose cases are too few for any split to count, gets none
/// (docs/evals-plan.md, Engine: results 7).
#[must_use]
pub fn changed_cases<'a>(
    cases: &[&'a EvalCase],
    arms: &[Arm],
    harnesses: &[HarnessId],
    report: &EvalRunReport,
    initial_trials: u32,
) -> Vec<&'a EvalCase> {
    let Some((old, new)) = compared_arms(arms) else {
        return Vec::new();
    };
    let counts = report.counts();
    let pair = |case: &EvalCase, harness: HarnessId| {
        let get = |arm: &Arm| {
            counts
                .get(&(arm.clone(), harness, case.id.clone()))
                .copied()
                .unwrap_or_default()
        };
        PairedCase {
            baseline: get(old),
            head: get(new),
        }
    };
    let mut confirm: BTreeSet<&CaseId> = BTreeSet::new();
    for measure in Measure::ALL {
        let pairs: Vec<(&CaseId, PairedCase)> = cases
            .iter()
            .filter(|case| Measure::of(TrialKind::of(case)) == measure)
            .flat_map(|case| {
                harnesses
                    .iter()
                    .map(|&harness| (&case.id, pair(case, harness)))
            })
            .collect();
        let paired: Vec<PairedCase> = pairs.iter().map(|(_, pair)| *pair).collect();
        if can_still_flip(&paired, initial_trials) {
            confirm.extend(
                pairs
                    .iter()
                    .filter(|(_, pair)| pair.still_open(initial_trials))
                    .map(|(case_id, _)| *case_id),
            );
        }
    }
    cases
        .iter()
        .copied()
        .filter(|case| confirm.contains(&case.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::eval_suite::{CaseKind, CaseSplit, TriggerExpectation};
    use domain::identifiers::RevisionId;

    fn revision(letter: char) -> Arm {
        Arm::Revision(
            RevisionId::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}: valid")),
        )
    }

    fn digest() -> SuiteDigest {
        SuiteDigest::try_new(format!("sha256:{}", "d".repeat(64)))
            .unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn case_id(id: &str) -> CaseId {
        CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn case(id: &str, kind: CaseKind) -> EvalCase {
        EvalCase {
            id: case_id(id),
            prompt: "p".to_owned(),
            kind,
            fixtures: Vec::new(),
            stand_ins: Vec::new(),
            split: CaseSplit::Tuning,
        }
    }

    fn trigger(id: &str) -> EvalCase {
        case(
            id,
            CaseKind::Trigger {
                expect: TriggerExpectation::ShouldLoad,
            },
        )
    }

    fn task(id: &str) -> EvalCase {
        case(
            id,
            CaseKind::Task {
                graders: Vec::new(),
            },
        )
    }

    fn trial(arm: &Arm, harness: HarnessId, case: &str, passed: bool) -> TrialRecord {
        TrialRecord {
            effort: None,
            arm: arm.clone(),
            harness,
            case_id: case_id(case),
            trial_no: 1,
            outcome: if passed {
                TrialOutcome::Pass
            } else {
                TrialOutcome::Fail { failed: Vec::new() }
            },
            metrics: TrialMetrics {
                input_tokens: Some(10),
                output_tokens: Some(5),
                ..TrialMetrics::default()
            },
            model: Some("haiku".to_owned()),
            ran_on: Some("claude-haiku-4-5".to_owned()),
            harness_version: "2.1.330".to_owned(),
            case_digest: CaseDigest::try_new(format!("sha256:{}", "c".repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}: valid")),
            judge_model: None,
            events: Vec::new(),
        }
    }

    /// `passes` passing and `fails` failing trials of `case`.
    fn trials(arm: &Arm, case: &str, passes: u32, fails: u32) -> Vec<TrialRecord> {
        (0..passes)
            .map(|_| trial(arm, HarnessId::ClaudeCode, case, true))
            .chain((0..fails).map(|_| trial(arm, HarnessId::ClaudeCode, case, false)))
            .collect()
    }

    #[test]
    fn a_plan_interleaves_case_trial_arm_then_harness_and_never_a_trigger_case_without_the_skill() {
        let (asks, writes) = (trigger("asks"), task("writes"));
        let arms = [revision('a'), Arm::NoSkill];
        let planned: Vec<(usize, usize, &str, u32)> = plan(
            &[HarnessId::ClaudeCode, HarnessId::Codex],
            &arms,
            &[&asks, &writes],
            2,
            3,
            &RunCells::All,
        )
        .into_iter()
        .map(|trial| {
            (
                trial.harness,
                trial.arm,
                trial.case.id.as_str(),
                trial.trial_no,
            )
        })
        .collect();
        assert_eq!(
            planned,
            [
                (0, 0, "asks", 2),
                (1, 0, "asks", 2),
                (0, 0, "asks", 3),
                (1, 0, "asks", 3),
                (0, 0, "writes", 2),
                (1, 0, "writes", 2),
                (0, 1, "writes", 2),
                (1, 1, "writes", 2),
                (0, 0, "writes", 3),
                (1, 0, "writes", 3),
                (0, 1, "writes", 3),
                (1, 1, "writes", 3),
            ]
        );
    }

    #[test]
    fn a_plan_of_only_some_cells_runs_exactly_those_it_would_plan() {
        let (asks, writes) = (trigger("asks"), task("writes"));
        let (head, harnesses) = (revision('a'), [HarnessId::ClaudeCode, HarnessId::Codex]);
        let arms = [head.clone(), Arm::NoSkill];
        let cell = |arm: &Arm, harness, case: &str, trial_no| EvalCell {
            arm: arm.clone(),
            harness,
            case_id: case_id(case),
            trial_no,
        };
        let only = RunCells::Only(BTreeSet::from([
            cell(&head, HarnessId::Codex, "asks", 3),
            cell(&Arm::NoSkill, HarnessId::ClaudeCode, "writes", 1),
            // Never planned: a trigger case without the skill, and a trial past the last.
            cell(&Arm::NoSkill, HarnessId::Codex, "asks", 1),
            cell(&head, HarnessId::Codex, "writes", 4),
        ]));
        let planned: Vec<EvalCell> = plan(&harnesses, &arms, &[&asks, &writes], 1, 3, &only)
            .iter()
            .map(|trial| trial.cell(&arms, &harnesses))
            .collect();
        assert_eq!(
            planned,
            [
                cell(&head, HarnessId::Codex, "asks", 3),
                cell(&Arm::NoSkill, HarnessId::ClaudeCode, "writes", 1),
            ]
        );
    }

    /// Confirm trials go to the moved cases of a measure whose answer they could still flip:
    /// Task, where five cases fell and one rose (six all one way would be worse), never to
    /// Triggers, where one moved case among ties can't change the answer.
    #[test]
    fn confirm_trials_go_only_where_the_measure_can_still_flip() {
        let (old, new) = (revision('a'), revision('b'));
        let fell = ["fell-1", "fell-2", "fell-3", "fell-4", "fell-5"];
        let mut cases: Vec<EvalCase> = fell.iter().map(|id| task(id)).collect();
        cases.extend([task("rose"), task("same"), task("gone")]);
        cases.extend([trigger("loads"), trigger("loads-too"), trigger("flaky")]);
        let mut report = EvalRunReport::default();
        for id in fell {
            report.trials.extend(trials(&old, id, 3, 0));
            report.trials.extend(trials(&new, id, 2, 1));
        }
        report.trials.extend(trials(&old, "rose", 2, 1));
        report.trials.extend(trials(&new, "rose", 3, 0));
        for id in ["same", "loads", "loads-too"] {
            report.trials.extend(trials(&old, id, 3, 0));
            report.trials.extend(trials(&new, id, 3, 0));
        }
        report.trials.extend(trials(&old, "flaky", 3, 0));
        report.trials.extend(trials(&new, "flaky", 0, 3));
        report.trials.extend(trials(&Arm::NoSkill, "gone", 0, 3));
        let refs: Vec<&EvalCase> = cases.iter().collect();
        let harnesses = [HarnessId::ClaudeCode];
        let changed = |arms: &[Arm], report: &EvalRunReport| -> Vec<&str> {
            changed_cases(&refs, arms, &harnesses, report, 3)
                .into_iter()
                .map(|case| case.id.as_str())
                .collect()
        };
        let arms = [old.clone(), new.clone(), Arm::NoSkill];
        assert_eq!(
            changed(&arms, &report),
            ["fell-1", "fell-2", "fell-3", "fell-4", "fell-5", "rose"]
        );
        assert_eq!(
            changed(&[new.clone(), Arm::NoSkill], &report),
            Vec::<&str>::new(),
            "one version compares with nothing"
        );
        // Once every moved case holds its confirm trials, nothing can flip it.
        let mut confirmed = report.clone();
        for id in fell.into_iter().chain(["rose"]) {
            confirmed.trials.extend(trials(&old, id, 5, 0));
            confirmed.trials.extend(trials(&new, id, 5, 0));
        }
        assert_eq!(changed(&arms, &confirmed), Vec::<&str>::new());
    }

    #[test]
    fn the_versions_compared_are_the_first_two_revisions_never_the_run_without_the_skill() {
        let (old, new, later) = (revision('a'), revision('b'), revision('c'));
        assert_eq!(
            compared_arms(&[Arm::NoSkill, old.clone(), new.clone(), later]),
            Some((&old, &new))
        );
        assert_eq!(compared_arms(&[old, Arm::NoSkill]), None);
    }

    #[test]
    fn results_keep_counts_per_revision_and_harness_and_name_the_kitling_that_ran_them() {
        let (old, new) = (revision('a'), revision('b'));
        let mut report = EvalRunReport::default();
        report.trials.extend(trials(&old, "asks", 2, 1));
        report.trials.extend(trials(&new, "asks", 1, 0));
        report.trials.extend(trials(&Arm::NoSkill, "asks", 0, 2));
        report
            .trials
            .push(trial(&new, HarnessId::Codex, "asks", false));
        let results = report.results(&digest(), "2026-11-22T00:00:00Z", "9.9.9");
        let summary: Vec<(Arm, HarnessId, u32, u32, u64, &str)> = results
            .iter()
            .map(|record| {
                let counts = record.cases[&case_id("asks")];
                (
                    Arm::Revision(record.revision_id.clone()),
                    record.harness,
                    counts.passes(),
                    counts.tries(),
                    record.input_tokens,
                    record.kitling_version.as_str(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (old, HarnessId::ClaudeCode, 2, 3, 30, "9.9.9"),
                (new.clone(), HarnessId::ClaudeCode, 1, 1, 10, "9.9.9"),
                (new, HarnessId::Codex, 0, 1, 10, "9.9.9"),
            ]
        );
    }

    #[test]
    fn harness_runs_pair_each_harness_current_arm_with_its_baseline_and_no_skill_arm() {
        let (old, new) = (revision('a'), revision('b'));
        let mut report = EvalRunReport::default();
        report.trials.extend(trials(&old, "asks", 3, 0));
        report.trials.extend(trials(&new, "asks", 1, 2));
        report.trials.extend(trials(&Arm::NoSkill, "asks", 0, 3));
        let runs =
            report.harness_runs(&[HarnessId::Codex, HarnessId::ClaudeCode], &new, Some(&old));
        assert_eq!(runs.len(), 1, "Codex ran nothing");
        let run = &runs[0];
        assert_eq!(
            (run.key.harness, run.key.model.as_str()),
            (HarnessId::ClaudeCode, "claude-haiku-4-5"),
            "results are compared on the model they ran on"
        );
        let asks = |counts: &ArmCounts| {
            let counts = counts.cases[&case_id("asks")];
            (counts.passes(), counts.tries())
        };
        assert_eq!(asks(&run.current), (1, 3));
        assert_eq!(
            run.baseline
                .as_ref()
                .map(|(key, counts)| (key == &run.key, asks(counts))),
            Some((true, (3, 3)))
        );
        assert_eq!(run.without_skill.as_ref().map(asks), Some((0, 3)));
        assert_eq!(run.current.input_tokens, 30);
    }

    #[test]
    fn each_depth_plans_its_trials_and_only_disagreement_gets_a_third() {
        let (asks, writes) = (trigger("asks"), task("writes"));
        let arms = [revision('a'), Arm::NoSkill];
        let harnesses = [HarnessId::ClaudeCode];
        let first = |depth: RunDepth| {
            plan(
                &harnesses,
                &arms,
                &[&asks, &writes],
                1,
                depth.first_pass(),
                &RunCells::All,
            )
            .len()
        };
        // A trigger case never runs without the skill: 3 cells per trial number.
        assert_eq!(first(RunDepth::QuickCheck), 3);
        assert_eq!(first(RunDepth::Standard), 6);
        assert_eq!(
            first(RunDepth::Trials(
                std::num::NonZeroU32::new(4).unwrap_or(std::num::NonZeroU32::MIN)
            )),
            12
        );
        assert_eq!(
            (
                RunDepth::QuickCheck.most_per_case(),
                RunDepth::Standard.most_per_case()
            ),
            (1, 3)
        );
        assert!(RunDepth::Standard.breaks_ties() && !RunDepth::QuickCheck.breaks_ties());

        let numbered = |mut trials: Vec<TrialRecord>| {
            for (index, trial) in trials.iter_mut().enumerate() {
                trial.trial_no = u32::try_from(index).unwrap_or(u32::MAX) + 1;
            }
            trials
        };
        let head = revision('a');
        let mut report = EvalRunReport::default();
        report.trials.extend(numbered(trials(&head, "asks", 1, 1)));
        report
            .trials
            .extend(numbered(trials(&head, "writes", 2, 0)));
        report
            .trials
            .extend(numbered(trials(&Arm::NoSkill, "writes", 0, 2)));
        assert_eq!(
            tie_breaks(&report),
            BTreeSet::from([EvalCell {
                arm: head.clone(),
                harness: HarnessId::ClaudeCode,
                case_id: case_id("asks"),
                trial_no: TIE_BREAK_TRIAL,
            }]),
            "only the cell whose two trials disagree"
        );
        let third = plan(
            &harnesses,
            &arms,
            &[&asks, &writes],
            TIE_BREAK_TRIAL,
            TIE_BREAK_TRIAL,
            &RunCells::Only(tie_breaks(&report)),
        );
        assert_eq!(third.len(), 1);

        // Once the third trial is held (ran, or reused) it isn't asked for again.
        report
            .trials
            .extend(numbered(trials(&head, "asks", 1, 2)).into_iter().skip(2));
        assert!(tie_breaks(&report).is_empty());
    }
}
