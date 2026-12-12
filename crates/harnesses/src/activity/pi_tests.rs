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

/// omp's first line: a title slot padded to exactly 256 bytes, with no `timestamp`.
fn omp_title() -> Value {
    let mut title = json!({"type": "title", "v": 1, "title": "", "updatedAt": STARTED, "pad": ""});
    let padding = 255 - title.to_string().len();
    title["pad"] = Value::String(" ".repeat(padding));
    title
}

fn omp_skill_prompt(id: &str, minute: u32, skill_md: &Path) -> Value {
    json!({
        "type": "custom_message",
        "customType": "skill-prompt",
        "content": "[IMPORTANT: User invoked the \"review\" skill; follow its instructions.]",
        "display": true,
        "details": {"name": "review", "path": skill_md, "lineCount": 3, "richText": []},
        "id": id,
        "parentId": null,
        "timestamp": format!("2026-11-20T10:{minute:02}:00.000Z"),
        "attribution": "user"
    })
}

fn omp_read_result(call_id: &str, resolved: &Path, is_error: bool) -> Value {
    json!({
        "role": "toolResult",
        "toolCallId": call_id,
        "toolName": "read",
        "content": [{"type": "text", "text": "---\nname: review\n---\n"}],
        "details": {"resolvedPath": resolved, "totalLines": 3, "displayContent": {"text": "…"}},
        "isError": is_error,
        "timestamp": 0
    })
}

/// omp writes Pi's sessions with a title slot first and a folder beside each session for its
/// subagents' sessions; `/skill:` is a `skill-prompt` custom message naming the SKILL.md.
#[test]
fn an_omp_session_counts_its_skill_prompts_but_not_its_subagents() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    let review = temporary.path().join("home/.omp/agent/skills/review");
    let session = [
        omp_title(),
        header(),
        omp_skill_prompt("e1", 1, &review.join("SKILL.md")),
    ];
    assert_eq!(session[0].to_string().len() + 1, 256);
    write_jsonl(&root, SESSION, &session)?;
    // A subagent's session, in the folder named after the parent's file.
    write_jsonl(
        &root,
        &format!("{}/Reviewer.jsonl", SESSION.trim_end_matches(".jsonl")),
        &[
            header(),
            omp_skill_prompt("f1", 2, &review.join("SKILL.md")),
        ],
    )?;

    let report = observe(
        FORMAT,
        &root,
        &[ActivityResource::skill_dir("review", &review)],
        None,
    )?;

    assert_eq!(report.sessions.len(), 1);
    assert_eq!(report.sessions[0].relative_path, SESSION);
    assert_eq!(report.sessions[0].started_at_ms, STARTED_MS);
    assert_eq!(
        loads(&report),
        [(
            "review",
            ActivityConfidence::Confirmed,
            ActivityDetectionMethod::OmpSkillPrompt
        )]
    );
    assert_eq!(report.events[0].observed_at_ms, STARTED_MS + 60_000);
    Ok(())
}

/// omp's `read` resolves `skill://name` and relative paths; its result names the file opened. A
/// call whose own path already matched and its result are one load; a failed read is none.
#[test]
fn an_omp_read_result_is_one_load_with_its_call() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    let review = temporary.path().join("home/.omp/agent/skills/review");
    let effect = temporary.path().join("home/.agents/skills/effect");
    let missing = temporary.path().join("home/.agents/skills/missing");
    write_jsonl(
        &root,
        SESSION,
        &[
            omp_title(),
            header(),
            entry(
                "g1",
                None,
                1,
                &tool_call("toolu_1", "read", &json!({"path": "skill://review"})),
            ),
            entry(
                "g2",
                Some("g1"),
                1,
                &omp_read_result("toolu_1", &review.join("SKILL.md"), false),
            ),
            entry(
                "g3",
                Some("g2"),
                2,
                &tool_call("toolu_2", "read", &json!({"path": effect.join("SKILL.md")})),
            ),
            entry(
                "g4",
                Some("g3"),
                2,
                &omp_read_result("toolu_2", &effect.join("SKILL.md"), false),
            ),
            entry(
                "g5",
                Some("g4"),
                3,
                &tool_call("toolu_3", "read", &json!({"path": "skill://missing"})),
            ),
            entry(
                "g6",
                Some("g5"),
                3,
                &omp_read_result("toolu_3", &missing.join("SKILL.md"), true),
            ),
        ],
    )?;
    let resources = [
        ActivityResource::skill_dir("review", &review),
        ActivityResource::skill_dir("effect", &effect),
        ActivityResource::skill_dir("missing", &missing),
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
                "review",
                ActivityConfidence::Inferred,
                ActivityDetectionMethod::PiReadToolPath
            ),
        ]
    );
    Ok(())
}
