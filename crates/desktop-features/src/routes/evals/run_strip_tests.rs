use std::time::Duration;

use super::*;

#[test]
fn time_left_reads_in_whole_minutes_rounded_up() {
    let table = [
        (20, "1 min", "1 minute"),
        (240, "4 min", "4 minutes"),
        (241, "5 min", "5 minutes"),
        (3_600, "1 h", "1 hour"),
        (4_200, "1 h 10 min", "1 hour 10 minutes"),
    ];
    for (seconds, short, long) in table {
        let left = Duration::from_secs(seconds);
        assert_eq!(
            (short_time(left).as_str(), long_time(left).as_str()),
            (short, long),
            "{seconds} s"
        );
    }
}

#[gpui::test]
fn the_sidebar_says_a_run_is_going_its_time_left_or_why_it_waits(cx: &mut gpui::TestAppContext) {
    let read =
        |live, now_ms, pause, cx: &mut gpui::TestAppContext| read_run(live, now_ms, pause, cx).2;
    assert_eq!(
        read(live_run(false), FOUR_MIN, None, cx),
        SidebarRun {
            time: Some("4 min".to_owned()),
            label: "Evals, a run is going, about 4 minutes left".to_owned(),
            paused: false,
        }
    );
    assert_eq!(
        read(live_run(false), 60 * 60_000, None, cx),
        SidebarRun {
            time: None,
            label: "Evals, a run is going, taking longer than usual".to_owned(),
            paused: false,
        }
    );
    let mut starting = live_run(false);
    starting.started_at_ms = None;
    assert_eq!(
        read(starting, FOUR_MIN, None, cx),
        SidebarRun {
            time: None,
            label: "Evals, a run is going".to_owned(),
            paused: false,
        }
    );
    assert_eq!(
        read(live_run(false), FOUR_MIN, Some(limit()), cx),
        SidebarRun {
            time: Some("Paused".to_owned()),
            label: "Evals, a run is paused: Claude Code usage limit. Resumes at 15:00".to_owned(),
            paused: true,
        }
    );
    assert_eq!(LONGER_THAN_USUAL, "Taking longer than usual.");
}

/// Claude Code's usage limit, resetting at 15:00 UTC on the test's day.
fn limit() -> RunPause {
    RunPause::UsageLimit {
        harness: HarnessId::ClaudeCode,
        resumes_at_ms: 15 * 60 * 60_000,
    }
}

fn utc() -> chrono::FixedOffset {
    use chrono::Offset as _;
    chrono::Utc.fix()
}

/// Commit Message's run as the strip tests see it: three cases, two trials each per harness,
/// started at 0; Claude Code ended a passing trigger and task trial and one failing
/// `follows-conventional-commits`, and with `codex` Codex ended the trigger and that failure.
pub(in crate::routes::evals) fn live_run(codex: bool) -> desktop_app::eval_runs::LiveRun {
    use domain::eval_result::{Arm, GraderFailure, TrialOutcome};
    use domain::eval_run::TryStepKind;
    use domain::eval_suite::TrialKind;
    use engine::eval_estimate::{Parallelism, PlannedGroup, PlannedWork, TrialStats};
    use engine::eval_trial::TryStep;

    let mut harnesses = vec![(HarnessId::ClaudeCode, "haiku")];
    if codex {
        harnesses.push((HarnessId::Codex, "gpt-5"));
    }
    let ended = |harness, case: &str, kind, outcome, tokens| FinishedTrial {
        arm: Arm::NoSkill,
        harness,
        case_id: CaseId::try_new(case).unwrap_or_else(|error| panic!("{error:?}")),
        trial_no: 1,
        kind,
        outcome,
        tokens: Some(tokens),
        duration_ms: 50_000,
        steps: vec![TryStep {
            exit_code: Some(0),
            kind: TryStepKind::Command,
            text: "git diff --staged".to_owned(),
        }],
    };
    let failed = || TrialOutcome::Fail {
        failed: vec![GraderFailure {
            check: "the subject follows Conventional Commits".to_owned(),
            observed: "the subject has no type prefix".to_owned(),
        }],
    };
    let mut finished = Vec::new();
    for (harness, _) in &harnesses {
        finished.push(ended(
            *harness,
            "skips-a-css-question",
            TrialKind::ShouldNotLoad,
            TrialOutcome::Pass,
            4_000,
        ));
        finished.push(ended(
            *harness,
            "follows-conventional-commits",
            TrialKind::Task,
            failed(),
            12_000,
        ));
    }
    finished.insert(
        1,
        ended(
            HarnessId::ClaudeCode,
            "writes-from-staged-changes",
            TrialKind::Task,
            TrialOutcome::Pass,
            9_000,
        ),
    );
    let mut live = desktop_app::eval_runs::LiveRun::new(
        RunDepth::Standard,
        Parallelism::ONE_PER_HARNESS,
        TrialStats::default(),
    );
    live.started_at_ms = Some(0);
    live.planned = PlannedWork {
        groups: harnesses
            .iter()
            .flat_map(|(harness, model)| {
                [(TrialKind::ShouldNotLoad, 2), (TrialKind::Task, 4)].map(|(kind, trials)| {
                    PlannedGroup {
                        harness: *harness,
                        model: Some((*model).to_owned()),
                        kind,
                        trials,
                        judge_calls: 0,
                    }
                })
            })
            .collect(),
        confirm_up_to: 0,
    };
    live.pass = Some((RunPass::First, 3));
    live.finished = finished;
    live
}

/// `live` shown as a run on `card`'s skill that `trigger` started, in runs no Library backs.
pub(in crate::routes::evals) fn shown(
    card: &EvalSkillCard,
    live: desktop_app::eval_runs::LiveRun,
    trigger: domain::eval_run::EvalTrigger,
    cx: &mut gpui::TestAppContext,
) -> gpui::Entity<desktop_app::eval_runs::EvalRuns> {
    use gpui::AppContext as _;
    let library: std::rc::Rc<dyn desktop_app::eval_runs::EvalLibrary> = std::rc::Rc::new(
        super::super::evals_view::tests::StartRecorder(std::rc::Rc::default()),
    );
    let resource_id = card.resource_id.clone();
    cx.update(|cx| {
        cx.new(|cx| {
            let mut runs = desktop_app::eval_runs::EvalRuns::new(library, cx);
            runs.show_run(
                resource_id,
                domain::eval_run::EvalRunId::try_new("run-1")
                    .unwrap_or_else(|error| panic!("{error:?}")),
                live,
                trigger,
                cx,
            );
            runs
        })
    })
}

/// The strip, row and sidebar item of `live` on a tested card as of `now_ms`, paused for
/// `pause` when given; times read in UTC.
fn read_run(
    live: desktop_app::eval_runs::LiveRun,
    now_ms: i64,
    pause: Option<RunPause>,
    cx: &mut gpui::TestAppContext,
) -> (Option<(RunningStrip, Vec<TryModel>)>, String, SidebarRun) {
    use crate::routes::evals::evals_presenters::tests::{card, summary};
    let card = card(summary(Some(86), None, Vec::new()), false);
    let runs = shown(&card, live, domain::eval_run::EvalTrigger::Manual, cx);
    runs.update(cx, |runs, cx| runs.show_paused(pause, now_ms, cx));
    runs.read_with(cx, |runs, _| {
        let run = runs
            .current()
            .unwrap_or_else(|| panic!("the shown run is current"));
        (
            running_strip(&card, run, now_ms, utc(), 2),
            running_row(run, None, now_ms, utc()),
            sidebar_run(run, now_ms, utc()),
        )
    })
}

const FOUR_MIN: i64 = 4 * 60_000;

#[gpui::test]
fn the_run_strip_counts_once_and_lists_each_failure_as_it_lands(cx: &mut gpui::TestAppContext) {
    let (strip, row, _) = read_run(live_run(false), FOUR_MIN, None, cx);
    let (strip, tries) = strip.unwrap_or_else(|| panic!("the person's run has a strip"));
    assert_eq!(
        strip,
        RunningStrip {
            announcement: "Standard of frontend-design started.".into(),
            line: "Standard · 3 of 6 trials".into(),
            paused: false,
            pause_note: None,
            time: Some("about 4 min left".into()),
            percent: 50,
            passed: Some("2 passed".into()),
            failed: Some("1 failed".into()),
            tokens: Some("· 25k tokens so far".into()),
            so_far: None,
            harnesses: None,
            failures: vec![FailureGroup {
                case_id: CaseId::try_new("follows-conventional-commits")
                    .unwrap_or_else(|error| panic!("{error:?}")),
                name: "follows conventional commits".to_owned(),
                reasons: vec!["The subject has no type prefix.".to_owned()],
                try_index: Some(2),
            }],
        }
    );
    assert_eq!(row, "Running · 4 min left");
    assert_eq!(
        tries
            .iter()
            .map(|tries| (tries.title.as_ref(), tries.current.len()))
            .collect::<Vec<_>>(),
        [("follows conventional commits · Claude Code", 1)]
    );
}

#[gpui::test]
fn several_harnesses_count_each_and_name_the_harness_of_each_failure(
    cx: &mut gpui::TestAppContext,
) {
    let (strip, _, _) = read_run(live_run(true), FOUR_MIN, None, cx);
    let (strip, tries) = strip.unwrap_or_else(|| panic!("the person's run has a strip"));
    assert_eq!(
        (
            strip.line.as_ref(),
            strip.harnesses.as_deref(),
            strip.failed.as_deref()
        ),
        (
            "Standard · 5 of 12 trials",
            Some("Claude Code 3 of 6 · Codex 2 of 6"),
            Some("2 failed")
        )
    );
    assert_eq!(
        strip
            .failures
            .iter()
            .map(|group| group.reasons.clone())
            .collect::<Vec<_>>(),
        [vec![
            "Claude Code: The subject has no type prefix.".to_owned(),
            "Codex: The subject has no type prefix.".to_owned(),
        ]],
        "one case failing in both harnesses is one failure"
    );
    assert_eq!(
        tries
            .iter()
            .map(|tries| tries.title.as_ref())
            .collect::<Vec<_>>(),
        [
            "follows conventional commits · Claude Code",
            "follows conventional commits · Codex"
        ]
    );
}

#[gpui::test]
fn a_later_pass_keeps_counting_and_a_long_run_stops_guessing(cx: &mut gpui::TestAppContext) {
    let mut confirming = live_run(false);
    confirming.pass = Some((RunPass::Confirm, 2));
    let (strip, row, _) = read_run(confirming, 60 * 60_000, None, cx);
    let (strip, _) = strip.unwrap_or_else(|| panic!("the person's run has a strip"));
    assert_eq!(
        (strip.line.as_ref(), strip.time.as_deref(), row.as_str()),
        (
            "Confirming 2 changed cases · 3 of 6 trials",
            Some(LONGER_THAN_USUAL),
            "Running · taking longer than usual"
        )
    );

    let mut starting = live_run(false);
    starting.pass = None;
    let (strip, row, _) = read_run(starting, FOUR_MIN, None, cx);
    let (strip, tries) = strip.unwrap_or_else(|| panic!("the person's run has a strip"));
    assert_eq!(
        (strip.line.as_ref(), strip.time, strip.percent, tries.len()),
        ("Starting…", None, 0, 0)
    );
    assert_eq!(row, "Running…");
}

#[test]
fn the_last_result_says_which_version_and_when() {
    use crate::routes::evals::evals_presenters::tests::{card, summary};
    let mut card = card(summary(Some(86), None, Vec::new()), false);
    assert_eq!(
        last_result(&card, 3 * 24 * 60 * 60_000).as_deref(),
        Some("Last result · v6, 3 days ago")
    );
    card.head_tested = false;
    assert_eq!(
        last_result(&card, 0),
        None,
        "an untested head has no last result"
    );
}

/// A paused run (E7) says where it stopped and why, says what it waits for when the line
/// doesn't, shows its counts so far and no time left, and its announcement is the pause.
#[gpui::test]
fn a_paused_run_says_where_it_stopped_why_and_what_it_waits_for(cx: &mut gpui::TestAppContext) {
    let (strip, row, _) = read_run(live_run(false), FOUR_MIN, Some(limit()), cx);
    let (strip, _) = strip.unwrap_or_else(|| panic!("the person's run has a strip"));
    let line = "Paused at 3 of 6 trials: Claude Code usage limit. Resumes at 15:00.";
    assert_eq!(
        (
            strip.line.as_ref(),
            strip.announcement.as_ref(),
            strip.paused,
            strip.pause_note.as_deref(),
            strip.time.as_deref(),
            strip.so_far.as_deref(),
        ),
        (
            line,
            line,
            true,
            None,
            None,
            Some("Triggers 1 of 1 so far · Task 1 of 2 so far"),
        )
    );
    assert_eq!(row, "Paused · resumes 15:00");

    let table = [
        (
            RunPause::SignedOut {
                harness: HarnessId::ClaudeCode,
            },
            "Paused at 3 of 6 trials: Claude Code is signed out.",
            Some("Resumes on its own once Claude Code is signed in again."),
            "Paused · Claude Code signed out",
        ),
        (
            RunPause::Budget { used: 25_000 },
            "Paused at 3 of 6 trials: token budget reached.",
            Some("Raise the token budget in Settings › Evals to go on."),
            "Paused · token budget reached",
        ),
    ];
    for (pause, line, note, expected_row) in table {
        let (strip, row, _) = read_run(live_run(false), FOUR_MIN, Some(pause), cx);
        let (strip, _) = strip.unwrap_or_else(|| panic!("the person's run has a strip"));
        assert_eq!(
            (
                strip.line.as_ref(),
                strip.pause_note.as_deref(),
                row.as_str()
            ),
            (line, note, expected_row)
        );
    }
}

#[test]
fn a_queued_run_says_when_it_starts_and_after_what() {
    assert_eq!(
        queued_row(Some(Duration::from_secs(330))),
        "Queued · starts in about 6 min"
    );
    assert_eq!(queued_row(None), "Queued");
    assert_eq!(
        starts_after("api-design", Some(Duration::from_secs(330))),
        "Starts after api-design, in about 6 min."
    );
    assert_eq!(starts_after("api-design", None), "Starts after api-design.");
    assert_eq!((QUEUED, CANCEL_QUEUED), ("Queued", "Cancel"));
}

#[test]
fn time_left_leaves_out_the_time_a_run_was_paused() {
    let resource = domain::identifiers::ResourceId::try_new("frontend-design")
        .unwrap_or_else(|error| panic!("{error}"));
    let going = live_run(false);
    let mut paused = live_run(false);
    let limit = Some(RunPause::Budget { used: 400_000 });
    paused.pause(limit.as_ref(), 60_000);
    paused.pause(None, 60_000 + 30 * 60_000);
    assert_eq!(
        paused.time_left(&resource, FOUR_MIN + 30 * 60_000),
        going.time_left(&resource, FOUR_MIN)
    );
    // While it waits, the clock doesn't run down its time left.
    let mut waiting = live_run(false);
    waiting.pause(limit.as_ref(), FOUR_MIN);
    assert_eq!(
        waiting.time_left(&resource, FOUR_MIN + 30 * 60_000),
        going.time_left(&resource, FOUR_MIN)
    );
}
