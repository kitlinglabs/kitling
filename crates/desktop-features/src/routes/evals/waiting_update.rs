//! What Evals says of a skill's update that waits on its before-update check, where the Library
//! shows the skill: the list row ("Update waits: checking · about 4
//! min") and the details' card ("Update to v6 waits for its check", what the check runs and how
//! long is left). A check that passes applies the update as any update would, with no notice;
//! one that finds it worse, too close to call, or couldn't finish holds it for the person.

use desktop_app::eval_runs::{EvalRun, WaitingUpdate};
use engine::eval_estimate::TimeLeft;
use engine::eval_run::RunPause;
use engine::upstream::PauseReason;
use runtime::harness_catalog::display_name;

use super::evals_presenters::{
    CHECK_STOPPED, RUN_CHECK_AGAIN, SEE_CASES, UNFINISHED_COUNTS_AS_FAILED, UPDATE_DIDNT_APPLY,
    UPDATE_WAITS_TOO_CLOSE, USE_UPDATE_ANYWAY, check_stopped_line, too_close_line,
    update_regressed, update_waits_unfinished,
};
use super::run_strip::{LONGER_THAN_USUAL, clock_time, short_time};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UpdateCheckAction {
    SeeCases,
    RunCheckAgain,
    UseUpdateAnyway,
}

impl UpdateCheckAction {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::SeeCases => SEE_CASES,
            Self::RunCheckAgain => RUN_CHECK_AGAIN,
            Self::UseUpdateAnyway => USE_UPDATE_ANYWAY,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UpdateCheckBanner {
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) checking: bool,
    pub(crate) actions: Vec<UpdateCheckAction>,
}

fn cases_run(waiting: &WaitingUpdate) -> String {
    let head = waiting.head;
    match waiting.cases {
        0 => "every case".to_owned(),
        1 => format!("the case v{head} passed every time"),
        count => format!("the {count} cases v{head} passed every time"),
    }
}

fn runs_on(waiting: &WaitingUpdate) -> String {
    waiting
        .runs_on
        .iter()
        .map(|(harness, model)| format!("{}, {model}", display_name(*harness)))
        .collect::<Vec<_>>()
        .join(" and ")
}

fn paused_until(pause: &RunPause, zone: chrono::FixedOffset) -> String {
    match pause {
        RunPause::UsageLimit {
            harness,
            resumes_at_ms,
        } => format!(
            "until {} ({} usage limit)",
            clock_time(*resumes_at_ms, zone),
            display_name(*harness)
        ),
        RunPause::SignedOut { harness } => {
            format!("until {} is signed in", display_name(*harness))
        }
        RunPause::Budget { .. } => "at its token budget".to_owned(),
    }
}

fn check_run(run: Option<&EvalRun>) -> Option<&EvalRun> {
    run.filter(|run| run.trigger == domain::eval_run::EvalTrigger::BeforeUpdate)
}

pub(crate) fn library_row(
    waiting: &WaitingUpdate,
    run: Option<&EvalRun>,
    now_ms: i64,
    zone: chrono::FixedOffset,
) -> Option<String> {
    let line = match waiting.because {
        PauseReason::Checking => match check_run(run) {
            Some(EvalRun {
                paused: Some(RunPause::UsageLimit { resumes_at_ms, .. }),
                ..
            }) => format!(
                "Update waits: check paused until {}",
                clock_time(*resumes_at_ms, zone)
            ),
            Some(EvalRun {
                paused: Some(_), ..
            }) => "Update waits: check paused".to_owned(),
            Some(run) => run.left(now_ms).map_or_else(
                || "Update waits: checking".to_owned(),
                |left| format!("Update waits: checking · about {}", short_time(left)),
            ),
            None if waiting.check_stopped => "Update waits: check stopped".to_owned(),
            None => "Update waits: checking".to_owned(),
        },
        PauseReason::Regressed => match waiting.failing {
            Some(0) | None => "Update waits: it did worse".to_owned(),
            Some(1) => format!("Update waits: fails 1 case v{} passed", waiting.head),
            Some(count) => format!("Update waits: fails {count} cases v{} passed", waiting.head),
        },
        PauseReason::Unfinished => update_waits_unfinished(waiting.unfinished),
        PauseReason::TooClose => UPDATE_WAITS_TOO_CLOSE.to_owned(),
        PauseReason::WentBack | PauseReason::Chosen => return None,
    };
    Some(line)
}

pub(crate) fn library_banner(
    waiting: &WaitingUpdate,
    run: Option<&EvalRun>,
    now_ms: i64,
    zone: chrono::FixedOffset,
) -> Option<UpdateCheckBanner> {
    let update = waiting.head + 1;
    let banner = match waiting.because {
        PauseReason::Checking => {
            let title = format!("Update to v{update} waits for its check");
            let cases = cases_run(waiting);
            let on = runs_on(waiting);
            match check_run(run) {
                Some(EvalRun {
                    paused: Some(pause),
                    ..
                }) => UpdateCheckBanner {
                    title,
                    body: format!("Update waits: check paused {}.", paused_until(pause, zone)),
                    checking: false,
                    actions: Vec::new(),
                },
                Some(run) => {
                    let left = match run.time_left(now_ms) {
                        Some(TimeLeft::About(left)) => format!(" About {} left.", short_time(left)),
                        Some(TimeLeft::LongerThanUsual) => format!(" {LONGER_THAN_USUAL}"),
                        None => String::new(),
                    };
                    UpdateCheckBanner {
                        title,
                        body: format!("Running {cases}, in {on}.{left}"),
                        checking: true,
                        actions: Vec::new(),
                    }
                }
                // Stopped, or it couldn't start: nothing runs it until the person asks.
                None if waiting.check_stopped => UpdateCheckBanner {
                    title: CHECK_STOPPED.to_owned(),
                    body: check_stopped_line(waiting.head),
                    checking: false,
                    actions: vec![
                        UpdateCheckAction::RunCheckAgain,
                        UpdateCheckAction::UseUpdateAnyway,
                    ],
                },
                None => UpdateCheckBanner {
                    title,
                    body: format!("Its check runs {cases}, in {on}."),
                    checking: false,
                    actions: Vec::new(),
                },
            }
        }
        PauseReason::Regressed => UpdateCheckBanner {
            title: update_regressed(waiting.head, waiting.failing),
            body: UPDATE_DIDNT_APPLY.to_owned(),
            checking: false,
            actions: vec![
                UpdateCheckAction::SeeCases,
                UpdateCheckAction::UseUpdateAnyway,
            ],
        },
        PauseReason::Unfinished => UpdateCheckBanner {
            title: format!("{}.", update_waits_unfinished(waiting.unfinished)),
            body: UNFINISHED_COUNTS_AS_FAILED.to_owned(),
            checking: false,
            actions: vec![
                UpdateCheckAction::RunCheckAgain,
                UpdateCheckAction::UseUpdateAnyway,
            ],
        },
        PauseReason::TooClose => UpdateCheckBanner {
            title: format!("{UPDATE_WAITS_TOO_CLOSE}."),
            body: too_close_line(&format!("v{}", waiting.head), waiting.failing),
            checking: false,
            actions: vec![
                UpdateCheckAction::SeeCases,
                UpdateCheckAction::UseUpdateAnyway,
            ],
        },
        PauseReason::WentBack | PauseReason::Chosen => return None,
    };
    Some(banner)
}

#[cfg(test)]
#[path = "waiting_update_tests.rs"]
mod tests;
