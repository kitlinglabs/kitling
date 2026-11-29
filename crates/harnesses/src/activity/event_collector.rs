//! Bounded event collection shared by transcript formats, and Codex rollout record parsing.

use super::path_matcher::ActivityPathMatcher;
use super::{
    ActivityConfidence, ActivityDetectionMethod, ActivityEvent, MAX_MODELS_PER_SESSION,
    MAX_OFFERED_PER_SESSION,
};
use crate::fingerprint::sha256;
use chrono::DateTime;
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::BufRead;

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum RolloutTimestamp<'a> {
    Millis(i64),
    Rfc3339(#[serde(borrow)] Cow<'a, str>),
}

impl RolloutTimestamp<'_> {
    pub(super) fn millis(&self) -> Option<i64> {
        match self {
            Self::Millis(value) => Some(*value),
            Self::Rfc3339(value) => DateTime::parse_from_rfc3339(value)
                .ok()
                .map(|value| value.timestamp_millis()),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RolloutRecord<'a> {
    #[serde(borrow, rename = "type")]
    record_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<RolloutTimestamp<'a>>,
    #[serde(borrow)]
    payload: Option<RolloutPayload<'a>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RolloutPayload<'a> {
    #[serde(borrow, rename = "type")]
    payload_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow)]
    status: Option<Cow<'a, str>>,
    #[serde(borrow)]
    call_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    input: Option<Cow<'a, str>>,
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    content: Vec<RolloutContent<'a>>,
    #[serde(borrow)]
    internal_chat_message_metadata_passthrough: Option<RolloutMessageMetadata<'a>>,
}

/// A `session_meta` record, read on its own so its fields never affect other records' parsing.
#[derive(Debug, Deserialize)]
struct SessionMetaRecord<'a> {
    #[serde(borrow)]
    payload: Option<SessionMetaPayload<'a>>,
}

#[derive(Debug, Deserialize)]
struct SessionMetaPayload<'a> {
    #[serde(borrow)]
    timestamp: Option<RolloutTimestamp<'a>>,
    #[serde(default)]
    source: Option<SessionSource>,
}

/// What started a Codex session: a name (`"vscode"`, `"cli"`) for one the person started, or
/// `{"subagent": …}` for one Codex started itself (a spawned worker, a guardian review).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SessionSource {
    Subagent {
        #[expect(dead_code, reason = "the key's presence is what marks a subagent")]
        subagent: IgnoredAny,
    },
    Other(IgnoredAny),
}

/// A `turn_context` record, read on its own like `session_meta`: only the model id it names.
#[derive(Debug, Deserialize)]
struct TurnContextRecord<'a> {
    #[serde(borrow)]
    timestamp: Option<RolloutTimestamp<'a>>,
    #[serde(borrow)]
    payload: Option<TurnContextPayload<'a>>,
}

#[derive(Debug, Deserialize)]
struct TurnContextPayload<'a> {
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RolloutContent<'a> {
    #[serde(borrow, rename = "type")]
    content_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    text: Option<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RolloutMessageMetadata<'a> {
    #[serde(borrow)]
    turn_id: Option<Cow<'a, str>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AppendOutcome {
    Ignored,
    Added,
    LimitReached,
}

/// Whether one transcript read is looking for its session's start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SessionStart {
    /// The read did not begin at the first byte, or the file is not a session transcript.
    NotTracked,
    /// No timestamped record has been read yet.
    Pending,
    /// The first timestamped record was read.
    Found { started_at_ms: i64 },
}

impl SessionStart {
    /// Records the first timestamp of a pending session.
    pub(super) const fn observe(&mut self, timestamp_ms: i64) {
        if matches!(self, Self::Pending) {
            *self = Self::Found {
                started_at_ms: timestamp_ms,
            };
        }
    }
}

/// Adds the model id a session record names to the session's models, at most
/// [`MAX_MODELS_PER_SESSION`] of them. Only the trimmed id is kept
/// ([`engine::insights::activity::model_id`]); an invalid one is skipped.
pub(super) fn record_model(models: &mut BTreeSet<String>, recorded: &str) {
    if let Some(model) = engine::insights::activity::model_id(recorded)
        && models.len() < MAX_MODELS_PER_SESSION
        && !models.contains(model)
    {
        models.insert(model.to_owned());
    }
}

/// Deduplicated, bounded destination for the events of one scan.
pub(super) struct EventSink<'scan> {
    pub(super) events: &'scan mut Vec<ActivityEvent>,
    pub(super) seen: &'scan mut HashSet<String>,
    pub(super) max_events: usize,
}

impl EventSink<'_> {
    pub(super) fn append_event(&mut self, event: ActivityEvent) -> AppendOutcome {
        if self.seen.contains(&event.event_key) {
            return AppendOutcome::Ignored;
        }
        if self.events.len() >= self.max_events {
            return AppendOutcome::LimitReached;
        }
        self.seen.insert(event.event_key.clone());
        self.events.push(event);
        AppendOutcome::Added
    }

    fn discard_from(&mut self, index: usize) {
        for event in self.events.drain(index..) {
            self.seen.remove(&event.event_key);
        }
    }
}

/// Turns one native transcript format's JSONL records into activity events.
pub(super) trait RecordInterpreter<'scan> {
    /// Interprets one complete or final JSONL line starting at `line_start`.
    fn append(&mut self, line: &[u8], line_start: u64) -> AppendOutcome;
    /// Offset a later incremental scan must replay from, when evidence may span appends.
    fn replay_offset(&self) -> Option<u64>;
    fn sink(&mut self) -> &mut EventSink<'scan>;
}

pub(super) struct CodexRolloutCollector<'scan, 'resources> {
    pub(super) rollout_relative_path: &'scan str,
    pub(super) path_matcher: &'scan ActivityPathMatcher<'resources>,
    pub(super) since_ms: Option<i64>,
    pub(super) sink: EventSink<'scan>,
    pub(super) skill_evidence: HashMap<String, TurnSkillEvidence>,
    pub(super) last_turn: Option<(String, u64)>,
    pub(super) session: SessionStart,
    /// Resource keys the session's `## Skills` sections listed.
    pub(super) offered: &'scan mut BTreeSet<&'resources str>,
    /// Model ids the session's `turn_context` records named.
    pub(super) models: &'scan mut BTreeSet<String>,
    /// Whether `session_meta` said Codex started this session itself (a spawned worker or a
    /// guardian review), whose models are Codex's choice, not the person's.
    pub(super) subagent_session: bool,
}

impl<'scan> RecordInterpreter<'scan> for CodexRolloutCollector<'scan, '_> {
    fn append(&mut self, line: &[u8], line_start: u64) -> AppendOutcome {
        self.append_record(line, line_start)
    }

    fn replay_offset(&self) -> Option<u64> {
        self.last_turn.as_ref().map(|(_, offset)| *offset)
    }

    fn sink(&mut self) -> &mut EventSink<'scan> {
        &mut self.sink
    }
}

impl CodexRolloutCollector<'_, '_> {
    fn append_record(&mut self, line: &[u8], line_start: u64) -> AppendOutcome {
        let Ok(record) = serde_json::from_slice::<RolloutRecord<'_>>(line) else {
            return AppendOutcome::Ignored;
        };
        // `session_meta` records when the session began; otherwise the first timestamped record.
        let session_meta = (record.record_type.as_deref() == Some("session_meta"))
            .then(|| {
                serde_json::from_slice::<SessionMetaRecord<'_>>(line)
                    .ok()?
                    .payload
            })
            .flatten();
        if session_meta
            .as_ref()
            .is_some_and(|meta| matches!(meta.source, Some(SessionSource::Subagent { .. })))
        {
            self.subagent_session = true;
        }
        let session_meta_started = (self.session == SessionStart::Pending)
            .then(|| session_meta.as_ref()?.timestamp.as_ref()?.millis())
            .flatten();
        if let Some(started_at_ms) = session_meta_started
            .or_else(|| record.timestamp.as_ref().and_then(RolloutTimestamp::millis))
        {
            self.session.observe(started_at_ms);
        }
        if record.record_type.as_deref() == Some("turn_context") {
            self.record_turn_model(line);
            return AppendOutcome::Ignored;
        }
        if record.record_type.as_deref() != Some("response_item") {
            return AppendOutcome::Ignored;
        }
        let Some(payload) = record.payload.as_ref() else {
            return AppendOutcome::Ignored;
        };
        if payload.payload_type.as_deref() == Some("message")
            && payload.role.as_deref() == Some("developer")
        {
            self.record_offered_skills(&record, payload);
            return AppendOutcome::Ignored;
        }
        if payload.payload_type.as_deref() == Some("message")
            && payload.role.as_deref() == Some("user")
        {
            if let Some(turn_id) = payload
                .internal_chat_message_metadata_passthrough
                .as_ref()
                .and_then(|metadata| metadata.turn_id.as_deref())
                && self
                    .last_turn
                    .as_ref()
                    .is_none_or(|(active, _)| active != turn_id)
            {
                self.last_turn = Some((turn_id.to_owned(), line_start));
            }
            return self.append_confirmed_skill_events(&record, payload);
        }
        self.append_exec_path_event(&record, payload)
    }

    /// Adds the model a `turn_context` record names to the session's models: Codex writes one
    /// per turn, so a model switched mid-session is seen too.
    fn record_turn_model(&mut self, line: &[u8]) {
        if self.subagent_session {
            return;
        }
        let Ok(TurnContextRecord {
            timestamp,
            payload: Some(payload),
        }) = serde_json::from_slice::<TurnContextRecord<'_>>(line)
        else {
            return;
        };
        if timestamp
            .as_ref()
            .and_then(RolloutTimestamp::millis)
            .is_some_and(|observed_at_ms| self.since_ms.is_some_and(|since| observed_at_ms < since))
        {
            return;
        }
        if let Some(model) = payload.model.as_deref() {
            record_model(self.models, model);
        }
    }

    /// Adds the Resources a developer message's `## Skills` section lists to the session's
    /// offers. They are offers, not loads.
    fn record_offered_skills(&mut self, record: &RolloutRecord<'_>, payload: &RolloutPayload<'_>) {
        if record
            .timestamp
            .as_ref()
            .and_then(RolloutTimestamp::millis)
            .is_some_and(|observed_at_ms| self.since_ms.is_some_and(|since| observed_at_ms < since))
        {
            return;
        }
        for text in payload
            .content
            .iter()
            .filter(|content| content.content_type.as_deref() == Some("input_text"))
            .filter_map(|content| content.text.as_deref())
        {
            for path in offered_skill_paths(text) {
                if let Some(resource) = self.path_matcher.matched_resource(&path)
                    && self.offered.len() < MAX_OFFERED_PER_SESSION
                {
                    self.offered.insert(resource);
                }
            }
        }
    }

    fn append_exec_path_event(
        &mut self,
        record: &RolloutRecord<'_>,
        payload: &RolloutPayload<'_>,
    ) -> AppendOutcome {
        if payload.payload_type.as_deref() != Some("custom_tool_call")
            || payload.name.as_deref() != Some("exec")
            || payload.status.as_deref() != Some("completed")
        {
            return AppendOutcome::Ignored;
        }
        let Some(input) = payload.input.as_deref() else {
            return AppendOutcome::Ignored;
        };
        let Some(resource_key) = self.path_matcher.matched_resource(input) else {
            return AppendOutcome::Ignored;
        };
        let Some(observed_at_ms) = record.timestamp.as_ref().and_then(RolloutTimestamp::millis)
        else {
            return AppendOutcome::Ignored;
        };
        if self.since_ms.is_some_and(|since| observed_at_ms < since) {
            return AppendOutcome::Ignored;
        }
        let Some(call_id) = payload.call_id.as_deref() else {
            return AppendOutcome::Ignored;
        };
        let event_key = sha256(format!(
            "{}\0{call_id}\0{resource_key}",
            self.rollout_relative_path
        ));
        self.sink.append_event(ActivityEvent {
            resource_key: resource_key.to_owned(),
            observed_at_ms,
            event_key,
            confidence: ActivityConfidence::Inferred,
            detection_method: ActivityDetectionMethod::CompletedExecInputPath,
        })
    }

    fn append_confirmed_skill_events(
        &mut self,
        record: &RolloutRecord<'_>,
        payload: &RolloutPayload<'_>,
    ) -> AppendOutcome {
        let Some(turn_id) = payload
            .internal_chat_message_metadata_passthrough
            .as_ref()
            .and_then(|metadata| metadata.turn_id.as_deref())
        else {
            return AppendOutcome::Ignored;
        };
        let Some(observed_at_ms) = record.timestamp.as_ref().and_then(RolloutTimestamp::millis)
        else {
            return AppendOutcome::Ignored;
        };
        if self.since_ms.is_some_and(|since| observed_at_ms < since) {
            return AppendOutcome::Ignored;
        }
        let mut links = Vec::new();
        let mut blocks = Vec::new();
        for content in &payload.content {
            if content.content_type.as_deref() != Some("input_text") {
                continue;
            }
            let Some(text) = content.text.as_deref() else {
                continue;
            };
            links.extend(skill_links(text));
            if let Some(reference) = injected_skill_reference(text) {
                blocks.push(reference);
            }
        }
        if links.is_empty() && blocks.is_empty() {
            return AppendOutcome::Ignored;
        }
        let evidence = self.skill_evidence.entry(turn_id.to_owned()).or_default();
        evidence.links.extend(links);
        evidence.blocks.extend(blocks);
        let confirmed = evidence
            .links
            .intersection(&evidence.blocks)
            .cloned()
            .collect::<Vec<_>>();
        let mut outcome = AppendOutcome::Ignored;
        for reference in confirmed {
            let Some(resource_key) = self.path_matcher.matched_resource(&reference.path) else {
                continue;
            };
            let event_key = sha256(format!(
                "{}\0{turn_id}\0{resource_key}",
                self.rollout_relative_path
            ));
            outcome = match self.sink.append_event(ActivityEvent {
                resource_key: resource_key.to_owned(),
                observed_at_ms,
                event_key,
                confidence: ActivityConfidence::Confirmed,
                detection_method: ActivityDetectionMethod::CodexInjectedSkillBlock,
            }) {
                AppendOutcome::LimitReached => return AppendOutcome::LimitReached,
                AppendOutcome::Added => AppendOutcome::Added,
                AppendOutcome::Ignored => outcome,
            };
        }
        outcome
    }
}

/// The absolute `SKILL.md` paths a Codex `## Skills` section lists.
///
/// The section maps root aliases to folders (`` - `r0` = `/Users/me/.codex/skills` ``) and then
/// lists one Skill per line ending in `(file: r0/name/SKILL.md)`. A path below an alias is
/// expanded; an absolute one is kept; anything else names nothing.
pub(super) fn offered_skill_paths(text: &str) -> Vec<String> {
    let Some(start) = text.find("## Skills") else {
        return Vec::new();
    };
    let section = &text[start..];
    let section = section[2..]
        .find("\n## ")
        .map_or(section, |end| &section[..end.saturating_add(2)]);
    let mut roots = HashMap::new();
    let mut paths = Vec::new();
    for line in section.lines().map(str::trim) {
        if let Some(root) = line.strip_prefix("- `")
            && let Some((alias, rest)) = root.split_once("` = `")
            && let Some(folder) = rest.strip_suffix('`')
        {
            roots.insert(alias, folder);
            continue;
        }
        let Some(file) = line
            .strip_suffix(')')
            .and_then(|line| line.rsplit_once("(file: "))
            .map(|(_, file)| file.trim())
        else {
            continue;
        };
        if file.starts_with('/') {
            paths.push(file.to_owned());
        } else if let Some((alias, relative)) = file.split_once('/')
            && let Some(folder) = roots.get(alias)
        {
            paths.push(format!("{}/{relative}", folder.trim_end_matches('/')));
        }
    }
    paths
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct SkillReference {
    name: String,
    path: String,
}

#[derive(Debug, Default)]
pub(super) struct TurnSkillEvidence {
    links: HashSet<SkillReference>,
    blocks: HashSet<SkillReference>,
}

pub(super) fn skill_links(text: &str) -> Vec<SkillReference> {
    let mut remaining = text;
    let mut references = Vec::new();
    while let Some(start) = remaining.find("[$") {
        remaining = &remaining[start + 2..];
        let Some(separator) = remaining.find("](") else {
            break;
        };
        let name = &remaining[..separator];
        remaining = &remaining[separator + 2..];
        let Some(end) = remaining.find(')') else {
            break;
        };
        let path = &remaining[..end];
        if !name.is_empty() && !path.is_empty() {
            references.push(SkillReference {
                name: name.to_owned(),
                path: path.to_owned(),
            });
        }
        remaining = &remaining[end + 1..];
    }
    references
}

pub(super) fn injected_skill_reference(text: &str) -> Option<SkillReference> {
    let text = text.trim();
    if !text.starts_with("<skill>") || !text.ends_with("</skill>") {
        return None;
    }
    Some(SkillReference {
        name: xml_element(text, "name")?.to_owned(),
        path: xml_element(text, "path")?.to_owned(),
    })
}

pub(super) fn xml_element<'a>(text: &'a str, element: &str) -> Option<&'a str> {
    let start_tag = format!("<{element}>");
    let end_tag = format!("</{element}>");
    let start = text.find(&start_tag)?.saturating_add(start_tag.len());
    let end = text[start..].find(&end_tag)?.saturating_add(start);
    let value = &text[start..end];
    (!value.is_empty()).then_some(value)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FileEventOutcome {
    Complete,
    RetryFile,
    PartialFile,
}

pub(super) const MAX_ACTIVITY_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReadLineOutcome {
    Eof,
    Complete(usize),
    TooLong(usize),
}

pub(super) fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    line_buffer: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<ReadLineOutcome> {
    let mut bytes_read = 0_usize;
    let mut exceeded = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if exceeded {
                ReadLineOutcome::TooLong(bytes_read)
            } else if line_buffer.is_empty() {
                ReadLineOutcome::Eof
            } else {
                ReadLineOutcome::Complete(bytes_read)
            });
        }
        let newline_length = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|position| position.saturating_add(1));
        let requested_length = newline_length.unwrap_or(available.len());
        let remaining = max_bytes.saturating_sub(line_buffer.len());
        if remaining == 0 {
            reader.consume(requested_length);
            bytes_read = bytes_read.saturating_add(requested_length);
            exceeded = true;
            if newline_length.is_some() {
                return Ok(ReadLineOutcome::TooLong(bytes_read));
            }
            continue;
        }
        let accepted_length = requested_length.min(remaining);
        line_buffer.extend_from_slice(&available[..accepted_length]);
        reader.consume(accepted_length);
        bytes_read = bytes_read.saturating_add(accepted_length);
        if accepted_length < requested_length {
            reader.consume(requested_length.saturating_sub(accepted_length));
            bytes_read = bytes_read.saturating_add(requested_length - accepted_length);
            exceeded = true;
            if newline_length.is_some() {
                return Ok(ReadLineOutcome::TooLong(bytes_read));
            }
            continue;
        }
        if newline_length.is_some() {
            return Ok(if exceeded {
                ReadLineOutcome::TooLong(bytes_read)
            } else {
                ReadLineOutcome::Complete(bytes_read)
            });
        }
    }
}

pub(super) fn append_file_events<'scan, R: BufRead>(
    reader: &mut R,
    read_limit: u64,
    start_offset: u64,
    line_buffer: &mut Vec<u8>,
    collector: &mut impl RecordInterpreter<'scan>,
) -> std::io::Result<(FileEventOutcome, u64, bool, u64)> {
    let events_before_file = collector.sink().events.len();
    let mut bytes_read = 0_u64;
    loop {
        line_buffer.clear();
        let line_start = start_offset.saturating_add(bytes_read);
        let line_read = read_line_bounded(reader, line_buffer, MAX_ACTIVITY_LINE_BYTES)?;
        let line_bytes = match line_read {
            ReadLineOutcome::Eof => {
                let resume_offset = collector
                    .replay_offset()
                    .unwrap_or_else(|| start_offset.saturating_add(bytes_read));
                return Ok((FileEventOutcome::Complete, bytes_read, false, resume_offset));
            }
            ReadLineOutcome::Complete(bytes) => bytes,
            ReadLineOutcome::TooLong(bytes) => {
                bytes_read = bytes_read.saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
                continue;
            }
        };
        let accepted_bytes = usize::try_from(
            read_limit
                .saturating_sub(bytes_read)
                .min(u64::try_from(line_bytes).unwrap_or(u64::MAX)),
        )
        .unwrap_or(usize::MAX);
        let exceeded = accepted_bytes < line_bytes;
        line_buffer.truncate(accepted_bytes);
        bytes_read = bytes_read.saturating_add(u64::try_from(accepted_bytes).unwrap_or(u64::MAX));
        if !line_buffer.ends_with(b"\n") {
            let outcome = collector.append(line_buffer, line_start);
            if outcome == AppendOutcome::LimitReached && events_before_file > 0 {
                collector.sink().discard_from(events_before_file);
                return Ok((
                    FileEventOutcome::RetryFile,
                    bytes_read,
                    exceeded,
                    start_offset,
                ));
            }
            return Ok((
                if outcome == AppendOutcome::LimitReached {
                    FileEventOutcome::PartialFile
                } else {
                    FileEventOutcome::Complete
                },
                bytes_read,
                exceeded,
                line_start,
            ));
        }
        if collector.append(line_buffer, line_start) != AppendOutcome::LimitReached {
            if exceeded {
                let resume_offset = collector.replay_offset().unwrap_or(line_start);
                return Ok((FileEventOutcome::Complete, bytes_read, true, resume_offset));
            }
            continue;
        }
        if events_before_file == 0 {
            return Ok((
                FileEventOutcome::PartialFile,
                bytes_read,
                exceeded,
                start_offset,
            ));
        }
        collector.sink().discard_from(events_before_file);
        return Ok((
            FileEventOutcome::RetryFile,
            bytes_read,
            exceeded,
            start_offset,
        ));
    }
}
