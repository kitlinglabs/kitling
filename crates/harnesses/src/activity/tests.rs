use super::event_collector::MAX_ACTIVITY_LINE_BYTES;
use super::format_contract_tests::{FormatContract, at};
use super::test_support::{io, millis, observe, temporary};
use super::*;
use crate::error::{HarnessError, Result};
use chrono::DateTime;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const CODEX: TranscriptFormat = TranscriptFormat::CodexRollout;
const ROLLOUT: &str = "2026/08/22/rollout.jsonl";

pub(super) const CONTRACT: FormatContract = FormatContract {
    format: CODEX,
    session: "2026/01/20/rollout.jsonl",
    opening: || {
        json!({
            "type": "session_meta",
            "timestamp": at(0),
            "payload": {"id": "s", "timestamp": at(0), "cwd": "/x"}
        })
    },
    load: |minute, skill_file| {
        exec_record(
            &at(minute),
            &format!("call-{minute}"),
            "completed",
            &format!("cat {}", skill_file.display()),
        )
    },
    strays: &[
        "stray.jsonl",
        "2026/01/20/notes.txt",
        "2026/13/20/rollout.jsonl",
    ],
    ignored_changes: &["2026/01/20/notes.txt"],
    dated_by_file: false,
};

const fn page_of(max_files: usize, max_directory_entries: usize) -> CandidateLimits {
    CandidateLimits {
        max_files,
        max_directory_entries,
    }
}

fn write_rollout(root: &Path, records: &[Value]) -> Result<()> {
    write_rollout_at(root, ROLLOUT, records)
}

/// Unlike `write_jsonl`, leaves the final record without a newline.
fn write_rollout_at(root: &Path, relative: &str, records: &[Value]) -> Result<()> {
    let content = records
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    write_bytes(root, relative, content.as_bytes())
}

fn write_rollout_raw(root: &Path, content: &[u8]) -> Result<()> {
    write_bytes(root, ROLLOUT, content)
}

fn write_bytes(root: &Path, relative: &str, content: &[u8]) -> Result<()> {
    let path = root.join(relative);
    let parent = path
        .parent()
        .ok_or_else(|| HarnessError::InvalidRoot(path.clone()))?;
    fs::create_dir_all(parent).map_err(io(parent))?;
    fs::write(&path, content).map_err(io(&path))
}

fn set_modified(path: &Path, timestamp: &str) -> Result<()> {
    let modified = DateTime::parse_from_rfc3339(timestamp)
        .map_err(|_| HarnessError::InvalidRoot(PathBuf::from("timestamp")))?;
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(modified.into()))
        .at(path)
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
    let temporary = temporary()?;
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
    let report = observe(
        CODEX,
        temporary.path(),
        &[ActivityResource::paths("resource-router", [skill_path])],
        None,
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
    let temporary = temporary()?;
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
    let report = observe(
        CODEX,
        temporary.path(),
        &[ActivityResource::paths("resource-router", [skill_path])],
        None,
    )?;
    assert!(report.events.is_empty());
    Ok(())
}

#[test]
fn observes_only_completed_exact_path_matches_without_transcript_data() -> Result<()> {
    let temporary = temporary()?;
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
    let report = observe(
        CODEX,
        temporary.path(),
        &[ActivityResource::paths("resource-router", [skill_path])],
        Some(
            DateTime::parse_from_rfc3339("2026-08-22T00:30:00Z")
                .map_err(|_| HarnessError::InvalidRoot(PathBuf::from("timestamp")))?
                .timestamp_millis(),
        ),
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
    let temporary = temporary()?;
    let skill_path = temporary.path().join(".agents/skills/router/SKILL.md");
    let record = exec_record(
        "2026-08-22T00:00:00Z",
        "call-same",
        "completed",
        &format!("cat {}", skill_path.to_string_lossy()),
    );
    write_rollout(temporary.path(), &[record.clone(), record])?;
    let report = observe_activity_page(
        CODEX,
        temporary.path(),
        &[ActivityResource::paths("resource-router", [skill_path])],
        None,
        None,
        &[],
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
    let temporary = temporary()?;
    let mut content = vec![b'x'; MAX_ACTIVITY_LINE_BYTES.saturating_add(1)];
    content.extend_from_slice(b"\n{}\n");
    write_rollout_raw(temporary.path(), &content)?;

    let report = observe_activity_page(
        CODEX,
        temporary.path(),
        &[],
        None,
        None,
        &[],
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
fn selects_newest_files_and_leaves_out_old_ones_before_the_file_budget() -> Result<()> {
    let temporary = temporary()?;
    write_rollout_at(temporary.path(), "2025/01/01/old.jsonl", &[])?;
    set_modified(
        &temporary.path().join("2025/01/01/old.jsonl"),
        "2025-01-01T12:00:00Z",
    )?;
    write_rollout_at(temporary.path(), "2026/08/21/middle.jsonl", &[])?;
    write_rollout_at(temporary.path(), "2026/08/22/new.jsonl", &[])?;

    let since = DateTime::parse_from_rfc3339("2026-08-21T00:00:00Z")
        .map_err(|_| HarnessError::InvalidRoot(PathBuf::from("timestamp")))?
        .timestamp_millis();
    let page = rollout_files(
        TranscriptFormat::CodexRollout,
        temporary.path(),
        page_of(1, 100),
        Some(since),
        None,
    )?;
    assert_eq!(page.files, [temporary.path().join("2026/08/22/new.jsonl")]);
    assert!(page.truncated);

    let page = rollout_files(
        TranscriptFormat::CodexRollout,
        temporary.path(),
        page_of(2, 100),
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
fn a_codex_session_written_since_is_selected_whatever_its_folder_date() -> Result<()> {
    let temporary = temporary()?;
    // The last scan ran at 18:00 on the 26th eight hours behind UTC.
    let since = "2026-12-27T02:00:00Z";
    for (rollout, modified) in [
        ("2026/12/26/tonight.jsonl", "2026-12-27T04:00:00Z"),
        ("2026/12/26/earlier.jsonl", "2026-12-26T20:00:00Z"),
        ("2026/12/20/resumed.jsonl", "2026-12-27T03:00:00Z"),
        ("2026/12/20/finished.jsonl", "2026-12-20T10:00:00Z"),
    ] {
        write_rollout_at(temporary.path(), rollout, &[])?;
        set_modified(&temporary.path().join(rollout), modified)?;
    }
    let page = rollout_files(
        CODEX,
        temporary.path(),
        page_of(10, 100),
        Some(millis(since)),
        None,
    )?;
    assert_eq!(
        page.files,
        ["2026/12/26/tonight.jsonl", "2026/12/20/resumed.jsonl"]
            .map(|rollout| temporary.path().join(rollout))
    );
    Ok(())
}

#[test]
fn file_and_event_limits_report_truncation_only_when_data_remains() -> Result<()> {
    let temporary = temporary()?;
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
    let report = observe_activity_page(
        CODEX,
        temporary.path(),
        &[ActivityResource::paths("skill", [skill_path.clone()])],
        None,
        None,
        &[],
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
    let report = observe_activity_page(
        CODEX,
        temporary.path(),
        &[ActivityResource::paths("skill", [skill_path])],
        None,
        None,
        &[],
        limits,
    )?;
    assert_eq!(report.events.len(), 1);
    assert_eq!(
        report.events[0].observed_at_ms,
        millis("2026-08-22T00:00:00Z"),
        "the earlier read fills the one-event page"
    );
    assert!(report.truncated);
    Ok(())
}

#[test]
fn recognizes_structured_path_boundaries_without_prefix_matches() {
    let path = "/tmp/skills/router/SKILL.md";
    let resources = [ActivityResource::paths("router", [PathBuf::from(path)])];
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
        ActivityResource::paths("shared", [shared.clone(), shared.clone()]),
        ActivityResource::paths("other", [other.clone()]),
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
    let resources = [ActivityResource::paths("unicode", [path.clone()])];
    let matcher = ActivityPathMatcher::new(&resources);
    assert_eq!(
        matcher.matched_resource(&format!("cat '{}'", path.to_string_lossy())),
        Some("unicode")
    );
}

#[test]
fn integer_and_text_timestamps_are_read() -> Result<()> {
    let temporary = temporary()?;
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
    let content = format!("{integer_record}\n{string_record}");
    write_rollout_raw(temporary.path(), content.as_bytes())?;

    let report = observe(
        CODEX,
        temporary.path(),
        &[ActivityResource::paths("skill", [skill_path])],
        None,
    )?;
    assert_eq!(report.events.len(), 2);
    assert_eq!(report.events[0].observed_at_ms, millis);
    assert!(report.cycle_complete());
    Ok(())
}

#[test]
fn a_page_stops_at_its_directory_budget_and_the_next_one_goes_on() -> Result<()> {
    for (format, transcripts) in [
        (
            CODEX,
            [
                "2025/12/31/a.jsonl",
                "2026/08/21/b.jsonl",
                "2026/08/22/a.jsonl",
                "2026/08/22/c.jsonl",
            ],
        ),
        (
            TranscriptFormat::ClaudeCodeProjects,
            [
                "a/s.jsonl",
                "a/s/subagents/x.jsonl",
                "a/s/subagents/y.jsonl",
                "a-b/s.jsonl",
            ],
        ),
        (
            TranscriptFormat::CursorAgentTranscripts,
            [
                "p/agent-transcripts/c/c.jsonl",
                "p/agent-transcripts/c/subagents/x.jsonl",
                "p/agent-transcripts/d/d.jsonl",
                "q/agent-transcripts/e/e.jsonl",
            ],
        ),
    ] {
        let temporary = temporary()?;
        for transcript in transcripts {
            write_bytes(temporary.path(), transcript, b"{}\n")?;
        }
        fs::create_dir_all(temporary.path().join("empty/agent-transcripts")).at(temporary.path())?;
        let mut expected = transcripts.map(|path| temporary.path().join(path)).to_vec();
        expected.sort_by(|left, right| right.as_os_str().cmp(left.as_os_str()));
        for (max_files, max_directory_entries) in [(10, 0), (10, 1), (10, 3), (1, 100), (10, 100)] {
            let limits = page_of(max_files, max_directory_entries);
            let mut read = Vec::new();
            let mut continuation = None;
            let mut pages = 0;
            loop {
                let page = rollout_files(
                    format,
                    temporary.path(),
                    limits,
                    None,
                    continuation.as_ref(),
                )?;
                assert!(!page.cycle_incomplete);
                assert_eq!(page.truncated, page.continuation.is_some());
                read.extend(page.files);
                pages += 1;
                assert!(pages <= 20, "{format:?} never ends with {limits:?}");
                continuation = page.continuation;
                if continuation.is_none() {
                    break;
                }
            }
            assert_eq!(read, expected, "{format:?} {limits:?}");
        }
    }
    Ok(())
}

#[test]
fn continuation_eventually_covers_older_files_and_then_discovers_new_evidence() -> Result<()> {
    let temporary = temporary()?;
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
    let resources = [ActivityResource::paths("skill", [skill_path.clone()])];
    let limits = ActivityLimits {
        max_files: 128,
        max_directory_entries: 1_000,
        ..ActivityLimits::default()
    };

    let first =
        observe_activity_page(CODEX, temporary.path(), &resources, None, None, &[], limits)?;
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
    let second = observe_activity_page(
        CODEX,
        temporary.path(),
        &resources,
        None,
        Some(&continuation),
        &[],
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

    let next_cycle =
        observe_activity_page(CODEX, temporary.path(), &resources, None, None, &[], limits)?;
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
fn a_page_reads_only_what_was_written_since_its_cursors() -> Result<()> {
    let temporary = temporary()?;
    let skill_path = temporary.path().join("skill/SKILL.md");
    let call = |id: &str| {
        exec_record(
            "2026-08-22T00:00:00Z",
            id,
            "completed",
            &format!("cat {}", skill_path.to_string_lossy()),
        )
    };
    let rollouts = ["2026/08/22/a.jsonl", "2026/08/22/b.jsonl"];
    for rollout in rollouts {
        let content = format!("{}\n", call(rollout));
        write_bytes(temporary.path(), rollout, content.as_bytes())?;
    }
    let resources = [ActivityResource::paths("skill", [skill_path.clone()])];
    let scan = |cursors: &[ActivityFileCursor]| {
        observe_activity_page(
            CODEX,
            temporary.path(),
            &resources,
            None,
            None,
            cursors,
            ActivityLimits::default(),
        )
    };
    let first = scan(&[])?;
    assert_eq!((first.files_scanned, first.events.len()), (2, 2));

    let unchanged = scan(&first.file_cursors)?;
    assert_eq!((unchanged.files_scanned, unchanged.bytes_scanned), (0, 0));
    assert_eq!(unchanged.file_cursors, first.file_cursors);
    assert!(unchanged.cycle_complete());

    let before = first.bytes_scanned;
    let grown = format!("{}\n{}\n", call(rollouts[1]), call("new"));
    write_bytes(temporary.path(), rollouts[1], grown.as_bytes())?;
    let appended = scan(&first.file_cursors)?;
    assert_eq!((appended.files_scanned, appended.events.len()), (1, 1));
    assert_eq!(before + appended.bytes_scanned, scan(&[])?.bytes_scanned);
    Ok(())
}

#[test]
fn total_byte_pages_resume_at_the_first_unread_file() -> Result<()> {
    let temporary = temporary()?;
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
    let resources = [ActivityResource::paths("skill", [skill_path])];
    let limits = ActivityLimits {
        max_total_bytes: one_file_bytes,
        max_directory_entries: 100,
        ..ActivityLimits::default()
    };

    let mut continuation = None;
    let mut covered = HashSet::new();
    for expected_remaining_pages in (0..3).rev() {
        let report = observe_activity_page(
            CODEX,
            temporary.path(),
            &resources,
            None,
            continuation.as_ref(),
            &[],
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
    let temporary = temporary()?;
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
    let resources = [ActivityResource::paths("skill", [skill_path])];
    let limits = ActivityLimits {
        max_events: 1,
        max_directory_entries: 100,
        ..ActivityLimits::default()
    };

    let mut continuation = None;
    let mut covered = HashSet::new();
    for expected_remaining_pages in (0..3).rev() {
        let report = observe_activity_page(
            CODEX,
            temporary.path(),
            &resources,
            None,
            continuation.as_ref(),
            &[],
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
fn empty_changed_files_do_not_starve_later_files_from_the_file_budget() -> Result<()> {
    let temporary = temporary()?;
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

    let report = observe_activity_changes(
        CODEX,
        temporary.path(),
        &[ActivityResource::paths("skill", [skill_path])],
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
fn changed_file_scan_stops_at_its_byte_bound_after_the_first_file() -> Result<()> {
    let temporary = temporary()?;
    let skill_path = temporary.path().join("skill/SKILL.md");
    let changed = [0, 1, 2].map(|index| PathBuf::from(format!("2026/08/22/rollout-{index}.jsonl")));
    for (index, path) in changed.iter().enumerate() {
        write_rollout_at(
            temporary.path(),
            path.to_str().unwrap_or_default(),
            &[exec_record(
                "2026-08-22T00:00:00Z",
                &format!("call-{index}"),
                "completed",
                &format!("cat {}", skill_path.to_string_lossy()),
            )],
        )?;
    }
    let first = temporary.path().join(&changed[0]);
    let one_file = fs::metadata(&first)
        .map_err(|source| HarnessError::Io {
            path: first,
            source,
        })?
        .len();
    let resources = [ActivityResource::paths("skill", [skill_path])];
    for (max_total_bytes, scanned) in [
        (one_file - 1, 1),
        (one_file * 2 - 1, 1),
        (one_file * 2, 2),
        (one_file * 3, 3),
    ] {
        let report = observe_activity_changes(
            CODEX,
            temporary.path(),
            &resources,
            None,
            &changed,
            &[],
            ActivityLimits {
                max_total_bytes,
                ..ActivityLimits::default()
            },
        )?;
        assert_eq!(
            (report.files_scanned, report.truncated),
            (scanned, scanned < 3),
            "{max_total_bytes} bytes"
        );
    }
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|source| HarnessError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// One transcript or folder that can't be read leaves the others to be read, and the report
/// says that something was left out: neither loses its loads without a word.
#[cfg(unix)]
#[test]
fn a_transcript_or_folder_that_cannot_be_read_leaves_the_rest() -> Result<()> {
    let skill = "/skills/review/SKILL.md";
    let resources = [ActivityResource::paths("review", [PathBuf::from(skill)])];
    let load = |turn: &str| {
        exec_record(
            "2026-08-22T00:00:00Z",
            turn,
            "completed",
            &format!("cat {skill}"),
        )
    };
    let blocked = "2026/08/21/blocked.jsonl";
    for unreadable in [blocked, "2026/08/21"] {
        let temporary = temporary()?;
        write_rollout_at(temporary.path(), "2026/08/22/a.jsonl", &[load("a")])?;
        write_rollout_at(temporary.path(), blocked, &[load("blocked")])?;
        write_rollout_at(temporary.path(), "2026/08/20/b.jsonl", &[load("b")])?;
        set_mode(&temporary.path().join(unreadable), 0o000)?;
        let page = observe_activity_page(
            CODEX,
            temporary.path(),
            &resources,
            None,
            None,
            &[],
            ActivityLimits::default(),
        );
        let changes = observe_activity_changes(
            CODEX,
            temporary.path(),
            &resources,
            None,
            &["2026/08/22/a.jsonl", blocked, "2026/08/20/b.jsonl"].map(PathBuf::from),
            &[],
            ActivityLimits::default(),
        );
        set_mode(&temporary.path().join(unreadable), 0o755)?;
        for report in [page?, changes?] {
            assert_eq!(report.events.len(), 2, "{unreadable}: {report:?}");
            assert!(!report.cycle_complete(), "{unreadable}: {report:?}");
            assert_eq!(report.continuation, None, "{unreadable}: {report:?}");
        }
    }
    Ok(())
}

/// The transcripts folder itself can't be read: nothing is known, so nothing is reported.
#[cfg(unix)]
#[test]
fn a_scan_fails_on_a_root_it_cannot_read() -> Result<()> {
    let temporary = temporary()?;
    let root = temporary.path().join("sessions");
    write_rollout_at(&root, ROLLOUT, &[])?;
    set_mode(&root, 0o000)?;
    let scanned = observe_activity_page(
        CODEX,
        &root,
        &[],
        None,
        None,
        &[],
        ActivityLimits::default(),
    );
    set_mode(&root, 0o755)?;
    assert!(
        matches!(
            &scanned,
            Err(HarnessError::Io { path, source })
                if *path == root.join("")
                    && source.kind() == std::io::ErrorKind::PermissionDenied
        ),
        "{scanned:?}"
    );
    Ok(())
}

#[test]
fn changed_file_scan_skips_rollouts_that_no_longer_exist() -> Result<()> {
    let temporary = temporary()?;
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

    let report = observe_activity_changes(
        CODEX,
        temporary.path(),
        &[ActivityResource::paths("skill", [skill_path])],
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

    let temporary = temporary()?;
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

    let report = observe_activity_changes(
        CODEX,
        temporary.path(),
        &[ActivityResource::paths("skill", [skill_path])],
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

    let temporary = temporary()?;
    let relative = PathBuf::from(ROLLOUT);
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
    let resources = [ActivityResource::paths("skill", [skill_path])];
    let first = observe_activity_changes(
        CODEX,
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
    let second = observe_activity_changes(
        CODEX,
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
fn changed_file_scan_resets_after_truncation() -> Result<()> {
    use std::io::Write;

    let temporary = temporary()?;
    let relative = PathBuf::from(ROLLOUT);
    let skill_path = temporary.path().join("skill/SKILL.md");
    let resources = [ActivityResource::paths("skill", [skill_path.clone()])];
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
    let first = observe_activity_changes(
        CODEX,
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
    let second = observe_activity_changes(
        CODEX,
        temporary.path(),
        &resources,
        None,
        &[relative],
        &first.file_cursors,
        ActivityLimits::default(),
    )?;
    assert_eq!(second.events.len(), 1);
    assert_eq!(
        second.events[0].observed_at_ms,
        millis("2026-08-22T01:00:00Z"),
        "the truncated rollout is read again from its new content"
    );
    assert!(second.bytes_scanned > 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn accepted_rollout_open_rejects_a_symlink() -> Result<()> {
    use std::os::unix::fs::symlink;

    let temporary = temporary()?;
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
    let opened = open_rollout_file(temporary.path(), &link, identity);
    assert!(
        matches!(&opened, Err(HarnessError::Io { source, .. }) if source.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())),
        "{opened:?}"
    );
    Ok(())
}

#[test]
fn codex_rollout_reports_one_session_started_at_its_session_meta() -> Result<()> {
    let temporary = temporary()?;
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
        DateTime::parse_from_rfc3339(value).map_or_default(|parsed| parsed.timestamp_millis())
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
    let first = observe(CODEX, temporary.path(), &[], None)?;
    assert!(first.events.is_empty());
    assert_eq!(first.sessions, expected);
    let again = observe(CODEX, temporary.path(), &[], None)?;
    assert_eq!(
        again.sessions, expected,
        "a full rescan reports each rollout once more under the same path"
    );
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

#[test]
fn a_codex_session_offers_the_skills_its_skills_section_lists() -> Result<()> {
    let temporary = temporary()?;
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
    let report = observe(
        CODEX,
        temporary.path(),
        &[
            ActivityResource::paths("router-id", [codex_skills.join("router/SKILL.md")]),
            ActivityResource::paths("xlsx-id", [agents_skills.join("xlsx/SKILL.md")]),
        ],
        None,
    )?;
    assert_eq!(
        report
            .offers
            .iter()
            .map(|offer| (offer.relative_path.as_str(), offer.resource_key.as_str()))
            .collect::<Vec<_>>(),
        [(ROLLOUT, "router-id"), (ROLLOUT, "xlsx-id"),]
    );
    assert!(
        report.events.is_empty(),
        "offering a Skill is not loading it"
    );
    Ok(())
}
