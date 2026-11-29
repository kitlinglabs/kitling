//! A trial's normalized events (docs/evals-plan.md, `TrialEvent`): the plumbing every transport
//! shares, and the print-mode parsers.
//!
//! [`EventSink`] holds the rules every transport follows: one skill load per trial, every text
//! bounded, and written paths relative to the workspace. Skill-load evidence uses the same rules
//! as the activity collectors, so "used" means the same thing on Usage and on Evals: Claude
//! Code's `Skill` tool call and its "Base directory for this skill" marker are confirmed loads; a
//! command whose input names the skill's folder (Codex reading `SKILL.md`) is an inferred one.

use std::path::{Component, Path, PathBuf};

use engine::eval_trial::{TrialEvent, bounded};
use engine::insights::activity::ActivityConfidence;
use serde_json::Value;

use super::{Next, Step, TrialTransport};
use crate::activity::claude_collector::skill_base_directory;
use crate::activity::path_matcher::path_boundary;
use crate::spec::PrintFormat;

/// The longest text kept from one event, in characters, so a chatty trial stays bounded.
pub const MAX_EVENT_CHARS: usize = 8 * 1024;

/// The skill a trial delivered: its name and the folder it was delivered to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkillUnderTest {
    /// The skill's slug.
    pub name: String,
    /// The delivered skill folder in the trial home.
    pub folder: PathBuf,
}

/// A trial's workspace and delivered skill folder, each as given and canonicalized once, so
/// every path check compares whole components rather than string prefixes.
#[derive(Clone, Debug)]
pub struct TrialRoots {
    workspace: PathBuf,
    workspace_canonical: PathBuf,
    skill_folder: Option<PathBuf>,
    skill_canonical: Option<PathBuf>,
}

impl TrialRoots {
    /// The roots for `workspace` and the delivered skill (`None` in the no-skill arm).
    #[must_use]
    pub fn new(workspace: &Path, skill: Option<&SkillUnderTest>) -> Self {
        let skill_folder = skill.map(|skill| skill.folder.clone());
        Self {
            workspace: workspace.to_path_buf(),
            workspace_canonical: resolve(workspace),
            skill_canonical: skill_folder.as_deref().map(resolve),
            skill_folder,
        }
    }

    /// The workspace, as given.
    #[must_use]
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Whether `path` is inside the workspace once symlinks are resolved. The path must be
    /// absolute and free of `..`; a file that doesn't exist yet is resolved through its nearest
    /// existing ancestor, so a symlink out of the workspace is refused.
    #[must_use]
    pub fn contains_in_workspace(&self, path: &Path) -> bool {
        plain_absolute(path) && resolve(path).starts_with(&self.workspace_canonical)
    }

    /// Whether `path` is the delivered skill folder or inside it.
    #[must_use]
    pub fn names_skill(&self, path: &Path) -> bool {
        plain_absolute(path)
            && [&self.skill_folder, &self.skill_canonical]
                .into_iter()
                .flatten()
                .any(|folder| path.starts_with(folder))
    }

    /// Whether free `text` (a command line, a marker) names the delivered skill folder at a
    /// path boundary.
    #[must_use]
    pub fn mentions_skill(&self, text: &str) -> bool {
        [&self.skill_folder, &self.skill_canonical]
            .into_iter()
            .flatten()
            .any(|folder| {
                let folder = folder.to_string_lossy();
                text.match_indices(&*folder).any(|(start, _)| {
                    let before = text[..start].chars().next_back();
                    let after = text[start + folder.len()..].chars().next();
                    // The whole path the folder starts, which must not climb back out of it.
                    let named = text[start..].split(|c| path_boundary(Some(c))).next();
                    path_boundary(before)
                        && (after.is_none_or(|after| after == '/') || path_boundary(after))
                        && named.is_some_and(|named| plain_absolute(Path::new(named)))
                })
            })
    }

    /// `path` relative to the workspace when it is inside it, else unchanged.
    #[must_use]
    pub fn relative(&self, path: &str) -> String {
        [&self.workspace, &self.workspace_canonical]
            .into_iter()
            .find_map(|root| Path::new(path).strip_prefix(root).ok())
            .filter(|rest| !rest.as_os_str().is_empty())
            .map_or_else(
                || path.to_owned(),
                |rest| rest.to_string_lossy().into_owned(),
            )
    }
}

/// Absolute, with no `..` component.
fn plain_absolute(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|part| part == Component::ParentDir)
}

/// `path` with symlinks resolved: its nearest existing ancestor canonicalized, then the rest of
/// its components appended as given.
fn resolve(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut current = path;
    loop {
        if let Ok(canonical) = current.canonicalize() {
            return rest
                .iter()
                .rev()
                .fold(canonical, |path, part| path.join(part));
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Where a transport's events go: the one place a trial's events are made, so every transport
/// reports one load per trial, bounded text and workspace-relative paths.
#[derive(Debug)]
pub struct EventSink {
    roots: TrialRoots,
    /// The skill's slug; `None` in the no-skill arm, which never reports a load.
    skill: Option<String>,
    loaded: bool,
    events: Vec<TrialEvent>,
}

impl EventSink {
    /// A sink for a trial in `workspace` with `skill` delivered (`None` in the no-skill arm).
    #[must_use]
    pub fn new(workspace: &Path, skill: Option<SkillUnderTest>) -> Self {
        Self {
            roots: TrialRoots::new(workspace, skill.as_ref()),
            skill: skill.map(|skill| skill.name),
            loaded: false,
            events: Vec::new(),
        }
    }

    /// The trial's workspace and skill folder, for path checks.
    #[must_use]
    pub const fn roots(&self) -> &TrialRoots {
        &self.roots
    }

    /// The skill's slug, `None` in the no-skill arm.
    #[must_use]
    pub fn skill_name(&self) -> Option<&str> {
        self.skill.as_deref()
    }

    /// The events since the last take.
    pub fn take(&mut self) -> Vec<TrialEvent> {
        std::mem::take(&mut self.events)
    }

    /// The skill loaded. One load per trial: later evidence adds nothing, and the no-skill arm
    /// never reports one.
    pub fn load(&mut self, confidence: ActivityConfidence) {
        if let Some(name) = &self.skill
            && !std::mem::replace(&mut self.loaded, true)
        {
            self.events.push(TrialEvent::SkillLoaded {
                name: name.clone(),
                confidence,
            });
        }
    }

    /// The skill loaded when `text` (a command line, a path) names its folder.
    pub fn load_if_mentioned(&mut self, text: &str, confidence: ActivityConfidence) {
        if self.roots.mentions_skill(text) {
            self.load(confidence);
        }
    }

    pub fn started(&mut self, model: Option<&str>) {
        self.events.push(TrialEvent::Started {
            model: model.map(str::to_owned),
        });
    }

    pub fn tool_call(&mut self, tool: &str, input_summary: &str) {
        self.events.push(TrialEvent::ToolCall {
            tool: tool.to_owned(),
            input_summary: bounded(input_summary, MAX_EVENT_CHARS),
        });
    }

    pub fn command_finished(&mut self, command: &str, exit_code: Option<i32>) {
        self.events.push(TrialEvent::CommandFinished {
            command: bounded(command, MAX_EVENT_CHARS),
            exit_code,
        });
    }

    /// The agent wrote `path`, kept relative to the workspace when it is inside it.
    pub fn file_written(&mut self, path: &str) {
        self.events.push(TrialEvent::FileWritten {
            path: bounded(&self.roots.relative(path), MAX_EVENT_CHARS),
        });
    }

    pub fn assistant_text(&mut self, text: &str) {
        self.events.push(TrialEvent::AssistantText {
            text: bounded(text, MAX_EVENT_CHARS),
        });
    }

    pub fn usage(&mut self, input_tokens: u64, output_tokens: u64) {
        self.events.push(TrialEvent::Usage {
            input_tokens,
            output_tokens,
        });
    }

    /// Tokens model message `message_id` used so far ([`TrialEvent::MessageUsage`]).
    pub fn message_usage(&mut self, message_id: &str, input_tokens: u64, output_tokens: u64) {
        self.events.push(TrialEvent::MessageUsage {
            message_id: message_id.to_owned(),
            input_tokens,
            output_tokens,
        });
    }

    pub fn turn_ended(&mut self) {
        self.events.push(TrialEvent::TurnEnded);
    }

    pub fn harness_error(&mut self, message: &str) {
        self.events.push(TrialEvent::HarnessError {
            message: bounded(message, MAX_EVENT_CHARS),
        });
    }

    /// A usage or rate limit refused the turn, resetting at `resets_at_ms` when the harness said.
    pub fn limit_reached(&mut self, resets_at_ms: Option<i64>) {
        self.events.push(TrialEvent::LimitReached { resets_at_ms });
    }
}

/// The string at `key` in `value`, or `""`.
#[must_use]
pub fn str_at<'v>(value: &'v Value, key: &str) -> &'v str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The count at `key` in `value`, or 0.
#[must_use]
pub fn u64_at(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// Claude Code's `usage` as (input, output) tokens: input counts cache writes and reads too.
fn claude_tokens(usage: &Value) -> (u64, u64) {
    (
        u64_at(usage, "input_tokens")
            + u64_at(usage, "cache_creation_input_tokens")
            + u64_at(usage, "cache_read_input_tokens"),
        u64_at(usage, "output_tokens"),
    )
}

/// When a Claude Code limit resets, in Unix milliseconds, from a `rate_limit_info` object
/// (`resetsAt` is Unix seconds).
fn claude_resets_at(info: Option<&Value>) -> Option<i64> {
    info?
        .get("resetsAt")
        .and_then(Value::as_i64)
        .and_then(|seconds| seconds.checked_mul(1000))
}

/// When Codex's usage-limit message says to try again, as Unix milliseconds.
///
/// "… or try again at 3:04 PM." reads as the next time of day after `now`, in `now`'s time
/// zone. `None` when the message names no time of day this reads (a reset days away also names
/// a date, whose format wasn't observed).
#[must_use]
pub fn codex_retry_at<Tz: chrono::TimeZone>(
    message: &str,
    now: &chrono::DateTime<Tz>,
) -> Option<i64> {
    const MARKER: &str = "try again at ";
    let lower = message.to_lowercase();
    let start = lower.find(MARKER)? + MARKER.len();
    let said = message.get(start..)?.trim().trim_end_matches('.').trim();
    let time = chrono::NaiveTime::parse_from_str(said, "%I:%M %p").ok()?;
    let today = now.date_naive().and_time(time);
    let at = now
        .timezone()
        .from_local_datetime(&today)
        .earliest()
        .filter(|at| at > now)
        .or_else(|| {
            now.timezone()
                .from_local_datetime(&(today + chrono::Duration::days(1)))
                .earliest()
        })?;
    Some(at.timestamp_millis())
}

/// A Claude Code `Bash` call waiting for its result.
#[derive(Debug)]
struct PendingCommand {
    tool_use_id: String,
    command: String,
}

/// A print-mode harness's output, one line at a time: Claude Code's stream-json, Codex's
/// JSONL, or Pi's JSON. The harness exits when its turn ends, so the parser never stops it.
#[derive(Debug)]
pub struct PrintParser {
    format: PrintFormat,
    sink: EventSink,
    pending_commands: Vec<PendingCommand>,
}

impl PrintParser {
    /// A parser for `format` reporting into `sink`.
    #[must_use]
    pub const fn new(format: PrintFormat, sink: EventSink) -> Self {
        Self {
            format,
            sink,
            pending_commands: Vec::new(),
        }
    }

    fn claude(&mut self, value: &Value) {
        match value.get("type").and_then(Value::as_str) {
            Some("system") if str_at(value, "subtype") == "init" => {
                self.sink
                    .started(value.get("model").and_then(Value::as_str));
            }
            Some("assistant") => {
                // A refused turn says so on its message: `api_error: "usage_limit_reached"`.
                if str_at(value, "api_error") == "usage_limit_reached" {
                    self.sink.limit_reached(claude_resets_at(
                        value.pointer("/api_error_params/rate_limit_info"),
                    ));
                }
                // Each message carries its usage so far, repeated on every content block of it:
                // what a trial stopped before its result counts.
                if let (Some(id), Some(usage)) = (
                    value.pointer("/message/id").and_then(Value::as_str),
                    value.pointer("/message/usage"),
                ) {
                    let (input, output) = claude_tokens(usage);
                    self.sink.message_usage(id, input, output);
                }
                for block in content_blocks(value) {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                self.sink.assistant_text(text);
                            }
                        }
                        Some("tool_use") => self.claude_tool_use(block),
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for block in content_blocks(value) {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(folder) = skill_base_directory(str_at(block, "text")) {
                                self.sink
                                    .load_if_mentioned(folder, ActivityConfidence::Confirmed);
                            }
                        }
                        Some("tool_result") => self.claude_tool_result(block),
                        _ => {}
                    }
                }
            }
            // The limit refused a request; a warning (`allowed_warning`) isn't one.
            Some("rate_limit_event")
                if value
                    .pointer("/rate_limit_info/status")
                    .and_then(Value::as_str)
                    == Some("rejected") =>
            {
                self.sink
                    .limit_reached(claude_resets_at(value.get("rate_limit_info")));
            }
            Some("result") => {
                if let Some(usage) = value.get("usage") {
                    let (input, output) = claude_tokens(usage);
                    self.sink.usage(input, output);
                }
                // The turn cap (`--max-turns`, trigger trials) ends the turn; it isn't the
                // harness failing, so the trial is graded on what it did.
                let capped = str_at(value, "subtype") == "error_max_turns";
                if value.get("is_error").and_then(Value::as_bool) == Some(true) && !capped {
                    let message = value
                        .get("result")
                        .and_then(Value::as_str)
                        .or_else(|| value.get("subtype").and_then(Value::as_str))
                        .unwrap_or("the harness reported an error");
                    self.sink.harness_error(message);
                }
                self.sink.turn_ended();
            }
            _ => {}
        }
    }

    fn claude_tool_use(&mut self, block: &Value) {
        let tool = str_at(block, "name");
        let input = block.get("input").unwrap_or(&Value::Null);
        let input_text;
        let summary = match tool {
            "Bash" => str_at(input, "command"),
            "Skill" => str_at(input, "skill"),
            "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => str_at(input, "file_path"),
            _ => {
                input_text = input.to_string();
                &input_text
            }
        };
        self.sink.tool_call(tool, summary);
        match tool {
            "Skill" => {
                let named = summary;
                let matches = self.sink.skill_name().is_some_and(|skill| {
                    named == skill
                        || named
                            .rsplit_once(':')
                            .is_some_and(|(_, name)| name == skill)
                });
                if matches {
                    self.sink.load(ActivityConfidence::Confirmed);
                }
            }
            "Read" => self
                .sink
                .load_if_mentioned(summary, ActivityConfidence::Inferred),
            "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => self.sink.file_written(summary),
            "Bash" => {
                if let Some(id) = block.get("id").and_then(Value::as_str) {
                    self.pending_commands.push(PendingCommand {
                        tool_use_id: id.to_owned(),
                        command: summary.to_owned(),
                    });
                }
                self.sink
                    .load_if_mentioned(summary, ActivityConfidence::Inferred);
            }
            _ => {}
        }
    }

    fn claude_tool_result(&mut self, block: &Value) {
        let id = str_at(block, "tool_use_id");
        if let Some(index) = self
            .pending_commands
            .iter()
            .position(|pending| pending.tool_use_id == id)
        {
            let pending = self.pending_commands.swap_remove(index);
            let failed = block.get("is_error").and_then(Value::as_bool) == Some(true);
            self.sink
                .command_finished(&pending.command, Some(i32::from(failed)));
        }
    }

    /// Pi's `--mode json` events: assistant messages carry text and tool calls, finished tool
    /// executions carry their arguments, and `agent_end` ends the reply (a `turn_end` follows
    /// every tool round, so it only reports usage).
    fn pi(&mut self, value: &Value) {
        match value.get("type").and_then(Value::as_str) {
            Some("session") => self.sink.started(None),
            Some("message_end") => {
                let Some(message) = value.get("message") else {
                    return;
                };
                if str_at(message, "role") != "assistant" {
                    return;
                }
                for block in message
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if str_at(block, "type") == "text"
                        && let Some(text) = block.get("text").and_then(Value::as_str)
                    {
                        self.sink.assistant_text(text);
                    }
                }
                if str_at(message, "stopReason") == "error" {
                    self.sink.harness_error(
                        message
                            .get("errorMessage")
                            .and_then(Value::as_str)
                            .unwrap_or("the model reported an error"),
                    );
                }
            }
            Some("tool_execution_end") => {
                let arguments = value.get("args").unwrap_or(&Value::Null);
                let failed = value.get("isError").and_then(Value::as_bool) == Some(true);
                match str_at(value, "toolName") {
                    "read" => {
                        let path = str_at(arguments, "path");
                        self.sink
                            .load_if_mentioned(path, ActivityConfidence::Inferred);
                        self.sink.tool_call("Read", path);
                    }
                    "bash" => {
                        let command = str_at(arguments, "command");
                        self.sink
                            .load_if_mentioned(command, ActivityConfidence::Inferred);
                        self.sink.command_finished(command, Some(i32::from(failed)));
                    }
                    "edit" | "write" => self.sink.file_written(str_at(arguments, "path")),
                    _ => {}
                }
            }
            Some("turn_end") => {
                if let Some(usage) = value.pointer("/message/usage") {
                    self.sink.usage(
                        u64_at(usage, "input")
                            + u64_at(usage, "cacheRead")
                            + u64_at(usage, "cacheWrite"),
                        u64_at(usage, "output"),
                    );
                }
            }
            Some("agent_end") => self.sink.turn_ended(),
            _ => {}
        }
    }

    fn codex(&mut self, value: &Value) {
        match value.get("type").and_then(Value::as_str) {
            Some("thread.started") => self.sink.started(None),
            Some("item.completed") => {
                let Some(item) = value.get("item") else {
                    return;
                };
                match item.get("type").and_then(Value::as_str) {
                    Some("agent_message") => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            self.sink.assistant_text(text);
                        }
                    }
                    Some("command_execution") => {
                        let command = str_at(item, "command");
                        self.sink
                            .load_if_mentioned(command, ActivityConfidence::Inferred);
                        self.sink.command_finished(
                            command,
                            item.get("exit_code")
                                .and_then(Value::as_i64)
                                .and_then(|code| i32::try_from(code).ok()),
                        );
                    }
                    Some("file_change") => {
                        for change in item
                            .get("changes")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            if let Some(path) = change.get("path").and_then(Value::as_str) {
                                self.sink.file_written(path);
                            }
                        }
                    }
                    Some("error") => self.sink.harness_error(
                        item.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("error"),
                    ),
                    _ => {}
                }
            }
            Some("turn.completed") => {
                if let Some(usage) = value.get("usage") {
                    self.sink.usage(
                        u64_at(usage, "input_tokens"),
                        u64_at(usage, "output_tokens"),
                    );
                }
                self.sink.turn_ended();
            }
            Some("turn.failed") => self.codex_error(
                value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("the turn failed"),
            ),
            Some("error") => self.codex_error(
                value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("error"),
            ),
            _ => {}
        }
    }

    /// A Codex error; a limit's ("… usage limit … try again at 3:04 PM.") also says when the
    /// limit resets.
    fn codex_error(&mut self, message: &str) {
        if message.to_lowercase().contains("limit")
            && let Some(resets_at_ms) = codex_retry_at(message, &chrono::Local::now())
        {
            self.sink.limit_reached(Some(resets_at_ms));
        }
        self.sink.harness_error(message);
    }
}

impl TrialTransport for PrintParser {
    fn start(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// The events in one line of output; an unreadable line yields none.
    fn on_line(&mut self, line: &str) -> Step {
        if let Ok(value) = serde_json::from_str::<Value>(line.trim()) {
            match self.format {
                PrintFormat::ClaudeStreamJson => self.claude(&value),
                PrintFormat::CodexExecJsonl => self.codex(&value),
                PrintFormat::PiJson => self.pi(&value),
            }
        }
        Step {
            events: self.sink.take(),
            send: Vec::new(),
            next: Next::Continue,
        }
    }
}

fn content_blocks(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .pointer("/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill() -> SkillUnderTest {
        SkillUnderTest {
            name: "haiku-writer".to_owned(),
            folder: PathBuf::from("/trial/home/.claude/skills/kitling/skills/haiku-writer"),
        }
    }

    fn parse(
        format: PrintFormat,
        skill: Option<SkillUnderTest>,
        lines: &[&str],
    ) -> Vec<TrialEvent> {
        let mut parser = PrintParser::new(format, EventSink::new(Path::new("/trial/ws"), skill));
        lines
            .iter()
            .flat_map(|line| parser.on_line(line).events)
            .collect()
    }

    /// Recorded from Claude Code 2.1.330 with the skill delivered into a trial home (Phase 0).
    const CLAUDE_LOAD: &[&str] = &[
        r#"{"type":"system","subtype":"init","model":"claude-haiku-4-5","skills":["kitling:haiku-writer"]}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Skill","input":{"skill":"kitling:haiku-writer","args":"autumn rain"}}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"Launching skill: kitling:haiku-writer"}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"text","text":"Base directory for this skill: /trial/home/.claude/skills/kitling/skills/haiku-writer\n\n# Haiku"}]}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"ls"}},{"type":"tool_use","id":"t3","name":"Write","input":{"file_path":"/trial/ws/poem.md","content":"x"}}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","is_error":false,"content":""}]}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Cold drops tap the glass"}]}}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"Cold drops","usage":{"input_tokens":2,"cache_creation_input_tokens":6476,"cache_read_input_tokens":11842,"output_tokens":35}}"#,
    ];

    #[test]
    fn claude_stream_json_reports_one_confirmed_load_and_the_work() {
        let events = parse(PrintFormat::ClaudeStreamJson, Some(skill()), CLAUDE_LOAD);
        let loads: Vec<&TrialEvent> = events
            .iter()
            .filter(|event| matches!(event, TrialEvent::SkillLoaded { .. }))
            .collect();
        assert_eq!(
            loads,
            [&TrialEvent::SkillLoaded {
                name: "haiku-writer".to_owned(),
                confidence: ActivityConfidence::Confirmed
            }]
        );
        assert!(events.contains(&TrialEvent::CommandFinished {
            command: "ls".to_owned(),
            exit_code: Some(0)
        }));
        assert!(events.contains(&TrialEvent::FileWritten {
            path: "poem.md".to_owned()
        }));
        assert!(events.contains(&TrialEvent::Usage {
            input_tokens: 18_320,
            output_tokens: 35
        }));
        assert_eq!(events.last(), Some(&TrialEvent::TurnEnded));
    }

    #[test]
    fn another_skill_of_the_same_plugin_is_not_a_load() {
        let events = parse(
            PrintFormat::ClaudeStreamJson,
            Some(skill()),
            &[
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t","name":"Skill","input":{"skill":"kitling:haiku-writer-pro"}}]}}"#,
            ],
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, TrialEvent::SkillLoaded { .. }))
        );
    }

    #[test]
    fn claude_not_logged_in_is_a_harness_error() {
        let events = parse(
            PrintFormat::ClaudeStreamJson,
            Some(skill()),
            &[
                r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login","usage":{"input_tokens":0,"output_tokens":0}}"#,
            ],
        );
        assert!(events.contains(&TrialEvent::HarnessError {
            message: "Not logged in · Please run /login".to_owned()
        }));
    }

    /// Shaped from the Claude Code 2.1.332 binary's stream-json schema (no limit was hit to
    /// record one): `rate_limit_event` with `rate_limit_info.status = "rejected"` and `resetsAt`
    /// in Unix seconds, then the refused message's `api_error`, then an error result.
    #[test]
    fn claude_reports_a_refusing_limit_and_when_it_resets() {
        let events = parse(
            PrintFormat::ClaudeStreamJson,
            Some(skill()),
            &[
                r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1800000000,"rateLimitType":"five_hour"}}"#,
                r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1800003600,"rateLimitType":"five_hour"}}"#,
                r#"{"type":"assistant","error":"rate_limit","api_error":"usage_limit_reached","api_error_params":{"rate_limit_info":{"status":"rejected","resetsAt":1800003600}},"message":{"content":[{"type":"text","text":"You've hit your 5-hour limit \u00b7 resets 3pm"}]}}"#,
                r#"{"type":"result","subtype":"success","is_error":true,"result":"You've hit your 5-hour limit \u00b7 resets 3pm"}"#,
            ],
        );
        let limits: Vec<&TrialEvent> = events
            .iter()
            .filter(|event| matches!(event, TrialEvent::LimitReached { .. }))
            .collect();
        let reached = TrialEvent::LimitReached {
            resets_at_ms: Some(1_800_003_600_000),
        };
        assert_eq!(limits, [&reached, &reached]);
        assert!(events.contains(&TrialEvent::HarnessError {
            message: "You've hit your 5-hour limit \u{b7} resets 3pm".to_owned()
        }));
    }

    #[test]
    fn codex_says_when_to_try_again_as_the_next_such_time() {
        use chrono::TimeZone as _;
        let zone = chrono::FixedOffset::east_opt(3600).unwrap_or_else(|| panic!("an offset"));
        let at = |hour, minute| {
            zone.with_ymd_and_hms(2026, 11, 29, hour, minute, 0)
                .single()
                .unwrap_or_else(|| panic!("a time"))
        };
        let said = "You've hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), \
                    or try again at 3:04 PM.";
        assert_eq!(
            codex_retry_at(said, &at(10, 0)),
            Some(at(15, 4).timestamp_millis())
        );
        // Past that time today: tomorrow's.
        assert_eq!(
            codex_retry_at(said, &at(16, 0)),
            Some((at(15, 4) + chrono::Duration::days(1)).timestamp_millis())
        );
        assert_eq!(
            codex_retry_at("You've hit your usage limit.", &at(10, 0)),
            None
        );
        assert_eq!(codex_retry_at("try again at noon", &at(10, 0)), None);
    }

    /// Shaped like Claude Code 2.1.330's stream-json: one message's usage repeated on each of
    /// its content blocks, growing, then a second message.
    const CLAUDE_TWO_MESSAGES: &[&str] = &[
        r#"{"type":"system","subtype":"init","model":"claude-haiku-4-5"}"#,
        r#"{"type":"assistant","message":{"id":"msg_1","content":[{"type":"text","text":"Let me look."}],"usage":{"input_tokens":3,"cache_creation_input_tokens":100,"cache_read_input_tokens":900,"output_tokens":1}}}"#,
        r#"{"type":"assistant","message":{"id":"msg_1","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}],"usage":{"input_tokens":3,"cache_creation_input_tokens":100,"cache_read_input_tokens":900,"output_tokens":40}}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":false,"content":""}]}}"#,
        r#"{"type":"assistant","message":{"id":"msg_2","content":[{"type":"text","text":"Done."}],"usage":{"input_tokens":5,"cache_creation_input_tokens":0,"cache_read_input_tokens":1100,"output_tokens":12}}}"#,
    ];

    #[test]
    fn a_claude_trial_stopped_early_counts_each_message_once_and_the_result_replaces_them() {
        let tokens = |lines: &[&str]| {
            let observation = engine::eval_trial::TrialObservation {
                events: parse(PrintFormat::ClaudeStreamJson, Some(skill()), lines),
                ..engine::eval_trial::TrialObservation::default()
            };
            let metrics = observation.metrics(0);
            (metrics.input_tokens, metrics.output_tokens)
        };
        // Stopped before the result: msg_1's last report (1003 in, 40 out) plus msg_2's.
        assert_eq!(tokens(CLAUDE_TWO_MESSAGES), (Some(2_108), Some(52)));
        let mut finished = CLAUDE_TWO_MESSAGES.to_vec();
        finished.push(
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Done.","usage":{"input_tokens":8,"cache_creation_input_tokens":100,"cache_read_input_tokens":2000,"output_tokens":52}}"#,
        );
        assert_eq!(tokens(&finished), (Some(2_108), Some(52)), "never both");
        assert_eq!(tokens(&[]), (None, None));
    }

    #[test]
    fn claude_reaching_its_turn_cap_ends_the_turn_without_a_harness_error() {
        let events = parse(
            PrintFormat::ClaudeStreamJson,
            Some(skill()),
            &[
                r#"{"type":"result","subtype":"error_max_turns","is_error":true,"num_turns":2,"usage":{"input_tokens":4,"output_tokens":9}}"#,
            ],
        );
        assert_eq!(
            events,
            [
                TrialEvent::Usage {
                    input_tokens: 4,
                    output_tokens: 9
                },
                TrialEvent::TurnEnded
            ]
        );
    }

    /// Recorded from codex-cli 0.144.5 with the skill delivered into a trial `CODEX_HOME`.
    #[test]
    fn codex_reading_skill_md_is_an_inferred_load() {
        let codex_skill = SkillUnderTest {
            name: "haiku-writer".to_owned(),
            folder: PathBuf::from("/trial/home/.codex/skills/haiku-writer"),
        };
        let events = parse(
            PrintFormat::CodexExecJsonl,
            Some(codex_skill),
            &[
                r#"{"type":"thread.started","thread_id":"t"}"#,
                r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"/bin/zsh -lc \"sed -n '1,240p' /trial/home/.codex/skills/haiku-writer/SKILL.md\"","exit_code":0,"status":"completed"}}"#,
                r#"{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"Autumn rain taps glass"}}"#,
                r#"{"type":"turn.completed","usage":{"input_tokens":26975,"cached_input_tokens":23040,"output_tokens":340}}"#,
            ],
        );
        assert!(events.contains(&TrialEvent::SkillLoaded {
            name: "haiku-writer".to_owned(),
            confidence: ActivityConfidence::Inferred
        }));
        assert!(events.contains(&TrialEvent::Usage {
            input_tokens: 26_975,
            output_tokens: 340
        }));
    }

    #[test]
    fn a_command_naming_a_sibling_skill_folder_is_not_a_load() {
        let codex_skill = SkillUnderTest {
            name: "haiku-writer".to_owned(),
            folder: PathBuf::from("/trial/home/.codex/skills/haiku-writer"),
        };
        for path in [
            "/trial/home/.codex/skills/haiku-writer-pro/SKILL.md",
            "/trial/home/.codex/skills/haiku-writer/../haiku-writer-pro/SKILL.md",
        ] {
            let line = serde_json::json!({
                "type": "item.completed",
                "item": { "id": "i", "type": "command_execution", "command": format!("cat {path}"), "exit_code": 0, "status": "completed" }
            });
            let events = parse(
                PrintFormat::CodexExecJsonl,
                Some(codex_skill.clone()),
                &[&line.to_string()],
            );
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, TrialEvent::SkillLoaded { .. })),
                "{path}: {events:?}"
            );
        }
    }

    /// The error lines recorded from pi 0.78.1 without a login, and tool events in its format.
    #[test]
    fn pi_json_reports_reads_of_the_skill_and_a_missing_login() {
        let pi_skill = SkillUnderTest {
            name: "haiku-writer".to_owned(),
            folder: PathBuf::from("/trial/home/.pi/agent/skills/haiku-writer"),
        };
        let events = parse(
            PrintFormat::PiJson,
            Some(pi_skill.clone()),
            &[
                r#"{"type":"session","version":3,"id":"s","cwd":"/trial/ws"}"#,
                r#"{"type":"tool_execution_end","toolName":"read","args":{"path":"/trial/home/.pi/agent/skills/haiku-writer/SKILL.md"},"isError":false}"#,
                r#"{"type":"tool_execution_end","toolName":"write","args":{"path":"/trial/ws/poem.md","content":"x"},"isError":false}"#,
                r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Rain on the glass"}],"stopReason":"stop"}}"#,
                r#"{"type":"turn_end","message":{"role":"assistant","usage":{"input":10,"output":5,"cacheRead":2,"cacheWrite":0}}}"#,
                r#"{"type":"agent_end","messages":[]}"#,
            ],
        );
        assert!(events.contains(&TrialEvent::SkillLoaded {
            name: "haiku-writer".to_owned(),
            confidence: ActivityConfidence::Inferred
        }));
        assert!(events.contains(&TrialEvent::FileWritten {
            path: "poem.md".to_owned()
        }));
        assert!(events.contains(&TrialEvent::Usage {
            input_tokens: 12,
            output_tokens: 5
        }));
        assert_eq!(events.last(), Some(&TrialEvent::TurnEnded));

        let logged_out = parse(
            PrintFormat::PiJson,
            Some(pi_skill),
            &[
                r#"{"type":"message_end","message":{"role":"assistant","content":[],"provider":"openai-codex","model":"gpt-5.5","stopReason":"error","errorMessage":"No API key for provider: openai-codex"}}"#,
            ],
        );
        assert!(logged_out.contains(&TrialEvent::HarnessError {
            message: "No API key for provider: openai-codex".to_owned()
        }));
    }

    #[test]
    fn the_no_skill_arm_never_reports_a_load() {
        let events = parse(PrintFormat::ClaudeStreamJson, None, CLAUDE_LOAD);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, TrialEvent::SkillLoaded { .. }))
        );
    }

    #[test]
    fn the_sink_reports_one_load_and_none_in_the_no_skill_arm() {
        let mut sink = EventSink::new(Path::new("/trial/ws"), Some(skill()));
        sink.load(ActivityConfidence::Inferred);
        sink.load(ActivityConfidence::Confirmed);
        assert_eq!(
            sink.take(),
            [TrialEvent::SkillLoaded {
                name: "haiku-writer".to_owned(),
                confidence: ActivityConfidence::Inferred
            }]
        );
        sink.load(ActivityConfidence::Confirmed);
        assert_eq!(sink.take(), [], "a later load adds nothing");
        let mut none = EventSink::new(Path::new("/trial/ws"), None);
        none.load(ActivityConfidence::Confirmed);
        assert_eq!(none.take(), []);
    }

    #[test]
    fn the_sink_bounds_text_and_keeps_written_paths_relative() {
        let mut sink = EventSink::new(Path::new("/trial/ws"), None);
        let long = "x".repeat(MAX_EVENT_CHARS + 50);
        sink.assistant_text(&long);
        sink.tool_call("Bash", &long);
        sink.command_finished(&long, Some(0));
        sink.harness_error(&long);
        sink.file_written("/trial/ws/notes/poem.md");
        sink.file_written("/elsewhere/poem.md");
        let events = sink.take();
        let texts: Vec<usize> = events
            .iter()
            .filter_map(|event| match event {
                TrialEvent::AssistantText { text }
                | TrialEvent::ToolCall {
                    input_summary: text,
                    ..
                }
                | TrialEvent::CommandFinished { command: text, .. }
                | TrialEvent::HarnessError { message: text } => Some(text.chars().count()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, [MAX_EVENT_CHARS + 1; 4]);
        assert_eq!(
            events[4..],
            [
                TrialEvent::FileWritten {
                    path: "notes/poem.md".to_owned()
                },
                TrialEvent::FileWritten {
                    path: "/elsewhere/poem.md".to_owned()
                }
            ]
        );
    }

    #[test]
    fn json_helpers_read_missing_keys_as_empty() {
        let value = serde_json::json!({ "name": "Bash", "count": 3, "text": 1 });
        assert_eq!(str_at(&value, "name"), "Bash");
        assert_eq!(str_at(&value, "missing"), "");
        assert_eq!(str_at(&value, "text"), "", "a number isn't a string");
        assert_eq!((u64_at(&value, "count"), u64_at(&value, "missing")), (3, 0));
    }
}
