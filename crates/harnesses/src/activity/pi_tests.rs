use super::*;
use crate::error::{HarnessError, Result};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

/// A Pi session: `<cwd folder>/<timestamp>_<id>.jsonl`.
const SESSION: &str =
    "--Users-me-project--/2026-11-20T10-00-00-000Z_019e5b5c-f198-7131-9ce9-da33467ca42c.jsonl";
const STARTED: &str = "2026-11-20T10:00:00.000Z";
const STARTED_MS: i64 = 1_795_168_800_000;

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> HarnessError + '_ {
    move |source| HarnessError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn temporary() -> Result<tempfile::TempDir> {
    tempfile::tempdir().map_err(io(Path::new("pi-activity-test")))
}

fn lines(records: &[Value]) -> String {
    let mut content = String::new();
    for record in records {
        content.push_str(&record.to_string());
        content.push('\n');
    }
    content
}

fn write_session(root: &Path, relative: &str, records: &[Value]) -> Result<()> {
    let path = root.join(relative);
    let parent = path
        .parent()
        .ok_or_else(|| HarnessError::InvalidRoot(path.clone()))?;
    fs::create_dir_all(parent).map_err(io(parent))?;
    fs::write(&path, lines(records)).map_err(io(&path))
}

fn observe(root: &Path, resources: &[ActivityResource]) -> Result<ActivityReport> {
    observe_activity_page(
        TranscriptFormat::PiSessions,
        root,
        resources,
        None,
        None,
        ActivityLimits::default(),
    )
}

fn resource(resource_key: &str, paths: &[&Path]) -> ActivityResource {
    ActivityResource {
        resource_key: resource_key.to_owned(),
        native_paths: paths.iter().map(|path| path.to_path_buf()).collect(),
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }
}

fn skill(resource_key: &str, directory: &Path) -> ActivityResource {
    resource(resource_key, &[directory, &directory.join("SKILL.md")])
}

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
    let mut loads = report
        .events
        .iter()
        .map(|event| {
            (
                event.resource_key.as_str(),
                event.confidence,
                event.detection_method,
            )
        })
        .collect::<Vec<_>>();
    loads.sort_by_key(|(key, _, method)| (*key, format!("{method:?}")));
    loads
}

#[test]
fn the_header_starts_one_session_at_its_timestamp() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    write_session(
        &root,
        SESSION,
        &[header(), entry("a1", None, 1, &user_text("hello"))],
    )?;

    let report = observe(&root, &[])?;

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
    write_session(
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
    let resources = [skill("review", &review), skill("other", &other)];

    let report = observe(&root, &resources)?;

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
    write_session(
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
    let resources = [skill("effect", &effect), resource("ship", &[&prompt])];

    let report = observe(&root, &resources)?;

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

/// Branches share one file: each entry, on whichever branch, is one load, and reading the
/// file again (or after more is appended) counts nothing twice.
#[test]
fn branched_entries_count_once_across_rescans_and_appends() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    let effect = temporary.path().join("home/.pi/agent/skills/effect");
    let read = |call: &str| tool_call(call, "read", &json!({"path": effect.join("SKILL.md")}));
    let first = [
        header(),
        entry("c1", None, 1, &user_text("go")),
        entry("c2", Some("c1"), 2, &read("call_a")),
    ];
    write_session(&root, SESSION, &first)?;
    let resources = [skill("effect", &effect)];
    let initial = observe(&root, &resources)?;
    assert_eq!(initial.events.len(), 1);

    // `/tree` back to c1 and a second branch, appended to the same file.
    let mut branched = first.to_vec();
    branched.push(entry("c3", Some("c1"), 3, &read("call_b")));
    write_session(&root, SESSION, &branched)?;
    let full = observe(&root, &resources)?;
    assert_eq!(full.events.len(), 2);

    let incremental = observe_activity_changes(
        TranscriptFormat::PiSessions,
        &root,
        &resources,
        None,
        &[PathBuf::from(SESSION)],
        &initial.file_cursors,
        ActivityLimits::default(),
    )?;
    assert_eq!(incremental.events.len(), 1);
    assert!(
        initial
            .events
            .iter()
            .all(|event| event.event_key != incremental.events[0].event_key)
    );
    assert!(
        incremental.sessions.is_empty(),
        "the session was counted already"
    );
    Ok(())
}

/// A version 1 file has no entry ids; its evidence and session still count.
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
    write_session(
        &root,
        SESSION,
        &[
            json!({"type": "session", "id": "legacy", "timestamp": STARTED, "cwd": "/x"}),
            read(),
            read(),
        ],
    )?;

    let report = observe(&root, &[skill("effect", &effect)])?;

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
    write_session(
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

    let report = observe(&root, &[skill("effect", &effect)])?;

    assert_eq!(report.events.len(), 1);
    assert!(!report.truncated);
    Ok(())
}

#[test]
fn only_session_files_one_folder_deep_are_read() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    let effect = temporary.path().join("home/.pi/agent/skills/effect");
    let records = [
        header(),
        entry(
            "e1",
            None,
            1,
            &tool_call("call_1", "read", &json!({"path": effect.join("SKILL.md")})),
        ),
    ];
    write_session(&root, SESSION, &records)?;
    write_session(&root, "stray.jsonl", &records)?;
    write_session(&root, "--a--/nested/deeper.jsonl", &records)?;
    let resources = [skill("effect", &effect)];

    let report = observe(&root, &resources)?;
    assert_eq!(report.sessions.len(), 1);
    assert_eq!(report.events.len(), 1);

    let changes = observe_activity_changes(
        TranscriptFormat::PiSessions,
        &root,
        &resources,
        None,
        &[
            PathBuf::from("stray.jsonl"),
            PathBuf::from("--a--/nested/deeper.jsonl"),
        ],
        &[],
        ActivityLimits::default(),
    )?;
    assert!(changes.events.is_empty());
    Ok(())
}

#[test]
fn loads_before_the_window_are_not_reported() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    let effect = temporary.path().join("home/.pi/agent/skills/effect");
    write_session(
        &root,
        SESSION,
        &[
            header(),
            entry(
                "f1",
                None,
                1,
                &tool_call("call_1", "read", &json!({"path": effect.join("SKILL.md")})),
            ),
            entry(
                "f2",
                Some("f1"),
                30,
                &tool_call("call_2", "read", &json!({"path": effect.join("SKILL.md")})),
            ),
        ],
    )?;

    let report = observe_activity_page(
        TranscriptFormat::PiSessions,
        &root,
        &[skill("effect", &effect)],
        Some(STARTED_MS + 10 * 60_000),
        None,
        ActivityLimits::default(),
    )?;

    assert_eq!(report.events.len(), 1);
    assert_eq!(report.events[0].observed_at_ms, STARTED_MS + 30 * 60_000);
    Ok(())
}

/// A Pi session's assistant messages name the model that wrote them.
#[test]
fn a_session_names_the_models_its_assistant_messages_ran_on() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    write_session(
        &root,
        SESSION,
        &[
            header(),
            entry("a1", None, 1, &user_text("secret prompt")),
            entry(
                "a2",
                Some("a1"),
                2,
                &tool_call("c1", "read", &json!({"path": "/tmp/secret.md"})),
            ),
        ],
    )?;

    let report = observe(&root, &[])?;

    assert_eq!(
        report
            .models
            .iter()
            .map(|model| (model.relative_path.as_str(), model.model.as_str()))
            .collect::<Vec<_>>(),
        [(SESSION, "gpt-5.5")]
    );
    assert!(!format!("{report:?}").contains("secret"), "{report:?}");
    Ok(())
}
