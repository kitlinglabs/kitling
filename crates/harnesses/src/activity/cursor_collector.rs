//! Cursor agent transcript JSONL record parsing.
//!
//! Cursor writes one transcript per agent chat at `<project>/agent-transcripts/<id>/<id>.jsonl`
//! and one per subagent below `<id>/subagents/`. Records are `{"role": …, "message": …}` plus a
//! final `{"type": "turn_ended"}`, and none carries a timestamp or an id, so:
//!
//! - a transcript is dated by its file: its creation time, else its last modification. Every
//!   load in it, and the session it records, carry that date;
//! - a load's identity is its line's byte offset and its block's index, stable because Cursor
//!   only appends to a transcript;
//! - a `Read` or `ReadFile` tool call whose `path` is a registered native path is inferred
//!   evidence: opening a skill file is not proof the skill was followed;
//! - nothing lists what a session offered, so the engine infers availability from when Kitling
//!   first saw a Resource in Cursor's folders.

use super::event_collector::{AppendOutcome, EventSink, RecordInterpreter, SessionStart};
use super::path_matcher::ActivityPathMatcher;
use super::{ActivityConfidence, ActivityDetectionMethod, ActivityEvent};
use crate::fingerprint::sha256;
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::borrow::Cow;
use std::path::Path;

#[derive(Debug, Deserialize)]
struct CursorRecord<'a> {
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow)]
    message: Option<CursorMessage<'a>>,
}

#[derive(Debug, Deserialize)]
struct CursorMessage<'a> {
    #[serde(borrow, default)]
    content: CursorContent<'a>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(untagged)]
enum CursorContent<'a> {
    Blocks(#[serde(borrow)] Vec<CursorBlock<'a>>),
    #[default]
    #[serde(skip)]
    Empty,
    Other(IgnoredAny),
}

#[derive(Debug, Deserialize)]
struct CursorBlock<'a> {
    #[serde(borrow, rename = "type")]
    block_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    input: CursorToolInput<'a>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(untagged)]
enum CursorToolInput<'a> {
    Object {
        #[serde(borrow)]
        path: Option<Cow<'a, str>>,
    },
    #[default]
    #[serde(skip)]
    Empty,
    Other(IgnoredAny),
}

pub(super) struct CursorTranscriptCollector<'scan, 'resources> {
    pub(super) transcript_relative_path: &'scan str,
    pub(super) path_matcher: &'scan ActivityPathMatcher<'resources>,
    pub(super) dated_ms: i64,
    pub(super) sink: EventSink<'scan>,
    pub(super) session: SessionStart,
}

impl<'scan> RecordInterpreter<'scan> for CursorTranscriptCollector<'scan, '_> {
    fn append(&mut self, line: &[u8], line_start: u64) -> AppendOutcome {
        let Ok(record) = serde_json::from_slice::<CursorRecord<'_>>(line) else {
            return AppendOutcome::Ignored;
        };
        if !matches!(record.role.as_deref(), Some("user" | "assistant")) {
            return AppendOutcome::Ignored;
        }
        // A transcript with a conversation is a session, whether or not it loads a Resource.
        self.session.observe(self.dated_ms);
        let Some(CursorContent::Blocks(blocks)) = record.message.as_ref().map(|m| &m.content)
        else {
            return AppendOutcome::Ignored;
        };
        let mut outcome = AppendOutcome::Ignored;
        for (index, block) in blocks.iter().enumerate() {
            if block.block_type.as_deref() != Some("tool_use")
                || !matches!(block.name.as_deref(), Some("Read" | "ReadFile"))
            {
                continue;
            }
            let CursorToolInput::Object { path: Some(path) } = &block.input else {
                continue;
            };
            let Some(resource_key) = self.path_matcher.matched_resource(path) else {
                continue;
            };
            let event_key = sha256(format!(
                "{}\0{line_start}\0{index}\0{resource_key}",
                self.transcript_relative_path
            ));
            outcome = match self.sink.append_event(ActivityEvent {
                resource_key: resource_key.to_owned(),
                observed_at_ms: self.dated_ms,
                event_key,
                confidence: ActivityConfidence::Inferred,
                detection_method: ActivityDetectionMethod::CursorReadToolPath,
            }) {
                AppendOutcome::LimitReached => return AppendOutcome::LimitReached,
                AppendOutcome::Added => AppendOutcome::Added,
                AppendOutcome::Ignored => outcome,
            };
        }
        outcome
    }

    fn replay_offset(&self) -> Option<u64> {
        None
    }

    fn sink(&mut self) -> &mut EventSink<'scan> {
        &mut self.sink
    }
}

pub(super) fn transcript_date_ms(metadata: &std::fs::Metadata) -> Option<i64> {
    let time = metadata.created().or_else(|_| metadata.modified()).ok()?;
    let since_epoch = time.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since_epoch.as_millis()).ok()
}

pub(super) const AGENT_TRANSCRIPTS: &str = "agent-transcripts";

pub(super) fn is_cursor_transcript(relative_path: &str) -> bool {
    is_cursor_session(relative_path) || is_cursor_subagent(relative_path)
}

pub(super) fn is_cursor_session(relative_path: &str) -> bool {
    let parts = components(relative_path);
    matches!(
        parts.as_slice(),
        [_, folder, id, file] if *folder == AGENT_TRANSCRIPTS
            && file.strip_suffix(".jsonl") == Some(*id)
    )
}

fn is_cursor_subagent(relative_path: &str) -> bool {
    let parts = components(relative_path);
    matches!(
        parts.as_slice(),
        [_, folder, _, subagents, file] if *folder == AGENT_TRANSCRIPTS
            && *subagents == "subagents"
            && Path::new(file).extension().is_some_and(|extension| extension == "jsonl")
    )
}

fn components(relative_path: &str) -> Vec<&str> {
    Path::new(relative_path)
        .components()
        .map(|component| match component {
            std::path::Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}
