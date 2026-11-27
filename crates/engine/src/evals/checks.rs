//! The person's checks and what a run concludes (docs/evals-plan.md, Checks).
//!
//! Which run is due, what a person's run tests, whether a run of two versions found a
//! regression, and what the Library does with a finished before-update check. The desktop and
//! the CLI call these; neither decides on its own.

use domain::eval_result::Arm;
use domain::eval_run::{EvalRunStatus, EvalTrigger};
use domain::eval_suite::{CaseId, DEFAULT_TRIALS, SuiteDigest};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};

use crate::eval_overview::EvalSkillCard;
use crate::eval_records::CheckSwitch;
use crate::eval_run::{EvalRunReport, compared_arms};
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
    pub trials: u32,
    /// Who started it: the person, or one of their checks.
    pub trigger: EvalTrigger,
    /// The tests to run; empty runs every test.
    pub cases: Vec<CaseId>,
    /// What is tested against `head`: `head` itself (against `baseline`), or a waiting update.
    pub subject: RunSubject,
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

/// The run the person starts on `card`: every test of its head against its baseline on
/// `harnesses`, with the run without the skill until the skill has an uplift. `None` without a
/// head.
#[must_use]
pub fn manual_run(card: &EvalSkillCard, harnesses: &[HarnessId]) -> Option<EvalRunStart> {
    let (head, _) = card.head.as_ref()?;
    Some(EvalRunStart {
        resource_id: card.resource_id.clone(),
        head: head.clone(),
        baseline: card.previous.as_ref().map(|(revision, _)| revision.clone()),
        harnesses: harnesses.to_vec(),
        uplift: card.summary.uplift.is_none(),
        trials: DEFAULT_TRIALS,
        trigger: EvalTrigger::Manual,
        cases: Vec::new(),
        subject: RunSubject::Head,
    })
}

/// The check due for `card`, if any.
///
/// An update held for testing (before update) comes first, then a saved head nothing has tested
/// (on save). Each runs only the tests its baseline passed every time, or every test when there
/// are none yet.
#[must_use]
pub fn due_check(card: &EvalSkillCard, harnesses: &[HarnessId]) -> Option<DueCheck> {
    let (head, _) = card.head.as_ref()?;
    if card.case_count == 0 {
        return None;
    }
    let start = |subject, trigger, cases: &[CaseId], baseline: Option<RevisionId>| EvalRunStart {
        resource_id: card.resource_id.clone(),
        head: head.clone(),
        baseline,
        harnesses: harnesses.to_vec(),
        uplift: false,
        trials: DEFAULT_TRIALS,
        trigger,
        cases: cases.to_vec(),
        subject,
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
    suite_digest: &SuiteDigest,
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
        runs: report.harness_runs(harnesses, subject, Some(baseline), suite_digest),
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
        LatestEvalArm, Transcript,
    };
    use crate::eval_run::TrialRecord;
    use crate::eval_statistics::Confirmation;
    use crate::eval_summary::CaseSummary;
    use domain::eval_result::{CaseCounts, TrialMetrics, TrialOutcome};
    use domain::eval_run::EvalRunId;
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
                    model: "haiku".to_owned(),
                    harness_version: "2.1.330".to_owned(),
                    transcript: Vec::new(),
                    events: Vec::new(),
                })
            })
            .collect();
        EvalRunReport {
            trials,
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
                run_check(
                    &report(arms),
                    &stored,
                    &HARNESSES,
                    &digest(),
                    DEFAULT_TRIALS
                ),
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
                    finished_at_ms: run.finished_at_ms,
                    arm: arm.clone(),
                })
            })
            .collect();
        build_overview(&[skill], &arms, &BTreeMap::new(), &BTreeMap::new())
    }

    fn passing_run(revision_id: &RevisionId) -> EvalRunRecord {
        EvalRunRecord {
            run_id: EvalRunId::try_new("run").unwrap_or_else(|error| panic!("{error}")),
            resource_id: resource(),
            started_at_ms: 1,
            finished_at_ms: 2,
            trigger: EvalTrigger::Manual,
            started_by: None,
            status: EvalRunStatus::Done,
            arms: vec![EvalArmRecord {
                arm: Arm::Revision(revision_id.clone()),
                harness: HarnessId::ClaudeCode,
                model: "haiku".to_owned(),
                harness_version: "2.1.330".to_owned(),
                suite_digest: digest(),
                trials: (1..=3)
                    .map(|trial_no| EvalTrialRecord {
                        case_id: case_id("asks"),
                        trial_no,
                        outcome: TrialOutcome::Pass,
                        metrics: TrialMetrics::default(),
                        transcript: Transcript::NotKept,
                        steps: Vec::new(),
                    })
                    .collect(),
            }],
        }
    }

    #[test]
    fn checks_fall_due_once_their_version_needs_testing() {
        let (old, new) = (revision('a'), revision('b'));
        let mut card = overview(&[passing_run(&old)]).skills.remove(0);
        card.case_count = 2;
        assert_eq!(due_check(&card, &HARNESSES), None, "checks are off");

        card.checks.on_save = CheckSwitch::On;
        let due = due_check(&card, &HARNESSES).unwrap_or_else(|| panic!("a saved head is due"));
        assert_eq!(due.start.trigger, EvalTrigger::OnSave);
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
            manual_run(&card, &HARNESSES),
            Some(EvalRunStart {
                resource_id: resource(),
                head: new,
                baseline: Some(old),
                harnesses: HARNESSES.to_vec(),
                uplift: true,
                trials: DEFAULT_TRIALS,
                trigger: EvalTrigger::Manual,
                cases: Vec::new(),
                subject: RunSubject::Head,
            })
        );
        let mut known = card.clone();
        known.summary.uplift = Some(crate::eval_scoring::Uplift::NewAbility);
        assert_eq!(
            manual_run(&known, &HARNESSES).map(|start| start.uplift),
            Some(false)
        );
        let mut headless = card;
        headless.head = None;
        assert_eq!(manual_run(&headless, &HARNESSES), None);
    }
}
