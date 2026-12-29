//! One-shot questions to an enabled AI harness: model judges and drafted tests.
//!
//! A question is a separate headless run in an empty temporary folder, with the arguments the
//! harness spec's `helper_args` names (read-only, no tools, the answer in a JSON schema) and an
//! allowlisted environment.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use domain::harness::HarnessId;
use engine::eval_records::EvalSpend;
use harnesses::spec::{HeadlessTransport, PrintFormat, display_name};
use harnesses::trial::events::usd_micros;
use harnesses::trial::{Env, Next};
use serde_json::Value;

use super::environment::login_environment;
use super::probe::{ProbeError, probe};
use super::process::{self, Ending, Stdin};

/// One enabled AI harness on one model, answering questions in a schema.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalHelper {
    pub harness: HarnessId,
    pub command: PathBuf,
    pub model: String,
    pub effort: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    #[error("{harness}'s spec names no helper arguments")]
    NoHelperArguments { harness: &'static str },
    #[error("couldn't make a folder for {harness}: {source}")]
    Folder {
        harness: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("couldn't start {harness}: {source}")]
    Spawn {
        harness: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("{harness} didn't answer within {}", within(*seconds))]
    TimedOut { harness: &'static str, seconds: u64 },
    #[error("the question was cancelled")]
    Cancelled,
    #[error("{harness} answered without the expected structured output")]
    NoStructuredOutput { harness: &'static str },
    #[error("{}", failed_message(harness, *code, stderr_tail))]
    Failed {
        harness: &'static str,
        code: Option<i32>,
        stderr_tail: String,
    },
}

const STDERR_TAIL_CHARS: usize = 500;
/// Far more than an answer in a schema needs; a harness that writes more isn't answering.
const MAX_OUTPUT_BYTES: usize = 2 * process::MAX_LINE_BYTES;

fn failed_message(harness: &'static str, code: Option<i32>, stderr_tail: &str) -> String {
    let ending = code.map_or_else(
        || "killed by a signal".to_owned(),
        |code| format!("exit code {code}"),
    );
    if stderr_tail.is_empty() {
        format!("{harness} failed ({ending})")
    } else {
        format!("{harness} failed ({ending}): {stderr_tail}")
    }
}

fn tail(stderr: &str) -> String {
    let trimmed = stderr.trim();
    let skip = trimmed.chars().count().saturating_sub(STDERR_TAIL_CHARS);
    trimmed.chars().skip(skip).collect()
}

fn within(seconds: u64) -> String {
    match (seconds / 60, seconds % 60) {
        (1, 0) => "1 minute".to_owned(),
        (minutes, 0) if minutes > 0 => format!("{minutes} minutes"),
        _ => format!("{seconds} s"),
    }
}

impl EvalHelper {
    pub fn probe(
        harness: HarnessId,
        model: &str,
        effort: Option<&str>,
        env: Env<'_>,
    ) -> Result<Self, ProbeError> {
        let setup = probe(harness, env)?;
        Ok(Self {
            harness,
            command: setup.command,
            model: model.to_owned(),
            effort: effort.map(str::to_owned),
        })
    }

    /// Asks `prompt`, for an answer that follows the JSON `schema`, within `timeout`.
    pub fn ask(
        &self,
        schema: &str,
        prompt: &str,
        timeout: Duration,
        env: Env<'_>,
        cancel: &AtomicBool,
    ) -> Result<Answer, HelperError> {
        let harness_name = display_name(self.harness);
        let headless = harnesses::spec::spec(self.harness).headless.as_ref();
        if headless.is_none_or(|spec| !spec.supports_helper()) {
            return Err(HelperError::NoHelperArguments {
                harness: harness_name,
            });
        }
        let folder = tempfile::Builder::new()
            .prefix("kitling-helper-")
            .tempdir()
            .map_err(|source| HelperError::Folder {
                harness: harness_name,
                source,
            })?;
        let schema_path = folder.path().join("schema.json");
        std::fs::write(&schema_path, schema).map_err(|source| HelperError::Folder {
            harness: harness_name,
            source,
        })?;
        let schema_file = schema_path.to_string_lossy();
        let arguments = headless.map_or_default(|spec| {
            spec.helper_arguments(&self.model, schema, &schema_file, self.effort.as_deref())
        });
        if arguments.is_empty() {
            return Err(HelperError::NoHelperArguments {
                harness: harness_name,
            });
        }
        let format = headless.and_then(|spec| match &spec.transport {
            HeadlessTransport::Print { format, .. } => Some(*format),
            HeadlessTransport::Acp { .. } => None,
        });
        let mut command = Command::new(&self.command);
        command
            .args(arguments)
            .arg("--")
            .arg(prompt)
            .current_dir(folder.path())
            .env_clear()
            .envs(login_environment(self.harness, &self.command, env));
        let mut output = String::new();
        let finished = process::run(&mut command, Stdin::Null, timeout, cancel, |line| {
            output.push_str(line);
            output.push('\n');
            if output.len() > MAX_OUTPUT_BYTES {
                Next::Stop
            } else {
                Next::Continue
            }
        })
        .map_err(|source| HelperError::Spawn {
            harness: harness_name,
            source,
        })?;
        match finished.ending {
            Ending::TimedOut => Err(HelperError::TimedOut {
                harness: harness_name,
                seconds: timeout.as_secs(),
            }),
            Ending::Cancelled => Err(HelperError::Cancelled),
            Ending::Exited if finished.status.is_some_and(|status| !status.success()) => {
                let stderr = tail(&finished.stderr);
                let stderr_tail = if stderr.is_empty() {
                    tail(&output)
                } else {
                    stderr
                };
                Err(HelperError::Failed {
                    harness: harness_name,
                    code: finished.status.and_then(|status| status.code()),
                    stderr_tail,
                })
            }
            Ending::StoppedEarly => Err(HelperError::NoStructuredOutput {
                harness: harness_name,
            }),
            Ending::Exited => Ok(Answer {
                value: structured_output_for(&output, format).ok_or(
                    HelperError::NoStructuredOutput {
                        harness: harness_name,
                    },
                )?,
                spent: EvalSpend {
                    tokens: used_tokens_for(&output, format).unwrap_or(0),
                    usd_micros: reported_cost(&output),
                },
            }),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Answer {
    pub value: Value,
    pub spent: EvalSpend,
}

/// What Claude Code's closing result says the answer cost; Codex says nothing.
fn reported_cost(output: &str) -> Option<u64> {
    usd_micros(
        result_events(output)
            .iter()
            .find_map(|event| event.get("total_cost_usd")),
    )
}

/// The `result` events of Claude Code's `--output-format json`: one, or a list with the rest.
fn result_events(output: &str) -> Vec<Value> {
    let events = match serde_json::from_str::<Value>(output.trim()) {
        Ok(Value::Array(events)) => events,
        Ok(single) => vec![single],
        Err(_) => Vec::new(),
    };
    events
        .into_iter()
        .filter(|event| event.get("type").and_then(Value::as_str) == Some("result"))
        .collect()
}

fn used_tokens_for(output: &str, format: Option<PrintFormat>) -> Option<u64> {
    match format {
        Some(PrintFormat::CodexExecJsonl) => codex_used_tokens(output),
        _ => used_tokens(output),
    }
}

fn codex_used_tokens(output: &str) -> Option<u64> {
    let mut total = 0_u64;
    let mut seen = false;
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) == Some("turn.completed")
            && let Some(usage) = value.get("usage")
        {
            let input = usage
                .get("input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = usage
                .get("output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            total = total.saturating_add(input).saturating_add(output);
            seen = true;
        }
    }
    seen.then_some(total)
}

fn used_tokens(output: &str) -> Option<u64> {
    let events = result_events(output);
    let usage = events.iter().find_map(|event| event.get("usage"))?;
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    Some(
        count("input_tokens")
            + count("cache_creation_input_tokens")
            + count("cache_read_input_tokens")
            + count("output_tokens"),
    )
}

fn structured_output_for(output: &str, format: Option<PrintFormat>) -> Option<Value> {
    match format {
        Some(PrintFormat::CodexExecJsonl) => codex_structured_output(output),
        _ => structured_output(output),
    }
}

fn codex_structured_output(output: &str) -> Option<Value> {
    let mut last_message = None;
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) == Some("item.completed")
            && let Some(item) = value.get("item")
            && item.get("type").and_then(Value::as_str) == Some("agent_message")
            && let Some(text) = item.get("text").and_then(Value::as_str)
        {
            last_message = Some(text.trim().to_owned());
        }
    }
    let text = last_message?;
    serde_json::from_str(&text).ok()
}

#[must_use]
pub(crate) fn structured_output(output: &str) -> Option<Value> {
    result_events(output)
        .into_iter()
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
            HelperError::TimedOut {
                harness: "Claude Code",
                seconds: 180,
            }
            .to_string(),
            "Claude Code didn't answer within 3 minutes"
        );
        assert_eq!(
            HelperError::TimedOut {
                harness: "Claude Code",
                seconds: 60,
            }
            .to_string(),
            "Claude Code didn't answer within 1 minute"
        );
        assert_eq!(
            HelperError::TimedOut {
                harness: "Codex",
                seconds: 45,
            }
            .to_string(),
            "Codex didn't answer within 45 s"
        );
        assert_eq!(
            HelperError::Failed {
                harness: "Claude Code",
                code: Some(1),
                stderr_tail: String::new(),
            }
            .to_string(),
            "Claude Code failed (exit code 1)"
        );
    }

    fn fake_claude(folder: &Path, answer: &str) -> std::io::Result<EvalHelper> {
        let script = folder.join("fake-claude");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nfor argument in \"$@\"; do printf '%s\\n' \"$argument\"; done > '{}'\nprintf '%s\\n' '{answer}'\n",
                folder.join("args").display()
            ),
        )?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        Ok(EvalHelper {
            harness: HarnessId::ClaudeCode,
            command: script,
            model: "haiku".to_owned(),
            effort: None,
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
        assert_eq!(answer.value, serde_json::json!({ "verdict": "pass" }));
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
            Err(HelperError::NoStructuredOutput { .. })
        ));
        let missing = EvalHelper {
            harness: HarnessId::ClaudeCode,
            command: folder.path().join("missing"),
            model: "haiku".to_owned(),
            effort: None,
        };
        assert!(matches!(
            missing.ask("{}", "q", Duration::from_secs(20), &env, &never),
            Err(HelperError::Spawn { .. })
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
        let helper = EvalHelper {
            harness: HarnessId::ClaudeCode,
            command: script,
            model: "haiku".to_owned(),
            effort: None,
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
                Err(HelperError::Failed { code: Some(3), stderr_tail, .. })
                    if stderr_tail == "Invalid API key · Please run /login"
            ),
            "{answer:?}"
        );
        Ok(())
    }

    #[test]
    fn an_answer_says_the_tokens_it_used() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let helper = fake_claude(
            folder.path(),
            r#"[{"type":"result","structured_output":{"verdict":"pass"},"usage":{"input_tokens":12,"cache_creation_input_tokens":100,"cache_read_input_tokens":300,"output_tokens":8}}]"#,
        )?;
        let answer = helper.ask(
            "{}",
            "q",
            Duration::from_secs(20),
            &env,
            &AtomicBool::new(false),
        )?;
        assert_eq!(answer.spent.tokens, 420);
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
