use super::*;
use crate::routes::evals::run_notices::{change_failed, finish_notice, finish_notification};
use crate::routes::evals::skill_picker::{PickerRow, picker_lead, usage_line};
use desktop_app::library_session::LibraryMutationSubmissionError;
use domain::eval_run::EvalRunStatus;
use domain::eval_suite::CaseId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::eval_overview::{EvalRanOn, EvalSkillCard, RecentLoads};
use engine::eval_scoring::QualityResult;
use engine::eval_summary::{CaseSummary, Comparison, EvalSummary, Scored};
use runtime::evals::run::{EvalRunFailure, EvalRunFinished};

// Test ids and fixtures shared by the Evals and evals-settings tests.

pub(crate) fn case_id(id: &str) -> CaseId {
    CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid"))
}

pub(crate) fn resource(name: &str) -> ResourceId {
    ResourceId::try_new(name).unwrap_or_else(|error| panic!("{error:?}: valid"))
}

/// The revision whose digest is `letter` 64 times.
pub(crate) fn revision(letter: char) -> RevisionId {
    RevisionId::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
        .unwrap_or_else(|error| panic!("{error:?}: valid"))
}

pub(crate) fn model(name: &str) -> runtime::preferences::eval_setup::EvalModel {
    runtime::preferences::eval_setup::EvalModel::new(name)
        .unwrap_or_else(|error| panic!("model {name}: {error}"))
}

pub(crate) fn utc() -> chrono::FixedOffset {
    use chrono::Offset as _;
    chrono::Utc.fix()
}

/// `card` as the Skill `name`.
pub(crate) fn named(name: &str, card: EvalSkillCard) -> EvalSkillCard {
    EvalSkillCard {
        resource_id: resource(name),
        name: name.to_owned(),
        ..card
    }
}

pub(crate) fn overview_of(cards: Vec<EvalSkillCard>) -> EvalOverview {
    EvalOverview {
        skills: cards,
        ..EvalOverview::default()
    }
}

pub(in crate::routes::evals) fn setup(harnesses: &[(HarnessId, &str)]) -> RunSetup {
    RunSetup {
        models: harnesses
            .iter()
            .map(|(harness, name)| (*harness, model(name)))
            .collect(),
        ..RunSetup::default()
    }
}

pub(in crate::routes::evals) fn tasks(count: usize) -> Vec<engine::eval_estimate::CaseShape> {
    (0..count)
        .map(|index| engine::eval_estimate::CaseShape {
            id: case_id(&format!("task-{index}")),
            kind: domain::eval_suite::TrialKind::Task,
            judge_calls: 0,
        })
        .collect()
}

pub(in crate::routes::evals) fn summary(
    score: Option<u32>,
    verdict: Option<ChangeVerdict>,
    cases: Vec<CaseSummary>,
) -> EvalSummary {
    let change = verdict.map(|verdict| match verdict {
        ChangeVerdict::Better => MeasureChange::Better,
        ChangeVerdict::Worse | ChangeVerdict::Tradeoff(_) => MeasureChange::Worse,
        ChangeVerdict::Same => MeasureChange::Same,
        ChangeVerdict::TooClose => MeasureChange::TooClose,
    });
    let measures = engine::eval_scoring::PassRate::pooled(cases.iter().map(|case| case.counts))
        .map(|head| engine::eval_summary::MeasureSummary {
            measure: Measure::Task,
            head,
            baseline: engine::eval_scoring::PassRate::pooled(
                cases.iter().filter_map(|case| case.baseline),
            ),
            change,
        })
        .into_iter()
        .collect();
    EvalSummary {
        quality_pct: 90,
        security: SecurityLevel::None,
        scored: score.map(|score| Scored {
            score,
            from: ScoreFrom::Both,
        }),
        quick_check: false,
        uplift: None,
        baseline_score: Some(97),
        comparison: verdict.map_or(Comparison::NoBaseline, Comparison::Compared),
        cases,
        measures,
        infrastructure_failures: 0,
        judge_undecided: 0,
        unfinished: None,
    }
}

pub(in crate::routes::evals) fn counts(passes: u32, tries: u32) -> CaseCounts {
    CaseCounts::try_new(passes, tries, 0).unwrap_or_else(|error| panic!("{error:?}: {}", "valid"))
}

pub(in crate::routes::evals) fn case(
    id: &str,
    passes: u32,
    before: Option<u32>,
    change: CaseChange,
) -> CaseSummary {
    CaseSummary {
        case_id: case_id(id),
        harness: HarnessId::ClaudeCode,
        counts: counts(passes, 3),
        baseline: before.map(|passes| counts(passes, 3)),
        change,
        indicators: engine::eval_summary::CaseIndicators::default(),
    }
}

pub(in crate::routes::evals) fn card(summary: EvalSummary, previous: bool) -> EvalSkillCard {
    EvalSkillCard {
        resource_id: resource("frontend-design"),
        name: "frontend-design".to_owned(),
        head: Some((revision('b'), 6)),
        previous: previous.then(|| (revision('a'), 5)),
        cases: tasks(2),
        prompts: Vec::new(),
        models: domain::eval_suite::ModelPins::default(),
        suite_error: None,
        from_source: false,
        summary,
        quality: vec![QualityResult {
            check: QualityCheck::HasExample,
            passed: false,
        }],
        security_flags: Vec::new(),
        entrypoint_lines: None,
        idle_tokens: None,
        history: vec![(5, 97), (6, 86)],
        ran_on: vec![EvalRanOn {
            effort: None,
            harness: HarnessId::ClaudeCode,
            version: "2.1.330".to_owned(),
            model: "haiku".to_owned(),
        }],
        previous_ran_on: Vec::new(),
        ran_at_ms: Some(0),
        failures: Vec::new(),
        versions: Vec::new(),
        repository: Vec::new(),
        tries: Vec::new(),
        checks: engine::eval_records::EvalChecks::default(),
        update_waiting: None,
        head_tested: true,
        baseline_regression_cases: Vec::new(),
        head_regression_cases: Vec::new(),
        started_by_agent: None,
        took: None,
        latest_run: None,
        update_check_unfinished: None,
        update_check_failing: None,
        delivered: None,
        previous_delivered: None,
        run_on: BTreeMap::new(),
        reusable: engine::eval_reuse::Reusable::default(),
        stale: Vec::new(),
        failed_cases: Vec::new(),
        changed_cases: Vec::new(),
    }
}

/// The trials a run of [`card`] stopped at 7 of 13 never ran: five of v6's on `task-1` and
/// v5's one on `task-0`, all in Claude Code.
pub(in crate::routes::evals) fn stopped_cells() -> Vec<engine::eval_run::EvalCell> {
    let cell = |letter: char, case: &str, trial_no| engine::eval_run::EvalCell {
        arm: domain::eval_result::Arm::Revision(revision(letter)),
        harness: HarnessId::ClaudeCode,
        case_id: case_id(case),
        trial_no,
    };
    let mut cells = vec![cell('a', "task-0", 1)];
    cells.extend((1..=5).map(|trial_no| cell('b', "task-1", trial_no)));
    cells
}

pub(in crate::routes::evals) fn stopped(status: EvalRunStatus) -> EvalSkillCard {
    let counts = |passes, tries| {
        CaseCounts::try_new(passes, tries, 0).unwrap_or_else(|error| panic!("{error:?}"))
    };
    let mut stopped = card(summary(Some(86), None, Vec::new()), true);
    stopped.latest_run = Some(LatestRunState {
        run_id: domain::eval_run::EvalRunId::try_new("stopped")
            .unwrap_or_else(|error| panic!("{error:?}")),
        status,
        finished: 7,
        planned: 13,
        missing: stopped_cells(),
        triggers: counts(5, 6),
        tasks: counts(1, 1),
    });
    stopped
}

/// A run stopped by the person, a quit or a crash reads the same: how far it got, its counts
/// so far, Finish run for exactly what's missing, and no score until it finishes.
#[test]
fn a_stopped_run_offers_to_finish_and_shows_no_score() {
    for status in [EvalRunStatus::Cancelled, EvalRunStatus::Interrupted] {
        let card = stopped(status);
        assert_eq!(
            stopped_strip(&card),
            Some(StoppedStrip {
                line: "Stopped at 7 of 13 trials.".into(),
                counts: Some("Triggers 5 of 6 so far, Task 1 of 1 so far".into()),
                finish: "Finish run (6 trials)".into(),
            })
        );
        assert_eq!(row_status(&card), "Stopped at 7 of 13");
        assert_eq!(score_tile(&card), None);
        assert_eq!(headline(&card), "No score until the run finishes.");
        assert_eq!(
            score_change(&card),
            None,
            "a partial run's score never shows a change"
        );
        assert_eq!(row_label(&card), "frontend-design, Stopped at 7 of 13");
        assert_eq!(
            group_of(&card),
            EvalGroup::Stopped,
            "a stopped run has its own group rather than Scored or Not run yet"
        );
    }

    let mut one_left = stopped(EvalRunStatus::Interrupted);
    if let Some(run) = one_left.latest_run.as_mut() {
        run.missing.truncate(1);
        run.triggers = CaseCounts::default();
    }
    assert_eq!(
        stopped_strip(&one_left).map(|strip| (strip.counts, strip.finish)),
        Some((
            Some("Task 1 of 1 so far".into()),
            "Finish run (1 trial)".into()
        ))
    );

    let mut finished = stopped(EvalRunStatus::Done);
    if let Some(run) = finished.latest_run.as_mut() {
        run.missing.clear();
    }
    assert_eq!(stopped_strip(&finished), None);
    assert!(
        score_tile(&finished).is_some(),
        "a finished run shows its score"
    );
    assert_eq!(group_of(&finished), EvalGroup::Tested);

    let mut took_so_far = stopped(EvalRunStatus::Cancelled);
    took_so_far.took = Some(RunTook {
        duration_ms: 180_000,
        tokens: 129_000,
    });
    let shown = inspector(
        &took_so_far,
        0,
        &RunSetup::default(),
        &TrialStats::default(),
        &PageRuns::idle(),
    );
    assert_eq!(
        (
            shown.took,
            shown.tile,
            shown.status,
            shown
                .breakdown
                .stats
                .iter()
                .find(|stat| stat.id == "evals-task")
        ),
        (None, None, None, None),
        "a stopped run neither took nor scored, and the strip says how far it got"
    );
}

#[test]
fn a_quick_check_shows_its_counts_and_no_score() {
    use domain::eval_suite::TrialKind;
    let one = |id: &str, passes| CaseSummary {
        case_id: case_id(id),
        harness: HarnessId::ClaudeCode,
        counts: counts(passes, 1),
        baseline: None,
        change: CaseChange::NoBaseline,
        indicators: engine::eval_summary::CaseIndicators::default(),
    };
    let mut quick = summary(None, None, vec![one("loads", 1), one("skips", 0)]);
    quick.cases.push(one("task-0", 1));
    quick.quick_check = true;
    let mut card = card(quick, false);
    card.cases = [
        ("loads", TrialKind::ShouldLoad),
        ("skips", TrialKind::ShouldNotLoad),
        ("task-0", TrialKind::Task),
    ]
    .into_iter()
    .map(|(id, kind)| engine::eval_estimate::CaseShape {
        id: case_id(id),
        kind,
        judge_calls: 0,
    })
    .collect();
    card.took = Some(RunTook {
        duration_ms: 540_000,
        tokens: 130_000,
    });
    assert_eq!(group_of(&card), EvalGroup::QuickChecks);
    assert_eq!(EvalGroup::QuickChecks.label(), "Quick runs");
    assert_eq!(row_status(&card), "Triggers 1 of 2, task 1 of 1");
    assert_eq!(
        row_label(&card),
        "frontend-design, Triggers 1 of 2, task 1 of 1"
    );
    assert_eq!(headline(&card), "2 of 3 passed.");
    let shown = inspector(
        &card,
        0,
        &setup(&[(HarnessId::ClaudeCode, "haiku")]),
        &TrialStats::default(),
        &PageRuns::idle(),
    );
    let quick = shown
        .quick
        .unwrap_or_else(|| panic!("a quick run shows as one"));
    assert_eq!(quick.label.as_ref(), "Quick run");
    assert_eq!(quick.run_standard.as_deref(), Some("Run full eval"));
    assert_eq!((shown.tile, shown.status), (None, None));
    assert_eq!(shown.took.as_deref(), Some("Took 9 min, 130k tokens"));

    let mut triggers_only = card;
    triggers_only.summary.cases.pop();
    assert_eq!(headline(&triggers_only), "1 of 2 passed.");
}

pub(in crate::routes::evals) fn unreadable_suite() -> engine::eval_overview::SuiteError {
    engine::eval_overview::SuiteError {
        message: "The tests under evals/ can't be read.".to_owned(),
        detail: "the tests can't be read: case 2 has no prompt".to_owned(),
    }
}

#[test]
fn what_failed_groups_cases_by_reason_with_their_prompts() {
    use domain::eval_result::{GraderFailure, TrialOutcome};
    use engine::eval_overview::EvalFailure;
    let shape = |name: &str, kind| engine::eval_estimate::CaseShape {
        id: case_id(name),
        kind,
        judge_calls: 0,
    };
    let fail = |observed: &str| TrialOutcome::Fail {
        failed: vec![GraderFailure {
            check: "check".to_owned(),
            observed: observed.to_owned(),
        }],
    };
    let mut card = card(
        summary(
            Some(68),
            None,
            vec![
                case("dont-rush", 0, None, CaseChange::NoBaseline),
                case("reason-deeply", 0, None, CaseChange::NoBaseline),
                case("plan-a-trip", 1, None, CaseChange::NoBaseline),
            ],
        ),
        false,
    );
    card.cases = vec![
        shape("dont-rush", TrialKind::ShouldLoad),
        shape("reason-deeply", TrialKind::ShouldLoad),
        shape("plan-a-trip", TrialKind::Task),
    ];
    card.prompts = vec![
        (
            case_id("dont-rush"),
            "Don't give me a quick answer,\n think really hard about it".to_owned(),
        ),
        (case_id("plan-a-trip"), "Plan a trip to Lisbon".to_owned()),
    ];
    card.failures = ["dont-rush", "reason-deeply"]
        .into_iter()
        .map(|case| EvalFailure {
            case_id: case_id(case),
            harness: HarnessId::ClaudeCode,
            outcome: fail("the skill didn't load"),
        })
        .chain(std::iter::once(EvalFailure {
            case_id: case_id("plan-a-trip"),
            harness: HarnessId::ClaudeCode,
            outcome: fail("it named no dates"),
        }))
        .collect();
    let groups = reason_groups(&card);
    assert_eq!(
        groups
            .iter()
            .map(|group| group.title.as_ref())
            .collect::<Vec<_>>(),
        [
            "Didn't load when it should (2 cases)",
            "Task partly met (1 case)"
        ]
    );
    assert_eq!(
        groups[0]
            .rows
            .iter()
            .map(|row| (row.name.as_str(), row.tag, row.reasons.len()))
            .collect::<Vec<_>>(),
        [
            (
                "Don't give me a quick answer, think really hard about it",
                "Trigger",
                0
            ),
            ("reason deeply", "Trigger", 0),
        ],
        "the prompt on one line, its id in words without one; the title says why"
    );
    assert_eq!(
        (groups[1].rows[0].tag, groups[1].rows[0].reasons.clone()),
        ("Task", vec!["It named no dates.".to_owned()])
    );
    assert_eq!(
        test_rows(&card)[2].name,
        "Plan a trip to Lisbon",
        "All names each case by its prompt too"
    );
}

#[test]
fn automatic_runs_show_as_a_pill_and_a_run_groups_under_running() {
    let off = Checks {
        on_save: false,
        before_update: false,
        follows_source: true,
        blocked: None,
    };
    assert_eq!(auto_pill(off), None);
    assert_eq!(
        auto_pill(Checks {
            on_save: true,
            ..off
        }),
        Some("Auto: after save")
    );
    assert_eq!(
        auto_pill(Checks {
            before_update: true,
            ..off
        }),
        Some("Auto: before updates")
    );
    assert_eq!(EvalGroup::Running.label(), "Running");
    assert!(
        EvalGroup::Running < EvalGroup::NeedsYou,
        "a run going lists first"
    );
}

#[test]
fn failures_read_as_sentences_and_name_the_harness_when_several_ran() {
    use domain::eval_result::{GraderFailure, InfrastructureReason, TrialOutcome};
    use engine::eval_overview::EvalFailure;
    let mut card = card(summary(Some(86), None, Vec::new()), true);
    let failure = |id: &str, harness, outcome| EvalFailure {
        case_id: case_id(id),
        harness,
        outcome,
    };
    card.failures = vec![
        failure(
            "asks-for-a-haiku",
            HarnessId::ClaudeCode,
            TrialOutcome::Fail {
                failed: vec![
                    GraderFailure {
                        check: "the skill loads".to_owned(),
                        observed: "the skill didn't load".to_owned(),
                    },
                    GraderFailure {
                        check: "three lines".to_owned(),
                        observed: "it wrote four lines.".to_owned(),
                    },
                ],
            },
        ),
        failure(
            "asks-for-a-haiku",
            HarnessId::Codex,
            TrialOutcome::Infrastructure {
                reason: InfrastructureReason::NotLoggedIn,
            },
        ),
    ];
    assert_eq!(
        failure_groups(&card),
        [FailureGroup {
            case_id: case_id("asks-for-a-haiku"),
            name: "asks for a haiku".to_owned(),
            tag: case_tag(&card, &case_id("asks-for-a-haiku")),
            reasons: vec![
                "The skill didn't load. It wrote four lines.".to_owned(),
                "Couldn't finish: the harness isn't logged in.".to_owned(),
            ],
            try_index: None,
        }]
    );
    assert_eq!(
        failure_groups(&card)[0].see_label(SEE_TRIALS),
        "See trials of asks for a haiku"
    );
    card.ran_on.push(EvalRanOn {
        effort: None,
        harness: HarnessId::Codex,
        version: "0.140.0".to_owned(),
        model: "gpt".to_owned(),
    });
    assert_eq!(
        failure_groups(&card)[0].reasons[1],
        format!(
            "{}: Couldn't finish: the harness isn't logged in.",
            display_name(HarnessId::Codex)
        )
    );
}

#[test]
fn a_worse_version_reads_as_a_number_and_needs_you() {
    let worse = card(
        summary(
            Some(86),
            Some(ChangeVerdict::Worse),
            vec![
                case("asks", 0, Some(3), CaseChange::Regressed),
                case("other", 3, Some(3), CaseChange::Same),
            ],
        ),
        true,
    );
    assert_eq!(status(&worse), "Down 11 from v5");
    assert_eq!(group_of(&worse), EvalGroup::NeedsYou);
    assert_eq!(status_kind(&worse), StatusKind::Worse);
    assert_eq!(headline(&worse), "Worse than v5. Task 3 of 6, down from 6.");
    assert_eq!(
        row_label(&worse),
        "frontend-design, 86 Good, Down 11 from v5"
    );
    assert_eq!(row_status(&worse), "Good. Down 11 from v5");
    assert_eq!(
        go_back_and_keep(&worse),
        Some(("Go back to v5".to_owned(), "Keep v6".to_owned()))
    );
    let mut kept = worse.clone();
    kept.checks.kept_revision = kept.head.as_ref().map(|(head, _)| head.clone());
    assert_eq!(go_back_and_keep(&kept), None);
    assert_eq!(
        group_of(&kept),
        EvalGroup::Tested,
        "a kept version stops asking"
    );
    let mut held = worse.clone();
    held.update_waiting = Some(engine::upstream::PauseReason::Regressed);
    assert_eq!(status(&held), "Update would be worse");
    let rows = test_rows(&worse);
    assert_eq!(rows[0].name, "asks");
    assert_eq!(rows[0].change.as_deref(), Some("was 3/3 trials, worse"));
    assert_eq!(rows[0].detail, "0–56%, failed 3 of 3");
    assert_eq!(
        score_change(&worse),
        None,
        "the status line already compares with v5"
    );
    assert_eq!(quality_value(&worse), "0/1");
}

fn same_as_before() -> EvalSkillCard {
    use engine::eval_scoring::PassRate;
    use engine::eval_summary::MeasureSummary;
    let rate = |passes, tries| PassRate::of(passes, tries).unwrap_or_else(|| panic!("graded"));
    let mut same = card(
        summary(Some(89), Some(ChangeVerdict::Same), Vec::new()),
        true,
    );
    same.cases = vec![
        engine::eval_estimate::CaseShape {
            id: case_id("loads"),
            kind: TrialKind::ShouldLoad,
            judge_calls: 0,
        },
        engine::eval_estimate::CaseShape {
            id: case_id("ignores"),
            kind: TrialKind::ShouldNotLoad,
            judge_calls: 0,
        },
    ];
    same.summary.cases = vec![
        case("loads", 3, Some(3), CaseChange::Same),
        case("ignores", 2, Some(2), CaseChange::Same),
    ];
    same.summary.measures = vec![
        MeasureSummary {
            measure: Measure::Triggers,
            head: rate(27, 30),
            baseline: Some(rate(27, 30)),
            change: Some(MeasureChange::Same),
        },
        MeasureSummary {
            measure: Measure::Task,
            head: rate(8, 9),
            baseline: Some(rate(8, 9)),
            change: Some(MeasureChange::Same),
        },
    ];
    same.summary.uplift = Some(Uplift::Ratio {
        hundredths: 240,
        worse: false,
    });
    same
}

#[test]
fn the_stat_bar_reads_four_short_items() {
    let shown = inspector(
        &same_as_before(),
        0,
        &RunSetup::default(),
        &TrialStats::default(),
        &PageRuns::idle(),
    );
    assert_eq!(
        shown
            .breakdown
            .stats
            .iter()
            .map(|stat| (stat.spoken.as_ref(), stat.value.as_ref()))
            .collect::<Vec<_>>(),
        [
            ("Triggers 27 of 30", "27/30"),
            ("Task 8 of 9", "8/9"),
            ("Quality 0 of 1", "0/1"),
            ("Security Clean", "Clean"),
        ],
        "the stat bar: four short items"
    );
}

#[test]
fn a_result_reads_its_measures_under_one_verdict() {
    use engine::eval_scoring::PassRate;
    let rate = |passes, tries| PassRate::of(passes, tries).unwrap_or_else(|| panic!("graded"));
    let same = same_as_before();
    assert_eq!(result_label(&same, &ModelCatalogs::default()), None);
    assert_eq!(headline(&same), "Same as v5.");
    assert_eq!(triggers_value(&same).as_deref(), Some("27/30"));
    assert_eq!(task_value(&same).as_deref(), Some("8/9"));
    assert_eq!(
        task_note(&same).as_deref(),
        Some("Passes 2.4× as often as without the skill")
    );
    assert_eq!(quality_value(&same), "0/1");
    assert_eq!(score_from(&same), None);
    let shown = inspector(
        &same,
        0,
        &RunSetup::default(),
        &TrialStats::default(),
        &PageRuns::idle(),
    );
    assert_eq!(shown.status, None, "the headline says the verdict once");
    assert!(shown.breakdown.see_checks);
    assert_eq!(
        shown
            .run_env
            .iter()
            .map(|item| item.label.as_ref())
            .collect::<Vec<_>>(),
        ["Claude Code, haiku"]
    );
    assert_eq!(shown.version.as_deref(), Some("v6"));
    assert_eq!(shown.ran_at.as_deref(), Some("just now"));
    assert_eq!(shown.result_label, None);

    // Worse: the measure that decided it, with Go back and Keep.
    let mut worse = same.clone();
    worse.summary.comparison = Comparison::Compared(ChangeVerdict::Worse);
    worse.summary.measures[0].head = rate(21, 30);
    worse.summary.measures[0].baseline = Some(rate(28, 30));
    worse.summary.measures[0].change = Some(MeasureChange::Worse);
    assert_eq!(
        headline(&worse),
        "Worse than v5. Triggers 21 of 30, down from 28."
    );
    assert_eq!(
        go_back_and_keep(&worse),
        Some(("Go back to v5".to_owned(), "Keep v6".to_owned()))
    );

    // One kind of case: the score says what it's from.
    let mut triggers_only = same.clone();
    triggers_only.summary.scored = Some(Scored {
        score: 90,
        from: ScoreFrom::TriggersOnly,
    });
    assert_eq!(
        score_from(&triggers_only),
        Some("Score from triggers only.")
    );

    // Trials that never finished count as failed, and say so.
    let mut timed_out = same.clone();
    timed_out.summary.unfinished = Some(UnfinishedTrials {
        count: 2,
        how: HowUnfinished::TimedOut,
    });
    assert_eq!(
        unfinished_line(&timed_out).as_deref(),
        Some("2 trials timed out and count as failed.")
    );
    timed_out.summary.unfinished = Some(UnfinishedTrials {
        count: 1,
        how: HowUnfinished::Stopped,
    });
    assert_eq!(
        unfinished_line(&timed_out).as_deref(),
        Some("1 trial didn't finish and counts as failed.")
    );

    // On another model than the baseline's: not compared, and the label says why.
    let mut other = same;
    other.summary.comparison = Comparison::NotComparable(NotComparable::OtherModel);
    other.ran_on[0].model = "opus".to_owned();
    other.previous_ran_on = vec![EvalRanOn {
        effort: None,
        harness: HarnessId::ClaudeCode,
        version: "2.1.330".to_owned(),
        model: "sonnet".to_owned(),
    }];
    assert_eq!(
        result_label(&other, &ModelCatalogs::default()).as_deref(),
        Some("Not compared with sonnet runs")
    );
    let shown = inspector(
        &other,
        0,
        &RunSetup::default(),
        &TrialStats::default(),
        &PageRuns::idle(),
    );
    assert_eq!(shown.status, None, "the label says why it isn't compared");
}

/// Whether the skill loaded sits beside a task, never deciding it; trials the judge
/// couldn't decide are counted and shown.
#[test]
fn a_task_reads_where_the_skill_loaded_and_the_judge_undecided_count() {
    let indicators = engine::eval_summary::CaseIndicators {
        loaded: 2,
        graded: 3,
        judge_undecided: 2,
        ..engine::eval_summary::CaseIndicators::default()
    };
    let task = CaseSummary {
        indicators,
        ..case("writes", 1, None, CaseChange::NoBaseline)
    };
    let trigger = CaseSummary {
        indicators,
        ..case("asks", 3, None, CaseChange::NoBaseline)
    };
    let mut with = summary(Some(80), None, vec![trigger, task]);
    with.judge_undecided = 2;
    let mut card = card(with, false);
    card.cases = [("asks", TrialKind::ShouldLoad), ("writes", TrialKind::Task)]
        .into_iter()
        .map(|(id, kind)| engine::eval_estimate::CaseShape {
            id: case_id(id),
            kind,
            judge_calls: 0,
        })
        .collect();
    let rows = test_rows(&card);
    assert!(rows[0].label.contains(", 3/3 trials, "));
    assert!(rows[1].label.contains(", 1/3 trials, loaded in 2 of 3, "));
    assert!(
        rows[1]
            .detail
            .ends_with(", 2 trials the judge couldn't decide"),
        "{}",
        rows[1].detail
    );
    assert_eq!(
        judge_undecided(1).as_deref(),
        Some("1 trial the judge couldn't decide")
    );
    assert_eq!(judge_undecided(0), None);
}

#[test]
fn untested_skills_say_their_next_step() {
    let mut untested = card(summary(None, None, Vec::new()), false);
    assert_eq!(status(&untested), "2 cases to run");
    assert_eq!(group_of(&untested), EvalGroup::NotTested);
    assert_eq!(
        headline(&untested),
        "No results yet",
        "Run eval is the next step; planned cases and counts sit below"
    );
    let shown = inspector(
        &untested,
        0,
        &RunSetup::default(),
        &TrialStats::default(),
        &PageRuns::idle(),
    );
    assert_eq!(shown.status, None, "the headline says it isn't run, once");
    assert_eq!(shown.kicker.as_deref(), Some("Ready to run"));
    assert_eq!(shown.planned_cases.len(), 2);
    assert_eq!(shown.ran_at.as_deref(), Some("Not run"));
    assert!(
        shown
            .footer
            .iter()
            .all(|line| !line.text.starts_with("Next run")),
        "the Run popover owns the next run's estimate"
    );
    assert_eq!(sheet_action(&untested), Some(SheetAction::Edit));
    untested.cases.clear();
    assert_eq!(status(&untested), "Add an eval for a score");
    assert_eq!(headline(&untested), "No eval yet");
    assert_eq!(sheet_action(&untested), Some(SheetAction::Add));
    assert_eq!(SheetAction::Add.label(), "Add eval");
    assert_eq!(SheetAction::Edit.label(), "Edit eval");
    assert_eq!(
        SheetAction::Add.accessible_name("frontend-design"),
        "Add eval for frontend-design"
    );
    untested.summary.infrastructure_failures = 1;
    assert_eq!(
        headline(&untested),
        "The last run couldn't finish, and this version has no cases. Add an eval to score \
         it."
    );
    untested.suite_error = Some(unreadable_suite());
    assert_eq!(sheet_action(&untested), None, "its eval can't be read");
}

#[test]
fn a_run_reads_its_age_and_progress() {
    let first = card(
        summary(
            Some(92),
            None,
            vec![case("asks", 3, None, CaseChange::NoBaseline)],
        ),
        false,
    );
    assert_eq!(
        run_env(&first, &ModelCatalogs::default())
            .iter()
            .map(|item| item.label.as_ref())
            .collect::<Vec<_>>(),
        ["Claude Code, haiku"]
    );
    assert_eq!(result_label(&first, &ModelCatalogs::default()), None);
    assert_eq!(headline(&first), "1 of 1 case passed every time.");
    assert_eq!(score_change(&first).as_deref(), Some("\u{2212}5 on v5"));
    let mut unchanged = first.clone();
    unchanged.history = vec![(5, 92), (6, 92)];
    assert_eq!(
        score_change(&unchanged),
        None,
        "an unchanged score says nothing"
    );
    let mut alone = first;
    alone.history = vec![(6, 92)];
    assert_eq!(score_change(&alone), None, "no earlier score, no change");
    assert_eq!(
        progress(&TrialProgress {
            number: 7,
            total: 20,
            harness: HarnessId::Codex,
            case_id: case_id("writes-a-poem"),
        }),
        "Trial 7 of 20 on Codex: writes a poem"
    );
}

#[test]
fn compare_grid_repository_and_notification_read_as_words() {
    let mut worse = card(
        summary(
            Some(86),
            Some(ChangeVerdict::Worse),
            vec![
                case("asks", 0, Some(3), CaseChange::Regressed),
                CaseSummary {
                    harness: HarnessId::Codex,
                    ..case("asks", 3, Some(3), CaseChange::Same)
                },
            ],
        ),
        true,
    );
    worse.versions = vec![(revision('b'), 6), (revision('a'), 5)];
    let grid = harness_grid(&worse).unwrap_or_else(|| panic!("two harnesses ran"));
    assert_eq!(
        grid,
        HarnessGrid {
            harnesses: vec![HarnessId::ClaudeCode, HarnessId::Codex],
            rows: vec![GridRow {
                name: "asks".to_owned(),
                cells: vec!["0/3 trials".to_owned(), "3/3 trials".to_owned()],
                label: "asks: Claude Code 0/3 trials, Codex 3/3 trials".to_owned(),
            }],
            disagree: true,
        }
    );
    assert_eq!(
        finish_notification(&worse),
        (
            "frontend-design: 86, Good. Down 11 from v5.".to_owned(),
            "Standard on v6.".to_owned()
        )
    );
    worse.repository = vec![engine::eval_overview::RepositoryResult {
        version: 5,
        harness: HarnessId::ClaudeCode,
        harness_version: "2.1.330".to_owned(),
        model: "haiku".to_owned(),
        score: Some(92),
        path: "evals/results/v5.json".to_owned(),
        ran_at: "2026-11-20T00:00:00Z".to_owned(),
    }];
    assert_eq!(
        repository_lines(&worse),
        ["v5 ran in the repository on Claude Code 2.1.330 with haiku: 92 (evals/results/v5.json)"]
    );
}

#[test]
fn the_engine_s_numbers_read_as_words() {
    let words = |with, without, worse| {
        Uplift::of(with, without, worse).map_or_else(String::new, uplift_words)
    };
    assert_eq!(
        how_score_works(),
        [
            "Score = 50% Triggers + 50% Task. Great 90+, Good 75+, Needs work 50+.",
            "Quality and Security are shown beside it, not averaged in.",
            "Better or worse only when the change is beyond chance.",
        ]
    );
    assert_eq!(
        quality_fix(QualityCheck::HasExample),
        "No worked example. Add a short worked example or code block.",
        "a failed check states the problem, then its fix"
    );
    assert_eq!(
        uplift_words(Uplift::Ratio {
            hundredths: 100,
            worse: false
        }),
        "Same as without the skill"
    );
    assert_eq!(
        uplift_words(Uplift::NewAbility),
        "Passes only with the skill"
    );
    assert_eq!(
        check_label(QualityCheck::ShortEnough),
        "SKILL.md is under 500 lines"
    );
    assert_eq!(
        check_label(QualityCheck::LowIdleCost),
        "Idle cost is under 150 tokens"
    );
    assert_eq!(
        words(96, 40, false),
        "Passes 2.4× as often as without the skill"
    );
    assert_eq!(
        words(67, 33, false),
        "Passes 2.0× as often as without the skill"
    );
    assert_eq!(words(80, 0, false), "Passes only with the skill");
    assert_eq!(words(30, 60, true), MAKES_RESULTS_WORSE);
    assert_eq!(security_word(SecurityLevel::Low), "Low risk");
    let interval = |passes, tries| wilson(passes, tries).map(interval_words);
    assert_eq!(interval(3, 3).as_deref(), Some("44–100%"));
    assert_eq!(interval(0, 3).as_deref(), Some("0–56%"));
    assert_eq!(interval(2, 3).as_deref(), Some("21–94%"));
    assert_eq!(pass_k_words(counts(8, 8)), "passed every time");
    assert_eq!(pass_k_words(counts(7, 8)), "failed 1 of 8");
}

#[test]
fn every_summary_status_names_the_baseline() {
    let table = [
        (SummaryStatus::CouldNotFinish, "Couldn't finish"),
        (SummaryStatus::NotRunYet, "Not run yet"),
        (SummaryStatus::OlderTests, "Older eval on v5, run again"),
        (SummaryStatus::FirstRun, "First run"),
        (SummaryStatus::Same, "Same as v5"),
        (SummaryStatus::Up { points: 4 }, "Up 4 from v5"),
        (SummaryStatus::Better, "Better than v5"),
        (SummaryStatus::Down { points: 11 }, "Down 11 from v5"),
        (SummaryStatus::Worse, "Worse than v5"),
        (SummaryStatus::TooClose, "Too close to call"),
        (SummaryStatus::Tradeoff, "Tradeoff with v5"),
    ];
    for (status, words) in table {
        assert_eq!(summary_status_words(status, "v5"), words, "{status:?}");
    }
}

#[test]
fn a_skill_that_makes_results_worse_says_so_in_place_of_its_band() {
    let mut worse = card(
        summary(
            Some(86),
            None,
            vec![case("asks", 1, None, CaseChange::NoBaseline)],
        ),
        false,
    );
    worse.summary.uplift = Uplift::of(30, 60, true);
    assert_eq!(
        score_tile(&worse),
        Some(("86".to_owned(), MAKES_RESULTS_WORSE))
    );
    assert_eq!(status(&worse), MAKES_RESULTS_WORSE);
    assert_eq!(status_kind(&worse), StatusKind::Worse);
}

#[test]
fn a_try_reads_step_by_step() {
    use engine::eval_trial::TryStep;
    let step = |kind, text: &str, exit_code| TryStep {
        kind,
        text: text.to_owned(),
        exit_code,
    };
    assert_eq!(
        step_line(&step(TryStepKind::Command, "npm test", Some(1))),
        StepLine {
            style: StepStyle::Ran,
            label: "Ran",
            text: "npm test  (exit 1)".into(),
        }
    );
    assert_eq!(
        step_line(&step(TryStepKind::Reply, "Done.", None)),
        StepLine {
            style: StepStyle::Said,
            label: "Said",
            text: "Done.".into(),
        }
    );
    assert_eq!(
        step_line(&step(
            TryStepKind::Command,
            "ls /private/var/folders/x1/abc/T/trial-a52o3j/workspace/src",
            None
        ))
        .text,
        "ls <workspace>/src",
        "a trial's temporary workspace is named, never its path"
    );
    assert_eq!(
        shorten_workspace(
            "cd /var/folders/x1/T/trial-1/workspace && cat '/private/var/folders/q/trial-2/workspace'"
        ),
        "cd <workspace> && cat '<workspace>'"
    );
    assert_eq!(
        shorten_workspace("/var/folders/x1/cache.db stays"),
        "/var/folders/x1/cache.db stays",
        "a path outside a trial's workspace stays as it is"
    );
    assert_eq!(try_title(HarnessId::Codex), "Trials in Codex");
    assert_eq!(
        try_outcome(&domain::eval_result::TrialOutcome::Fail {
            failed: vec![domain::eval_result::GraderFailure {
                check: "the skill loads".to_owned(),
                observed: "the skill didn't load".to_owned(),
            }],
        }),
        "Failed: the skill didn't load"
    );
    assert_eq!(try_position(1, 3), "Trial 2 of 3");
}

fn comparison(id: &str, harness: HarnessId, tries: usize) -> TryComparison {
    TryComparison {
        case_id: case_id(id),
        harness,
        prompt: None,
        criterion: None,
        current: (0..tries)
            .map(|_| TryView {
                trial_no: 1,
                outcome: TrialOutcome::Pass,
                steps: Vec::new(),
            })
            .collect(),
        baseline: Vec::new(),
    }
}

#[test]
fn a_test_s_name_is_its_id_in_words() {
    assert_eq!(
        case_name(&case_id("follows-conventional-commits")),
        "follows conventional commits"
    );
    assert_eq!(case_name(&case_id("writes_a-poem")), "writes_a poem");
}

#[test]
fn see_a_try_finds_the_failing_harness_s_tries_by_id() {
    use engine::eval_overview::EvalFailure;
    let mut card = card(summary(Some(86), None, Vec::new()), true);
    card.failures = vec![EvalFailure {
        case_id: case_id("asks"),
        harness: HarnessId::Codex,
        outcome: TrialOutcome::Infrastructure {
            reason: domain::eval_result::InfrastructureReason::NotLoggedIn,
        },
    }];
    let table = [
        (
            vec![
                comparison("other", HarnessId::Codex, 1),
                comparison("asks", HarnessId::ClaudeCode, 2),
                comparison("asks", HarnessId::Codex, 2),
            ],
            Some(2),
        ),
        (
            vec![
                comparison("asks", HarnessId::ClaudeCode, 2),
                comparison("asks", HarnessId::Codex, 0),
            ],
            Some(0),
        ),
        (vec![comparison("other", HarnessId::Codex, 1)], None),
    ];
    for (tries, expected) in table {
        card.tries = tries;
        assert_eq!(
            failure_groups(&card)[0].try_index,
            expected,
            "{:?}",
            card.tries
        );
    }
}

#[test]
fn harnesses_disagree_by_their_counts() {
    let on = |harness, case: CaseSummary| CaseSummary { harness, ..case };
    let grid = |cases: Vec<CaseSummary>| {
        harness_grid(&card(summary(Some(80), None, cases), false))
            .map(|grid| (grid.disagree, grid.rows[0].cells.clone()))
    };
    let both = |codex: CaseCounts| {
        vec![
            case("asks", 2, None, CaseChange::NoBaseline),
            CaseSummary {
                counts: codex,
                ..on(
                    HarnessId::Codex,
                    case("asks", 2, None, CaseChange::NoBaseline),
                )
            },
        ]
    };
    assert_eq!(
        grid(both(counts(2, 3))),
        Some((
            false,
            vec!["2/3 trials".to_owned(), "2/3 trials".to_owned()]
        ))
    );
    assert_eq!(
        grid(both(counts(2, 4))),
        Some((true, vec!["2/3 trials".to_owned(), "2/4 trials".to_owned()]))
    );
    assert_eq!(
        grid(both(counts(0, 0))),
        Some((
            true,
            vec!["2/3 trials".to_owned(), "didn't finish".to_owned()]
        ))
    );
    assert_eq!(
        grid(vec![
            case("asks", 2, None, CaseChange::NoBaseline),
            on(
                HarnessId::Codex,
                case("other", 0, None, CaseChange::NoBaseline)
            ),
        ]),
        Some((false, vec!["2/3 trials".to_owned(), String::new()]))
    );
    assert_eq!(
        grid(vec![case("asks", 2, None, CaseChange::NoBaseline)]),
        None
    );
}

#[test]
fn the_callout_says_what_to_do_about_what_needs_you() {
    let worse = card(
        summary(
            Some(86),
            Some(ChangeVerdict::Worse),
            vec![case("asks", 0, Some(3), CaseChange::Regressed)],
        ),
        true,
    );
    let labels_of = |card: &EvalSkillCard| {
        callout(card).map(|callout| {
            let labels: Vec<String> = callout
                .actions
                .iter()
                .map(|action| action.label().to_owned())
                .collect();
            (callout.alert, labels)
        })
    };
    assert_eq!(
        labels_of(&worse),
        Some((None, vec!["Go back to v5".to_owned(), "Keep v6".to_owned()])),
        "the headline says the verdict; the box holds only the two buttons"
    );
    let mut held = worse.clone();
    held.update_waiting = Some(engine::upstream::PauseReason::Regressed);
    held.update_check_failing = Some(2);
    assert_eq!(
        callout(&held)
            .and_then(|callout| callout.alert)
            .map(|alert| (alert.title, alert.message)),
        Some((
            "v7 fails 2 cases v6 passed.".to_owned(),
            "The update didn't apply.".to_owned()
        ))
    );
    assert_eq!(
        labels_of(&held).map(|(_, labels)| labels),
        Some(vec![SEE_CASES.to_owned(), USE_UPDATE_ANYWAY.to_owned()])
    );
    let mut unreadable = held;
    unreadable.suite_error = Some(unreadable_suite());
    assert_eq!(
        callout(&unreadable).map(|callout| (callout.alert, callout.details)),
        Some((
            Some(CalloutAlert {
                title: "Fix the eval".to_owned(),
                message: "The tests under evals/ can't be read. Open the skill to fix its evals/ \
                     folder."
                    .to_owned(),
            }),
            Some("the tests can't be read: case 2 has no prompt".to_owned())
        ))
    );
    assert_eq!(
        headline(&unreadable),
        "Kitling can't read this skill's eval.",
        "the detail is said once, in the callout"
    );
    assert_eq!(
        quality_value(&unreadable),
        "0/1",
        "Quality stays when the eval fails"
    );
    let mut unfinished = card(summary(None, None, Vec::new()), true);
    unfinished.summary.infrastructure_failures = 2;
    assert!(unfinished.needs_you());
    assert_eq!(callout(&unfinished), None, "the headline says it");
    let mut kept = worse;
    kept.checks.kept_revision = kept.head.as_ref().map(|(head, _)| head.clone());
    assert_eq!(callout(&kept), None);
}

#[test]
fn an_update_too_close_to_call_waits_and_says_which_cases_now_fail() {
    let mut waits = card(
        summary(Some(86), Some(ChangeVerdict::Same), Vec::new()),
        true,
    );
    waits.update_waiting = Some(engine::upstream::PauseReason::TooClose);
    waits.update_check_failing = Some(1);
    assert!(waits.needs_you());
    let shown = callout(&waits).unwrap_or_else(|| panic!("the update waits for the person"));
    assert_eq!(
        shown
            .alert
            .clone()
            .map(|alert| format!("{}. {}", alert.title, alert.message)),
        Some("Update waits: too close to call. 1 case v6 passed every time now fails.".to_owned())
    );
    assert_eq!(
        shown
            .actions
            .iter()
            .map(CalloutAction::label)
            .collect::<Vec<_>>(),
        ["See cases", "Use the update anyway"]
    );
    assert_eq!(status(&waits), "Update waits: too close to call");
    assert_eq!(status_kind(&waits), StatusKind::Problem);
    waits.update_check_failing = Some(2);
    assert_eq!(
        too_close_cases(&waits),
        "2 cases v6 passed every time now fail."
    );
    waits.update_check_failing = None;
    assert_eq!(
        too_close_cases(&waits),
        "The update scored lower than v6, but not beyond chance, so it doesn't apply on its \
         own."
    );
}

/// An update whose check's trials never finished waits for the person, says how many timed
/// out and why that holds it, and offers Run check again and Use the update anyway. The row
/// says the same in a few words, as a problem.
#[test]
fn an_update_whose_check_couldnt_finish_waits_and_says_why() {
    let mut waits = card(
        summary(Some(86), Some(ChangeVerdict::Same), Vec::new()),
        true,
    );
    waits.update_waiting = Some(engine::upstream::PauseReason::Unfinished);
    waits.update_check_unfinished = Some(UnfinishedTrials {
        count: 3,
        how: HowUnfinished::TimedOut,
    });
    assert!(waits.needs_you());
    let shown = callout(&waits).unwrap_or_else(|| panic!("the update waits for the person"));
    // The callout reads its title and message as one sentence each.
    assert_eq!(
        shown
            .alert
            .clone()
            .map(|alert| format!("{}. {}", alert.title, alert.message)),
        Some(
            "Update waits: 3 trials timed out. A trial that never finishes counts as failed, \
             so the update doesn't apply on its own."
                .to_owned()
        )
    );
    assert_eq!(
        shown
            .actions
            .iter()
            .map(CalloutAction::label)
            .collect::<Vec<_>>(),
        ["Run check again", "Use the update anyway"]
    );
    assert_eq!(status(&waits), "Update waits: 3 trials timed out");
    assert_eq!(status_kind(&waits), StatusKind::Problem);
    assert_eq!(
        update_waits_unfinished(Some(UnfinishedTrials {
            count: 1,
            how: HowUnfinished::Stopped,
        })),
        "Update waits: 1 trial didn't finish"
    );
    assert_eq!(
        update_waits_unfinished(None),
        "Update waits: its check couldn't finish",
        "the check is no longer the newest run"
    );
}

/// While the eval can't be read its checks can't run, so they show but can't be turned on
/// or off; Quality, read from the skill's files, still shows. In a skill from a source it is
/// nothing for the person to fix: no alert and no "needs you", but the headline still names
/// the reason and the reader's words stay under Details.
#[test]
fn an_unreadable_eval_disables_its_checks() {
    let readable = card(summary(Some(86), None, Vec::new()), true);
    let (none, stats) = (RunSetup::default(), TrialStats::default());
    let idle = PageRuns::idle();
    assert_eq!(
        inspector(&readable, 0, &none, &stats, &idle).checks.blocked,
        None
    );
    let mut unreadable = readable;
    unreadable.suite_error = Some(unreadable_suite());
    assert_eq!(
        inspector(&unreadable, 0, &none, &stats, &idle)
            .checks
            .blocked,
        Some("Can't run until Kitling can read this eval.")
    );
    assert_eq!(quality_value(&unreadable), "0/1");
    assert_eq!(status(&unreadable), "Eval can't be read");
    let mut sourced = unreadable;
    sourced.from_source = true;
    assert_eq!(
        inspector(&sourced, 0, &none, &stats, &idle).checks.blocked,
        Some(CHECKS_BLOCKED),
        "the same reason, whoever's eval it is"
    );
    assert_eq!(status(&sourced), "Eval can't be read");
    assert_eq!(status_kind(&sourced), StatusKind::Neutral);
    assert_ne!(group_of(&sourced), EvalGroup::NeedsYou);
    assert_eq!(headline(&sourced), "The tests under evals/ can't be read.");
    assert_eq!(
        callout(&sourced),
        Some(Callout {
            alert: None,
            actions: Vec::new(),
            details: Some("the tests can't be read: case 2 has no prompt".to_owned()),
        })
    );
}

#[test]
fn the_page_orders_its_groups_and_inspects_the_selection() {
    let tested = summary(
        Some(92),
        None,
        vec![case("asks", 3, None, CaseChange::NoBaseline)],
    );
    let worse = summary(
        Some(86),
        Some(ChangeVerdict::Worse),
        vec![case("asks", 0, Some(3), CaseChange::Regressed)],
    );
    let overview = EvalOverview {
        untested: ["seo-audit", "Docx", "pdf", "no-head"]
            .iter()
            .map(|name| engine::eval_overview::UntestedSkill {
                resource_id: resource(name),
                name: (*name).to_owned(),
                head: (*name != "no-head").then(|| (revision('c'), 1)),
                quality: Vec::new(),
            })
            .collect(),
        ..overview_of(vec![
            named(
                "zeta",
                EvalSkillCard {
                    cases: Vec::new(),
                    ..card(summary(None, None, Vec::new()), false)
                },
            ),
            named("beta", card(tested.clone(), false)),
            named("Alpha", card(tested, false)),
            named("gamma", card(worse, true)),
        ])
    };
    let claude = setup(&[(HarnessId::ClaudeCode, "haiku")]);
    let page = evals_page(&overview, None, 0, &claude, &PageRuns::idle());
    let headings: Vec<&str> = page
        .groups
        .iter()
        .map(|group| group.title.as_ref())
        .collect();
    assert_eq!(headings, ["Needs you (1)", "Scored (2)", "Not run yet (1)"]);
    let order: Vec<&str> = page.rows().map(|row| row.name.as_ref()).collect();
    assert_eq!(order, ["gamma", "Alpha", "beta", "zeta"]);
    assert_eq!(page.selected(), None, "overview starts with no detail open");
    let detail = evals_page(
        &overview,
        Some(&resource("gamma")),
        0,
        &claude,
        &PageRuns::idle(),
    );
    assert_eq!(detail.selected().map(ResourceId::as_str), Some("gamma"));

    assert_eq!(page.picker.suggested, [], "no skill was used this month");
    let picker: Vec<&str> = page
        .picker
        .all
        .iter()
        .map(|row| row.name.as_ref())
        .collect();
    assert_eq!(
        picker,
        ["Docx", "pdf", "seo-audit", "zeta"],
        "by name, ignoring case; a listed skill whose version has no cases is offered too; a \
         skill with no version has nothing to build on"
    );
    let beta = resource("beta");
    let page = evals_page(&overview, Some(&beta), 0, &claude, &PageRuns::idle());
    assert_eq!(page.selected(), Some(&beta));
    let gone = resource("gone");
    let page = evals_page(&overview, Some(&gone), 0, &claude, &PageRuns::idle());
    assert_eq!(page.selected(), None);
    assert_eq!(
        evals_page(
            &EvalOverview::default(),
            None,
            0,
            &RunSetup::default(),
            &PageRuns::idle()
        ),
        EvalsPage::default()
    );
}

fn untested_skill(name: &str, failing: &[QualityCheck]) -> engine::eval_overview::UntestedSkill {
    engine::eval_overview::UntestedSkill {
        resource_id: resource(name),
        name: name.to_owned(),
        head: Some((revision('c'), 1)),
        quality: QualityCheck::ALL
            .into_iter()
            .map(|check| QualityResult {
                check,
                passed: !failing.contains(&check),
            })
            .collect(),
    }
}

fn picker_for(skills: &[(&str, (u32, u32), &[QualityCheck])]) -> Picker {
    let overview = EvalOverview {
        untested: skills
            .iter()
            .map(|(name, _, failing)| untested_skill(name, failing))
            .collect(),
        loads: skills
            .iter()
            .filter(|(_, (_, month), _)| *month > 0)
            .map(|(name, (week, month), _)| {
                (
                    resource(name),
                    RecentLoads {
                        week: *week,
                        month: *month,
                    },
                )
            })
            .collect(),
        ..EvalOverview::default()
    };
    let claude = setup(&[(HarnessId::ClaudeCode, "haiku")]);
    Rc::unwrap_or_clone(evals_page(&overview, None, 0, &claude, &PageRuns::idle()).picker)
}

fn lines(rows: &[PickerRow]) -> Vec<(&str, &str)> {
    rows.iter()
        .map(|row| (row.name.as_ref(), row.line.as_ref()))
        .collect()
}

#[test]
fn the_picker_lead_says_how_long_a_first_quick_check_takes() {
    let skill = resource("haiku");
    let claude = setup(&[(HarnessId::ClaudeCode, "haiku")]);
    let none = TrialStats::default();
    // Defaults: 580 s to 847.5 s, about 12 min in the middle.
    assert_eq!(
        picker_lead(&claude, &none, &skill),
        "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a \
         first result in about 10 minutes."
    );
    let four_at_once = RunSetup {
        parallelism: engine::eval_estimate::Parallelism {
            workers_per_harness: std::num::NonZeroU32::new(4)
                .unwrap_or_else(|| panic!("4 is not zero")),
        },
        ..setup(&[
            (HarnessId::ClaudeCode, "haiku"),
            (HarnessId::Codex, "gpt-5"),
        ])
    };
    assert_eq!(
        picker_lead(&four_at_once, &none, &skill),
        "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a \
         first result in about 3 minutes.",
        "harnesses run side by side, four trials at once each"
    );
    let quick = TrialStats {
        rows: [
            TrialKind::ShouldLoad,
            TrialKind::ShouldNotLoad,
            TrialKind::Task,
        ]
        .into_iter()
        .map(|kind| engine::eval_estimate::TrialStatsRow {
            resource_id: resource("other"),
            harness: HarnessId::ClaudeCode,
            model: "haiku".to_owned(),
            kind,
            sums: engine::eval_estimate::TrialSums {
                trials: 10,
                duration_ms: 10_000,
                token_trials: 10,
                tokens: 10_000,
            },
        })
        .collect(),
    };
    assert_eq!(
        picker_lead(
            &RunSetup {
                parallelism: four_at_once.parallelism,
                ..claude
            },
            &quick,
            &skill
        ),
        "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a \
         first result in about 1 minute.",
        "measured in the Library; never under a minute"
    );
    assert_eq!(
        picker_lead(&RunSetup::default(), &none, &skill),
        "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a \
         first result."
    );
}

#[test]
fn usage_lines_say_how_often_a_skill_was_used_lately() {
    let line = |week, month| usage_line(RecentLoads { week, month });
    assert_eq!(line(41, 60), "Used 41 times this week");
    assert_eq!(line(1, 4), "Used once this week");
    assert_eq!(line(0, 7), "Used 7 times this month");
    assert_eq!(line(0, 1), "Used once this month");
    assert_eq!(line(0, 0), "Not used this month");
}

#[test]
fn a_failed_quality_check_reads_as_a_reason() {
    assert_eq!(
        QualityCheck::ALL.map(check_failure),
        [
            "Name isn't lowercase words joined by hyphens".to_owned(),
            "Doesn't say what it does".to_owned(),
            "Doesn't say when to use it".to_owned(),
            "Description is too long for some AI harnesses".to_owned(),
            "Description isn't in the third person".to_owned(),
            format!("SKILL.md is over {MAX_SKILL_LINES} lines"),
            "Long detail isn't in linked files".to_owned(),
            "Links to a file it doesn't have".to_owned(),
            "No worked example".to_owned(),
            format!("Idle cost is over {MAX_IDLE_TOKENS} tokens"),
        ]
    );
}

#[test]
fn the_picker_suggests_the_most_used_skills_that_fail_a_quality_check() {
    let picker = picker_for(&[
        ("api-design", (0, 0), &[QualityCheck::SaysWhen]),
        ("agents-sdk", (3, 3), &[]),
        (
            "commit-message",
            (41, 60),
            &[QualityCheck::HasExample, QualityCheck::SaysWhen],
        ),
        ("sql-review", (9, 12), &[QualityCheck::HasExample]),
        ("code-review", (27, 30), &[]),
    ]);
    assert_eq!(
        lines(&picker.suggested),
        [
            (
                "commit-message",
                "Used 41 times this week. Doesn't say when to use it"
            ),
            ("code-review", "Used 27 times this week"),
            ("sql-review", "Used 9 times this week. No worked example"),
        ],
        "two fail a check; the most used other fills the third place"
    );
    assert_eq!(
        lines(&picker.all),
        [
            ("agents-sdk", "Used 3 times this week"),
            ("api-design", "Not used this month"),
        ],
        "a skill not used this month is never suggested, even when it fails a check"
    );
    assert_eq!(
        picker.lead,
        "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a \
         first result in about 10 minutes."
    );

    let failing_first = picker_for(&[
        ("most-used", (50, 50), &[]),
        ("says-what", (5, 5), &[QualityCheck::SaysWhat]),
        ("bad-name", (0, 9), &[QualityCheck::NameFormat]),
        ("first-person", (0, 2), &[QualityCheck::ThirdPerson]),
        ("no-example", (0, 1), &[QualityCheck::HasExample]),
    ]);
    assert_eq!(
        lines(&failing_first.suggested),
        [
            (
                "says-what",
                "Used 5 times this week. Doesn't say what it does"
            ),
            (
                "bad-name",
                "Used 9 times this month. Name isn't lowercase words joined by hyphens"
            ),
            (
                "first-person",
                "Used 2 times this month. Description isn't in the third person"
            ),
        ],
        "at most 3, failing a check before used more"
    );
    assert_eq!(
        failing_first
            .all
            .iter()
            .map(|row| row.name.as_ref())
            .collect::<Vec<_>>(),
        ["most-used", "no-example"]
    );

    let unused = picker_for(&[("quiet", (0, 0), &[QualityCheck::SaysWhen])]);
    assert_eq!(unused.suggested, []);
    assert_eq!(lines(&unused.all), [("quiet", "Not used this month")]);

    let by_usage = picker_for(&[
        ("alpha", (0, 0), &[]),
        ("s1", (20, 20), &[]),
        ("s2", (15, 15), &[]),
        ("s3", (10, 10), &[]),
        ("zebra", (2, 2), &[]),
        ("middle", (0, 5), &[]),
    ]);
    assert_eq!(
        by_usage
            .all
            .iter()
            .map(|row| row.name.as_ref())
            .collect::<Vec<_>>(),
        ["zebra", "middle", "alpha"],
        "All skills is ordered by recent usage descending, then alphabetically"
    );
}

#[test]
fn the_inspector_reads_its_footer_and_try_columns() {
    let mut first = card(
        summary(
            Some(92),
            None,
            vec![case("asks", 3, None, CaseChange::NoBaseline)],
        ),
        true,
    );
    first.tries = vec![comparison("asks", HarnessId::ClaudeCode, 1)];
    first.took = Some(RunTook {
        duration_ms: 540_000,
        tokens: 130_400,
    });
    // 20 measured tasks of a minute and 20k tokens each: enough for one figure.
    let stats = TrialStats {
        rows: vec![engine::eval_estimate::TrialStatsRow {
            resource_id: first.resource_id.clone(),
            harness: HarnessId::ClaudeCode,
            model: "haiku".to_owned(),
            kind: domain::eval_suite::TrialKind::Task,
            sums: engine::eval_estimate::TrialSums {
                trials: 20,
                duration_ms: 20 * 60_000,
                token_trials: 20,
                tokens: 20 * 20_000,
            },
        }],
    };
    let inspector = inspector(
        &first,
        3 * 60_000,
        &setup(&[(HarnessId::ClaudeCode, "haiku")]),
        &stats,
        &PageRuns::idle(),
    );
    assert_eq!(
        inspector.took,
        Some(SharedString::from("Took 9 min, 130k tokens"))
    );
    assert_eq!(
        inspector
            .run_env
            .iter()
            .map(|item| item.label.as_ref())
            .collect::<Vec<_>>(),
        ["Claude Code, haiku"],
        "harness and model sit in the top-right metadata"
    );
    assert_eq!(inspector.result_label, None);
    assert_eq!(inspector.version.as_deref(), Some("v6"));
    assert_eq!(inspector.ran_at.as_deref(), Some("3 minutes ago"));
    assert_eq!(inspector.duration.as_deref(), Some("9 min"));
    assert_eq!(inspector.tokens.as_deref(), Some("130k"));
    assert!(
        inspector.footer.is_empty(),
        "no orphaned footer when not started by an agent"
    );
    assert_eq!(inspector.region_label.as_ref(), "frontend-design evals");
    assert_eq!(inspector.this_version.as_ref(), "This version (v6)");
    assert_eq!(inspector.baseline.as_ref(), "v5");
    assert_eq!(
        inspector.tries[0].current,
        [TryColumn {
            passed: true,
            outcome: "Passed".to_owned(),
            steps: Vec::new(),
        }]
    );
    assert_eq!(
        inspector.tile.map(|tile| tile.label),
        Some(SharedString::from(
            "Score 92 out of 100, Great, \u{2212}5 on v5"
        ))
    );
}

#[test]
fn a_run_s_end_and_a_failed_change_read_as_notices() {
    let finished = |status, trials| {
        Ok(EvalRunFinished {
            status,
            trials,
            check: engine::eval_checks::CheckResult::NotCompared,
            subject: engine::eval_checks::RunSubject::Head,
            took: RunTook {
                duration_ms: 1_425_000,
                tokens: 410_000,
            },
        })
    };
    let said = |finished: &Result<EvalRunFinished, EvalRunFailure>| {
        finish_notice(finished).map(|notice| {
            (
                notice.message.to_string(),
                notice.detail.map(|detail| detail.to_string()),
            )
        })
    };
    let plain = |message: &str| Some((message.to_owned(), None));
    assert_eq!(
        said(&finished(EvalRunStatus::Done, 39)),
        plain("Took 24 min, 410k tokens")
    );
    assert_eq!(finish_notice(&finished(EvalRunStatus::Cancelled, 7)), None);
    assert_eq!(
        said(&Err(EvalRunFailure {
            kind: runtime::evals::run::EvalRunFailureKind::Plan,
            detail: "this version has no cases: add them under evals/".to_owned(),
        })),
        plain("The run couldn't start: this version has no cases: add them under evals/.")
    );
    // No harness names why each can't run.
    assert_eq!(
        said(&Err(EvalRunFailure {
            kind: runtime::evals::run::EvalRunFailureKind::NoHarness {
                reasons: vec![
                    "Codex isn't installed".to_owned(),
                    "Claude Code 2.0.1 is older than 2.1.0, the oldest version it runs on"
                        .to_owned(),
                ],
            },
            detail: "no harness here can run the cases".to_owned(),
        })),
        plain(
            "No AI harness can run this eval: Codex isn't installed, and Claude Code 2.0.1 \
             is older than 2.1.0, the oldest version it runs on."
        )
    );
    // A run that began and then couldn't save says it stopped, not that it couldn't
    // start; the Library's own words stay under Details.
    assert_eq!(
        said(&Err(EvalRunFailure {
            kind: runtime::evals::run::EvalRunFailureKind::NotSaved,
            detail: "the run's results couldn't be saved: eval run 3f2 is interrupted".to_owned(),
        })),
        Some((
            "The run stopped: Kitling couldn't save its results.".to_owned(),
            Some("the run's results couldn't be saved: eval run 3f2 is interrupted".to_owned())
        ))
    );
    assert_eq!(
        said(&Err(EvalRunFailure {
            kind: runtime::evals::run::EvalRunFailureKind::Skill,
            detail: "evals/asks/prompt.md is empty".to_owned(),
        }))
        .map(|(message, _)| message),
        Some("Kitling can't read this eval.".to_owned())
    );
    assert_eq!(
        said(&Err(EvalRunFailure {
            kind: runtime::evals::run::EvalRunFailureKind::ModelRefused(
                engine::eval_run::ModelRefusal {
                    harness: HarnessId::ClaudeCode,
                    model: "sonet".to_owned(),
                }
            ),
            detail: "Claude Code doesn't know the model sonet".to_owned(),
        })),
        plain("Claude Code doesn't know the model “sonet”.")
    );
    assert_eq!(
        said(&Err(EvalRunFailure {
            kind: runtime::evals::run::EvalRunFailureKind::UpToDate,
            detail: "up to date: every case already ran on this version".to_owned(),
        })),
        plain("Up to date: every case already ran on this version.")
    );
    assert_eq!(
        change_failed(LibraryMutationSubmissionError::LibraryBusy),
        "Kitling couldn't make that change. Your Library is busy. Try again in a moment."
    );
}

#[test]
fn estimates_round_and_took_says_what_it_measured() {
    let minutes = |low: u64, high: u64| {
        about_duration(
            Duration::from_secs(low * 60),
            Duration::from_secs(high * 60),
        )
    };
    assert_eq!(
        about_duration(Duration::from_secs(20), Duration::from_secs(29)),
        "under 1 min",
        "never \"about under 1 min\""
    );
    assert_eq!(
        about_duration(Duration::from_secs(20), Duration::from_secs(150)),
        "up to 3 min"
    );
    assert_eq!(minutes(4, 6), "about 4–6 min");
    assert_eq!(minutes(9, 14), "about 9–15 min");
    assert_eq!(minutes(10, 12), "about 10 min");
    assert_eq!(minutes(44, 66), "about 45 min–1 h");
    assert_eq!(minutes(80, 120), "about 1 h 15 min–2 h");
    assert_eq!(token_range(466_000, 699_000), "470k–700k");
    assert_eq!(token_range(18_400, 18_400), "18k");
    assert_eq!(token_range(1_234_567, 1_851_000), "1.2M–1.9M");
    assert_eq!(
        took(RunTook {
            duration_ms: 42_000,
            tokens: 18_400,
        }),
        "Took 42 s, 18.4k tokens"
    );
    assert_eq!(
        took(RunTook {
            duration_ms: 3_900_000,
            tokens: 1_250_000,
        }),
        "Took 1 h 5 min, 1.3M tokens"
    );
}

#[test]
fn an_unmeasured_model_names_the_model_it_was_estimated_from() {
    let card = card(summary(Some(86), None, Vec::new()), false);
    let stats = TrialStats {
        rows: vec![engine::eval_estimate::TrialStatsRow {
            resource_id: card.resource_id.clone(),
            harness: HarnessId::ClaudeCode,
            model: "opus".to_owned(),
            kind: domain::eval_suite::TrialKind::Task,
            sums: engine::eval_estimate::TrialSums {
                trials: 4,
                duration_ms: 4 * 90_000,
                token_trials: 4,
                tokens: 4 * 25_000,
            },
        }],
    };
    let popover = run_popover::run_popover(
        &card,
        &run_popover::RunChoices::opening(&card, &[HarnessId::ClaudeCode]),
        &setup(&[(HarnessId::ClaudeCode, "sonnet")]),
        &stats,
        None,
    );
    assert_eq!(
        popover.estimate.as_deref(),
        Some("About 10–20 min, about 200k–300k tokens")
    );
    assert!(
        popover
            .notes
            .iter()
            .any(|note| note == "No trials on sonnet yet: estimated from opus."),
        "{:?}",
        popover.notes
    );
}

#[test]
fn a_run_an_agent_started_names_the_agent_and_its_spend() {
    assert_eq!(started_by("agent:claude-code"), "Started by Claude");
    assert_eq!(started_by("agent:codex-mcp-client"), "Started by Codex");
    assert_eq!(
        started_by_line("agent:claude-code", 412_300),
        "Started by Claude, 412k tokens."
    );
    let mut card = card(summary(Some(86), None, Vec::new()), true);
    let claude = setup(&[(HarnessId::ClaudeCode, "haiku")]);
    let own = footer(&card, 60_000, &claude);
    assert!(own.iter().all(|line| !line.text.contains("Started by")));
    card.started_by_agent = Some(("agent:claude-code".to_owned(), 1_250_000));
    let lines = footer(&card, 60_000, &claude);
    assert_eq!(lines.len(), own.len() + 1);
    assert_eq!(lines[0].text.as_ref(), "Started by Claude, 1.3M tokens.");
}

#[test]
fn a_queued_run_reads_when_it_starts_and_can_be_cancelled() {
    use chrono::Offset as _;
    let queued_card = card(summary(Some(86), None, Vec::new()), true);
    let queued = [(
        queued_card.resource_id.clone(),
        Some(Duration::from_mins(6)),
    )];
    let runs = PageRuns {
        current: None,
        queued: &queued,
        checks_stopped: &NO_CHECK_STOPPED,
        zone: chrono::Utc.fix(),
    };
    let inspector = inspector(
        &queued_card,
        0,
        &RunSetup::default(),
        &TrialStats::default(),
        &runs,
    );
    assert_eq!(
        inspector.queued,
        Some(QueuedLine {
            line: "Queued, starts in about 6 min".into(),
            cancel: "Cancel".into(),
            cancel_label: format!("Cancel the queued run of {}", queued_card.name).into(),
        })
    );
}

#[test]
fn turning_an_automatic_run_on_says_what_each_run_does_and_costs() {
    let mut tested = card(summary(Some(86), None, Vec::new()), true);
    tested.head_regression_cases = tested.cases.iter().map(|case| case.id.clone()).collect();
    let claude = setup(&[(HarnessId::ClaudeCode, "sonnet")]);
    let stats = TrialStats::default();
    let on_save = automatic_run_ask(&tested, CheckKind::OnSave, &claude, &stats);
    assert_eq!(on_save.title, "Run after each save");
    assert_eq!(
        on_save.does,
        "Runs the cases v6 passed every time, as a quick check in Claude Code (sonnet)."
    );
    assert_eq!(on_save.costs.as_deref(), Some(AUTOMATIC_RUN_COSTS));
    let before = automatic_run_ask(&tested, CheckKind::BeforeUpdate, &claude, &stats);
    assert_eq!(before.title, "Run before updates apply");
    assert_eq!(
        before.does,
        "Runs the cases v6 passed every time on each incoming update, as a quick check in \
         Claude Code (sonnet)."
    );
    tested.head_regression_cases.clear();
    assert_eq!(
        automatic_run_ask(&tested, CheckKind::OnSave, &claude, &stats).does,
        "Runs every case, as a quick check in Claude Code (sonnet)."
    );
}

const AUTOMATIC_RUN_COSTS: &str = "About 5 min and 75k tokens each time";

#[gpui::test]
fn an_automatic_run_says_which_version_it_checks(cx: &mut gpui::TestAppContext) {
    use crate::routes::evals::run_strip::tests::{live_run, shown};
    use domain::eval_run::EvalTrigger;
    let tested = card(summary(Some(86), None, Vec::new()), true);
    let checked = |trigger, cx: &mut gpui::TestAppContext| {
        let runs = shown(&tested, live_run(false), trigger, cx);
        runs.read_with(cx, |runs, _| {
            let run = runs.current().unwrap_or_else(|| panic!("a run is shown"));
            let version = checked_version(&tested, run);
            (
                version,
                crate::routes::evals::run_strip::running_row(
                    run,
                    version,
                    4 * 60_000,
                    chrono::FixedOffset::east_opt(0).unwrap_or_else(|| panic!("UTC")),
                ),
            )
        })
    };
    assert_eq!(
        checked(EvalTrigger::OnSave, cx),
        (Some(6), "Checking v6, 4 min left".to_owned())
    );
    assert_eq!(
        checked(EvalTrigger::BeforeUpdate, cx),
        (Some(7), "Checking v7, 4 min left".to_owned())
    );
    assert_eq!(
        checked(EvalTrigger::Manual, cx),
        (None, "Running, 4 min left".to_owned())
    );
}

#[test]
fn a_held_update_notifies_that_it_didnt_apply() {
    let mut held = card(summary(Some(86), None, Vec::new()), true);
    held.update_waiting = Some(engine::upstream::PauseReason::Regressed);
    held.update_check_failing = Some(2);
    assert_eq!(
        finish_notification(&held),
        (
            "frontend-design: the update didn't apply".to_owned(),
            "v7 fails 2 cases v6 passed.".to_owned()
        )
    );
    held.update_waiting = Some(engine::upstream::PauseReason::TooClose);
    let (title, body) = finish_notification(&held);
    assert_eq!(title, "frontend-design: the update didn't apply");
    assert!(body.starts_with("Too close to call. "), "{body}");
}

#[test]
fn passed_lists_no_skill_whose_cases_failed() {
    let listed = |score: u32, quick_check: bool| {
        let mut summary = summary(Some(score), None, Vec::new());
        summary.quick_check = quick_check;
        let row = row(
            &named("review", card(summary, false)),
            EvalGroup::Tested,
            0,
            None,
        );
        OverviewFilter::Passed.matches(&row)
    };
    assert!(listed(90, false));
    assert!(!listed(0, false), "a first run where everything failed");
    assert!(listed(100, true));
    assert!(!listed(80, true), "a quick check with a failed trial");
}
