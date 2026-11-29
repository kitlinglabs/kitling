//! The person's checks and what a run concludes (docs/evals-plan.md, Checks).
//!
//! Which run is due, what a person's run tests, whether a run of two versions found a
//! regression, and what the Library does with a finished before-update check. The desktop and
//! the CLI call these; neither decides on its own.

use std::collections::BTreeSet;
use std::num::NonZeroU32;

use domain::eval_result::{Arm, CaseCounts, InfrastructureReason, TrialOutcome};
use domain::eval_run::{EvalRunStatus, EvalTrigger};
use domain::eval_suite::{CaseId, ModelPins};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};

use crate::eval_overview::EvalSkillCard;
use crate::eval_records::{CheckSwitch, LatestEvalArm, LatestEvalRun};
use crate::eval_run::{EvalRunReport, RunCells, RunDepth, compared_arms};
use crate::eval_scoring::SecurityLevel;
use crate::eval_statistics::MeasureChange;
use crate::eval_summary::{CaseMeasures, Comparison, EvalSummary, SummaryInput, summarize};
use crate::mutations::LibraryMutation;
use crate::upstream::{FollowUpdates, PauseReason};

/// What a run tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalRunStart {
    pub resource_id: ResourceId,
    pub head: RevisionId,
    /// The Revision to compare with, run in the same pass.
    pub baseline: Option<RevisionId>,
    pub harnesses: Vec<HarnessId>,
    pub uplift: bool,
    /// How many trials each case gets.
    pub depth: RunDepth,
    /// Who started it: the person, or one of their checks.
    pub trigger: EvalTrigger,
    /// The tests to run; empty runs every test.
    pub cases: Vec<CaseId>,
    /// What is tested against `head`: `head` itself (against `baseline`), or a waiting update.
    pub subject: RunSubject,
    /// Which of the planned trials run: all, or only some (Finish run). A run of only some
    /// never adds confirm trials.
    pub cells: RunCells,
    /// Models for this run only, per harness: each wins over the eval's own (the Run popover's
    /// model menu). Empty runs every harness on the eval's models.
    pub models: ModelPins,
    /// Whether stored results are reused, or every planned trial runs again (Run again).
    pub stored: StoredResults,
}

/// What a run does with the results already stored for what it plans.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StoredResults {
    /// A planned trial whose result is stored under the same key is reused, not run.
    #[default]
    Reuse,
    /// Every planned trial runs, stored results or not.
    RunAgain,
}

/// What a run tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunSubject {
    /// The head, against `baseline` when there is one.
    Head,
    /// The waiting update from the skill's source, against the head; nothing applies.
    IncomingUpdate,
}

/// A check that is due for a skill: what it runs, and the version it's keyed to (each runs
/// once per version).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DueCheck {
    pub start: EvalRunStart,
    pub key: String,
}

/// The run the person starts on `card` at `depth`: every test of its head on `harnesses`.
///
/// A [`RunDepth::QuickCheck`] runs the head only. Any other depth runs it against its baseline,
/// with the run without the skill until the skill has an uplift; a baseline that delivers the
/// same files as the head (an eval-only save) has nothing to compare and isn't run. `None`
/// without a head.
#[must_use]
pub fn manual_run(
    card: &EvalSkillCard,
    harnesses: &[HarnessId],
    depth: RunDepth,
) -> Option<EvalRunStart> {
    let (head, _) = card.head.as_ref()?;
    let compares = depth != RunDepth::QuickCheck;
    Some(EvalRunStart {
        resource_id: card.resource_id.clone(),
        head: head.clone(),
        baseline: card
            .previous
            .as_ref()
            .filter(|_| compares && !card.delivers_as_baseline())
            .map(|(revision, _)| revision.clone()),
        harnesses: harnesses.to_vec(),
        uplift: compares && card.summary.uplift.is_none(),
        depth,
        trigger: EvalTrigger::Manual,
        cases: Vec::new(),
        subject: RunSubject::Head,
        cells: RunCells::All,
        models: ModelPins::default(),
        stored: StoredResults::Reuse,
    })
}

/// Finish run on `card`: only the trials its head's stopped run is missing.
///
/// They are [`crate::eval_overview::LatestRunState::missing`], run in that run's arms and
/// harnesses. `None` unless the newest run of the head stopped with trials missing.
#[must_use]
pub fn finish_run(card: &EvalSkillCard) -> Option<EvalRunStart> {
    let (head, _) = card.head.as_ref()?;
    let latest = card.latest_run.as_ref()?;
    if !latest.status.is_stopped() || latest.missing.is_empty() {
        return None;
    }
    let mut harnesses: Vec<HarnessId> = Vec::new();
    let mut cases: Vec<CaseId> = Vec::new();
    let mut baseline = None;
    for cell in &latest.missing {
        if !harnesses.contains(&cell.harness) {
            harnesses.push(cell.harness);
        }
        if !cases.contains(&cell.case_id) {
            cases.push(cell.case_id.clone());
        }
        if let Arm::Revision(revision) = &cell.arm
            && revision != head
        {
            baseline = Some(revision.clone());
        }
    }
    Some(EvalRunStart {
        resource_id: card.resource_id.clone(),
        head: head.clone(),
        baseline,
        harnesses,
        uplift: latest.missing.iter().any(|cell| cell.arm.is_no_skill()),
        depth: RunDepth::Trials(
            latest
                .missing
                .iter()
                .map(|cell| cell.trial_no)
                .max()
                .and_then(NonZeroU32::new)?,
        ),
        trigger: EvalTrigger::Manual,
        cases,
        subject: RunSubject::Head,
        cells: RunCells::Only(latest.missing.iter().cloned().collect::<BTreeSet<_>>()),
        models: ModelPins::default(),
        stored: StoredResults::Reuse,
    })
}

/// The check due for `card`, if any.
///
/// An update held for testing (before update) comes first, then a saved head nothing has tested
/// (on save). Each runs only the tests its baseline passed every time, or every test when there
/// are none yet, as a quick check: one trial per case (docs/evals-plan.md, E11 "regression
/// cases, quick check"). Unlike the person's quick check it keeps its baseline, which is what
/// the check compares with (its trials are usually reused), and confirm trials where a case
/// moved, so a regression can still be certain. A before-update check runs the head's
/// regression cases, from the head's eval, on the waiting update: never the update's own
/// `evals/`, which run after it as their own result and never decide it.
#[must_use]
pub fn due_check(card: &EvalSkillCard, harnesses: &[HarnessId]) -> Option<DueCheck> {
    let (head, _) = card.head.as_ref()?;
    if card.cases.is_empty() {
        return None;
    }
    let start = |subject, trigger, cases: &[CaseId], baseline: Option<RevisionId>| EvalRunStart {
        resource_id: card.resource_id.clone(),
        head: head.clone(),
        baseline,
        harnesses: harnesses.to_vec(),
        uplift: false,
        depth: RunDepth::QuickCheck,
        trigger,
        cases: cases.to_vec(),
        subject,
        cells: RunCells::All,
        models: ModelPins::default(),
        stored: StoredResults::Reuse,
    };
    if card.checks.before_update.is_on() && card.update_waiting == Some(PauseReason::Checking) {
        return Some(DueCheck {
            start: start(
                RunSubject::IncomingUpdate,
                EvalTrigger::BeforeUpdate,
                &card.head_regression_cases,
                None,
            ),
            key: format!("update-of-{head}"),
        });
    }
    let (previous, _) = card.previous.as_ref()?;
    (card.checks.on_save.is_on() && !card.head_tested).then(|| DueCheck {
        start: start(
            RunSubject::Head,
            EvalTrigger::OnSave,
            &card.baseline_regression_cases,
            Some(previous.clone()),
        ),
        key: head.to_string(),
    })
}

/// How a skill's updates go once its before-update check is switched `on` or off.
///
/// On holds them for the check; off lets a skill that `follows` a source follow it again.
/// `None` when nothing changes.
#[must_use]
pub const fn before_update_follows(on: CheckSwitch, follows: bool) -> Option<FollowUpdates> {
    match (on, follows) {
        (CheckSwitch::On, _) => Some(FollowUpdates::HeldForCheck),
        (CheckSwitch::Off, true) => Some(FollowUpdates::Following),
        (CheckSwitch::Off, false) => None,
    }
}

/// What a check concluded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckResult {
    /// No measure got worse, nor moved down short of certain.
    NoRegression,
    /// Triggers or Task got worse beyond chance.
    Regressed,
    /// Triggers or Task moved down but its test can't decide ("Too close to call"). Updates
    /// stay safe: a before-update check keeps its update waiting for the person, and an
    /// on-save check asks them to go back or keep it.
    TooCloseDown {
        /// Cases the baseline passed every time that now fail at least once.
        newly_failing: u32,
    },
    /// Trials of the version under test never finished. Each counts as failed, so a
    /// before-update check that hangs never lets its update apply.
    Unfinished(UnfinishedTrials),
    /// The run didn't compare two versions.
    NotCompared,
}

impl CheckResult {
    /// What the Library does once a run of `subject` on `resource_id` ends with `status`: a
    /// finished before-update check applies the update as an update would have, unless it
    /// regressed, moved down too close to call, or its trials couldn't finish, which keeps the
    /// update waiting for the person. Trials that never finished hold the update even when
    /// nothing else was graded (a run whose every trial timed out ends
    /// [`EvalRunStatus::Failed`]). Any other run changes nothing.
    #[must_use]
    pub fn follow_up(
        self,
        subject: RunSubject,
        status: EvalRunStatus,
        resource_id: &ResourceId,
    ) -> Option<LibraryMutation> {
        if subject != RunSubject::IncomingUpdate {
            return None;
        }
        let resource_id = resource_id.clone();
        match (self, status) {
            (Self::Unfinished(_), EvalRunStatus::Done | EvalRunStatus::Failed) => {
                Some(LibraryMutation::SetUpstreamUpdates {
                    resource_id,
                    updates: FollowUpdates::Unfinished,
                })
            }
            (Self::Regressed, EvalRunStatus::Done) => Some(LibraryMutation::SetUpstreamUpdates {
                resource_id,
                updates: FollowUpdates::Regressed,
            }),
            (Self::TooCloseDown { .. }, EvalRunStatus::Done) => {
                Some(LibraryMutation::SetUpstreamUpdates {
                    resource_id,
                    updates: FollowUpdates::TooClose,
                })
            }
            _ if self.lets_update_apply(status) => {
                Some(LibraryMutation::UseSourceVersion { resource_id })
            }
            _ => None,
        }
    }

    /// Whether a before-update check that ended with `status` lets its update apply: it
    /// finished, nothing moved down, and every trial of the update finished.
    #[must_use]
    pub const fn lets_update_apply(self, status: EvalRunStatus) -> bool {
        matches!(
            (self, status),
            (Self::NoRegression | Self::NotCompared, EvalRunStatus::Done)
        )
    }

    /// Whether the person must act on it, so an automatic run of it notifies: a regression,
    /// or a measure that moved down too close to call.
    #[must_use]
    pub const fn asks_the_person(self) -> bool {
        matches!(self, Self::Regressed | Self::TooCloseDown { .. })
    }
}

/// How the trials that never finished ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HowUnfinished {
    /// Every one ran out of time.
    TimedOut,
    /// At least one stopped before its turn ended (it exited or was killed).
    Stopped,
}

/// The trials of the version under test that never finished.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnfinishedTrials {
    /// How many; never zero.
    pub count: u32,
    pub how: HowUnfinished,
}

impl UnfinishedTrials {
    /// The trials among `outcomes` that never finished: an infrastructure timeout (no answer
    /// before the timeout), or a fail of [`crate::eval_ending::UNFINISHED_CHECK`] (it started
    /// and didn't finish its turn). `None` when every trial finished.
    #[must_use]
    pub fn of<'a>(outcomes: impl IntoIterator<Item = &'a TrialOutcome>) -> Option<Self> {
        let mut count = 0_u32;
        let mut how = HowUnfinished::TimedOut;
        for ended in outcomes.into_iter().filter_map(never_finished) {
            count = count.saturating_add(1);
            if ended == HowUnfinished::Stopped {
                how = HowUnfinished::Stopped;
            }
        }
        (count > 0).then_some(Self { count, how })
    }
}

/// How `outcome` never finished, if it didn't. A started trial that ran out of time fails as
/// "didn't finish within 300 s" ([`crate::eval_ending::classify`]).
pub(crate) fn never_finished(outcome: &TrialOutcome) -> Option<HowUnfinished> {
    const TIMED_OUT: &str = "didn't finish within";
    match outcome {
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::TimedOut { .. },
        } => Some(HowUnfinished::TimedOut),
        TrialOutcome::Fail { failed } => failed
            .iter()
            .find(|failure| failure.check == crate::eval_ending::UNFINISHED_CHECK)
            .map(|failure| {
                if failure.observed.starts_with(TIMED_OUT) {
                    HowUnfinished::TimedOut
                } else {
                    HowUnfinished::Stopped
                }
            }),
        TrialOutcome::Pass | TrialOutcome::Infrastructure { .. } => None,
    }
}

/// The trials of a waiting update that never finished in `run`, the skill's newest run.
///
/// Read when `run` was a before-update check: the trials it recorded (`arms`, the skill's
/// newest) of a version the skill doesn't list in `versions` (an update has no Revision until
/// it applies). `None` when the run tested no update, or every trial of it finished.
#[must_use]
pub fn unfinished_update_trials(
    run: &LatestEvalRun,
    arms: &[&LatestEvalArm],
    versions: &[(RevisionId, u32)],
) -> Option<UnfinishedTrials> {
    let unlisted = |arm: &Arm| match arm {
        Arm::Revision(revision) => !versions.iter().any(|(listed, _)| listed == revision),
        Arm::NoSkill => false,
    };
    UnfinishedTrials::of(
        arms.iter()
            .filter(|latest| latest.run_id == run.run_id && unlisted(&latest.arm.arm))
            .flat_map(|latest| latest.arm.trials.iter().map(|trial| &trial.outcome)),
    )
}

/// How many of `regression_cases` (the head passed them every time) the waiting update failed.
///
/// Counts the cases it failed at least once in `run`, the skill's newest run, when it was a
/// before-update check: "1 case v5 passed every time now fails". `None` when the run tested no
/// update.
#[must_use]
pub fn failing_update_cases(
    run: &LatestEvalRun,
    arms: &[&LatestEvalArm],
    versions: &[(RevisionId, u32)],
    regression_cases: &[CaseId],
) -> Option<u32> {
    let unlisted = |arm: &Arm| match arm {
        Arm::Revision(revision) => !versions.iter().any(|(listed, _)| listed == revision),
        Arm::NoSkill => false,
    };
    let update: Vec<&LatestEvalArm> = arms
        .iter()
        .copied()
        .filter(|latest| latest.run_id == run.run_id && unlisted(&latest.arm.arm))
        .collect();
    if update.is_empty() {
        return None;
    }
    let failing: BTreeSet<&CaseId> = update
        .iter()
        .flat_map(|latest| &latest.arm.trials)
        .filter(|trial| matches!(trial.outcome, TrialOutcome::Fail { .. }))
        .map(|trial| &trial.case_id)
        .filter(|case_id| regression_cases.contains(case_id))
        .collect();
    Some(u32::try_from(failing.len()).unwrap_or(u32::MAX))
}

/// What a summary's comparison says for a check.
///
/// `Regressed` when Triggers or Task got worse by its test
/// ([`crate::eval_statistics::decide_measure`]) on the harnesses compared (a Tradeoff still
/// regressed: it is worse, only cheaper); `TooCloseDown` when a measure moved down but its test
/// can't decide, which keeps updates safe; else `NoRegression`.
///
/// The summary decides each measure once, from every trial of both versions, confirm trials
/// included, and only under a comparable key; this reads that decision instead of deciding
/// again, so a check never disagrees with the "worse" the page and the CLI print.
#[must_use]
pub fn check_result(summary: &EvalSummary) -> CheckResult {
    if !matches!(summary.comparison, Comparison::Compared(_)) {
        return CheckResult::NotCompared;
    }
    let worse = summary
        .measures
        .iter()
        .any(|measure| measure.change == Some(MeasureChange::Worse));
    if worse {
        return CheckResult::Regressed;
    }
    let moved_down = summary.measures.iter().any(|measure| {
        measure.change == Some(MeasureChange::TooClose)
            && measure.baseline.is_some_and(|before| {
                u64::from(measure.head.passes()) * u64::from(before.tries())
                    < u64::from(before.passes()) * u64::from(measure.head.tries())
            })
    });
    if !moved_down {
        return CheckResult::NoRegression;
    }
    let newly_failing: BTreeSet<&CaseId> = summary
        .cases
        .iter()
        .filter(|case| {
            case.baseline.is_some_and(CaseCounts::passed_every_time) && case.counts.failures() > 0
        })
        .map(|case| &case.case_id)
        .collect();
    CheckResult::TooCloseDown {
        newly_failing: u32::try_from(newly_failing.len()).unwrap_or(u32::MAX),
    }
}

/// What a run of `arms` on `harnesses` concluded.
///
/// Its two compared versions ([`compared_arms`]) summarised from `report`, each case under its
/// measure in `measures`, and read by [`check_result`]. Trials of the later version that never
/// finished come first ([`CheckResult::Unfinished`]): each counts as failed, so the comparison
/// often calls them a regression too, but a hang says more about why the update waits than
/// "fails 2 cases".
#[must_use]
pub fn run_check(
    report: &EvalRunReport,
    arms: &[Arm],
    harnesses: &[HarnessId],
    measures: &CaseMeasures,
    initial_trials: u32,
) -> CheckResult {
    let Some((baseline, subject)) = compared_arms(arms) else {
        return CheckResult::NotCompared;
    };
    let unfinished = UnfinishedTrials::of(
        report
            .trials
            .iter()
            .filter(|trial| trial.arm == *subject)
            .map(|trial| &trial.outcome),
    );
    if let Some(unfinished) = unfinished {
        return CheckResult::Unfinished(unfinished);
    }
    let summary = summarize(&SummaryInput {
        quality: Vec::new(),
        security: SecurityLevel::None,
        idle_tokens: None,
        baseline_idle_tokens: None,
        runs: report.harness_runs(harnesses, subject, Some(baseline)),
        measures: measures.clone(),
        initial_trials,
    });
    check_result(&summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval_overview::{EvalOverview, build_overview};
    use crate::eval_records::{
        EvalArmRecord, EvalChecks, EvalRunRecord, EvalSkill, EvalTrialRecord, EvalVersion,
        LatestEvalArm, LatestEvalResults, LatestEvalRun, Transcript,
    };
    use crate::eval_run::{EvalCell, TrialRecord};
    use crate::eval_statistics::Measure;
    use crate::eval_summary::MeasureSummary;
    use domain::eval_result::{TrialMetrics, TrialOutcome};
    use domain::eval_run::EvalRunId;
    use domain::eval_suite::SuiteDigest;
    use std::collections::BTreeMap;

    const HARNESSES: [HarnessId; 2] = [HarnessId::ClaudeCode, HarnessId::Codex];

    fn revision(letter: char) -> RevisionId {
        RevisionId::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
            .unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn digest() -> SuiteDigest {
        SuiteDigest::try_new(format!("sha256:{}", "d".repeat(64)))
            .unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn case_digest() -> domain::eval_suite::CaseDigest {
        domain::eval_suite::CaseDigest::try_new(format!("sha256:{}", "c".repeat(64)))
            .unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn case_id(id: &str) -> CaseId {
        CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn resource() -> ResourceId {
        ResourceId::try_new("haiku").unwrap_or_else(|error| panic!("{error}"))
    }

    /// Each arm with its passes and fails of each case.
    type Arms<'a> = &'a [(&'a Arm, u32, u32)];

    /// A report where each arm ran "asks" `passes` + `fails` times.
    fn report(arms: &[(&Arm, u32, u32)]) -> EvalRunReport {
        report_of(&["asks"], arms)
    }

    /// A report where each arm ran each of `cases` `passes` + `fails` times.
    fn report_of(cases: &[&str], arms: &[(&Arm, u32, u32)]) -> EvalRunReport {
        let trials = cases
            .iter()
            .flat_map(|case| {
                arms.iter().flat_map(move |(arm, passes, fails)| {
                    (1..=passes + fails).map(move |trial_no| TrialRecord {
                        effort: None,
                        arm: (*arm).clone(),
                        harness: HarnessId::ClaudeCode,
                        case_id: case_id(case),
                        trial_no,
                        outcome: if trial_no <= *passes {
                            TrialOutcome::Pass
                        } else {
                            TrialOutcome::Fail { failed: Vec::new() }
                        },
                        metrics: TrialMetrics::default(),
                        model: Some("haiku".to_owned()),
                        ran_on: None,
                        harness_version: "2.1.330".to_owned(),
                        case_digest: case_digest(),
                        judge_model: None,
                        events: Vec::new(),
                    })
                })
            })
            .collect();
        EvalRunReport {
            trials,
            reused: 0,
            cancelled: false,
        }
    }

    /// Six task cases: the fewest a measure's test can call worse.
    const SIX: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

    #[test]
    fn a_check_compares_only_versions_never_the_run_without_the_skill() {
        let (old, head) = (Arm::Revision(revision('a')), Arm::Revision(revision('b')));
        let no_skill = Arm::NoSkill;
        let cases: [(&[&str], Arms<'_>, CheckResult); 8] = [
            (
                &SIX,
                &[(&head, 8, 0), (&no_skill, 0, 8)],
                CheckResult::NotCompared,
            ),
            (
                &SIX,
                &[(&old, 8, 0), (&head, 8, 0), (&no_skill, 0, 8)],
                CheckResult::NoRegression,
            ),
            (
                &SIX,
                &[(&old, 8, 0), (&head, 0, 8), (&no_skill, 8, 0)],
                CheckResult::Regressed,
            ),
            (&SIX, &[(&old, 8, 0), (&head, 0, 8)], CheckResult::Regressed),
            // The measure decides, not a case: a baseline that failed once still compares.
            (&SIX, &[(&old, 7, 1), (&head, 0, 8)], CheckResult::Regressed),
            // Five cases can't call a measure worse however far each fell, but it moved down:
            // too close to call, which keeps updates safe.
            (
                &SIX[..5],
                &[(&old, 8, 0), (&head, 0, 8)],
                CheckResult::TooCloseDown { newly_failing: 5 },
            ),
            (
                &["asks"],
                &[(&old, 8, 0), (&head, 0, 8)],
                CheckResult::TooCloseDown { newly_failing: 1 },
            ),
            // Moved up, too close to call: nothing to hold.
            (
                &["asks"],
                &[(&old, 0, 8), (&head, 8, 0)],
                CheckResult::NoRegression,
            ),
        ];
        let measures = CaseMeasures::new();
        for (names, arms, expected) in cases {
            let stored: Vec<Arm> = arms.iter().map(|(arm, _, _)| (*arm).clone()).collect();
            assert_eq!(
                run_check(&report_of(names, arms), &stored, &HARNESSES, &measures, 3),
                expected,
                "{names:?} {arms:?}"
            );
        }
    }

    fn summary(comparison: Comparison, measures: Vec<MeasureSummary>) -> EvalSummary {
        EvalSummary {
            quality_pct: 100,
            security: SecurityLevel::None,
            scored: None,
            quick_check: false,
            uplift: None,
            baseline_score: None,
            comparison,
            cases: Vec::new(),
            measures,
            infrastructure_failures: 0,
            judge_undecided: 0,
            unfinished: None,
        }
    }

    fn measure(measure: Measure, change: MeasureChange) -> MeasureSummary {
        MeasureSummary {
            measure,
            head: crate::eval_scoring::PassRate::of(21, 30).unwrap_or_else(|| panic!("graded")),
            baseline: crate::eval_scoring::PassRate::of(28, 30),
            change: Some(change),
        }
    }

    #[test]
    fn only_a_compared_measure_that_got_worse_is_a_regression() {
        use crate::eval_statistics::{ChangeVerdict, CostChange, NotComparable};
        let compared = Comparison::Compared(ChangeVerdict::Worse);
        let tradeoff = Comparison::Compared(ChangeVerdict::Tradeoff(CostChange {
            score_delta: -3,
            band_drop: crate::eval_statistics::BandDrop::None,
            tokens_per_task_change_pct: -30,
            idle_change_pct: 0,
            idle_tokens_delta: 0,
        }));
        let worse = || {
            vec![
                measure(Measure::Triggers, MeasureChange::Worse),
                measure(Measure::Task, MeasureChange::Better),
            ]
        };
        let cases = [
            (compared, worse(), CheckResult::Regressed),
            // Cheaper, but still worse.
            (tradeoff, worse(), CheckResult::Regressed),
            (
                Comparison::Compared(ChangeVerdict::TooClose),
                vec![measure(Measure::Task, MeasureChange::TooClose)],
                CheckResult::TooCloseDown { newly_failing: 0 },
            ),
            (
                Comparison::Compared(ChangeVerdict::TooClose),
                vec![MeasureSummary {
                    head: crate::eval_scoring::PassRate::of(30, 30)
                        .unwrap_or_else(|| panic!("graded")),
                    ..measure(Measure::Task, MeasureChange::TooClose)
                }],
                CheckResult::NoRegression,
            ),
            (
                Comparison::Compared(ChangeVerdict::Same),
                vec![measure(Measure::Task, MeasureChange::Same)],
                CheckResult::NoRegression,
            ),
            (
                Comparison::NotComparable(NotComparable::OtherModel),
                worse(),
                CheckResult::NotCompared,
            ),
            (Comparison::NoBaseline, worse(), CheckResult::NotCompared),
        ];
        for (comparison, measures, expected) in cases {
            assert_eq!(
                check_result(&summary(comparison, measures.clone())),
                expected,
                "{comparison:?} {measures:?}"
            );
        }
    }

    #[test]
    fn only_a_finished_before_update_check_decides_the_waiting_update() {
        let resource_id = resource();
        let regressed = LibraryMutation::SetUpstreamUpdates {
            resource_id: resource_id.clone(),
            updates: FollowUpdates::Regressed,
        };
        let applies = LibraryMutation::UseSourceVersion {
            resource_id: resource_id.clone(),
        };
        let update = RunSubject::IncomingUpdate;
        let done = EvalRunStatus::Done;
        let waits = LibraryMutation::SetUpstreamUpdates {
            resource_id: resource_id.clone(),
            updates: FollowUpdates::Unfinished,
        };
        let too_close = LibraryMutation::SetUpstreamUpdates {
            resource_id: resource_id.clone(),
            updates: FollowUpdates::TooClose,
        };
        let down = CheckResult::TooCloseDown { newly_failing: 1 };
        let unfinished = CheckResult::Unfinished(UnfinishedTrials {
            count: 3,
            how: HowUnfinished::TimedOut,
        });
        let cases = [
            (CheckResult::Regressed, update, done, Some(regressed)),
            (
                CheckResult::NoRegression,
                update,
                done,
                Some(applies.clone()),
            ),
            (CheckResult::NotCompared, update, done, Some(applies)),
            (
                CheckResult::Regressed,
                update,
                EvalRunStatus::Cancelled,
                None,
            ),
            (CheckResult::Regressed, update, EvalRunStatus::Failed, None),
            (CheckResult::Regressed, RunSubject::Head, done, None),
            (unfinished, update, done, Some(waits.clone())),
            // Every trial timed out, so the run itself failed: the update still waits.
            (unfinished, update, EvalRunStatus::Failed, Some(waits)),
            (unfinished, update, EvalRunStatus::Cancelled, None),
            (unfinished, RunSubject::Head, done, None),
            // Moved down, too close to call: updates stay safe, so it waits for the person.
            (down, update, done, Some(too_close)),
            (down, update, EvalRunStatus::Cancelled, None),
            (down, RunSubject::Head, done, None),
        ];
        for (check, subject, status, expected) in cases {
            assert_eq!(
                check.follow_up(subject, status, &resource_id),
                expected,
                "{check:?} {subject:?} {status:?}"
            );
        }
    }

    #[test]
    fn only_what_the_person_must_act_on_asks_them() {
        let cases = [
            (CheckResult::Regressed, true),
            (CheckResult::TooCloseDown { newly_failing: 1 }, true),
            (CheckResult::NoRegression, false),
            (CheckResult::NotCompared, false),
        ];
        for (check, asks) in cases {
            assert_eq!(check.asks_the_person(), asks, "{check:?}");
            assert!(!check.lets_update_apply(EvalRunStatus::Done) || !asks);
        }
    }

    /// A trial whose outcome is `outcome`, of `arm` on "asks".
    fn trial_of(arm: &Arm, trial_no: u32, outcome: TrialOutcome) -> TrialRecord {
        let mut trial = report(&[(arm, 1, 0)]).trials.remove(0);
        trial.trial_no = trial_no;
        trial.outcome = outcome;
        trial
    }

    fn timed_out() -> TrialOutcome {
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::TimedOut { seconds: 300 },
        }
    }

    fn unfinished_fail(observed: &str) -> TrialOutcome {
        TrialOutcome::Fail {
            failed: vec![domain::eval_result::GraderFailure {
                check: crate::eval_ending::UNFINISHED_CHECK.to_owned(),
                observed: observed.to_owned(),
            }],
        }
    }

    /// The "hang passes" regression: an update whose trials never finish leaves nothing graded
    /// against the head, which used to read as no regression and apply it. Trials that never
    /// finish count as failed: the check is Unfinished and the update waits, whether they
    /// timed out before the harness answered (infrastructure) or after it started (a fail).
    #[test]
    fn an_update_whose_trials_never_finish_never_applies() {
        let (head, update) = (Arm::Revision(revision('a')), Arm::Revision(revision('b')));
        let arms = [head.clone(), update.clone()];
        let passes = |arm: &Arm| -> Vec<TrialRecord> {
            (1..=3)
                .map(|n| trial_of(arm, n, TrialOutcome::Pass))
                .collect()
        };
        let check = |update_trials: Vec<TrialRecord>| {
            let report = EvalRunReport {
                trials: passes(&head).into_iter().chain(update_trials).collect(),
                reused: 0,
                cancelled: false,
            };
            run_check(&report, &arms, &HARNESSES, &CaseMeasures::new(), 3)
        };
        let all_timed_out: Vec<TrialRecord> =
            (1..=3).map(|n| trial_of(&update, n, timed_out())).collect();
        let hung = check(all_timed_out);
        assert_eq!(
            hung,
            CheckResult::Unfinished(UnfinishedTrials {
                count: 3,
                how: HowUnfinished::TimedOut,
            })
        );
        let waits = Some(LibraryMutation::SetUpstreamUpdates {
            resource_id: resource(),
            updates: FollowUpdates::Unfinished,
        });
        for status in [EvalRunStatus::Done, EvalRunStatus::Failed] {
            assert!(!hung.lets_update_apply(status));
            assert_eq!(
                hung.follow_up(RunSubject::IncomingUpdate, status, &resource()),
                waits,
                "{status:?}"
            );
        }

        let started_and_timed_out: Vec<TrialRecord> = (1..=3)
            .map(|n| trial_of(&update, n, unfinished_fail("didn't finish within 300 s")))
            .collect();
        // Started, then out of time: each fails, and the check says why it waits.
        assert_eq!(
            check(started_and_timed_out),
            CheckResult::Unfinished(UnfinishedTrials {
                count: 3,
                how: HowUnfinished::TimedOut,
            })
        );

        let one_stopped = vec![
            trial_of(&update, 1, TrialOutcome::Pass),
            trial_of(&update, 2, TrialOutcome::Pass),
            trial_of(&update, 3, unfinished_fail("stopped with exit code 1")),
        ];
        assert_eq!(
            check(one_stopped),
            CheckResult::Unfinished(UnfinishedTrials {
                count: 1,
                how: HowUnfinished::Stopped,
            }),
            "one trial that never finished holds the update"
        );

        let head_timed_out = EvalRunReport {
            trials: (1..=3)
                .map(|n| trial_of(&head, n, timed_out()))
                .chain(passes(&update))
                .collect(),
            reused: 0,
            cancelled: false,
        };
        assert!(
            !matches!(
                run_check(&head_timed_out, &arms, &HARNESSES, &CaseMeasures::new(), 3),
                CheckResult::Unfinished(_)
            ),
            "only the version under test's trials count"
        );
    }

    /// The page reads the count from the newest run when it was a before-update check: the
    /// update's trials (a version the skill doesn't list) recorded by that run, never the
    /// head's, nor another run's.
    #[test]
    fn the_unfinished_trials_of_a_check_are_the_update_s_in_that_run() {
        let (head, update) = (revision('a'), revision('b'));
        let versions = [(head.clone(), 1)];
        let run_id = |id: &str| EvalRunId::try_new(id).unwrap_or_else(|error| panic!("{error}"));
        let arm_in = |run: &str, revision: &RevisionId, outcomes: &[TrialOutcome]| {
            let mut arm = passing_arm(revision, 1..=3);
            for (trial, outcome) in arm.trials.iter_mut().zip(outcomes) {
                trial.outcome = outcome.clone();
            }
            LatestEvalArm {
                resource_id: resource(),
                run_id: run_id(run),
                started_by: None,
                started_at_ms: 1,
                finished_at_ms: 2,
                arm,
            }
        };
        let arms = [
            arm_in("check", &head, &[timed_out(), timed_out(), timed_out()]),
            arm_in(
                "check",
                &update,
                &[
                    timed_out(),
                    unfinished_fail("stopped with exit code 1"),
                    TrialOutcome::Pass,
                ],
            ),
            arm_in("older", &update, &[timed_out(), timed_out(), timed_out()]),
        ];
        let arms: Vec<&LatestEvalArm> = arms.iter().collect();
        let run = |id: &str| LatestEvalRun {
            resource_id: resource(),
            run_id: run_id(id),
            status: EvalRunStatus::Done,
            recorded: 6,
            planned: Vec::new(),
        };
        assert_eq!(
            unfinished_update_trials(&run("check"), &arms, &versions),
            Some(UnfinishedTrials {
                count: 2,
                how: HowUnfinished::Stopped,
            })
        );
        assert_eq!(
            unfinished_update_trials(&run("check"), &arms, &[(head, 1), (update, 2)]),
            None,
            "a run of listed versions tested no update"
        );

        // The card reads it from the skill's newest run.
        let mut timed_out_arm = passing_arm(&revision('c'), 1..=3);
        for trial in &mut timed_out_arm.trials {
            trial.outcome = timed_out();
        }
        let check = run_of("check", 5, vec![timed_out_arm]);
        let newest = LatestEvalRun {
            resource_id: resource(),
            run_id: check.run_id.clone(),
            status: EvalRunStatus::Done,
            recorded: 3,
            planned: Vec::new(),
        };
        let card = overview_with(&[passing_run(&revision('b')), check], vec![newest])
            .skills
            .remove(0);
        assert_eq!(
            card.update_check_unfinished,
            Some(UnfinishedTrials {
                count: 3,
                how: HowUnfinished::TimedOut,
            })
        );
    }

    #[test]
    fn the_before_update_check_holds_updates_and_releases_only_a_followed_skill() {
        let cases = [
            (CheckSwitch::On, true, Some(FollowUpdates::HeldForCheck)),
            (CheckSwitch::On, false, Some(FollowUpdates::HeldForCheck)),
            (CheckSwitch::Off, true, Some(FollowUpdates::Following)),
            (CheckSwitch::Off, false, None),
        ];
        for (on, follows, expected) in cases {
            assert_eq!(
                before_update_follows(on, follows),
                expected,
                "{on:?} {follows}"
            );
        }
    }

    fn overview(runs: &[EvalRunRecord]) -> EvalOverview {
        overview_with(runs, Vec::new())
    }

    fn overview_with(runs: &[EvalRunRecord], latest_runs: Vec<LatestEvalRun>) -> EvalOverview {
        let (old, new) = (revision('a'), revision('b'));
        let skill = EvalSkill {
            resource_id: resource(),
            name: "haiku".to_owned(),
            has_suite: true,
            ran: false,
            checks: EvalChecks::default(),
            update_waiting: None,
            from_source: false,
            versions: vec![
                EvalVersion {
                    revision_id: new,
                    number: 2,
                },
                EvalVersion {
                    revision_id: old,
                    number: 1,
                },
            ],
        };
        let arms: Vec<LatestEvalArm> = runs
            .iter()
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
            .collect();
        build_overview(
            &[skill],
            &LatestEvalResults {
                arms,
                runs: latest_runs,
                running: Vec::new(),
            },
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &crate::eval_reuse::RunContext::default(),
        )
    }

    fn run_of(id: &str, finished_at_ms: i64, arms: Vec<EvalArmRecord>) -> EvalRunRecord {
        EvalRunRecord {
            run_id: EvalRunId::try_new(id).unwrap_or_else(|error| panic!("{error}")),
            resource_id: resource(),
            started_at_ms: 1,
            finished_at_ms,
            trigger: EvalTrigger::Manual,
            started_by: None,
            status: EvalRunStatus::Done,
            arms,
            reused: Vec::new(),
        }
    }

    /// `revision_id`'s arm on Claude Code, passing "asks" in each of `trials`.
    fn passing_arm(
        revision_id: &RevisionId,
        trials: std::ops::RangeInclusive<u32>,
    ) -> EvalArmRecord {
        EvalArmRecord {
            asked_effort: None,
            arm: Arm::Revision(revision_id.clone()),
            harness: HarnessId::ClaudeCode,
            model: "claude-haiku-4-5".to_owned(),
            asked_model: Some("haiku".to_owned()),
            harness_version: "2.1.330".to_owned(),
            suite_digest: digest(),
            delivered_digest: domain::eval_suite::DeliveredDigest::try_new(revision_id.as_str())
                .unwrap_or_else(|error| panic!("{error:?}: valid")),
            trials: trials
                .map(|trial_no| EvalTrialRecord {
                    effort: None,
                    case_id: case_id("asks"),
                    kind: domain::eval_suite::TrialKind::Task,
                    trial_no,
                    outcome: TrialOutcome::Pass,
                    metrics: TrialMetrics::default(),
                    transcript: Transcript::NotKept,
                    steps: Vec::new(),
                    case_digest: case_digest(),
                    model: Some("claude-haiku-4-5".to_owned()),
                    judge_model: None,
                })
                .collect(),
        }
    }

    fn passing_run(revision_id: &RevisionId) -> EvalRunRecord {
        run_of("run", 2, vec![passing_arm(revision_id, 1..=3)])
    }

    /// A run of both versions on both harnesses, interrupted after two trials of the head on
    /// Claude Code, plans twelve trials; Finish run runs the other ten, and only those.
    #[test]
    fn finish_run_runs_exactly_what_the_stopped_run_is_missing() {
        let (old, new) = (revision('a'), revision('b'));
        let cell = |arm: &RevisionId, harness, trial_no| EvalCell {
            arm: Arm::Revision(arm.clone()),
            harness,
            case_id: case_id("asks"),
            trial_no,
        };
        let planned: Vec<EvalCell> = HARNESSES
            .iter()
            .flat_map(|&harness| {
                (1..=3)
                    .flat_map(move |trial_no| [(harness, trial_no, 'a'), (harness, trial_no, 'b')])
            })
            .map(|(harness, trial_no, letter)| cell(&revision(letter), harness, trial_no))
            .collect();
        let mut stopped = run_of("stopped", 5, vec![passing_arm(&new, 1..=2)]);
        stopped.status = EvalRunStatus::Interrupted;
        let latest = LatestEvalRun {
            resource_id: resource(),
            run_id: stopped.run_id.clone(),
            status: EvalRunStatus::Interrupted,
            recorded: 2,
            planned: planned.clone(),
        };
        let card = overview_with(&[passing_run(&old), stopped], vec![latest])
            .skills
            .remove(0);
        let state = card
            .latest_run
            .clone()
            .unwrap_or_else(|| panic!("the interrupted run tested the head"));
        let missing: Vec<EvalCell> = planned
            .iter()
            .filter(|missing| {
                !(missing.arm == Arm::Revision(new.clone())
                    && missing.harness == HarnessId::ClaudeCode
                    && missing.trial_no <= 2)
            })
            .cloned()
            .collect();
        assert_eq!(
            (
                state.status,
                state.finished,
                state.planned,
                state.missing.clone()
            ),
            (EvalRunStatus::Interrupted, 2, 12, missing.clone())
        );
        assert_eq!(
            (
                state.tasks.passes(),
                state.tasks.tries(),
                state.triggers.tries()
            ),
            (2, 2, 0),
            "the head's two finished trials so far"
        );
        assert_eq!(
            finish_run(&card),
            Some(EvalRunStart {
                resource_id: resource(),
                head: new,
                baseline: Some(old),
                harnesses: HARNESSES.to_vec(),
                uplift: false,
                depth: RunDepth::Trials(NonZeroU32::MIN.saturating_add(2)),
                trigger: EvalTrigger::Manual,
                cases: vec![case_id("asks")],
                subject: RunSubject::Head,
                cells: RunCells::Only(missing.into_iter().collect()),
                models: ModelPins::default(),
                stored: StoredResults::Reuse,
            })
        );

        let mut done = card;
        if let Some(state) = done.latest_run.as_mut() {
            state.status = EvalRunStatus::Done;
        }
        assert_eq!(
            finish_run(&done),
            None,
            "a finished run has nothing to finish"
        );
    }

    #[test]
    fn checks_fall_due_once_their_version_needs_testing() {
        let (old, new) = (revision('a'), revision('b'));
        let mut card = overview(&[passing_run(&old)]).skills.remove(0);
        card.cases = ["asks", "shares"]
            .map(|id| crate::eval_estimate::CaseShape {
                id: case_id(id),
                kind: domain::eval_suite::TrialKind::Task,
                judge_calls: 0,
            })
            .to_vec();
        assert_eq!(due_check(&card, &HARNESSES), None, "checks are off");

        card.checks.on_save = CheckSwitch::On;
        let due = due_check(&card, &HARNESSES).unwrap_or_else(|| panic!("a saved head is due"));
        assert_eq!(due.start.trigger, EvalTrigger::OnSave);
        assert_eq!(
            due.start.depth,
            RunDepth::QuickCheck,
            "regression cases, quick check"
        );
        assert_eq!(due.start.baseline, Some(old));
        assert_eq!(
            due.start.cases,
            [case_id("asks")],
            "only what v1 passed every time"
        );

        card.head_tested = true;
        assert_eq!(
            due_check(&card, &HARNESSES),
            None,
            "a tested head isn't due again"
        );

        card.checks.before_update = CheckSwitch::On;
        card.update_waiting = Some(PauseReason::Checking);
        let due = due_check(&card, &HARNESSES).unwrap_or_else(|| panic!("a held update is due"));
        assert_eq!(due.start.subject, RunSubject::IncomingUpdate);
        assert_eq!(due.start.trigger, EvalTrigger::BeforeUpdate);
        assert_eq!(due.key, format!("update-of-{new}"));
    }

    #[test]
    fn a_manual_run_tests_every_case_against_the_baseline_with_uplift_until_known() {
        let (old, new) = (revision('a'), revision('b'));
        let card = overview(&[]).skills.remove(0);
        assert_eq!(
            manual_run(&card, &HARNESSES, RunDepth::Standard),
            Some(EvalRunStart {
                resource_id: resource(),
                head: new.clone(),
                baseline: Some(old),
                harnesses: HARNESSES.to_vec(),
                uplift: true,
                depth: RunDepth::Standard,
                trigger: EvalTrigger::Manual,
                cases: Vec::new(),
                subject: RunSubject::Head,
                cells: RunCells::All,
                models: ModelPins::default(),
                stored: StoredResults::Reuse,
            })
        );
        assert_eq!(
            manual_run(&card, &HARNESSES, RunDepth::QuickCheck),
            Some(EvalRunStart {
                resource_id: resource(),
                head: new,
                baseline: None,
                harnesses: HARNESSES.to_vec(),
                uplift: false,
                depth: RunDepth::QuickCheck,
                trigger: EvalTrigger::Manual,
                cases: Vec::new(),
                subject: RunSubject::Head,
                cells: RunCells::All,
                models: ModelPins::default(),
                stored: StoredResults::Reuse,
            }),
            "a quick check runs the head only"
        );
        let mut known = card.clone();
        known.summary.uplift = Some(crate::eval_scoring::Uplift::NewAbility);
        assert_eq!(
            manual_run(&known, &HARNESSES, RunDepth::Standard).map(|start| start.uplift),
            Some(false)
        );
        let mut headless = card;
        headless.head = None;
        assert_eq!(manual_run(&headless, &HARNESSES, RunDepth::Standard), None);
    }
}
