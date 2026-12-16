//! Synthetic SQLite and protobuf fixtures matching Antigravity CLI 1.5.30 and
//! Antigravity App 2.40.0 (`conversation_summaries.db` and `conversations/<id>.db`).

use super::antigravity_database::{
    ANTIGRAVITY_SUMMARIES_FILE, AntigravityLimits, observe_antigravity_database,
};
use super::*;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

const SUMMARIES_SCHEMA: &str = "
CREATE TABLE conversation_summaries (
    conversation_id TEXT,
    parent_conversation_id TEXT NOT NULL DEFAULT '',
    nesting_depth INTEGER NOT NULL DEFAULT 0,
    last_modified_time DATETIME NOT NULL,
    last_user_input_time DATETIME NOT NULL,
    app_data_dir TEXT NOT NULL DEFAULT ''
);
";

const STEPS_SCHEMA: &str = "
CREATE TABLE steps (
    idx INTEGER PRIMARY KEY,
    step_type INTEGER NOT NULL DEFAULT 0,
    status INTEGER NOT NULL DEFAULT 0,
    metadata BLOB,
    step_payload BLOB,
    step_format INTEGER NOT NULL DEFAULT 0
);
";

struct Fixture {
    _directory: tempfile::TempDir,
    data_dir: PathBuf,
    summaries: Connection,
}

impl Fixture {
    fn new(folder_name: &str) -> Self {
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("tempdir: {error}"));
        let data_dir = directory.path().join(folder_name);
        fs::create_dir_all(data_dir.join("conversations"))
            .unwrap_or_else(|error| panic!("create conversations dir: {error}"));
        let summaries = Connection::open(data_dir.join(ANTIGRAVITY_SUMMARIES_FILE))
            .unwrap_or_else(|error| panic!("open summaries: {error}"));
        summaries
            .execute_batch(SUMMARIES_SCHEMA)
            .unwrap_or_else(|error| panic!("summaries schema: {error}"));
        Self {
            _directory: directory,
            data_dir,
            summaries,
        }
    }

    fn summary(
        &self,
        id: &str,
        parent: &str,
        depth: i64,
        modified: &str,
        user_input: &str,
        app_data_dir: &str,
    ) {
        self.summaries
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, parent, depth, modified, user_input, app_data_dir],
            )
            .unwrap_or_else(|error| panic!("insert summary: {error}"));
    }

    fn conversation(&self, id: &str) -> Connection {
        let conn = Connection::open(self.data_dir.join("conversations").join(format!("{id}.db")))
            .unwrap_or_else(|error| panic!("open conversation db: {error}"));
        conn.execute_batch(STEPS_SCHEMA)
            .unwrap_or_else(|error| panic!("steps schema: {error}"));
        conn
    }
}

fn push_varint(buf: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        buf.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn push_field_bytes(buf: &mut Vec<u8>, field: u32, payload: &[u8]) {
    push_varint(buf, (u64::from(field) << 3) | 2);
    push_varint(buf, payload.len() as u64);
    buf.extend_from_slice(payload);
}

fn push_field_varint(buf: &mut Vec<u8>, field: u32, value: u64) {
    push_varint(buf, u64::from(field) << 3);
    push_varint(buf, value);
}

fn encode_metadata(seconds: u64, nanos: u64, tool_call: Option<(&str, &str, &Value)>) -> Vec<u8> {
    let mut ts = Vec::new();
    push_field_varint(&mut ts, 1, seconds);
    push_field_varint(&mut ts, 2, nanos);
    let mut meta = Vec::new();
    push_field_bytes(&mut meta, 1, &ts);
    if let Some((call_id, name, args)) = tool_call {
        let mut tc = Vec::new();
        push_field_bytes(&mut tc, 1, call_id.as_bytes());
        push_field_bytes(&mut tc, 2, name.as_bytes());
        push_field_bytes(&mut tc, 3, args.to_string().as_bytes());
        push_field_bytes(&mut meta, 4, &tc);
    }
    meta
}

fn insert_step(conn: &Connection, idx: i64, status: i64, metadata: &[u8]) {
    conn.execute(
        "INSERT INTO steps (idx, step_type, status, metadata, step_format) VALUES (?1, 132, ?2, ?3, 0)",
        params![idx, status, metadata],
    )
    .unwrap_or_else(|error| panic!("insert step: {error}"));
}

fn skill(resource_key: &str, directory: &Path) -> ActivityResource {
    ActivityResource::skill_dir(resource_key, directory)
}

fn agent(resource_key: &str, name: &str) -> ActivityResource {
    ActivityResource {
        resource_key: resource_key.to_owned(),
        native_paths: Vec::new(),
        agent_names: vec![name.to_owned()],
        skill_names: Vec::new(),
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn antigravity_database_reads_top_level_sessions_read_file_and_subagent_calls() {
    let fixture = Fixture::new("antigravity-cli");
    let skill_dir = PathBuf::from("/Users/test/.gemini/config/skills/rust-best-practices");
    let resources = vec![
        skill("skill:rust-best-practices", &skill_dir),
        agent("agent:auditor", "auditor"),
    ];

    fixture.summary(
        "conv-main",
        "",
        0,
        "2026-12-07 03:50:41.170000+00:00",
        "2026-12-07 03:50:32.000000+00:00",
        "antigravity-cli",
    );
    // Subagent conversation must not be counted as a top-level session.
    fixture.summary(
        "conv-child",
        "conv-main",
        1,
        "2026-12-07 03:50:40.000000+00:00",
        "2026-12-07 03:50:35.000000+00:00",
        "antigravity-cli",
    );
    // Mirrored summary owned by the other Antigravity data folder must be skipped.
    fixture.summary(
        "conv-from-app",
        "",
        0,
        "2026-12-07 03:50:42.000000+00:00",
        "2026-12-07 03:50:42.000000+00:00",
        "antigravity",
    );

    let conv = fixture.conversation("conv-main");
    insert_step(
        &conv,
        0,
        3,
        &encode_metadata(
            1_796_615_430,
            250_000_000,
            Some((
                "call_1",
                "read_file",
                &json!({ "Path": "/Users/test/.gemini/config/skills/rust-best-practices/SKILL.md" }),
            )),
        ),
    );
    // Unfinished step (status != 3) must be ignored.
    insert_step(
        &conv,
        1,
        7,
        &encode_metadata(
            1_796_615_432,
            0,
            Some((
                "call_2",
                "read_file",
                &json!({ "Path": "/Users/test/.gemini/config/skills/rust-best-practices/SKILL.md" }),
            )),
        ),
    );
    // Completed invoke_subagent matches agent name.
    insert_step(
        &conv,
        2,
        3,
        &encode_metadata(
            1_796_615_435,
            500_000_000,
            Some((
                "call_3",
                "invoke_subagent",
                &json!({ "TypeName": "auditor", "Role": "Auditor" }),
            )),
        ),
    );
    // Corrupt metadata blob is ignored safely without failing the scan.
    insert_step(&conv, 3, 3, &[0xff, 0xff, 0xff, 0xff]);

    let scan = observe_antigravity_database(
        &fixture.data_dir,
        &resources,
        None,
        None,
        AntigravityLimits::default(),
    )
    .unwrap_or_else(|error| panic!("scan: {error}"));

    assert!(scan.resume_from_ms.is_none());
    assert_eq!(scan.report.sessions.len(), 1);
    assert_eq!(
        scan.report.sessions[0].relative_path,
        "conversation/conv-main"
    );
    assert_eq!(scan.report.sessions[0].started_at_ms, 1_796_615_430_250);

    let observed: Vec<_> = scan
        .report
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
        .collect();
    assert_eq!(
        observed,
        [
            (
                "skill:rust-best-practices",
                1_796_615_430_250,
                ActivityConfidence::Inferred,
                ActivityDetectionMethod::AntigravityReadToolPath,
            ),
            (
                "agent:auditor",
                1_796_615_435_500,
                ActivityConfidence::Confirmed,
                ActivityDetectionMethod::AntigravitySubagentTool,
            ),
        ]
    );
}

#[test]
fn antigravity_database_bounds_conversations_and_resumes_from_last_modified() {
    let fixture = Fixture::new("antigravity");
    fixture.summary(
        "conv-1",
        "",
        0,
        "2026-12-07 01:00:00.000000+00:00",
        "2026-12-07 01:00:00.000000+00:00",
        "antigravity",
    );
    fixture.summary(
        "conv-2",
        "",
        0,
        "2026-12-07 02:00:00.000000+00:00",
        "2026-12-07 02:00:00.000000+00:00",
        "antigravity",
    );

    let limits = AntigravityLimits {
        max_conversations: 1,
        ..AntigravityLimits::default()
    };
    let first = observe_antigravity_database(&fixture.data_dir, &[], None, None, limits)
        .unwrap_or_else(|error| panic!("first scan: {error}"));
    assert!(first.report.truncated);
    assert!(first.resume_from_ms.is_some());
    assert_eq!(first.report.sessions.len(), 1);
    assert_eq!(
        first.report.sessions[0].relative_path,
        "conversation/conv-1"
    );

    let second = observe_antigravity_database(
        &fixture.data_dir,
        &[],
        first.resume_from_ms.map(|ms| ms + 1),
        None,
        limits,
    )
    .unwrap_or_else(|error| panic!("second scan: {error}"));
    assert!(!second.report.truncated);
    assert!(second.resume_from_ms.is_none());
    assert_eq!(second.report.sessions.len(), 1);
    assert_eq!(
        second.report.sessions[0].relative_path,
        "conversation/conv-2"
    );
}

const REVIEW_SKILL_DIR: &str = "/Users/test/.gemini/config/skills/review";

/// Step metadata of a completed-or-not `read_file` call on the review Skill's `SKILL.md`.
fn review_read(call_id: &str, seconds: u64) -> Vec<u8> {
    encode_metadata(
        seconds,
        0,
        Some((
            call_id,
            "read_file",
            &json!({ "Path": format!("{REVIEW_SKILL_DIR}/SKILL.md") }),
        )),
    )
}

fn observed_times(scan: &DatabaseScan) -> Vec<(&str, i64)> {
    scan.report
        .events
        .iter()
        .map(|event| (event.resource_key.as_str(), event.observed_at_ms))
        .collect()
}

/// Seconds of `2026-12-07 03:50:30 UTC`, when the steps below start.
const STEP_SECONDS: u64 = 1_796_615_430;

#[test]
fn a_step_that_finishes_after_a_scan_is_counted_by_the_next_scan() {
    let fixture = Fixture::new("antigravity");
    let resources = vec![skill("skill:review", Path::new(REVIEW_SKILL_DIR))];
    fixture.summary(
        "conv-1",
        "",
        0,
        "2026-12-07 03:50:40.000000+00:00",
        "2026-12-07 03:50:30.000000+00:00",
        "antigravity",
    );
    let conversation = fixture.conversation("conv-1");
    // Still running (any status but done) when the first scan reads it.
    insert_step(&conversation, 0, 7, &review_read("call_1", STEP_SECONDS));
    let first = observe_antigravity_database(
        &fixture.data_dir,
        &resources,
        None,
        None,
        AntigravityLimits::default(),
    )
    .unwrap_or_else(|error| panic!("first scan: {error}"));
    assert_eq!(observed_times(&first), []);

    // It finishes after the first scan; the step keeps its start time.
    conversation
        .execute("UPDATE steps SET status = 3 WHERE idx = 0", [])
        .unwrap_or_else(|error| panic!("finish step: {error}"));
    fixture
        .summaries
        .execute(
            "UPDATE conversation_summaries SET last_modified_time = ?1",
            params!["2026-12-07 03:51:00.000000+00:00"],
        )
        .unwrap_or_else(|error| panic!("touch summary: {error}"));
    let first_scan_ms = 1_796_615_450_000;
    let second = observe_antigravity_database(
        &fixture.data_dir,
        &resources,
        Some(first_scan_ms),
        None,
        AntigravityLimits::default(),
    )
    .unwrap_or_else(|error| panic!("second scan: {error}"));

    assert_eq!(
        observed_times(&second),
        [("skill:review", 1_796_615_430_000)]
    );
}

#[test]
fn a_resumed_scan_counts_steps_older_than_where_it_resumes() {
    let fixture = Fixture::new("antigravity");
    let resources = vec![skill("skill:review", Path::new(REVIEW_SKILL_DIR))];
    for (id, modified) in [
        ("conv-1", "2026-12-07 03:51:00.000000+00:00"),
        ("conv-2", "2026-12-07 03:52:00.000000+00:00"),
        ("conv-3", "2026-12-07 03:53:00.000000+00:00"),
    ] {
        fixture.summary(id, "", 0, modified, modified, "antigravity");
    }
    // The last conversation began before the first scan stopped, at 03:52.
    let conversation = fixture.conversation("conv-3");
    insert_step(&conversation, 0, 3, &review_read("call_1", STEP_SECONDS));
    let limits = AntigravityLimits {
        max_conversations: 2,
        ..AntigravityLimits::default()
    };

    let first = observe_antigravity_database(&fixture.data_dir, &resources, None, None, limits)
        .unwrap_or_else(|error| panic!("first scan: {error}"));
    assert_eq!(first.resume_from_ms, Some(1_796_615_520_000));
    assert_eq!(observed_times(&first), []);
    let second = observe_antigravity_database(
        &fixture.data_dir,
        &resources,
        first.resume_from_ms,
        None,
        limits,
    )
    .unwrap_or_else(|error| panic!("second scan: {error}"));

    assert_eq!(second.resume_from_ms, None);
    assert_eq!(
        observed_times(&second),
        [("skill:review", 1_796_615_430_000)]
    );
}

/// Antigravity writes Go's zero time (`0001-01-01`) for a time it never recorded. That is no
/// time at all: a session never starts in year 1, and the usage contract rejects any time before
/// the Unix epoch, which would fail the whole scan.
#[test]
fn a_zero_time_is_no_time() {
    const ZERO: &str = "0001-01-01 00:00:00+00:00";
    let fixture = Fixture::new("antigravity");
    let modified = "2026-12-07 03:51:00.000000+00:00";
    fixture.summary("no-input", "", 0, modified, ZERO, "antigravity");
    fixture.summary("never-modified", "", 0, ZERO, ZERO, "antigravity");

    let scan = observe_antigravity_database(
        &fixture.data_dir,
        &[],
        None,
        None,
        AntigravityLimits::default(),
    )
    .unwrap_or_else(|error| panic!("scan: {error}"));

    assert_eq!(
        scan.report.sessions,
        [ActivitySession {
            relative_path: "conversation/no-input".to_owned(),
            started_at_ms: 1_796_615_460_000,
        }]
    );
}

#[test]
fn steps_before_the_history_start_are_not_counted() {
    let fixture = Fixture::new("antigravity");
    let resources = vec![skill("skill:review", Path::new(REVIEW_SKILL_DIR))];
    let modified = "2026-12-07 03:51:00.000000+00:00";
    fixture.summary("conv-1", "", 0, modified, modified, "antigravity");
    let conversation = fixture.conversation("conv-1");
    insert_step(&conversation, 0, 3, &review_read("call_1", STEP_SECONDS));
    insert_step(
        &conversation,
        1,
        3,
        &review_read("call_2", STEP_SECONDS + 10),
    );

    let scan = observe_antigravity_database(
        &fixture.data_dir,
        &resources,
        None,
        Some(1_796_615_435_000),
        AntigravityLimits::default(),
    )
    .unwrap_or_else(|error| panic!("scan: {error}"));

    assert_eq!(observed_times(&scan), [("skill:review", 1_796_615_440_000)]);
}

#[test]
fn a_long_conversation_reads_its_newest_steps_and_reports_the_rest_unread() {
    let fixture = Fixture::new("antigravity");
    let resources = vec![skill("skill:review", Path::new(REVIEW_SKILL_DIR))];
    let modified = "2026-12-07 03:51:00.000000+00:00";
    fixture.summary("conv-1", "", 0, modified, modified, "antigravity");
    let conversation = fixture.conversation("conv-1");
    for idx in 0..3_u64 {
        let idx_value = i64::try_from(idx).unwrap_or_else(|error| panic!("idx: {error}"));
        insert_step(
            &conversation,
            idx_value,
            3,
            &review_read(&format!("call_{idx}"), STEP_SECONDS + idx),
        );
    }
    let limits = AntigravityLimits {
        max_steps_per_conversation: 2,
        ..AntigravityLimits::default()
    };

    let scan = observe_antigravity_database(&fixture.data_dir, &resources, None, None, limits)
        .unwrap_or_else(|error| panic!("scan: {error}"));

    assert_eq!(
        observed_times(&scan),
        [
            ("skill:review", 1_796_615_431_000),
            ("skill:review", 1_796_615_432_000),
        ]
    );
    assert!(scan.report.truncated);
    // Reading again from a later time would read the same steps: nothing to resume.
    assert_eq!(scan.resume_from_ms, None);
    // The session still starts at its first step.
    assert_eq!(scan.report.sessions[0].started_at_ms, 1_796_615_430_000);
}
