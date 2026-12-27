//! The server is dual-era. A 2025 client opens with `initialize`, which fixes the revision and
//! (without `--agent`) the caller for the process. A 2026-07-28 (stateless) request carries its
//! revision and client capabilities in `_meta` and is served on its own, before or without any
//! `initialize`: its result says `resultType: "complete"`, names the server in `_meta`, and a
//! list result carries cache hints (`ttlMs`, `cacheScope`).
//!
//! Who the server acts as comes from the launch: `kitling mcp --agent <name>` fixes it for the
//! process, and any `clientInfo` is display only. Without `--agent`, a 2025 session runs as its
//! `initialize` clientInfo name (fixed once, as before) and a stateless request as `agent:mcp`:
//! each stateless request names its client afresh, and a name the client declares per request
//! could change between calls, so it never chooses the actor.
//!
//! A session keeps one transport open between calls and releases it after [`IDLE_RELEASE`]
//! without a message, so an idle MCP server does not hold the Library. Stdout carries only
//! protocol messages; diagnostics go to stderr.
//!
//! Messages are answered in order, except a call that can take minutes ([`takes_minutes`]): it
//! runs on its own thread and session with the app, and answers when it is done. The client's
//! `notifications/cancelled` hangs that session up, which stops the work in the app too; so does
//! the end of the input, which ends the process.

use crate::{
    commands::Session,
    mcp::{calls, errors, present, prompts, resources, tools},
    transport::Target,
};
use domain::prompt_context::CONTEXT_PROMPT_PREFIX;
use engine::operation::Actor;
use protocol::{
    request::Request,
    response::{
        ContextDocumentDto, ContextDto, ContextSummaryDto, ErrorBody, ErrorCode, PageDto,
        PromptDto, PromptSummaryDto, RenderedContextDto, Response,
    },
};
use runtime::{
    ipc::Hangup,
    preferences::{AgentWritePolicy, load_agent_write_policy},
};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, Write},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;

const PROMPT_PAGE_SIZE: usize = 100;

const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

const STATELESS_PROTOCOL_VERSIONS: [&str; 1] = ["2026-07-28"];

const MISSING_REQUIRED_CLIENT_CAPABILITY: i64 = -32021;
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

const PROTOCOL_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";

const TASKS_EXTENSION: &str = "io.modelcontextprotocol/tasks";

/// How long a client may keep what never changes while this binary runs (the tools, the
/// resource templates), in milliseconds.
const STATIC_TTL_MS: u64 = 300_000;

const DISCOVER_TTL_MS: u64 = 60_000;

const TASK_POLL_INTERVAL_MS: u64 = 5_000;

const DEFAULT_CLIENT_NAME: &str = "mcp";

const IDLE_RELEASE: Duration = Duration::from_secs(30);

/// Serves MCP until stdin closes, as `agent` for the whole process when the launch names one
/// (`--agent`); otherwise as a 2025 session's client or `agent:mcp`. `target.actor` is never
/// used.
pub fn serve(target: Target, agent: Option<Actor>) -> std::io::Result<()> {
    let (sender, lines) = mpsc::channel();
    std::thread::Builder::new()
        .name("kitling-mcp-stdin".to_owned())
        .spawn(move || read_lines(std::io::stdin().lock(), |line| sender.send(line).is_ok()))?;
    let mut server = Server::new(target, agent).map_err(std::io::Error::other)?;
    loop {
        let bytes = match lines.recv_timeout(IDLE_RELEASE) {
            Ok(line) => line?,
            Err(RecvTimeoutError::Timeout) => {
                server.release();
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let reply = match decode_line(bytes) {
            Ok(line) if line.trim().is_empty() => continue,
            Ok(line) => server.handle_line(&line),
            Err(reply) => Some(reply),
        };
        if let Some(reply) = reply {
            write_message(&reply)?;
        }
    }
}

/// Writes one line, whole: a call on its own thread writes too.
fn write_message(message: &Value) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{message}")?;
    out.flush()
}

/// Hands each line of `input` (without its line ending) to `each` until the input ends, a read
/// fails (handed on, then stops) or `each` returns `false`. Lines are bytes, so one line that
/// isn't UTF-8 is answered on its own instead of ending the session.
fn read_lines(mut input: impl BufRead, mut each: impl FnMut(std::io::Result<Vec<u8>>) -> bool) {
    loop {
        let mut line = Vec::new();
        match input.read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(_) => {
                if line.last() == Some(&b'\n') {
                    line.pop();
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                }
                if !each(Ok(line)) {
                    return;
                }
            }
            Err(error) => {
                each(Err(error));
                return;
            }
        }
    }
}

fn decode_line(bytes: Vec<u8>) -> Result<String, Value> {
    String::from_utf8(bytes).map_err(|_| {
        failure(
            &Value::Null,
            PARSE_ERROR,
            "parse error: the line isn't UTF-8",
        )
    })
}

struct Server {
    session: Session,
    acting_as: Actor,
    pinned: Option<Actor>,
    initialized: Option<Actor>,
    send: fn(&Value),
    waiting: Waiting,
}

/// The calls answering on their own thread, by request id (as JSON): what stops each. A call
/// that is no longer here was cancelled, and is not answered.
type Waiting = Arc<Mutex<HashMap<String, Hangup>>>;

#[derive(Clone, Copy)]
struct Cache {
    ttl_ms: u64,
    scope: &'static str,
}

impl Cache {
    /// Never changes while this binary runs and holds nothing of the user's.
    const STATIC: Self = Self {
        ttl_ms: STATIC_TTL_MS,
        scope: "public",
    };
    const LIBRARY: Self = Self {
        ttl_ms: 0,
        scope: "private",
    };
}

fn send(message: &Value) {
    if write_message(message).is_err() {
        eprintln!("kitling mcp: could not send a message");
    }
}

/// Whether a call may wait or work for minutes, so other messages mustn't queue behind it.
fn takes_minutes(method: &str, params: &Value) -> bool {
    method == "tools/call"
        && match params.get("name").and_then(Value::as_str) {
            Some("eval_cases_draft") => true,
            Some("eval_status") => params.pointer("/arguments/wait_seconds") != Some(&json!(0)),
            _ => false,
        }
}

fn success(id: &Value, result: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn failure(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn failure_with(id: &Value, code: i64, message: &str, data: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message, "data": data }
    })
}

fn supported_versions() -> Vec<&'static str> {
    STATELESS_PROTOCOL_VERSIONS
        .iter()
        .chain(&SUPPORTED_PROTOCOL_VERSIONS)
        .copied()
        .collect()
}

fn server_info() -> Value {
    json!({ "name": "kitling", "version": env!("CARGO_PKG_VERSION") })
}

fn capabilities() -> Value {
    json!({
        "tools": { "listChanged": false },
        "prompts": { "listChanged": false },
        "resources": { "listChanged": false }
    })
}

/// A request that names its revision in `_meta` is a stateless (2026) one.
fn is_stateless(params: &Value) -> bool {
    params
        .pointer("/_meta")
        .is_some_and(|meta| meta.get(PROTOCOL_VERSION_KEY).is_some())
}

fn stateless_reply(mut reply: Value, cache: Option<Cache>) -> Value {
    let Some(result) = reply.get_mut("result").and_then(Value::as_object_mut) else {
        return reply;
    };
    let complete = result
        .entry("resultType")
        .or_insert_with(|| Value::from("complete"))
        == "complete";
    if let Value::Object(meta) = result
        .entry("_meta")
        .or_insert_with(|| Value::Object(Map::new()))
    {
        meta.insert(SERVER_INFO_KEY.to_owned(), server_info());
    }
    if let (true, Some(cache)) = (complete, cache) {
        result.insert("ttlMs".to_owned(), Value::from(cache.ttl_ms));
        result.insert("cacheScope".to_owned(), Value::from(cache.scope));
    }
    reply
}

fn task(status: &Value) -> Value {
    let state = status["state"].as_str().unwrap_or("running");
    let mut task = json!({
        "taskId": status["run_id"],
        "status": match state {
            "running" => "working",
            "cancelled" => "cancelled",
            _ => "completed",
        },
        "createdAt": status["started_at"],
        "lastUpdatedAt": status["updated_at"],
        // A run stays readable: the app keeps its record.
        "ttlMs": Value::Null,
        "pollIntervalMs": TASK_POLL_INTERVAL_MS,
    });
    if let Some(message) = status
        .get("progress")
        .or_else(|| status.get("next"))
        .and_then(Value::as_str)
    {
        task["statusMessage"] = Value::from(message);
    }
    if state != "running" && state != "cancelled" {
        let mut result = present::tool_result(status, false);
        result["resultType"] = Value::from("complete");
        task["result"] = result;
    }
    task
}

fn negotiate(requested: Option<&str>) -> Option<&'static str> {
    let requested = requested?;
    if let Some(version) = SUPPORTED_PROTOCOL_VERSIONS
        .iter()
        .find(|version| **version == requested)
    {
        return Some(version);
    }
    let newest = SUPPORTED_PROTOCOL_VERSIONS[0];
    let is_revision = requested.len() == newest.len()
        && requested.bytes().zip(newest.bytes()).all(|(byte, shape)| {
            byte.is_ascii_digit() == shape.is_ascii_digit()
                && (byte.is_ascii_digit() || byte == b'-')
        });
    (is_revision && requested > newest).then_some(newest)
}

fn instructions(policy: AgentWritePolicy) -> String {
    let policy = match policy {
        AgentWritePolicy::On => {
            "Agent changes are on: a change applies at once as a version the user can undo in \
             Kitling, and anything it leaves for the user to decide (such as tools it lets run \
             without asking) is listed under waiting_for_you in the reply, with a url to give \
             the user that opens the decision in Kitling."
        }
        AgentWritePolicy::Off => {
            "This Library is read-only for agents: reads work, and every change is refused \
             until the user allows changes in Kitling → Settings → Agents."
        }
    };
    format!(
        "Kitling keeps the user's skills, agents, commands, and instructions and delivers them \
         to their AI harnesses, along with reusable prompts and contexts. {policy} Call status \
         first for the harnesses you can install into. Find anything with search and read it \
         with get, by its slug (or id) and kind; get with render true loads a context. Create or \
         change items with save, remove them with delete, and install with install. Changes and \
         deletes need if_match: the etag from your last get or save. To try a change to a skill, \
         agent, command or instruction without it reaching the user's harnesses, save it with \
         publish false and, once it is the one to keep, publish it with publish. To improve a \
         skill against its evals, loop: save with publish false, eval_run with that revision_id, \
         eval_status until it ends, eval_results for the verdict, and publish the version that \
         is better. When the user wants to send feedback about Kitling, draft it with \
         send_feedback, then submit it with gh if they asked you to, or give them its url."
    )
}

impl Server {
    fn new(
        mut target: Target,
        pinned: Option<Actor>,
    ) -> Result<Self, engine::operation::ActorError> {
        let acting_as = match &pinned {
            Some(agent) => agent.clone(),
            None => Actor::agent(DEFAULT_CLIENT_NAME)?,
        };
        target.actor = acting_as.clone();
        Ok(Self {
            session: Session::new(target),
            acting_as,
            pinned,
            initialized: None,
            send,
            waiting: Waiting::default(),
        })
    }

    /// Runs the next requests as `actor`, reopening the transport only when it changes.
    fn act_as(&mut self, actor: Actor) {
        if actor != self.acting_as {
            self.acting_as = actor.clone();
            self.session.set_actor(actor);
        }
    }

    /// Who a stateless request runs as: the launch's agent, else `agent:mcp`, never a name the
    /// request declares.
    fn stateless_actor(&self) -> Actor {
        self.pinned.clone().unwrap_or_else(|| {
            Actor::agent(DEFAULT_CLIENT_NAME).unwrap_or_else(|_| self.acting_as.clone())
        })
    }

    fn release(&mut self) {
        self.session.release();
    }

    fn handle_line(&mut self, line: &str) -> Option<Value> {
        match serde_json::from_str::<Value>(line) {
            Err(_) => Some(failure(&Value::Null, PARSE_ERROR, "parse error")),
            // Revision 2025-03-26 may send several messages as one: their answers go back as one.
            Ok(Value::Array(batch)) if !batch.is_empty() => {
                let replies: Vec<Value> = batch
                    .iter()
                    .filter_map(|message| self.handle(message))
                    .collect();
                (!replies.is_empty()).then_some(Value::Array(replies))
            }
            Ok(message) => {
                if self.answers_later(&message) {
                    None
                } else {
                    self.handle(&message)
                }
            }
        }
    }

    /// Whether `message` is a call that takes minutes and now answers on its own thread.
    fn answers_later(&self, message: &Value) -> bool {
        let (Some(id), Some(method), Some(params)) = (
            message.get("id"),
            message.get("method").and_then(Value::as_str),
            message.get("params"),
        ) else {
            return false;
        };
        takes_minutes(method, params) && self.answer_later(id, method, params)
    }

    fn handle(&mut self, message: &Value) -> Option<Value> {
        if !message.is_object() {
            return Some(failure(
                &Value::Null,
                INVALID_REQUEST,
                "a message is a JSON-RPC object",
            ));
        }
        let id = message.get("id");
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return id.map(|id| failure(id, INVALID_REQUEST, "missing method"));
        };
        // Notifications (no id) are never answered.
        let Some(id) = id else {
            if method == "notifications/cancelled"
                && let Some(call) = message.pointer("/params/requestId")
            {
                self.cancel(call);
            }
            return None;
        };
        let params = message.get("params").unwrap_or(&Value::Null);
        Some(self.answer(id, method, params))
    }

    fn answer(&mut self, id: &Value, method: &str, params: &Value) -> Value {
        if is_stateless(params) {
            self.stateless(id, method, params)
        } else {
            self.legacy(id, method, params)
        }
    }

    /// Answers a call on its own thread, with its own session with the app; `false` when it must
    /// be answered here: before `initialize`, or with no app to wait for.
    fn answer_later(&self, id: &Value, method: &str, params: &Value) -> bool {
        let actor = if is_stateless(params) {
            Some(self.stateless_actor())
        } else {
            self.initialized.clone()
        };
        let Some(actor) = actor else {
            return false;
        };
        let Some((session, hangup)) = self.session.waiting(actor.clone()) else {
            return false;
        };
        let mut server = Self {
            session,
            acting_as: actor,
            pinned: self.pinned.clone(),
            initialized: self.initialized.clone(),
            send: self.send,
            waiting: Arc::clone(&self.waiting),
        };
        let key = id.to_string();
        self.waiting_calls().insert(key.clone(), hangup);
        let (id, method, params) = (id.clone(), method.to_owned(), params.clone());
        let started = std::thread::Builder::new()
            .name("kitling-mcp-call".to_owned())
            .spawn(move || {
                let reply = server.answer(&id, &method, &params);
                let cancelled = server.waiting_calls().remove(&id.to_string()).is_none();
                if !cancelled {
                    (server.send)(&reply);
                }
            });
        if started.is_err() {
            self.waiting_calls().remove(&key);
        }
        started.is_ok()
    }

    fn cancel(&self, id: &Value) {
        let call = self.waiting_calls().remove(&id.to_string());
        if let Some(call) = call {
            call.hang_up();
        }
    }

    fn waiting_calls(&self) -> MutexGuard<'_, HashMap<String, Hangup>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn legacy(&mut self, id: &Value, method: &str, params: &Value) -> Value {
        match method {
            "initialize" => return self.initialize(id, params),
            "ping" => return success(id, &json!({})),
            "tools/list" => return success(id, &json!({ "tools": &*tools::TOOLS })),
            "server/discover" => {
                return failure(
                    id,
                    INVALID_PARAMS,
                    &format!(
                        "server/discover needs _meta with {PROTOCOL_VERSION_KEY} and \
                         {CLIENT_CAPABILITIES_KEY}"
                    ),
                );
            }
            "tools/call"
            | "prompts/list"
            | "prompts/get"
            | "resources/list"
            | "resources/read"
            | "resources/templates/list" => {}
            _ => return failure(id, METHOD_NOT_FOUND, "method not found"),
        }
        let Some(actor) = self.initialized.clone() else {
            return failure(
                id,
                INVALID_REQUEST,
                "the server is not initialized; send initialize first",
            );
        };
        self.act_as(actor);
        match method {
            "tools/call" => self.call(id, params, false),
            "prompts/list" => self.list_prompts(id, params),
            "prompts/get" => self.get_prompt(id, params),
            _ => self.resources(id, method, params),
        }
    }

    fn stateless(&mut self, id: &Value, method: &str, params: &Value) -> Value {
        let meta = &params["_meta"];
        let requested = &meta[PROTOCOL_VERSION_KEY];
        if !requested
            .as_str()
            .is_some_and(|version| STATELESS_PROTOCOL_VERSIONS.contains(&version))
        {
            return failure_with(
                id,
                UNSUPPORTED_PROTOCOL_VERSION,
                "Unsupported protocol version; the 2025 revisions start with initialize",
                &json!({ "supported": supported_versions(), "requested": requested }),
            );
        }
        let Some(client) = meta
            .get(CLIENT_CAPABILITIES_KEY)
            .filter(|value| value.is_object())
        else {
            return failure(
                id,
                INVALID_PARAMS,
                &format!("the request's _meta needs {CLIENT_CAPABILITIES_KEY}"),
            );
        };
        let tasks = client
            .get("extensions")
            .and_then(|extensions| extensions.get(TASKS_EXTENSION))
            .is_some();
        self.act_as(self.stateless_actor());
        let (reply, cache) = match method {
            "server/discover" => {
                let mut offered = capabilities();
                offered["extensions"] = json!({ (TASKS_EXTENSION): {} });
                (
                    success(
                        id,
                        &json!({
                            "supportedVersions": supported_versions(),
                            "capabilities": offered,
                            "instructions": instructions(load_agent_write_policy())
                        }),
                    ),
                    Some(Cache {
                        ttl_ms: DISCOVER_TTL_MS,
                        scope: "private",
                    }),
                )
            }
            "tools/list" => (
                success(id, &json!({ "tools": &*tools::TOOLS })),
                Some(Cache::STATIC),
            ),
            "tools/call" => (self.call(id, params, tasks), None),
            "prompts/list" => (self.list_prompts(id, params), Some(Cache::LIBRARY)),
            "prompts/get" => (self.get_prompt(id, params), None),
            "resources/list" | "resources/read" => {
                (self.resources(id, method, params), Some(Cache::LIBRARY))
            }
            "resources/templates/list" => (self.resources(id, method, params), Some(Cache::STATIC)),
            "tasks/get" | "tasks/update" | "tasks/cancel" if !tasks => (
                failure_with(
                    id,
                    MISSING_REQUIRED_CLIENT_CAPABILITY,
                    "Missing required client capability",
                    &json!({ "requiredCapabilities": { "extensions": { (TASKS_EXTENSION): {} } } }),
                ),
                None,
            ),
            "tasks/get" | "tasks/update" | "tasks/cancel" => (self.tasks(id, method, params), None),
            _ => (failure(id, METHOD_NOT_FOUND, "method not found"), None),
        };
        stateless_reply(reply, cache)
    }

    fn tasks(&mut self, id: &Value, method: &str, params: &Value) -> Value {
        let Some(task_id) = params.get("taskId").and_then(Value::as_str) else {
            return failure(id, INVALID_PARAMS, &format!("{method} needs a taskId"));
        };
        let run = Map::from_iter([("run_id".to_owned(), Value::from(task_id))]);
        if method == "tasks/cancel" {
            return match calls::call("eval_cancel", &run, &mut self.session, None) {
                Ok(_) => success(id, &json!({})),
                Err(failed) => library_failure(id, &failed.response),
            };
        }
        match self.run_status(task_id) {
            Ok(status) if method == "tasks/get" => success(id, &task(&status)),
            Ok(_) => success(id, &json!({})),
            Err(failed) => library_failure(id, &failed.response),
        }
    }

    fn run_status(&mut self, run_id: &str) -> Result<Value, calls::Failure> {
        let arguments = Map::from_iter([
            ("run_id".to_owned(), Value::from(run_id)),
            ("wait_seconds".to_owned(), Value::from(0)),
        ]);
        calls::call("eval_status", &arguments, &mut self.session, None)
    }

    fn initialize(&mut self, id: &Value, params: &Value) -> Value {
        // Initialization happens once per session (MCP lifecycle), so a second `initialize`
        // cannot rename the agent mid-session.
        if self.initialized.is_some() {
            return failure(id, INVALID_REQUEST, "the server is already initialized");
        }
        let requested = params.get("protocolVersion").and_then(Value::as_str);
        let Some(version) = negotiate(requested) else {
            return failure(
                id,
                INVALID_PARAMS,
                &format!(
                    "unsupported protocolVersion {requested:?}; this server supports {}",
                    SUPPORTED_PROTOCOL_VERSIONS.join(", ")
                ),
            );
        };
        // The launch's agent wins; otherwise whatever the client claims, it stays an agent.
        let actor = self.pinned.clone().unwrap_or_else(|| {
            params
                .pointer("/clientInfo/name")
                .and_then(Value::as_str)
                .and_then(|name| Actor::agent(name).ok())
                .unwrap_or_else(|| self.stateless_actor())
        });
        self.initialized = Some(actor);
        success(
            id,
            &json!({
                "protocolVersion": version,
                "capabilities": capabilities(),
                "serverInfo": server_info(),
                "instructions": instructions(load_agent_write_policy())
            }),
        )
    }

    fn library_data(&mut self, id: &Value, request: Request) -> Result<Value, Value> {
        let response = self.session.request(request);
        if response.ok {
            Ok(response.data.unwrap_or_default())
        } else {
            Err(library_failure(id, &response))
        }
    }

    fn list_prompts(&mut self, id: &Value, params: &Value) -> Value {
        let offset = match params.get("cursor") {
            None | Some(Value::Null) => 0,
            Some(cursor) => match cursor.as_str().and_then(|cursor| cursor.parse().ok()) {
                Some(offset) => offset,
                None => return failure(id, INVALID_PARAMS, "invalid cursor"),
            },
        };
        let builtins = prompts::listed();
        let mut entries = builtins.iter().skip(offset).cloned().collect::<Vec<_>>();
        let prompt_offset = offset.saturating_sub(builtins.len());
        let prompts = match self.page::<PromptSummaryDto>(
            id,
            Request::PromptList {
                query: String::new(),
                offset: prompt_offset,
                limit: PROMPT_PAGE_SIZE - entries.len(),
            },
        ) {
            Ok(page) => page,
            Err(failed) => return failed,
        };
        entries.extend(prompts.entries.iter().map(|prompt| {
            json!({
                "name": prompt.slug,
                "title": prompt.name,
                "description": prompt.description
            })
        }));
        let remaining = PROMPT_PAGE_SIZE.saturating_sub(entries.len());
        let contexts = match self.page::<ContextSummaryDto>(
            id,
            Request::ContextList {
                query: String::new(),
                offset: offset.saturating_sub(builtins.len() + prompts.total_count),
                limit: remaining.max(1),
            },
        ) {
            Ok(page) => page,
            Err(failed) => return failed,
        };
        entries.extend(contexts.entries.iter().take(remaining).map(|context| {
            json!({
                "name": format!("{CONTEXT_PROMPT_PREFIX}{}", context.slug),
                "title": format!("Context: {}", context.title),
                "description": resources::context_description(context)
            })
        }));
        let total = builtins.len() + prompts.total_count + contexts.total_count;
        let next = offset + entries.len();
        let mut result = json!({ "prompts": entries });
        if next > offset && next < total {
            result["nextCursor"] = Value::String(next.to_string());
        }
        success(id, &result)
    }

    fn resources(&mut self, id: &Value, method: &str, params: &Value) -> Value {
        let result = match method {
            "resources/list" => resources::list(&mut self.session, params.get("cursor")),
            "resources/read" => {
                resources::read(&mut self.session, params.get("uri").and_then(Value::as_str))
            }
            _ => Ok(resources::templates()),
        };
        match result {
            Ok(result) => success(id, &result),
            Err(resources::Refusal::InvalidParams(message)) => {
                failure(id, INVALID_PARAMS, &message)
            }
            Err(resources::Refusal::Internal(message)) => failure(id, INTERNAL_ERROR, &message),
        }
    }

    fn page<T: serde::de::DeserializeOwned>(
        &mut self,
        id: &Value,
        request: Request,
    ) -> Result<PageDto<T>, Value> {
        self.library_data(id, request)
            .and_then(|data| decode(id, data))
    }

    fn get_prompt(&mut self, id: &Value, params: &Value) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return failure(id, INVALID_PARAMS, "prompts/get needs a prompt name");
        };
        let message = match name {
            prompts::SAVE_CONTEXT => {
                let context = params
                    .pointer("/arguments/context")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|context| !context.is_empty());
                let current = match context.map(|context| self.current_context(id, context)) {
                    Some(Ok(current)) => Some(current),
                    Some(Err(failed)) => return failed,
                    None => None,
                };
                Ok((
                    "Save this session as a Kitling Context".to_owned(),
                    prompts::save_context(load_agent_write_policy(), current.as_ref()),
                ))
            }
            prompts::SAVE_PROMPT => Ok((
                "Save a request as a Kitling Prompt".to_owned(),
                prompts::save_prompt(load_agent_write_policy()),
            )),
            name => match name.strip_prefix(CONTEXT_PROMPT_PREFIX) {
                Some(slug) => self
                    .library_data(
                        id,
                        Request::ContextRender {
                            id: slug.to_owned(),
                        },
                    )
                    .and_then(|data| decode::<RenderedContextDto>(id, data))
                    .map(|rendered| {
                        (
                            format!("Load the {} context", rendered.title),
                            format!(
                                "{}\nReply \"Loaded {}\" and wait for my task.",
                                rendered.text, rendered.title
                            ),
                        )
                    }),
                None => self
                    .library_data(
                        id,
                        Request::PromptGet {
                            id: name.to_owned(),
                        },
                    )
                    .and_then(|data| decode::<PromptDto>(id, data))
                    .map(|prompt| (prompt.description, prompt.content)),
            },
        };
        match message {
            Ok((description, text)) => success(
                id,
                &json!({
                    "description": description,
                    "messages": [{
                        "role": "user",
                        "content": { "type": "text", "text": text }
                    }]
                }),
            ),
            Err(failed) => failed,
        }
    }

    fn current_context(
        &mut self,
        id: &Value,
        context: &str,
    ) -> Result<prompts::CurrentContext, Value> {
        let current = self
            .library_data(
                id,
                Request::ContextGet {
                    id: context.to_owned(),
                },
            )
            .and_then(|data| decode::<ContextDto>(id, data))?;
        let notes = current
            .documents
            .iter()
            .map(|document| {
                self.library_data(
                    id,
                    Request::ContextDocumentGet {
                        id: document.id.clone(),
                    },
                )
                .and_then(|data| decode::<ContextDocumentDto>(id, data))
                .map(|note| (note.relative_path, note.body))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(prompts::CurrentContext {
            slug: current.slug,
            title: current.title,
            etag: current.updated_at,
            notes,
            files: current.files.into_iter().map(|file| file.path).collect(),
        })
    }

    fn call(&mut self, id: &Value, params: &Value, tasks: bool) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return failure(id, INVALID_PARAMS, "tools/call needs a tool name");
        };
        let Some(tool) = tools::find(name).and_then(|tool| tool["name"].as_str()) else {
            return failure(id, INVALID_PARAMS, &format!("unknown tool {name:?}"));
        };
        let arguments = match params.get("arguments") {
            Some(Value::Object(fields)) => fields.clone(),
            None | Some(Value::Null) => Map::new(),
            Some(_) => return failure(id, INVALID_PARAMS, "tool arguments must be an object"),
        };
        // A call with a progress token hears how a long wait goes (MCP progress notifications);
        // they go out on stdout ahead of the result.
        let token = params.pointer("/_meta/progressToken").cloned();
        let mut notify = |progress: u64, total: Option<u64>, message: &str| {
            if let Some(token) = &token {
                let mut params = json!({
                    "progressToken": token,
                    "progress": progress,
                    "message": message,
                });
                if let Some(total) = total {
                    params["total"] = json!(total);
                }
                (self.send)(&json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/progress",
                    "params": params,
                }));
            }
        };
        let progress: Option<calls::Progress<'_>> = token.is_some().then_some(&mut notify);
        let result = match calls::call(tool, &arguments, &mut self.session, progress) {
            Ok(structured) if tasks && tool == "eval_run" && structured["state"] == "running" => {
                // The run is recorded before its task answers, so a tasks/get finds it.
                let run_id = structured["run_id"].as_str().unwrap_or_default().to_owned();
                return match self.run_status(&run_id) {
                    Ok(status) => {
                        let mut created = task(&status);
                        created["resultType"] = Value::from("task");
                        success(id, &created)
                    }
                    Err(failed) => success(id, &Self::failed("eval_status", &arguments, &failed)),
                };
            }
            Ok(structured) => present::tool_result(&structured, false),
            Err(failed) => Self::failed(tool, &arguments, &failed),
        };
        success(id, &result)
    }

    fn failed(tool: &str, arguments: &Map<String, Value>, failed: &calls::Failure) -> Value {
        let response = &failed.response;
        let error = response
            .error
            .clone()
            .unwrap_or_else(|| ErrorBody::new(ErrorCode::Internal, "the Library request failed"));
        eprintln!(
            "kitling mcp: {tool} failed: {}: {}",
            error.code.as_str(),
            error.message
        );
        let message = if tool.starts_with("eval_") {
            errors::eval_message(arguments, &error, response.data.as_ref())
        } else {
            errors::message(arguments, &error, response.data.as_ref(), failed.other_kind)
        };
        present::tool_result(
            &errors::structured(
                &error,
                message,
                response.data.as_ref(),
                response.etag.as_deref(),
            ),
            true,
        )
    }
}

impl calls::Library for Session {
    fn request(&mut self, request: Request) -> Response {
        Self::request(self, request)
    }
}

fn decode<T: serde::de::DeserializeOwned>(id: &Value, data: Value) -> Result<T, Value> {
    serde_json::from_value(data).map_err(|error| failure(id, INTERNAL_ERROR, &error.to_string()))
}

fn library_failure(id: &Value, response: &Response) -> Value {
    let Some(error) = &response.error else {
        return failure(id, INTERNAL_ERROR, "the Library request failed");
    };
    let code = match error.code {
        ErrorCode::NotFound | ErrorCode::Usage => INVALID_PARAMS,
        _ => INTERNAL_ERROR,
    };
    failure(id, code, errors::strip(&error.message))
}

#[cfg(test)]
mod tests {
    use super::{decode_line, instructions, negotiate, read_lines};

    #[test]
    fn a_line_that_is_not_utf8_is_answered_and_reading_goes_on() {
        let input: &[u8] = b"{\"a\":1}\r\n\xff\xfe\n{\"b\":2}";
        let mut lines = Vec::new();
        read_lines(input, |line| {
            lines.push(line.map_err(|error| error.kind()));
            true
        });
        assert_eq!(
            lines,
            [
                Ok(b"{\"a\":1}".to_vec()),
                Ok(b"\xff\xfe".to_vec()),
                Ok(b"{\"b\":2}".to_vec())
            ]
        );
        let reply = decode_line(b"\xff\xfe".to_vec());
        assert!(
            matches!(&reply, Err(reply) if reply["error"]["code"] == super::PARSE_ERROR
                && reply["id"].is_null()),
            "{reply:?}"
        );
        assert_eq!(decode_line(b"{}".to_vec()), Ok("{}".to_owned()));
    }
    use runtime::preferences::AgentWritePolicy;

    #[test]
    fn protocol_versions_negotiate_against_the_supported_revisions() {
        assert_eq!(negotiate(Some("2025-03-26")), Some("2025-03-26"));
        assert_eq!(negotiate(Some("2025-06-18")), Some("2025-06-18"));
        assert_eq!(negotiate(Some("2025-11-25")), Some("2025-11-25"));
        assert_eq!(
            negotiate(Some("2026-07-28")),
            Some("2025-11-25"),
            "a stateless revision's client that sends `initialize` gets the newest one that has it"
        );
        assert_eq!(negotiate(Some("2099-01-01")), Some("2025-11-25"));
        for refused in [None, Some("2024-11-05"), Some("zzzz-zz-zz"), Some("latest")] {
            assert_eq!(negotiate(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn the_instructions_say_which_write_policy_applies() {
        let on = instructions(AgentWritePolicy::On);
        assert!(on.contains("Agent changes are on"), "{on}");
        let words: Vec<&str> = on
            .split(|character: char| !character.is_alphanumeric() && character != '_')
            .collect();
        for tool in [
            "status",
            "search",
            "get",
            "save",
            "publish",
            "delete",
            "install",
            "eval_run",
            "eval_status",
            "eval_results",
        ] {
            assert!(words.contains(&tool), "{tool}: {on}");
        }
        for old in [
            "resource_list",
            "prompt_search",
            "context_search",
            "context_render",
        ] {
            assert!(!on.contains(old), "{old}: {on}");
        }
        let off = instructions(AgentWritePolicy::Off);
        assert!(off.contains("read-only for agents"), "{off}");
        assert!(off.contains("Kitling → Settings → Agents"), "{off}");
    }
}
