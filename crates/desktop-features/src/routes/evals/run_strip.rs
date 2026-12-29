//! The person's run while it goes, in words: the run strip
//! ("Quick check: 7 of 13 trials", "about 4 min left", the counts so far and each failure as
//! it lands), a paused run's line ("Paused at 7 of 13 trials: Claude Code usage limit. Resumes
//! at 15:00."), the list row ("Running, 4 min left", "Paused until 15:00", "Queued, starts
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
use runtime::evals::run::FinishedTrial;
use runtime::harness_catalog::display_name;

use super::evals_presenters::{
    FailureGroup, RUNNING, STARTING, TryModel, case_prompt, case_tag, failure_reason, try_column,
    try_title,
};
use crate::routes::usage::usage_presenters::short_count;

/// Said instead of a time left once a run is past 1.5 times its estimate.
pub(super) const LONGER_THAN_USUAL: &str = "Taking longer than usual.";
pub(super) const ROUGH_TIME: &str = "First run: time is a rough guess";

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
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum LiveCaseState {
    Failed,
    Passed,
    Pending,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct LiveCaseRow {
    pub(super) case_id: CaseId,
    pub(super) name: SharedString,
    pub(super) tag: &'static str,
    pub(super) state: LiveCaseState,
    pub(super) summary: SharedString,
    pub(super) reasons: Vec<String>,
    pub(super) try_index: Option<usize>,
    pub(super) label: SharedString,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunningStrip {
    /// What the strip's live region says: only when the run starts and when it pauses (and,
    /// from the page's notice, when it ends), never each trial.
    pub(super) announcement: SharedString,
    pub(super) line: SharedString,
    /// Left-hand heading in the progress card ("Full eval", "Quick check", "Starting", or the
    /// paused reason).
    pub(super) title: SharedString,
    /// Right-hand trial count ("3 of 6 trials") while actively running.
    pub(super) progress: Option<SharedString>,
    /// Whether the run waits ([`Self::line`] says why): a pause glyph instead of the spinner.
    pub(super) paused: bool,
    pub(super) pause_note: Option<SharedString>,
    pub(super) time: Option<SharedString>,
    pub(super) percent: u8,
    pub(super) passed: Option<SharedString>,
    pub(super) failed: Option<SharedString>,
    pub(super) tokens: Option<SharedString>,
    pub(super) so_far: Option<SharedString>,
    pub(super) harnesses: Option<SharedString>,
    pub(super) failures: Vec<FailureGroup>,
    pub(super) cases: Vec<LiveCaseRow>,
    pub(super) checked_cases: usize,
}

pub(super) fn clock_time(at_ms: i64, zone: chrono::FixedOffset) -> String {
    chrono::DateTime::from_timestamp_millis(at_ms)
        .map_or_default(|at| at.with_timezone(&zone).format("%-I:%M %p").to_string())
}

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
    (!counts.is_empty()).then(|| counts.join(", "))
}

fn starting_strip(
    card: &EvalSkillCard,
    live: &LiveRun,
    paused: bool,
    pause_text: Option<(String, Option<String>)>,
    started: String,
) -> RunningStrip {
    let (shown, pause_note) = pause_text.unwrap_or_else(|| (STARTING.to_owned(), None));
    let (live_rows, checked_cases) = live_cases(card, live, &[]);
    RunningStrip {
        announcement: if paused {
            shown.clone().into()
        } else {
            started.into()
        },
        paused,
        title: shown.clone().into(),
        progress: None,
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
        cases: live_rows,
        checked_cases,
    }
}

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
    let finished = live.finished.iter().filter(|trial| !cut_short(trial));
    let finished = u32::try_from(finished.count()).unwrap_or(u32::MAX);
    let pause_text = run.paused.as_ref().map(|pause| {
        (
            pause_line(pause, finished, planned, zone),
            pause_note(pause),
        )
    });
    let Some((pass, cases)) = live.pass else {
        return Some((
            starting_strip(card, live, run.paused.is_some(), pause_text, started),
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
    let (live_rows, checked_cases) = live_cases(card, live, &failures);
    let trials_progress = format!(
        "{finished} of {planned} {}",
        if planned == 1 { "trial" } else { "trials" }
    );
    let going = format!("{label}: {trials_progress}");
    let is_paused = pause_text.is_some();
    let (shown, title, progress, pause_note, announcement) = match pause_text {
        Some((shown, note)) => (shown.clone(), shown.clone(), None, note, shown),
        None => (going, label, Some(trials_progress), None, started),
    };
    Some((
        RunningStrip {
            announcement: announcement.into(),
            line: shown.into(),
            title: title.into(),
            progress: progress.map(Into::into),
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
            tokens: tokens.map(|tokens| format!("{} tokens", short_count(tokens)).into()),
            so_far: is_paused
                .then(|| so_far(live))
                .flatten()
                .map(SharedString::from),
            harnesses: several.then(|| per_harness(live, &harnesses).into()),
            failures,
            cases: live_rows,
            checked_cases,
        },
        tries,
    ))
}

pub(super) fn running_row(
    run: &EvalRun,
    checked: Option<u32>,
    now_ms: i64,
    zone: chrono::FixedOffset,
) -> String {
    if let Some(pause) = &run.paused {
        return match pause {
            RunPause::UsageLimit { resumes_at_ms, .. } => {
                format!("Paused until {}", clock_time(*resumes_at_ms, zone))
            }
            RunPause::SignedOut { harness } => {
                format!("Paused: {} signed out", display_name(*harness))
            }
            RunPause::Budget { .. } => "Paused: token budget reached".to_owned(),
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
        Some(TimeLeft::About(_)) if rough(run) => format!("{doing} (first run)"),
        Some(TimeLeft::About(left)) => format!("{doing}, {} left", short_time(left)),
        Some(TimeLeft::LongerThanUsual) => format!("{doing}, taking longer than usual"),
        None => alone,
    }
}

/// The list row's status of a run queued behind others: "Queued, starts in about 6 min", or
/// "Queued" when the runs before it can't say how long they take.
pub(super) fn queued_row(starts_in: Option<Duration>) -> String {
    starts_in.map_or_else(
        || QUEUED.to_owned(),
        |wait| format!("{QUEUED}, starts in about {}", short_time(wait)),
    )
}

pub(super) const QUEUED: &str = "Queued";
pub(super) const CANCEL_QUEUED: &str = crate::presenters::CANCEL;

/// Under the Run popover's estimate while another run goes: "Starts after api-design, in about
/// 6 min." (or without a time when the runs before can't say).
pub(super) fn starts_after(after: &str, wait: Option<Duration>) -> String {
    wait.map_or_else(
        || format!("Starts after {after}."),
        |wait| format!("Starts after {after}, in about {}.", short_time(wait)),
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SidebarRun {
    pub(crate) time: Option<String>,
    pub(crate) label: String,
    /// Whether the run waits: a pause glyph instead of the spinner.
    pub(crate) paused: bool,
}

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

const fn depth_label(depth: RunDepth) -> &'static str {
    match depth {
        RunDepth::QuickCheck => "Quick run",
        RunDepth::Standard => "Full eval",
        // Finish run runs exactly the trials a stopped run is missing.
        RunDepth::Trials(_) => "Finishing the run",
    }
}

/// Whether Stop ended the trial before it had an answer, so it counts neither way.
const fn cut_short(trial: &FinishedTrial) -> bool {
    matches!(
        trial.outcome,
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::Cancelled
        }
    )
}

fn failed(trial: &FinishedTrial) -> bool {
    trial.outcome != TrialOutcome::Pass && !cut_short(trial)
}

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
                .filter(|trial| trial.harness == *harness && !cut_short(trial))
                .count();
            format!("{} {finished} of {planned}", display_name(*harness))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn live_cases(
    card: &EvalSkillCard,
    live: &LiveRun,
    failures: &[FailureGroup],
) -> (Vec<LiveCaseRow>, usize) {
    let mut case_ids: Vec<&CaseId> = card.cases.iter().map(|case| &case.id).collect();
    for trial in &live.finished {
        if !case_ids.contains(&&trial.case_id) {
            case_ids.push(&trial.case_id);
        }
    }
    let mut rows: Vec<LiveCaseRow> = case_ids
        .into_iter()
        .map(|case_id| {
            let name = case_prompt(card, case_id);
            let tag = case_tag(card, case_id);
            let total = live
                .finished
                .iter()
                .filter(|trial| &trial.case_id == case_id && !cut_short(trial))
                .count();
            let passed = live
                .finished
                .iter()
                .filter(|trial| &trial.case_id == case_id && trial.outcome == TrialOutcome::Pass)
                .count();
            if let Some(group) = failures.iter().find(|group| &group.case_id == case_id) {
                let summary = if total > 1 {
                    format!("{passed}/{total}")
                } else {
                    String::new()
                };
                LiveCaseRow {
                    case_id: case_id.clone(),
                    name: name.into(),
                    tag,
                    state: LiveCaseState::Failed,
                    summary: summary.into(),
                    reasons: group.reasons.clone(),
                    try_index: group.try_index,
                    label: group.label().into(),
                }
            } else if total > 0 {
                let summary = if total > 1 {
                    format!("{passed}/{total}")
                } else {
                    String::new()
                };
                let label = if summary.is_empty() {
                    format!("{name}, passed")
                } else {
                    format!("{name}, {summary} passed")
                };
                LiveCaseRow {
                    case_id: case_id.clone(),
                    name: name.into(),
                    tag,
                    state: LiveCaseState::Passed,
                    summary: summary.into(),
                    reasons: Vec::new(),
                    try_index: None,
                    label: label.into(),
                }
            } else {
                let label = format!("{name}, pending").into();
                LiveCaseRow {
                    case_id: case_id.clone(),
                    name: name.into(),
                    tag,
                    state: LiveCaseState::Pending,
                    summary: SharedString::default(),
                    reasons: Vec::new(),
                    try_index: None,
                    label,
                }
            }
        })
        .collect();
    rows.sort_by_key(|row| row.state);
    let checked = rows
        .iter()
        .filter(|row| row.state != LiveCaseState::Pending)
        .count();
    (rows, checked)
}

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

fn long_time(left: Duration) -> String {
    use crate::presenters::counted;
    let minutes = left.as_secs().div_ceil(60).max(1);
    match (minutes / 60, minutes % 60) {
        (0, minutes) => counted(minutes, "minute", "minutes"),
        (hours, 0) => counted(hours, "hour", "hours"),
        (hours, minutes) => format!(
            "{} {}",
            counted(hours, "hour", "hours"),
            counted(minutes, "minute", "minutes")
        ),
    }
}

#[cfg(test)]
#[path = "run_strip_tests.rs"]
pub(super) mod tests;
