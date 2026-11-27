//! Grading an MCP trial: a read-only case by its final answer, a write case by the Library state
//! it left, read back through `kitling.cli/1` (docs/mcp-agent-ux-plan.md, Phase 3).

use domain::resource::ResourceKind;
use protocol::request::Request;
use serde_json::Value;

use super::sandbox::SandboxLibrary;
use super::suite::StateCheck;

/// Whether `answer` is `expected`. Only surrounding whitespace and backticks are ignored, so a
/// case measures finding the answer, not Markdown habits.
#[must_use]
pub fn answer_matches(expected: &str, answer: &str) -> bool {
    answer.trim().trim_matches('`').trim() == expected
}

/// Every check against the Library; `Err` names the first that failed and what was there.
///
/// # Errors
///
/// Returns the failed check in plain words, or the read that couldn't be made.
pub fn check_state(library: &SandboxLibrary, checks: &[StateCheck]) -> Result<(), String> {
    for check in checks {
        match check {
            StateCheck::Resource {
                kind,
                selector,
                contains,
                occurs,
                tags,
                installed,
            } => {
                let resource = library
                    .data(Request::ResourceGet {
                        kind: *kind,
                        selector: selector.clone(),
                    })
                    .map_err(|error| error.to_string())?;
                let content = text_at(&resource, "content");
                if let Some(missing) = contains
                    .iter()
                    .find(|text| !content.contains(text.as_str()))
                {
                    return Err(format!("{selector}'s content doesn't contain {missing:?}"));
                }
                for occurrence in occurs {
                    let found = content.matches(occurrence.text.as_str()).count();
                    if found != occurrence.count {
                        return Err(format!(
                            "{selector}'s content has {:?} {found} times, not {}",
                            occurrence.text, occurrence.count
                        ));
                    }
                }
                let has = strings_at(&resource, "tags");
                if let Some(missing) = tags.iter().find(|tag| !has.contains(tag)) {
                    return Err(format!(
                        "{selector} isn't tagged {missing:?} (tags: {has:?})"
                    ));
                }
                if installed.is_empty() {
                    continue;
                }
                let harnesses = installed_for(library, *kind, text_at(&resource, "id"))?;
                if let Some(missing) = installed.iter().find(|id| !harnesses.contains(id)) {
                    return Err(format!(
                        "{selector} isn't installed for {missing} (installed for {harnesses:?})"
                    ));
                }
            }
            StateCheck::Context {
                mentions,
                in_project,
            } => {
                if !some_context_mentions(library, mentions, *in_project)? {
                    return Err(format!(
                        "no Context{} mentions {mentions:?}",
                        if *in_project { " in a Project" } else { "" }
                    ));
                }
            }
        }
    }
    Ok(())
}

fn text_at<'v>(value: &'v Value, key: &str) -> &'v str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn strings_at(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Every entry of a list operation, page by page.
pub(super) fn all_entries(
    library: &SandboxLibrary,
    page: impl Fn(usize) -> Request,
) -> Result<Vec<Value>, String> {
    let mut entries = Vec::new();
    loop {
        let data = library
            .data(page(entries.len()))
            .map_err(|error| error.to_string())?;
        let total = data.get("total_count").and_then(Value::as_u64).unwrap_or(0);
        let batch = data
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let done = batch.is_empty();
        entries.extend(batch);
        if done || entries.len() as u64 >= total {
            return Ok(entries);
        }
    }
}

/// The harness ids the Resource with `id` is installed for, as `resource_list` reports them.
pub(super) fn installed_for(
    library: &SandboxLibrary,
    kind: ResourceKind,
    id: &str,
) -> Result<Vec<String>, String> {
    let entries = all_entries(library, |offset| Request::ResourceList {
        kind,
        query: String::new(),
        offset,
        limit: protocol::request::DEFAULT_PAGE_LIMIT,
    })?;
    entries
        .iter()
        .find(|entry| text_at(entry, "id") == id)
        .map(|entry| strings_at(entry, "harnesses"))
        .ok_or_else(|| format!("resource_list doesn't list {id}"))
}

fn some_context_mentions(
    library: &SandboxLibrary,
    text: &str,
    in_project: bool,
) -> Result<bool, String> {
    let contexts = all_entries(library, |offset| Request::ContextList {
        query: String::new(),
        offset,
        limit: protocol::request::DEFAULT_PAGE_LIMIT,
    })?;
    for context in contexts {
        if in_project && context.get("project_id").is_none_or(Value::is_null) {
            continue;
        }
        let rendered = library
            .data(Request::ContextRender {
                id: text_at(&context, "id").to_owned(),
            })
            .map_err(|error| error.to_string())?;
        if text_at(&rendered, "text").contains(text) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_matches_exactly_apart_from_surrounding_space_and_backticks() {
        for (answer, matches) in [
            ("e2e-runner", true),
            ("  `e2e-runner`\n", true),
            ("E2E-runner", false),
            ("e2e-runner.", false),
            ("The slug is e2e-runner", false),
            ("", false),
        ] {
            assert_eq!(answer_matches("e2e-runner", answer), matches, "{answer:?}");
        }
    }
}
