//! Each MCP tool as one or more `kitling.cli/1` requests ([`call`]), and their replies as one
//! result.
//!
//! `search` fans out to the list request of each kind and merges the pages by rank; `get` without
//! a kind reads every kind; `save`, `delete` and `install` pick the request for the kind and
//! whether the item exists yet; `install` plans first, so it can say when there is nothing to do.
//! A call that finds no item of the kind asked for reads the other kinds for one with its slug.

use crate::mcp::{
    errors::{starting_with_article, with_article},
    present::{self, Format, RENDER_TOKEN_BUDGET},
    tools::{self, DEFAULT_PAGE, KINDS, MAX_PAGE, RESOURCE_KINDS},
};
use domain::resource::ResourceKind;
use protocol::{
    install_target::TargetQuery,
    request::{ContextSaveFields, MIN_PAGE_LIMIT, Request},
    response::{ErrorBody, ErrorCode, Response},
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

mod evals;

pub type Progress<'a> = &'a mut dyn FnMut(u64, Option<u64>, &str);

pub trait Library {
    fn request(&mut self, request: Request) -> Response;

    fn send(&mut self, request: Request) -> Result<Reply, Failure> {
        let response = self.request(request);
        if response.ok {
            Ok(Reply {
                data: response.data.unwrap_or_default(),
                etag: response.etag,
            })
        } else {
            Err(Failure::from(response))
        }
    }

    fn send_as_kind(&mut self, request: Request, kind: &str) -> Result<Value, Failure> {
        let mut result = object(self.send(request)?.into_result());
        result.insert("kind".to_owned(), Value::from(kind));
        Ok(Value::Object(result))
    }
}

#[derive(Debug)]
pub struct Failure {
    pub response: Box<Response>,
    pub other_kind: Option<&'static str>,
}

impl Failure {
    fn new(code: ErrorCode, message: impl Into<String>, data: Option<Value>) -> Self {
        Self::from(Response::failure(ErrorBody::new(code, message), data))
    }

    fn usage(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Usage, message, None)
    }

    fn code(&self) -> Option<ErrorCode> {
        self.response.error.as_ref().map(|error| error.code)
    }
}

impl From<Response> for Failure {
    fn from(response: Response) -> Self {
        Self {
            response: Box::new(response),
            other_kind: None,
        }
    }
}

impl From<ErrorBody> for Failure {
    fn from(error: ErrorBody) -> Self {
        Self::from(Response::from(error))
    }
}

pub struct Reply {
    data: Value,
    etag: Option<String>,
}

pub fn call(
    tool: &'static str,
    arguments: &Map<String, Value>,
    library: &mut impl Library,
    progress: Option<Progress<'_>>,
) -> Result<Value, Failure> {
    let result = known_arguments(tool, arguments).and_then(|()| match tool {
        eval if eval.starts_with("eval_") => evals::call(library, eval, arguments, progress),
        "search" => search(library, arguments),
        "get" => get(library, arguments),
        "save" => save(library, arguments),
        "publish" => publish(library, arguments),
        "history" => history(library, arguments),
        "restore" => restore(library, arguments),
        "delete" => delete(library, arguments),
        "install" => install(library, arguments),
        "project_add" => {
            let request = Request::ProjectAdd {
                name: required(arguments, "name")?.to_owned(),
                path: required(arguments, "path")?.to_owned(),
            };
            library.send(request).map(Reply::into_result)
        }
        "send_feedback" => feedback(arguments),
        _ => library.send(Request::LibraryStatus).map(Reply::into_result),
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
                .find(|other| read(library, other, target).is_ok());
        }
        failure
    })
}

/// A public issue drafted for the user or their agent to submit (with the link, or `gh`):
/// nothing goes to the Library or leaves this Mac.
fn feedback(arguments: &Map<String, Value>) -> Result<Value, Failure> {
    let message = required(arguments, "message")?.trim();
    if message.is_empty() {
        return Err(Failure::usage(
            "message is empty: say what the user wants to tell Kitling",
        ));
    }
    let title = match text(arguments, "title")?.map(str::trim) {
        Some(title) if !title.is_empty() => domain::issue::title(title),
        _ => domain::issue::title(message),
    };
    let body = format!(
        "{message}\n\n### Sent with it\n\n```\nKitling {} (MCP)\n```\n",
        env!("CARGO_PKG_VERSION")
    );
    let url = domain::issue::new_issue_url(&title, &body);
    if url.len() > domain::issue::URL_LIMIT {
        return Err(Failure::usage(format!(
            "message is too long for an issue link ({} characters once encoded, at most {}): \
             shorten it",
            url.len(),
            domain::issue::URL_LIMIT
        )));
    }
    Ok(json!({ "url": url, "repo": domain::issue::REPO, "title": title, "body": body }))
}

fn fields<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

impl Reply {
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

/// `value` as a `T`, naming `key` when it is not one. Harness ids must already be known to this
/// process: decoding never interns one an agent chose.
fn decode<T: DeserializeOwned>(key: &str, value: &Value) -> Result<T, Failure> {
    domain::harness::without_interning(|| T::deserialize(value))
        .map_err(|error| Failure::usage(format!("invalid {key}: {error}")))
}

/// `key` as a `T`, or `None` when it is left out or null.
fn optional<T: DeserializeOwned>(
    arguments: &Map<String, Value>,
    key: &str,
) -> Result<Option<T>, Failure> {
    arguments
        .get(key)
        .filter(|value| !value.is_null())
        .map(|value| decode(key, value))
        .transpose()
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

fn required_kind(
    arguments: &Map<String, Value>,
    allowed: &[&'static str],
) -> Result<&'static str, Failure> {
    kind_argument(arguments, allowed)?.ok_or_else(|| Failure::usage("missing field `kind`"))
}

fn required_resource_kind(arguments: &Map<String, Value>) -> Result<ResourceKind, Failure> {
    let kind = required_kind(arguments, &RESOURCE_KINDS)?;
    decode("kind", &Value::from(kind))
}

fn is_resource(kind: &str) -> bool {
    ResourceKind::from_wire(kind).is_some()
}

fn list_request(kind: &str, query: String, offset: usize, limit: usize) -> Request {
    match ResourceKind::from_wire(kind) {
        Some(kind) => Request::ResourceList {
            kind,
            query,
            offset,
            limit,
        },
        None if kind == "prompt" => Request::PromptList {
            query,
            offset,
            limit,
        },
        None => Request::ContextList {
            query,
            offset,
            limit,
        },
    }
}

fn read(library: &mut impl Library, kind: &str, target: &str) -> Result<Reply, Failure> {
    let target = target.to_owned();
    library.send(match ResourceKind::from_wire(kind) {
        Some(kind) => Request::ResourceGet {
            kind,
            selector: target,
        },
        None if kind == "prompt" => Request::PromptGet { id: target },
        None => Request::ContextGet { id: target },
    })
}

fn locate(library: &mut impl Library, target: &str) -> Result<(&'static str, Reply), Failure> {
    let mut found = Vec::new();
    for kind in KINDS {
        match read(library, kind, target) {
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

fn search(library: &mut impl Library, arguments: &Map<String, Value>) -> Result<Value, Failure> {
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
    let mut pages = Vec::new();
    for kind in kinds {
        let request = list_request(kind, query.clone(), 0, limit);
        pages.push(KindPage::new(kind, 0, library.send(request)?.data));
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
        let request = list_request(page.kind, query.clone(), lowest, highest - lowest + 1);
        *page = KindPage::new(page.kind, lowest, library.send(request)?.data);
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

fn get(library: &mut impl Library, arguments: &Map<String, Value>) -> Result<Value, Failure> {
    let target = required(arguments, "slug_or_id")?;
    let format = Format::parse(arguments.get("response_format"))?;
    let render = flag(arguments, "render")?;
    let offset = number(arguments, "offset")?;
    let (kind, reply) = match kind_argument(arguments, &KINDS)? {
        Some(kind) => (kind, read(library, kind, target)?),
        None => locate(library, target)?,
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
            let rendered = library.send(Request::ContextRender { id })?;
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
        "context" => context_parts(library, format, &reply.data)?,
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

fn context_parts(
    library: &mut impl Library,
    format: Format,
    data: &Value,
) -> Result<Map<String, Value>, Failure> {
    let tokens = data["tokens"].as_u64().unwrap_or(0);
    let with_text = tokens <= RENDER_TOKEN_BUDGET;
    let mut notes = Vec::new();
    for document in data["documents"].as_array().into_iter().flatten() {
        let mut note = fields([("path", document["relative_path"].clone())]);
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
            let read = library.send(Request::ContextDocumentGet { id })?;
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

const SAVE_COMMON: [&str; 5] = [
    "kind",
    "slug_or_id",
    "if_match",
    "idempotency_key",
    "from_path",
];

fn save(library: &mut impl Library, arguments: &Map<String, Value>) -> Result<Value, Failure> {
    let kind = required_kind(arguments, &KINDS)?;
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
        return turn_off_or_on(library, arguments, kind, target, off);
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
        return import(library, arguments, kind, path);
    }
    let key = text(arguments, "idempotency_key")?;
    if key.is_some() && !is_resource(kind) {
        return Err(Failure::usage(format!(
            "idempotency_key makes creating a skill, agent, command or instruction safe to \
             retry; {} doesn't take one. Leave it out.",
            with_article(kind)
        )));
    }
    library.send_as_kind(save_request(kind, target, arguments)?, kind)
}

fn turn_off_or_on(
    library: &mut impl Library,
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
    let resource_kind = required_resource_kind(arguments)?;
    let selector = target.to_owned();
    let request = if *off {
        Request::ResourceTurnOff {
            kind: resource_kind,
            selector,
        }
    } else {
        Request::ResourceTurnOn {
            kind: resource_kind,
            selector,
        }
    };
    library.send_as_kind(request, kind)
}

fn save_request(
    kind: &str,
    target: Option<&str>,
    arguments: &Map<String, Value>,
) -> Result<Request, Failure> {
    let given = |key| text(arguments, key).map(|value| value.map(str::to_owned));
    let needed = |key| required(arguments, key).map(str::to_owned);
    Ok(match (ResourceKind::from_wire(kind), target) {
        (None, None) if kind == "prompt" => Request::PromptCreate {
            name: needed("name")?,
            description: given("description")?.unwrap_or_default(),
            content: needed("content")?,
            content_format: optional(arguments, "content_format")?.unwrap_or_default(),
        },
        (None, Some(target)) if kind == "prompt" => Request::PromptUpdate {
            id: target.to_owned(),
            if_match: needed("if_match")?,
            name: given("name")?,
            description: given("description")?,
            content: given("content")?,
            content_format: optional(arguments, "content_format")?,
        },
        (None, target) => Request::ContextSave {
            save: ContextSaveFields {
                context: target.map(str::to_owned),
                title: given("title")?,
                description: given("description")?,
                project: given("project")?,
                notes: optional(arguments, "notes")?.unwrap_or_default(),
                remove_notes: optional(arguments, "remove_notes")?.unwrap_or_default(),
                files: optional(arguments, "files")?.unwrap_or_default(),
                remove_files: optional(arguments, "remove_files")?.unwrap_or_default(),
            },
            if_match: given("if_match")?,
        },
        (Some(kind), None) => Request::ResourceCreate {
            kind,
            name: needed("name")?,
            description: given("description")?.unwrap_or_default(),
            content: needed("content")?,
            tags: optional(arguments, "tags")?.unwrap_or_default(),
            project_id: given("project")?,
            idempotency_key: given("idempotency_key")?,
        },
        (Some(_), Some(_)) if arguments.contains_key("project") => {
            return Err(Failure::usage(format!(
                "{}'s project is set when it is created and doesn't change. Leave project out.",
                starting_with_article(kind)
            )));
        }
        (Some(kind), Some(target)) => Request::ResourceUpdate {
            kind,
            selector: target.to_owned(),
            if_match: needed("if_match")?,
            name: given("name")?,
            description: given("description")?,
            content: given("content")?,
            tags: optional(arguments, "tags")?,
            publish: optional(arguments, "publish")?,
        },
    })
}

fn import(
    library: &mut impl Library,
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
    let reply = library.send(Request::ResourceImport {
        path: path.to_owned(),
        review: None,
    })?;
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
            if read(library, candidate, &id).is_ok() {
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

fn publish(library: &mut impl Library, arguments: &Map<String, Value>) -> Result<Value, Failure> {
    let kind = required_resource_kind(arguments)?;
    let request = Request::ResourcePublish {
        kind,
        selector: required(arguments, "slug_or_id")?.to_owned(),
        revision_id: required(arguments, "revision_id")?.to_owned(),
        if_match: required(arguments, "if_match")?.to_owned(),
    };
    library.send_as_kind(request, kind.wire_value())
}

fn history(library: &mut impl Library, arguments: &Map<String, Value>) -> Result<Value, Failure> {
    let kind = required_resource_kind(arguments)?;
    let request = Request::ResourceHistory {
        kind,
        selector: required(arguments, "slug_or_id")?.to_owned(),
        include_unpublished: flag(arguments, "include_unpublished")?,
        limit: number(arguments, "limit")?.unwrap_or(protocol::request::DEFAULT_HISTORY_LIMIT),
    };
    library.send_as_kind(request, kind.wire_value())
}

fn restore(library: &mut impl Library, arguments: &Map<String, Value>) -> Result<Value, Failure> {
    let kind = required_resource_kind(arguments)?;
    let request = Request::ResourceRestore {
        kind,
        selector: required(arguments, "slug_or_id")?.to_owned(),
        revision_id: required(arguments, "revision_id")?.to_owned(),
        if_match: required(arguments, "if_match")?.to_owned(),
    };
    library.send_as_kind(request, kind.wire_value())
}

fn delete(library: &mut impl Library, arguments: &Map<String, Value>) -> Result<Value, Failure> {
    let kind = required_kind(arguments, &KINDS)?;
    let target = required(arguments, "slug_or_id")?;
    let if_match = required(arguments, "if_match")?;
    let dry_run = flag(arguments, "dry_run")?;
    let mut result = if let Some(kind) = ResourceKind::from_wire(kind) {
        let (selector, if_match) = (target.to_owned(), if_match.to_owned());
        let request = if dry_run {
            Request::ResourceDeletePreview {
                kind,
                selector,
                if_match,
            }
        } else {
            Request::ResourceDelete {
                kind,
                selector,
                if_match,
            }
        };
        object(library.send(request)?.into_result())
    } else if dry_run {
        let current = read(library, kind, target)?;
        if current.etag.as_deref() != Some(if_match) {
            let mut response = Response::from(ErrorBody::new(
                ErrorCode::Conflict,
                format!("the {kind} changed since if_match was read"),
            ));
            response.etag = current.etag;
            return Err(Failure::from(response));
        }
        let mut result = Map::new();
        for key in ["id", "slug"] {
            result.insert(key.to_owned(), current.data[key].clone());
        }
        result.insert("artifacts".to_owned(), json!([]));
        result
    } else {
        let (id, if_match) = (target.to_owned(), if_match.to_owned());
        let request = if kind == "prompt" {
            Request::PromptDelete { id, if_match }
        } else {
            Request::ContextDelete { id, if_match }
        };
        object(library.send(request)?.into_result())
    };
    result.insert("kind".to_owned(), Value::from(kind));
    if dry_run {
        result.insert("dry_run".to_owned(), Value::Bool(true));
    }
    Ok(Value::Object(result))
}

fn install(library: &mut impl Library, arguments: &Map<String, Value>) -> Result<Value, Failure> {
    let kind = required_resource_kind(arguments)?;
    let selector = required(arguments, "slug_or_id")?.to_owned();
    let dry_run = flag(arguments, "dry_run")?;
    let target = TargetQuery {
        harness: optional(arguments, "harness")?,
        scope: optional(arguments, "scope")?,
        project: text(arguments, "project")?.map(str::to_owned),
        ..TargetQuery::default()
    };
    // Delivering with no changes still records the installation, so Kitling tracks a copy that
    // was already there.
    let answered = library
        .send(if dry_run {
            Request::ResourceDeliveryPreview {
                kind,
                selector,
                target,
                if_match: None,
            }
        } else {
            Request::ResourceDeliver {
                kind,
                selector,
                target,
                if_match: None,
                expected_target_fingerprint: None,
            }
        })?
        .data;
    let change_count = answered["change_count"].as_u64().unwrap_or(0);
    let mut result = fields([
        ("kind", Value::from(kind.wire_value())),
        ("already_installed", Value::Bool(change_count == 0)),
        ("resource_id", answered["resource_id"].clone()),
        ("harness", answered["harness"].clone()),
        ("target_id", answered["target_id"].clone()),
        ("target", answered["target"].clone()),
        ("change_count", Value::from(change_count)),
        ("changes", answered["changes"].clone()),
    ]);
    if let Some(note) = answered["compatibility_note"]
        .as_str()
        .filter(|note| !note.is_empty())
    {
        result.insert("compatibility_note".to_owned(), Value::from(note));
    }
    if dry_run {
        result.insert("dry_run".to_owned(), Value::Bool(true));
    }
    for key in ["outcome", "installation_ids"] {
        if let Some(value) = answered.get(key) {
            result.insert(key.to_owned(), value.clone());
        }
    }
    Ok(Value::Object(result))
}

#[cfg(test)]
#[path = "calls_tests.rs"]
mod tests;
