//! Antigravity (CLI and App) SQLite session database reading.
//!
//! Checked 2026-12-12 against `agy` 1.5.30 (`~/.gemini/antigravity-cli`) and `Antigravity.app`
//! 2.40.0 (`~/.gemini/antigravity`). Both data folders use the same SQLite layout:
//!
//! - `conversation_summaries.db`: `conversation_summaries` lists each conversation with
//!   `conversation_id`, `parent_conversation_id`, `nesting_depth`, `last_modified_time`,
//!   `last_user_input_time`, and `app_data_dir`. Rows with `parent_conversation_id = ''` and
//!   `nesting_depth = 0` are top-level sessions; rows whose non-empty `app_data_dir` names the
//!   other Antigravity data folder (App indexing CLI summaries) are skipped so each session is
//!   counted only by the source that owns its `conversations/<id>.db`.
//! - `conversations/<conversation_id>.db`: `steps` holds one row per step (`idx`, `status`,
//!   `metadata` protobuf blob). Only `metadata` is read — never `step_payload` or chat text:
//!   - Field `1` (`google.protobuf.Timestamp`): step timestamp (`seconds`, `nanos`).
//!   - Field `4` (`ToolCall`): `call_id` (field `1`), `tool_name` (field `2`), and
//!     `arguments_json` (field `3`).
//!
//! Completed (`status = 3`) `read_file` / `view_file` tool calls whose `Path` / `AbsolutePath`
//! matches a registered native Resource path are inferred evidence; completed `invoke_subagent`
//! calls whose `TypeName` matches a registered Agent name are confirmed evidence.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

use chrono::{DateTime, NaiveDateTime};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;

use super::path_matcher::{ActivityPathMatcher, NameMatcher};
use super::rollout_files::sort_events;
use super::{
    ActivityConfidence, ActivityDetectionMethod, ActivityEvent, ActivityReport, ActivityResource,
    ActivitySession,
};
use crate::fingerprint::sha256;

pub const ANTIGRAVITY_SUMMARIES_FILE: &str = "conversation_summaries.db";
const CONVERSATIONS_DIR: &str = "conversations";
/// `CORTEX_STEP_STATUS_DONE` in Antigravity's `steps.status` column.
const STEP_STATUS_DONE: i64 = 3;
const MAX_CONVERSATION_ID_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AntigravityLimits {
    pub max_conversations: u32,
    pub max_steps_per_conversation: u32,
    pub max_metadata_bytes: usize,
    /// How long a read waits for Antigravity to release a database lock.
    pub busy_timeout: std::time::Duration,
}

impl Default for AntigravityLimits {
    fn default() -> Self {
        Self {
            max_conversations: 2_000,
            max_steps_per_conversation: 10_000,
            max_metadata_bytes: 64 * 1024,
            busy_timeout: std::time::Duration::from_secs(2),
        }
    }
}

#[derive(Debug)]
pub struct AntigravityScan {
    pub report: ActivityReport,
    pub resume_from_ms: Option<i64>,
}

pub fn observe_antigravity_database(
    data_dir: &Path,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
    limits: AntigravityLimits,
) -> rusqlite::Result<AntigravityScan> {
    let summaries_db = data_dir.join(ANTIGRAVITY_SUMMARIES_FILE);
    let connection = open_readonly(&summaries_db, limits.busy_timeout)?;
    let expected_app_data_dir = data_dir.file_name().and_then(OsStr::to_str);
    let since = since_ms.unwrap_or(i64::MIN);

    let mut conversations = read_top_level_summaries(&connection, expected_app_data_dir)?;
    conversations.retain(|row| row.last_modified_ms >= since);
    conversations.sort_by(|left, right| {
        left.last_modified_ms
            .cmp(&right.last_modified_ms)
            .then_with(|| left.conversation_id.cmp(&right.conversation_id))
    });

    let max_conversations = usize::try_from(limits.max_conversations).unwrap_or(usize::MAX);
    let truncated = conversations.len() > max_conversations;
    if truncated {
        conversations.truncate(max_conversations);
    }
    let resume_from_ms = truncated
        .then(|| conversations.last().map(|row| row.last_modified_ms))
        .flatten();

    let paths = ActivityPathMatcher::new(resources);
    let agents = NameMatcher::agents(resources);
    let conversations_dir = data_dir.join(CONVERSATIONS_DIR);
    let mut scan = Scan::default();

    for summary in conversations {
        let fallback_start_ms = summary
            .last_user_input_ms
            .unwrap_or(summary.last_modified_ms);
        let step_start_ms = scan_conversation_steps(
            &conversations_dir,
            &summary.conversation_id,
            since,
            limits,
            &paths,
            &agents,
            &mut scan,
        );
        scan.sessions.push(ActivitySession {
            relative_path: format!("conversation/{}", summary.conversation_id),
            started_at_ms: step_start_ms.unwrap_or(fallback_start_ms),
        });
    }

    Ok(scan.finish(resume_from_ms))
}

fn open_readonly(path: &Path, busy_timeout: std::time::Duration) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(busy_timeout)?;
    Ok(connection)
}

struct SummaryRow {
    conversation_id: String,
    last_modified_ms: i64,
    last_user_input_ms: Option<i64>,
}

fn read_top_level_summaries(
    connection: &Connection,
    expected_app_data_dir: Option<&str>,
) -> rusqlite::Result<Vec<SummaryRow>> {
    let mut statement = connection.prepare(
        "SELECT conversation_id, last_modified_time, last_user_input_time, app_data_dir
         FROM conversation_summaries
         WHERE parent_conversation_id = '' AND nesting_depth = 0",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (conversation_id, last_modified_raw, last_user_input_raw, app_data_dir) = row?;
        if !is_safe_conversation_id(&conversation_id) {
            continue;
        }
        if let (Some(expected), Some(owner)) = (expected_app_data_dir, app_data_dir.as_deref())
            && !owner.is_empty()
            && owner != expected
        {
            continue;
        }
        let Some(last_modified_ms) = parse_timestamp_ms(&last_modified_raw) else {
            continue;
        };
        let last_user_input_ms = last_user_input_raw.as_deref().and_then(parse_timestamp_ms);
        out.push(SummaryRow {
            conversation_id,
            last_modified_ms,
            last_user_input_ms,
        });
    }
    Ok(out)
}

fn is_safe_conversation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_CONVERSATION_ID_BYTES
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn scan_conversation_steps(
    conversations_dir: &Path,
    conversation_id: &str,
    since_ms: i64,
    limits: AntigravityLimits,
    paths: &ActivityPathMatcher<'_>,
    agents: &NameMatcher<'_>,
    scan: &mut Scan,
) -> Option<i64> {
    let path = conversations_dir.join(format!("{conversation_id}.db"));
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return None;
    };
    if !metadata.file_type().is_file() {
        return None;
    }
    let Ok(connection) = open_readonly(&path, limits.busy_timeout) else {
        return None;
    };
    let Ok(mut statement) = connection.prepare(
        "SELECT idx, status, metadata FROM steps
         WHERE metadata IS NOT NULL
         ORDER BY idx LIMIT ?1",
    ) else {
        return None;
    };
    let Ok(rows) = statement.query_map(params![limits.max_steps_per_conversation], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, Vec<u8>>(2)?,
        ))
    }) else {
        return None;
    };

    scan.files_scanned += 1;
    let mut earliest_step_ms: Option<i64> = None;

    for row in rows {
        let Ok((idx, status, blob)) = row else {
            break;
        };
        if blob.len() > limits.max_metadata_bytes {
            continue;
        }
        scan.bytes_scanned = scan.bytes_scanned.saturating_add(blob.len() as u64);
        let Some(parsed) = parse_step_metadata(&blob) else {
            continue;
        };
        if let Some(ts) = parsed.timestamp_ms {
            earliest_step_ms = Some(earliest_step_ms.map_or(ts, |current| current.min(ts)));
        }
        if status != STEP_STATUS_DONE {
            continue;
        }
        let Some(observed_at_ms) = parsed.timestamp_ms else {
            continue;
        };
        if observed_at_ms < since_ms {
            continue;
        }
        for tool_call in parsed.tool_calls {
            let matched = match tool_call.name.as_str() {
                "read_file" | "view_file" => extract_read_path(&tool_call.arguments_json)
                    .and_then(|file_path| paths.matched_resource(&file_path))
                    .map(|key| {
                        (
                            key,
                            ActivityConfidence::Inferred,
                            ActivityDetectionMethod::AntigravityReadToolPath,
                        )
                    }),
                "invoke_subagent" => extract_subagent_type(&tool_call.arguments_json)
                    .and_then(|name| agents.matched_resource(&name))
                    .map(|key| {
                        (
                            key,
                            ActivityConfidence::Confirmed,
                            ActivityDetectionMethod::AntigravitySubagentTool,
                        )
                    }),
                _ => None,
            };
            if let Some((key, confidence, method)) = matched {
                let identity = if tool_call.call_id.is_empty() {
                    format!("step\0{conversation_id}\0{idx}")
                } else {
                    format!("step\0{conversation_id}\0{}", tool_call.call_id)
                };
                scan.push(&identity, key, observed_at_ms, confidence, method);
            }
        }
    }

    earliest_step_ms
}

fn extract_read_path(arguments_json: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(arguments_json).ok()?;
    let object = value.as_object()?;
    for key in ["Path", "AbsolutePath", "path", "absolute_path"] {
        if let Some(path) = object.get(key).and_then(Value::as_str)
            && !path.is_empty()
        {
            return Some(path.to_owned());
        }
    }
    None
}

fn extract_subagent_type(arguments_json: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(arguments_json).ok()?;
    let object = value.as_object()?;
    for key in ["TypeName", "type_name", "typeName"] {
        if let Some(name) = object.get(key).and_then(Value::as_str)
            && !name.is_empty()
        {
            return Some(name.to_owned());
        }
    }
    None
}

fn parse_timestamp_ms(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(parsed.timestamp_millis());
    }
    for format in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, format) {
            return Some(naive.and_utc().timestamp_millis());
        }
    }
    None
}

struct StepMetadata {
    timestamp_ms: Option<i64>,
    tool_calls: Vec<ToolCall>,
}

struct ToolCall {
    call_id: String,
    name: String,
    arguments_json: String,
}

fn parse_step_metadata(blob: &[u8]) -> Option<StepMetadata> {
    let mut timestamp_ms = None;
    let mut tool_calls = Vec::new();
    let mut cursor = WireCursor::new(blob);
    while let Some((field, wire_type)) = cursor.next_tag().ok()? {
        match (field, wire_type) {
            (1, WireType::LengthDelimited) => {
                let bytes = cursor.read_bytes()?;
                if timestamp_ms.is_none() {
                    timestamp_ms = parse_proto_timestamp_ms(bytes);
                }
            }
            (4, WireType::LengthDelimited) => {
                let bytes = cursor.read_bytes()?;
                if let Some(call) = parse_tool_call(bytes) {
                    tool_calls.push(call);
                }
            }
            _ => cursor.skip(wire_type)?,
        }
    }
    Some(StepMetadata {
        timestamp_ms,
        tool_calls,
    })
}

fn parse_proto_timestamp_ms(blob: &[u8]) -> Option<i64> {
    let mut seconds: Option<i64> = None;
    let mut nanos: i64 = 0;
    let mut cursor = WireCursor::new(blob);
    while let Some((field, wire_type)) = cursor.next_tag().ok()? {
        match (field, wire_type) {
            (1, WireType::Varint) => {
                seconds = i64::try_from(cursor.read_varint()?).ok();
            }
            (2, WireType::Varint) => {
                nanos = i64::try_from(cursor.read_varint()?).ok()?;
            }
            _ => cursor.skip(wire_type)?,
        }
    }
    let seconds = seconds?;
    seconds.checked_mul(1_000)?.checked_add(nanos / 1_000_000)
}

fn parse_tool_call(blob: &[u8]) -> Option<ToolCall> {
    let mut call_id = String::new();
    let mut name = String::new();
    let mut arguments_json = String::new();
    let mut cursor = WireCursor::new(blob);
    while let Some((field, wire_type)) = cursor.next_tag().ok()? {
        match (field, wire_type) {
            (1, WireType::LengthDelimited) => {
                if let Ok(text) = std::str::from_utf8(cursor.read_bytes()?) {
                    text.clone_into(&mut call_id);
                }
            }
            (2, WireType::LengthDelimited) => {
                if let Ok(text) = std::str::from_utf8(cursor.read_bytes()?) {
                    text.clone_into(&mut name);
                }
            }
            (3, WireType::LengthDelimited) => {
                if let Ok(text) = std::str::from_utf8(cursor.read_bytes()?) {
                    text.clone_into(&mut arguments_json);
                }
            }
            _ => cursor.skip(wire_type)?,
        }
    }
    (!name.is_empty()).then_some(ToolCall {
        call_id,
        name,
        arguments_json,
    })
}

#[derive(Clone, Copy)]
enum WireType {
    Varint,
    Fixed64,
    LengthDelimited,
    Fixed32,
}

struct WireCursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> WireCursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn next_tag(&mut self) -> Result<Option<(u32, WireType)>, ()> {
        if self.offset >= self.bytes.len() {
            return Ok(None);
        }
        let key = self.read_varint().ok_or(())?;
        let field = u32::try_from(key >> 3).map_err(|_| ())?;
        if field == 0 {
            return Err(());
        }
        let wire_type = match key & 0x07 {
            0 => WireType::Varint,
            1 => WireType::Fixed64,
            2 => WireType::LengthDelimited,
            5 => WireType::Fixed32,
            _ => return Err(()),
        };
        Ok(Some((field, wire_type)))
    }

    fn read_varint(&mut self) -> Option<u64> {
        let mut value = 0_u64;
        let mut shift = 0_u32;
        while self.offset < self.bytes.len() {
            let byte = self.bytes[self.offset];
            self.offset += 1;
            value |= u64::from(byte & 0x7f).checked_shl(shift)?;
            if byte & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
            if shift >= 64 {
                return None;
            }
        }
        None
    }

    fn read_bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.read_varint()?).ok()?;
        let end = self.offset.checked_add(len)?;
        let slice = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(slice)
    }

    fn skip(&mut self, wire_type: WireType) -> Option<()> {
        match wire_type {
            WireType::Varint => {
                self.read_varint()?;
            }
            WireType::Fixed64 => {
                let end = self.offset.checked_add(8)?;
                if end > self.bytes.len() {
                    return None;
                }
                self.offset = end;
            }
            WireType::LengthDelimited => {
                self.read_bytes()?;
            }
            WireType::Fixed32 => {
                let end = self.offset.checked_add(4)?;
                if end > self.bytes.len() {
                    return None;
                }
                self.offset = end;
            }
        }
        Some(())
    }
}

#[derive(Default)]
struct Scan {
    events: Vec<ActivityEvent>,
    seen: HashSet<String>,
    sessions: Vec<ActivitySession>,
    files_scanned: usize,
    bytes_scanned: u64,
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

    fn finish(mut self, resume_from_ms: Option<i64>) -> AntigravityScan {
        sort_events(&mut self.events);
        self.sessions
            .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
        AntigravityScan {
            report: ActivityReport {
                events: self.events,
                sessions: self.sessions,
                offers: Vec::new(),
                files_scanned: self.files_scanned.saturating_add(1),
                bytes_scanned: self.bytes_scanned,
                truncated: resume_from_ms.is_some(),
                continuation: None,
                file_cursors: Vec::new(),
            },
            resume_from_ms,
        }
    }
}
