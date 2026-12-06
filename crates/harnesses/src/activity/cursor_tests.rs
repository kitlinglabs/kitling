use super::format_contract_tests::FormatContract;
use super::test_support::{io, observe, temporary, write_jsonl};
use super::*;
use crate::error::Result;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

const SESSION: &str = "Users-me-project/agent-transcripts/1afe4642/1afe4642.jsonl";
const SUBAGENT: &str = "Users-me-project/agent-transcripts/1afe4642/subagents/0b2c.jsonl";
const FORMAT: TranscriptFormat = TranscriptFormat::CursorAgentTranscripts;

pub(super) const CONTRACT: FormatContract = FormatContract {
    format: FORMAT,
    session: SESSION,
    opening: || user("hi"),
    // The same read each time: only its place in the file tells two loads apart.
    load: |_, skill_file| tool_use("Read", &json!({"path": skill_file})),
    strays: &[
        "Users-me-project/stray.jsonl",
        "Users-me-project/terminals/1.jsonl",
        "Users-me-project/agent-transcripts/loose.jsonl",
        "Users-me-project/agent-transcripts/1afe4642/notes.txt",
    ],
    ignored_changes: &[
        "Users-me-project/stray.jsonl",
        "Users-me-project/terminals/1.jsonl",
        "Users-me-project/agent-transcripts/loose.jsonl",
        "Users-me-project/agent-transcripts/1afe4642/notes.txt",
    ],
    dated_by_file: true,
};

fn user(text: &str) -> Value {
    json!({"role": "user", "message": {"content": [{"type": "text", "text": text}]}})
}

fn tool_use(name: &str, input: &Value) -> Value {
    json!({
        "role": "assistant",
        "message": {"content": [
            {"type": "text", "text": "reading the skill"},
            {"type": "tool_use", "name": name, "input": input}
        ]}
    })
}

fn file_date_ms(path: &Path) -> Result<i64> {
    let metadata = fs::metadata(path).map_err(io(path))?;
    let time = metadata
        .created()
        .or_else(|_| metadata.modified())
        .map_err(io(path))?;
    let since_epoch = time
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| io(path)(std::io::Error::other(error)))?;
    i64::try_from(since_epoch.as_millis()).map_err(|error| io(path)(std::io::Error::other(error)))
}

#[test]
fn a_read_of_a_skill_file_is_an_inferred_load_dated_by_the_transcript() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("projects");
    let directory = temporary.path().join("home/.claude/skills/effect");
    let other = temporary.path().join("home/.cursor/skills/other");
    write_jsonl(
        &root,
        SESSION,
        &[
            user("use effect please"),
            tool_use(
                "Read",
                &json!({"path": directory.join("SKILL.md"), "limit": 200}),
            ),
            tool_use("ReadFile", &json!({"path": other.join("SKILL.md")})),
            // Searching a skill's folder is not reading it.
            tool_use("Grep", &json!({"path": directory, "pattern": "x"})),
            json!({"type": "turn_ended"}),
        ],
    )?;
    let resources = [
        ActivityResource::skill_dir("effect", &directory),
        ActivityResource::skill_dir("other", &other),
    ];

    let report = observe(FORMAT, &root, &resources, None)?;

    let date = file_date_ms(&root.join(SESSION))?;
    let loads = report
        .events
        .iter()
        .map(|event| {
            (
                event.resource_key.as_str(),
                event.observed_at_ms,
                event.confidence,
                event.detection_method,
            )
        })
        .collect::<Vec<_>>();
    let mut expected = vec![
        (
            "effect",
            date,
            ActivityConfidence::Inferred,
            ActivityDetectionMethod::CursorReadToolPath,
        ),
        (
            "other",
            date,
            ActivityConfidence::Inferred,
            ActivityDetectionMethod::CursorReadToolPath,
        ),
    ];
    let mut loads_sorted = loads.clone();
    loads_sorted.sort_by_key(|load| load.0);
    expected.sort_by_key(|load| load.0);
    assert_eq!(loads_sorted, expected);
    assert_eq!(
        report.sessions,
        vec![ActivitySession {
            relative_path: SESSION.to_owned(),
            started_at_ms: date,
        }]
    );
    // Cursor records no list of what it offered: availability is inferred by the engine.
    assert!(report.offers.is_empty());
    assert!(report.cycle_complete());
    Ok(())
}

#[test]
fn subagent_reads_count_as_loads_but_not_as_sessions() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("projects");
    let directory = temporary.path().join("home/.cursor/skills/review");
    write_jsonl(
        &root,
        SUBAGENT,
        &[tool_use(
            "Read",
            &json!({"path": directory.join("SKILL.md")}),
        )],
    )?;

    let report = observe(
        FORMAT,
        &root,
        &[ActivityResource::skill_dir("review", &directory)],
        None,
    )?;

    assert_eq!(report.events.len(), 1);
    assert_eq!(report.events[0].resource_key, "review");
    assert_eq!(
        report.events[0].detection_method,
        ActivityDetectionMethod::CursorReadToolPath
    );
    assert!(report.sessions.is_empty());
    Ok(())
}

#[test]
fn a_transcript_with_no_conversation_is_not_a_session() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("projects");
    write_jsonl(
        &root,
        SESSION,
        &[json!({"type": "error", "status": "failed", "error": "rate limited"})],
    )?;

    let report = observe(FORMAT, &root, &[], None)?;

    assert!(report.sessions.is_empty());
    Ok(())
}

#[test]
fn string_inputs_and_contents_are_skipped() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("projects");
    let directory = temporary.path().join("home/.cursor/skills/review");
    write_jsonl(
        &root,
        SESSION,
        &[
            json!({
                "role": "assistant",
                "message": {"content": [
                    {"type": "tool_use", "name": "Shell", "input": "ls"},
                    {"type": "tool_use", "name": "Read", "input": {"path": directory.join("SKILL.md")}}
                ]}
            }),
            json!({"role": "user", "message": {"content": "plain text"}}),
        ],
    )?;

    let report = observe(
        FORMAT,
        &root,
        &[ActivityResource::skill_dir("review", &directory)],
        None,
    )?;

    assert_eq!(report.events.len(), 1);
    assert_eq!(report.events[0].resource_key, "review");
    assert_eq!(
        report.events[0].detection_method,
        ActivityDetectionMethod::CursorReadToolPath,
        "the Read survives the string input beside it"
    );
    assert_eq!(report.sessions.len(), 1);
    Ok(())
}
