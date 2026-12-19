//! An Agent Client Protocol client for one eval trial.
//!
//! ACP is JSON-RPC 2.0 over the agent's stdio: the client initializes, authenticates when the
//! dialect names a method, opens a session in the trial workspace, and sends the prompt. The
//! agent streams `session/update` notifications and asks `session/request_permission` before a
//! tool acts. The client answers every permission itself: reading anywhere and editing inside
//! the workspace are allowed once; everything else, commands included, is refused. Nothing is
//! ever allowed "always", so no approval outlives the trial. The turn ends with the prompt's
//! response or an error, and the client then stops the agent.

use std::path::Path;

use engine::insights::activity::ActivityConfidence;
use serde_json::{Value, json};

use super::events::{EventSink, MAX_EVENT_CHARS, str_at};
use super::{Next, Step, TrialTransport};

const INITIALIZE: u64 = 1;
const AUTHENTICATE: u64 = 2;
const NEW_SESSION: u64 = 3;
const PROMPT: u64 = 4;
const SET_MODEL: u64 = 5;

const MAX_REPLY_BYTES: usize = MAX_EVENT_CHARS * 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AcpToolKind {
    Read,
    Search,
    Think,
    Fetch,
    Edit,
    Delete,
    Move,
    Execute,
    Other,
}

impl AcpToolKind {
    fn parse(kind: &str) -> Self {
        match kind {
            "read" => Self::Read,
            "search" => Self::Search,
            "think" => Self::Think,
            "fetch" => Self::Fetch,
            "edit" => Self::Edit,
            "delete" => Self::Delete,
            "move" => Self::Move,
            "execute" => Self::Execute,
            _ => Self::Other,
        }
    }

    const fn looks(self) -> bool {
        matches!(self, Self::Read | Self::Search | Self::Think | Self::Fetch)
    }

    const fn changes_files(self) -> bool {
        matches!(self, Self::Edit | Self::Delete | Self::Move)
    }
}

#[derive(Debug)]
struct PendingTool {
    id: String,
    kind: AcpToolKind,
    path: Option<String>,
    title: String,
}

#[derive(Debug)]
pub struct AcpClient {
    prompt: String,
    auth_method: Option<String>,
    model: Option<String>,
    session_id: Option<String>,
    sink: EventSink,
    reply: String,
    tools: Vec<PendingTool>,
}

impl AcpClient {
    #[must_use]
    pub fn new(
        prompt: &str,
        auth_method: Option<String>,
        model: Option<String>,
        sink: EventSink,
    ) -> Self {
        Self {
            prompt: prompt.to_owned(),
            auth_method,
            model,
            session_id: None,
            sink,
            reply: String::new(),
            tools: Vec::new(),
        }
    }

    fn new_session(&self) -> String {
        request(
            NEW_SESSION,
            "session/new",
            &json!({ "cwd": self.sink.roots().workspace().to_string_lossy(), "mcpServers": [] }),
        )
    }

    fn prompt_request(&self, session: &str) -> String {
        request(
            PROMPT,
            "session/prompt",
            &json!({ "sessionId": session, "prompt": [{ "type": "text", "text": self.prompt }] }),
        )
    }

    fn on_message(&mut self, message: &Value) -> (Vec<String>, Next) {
        if let Some(error) = message.get("error") {
            let text = error
                .pointer("/data/message")
                .or_else(|| error.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("the agent reported an error");
            self.sink.harness_error(text);
            return (Vec::new(), Next::Stop);
        }
        let mut send = Vec::new();
        match (
            message.get("id").and_then(Value::as_u64),
            message.get("method").and_then(Value::as_str),
        ) {
            (Some(INITIALIZE), None) => {
                send.push(self.auth_method.as_ref().map_or_else(
                    || self.new_session(),
                    |method| request(AUTHENTICATE, "authenticate", &json!({ "methodId": method })),
                ));
            }
            (Some(AUTHENTICATE), None) => send.push(self.new_session()),
            (Some(NEW_SESSION), None) => {
                let session = message
                    .pointer("/result/sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.session_id = Some(session.clone());
                if let Some(model) = self.model.as_deref() {
                    send.push(request(
                        SET_MODEL,
                        "session/set_model",
                        &json!({ "sessionId": session, "modelId": model }),
                    ));
                } else {
                    let current = message
                        .pointer("/result/models/currentModelId")
                        .and_then(Value::as_str);
                    self.sink.started(current);
                    send.push(self.prompt_request(&session));
                }
            }
            (Some(SET_MODEL), None) => {
                self.sink.started(self.model.as_deref());
                let session = self.session_id.as_deref().unwrap_or_default();
                send.push(self.prompt_request(session));
            }
            (Some(PROMPT), None) => {
                if let Some((input, output)) = prompt_usage(message) {
                    self.sink.usage(input, output);
                }
                if !self.reply.trim().is_empty() {
                    let reply = std::mem::take(&mut self.reply);
                    self.sink.assistant_text(&reply);
                }
                self.sink.turn_ended();
                return (send, Next::Stop);
            }
            (Some(id), Some("session/request_permission")) => {
                send.push(self.answer_permission(id, message));
            }
            (None, Some("session/update")) => {
                if let Some(update) = message.pointer("/params/update") {
                    self.on_update(update);
                }
            }
            _ => {}
        }
        (send, Next::Continue)
    }

    fn answer_permission(&self, id: u64, message: &Value) -> String {
        let call = message.pointer("/params/toolCall").unwrap_or(&Value::Null);
        let kind = AcpToolKind::parse(call.get("kind").and_then(Value::as_str).unwrap_or("other"));
        let mut paths = call
            .get("locations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|location| location.get("path").and_then(Value::as_str))
            .peekable();
        let allowed = kind.looks()
            || (kind.changes_files()
                && paths.peek().is_some()
                && paths.all(|path| self.sink.roots().contains_in_workspace(Path::new(path))));
        let options: &[Value] = message
            .pointer("/params/options")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice);
        let wanted = if allowed { "allow_once" } else { "reject_once" };
        let option = options
            .iter()
            .find(|option| str_at(option, "kind") == wanted)
            .or_else(|| {
                options
                    .iter()
                    .find(|option| str_at(option, "kind").starts_with("reject"))
            })
            .and_then(|option| option.get("optionId"));
        let outcome = option.map_or_else(
            || json!({ "outcome": "cancelled" }),
            |option| json!({ "outcome": "selected", "optionId": option }),
        );
        json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": outcome } }).to_string()
    }

    fn on_update(&mut self, update: &Value) {
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("agent_message_chunk") => {
                if let Some(text) = update.pointer("/content/text").and_then(Value::as_str)
                    && self.reply.len() <= MAX_REPLY_BYTES
                {
                    self.reply.push_str(text);
                }
            }
            Some("tool_call") => {
                let kind = update
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("other");
                let title = str_at(update, "title");
                let path = update.pointer("/locations/0/path").and_then(Value::as_str);
                if let Some(path) = path
                    && self.sink.roots().names_skill(Path::new(path))
                {
                    self.sink.load(ActivityConfidence::Inferred);
                }
                let tool = if kind == "read" { "Read" } else { kind };
                self.sink.tool_call(tool, path.unwrap_or(title));
                self.tools.push(PendingTool {
                    id: str_at(update, "toolCallId").to_owned(),
                    kind: AcpToolKind::parse(kind),
                    path: path.map(str::to_owned),
                    title: title.to_owned(),
                });
            }
            Some("tool_call_update") => {
                let id = str_at(update, "toolCallId");
                let status = update.get("status").and_then(Value::as_str);
                if !matches!(status, Some("completed" | "failed")) {
                    return;
                }
                let Some(index) = self.tools.iter().position(|tool| tool.id == id) else {
                    return;
                };
                let tool = self.tools.swap_remove(index);
                if tool.kind == AcpToolKind::Execute {
                    self.sink
                        .command_finished(&tool.title, Some(i32::from(status == Some("failed"))));
                } else if tool.kind.changes_files()
                    && status == Some("completed")
                    && let Some(path) = &tool.path
                {
                    self.sink.file_written(path);
                }
            }
            _ => {}
        }
    }
}

impl TrialTransport for AcpClient {
    fn start(&mut self) -> Vec<String> {
        vec![request(
            INITIALIZE,
            "initialize",
            &json!({
                "protocolVersion": 1,
                "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false }
            }),
        )]
    }

    fn on_line(&mut self, line: &str) -> Step {
        let (send, next) = serde_json::from_str::<Value>(line.trim()).map_or_else(
            |_| (Vec::new(), Next::Continue),
            |message| self.on_message(&message),
        );
        Step {
            events: self.sink.take(),
            send,
            next,
        }
    }
}

fn request(id: u64, method: &str, params: &Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string()
}

fn prompt_usage(message: &Value) -> Option<(u64, u64)> {
    for pointer in ["/result/usage", "/result/_meta/antigravity/turnUsage"] {
        let Some(usage) = message.pointer(pointer) else {
            continue;
        };
        let input = usage
            .get("inputTokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(Value::as_u64);
        let output = usage
            .get("outputTokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(Value::as_u64);
        if let (Some(input), Some(output)) = (input, output) {
            return Some((input, output));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use engine::eval_trial::TrialEvent;

    use super::*;
    use crate::trial::events::SkillUnderTest;

    fn client() -> AcpClient {
        AcpClient::new(
            "Write a haiku",
            Some("cursor_login".to_owned()),
            None,
            EventSink::new(
                Path::new("/trial/ws"),
                Some(SkillUnderTest {
                    name: "haiku-writer".to_owned(),
                    folder: PathBuf::from("/trial/home/.cursor/skills/haiku-writer"),
                }),
            ),
        )
    }

    #[test]
    fn the_handshake_authenticates_opens_a_session_and_prompts() {
        let mut client = client();
        assert!(client.start()[0].contains("\"initialize\""));
        let step = client.on_line(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"authMethods":[{"id":"cursor_login"}]}}"#);
        assert!(step.send[0].contains("\"authenticate\"") && step.send[0].contains("cursor_login"));
        let step = client.on_line(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#);
        assert!(step.send[0].contains("\"session/new\"") && step.send[0].contains("/trial/ws"));
        let session: Value = serde_json::from_str(&step.send[0]).unwrap_or_default();
        assert_eq!(
            session["params"]["mcpServers"],
            json!([]),
            "no MCP server reaches a trial, so it can never start evals of its own: {session}"
        );
        let step = client.on_line(r#"{"jsonrpc":"2.0","id":3,"result":{"sessionId":"s1"}}"#);
        assert!(
            step.send[0].contains("\"session/prompt\"") && step.send[0].contains("Write a haiku")
        );
    }

    #[test]
    fn updates_become_events_and_the_reply_ends_the_turn() {
        let mut client = client();
        let mut events = Vec::new();
        for line in [
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t1","kind":"read","title":"Read SKILL.md","locations":[{"path":"/trial/home/.cursor/skills/haiku-writer/SKILL.md"}]}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t2","kind":"edit","title":"Write poem.md","locations":[{"path":"/trial/ws/poem.md"}]}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"t2","status":"completed"}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Rain on "}}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"the glass"}}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}"#,
        ] {
            events.extend(client.on_line(line).events);
        }
        assert!(events.contains(&TrialEvent::SkillLoaded {
            name: "haiku-writer".to_owned(),
            confidence: ActivityConfidence::Inferred
        }));
        assert!(events.contains(&TrialEvent::FileWritten {
            path: "poem.md".to_owned()
        }));
        assert!(events.contains(&TrialEvent::AssistantText {
            text: "Rain on the glass".to_owned()
        }));
        assert_eq!(events.last(), Some(&TrialEvent::TurnEnded));
    }

    #[test]
    fn permissions_allow_reads_and_workspace_edits_once_and_refuse_the_rest() {
        let ask = |kind: &str, path: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{{"toolCall":{{"kind":"{kind}","locations":[{{"path":"{path}"}}]}},"options":[{{"optionId":"a","kind":"allow_once"}},{{"optionId":"A","kind":"allow_always"}},{{"optionId":"r","kind":"reject_once"}}]}}}}"#
            )
        };
        let mut answering = client();
        let answer = |line: String, client: &mut AcpClient| client.on_line(&line).send.join("");
        assert!(
            answer(ask("edit", "/trial/ws/poem.md"), &mut answering).contains("\"optionId\":\"a\"")
        );
        assert!(
            answer(ask("edit", "/Users/me/.zshrc"), &mut answering).contains("\"optionId\":\"r\"")
        );
        assert!(answer(ask("execute", "/trial/ws"), &mut answering).contains("\"optionId\":\"r\""));
        assert!(!answer(ask("read", "/etc/hosts"), &mut answering).contains("\"A\""));
    }

    fn edit_answer(client: &mut AcpClient, path: &str) -> String {
        let line = json!({
            "jsonrpc": "2.0", "id": 7, "method": "session/request_permission",
            "params": {
                "toolCall": { "kind": "edit", "locations": [{ "path": path }] },
                "options": [{ "optionId": "a", "kind": "allow_once" }, { "optionId": "r", "kind": "reject_once" }]
            }
        });
        let send = client.on_line(&line.to_string()).send.join("");
        if send.contains("\"optionId\":\"a\"") {
            "allowed".to_owned()
        } else {
            send
        }
    }

    #[test]
    fn workspace_edits_are_checked_by_path_component_not_string_prefix() {
        let mut client = client();
        for (path, allowed) in [
            ("/trial/ws/poem.md", true),
            ("/trial/ws/a..b.md", true),
            ("/trial/ws/notes/poem.md", true),
            ("/trial/ws2/poem.md", false),
            ("/trial/wsx", false),
            ("/trial/ws/../ws2/poem.md", false),
            ("/trial/ws/notes/../../etc/passwd", false),
            ("poem.md", false),
        ] {
            assert_eq!(
                edit_answer(&mut client, path) == "allowed",
                allowed,
                "{path}"
            );
        }
    }

    #[test]
    fn a_symlink_out_of_the_workspace_is_not_inside_it() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let workspace = root.path().join("ws");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&workspace)?;
        std::fs::create_dir_all(&outside)?;
        std::os::unix::fs::symlink(&outside, workspace.join("link"))?;
        let mut client = AcpClient::new("p", None, None, EventSink::new(&workspace, None));
        let through_link = workspace.join("link/poem.md");
        let new_file = workspace.join("poem.md");
        assert_ne!(
            edit_answer(&mut client, &through_link.to_string_lossy()),
            "allowed"
        );
        assert_eq!(
            edit_answer(&mut client, &new_file.to_string_lossy()),
            "allowed"
        );
        Ok(())
    }

    fn loads(client: &mut AcpClient, path: &str) -> bool {
        let line = json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "update": { "sessionUpdate": "tool_call", "toolCallId": "t", "kind": "read", "title": "Read", "locations": [{ "path": path }] } }
        });
        client
            .on_line(&line.to_string())
            .events
            .iter()
            .any(|event| matches!(event, TrialEvent::SkillLoaded { .. }))
    }

    #[test]
    fn a_sibling_skill_folder_is_not_a_load_of_the_skill() {
        assert!(!loads(
            &mut client(),
            "/trial/home/.cursor/skills/haiku-writer-pro/SKILL.md"
        ));
        assert!(!loads(
            &mut client(),
            "/trial/home/.cursor/skills/haiku-writer/../haiku-writer-pro/SKILL.md"
        ));
        assert!(loads(
            &mut client(),
            "/trial/home/.cursor/skills/haiku-writer/SKILL.md"
        ));
    }

    #[test]
    fn an_authentication_error_is_a_harness_error() {
        let mut client = client();
        let step = client.on_line(r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"Authentication required","data":{"message":"Authentication required. Please run 'agent login' first."}}}"#);
        assert_eq!(
            step.events,
            [TrialEvent::HarnessError {
                message: "Authentication required. Please run 'agent login' first.".to_owned()
            }]
        );
    }

    #[test]
    fn the_prompt_response_and_an_error_end_the_turn() {
        let mut ending = client();
        assert_eq!(ending.on_line("not json").next, Next::Continue);
        let step = ending.on_line(r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}"#);
        assert_eq!(
            (step.events, step.next),
            (vec![TrialEvent::TurnEnded], Next::Stop)
        );
        let mut failing = client();
        let step = failing.on_line(r#"{"jsonrpc":"2.0","id":3,"error":{"message":"boom"}}"#);
        assert_eq!(step.next, Next::Stop);
    }

    #[test]
    fn a_long_reply_and_tool_titles_are_bounded() {
        let mut client = client();
        let chunk = json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "x".repeat(MAX_EVENT_CHARS) } } }
        })
        .to_string();
        for _ in 0..10 {
            client.on_line(&chunk);
        }
        assert!(client.reply.len() <= MAX_REPLY_BYTES + MAX_EVENT_CHARS);
        let title = "t".repeat(MAX_EVENT_CHARS * 2);
        let call = json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "update": { "sessionUpdate": "tool_call", "toolCallId": "c", "kind": "execute", "title": title } }
        });
        let done = json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "update": { "sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "failed" } }
        });
        let mut events = client.on_line(&call.to_string()).events;
        events.extend(client.on_line(&done.to_string()).events);
        events.extend(
            client
                .on_line(r#"{"jsonrpc":"2.0","id":4,"result":{}}"#)
                .events,
        );
        for event in &events {
            let text = match event {
                TrialEvent::ToolCall { input_summary, .. } => input_summary,
                TrialEvent::CommandFinished { command, exit_code } => {
                    assert_eq!(*exit_code, Some(1));
                    command
                }
                TrialEvent::AssistantText { text } => text,
                _ => continue,
            };
            assert_eq!(text.chars().count(), MAX_EVENT_CHARS + 1, "{event:?}");
        }
        assert_eq!(events.len(), 4, "{events:?}");
    }

    #[test]
    fn set_model_runs_before_prompt_and_records_usage_and_reported_model() {
        let mut client = AcpClient::new(
            "Check",
            None,
            Some("gemini-4-neon-low".to_owned()),
            EventSink::new(Path::new("/trial/ws"), None),
        );
        let init = client.on_line(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}"#);
        assert!(init.send[0].contains("\"session/new\""));
        let session = client.on_line(
            r#"{"jsonrpc":"2.0","id":3,"result":{"sessionId":"s-agy","models":{"currentModelId":"gemini-4-neon-high"}}}"#,
        );
        assert!(session.send[0].contains("\"session/set_model\""));
        assert!(session.send[0].contains("gemini-4-neon-low"));
        let set = client.on_line(r#"{"jsonrpc":"2.0","id":5,"result":{}}"#);
        assert!(set.send[0].contains("\"session/prompt\""));
        assert!(set.events.contains(&TrialEvent::Started {
            model: Some("gemini-4-neon-low".to_owned()),
        }));
        let done = client.on_line(
            r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn","_meta":{"antigravity":{"turnUsage":{"inputTokens":120,"outputTokens":45}}}}}"#,
        );
        assert!(done.events.contains(&TrialEvent::Usage {
            input_tokens: 120,
            output_tokens: 45,
        }));
        assert_eq!(done.events.last(), Some(&TrialEvent::TurnEnded));
        assert_eq!(done.next, Next::Stop);
    }
}
