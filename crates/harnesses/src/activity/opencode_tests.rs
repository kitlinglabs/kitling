//! The `OpenCode` database fixture follows the `session_v2`, `session_message` and `session_part`
//! tables in `OpenCode`'s `packages/core/src/session/sql.ts` (anomalyco/opencode, `dev`, read
//! 2026-11-20). It has not been checked against a database `OpenCode` wrote.

use super::opencode_database::{OpenCodeLimits, observe_opencode_database};
use super::*;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::Path;

const SCHEMA: &str = "
CREATE TABLE session_v2 (
    id TEXT PRIMARY KEY, parent_id TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
);
CREATE TABLE session_message (
    id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL, seq INTEGER NOT NULL,
    time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
);
CREATE TABLE session_part (
    message_id TEXT NOT NULL, session_id TEXT NOT NULL, ordinal INTEGER NOT NULL,
    type TEXT NOT NULL, call_id TEXT, time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (message_id, ordinal)
);
PRAGMA journal_mode = WAL;
";

struct Fixture {
    _directory: tempfile::TempDir,
    database: PathBuf,
    connection: Connection,
}

fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("temporary dir: {error}"));
    let database = directory.path().join("opencode.db");
    let connection =
        Connection::open(&database).unwrap_or_else(|error| panic!("open fixture: {error}"));
    connection
        .execute_batch(SCHEMA)
        .unwrap_or_else(|error| panic!("fixture schema: {error}"));
    Fixture {
        _directory: directory,
        database,
        connection,
    }
}

impl Fixture {
    fn session(&self, id: &str, parent: Option<&str>, at_ms: i64) {
        self.connection
            .execute(
                "INSERT INTO session_v2 VALUES (?1, ?2, ?3, ?3)",
                params![id, parent, at_ms],
            )
            .unwrap_or_else(|error| panic!("insert session: {error}"));
    }

    fn part(&self, message: &str, ordinal: i64, at_ms: i64, data: &Value) {
        self.connection
            .execute(
                "INSERT INTO session_part VALUES (?1, 's1', ?2, 'tool', 'call', ?3, ?3, ?4)",
                params![message, ordinal, at_ms, data.to_string()],
            )
            .unwrap_or_else(|error| panic!("insert part: {error}"));
    }

    fn message(&self, id: &str, kind: &str, at_ms: i64, data: &Value) {
        self.connection
            .execute(
                "INSERT INTO session_message VALUES (?1, 's1', ?2, 0, ?3, ?3, ?4)",
                params![id, kind, at_ms, data.to_string()],
            )
            .unwrap_or_else(|error| panic!("insert message: {error}"));
    }
}

fn skill(resource_key: &str, directory: &Path, name: &str) -> ActivityResource {
    ActivityResource {
        skill_names: vec![name.to_owned()],
        ..ActivityResource::skill_dir(resource_key, directory)
    }
}

fn tool(name: &str, status: &str, input: &Value, metadata: &Value) -> Value {
    json!({
        "type": "tool",
        "id": "call",
        "name": name,
        "state": {"status": status, "input": input, "content": [], "metadata": metadata},
        "time": {"created": 1, "ran": 2, "completed": 3}
    })
}

fn observe(
    fixture: &Fixture,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
) -> ActivityReport {
    observe_opencode_database(
        &fixture.database,
        resources,
        since_ms,
        OpenCodeLimits::default(),
    )
    .unwrap_or_else(|error| panic!("observe: {error}"))
    .report
}

#[test]
fn top_level_sessions_count_and_child_sessions_do_not() {
    let fixture = fixture();
    fixture.session("s1", None, 1_000);
    fixture.session("s2", Some("s1"), 1_100);
    fixture.session("old", None, 10);

    let report = observe(&fixture, &[], Some(500));

    assert_eq!(
        report.sessions,
        vec![ActivitySession {
            relative_path: "session/s1".to_owned(),
            started_at_ms: 1_000,
        }]
    );
}

#[test]
fn a_completed_skill_tool_call_is_a_confirmed_load_at_its_own_time() {
    let fixture = fixture();
    let directory = PathBuf::from("/home/me/.config/opencode/skills/review");
    let resources = [skill("review", &directory, "review")];
    fixture.part(
        "m1",
        0,
        2_000,
        &tool(
            "skill",
            "completed",
            &json!({"id": "review"}),
            &json!({"name": "Review", "directory": directory}),
        ),
    );
    // Still running, or failed: not a load.
    fixture.part(
        "m1",
        1,
        2_100,
        &tool(
            "skill",
            "running",
            &json!({"id": "review"}),
            &json!({"directory": directory}),
        ),
    );
    fixture.part(
        "m1",
        2,
        2_200,
        &tool("skill", "error", &json!({"id": "review"}), &json!({})),
    );

    let report = observe(&fixture, &resources, None);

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
    assert_eq!(
        loads,
        vec![(
            "review",
            2_000,
            ActivityConfidence::Confirmed,
            ActivityDetectionMethod::OpenCodeSkillTool,
        )]
    );
}

#[test]
fn a_skill_without_a_directory_matches_by_its_id() {
    let fixture = fixture();
    let resources = [skill("review", Path::new("/elsewhere/review"), "review")];
    fixture.part(
        "m1",
        0,
        2_000,
        &tool(
            "skill",
            "completed",
            &json!({"id": "review"}),
            &json!({"directory": "skill://review"}),
        ),
    );

    let report = observe(&fixture, &resources, None);

    assert_eq!(report.events.len(), 1);
    assert_eq!(
        report.events[0].detection_method,
        ActivityDetectionMethod::OpenCodeSkillTool
    );
}

#[test]
fn reading_a_skill_file_is_an_inferred_load() {
    let fixture = fixture();
    let directory = PathBuf::from("/home/me/.claude/skills/effect");
    fixture.part(
        "m1",
        0,
        3_000,
        &tool(
            "read",
            "completed",
            &json!({"path": directory.join("SKILL.md")}),
            &json!({}),
        ),
    );
    fixture.part(
        "m1",
        1,
        3_100,
        &tool("grep", "completed", &json!({"path": directory}), &json!({})),
    );

    let report = observe(&fixture, &[skill("effect", &directory, "effect")], None);

    assert_eq!(report.events.len(), 1);
    assert_eq!(report.events[0].confidence, ActivityConfidence::Inferred);
    assert_eq!(
        report.events[0].detection_method,
        ActivityDetectionMethod::OpenCodeReadToolPath
    );
}

#[test]
fn a_skill_the_user_invoked_is_a_confirmed_load() {
    let fixture = fixture();
    fixture.message(
        "msg1",
        "skill",
        4_000,
        &json!({"skill": "review", "name": "Review", "text": "secret", "time": {"created": 4_000}}),
    );
    fixture.message("msg2", "user", 4_100, &json!({"text": "review this"}));

    let report = observe(
        &fixture,
        &[skill("review", Path::new("/x/review"), "review")],
        None,
    );

    assert_eq!(report.events.len(), 1);
    assert_eq!(report.events[0].observed_at_ms, 4_000);
    assert_eq!(
        report.events[0].detection_method,
        ActivityDetectionMethod::OpenCodeSkillCommand
    );
}

#[test]
fn reading_again_reports_the_same_keys_and_skips_rows_before_since() {
    let fixture = fixture();
    let directory = PathBuf::from("/x/review");
    let resources = [skill("review", &directory, "review")];
    let call = tool(
        "skill",
        "completed",
        &json!({"id": "review"}),
        &json!({"directory": directory}),
    );
    fixture.part("m1", 0, 1_000, &call);
    fixture.part("m2", 0, 5_000, &call);

    let first = observe(&fixture, &resources, None);
    let again = observe(&fixture, &resources, None);
    let later = observe(&fixture, &resources, Some(2_000));

    assert_eq!(first.events, again.events);
    assert_eq!(first.events.len(), 2);
    assert_eq!(later.events.len(), 1);
    assert_eq!(later.events[0].observed_at_ms, 5_000);
}

#[test]
fn a_bounded_scan_reports_where_the_next_one_resumes() {
    let fixture = fixture();
    let directory = PathBuf::from("/x/review");
    let resources = [skill("review", &directory, "review")];
    let call = tool(
        "skill",
        "completed",
        &json!({"id": "review"}),
        &json!({"directory": directory}),
    );
    for (index, at_ms) in [1_000, 2_000, 3_000].into_iter().enumerate() {
        fixture.part(&format!("m{index}"), 0, at_ms, &call);
    }

    let scan = observe_opencode_database(
        &fixture.database,
        &resources,
        None,
        OpenCodeLimits {
            max_rows: 2,
            ..OpenCodeLimits::default()
        },
    )
    .unwrap_or_else(|error| panic!("observe: {error}"));

    assert!(scan.report.truncated);
    assert_eq!(scan.resume_from_ms, Some(2_000));
    assert_eq!(scan.report.events.len(), 2);
}

#[test]
fn a_database_without_the_session_tables_is_an_error() {
    let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("temporary dir: {error}"));
    let database = directory.path().join("opencode.db");
    Connection::open(&database)
        .and_then(|connection| connection.execute_batch("CREATE TABLE session (id TEXT);"))
        .unwrap_or_else(|error| panic!("old schema: {error}"));

    let observed = observe_opencode_database(&database, &[], None, OpenCodeLimits::default());
    assert!(
        matches!(&observed, Err(rusqlite::Error::SqliteFailure(_, Some(message))) if message == "no such table: session_v2"),
        "{:?}",
        observed.err()
    );
}
