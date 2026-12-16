use super::*;
use crate::eval_checks::manual_run;
use crate::eval_overview::{LoadedHead, build_overview};
use crate::eval_records::{
    EvalArmRecord, EvalChecks, EvalSkill, EvalVersion, LatestEvalResults, Transcript,
};
use crate::eval_run::RunDepth;
use domain::eval_result::TrialMetrics;
use domain::eval_run::EvalRunId;
use domain::eval_suite::{
    CaseKind, CaseSplit, EvalSuite, SuiteDigest, TrialKind, TriggerExpectation,
};
use domain::identifiers::{ResourceId, RevisionId};
use std::num::NonZeroU32;

const VERSION: &str = "2.1.330";

fn revision(letter: char) -> RevisionId {
    RevisionId::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
        .unwrap_or_else(|error| panic!("{error:?}: valid"))
}

fn delivered(letter: char) -> DeliveredDigest {
    DeliveredDigest::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
        .unwrap_or_else(|error| panic!("{error:?}: valid"))
}

fn case_id(id: &str) -> CaseId {
    CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid"))
}

fn resource() -> ResourceId {
    ResourceId::try_new("commit-message").unwrap_or_else(|error| panic!("{error}"))
}

fn suite(writes: &str) -> EvalSuite {
    let case = |id: &str, prompt: &str, kind| EvalCase {
        id: case_id(id),
        prompt: prompt.to_owned(),
        kind,
        fixtures: Vec::new(),
        stand_ins: Vec::new(),
        split: CaseSplit::Tuning,
    };
    EvalSuite::new(
        vec![
            case(
                "asks",
                "Write a commit message",
                CaseKind::Trigger {
                    expect: TriggerExpectation::ShouldLoad,
                },
            ),
            case(
                "writes",
                writes,
                CaseKind::Task {
                    graders: Vec::new(),
                },
            ),
        ],
        ModelPins::default(),
    )
    .unwrap_or_else(|error| panic!("{error:?}: valid"))
}

fn context(version: &str) -> RunContext {
    RunContext {
        efforts: BTreeMap::new(),
        harnesses: vec![(HarnessId::ClaudeCode, Some(version.to_owned()))],
        models: BTreeMap::from([(HarnessId::ClaudeCode, "sonnet".to_owned())]),
        judge_model: Some("haiku".to_owned()),
    }
}

#[derive(Clone)]
struct Stored<'a> {
    run: &'a str,
    finished_at_ms: i64,
    arm: Arm,
    delivered: DeliveredDigest,
    version: &'a str,
    ran_on: &'a str,
    suite: &'a EvalSuite,
    cases: &'a [&'a str],
    trials: u32,
}

impl Stored<'_> {
    fn arm(&self) -> LatestEvalArm {
        LatestEvalArm {
            resource_id: resource(),
            run_id: EvalRunId::try_new(self.run).unwrap_or_else(|error| panic!("{error}")),
            started_by: None,
            started_at_ms: self.finished_at_ms - 1,
            finished_at_ms: self.finished_at_ms,
            arm: EvalArmRecord {
                asked_effort: None,
                arm: self.arm.clone(),
                harness: HarnessId::ClaudeCode,
                model: self.ran_on.to_owned(),
                asked_model: Some("sonnet".to_owned()),
                harness_version: self.version.to_owned(),
                suite_digest: SuiteDigest::try_new(format!("sha256:{}", "d".repeat(64)))
                    .unwrap_or_else(|error| panic!("{error:?}: valid")),
                delivered_digest: self.delivered.clone(),
                trials: self
                    .cases
                    .iter()
                    .flat_map(|case| {
                        let case = self
                            .suite
                            .case(&case_id(case))
                            .unwrap_or_else(|| panic!("{case} is in the suite"));
                        (1..=self.trials).map(move |trial_no| EvalTrialRecord {
                            effort: None,
                            case_id: case.id.clone(),
                            kind: TrialKind::of(case),
                            trial_no,
                            outcome: TrialOutcome::Pass,
                            metrics: TrialMetrics::default(),
                            transcript: Transcript::NotKept,
                            steps: Vec::new(),
                            case_digest: case.digest(),
                            model: Some(self.ran_on.to_owned()),
                            judge_model: None,
                        })
                    })
                    .collect(),
            },
        }
    }
}

fn first_run(
    previous: &RevisionId,
    delivered: DeliveredDigest,
    suite: &EvalSuite,
    version: &str,
) -> Vec<LatestEvalArm> {
    vec![
        Stored {
            run: "run-1",
            finished_at_ms: 10,
            arm: Arm::Revision(previous.clone()),
            delivered,
            version,
            ran_on: "claude-sonnet-4-5",
            suite,
            cases: &["asks", "writes"],
            trials: 3,
        }
        .arm(),
        Stored {
            run: "run-1",
            finished_at_ms: 10,
            arm: Arm::NoSkill,
            delivered: DeliveredDigest::nothing(),
            version,
            ran_on: "claude-sonnet-4-5",
            suite,
            cases: &["writes"],
            trials: 3,
        }
        .arm(),
    ]
}

struct Skill<'a> {
    head_delivers: DeliveredDigest,
    head_suite: &'a EvalSuite,
    previous_delivers: DeliveredDigest,
    previous_suite: &'a EvalSuite,
}

impl Skill<'_> {
    fn card(&self, stored: Vec<LatestEvalArm>, context: &RunContext) -> EvalSkillCard {
        let skill = EvalSkill {
            resource_id: resource(),
            name: "commit-message".to_owned(),
            has_suite: true,
            ran: true,
            checks: EvalChecks::default(),
            update_waiting: None,
            from_source: false,
            versions: vec![
                EvalVersion {
                    revision_id: revision('b'),
                    number: 2,
                },
                EvalVersion {
                    revision_id: revision('a'),
                    number: 1,
                },
            ],
        };
        let loaded = |suite: &EvalSuite, delivered: &DeliveredDigest| {
            Ok(LoadedHead {
                suite: Some(suite.clone()),
                delivered: Some(delivered.clone()),
                ..LoadedHead::default()
            })
        };
        build_overview(
            &[skill],
            &LatestEvalResults {
                arms: stored,
                runs: Vec::new(),
                running: Vec::new(),
            },
            &BTreeMap::from([(resource(), loaded(self.head_suite, &self.head_delivers))]),
            &BTreeMap::from([(
                revision('a'),
                loaded(self.previous_suite, &self.previous_delivers),
            )]),
            &BTreeMap::new(),
            context,
        )
        .skills
        .remove(0)
    }
}

fn next_run(card: &EvalSkillCard) -> (Option<RevisionId>, Vec<(Arm, String, u32)>) {
    // Three per case, as the stored runs above ran.
    let depth = RunDepth::Trials(NonZeroU32::new(3).unwrap_or(NonZeroU32::MIN));
    let start = manual_run(card, &[HarnessId::ClaudeCode], depth)
        .unwrap_or_else(|| panic!("the skill has a head"));
    let cells = cells_to_run(card, &start)
        .into_iter()
        .map(|cell| (cell.arm, cell.case_id.as_str().to_owned(), cell.trial_no))
        .collect();
    (start.baseline, cells)
}

fn cells(arm: &Arm, case: &str, trials: std::ops::RangeInclusive<u32>) -> Vec<(Arm, String, u32)> {
    trials
        .map(|trial_no| (arm.clone(), case.to_owned(), trial_no))
        .collect()
}

#[test]
fn an_eval_only_save_runs_no_baseline_and_is_up_to_date() {
    let suite = suite("Write the commit message");
    let skill = Skill {
        head_delivers: delivered('e'),
        head_suite: &suite,
        previous_delivers: delivered('e'),
        previous_suite: &suite,
    };
    let card = skill.card(
        first_run(&revision('a'), delivered('e'), &suite, VERSION),
        &context(VERSION),
    );
    assert!(card.delivers_as_baseline());
    assert!(card.summary.baseline_score.is_none(), "nothing is compared");
    assert_eq!(next_run(&card), (None, Vec::new()));
    assert!(card.stale.is_empty());
}

#[test]
fn a_new_skill_md_runs_only_the_head() {
    let suite = suite("Write the commit message");
    let skill = Skill {
        head_delivers: delivered('f'),
        head_suite: &suite,
        previous_delivers: delivered('e'),
        previous_suite: &suite,
    };
    let card = skill.card(
        first_run(&revision('a'), delivered('e'), &suite, VERSION),
        &context(VERSION),
    );
    let head = Arm::Revision(revision('b'));
    let (baseline, to_run) = next_run(&card);
    assert_eq!(
        baseline,
        Some(revision('a')),
        "the versions differ: compared"
    );
    let mut expected = cells(&head, "asks", 1..=3);
    expected.extend(cells(&head, "writes", 1..=3));
    assert_eq!(to_run, expected);
}

#[test]
fn a_second_identical_run_is_up_to_date_and_an_edit_runs_only_that_case() {
    let edited = suite("Write the commit message for changes.patch");
    let suite = suite("Write the commit message");
    let mut stored = first_run(&revision('a'), delivered('e'), &suite, VERSION);
    stored.push(
        Stored {
            run: "run-2",
            finished_at_ms: 20,
            arm: Arm::Revision(revision('b')),
            delivered: delivered('f'),
            version: VERSION,
            ran_on: "claude-sonnet-4-5",
            suite: &suite,
            cases: &["asks", "writes"],
            trials: 3,
        }
        .arm(),
    );
    let ran = Skill {
        head_delivers: delivered('f'),
        head_suite: &suite,
        previous_delivers: delivered('e'),
        previous_suite: &suite,
    };
    assert_eq!(
        next_run(&ran.card(stored.clone(), &context(VERSION))).1,
        Vec::new()
    );

    let card = Skill {
        head_suite: &edited,
        ..ran
    }
    .card(stored, &context(VERSION));
    assert_eq!(card.changed_cases, vec![case_id("writes")]);
    let mut expected = cells(&Arm::Revision(revision('a')), "writes", 1..=3);
    expected.extend(cells(&Arm::Revision(revision('b')), "writes", 1..=3));
    expected.extend(cells(&Arm::NoSkill, "writes", 1..=3));
    assert_eq!(next_run(&card).1, expected, "only the edited case runs");
}

#[test]
fn a_cell_runs_only_the_trials_it_is_missing() {
    let suite = suite("Write the commit message");
    let stored = vec![
        Stored {
            run: "run-1",
            finished_at_ms: 10,
            arm: Arm::Revision(revision('b')),
            delivered: delivered('f'),
            version: VERSION,
            ran_on: "claude-sonnet-4-5",
            suite: &suite,
            cases: &["asks", "writes"],
            trials: 2,
        }
        .arm(),
    ];
    let card = Skill {
        head_delivers: delivered('f'),
        head_suite: &suite,
        previous_delivers: delivered('f'),
        previous_suite: &suite,
    }
    .card(stored, &context(VERSION));
    let head = Arm::Revision(revision('b'));
    let mut expected = cells(&head, "asks", 3..=3);
    expected.extend(cells(&head, "writes", 3..=3));
    expected.extend(cells(&Arm::NoSkill, "writes", 1..=3));
    assert_eq!(next_run(&card), (None, expected));
}

#[test]
fn a_new_harness_version_is_stale_and_runs_again() {
    let suite = suite("Write the commit message");
    let card = Skill {
        head_delivers: delivered('e'),
        head_suite: &suite,
        previous_delivers: delivered('e'),
        previous_suite: &suite,
    }
    .card(
        first_run(&revision('a'), delivered('e'), &suite, "2.1.329"),
        &context("2.1.331"),
    );
    assert_eq!(
        card.stale,
        vec![crate::eval_overview::StaleResult {
            harness: HarnessId::ClaudeCode,
            ran: RunOn {
                effort: None,
                harness_version: "2.1.329".to_owned(),
                model: Some("sonnet".to_owned()),
            },
            now: RunOn {
                effort: None,
                harness_version: "2.1.331".to_owned(),
                model: Some("sonnet".to_owned()),
            },
        }]
    );
    let head = Arm::Revision(revision('b'));
    let mut expected = cells(&head, "asks", 1..=3);
    expected.extend(cells(&head, "writes", 1..=3));
    assert_eq!(next_run(&card), (None, expected), "the uplift stays known");
}

#[test]
fn a_new_effort_is_stale_and_runs_again() {
    let suite = suite("Write the commit message");
    let mut context = context(VERSION);
    let high = domain::eval_suite::EvalEffort::new("high")
        .unwrap_or_else(|error| panic!("{error:?}: valid"));
    context.efforts.insert(HarnessId::ClaudeCode, high.clone());
    let card = Skill {
        head_delivers: delivered('e'),
        head_suite: &suite,
        previous_delivers: delivered('e'),
        previous_suite: &suite,
    }
    .card(
        first_run(&revision('a'), delivered('e'), &suite, VERSION),
        &context,
    );
    assert_eq!(
        card.stale,
        vec![crate::eval_overview::StaleResult {
            harness: HarnessId::ClaudeCode,
            ran: RunOn {
                harness_version: VERSION.to_owned(),
                model: Some("sonnet".to_owned()),
                effort: None,
            },
            now: RunOn {
                harness_version: VERSION.to_owned(),
                model: Some("sonnet".to_owned()),
                effort: Some(high),
            },
        }]
    );
    let head = Arm::Revision(revision('b'));
    let mut expected = cells(&head, "asks", 1..=3);
    expected.extend(cells(&head, "writes", 1..=3));
    assert_eq!(next_run(&card), (None, expected));
}

#[test]
fn trials_on_a_model_the_alias_moved_from_are_not_reused() {
    let suite = suite("Write the commit message");
    let older = Stored {
        run: "run-1",
        finished_at_ms: 10,
        arm: Arm::Revision(revision('b')),
        delivered: delivered('f'),
        version: VERSION,
        ran_on: "claude-sonnet-4-5",
        suite: &suite,
        cases: &["asks"],
        trials: 3,
    };
    let newer = Stored {
        run: "run-2",
        finished_at_ms: 20,
        ran_on: "claude-sonnet-4-6",
        cases: &["writes"],
        ..older.clone()
    };
    let on = context(VERSION).run_on(&ModelPins::default());
    let cases: Vec<&EvalCase> = suite.cases().iter().collect();
    let (older, newer) = (older.arm(), newer.arm());
    let reusable = Reusable::index(&[&older, &newer], &on, Some("haiku"), &cases);
    let head = Arm::Revision(revision('b'));
    let planned: Vec<EvalCell> = ["asks", "writes"]
        .into_iter()
        .map(|case| EvalCell {
            arm: head.clone(),
            harness: HarnessId::ClaudeCode,
            case_id: case_id(case),
            trial_no: 1,
        })
        .collect();
    let split = split(planned, &[(head, delivered('f'))], &reusable);
    assert_eq!(
        split
            .to_run
            .iter()
            .map(|cell| cell.case_id.as_str())
            .collect::<Vec<_>>(),
        ["asks"]
    );
    assert_eq!(
        split
            .reused
            .iter()
            .map(|(cell, trial)| (cell.trial_no, trial.ran_on.as_str()))
            .collect::<Vec<_>>(),
        [
            (1, "claude-sonnet-4-6"),
            (2, "claude-sonnet-4-6"),
            (3, "claude-sonnet-4-6")
        ],
        "every stored trial of the cell counts, as the page shows them"
    );
}

/// A run that reused `cells` for the skill at `current`, started at 20, with no trials of its
/// own unless `ran` is given.
fn reusing_run(cells: Vec<EvalCell>, ran: Vec<EvalArmRecord>) -> EvalRunRecord {
    EvalRunRecord {
        run_id: EvalRunId::try_new("run-2").unwrap_or_else(|error| panic!("{error}")),
        resource_id: resource(),
        started_at_ms: 20,
        finished_at_ms: 30,
        trigger: domain::eval_run::EvalTrigger::Manual,
        started_by: None,
        status: domain::eval_run::EvalRunStatus::Done,
        arms: ran,
        reused: cells,
    }
}

fn reused_cell(arm: &Arm, case: &str, trial_no: u32) -> EvalCell {
    EvalCell {
        arm: arm.clone(),
        harness: HarnessId::ClaudeCode,
        case_id: case_id(case),
        trial_no,
    }
}

/// A run's reused cells come back as the trials the earlier run stored for them, under the
/// digest the arm delivers, and each names the run it came from.
#[test]
fn reused_trials_are_put_back_from_the_run_that_stored_them() {
    let suite = suite("Write it");
    let current = Arm::Revision(revision('b'));
    let stored = vec![
        Stored {
            run: "run-1",
            finished_at_ms: 10,
            arm: current.clone(),
            delivered: delivered('e'),
            version: VERSION,
            ran_on: "claude-sonnet-4-5",
            suite: &suite,
            cases: &["asks", "writes"],
            trials: 2,
        }
        .arm(),
    ];
    let cells = vec![
        reused_cell(&current, "writes", 2),
        reused_cell(&current, "asks", 1),
    ];
    let delivered = BTreeMap::from([(current.clone(), Some(delivered('e')))]);

    let (record, from) =
        with_reused_trials(reusing_run(cells.clone(), Vec::new()), &stored, &delivered);

    assert_eq!(record.reused, cells);
    let [arm] = record.arms.as_slice() else {
        panic!("one arm: {:?}", record.arms);
    };
    assert_eq!(arm.arm, current);
    assert_eq!(
        arm.trials
            .iter()
            .map(|trial| (trial.case_id.as_str(), trial.trial_no))
            .collect::<Vec<_>>(),
        [("asks", 1), ("writes", 2)],
        "sorted by case and trial"
    );
    let run_1 = EvalRunId::try_new("run-1").unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        from,
        BTreeMap::from([(cells[0].clone(), run_1.clone()), (cells[1].clone(), run_1)])
    );
}

/// A stored trial is reused only from what this run ran on and from before it started, under
/// the digest the arm delivers; a cell with nothing matching is left out.
#[test]
fn a_reused_cell_without_a_matching_stored_trial_is_left_out() {
    let suite = suite("Write it");
    let current = Arm::Revision(revision('b'));
    let unknown = Arm::Revision(revision('c'));
    let stored_on = |run, finished_at_ms, version, digest| {
        Stored {
            run,
            finished_at_ms,
            arm: current.clone(),
            delivered: digest,
            version,
            ran_on: "claude-sonnet-4-5",
            suite: &suite,
            cases: &["asks"],
            trials: 1,
        }
        .arm()
    };
    let stored = vec![
        // Another harness version than this run's own arm ran on.
        stored_on("older-version", 10, "2.0.0", delivered('e')),
        // Started after this run.
        stored_on("later", 40, VERSION, delivered('e')),
        // Another delivered digest.
        stored_on("other-digest", 10, VERSION, delivered('f')),
    ];
    let own = Stored {
        run: "run-2",
        finished_at_ms: 30,
        arm: Arm::NoSkill,
        delivered: DeliveredDigest::nothing(),
        version: VERSION,
        ran_on: "claude-sonnet-4-5",
        suite: &suite,
        cases: &["asks"],
        trials: 1,
    }
    .arm()
    .arm;
    let cells = vec![
        reused_cell(&current, "asks", 1),
        reused_cell(&unknown, "asks", 1),
    ];
    let delivered = BTreeMap::from([(current.clone(), Some(delivered('e'))), (unknown, None)]);

    let (record, from) =
        with_reused_trials(reusing_run(cells, vec![own.clone()]), &stored, &delivered);

    assert_eq!(record.reused, []);
    assert_eq!(record.arms, [own]);
    assert_eq!(from, BTreeMap::new());
}
