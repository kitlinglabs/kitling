use super::*;
use crate::error::{HarnessError, Result};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

/// A top-level Cursor agent transcript: `<project>/agent-transcripts/<id>/<id>.jsonl`.
const SESSION: &str = "Users-me-project/agent-transcripts/1afe4642/1afe4642.jsonl";
/// A subagent's transcript of the same session.
const SUBAGENT: &str = "Users-me-project/agent-transcripts/1afe4642/subagents/0b2c.jsonl";

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> HarnessError + '_ {
    move |source| HarnessError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn temporary() -> Result<tempfile::TempDir> {
    tempfile::tempdir().map_err(io(Path::new("cursor-activity-test")))
}

fn lines(records: &[Value]) -> String {
    let mut content = String::new();
    for record in records {
        content.push_str(&record.to_string());
        content.push('\n');
    }
    content
}

fn write_transcript(root: &Path, relative: &str, records: &[Value]) -> Result<()> {
    let path = root.join(relative);
    let parent = path
        .parent()
        .ok_or_else(|| HarnessError::InvalidRoot(path.clone()))?;
    fs::create_dir_all(parent).map_err(io(parent))?;
    fs::write(&path, lines(records)).map_err(io(&path))
}

fn observe(root: &Path, resources: &[ActivityResource]) -> Result<ActivityReport> {
    observe_activity_page(
        TranscriptFormat::CursorAgentTranscripts,
        root,
        resources,
        None,
        None,
        ActivityLimits::default(),
    )
}

fn skill(resource_key: &str, directory: &Path) -> ActivityResource {
    ActivityResource {
        resource_key: resource_key.to_owned(),
        native_paths: vec![directory.to_path_buf(), directory.join("SKILL.md")],
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }
}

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

/// The date Cursor transcripts are dated by: the file's creation time, else its modification.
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
    write_transcript(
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
    let resources = [skill("effect", &directory), skill("other", &other)];

    let report = observe(&root, &resources)?;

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
    write_transcript(
        &root,
        SUBAGENT,
        &[tool_use(
            "Read",
            &json!({"path": directory.join("SKILL.md")}),
        )],
    )?;

    let report = observe(&root, &[skill("review", &directory)])?;

    assert_eq!(report.events.len(), 1);
    assert!(report.sessions.is_empty());
    Ok(())
}

#[test]
fn only_agent_transcripts_are_read() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("projects");
    let directory = temporary.path().join("home/.cursor/skills/review");
    let read = [tool_use(
        "Read",
        &json!({"path": directory.join("SKILL.md")}),
    )];
    for relative in [
        "Users-me-project/stray.jsonl",
        "Users-me-project/terminals/1.jsonl",
        "Users-me-project/agent-transcripts/loose.jsonl",
        "Users-me-project/agent-transcripts/1afe4642/notes.txt",
    ] {
        write_transcript(&root, relative, &read)?;
    }

    let report = observe(&root, &[skill("review", &directory)])?;

    assert_eq!(report.files_scanned, 0);
    assert!(report.events.is_empty());
    assert!(report.sessions.is_empty());
    Ok(())
}

#[test]
fn a_transcript_with_no_conversation_is_not_a_session() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("projects");
    write_transcript(
        &root,
        SESSION,
        &[json!({"type": "error", "status": "failed", "error": "rate limited"})],
    )?;

    let report = observe(&root, &[])?;

    assert!(report.sessions.is_empty());
    Ok(())
}

#[test]
fn malformed_lines_and_string_inputs_are_skipped() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("projects");
    let directory = temporary.path().join("home/.cursor/skills/review");
    let path = root.join(SESSION);
    let parent = path
        .parent()
        .ok_or_else(|| HarnessError::InvalidRoot(path.clone()))?;
    fs::create_dir_all(parent).map_err(io(parent))?;
    let content = format!(
        "not json\n{}{}",
        lines(&[json!({
            "role": "assistant",
            "message": {"content": [
                {"type": "tool_use", "name": "Shell", "input": "ls"},
                {"type": "tool_use", "name": "Read", "input": {"path": directory.join("SKILL.md")}}
            ]}
        })]),
        lines(&[json!({"role": "user", "message": {"content": "plain text"}})])
    );
    fs::write(&path, content).map_err(io(&path))?;

    let report = observe(&root, &[skill("review", &directory)])?;

    assert_eq!(report.events.len(), 1);
    assert_eq!(report.sessions.len(), 1);
    Ok(())
}

#[test]
fn reading_a_transcript_again_reports_the_same_loads_and_an_appended_one_once() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("projects");
    let directory = temporary.path().join("home/.cursor/skills/review");
    let resources = [skill("review", &directory)];
    let read = tool_use("Read", &json!({"path": directory.join("SKILL.md")}));
    write_transcript(&root, SESSION, &[user("hi"), read.clone()])?;

    let first = observe(&root, &resources)?;
    let again = observe(&root, &resources)?;
    assert_eq!(first.events, again.events);

    // Cursor writes the same read twice in a later turn: a second load, under its own key.
    let path = root.join(SESSION);
    let mut content = fs::read_to_string(&path).map_err(io(&path))?;
    content.push_str(&lines(&[read]));
    fs::write(&path, content).map_err(io(&path))?;
    let appended = observe_activity_changes(
        TranscriptFormat::CursorAgentTranscripts,
        &root,
        &resources,
        None,
        &[PathBuf::from(SESSION)],
        &first.file_cursors,
        ActivityLimits::default(),
    )?;

    assert_eq!(appended.events.len(), 1);
    assert_ne!(appended.events[0].event_key, first.events[0].event_key);
    assert!(
        appended.sessions.is_empty(),
        "an appended transcript is not a new session"
    );
    Ok(())
}

#[test]
fn changed_paths_outside_agent_transcripts_are_ignored() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("projects");
    let directory = temporary.path().join("home/.cursor/skills/review");
    let stray = "Users-me-project/terminals/1.jsonl";
    write_transcript(
        &root,
        stray,
        &[tool_use(
            "Read",
            &json!({"path": directory.join("SKILL.md")}),
        )],
    )?;

    let report = observe_activity_changes(
        TranscriptFormat::CursorAgentTranscripts,
        &root,
        &[skill("review", &directory)],
        None,
        &[PathBuf::from(stray)],
        &[],
        ActivityLimits::default(),
    )?;

    assert_eq!(report.files_scanned, 0);
    assert!(report.events.is_empty());
    Ok(())
}

#[test]
fn transcripts_last_modified_before_the_history_start_are_skipped() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("projects");
    write_transcript(&root, SESSION, &[user("hi")])?;
    let modified = file_date_ms(&root.join(SESSION))?;

    let report = observe_activity_page(
        TranscriptFormat::CursorAgentTranscripts,
        &root,
        &[],
        Some(modified + 60_000),
        None,
        ActivityLimits::default(),
    )?;

    assert_eq!(report.files_scanned, 0);
    Ok(())
}
