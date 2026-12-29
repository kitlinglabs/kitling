//! What Kitling says when a run ends, can't start, or a change around it fails.

use super::evals_presenters::{
    is_quick_check, quick_check_counts, score_tile, status, too_close_cases, took, took_time,
    update_regressed,
};
use super::run_popover::model_refused;
use desktop_app::library_session::LibraryMutationSubmissionError;
use domain::eval_run::EvalRunStatus;
use engine::eval_overview::EvalSkillCard;
use gpui::SharedString;
use runtime::evals::run::{EvalRunFailure, EvalRunFailureKind, EvalRunFinished};
use runtime::outcomes::LibraryMutationError;

pub(super) fn finish_notification(card: &EvalSkillCard) -> (String, String) {
    match card.update_waiting {
        Some(engine::upstream::PauseReason::Regressed) => {
            return (
                format!("{}: the update didn't apply", card.name),
                update_regressed(
                    card.head.as_ref().map_or(0, |(_, number)| *number),
                    card.update_check_failing,
                ),
            );
        }
        Some(engine::upstream::PauseReason::TooClose) => {
            return (
                format!("{}: the update didn't apply", card.name),
                format!("Too close to call. {}", too_close_cases(card)),
            );
        }
        _ => {}
    }
    let on = card
        .head
        .as_ref()
        .map_or_default(|(_, number)| format!(" on v{number}"));
    let took = card
        .took
        .map_or_default(|run_took| format!(" Took {}.", took_time(run_took)));
    if is_quick_check(card) {
        let counts = quick_check_counts(card);
        let mut chars = counts.chars();
        let counts: String = chars.next().map_or_else(String::new, |first| {
            first.to_lowercase().chain(chars).collect()
        });
        return (
            format!("{}: {counts}", card.name),
            format!("Quick run{on}.{took}"),
        );
    }
    let title = match score_tile(card) {
        Some((score, band)) => format!("{}: {score}, {band}. {}.", card.name, status(card)),
        None => format!("{}: no score. {}.", card.name, status(card)),
    };
    (title, format!("Standard{on}.{took}"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunNotice {
    pub(super) message: SharedString,
    pub(super) detail: Option<SharedString>,
    pub(super) took: bool,
}

impl From<String> for RunNotice {
    fn from(message: String) -> Self {
        Self {
            message: message.into(),
            detail: None,
            took: false,
        }
    }
}

impl RunNotice {
    fn with_detail(message: &str, detail: &str) -> Self {
        Self {
            message: message.to_owned().into(),
            detail: Some(detail.to_owned().into()),
            took: false,
        }
    }
}

fn no_harness(reasons: &[String]) -> String {
    if reasons.is_empty() {
        return "No AI harness can run this eval.".to_owned();
    }
    let mut reasons: Vec<&str> = reasons.iter().map(String::as_str).collect();
    let last = reasons.pop().unwrap_or_default();
    let listed = if reasons.is_empty() {
        last.to_owned()
    } else {
        format!("{}, and {last}", reasons.join(", "))
    };
    format!("No AI harness can run this eval: {listed}.")
}

pub(super) fn finish_notice(
    finished: &Result<EvalRunFinished, EvalRunFailure>,
) -> Option<RunNotice> {
    let notice = match finished {
        Ok(EvalRunFinished {
            status: EvalRunStatus::Done,
            took: run_took,
            ..
        }) => RunNotice {
            took: true,
            ..took(*run_took).into()
        },
        // A run's end is never `Running` or `Interrupted` (storage refuses them); were one
        // reported, it stopped like a cancelled run.
        Ok(EvalRunFinished {
            status: EvalRunStatus::Cancelled | EvalRunStatus::Interrupted | EvalRunStatus::Running,
            ..
        }) => return None,
        Ok(EvalRunFinished {
            status: EvalRunStatus::Failed,
            ..
        }) => "No trial could finish. See why below.".to_owned().into(),
        Err(EvalRunFailure { kind, detail }) => match kind {
            // The run strip offers Change model beside it.
            EvalRunFailureKind::ModelRefused(refusal) => model_refused(refusal).into(),
            // The page read before the last results landed: say so, not that it failed.
            EvalRunFailureKind::UpToDate => "Up to date: every case already ran on this version."
                .to_owned()
                .into(),
            EvalRunFailureKind::NoHarness { reasons } => no_harness(reasons).into(),
            // What can't run is already said in words ("this version has no cases: …").
            EvalRunFailureKind::Plan => format!("The run couldn't start: {detail}.").into(),
            EvalRunFailureKind::NotSaved => RunNotice::with_detail(
                "The run stopped: Kitling couldn't save its results.",
                detail,
            ),
            EvalRunFailureKind::Skill => {
                RunNotice::with_detail("Kitling can't read this eval.", detail)
            }
            EvalRunFailureKind::Library => RunNotice::with_detail(
                "The run couldn't start: Kitling couldn't read this skill from your Library.",
                detail,
            ),
            EvalRunFailureKind::Busy => RunNotice::with_detail(
                "The run didn't start: your Library is busy or closing.",
                detail,
            ),
            EvalRunFailureKind::Stopped => {
                RunNotice::with_detail("The run stopped before it finished.", detail)
            }
        },
    };
    Some(notice)
}

pub(super) fn follow_up_failed(error: &LibraryMutationError) -> String {
    format!("Kitling couldn't act on the check's result: {error}")
}

pub(super) fn change_failed(error: LibraryMutationSubmissionError) -> String {
    format!(
        "Kitling couldn't make that change. {}",
        crate::presenters::submission_error_message(error)
    )
}

pub(super) fn check_failed(error: &str) -> String {
    format!("Kitling couldn't save that: {error}")
}
