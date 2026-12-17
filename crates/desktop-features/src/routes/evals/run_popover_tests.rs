//! The Run popover's choices, copy and run, pinned once.

use std::collections::BTreeMap;

use domain::eval_result::{Arm, TrialMetrics, TrialOutcome};
use domain::eval_run::EvalRunId;
use domain::eval_suite::{
    CaseKind, CaseSplit, DeliveredDigest, EvalCase, EvalEffort, Grader, ModelChoice, SuiteDigest,
    TrialKind, TriggerExpectation,
};
use domain::harness::HarnessId;
use engine::eval_checks::StoredResults;
use engine::eval_estimate::{CaseShape, TrialStats, TrialStatsRow, TrialSums};
use engine::eval_overview::EvalSkillCard;
use engine::eval_records::{EvalArmRecord, EvalTrialRecord, LatestEvalArm, Transcript};
use engine::eval_reuse::Reusable;
use engine::eval_run::{ModelRefusal, RunDepth};
use engine::eval_statistics::{CaseChange, RunOn};
use gpui::SharedString;

use super::eval_setup::ModelPick;
use super::evals_presenters::tests::{card, case, case_id, setup, summary};
use super::model_picker::ModelValue;
use super::run_popover::{
    CaseChoice, Depth, PopoverAction, QueueAhead, RunChoices, model_refused, run_popover, stale,
};

const VERSION: &str = "2.1.330";

fn delivered() -> DeliveredDigest {
    DeliveredDigest::try_new(format!("sha256:{}", "e".repeat(64)))
        .unwrap_or_else(|error| panic!("{error:?}"))
}

fn eval_case(id: &str, kind: CaseKind) -> EvalCase {
    EvalCase {
        id: case_id(id),
        prompt: format!("prompt of {id}"),
        kind,
        fixtures: Vec::new(),
        stand_ins: Vec::new(),
        split: CaseSplit::Tuning,
    }
}

fn stored_card(cases: &[EvalCase], trials: u32, judged_on: &str, judge: &str) -> EvalSkillCard {
    let mut card = card(summary(Some(90), None, Vec::new()), false);
    card.cases = cases.iter().map(CaseShape::of).collect();
    card.delivered = Some(delivered());
    let on = BTreeMap::from([(
        HarnessId::ClaudeCode,
        RunOn {
            effort: None,
            harness_version: VERSION.to_owned(),
            model: Some("sonnet".to_owned()),
        },
    )]);
    let stored = LatestEvalArm {
        resource_id: card.resource_id.clone(),
        run_id: EvalRunId::try_new("earlier").unwrap_or_else(|error| panic!("{error:?}")),
        started_by: None,
        started_at_ms: 1,
        finished_at_ms: 2,
        arm: EvalArmRecord {
            asked_effort: None,
            arm: Arm::Revision(card.head.clone().unwrap_or_else(|| panic!("a head")).0),
            harness: HarnessId::ClaudeCode,
            model: "sonnet".to_owned(),
            asked_model: Some("sonnet".to_owned()),
            harness_version: VERSION.to_owned(),
            suite_digest: SuiteDigest::try_new(format!("sha256:{}", "d".repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}")),
            delivered_digest: delivered(),
            trials: cases
                .iter()
                .flat_map(|case| {
                    (1..=trials).map(move |trial_no| EvalTrialRecord {
                        effort: None,
                        case_id: case.id.clone(),
                        kind: TrialKind::of(case),
                        trial_no,
                        outcome: TrialOutcome::Pass,
                        metrics: TrialMetrics::default(),
                        transcript: Transcript::NotKept,
                        steps: Vec::new(),
                        case_digest: case.digest(),
                        model: Some("sonnet".to_owned()),
                        judge_model: case.is_model_judged().then(|| judged_on.to_owned()),
                    })
                })
                .collect(),
        },
    };
    let refs: Vec<&EvalCase> = cases.iter().collect();
    card.reusable = Reusable::index(&[&stored], &on, Some(judge), &refs);
    card.run_on = on;
    card
}

fn should_load(id: &str) -> EvalCase {
    eval_case(
        id,
        CaseKind::Trigger {
            expect: TriggerExpectation::ShouldLoad,
        },
    )
}

fn strings(lines: &[SharedString]) -> Vec<&str> {
    lines.iter().map(AsRef::as_ref).collect()
}

#[test]
fn the_popover_opens_on_what_suits_the_skill() {
    let offered = [HarnessId::ClaudeCode, HarnessId::Codex];
    let mut first = card(summary(None, None, Vec::new()), false);
    first.ran_at_ms = None;
    first.history.clear();
    let opening = RunChoices::opening(&first, &offered);
    assert_eq!(opening.depth, Depth::QuickCheck, "a first result");
    assert_eq!(opening.cases, CaseChoice::All);
    assert!(opening.harnesses.iter().all(|choice| choice.ticked));
    let mut tested = card(summary(Some(86), None, Vec::new()), true);
    tested.models.pin(HarnessId::ClaudeCode, "sonnet");
    let opening = RunChoices::opening(&tested, &offered);
    assert_eq!(opening.depth, Depth::Standard);
    assert_eq!(
        opening
            .harnesses
            .iter()
            .map(|choice| (choice.harness, choice.ticked))
            .collect::<Vec<_>>(),
        [(HarnessId::ClaudeCode, true), (HarnessId::Codex, false)],
        "the eval's own harness"
    );
}

#[test]
fn the_popover_reads_its_rows_and_runs_what_they_say() {
    let models = setup(&[
        (HarnessId::ClaudeCode, "sonnet"),
        (HarnessId::Codex, "gpt-5"),
    ]);
    let offered: Vec<HarnessId> = models.harnesses();
    let mut tested = card(summary(Some(86), None, Vec::new()), true);
    tested.models.pin(HarnessId::ClaudeCode, "sonnet");
    let choices = RunChoices::opening(&tested, &offered);
    let popover = run_popover(&tested, &choices, &models, &TrialStats::default(), None);
    assert_eq!(popover.title.as_ref(), "Run eval on v6");
    assert_eq!(
        popover
            .depths
            .iter()
            .map(|option| (option.label.as_ref(), option.selected))
            .collect::<Vec<_>>(),
        [
            ("Quick run (1 per case)", false),
            ("Full eval (2 to 3 per case)", true)
        ]
    );
    assert_eq!(
        popover
            .cases
            .iter()
            .map(|option| option.label.as_ref())
            .collect::<Vec<_>>(),
        ["All 2"],
        "no case failed or changed: those options aren't offered"
    );
    assert_eq!(
        popover
            .harnesses
            .iter()
            .map(|row| {
                (
                    row.name.as_ref(),
                    row.picker
                        .as_ref()
                        .map(|picker| (picker.label.as_ref(), picker.source)),
                )
            })
            .collect::<Vec<_>>(),
        [
            ("Claude Code", Some(("sonnet", Some("the eval's model")))),
            ("Codex", None)
        ],
        "an unticked harness shows no model picker"
    );
    assert_eq!(popover.compare.as_deref(), Some("v5"));
    assert_eq!(
        popover.estimate.as_deref(),
        Some("First run: rough estimate, about 25–35 min, about 360k–540k tokens")
    );
    assert_eq!(
        strings(&popover.details),
        [
            "Standard in Claude Code. A quick check takes about 4–6 min.",
            "Then up to 36 more where results disagree.",
            "If Claude Code hits its usage limit, the run pauses until it resets.",
        ],
        "up to 35 minutes is over 30: the quick check's time is offered"
    );
    assert_eq!(
        popover.action,
        PopoverAction::Run {
            label: "Run 12 trials".into(),
            enabled: true
        },
        "v6 and v5 twice, the tasks without the skill twice"
    );
}

/// A quick check of the failed cases runs those alone on the head; with no harness ticked,
/// the run can't start and says why.
#[test]
fn the_popover_runs_only_the_cases_chosen_and_needs_a_harness() {
    let models = setup(&[
        (HarnessId::ClaudeCode, "sonnet"),
        (HarnessId::Codex, "gpt-5"),
    ]);
    let offered: Vec<HarnessId> = models.harnesses();
    let mut tested = card(summary(Some(86), None, Vec::new()), true);
    tested.models.pin(HarnessId::ClaudeCode, "sonnet");
    tested.failed_cases = vec![case_id("task-1")];
    tested.changed_cases = vec![case_id("task-0"), case_id("task-1")];
    let mut choices = RunChoices::opening(&tested, &offered);
    choices.depth = Depth::QuickCheck;
    choices.cases = CaseChoice::Failed;
    let popover = run_popover(&tested, &choices, &models, &TrialStats::default(), None);
    assert_eq!(
        popover
            .cases
            .iter()
            .map(|option| (option.label.as_ref(), option.selected))
            .collect::<Vec<_>>(),
        [
            ("All 2", false),
            ("1 that failed", true),
            ("2 changed since v5", false)
        ]
    );
    assert_eq!(popover.compare, None, "a quick check runs the head alone");
    let start = choices.start(&tested).unwrap_or_else(|| panic!("a start"));
    assert_eq!(start.depth, RunDepth::QuickCheck);
    assert_eq!(start.cases, [case_id("task-1")]);
    assert_eq!(start.harnesses, [HarnessId::ClaudeCode]);
    assert_eq!(start.baseline, None);
    assert_eq!(
        popover.action,
        PopoverAction::Run {
            label: "Run 1 trial".into(),
            enabled: true
        }
    );

    for choice in &mut choices.harnesses {
        choice.ticked = false;
    }
    let popover = run_popover(&tested, &choices, &models, &TrialStats::default(), None);
    assert_eq!(
        popover.action,
        PopoverAction::Run {
            label: "Run 0 trials".into(),
            enabled: false
        }
    );
    assert_eq!(
        strings(&popover.details),
        ["Choose an AI harness to run in."]
    );
}

#[test]
fn another_model_runs_once_and_says_so() {
    let models = setup(&[(HarnessId::ClaudeCode, "sonnet")]);
    let tested = card(summary(Some(86), None, Vec::new()), false);
    let stats = TrialStats {
        rows: vec![TrialStatsRow {
            resource_id: tested.resource_id.clone(),
            harness: HarnessId::ClaudeCode,
            model: "sonnet".to_owned(),
            kind: TrialKind::Task,
            sums: TrialSums {
                trials: 20,
                duration_ms: 20 * 60_000,
                token_trials: 20,
                tokens: 20 * 20_000,
            },
        }],
    };
    let mut choices = RunChoices::opening(&tested, &[HarnessId::ClaudeCode]);
    choices.harnesses[0].choice = Some(ModelChoice {
        model: Some("opus".to_owned()),
        effort: None,
    });
    let popover = run_popover(&tested, &choices, &models, &stats, None);
    assert_eq!(
        strings(&popover.notes),
        [
            "Runs once on opus. Compared only with runs on opus.",
            "No trials on opus yet: estimated from sonnet.",
        ]
    );
    let picker = popover.harnesses[0]
        .picker
        .as_ref()
        .unwrap_or_else(|| panic!("a ticked harness has a picker"));
    assert_eq!(
        (picker.label.as_ref(), picker.source),
        ("opus", None),
        "the picker shows the model this run is on"
    );
    assert_eq!(
        picker
            .catalog
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["sonnet", "opus"],
        "Set up evals' model and this run's are offered"
    );
    let start = choices.start(&tested).unwrap_or_else(|| panic!("a start"));
    assert_eq!(start.models.model_for(HarnessId::ClaudeCode), Some("opus"));
}

/// The model and effort go as one: changing only the effort pins the model the picker shows
/// too, so the harness doesn't fall back to its own model; going back to what the eval runs on
/// is no run-only choice at all.
#[test]
fn changing_only_the_effort_pins_the_model_shown() {
    let models = setup(&[(HarnessId::ClaudeCode, "sonnet")]);
    let mut tested = card(summary(Some(86), None, Vec::new()), false);
    tested.models.pin(HarnessId::ClaudeCode, "haiku");
    let mut choices = RunChoices::opening(&tested, &[HarnessId::ClaudeCode]);
    let shown = |choices: &RunChoices| {
        run_popover(&tested, choices, &models, &TrialStats::default(), None).harnesses[0]
            .picker
            .clone()
            .unwrap_or_else(|| panic!("a ticked harness has a picker"))
    };
    let eval_s = shown(&choices).value;
    assert_eq!(eval_s.pick, ModelPick::Chosen("haiku".to_owned()));
    let high = EvalEffort::new("high").unwrap_or_else(|error| panic!("{error}"));
    choices.choose(
        &tested,
        &models,
        HarnessId::ClaudeCode,
        &ModelValue {
            effort: Some(high.clone()),
            ..eval_s.clone()
        },
    );
    let start = choices.start(&tested).unwrap_or_else(|| panic!("a start"));
    assert_eq!(start.models.model_for(HarnessId::ClaudeCode), Some("haiku"));
    assert_eq!(start.models.effort_for(HarnessId::ClaudeCode), Some(&high));
    assert_eq!(shown(&choices).label.as_ref(), "haiku (High)");
    assert_eq!(
        strings(&run_popover(&tested, &choices, &models, &TrialStats::default(), None).notes)[0],
        "Runs once on haiku (High). Compared only with runs on haiku (High)."
    );
    choices.choose(&tested, &models, HarnessId::ClaudeCode, &eval_s);
    assert_eq!(choices.harnesses[0].choice, None, "the eval's own again");
}

#[test]
fn nothing_to_run_is_up_to_date_with_run_again() {
    let models = setup(&[(HarnessId::ClaudeCode, "sonnet")]);
    let cases = [should_load("asks"), should_load("loads")];
    let tested = stored_card(&cases, 2, "haiku", "haiku");
    let choices = RunChoices::opening(&tested, &[HarnessId::ClaudeCode]);
    assert_eq!(choices.depth, Depth::Standard);
    let popover = run_popover(&tested, &choices, &models, &TrialStats::default(), None);
    assert_eq!(
        popover.action,
        PopoverAction::UpToDate {
            line: "Up to date: every case ran on v6 in Claude Code 2.1.330.".into(),
            run_again: "Run again (4 trials)".into(),
        }
    );
    assert_eq!(popover.estimate, None);
    let again = RunChoices {
        stored: StoredResults::RunAgain,
        ..choices
    };
    assert_eq!(
        again.start(&tested).map(|start| start.stored),
        Some(StoredResults::RunAgain)
    );
    // On opus nothing stored is on the card: every trial runs.
    let mut opus = RunChoices::opening(&tested, &[HarnessId::ClaudeCode]);
    opus.harnesses[0].choice = Some(ModelChoice {
        model: Some("opus".to_owned()),
        effort: None,
    });
    let popover = run_popover(&tested, &opus, &models, &TrialStats::default(), None);
    assert_eq!(
        popover.action,
        PopoverAction::Run {
            label: "Run 4 trials".into(),
            enabled: true
        }
    );
}

#[test]
fn a_changed_judge_reruns_its_tasks_and_says_so() {
    let models = setup(&[(HarnessId::ClaudeCode, "sonnet")]);
    let judged = eval_case(
        "writes",
        CaseKind::Task {
            graders: vec![Grader::Judge {
                criterion: "It reads well".to_owned(),
            }],
        },
    );
    let mut tested = stored_card(&[should_load("asks"), judged], 1, "haiku", "sonnet");
    tested.ran_at_ms = None;
    tested.history.clear();
    let choices = RunChoices::opening(&tested, &[HarnessId::ClaudeCode]);
    assert_eq!(choices.depth, Depth::QuickCheck);
    let popover = run_popover(&tested, &choices, &models, &TrialStats::default(), None);
    assert_eq!(
        strings(&popover.notes),
        ["1 task runs again: the judging model changed since the last run."]
    );
    assert_eq!(
        popover.action,
        PopoverAction::Run {
            label: "Run 1 trial".into(),
            enabled: true
        },
        "the trigger case is reused"
    );
}

#[test]
fn a_long_run_names_the_quicker_option() {
    let models = setup(&[
        (HarnessId::ClaudeCode, "sonnet"),
        (HarnessId::Codex, "gpt-5"),
    ]);
    let mut tested = card(summary(Some(86), None, Vec::new()), true);
    tested.cases = super::evals_presenters::tests::tasks(8);
    let choices = RunChoices::opening(&tested, &models.harnesses());
    let popover = run_popover(&tested, &choices, &models, &TrialStats::default(), None);
    assert_eq!(
        popover.estimate.as_deref(),
        Some("First run: rough estimate, about 1 h 30 min–2 h 30 min, about 2.9M–4.3M tokens")
    );
    assert_eq!(
        popover.details[0].as_ref(),
        "Standard in Claude Code and Codex. A quick check takes about 15–25 min."
    );
}

#[test]
fn finish_run_opens_on_the_missing_trials() {
    let models = setup(&[(HarnessId::ClaudeCode, "haiku")]);
    let stopped =
        super::evals_presenters::tests::stopped(domain::eval_run::EvalRunStatus::Cancelled);
    let choices = RunChoices::finishing(&stopped, &[HarnessId::ClaudeCode])
        .unwrap_or_else(|| panic!("a stopped run"));
    let popover = run_popover(&stopped, &choices, &models, &TrialStats::default(), None);
    assert_eq!(
        popover.finishing.as_deref(),
        Some("The 6 trials the stopped run is missing.")
    );
    assert!(popover.depths.is_empty() && popover.cases.is_empty());
    assert_eq!(
        popover.action,
        PopoverAction::Run {
            label: "Run 6 trials".into(),
            enabled: true
        }
    );
    assert_eq!(
        choices.start(&stopped),
        engine::eval_checks::finish_run(&stopped)
    );
}

#[test]
fn a_stale_result_says_what_changed() {
    let models = setup(&[(HarnessId::ClaudeCode, "sonnet")]);
    let mut tested = card(
        summary(
            Some(90),
            None,
            vec![case("task-0", 3, None, CaseChange::NoBaseline)],
        ),
        false,
    );
    let ran = |version: &str, model: &str| RunOn {
        effort: None,
        harness_version: version.to_owned(),
        model: Some(model.to_owned()),
    };
    // Harness version or effort-only drift stays quiet; model changes on scored runs surface.
    tested.stale = vec![engine::eval_overview::StaleResult {
        harness: HarnessId::ClaudeCode,
        ran: ran("2.1.329", "sonnet"),
        now: ran("2.1.331", "sonnet"),
    }];
    assert_eq!(
        stale(
            &tested,
            &[HarnessId::ClaudeCode],
            &models,
            &TrialStats::default()
        ),
        None
    );
    tested.stale[0].now = ran("2.1.329", "opus");
    assert_eq!(
        stale(
            &tested,
            &[HarnessId::ClaudeCode],
            &models,
            &TrialStats::default()
        ),
        Some(("Model changed to opus.".into(), "Run again".into()))
    );
    let mut unscored = tested.clone();
    unscored.summary.scored = None;
    assert_eq!(
        stale(
            &unscored,
            &[HarnessId::ClaudeCode],
            &models,
            &TrialStats::default()
        ),
        None
    );
    tested.stale.clear();
    assert_eq!(
        stale(
            &tested,
            &[HarnessId::ClaudeCode],
            &models,
            &TrialStats::default()
        ),
        None
    );
}

#[test]
fn a_refused_model_is_named() {
    assert_eq!(
        model_refused(&ModelRefusal {
            harness: HarnessId::ClaudeCode,
            model: "sonet".to_owned(),
        }),
        "Claude Code doesn't know the model “sonet”."
    );
}

#[test]
fn a_run_asked_for_while_another_goes_queues() {
    let models = setup(&[
        (HarnessId::ClaudeCode, "sonnet"),
        (HarnessId::Codex, "gpt-5"),
    ]);
    let offered: Vec<HarnessId> = models.harnesses();
    let mut tested = card(summary(Some(86), None, Vec::new()), true);
    tested.models.pin(HarnessId::ClaudeCode, "sonnet");
    let choices = RunChoices::opening(&tested, &offered);
    let ahead = QueueAhead {
        after: "api-design".to_owned(),
        wait: Some(std::time::Duration::from_mins(6)),
    };
    let popover = run_popover(
        &tested,
        &choices,
        &models,
        &TrialStats::default(),
        Some(&ahead),
    );
    assert_eq!(
        popover.action,
        PopoverAction::Run {
            label: "Queue 12 trials".into(),
            enabled: true
        }
    );
    assert_eq!(
        popover.details.first().map(AsRef::as_ref),
        Some("Starts after api-design, in about 6 min.")
    );
}
