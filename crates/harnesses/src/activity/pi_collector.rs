//! Pi and omp session JSONL record parsing.
//!
//! Pi writes one session per file at `<cwd folder>/<timestamp>_<id>.jsonl`. The first line is a
//! `session` header; every later line is an entry with an ISO `timestamp` and, from format v2, an
//! `id` and `parentId` that make the file a tree (branches live in the same file). Pi only appends.
//! omp, Pi's fork, writes the same files, opened by a fixed-width `title` record it rewrites in
//! place, and keeps a folder beside each session for its artifacts and its subagents' sessions,
//! which are not read. Evidence, each from one record:
//!
//! - running `/skill:name` in Pi writes a user message whose text starts with
//!   `<skill name="…" location="<SKILL.md path>">`; in omp, a `skill-prompt` custom message whose
//!   `details.path` is the SKILL.md path. Either is confirmed evidence of an exact native path.
//!   A `/skill:` typed later in a message is not expanded and is not evidence;
//! - a `read` tool call whose `path` is a registered native path is inferred evidence: opening a
//!   skill file is not proof it was followed. omp records the file it opened in the result's
//!   `details.resolvedPath`, which also resolves its `skill://name` URLs and relative paths; the
//!   call and its result are one load, keyed by the call's id;
//! - a `bash` tool call whose command contains an exact registered native path is inferred;
//! - prompt templates expand into plain text and neither records the context files nor the
//!   Skills a session offered, so Commands, Instructions and offers leave no evidence.
//!
//! An event's identity is the record's `id` (a read's, its tool call's), so an entry is counted
//! once however the tree branches; a v1 entry without one falls back to its line's byte offset,
//! stable because Pi only appends.

use super::event_collector::{
    AppendOutcome, EventSink, RecordInterpreter, RolloutTimestamp, SessionStart,
};
use super::path_matcher::ActivityPathMatcher;
use super::{ActivityConfidence, ActivityDetectionMethod};
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::borrow::Cow;

const SKILL_BLOCK_PREFIX: &str = "<skill name=\"";
const SKILL_BLOCK_LOCATION: &str = "\" location=\"";
const SKILL_BLOCK_SUFFIX: &str = "\">";
/// The `customType` of the custom message omp writes when `/skill:name` runs.
const SKILL_PROMPT: &str = "skill-prompt";

#[derive(Debug, Deserialize)]
struct PiRecord<'a> {
    #[serde(borrow, rename = "type")]
    record_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<RolloutTimestamp<'a>>,
    #[serde(borrow)]
    message: Option<PiMessage<'a>>,
    #[serde(borrow, rename = "customType")]
    custom_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    details: Option<PiDetails<'a>>,
}

#[derive(Debug, Deserialize)]
struct PiMessage<'a> {
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    content: PiContent<'a>,
    #[serde(borrow, rename = "toolCallId")]
    tool_call_id: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "toolName")]
    tool_name: Option<Cow<'a, str>>,
    #[serde(rename = "isError")]
    is_error: Option<bool>,
    #[serde(borrow)]
    details: Option<PiDetails<'a>>,
}

/// What omp adds to a record: the SKILL.md a `skill-prompt` loaded (`path`), or the file a `read`
/// result opened (`resolvedPath`). Every other field is skipped unread.
#[derive(Debug, Deserialize)]
struct PiDetails<'a> {
    #[serde(borrow)]
    path: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "resolvedPath")]
    resolved_path: Option<Cow<'a, str>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(untagged)]
enum PiContent<'a> {
    Blocks(#[serde(borrow)] Vec<PiBlock<'a>>),
    Text(#[serde(borrow)] Cow<'a, str>),
    #[default]
    #[serde(skip)]
    Empty,
    Other(IgnoredAny),
}

#[derive(Debug, Deserialize)]
struct PiBlock<'a> {
    #[serde(borrow, rename = "type")]
    block_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    text: Option<Cow<'a, str>>,
    #[serde(borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    arguments: PiToolArguments<'a>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(untagged)]
enum PiToolArguments<'a> {
    Object {
        #[serde(borrow)]
        path: Option<Cow<'a, str>>,
        #[serde(borrow)]
        command: Option<Cow<'a, str>>,
    },
    #[default]
    #[serde(skip)]
    Empty,
    Other(IgnoredAny),
}

pub(super) struct PiSessionCollector<'scan, 'resources> {
    pub(super) transcript_relative_path: &'scan str,
    pub(super) path_matcher: &'scan ActivityPathMatcher<'resources>,
    pub(super) since_ms: Option<i64>,
    pub(super) sink: EventSink<'scan>,
    pub(super) session: SessionStart,
}

impl<'scan> RecordInterpreter<'scan> for PiSessionCollector<'scan, '_> {
    fn append(&mut self, line: &[u8], line_start: u64) -> AppendOutcome {
        let Ok(record) = serde_json::from_slice::<PiRecord<'_>>(line) else {
            return AppendOutcome::Ignored;
        };
        let Some(observed_at_ms) = record.timestamp.as_ref().and_then(RolloutTimestamp::millis)
        else {
            return AppendOutcome::Ignored;
        };
        // The header dates the session, whether or not it loads a Kitling Resource.
        self.session.observe(observed_at_ms);
        if self.since_ms.is_some_and(|since| observed_at_ms < since) {
            return AppendOutcome::Ignored;
        }
        let record_id = record
            .id
            .as_deref()
            .map_or_else(|| Cow::Owned(format!("@{line_start}")), Cow::Borrowed);
        match record.record_type.as_deref() {
            Some("message") => {
                let Some(message) = record.message.as_ref() else {
                    return AppendOutcome::Ignored;
                };
                match message.role.as_deref() {
                    Some("user") => self.append_skill_block(&record_id, message, observed_at_ms),
                    Some("assistant") => self.append_tool_calls(
                        &record_id,
                        record.id.is_some(),
                        message,
                        observed_at_ms,
                    ),
                    Some("toolResult") => self.append_read_result(message, observed_at_ms),
                    _ => AppendOutcome::Ignored,
                }
            }
            Some("custom_message") if record.custom_type.as_deref() == Some(SKILL_PROMPT) => {
                let Some(path) = record
                    .details
                    .as_ref()
                    .and_then(|details| details.path.as_deref())
                else {
                    return AppendOutcome::Ignored;
                };
                self.append_path_event(
                    &record_id,
                    0,
                    path,
                    observed_at_ms,
                    ActivityConfidence::Confirmed,
                    ActivityDetectionMethod::OmpSkillPrompt,
                )
            }
            _ => AppendOutcome::Ignored,
        }
    }

    fn sink(&mut self) -> &mut EventSink<'scan> {
        &mut self.sink
    }
}

impl PiSessionCollector<'_, '_> {
    fn append_skill_block(
        &mut self,
        record_id: &str,
        message: &PiMessage<'_>,
        observed_at_ms: i64,
    ) -> AppendOutcome {
        let text = match &message.content {
            PiContent::Text(text) => Some(text.as_ref()),
            PiContent::Blocks(blocks) => blocks
                .iter()
                .find(|block| block.block_type.as_deref() == Some("text"))
                .and_then(|block| block.text.as_deref()),
            PiContent::Empty | PiContent::Other(_) => None,
        };
        let Some(location) = text.and_then(skill_block_location) else {
            return AppendOutcome::Ignored;
        };
        self.append_path_event(
            record_id,
            0,
            location,
            observed_at_ms,
            ActivityConfidence::Confirmed,
            ActivityDetectionMethod::PiSkillBlock,
        )
    }

    fn append_tool_calls(
        &mut self,
        record_id: &str,
        has_entry_id: bool,
        message: &PiMessage<'_>,
        observed_at_ms: i64,
    ) -> AppendOutcome {
        let PiContent::Blocks(blocks) = &message.content else {
            return AppendOutcome::Ignored;
        };
        let mut outcome = AppendOutcome::Ignored;
        for (index, block) in blocks.iter().enumerate() {
            if block.block_type.as_deref() != Some("toolCall") {
                continue;
            }
            let PiToolArguments::Object { path, command } = &block.arguments else {
                continue;
            };
            let (text, method) = match block.name.as_deref() {
                Some("read") => (path.as_deref(), ActivityDetectionMethod::PiReadToolPath),
                Some("bash") => (command.as_deref(), ActivityDetectionMethod::PiBashInputPath),
                _ => continue,
            };
            let Some(text) = text else {
                continue;
            };
            // A tool call's own id is unique within its message; the index covers one without.
            // From v2 a read is keyed by its call alone, so omp's result for it is the same load.
            let (call_id, index) = match (block.id.as_deref(), method) {
                (Some(id), ActivityDetectionMethod::PiReadToolPath) if has_entry_id => {
                    (read_key(id), 0)
                }
                (Some(id), _) => (format!("{record_id}#{id}"), index),
                (None, _) => (format!("{record_id}#{index}"), index),
            };
            outcome = outcome.merge(self.append_path_event(
                &call_id,
                index,
                text,
                observed_at_ms,
                ActivityConfidence::Inferred,
                method,
            ));
            if outcome == AppendOutcome::LimitReached {
                break;
            }
        }
        outcome
    }

    /// omp's result of a `read`: the file it opened, whatever path or `skill://` URL was asked.
    /// A failed read opened nothing.
    fn append_read_result(
        &mut self,
        message: &PiMessage<'_>,
        observed_at_ms: i64,
    ) -> AppendOutcome {
        if message.tool_name.as_deref() != Some("read") || message.is_error == Some(true) {
            return AppendOutcome::Ignored;
        }
        let (Some(call_id), Some(path)) = (
            message.tool_call_id.as_deref(),
            message
                .details
                .as_ref()
                .and_then(|details| details.resolved_path.as_deref()),
        ) else {
            return AppendOutcome::Ignored;
        };
        self.append_path_event(
            &read_key(call_id),
            0,
            path,
            observed_at_ms,
            ActivityConfidence::Inferred,
            ActivityDetectionMethod::PiReadToolPath,
        )
    }

    fn append_path_event(
        &mut self,
        record_id: &str,
        index: usize,
        text: &str,
        observed_at_ms: i64,
        confidence: ActivityConfidence,
        detection_method: ActivityDetectionMethod,
    ) -> AppendOutcome {
        let Some(resource_key) = self.path_matcher.matched_resource(text) else {
            return AppendOutcome::Ignored;
        };
        let index_part = index.to_string();
        self.sink.append_keyed(
            &[self.transcript_relative_path, record_id, &index_part],
            resource_key,
            observed_at_ms,
            confidence,
            detection_method,
        )
    }
}

fn read_key(call_id: &str) -> String {
    format!("read#{call_id}")
}

fn skill_block_location(text: &str) -> Option<&str> {
    let first_line = text.lines().next()?;
    let rest = first_line.strip_prefix(SKILL_BLOCK_PREFIX)?;
    let (_, location) = rest.split_once(SKILL_BLOCK_LOCATION)?;
    location
        .strip_suffix(SKILL_BLOCK_SUFFIX)
        .filter(|location| !location.is_empty())
}

pub(super) const PI_SESSION_DEPTH: usize = 2;

pub(super) fn is_pi_session(relative_path: &str) -> bool {
    let path = std::path::Path::new(relative_path);
    path.components().count() == PI_SESSION_DEPTH
        && path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
        && path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
}

#[cfg(test)]
mod tests {
    use super::skill_block_location;

    #[test]
    fn reads_the_location_of_a_leading_skill_block_only() {
        assert_eq!(
            skill_block_location(
                "<skill name=\"review\" location=\"/home/u/.pi/agent/skills/review/SKILL.md\">\nReferences are relative to /x.\n\n# Review\n</skill>"
            ),
            Some("/home/u/.pi/agent/skills/review/SKILL.md")
        );
        assert_eq!(
            skill_block_location("<skill name=\"q\" location=\"/odd \"path\"/SKILL.md\">\nbody"),
            Some("/odd \"path\"/SKILL.md")
        );
        for text in [
            "Please run /skill:review",
            "text <skill name=\"review\" location=\"/x/SKILL.md\">",
            "<skill name=\"review\">",
            "<skill name=\"review\" location=\"\">",
        ] {
            assert_eq!(skill_block_location(text), None, "{text}");
        }
    }
}
