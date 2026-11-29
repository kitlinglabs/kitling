//! Model judges (docs/evals-plan.md, Grading and Phase 7).
//!
//! A judge is a separate, read-only headless run with no tools, one criterion, and a
//! `pass | fail | unknown` schema (Claude Code's `--json-schema`). Its verdict is labelled
//! "model-judged" wherever it shows, and a judge that can't answer leaves its grader ungraded
//! rather than failing the skill.

use std::fmt::Write as _;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use engine::eval_trial::{JudgeVerdict, TrialObservation};
use harnesses::trial::Env;
use serde_json::Value;

use super::helper::{ClaudeHelper, HelperError};

/// How long a judge may take.
const JUDGE_TIMEOUT: Duration = Duration::from_secs(120);
/// The most of the trial's output a judge reads.
const MAX_JUDGED_CHARS: usize = 16 * 1024;

const SCHEMA: &str = r#"{"type":"object","properties":{"verdict":{"type":"string","enum":["pass","fail","unknown"]},"reason":{"type":"string"}},"required":["verdict","reason"]}"#;

/// What the judge is shown: the last reply and the files the trial left, bounded.
fn evidence(observation: &TrialObservation) -> String {
    let mut text = format!("Final reply:\n{}\n", observation.last_message());
    for file in &observation.files {
        if text.len() >= MAX_JUDGED_CHARS {
            break;
        }
        let _ = write!(text, "\nFile {}:\n{}\n", file.path, file.text);
    }
    text.chars().take(MAX_JUDGED_CHARS).collect()
}

/// Asks the judge whether `observation` meets `criterion`.
///
/// # Errors
///
/// Returns why the judge gave no answer; the caller leaves the criterion ungraded.
pub(crate) fn judge(
    helper: &ClaudeHelper,
    criterion: &str,
    observation: &TrialObservation,
    env: Env<'_>,
    cancel: &AtomicBool,
) -> Result<JudgeVerdict, HelperError> {
    let prompt = format!(
        "You grade one criterion of an AI agent's work. Answer pass only when the evidence \
         clearly meets it, fail when it clearly doesn't, and unknown otherwise. Judge nothing \
         else.\n\nCriterion: {criterion}\n\n{}",
        evidence(observation)
    );
    let answer = helper.ask(SCHEMA, &prompt, JUDGE_TIMEOUT, env, cancel)?;
    Ok(verdict(&answer))
}

/// The verdict in a judge's structured answer.
#[must_use]
pub(crate) fn verdict(answer: &Value) -> JudgeVerdict {
    let reason = answer
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    match answer.get("verdict").and_then(Value::as_str) {
        Some("pass") => JudgeVerdict::Pass,
        Some("fail") => JudgeVerdict::Fail {
            reason: if reason.is_empty() {
                "the judge said it fails".to_owned()
            } else {
                reason.to_owned()
            },
        },
        _ => JudgeVerdict::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::helper::structured_output;

    fn parse_verdict(output: &str) -> JudgeVerdict {
        structured_output(output).map_or(JudgeVerdict::Unknown, |answer| verdict(&answer))
    }

    #[test]
    fn verdicts_are_read_from_the_result_event() {
        let answer = |verdict: &str| {
            format!(
                r#"[{{"type":"system"}},{{"type":"result","is_error":false,"structured_output":{{"verdict":"{verdict}","reason":"three lines"}}}}]"#
            )
        };
        assert_eq!(parse_verdict(&answer("pass")), JudgeVerdict::Pass);
        assert_eq!(
            parse_verdict(&answer("fail")),
            JudgeVerdict::Fail {
                reason: "three lines".to_owned()
            }
        );
        assert_eq!(parse_verdict(&answer("unknown")), JudgeVerdict::Unknown);
        assert_eq!(parse_verdict("Not logged in"), JudgeVerdict::Unknown);
        assert_eq!(
            parse_verdict(r#"{"type":"result","is_error":true}"#),
            JudgeVerdict::Unknown
        );
        assert_eq!(
            verdict(&serde_json::json!({ "verdict": "fail", "reason": " " })),
            JudgeVerdict::Fail {
                reason: "the judge said it fails".to_owned()
            }
        );
    }
}
