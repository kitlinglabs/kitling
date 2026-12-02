//! Each MCP tool as one or more `kitling.cli/1` requests ([`call`]), and their replies as one
//! result.
//!
//! A tool sends only the operations [`tools::operations`] lists for it. `search` fans out to the
//! list operation of each kind and merges the pages by rank; `get` without a kind reads every
//! kind; `save`, `delete` and `install` pick the operation for the kind and whether the item
//! exists yet; `install` plans first, so it can say when there is nothing to do.

use crate::mcp::{
    errors::{starting_with_article, with_article},
    present::{self, Format, RENDER_TOKEN_BUDGET},
    tools::{self, DEFAULT_PAGE, KINDS, MAX_PAGE, RESOURCE_KINDS},
};
use protocol::{
    SCHEMA,
    request::{MIN_PAGE_LIMIT, Request, RequestEnvelope},
    response::{ErrorBody, ErrorCode, Response},
};
use serde_json::{Map, Value, json};

mod evals;

/// Reports a long call's progress: how far (`progress` of `total`, when known) and a message,
/// as MCP progress notifications.
pub type Progress<'a> = &'a mut dyn FnMut(u64, Option<u64>, &str);

/// Sends protocol requests: the MCP session, or a stand-in in tests.
pub trait Library {
    fn request(&mut self, request: Request) -> Response;
}

/// A failed call: the failed reply (its error, its data, and the current etag a conflict
/// reports) and, when an item was not found under the kind asked for, a kind that has its slug.
#[derive(Debug)]
pub struct Failure {
    pub response: Box<Response>,
    pub other_kind: Option<&'static str>,
}

impl Failure {
    fn new(code: ErrorCode, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            response: Box::new(Response::failure(ErrorBody::new(code, message), data)),
            other_kind: None,
        }
    }

    fn usage(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Usage, message, None)
    }

    fn code(&self) -> Option<ErrorCode> {
        self.response.error.as_ref().map(|error| error.code)
    }
}

impl From<ErrorBody> for Failure {
    fn from(error: ErrorBody) -> Self {
        Self {
            response: Box::new(Response::failure(error, None)),
            other_kind: None,
        }
    }
}

/// One successful reply.
struct Reply {
    data: Value,
    etag: Option<String>,
}

/// Runs `tool` with `arguments` against `library`: the call's `structuredContent`, or why it
/// failed.
///
/// # Errors
///
/// Returns the failure to present when an argument is wrong or a request fails.
pub fn call(
    tool: &'static str,
    arguments: &Map<String, Value>,
    library: &mut impl Library,
    progress: Option<Progress<'_>>,
) -> Result<Value, Failure> {
    let mut calls = Calls { tool, library };
    let result = known_arguments(tool, arguments).and_then(|()| match tool {
        eval if eval.starts_with("eval_") => evals::call(&mut calls, eval, arguments, progress),
        "search" => search(&mut calls, arguments),
        "get" => get(&mut calls, arguments),
        "save" => save(&mut calls, arguments),
        "publish" => publish(&mut calls, arguments),
        "delete" => delete(&mut calls, arguments),
        "install" => install(&mut calls, arguments),
        "project_add" => {
            let fields = pick(arguments, &["name", "path"]);
            calls.send("project_add", fields).map(Reply::into_result)
        }
        _ => calls.send("status", Map::new()).map(Reply::into_result),
    });
    result.map_err(|mut failure| {
        if failure.code() == Some(ErrorCode::NotFound)
            && let (Ok(Some(kind)), Ok(Some(target))) = (
                kind_argument(arguments, &KINDS),
                text(arguments, "slug_or_id"),
            )
        {
            failure.other_kind = KINDS
                .into_iter()
                .filter(|other| *other != kind)
                .find(|other| read(&mut calls, other, target).is_ok());
        }
        failure
    })
}

/// The requests one tool call sends.
struct Calls<'a, L> {
    tool: &'static str,
    library: &'a mut L,
}

impl<L: Library> Calls<'_, L> {
    /// Sends `op` with `fields`, validated by the protocol as any client's frame is.
    fn send(&mut self, op: &str, mut fields: Map<String, Value>) -> Result<Reply, Failure> {
        debug_assert!(
            tools::operations(self.tool).contains(&op),
            "{} sends {op}, which tools::operations does not list",
            self.tool
        );
        fields.insert("op".to_owned(), Value::from(op));
        fields.insert("schema".to_owned(), Value::from(SCHEMA));
        let response = match RequestEnvelope::from_frame(Value::Object(fields)) {
            Ok(envelope) => self.library.request(envelope.request),
            Err(error) => Response::failure(error, None),
        };
        if response.ok {
            Ok(Reply {
                data: response.data.unwrap_or_default(),
                etag: response.etag,
            })
        } else {
            Err(Failure {
                response: Box::new(response),
                other_kind: None,
            })
        }
    }
}

impl Reply {
    /// The reply as a result: its data, with its etag beside it.
    fn into_result(self) -> Value {
        let mut fields = object(self.data);
        if let Some(etag) = self.etag {
            fields.insert("etag".to_owned(), Value::String(etag));
        }
        Value::Object(fields)
    }
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(fields) => fields,
        other => Map::from_iter([("result".to_owned(), other)]),
    }
}

/// Refuses an argument the tool's input schema does not declare.
fn known_arguments(tool: &str, arguments: &Map<String, Value>) -> Result<(), Failure> {
    let declared = tools::find(tool)
        .and_then(|definition| definition["inputSchema"]["properties"].as_object())
        .cloned()
        .unwrap_or_default();
    arguments
        .keys()
        .find(|key| !declared.contains_key(*key))
        .map_or(Ok(()), |unknown| {
            Err(Failure::usage(format!(
                "{tool} has no argument \"{unknown}\". Its arguments are {}.",
                declared.keys().cloned().collect::<Vec<_>>().join(", ")
            )))
        })
}

/// The copies of `keys` that `arguments` has.
fn pick(arguments: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|key| {
            arguments
                .get(*key)
                .filter(|value| !value.is_null())
                .map(|value| ((*key).to_owned(), value.clone()))
        })
        .collect()
}

fn text<'a>(arguments: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, Failure> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(other) => Err(Failure::usage(format!("{key} is a string, not {other}"))),
    }
}

fn required<'a>(arguments: &'a Map<String, Value>, key: &str) -> Result<&'a str, Failure> {
    text(arguments, key)?.ok_or_else(|| Failure::usage(format!("missing field `{key}`")))
}

fn flag(arguments: &Map<String, Value>, key: &str) -> Result<bool, Failure> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(Failure::usage(format!(
            "{key} is true or false, not {other}"
        ))),
    }
}

fn number(arguments: &Map<String, Value>, key: &str) -> Result<Option<usize>, Failure> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|number| usize::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| Failure::usage(format!("{key} is a whole number, not {value}"))),
    }
}

/// The `kind` argument, one of `allowed`.
fn kind_argument(
    arguments: &Map<String, Value>,
    allowed: &[&'static str],
) -> Result<Option<&'static str>, Failure> {
    let Some(kind) = text(arguments, "kind")? else {
        return Ok(None);
    };
    allowed
        .iter()
        .find(|known| **known == kind)
        .copied()
        .map(Some)
        .ok_or_else(|| {
            Failure::usage(format!(
                "kind is one of {}, not \"{kind}\"",
                allowed.join(", ")
            ))
        })
}

fn is_resource(kind: &str) -> bool {
    RESOURCE_KINDS.contains(&kind)
}

/// Reads one item of `kind` by slug or id, as the protocol returns it.
fn read<L: Library>(calls: &mut Calls<'_, L>, kind: &str, target: &str) -> Result<Reply, Failure> {
    match kind {
        "prompt" => calls.send(
            "prompt_get",
            Map::from_iter([("id".to_owned(), target.into())]),
        ),
        "context" => calls.send(
            "context_get",
            Map::from_iter([("id".to_owned(), target.into())]),
        ),
        resource => calls.send(
            "resource_get",
            Map::from_iter([
                ("kind".to_owned(), resource.into()),
                ("selector".to_owned(), target.into()),
            ]),
        ),
    }
}

/// The one item `target` names, of whatever kind: a slug several kinds share is `ambiguous`,
/// listing each.
fn locate<L: Library>(
    calls: &mut Calls<'_, L>,
    target: &str,
) -> Result<(&'static str, Reply), Failure> {
    let mut found = Vec::new();
    for kind in KINDS {
        match read(calls, kind, target) {
            Ok(reply) => found.push((kind, reply)),
            Err(failure) if failure.code() == Some(ErrorCode::NotFound) => {}
            Err(failure) => return Err(failure),
        }
    }
    if found.len() > 1 {
        let candidates = found
            .iter()
            .map(|(kind, reply)| {
                json!({
                    "kind": kind,
                    "slug": reply.data["slug"],
                    "name": reply.data.get("name").unwrap_or_else(|| &reply.data["title"]),
                })
            })
            .collect::<Vec<_>>();
        return Err(Failure::new(
            ErrorCode::Ambiguous,
            format!("{target:?} matches items of several kinds"),
            Some(json!({ "candidates": candidates })),
        ));
    }
    found.pop().ok_or_else(|| {
        Failure::new(
            ErrorCode::NotFound,
            format!("nothing matches {target:?}"),
            None,
        )
    })
}

/// `search`: the first page of each kind gives its total; the merged page takes rank 0 of each
/// kind, then rank 1, and so on, in the order of [`KINDS`], and any rank past a kind's first
/// page is read with one more request for that kind.
fn search<L: Library>(
    calls: &mut Calls<'_, L>,
    arguments: &Map<String, Value>,
) -> Result<Value, Failure> {
    let format = Format::parse(arguments.get("response_format"))?;
    let query = text(arguments, "query")?.unwrap_or_default().to_owned();
    let offset = number(arguments, "offset")?.unwrap_or(0);
    let limit = match number(arguments, "limit")? {
        None => DEFAULT_PAGE,
        Some(limit) if limit < MIN_PAGE_LIMIT => {
            return Err(Failure::usage(format!(
                "limit must be at least {MIN_PAGE_LIMIT}; got {limit}"
            )));
        }
        Some(limit) => limit.min(MAX_PAGE),
    };
    let kinds = search_kinds(arguments)?;
    let list_request = |kind: &str, offset: usize, limit: usize| {
        let mut fields = Map::from_iter([
            ("query".to_owned(), Value::from(query.as_str())),
            ("offset".to_owned(), Value::from(offset)),
            ("limit".to_owned(), Value::from(limit)),
        ]);
        let op = match kind {
            "prompt" => "prompt_list",
            "context" => "context_list",
            resource => {
                fields.insert("kind".to_owned(), Value::from(resource));
                "resource_list"
            }
        };
        (op, fields)
    };
    let mut pages = Vec::new();
    for kind in kinds {
        let (op, fields) = list_request(kind, 0, limit);
        pages.push(KindPage::new(kind, 0, calls.send(op, fields)?.data));
    }
    let totals = pages.iter().map(|page| page.total).collect::<Vec<_>>();
    let picks = window(&totals, offset, limit);
    for (index, page) in pages.iter_mut().enumerate() {
        let ranks = picks
            .iter()
            .filter(|(kind, _)| *kind == index)
            .map(|(_, rank)| *rank);
        let (Some(lowest), Some(highest)) = (ranks.clone().min(), ranks.max()) else {
            continue;
        };
        if highest < page.start + page.entries.len() {
            continue;
        }
        let (op, fields) = list_request(page.kind, lowest, highest - lowest + 1);
        *page = KindPage::new(page.kind, lowest, calls.send(op, fields)?.data);
    }
    let results = picks
        .iter()
        .filter_map(|(index, rank)| {
            let page = &pages[*index];
            rank.checked_sub(page.start)
                .and_then(|position| page.entries.get(position))
                .map(|entry| present::entry(page.kind, format, entry))
        })
        .collect::<Vec<_>>();
    let total: usize = totals.iter().sum();
    let end = offset + results.len();
    let has_more = !results.is_empty() && end < total;
    Ok(json!({
        "results": results,
        "total_count": total,
        "offset": offset,
        "limit": limit,
        "has_more": has_more,
        "next_offset": if has_more { Value::from(end) } else { Value::Null },
    }))
}

/// The `kinds` argument, in [`KINDS`] order without repeats; every kind when absent or empty.
fn search_kinds(arguments: &Map<String, Value>) -> Result<Vec<&'static str>, Failure> {
    let asked = match arguments.get("kinds") {
        None | Some(Value::Null) => return Ok(KINDS.to_vec()),
        Some(Value::Array(asked)) if asked.is_empty() => return Ok(KINDS.to_vec()),
        Some(Value::Array(asked)) => asked,
        Some(other) => {
            return Err(Failure::usage(format!(
                "kinds is a list of kinds, not {other}"
            )));
        }
    };
    for kind in asked {
        if !kind.as_str().is_some_and(|kind| KINDS.contains(&kind)) {
            return Err(Failure::usage(format!(
                "kinds holds {}, not {kind}",
                KINDS.join(", ")
            )));
        }
    }
    Ok(KINDS
        .into_iter()
        .filter(|kind| asked.iter().any(|asked| asked == kind))
        .collect())
}

/// One kind's list page: its total and the entries from rank `start`.
struct KindPage {
    kind: &'static str,
    total: usize,
    start: usize,
    entries: Vec<Value>,
}

impl KindPage {
    fn new(kind: &'static str, start: usize, data: Value) -> Self {
        let total = data["total_count"]
            .as_u64()
            .and_then(|total| usize::try_from(total).ok())
            .unwrap_or(0);
        let entries = match data {
            Value::Object(mut fields) => match fields.remove("entries") {
                Some(Value::Array(entries)) => entries,
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        Self {
            kind,
            total,
            start,
            entries,
        }
    }
}

/// The `(kind index, rank)` of each result on the merged page from `offset`: rank 0 of every
/// kind that has one, then rank 1, and so on.
fn window(totals: &[usize], offset: usize, limit: usize) -> Vec<(usize, usize)> {
    let mut picks = Vec::new();
    let mut position = 0;
    let rounds = totals.iter().copied().max().unwrap_or(0);
    for rank in 0..rounds {
        for (kind, total) in totals.iter().enumerate() {
            if rank >= *total {
                continue;
            }
            if position >= offset {
                picks.push((kind, rank));
                if picks.len() == limit {
                    return picks;
                }
            }
            position += 1;
        }
    }
    picks
}

/// `get`: one item by slug or id, of the kind asked for or of whichever kind has it.
fn get<L: Library>(
    calls: &mut Calls<'_, L>,
    arguments: &Map<String, Value>,
) -> Result<Value, Failure> {
    let target = required(arguments, "slug_or_id")?;
    let format = Format::parse(arguments.get("response_format"))?;
    let render = flag(arguments, "render")?;
    let offset = number(arguments, "offset")?;
    let (kind, reply) = match kind_argument(arguments, &KINDS)? {
        Some(kind) => (kind, read(calls, kind, target)?),
        None => locate(calls, target)?,
    };
    if offset.is_some() && !render && !is_resource(kind) {
        return Err(Failure::usage(
            "offset continues a rendered context or a long skill, agent, command or \
             instruction: pass render true with it for a context",
        ));
    }
    if render && kind != "context" {
        return Err(Failure::usage(format!(
            "render loads a context; {} has no rendered text. Leave render out.",
            with_article(kind)
        )));
    }
    let mut fields = match kind {
        "context" if render => {
            let id = reply.data["id"].as_str().unwrap_or(target).to_owned();
            let rendered = calls.send(
                "context_render",
                Map::from_iter([("id".to_owned(), Value::from(id))]),
            )?;
            let mut fields = object(rendered.data);
            let link = present::resource_link(
                "context",
                reply.data["slug"].as_str().unwrap_or(target),
                reply.data["title"].as_str().unwrap_or_default(),
                "text/markdown",
                reply.data["description"].as_str().unwrap_or_default(),
            );
            present::render(offset.unwrap_or(0), link, &mut fields);
            fields
        }
        "context" => context_parts(calls, format, &reply.data)?,
        "prompt" => {
            let mut fields = object(reply.data);
            if format == Format::Concise {
                fields.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "slug" | "name" | "description" | "content" | "content_format"
                    )
                });
            }
            fields
        }
        _ => {
            let link = resource_link(kind, &reply.data);
            let mut fields = object(reply.data);
            present::resource(format, &mut fields);
            present::resource_parts(offset.unwrap_or(0), link, &mut fields);
            fields
        }
    };
    fields.insert("kind".to_owned(), Value::from(kind));
    if let Some(etag) = reply.etag {
        fields.insert("etag".to_owned(), Value::String(etag));
    }
    Ok(Value::Object(fields))
}

/// The `resource_link` to the whole of a Resource read as `data`.
fn resource_link(kind: &str, data: &Value) -> Value {
    let text = |key: &str| data[key].as_str().unwrap_or_default();
    let mime_type = serde_json::from_value(data["format"].clone())
        .map_or("text/markdown", |format| {
            present::mime_type(Some(kind), format)
        });
    present::resource_link(
        kind,
        text("slug"),
        text("name"),
        mime_type,
        text("description"),
    )
}

/// A Context as its parts: each note with its text, and the files it references. A Context too
/// large for one reply lists its notes without their text and says how to read it.
fn context_parts<L: Library>(
    calls: &mut Calls<'_, L>,
    format: Format,
    data: &Value,
) -> Result<Map<String, Value>, Failure> {
    let tokens = data["tokens"].as_u64().unwrap_or(0);
    let with_text = tokens <= RENDER_TOKEN_BUDGET;
    let mut notes = Vec::new();
    for document in data["documents"].as_array().into_iter().flatten() {
        let mut note = Map::from_iter([("path".to_owned(), document["relative_path"].clone())]);
        if format == Format::Detailed {
            for key in [
                "id",
                "name",
                "description",
                "content_format",
                "tokens",
                "etag",
            ] {
                note.insert(key.to_owned(), document[key].clone());
            }
        }
        if with_text {
            let id = document["id"].as_str().unwrap_or_default().to_owned();
            let read = calls.send(
                "context_document_get",
                Map::from_iter([("id".to_owned(), Value::from(id))]),
            )?;
            note.insert("body".to_owned(), read.data["body"].clone());
        }
        notes.push(Value::Object(note));
    }
    let files = data["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|file| match format {
            Format::Detailed => file.clone(),
            Format::Concise => json!({ "path": file["path"], "tokens": file["tokens"] }),
        })
        .collect::<Vec<_>>();
    let mut fields = Map::new();
    let mut keep = vec!["slug", "title", "description", "tokens"];
    if format == Format::Detailed {
        keep.extend(["id", "project_id", "updated_at"]);
    }
    for key in keep {
        if let Some(value) = data.get(key) {
            fields.insert(key.to_owned(), value.clone());
        }
    }
    fields.insert("notes".to_owned(), Value::Array(notes));
    fields.insert("files".to_owned(), Value::Array(files));
    if !with_text {
        fields.insert(
            "notice".to_owned(),
            Value::from(format!(
                "This context is about {tokens} tokens, more than one reply holds, so its notes \
                 come without their text. Read it with get and render true; it comes in parts."
            )),
        );
    }
    Ok(fields)
}

/// The `save` arguments every kind takes.
const SAVE_COMMON: [&str; 5] = [
    "kind",
    "slug_or_id",
    "if_match",
    "idempotency_key",
    "from_path",
];

/// `save`: creates without `slug_or_id`, changes with it, or adds a local file.
fn save<L: Library>(
    calls: &mut Calls<'_, L>,
    arguments: &Map<String, Value>,
) -> Result<Value, Failure> {
    let kind =
        kind_argument(arguments, &KINDS)?.ok_or_else(|| Failure::usage("missing field `kind`"))?;
    let fields = tools::save_fields(kind);
    if let Some(unknown) = arguments
        .keys()
        .find(|key| !SAVE_COMMON.contains(&key.as_str()) && !fields.contains(&key.as_str()))
    {
        return Err(Failure::usage(format!(
            "{} has no {unknown}. Its fields are {}.",
            starting_with_article(kind),
            fields.join(", ")
        )));
    }
    let target = text(arguments, "slug_or_id")?;
    if let Some(off) = arguments.get("off") {
        return turn_off_or_on(calls, arguments, kind, target, off);
    }
    let if_match = text(arguments, "if_match")?;
    match (target, if_match) {
        (None, Some(_)) => {
            return Err(Failure::usage(
                "if_match is for changing an item: pass its slug_or_id too, or leave if_match \
                 out to create one.",
            ));
        }
        (Some(_), None) => {
            return Err(Failure::usage(format!(
                "Changing {} needs if_match: the etag from get or from your last save.",
                with_article(kind)
            )));
        }
        _ => {}
    }
    if target.is_none() && arguments.get("publish") == Some(&Value::Bool(false)) {
        return Err(Failure::usage(
            "publish false keeps a change to an existing item unpublished: create it first, \
             then save changes to it with slug_or_id, if_match and publish false.",
        ));
    }
    if let Some(path) = text(arguments, "from_path")? {
        return import(calls, arguments, kind, path);
    }
    let key = text(arguments, "idempotency_key")?;
    if key.is_some() && !is_resource(kind) {
        return Err(Failure::usage(format!(
            "idempotency_key makes creating a skill, agent, command or instruction safe to \
             retry; {} doesn't take one. Leave it out.",
            with_article(kind)
        )));
    }
    let (op, fields) = save_request(kind, target, arguments)?;
    let mut result = object(calls.send(op, fields)?.into_result());
    result.insert("kind".to_owned(), Value::from(kind));
    Ok(Value::Object(result))
}

/// `save` with `off`: turns the skill, agent or command `target` off (`true`) or on (`false`).
/// It changes nothing else, so it takes no other field and no `if_match`.
fn turn_off_or_on<L: Library>(
    calls: &mut Calls<'_, L>,
    arguments: &Map<String, Value>,
    kind: &str,
    target: Option<&str>,
    off: &Value,
) -> Result<Value, Failure> {
    let Value::Bool(off) = off else {
        return Err(Failure::usage("off is true or false."));
    };
    let Some(target) = target else {
        return Err(Failure::usage(
            "off turns an existing item off or on: pass its slug_or_id.",
        ));
    };
    if let Some(other) = arguments
        .keys()
        .find(|key| !["kind", "slug_or_id", "off"].contains(&key.as_str()))
    {
        return Err(Failure::usage(format!(
            "off changes nothing else: leave {other} out and save other changes separately."
        )));
    }
    let op = if *off {
        "resource_turn_off"
    } else {
        "resource_turn_on"
    };
    let fields = Map::from_iter([
        ("kind".to_owned(), Value::from(kind)),
        ("selector".to_owned(), Value::from(target)),
    ]);
    let mut result = object(calls.send(op, fields)?.into_result());
    result.insert("kind".to_owned(), Value::from(kind));
    Ok(Value::Object(result))
}

/// The operation that saves `kind` (`target` absent: a new one) and its fields.
fn save_request(
    kind: &str,
    target: Option<&str>,
    arguments: &Map<String, Value>,
) -> Result<(&'static str, Map<String, Value>), Failure> {
    Ok(match (kind, target) {
        ("prompt", None) => (
            "prompt_create",
            pick(
                arguments,
                &["name", "description", "content", "content_format"],
            ),
        ),
        ("prompt", Some(target)) => {
            let mut fields = pick(
                arguments,
                &[
                    "if_match",
                    "name",
                    "description",
                    "content",
                    "content_format",
                ],
            );
            fields.insert("id".to_owned(), Value::from(target));
            ("prompt_update", fields)
        }
        ("context", target) => {
            let mut fields = pick(
                arguments,
                &[
                    "if_match",
                    "title",
                    "description",
                    "project",
                    "notes",
                    "remove_notes",
                    "files",
                    "remove_files",
                ],
            );
            if let Some(target) = target {
                fields.insert("context".to_owned(), Value::from(target));
            }
            ("context_save", fields)
        }
        (_, None) => {
            let mut fields = pick(
                arguments,
                &[
                    "kind",
                    "name",
                    "description",
                    "content",
                    "tags",
                    "idempotency_key",
                ],
            );
            if let Some(project) = arguments.get("project") {
                fields.insert("project_id".to_owned(), project.clone());
            }
            ("resource_create", fields)
        }
        (_, Some(target)) => {
            if arguments.contains_key("project") {
                return Err(Failure::usage(format!(
                    "{}'s project is set when it is created and doesn't change. Leave \
                     project out.",
                    starting_with_article(kind)
                )));
            }
            let mut fields = pick(
                arguments,
                &[
                    "kind",
                    "if_match",
                    "name",
                    "description",
                    "content",
                    "tags",
                    "publish",
                ],
            );
            fields.insert("selector".to_owned(), Value::from(target));
            ("resource_update", fields)
        }
    })
}

/// `save` with `from_path`: adds one local file as a new Resource, whose kind comes from the
/// file; the reply says which kind it became.
fn import<L: Library>(
    calls: &mut Calls<'_, L>,
    arguments: &Map<String, Value>,
    kind: &'static str,
    path: &str,
) -> Result<Value, Failure> {
    if arguments.contains_key("slug_or_id") {
        return Err(Failure::usage(
            "from_path adds a new item; to change one, pass its fields instead of from_path.",
        ));
    }
    if !is_resource(kind) {
        return Err(Failure::usage(format!(
            "from_path adds a skill, agent, command or instruction file; save {} with its \
             fields instead.",
            with_article(kind)
        )));
    }
    if let Some(field) = tools::save_fields(kind)
        .iter()
        .chain(&["idempotency_key"])
        .find(|field| arguments.contains_key(**field))
    {
        return Err(Failure::usage(format!(
            "from_path adds the file as it is: leave out {field}."
        )));
    }
    let reply = calls.send(
        "import",
        Map::from_iter([("path".to_owned(), Value::from(path))]),
    )?;
    let mut result = object(reply.into_result());
    let resource_id = result
        .get("resource_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut actual = kind;
    if let Some(id) = resource_id {
        let order =
            std::iter::once(kind).chain(RESOURCE_KINDS.into_iter().filter(|other| *other != kind));
        for candidate in order {
            if read(calls, candidate, &id).is_ok() {
                actual = candidate;
                break;
            }
        }
    }
    if actual != kind {
        result.insert(
            "notice".to_owned(),
            Value::from(format!(
                "Kitling read this file as {}, not {}.",
                with_article(actual),
                with_article(kind)
            )),
        );
    }
    result.insert("kind".to_owned(), Value::from(actual));
    Ok(Value::Object(result))
}

/// `publish`: makes an unpublished version of a Resource its published version.
fn publish<L: Library>(
    calls: &mut Calls<'_, L>,
    arguments: &Map<String, Value>,
) -> Result<Value, Failure> {
    let kind = kind_argument(arguments, &RESOURCE_KINDS)?
        .ok_or_else(|| Failure::usage("missing field `kind`"))?;
    let fields = Map::from_iter([
        ("kind".to_owned(), Value::from(kind)),
        (
            "selector".to_owned(),
            Value::from(required(arguments, "slug_or_id")?),
        ),
        (
            "revision_id".to_owned(),
            Value::from(required(arguments, "revision_id")?),
        ),
        (
            "if_match".to_owned(),
            Value::from(required(arguments, "if_match")?),
        ),
    ]);
    let mut result = object(calls.send("resource_publish", fields)?.into_result());
    result.insert("kind".to_owned(), Value::from(kind));
    Ok(Value::Object(result))
}

/// `delete`: a Resource through its deletion plan; a Prompt or Context directly, its dry run a
/// read that checks `if_match` as the delete would.
fn delete<L: Library>(
    calls: &mut Calls<'_, L>,
    arguments: &Map<String, Value>,
) -> Result<Value, Failure> {
    let kind =
        kind_argument(arguments, &KINDS)?.ok_or_else(|| Failure::usage("missing field `kind`"))?;
    let target = required(arguments, "slug_or_id")?;
    let if_match = required(arguments, "if_match")?;
    let dry_run = flag(arguments, "dry_run")?;
    let mut result = if is_resource(kind) {
        let fields = Map::from_iter([
            ("kind".to_owned(), Value::from(kind)),
            ("selector".to_owned(), Value::from(target)),
            ("if_match".to_owned(), Value::from(if_match)),
            ("dry_run".to_owned(), Value::from(dry_run)),
        ]);
        object(calls.send("resource_delete", fields)?.into_result())
    } else if dry_run {
        let current = read(calls, kind, target)?;
        if current.etag.as_deref() != Some(if_match) {
            let mut response = Response::failure(
                ErrorBody::new(
                    ErrorCode::Conflict,
                    format!("the {kind} changed since if_match was read"),
                ),
                None,
            );
            response.etag = current.etag;
            return Err(Failure {
                response: Box::new(response),
                other_kind: None,
            });
        }
        let mut result = Map::new();
        for key in ["id", "slug"] {
            result.insert(key.to_owned(), current.data[key].clone());
        }
        result.insert("artifacts".to_owned(), json!([]));
        result
    } else {
        let op = if kind == "prompt" {
            "prompt_delete"
        } else {
            "context_delete"
        };
        let fields = Map::from_iter([
            ("id".to_owned(), Value::from(target)),
            ("if_match".to_owned(), Value::from(if_match)),
        ]);
        object(calls.send(op, fields)?.into_result())
    };
    result.insert("kind".to_owned(), Value::from(kind));
    if dry_run {
        result.insert("dry_run".to_owned(), Value::Bool(true));
    }
    Ok(Value::Object(result))
}

/// `install`: plans, then applies exactly the plan it made, so a plan with no changes is
/// reported as already installed.
fn install<L: Library>(
    calls: &mut Calls<'_, L>,
    arguments: &Map<String, Value>,
) -> Result<Value, Failure> {
    let kind = kind_argument(arguments, &RESOURCE_KINDS)?
        .ok_or_else(|| Failure::usage("missing field `kind`"))?;
    let target = required(arguments, "slug_or_id")?;
    let dry_run = flag(arguments, "dry_run")?;
    let mut fields = pick(arguments, &["harness", "scope", "project"]);
    fields.insert("kind".to_owned(), Value::from(kind));
    fields.insert("selector".to_owned(), Value::from(target));
    fields.insert("dry_run".to_owned(), Value::Bool(true));
    let planned = calls.send("install_apply", fields)?.data;
    let change_count = planned["change_count"].as_u64().unwrap_or(0);
    let changes = planned["plan"]["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|change| json!({ "path": change["path"], "change": change["kind"] }))
        .collect::<Vec<_>>();
    let mut result = Map::from_iter([
        ("kind".to_owned(), Value::from(kind)),
        (
            "already_installed".to_owned(),
            Value::Bool(change_count == 0),
        ),
        ("resource_id".to_owned(), planned["resource_id"].clone()),
        ("harness".to_owned(), planned["harness"].clone()),
        ("target_id".to_owned(), planned["target_id"].clone()),
        ("target".to_owned(), planned["plan"]["targetLabel"].clone()),
        ("change_count".to_owned(), Value::from(change_count)),
        ("changes".to_owned(), Value::Array(changes)),
    ]);
    if let Some(note) = planned["compatibility_note"]
        .as_str()
        .filter(|note| !note.is_empty())
    {
        result.insert("compatibility_note".to_owned(), Value::from(note));
    }
    if dry_run {
        result.insert("dry_run".to_owned(), Value::Bool(true));
        return Ok(Value::Object(result));
    }
    // Applying a plan with no changes still records the installation, so Kitling tracks a
    // copy that was already there.
    let applied = calls.send(
        "install_apply_plan",
        Map::from_iter([("plan".to_owned(), planned["plan"].clone())]),
    )?;
    for key in ["outcome", "installation_ids"] {
        if let Some(value) = applied.data.get(key) {
            result.insert(key.to_owned(), value.clone());
        }
    }
    Ok(Value::Object(result))
}

#[cfg(test)]
mod tests {
    use super::window;

    /// The merged page takes rank 0 of every kind, then rank 1, skipping kinds that ran out.
    #[test]
    fn a_merged_page_interleaves_the_kinds_by_rank() {
        let totals = [2, 0, 1, 3];
        assert_eq!(
            window(&totals, 0, 10),
            [(0, 0), (2, 0), (3, 0), (0, 1), (3, 1), (3, 2)]
        );
        assert_eq!(window(&totals, 2, 2), [(3, 0), (0, 1)]);
        assert_eq!(window(&totals, 5, 10), [(3, 2)]);
        assert_eq!(window(&totals, 6, 10), [] as [(usize, usize); 0]);
        assert_eq!(window(&[], 0, 10), [] as [(usize, usize); 0]);
    }
}
