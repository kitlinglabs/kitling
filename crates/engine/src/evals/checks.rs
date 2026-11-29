//! The person's checks and what a run concludes (docs/evals-plan.md, Checks).
//!
//! Which run is due, what a person's run tests, whether a run of two versions found a
//! regression, and what the Library does with a finished before-update check. The desktop and
//! the CLI call these; neither decides on its own.

use std::collections::BTreeSet;
use std::num::NonZeroU32;

use domain::eval_result::Arm;
use domain::eval_run::{EvalRunStatus, EvalTrigger};
use domain::eval_suite::{CaseId, ModelPins};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};

use crate::eval_overview::EvalSkillCard;
use crate::eval_records::CheckSwitch;
use crate::eval_run::{EvalRunReport, RunCells, RunDepth, compared_arms};
use crate::eval_scoring::SecurityLevel;
use crate::eval_statistics::{CaseChange, is_regression_case};
use crate::eval_summary::{Comparison, EvalSummary, SummaryInput, summarize};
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
/// moved, so a regression can still be certain.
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
    /// No test the baseline passed every time got worse.
    NoRegression,
    /// A test the baseline passed every time got worse beyond chance.
    Regressed,
    /// The run didn't compare two versions.
    NotCompared,
}

impl CheckResult {
    /// What the Library does once a run of `subject` on `resource_id` ends with `status`: a
    /// finished before-update check applies the update as an update would have, unless it
    /// regressed, which keeps the update waiting for the person. Any other run changes nothing.
    #[must_use]
    pub fn follow_up(
        self,
        subject: RunSubject,
        status: EvalRunStatus,
        resource_id: &ResourceId,
    ) -> Option<LibraryMutation> {
        if subject != RunSubject::IncomingUpdate || status != EvalRunStatus::Done {
            return None;
        }
        let resource_id = resource_id.clone();
        Some(match self {
            Self::Regressed => LibraryMutation::SetUpstreamUpdates {
                resource_id,
                updates: FollowUpdates::Regressed,
            },
            Self::NoRegression | Self::NotCompared => {
                LibraryMutation::UseSourceVersion { resource_id }
            }
        })
    }
}

/// Whether a summary's comparison found a regression: a test the baseline passed every time
/// whose change is [`CaseChange::Regressed`], on any harness.
///
/// The summary classifies each case once, from every trial of both versions, confirm trials
/// included, and only under a comparable key; this reads that classification instead of
/// classifying again, so a check never disagrees with the "worse" the page and the CLI print.
#[must_use]
pub fn check_result(summary: &EvalSummary) -> CheckResult {
    if !matches!(summary.comparison, Comparison::Compared(_)) {
        return CheckResult::NotCompared;
    }
    let regressed = summary.cases.iter().any(|case| {
        case.change == CaseChange::Regressed && case.baseline.is_some_and(is_regression_case)
    });
    if regressed {
        CheckResult::Regressed
    } else {
        CheckResult::NoRegression
    }
}

/// What a run of `arms` on `harnesses` concluded: its two compared versions
/// ([`compared_arms`]) summarised from `report` and read by [`check_result`].
#[must_use]
pub fn run_check(
    report: &EvalRunReport,
    arms: &[Arm],
    harnesses: &[HarnessId],
    initial_trials: u32,
) -> CheckResult {
    let Some((baseline, subject)) = compared_arms(arms) else {
        return CheckResult::NotCompared;
    };
    let summary = summarize(&SummaryInput {
        quality: Vec::new(),
        baseline_quality: None,
        security: SecurityLevel::None,
        idle_tokens: None,
        baseline_idle_tokens: None,
        runs: report.harness_runs(harnesses, subject, Some(baseline)),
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
    use crate::eval_statistics::Confirmation;
    use crate::eval_summary::CaseSummary;
    use domain::eval_result::{CaseCounts, TrialMetrics, TrialOutcome};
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

    /// Each arm with its passes and fails of "asks".
    type Arms<'a> = &'a [(&'a Arm, u32, u32)];

    /// A report where each arm ran "asks" `passes` + `fails` times.
    fn report(arms: &[(&Arm, u32, u32)]) -> EvalRunReport {
        let trials = arms
            .iter()
            .flat_map(|(arm, passes, fails)| {
                (1..=passes + fails).map(move |trial_no| TrialRecord {
                    arm: (*arm).clone(),
                    harness: HarnessId::ClaudeCode,
                    case_id: case_id("asks"),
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
            .collect();
        EvalRunReport {
            trials,
            reused: 0,
            cancelled: false,
        }
    }

    #[test]
    fn a_check_compares_only_versions_never_the_run_without_the_skill() {
        let (old, head) = (Arm::Revision(revision('a')), Arm::Revision(revision('b')));
        let no_skill = Arm::NoSkill;
        let cases: [(Arms<'_>, CheckResult); 5] = [
            (
                &[(&head, 8, 0), (&no_skill, 0, 8)],
                CheckResult::NotCompared,
            ),
            (
                &[(&old, 8, 0), (&head, 8, 0), (&no_skill, 0, 8)],
                CheckResult::NoRegression,
            ),
            (
                &[(&old, 8, 0), (&head, 0, 8), (&no_skill, 8, 0)],
                CheckResult::Regressed,
            ),
            (&[(&old, 8, 0), (&head, 0, 8)], CheckResult::Regressed),
            // After confirm trials the baseline failed once: no longer a test it passed every
            // time, so it isn't a regression case.
            (&[(&old, 7, 1), (&head, 0, 8)], CheckResult::NoRegression),
        ];
        for (arms, expected) in cases {
            let stored: Vec<Arm> = arms.iter().map(|(arm, _, _)| (*arm).clone()).collect();
            assert_eq!(
                run_check(&report(arms), &stored, &HARNESSES, 3),
                expected,
                "{arms:?}"
            );
        }
    }

    fn summary(comparison: Comparison, cases: Vec<CaseSummary>) -> EvalSummary {
        EvalSummary {
            quality_pct: 100,
            security: SecurityLevel::None,
            scored: None,
            quick_check: false,
            uplift: None,
            baseline_score: None,
            comparison,
            cases,
            infrastructure_failures: 0,
        }
    }

    fn case(before: (u32, u32), change: CaseChange) -> CaseSummary {
        let counts = |(passes, tries)| {
            CaseCounts::try_new(passes, tries, 0).unwrap_or_else(|error| panic!("{error}"))
        };
        CaseSummary {
            case_id: case_id("asks"),
            harness: HarnessId::ClaudeCode,
            counts: counts((0, 8)),
            baseline: Some(counts(before)),
            change,
        }
    }

    #[test]
    fn only_a_compared_regression_of_a_test_passed_every_time_is_a_regression() {
        use crate::eval_statistics::{ChangeVerdict, NotComparable};
        let compared = Comparison::Compared(ChangeVerdict::Worse);
        let pending = CaseChange::ChangedNotCertain {
            confirmed: Confirmation::Pending,
        };
        let cases = [
            (
                compared,
                case((8, 8), CaseChange::Regressed),
                CheckResult::Regressed,
            ),
            (
                compared,
                case((7, 8), CaseChange::Regressed),
                CheckResult::NoRegression,
            ),
            (compared, case((3, 3), pending), CheckResult::NoRegression),
            (
                Comparison::NotComparable(NotComparable::OtherModel),
                case((8, 8), CaseChange::Regressed),
                CheckResult::NotCompared,
            ),
            (
                Comparison::NoBaseline,
                case((8, 8), CaseChange::Regressed),
                CheckResult::NotCompared,
            ),
        ];
        for (comparison, case, expected) in cases {
            assert_eq!(
                check_result(&summary(comparison, vec![case.clone()])),
                expected,
                "{comparison:?} {case:?}"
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
