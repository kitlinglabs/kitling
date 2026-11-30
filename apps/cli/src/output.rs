//! Rendering responses: the JSON envelope, or human-readable text and tables.

use protocol::response::Response;
use serde_json::{Map, Value};
use std::fmt::Write as _;

/// Long text fields printed after the summary instead of inline.
const BODY_FIELDS: [&str; 2] = ["content", "body"];
/// Columns shown for list entries, in order, when present.
const COLUMNS: [&str; 7] = [
    "id",
    "proposal_id",
    "kind",
    "name",
    "title",
    "description",
    "etag",
];
const MAX_CELL_CHARS: usize = 48;

/// Writes `text` to stdout. A reader that closed the pipe (`kitling … | head -1`) has all it
/// wanted, so a broken pipe is not an error; Rust ignores SIGPIPE, so `print!` would panic.
pub fn stdout(text: &str) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
            eprintln!("kitling: could not write to stdout: {error}");
        }
        _ => {}
    }
}

/// Prints `response`: data to stdout, failures to stderr. Returns the process exit code.
#[must_use]
pub fn print(response: &Response, json: bool) -> i32 {
    if json {
        match serde_json::to_string_pretty(response) {
            Ok(encoded) => stdout(&format!("{encoded}\n")),
            Err(error) => eprintln!("kitling: could not encode the response: {error}"),
        }
    }
    if let Some(error) = &response.error {
        let code = serde_json::to_value(error.code)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default();
        eprintln!("kitling: {code}: {}", error.message);
        if !json && let Some(data) = &response.data {
            eprint!("{}", render(data, None));
        }
    } else if !json && let Some(data) = &response.data {
        stdout(&render(data, response.etag.as_deref()));
    }
    response.exit_code()
}

/// Human-readable text for one DTO.
#[must_use]
pub fn render(data: &Value, etag: Option<&str>) -> String {
    let mut out = String::new();
    match data {
        Value::Object(map) => {
            if let Some(entries) = ["entries", "proposals", "candidates", "artifacts"]
                .iter()
                .find_map(|key| map.get(*key).and_then(Value::as_array))
            {
                render_summary(&mut out, map);
                render_table(&mut out, entries);
            } else {
                render_object(&mut out, map, etag);
            }
        }
        other => {
            let _ = writeln!(out, "{}", scalar(other));
        }
    }
    out
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Array(values) => values.iter().map(scalar).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

fn render_summary(out: &mut String, map: &Map<String, Value>) {
    if let (Some(total), Some(offset)) = (map.get("total_count"), map.get("offset")) {
        let _ = writeln!(out, "{total} total (from {offset})");
    }
}

fn render_object(out: &mut String, map: &Map<String, Value>, etag: Option<&str>) {
    let width = map.keys().map(String::len).max().unwrap_or(0).max(4);
    for (key, value) in map {
        if BODY_FIELDS.contains(&key.as_str()) || key == "plan" {
            continue;
        }
        let text = match key.as_str() {
            "delivery" => delivery(value),
            "harnesses" => harness_targets(value),
            "running_operations" => running_operations(value),
            "waiting_for_you" => waiting(value),
            "copies_left" => copies_left(value),
            _ => scalar(value),
        };
        let _ = writeln!(out, "{key:width$}  {text}");
    }
    if let Some(etag) = etag {
        let _ = writeln!(out, "{:width$}  {etag}", "etag");
    }
    for key in BODY_FIELDS {
        if let Some(Value::String(body)) = map.get(key) {
            let _ = writeln!(out, "\n{}", body.trim_end());
        }
    }
}

/// The copies a Turn off left: `claude-code (own), cursor (changed)`.
fn copies_left(value: &Value) -> String {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|copy| format!("{} ({})", scalar(&copy["harness"]), scalar(&copy["reason"])))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One line for a create's Harness delivery: where it landed, failed, or collided.
fn delivery(value: &Value) -> String {
    let harnesses = |field: &str| {
        value
            .get(field)
            .and_then(Value::as_array)
            .filter(|harnesses| !harnesses.is_empty())
            .map(|harnesses| scalar(&Value::Array(harnesses.clone())))
    };
    match value.get("status").and_then(Value::as_str) {
        Some("attempted") => {
            let mut parts = vec![format!(
                "delivered to {}",
                harnesses("delivered").unwrap_or_else(|| "no Harness".to_owned())
            )];
            if let Some(failed) = harnesses("failed") {
                parts.push(format!("failed for {failed}"));
            }
            if let Some(collisions) = harnesses("collisions") {
                parts.push(format!(
                    "skipped {collisions} (an unmanaged file is in the way)"
                ));
            }
            parts.join("; ")
        }
        Some("deferred") => "deferred until automatic delivery resumes".to_owned(),
        Some("no_compatible_harness") => "no active Harness supports this Resource".to_owned(),
        Some("provided_by_plugin") => {
            "not copied; every Harness that supports it loads it from a plugin".to_owned()
        }
        Some("awaiting_plugin_check") => {
            "waiting; delivered once Kitling has checked harness plugins".to_owned()
        }
        Some("unverified") => "not verified; the Resource could not be read back".to_owned(),
        _ => scalar(value),
    }
}

/// `status`'s harnesses, one per entry: `claude-code: Claude Code · User; codex: …`.
fn harness_targets(value: &Value) -> String {
    let Some(harnesses) = value.as_array() else {
        return scalar(value);
    };
    if harnesses.is_empty() {
        return "none set up".to_owned();
    }
    harnesses
        .iter()
        .map(|harness| {
            let labels = harness["targets"]
                .as_array()
                .map(|targets| {
                    targets
                        .iter()
                        .filter_map(|target| target["label"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            format!("{}: {labels}", scalar(&harness["id"]))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// `status`'s running operations: `install by agent:codex since …`, or `none`.
fn running_operations(value: &Value) -> String {
    match value.as_array() {
        Some(operations) if operations.is_empty() => "none".to_owned(),
        Some(operations) => operations
            .iter()
            .map(|operation| {
                format!(
                    "{} by {} since {}",
                    scalar(&operation["kind"]),
                    scalar(&operation["actor"]),
                    scalar(&operation["started"])
                )
            })
            .collect::<Vec<_>>()
            .join("; "),
        None => scalar(value),
    }
}

/// What a change left for the user, one message per entry.
fn waiting(value: &Value) -> String {
    value.as_array().map_or_else(
        || scalar(value),
        |entries| {
            entries
                .iter()
                .map(|entry| scalar(&entry["message"]))
                .collect::<Vec<_>>()
                .join("; ")
        },
    )
}

fn cell(value: Option<&Value>) -> String {
    let text = value.map(scalar).unwrap_or_default().replace('\n', " ");
    if text.chars().count() > MAX_CELL_CHARS {
        let mut cut: String = text.chars().take(MAX_CELL_CHARS - 1).collect();
        cut.push('…');
        cut
    } else {
        text
    }
}

fn render_table(out: &mut String, entries: &[Value]) {
    let columns: Vec<&str> = COLUMNS
        .into_iter()
        .filter(|column| entries.iter().any(|entry| entry.get(*column).is_some()))
        .collect();
    if entries.is_empty() || columns.is_empty() {
        return;
    }
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| {
            columns
                .iter()
                .map(|column| cell(entry.get(*column)))
                .collect()
        })
        .collect();
    let widths: Vec<usize> = columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            rows.iter()
                .map(|row| row[index].chars().count())
                .chain([column.len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |cells: Vec<String>| {
        cells
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    let _ = writeln!(
        out,
        "{}",
        line(columns.iter().map(|column| column.to_uppercase()).collect())
    );
    for row in rows {
        let _ = writeln!(out, "{}", line(row));
    }
}

#[cfg(test)]
mod tests {
    use super::render;
    use serde_json::json;

    #[test]
    fn create_delivery_renders_per_harness_outcomes() {
        let text = render(
            &json!({
                "id": "skill-1",
                "delivery": {
                    "status": "attempted",
                    "delivered": ["claude-code"],
                    "failed": ["codex"],
                    "collisions": ["cursor"],
                },
            }),
            None,
        );
        assert!(
            text.contains(
                "delivered to claude-code; failed for codex; skipped cursor (an unmanaged file is \
                 in the way)"
            ),
            "{text}"
        );
        let deferred = render(&json!({ "delivery": { "status": "deferred" } }), None);
        assert!(deferred.contains("deferred until automatic delivery resumes"));
    }

    #[test]
    fn status_renders_harness_targets_and_running_work_on_one_line_each() {
        let text = render(
            &json!({
                "agent_writes": "on",
                "harnesses": [
                    { "id": "claude-code", "targets": [
                        { "id": "t1", "label": "Claude Code · User", "scope": "user" },
                        { "id": "t2", "label": "App · Claude Code", "scope": "project" }
                    ] },
                    { "id": "codex", "targets": [
                        { "id": "t3", "label": "Codex · User", "scope": "user" }
                    ] }
                ],
                "running_operations": [
                    { "kind": "install", "actor": "agent:codex", "started": "2026-11-23T10:00:00Z" }
                ],
            }),
            None,
        );
        assert!(
            text.contains(
                "harnesses           claude-code: Claude Code · User, App · Claude Code; codex: \
                 Codex · User"
            ),
            "{text}"
        );
        assert!(
            text.contains("running_operations  install by agent:codex since 2026-11-23T10:00:00Z"),
            "{text}"
        );
        let idle = render(&json!({ "running_operations": [] }), None);
        assert!(idle.contains("running_operations  none"), "{idle}");
    }
}
