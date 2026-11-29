//! Pi session JSONL record parsing.
//!
//! Pi writes one session per file at `<cwd folder>/<timestamp>_<id>.jsonl`. The first line is a
//! `session` header; every later line is an entry with an ISO `timestamp` and, from format v2, an
//! `id` and `parentId` that make the file a tree (branches live in the same file). Pi only appends.
//! Evidence, each from one record:
//!
//! - running `/skill:name` writes a user message whose text starts with
//!   `<skill name="…" location="<SKILL.md path>">`: confirmed evidence of an exact native path.
//!   A `/skill:` typed later in a message is not expanded and is not evidence;
//! - a `read` tool call whose `path` is a registered native path is inferred evidence: opening a
//!   skill file is not proof it was followed;
//! - a `bash` tool call whose command contains an exact registered native path is inferred;
//! - prompt templates expand into plain text and Pi records neither the context files nor the
//!   Skills a session offered, so Commands, Instructions and offers leave no evidence;
//! - each assistant message names the model that wrote it (`message.model`): the session's
//!   models ([`super::ActivityModel`]), by id only.
//!
//! An event's identity is the record's `id`, so an entry is counted once however the tree
//! branches; a v1 entry without one falls back to its line's byte offset, stable because Pi only
//! appends.

use super::event_collector::{
    AppendOutcome, EventSink, RecordInterpreter, RolloutTimestamp, SessionStart, record_model,
};
use super::path_matcher::ActivityPathMatcher;
use super::{ActivityConfidence, ActivityDetectionMethod, ActivityEvent};
use crate::fingerprint::sha256;
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::borrow::Cow;
use std::collections::BTreeSet;

const SKILL_BLOCK_PREFIX: &str = "<skill name=\"";
const SKILL_BLOCK_LOCATION: &str = "\" location=\"";
const SKILL_BLOCK_SUFFIX: &str = "\">";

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
}

#[derive(Debug, Deserialize)]
struct PiMessage<'a> {
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    content: PiContent<'a>,
    /// The model that wrote an assistant message.
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
}

/// Message content: an array of blocks, a plain string (a user message), or anything else.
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

/// A tool call's arguments: an object, or anything else, which names no path.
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
    /// Model ids the session's assistant messages named.
    pub(super) models: &'scan mut BTreeSet<String>,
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
        if self.since_ms.is_some_and(|since| observed_at_ms < since)
            || record.record_type.as_deref() != Some("message")
        {
            return AppendOutcome::Ignored;
        }
        let Some(message) = record.message.as_ref() else {
            return AppendOutcome::Ignored;
        };
        let record_id = record
            .id
            .as_deref()
            .map_or_else(|| Cow::Owned(format!("@{line_start}")), Cow::Borrowed);
        match message.role.as_deref() {
            Some("user") => self.append_skill_block(&record_id, message, observed_at_ms),
            Some("assistant") => {
                if let Some(model) = message.model.as_deref() {
                    record_model(self.models, model);
                }
                self.append_tool_calls(&record_id, message, observed_at_ms)
            }
            _ => AppendOutcome::Ignored,
        }
    }

    fn replay_offset(&self) -> Option<u64> {
        None
    }

    fn sink(&mut self) -> &mut EventSink<'scan> {
        &mut self.sink
    }
}

impl PiSessionCollector<'_, '_> {
    /// A `/skill:name` load: the message's first text starts with Pi's `<skill …>` block.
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
            let call_id = block.id.as_deref().map_or_else(
                || Cow::Owned(format!("{record_id}#{index}")),
                |id| Cow::Owned(format!("{record_id}#{id}")),
            );
            outcome = merge(
                outcome,
                self.append_path_event(
                    &call_id,
                    index,
                    text,
                    observed_at_ms,
                    ActivityConfidence::Inferred,
                    method,
                ),
            );
            if outcome == AppendOutcome::LimitReached {
                break;
            }
        }
        outcome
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
        let event_key = sha256(format!(
            "{}\0{record_id}\0{index}\0{resource_key}",
            self.transcript_relative_path
        ));
        self.sink.append_event(ActivityEvent {
            resource_key: resource_key.to_owned(),
            observed_at_ms,
            event_key,
            confidence,
            detection_method,
        })
    }
}

/// The `location` of the `<skill name="…" location="…">` block a `/skill:name` load starts its
/// message with; `None` for any other text. Skill names hold no quotes, so the location runs from
/// the first `" location="` to the line's closing `">`.
fn skill_block_location(text: &str) -> Option<&str> {
    let first_line = text.lines().next()?;
    let rest = first_line.strip_prefix(SKILL_BLOCK_PREFIX)?;
    let (_, location) = rest.split_once(SKILL_BLOCK_LOCATION)?;
    location
        .strip_suffix(SKILL_BLOCK_SUFFIX)
        .filter(|location| !location.is_empty())
}

/// Keeps the strongest outcome of several appends from one record.
const fn merge(current: AppendOutcome, next: AppendOutcome) -> AppendOutcome {
    match (current, next) {
        (AppendOutcome::LimitReached, _) | (_, AppendOutcome::LimitReached) => {
            AppendOutcome::LimitReached
        }
        (AppendOutcome::Added, _) | (_, AppendOutcome::Added) => AppendOutcome::Added,
        _ => AppendOutcome::Ignored,
    }
}

/// Path components of a Pi session transcript: `<cwd folder>/<session>.jsonl`.
pub(super) const PI_SESSION_DEPTH: usize = 2;

/// Whether `relative_path` is a Pi session transcript.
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
