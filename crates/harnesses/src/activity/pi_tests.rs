use super::format_contract_tests::{FormatContract, at};
use super::test_support::{events, observe, temporary, write_jsonl};
use super::*;
use crate::error::{HarnessError, Result};
use serde_json::{Value, json};
use std::path::Path;

const SESSION: &str =
    "--Users-me-project--/2026-11-20T10-00-00-000Z_019e5b5c-f198-7131-9ce9-da33467ca42c.jsonl";
const STARTED: &str = "2026-11-20T10:00:00.000Z";
const STARTED_MS: i64 = 1_795_168_800_000;
const FORMAT: TranscriptFormat = TranscriptFormat::PiSessions;

pub(super) const CONTRACT: FormatContract = FormatContract {
    format: FORMAT,
    session: SESSION,
    opening: || json!({"type": "session", "version": 3, "id": "s", "timestamp": at(0), "cwd": "/x"}),
    // Every load branches from one parent, as `/tree` writes them: each branch is its own load.
    load: |minute, skill_file| {
        json!({
            "type": "message",
            "id": format!("load-{minute}"),
            "parentId": "start",
            "timestamp": at(minute),
            "message": tool_call(&format!("call-{minute}"), "read", &json!({"path": skill_file}))
        })
    },
    strays: &["stray.jsonl", "--a--/nested/deeper.jsonl"],
    ignored_changes: &["stray.jsonl", "--a--/nested/deeper.jsonl"],
    dated_by_file: false,
};

fn header() -> Value {
    json!({
        "type": "session",
        "version": 3,
        "id": "019e5b5c-f198-7131-9ce9-da33467ca42c",
        "timestamp": STARTED,
        "cwd": "/Users/me/project"
    })
}

fn entry(id: &str, parent: Option<&str>, minute: u32, message: &Value) -> Value {
    json!({
        "type": "message",
        "id": id,
        "parentId": parent,
        "timestamp": format!("2026-11-20T10:{minute:02}:00.000Z"),
        "message": message
    })
}

fn user_text(text: &str) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}], "timestamp": 0})
}

fn tool_call(id: &str, name: &str, arguments: &Value) -> Value {
    json!({
        "role": "assistant",
        "content": [
            {"type": "thinking", "thinking": ""},
            {"type": "toolCall", "id": id, "name": name, "arguments": arguments}
        ],
        "provider": "openai-codex",
        "model": "gpt-5.5",
        "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2},
        "stopReason": "toolUse",
        "timestamp": 0
    })
}

fn skill_block(name: &str, skill_md: &Path) -> String {
    format!(
        "<skill name=\"{name}\" location=\"{}\">\nReferences are relative to {}.\n\n# {name}\n</skill>\n\nreview the diff",
        skill_md.display(),
        skill_md
            .parent()
            .map_or_else(String::new, |parent| parent.display().to_string()),
    )
}

fn loads(report: &ActivityReport) -> Vec<(&str, ActivityConfidence, ActivityDetectionMethod)> {
    let mut loads = events(report);
    loads.sort_by_key(|(key, _, method)| (*key, format!("{method:?}")));
    loads
}

#[test]
fn the_header_starts_one_session_at_its_timestamp() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    write_jsonl(
        &root,
        SESSION,
        &[header(), entry("a1", None, 1, &user_text("hello"))],
    )?;

    let report = observe(FORMAT, &root, &[], None)?;

    assert_eq!(report.sessions.len(), 1);
    assert_eq!(report.sessions[0].relative_path, SESSION);
    assert_eq!(report.sessions[0].started_at_ms, STARTED_MS);
    assert!(report.events.is_empty());
    assert!(report.offers.is_empty(), "Pi records no offered Skills");
    Ok(())
}

#[test]
fn a_skill_command_block_is_a_confirmed_load_and_a_typed_command_is_not() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    let review = temporary.path().join("home/.pi/agent/skills/review");
    let other = temporary.path().join("home/.agents/skills/other");
    write_jsonl(
        &root,
        SESSION,
        &[
            header(),
            entry(
                "a1",
                None,
                1,
                &user_text(&skill_block("review", &review.join("SKILL.md"))),
            ),
            // Typed later in a message, `/skill:` is not expanded, so it is no evidence.
            entry(
                "a2",
                Some("a1"),
                2,
                &user_text("now apply /skill:other please"),
            ),
            // A plain string content with the block is a load too.
            entry(
                "a3",
                Some("a2"),
                3,
                &json!({"role": "user", "content": skill_block("other", &other.join("SKILL.md"))}),
            ),
        ],
    )?;
    let resources = [
        ActivityResource::skill_dir("review", &review),
        ActivityResource::skill_dir("other", &other),
    ];

    let report = observe(FORMAT, &root, &resources, None)?;

    assert_eq!(
        loads(&report),
        [
            (
                "other",
                ActivityConfidence::Confirmed,
                ActivityDetectionMethod::PiSkillBlock
            ),
            (
                "review",
                ActivityConfidence::Confirmed,
                ActivityDetectionMethod::PiSkillBlock
            ),
        ]
    );
    let review_load = report
        .events
        .iter()
        .find(|event| event.resource_key == "review")
        .ok_or_else(|| HarnessError::InvalidRoot(root.clone()))?;
    assert_eq!(review_load.observed_at_ms, STARTED_MS + 60_000);
    Ok(())
}

#[test]
fn read_and_bash_tool_calls_naming_a_registered_path_are_inferred() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    let effect = temporary.path().join("home/.pi/agent/skills/effect");
    let prompt = temporary.path().join("home/.pi/agent/prompts/ship.md");
    let unregistered = temporary
        .path()
        .join("home/.pi/agent/skills/unknown/SKILL.md");
    write_jsonl(
        &root,
        SESSION,
        &[
            header(),
            entry(
                "b1",
                None,
                1,
                &tool_call("call_1", "read", &json!({"path": effect.join("SKILL.md")})),
            ),
            entry(
                "b2",
                Some("b1"),
                2,
                &tool_call(
                    "call_2",
                    "bash",
                    &json!({"command": format!("cat '{}' | head", prompt.display())}),
                ),
            ),
            entry(
                "b3",
                Some("b2"),
                3,
                &tool_call("call_3", "read", &json!({"path": unregistered})),
            ),
            // Editing a skill file is not a load.
            entry(
                "b4",
                Some("b3"),
                4,
                &tool_call(
                    "call_4",
                    "edit",
                    &json!({"path": effect.join("SKILL.md"), "oldText": "a", "newText": "b"}),
                ),
            ),
        ],
    )?;
    let resources = [
        ActivityResource::skill_dir("effect", &effect),
        ActivityResource::paths("ship", [&prompt]),
    ];

    let report = observe(FORMAT, &root, &resources, None)?;

    assert_eq!(
        loads(&report),
        [
            (
                "effect",
                ActivityConfidence::Inferred,
                ActivityDetectionMethod::PiReadToolPath
            ),
            (
                "ship",
                ActivityConfidence::Inferred,
                ActivityDetectionMethod::PiBashInputPath
            ),
        ]
    );
    Ok(())
}

#[test]
fn a_version_one_session_without_entry_ids_still_reports_loads() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    let effect = temporary.path().join("home/.pi/agent/skills/effect");
    let read = || {
        json!({
            "type": "message",
            "timestamp": "2026-11-20T10:05:00.000Z",
            "message": tool_call("call_1", "read", &json!({"path": effect.join("SKILL.md")}))
        })
    };
    write_jsonl(
        &root,
        SESSION,
        &[
            json!({"type": "session", "id": "legacy", "timestamp": STARTED, "cwd": "/x"}),
            read(),
            read(),
        ],
    )?;

    let report = observe(
        FORMAT,
        &root,
        &[ActivityResource::skill_dir("effect", &effect)],
        None,
    )?;

    assert_eq!(report.sessions.len(), 1);
    assert_eq!(report.events.len(), 2, "two entries, two loads");
    Ok(())
}

#[test]
fn a_large_image_line_is_skipped_without_losing_later_evidence() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    let effect = temporary.path().join("home/.pi/agent/skills/effect");
    let image = json!({
        "role": "user",
        "content": [
            {"type": "text", "text": "what is this"},
            {"type": "image", "mimeType": "image/png", "data": "A".repeat(2 * 1024 * 1024)}
        ]
    });
    write_jsonl(
        &root,
        SESSION,
        &[
            header(),
            entry("d1", None, 1, &image),
            entry(
                "d2",
                Some("d1"),
                2,
                &tool_call("call_1", "read", &json!({"path": effect.join("SKILL.md")})),
            ),
        ],
    )?;

    let report = observe(
        FORMAT,
        &root,
        &[ActivityResource::skill_dir("effect", &effect)],
        None,
    )?;

    assert_eq!(report.events.len(), 1);
    assert!(!report.truncated);
    Ok(())
}
