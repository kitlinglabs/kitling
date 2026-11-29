use super::event_collector::MAX_ACTIVITY_LINE_BYTES;
use super::*;
use crate::error::{HarnessError, Result};
use chrono::DateTime;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

fn observe_codex_activity(
    sessions_root: &Path,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
    limits: ActivityLimits,
) -> Result<ActivityReport> {
    observe_codex_activity_page(sessions_root, resources, since_ms, None, limits)
}

fn observe_codex_activity_page(
    sessions_root: &Path,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
    continuation: Option<&ActivityContinuation>,
    limits: ActivityLimits,
) -> Result<ActivityReport> {
    observe_activity_page(
        TranscriptFormat::CodexRollout,
        sessions_root,
        resources,
        since_ms,
        continuation,
        limits,
    )
}

fn observe_codex_activity_changes(
    sessions_root: &Path,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
    changed_paths: &[PathBuf],
    cursors: &[ActivityFileCursor],
    limits: ActivityLimits,
) -> Result<ActivityReport> {
    observe_activity_changes(
        TranscriptFormat::CodexRollout,
        sessions_root,
        resources,
        since_ms,
        changed_paths,
        cursors,
        limits,
    )
}

fn write_rollout(root: &Path, records: &[Value]) -> Result<()> {
    write_rollout_at(root, "2026/08/22/rollout.jsonl", records)
}

fn write_rollout_at(root: &Path, relative: &str, records: &[Value]) -> Result<()> {
    let path = root.join(relative);
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| HarnessError::InvalidRoot(path.clone()))?,
    )
    .map_err(|source| HarnessError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let content = records
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&path, content).map_err(|source| HarnessError::Io { path, source })
}

fn write_rollout_raw(root: &Path, content: &[u8]) -> Result<()> {
    let path = root.join("2026/08/22/rollout.jsonl");
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| HarnessError::InvalidRoot(path.clone()))?,
    )
    .map_err(|source| HarnessError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    fs::write(&path, content).map_err(|source| HarnessError::Io { path, source })
}

fn exec_record(timestamp: &str, call_id: &str, status: &str, input: &str) -> Value {
    json!({
        "type": "response_item",
        "timestamp": timestamp,
        "payload": {
            "type": "custom_tool_call",
            "name": "exec",
            "status": status,
            "call_id": call_id,
            "input": input
        }
    })
}

fn user_message(timestamp: &str, turn_id: &str, text: &str) -> Value {
    json!({
        "type": "response_item",
        "timestamp": timestamp,
        "payload": {
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": text}],
            "internal_chat_message_metadata_passthrough": {"turn_id": turn_id}
        }
    })
}

#[test]
fn confirms_same_turn_skill_link_and_injected_block() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let skill_path = temporary.path().join(".agents/skills/router/SKILL.md");
    let path = skill_path.to_string_lossy().into_owned();
    write_rollout(
        temporary.path(),
        &[
            user_message(
                "2026-08-22T01:00:00Z",
                "turn-confirmed",
                &format!("[$rust-router]({path}) apply this skill"),
            ),
            user_message(
                "2026-08-22T01:00:01Z",
                "turn-confirmed",
                &format!(
                    "<skill>\n<name>rust-router</name>\n<path>{path}</path>\ncontent\n</skill>"
                ),
            ),
        ],
    )?;
    let report = observe_codex_activity(
        temporary.path(),
        &[ActivityResource {
            resource_key: "resource-router".to_owned(),
            native_paths: vec![skill_path],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        None,
        ActivityLimits::default(),
    )?;
    assert_eq!(report.events.len(), 1);
    assert_eq!(report.events[0].confidence, ActivityConfidence::Confirmed);
    assert_eq!(
        report.events[0].detection_method,
        ActivityDetectionMethod::CodexInjectedSkillBlock
    );
    Ok(())
}

#[test]
fn does_not_confirm_skill_links_without_same_turn_injection() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let skill_path = temporary.path().join(".agents/skills/router/SKILL.md");
    let path = skill_path.to_string_lossy();
    write_rollout(
        temporary.path(),
        &[
            user_message(
                "2026-08-22T01:00:00Z",
                "turn-link",
                &format!("[$rust-router]({path}) quoted link"),
            ),
            user_message(
                "2026-08-22T01:00:01Z",
                "turn-other",
                &format!(
                    "<skill>\n<name>rust-router</name>\n<path>{path}</path>\ncontent\n</skill>"
                ),
            ),
        ],
    )?;
    let report = observe_codex_activity(
        temporary.path(),
        &[ActivityResource {
            resource_key: "resource-router".to_owned(),
            native_paths: vec![skill_path],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        None,
        ActivityLimits::default(),
    )?;
    assert!(report.events.is_empty());
    Ok(())
}

#[test]
fn observes_only_completed_exact_path_matches_without_transcript_data() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let skill_path = temporary.path().join(".agents/skills/router/SKILL.md");
    write_rollout(
        temporary.path(),
        &[
            exec_record(
                "2026-08-22T00:00:00Z",
                "call-old",
                "completed",
                &format!("cat {}", skill_path.to_string_lossy()),
            ),
            exec_record(
                "2026-08-22T01:00:00Z",
                "call-new",
                "completed",
                &format!("cat {}", skill_path.to_string_lossy()),
            ),
            exec_record(
                "2026-08-22T02:00:00Z",
                "call-pending",
                "in_progress",
                &format!("cat {}", skill_path.to_string_lossy()),
            ),
        ],
    )?;
    let report = observe_codex_activity(
        temporary.path(),
        &[ActivityResource {
            resource_key: "resource-router".to_owned(),
            native_paths: vec![skill_path],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        Some(
            DateTime::parse_from_rfc3339("2026-08-22T00:30:00Z")
                .map_err(|_| HarnessError::InvalidRoot(PathBuf::from("timestamp")))?
                .timestamp_millis(),
        ),
        ActivityLimits::default(),
    )?;
    assert_eq!(report.events.len(), 1);
    assert_eq!(report.events[0].resource_key, "resource-router");
    assert_eq!(report.events[0].confidence, ActivityConfidence::Inferred);
    assert_eq!(
        report.events[0].detection_method,
        ActivityDetectionMethod::CompletedExecInputPath
    );
    assert!(!report.events[0].event_key.is_empty());
    assert!(!format!("{report:?}").contains("cat "));
    Ok(())
}

#[test]
fn streams_selected_file_to_captured_eof_and_deduplicates_call_events() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let skill_path = temporary.path().join(".agents/skills/router/SKILL.md");
    let record = exec_record(
        "2026-08-22T00:00:00Z",
        "call-same",
        "completed",
        &format!("cat {}", skill_path.to_string_lossy()),
    );
    write_rollout(temporary.path(), &[record.clone(), record])?;
    let report = observe_codex_activity(
        temporary.path(),
        &[ActivityResource {
            resource_key: "resource-router".to_owned(),
            native_paths: vec![skill_path],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        None,
        ActivityLimits {
            max_files: 1,
            max_total_bytes: 1,
            max_events: 10,
            max_directory_entries: 100,
        },
    )?;
    assert!(!report.truncated);
    assert_eq!(report.events.len(), 1);
    Ok(())
}

#[test]
fn bounds_oversized_rollout_lines_without_blocking_following_records() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let mut content = vec![b'x'; MAX_ACTIVITY_LINE_BYTES.saturating_add(1)];
    content.extend_from_slice(b"\n{}\n");
    write_rollout_raw(temporary.path(), &content)?;

    let report = observe_codex_activity(
        temporary.path(),
        &[],
        None,
        ActivityLimits {
            max_files: 1,
            max_directory_entries: 100,
            ..ActivityLimits::default()
        },
    )?;

    assert!(!report.truncated);
    assert_eq!(report.bytes_scanned, content.len() as u64);
    assert!(report.continuation.is_none());
    assert_eq!(report.file_cursors[0].offset, content.len() as u64);
    Ok(())
}

#[test]
fn selects_newest_files_and_prunes_dates_before_the_file_budget() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    write_rollout_at(temporary.path(), "2025/01/01/old.jsonl", &[])?;
    write_rollout_at(temporary.path(), "2026/08/21/middle.jsonl", &[])?;
    write_rollout_at(temporary.path(), "2026/08/22/new.jsonl", &[])?;

    let since = DateTime::parse_from_rfc3339("2026-08-21T00:00:00Z")
        .map_err(|_| HarnessError::InvalidRoot(PathBuf::from("timestamp")))?
        .timestamp_millis();
    let page = rollout_files(
        TranscriptFormat::CodexRollout,
        temporary.path(),
        1,
        100,
        Some(since),
        None,
    )?;
    assert_eq!(page.files, [temporary.path().join("2026/08/22/new.jsonl")]);
    assert!(page.truncated);

    let page = rollout_files(
        TranscriptFormat::CodexRollout,
        temporary.path(),
        2,
        100,
        Some(since),
        None,
    )?;
    assert_eq!(page.files.len(), 2);
    assert!(!page.truncated);
    assert!(page.continuation.is_none());
    assert!(
        page.files
            .iter()
            .all(|path| !path.to_string_lossy().contains("2025"))
    );
    Ok(())
}

#[test]
fn file_and_event_limits_report_truncation_only_when_data_remains() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let skill_path = temporary.path().join("skill/SKILL.md");
    write_rollout(
        temporary.path(),
        &[exec_record(
            "2026-08-22T00:00:00Z",
            "one",
            "completed",
            &format!("cat {}", skill_path.to_string_lossy()),
        )],
    )?;
    let limits = ActivityLimits {
        max_files: 1,
        max_events: 1,
        max_directory_entries: 100,
        ..ActivityLimits::default()
    };
    let report = observe_codex_activity(
        temporary.path(),
        &[ActivityResource {
            resource_key: "skill".to_owned(),
            native_paths: vec![skill_path.clone()],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        None,
        limits,
    )?;
    assert_eq!(report.events.len(), 1);
    assert!(!report.truncated);

    write_rollout(
        temporary.path(),
        &[
            exec_record(
                "2026-08-22T00:00:00Z",
                "one",
                "completed",
                &format!("cat {}", skill_path.to_string_lossy()),
            ),
            exec_record(
                "2026-08-22T01:00:00Z",
                "two",
                "completed",
                &format!("cat {}", skill_path.to_string_lossy()),
            ),
        ],
    )?;
    let report = observe_codex_activity(
        temporary.path(),
        &[ActivityResource {
            resource_key: "skill".to_owned(),
            native_paths: vec![skill_path],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        None,
        limits,
    )?;
    assert_eq!(report.events.len(), 1);
    assert!(report.truncated);
    Ok(())
}

#[test]
fn recognizes_structured_path_boundaries_without_prefix_matches() {
    let path = "/tmp/skills/router/SKILL.md";
    let resources = [ActivityResource {
        resource_key: "router".to_owned(),
        native_paths: vec![PathBuf::from(path)],
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }];
    let matcher = ActivityPathMatcher::new(&resources);
    assert_eq!(
        matcher.matched_resource(&format!("--file={path}")),
        Some("router")
    );
    assert_eq!(
        matcher.matched_resource(&format!("path:{path}")),
        Some("router")
    );
    assert_eq!(
        matcher.matched_resource(&format!("--file={path}.bak")),
        None
    );
    assert_eq!(
        matcher.matched_resource(&format!("--file={path}:suffix")),
        None
    );
    assert_eq!(matcher.matched_resource(&format!("prefix{path}")), None);
}

#[test]
fn path_matcher_rejects_ambiguous_resources_but_deduplicates_one_resource() {
    let shared = PathBuf::from("/tmp/skills/shared/SKILL.md");
    let other = PathBuf::from("/tmp/skills/other/SKILL.md");
    let resources = [
        ActivityResource {
            resource_key: "shared".to_owned(),
            native_paths: vec![shared.clone(), shared.clone()],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        },
        ActivityResource {
            resource_key: "other".to_owned(),
            native_paths: vec![other.clone()],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        },
    ];
    let matcher = ActivityPathMatcher::new(&resources);
    assert_eq!(
        matcher.matched_resource(&format!("cat {}", shared.to_string_lossy())),
        Some("shared")
    );
    assert_eq!(
        matcher.matched_resource(&format!(
            "cat {} {}",
            shared.to_string_lossy(),
            other.to_string_lossy()
        )),
        None
    );
}

#[test]
fn path_matcher_supports_utf8_paths() {
    let path = PathBuf::from("/tmp/skills/routér/SKILL.md");
    let resources = [ActivityResource {
        resource_key: "unicode".to_owned(),
        native_paths: vec![path.clone()],
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }];
    let matcher = ActivityPathMatcher::new(&resources);
    assert_eq!(
        matcher.matched_resource(&format!("cat '{}'", path.to_string_lossy())),
        Some("unicode")
    );
}

#[test]
fn streaming_parser_ignores_malformed_lines_and_accepts_timestamp_variants() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let skill_path = temporary.path().join("skill/SKILL.md");
    let millis = DateTime::parse_from_rfc3339("2026-08-22T01:00:00Z")
        .map_err(|_| HarnessError::InvalidRoot(PathBuf::from("timestamp")))?
        .timestamp_millis();
    let integer_record = json!({
        "type": "response_item",
        "timestamp": millis,
        "payload": {
            "type": "custom_tool_call",
            "name": "exec",
            "status": "completed",
            "call_id": "integer-timestamp",
            "input": format!("cat {}", skill_path.to_string_lossy())
        }
    });
    let string_record = exec_record(
        "2026-08-22T02:00:00Z",
        "string-timestamp",
        "completed",
        &format!("cat {}", skill_path.to_string_lossy()),
    );
    let content = format!("{{malformed\n{integer_record}\nnot-json\n{string_record}");
    write_rollout_raw(temporary.path(), content.as_bytes())?;

    let report = observe_codex_activity(
        temporary.path(),
        &[ActivityResource {
            resource_key: "skill".to_owned(),
            native_paths: vec![skill_path],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        None,
        ActivityLimits::default(),
    )?;
    assert_eq!(report.events.len(), 2);
    assert_eq!(report.events[0].observed_at_ms, millis);
    assert!(report.cycle_complete());
    Ok(())
}

#[test]
fn directory_enumeration_is_bounded_and_reported() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    write_rollout(temporary.path(), &[])?;
    let page = rollout_files(
        TranscriptFormat::CodexRollout,
        temporary.path(),
        10,
        0,
        None,
        None,
    )?;
    assert!(page.files.is_empty());
    assert!(page.truncated);
    assert!(page.continuation.is_none());

    let report = observe_codex_activity(
        temporary.path(),
        &[],
        None,
        ActivityLimits {
            max_directory_entries: 0,
            ..ActivityLimits::default()
        },
    )?;
    assert!(report.truncated);
    assert!(report.continuation.is_none());
    assert!(!report.cycle_complete());
    Ok(())
}

#[test]
fn continuation_eventually_covers_older_files_and_then_discovers_new_evidence() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let skill_path = temporary.path().join("skill/SKILL.md");
    for index in 0..130 {
        write_rollout_at(
            temporary.path(),
            &format!("2026/08/22/rollout-{index:03}.jsonl"),
            &[exec_record(
                "2026-08-22T00:00:00Z",
                &format!("call-{index:03}"),
                "completed",
                &format!("cat {}", skill_path.to_string_lossy()),
            )],
        )?;
    }
    let resources = [ActivityResource {
        resource_key: "skill".to_owned(),
        native_paths: vec![skill_path.clone()],
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }];
    let limits = ActivityLimits {
        max_files: 128,
        max_directory_entries: 1_000,
        ..ActivityLimits::default()
    };

    let first = observe_codex_activity_page(temporary.path(), &resources, None, None, limits)?;
    assert_eq!(first.events.len(), 128);
    let continuation = first
        .continuation
        .ok_or_else(|| HarnessError::InvalidRoot(PathBuf::from("missing activity continuation")))?;

    write_rollout_at(
        temporary.path(),
        "2026/08/22/rollout-999.jsonl",
        &[exec_record(
            "2026-08-22T01:00:00Z",
            "call-new",
            "completed",
            &format!("cat {}", skill_path.to_string_lossy()),
        )],
    )?;
    let second = observe_codex_activity_page(
        temporary.path(),
        &resources,
        None,
        Some(&continuation),
        limits,
    )?;
    assert_eq!(second.events.len(), 2);
    assert!(second.continuation.is_none());
    let mut covered = first
        .events
        .iter()
        .chain(&second.events)
        .map(|event| event.event_key.as_str())
        .collect::<HashSet<_>>();
    assert_eq!(covered.len(), 130);

    let next_cycle = observe_codex_activity_page(temporary.path(), &resources, None, None, limits)?;
    covered.extend(
        next_cycle
            .events
            .iter()
            .map(|event| event.event_key.as_str()),
    );
    assert_eq!(covered.len(), 131);
    Ok(())
}

#[test]
fn total_byte_pages_resume_at_the_first_unread_file() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let skill_path = temporary.path().join("skill/SKILL.md");
    for index in 0..3 {
        write_rollout_at(
            temporary.path(),
            &format!("2026/08/22/rollout-{index:03}.jsonl"),
            &[exec_record(
                "2026-08-22T00:00:00Z",
                &format!("call-{index:03}"),
                "completed",
                &format!("cat {}", skill_path.to_string_lossy()),
            )],
        )?;
    }
    let newest = temporary.path().join("2026/08/22/rollout-002.jsonl");
    let one_file_bytes = fs::metadata(&newest)
        .map_err(|source| HarnessError::Io {
            path: newest,
            source,
        })?
        .len();
    let resources = [ActivityResource {
        resource_key: "skill".to_owned(),
        native_paths: vec![skill_path],
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }];
    let limits = ActivityLimits {
        max_total_bytes: one_file_bytes,
        max_directory_entries: 100,
        ..ActivityLimits::default()
    };

    let mut continuation = None;
    let mut covered = HashSet::new();
    for expected_remaining_pages in (0..3).rev() {
        let report = observe_codex_activity_page(
            temporary.path(),
            &resources,
            None,
            continuation.as_ref(),
            limits,
        )?;
        assert_eq!(report.events.len(), 1);
        covered.extend(report.events.iter().map(|event| event.event_key.clone()));
        continuation = report.continuation;
        assert_eq!(continuation.is_some(), expected_remaining_pages > 0);
    }
    assert_eq!(covered.len(), 3);
    Ok(())
}

#[test]
fn event_pages_resume_at_the_file_rolled_back_from_a_full_page() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let skill_path = temporary.path().join("skill/SKILL.md");
    for index in 0..3 {
        write_rollout_at(
            temporary.path(),
            &format!("2026/08/22/rollout-{index:03}.jsonl"),
            &[exec_record(
                "2026-08-22T00:00:00Z",
                &format!("call-{index:03}"),
                "completed",
                &format!("cat {}", skill_path.to_string_lossy()),
            )],
        )?;
    }
    let resources = [ActivityResource {
        resource_key: "skill".to_owned(),
        native_paths: vec![skill_path],
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }];
    let limits = ActivityLimits {
        max_events: 1,
        max_directory_entries: 100,
        ..ActivityLimits::default()
    };

    let mut continuation = None;
    let mut covered = HashSet::new();
    for expected_remaining_pages in (0..3).rev() {
        let report = observe_codex_activity_page(
            temporary.path(),
            &resources,
            None,
            continuation.as_ref(),
            limits,
        )?;
        assert_eq!(report.events.len(), 1);
        covered.extend(report.events.iter().map(|event| event.event_key.clone()));
        continuation = report.continuation;
        assert_eq!(continuation.is_some(), expected_remaining_pages > 0);
    }
    assert_eq!(covered.len(), 3);
    Ok(())
}

#[test]
fn changed_file_scan_reads_only_the_safe_appended_tail() -> Result<()> {
    use std::io::Write;

    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let relative = PathBuf::from("2026/08/22/rollout.jsonl");
    let rollout = temporary.path().join(&relative);
    let skill_path = temporary.path().join("skill/SKILL.md");
    write_rollout_at(
        temporary.path(),
        relative.to_str().unwrap_or_default(),
        &[exec_record(
            "2026-08-22T00:00:00Z",
            "first",
            "completed",
            &format!("cat {}", skill_path.to_string_lossy()),
        )],
    )?;
    fs::OpenOptions::new()
        .append(true)
        .open(&rollout)
        .and_then(|mut file| file.write_all(b"\n"))
        .map_err(|source| HarnessError::Io {
            path: rollout.clone(),
            source,
        })?;
    let resources = [ActivityResource {
        resource_key: "skill".to_owned(),
        native_paths: vec![skill_path.clone()],
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }];
    let first = observe_codex_activity_changes(
        temporary.path(),
        &resources,
        None,
        std::slice::from_ref(&relative),
        &[],
        ActivityLimits::default(),
    )?;
    let appended = format!(
        "{}\n",
        exec_record(
            "2026-08-22T01:00:00Z",
            "second",
            "completed",
            &format!("cat {}", skill_path.to_string_lossy()),
        )
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&rollout)
        .and_then(|mut file| file.write_all(appended.as_bytes()))
        .map_err(|source| HarnessError::Io {
            path: rollout,
            source,
        })?;
    let second = observe_codex_activity_changes(
        temporary.path(),
        &resources,
        None,
        &[relative],
        &first.file_cursors,
        ActivityLimits::default(),
    )?;
    assert_eq!(second.files_scanned, 1);
    assert_eq!(second.bytes_scanned, appended.len() as u64);
    assert_eq!(second.events.len(), 1);
    Ok(())
}

#[test]
fn empty_changed_files_do_not_starve_later_files_from_the_file_budget() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let empty = PathBuf::from("2026/08/22/empty.jsonl");
    let later = PathBuf::from("2026/08/22/later.jsonl");
    let skill_path = temporary.path().join("skill/SKILL.md");
    write_rollout_at(temporary.path(), empty.to_str().unwrap_or_default(), &[])?;
    write_rollout_at(
        temporary.path(),
        later.to_str().unwrap_or_default(),
        &[exec_record(
            "2026-08-22T00:00:00Z",
            "later",
            "completed",
            &format!("cat {}", skill_path.to_string_lossy()),
        )],
    )?;

    let report = observe_codex_activity_changes(
        temporary.path(),
        &[ActivityResource {
            resource_key: "skill".to_owned(),
            native_paths: vec![skill_path],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        None,
        &[empty, later],
        &[],
        ActivityLimits {
            max_files: 1,
            max_directory_entries: 100,
            ..ActivityLimits::default()
        },
    )?;

    assert_eq!(report.files_scanned, 1);
    assert_eq!(report.events.len(), 1);
    assert!(!report.truncated);
    Ok(())
}

#[test]
fn changed_file_scan_skips_rollouts_that_no_longer_exist() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let present = PathBuf::from("2026/08/22/present.jsonl");
    let skill_path = temporary.path().join("skill/SKILL.md");
    write_rollout_at(
        temporary.path(),
        present.to_str().unwrap_or_default(),
        &[exec_record(
            "2026-08-22T00:00:00Z",
            "present",
            "completed",
            &format!("cat {}", skill_path.to_string_lossy()),
        )],
    )?;

    let report = observe_codex_activity_changes(
        temporary.path(),
        &[ActivityResource {
            resource_key: "skill".to_owned(),
            native_paths: vec![skill_path],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        None,
        &[
            PathBuf::from("2026/08/22/deleted.jsonl"),
            PathBuf::from("2026/08/23/missing-directory.jsonl"),
            present,
        ],
        &[],
        ActivityLimits::default(),
    )?;

    assert_eq!(report.files_scanned, 1);
    assert_eq!(report.events.len(), 1);
    assert_eq!(report.file_cursors.len(), 1);
    assert!(!report.truncated);
    Ok(())
}

/// A rollout replaced by a symlink to a deleted file fails the no-follow open with `ELOOP`, not
/// `NotFound`; it names no rollout, so the changed-file scan skips it like a deleted path.
#[cfg(unix)]
#[test]
fn changed_file_scan_skips_dangling_rollout_symlinks() -> Result<()> {
    use std::os::unix::fs::symlink;

    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let present = PathBuf::from("2026/08/22/present.jsonl");
    let skill_path = temporary.path().join("skill/SKILL.md");
    write_rollout_at(
        temporary.path(),
        present.to_str().unwrap_or_default(),
        &[exec_record(
            "2026-08-22T00:00:00Z",
            "present",
            "completed",
            &format!("cat {}", skill_path.to_string_lossy()),
        )],
    )?;
    let dangling = PathBuf::from("2026/08/22/dangling.jsonl");
    let link = temporary.path().join(&dangling);
    symlink(temporary.path().join("2026/08/22/deleted.jsonl"), &link).map_err(|source| {
        HarnessError::Io {
            path: link.clone(),
            source,
        }
    })?;

    let report = observe_codex_activity_changes(
        temporary.path(),
        &[ActivityResource {
            resource_key: "skill".to_owned(),
            native_paths: vec![skill_path],
            agent_names: Vec::new(),
            skill_names: Vec::new(),
        }],
        None,
        &[dangling, present],
        &[],
        ActivityLimits::default(),
    )?;

    assert_eq!(report.files_scanned, 1);
    assert_eq!(report.events.len(), 1);
    assert_eq!(report.file_cursors.len(), 1);
    assert!(!report.truncated);
    Ok(())
}

#[test]
fn changed_file_scan_replays_the_open_turn_when_skill_evidence_is_split() -> Result<()> {
    use std::io::Write;

    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let relative = PathBuf::from("2026/08/22/rollout.jsonl");
    let rollout = temporary.path().join(&relative);
    let skill_path = temporary.path().join("skill/SKILL.md");
    let path = skill_path.to_string_lossy().into_owned();
    write_rollout_at(
        temporary.path(),
        relative.to_str().unwrap_or_default(),
        &[user_message(
            "2026-08-22T00:00:00Z",
            "turn",
            &format!("[$router]({path})"),
        )],
    )?;
    let resources = [ActivityResource {
        resource_key: "skill".to_owned(),
        native_paths: vec![skill_path],
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }];
    let first = observe_codex_activity_changes(
        temporary.path(),
        &resources,
        None,
        std::slice::from_ref(&relative),
        &[],
        ActivityLimits::default(),
    )?;
    let block = format!(
        "\n{}\n",
        user_message(
            "2026-08-22T00:00:01Z",
            "turn",
            &format!("<skill><name>router</name><path>{path}</path></skill>"),
        )
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&rollout)
        .and_then(|mut file| file.write_all(block.as_bytes()))
        .map_err(|source| HarnessError::Io {
            path: rollout,
            source,
        })?;
    let second = observe_codex_activity_changes(
        temporary.path(),
        &resources,
        None,
        &[relative],
        &first.file_cursors,
        ActivityLimits::default(),
    )?;
    assert_eq!(second.events.len(), 1);
    assert_eq!(second.events[0].confidence, ActivityConfidence::Confirmed);
    Ok(())
}

#[test]
fn changed_file_scan_retries_an_incomplete_final_record() -> Result<()> {
    use std::io::Write;

    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let relative = PathBuf::from("2026/08/22/rollout.jsonl");
    let rollout = temporary.path().join(&relative);
    let skill_path = temporary.path().join("skill/SKILL.md");
    let record = exec_record(
        "2026-08-22T00:00:00Z",
        "partial",
        "completed",
        &format!("cat {}", skill_path.to_string_lossy()),
    )
    .to_string();
    let split = record.len() / 2;
    write_rollout_raw(temporary.path(), &record.as_bytes()[..split])?;
    let resources = [ActivityResource {
        resource_key: "skill".to_owned(),
        native_paths: vec![skill_path],
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }];
    let first = observe_codex_activity_changes(
        temporary.path(),
        &resources,
        None,
        std::slice::from_ref(&relative),
        &[],
        ActivityLimits::default(),
    )?;
    assert!(first.events.is_empty());
    assert_eq!(first.file_cursors[0].offset, 0);
    fs::OpenOptions::new()
        .append(true)
        .open(&rollout)
        .and_then(|mut file| file.write_all(&record.as_bytes()[split..]))
        .map_err(|source| HarnessError::Io {
            path: rollout,
            source,
        })?;
    let second = observe_codex_activity_changes(
        temporary.path(),
        &resources,
        None,
        &[relative],
        &first.file_cursors,
        ActivityLimits::default(),
    )?;
    assert_eq!(second.events.len(), 1);
    Ok(())
}

#[test]
fn changed_file_scan_resets_after_truncation() -> Result<()> {
    use std::io::Write;

    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let relative = PathBuf::from("2026/08/22/rollout.jsonl");
    let skill_path = temporary.path().join("skill/SKILL.md");
    let resources = [ActivityResource {
        resource_key: "skill".to_owned(),
        native_paths: vec![skill_path.clone()],
        agent_names: Vec::new(),
        skill_names: Vec::new(),
    }];
    write_rollout_at(
        temporary.path(),
        relative.to_str().unwrap_or_default(),
        &[exec_record(
            "2026-08-22T00:00:00Z",
            "a-very-long-call-identity-before-truncation",
            "completed",
            &format!("cat {}", skill_path.to_string_lossy()),
        )],
    )?;
    let rollout = temporary.path().join(&relative);
    fs::OpenOptions::new()
        .append(true)
        .open(&rollout)
        .and_then(|mut file| file.write_all(b"\n"))
        .map_err(|source| HarnessError::Io {
            path: rollout,
            source,
        })?;
    let first = observe_codex_activity_changes(
        temporary.path(),
        &resources,
        None,
        std::slice::from_ref(&relative),
        &[],
        ActivityLimits::default(),
    )?;
    write_rollout_at(
        temporary.path(),
        relative.to_str().unwrap_or_default(),
        &[exec_record(
            "2026-08-22T01:00:00Z",
            "new",
            "completed",
            &format!("cat {}", skill_path.to_string_lossy()),
        )],
    )?;
    let second = observe_codex_activity_changes(
        temporary.path(),
        &resources,
        None,
        &[relative],
        &first.file_cursors,
        ActivityLimits::default(),
    )?;
    assert_eq!(second.events.len(), 1);
    assert!(second.bytes_scanned > 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn accepted_rollout_open_rejects_a_symlink() -> Result<()> {
    use std::os::unix::fs::symlink;

    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let outside = temporary.path().join("outside.jsonl");
    let link = temporary.path().join("link.jsonl");
    fs::write(&outside, b"private").map_err(|source| HarnessError::Io {
        path: outside.clone(),
        source,
    })?;
    symlink(&outside, &link).map_err(|source| HarnessError::Io {
        path: link.clone(),
        source,
    })?;
    let identity = root_identity(temporary.path())?;
    assert!(open_rollout_file(temporary.path(), &link, identity).is_err());
    Ok(())
}

#[test]
fn codex_rollout_reports_one_session_started_at_its_session_meta() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    write_rollout_at(
        temporary.path(),
        "2026/08/22/rollout-a.jsonl",
        &[
            json!({
                "type": "session_meta",
                "timestamp": "2026-08-22T00:00:05Z",
                "payload": {"id": "s", "timestamp": "2026-08-22T00:00:00Z", "cwd": "/secret"}
            }),
            user_message("2026-08-22T00:01:00Z", "turn-1", "hello"),
            user_message("2026-08-22T00:02:00Z", "turn-2", "again"),
        ],
    )?;
    write_rollout_at(
        temporary.path(),
        "2026/08/22/rollout-b.jsonl",
        &[user_message("2026-08-22T03:00:00Z", "turn-1", "no meta")],
    )?;
    let millis = |value: &str| {
        DateTime::parse_from_rfc3339(value)
            .map(|parsed| parsed.timestamp_millis())
            .unwrap_or_default()
    };
    let expected = vec![
        ActivitySession {
            relative_path: "2026/08/22/rollout-a.jsonl".to_owned(),
            started_at_ms: millis("2026-08-22T00:00:00Z"),
        },
        ActivitySession {
            relative_path: "2026/08/22/rollout-b.jsonl".to_owned(),
            started_at_ms: millis("2026-08-22T03:00:00Z"),
        },
    ];
    let first = observe_codex_activity(temporary.path(), &[], None, ActivityLimits::default())?;
    assert!(first.events.is_empty());
    assert_eq!(first.sessions, expected);
    // A full rescan reports each rollout once more under the same path; nothing is added.
    let again = observe_codex_activity(temporary.path(), &[], None, ActivityLimits::default())?;
    assert_eq!(again.sessions, expected);
    Ok(())
}

fn developer_skills(timestamp: &str, roots: &[(&str, &Path)], entries: &[&str]) -> Value {
    use std::fmt::Write as _;
    let mut text =
        String::from("## Skills\nA skill is a set of local instructions.\n### Skill roots\n");
    for (alias, root) in roots {
        let _ = writeln!(text, "- `{alias}` = `{}`", root.display());
    }
    text.push_str("### Available skills\n");
    for entry in entries {
        let _ = writeln!(text, "- {entry}");
    }
    json!({
        "type": "response_item",
        "timestamp": timestamp,
        "payload": {
            "type": "message",
            "role": "developer",
            "content": [{"type": "input_text", "text": text}]
        }
    })
}

/// A Codex session lists the Skills it offered by path below a root alias; each path is
/// expanded and matched like any other native path.
#[test]
fn a_codex_session_offers_the_skills_its_skills_section_lists() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    let codex_skills = temporary.path().join(".codex/skills");
    let agents_skills = temporary.path().join(".agents/skills");
    write_rollout(
        temporary.path(),
        &[
            json!({
                "type": "session_meta",
                "timestamp": "2026-11-20T09:00:00Z",
                "payload": {"timestamp": "2026-11-20T09:00:00Z"}
            }),
            developer_skills(
                "2026-11-20T09:00:01Z",
                &[("r0", &codex_skills), ("r1", &agents_skills)],
                &[
                    "router: Routes things. (file: r0/router/SKILL.md)",
                    "xlsx: Spreadsheets (with formulas). (file: r1/xlsx/SKILL.md)",
                    "unknown: Not in the Library. (file: r1/unknown/SKILL.md)",
                ],
            ),
        ],
    )?;
    let resource = |key: &str, path: PathBuf| ActivityResource {
        resource_key: key.to_owned(),
        native_paths: vec![path],
        ..ActivityResource::default()
    };
    let report = observe_codex_activity(
        temporary.path(),
        &[
            resource("router-id", codex_skills.join("router/SKILL.md")),
            resource("xlsx-id", agents_skills.join("xlsx/SKILL.md")),
        ],
        None,
        ActivityLimits::default(),
    )?;
    assert_eq!(
        report
            .offers
            .iter()
            .map(|offer| (offer.relative_path.as_str(), offer.resource_key.as_str()))
            .collect::<Vec<_>>(),
        [
            ("2026/08/22/rollout.jsonl", "router-id"),
            ("2026/08/22/rollout.jsonl", "xlsx-id"),
        ]
    );
    assert!(
        report.events.is_empty(),
        "offering a Skill is not loading it"
    );
    Ok(())
}

fn turn_context(timestamp: &str, turn_id: &str, model: &str) -> Value {
    json!({
        "timestamp": timestamp,
        "type": "turn_context",
        "payload": {
            "turn_id": turn_id,
            "cwd": "/Users/me/secret-project",
            "current_date": "2026-11-20",
            "timezone": "Europe/London",
            "approval_policy": "on-request",
            "sandbox_policy": {"type": "workspace-write", "network_access": false},
            "model": model,
            "personality": "pragmatic",
            "collaboration_mode": {"mode": "default", "settings": {"model": model}},
            "effort": "high",
            "summary": "auto"
        }
    })
}

fn session_meta(timestamp: &str, source: &Value) -> Value {
    json!({
        "timestamp": timestamp,
        "type": "session_meta",
        "payload": {
            "id": "019a",
            "timestamp": timestamp,
            "cwd": "/Users/me/secret-project",
            "originator": "codex_work_desktop",
            "cli_version": "0.80.0",
            "source": source,
            "model_provider": "openai",
            "base_instructions": {"text": "secret instructions"}
        }
    })
}

/// A Codex session's `turn_context` records name the models it ran on, each once; a session
/// Codex started itself (a guardian review, a spawned worker) names none, and nothing the
/// session said leaves the rollout.
#[test]
fn a_codex_session_names_the_models_its_turn_contexts_ran_on() -> Result<()> {
    let temporary = tempfile::tempdir().map_err(|source| HarnessError::Io {
        path: PathBuf::from("activity-test"),
        source,
    })?;
    // Rollout folders are dated by day; these are inside the window.
    write_rollout_at(
        temporary.path(),
        "2026/11/20/rollout.jsonl",
        &[
            session_meta("2026-11-19T09:00:00Z", &json!("vscode")),
            turn_context("2026-11-19T09:00:01Z", "turn-0", "gpt-old"),
            turn_context("2026-11-20T09:00:01Z", "turn-1", "gpt-5.5"),
            json!({
                "timestamp": "2026-11-20T09:00:02Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "secret prompt"}]
                }
            }),
            turn_context("2026-11-20T09:05:00Z", "turn-2", "gpt-6"),
            turn_context("2026-11-20T09:10:00Z", "turn-3", "gpt-5.5"),
        ],
    )?;
    write_rollout_at(
        temporary.path(),
        "2026/11/20/rollout-guardian.jsonl",
        &[
            session_meta(
                "2026-11-20T09:06:00Z",
                &json!({"subagent": {"other": "guardian"}}),
            ),
            turn_context("2026-11-20T09:06:01Z", "turn-g", "codex-auto-review"),
        ],
    )?;

    // Records before the window name nothing.
    let since_ms = DateTime::parse_from_rfc3339("2026-11-20T00:00:00Z")
        .map(|time| time.timestamp_millis())
        .ok();
    let report =
        observe_codex_activity(temporary.path(), &[], since_ms, ActivityLimits::default())?;

    assert_eq!(
        report
            .models
            .iter()
            .map(|model| (model.relative_path.as_str(), model.model.as_str()))
            .collect::<Vec<_>>(),
        [
            ("2026/11/20/rollout.jsonl", "gpt-5.5"),
            ("2026/11/20/rollout.jsonl", "gpt-6"),
        ]
    );
    assert!(
        !format!("{report:?}").contains("secret"),
        "no prompt, path or instruction leaves the rollout: {report:?}"
    );
    Ok(())
}
