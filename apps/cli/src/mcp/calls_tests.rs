//! What each tool call sends to the Library, and what it refuses before sending anything.

use super::{Failure, Library, call, window};

use crate::mcp::tools::TOOLS;
use domain::{
    content_proposal::NoteChange,
    harness::HarnessId,
    prompt_context::ContentFormat,
    resource::{ResourceKind, Scope},
};
use protocol::{
    install_target::TargetQuery,
    request::{ContextSaveFields, Request},
    request_op::{Exposure, RequestOp},
    response::{ErrorBody, ErrorCode, Response},
};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// Keeps every request and answers each with the same item, whose kind is `holds`.
struct Recorder {
    requests: Vec<Request>,
    holds: ResourceKind,
}

impl Recorder {
    const fn new(holds: ResourceKind) -> Self {
        Self {
            requests: Vec::new(),
            holds,
        }
    }
}

impl Library for Recorder {
    fn request(&mut self, request: Request) -> Response {
        let found = !matches!(&request, Request::ResourceGet { kind, .. } if *kind != self.holds);
        self.requests.push(request);
        if found {
            Response::success(
                json!({ "resource_id": "id-1", "slug": "keeper" }),
                Some("etag-2".to_owned()),
            )
        } else {
            Response::failure(ErrorBody::new(ErrorCode::NotFound, "not found"), None)
        }
    }
}

fn arguments(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(fields) => fields,
        other => panic!("arguments are an object, not {other}"),
    }
}

/// What `tool` sent for `value`, and its reply.
fn sent(tool: &'static str, value: Value) -> (Vec<Request>, Result<Value, Failure>) {
    let mut library = Recorder::new(ResourceKind::Skill);
    let reply = call(tool, &arguments(value), &mut library, None);
    (library.requests, reply)
}

/// The usage message `tool` refuses `value` with, having sent nothing.
fn refusal(tool: &'static str, value: Value) -> String {
    let asked = value.to_string();
    let (requests, reply) = sent(tool, value);
    assert_eq!(requests, [], "{asked}");
    let error = match reply {
        Ok(reply) => panic!("{asked} was accepted: {reply}"),
        Err(failure) => failure.response.error,
    };
    match error {
        Some(error) if error.code == ErrorCode::Usage => error.message,
        other => panic!("{asked} is not a usage error: {other:?}"),
    }
}

#[test]
fn save_refuses_arguments_that_do_not_fit_together() {
    for (asked, expected) in [
        (json!({}), "missing field `kind`"),
        (
            json!({ "kind": "note" }),
            "kind is one of skill, agent, command, instruction, prompt, context, not \"note\"",
        ),
        (
            json!({ "kind": "prompt", "name": "P", "content": "x", "tags": ["a"] }),
            "A prompt has no tags. Its fields are name, description, content, content_format.",
        ),
        (
            json!({ "kind": "skill", "slug_or_id": 7 }),
            "slug_or_id is a string, not 7",
        ),
        (
            json!({ "kind": "skill", "name": "K", "if_match": "etag-1" }),
            "if_match is for changing an item: pass its slug_or_id too, or leave if_match out \
             to create one.",
        ),
        (
            json!({ "kind": "agent", "slug_or_id": "keeper", "name": "K" }),
            "Changing an agent needs if_match: the etag from get or from your last save.",
        ),
        (
            json!({ "kind": "skill", "name": "K", "content": "x", "publish": false }),
            "publish false keeps a change to an existing item unpublished: create it first, \
             then save changes to it with slug_or_id, if_match and publish false.",
        ),
        (
            json!({ "kind": "prompt", "name": "P", "content": "x", "publish": false }),
            "A prompt has no publish. Its fields are name, description, content, content_format.",
        ),
        (
            json!({ "kind": "context", "title": "C", "idempotency_key": "k" }),
            "idempotency_key makes creating a skill, agent, command or instruction safe to \
             retry; a context doesn't take one. Leave it out.",
        ),
        (
            json!({ "kind": "instruction", "slug_or_id": "keeper", "if_match": "etag-1",
                "project": "p" }),
            "An instruction's project is set when it is created and doesn't change. Leave \
             project out.",
        ),
    ] {
        assert_eq!(refusal("save", asked.clone()), expected, "{asked}");
    }
}

#[test]
fn save_off_takes_one_existing_item_and_nothing_else() {
    for (asked, expected) in [
        (
            json!({ "kind": "skill", "slug_or_id": "keeper", "off": "yes" }),
            "off is true or false.",
        ),
        (
            json!({ "kind": "skill", "off": true }),
            "off turns an existing item off or on: pass its slug_or_id.",
        ),
        (
            json!({ "kind": "skill", "slug_or_id": "keeper", "off": true, "name": "K" }),
            "off changes nothing else: leave name out and save other changes separately.",
        ),
        (
            json!({ "kind": "skill", "slug_or_id": "keeper", "off": true, "if_match": "e" }),
            "off changes nothing else: leave if_match out and save other changes separately.",
        ),
    ] {
        assert_eq!(refusal("save", asked.clone()), expected, "{asked}");
    }

    let (kind, selector) = (ResourceKind::Skill, "keeper".to_owned());
    for (off, expected) in [
        (
            true,
            Request::ResourceTurnOff {
                kind,
                selector: selector.clone(),
            },
        ),
        (false, Request::ResourceTurnOn { kind, selector }),
    ] {
        let (requests, _) = sent(
            "save",
            json!({ "kind": "skill", "slug_or_id": "keeper", "off": off }),
        );
        assert_eq!(requests, [expected]);
    }
}

#[test]
fn save_from_path_adds_a_resource_file_as_it_is() -> Result<(), Failure> {
    for (asked, expected) in [
        (
            json!({ "kind": "skill", "slug_or_id": "keeper", "if_match": "e", "from_path": "/f" }),
            "from_path adds a new item; to change one, pass its fields instead of from_path.",
        ),
        (
            json!({ "kind": "prompt", "from_path": "/f" }),
            "from_path adds a skill, agent, command or instruction file; save a prompt with its \
             fields instead.",
        ),
        (
            json!({ "kind": "skill", "from_path": "/f", "name": "X" }),
            "from_path adds the file as it is: leave out name.",
        ),
        (
            json!({ "kind": "skill", "from_path": "/f", "idempotency_key": "k" }),
            "from_path adds the file as it is: leave out idempotency_key.",
        ),
    ] {
        assert_eq!(refusal("save", asked.clone()), expected, "{asked}");
    }

    let import = Request::ResourceImport {
        path: "/f".to_owned(),
        review: None,
    };
    let get = |kind| Request::ResourceGet {
        kind,
        selector: "id-1".to_owned(),
    };
    let (requests, reply) = sent("save", json!({ "kind": "skill", "from_path": "/f" }));
    assert_eq!(requests, [import.clone(), get(ResourceKind::Skill)]);
    assert_eq!(
        reply?,
        json!({ "kind": "skill", "resource_id": "id-1", "slug": "keeper", "etag": "etag-2" })
    );

    // The file decides the kind, whatever the call said.
    let (requests, reply) = sent("save", json!({ "kind": "agent", "from_path": "/f" }));
    assert_eq!(
        requests,
        [import, get(ResourceKind::Agent), get(ResourceKind::Skill)]
    );
    let reply = reply?;
    assert_eq!(reply["kind"], "skill");
    assert_eq!(
        reply["notice"],
        "Kitling read this file as a skill, not an agent."
    );
    Ok(())
}

#[test]
fn save_creates_with_the_fields_it_was_given() {
    let text = str::to_owned;
    for (asked, expected) in [
        (
            json!({ "kind": "command", "name": "K", "description": "d", "content": "x",
                "tags": ["a"], "project": "p", "idempotency_key": "k" }),
            Request::ResourceCreate {
                kind: ResourceKind::Command,
                name: text("K"),
                description: text("d"),
                content: text("x"),
                tags: vec![text("a")],
                project_id: Some(text("p")),
                idempotency_key: Some(text("k")),
            },
        ),
        (
            json!({ "kind": "skill", "name": "K", "content": "x", "description": null }),
            Request::ResourceCreate {
                kind: ResourceKind::Skill,
                name: text("K"),
                description: String::new(),
                content: text("x"),
                tags: Vec::new(),
                project_id: None,
                idempotency_key: None,
            },
        ),
        (
            json!({ "kind": "prompt", "name": "K", "content": "x", "content_format": "text" }),
            Request::PromptCreate {
                name: text("K"),
                description: String::new(),
                content: text("x"),
                content_format: ContentFormat::PlainText,
            },
        ),
        (
            json!({ "kind": "context", "title": "K", "project": "p", "files": ["a.md"],
                "notes": [{ "path": "brief.md", "body": "First.\n" }] }),
            Request::ContextSave {
                save: ContextSaveFields {
                    title: Some(text("K")),
                    project: Some(text("p")),
                    files: vec![text("a.md")],
                    notes: vec![NoteChange {
                        path: text("brief.md"),
                        body: text("First.\n"),
                        name: None,
                    }],
                    ..ContextSaveFields::default()
                },
                if_match: None,
            },
        ),
    ] {
        assert_eq!(sent("save", asked.clone()).0, [expected], "{asked}");
    }
}

#[test]
fn save_changes_only_the_fields_it_names() {
    let text = str::to_owned;
    for (asked, expected) in [
        (
            json!({ "kind": "skill", "slug_or_id": "keeper", "if_match": "e", "tags": [],
                "publish": false }),
            Request::ResourceUpdate {
                kind: ResourceKind::Skill,
                selector: text("keeper"),
                if_match: text("e"),
                name: None,
                description: None,
                content: None,
                tags: Some(Vec::new()),
                publish: Some(false),
            },
        ),
        (
            json!({ "kind": "prompt", "slug_or_id": "keeper", "if_match": "e",
                "description": "" }),
            Request::PromptUpdate {
                id: text("keeper"),
                if_match: text("e"),
                name: None,
                description: Some(String::new()),
                content: None,
                content_format: None,
            },
        ),
        (
            json!({ "kind": "context", "slug_or_id": "keeper", "if_match": "e",
                "description": "d", "remove_notes": ["brief.md"], "remove_files": ["a.md"] }),
            Request::ContextSave {
                save: ContextSaveFields {
                    context: Some(text("keeper")),
                    description: Some(text("d")),
                    remove_notes: vec![text("brief.md")],
                    remove_files: vec![text("a.md")],
                    ..ContextSaveFields::default()
                },
                if_match: Some(text("e")),
            },
        ),
    ] {
        assert_eq!(sent("save", asked.clone()).0, [expected], "{asked}");
    }
}

/// The requests each tool sends, as observed: none reads a source or a marketplace, so no tool
/// reaches outside the Library. `install` without `dry_run` also applies the plan it was given.
#[test]
#[allow(clippy::too_many_lines)] // One row per tool and request it can send.
fn each_tool_sends_only_library_requests() {
    let item = json!({ "kind": "skill", "slug_or_id": "keeper" });
    let with = |fields: Value| {
        let mut arguments = arguments(item.clone());
        arguments.extend(self::arguments(fields));
        Value::Object(arguments)
    };
    let table: [(&str, Value, &[&str]); 24] = [
        ("status", json!({}), &["library_status"]),
        (
            "search",
            json!({}),
            &[
                "resource_list",
                "resource_list",
                "resource_list",
                "resource_list",
                "prompt_list",
                "context_list",
            ],
        ),
        ("get", item.clone(), &["resource_get"]),
        (
            "get",
            json!({ "kind": "prompt", "slug_or_id": "keeper" }),
            &["prompt_get"],
        ),
        (
            "get",
            json!({ "kind": "context", "slug_or_id": "keeper", "render": true }),
            &["context_get", "context_render"],
        ),
        (
            "save",
            json!({ "kind": "prompt", "name": "K", "content": "x" }),
            &["prompt_create"],
        ),
        (
            "publish",
            with(json!({ "revision_id": "r", "if_match": "e" })),
            &["resource_publish"],
        ),
        ("history", item.clone(), &["resource_history"]),
        (
            "restore",
            with(json!({ "revision_id": "r", "if_match": "e" })),
            &["resource_restore"],
        ),
        (
            "delete",
            with(json!({ "if_match": "e" })),
            &["resource_delete"],
        ),
        (
            "delete",
            json!({ "kind": "prompt", "slug_or_id": "keeper", "if_match": "e" }),
            &["prompt_delete"],
        ),
        (
            "delete",
            json!({ "kind": "context", "slug_or_id": "keeper", "if_match": "e" }),
            &["context_delete"],
        ),
        (
            "install",
            with(json!({ "harness": "codex", "dry_run": true })),
            &["resource_delivery_preview"],
        ),
        (
            "project_add",
            json!({ "name": "P", "path": "/p" }),
            &["project_add"],
        ),
        ("send_feedback", json!({ "message": "Hi" }), &[]),
        (
            "eval_run",
            json!({ "slug_or_id": "keeper" }),
            &["eval_start"],
        ),
        (
            "eval_run",
            json!({ "slug_or_id": "keeper", "dry_run": true }),
            &["eval_plan"],
        ),
        ("eval_status", json!({ "run_id": "r" }), &["eval_status"]),
        ("eval_cancel", json!({ "run_id": "r" }), &["eval_cancel"]),
        (
            "eval_results",
            json!({ "run_id": "r" }),
            &["eval_results_get"],
        ),
        (
            "eval_trial",
            json!({ "run_id": "r", "trial_id": "t" }),
            &["eval_trial_get"],
        ),
        (
            "eval_suite_get",
            json!({ "slug_or_id": "keeper" }),
            &["eval_suite_get"],
        ),
        (
            "eval_suite_save",
            json!({ "slug_or_id": "keeper", "if_match": "e" }),
            &["eval_suite_save"],
        ),
        (
            "eval_cases_draft",
            json!({ "slug_or_id": "keeper" }),
            &["eval_cases_draft"],
        ),
    ];
    let mut tools = table.iter().map(|(tool, ..)| *tool).collect::<Vec<_>>();
    tools.dedup();
    assert_eq!(
        tools,
        TOOLS
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect::<Vec<_>>()
    );
    for (tool, asked, expected) in table {
        let (requests, _) = sent(tool, asked.clone());
        let operations = requests
            .iter()
            .map(|request| json!(request)["op"].clone())
            .collect::<Vec<_>>();
        assert_eq!(operations, expected, "{tool} {asked}");
    }
}

/// Answers each request with the data the tool needs to carry on to its next request: a context
/// with one note.
struct Answering {
    sent: BTreeSet<RequestOp>,
}

impl Library for Answering {
    fn request(&mut self, request: Request) -> Response {
        self.sent.insert(request.op());
        let data = match request.op() {
            RequestOp::ContextGet => json!({
                "id": "context-1",
                "slug": "keeper",
                "tokens": 1,
                "documents": [{ "id": "note-1", "relative_path": "notes/a.md" }],
            }),
            _ => json!({ "resource_id": "resource-1", "slug": "keeper" }),
        };
        Response::success(data, Some("etag-1".to_owned()))
    }
}

/// The tools send exactly the ops exposed to MCP (`Exposure::Mcp`): an op exposed to MCP
/// without a tool, or a tool sending an op not exposed to MCP, fails here.
#[test]
fn the_tools_send_exactly_the_ops_exposed_to_mcp() {
    let skill = |fields: Value| {
        let mut item = arguments(json!({ "kind": "skill", "slug_or_id": "keeper" }));
        item.extend(arguments(fields));
        Value::Object(item)
    };
    let calls = [
        ("status", json!({})),
        ("search", json!({})),
        ("get", skill(json!({}))),
        ("get", json!({ "kind": "prompt", "slug_or_id": "keeper" })),
        ("get", json!({ "kind": "context", "slug_or_id": "keeper" })),
        (
            "get",
            json!({ "kind": "context", "slug_or_id": "keeper", "render": true }),
        ),
        (
            "save",
            json!({ "kind": "skill", "name": "K", "content": "x" }),
        ),
        ("save", skill(json!({ "if_match": "etag-1", "name": "K" }))),
        ("save", skill(json!({ "off": true }))),
        ("save", skill(json!({ "off": false }))),
        (
            "save",
            json!({ "kind": "skill", "from_path": "/skills/k/SKILL.md" }),
        ),
        (
            "save",
            json!({ "kind": "prompt", "name": "P", "content": "x" }),
        ),
        (
            "save",
            json!({ "kind": "prompt", "slug_or_id": "keeper", "if_match": "etag-1", "name": "P" }),
        ),
        ("save", json!({ "kind": "context", "title": "C" })),
        (
            "publish",
            skill(json!({ "revision_id": "r", "if_match": "etag-1" })),
        ),
        ("history", skill(json!({}))),
        (
            "restore",
            skill(json!({ "revision_id": "r", "if_match": "etag-1" })),
        ),
        ("delete", skill(json!({ "if_match": "etag-1" }))),
        (
            "delete",
            skill(json!({ "if_match": "etag-1", "dry_run": true })),
        ),
        (
            "delete",
            json!({ "kind": "prompt", "slug_or_id": "keeper", "if_match": "etag-1" }),
        ),
        (
            "delete",
            json!({ "kind": "context", "slug_or_id": "keeper", "if_match": "etag-1" }),
        ),
        ("install", skill(json!({}))),
        ("install", skill(json!({ "dry_run": true }))),
        ("project_add", json!({ "name": "P", "path": "/p" })),
        ("send_feedback", json!({ "message": "Hi" })),
        ("eval_run", json!({ "slug_or_id": "keeper" })),
        (
            "eval_run",
            json!({ "slug_or_id": "keeper", "dry_run": true }),
        ),
        ("eval_status", json!({ "run_id": "r" })),
        ("eval_cancel", json!({ "run_id": "r" })),
        ("eval_results", json!({ "run_id": "r" })),
        ("eval_trial", json!({ "run_id": "r", "trial_id": "t" })),
        ("eval_suite_get", json!({ "slug_or_id": "keeper" })),
        (
            "eval_suite_save",
            json!({ "slug_or_id": "keeper", "if_match": "etag-1" }),
        ),
        ("eval_cases_draft", json!({ "slug_or_id": "keeper" })),
    ];
    let called: BTreeSet<&str> = calls.iter().map(|(tool, _)| *tool).collect();
    let offered_tools: BTreeSet<&str> = TOOLS
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(called, offered_tools, "every tool is called");

    let mut library = Answering {
        sent: BTreeSet::new(),
    };
    for (tool, asked) in calls {
        let shown = asked.to_string();
        if let Err(failure) = call(tool, &arguments(asked), &mut library, None) {
            panic!("{tool} {shown} failed: {:?}", failure.response.error);
        }
    }
    let offered: BTreeSet<RequestOp> = RequestOp::ALL
        .iter()
        .copied()
        .filter(|operation| operation.exposure() == Exposure::Mcp)
        .collect();
    assert_eq!(library.sent, offered);
}

#[test]
fn feedback_is_a_prefilled_issue_link_titled_by_its_first_line_unless_titled() {
    let version = env!("CARGO_PKG_VERSION");
    let body = |message: &str| {
        format!("{message}\n\n### Sent with it\n\n```\nKitling {version} (MCP)\n```\n")
    };
    for (asked, title, message) in [
        (
            json!({ "message": "  Search & sort are slow\nWith 400 skills.\n" }),
            "Search & sort are slow",
            "Search & sort are slow\nWith 400 skills.",
        ),
        (
            json!({ "message": "It works", "title": "  Praise  " }),
            "Praise",
            "It works",
        ),
        (
            json!({ "message": "It works", "title": " " }),
            "It works",
            "It works",
        ),
    ] {
        let shown = asked.to_string();
        let (requests, reply) = sent("send_feedback", asked);
        assert_eq!(requests, [], "{shown}");
        let reply = reply.unwrap_or_else(|failure| panic!("{shown}: {:?}", failure.response.error));
        assert_eq!(
            reply,
            json!({
                "url": domain::issue::new_issue_url(title, &body(message)),
                "repo": "kitlinglabs/kitling",
                "title": title,
                "body": body(message),
            }),
            "{shown}"
        );
    }
}

#[test]
fn feedback_refuses_an_empty_message_or_one_too_long_for_a_link() {
    assert_eq!(
        refusal("send_feedback", json!({ "message": " \n " })),
        "message is empty: say what the user wants to tell Kitling"
    );
    assert_eq!(
        refusal("send_feedback", json!({ "title": "Idea" })),
        "missing field `message`"
    );
    let long = refusal("send_feedback", json!({ "message": "é".repeat(2_000) }));
    assert!(
        long.starts_with("message is too long for an issue link (") && long.ends_with("shorten it"),
        "{long}"
    );
}

#[test]
fn a_call_with_a_wrong_argument_names_it() {
    for (tool, asked, expected) in [
        (
            "search",
            json!({ "limit": 0 }),
            "limit must be at least 1; got 0",
        ),
        (
            "save",
            json!({ "kind": "skill", "name": "K", "content": "x", "tags": "a" }),
            "invalid tags: invalid type: string \"a\", expected a sequence",
        ),
        (
            "save",
            json!({ "kind": "prompt", "name": "P", "content": 7 }),
            "content is a string, not 7",
        ),
        (
            "save",
            json!({ "kind": "skill", "content": "x" }),
            "missing field `name`",
        ),
        (
            "install",
            json!({ "kind": "skill", "slug_or_id": "keeper", "harness": "nope" }),
            "invalid harness: unknown Harness id \"nope\"",
        ),
    ] {
        assert_eq!(refusal(tool, asked.clone()), expected, "{asked}");
    }
}

#[test]
fn install_asks_for_the_whole_target_it_was_given() {
    let (requests, _) = sent(
        "install",
        json!({
            "kind": "skill", "slug_or_id": "keeper", "harness": "codex", "scope": "project",
            "project": "site", "dry_run": true
        }),
    );
    assert_eq!(
        requests,
        [Request::ResourceDeliveryPreview {
            kind: ResourceKind::Skill,
            selector: "keeper".to_owned(),
            target: TargetQuery {
                harness: Some(HarnessId::Codex),
                scope: Some(Scope::Project),
                project: Some("site".to_owned()),
                ..TargetQuery::default()
            },
            if_match: None,
        }]
    );
}

#[test]
fn a_merged_page_interleaves_the_kinds_by_rank() {
    let totals = [2, 0, 1, 3];
    assert_eq!(
        window(&totals, 0, 10),
        [(0, 0), (2, 0), (3, 0), (0, 1), (3, 1), (3, 2)]
    );
}

proptest::proptest! {
    #[test]
    fn the_pages_of_a_merged_list_join_into_all_of_it(
        totals in proptest::collection::vec(0..6_usize, 0..5),
        limit in 1..8_usize,
    ) {
        let count: usize = totals.iter().sum();
        let mut joined = Vec::new();
        for offset in (0..count).step_by(limit) {
            let page = window(&totals, offset, limit);
            proptest::prop_assert_eq!(page.len(), limit.min(count - offset));
            joined.extend(page);
        }
        proptest::prop_assert!(window(&totals, count, limit).is_empty());
        proptest::prop_assert!(joined.is_sorted_by_key(|(kind, rank)| (*rank, *kind)));
        joined.sort_unstable();
        let every: Vec<_> = totals
            .iter()
            .enumerate()
            .flat_map(|(kind, total)| (0..*total).map(move |rank| (kind, rank)))
            .collect();
        proptest::prop_assert_eq!(joined, every);
    }
}
