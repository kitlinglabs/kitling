use super::*;
use crate::error::{HarnessError, Result};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const SESSION: &str = "-Users-me-project/5b19752c.jsonl";

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> HarnessError + '_ {
    move |source| HarnessError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn temporary() -> Result<tempfile::TempDir> {
    tempfile::tempdir().map_err(io(Path::new("claude-activity-test")))
}

fn write_session(root: &Path, relative: &str, records: &[Value]) -> Result<()> {
    let path = root.join(relative);
    let parent = path
        .parent()
        .ok_or_else(|| HarnessError::InvalidRoot(path.clone()))?;
    fs::create_dir_all(parent).map_err(io(parent))?;
    let mut content = String::new();
    for record in records {
        content.push_str(&record.to_string());
        content.push('\n');
    }
    fs::write(&path, content).map_err(io(&path))
}

fn observe(
    root: &Path,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
) -> Result<ActivityReport> {
    observe_activity_page(
        TranscriptFormat::ClaudeCodeProjects,
        root,
        resources,
        since_ms,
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

fn agent(resource_key: &str, name: &str) -> ActivityResource {
    ActivityResource {
        resource_key: resource_key.to_owned(),
        native_paths: Vec::new(),
        agent_names: vec![name.to_owned()],
        skill_names: Vec::new(),
    }
}

fn skill_load(uuid: &str, timestamp: &str, directory: &Path, is_meta: bool) -> Value {
    json!({
        "type": "user",
        "uuid": uuid,
        "timestamp": timestamp,
        "isMeta": is_meta,
        "message": {
            "role": "user",
            "content": [{
                "type": "text",
                "text": format!(
                    "Base directory for this skill: {}\n\n# Skill\n\nsecret body",
                    directory.display()
                )
            }]
        }
    })
}

fn tool_use(uuid: &str, timestamp: &str, id: &str, name: &str, input: &Value) -> Value {
    json!({
        "type": "assistant",
        "uuid": uuid,
        "timestamp": timestamp,
        "message": {
            "role": "assistant",
            "content": [
                {"type": "text", "text": "thinking out loud"},
                {"type": "tool_use", "id": id, "name": name, "input": input}
            ]
        }
    })
}

fn methods(report: &ActivityReport) -> Vec<(&str, ActivityConfidence, ActivityDetectionMethod)> {
    report
        .events
        .iter()
        .map(|event| {
            (
                event.resource_key.as_str(),
                event.confidence,
                event.detection_method,
            )
        })
        .collect()
}

#[test]
fn confirms_skill_loads_from_meta_base_directory_records() -> Result<()> {
    let temporary = temporary()?;
    let directory = temporary.path().join("home/.claude/skills/gpui");
    let other = temporary.path().join("home/.claude/skills/gpui-component");
    let string_content = json!({
        "type": "user",
        "uuid": "u-2",
        "timestamp": "2026-09-28T10:00:01Z",
        "isMeta": true,
        "message": {"role": "user", "content": format!(
            "Base directory for this skill: {}\n\nbody",
            other.display()
        )}
    });
    write_session(
        temporary.path(),
        SESSION,
        &[
            skill_load("u-1", "2026-09-28T10:00:00Z", &directory, true),
            string_content,
            // A user quoting the marker is not a skill load.
            skill_load("u-3", "2026-09-28T10:00:02Z", &directory, false),
        ],
    )?;
    let report = observe(
        temporary.path(),
        &[skill("gpui", &directory), skill("gpui-component", &other)],
        None,
    )?;
    assert_eq!(
        methods(&report),
        vec![
            (
                "gpui",
                ActivityConfidence::Confirmed,
                ActivityDetectionMethod::ClaudeSkillBaseDirectory
            ),
            (
                "gpui-component",
                ActivityConfidence::Confirmed,
                ActivityDetectionMethod::ClaudeSkillBaseDirectory
            ),
        ]
    );
    assert!(report.cycle_complete());
    Ok(())
}

#[test]
fn confirms_instruction_files_from_session_attachments() -> Result<()> {
    let temporary = temporary()?;
    let claude_md = temporary.path().join("home/.claude/CLAUDE.md");
    write_session(
        temporary.path(),
        SESSION,
        &[json!({
            "type": "attachment",
            "uuid": "a-1",
            "timestamp": "2026-09-28T10:00:00Z",
            "attachment": {
                "type": "instructions",
                "files": [
                    {"path": claude_md, "type": "User", "content": "# private"},
                    {"path": "/unregistered/CLAUDE.md", "type": "Project", "content": ""}
                ]
            }
        })],
    )?;
    let report = observe(
        temporary.path(),
        &[ActivityResource {
            resource_key: "instructions".to_owned(),
            native_paths: vec![claude_md],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        None,
    )?;
    assert_eq!(
        methods(&report),
        vec![(
            "instructions",
            ActivityConfidence::Confirmed,
            ActivityDetectionMethod::ClaudeInstructionsAttachment
        )]
    );
    Ok(())
}

#[test]
fn confirms_agents_by_unambiguous_subagent_type() -> Result<()> {
    let temporary = temporary()?;
    write_session(
        temporary.path(),
        SESSION,
        &[
            tool_use(
                "m-1",
                "2026-09-28T10:00:00Z",
                "toolu_1",
                "Agent",
                &json!({"subagent_type": "reviewer", "prompt": "private prompt"}),
            ),
            tool_use(
                "m-2",
                "2026-09-28T10:00:01Z",
                "toolu_2",
                "Task",
                &json!({"subagent_type": "duplicate"}),
            ),
            tool_use(
                "m-3",
                "2026-09-28T10:00:02Z",
                "toolu_3",
                "Agent",
                &json!({"subagent_type": "general-purpose"}),
            ),
        ],
    )?;
    let report = observe(
        temporary.path(),
        &[
            agent("reviewer", "reviewer"),
            agent("duplicate-user", "duplicate"),
            agent("duplicate-project", "duplicate"),
        ],
        None,
    )?;
    assert_eq!(
        methods(&report),
        vec![(
            "reviewer",
            ActivityConfidence::Confirmed,
            ActivityDetectionMethod::ClaudeAgentSubagentType
        )]
    );
    Ok(())
}

#[test]
fn infers_resources_from_exact_bash_command_paths() -> Result<()> {
    let temporary = temporary()?;
    let directory = temporary.path().join("home/.claude/skills/router");
    write_session(
        temporary.path(),
        SESSION,
        &[
            tool_use(
                "m-1",
                "2026-09-28T10:00:00Z",
                "toolu_1",
                "Bash",
                &json!({"command": format!("cat {}/SKILL.md", directory.display())}),
            ),
            tool_use(
                "m-2",
                "2026-09-28T10:00:01Z",
                "toolu_2",
                "Bash",
                &json!({"command": format!("cat {}-old/SKILL.md", directory.display())}),
            ),
        ],
    )?;
    let report = observe(temporary.path(), &[skill("router", &directory)], None)?;
    assert_eq!(
        methods(&report),
        vec![(
            "router",
            ActivityConfidence::Inferred,
            ActivityDetectionMethod::ClaudeBashInputPath
        )]
    );
    Ok(())
}

#[test]
fn scans_subagent_transcripts_and_skips_other_files() -> Result<()> {
    let temporary = temporary()?;
    let directory = temporary.path().join("home/.claude/skills/router");
    let load = [skill_load("u-1", "2026-09-28T10:00:00Z", &directory, true)];
    write_session(
        temporary.path(),
        "-Users-me-project/5b19752c/subagents/agent-a1.jsonl",
        &load,
    )?;
    write_session(
        temporary.path(),
        "-Users-me-project/5b19752c/subagents/agent-a1.meta.json",
        &load,
    )?;
    write_session(
        temporary.path(),
        "-Users-me-project/5b19752c/tool-results/output.jsonl",
        &load,
    )?;
    write_session(temporary.path(), "stray.jsonl", &load)?;
    let report = observe(temporary.path(), &[skill("router", &directory)], None)?;
    assert_eq!(report.files_scanned, 1);
    assert_eq!(report.events.len(), 1);
    Ok(())
}

#[test]
fn skips_transcripts_last_modified_before_the_history_start() -> Result<()> {
    let temporary = temporary()?;
    let directory = temporary.path().join("home/.claude/skills/router");
    let load = [skill_load("u-1", "2026-09-28T10:00:00Z", &directory, true)];
    write_session(temporary.path(), "-Users-me-old/old.jsonl", &load)?;
    write_session(temporary.path(), "-Users-me-new/new.jsonl", &load)?;
    let old = temporary.path().join("-Users-me-old/old.jsonl");
    fs::File::options()
        .write(true)
        .open(&old)
        .and_then(|file| {
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000))
        })
        .map_err(io(&old))?;
    let since_ms = 1_000_000 + 1;
    let report = observe(
        temporary.path(),
        &[skill("router", &directory)],
        Some(since_ms),
    )?;
    assert_eq!(report.files_scanned, 1);
    assert_eq!(
        report.file_cursors[0].relative_path,
        "-Users-me-new/new.jsonl"
    );
    Ok(())
}

#[test]
fn incremental_scans_read_only_appended_records() -> Result<()> {
    let temporary = temporary()?;
    let directory = temporary.path().join("home/.claude/skills/router");
    let resources = [skill("router", &directory)];
    write_session(
        temporary.path(),
        SESSION,
        &[skill_load("u-1", "2026-09-28T10:00:00Z", &directory, true)],
    )?;
    let changed = [PathBuf::from(SESSION)];
    let first = observe_activity_changes(
        TranscriptFormat::ClaudeCodeProjects,
        temporary.path(),
        &resources,
        None,
        &changed,
        &[],
        ActivityLimits::default(),
    )?;
    assert_eq!(first.events.len(), 1);
    let path = temporary.path().join(SESSION);
    let length = fs::metadata(&path).map_err(io(&path))?.len();
    assert_eq!(first.file_cursors[0].offset, length);

    let appended = skill_load("u-2", "2026-09-28T10:05:00Z", &directory, true);
    let mut content = fs::read(&path).map_err(io(&path))?;
    content.extend(format!("{appended}\n").bytes());
    fs::write(&path, content).map_err(io(&path))?;
    let second = observe_activity_changes(
        TranscriptFormat::ClaudeCodeProjects,
        temporary.path(),
        &resources,
        None,
        &changed,
        &first.file_cursors,
        ActivityLimits::default(),
    )?;
    assert_eq!(second.events.len(), 1);
    assert_ne!(second.events[0].event_key, first.events[0].event_key);
    assert!(second.bytes_scanned < length * 2);
    Ok(())
}

#[test]
fn ignores_records_before_since_and_malformed_lines() -> Result<()> {
    let temporary = temporary()?;
    let directory = temporary.path().join("home/.claude/skills/router");
    let path = temporary.path().join(SESSION);
    write_session(
        temporary.path(),
        SESSION,
        &[
            skill_load("u-1", "2020-01-01T00:00:00Z", &directory, true),
            json!({"type": "user", "isMeta": true, "message": "no uuid or timestamp"}),
            skill_load("u-2", "2026-09-28T10:00:00Z", &directory, true),
        ],
    )?;
    let mut content = b"{not json\n".to_vec();
    content.extend(fs::read(&path).map_err(io(&path))?);
    fs::write(&path, content).map_err(io(&path))?;
    let since = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .map_err(|_| HarnessError::InvalidRoot(path.clone()))?
        .timestamp_millis();
    let report = observe(
        temporary.path(),
        &[skill("router", &directory)],
        Some(since),
    )?;
    assert_eq!(report.events.len(), 1);
    Ok(())
}

#[test]
fn pages_through_a_session_and_its_subagent_transcripts() -> Result<()> {
    let temporary = temporary()?;
    let directory = temporary.path().join("home/.claude/skills/router");
    for (index, relative) in [
        "-Users-me-project/5b19752c.jsonl",
        "-Users-me-project/5b19752c/subagents/agent-a1.jsonl",
        "-Users-me-project/5b19752c/subagents/agent-a2.jsonl",
    ]
    .iter()
    .enumerate()
    {
        write_session(
            temporary.path(),
            relative,
            &[skill_load(
                &format!("u-{index}"),
                "2026-09-28T10:00:00Z",
                &directory,
                true,
            )],
        )?;
    }
    let resources = [skill("router", &directory)];
    let limits = ActivityLimits {
        max_files: 1,
        ..ActivityLimits::default()
    };
    let mut continuation = None;
    let mut events = 0;
    for _ in 0..4 {
        let report = observe_activity_page(
            TranscriptFormat::ClaudeCodeProjects,
            temporary.path(),
            &resources,
            None,
            continuation.as_ref(),
            limits,
        )?;
        events += report.events.len();
        continuation = report.continuation;
        if continuation.is_none() {
            break;
        }
    }
    assert!(continuation.is_none());
    assert_eq!(events, 3);
    Ok(())
}

#[test]
fn subagent_instruction_loads_are_ignored_but_their_skill_loads_count() -> Result<()> {
    let temporary = temporary()?;
    let claude_md = temporary.path().join("home/.claude/CLAUDE.md");
    let directory = temporary.path().join("home/.claude/skills/router");
    let instructions = |uuid: &str| {
        json!({
            "type": "attachment",
            "uuid": uuid,
            "timestamp": "2026-09-28T10:00:00Z",
            "attachment": {"type": "instructions", "files": [{"path": claude_md}]}
        })
    };
    write_session(temporary.path(), SESSION, &[instructions("a-session")])?;
    write_session(
        temporary.path(),
        "-Users-me-project/5b19752c/subagents/agent-a1.jsonl",
        &[
            instructions("a-subagent"),
            skill_load("u-subagent", "2026-09-28T10:00:01Z", &directory, true),
        ],
    )?;
    let report = observe(
        temporary.path(),
        &[
            ActivityResource {
                resource_key: "instructions".to_owned(),
                native_paths: vec![claude_md.clone()],
                agent_names: Vec::new(),
                skill_names: Vec::new(),
            },
            skill("router", &directory),
        ],
        None,
    )?;
    assert_eq!(
        methods(&report),
        vec![
            (
                "instructions",
                ActivityConfidence::Confirmed,
                ActivityDetectionMethod::ClaudeInstructionsAttachment
            ),
            (
                "router",
                ActivityConfidence::Confirmed,
                ActivityDetectionMethod::ClaudeSkillBaseDirectory
            ),
        ]
    );
    Ok(())
}

fn plain_user(uuid: &str, timestamp: &str) -> Value {
    json!({
        "type": "user",
        "uuid": uuid,
        "timestamp": timestamp,
        "message": {"role": "user", "content": "a prompt that loads nothing"}
    })
}

fn millis(timestamp: &str) -> Result<i64> {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .map(|value| value.timestamp_millis())
        .map_err(|_| HarnessError::InvalidRoot(PathBuf::from(timestamp)))
}

#[test]
fn counts_a_session_without_resources_but_never_a_subagent_transcript() -> Result<()> {
    let temporary = temporary()?;
    write_session(
        temporary.path(),
        SESSION,
        &[
            // An untimed record does not start the session; the first timed one does.
            json!({"type": "summary", "summary": "untimed"}),
            plain_user("u-1", "2026-09-28T10:00:00Z"),
            plain_user("u-2", "2026-09-28T10:01:00Z"),
        ],
    )?;
    write_session(
        temporary.path(),
        "-Users-me-project/5b19752c/subagents/agent-1.jsonl",
        &[plain_user("s-1", "2026-09-28T10:00:30Z")],
    )?;
    let report = observe(temporary.path(), &[], None)?;
    assert!(report.events.is_empty());
    assert_eq!(
        report.sessions,
        [ActivitySession {
            relative_path: SESSION.to_owned(),
            started_at_ms: millis("2026-09-28T10:00:00Z")?,
        }]
    );
    Ok(())
}

#[test]
fn rescanning_an_appended_session_does_not_report_it_again() -> Result<()> {
    let temporary = temporary()?;
    write_session(
        temporary.path(),
        SESSION,
        &[plain_user("u-1", "2026-09-28T10:00:00Z")],
    )?;
    let changed_paths = [PathBuf::from(SESSION)];
    let changes = |cursors: &[ActivityFileCursor]| {
        observe_activity_changes(
            TranscriptFormat::ClaudeCodeProjects,
            temporary.path(),
            &[],
            None,
            &changed_paths,
            cursors,
            ActivityLimits::default(),
        )
    };
    let first = changes(&[])?;
    assert_eq!(first.sessions.len(), 1);

    let path = temporary.path().join(SESSION);
    let mut content = fs::read(&path).map_err(io(&path))?;
    content.extend(format!("{}\n", plain_user("u-2", "2026-09-28T10:05:00Z")).bytes());
    fs::write(&path, &content).map_err(io(&path))?;
    let second = changes(&first.file_cursors)?;
    assert_eq!(second.files_scanned, 1);
    assert!(second.sessions.is_empty());

    // A replaced file (new inode) is read again from its first byte and reports the same
    // transcript path, which storage keys idempotently.
    fs::remove_file(&path).map_err(io(&path))?;
    fs::write(&path, &content).map_err(io(&path))?;
    let replaced = changes(&second.file_cursors)?;
    if replaced.file_cursors[0].inode != second.file_cursors[0].inode {
        assert_eq!(replaced.sessions, first.sessions);
    }
    Ok(())
}

#[test]
fn a_session_whose_first_record_is_unread_is_reported_on_a_later_scan() -> Result<()> {
    let temporary = temporary()?;
    write_session(
        temporary.path(),
        SESSION,
        &[json!({"type": "summary", "summary": "untimed"})],
    )?;
    let changed_paths = [PathBuf::from(SESSION)];
    let changes = |cursors: &[ActivityFileCursor]| {
        observe_activity_changes(
            TranscriptFormat::ClaudeCodeProjects,
            temporary.path(),
            &[],
            None,
            &changed_paths,
            cursors,
            ActivityLimits::default(),
        )
    };
    let first = changes(&[])?;
    assert!(first.sessions.is_empty());
    // Until the start is read, the file resumes from its first byte.
    assert_eq!(first.file_cursors[0].offset, 0);

    let path = temporary.path().join(SESSION);
    let mut content = fs::read(&path).map_err(io(&path))?;
    content.extend(format!("{}\n", plain_user("u-1", "2026-09-28T10:00:00Z")).bytes());
    fs::write(&path, content).map_err(io(&path))?;
    let second = changes(&first.file_cursors)?;
    assert_eq!(second.sessions.len(), 1);
    assert_eq!(
        second.sessions[0].started_at_ms,
        millis("2026-09-28T10:00:00Z")?
    );
    Ok(())
}

fn named_skill(resource_key: &str, name: &str) -> ActivityResource {
    ActivityResource {
        resource_key: resource_key.to_owned(),
        skill_names: vec![name.to_owned()],
        ..ActivityResource::default()
    }
}

fn skill_listing(uuid: &str, timestamp: &str, names: &[&str], is_initial: bool) -> Value {
    json!({
        "type": "attachment",
        "uuid": uuid,
        "timestamp": timestamp,
        "attachment": {
            "type": "skill_listing",
            "content": "- review: Reviews code",
            "skillCount": names.len(),
            "isInitial": is_initial,
            "names": names,
            "digests": names.iter().map(|_| "0123456789abcdef").collect::<Vec<_>>()
        }
    })
}

/// Each session lists the Skills it offered; a name resolves to the one Resource with that
/// name, with or without a plugin prefix, and every listing in the session counts once.
#[test]
fn a_session_offers_the_skills_its_listings_name() -> Result<()> {
    let temporary = temporary()?;
    write_session(
        temporary.path(),
        SESSION,
        &[
            skill_listing(
                "listing-1",
                "2026-11-20T10:00:00Z",
                &["review", "kitling:docs", "someone-elses", "dup"],
                true,
            ),
            skill_listing(
                "listing-2",
                "2026-11-20T11:00:00Z",
                &["late", "review"],
                false,
            ),
        ],
    )?;
    // A subagent's transcript repeats the listing; it is not a session of its own.
    write_session(
        temporary.path(),
        "-Users-me-project/5b19752c/subagents/agent-1.jsonl",
        &[skill_listing(
            "listing-3",
            "2026-11-20T10:30:00Z",
            &["only-in-subagent"],
            true,
        )],
    )?;
    let report = observe(
        temporary.path(),
        &[
            named_skill("review-id", "review"),
            named_skill("docs-id", "docs"),
            named_skill("late-id", "late"),
            named_skill("subagent-id", "only-in-subagent"),
            // Two Resources with one name: neither counts as offered.
            named_skill("dup-a", "dup"),
            named_skill("dup-b", "dup"),
        ],
        None,
    )?;
    assert_eq!(
        report
            .offers
            .iter()
            .map(|offer| (offer.relative_path.as_str(), offer.resource_key.as_str()))
            .collect::<Vec<_>>(),
        [
            (SESSION, "docs-id"),
            (SESSION, "late-id"),
            (SESSION, "review-id"),
        ]
    );
    assert!(
        report.events.is_empty(),
        "offering a Skill is not loading it"
    );
    Ok(())
}

fn skill_call(uuid: &str, timestamp: &str, id: &str, skill: &str) -> Value {
    tool_use(uuid, timestamp, id, "Skill", &json!({ "skill": skill }))
}

/// The meta record Claude Code writes after a `Skill` call, naming the call it answers.
fn tool_skill_load(uuid: &str, timestamp: &str, tool_use_id: &str, directory: &Path) -> Value {
    let mut record = skill_load(uuid, timestamp, directory, true);
    record["sourceToolUseID"] = json!(tool_use_id);
    record
}

fn event_keys(report: &ActivityReport) -> BTreeSet<&str> {
    report
        .events
        .iter()
        .map(|event| event.event_key.as_str())
        .collect()
}

#[test]
fn each_skill_tool_call_is_one_confirmed_load() -> Result<()> {
    let temporary = temporary()?;
    write_session(
        temporary.path(),
        SESSION,
        &[
            skill_call("a-1", "2026-11-20T10:00:00Z", "toolu_1", "review"),
            skill_call("a-2", "2026-11-20T10:05:00Z", "toolu_2", "review"),
        ],
    )?;
    let report = observe(
        temporary.path(),
        &[named_skill("review-id", "review")],
        None,
    )?;
    assert_eq!(
        methods(&report),
        vec![
            (
                "review-id",
                ActivityConfidence::Confirmed,
                ActivityDetectionMethod::ClaudeSkillTool
            );
            2
        ]
    );
    assert_eq!(event_keys(&report).len(), 2);
    Ok(())
}

#[test]
fn a_skill_call_and_its_base_directory_record_are_one_load() -> Result<()> {
    let temporary = temporary()?;
    let directory = temporary.path().join("home/.claude/skills/gpui");
    write_session(
        temporary.path(),
        SESSION,
        &[
            skill_call("a-1", "2026-11-20T10:00:00Z", "toolu_1", "gpui"),
            tool_skill_load("u-1", "2026-11-20T10:00:01Z", "toolu_1", &directory),
        ],
    )?;
    let mut resource = skill("gpui-id", &directory);
    resource.skill_names = vec!["gpui".to_owned()];
    let report = observe(temporary.path(), &[resource], None)?;
    assert_eq!(
        report.events.len(),
        1,
        "one load, one event: {:?}",
        report.events
    );
    Ok(())
}

#[test]
fn a_skill_loaded_from_a_plugin_cache_counts_by_name() -> Result<()> {
    let temporary = temporary()?;
    let library_copy = temporary
        .path()
        .join("home/.claude/skills/rust-best-practices");
    let plugin_copy = temporary
        .path()
        .join("home/.claude/plugins/cache/kitling/kitling/1.0.0/skills/rust-best-practices");
    write_session(
        temporary.path(),
        SESSION,
        &[
            skill_call(
                "a-1",
                "2026-11-20T10:00:00Z",
                "toolu_1",
                "kitling:rust-best-practices",
            ),
            tool_skill_load("u-1", "2026-11-20T10:00:01Z", "toolu_1", &plugin_copy),
        ],
    )?;
    let mut resource = skill("rust-id", &library_copy);
    resource.skill_names = vec!["rust-best-practices".to_owned()];
    let report = observe(temporary.path(), &[resource], None)?;
    assert_eq!(
        methods(&report),
        vec![(
            "rust-id",
            ActivityConfidence::Confirmed,
            ActivityDetectionMethod::ClaudeSkillTool
        )]
    );
    Ok(())
}

#[test]
fn a_skill_call_naming_two_resources_counts_for_neither() -> Result<()> {
    let temporary = temporary()?;
    write_session(
        temporary.path(),
        SESSION,
        &[
            skill_call("a-1", "2026-11-20T10:00:00Z", "toolu_1", "dup"),
            skill_call("a-2", "2026-11-20T10:00:01Z", "toolu_2", "plugin:dup"),
            skill_call("a-3", "2026-11-20T10:00:02Z", "toolu_3", "someone-elses"),
        ],
    )?;
    let report = observe(
        temporary.path(),
        &[named_skill("dup-a", "dup"), named_skill("dup-b", "dup")],
        None,
    )?;
    assert!(report.events.is_empty());
    Ok(())
}

fn assistant_reply(uuid: &str, timestamp: &str, model: &str, text: &str) -> Value {
    json!({
        "type": "assistant",
        "uuid": uuid,
        "timestamp": timestamp,
        "message": {
            "id": format!("msg-{uuid}"),
            "type": "message",
            "role": "assistant",
            "model": model,
            "content": [{"type": "text", "text": text}],
            "usage": {"input_tokens": 3, "output_tokens": 5}
        }
    })
}

fn models(report: &ActivityReport) -> Vec<(&str, &str)> {
    report
        .models
        .iter()
        .map(|model| (model.relative_path.as_str(), model.model.as_str()))
        .collect()
}

/// A session's assistant records name the models it ran on: each id once, trimmed, without
/// Claude Code's `<synthetic>` placeholder, a malformed id, a subagent's model, or anything the
/// model said.
#[test]
fn a_session_names_the_models_its_assistant_records_ran_on() -> Result<()> {
    let temporary = temporary()?;
    write_session(
        temporary.path(),
        SESSION,
        &[
            assistant_reply("a0", "2026-11-19T10:00:00Z", "claude-3-old", "secret early"),
            assistant_reply(
                "a1",
                "2026-11-20T10:00:00Z",
                "claude-opus-4-1",
                "secret reply",
            ),
            assistant_reply(
                "a2",
                "2026-11-20T10:01:00Z",
                "claude-opus-4-1",
                "secret again",
            ),
            assistant_reply(
                "a3",
                "2026-11-20T10:02:00Z",
                " claude-sonnet-4-5 ",
                "secret",
            ),
            assistant_reply("a4", "2026-11-20T10:03:00Z", "<synthetic>", "secret"),
            assistant_reply("a5", "2026-11-20T10:04:00Z", "bad\u{7}model", "secret"),
            assistant_reply("a6", "2026-11-20T10:05:00Z", &"m".repeat(257), "secret"),
        ],
    )?;
    write_session(
        temporary.path(),
        "-Users-me-project/5b19752c/subagents/agent-1.jsonl",
        &[assistant_reply(
            "s1",
            "2026-11-20T10:00:30Z",
            "claude-haiku-4-5",
            "secret subagent",
        )],
    )?;

    // Records before the window name nothing.
    let since_ms = chrono::DateTime::parse_from_rfc3339("2026-11-20T00:00:00Z")
        .map(|time| time.timestamp_millis())
        .ok();
    let report = observe(temporary.path(), &[], since_ms)?;

    assert_eq!(
        models(&report),
        [(SESSION, "claude-opus-4-1"), (SESSION, "claude-sonnet-4-5"),]
    );
    assert!(
        !format!("{report:?}").contains("secret"),
        "no reply text leaves the transcript: {report:?}"
    );
    Ok(())
}

/// A session records at most its bound of models, the first it names.
#[test]
fn a_session_keeps_at_most_its_bound_of_models() -> Result<()> {
    let temporary = temporary()?;
    let replies = (0..MAX_MODELS_PER_SESSION + 2)
        .map(|index| {
            assistant_reply(
                &format!("a{index}"),
                &format!("2026-11-20T10:{index:02}:00Z"),
                &format!("model-{index:02}"),
                "reply",
            )
        })
        .collect::<Vec<_>>();
    write_session(temporary.path(), SESSION, &replies)?;

    let report = observe(temporary.path(), &[], None)?;

    assert_eq!(
        report
            .models
            .iter()
            .map(|model| model.model.clone())
            .collect::<Vec<_>>(),
        (0..MAX_MODELS_PER_SESSION)
            .map(|index| format!("model-{index:02}"))
            .collect::<Vec<_>>()
    );
    Ok(())
}
