//! How a harness child's ending reads: an infrastructure failure, or a trial to grade
//! (docs/evals-plan.md, One trial).
//!
//! The runtime runs the child and reports how it ended; this module decides what that means,
//! so the rules are tested without a process.

use domain::eval_result::{GraderFailure, InfrastructureReason, TrialOutcome};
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

/// A harness's own phrases for failures that say nothing about the skill, lowercase: a missing
/// login (its spec's `[headless] login_errors`), a model it doesn't know
/// (`[headless] model_errors`), and a usage or rate limit (`[headless] limit_errors`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ErrorPhrases<'a> {
    pub login: &'a [String],
    pub unknown_model: &'a [String],
    pub limit: &'a [String],
}

/// The infrastructure failure a finished child shows, if any; `None` means grade it.
///
/// The harness's error `phrases` are looked for in its error and its stderr only when the turn
/// didn't end normally, so a normal turn that merely printed one is graded. A model the harness
/// doesn't know is [`InfrastructureReason::UnknownModel`], with what the harness said. A usage
/// or rate limit ([`TrialEvent::LimitReached`], or a limit phrase) is
/// [`InfrastructureReason::UsageLimit`], with the reset time the harness gave.
///
/// A trigger trial (`kind`) whose harness started is graded however it ended (its turn cap,
/// its timeout, or an exit mid-turn): it didn't load the skill in time, which is its answer.
/// A task trial whose harness started (it emitted any event) and didn't finish its turn fails
/// with the reason, under [`UNFINISHED_CHECK`]: "didn't finish within 300 s", "stopped with
/// exit code 1". A trial that never finishes counts as failed, so a hang never passes. Not
/// logged in, a usage limit, an unknown model, a crash or timeout before the harness started,
/// and cancelling stay infrastructure.
#[must_use]
pub fn classify(
    kind: &CaseKind,
    ending: ChildEnding,
    stderr: &str,
    observation: &TrialObservation,
    phrases: ErrorPhrases<'_>,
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
        if phrases
            .login
            .iter()
            .any(|phrase| lower.contains(phrase.as_str()))
        {
            return infrastructure(InfrastructureReason::NotLoggedIn);
        }
        if phrases
            .unknown_model
            .iter()
            .any(|phrase| lower.contains(phrase.as_str()))
        {
            let message = said
                .lines()
                .find(|line| !line.trim().is_empty())
                .map_or_else(String::new, |line| domain::trust::remote_text(line.trim()));
            return infrastructure(InfrastructureReason::UnknownModel { message });
        }
        let resets_at_ms = observation.events.iter().find_map(|event| match event {
            TrialEvent::LimitReached { resets_at_ms } => Some(*resets_at_ms),
            _ => None,
        });
        if resets_at_ms.is_some()
            || phrases
                .limit
                .iter()
                .any(|phrase| lower.contains(phrase.as_str()))
        {
            return infrastructure(InfrastructureReason::UsageLimit {
                resets_at_ms: resets_at_ms.flatten(),
            });
        }
    }
    let started = !observation.events.is_empty();
    let task = matches!(kind, CaseKind::Task { .. });
    let unfinished = |observed: String| {
        Some(TrialOutcome::Fail {
            failed: vec![GraderFailure {
                check: UNFINISHED_CHECK.to_owned(),
                observed,
            }],
        })
    };
    match ending {
        ChildEnding::Cancelled => infrastructure(InfrastructureReason::Cancelled),
        _ if turn_ended => None,
        ChildEnding::TimedOut { seconds } if !started => {
            infrastructure(InfrastructureReason::TimedOut { seconds })
        }
        ChildEnding::TimedOut { seconds } if task => {
            unfinished(format!("didn't finish within {seconds} s"))
        }
        ChildEnding::Exited { exit_code } if !started && observation.harness_error().is_none() => {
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
        ChildEnding::Exited { exit_code } if task && observation.harness_error().is_none() => {
            unfinished(exit_code.map_or_else(
                || "stopped by a signal".to_owned(),
                |code| format!("stopped with exit code {code}"),
            ))
        }
        _ => None,
    }
}

/// The check a started task trial that didn't finish its turn fails.
pub const UNFINISHED_CHECK: &str = "the trial finishes";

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

    fn phrases(login: &[String]) -> ErrorPhrases<'_> {
        ErrorPhrases {
            login,
            ..ErrorPhrases::default()
        }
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

    fn task() -> CaseKind {
        CaseKind::Task {
            graders: Vec::new(),
        }
    }

    fn trigger(expect: TriggerExpectation) -> domain::eval_suite::EvalCase {
        domain::eval_suite::EvalCase {
            id: domain::eval_suite::CaseId::try_new("c")
                .unwrap_or_else(|error| panic!("{error:?}: valid")),
            prompt: "p".to_owned(),
            kind: CaseKind::Trigger { expect },
            fixtures: Vec::new(),
            stand_ins: Vec::new(),
            split: domain::eval_suite::CaseSplit::Tuning,
        }
    }

    #[test]
    fn a_trigger_trial_that_started_reads_its_ending_as_loaded_or_not() {
        use domain::eval_result::GraderFailure;
        let started = TrialEvent::Started { model: None };
        let loaded = TrialEvent::SkillLoaded {
            name: "haiku".to_owned(),
            confidence: crate::insights::activity::ActivityConfidence::Confirmed,
        };
        let timed_out = ChildEnding::TimedOut { seconds: 60 };
        let exited = ChildEnding::Exited { exit_code: Some(1) };
        let failure = |expect: TriggerExpectation, observed: &str| TrialOutcome::Fail {
            failed: vec![GraderFailure {
                check: domain::eval_suite::Grader::SkillLoaded { expect }.describe(),
                observed: observed.to_owned(),
            }],
        };
        let should = TriggerExpectation::ShouldLoad;
        let should_not = TriggerExpectation::ShouldNotLoad;
        let didnt_load = failure(should, "the skill didn't load");
        let infra = |reason| TrialOutcome::Infrastructure { reason };
        let ended = vec![started.clone(), TrialEvent::TurnEnded];
        let mid_turn = vec![started.clone()];
        let load = vec![started.clone(), loaded];
        // (expectation, ending, stderr, events, outcome)
        let table: [(
            TriggerExpectation,
            ChildEnding,
            &str,
            Vec<TrialEvent>,
            TrialOutcome,
        ); 12] = [
            // Turn cap or turn end: the turn ended without the skill.
            (should, exited, "", ended.clone(), didnt_load.clone()),
            (should_not, exited, "", ended, TrialOutcome::Pass),
            // The 60 s timeout, mid-turn.
            (should, timed_out, "", mid_turn.clone(), didnt_load.clone()),
            (
                should_not,
                timed_out,
                "",
                mid_turn.clone(),
                TrialOutcome::Pass,
            ),
            // Exited mid-turn after starting.
            (should, exited, "killed", mid_turn.clone(), didnt_load),
            (
                should_not,
                exited,
                "killed",
                mid_turn.clone(),
                TrialOutcome::Pass,
            ),
            // Stopped once the skill loaded.
            (
                should,
                ChildEnding::StoppedEarly,
                "",
                load.clone(),
                TrialOutcome::Pass,
            ),
            (
                should_not,
                ChildEnding::StoppedEarly,
                "",
                load,
                failure(should_not, "the skill loaded"),
            ),
            // Infrastructure: a crash or timeout before the harness started, a login, cancel.
            (
                should_not,
                exited,
                "segfault",
                Vec::new(),
                crashed(Some(1), "segfault"),
            ),
            (
                should_not,
                timed_out,
                "",
                Vec::new(),
                infra(InfrastructureReason::TimedOut { seconds: 60 }),
            ),
            (
                should_not,
                exited,
                "Not logged in",
                mid_turn.clone(),
                infra(InfrastructureReason::NotLoggedIn),
            ),
            (
                should_not,
                ChildEnding::Cancelled,
                "",
                mid_turn,
                infra(InfrastructureReason::Cancelled),
            ),
        ];
        for (expect, ending, stderr, events, expected) in table {
            let case = trigger(expect);
            let observation = observe(events.clone());
            let outcome = classify(
                &case.kind,
                ending,
                stderr,
                &observation,
                phrases(&login_errors()),
            )
            .unwrap_or_else(|| crate::eval_trial::grade(&case, &observation));
            assert_eq!(
                outcome, expected,
                "{expect:?} {ending:?} {stderr:?} {events:?}"
            );
        }
    }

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
                classify(
                    &task(),
                    ending,
                    stderr,
                    &observe(events.clone()),
                    phrases(&login_errors())
                ),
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
                &task(),
                ChildEnding::Exited { exit_code: Some(0) },
                "curl: 401 Unauthorized",
                &observation,
                phrases(&login_errors())
            ),
            None
        );
        assert_eq!(
            classify(
                &task(),
                ChildEnding::StoppedEarly,
                "warning: not logged in to the plugin registry",
                &observation,
                phrases(&login_errors())
            ),
            None
        );
    }

    #[test]
    fn a_model_the_harness_does_not_know_is_infrastructure_with_its_words() {
        // Claude Code 2.1.330, `--model sonet` (seen 2026-11-29): a synthetic reply, then an
        // error result.
        let said = "There's an issue with the selected model (sonet). It may not exist or you \
                    may not have access to it. Run --model to pick a different model.";
        let login = login_errors();
        let unknown_model = vec!["issue with the selected model".to_owned()];
        let phrases = ErrorPhrases {
            login: &login,
            unknown_model: &unknown_model,
            limit: &[],
        };
        let refused = observe(vec![error(said), TrialEvent::TurnEnded]);
        assert_eq!(
            classify(
                &task(),
                ChildEnding::Exited { exit_code: Some(1) },
                "",
                &refused,
                phrases
            ),
            Some(TrialOutcome::Infrastructure {
                reason: InfrastructureReason::UnknownModel {
                    message: said.to_owned()
                }
            })
        );
        // A turn that ended normally and only quoted the phrase is graded.
        let quoted = observe(vec![
            TrialEvent::AssistantText {
                text: said.to_owned(),
            },
            TrialEvent::TurnEnded,
        ]);
        assert_eq!(
            classify(
                &task(),
                ChildEnding::Exited { exit_code: Some(0) },
                "",
                &quoted,
                phrases
            ),
            None
        );
    }

    /// Claude Code's refused turn (its 2.1.332 binary): "You've hit your 5-hour limit · resets
    /// 3pm" with a `rate_limit_event` carrying the reset; Codex's "try again at" text.
    #[test]
    fn a_usage_limit_is_infrastructure_with_its_reset_when_the_harness_gave_one() {
        let limit = vec!["you've hit your".to_owned()];
        let phrases = ErrorPhrases {
            limit: &limit,
            ..ErrorPhrases::default()
        };
        let said = "You've hit your 5-hour limit \u{b7} resets 3pm";
        let ended = ChildEnding::Exited { exit_code: Some(1) };
        let limited = |resets_at_ms| {
            Some(TrialOutcome::Infrastructure {
                reason: InfrastructureReason::UsageLimit { resets_at_ms },
            })
        };
        let cases: [(Vec<TrialEvent>, Option<TrialOutcome>); 5] = [
            (
                vec![
                    TrialEvent::LimitReached {
                        resets_at_ms: Some(1_800_000_000_000),
                    },
                    error(said),
                    TrialEvent::TurnEnded,
                ],
                limited(Some(1_800_000_000_000)),
            ),
            // The phrase alone: no reset known.
            (vec![error(said), TrialEvent::TurnEnded], limited(None)),
            // The event alone, with no reset in it.
            (
                vec![
                    TrialEvent::LimitReached { resets_at_ms: None },
                    error("refused"),
                ],
                limited(None),
            ),
            // A turn that ended normally is graded: the limit didn't refuse it.
            (
                vec![
                    TrialEvent::LimitReached {
                        resets_at_ms: Some(1),
                    },
                    TrialEvent::AssistantText {
                        text: said.to_owned(),
                    },
                    TrialEvent::TurnEnded,
                ],
                None,
            ),
            (vec![error("something else broke")], None),
        ];
        for (events, expected) in cases {
            let observation = observe(events.clone());
            assert_eq!(
                classify(&task(), ended, "", &observation, phrases),
                expected,
                "{events:?}"
            );
        }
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

    /// The trial that started and didn't finish: graded as failed with its reason, so a hang
    /// never passes. Before the harness started, the same endings say nothing about the skill.
    #[test]
    fn a_started_task_trial_that_doesnt_finish_fails_with_its_reason() {
        let started = || TrialObservation {
            events: vec![TrialEvent::Started { model: None }],
            ..TrialObservation::default()
        };
        let task = CaseKind::Task {
            graders: Vec::new(),
        };
        let fail = |observed: &str| {
            Some(TrialOutcome::Fail {
                failed: vec![GraderFailure {
                    check: UNFINISHED_CHECK.to_owned(),
                    observed: observed.to_owned(),
                }],
            })
        };
        let phrases = ErrorPhrases::default();
        let cases = [
            (
                ChildEnding::TimedOut { seconds: 300 },
                started(),
                fail("didn't finish within 300 s"),
            ),
            (
                ChildEnding::Exited { exit_code: Some(1) },
                started(),
                fail("stopped with exit code 1"),
            ),
            (
                ChildEnding::Exited { exit_code: None },
                started(),
                fail("stopped by a signal"),
            ),
            (
                ChildEnding::TimedOut { seconds: 300 },
                TrialObservation::default(),
                Some(TrialOutcome::Infrastructure {
                    reason: InfrastructureReason::TimedOut { seconds: 300 },
                }),
            ),
            (
                ChildEnding::Cancelled,
                started(),
                Some(TrialOutcome::Infrastructure {
                    reason: InfrastructureReason::Cancelled,
                }),
            ),
        ];
        for (ending, observation, expected) in cases {
            assert_eq!(
                classify(&task, ending, "", &observation, phrases),
                expected,
                "{ending:?}"
            );
        }
    }
}
