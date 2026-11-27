//! How a harness child's ending reads: an infrastructure failure, or a trial to grade
//! (docs/evals-plan.md, One trial).
//!
//! The runtime runs the child and reports how it ended; this module decides what that means,
//! so the rules are tested without a process.

use domain::eval_result::{InfrastructureReason, TrialOutcome};
use domain::eval_suite::CaseKind;

use crate::eval_trial::{TrialEvent, TrialObservation};

/// How a harness child ended, as the trial runner saw it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChildEnding {
    /// It exited by itself, with its exit code when it had one.
    Exited { exit_code: Option<i32> },
    /// The runner stopped it: it had what it needed.
    StoppedEarly,
    /// The trial's deadline of `seconds` passed.
    TimedOut { seconds: u64 },
    /// The run was cancelled.
    Cancelled,
}

/// The infrastructure failure a finished child shows, if any; `None` means grade it.
///
/// `login_errors` are the harness's own phrases for a missing login (its spec's
/// `[headless] login_errors`), lowercase; they are looked for in the harness's error and its
/// stderr only when the turn didn't end normally, so a normal turn that merely printed one is
/// graded.
#[must_use]
pub fn classify(
    ending: ChildEnding,
    stderr: &str,
    observation: &TrialObservation,
    login_errors: &[String],
) -> Option<TrialOutcome> {
    let infrastructure = |reason| Some(TrialOutcome::Infrastructure { reason });
    let turn_ended = observation
        .events
        .iter()
        .any(|event| matches!(event, TrialEvent::TurnEnded));
    let ended_normally = turn_ended && observation.harness_error().is_none();
    if !ended_normally {
        let said = observation
            .harness_error()
            .map(str::to_owned)
            .unwrap_or_default()
            + stderr;
        let lower = said.to_lowercase();
        if login_errors
            .iter()
            .any(|phrase| lower.contains(phrase.as_str()))
        {
            return infrastructure(InfrastructureReason::NotLoggedIn);
        }
    }
    match ending {
        ChildEnding::Cancelled => infrastructure(InfrastructureReason::Cancelled),
        ChildEnding::TimedOut { seconds } if !turn_ended => {
            infrastructure(InfrastructureReason::TimedOut { seconds })
        }
        ChildEnding::Exited { exit_code }
            if !turn_ended && observation.harness_error().is_none() =>
        {
            let detail = stderr
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map_or_else(
                    || "no output".to_owned(),
                    |line| domain::trust::remote_text(line.trim()),
                );
            infrastructure(InfrastructureReason::Crashed { exit_code, detail })
        }
        _ => None,
    }
}

/// Whether a trial of a case of `kind` already has its answer and can stop: a trigger trial
/// stops as soon as the skill loads or the first reply ends without it.
#[must_use]
pub fn decided(kind: &CaseKind, events: &[TrialEvent]) -> bool {
    matches!(kind, CaseKind::Trigger { .. })
        && events.iter().any(|event| {
            matches!(
                event,
                TrialEvent::SkillLoaded { .. } | TrialEvent::TurnEnded
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::eval_suite::TriggerExpectation;

    fn login_errors() -> Vec<String> {
        vec!["not logged in".to_owned(), "401 unauthorized".to_owned()]
    }

    fn observe(events: Vec<TrialEvent>) -> TrialObservation {
        TrialObservation {
            events,
            ..TrialObservation::default()
        }
    }

    fn error(message: &str) -> TrialEvent {
        TrialEvent::HarnessError {
            message: message.to_owned(),
        }
    }

    fn crashed(exit_code: Option<i32>, detail: &str) -> TrialOutcome {
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::Crashed {
                exit_code,
                detail: detail.to_owned(),
            },
        }
    }

    const NOT_LOGGED_IN: Option<TrialOutcome> = Some(TrialOutcome::Infrastructure {
        reason: InfrastructureReason::NotLoggedIn,
    });

    #[test]
    fn a_child_ending_reads_as_its_infrastructure_failure_or_a_trial_to_grade() {
        let exited = ChildEnding::Exited { exit_code: Some(3) };
        let cases: [(ChildEnding, &str, Vec<TrialEvent>, Option<TrialOutcome>); 10] = [
            (
                exited,
                "warming up\nsegfault in node\n\n",
                Vec::new(),
                Some(crashed(Some(3), "segfault in node")),
            ),
            (
                ChildEnding::Exited { exit_code: None },
                "",
                Vec::new(),
                Some(crashed(None, "no output")),
            ),
            // A turn that ended, or a harness error, is graded even when the exit code isn't 0.
            (exited, "boom", vec![TrialEvent::TurnEnded], None),
            (exited, "boom", vec![error("rate limited")], None),
            (
                ChildEnding::TimedOut { seconds: 300 },
                "",
                Vec::new(),
                Some(TrialOutcome::Infrastructure {
                    reason: InfrastructureReason::TimedOut { seconds: 300 },
                }),
            ),
            (
                ChildEnding::TimedOut { seconds: 300 },
                "",
                vec![TrialEvent::TurnEnded],
                None,
            ),
            (
                ChildEnding::Cancelled,
                "",
                vec![TrialEvent::TurnEnded],
                Some(TrialOutcome::Infrastructure {
                    reason: InfrastructureReason::Cancelled,
                }),
            ),
            (ChildEnding::StoppedEarly, "", Vec::new(), None),
            // The login phrases are read from the harness's error and its stderr, any case.
            (
                ChildEnding::Exited { exit_code: Some(0) },
                "",
                vec![
                    error("Not logged in · Please run /login"),
                    TrialEvent::TurnEnded,
                ],
                NOT_LOGGED_IN,
            ),
            (
                ChildEnding::Exited { exit_code: Some(1) },
                "HTTP 401 Unauthorized",
                Vec::new(),
                NOT_LOGGED_IN,
            ),
        ];
        for (ending, stderr, events, expected) in cases {
            assert_eq!(
                classify(ending, stderr, &observe(events.clone()), &login_errors()),
                expected,
                "{ending:?} {stderr:?} {events:?}"
            );
        }
    }

    #[test]
    fn a_turn_that_ended_normally_is_graded_even_when_its_output_names_a_login_error() {
        // A stand-in or a tool printed the phrase; the harness itself finished its turn.
        let observation = observe(vec![
            TrialEvent::AssistantText {
                text: "The API answered 401 Unauthorized, as the test expects.".to_owned(),
            },
            TrialEvent::TurnEnded,
        ]);
        assert_eq!(
            classify(
                ChildEnding::Exited { exit_code: Some(0) },
                "curl: 401 Unauthorized",
                &observation,
                &login_errors()
            ),
            None
        );
        assert_eq!(
            classify(
                ChildEnding::StoppedEarly,
                "warning: not logged in to the plugin registry",
                &observation,
                &login_errors()
            ),
            None
        );
    }

    #[test]
    fn only_a_trigger_trial_stops_once_its_answer_is_known() {
        let trigger = CaseKind::Trigger {
            expect: TriggerExpectation::ShouldLoad,
        };
        let task = CaseKind::Task {
            graders: Vec::new(),
        };
        let loaded = TrialEvent::SkillLoaded {
            name: "haiku".to_owned(),
            confidence: crate::insights::activity::ActivityConfidence::Confirmed,
        };
        let cases: [(&CaseKind, Vec<TrialEvent>, bool); 5] = [
            (&trigger, vec![loaded.clone()], true),
            (&trigger, vec![TrialEvent::TurnEnded], true),
            (&trigger, vec![TrialEvent::Started { model: None }], false),
            (&task, vec![loaded], false),
            (&task, vec![TrialEvent::TurnEnded], false),
        ];
        for (kind, events, expected) in cases {
            assert_eq!(decided(kind, &events), expected, "{kind:?} {events:?}");
        }
    }
}
