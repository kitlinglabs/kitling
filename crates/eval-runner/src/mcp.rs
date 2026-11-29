//! MCP eval trials (docs/mcp-agent-ux-plan.md, Phase 3).
//!
//! One trial is Claude Code answering a case prompt headless with exactly one MCP server, named
//! in a `--mcp-config` file in the trial folder. Everything else is an ordinary trial: the
//! temporary home, the allowlisted environment, the deadline, and the normalized events.
//!
//! The caller grades the trial (the final answer, or the state the server's Library was left in)
//! and owns the server's sandbox; this module only runs it and measures it: calls to the
//! server's tools, the ones that failed, tokens and wall time. It keeps no transcript.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use domain::eval_result::{InfrastructureReason, TrialMetrics, TrialOutcome};
use domain::eval_suite::{CaseId, CaseKind, CaseSplit, EvalCase};
use domain::harness::HarnessId;
use engine::eval_trial::TrialEvent;
use harnesses::trial::Env;
use serde_json::{Value, json};

use super::probe::HarnessSetup;
use super::trial::{ArmInput, TrialRequest, run_trial};

/// The one stdio MCP server a trial may use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpServer {
    /// The server's name in the config; its tools are `mcp__<name>__<tool>`.
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
    /// The server's whole environment beyond what the harness passes on; this is where its
    /// `HOME` points into a sandbox.
    pub env: BTreeMap<String, String>,
}

impl McpServer {
    /// The `--mcp-config` document: this server and nothing else.
    #[must_use]
    pub fn config(&self) -> Value {
        json!({
            "mcpServers": {
                self.name.as_str(): {
                    "type": "stdio",
                    "command": self.command.to_string_lossy(),
                    "args": self.args,
                    "env": self.env,
                }
            }
        })
    }

    /// Claude Code's permission rule allowing every tool of this server and nothing else.
    #[must_use]
    pub fn allowed_tools(&self) -> String {
        format!("mcp__{}", self.name)
    }

    /// The prefix of this server's tool names as Claude Code reports them.
    fn tool_prefix(&self) -> String {
        format!("{}__", self.allowed_tools())
    }
}

/// Everything one MCP trial needs.
pub struct McpTrialRequest<'a> {
    pub setup: &'a HarnessSetup,
    pub prompt: &'a str,
    pub server: &'a McpServer,
    /// The pinned model, or `None` for the harness's default.
    pub model: Option<&'a str>,
    /// The chosen effort, or `None` for the harness's or model's default.
    pub effort: Option<&'a str>,
    pub timeout: Duration,
    pub budget_usd: Option<&'a str>,
    /// Where the trial's temporary folder is made; it is deleted after the trial.
    pub scratch: &'a Path,
    /// The app's environment.
    pub env: Env<'a>,
}

/// What one MCP trial measured. Counts and the final answer only, never the transcript.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpTrialRun {
    /// Why the trial says nothing about the server (a crash or the deadline before the harness
    /// started, a login failure), or `None` when it can be graded.
    pub infrastructure: Option<InfrastructureReason>,
    /// Why a trial that started didn't finish ("didn't finish within 300 s"): it counts as
    /// failed, so a hang never passes.
    pub unfinished: Option<String>,
    /// The agent's last message.
    pub answer: String,
    /// Calls to the server's tools.
    pub tool_calls: u32,
    /// Calls to the server's tools that returned an error.
    pub tool_errors: u32,
    /// Tokens and wall time.
    pub metrics: TrialMetrics,
    /// The model the harness reported, when it did.
    pub model: Option<String>,
}

/// Runs one MCP trial in Claude Code, the one harness whose headless mode takes an MCP config
/// (and, with `--strict-mcp-config` in its spec, ignores every other server).
#[must_use]
pub fn run_mcp_trial(request: &McpTrialRequest<'_>, cancel: &AtomicBool) -> McpTrialRun {
    let refused = |detail: String| McpTrialRun {
        infrastructure: Some(InfrastructureReason::Setup { detail }),
        unfinished: None,
        answer: String::new(),
        tool_calls: 0,
        tool_errors: 0,
        metrics: TrialMetrics::default(),
        model: None,
    };
    if request.setup.harness != HarnessId::ClaudeCode {
        return refused("MCP evals run in Claude Code only".to_owned());
    }
    let id = match CaseId::try_new("mcp") {
        Ok(id) => id,
        Err(error) => return refused(error.to_string()),
    };
    // No graders: the caller grades. The trial only decides whether it is infrastructure.
    let case = EvalCase {
        id,
        prompt: request.prompt.to_owned(),
        kind: CaseKind::Task {
            graders: Vec::new(),
        },
        fixtures: Vec::new(),
        stand_ins: Vec::new(),
        split: CaseSplit::Tuning,
    };
    let run = run_trial(
        &TrialRequest {
            setup: request.setup,
            case: &case,
            arm: &ArmInput::NoSkill,
            model: request.model,
            effort: request.effort,
            timeout: request.timeout,
            budget_usd: request.budget_usd,
            scratch: request.scratch,
            env: request.env,
            judge: None,
            mcp: Some(request.server),
        },
        cancel,
    );
    let ServerToolCalls {
        calls: tool_calls,
        errors: tool_errors,
        ..
    } = run.server_tool_calls.unwrap_or_default();
    let unfinished = match &run.outcome {
        TrialOutcome::Fail { failed } => failed
            .iter()
            .find(|failure| failure.check == engine::eval_ending::UNFINISHED_CHECK)
            .map(|failure| failure.observed.clone()),
        _ => None,
    };
    McpTrialRun {
        infrastructure: match run.outcome {
            TrialOutcome::Infrastructure { reason } => Some(reason),
            TrialOutcome::Pass | TrialOutcome::Fail { .. } => None,
        },
        unfinished,
        answer: last_message(&run.events).to_owned(),
        tool_calls,
        tool_errors,
        metrics: run.metrics,
        model: run.reported_model,
    }
}

/// The agent's last non-empty message.
fn last_message(events: &[TrialEvent]) -> &str {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            TrialEvent::AssistantText { text } if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or("")
}

/// Calls to one server's tools, and how many of their results were errors, counted from Claude
/// Code's stream-json line by line as the trial runs, so a transcript cut at its cap never
/// undercounts. The normalized events carry tool calls but not tool results, so both counts are
/// read here.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ServerToolCalls {
    /// The prefix of the server's tool names.
    prefix: String,
    /// The ids of the server's calls, to match their results.
    ids: Vec<String>,
    pub calls: u32,
    pub errors: u32,
}

impl ServerToolCalls {
    pub(crate) fn new(server: &McpServer) -> Self {
        Self {
            prefix: server.tool_prefix(),
            ..Self::default()
        }
    }

    /// Counts what one output line holds.
    pub(crate) fn observe(&mut self, line: &str) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let role = value.get("type").and_then(Value::as_str);
        let blocks = value
            .pointer("/message/content")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for block in blocks {
            let id = block.get("id").and_then(Value::as_str);
            match (role, block.get("type").and_then(Value::as_str)) {
                (Some("assistant"), Some("tool_use"))
                    if block
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| name.starts_with(&self.prefix)) =>
                {
                    self.calls += 1;
                    if let Some(id) = id {
                        self.ids.push(id.to_owned());
                    }
                }
                (Some("user"), Some("tool_result"))
                    if block.get("is_error").and_then(Value::as_bool) == Some(true)
                        && block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| self.ids.iter().any(|call| call == id)) =>
                {
                    self.errors += 1;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_servers_own_calls_and_their_failed_results_are_counted() {
        let transcript = [
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"mcp__kitling__resource_list","input":{}}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b","name":"mcp__other__x","input":{}},{"type":"tool_use","id":"c","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","is_error":true,"content":"bad"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","is_error":true,"content":"bad"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c","is_error":true,"content":"bad"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"d","name":"mcp__kitling__resource_get","input":{}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"d","is_error":false,"content":"ok"}]}}"#,
            "not json",
        ]
        .join("\n");
        let mut counted = ServerToolCalls {
            prefix: "mcp__kitling__".to_owned(),
            ..ServerToolCalls::default()
        };
        for line in transcript.lines() {
            counted.observe(line);
        }
        assert_eq!((counted.calls, counted.errors), (2, 1));
    }

    #[test]
    fn the_config_names_one_server_with_its_own_environment() {
        let server = McpServer {
            name: "kitling".to_owned(),
            command: PathBuf::from("/bin/kitling"),
            args: vec!["mcp".to_owned()],
            env: BTreeMap::from([("HOME".to_owned(), "/sandbox/home".to_owned())]),
        };
        assert_eq!(
            server.config(),
            json!({"mcpServers": {"kitling": {
                "type": "stdio",
                "command": "/bin/kitling",
                "args": ["mcp"],
                "env": {"HOME": "/sandbox/home"},
            }}})
        );
    }
}
