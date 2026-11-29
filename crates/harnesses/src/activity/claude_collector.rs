//! Claude Code session JSONL record parsing.
//!
//! Each piece of evidence lives in one record, so no replay state spans appends:
//!
//! - a skill load (slash command or `Skill` tool) writes a meta user record naming the skill's
//!   `Base directory`, which is confirmed evidence of an exact native path;
//! - a `Skill` tool call names the skill, confirmed when exactly one Resource is listed under
//!   that name (with or without a plugin prefix), so a copy loaded from a plugin cache counts.
//!   The call and the `Base directory` record answering it (`sourceToolUseID`) share one event
//!   key, so one load counts once;
//! - session start writes an `instructions` attachment listing each loaded instruction file path.
//!   Every subagent writes its own copy, so only session transcripts count, once per session;
//! - an `Agent`/`Task` tool call names its subagent type, confirmed when exactly one Claude Code
//!   agent Resource has that slug;
//! - a `Bash` tool call whose command contains an exact registered native path is inferred;
//! - a session's `skill_listing` attachments name the Skills it offered. They are offers, not
//!   loads ([`super::ActivityOffer`]): a name resolves to the one Resource listed under it, with
//!   or without a plugin prefix, and a name two Resources share resolves to neither;
//! - each assistant record names the model that wrote it (`message.model`), so a session's
//!   records name the models it ran on ([`super::ActivityModel`]). Only the id is kept, and
//!   Claude Code's placeholder for a reply it wrote itself ([`CLAUDE_SYNTHETIC_MODEL`]) is not a
//!   model.

use super::event_collector::{
    AppendOutcome, EventSink, RecordInterpreter, RolloutTimestamp, SessionStart, record_model,
};
use super::path_matcher::{ActivityPathMatcher, NameMatcher};
use super::{ActivityConfidence, ActivityDetectionMethod, ActivityEvent, MAX_OFFERED_PER_SESSION};
use crate::fingerprint::sha256;
use serde::Deserialize;
use serde::de::{Deserializer, SeqAccess, Visitor};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;

const SKILL_BASE_DIRECTORY_MARKER: &str = "Base directory for this skill: ";
/// The model Claude Code names on an assistant record it wrote itself, not a model's reply.
const CLAUDE_SYNTHETIC_MODEL: &str = "<synthetic>";

#[derive(Debug, Deserialize)]
struct ClaudeRecord<'a> {
    #[serde(borrow, rename = "type")]
    record_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    uuid: Option<Cow<'a, str>>,
    /// The tool call a meta record answers: a `Skill` call's id on its `Base directory` record.
    #[serde(borrow, rename = "sourceToolUseID")]
    source_tool_use_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<RolloutTimestamp<'a>>,
    #[serde(rename = "isMeta", default)]
    is_meta: bool,
    #[serde(borrow)]
    message: Option<ClaudeMessage<'a>>,
    #[serde(borrow)]
    attachment: Option<ClaudeAttachment<'a>>,
}

#[derive(Debug, Deserialize)]
struct ClaudeMessage<'a> {
    #[serde(borrow, default)]
    content: ClaudeContent<'a>,
    /// The model that wrote an assistant message.
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
}

/// Message content: Claude Code writes either a plain string or an array of content blocks.
#[derive(Debug, Default)]
enum ClaudeContent<'a> {
    #[default]
    Empty,
    Text(Cow<'a, str>),
    Blocks(Vec<ClaudeBlock<'a>>),
}

impl<'de: 'a, 'a> Deserialize<'de> for ClaudeContent<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ContentVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for ContentVisitor<'a> {
            type Value = ClaudeContent<'a>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string or an array of content blocks")
            }

            fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Self::Value, E> {
                Ok(ClaudeContent::Text(Cow::Borrowed(value)))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(ClaudeContent::Text(Cow::Owned(value.to_owned())))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(ClaudeContent::Text(Cow::Owned(value)))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ClaudeContent::Empty)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut blocks = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(64));
                while let Some(block) = seq.next_element()? {
                    blocks.push(block);
                }
                Ok(ClaudeContent::Blocks(blocks))
            }
        }

        deserializer.deserialize_any(ContentVisitor(std::marker::PhantomData))
    }
}

#[derive(Debug, Deserialize)]
struct ClaudeBlock<'a> {
    #[serde(borrow, rename = "type")]
    block_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    text: Option<Cow<'a, str>>,
    #[serde(borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow)]
    input: Option<ClaudeToolInput<'a>>,
}

#[derive(Debug, Deserialize)]
struct ClaudeToolInput<'a> {
    #[serde(borrow)]
    subagent_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    command: Option<Cow<'a, str>>,
    #[serde(borrow)]
    skill: Option<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
struct ClaudeAttachment<'a> {
    #[serde(borrow, rename = "type")]
    attachment_type: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    files: Vec<ClaudeAttachedFile<'a>>,
    /// The Skill names a `skill_listing` attachment offered.
    #[serde(borrow, default)]
    names: Vec<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
struct ClaudeAttachedFile<'a> {
    #[serde(borrow)]
    path: Option<Cow<'a, str>>,
}

pub(super) struct ClaudeSessionCollector<'scan, 'resources> {
    pub(super) transcript_relative_path: &'scan str,
    pub(super) path_matcher: &'scan ActivityPathMatcher<'resources>,
    pub(super) agent_matcher: &'scan NameMatcher<'resources>,
    pub(super) skill_matcher: &'scan NameMatcher<'resources>,
    pub(super) since_ms: Option<i64>,
    pub(super) sink: EventSink<'scan>,
    pub(super) session: SessionStart,
    /// Resource keys the session's skill listings named.
    pub(super) offered: &'scan mut BTreeSet<&'resources str>,
    /// Model ids the session's assistant records named.
    pub(super) models: &'scan mut BTreeSet<String>,
}

impl<'scan> RecordInterpreter<'scan> for ClaudeSessionCollector<'scan, '_> {
    fn append(&mut self, line: &[u8], _line_start: u64) -> AppendOutcome {
        let Ok(record) = serde_json::from_slice::<ClaudeRecord<'_>>(line) else {
            return AppendOutcome::Ignored;
        };
        let Some(observed_at_ms) = record.timestamp.as_ref().and_then(RolloutTimestamp::millis)
        else {
            return AppendOutcome::Ignored;
        };
        // Before any Resource match, so a session that loads no Kitling Resource still counts.
        self.session.observe(observed_at_ms);
        if self.since_ms.is_some_and(|since| observed_at_ms < since) {
            return AppendOutcome::Ignored;
        }
        match record.record_type.as_deref() {
            Some("user") if record.is_meta => self.append_skill_load(&record, observed_at_ms),
            Some("attachment") => {
                self.record_skill_listing(&record);
                self.append_instructions(&record, observed_at_ms)
            }
            Some("assistant") => {
                self.record_model(&record);
                self.append_tool_calls(&record, observed_at_ms)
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

impl<'resources> ClaudeSessionCollector<'_, 'resources> {
    /// Adds the model an assistant record names to the session's models.
    fn record_model(&mut self, record: &ClaudeRecord<'_>) {
        if let Some(model) = record
            .message
            .as_ref()
            .and_then(|message| message.model.as_deref())
            && model != CLAUDE_SYNTHETIC_MODEL
        {
            record_model(self.models, model);
        }
    }

    /// Adds the Resources a `skill_listing` attachment names to the session's offers. Claude Code
    /// writes one when a session starts and another when its Skills change.
    fn record_skill_listing(&mut self, record: &ClaudeRecord<'_>) {
        let Some(attachment) = record.attachment.as_ref() else {
            return;
        };
        if attachment.attachment_type.as_deref() != Some("skill_listing")
            || is_subagent_transcript(self.transcript_relative_path)
        {
            return;
        }
        for name in &attachment.names {
            if let Some(resource) = self.named_skill(name)
                && self.offered.len() < MAX_OFFERED_PER_SESSION
            {
                self.offered.insert(resource);
            }
        }
    }

    /// The one Resource a Skill name resolves to, with or without a plugin prefix
    /// (`plugin:name`). A name two Resources share resolves to neither.
    fn named_skill(&self, name: &str) -> Option<&'resources str> {
        self.skill_matcher.matched_resource(name).or_else(|| {
            name.split_once(':')
                .and_then(|(_, name)| self.skill_matcher.matched_resource(name))
        })
    }

    fn append_skill_load(
        &mut self,
        record: &ClaudeRecord<'_>,
        observed_at_ms: i64,
    ) -> AppendOutcome {
        let (Some(uuid), Some(message)) = (record.uuid.as_deref(), record.message.as_ref()) else {
            return AppendOutcome::Ignored;
        };
        // Keyed by the `Skill` call it answers, so the call and this record count as one load.
        let load_id = record.source_tool_use_id.as_deref().unwrap_or(uuid);
        let texts: Vec<&str> = match &message.content {
            ClaudeContent::Empty => Vec::new(),
            ClaudeContent::Text(text) => vec![text.as_ref()],
            ClaudeContent::Blocks(blocks) => blocks
                .iter()
                .filter(|block| block.block_type.as_deref() == Some("text"))
                .filter_map(|block| block.text.as_deref())
                .collect(),
        };
        let mut outcome = AppendOutcome::Ignored;
        for base_directory in texts.into_iter().filter_map(skill_base_directory) {
            outcome = merge(
                outcome,
                self.append_path_event(
                    load_id,
                    base_directory,
                    observed_at_ms,
                    ActivityConfidence::Confirmed,
                    ActivityDetectionMethod::ClaudeSkillBaseDirectory,
                ),
            );
            if outcome == AppendOutcome::LimitReached {
                break;
            }
        }
        outcome
    }

    fn append_instructions(
        &mut self,
        record: &ClaudeRecord<'_>,
        observed_at_ms: i64,
    ) -> AppendOutcome {
        let (Some(uuid), Some(attachment)) = (record.uuid.as_deref(), record.attachment.as_ref())
        else {
            return AppendOutcome::Ignored;
        };
        if attachment.attachment_type.as_deref() != Some("instructions")
            || is_subagent_transcript(self.transcript_relative_path)
        {
            return AppendOutcome::Ignored;
        }
        let mut outcome = AppendOutcome::Ignored;
        for path in attachment
            .files
            .iter()
            .filter_map(|file| file.path.as_deref())
        {
            outcome = merge(
                outcome,
                self.append_path_event(
                    uuid,
                    path,
                    observed_at_ms,
                    ActivityConfidence::Confirmed,
                    ActivityDetectionMethod::ClaudeInstructionsAttachment,
                ),
            );
            if outcome == AppendOutcome::LimitReached {
                break;
            }
        }
        outcome
    }

    fn append_tool_calls(
        &mut self,
        record: &ClaudeRecord<'_>,
        observed_at_ms: i64,
    ) -> AppendOutcome {
        let Some(ClaudeContent::Blocks(blocks)) = record.message.as_ref().map(|m| &m.content)
        else {
            return AppendOutcome::Ignored;
        };
        let mut outcome = AppendOutcome::Ignored;
        for block in blocks
            .iter()
            .filter(|block| block.block_type.as_deref() == Some("tool_use"))
        {
            let (Some(call_id), Some(name), Some(input)) = (
                block.id.as_deref(),
                block.name.as_deref(),
                block.input.as_ref(),
            ) else {
                continue;
            };
            let appended = match name {
                "Agent" | "Task" => input
                    .subagent_type
                    .as_deref()
                    .and_then(|agent| self.agent_matcher.matched_resource(agent))
                    .map_or(AppendOutcome::Ignored, |resource_key| {
                        self.append_resource_event(
                            call_id,
                            resource_key,
                            observed_at_ms,
                            ActivityConfidence::Confirmed,
                            ActivityDetectionMethod::ClaudeAgentSubagentType,
                        )
                    }),
                "Skill" => input
                    .skill
                    .as_deref()
                    .and_then(|skill| self.named_skill(skill))
                    .map_or(AppendOutcome::Ignored, |resource_key| {
                        self.append_resource_event(
                            call_id,
                            resource_key,
                            observed_at_ms,
                            ActivityConfidence::Confirmed,
                            ActivityDetectionMethod::ClaudeSkillTool,
                        )
                    }),
                "Bash" => input
                    .command
                    .as_deref()
                    .map_or(AppendOutcome::Ignored, |command| {
                        self.append_path_event(
                            call_id,
                            command,
                            observed_at_ms,
                            ActivityConfidence::Inferred,
                            ActivityDetectionMethod::ClaudeBashInputPath,
                        )
                    }),
                _ => AppendOutcome::Ignored,
            };
            outcome = merge(outcome, appended);
            if outcome == AppendOutcome::LimitReached {
                break;
            }
        }
        outcome
    }

    fn append_path_event(
        &mut self,
        record_id: &str,
        text: &str,
        observed_at_ms: i64,
        confidence: ActivityConfidence,
        detection_method: ActivityDetectionMethod,
    ) -> AppendOutcome {
        let Some(resource_key) = self.path_matcher.matched_resource(text) else {
            return AppendOutcome::Ignored;
        };
        self.append_resource_event(
            record_id,
            resource_key,
            observed_at_ms,
            confidence,
            detection_method,
        )
    }

    fn append_resource_event(
        &mut self,
        record_id: &str,
        resource_key: &str,
        observed_at_ms: i64,
        confidence: ActivityConfidence,
        detection_method: ActivityDetectionMethod,
    ) -> AppendOutcome {
        let event_key = sha256(format!(
            "{}\0{record_id}\0{resource_key}",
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

/// Path components of a Claude Code session transcript: `<project>/<session>.jsonl`.
pub(super) const CLAUDE_SESSION_DEPTH: usize = 2;

/// Whether a transcript is a subagent's (`<project>/<session>/subagents/<agent>.jsonl`).
fn is_subagent_transcript(relative_path: &str) -> bool {
    std::path::Path::new(relative_path)
        .parent()
        .and_then(std::path::Path::file_name)
        .is_some_and(|parent| parent == "subagents")
}

/// Extracts the skill directory Claude Code names when it loads a skill.
pub fn skill_base_directory(text: &str) -> Option<&str> {
    text.lines()
        .find_map(|line| line.trim_start().strip_prefix(SKILL_BASE_DIRECTORY_MARKER))
        .map(str::trim_end)
        .filter(|path| !path.is_empty())
}
