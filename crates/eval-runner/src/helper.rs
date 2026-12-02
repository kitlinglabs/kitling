//! One-shot questions to Claude Code for Kitling's own use: model judges and drafted tests
//! (docs/evals-plan.md, Phase 7 and the Add tests sheet).
//!
//! A question is a separate headless run in an empty temporary folder, with the arguments the
//! Claude Code spec's `helper_args` names (read-only, no tools, the answer in a JSON schema) and
//! an allowlisted environment. The answer is the `structured_output` of its result event.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use domain::harness::HarnessId;
use harnesses::trial::{Env, Next};
use serde_json::Value;

use super::probe::{ProbeError, probe};
use super::process::{self, Ending, Stdin};

/// Variables a question passes through from the app's environment.
const PASSED_THROUGH: [&str; 6] = ["PATH", "HOME", "USER", "LOGNAME", "LANG", "TMPDIR"];

/// Claude Code on one model, answering questions in a schema.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaudeHelper {
    pub command: PathBuf,
    pub model: String,
}

/// Why a question got no answer.
#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    #[error("Claude Code's spec names no helper arguments")]
    NoHelperArguments,
    #[error("couldn't make a folder for Claude Code: {0}")]
    Folder(#[source] std::io::Error),
    #[error("couldn't start Claude Code: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("Claude Code didn't answer within {}", within(*seconds))]
    TimedOut { seconds: u64 },
    #[error("the question was cancelled")]
    Cancelled,
    #[error("Claude Code answered without the expected structured output")]
    NoStructuredOutput,
    /// Claude Code exited unsuccessfully: its exit code (`None` when a signal ended it) and the
    /// end of what it wrote to stderr, which says why (not logged in, an unknown flag, …).
    #[error("Claude Code failed ({}): {stderr_tail}", code.map_or_else(|| "killed by a signal".to_owned(), |code| format!("exit code {code}")))]
    Failed {
        code: Option<i32>,
        stderr_tail: String,
    },
}

/// How much of a failed run's stderr [`HelperError::Failed`] keeps.
const STDERR_TAIL_CHARS: usize = 500;

/// The last [`STDERR_TAIL_CHARS`] characters of `stderr`, trimmed.
fn tail(stderr: &str) -> String {
    let trimmed = stderr.trim();
    let skip = trimmed.chars().count().saturating_sub(STDERR_TAIL_CHARS);
    trimmed.chars().skip(skip).collect()
}

/// "3 minutes", "1 minute", or "45 s" for a wait that isn't whole minutes.
fn within(seconds: u64) -> String {
    match (seconds / 60, seconds % 60) {
        (1, 0) => "1 minute".to_owned(),
        (minutes, 0) if minutes > 0 => format!("{minutes} minutes"),
        _ => format!("{seconds} s"),
    }
}

impl ClaudeHelper {
    /// Claude Code on `model`, when it is installed and new enough here.
    ///
    /// # Errors
    ///
    /// Returns why Claude Code can't run ([`probe`]).
    pub fn probe(model: &str, env: Env<'_>) -> Result<Self, ProbeError> {
        let setup = probe(HarnessId::ClaudeCode, env)?;
        Ok(Self {
            command: setup.command,
            model: model.to_owned(),
        })
    }

    /// Asks `prompt`, for an answer that follows the JSON `schema`, within `timeout`.
    ///
    /// # Errors
    ///
    /// Returns why there is no answer: the spec has no helper arguments, the run couldn't start,
    /// timed out or was cancelled, or it answered without structured output.
    pub fn ask(
        &self,
        schema: &str,
        prompt: &str,
        timeout: Duration,
        env: Env<'_>,
        cancel: &AtomicBool,
    ) -> Result<Value, HelperError> {
        self.ask_counted(schema, prompt, timeout, env, cancel)
            .map(|answer| answer.value)
    }

    /// [`Self::ask`], with the tokens the question used, from its result event's usage (as a
    /// trial's are counted: input, cache and output together).
    ///
    /// # Errors
    ///
    /// Returns why there is no answer, as [`Self::ask`] does.
    pub fn ask_counted(
        &self,
        schema: &str,
        prompt: &str,
        timeout: Duration,
        env: Env<'_>,
        cancel: &AtomicBool,
    ) -> Result<Answer, HelperError> {
        let arguments = harnesses::spec::spec(HarnessId::ClaudeCode)
            .headless
            .as_ref()
            .map(|spec| spec.helper_arguments(&self.model, schema))
            .unwrap_or_default();
        if arguments.is_empty() {
            return Err(HelperError::NoHelperArguments);
        }
        let folder = tempfile::Builder::new()
            .prefix("kitling-helper-")
            .tempdir()
            .map_err(HelperError::Folder)?;
        let mut command = Command::new(&self.command);
        command
            .args(arguments)
            .arg("--")
            .arg(prompt)
            .current_dir(folder.path())
            .env_clear()
            .envs(
                PASSED_THROUGH
                    .iter()
                    .filter_map(|name| env(name).map(|value| (*name, value))),
            );
        let mut output = String::new();
        let finished = process::run(&mut command, Stdin::Null, timeout, cancel, |line| {
            output.push_str(line);
            output.push('\n');
            Next::Continue
        })
        .map_err(HelperError::Spawn)?;
        match finished.ending {
            Ending::TimedOut => Err(HelperError::TimedOut {
                seconds: timeout.as_secs(),
            }),
            Ending::Cancelled => Err(HelperError::Cancelled),
            Ending::Exited if finished.status.is_some_and(|status| !status.success()) => {
                Err(HelperError::Failed {
                    code: finished.status.and_then(|status| status.code()),
                    stderr_tail: tail(&finished.stderr),
                })
            }
            Ending::Exited | Ending::StoppedEarly => Ok(Answer {
                value: structured_output(&output).ok_or(HelperError::NoStructuredOutput)?,
                tokens: used_tokens(&output),
            }),
        }
    }
}

/// A question's answer, and the tokens it used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Answer {
    pub value: Value,
    /// Input (cache included) and output tokens together; `None` when the result reported none.
    pub tokens: Option<u64>,
}

/// The tokens the result event of Claude Code's `--output-format json` answer reports.
fn used_tokens(output: &str) -> Option<u64> {
    let value = serde_json::from_str::<Value>(output.trim()).ok()?;
    let events = match value {
        Value::Array(events) => events,
        single => vec![single],
    };
    let usage = events
        .iter()
        .filter(|event| event.get("type").and_then(Value::as_str) == Some("result"))
        .find_map(|event| event.get("usage"))?;
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    Some(
        count("input_tokens")
            + count("cache_creation_input_tokens")
            + count("cache_read_input_tokens")
            + count("output_tokens"),
    )
}

/// The `structured_output` in Claude Code's `--output-format json` answer: an array of events
/// (or one result object) whose result carries it.
#[must_use]
pub(crate) fn structured_output(output: &str) -> Option<Value> {
    let value = serde_json::from_str::<Value>(output.trim()).ok()?;
    let events = match value {
        Value::Array(events) => events,
        single => vec![single],
    };
    events
        .into_iter()
        .filter(|event| event.get("type").and_then(Value::as_str) == Some("result"))
        .find_map(|mut event| event.get_mut("structured_output").map(Value::take))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use super::*;

    #[test]
    fn a_timeout_says_how_long_it_waited_in_words() {
        assert_eq!(
            HelperError::TimedOut { seconds: 180 }.to_string(),
            "Claude Code didn't answer within 3 minutes"
        );
        assert_eq!(
            HelperError::TimedOut { seconds: 60 }.to_string(),
            "Claude Code didn't answer within 1 minute"
        );
        assert_eq!(
            HelperError::TimedOut { seconds: 45 }.to_string(),
            "Claude Code didn't answer within 45 s"
        );
    }

    /// A fake `claude` that records its arguments, then prints `answer`.
    fn fake_claude(folder: &Path, answer: &str) -> std::io::Result<ClaudeHelper> {
        let script = folder.join("fake-claude");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nfor argument in \"$@\"; do printf '%s\\n' \"$argument\"; done > '{}'\nprintf '%s\\n' '{answer}'\n",
                folder.join("args").display()
            ),
        )?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        Ok(ClaudeHelper {
            command: script,
            model: "haiku".to_owned(),
        })
    }

    fn env(name: &str) -> Option<OsString> {
        match name {
            "PATH" => Some("/usr/bin:/bin".into()),
            "SECRET_TOKEN" => Some("leak".into()),
            _ => None,
        }
    }

    #[test]
    fn a_question_passes_the_specs_read_only_arguments_and_reads_the_answer()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let helper = fake_claude(
            folder.path(),
            r#"[{"type":"system"},{"type":"result","structured_output":{"verdict":"pass"}}]"#,
        )?;
        let answer = helper.ask(
            r#"{"type":"object"}"#,
            "-is it done?",
            Duration::from_secs(20),
            &env,
            &AtomicBool::new(false),
        )?;
        assert_eq!(answer, serde_json::json!({ "verdict": "pass" }));
        let arguments: Vec<String> = std::fs::read_to_string(folder.path().join("args"))?
            .lines()
            .map(str::to_owned)
            .collect();
        for pair in [
            ["--permission-mode", "plan"],
            ["--tools", ""],
            ["--model", "haiku"],
            ["--json-schema", r#"{"type":"object"}"#],
            ["--", "-is it done?"],
        ] {
            assert!(
                arguments.windows(2).any(|window| window == pair),
                "{pair:?} in {arguments:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn no_structured_output_or_no_command_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let helper = fake_claude(folder.path(), "Not logged in")?;
        let never = AtomicBool::new(false);
        assert!(matches!(
            helper.ask("{}", "q", Duration::from_secs(20), &env, &never),
            Err(HelperError::NoStructuredOutput)
        ));
        let missing = ClaudeHelper {
            command: folder.path().join("missing"),
            model: "haiku".to_owned(),
        };
        assert!(matches!(
            missing.ask("{}", "q", Duration::from_secs(20), &env, &never),
            Err(HelperError::Spawn(_))
        ));
        Ok(())
    }

    #[test]
    fn a_failed_run_reports_its_exit_code_and_stderr() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let script = folder.path().join("failing-claude");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'Invalid API key · Please run /login' >&2\nexit 3\n",
        )?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        let helper = ClaudeHelper {
            command: script,
            model: "haiku".to_owned(),
        };
        let answer = helper.ask(
            "{}",
            "q",
            Duration::from_secs(20),
            &env,
            &AtomicBool::new(false),
        );
        assert!(
            matches!(
                &answer,
                Err(HelperError::Failed { code: Some(3), stderr_tail })
                    if stderr_tail == "Invalid API key · Please run /login"
            ),
            "{answer:?}"
        );
        Ok(())
    }

    /// A judge's tokens count against a run's budget: they are read from the result's usage.
    #[test]
    fn an_answer_says_the_tokens_it_used() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let helper = fake_claude(
            folder.path(),
            r#"[{"type":"result","structured_output":{"verdict":"pass"},"usage":{"input_tokens":12,"cache_creation_input_tokens":100,"cache_read_input_tokens":300,"output_tokens":8}}]"#,
        )?;
        let answer = helper.ask_counted(
            "{}",
            "q",
            Duration::from_secs(20),
            &env,
            &AtomicBool::new(false),
        )?;
        assert_eq!(answer.tokens, Some(420));
        assert_eq!(
            used_tokens(r#"{"type":"result","structured_output":{}}"#),
            None
        );
        Ok(())
    }

    #[test]
    fn the_answer_is_the_result_events_structured_output() {
        assert_eq!(
            structured_output(r#"{"type":"result","structured_output":{"a":1}}"#),
            Some(serde_json::json!({ "a": 1 }))
        );
        assert_eq!(
            structured_output(r#"[{"type":"assistant","structured_output":{}}]"#),
            None
        );
        assert_eq!(structured_output("Not logged in"), None);
    }
}
