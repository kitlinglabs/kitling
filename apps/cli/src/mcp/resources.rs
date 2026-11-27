//! MCP resources: each skill, agent, command and instruction as `kitling://<kind>/<slug>` (its
//! published content) and each Context as `kitling://context/<slug>` (rendered for loading), so
//! a user can attach one in their client without the model calling a tool. Read-only: they work
//! while agent changes are off.

use crate::mcp::{calls::Library, errors, present, tools::RESOURCE_KINDS};
use protocol::{
    request::Request,
    response::{
        ContextSummaryDto, ErrorCode, PageDto, RenderedContextDto, ResourceDto, ResourceSummaryDto,
        Response,
    },
};
use serde_json::{Value, json};

/// Resources per `resources/list` page. Each Resource on a page is read for its media type and
/// size, so a page stays small.
pub const PAGE_SIZE: usize = 50;

/// The kinds listed, in order: the Resource kinds, then Contexts.
const LISTED: [&str; 5] = ["skill", "agent", "command", "instruction", "context"];

/// Why a resources request failed: the caller's mistake (`-32602`) or the server's.
#[derive(Debug, Eq, PartialEq)]
pub enum Refusal {
    InvalidParams(String),
    Internal(String),
}

/// `resources/templates/list`: one template per listed kind.
pub fn templates() -> Value {
    let templates = LISTED
        .iter()
        .map(|kind| {
            let (title, description) = if *kind == "context" {
                (
                    "Context".to_owned(),
                    "A context rendered for loading: its notes, then its project files".to_owned(),
                )
            } else {
                (
                    capitalised(kind),
                    format!("A {kind}'s published content, by its slug"),
                )
            };
            json!({
                "uriTemplate": format!("kitling://{kind}/{{slug}}"),
                "name": kind,
                "title": title,
                "description": description,
                "mimeType": "text/markdown",
            })
        })
        .collect::<Vec<_>>();
    json!({ "resourceTemplates": templates })
}

fn capitalised(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// `resources/list`: one page of the Library's Resources, kind by kind, then its Contexts. The
/// cursor is the next offset into that sequence.
///
/// # Errors
///
/// Refuses a cursor that is not one this server gave, and fails when a list request does.
pub fn list(library: &mut impl Library, cursor: Option<&Value>) -> Result<Value, Refusal> {
    let offset = match cursor {
        None | Some(Value::Null) => 0,
        Some(cursor) => cursor
            .as_str()
            .and_then(|cursor| cursor.parse().ok())
            .ok_or_else(|| Refusal::InvalidParams("invalid cursor".to_owned()))?,
    };
    list_page(library, offset, PAGE_SIZE)
}

fn list_page(
    library: &mut impl Library,
    offset: usize,
    page_size: usize,
) -> Result<Value, Refusal> {
    let mut entries = Vec::new();
    let mut skip = offset;
    let mut total = 0;
    for kind in LISTED {
        let room = page_size - entries.len();
        let request = |limit| {
            if kind == "context" {
                Request::ContextList {
                    query: String::new(),
                    offset: skip,
                    limit,
                }
            } else {
                Request::ResourceList {
                    kind: resource_kind(kind),
                    query: String::new(),
                    offset: skip,
                    limit,
                }
            }
        };
        let listed = data(library, request(room.max(1)))?;
        let count = listed["total_count"]
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(0);
        total += count;
        skip = skip.saturating_sub(count);
        if room == 0 {
            continue;
        }
        if kind == "context" {
            let page: PageDto<ContextSummaryDto> = decode(listed)?;
            entries.extend(page.entries.iter().take(room).map(|context| {
                json!({
                    "uri": present::uri("context", &context.slug),
                    "name": context.slug,
                    "title": context.title,
                    "description": context_description(context),
                    "mimeType": "text/markdown",
                })
            }));
        } else {
            let page: PageDto<ResourceSummaryDto> = decode(listed)?;
            for summary in page.entries.iter().take(room) {
                // The summary carries neither format nor content, so the read says both.
                let resource: ResourceDto = decode(data(
                    library,
                    Request::ResourceGet {
                        kind: summary.kind,
                        selector: summary.id.clone(),
                    },
                )?)?;
                entries.push(json!({
                    "uri": present::uri(kind, &resource.slug),
                    "name": resource.slug,
                    "title": resource.name,
                    "description": resource.description,
                    "mimeType": present::mime_type(Some(kind), resource.format),
                    "size": resource.content.len(),
                }));
            }
        }
    }
    let next = offset + entries.len();
    let mut result = json!({ "resources": entries });
    if next > offset && next < total {
        result["nextCursor"] = Value::String(next.to_string());
    }
    Ok(result)
}

/// A Context's description in `prompts/list` and `resources/list`: its own, then its
/// approximate size.
pub fn context_description(context: &ContextSummaryDto) -> String {
    let size = format!("about {} tokens", context.tokens);
    if context.description.trim().is_empty() {
        format!("Loads this context ({size})")
    } else {
        format!("{} ({size})", context.description.trim())
    }
}

/// `resources/read`: a Resource's published content with where it came from in `_meta`, or a
/// Context rendered for loading.
///
/// # Errors
///
/// Refuses a URI that names no item, saying how to find one, and fails when a read does.
pub fn read(library: &mut impl Library, uri: Option<&str>) -> Result<Value, Refusal> {
    let uri =
        uri.ok_or_else(|| Refusal::InvalidParams("resources/read needs a uri.".to_owned()))?;
    let unknown = || {
        Refusal::InvalidParams(format!(
            "Unknown resource URI {uri:?}. Kitling's resources are kitling://<kind>/<slug>, with \
             kind skill, agent, command, instruction or context; list them with resources/list."
        ))
    };
    let path = uri.strip_prefix("kitling://").ok_or_else(unknown)?;
    let Some((kind, slug)) = path.split_once('/') else {
        return Err(kindless(library, uri, path));
    };
    if slug.is_empty() || slug.contains('/') {
        return Err(unknown());
    }
    match kind {
        "context" => {
            let rendered: RenderedContextDto = decode(found(
                library,
                "context",
                slug,
                Request::ContextRender {
                    id: slug.to_owned(),
                },
            )?)?;
            Ok(json!({
                "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": rendered.text }]
            }))
        }
        "prompt" => Err(Refusal::InvalidParams(format!(
            "{uri} isn't a resource: prompts are MCP prompts. Get it with prompts/get and the \
             name {slug:?}."
        ))),
        kind if RESOURCE_KINDS.contains(&kind) => {
            let resource: ResourceDto = decode(found(
                library,
                kind,
                slug,
                Request::ResourceGet {
                    kind: resource_kind(kind),
                    selector: slug.to_owned(),
                },
            )?)?;
            let mut meta = json!({ "provenance": resource.provenance });
            if let Some(notice) = present::untrusted_notice(&resource.provenance) {
                meta["untrusted_content_notice"] = Value::from(notice);
            }
            Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": present::mime_type(Some(kind), resource.format),
                    "text": resource.content,
                }],
                "_meta": meta,
            }))
        }
        _ => Err(unknown()),
    }
}

/// The refusal for `kitling://<slug>`, which names no kind: the URIs of the items that have the
/// slug, so the caller can read the one it means.
fn kindless(library: &mut impl Library, uri: &str, slug: &str) -> Refusal {
    let mut kinds = Vec::new();
    for kind in LISTED {
        let request = if kind == "context" {
            Request::ContextGet {
                id: slug.to_owned(),
            }
        } else {
            Request::ResourceGet {
                kind: resource_kind(kind),
                selector: slug.to_owned(),
            }
        };
        if library.request(request).ok {
            kinds.push(kind);
        }
    }
    let uris = kinds
        .iter()
        .map(|kind| present::uri(kind, slug))
        .collect::<Vec<_>>();
    Refusal::InvalidParams(match kinds.as_slice() {
        [] => format!(
            "{uri} names no kind, and nothing in the Library has the slug {slug:?}. List what \
             there is with resources/list."
        ),
        kinds => {
            let named = kinds
                .iter()
                .map(|kind| errors::with_article(kind))
                .collect::<Vec<_>>();
            let named = match named.split_last() {
                Some((last, rest)) if !rest.is_empty() => {
                    format!("{} and {last}", rest.join(", "))
                }
                _ => named.concat(),
            };
            format!(
                "{uri} names no kind, and {slug:?} is {named}: read {}.",
                uris.join(" or ")
            )
        }
    })
}

/// The `data` of a read of the `kind` item `slug`; a missing item is the caller's mistake.
fn found(
    library: &mut impl Library,
    kind: &str,
    slug: &str,
    request: Request,
) -> Result<Value, Refusal> {
    let response = library.request(request);
    match response.error.as_ref().map(|error| error.code) {
        Some(ErrorCode::NotFound) => Err(Refusal::InvalidParams(format!(
            "No {kind} has the slug {slug:?}. List what there is with resources/list."
        ))),
        _ => into_data(response),
    }
}

fn data(library: &mut impl Library, request: Request) -> Result<Value, Refusal> {
    into_data(library.request(request))
}

fn into_data(response: Response) -> Result<Value, Refusal> {
    if response.ok {
        return Ok(response.data.unwrap_or_default());
    }
    let Some(error) = response.error else {
        return Err(Refusal::Internal("the Library request failed".to_owned()));
    };
    let message = errors::strip(&error.message).to_owned();
    Err(match error.code {
        ErrorCode::Usage => Refusal::InvalidParams(message),
        _ => Refusal::Internal(message),
    })
}

fn decode<T: serde::de::DeserializeOwned>(data: Value) -> Result<T, Refusal> {
    serde_json::from_value(data).map_err(|error| Refusal::Internal(error.to_string()))
}

/// The Resource kind `kind` names; only called with one of [`RESOURCE_KINDS`].
fn resource_kind(kind: &str) -> domain::resource::ResourceKind {
    serde_json::from_value(Value::from(kind)).unwrap_or(domain::resource::ResourceKind::Skill)
}

#[cfg(test)]
mod tests {
    use super::{Refusal, list_page, read};
    use crate::mcp::calls::Library;
    use protocol::{
        request::Request,
        response::{ErrorBody, ErrorCode, Response},
    };
    use serde_json::{Value, json};

    /// A Library of skills `a`, `b`, `c`, no agents, commands or instructions, and Contexts `x`
    /// and `y`.
    struct Fake;

    const SKILLS: [&str; 3] = ["a", "b", "c"];
    const CONTEXTS: [&str; 2] = ["x", "y"];

    fn page(slugs: &[&str], offset: usize, limit: usize, entry: impl Fn(&str) -> Value) -> Value {
        json!({
            "offset": offset,
            "limit": limit,
            "total_count": slugs.len(),
            "entries": slugs.iter().skip(offset).take(limit).map(|slug| entry(slug)).collect::<Vec<_>>(),
        })
    }

    impl Library for Fake {
        fn request(&mut self, request: Request) -> Response {
            let data = match request {
                Request::ResourceList {
                    kind,
                    offset,
                    limit,
                    ..
                } => {
                    let slugs: &[&str] = if kind == domain::resource::ResourceKind::Skill {
                        &SKILLS
                    } else {
                        &[]
                    };
                    page(slugs, offset, limit, |slug| {
                        json!({ "id": slug, "kind": "skill", "name": slug.to_uppercase(),
                            "description": "", "tags": [], "harnesses": [] })
                    })
                }
                Request::ResourceGet { kind, selector }
                    if kind == domain::resource::ResourceKind::Skill
                        && SKILLS.contains(&selector.as_str()) =>
                {
                    json!({ "id": selector, "kind": "skill", "name": selector.to_uppercase(),
                        "slug": selector, "description": "", "tags": [],
                        "content": "# Skill\n", "format": "agent-skill",
                        "head_revision_id": "h", "bundle_digest": "b", "updated_at": "u",
                        "provenance": { "kind": "user", "label": "Written by the user in Kitling" } })
                }
                Request::ContextList { offset, limit, .. } => {
                    page(&CONTEXTS, offset, limit, |slug| {
                        json!({ "id": slug, "slug": slug, "title": slug.to_uppercase(),
                            "description": "", "document_count": 0, "file_count": 0,
                            "tokens": 3, "etag": "e" })
                    })
                }
                _ => {
                    return Response::failure(
                        ErrorBody::new(ErrorCode::NotFound, "not found"),
                        None,
                    );
                }
            };
            Response::success(data, None)
        }
    }

    fn uris(page: &Value) -> Vec<&str> {
        page["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|resource| resource["uri"].as_str())
            .collect()
    }

    /// Pages run across kinds in order and each names where the next starts, until the last.
    #[test]
    fn pages_continue_across_kinds_until_the_last() -> Result<(), Refusal> {
        let mut library = Fake;
        let mut seen = Vec::new();
        let mut cursors = Vec::new();
        let mut offset = 0;
        loop {
            let page = list_page(&mut library, offset, 2)?;
            seen.extend(uris(&page).into_iter().map(str::to_owned));
            match page["nextCursor"].as_str() {
                Some(next) => {
                    cursors.push(next.to_owned());
                    offset = next
                        .parse()
                        .map_err(|_| Refusal::Internal("cursor".into()))?;
                }
                None => break,
            }
        }
        assert_eq!(
            seen,
            [
                "kitling://skill/a",
                "kitling://skill/b",
                "kitling://skill/c",
                "kitling://context/x",
                "kitling://context/y",
            ]
        );
        assert_eq!(cursors, ["2", "4"]);
        Ok(())
    }

    /// A read of a missing item or an unknown kind is the caller's mistake.
    #[test]
    fn a_uri_that_names_nothing_is_invalid_params() {
        let mut library = Fake;
        for uri in [
            "kitling://skill/zzz",
            "kitling://widget/a",
            "kitling://skill/a/b",
            "kitling://skill/",
            "file:///a",
        ] {
            assert!(
                matches!(
                    read(&mut library, Some(uri)),
                    Err(Refusal::InvalidParams(_))
                ),
                "{uri}"
            );
        }
        assert_eq!(
            read(&mut library, Some("kitling://a")),
            Err(Refusal::InvalidParams(
                "kitling://a names no kind, and \"a\" is a skill: read kitling://skill/a."
                    .to_owned()
            ))
        );
    }
}
