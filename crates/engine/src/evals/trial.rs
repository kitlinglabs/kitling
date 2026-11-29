//! One trial's normalized events and its deterministic grading (docs/evals-plan.md, Grading).
//!
//! Every harness transport turns its own output into [`TrialEvent`]s, so graders never know
//! which harness ran. Grading is pure: it reads the events, the final workspace and the stand-in
//! log, and decides the [`TrialOutcome`].

use domain::eval_result::{GraderFailure, InfrastructureReason, TrialMetrics, TrialOutcome};
use domain::eval_run::TryStepKind;
use domain::eval_suite::{
    CaseKind, EvalCase, Grader, MatchExpectation, RegexTarget, TriggerExpectation,
};

use crate::insights::activity::ActivityConfidence;

/// One normalized event of a trial, whichever harness ran it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TrialEvent {
    /// The harness started; the model it reports, when it does.
    Started { model: Option<String> },
    /// The skill under test loaded, by the same evidence the activity collectors use.
    SkillLoaded {
        name: String,
        confidence: ActivityConfidence,
    },
    /// A tool call, with a short summary of its input.
    ToolCall { tool: String, input_summary: String },
    /// A shell command finished.
    CommandFinished {
        command: String,
        exit_code: Option<i32>,
    },
    /// The agent wrote a file (workspace-relative when it was inside the workspace).
    FileWritten { path: String },
    /// Text the agent said.
    AssistantText { text: String },
    /// Tokens one turn used: the harness's total for it, which every message's own
    /// [`Self::MessageUsage`] is part of.
    Usage {
        input_tokens: u64,
        output_tokens: u64,
    },
    /// Tokens one model message used, as the stream reports them before the turn's total. They
    /// count only when no [`Self::Usage`] arrives (a trial stopped early); a message reported
    /// more than once counts its last report.
    MessageUsage {
        message_id: String,
        input_tokens: u64,
        output_tokens: u64,
    },
    /// The agent's turn ended.
    TurnEnded,
    /// The harness reported an error (login, API, budget).
    HarnessError { message: String },
    /// The harness said a usage or rate limit refused the turn, with when it resets (Unix
    /// milliseconds) when it said. Only a trial whose turn didn't end normally reads it.
    LimitReached { resets_at_ms: Option<i64> },
}

/// A stand-in tool's logged call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StandInCall {
    pub tool: String,
    /// The call's arguments, exactly as passed (an empty one included).
    pub arguments: Vec<String>,
}

impl StandInCall {
    /// The arguments joined with spaces, as a `stand_in_called` pattern reads them.
    #[must_use]
    pub fn command_line(&self) -> String {
        self.arguments.join(" ")
    }
}

/// A text file the trial left in its workspace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceFile {
    /// Workspace-relative, `/`-separated.
    pub path: String,
    pub text: String,
}

/// A model judge's answer on one criterion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JudgeVerdict {
    Pass,
    Fail {
        reason: String,
    },
    /// The judge couldn't tell, or couldn't run: the criterion is left ungraded.
    Unknown,
}

/// One criterion and its verdict.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Judgement {
    pub criterion: String,
    pub verdict: JudgeVerdict,
}

/// Everything a trial is graded on.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TrialObservation {
    pub events: Vec<TrialEvent>,
    pub files: Vec<WorkspaceFile>,
    pub stand_in_calls: Vec<StandInCall>,
    /// Model judges' verdicts, one per judge grader that ran.
    pub judgements: Vec<Judgement>,
}

impl TrialObservation {
    /// Whether any event shows the skill loaded.
    #[must_use]
    pub fn skill_loaded(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event, TrialEvent::SkillLoaded { .. }))
    }

    /// The last thing the agent said.
    #[must_use]
    pub fn last_message(&self) -> &str {
        self.events
            .iter()
            .rev()
            .find_map(|event| match event {
                TrialEvent::AssistantText { text } if !text.trim().is_empty() => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .unwrap_or("")
    }

    /// The first harness error, which makes the trial an infrastructure failure.
    #[must_use]
    pub fn harness_error(&self) -> Option<&str> {
        self.events.iter().find_map(|event| match event {
            TrialEvent::HarnessError { message } => Some(message.as_str()),
            _ => None,
        })
    }

    /// The commands the trial ran, one per finished command. A harness that also reports the
    /// call (Claude Code's `Bash` tool call) is not counted twice.
    fn commands(&self) -> impl Iterator<Item = &str> {
        self.events.iter().filter_map(|event| match event {
            TrialEvent::CommandFinished { command, .. } => Some(command.as_str()),
            _ => None,
        })
    }

    /// The whole trace as text, one event per line, for `regex` graders over the trace.
    fn trace(&self) -> String {
        let mut trace = String::new();
        for event in &self.events {
            let line = match event {
                TrialEvent::Started { model } => {
                    format!("started {}", model.as_deref().unwrap_or(""))
                }
                TrialEvent::SkillLoaded { name, .. } => format!("skill {name}"),
                TrialEvent::ToolCall {
                    tool,
                    input_summary,
                } => format!("tool {tool} {input_summary}"),
                TrialEvent::CommandFinished { command, exit_code } => {
                    format!("command {command} exit {exit_code:?}")
                }
                TrialEvent::FileWritten { path } => format!("wrote {path}"),
                TrialEvent::AssistantText { text } => text.clone(),
                TrialEvent::Usage { .. }
                | TrialEvent::MessageUsage { .. }
                | TrialEvent::LimitReached { .. }
                | TrialEvent::TurnEnded => continue,
                TrialEvent::HarnessError { message } => format!("error {message}"),
            };
            trace.push_str(&line);
            trace.push('\n');
        }
        trace
    }

    /// Tokens and commands from the events; the runner adds the duration.
    ///
    /// Tokens are the turn totals ([`TrialEvent::Usage`]) when any arrived, else the sum of
    /// each message's last report ([`TrialEvent::MessageUsage`]): never both, so nothing counts
    /// twice.
    #[must_use]
    pub fn metrics(&self, duration_ms: u64) -> TrialMetrics {
        let mut metrics = TrialMetrics {
            duration_ms,
            ..TrialMetrics::default()
        };
        let mut messages: std::collections::BTreeMap<&str, (u64, u64)> =
            std::collections::BTreeMap::new();
        let mut totals = false;
        for event in &self.events {
            match event {
                TrialEvent::Usage {
                    input_tokens,
                    output_tokens,
                } => {
                    totals = true;
                    *metrics.input_tokens.get_or_insert(0) += input_tokens;
                    *metrics.output_tokens.get_or_insert(0) += output_tokens;
                }
                TrialEvent::MessageUsage {
                    message_id,
                    input_tokens,
                    output_tokens,
                } => {
                    messages.insert(message_id.as_str(), (*input_tokens, *output_tokens));
                }
                TrialEvent::CommandFinished { .. } => metrics.commands += 1,
                _ => {}
            }
        }
        if !totals && !messages.is_empty() {
            let (input, output) = messages
                .values()
                .fold((0_u64, 0_u64), |(input, output), (i, o)| {
                    (input.saturating_add(*i), output.saturating_add(*o))
                });
            metrics.input_tokens = Some(input);
            metrics.output_tokens = Some(output);
        }
        metrics
    }
}

/// The most steps a try keeps for the try viewer, and the longest text of one.
pub const MAX_TRY_STEPS: usize = 60;
pub const MAX_STEP_CHARS: usize = 240;

/// `text` cut to at most `max_chars` characters, ending with `…` when it was cut: the one rule
/// for bounding a trial's text, from a transport's events to a try step.
#[must_use]
pub fn bounded(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// One step of a try: what happened, in a line. Stored as
/// `{"exitCode": …, "kind": …, "text": …}`, the fields in that order.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TryStep {
    /// A command's exit code.
    pub exit_code: Option<i32>,
    pub kind: TryStepKind,
    pub text: String,
}

/// The steps the try viewer shows for a trial's events: whether the skill loaded, the files
/// read, the commands and their outcomes, the files changed, and the first line of each reply.
#[must_use]
pub fn try_steps(events: &[TrialEvent]) -> Vec<TryStep> {
    let line = |text: &str| -> String {
        let first = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .trim();
        bounded(first, MAX_STEP_CHARS)
    };
    let step = |kind, text: &str, exit_code| TryStep {
        kind,
        text: line(text),
        exit_code,
    };
    events
        .iter()
        .filter_map(|event| match event {
            TrialEvent::SkillLoaded { name, .. } => {
                Some(step(TryStepKind::SkillLoaded, name, None))
            }
            TrialEvent::ToolCall {
                tool,
                input_summary,
            } if tool == "Read" => Some(step(TryStepKind::Read, input_summary, None)),
            TrialEvent::CommandFinished { command, exit_code } => {
                Some(step(TryStepKind::Command, command, *exit_code))
            }
            TrialEvent::FileWritten { path } => Some(step(TryStepKind::FileChanged, path, None)),
            TrialEvent::AssistantText { text } if !text.trim().is_empty() => {
                Some(step(TryStepKind::Reply, text, None))
            }
            TrialEvent::HarnessError { message } => Some(step(TryStepKind::Error, message, None)),
            _ => None,
        })
        .take(MAX_TRY_STEPS)
        .collect()
}

/// Grades one trial of `case`, the same way in every arm.
///
/// A harness error is an infrastructure failure, never a failed grader. A trigger case passes
/// when the skill loaded exactly as expected. A task case passes when every grader does; a
/// skill-loaded grader on a task (older stored suites have them) never decides it: whether the
/// skill loaded is shown beside the task as an indicator ([`TrialObservation::skill_loaded`]).
/// A model judge that hasn't run yet leaves the trial waiting on it ([`awaits_judge`]); a judge
/// that couldn't decide fails its grader with [`JUDGE_UNDECIDED`], so the trial counts as not
/// passed and is counted apart ([`judge_undecided`]).
#[must_use]
pub fn grade(case: &EvalCase, observation: &TrialObservation) -> TrialOutcome {
    if let Some(message) = observation.harness_error() {
        return TrialOutcome::Infrastructure {
            reason: InfrastructureReason::HarnessError {
                message: message.to_owned(),
            },
        };
    }
    let checks: Vec<Check> = match &case.kind {
        CaseKind::Trigger { expect } => {
            vec![check(&Grader::SkillLoaded { expect: *expect }, observation)]
        }
        CaseKind::Task { graders } => graders
            .iter()
            .filter(|grader| !matches!(grader, Grader::SkillLoaded { .. }))
            .map(|grader| check(grader, observation))
            .collect(),
    };
    let mut failed = Vec::new();
    let mut not_judged = None;
    for result in checks {
        match result {
            Check::Passed => {}
            Check::Failed(failure) => failed.push(failure),
            Check::NotJudged { criterion } => {
                not_judged.get_or_insert(criterion);
            }
        }
    }
    match (failed.is_empty(), not_judged) {
        (false, _) => TrialOutcome::Fail { failed },
        (true, Some(criterion)) => TrialOutcome::Infrastructure {
            reason: InfrastructureReason::NotJudged { criterion },
        },
        (true, None) => TrialOutcome::Pass,
    }
}

/// What a judge grader observed when the judge couldn't decide: the trial counts as not passed.
pub const JUDGE_UNDECIDED: &str = "the judge couldn't decide";

/// Whether `outcome` failed because a model judge couldn't decide, so it is counted apart
/// ("2 trials the judge couldn't decide").
#[must_use]
pub fn judge_undecided(outcome: &TrialOutcome) -> bool {
    matches!(outcome, TrialOutcome::Fail { failed }
        if failed.iter().any(|failure| failure.observed == JUDGE_UNDECIDED))
}

/// Whether a trial [`grade`]d before any model judge ran waits only on its judges.
///
/// Every other grader passed, so the judges run now (judge last). A trial that failed, or that
/// a harness error ended, is never judged.
#[must_use]
pub const fn awaits_judge(graded: &TrialOutcome) -> bool {
    matches!(
        graded,
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::NotJudged { .. }
        }
    )
}

/// What one grader found.
enum Check {
    Passed,
    Failed(GraderFailure),
    /// A model judge gave no verdict, so the grader neither passed nor failed.
    NotJudged {
        criterion: String,
    },
}

/// What `grader` finds in `observation`.
fn check(grader: &Grader, observation: &TrialObservation) -> Check {
    let fail = |observed: String| {
        Check::Failed(GraderFailure {
            check: grader.describe(),
            observed,
        })
    };
    match grader {
        Grader::SkillLoaded { expect } => match (expect, observation.skill_loaded()) {
            (TriggerExpectation::ShouldLoad, false) => fail("the skill didn't load".to_owned()),
            (TriggerExpectation::ShouldNotLoad, true) => fail("the skill loaded".to_owned()),
            _ => Check::Passed,
        },
        Grader::CommandRan { pattern } => {
            if observation.commands().any(|command| {
                pattern
                    .as_ref()
                    .is_none_or(|pattern| pattern.is_match(command))
            }) {
                Check::Passed
            } else if pattern.is_none() {
                fail("no command ran".to_owned())
            } else {
                let ran = observation.commands().count();
                fail(format!("{ran} commands ran; none matched"))
            }
        }
        Grader::FileExists { path } => {
            let exists = observation.files.iter().any(|file| file.path == path.as_str())
                || observation.events.iter().any(|event| {
                    matches!(event, TrialEvent::FileWritten { path: written } if written == path.as_str())
                });
            if exists {
                Check::Passed
            } else {
                fail(format!("`{}` wasn't written", path.as_str()))
            }
        }
        Grader::Regex {
            target,
            pattern,
            expect,
        } => {
            let found = match target {
                RegexTarget::LastMessage => pattern.is_match(observation.last_message()),
                RegexTarget::Files => observation
                    .files
                    .iter()
                    .any(|file| pattern.is_match(&file.text)),
                RegexTarget::Trace => pattern.is_match(&observation.trace()),
            };
            match (expect, found) {
                (MatchExpectation::Matches, false) => fail("no match".to_owned()),
                (MatchExpectation::DoesNotMatch, true) => fail("it matched".to_owned()),
                _ => Check::Passed,
            }
        }
        Grader::Judge { criterion } => match observation
            .judgements
            .iter()
            .find(|judgement| &judgement.criterion == criterion)
            .map(|judgement| &judgement.verdict)
        {
            Some(JudgeVerdict::Pass) => Check::Passed,
            Some(JudgeVerdict::Fail { reason }) => fail(reason.clone()),
            Some(JudgeVerdict::Unknown) => fail(JUDGE_UNDECIDED.to_owned()),
            None => Check::NotJudged {
                criterion: criterion.clone(),
            },
        },
        Grader::StandInCalled { tool, pattern } => {
            let calls: Vec<&StandInCall> = observation
                .stand_in_calls
                .iter()
                .filter(|call| &call.tool == tool)
                .collect();
            let matched = calls.iter().any(|call| {
                pattern
                    .as_deref()
                    .is_none_or(|pattern| call.command_line().contains(pattern))
            });
            if matched {
                Check::Passed
            } else if calls.is_empty() {
                fail(format!("`{tool}` wasn't called"))
            } else {
                fail(format!(
                    "`{tool}` was called {} times with other arguments",
                    calls.len()
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::eval_suite::{CaseId, CaseSplit, RegexPattern, WorkspacePath};
    fn pattern(source: &str) -> RegexPattern {
        RegexPattern::try_new(source).unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn case(kind: CaseKind) -> EvalCase {
        EvalCase {
            id: CaseId::try_new("c").unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
            prompt: "p".to_owned(),
            kind,
            fixtures: Vec::new(),
            stand_ins: Vec::new(),
            split: CaseSplit::Tuning,
        }
    }

    fn loaded() -> TrialEvent {
        TrialEvent::SkillLoaded {
            name: "haiku".to_owned(),
            confidence: ActivityConfidence::Confirmed,
        }
    }

    fn observe(events: Vec<TrialEvent>) -> TrialObservation {
        TrialObservation {
            events,
            ..TrialObservation::default()
        }
    }

    #[test]
    fn a_judge_passes_on_a_pass_verdict_and_fails_on_a_fail_verdict() {
        let task = case(CaseKind::Task {
            graders: vec![Grader::Judge {
                criterion: "is polite".to_owned(),
            }],
        });
        let judged = |verdict| TrialObservation {
            judgements: vec![Judgement {
                criterion: "is polite".to_owned(),
                verdict,
            }],
            ..TrialObservation::default()
        };
        assert_eq!(
            grade(&task, &judged(JudgeVerdict::Pass)),
            TrialOutcome::Pass
        );
        let TrialOutcome::Fail { failed } = grade(
            &task,
            &judged(JudgeVerdict::Fail {
                reason: "it was curt".to_owned(),
            }),
        ) else {
            panic!("a fail verdict fails the grader");
        };
        assert_eq!(failed[0].check, "(model-judged) is polite");
        assert_eq!(failed[0].observed, "it was curt");
    }

    #[test]
    fn an_undecided_judge_counts_as_not_passed_and_a_judge_not_yet_run_waits() {
        let judge = Grader::Judge {
            criterion: "is polite".to_owned(),
        };
        let unknown = vec![Judgement {
            criterion: "is polite".to_owned(),
            verdict: JudgeVerdict::Unknown,
        }];
        let only_judge = case(CaseKind::Task {
            graders: vec![judge.clone()],
        });
        let observed = |judgements| TrialObservation {
            judgements,
            ..TrialObservation::default()
        };
        let undecided = grade(&only_judge, &observed(unknown.clone()));
        assert_eq!(
            undecided,
            TrialOutcome::Fail {
                failed: vec![GraderFailure {
                    check: "(model-judged) is polite".to_owned(),
                    observed: JUDGE_UNDECIDED.to_owned(),
                }]
            }
        );
        assert!(judge_undecided(&undecided));
        let waiting = grade(&only_judge, &observed(Vec::new()));
        assert_eq!(
            waiting,
            TrialOutcome::Infrastructure {
                reason: InfrastructureReason::NotJudged {
                    criterion: "is polite".to_owned()
                }
            }
        );
        assert!(awaits_judge(&waiting) && !judge_undecided(&waiting));

        // Another grader's failure fails the trial too; the judge's is still counted apart.
        let with_file = case(CaseKind::Task {
            graders: vec![
                judge,
                Grader::FileExists {
                    path: WorkspacePath::try_new("poem.md")
                        .unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
                },
            ],
        });
        let outcome = grade(&with_file, &observed(unknown));
        let TrialOutcome::Fail { failed } = outcome else {
            panic!("the missing file fails the trial: {outcome:?}");
        };
        assert_eq!(failed.len(), 2);
        assert_eq!(failed[1].check, "`poem.md` exists");
    }

    #[test]
    fn a_claude_bash_call_counts_as_one_command() {
        // Claude Code reports a Bash call as a tool call and, on its result, a finished command.
        let observation = observe(vec![
            TrialEvent::ToolCall {
                tool: "Bash".to_owned(),
                input_summary: "npm test".to_owned(),
            },
            TrialEvent::CommandFinished {
                command: "npm test".to_owned(),
                exit_code: Some(0),
            },
        ]);
        assert_eq!(observation.metrics(0).commands, 1);
        let task = case(CaseKind::Task {
            graders: vec![Grader::CommandRan {
                pattern: Some(pattern("cargo")),
            }],
        });
        let TrialOutcome::Fail { failed } = grade(&task, &observation) else {
            panic!("no command matched");
        };
        assert_eq!(failed[0].observed, "1 commands ran; none matched");
    }

    #[test]
    fn a_command_ran_grader_without_a_pattern_passes_on_any_command() {
        let any = case(CaseKind::Task {
            graders: vec![Grader::CommandRan { pattern: None }],
        });
        let ran = observe(vec![TrialEvent::CommandFinished {
            command: "ls".to_owned(),
            exit_code: Some(0),
        }]);
        assert_eq!(grade(&any, &ran), TrialOutcome::Pass);
        let TrialOutcome::Fail { failed } = grade(&any, &TrialObservation::default()) else {
            panic!("no command ran");
        };
        assert_eq!(failed[0].check, "a command runs");
        assert_eq!(failed[0].observed, "no command ran");
    }

    #[test]
    fn bounded_text_cuts_at_a_character_and_marks_the_cut() {
        assert_eq!(bounded("short", 5), "short");
        assert_eq!(bounded("abcdef", 3), "abc…");
        assert_eq!(
            bounded("ééé", 2),
            "éé…",
            "multi-byte characters are never split"
        );
        let long = "x".repeat(MAX_STEP_CHARS + 10);
        let steps = try_steps(&[TrialEvent::AssistantText { text: long }]);
        assert_eq!(steps[0].text.chars().count(), MAX_STEP_CHARS + 1);
    }

    #[test]
    fn a_stand_in_pattern_reads_the_arguments_joined_with_spaces() {
        let call = StandInCall {
            tool: "gh".to_owned(),
            arguments: ["pr", "", "create"].map(str::to_owned).to_vec(),
        };
        assert_eq!(call.command_line(), "pr  create");
    }

    #[test]
    fn try_steps_keep_what_the_viewer_shows_in_order() {
        let steps = try_steps(&[
            TrialEvent::Started { model: None },
            loaded(),
            TrialEvent::ToolCall {
                tool: "Read".to_owned(),
                input_summary: "src/Profile.tsx".to_owned(),
            },
            TrialEvent::CommandFinished {
                command: "npm test".to_owned(),
                exit_code: Some(1),
            },
            TrialEvent::AssistantText {
                text: "\nDone.\nMore detail".to_owned(),
            },
            TrialEvent::TurnEnded,
        ]);
        let kinds: Vec<TryStepKind> = steps.iter().map(|step| step.kind).collect();
        assert_eq!(
            kinds,
            [
                TryStepKind::SkillLoaded,
                TryStepKind::Read,
                TryStepKind::Command,
                TryStepKind::Reply
            ]
        );
        assert_eq!(steps[2].exit_code, Some(1));
        assert_eq!(steps[3].text, "Done.");
    }

    #[test]
    fn trigger_cases_grade_on_load_evidence_only() {
        let should = case(CaseKind::Trigger {
            expect: TriggerExpectation::ShouldLoad,
        });
        let should_not = case(CaseKind::Trigger {
            expect: TriggerExpectation::ShouldNotLoad,
        });
        let with_load = observe(vec![loaded(), TrialEvent::TurnEnded]);
        let without = observe(vec![TrialEvent::TurnEnded]);
        assert_eq!(grade(&should, &with_load), TrialOutcome::Pass);
        assert!(matches!(
            grade(&should, &without),
            TrialOutcome::Fail { .. }
        ));
        assert_eq!(grade(&should_not, &without), TrialOutcome::Pass);
        assert!(matches!(
            grade(&should_not, &with_load),
            TrialOutcome::Fail { .. }
        ));
    }

    #[test]
    fn a_harness_error_is_infrastructure_not_a_failure() {
        let should = case(CaseKind::Trigger {
            expect: TriggerExpectation::ShouldLoad,
        });
        let outcome = grade(
            &should,
            &observe(vec![TrialEvent::HarnessError {
                message: "Not logged in".to_owned(),
            }]),
        );
        assert!(matches!(outcome, TrialOutcome::Infrastructure { .. }));
    }

    #[test]
    fn task_graders_read_commands_files_messages_and_stand_ins() {
        let task = case(CaseKind::Task {
            graders: vec![
                Grader::SkillLoaded {
                    expect: TriggerExpectation::ShouldLoad,
                },
                Grader::CommandRan {
                    pattern: Some(pattern("npm (i|install)")),
                },
                Grader::FileExists {
                    path: WorkspacePath::try_new("poem.md")
                        .unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
                },
                Grader::Regex {
                    target: RegexTarget::LastMessage,
                    pattern: pattern("(?i)done"),
                    expect: MatchExpectation::Matches,
                },
                Grader::StandInCalled {
                    tool: "gh".to_owned(),
                    pattern: Some("pr create".to_owned()),
                },
            ],
        });
        let passing = TrialObservation {
            events: vec![
                loaded(),
                TrialEvent::CommandFinished {
                    command: "npm install".to_owned(),
                    exit_code: Some(0),
                },
                TrialEvent::AssistantText {
                    text: "Done.".to_owned(),
                },
            ],
            files: vec![WorkspaceFile {
                path: "poem.md".to_owned(),
                text: "fin".to_owned(),
            }],
            stand_in_calls: vec![StandInCall {
                tool: "gh".to_owned(),
                arguments: ["pr", "create", "--fill"].map(str::to_owned).to_vec(),
            }],
            judgements: Vec::new(),
        };
        assert_eq!(grade(&task, &passing), TrialOutcome::Pass);
        let metrics = passing.metrics(5);
        assert_eq!((metrics.commands, metrics.duration_ms), (1, 5));

        let TrialOutcome::Fail { failed } = grade(&task, &TrialObservation::default()) else {
            panic!("an empty trial fails every grader but the skill-loaded one");
        };
        assert_eq!(failed.len(), 4);

        // In every arm the skill-loaded grader is an indicator, never a failure.
        let without_load = TrialObservation {
            events: passing.events[1..].to_vec(),
            ..passing
        };
        assert!(!without_load.skill_loaded());
        assert_eq!(grade(&task, &without_load), TrialOutcome::Pass);
    }
}
