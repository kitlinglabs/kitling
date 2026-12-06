use super::format_contract_tests::{FormatContract, at};
use super::test_support::{events, io, observe, temporary, write_jsonl};
use super::*;
use crate::error::{HarnessError, Result};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const SESSION: &str = "-Users-me-project/5b19752c.jsonl";
const FORMAT: TranscriptFormat = TranscriptFormat::ClaudeCodeProjects;

pub(super) const CONTRACT: FormatContract = FormatContract {
    format: FORMAT,
    session: SESSION,
    opening: || plain_user("opening", &at(0)),
    load: |minute, skill_file| {
        let directory = skill_file.parent().unwrap_or(skill_file);
        skill_load(&format!("u-{minute}"), &at(minute), directory, true)
    },
    strays: &[
        "-Users-me-project/5b19752c/subagents/agent-a1.meta.json",
        "-Users-me-project/5b19752c/tool-results/output.jsonl",
        "stray.jsonl",
    ],
    ignored_changes: &["-Users-me-project/5b19752c/subagents/agent-a1.meta.json"],
    dated_by_file: false,
};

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
    write_jsonl(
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
        FORMAT,
        temporary.path(),
        &[
            ActivityResource::skill_dir("gpui", &directory),
            ActivityResource::skill_dir("gpui-component", &other),
        ],
        None,
    )?;
    assert_eq!(
        events(&report),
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
    write_jsonl(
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
        FORMAT,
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
        events(&report),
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
    write_jsonl(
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
        FORMAT,
        temporary.path(),
        &[
            agent("reviewer", "reviewer"),
            agent("duplicate-user", "duplicate"),
            agent("duplicate-project", "duplicate"),
        ],
        None,
    )?;
    assert_eq!(
        events(&report),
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
    write_jsonl(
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
    let report = observe(
        FORMAT,
        temporary.path(),
        &[ActivityResource::skill_dir("router", &directory)],
        None,
    )?;
    assert_eq!(
        events(&report),
        vec![(
            "router",
            ActivityConfidence::Inferred,
            ActivityDetectionMethod::ClaudeBashInputPath
        )]
    );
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
        write_jsonl(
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
    let resources = [ActivityResource::skill_dir("router", &directory)];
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
    write_jsonl(temporary.path(), SESSION, &[instructions("a-session")])?;
    write_jsonl(
        temporary.path(),
        "-Users-me-project/5b19752c/subagents/agent-a1.jsonl",
        &[
            instructions("a-subagent"),
            skill_load("u-subagent", "2026-09-28T10:00:01Z", &directory, true),
        ],
    )?;
    let report = observe(
        FORMAT,
        temporary.path(),
        &[
            ActivityResource {
                resource_key: "instructions".to_owned(),
                native_paths: vec![claude_md.clone()],
                agent_names: Vec::new(),
                skill_names: Vec::new(),
            },
            ActivityResource::skill_dir("router", &directory),
        ],
        None,
    )?;
    assert_eq!(
        events(&report),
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
    write_jsonl(
        temporary.path(),
        SESSION,
        &[
            // An untimed record does not start the session; the first timed one does.
            json!({"type": "summary", "summary": "untimed"}),
            plain_user("u-1", "2026-09-28T10:00:00Z"),
            plain_user("u-2", "2026-09-28T10:01:00Z"),
        ],
    )?;
    write_jsonl(
        temporary.path(),
        "-Users-me-project/5b19752c/subagents/agent-1.jsonl",
        &[plain_user("s-1", "2026-09-28T10:00:30Z")],
    )?;
    let report = observe(FORMAT, temporary.path(), &[], None)?;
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
    write_jsonl(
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
    // transcript path, which storage keys idempotently. The copy is written while the original
    // still exists, so it cannot reuse the original's inode.
    let copy = path.with_extension("replacement");
    fs::write(&copy, &content).map_err(io(&copy))?;
    fs::rename(&copy, &path).map_err(io(&path))?;
    let replaced = changes(&second.file_cursors)?;
    assert_ne!(
        replaced.file_cursors[0].inode, second.file_cursors[0].inode,
        "the replacement kept the original's inode"
    );
    assert_eq!(replaced.sessions, first.sessions);
    Ok(())
}

#[test]
fn a_session_whose_first_record_is_unread_is_reported_on_a_later_scan() -> Result<()> {
    let temporary = temporary()?;
    write_jsonl(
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

#[test]
fn a_session_offers_the_skills_its_listings_name() -> Result<()> {
    let temporary = temporary()?;
    write_jsonl(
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
    write_jsonl(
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
        FORMAT,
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
    write_jsonl(
        temporary.path(),
        SESSION,
        &[
            skill_call("a-1", "2026-11-20T10:00:00Z", "toolu_1", "review"),
            skill_call("a-2", "2026-11-20T10:05:00Z", "toolu_2", "review"),
        ],
    )?;
    let report = observe(
        FORMAT,
        temporary.path(),
        &[named_skill("review-id", "review")],
        None,
    )?;
    assert_eq!(
        events(&report),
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
    write_jsonl(
        temporary.path(),
        SESSION,
        &[
            skill_call("a-1", "2026-11-20T10:00:00Z", "toolu_1", "gpui"),
            tool_skill_load("u-1", "2026-11-20T10:00:01Z", "toolu_1", &directory),
        ],
    )?;
    let mut resource = ActivityResource::skill_dir("gpui-id", &directory);
    resource.skill_names = vec!["gpui".to_owned()];
    let report = observe(FORMAT, temporary.path(), &[resource], None)?;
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
    write_jsonl(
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
    let mut resource = ActivityResource::skill_dir("rust-id", &library_copy);
    resource.skill_names = vec!["rust-best-practices".to_owned()];
    let report = observe(FORMAT, temporary.path(), &[resource], None)?;
    assert_eq!(
        events(&report),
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
    write_jsonl(
        temporary.path(),
        SESSION,
        &[
            skill_call("a-1", "2026-11-20T10:00:00Z", "toolu_1", "dup"),
            skill_call("a-2", "2026-11-20T10:00:01Z", "toolu_2", "plugin:dup"),
            skill_call("a-3", "2026-11-20T10:00:02Z", "toolu_3", "someone-elses"),
        ],
    )?;
    let report = observe(
        FORMAT,
        temporary.path(),
        &[named_skill("dup-a", "dup"), named_skill("dup-b", "dup")],
        None,
    )?;
    assert!(report.events.is_empty());
    Ok(())
}
