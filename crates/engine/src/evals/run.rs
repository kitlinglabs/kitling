//! A run's plan and its report: which trials run, which cases get confirm trials, and what the
//! finished trials count to (docs/evals-plan.md, Runner and Statistics).
//!
//! The runtime runs the planned trials one at a time and fills an [`EvalRunReport`]; everything
//! decided from the plan or the report is here, so it is tested without a harness.

use std::collections::BTreeMap;

use domain::eval_result::{Arm, CaseCounts, EvalResultV1, Provenance, TrialMetrics, TrialOutcome};
use domain::eval_suite::{CaseId, EvalCase, SuiteDigest};
use domain::harness::HarnessId;

use crate::eval_statistics::{CaseChange, ComparisonKey, classify_case};
use crate::eval_summary::{ArmCounts, HarnessRun};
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
    pub model: String,
    pub harness_version: String,
    pub transcript: Vec<u8>,
    pub events: Vec<TrialEvent>,
}

/// What a run produced.
#[derive(Clone, Debug, Default)]
pub struct EvalRunReport {
    pub trials: Vec<TrialRecord>,
    pub cancelled: bool,
}

impl EvalRunReport {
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
                    model: trial.model.clone(),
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
            counts
                .cases
                .entry(trial.case_id.clone())
                .or_default()
                .record(&trial.outcome);
            counts.input_tokens += trial.metrics.input_tokens.unwrap_or(0);
            counts.output_tokens += trial.metrics.output_tokens.unwrap_or(0);
        }
        (!counts.cases.is_empty()).then_some(counts)
    }

    /// The run as the summary reads it: per harness, in `harnesses`' order, `current` against
    /// `baseline` and the run without the skill. Both arms ran in this run under the same key:
    /// the harness's first trial's model and version, and `suite_digest`.
    #[must_use]
    pub fn harness_runs(
        &self,
        harnesses: &[HarnessId],
        current: &Arm,
        baseline: Option<&Arm>,
        suite_digest: &SuiteDigest,
    ) -> Vec<HarnessRun> {
        harnesses
            .iter()
            .filter_map(|&harness| {
                let first = self.trials.iter().find(|trial| trial.harness == harness)?;
                let key = ComparisonKey {
                    harness,
                    model: first.model.clone(),
                    harness_version: first.harness_version.clone(),
                    suite_digest: suite_digest.clone(),
                };
                Some(HarnessRun {
                    current: self.arm_counts(current, harness)?,
                    baseline: baseline
                        .and_then(|baseline| self.arm_counts(baseline, harness))
                        .map(|counts| (key.clone(), counts)),
                    without_skill: self.arm_counts(&Arm::NoSkill, harness),
                    key,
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

/// The trials numbered `first..=last` of every case in every arm on `harnesses` harnesses.
///
/// They run harness by harness, so the run strip reads one harness at a time. A trigger case
/// never runs without the skill: nothing can load there, so it says nothing.
#[must_use]
pub fn plan<'a>(
    harnesses: usize,
    arms: &[Arm],
    cases: &[&'a EvalCase],
    first: u32,
    last: u32,
) -> Vec<PlannedTrial<'a>> {
    let mut planned = Vec::new();
    for harness in 0..harnesses {
        for case in cases {
            for trial_no in first..=last {
                for (index, arm) in arms.iter().enumerate() {
                    if *arm == Arm::NoSkill && case.trigger().is_some() {
                        continue;
                    }
                    planned.push(PlannedTrial {
                        harness,
                        arm: index,
                        case,
                        trial_no,
                    });
                }
            }
        }
    }
    planned
}

/// The cases whose counts moved between the two compared versions ([`compared_arms`]) on any
/// of `harnesses` without a certain answer: they get confirm trials.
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
    cases
        .iter()
        .copied()
        .filter(|case| {
            harnesses.iter().any(|&harness| {
                let get = |arm: &Arm| {
                    counts
                        .get(&(arm.clone(), harness, case.id.clone()))
                        .copied()
                        .unwrap_or_default()
                };
                matches!(
                    classify_case(get(old), get(new), initial_trials),
                    CaseChange::ChangedNotCertain { .. }
                )
            })
        })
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
            model: "haiku".to_owned(),
            harness_version: "2.1.330".to_owned(),
            transcript: Vec::new(),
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
    fn a_plan_runs_harness_by_harness_and_never_a_trigger_case_without_the_skill() {
        let (asks, writes) = (trigger("asks"), task("writes"));
        let arms = [revision('a'), Arm::NoSkill];
        let planned: Vec<(usize, usize, &str, u32)> = plan(2, &arms, &[&asks, &writes], 2, 3)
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
        let mut expected = Vec::new();
        for harness in 0..2 {
            expected.extend([
                (harness, 0, "asks", 2),
                (harness, 0, "asks", 3),
                (harness, 0, "writes", 2),
                (harness, 1, "writes", 2),
                (harness, 0, "writes", 3),
                (harness, 1, "writes", 3),
            ]);
        }
        assert_eq!(planned, expected);
    }

    #[test]
    fn only_cases_that_moved_without_a_certain_answer_get_confirm_trials() {
        let (old, new) = (revision('a'), revision('b'));
        let cases = [task("same"), task("moved"), task("gone")];
        let mut report = EvalRunReport::default();
        report.trials.extend(trials(&old, "same", 3, 0));
        report.trials.extend(trials(&new, "same", 3, 0));
        report.trials.extend(trials(&old, "moved", 3, 0));
        report.trials.extend(trials(&new, "moved", 1, 2));
        report.trials.extend(trials(&Arm::NoSkill, "gone", 0, 3));
        let refs: Vec<&EvalCase> = cases.iter().collect();
        let harnesses = [HarnessId::ClaudeCode];
        let changed = |arms: &[Arm]| -> Vec<&str> {
            changed_cases(&refs, arms, &harnesses, &report, 3)
                .into_iter()
                .map(|case| case.id.as_str())
                .collect()
        };
        assert_eq!(changed(&[old, new.clone(), Arm::NoSkill]), ["moved"]);
        assert_eq!(
            changed(&[new, Arm::NoSkill]),
            Vec::<&str>::new(),
            "one version compares with nothing"
        );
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
        let runs = report.harness_runs(
            &[HarnessId::Codex, HarnessId::ClaudeCode],
            &new,
            Some(&old),
            &digest(),
        );
        assert_eq!(runs.len(), 1, "Codex ran nothing");
        let run = &runs[0];
        assert_eq!(
            (run.key.harness, run.key.model.as_str()),
            (HarnessId::ClaudeCode, "haiku")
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
}
