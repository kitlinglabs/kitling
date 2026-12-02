//! The person's run while it goes, in words (docs/evals-plan.md, E6, E7 and E8): the run strip
//! ("Quick check · 7 of 13 trials", "about 4 min left", the counts so far and each failure as
//! it lands), a paused run's line ("Paused at 7 of 13 trials: Claude Code usage limit. Resumes
//! at 15:00."), the list row ("Running · 4 min left", "Paused · resumes 15:00", "Queued · starts
//! in about 6 min"), and the sidebar's Evals item.
//!
//! One count across the run: a later pass (a third trial where two disagree, confirm trials)
//! adds to it and it never restarts at 1. Past 1.5 times its estimate a run says it is taking
//! longer than usual instead of a time left. The strip's live region says only that the run
//! started, that it paused (and why), and, from the page's notice, that it ended.

use std::time::Duration;

use desktop_app::eval_runs::{EvalRun, LiveRun};
use domain::eval_result::{InfrastructureReason, TrialOutcome};
use domain::eval_suite::CaseId;
use domain::eval_suite::TrialKind;
use domain::harness::HarnessId;
use engine::eval_estimate::TimeLeft;
use engine::eval_overview::{EvalSkillCard, TryView};
use engine::eval_run::{RunDepth, RunPass, RunPause};
use gpui::SharedString;
use runtime::evals::FinishedTrial;
use runtime::harness_catalog::display_name;

use super::evals_presenters::{
    FailureGroup, RUNNING, STARTING, TryModel, case_prompt, case_tag, failure_reason,
    result_in_short, try_column, try_title,
};
use crate::features::relative_time::{AgoStyle, ago};
use crate::routes::usage::usage_presenters::short_count;

/// Said instead of a time left once a run is past 1.5 times its estimate.
pub(super) const LONGER_THAN_USUAL: &str = "Taking longer than usual.";
/// The strip's time while a first run has nothing measured to count down from.
pub(super) const ROUGH_TIME: &str = "First run: time is a rough guess";

/// Whether `run`'s time left is only a guess: nothing like it was measured before, and none of
/// its trials has finished yet.
fn rough(run: &EvalRun) -> bool {
    run.live.as_ref().is_some_and(|live| {
        live.finished.is_empty()
            && engine::eval_estimate::estimate(
                &live.planned,
                &live.stats,
                &run.resource_id,
                live.parallelism,
            )
            .measured
                == engine::eval_estimate::Measured::None
    })
}
/// The failures heading while a run goes.
pub(super) const FAILED_SO_FAR: &str = "Failed so far";

/// The run strip of the person's run, every line in words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunningStrip {
    /// What the strip's live region says: only when the run starts and when it pauses (and,
    /// from the page's notice, when it ends), never each trial.
    pub(super) announcement: SharedString,
    /// "Quick check · 7 of 13 trials", "Confirming 2 changed cases · 15 of 18 trials", or while
    /// paused "Paused at 7 of 13 trials: Claude Code usage limit. Resumes at 15:00.".
    pub(super) line: SharedString,
    /// Whether the run waits ([`Self::line`] says why): a pause glyph instead of the spinner.
    pub(super) paused: bool,
    /// Under a pause, what makes it go on: "Resumes on its own once Claude Code is signed in
    /// again."; `None` while it goes, or when the line says it.
    pub(super) pause_note: Option<SharedString>,
    /// "about 4 min left", or "Taking longer than usual."; `None` until it can be said, and
    /// while paused.
    pub(super) time: Option<SharedString>,
    /// Trials finished of those planned so far, 0 to 100.
    pub(super) percent: u8,
    /// "5 passed"; `None` before a trial ends.
    pub(super) passed: Option<SharedString>,
    /// "1 failed"; `None` while none failed.
    pub(super) failed: Option<SharedString>,
    /// "· 46k tokens so far"; `None` before a trial reports tokens.
    pub(super) tokens: Option<SharedString>,
    /// While paused: "Triggers 5 of 6 so far · Task 1 of 1 so far"; no score until it ends.
    pub(super) so_far: Option<SharedString>,
    /// "Claude Code 18 of 33 · Codex 13 of 33" when it runs in several harnesses.
    pub(super) harnesses: Option<SharedString>,
    /// Each failing case as it lands, See a trial opening its trials (`try_index` counts from
    /// the inspector's own tries).
    pub(super) failures: Vec<FailureGroup>,
}

/// When a paused run goes on, as a clock time in `zone`: "15:00".
pub(super) fn clock_time(at_ms: i64, zone: chrono::FixedOffset) -> String {
    chrono::DateTime::from_timestamp_millis(at_ms)
        .map_or_default(|at| at.with_timezone(&zone).format("%H:%M").to_string())
}

/// Why a run waits, after "Paused at 7 of 13 trials: ": "Claude Code usage limit. Resumes at
/// 15:00.", "Claude Code is signed out.", "token budget reached.".
fn pause_reason(pause: &RunPause, zone: chrono::FixedOffset) -> String {
    match pause {
        RunPause::UsageLimit {
            harness,
            resumes_at_ms,
        } => format!(
            "{} usage limit. Resumes at {}.",
            display_name(*harness),
            clock_time(*resumes_at_ms, zone)
        ),
        RunPause::SignedOut { harness } => format!("{} is signed out.", display_name(*harness)),
        RunPause::Budget { .. } => "token budget reached.".to_owned(),
    }
}

/// The strip's line while `pause` holds a run at `finished` of `planned` trials: "Paused at 7
/// of 13 trials: Claude Code usage limit. Resumes at 15:00."
pub(super) fn pause_line(
    pause: &RunPause,
    finished: u32,
    planned: u32,
    zone: chrono::FixedOffset,
) -> String {
    format!(
        "Paused at {finished} of {planned} {}: {}",
        if planned == 1 { "trial" } else { "trials" },
        pause_reason(pause, zone)
    )
}

/// What makes a paused run go on, when the line doesn't say: a sign-in, or a raised budget.
pub(super) fn pause_note(pause: &RunPause) -> Option<String> {
    match pause {
        RunPause::UsageLimit { .. } => None,
        RunPause::SignedOut { harness } => Some(format!(
            "Resumes on its own once {} is signed in again.",
            display_name(*harness)
        )),
        RunPause::Budget { .. } => {
            Some("Raise the token budget in Settings › Evals to go on.".to_owned())
        }
    }
}

/// The trials finished so far by kind: "Triggers 5 of 6 so far · Task 1 of 1 so far"; `None`
/// before one was graded.
fn so_far(live: &LiveRun) -> Option<String> {
    let graded = |trigger: bool| {
        let trials: Vec<&FinishedTrial> = live
            .finished
            .iter()
            .filter(|trial| (trial.kind != TrialKind::Task) == trigger)
            .filter(|trial| !matches!(trial.outcome, TrialOutcome::Infrastructure { .. }))
            .collect();
        let passed = trials
            .iter()
            .filter(|trial| trial.outcome == TrialOutcome::Pass)
            .count();
        (!trials.is_empty()).then_some((passed, trials.len()))
    };
    let counts: Vec<String> = [("Triggers", graded(true)), ("Task", graded(false))]
        .into_iter()
        .filter_map(|(name, counts)| {
            counts.map(|(passed, tries)| format!("{name} {passed} of {tries} so far"))
        })
        .collect();
    (!counts.is_empty()).then(|| counts.join(" · "))
}

/// The run strip for `run` on `card` as of `now_ms` (a resume time read in `zone`), and the
/// trials its failures open, to be listed after the inspector's `tries_before` tries; `None` for
/// a run with no live trials (an agent's run, which shows its progress line instead).
pub(super) fn running_strip(
    card: &EvalSkillCard,
    run: &EvalRun,
    now_ms: i64,
    zone: chrono::FixedOffset,
    tries_before: usize,
) -> Option<(RunningStrip, Vec<TryModel>)> {
    let live = run.live.as_ref()?;
    let depth = depth_label(live.depth);
    let started = format!("{depth} of {} started.", card.name);
    let planned = live.planned.trials();
    let finished = u32::try_from(live.finished.len()).unwrap_or(u32::MAX);
    let pause_text = run.paused.as_ref().map(|pause| {
        (
            pause_line(pause, finished, planned, zone),
            pause_note(pause),
        )
    });
    let Some((pass, cases)) = live.pass else {
        let (shown, pause_note) = pause_text.unwrap_or_else(|| (STARTING.to_owned(), None));
        return Some((
            RunningStrip {
                announcement: if run.paused.is_some() {
                    shown.clone().into()
                } else {
                    started.into()
                },
                paused: run.paused.is_some(),
                line: shown.into(),
                pause_note: pause_note.map(SharedString::from),
                time: None,
                percent: 0,
                passed: None,
                failed: None,
                tokens: None,
                so_far: None,
                harnesses: None,
                failures: Vec::new(),
            },
            Vec::new(),
        ));
    };
    let label = match pass {
        RunPass::Confirm => format!(
            "Confirming {cases} changed {}",
            if cases == 1 { "case" } else { "cases" }
        ),
        RunPass::First | RunPass::TieBreaks => depth.to_owned(),
    };
    let passed = live
        .finished
        .iter()
        .filter(|trial| trial.outcome == TrialOutcome::Pass)
        .count();
    let failed: Vec<&FinishedTrial> = live.finished.iter().filter(|trial| failed(trial)).collect();
    let tokens = live
        .finished
        .iter()
        .filter_map(|trial| trial.tokens)
        .reduce(u64::saturating_add);
    let harnesses = live.planned.harnesses();
    let several = harnesses.len() > 1;
    let (failures, tries) = failures(card, &failed, several, tries_before);
    let going = format!(
        "{label} · {finished} of {planned} {}",
        if planned == 1 { "trial" } else { "trials" }
    );
    let is_paused = pause_text.is_some();
    let (shown, pause_note, announcement) = match pause_text {
        Some((shown, note)) => (shown.clone(), note, shown),
        None => (going, None, started),
    };
    Some((
        RunningStrip {
            announcement: announcement.into(),
            line: shown.into(),
            paused: is_paused,
            pause_note: pause_note.map(SharedString::from),
            time: (!is_paused)
                .then(|| run.time_left(now_ms))
                .flatten()
                .map(|left| match left {
                    TimeLeft::About(_) if rough(run) => ROUGH_TIME.into(),
                    TimeLeft::About(left) => format!("about {} left", short_time(left)).into(),
                    TimeLeft::LongerThanUsual => LONGER_THAN_USUAL.into(),
                }),
            percent: u8::try_from(
                u64::from(finished.min(planned)) * 100 / u64::from(planned.max(1)),
            )
            .unwrap_or(100),
            passed: (!live.finished.is_empty()).then(|| format!("{passed} passed").into()),
            failed: (!failed.is_empty()).then(|| format!("{} failed", failed.len()).into()),
            tokens: tokens.map(|tokens| format!("· {} tokens so far", short_count(tokens)).into()),
            so_far: is_paused
                .then(|| so_far(live))
                .flatten()
                .map(SharedString::from),
            harnesses: several.then(|| per_harness(live, &harnesses).into()),
            failures,
        },
        tries,
    ))
}

/// The list row's status while `run` goes: "Running · 4 min left", or for an automatic run
/// checking version `checked` "Checking v4 · 2 min left" (E11); while it waits "Paused ·
/// resumes 15:00" (a resume time read in `zone`).
pub(super) fn running_row(
    run: &EvalRun,
    checked: Option<u32>,
    now_ms: i64,
    zone: chrono::FixedOffset,
) -> String {
    if let Some(pause) = &run.paused {
        return match pause {
            RunPause::UsageLimit { resumes_at_ms, .. } => {
                format!("Paused · resumes {}", clock_time(*resumes_at_ms, zone))
            }
            RunPause::SignedOut { harness } => {
                format!("Paused · {} signed out", display_name(*harness))
            }
            RunPause::Budget { .. } => "Paused · token budget reached".to_owned(),
        };
    }
    let (doing, alone) = checked.map_or_else(
        || ("Running".to_owned(), RUNNING.to_owned()),
        |version| {
            let doing = format!("Checking v{version}");
            (doing.clone(), doing)
        },
    );
    match run.time_left(now_ms) {
        Some(TimeLeft::About(_)) if rough(run) => format!("{doing} · first run"),
        Some(TimeLeft::About(left)) => format!("{doing} · {} left", short_time(left)),
        Some(TimeLeft::LongerThanUsual) => format!("{doing} · taking longer than usual"),
        None => alone,
    }
}

/// The list row's status of a run queued behind others: "Queued · starts in about 6 min", or
/// "Queued" when the runs before it can't say how long they take.
pub(super) fn queued_row(starts_in: Option<Duration>) -> String {
    starts_in.map_or_else(
        || QUEUED.to_owned(),
        |wait| format!("{QUEUED} · starts in about {}", short_time(wait)),
    )
}

/// A queued run's status in a list row and the inspector.
pub(super) const QUEUED: &str = "Queued";
/// The inspector's button that takes a queued run out of the queue.
pub(super) const CANCEL_QUEUED: &str = "Cancel";

/// Under the Run popover's estimate while another run goes: "Starts after api-design, in about
/// 6 min." (or without a time when the runs before can't say).
pub(super) fn starts_after(after: &str, wait: Option<Duration>) -> String {
    wait.map_or_else(
        || format!("Starts after {after}."),
        |wait| format!("Starts after {after}, in about {}.", short_time(wait)),
    )
}

/// Under the run going, the previous result in one muted line: "Last result 3 days ago: 68 Needs
/// work · Triggers 14/20 · Task 4/6";
/// `None` when the head has no result yet.
pub(super) fn last_result(card: &EvalSkillCard, now_ms: i64) -> Option<String> {
    let ran_at = card.ran_at_ms.filter(|_| card.head_tested)?;
    card.head.as_ref()?;
    let age = ago(ran_at, now_ms, AgoStyle::Words);
    let result = result_in_short(card);
    Some(if result.is_empty() {
        format!("Last result {age}")
    } else {
        format!("Last result {age}: {result}")
    })
}

/// The sidebar's Evals item while a run goes, off the Evals page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SidebarRun {
    /// Beside the spinner: "4 min", or "Paused"; `None` while no time left can be said.
    pub(crate) time: Option<String>,
    /// The item's accessible name: "Evals, a run is going, about 4 minutes left".
    pub(crate) label: String,
    /// Whether the run waits: a pause glyph instead of the spinner.
    pub(crate) paused: bool,
}

/// The sidebar's Evals item for `run` as of `now_ms` (a resume time read in `zone`).
#[must_use]
pub(crate) fn sidebar_run(run: &EvalRun, now_ms: i64, zone: chrono::FixedOffset) -> SidebarRun {
    if let Some(pause) = &run.paused {
        let reason = pause_reason(pause, zone);
        return SidebarRun {
            time: Some("Paused".to_owned()),
            label: format!("Evals, a run is paused: {}", reason.trim_end_matches('.')),
            paused: true,
        };
    }
    match run.time_left(now_ms) {
        Some(TimeLeft::About(left)) => SidebarRun {
            time: Some(short_time(left)),
            label: format!("Evals, a run is going, about {} left", long_time(left)),
            paused: false,
        },
        Some(TimeLeft::LongerThanUsual) => SidebarRun {
            time: None,
            label: "Evals, a run is going, taking longer than usual".to_owned(),
            paused: false,
        },
        None => SidebarRun {
            time: None,
            label: "Evals, a run is going".to_owned(),
            paused: false,
        },
    }
}

/// A run's depth as the strip names it.
const fn depth_label(depth: RunDepth) -> &'static str {
    match depth {
        RunDepth::QuickCheck => "Quick check",
        RunDepth::Standard => "Standard",
        // Finish run runs exactly the trials a stopped run is missing.
        RunDepth::Trials(_) => "Finishing the run",
    }
}

/// Whether a finished trial failed: a stopped trial (Stop run) is not a failure.
fn failed(trial: &FinishedTrial) -> bool {
    match &trial.outcome {
        TrialOutcome::Pass => false,
        TrialOutcome::Fail { .. } => true,
        TrialOutcome::Infrastructure { reason } => *reason != InfrastructureReason::Cancelled,
    }
}

/// "Claude Code 18 of 33 · Codex 13 of 33".
fn per_harness(live: &LiveRun, harnesses: &[HarnessId]) -> String {
    harnesses
        .iter()
        .map(|harness| {
            let planned: u32 = live
                .planned
                .groups
                .iter()
                .filter(|group| group.harness == *harness)
                .map(|group| group.trials)
                .sum();
            let finished = live
                .finished
                .iter()
                .filter(|trial| trial.harness == *harness)
                .count();
            format!("{} {finished} of {planned}", display_name(*harness))
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The failing cases so far, each once (the harness named when the run has several), and the
/// trials See a trial opens: one list per (case, harness), after `tries_before`.
fn failures(
    card: &EvalSkillCard,
    failed: &[&FinishedTrial],
    several: bool,
    tries_before: usize,
) -> (Vec<FailureGroup>, Vec<TryModel>) {
    let mut cells: Vec<(&CaseId, HarnessId, Vec<&FinishedTrial>)> = Vec::new();
    for trial in failed {
        match cells
            .iter_mut()
            .find(|(case_id, harness, _)| *case_id == &trial.case_id && *harness == trial.harness)
        {
            Some((_, _, trials)) => trials.push(trial),
            None => cells.push((&trial.case_id, trial.harness, vec![trial])),
        }
    }
    let mut groups: Vec<FailureGroup> = Vec::new();
    for (index, (case_id, harness, trials)) in cells.iter().enumerate() {
        let reasons = trials.iter().map(|trial| {
            let reason = failure_reason(&trial.outcome);
            if several {
                format!("{}: {reason}", display_name(*harness))
            } else {
                reason
            }
        });
        if let Some(group) = groups.iter_mut().find(|group| &group.case_id == *case_id) {
            for reason in reasons {
                if !group.reasons.contains(&reason) {
                    group.reasons.push(reason);
                }
            }
        } else {
            let mut unique: Vec<String> = Vec::new();
            for reason in reasons {
                if !unique.contains(&reason) {
                    unique.push(reason);
                }
            }
            groups.push(FailureGroup {
                case_id: (*case_id).clone(),
                name: case_prompt(card, case_id),
                tag: case_tag(card, case_id),
                reasons: unique,
                try_index: Some(tries_before + index),
            });
        }
    }
    let tries = cells
        .iter()
        .map(|(case_id, harness, trials)| TryModel {
            title: try_title(*harness).into(),
            prompt: Some(case_prompt(card, case_id).into()),
            criterion: card
                .tries
                .iter()
                .find(|tries| &tries.case_id == *case_id)
                .and_then(|tries| tries.criterion.clone())
                .map(SharedString::from),
            current: trials
                .iter()
                .map(|trial| {
                    try_column(&TryView {
                        trial_no: trial.trial_no,
                        outcome: trial.outcome.clone(),
                        steps: trial.steps.clone(),
                    })
                })
                .collect(),
            baseline: Vec::new(),
        })
        .collect();
    (groups, tries)
}

/// "4 min", "1 h 10 min": whole minutes, rounded up, never "0 min".
pub(super) fn short_time(left: Duration) -> String {
    let minutes = left.as_secs().div_ceil(60).max(1);
    if minutes < 60 {
        format!("{minutes} min")
    } else if minutes.is_multiple_of(60) {
        format!("{} h", minutes / 60)
    } else {
        format!("{} h {} min", minutes / 60, minutes % 60)
    }
}

/// "4 minutes", "1 minute", "1 hour 10 minutes": for a screen reader.
fn long_time(left: Duration) -> String {
    let minutes = left.as_secs().div_ceil(60).max(1);
    let unit = |count: u64, one: &str, many: &str| {
        format!("{count} {}", if count == 1 { one } else { many })
    };
    match (minutes / 60, minutes % 60) {
        (0, minutes) => unit(minutes, "minute", "minutes"),
        (hours, 0) => unit(hours, "hour", "hours"),
        (hours, minutes) => format!(
            "{} {}",
            unit(hours, "hour", "hours"),
            unit(minutes, "minute", "minutes")
        ),
    }
}

#[cfg(test)]
#[path = "run_strip_tests.rs"]
pub(super) mod tests;
