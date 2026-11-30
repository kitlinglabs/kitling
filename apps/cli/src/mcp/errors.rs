//! A failed tool call as one plain sentence that says what to do next.
//!
//! Protocol messages are written for the CLI and carry the layers they passed through
//! (`content request rejected: SQLite index query failed: invalid library: …`). An agent needs
//! what went wrong in its own terms and the call that fixes it, so [`message`] maps each
//! [`ErrorCode`] and the known cases to that, and [`strip`] removes the internal wrapping from
//! anything else. The full message goes to stderr (never stdout, which carries the protocol).

use domain::harness::HarnessId;
use protocol::response::{ErrorBody, ErrorCode};
use serde_json::{Map, Value, json};

/// Internal layers a message may be wrapped in, outermost first.
const WRAPPING: [&str; 6] = [
    "content request rejected: ",
    "content store failed: ",
    "invalid request: ",
    "invalid library: ",
    "validation failed: ",
    "library coordinator unavailable: ",
];

/// `message` without the layers it passed through: `operation N failed in the library
/// backend:`, `SQLite … failed:`, `content request rejected:` and the like.
pub fn strip(message: &str) -> &str {
    let mut rest = message.trim();
    loop {
        let before = rest;
        for prefix in WRAPPING {
            if let Some(stripped) = rest.strip_prefix(prefix) {
                rest = stripped;
            }
        }
        if let Some(after) = rest.strip_prefix("operation ")
            && let Some((number, tail)) = after.split_once(' ')
            && number.bytes().all(|byte| byte.is_ascii_digit())
        {
            for layer in ["failed in the library backend: ", "was refused: "] {
                if let Some(stripped) = tail.strip_prefix(layer) {
                    rest = stripped;
                }
            }
        }
        if rest.starts_with("SQLite ")
            && let Some((_, tail)) = rest.split_once(" failed: ")
        {
            rest = tail;
        }
        if rest == before {
            return rest;
        }
    }
}

/// `kind` after its indefinite article: "a skill", "an agent".
pub fn with_article(kind: &str) -> String {
    let article = if kind.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {kind}")
}

/// [`with_article`] to start a sentence: "A skill", "An agent".
pub fn starting_with_article(kind: &str) -> String {
    let mut text = with_article(kind);
    text.replace_range(..1, &text[..1].to_uppercase());
    text
}

/// The built-in harness ids, as a list an agent can pick from.
fn harness_ids() -> String {
    HarnessId::BUILT_IN
        .iter()
        .map(|harness| harness.wire_value())
        .collect::<Vec<_>>()
        .join(", ")
}

fn argument<'a>(arguments: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    arguments.get(key).and_then(Value::as_str)
}

/// The first `"quoted"` value in `text`.
fn quoted(text: &str) -> Option<&str> {
    let (_, rest) = text.split_once('"')?;
    rest.split_once('"').map(|(value, _)| value)
}

/// `detail` as a sentence: capitalised and ending with a full stop.
fn sentence(detail: &str) -> String {
    let mut text = detail.trim().to_owned();
    if let Some(first) = text.get(..1) {
        let upper = first.to_uppercase();
        text.replace_range(..1, &upper);
    }
    if !text.ends_with(['.', '!', '?']) {
        text.push('.');
    }
    text
}

/// What a failed eval tool call (`eval_*`) tells the agent. The Library's eval refusals are
/// already written for agents (whose run holds the lane, which case is not there, what the user
/// has to allow), so they pass through as sentences; failures any tool can meet read as they do
/// for every tool.
pub fn eval_message(
    arguments: &Map<String, Value>,
    error: &ErrorBody,
    data: Option<&Value>,
) -> String {
    let detail = strip(&error.message);
    match error.code {
        ErrorCode::AppUnavailable if detail.starts_with("eval runs happen in the Kitling app") => {
            format!("{} Ask the user to open the Kitling app.", sentence(detail))
        }
        ErrorCode::AppUnavailable
        | ErrorCode::Internal
        | ErrorCode::RecoveryRequired
        | ErrorCode::SetupRequired
        | ErrorCode::Ambiguous => message(arguments, error, data, None),
        ErrorCode::ApprovalDenied if !detail.contains("Settings → Agents → ") => {
            message(arguments, error, data, None)
        }
        ErrorCode::ApprovalRequired => format!(
            "{} It waits for the user in Kitling (see waiting_for_you); tell them what to allow.",
            sentence(detail)
        ),
        _ => sentence(detail),
    }
}

/// What a tool call that failed with `error` should tell the agent: what went wrong and what to
/// do next. `other_kind` is a kind that has the slug a `not_found` call asked for under another
/// kind, when the server found one.
pub fn message(
    arguments: &Map<String, Value>,
    error: &ErrorBody,
    data: Option<&Value>,
    other_kind: Option<&str>,
) -> String {
    let detail = strip(&error.message);
    match error.code {
        ErrorCode::Usage => usage(detail),
        ErrorCode::NotFound => not_found(arguments, detail, other_kind),
        ErrorCode::Ambiguous => ambiguous(arguments, detail, data),
        ErrorCode::Conflict => conflict(arguments, data),
        // An eval refusal names its own setting ("Agents can run evals").
        ErrorCode::ApprovalDenied if detail.contains("Settings → Agents → ") => {
            detail.to_owned()
        }
        ErrorCode::ApprovalDenied => "Kitling is set so agents can only read. The user can \
            allow changes in Kitling → Settings → Agents."
            .to_owned(),
        ErrorCode::ApprovalRequired => "Only the user can allow this, in the Kitling app; \
            agents cannot. Tell the user what you need allowed."
            .to_owned(),
        ErrorCode::SetupRequired => format!(
            "{} Only the user can do this, in the Kitling app; tell them what it needs.",
            sentence(detail)
        ),
        ErrorCode::Busy => "Kitling is busy with other work on this Library. Try again in a \
            moment."
            .to_owned(),
        ErrorCode::RecoveryRequired => "An earlier change to this Library was interrupted and \
            waits for the user to review it in Kitling. Ask the user to open Kitling; changes \
            work again after that."
            .to_owned(),
        ErrorCode::AppUnavailable => format!(
            "Kitling can't reach this Library right now ({detail}). Ask the user to open the \
             Kitling app, then try again."
        ),
        ErrorCode::Internal => format!(
            "Kitling could not do this: {detail}. Try again; if it fails again, tell the user."
        ),
    }
}

fn usage(detail: &str) -> String {
    if detail.starts_with("install needs --harness") {
        return format!(
            "Say which harness to install into: harness is one of {}.",
            harness_ids()
        );
    }
    if let Some(rest) = detail
        .split_once("unknown Harness id ")
        .map(|(_, rest)| rest)
    {
        let named = quoted(rest).unwrap_or(rest);
        return format!(
            "There is no harness \"{named}\": harness is one of {}.",
            harness_ids()
        );
    }
    if let Some(field) = detail
        .split_once("missing field `")
        .and_then(|(_, rest)| rest.split_once('`'))
        .map(|(field, _)| field)
    {
        return format!("Missing argument {field}: add it and call again.");
    }
    detail.to_owned()
}

fn not_found(arguments: &Map<String, Value>, detail: &str, other_kind: Option<&str>) -> String {
    if let Some(revision) = argument(arguments, "revision_id")
        && detail.contains("revision id")
    {
        return format!(
            "There is no unpublished version {revision} of this item: it may have been \
             discarded when another attempt was published. Save the change again with publish \
             false."
        );
    }
    if let Some((_, path)) = detail.split_once("No Kitling project is registered as ") {
        return format!(
            "Files in a Context need a Kitling project. Add {path} with project_add first."
        );
    }
    if let Some(name) = detail.strip_prefix("no Project named ") {
        let name = quoted(name).unwrap_or(name);
        return format!(
            "No Kitling project named \"{name}\". Register its folder with project_add, or \
             name a registered one."
        );
    }
    if detail.starts_with("no available Harness target matches") {
        let harness = argument(arguments, "harness").unwrap_or("that harness");
        return format!(
            "{harness} has no target that can take this now. Call status to see each \
             harness's targets, and check the harness is set up on this computer."
        );
    }
    let Some(target) = argument(arguments, "slug_or_id") else {
        return detail.to_owned();
    };
    match (argument(arguments, "kind"), other_kind) {
        (Some(kind), Some(other)) => format!(
            "No {kind} \"{target}\". There is {} with that slug: get it with kind \
             \"{other}\".",
            with_article(other)
        ),
        (Some(kind), None) => {
            format!("No {kind} \"{target}\". Use search to find it by name.")
        }
        (None, _) => format!(
            "Nothing in the Library has the slug or id \"{target}\". Use search to find it by \
             name."
        ),
    }
}

/// Each candidate of an `ambiguous` failure, as `kind "slug"`.
fn candidates(data: Option<&Value>) -> Vec<String> {
    data.and_then(|data| data["candidates"].as_array())
        .into_iter()
        .flatten()
        .map(|candidate| {
            format!(
                "{} \"{}\"",
                candidate["kind"].as_str().unwrap_or("item"),
                candidate["slug"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

fn ambiguous(arguments: &Map<String, Value>, detail: &str, data: Option<&Value>) -> String {
    if let Some((_, targets)) = detail.split_once("pass --target:") {
        return format!(
            "Several targets match: add scope or project to say which, one of:{targets}"
        );
    }
    let target = argument(arguments, "slug_or_id").unwrap_or_default();
    format!(
        "\"{target}\" matches more than one item: {}. Call again with the slug and kind of the \
         one you mean.",
        candidates(data).join(", ")
    )
}

fn conflict(arguments: &Map<String, Value>, data: Option<&Value>) -> String {
    if arguments.contains_key("revision_id") {
        return "The published version changed since this attempt was saved, so publishing it \
                would undo that change. Read it again with get, save your change on top of it \
                with publish false, and publish that attempt."
            .to_owned();
    }
    if let Some(existing) = data.and_then(|data| data.get("existing")) {
        let kind = existing["kind"].as_str().unwrap_or("item");
        let slug = existing["slug"].as_str().unwrap_or_default();
        return format!(
            "{} with that name already exists: \"{slug}\". Change it with save and \
             slug_or_id \"{slug}\", or choose another name.",
            starting_with_article(kind)
        );
    }
    "This changed since your if_match etag was read. Read it again with get for the current \
     content and etag, then make your change on top of it."
        .to_owned()
}

/// The `structuredContent` of a failed call: `{ error: { code, message, … } }`, where `…` is
/// the failure's own data (such as the candidates of an ambiguous selector) and the current
/// etag a conflict reports.
pub fn structured(
    error: &ErrorBody,
    message: String,
    data: Option<&Value>,
    etag: Option<&str>,
) -> Value {
    let mut fields = match data {
        Some(Value::Object(data)) => data.clone(),
        Some(other) => Map::from_iter([("data".to_owned(), other.clone())]),
        None => Map::new(),
    };
    if let Some(etag) = etag {
        fields.insert("etag".to_owned(), Value::from(etag));
    }
    fields.insert("code".to_owned(), json!(error.code));
    fields.insert("message".to_owned(), Value::String(message));
    json!({ "error": fields })
}

#[cfg(test)]
mod tests {
    use super::{message, strip};
    use protocol::response::{ErrorBody, ErrorCode};
    use serde_json::{Map, Value, json};

    fn arguments(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(fields) => fields,
            _ => Map::new(),
        }
    }

    fn said(args: Value, code: ErrorCode, text: &str, other: Option<&str>) -> String {
        message(&arguments(args), &ErrorBody::new(code, text), None, other)
    }

    #[test]
    fn internal_wrapping_is_stripped() {
        for (wrapped, plain) in [
            (
                "content request rejected: SQLite index query failed: invalid library: Prompt nope was not found",
                "Prompt nope was not found",
            ),
            (
                "operation 12 failed in the library backend: SQLite authoring failed: the name is taken",
                "the name is taken",
            ),
            (
                "operation 3 was refused: limit too large",
                "limit too large",
            ),
            ("plain", "plain"),
        ] {
            assert_eq!(strip(wrapped), plain, "{wrapped}");
        }
    }

    /// The plan's examples, each a sentence that names the next step.
    #[test]
    fn known_failures_say_what_to_do_next() {
        let cases = [
            (
                said(
                    json!({ "kind": "skill", "slug_or_id": "x" }),
                    ErrorCode::Usage,
                    "install needs --harness <id> (or --target <id> --target-root <dir>)",
                    None,
                ),
                "Say which harness to install into: harness is one of claude-code, codex, cursor, opencode, deepseek, pi, gemini, copilot, cline, kiro, amp.",
            ),
            (
                said(
                    json!({}),
                    ErrorCode::Usage,
                    "invalid request: unknown Harness id \"emacs\"",
                    None,
                ),
                "There is no harness \"emacs\": harness is one of claude-code, codex, cursor, opencode, deepseek, pi, gemini, copilot, cline, kiro, amp.",
            ),
            (
                said(
                    json!({ "kind": "prompt", "slug_or_id": "nope" }),
                    ErrorCode::NotFound,
                    "content request rejected: SQLite index query failed: invalid library: Prompt nope was not found",
                    None,
                ),
                "No prompt \"nope\". Use search to find it by name.",
            ),
            (
                said(
                    json!({ "slug_or_id": "nope" }),
                    ErrorCode::NotFound,
                    "nothing matches \"nope\"",
                    None,
                ),
                "Nothing in the Library has the slug or id \"nope\". Use search to find it by name.",
            ),
            (
                said(
                    json!({ "kind": "agent", "slug_or_id": "api-design" }),
                    ErrorCode::NotFound,
                    "no Resource matches \"api-design\"",
                    Some("skill"),
                ),
                "No agent \"api-design\". There is a skill with that slug: get it with kind \"skill\".",
            ),
            (
                said(
                    json!({ "kind": "context", "title": "x" }),
                    ErrorCode::ApprovalDenied,
                    "agent writes are turned off for this Kitling user; agents may only read",
                    None,
                ),
                "Kitling is set so agents can only read. The user can allow changes in Kitling → Settings → Agents.",
            ),
            (
                said(
                    json!({}),
                    ErrorCode::ApprovalDenied,
                    runtime::host::EVALS_OFF,
                    None,
                ),
                runtime::host::EVALS_OFF,
            ),
            (
                said(
                    json!({}),
                    ErrorCode::ApprovalDenied,
                    runtime::host::TRANSCRIPTS_OFF,
                    None,
                ),
                runtime::host::TRANSCRIPTS_OFF,
            ),
            (
                said(
                    json!({ "kind": "context", "project": "/path" }),
                    ErrorCode::NotFound,
                    "content request rejected: No Kitling project is registered as /path",
                    None,
                ),
                "Files in a Context need a Kitling project. Add /path with project_add first.",
            ),
            (
                said(
                    json!({ "kind": "prompt", "slug_or_id": "x", "if_match": "old" }),
                    ErrorCode::Conflict,
                    "the Prompt changed since if_match was read",
                    None,
                ),
                "This changed since your if_match etag was read. Read it again with get for the current content and etag, then make your change on top of it.",
            ),
        ];
        for (said, expected) in cases {
            assert_eq!(said, expected);
        }
    }

    #[test]
    fn a_taken_name_names_the_item_that_has_it() {
        let data = json!({ "existing": { "id": "r1", "slug": "review", "kind": "skill" } });
        let said = message(
            &Map::new(),
            &ErrorBody::new(
                ErrorCode::Conflict,
                "operation 4 failed in the library backend: taken",
            ),
            Some(&data),
            None,
        );
        assert_eq!(
            said,
            "A skill with that name already exists: \"review\". Change it with save and slug_or_id \"review\", or choose another name."
        );
    }

    #[test]
    fn an_ambiguous_slug_lists_each_kind_that_has_it() {
        let data = json!({ "candidates": [
            { "kind": "skill", "slug": "code-review", "name": "Code review" },
            { "kind": "prompt", "slug": "code-review", "name": "Code review" }
        ]});
        let said = message(
            &arguments(json!({ "slug_or_id": "code-review" })),
            &ErrorBody::new(
                ErrorCode::Ambiguous,
                "\"code-review\" matches items of several kinds",
            ),
            Some(&data),
            None,
        );
        assert_eq!(
            said,
            "\"code-review\" matches more than one item: skill \"code-review\", prompt \"code-review\". Call again with the slug and kind of the one you mean."
        );
    }
}
