//! `OpenCode` session database reading.
//!
//! `OpenCode` keeps its history in SQLite (`opencode.db` in its data folder, WAL mode), not in
//! transcript files. The tables read here follow `packages/core/src/session/sql.ts` in
//! anomalyco/opencode (`dev`, read 2026-11-20); no database written by `OpenCode` was available
//! to check them against. Only these columns are read:
//!
//! - `session_v2`: a row with no `parent_id` is one top-level session, started at
//!   `time_created` (epoch milliseconds). Child rows are subagent sessions.
//! - `session_part`: a completed `skill` tool call is confirmed evidence, matched by the skill's
//!   folder (`state.metadata.directory`), else by its id (`state.input.id`, the folder name). A
//!   completed `read` call whose `state.input.path` is a registered native path is inferred.
//! - `session_message`: a `skill` message is a skill the user invoked, matched by its id.
//!
//! Every load carries its row's `time_created`. Rows are read in `time_updated` order from
//! `since_ms`, so a call that completes after a scan is read by the next one, and each row's
//! identity (message and ordinal, or message id) keys its event, so a row read twice counts
//! once. Nothing lists the skills a session offered, so availability is inferred. The database
//! is opened read-only; no message text or tool output is read.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, params};

use super::path_matcher::{ActivityPathMatcher, NameMatcher};
use super::rollout_files::sort_events;
use super::{
    ActivityConfidence, ActivityDetectionMethod, ActivityEvent, ActivityReport, ActivityResource,
    ActivitySession,
};
use crate::fingerprint::sha256;

/// The database file in `OpenCode`'s data folder. Other release channels name it
/// `opencode-<channel>.db`, and `OPENCODE_DB` can move it; neither is followed.
pub const OPENCODE_DATABASE_FILE: &str = "opencode.db";

/// How long a read waits for `OpenCode`'s write lock before the scan reports the source
/// unreadable and is retried.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Bounds for one database scan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpenCodeLimits {
    /// Most rows read from each table; a scan that reaches it resumes where it stopped.
    pub max_rows: u32,
}

impl Default for OpenCodeLimits {
    fn default() -> Self {
        Self { max_rows: 20_000 }
    }
}

/// One database scan.
#[derive(Debug)]
pub struct OpenCodeScan {
    /// Loads and sessions read. Sessions are keyed `session/<id>`; offers are always empty.
    pub report: ActivityReport,
    /// When the scan stopped at [`OpenCodeLimits::max_rows`], the time the next scan reads from.
    pub resume_from_ms: Option<i64>,
}

/// Reads the sessions and loads `OpenCode` recorded at or after `since_ms`.
///
/// # Errors
///
/// Returns the SQLite error when the database cannot be opened read-only, is locked past the
/// busy timeout, or lacks the session tables (an `OpenCode` release older than the one read).
pub fn observe_opencode_database(
    database: &Path,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
    limits: OpenCodeLimits,
) -> rusqlite::Result<OpenCodeScan> {
    let connection = Connection::open_with_flags(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    let since = since_ms.unwrap_or(i64::MIN);
    let paths = ActivityPathMatcher::new(resources);
    let names = NameMatcher::skills(resources);
    let mut scan = Scan::default();
    read_sessions(&connection, since, limits, &mut scan)?;
    read_tool_parts(&connection, since, limits, &paths, &names, &mut scan)?;
    read_skill_messages(&connection, since, limits, &names, &mut scan)?;
    Ok(scan.finish())
}

/// Top-level sessions started at or after `since`.
fn read_sessions(
    connection: &Connection,
    since: i64,
    limits: OpenCodeLimits,
    scan: &mut Scan,
) -> rusqlite::Result<()> {
    let mut sessions = connection.prepare(
        "SELECT id, time_created FROM session_v2
         WHERE parent_id IS NULL AND time_created >= ?1
         ORDER BY time_created, id LIMIT ?2",
    )?;
    let rows = sessions.query_map(params![since, limits.max_rows], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut read = 0;
    let mut last = None;
    for row in rows {
        let (id, started_at_ms) = row?;
        read += 1;
        last = Some(started_at_ms);
        scan.sessions.push(ActivitySession {
            relative_path: format!("session/{id}"),
            started_at_ms,
        });
    }
    scan.bounded(read, last, limits);
    Ok(())
}

/// Completed `skill` and `read` tool calls updated at or after `since`.
fn read_tool_parts<'resources>(
    connection: &Connection,
    since: i64,
    limits: OpenCodeLimits,
    paths: &ActivityPathMatcher<'resources>,
    names: &NameMatcher<'resources>,
    scan: &mut Scan,
) -> rusqlite::Result<()> {
    let mut parts = connection.prepare(
        "SELECT message_id, ordinal, time_created, time_updated,
                json_extract(data, '$.name'),
                CASE json_type(data, '$.state.metadata.directory')
                    WHEN 'text' THEN json_extract(data, '$.state.metadata.directory') END,
                CASE json_type(data, '$.state.input.id')
                    WHEN 'text' THEN json_extract(data, '$.state.input.id') END,
                CASE json_type(data, '$.state.input.path')
                    WHEN 'text' THEN json_extract(data, '$.state.input.path') END
         FROM session_part
         WHERE type = 'tool' AND time_updated >= ?1
           AND json_valid(data)
           AND json_extract(data, '$.state.status') = 'completed'
           AND json_extract(data, '$.name') IN ('skill', 'read')
         ORDER BY time_updated, message_id, ordinal LIMIT ?2",
    )?;
    let rows = parts.query_map(params![since, limits.max_rows], |row| {
        Ok(ToolPart {
            message_id: row.get(0)?,
            ordinal: row.get(1)?,
            created_ms: row.get(2)?,
            updated_ms: row.get(3)?,
            name: row.get(4)?,
            directory: row.get(5)?,
            skill_id: row.get(6)?,
            path: row.get(7)?,
        })
    })?;
    let (mut read, mut last) = (0, None);
    for row in rows {
        let part = row?;
        read += 1;
        last = Some(part.updated_ms);
        let matched = match part.name.as_str() {
            "skill" => part
                .directory
                .as_deref()
                .and_then(|directory| paths.matched_resource(directory))
                .or_else(|| {
                    part.skill_id
                        .as_deref()
                        .and_then(|id| names.matched_resource(id))
                })
                .map(|key| {
                    (
                        key,
                        ActivityConfidence::Confirmed,
                        ActivityDetectionMethod::OpenCodeSkillTool,
                    )
                }),
            _ => part
                .path
                .as_deref()
                .and_then(|path| paths.matched_resource(path))
                .map(|key| {
                    (
                        key,
                        ActivityConfidence::Inferred,
                        ActivityDetectionMethod::OpenCodeReadToolPath,
                    )
                }),
        };
        if let Some((key, confidence, method)) = matched {
            scan.push(
                &format!("part\0{}\0{}", part.message_id, part.ordinal),
                key,
                part.created_ms,
                confidence,
                method,
            );
        }
    }
    scan.bounded(read, last, limits);
    Ok(())
}

/// Skills the user invoked, updated at or after `since`.
fn read_skill_messages(
    connection: &Connection,
    since: i64,
    limits: OpenCodeLimits,
    names: &NameMatcher<'_>,
    scan: &mut Scan,
) -> rusqlite::Result<()> {
    let mut messages = connection.prepare(
        "SELECT id, time_created, time_updated,
                CASE json_type(data, '$.skill') WHEN 'text' THEN json_extract(data, '$.skill') END
         FROM session_message
         WHERE type = 'skill' AND time_updated >= ?1 AND json_valid(data)
         ORDER BY time_updated, id LIMIT ?2",
    )?;
    let rows = messages.query_map(params![since, limits.max_rows], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })?;
    let (mut read, mut last) = (0, None);
    for row in rows {
        let (id, created_ms, updated_ms, skill) = row?;
        read += 1;
        last = Some(updated_ms);
        if let Some(key) = skill
            .as_deref()
            .and_then(|skill| names.matched_resource(skill))
        {
            scan.push(
                &format!("message\0{id}"),
                key,
                created_ms,
                ActivityConfidence::Confirmed,
                ActivityDetectionMethod::OpenCodeSkillCommand,
            );
        }
    }
    scan.bounded(read, last, limits);
    Ok(())
}

struct ToolPart {
    message_id: String,
    ordinal: i64,
    created_ms: i64,
    updated_ms: i64,
    name: String,
    directory: Option<String>,
    skill_id: Option<String>,
    path: Option<String>,
}

#[derive(Default)]
struct Scan {
    events: Vec<ActivityEvent>,
    seen: HashSet<String>,
    sessions: Vec<ActivitySession>,
    resume_from_ms: Option<i64>,
}

impl Scan {
    fn push(
        &mut self,
        row: &str,
        resource_key: &str,
        observed_at_ms: i64,
        confidence: ActivityConfidence,
        detection_method: ActivityDetectionMethod,
    ) {
        let event_key = sha256(format!("{row}\0{resource_key}"));
        if self.seen.insert(event_key.clone()) {
            self.events.push(ActivityEvent {
                resource_key: resource_key.to_owned(),
                observed_at_ms,
                event_key,
                confidence,
                detection_method,
            });
        }
    }

    /// A table read that filled its bound resumes from its last row's time; the earliest such
    /// time over the tables is where the next scan starts.
    fn bounded(&mut self, read: u32, last_ms: Option<i64>, limits: OpenCodeLimits) {
        if read >= limits.max_rows
            && let Some(last_ms) = last_ms
        {
            self.resume_from_ms = Some(self.resume_from_ms.map_or(last_ms, |at| at.min(last_ms)));
        }
    }

    fn finish(mut self) -> OpenCodeScan {
        sort_events(&mut self.events);
        self.sessions
            .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
        OpenCodeScan {
            report: ActivityReport {
                events: self.events,
                sessions: self.sessions,
                offers: Vec::new(),
                models: Vec::new(),
                files_scanned: 1,
                bytes_scanned: 0,
                truncated: self.resume_from_ms.is_some(),
                continuation: None,
                file_cursors: Vec::new(),
            },
            resume_from_ms: self.resume_from_ms,
        }
    }
}
