//! The stored words of an eval run: its id, what started it, how it ended, and what each step
//! of a try was (docs/evals-plan.md, Storage).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::errors::ValidationError;

/// The longest run id, in bytes.
pub const MAX_EVAL_RUN_ID_BYTES: usize = 64;

/// One run's id: a plain identifier (ASCII letters, digits and `-`), such as a UUID, so it can
/// name the run's transcript files.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EvalRunId(String);

impl EvalRunId {
    /// Wraps a run id, checking it is a plain identifier.
    ///
    /// # Errors
    ///
    /// Returns a validation error for an empty or over-long id, or one with any character
    /// other than an ASCII letter, digit or `-`.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        let plain = !value.is_empty()
            && value.len() <= MAX_EVAL_RUN_ID_BYTES
            && value
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-');
        if plain {
            Ok(Self(value))
        } else {
            Err(ValidationError::new(
                "The run id isn't a plain identifier",
                "runId",
            ))
        }
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EvalRunId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

// What started a run: the user pressed Run; a save made a new Revision and the user's on-save
// check ran; an update waited for the user's before-update check; or an agent ran the eval loop
// over MCP (docs/mcp-agent-ux-plan.md, 5.2), when the run also records which agent.
string_enum!(EvalTrigger {
    Manual => "manual",
    OnSave => "on-save",
    BeforeUpdate => "before-update",
    Agent => "agent",
});

// How a run ended, or that it hasn't. `Running`: recorded at its start, its trials stored as
// each ends. `Interrupted`: still `Running` when the app that ran it quit or crashed, found the
// next time the Library's runs are read. `Failed`: no trial could run (no harness, or every
// trial an infrastructure failure).
string_enum!(EvalRunStatus {
    Running => "running",
    Done => "done",
    Cancelled => "cancelled",
    Failed => "failed",
    Interrupted => "interrupted",
});

impl EvalRunStatus {
    /// Whether the run stopped before its plan was done: cancelled by the person or
    /// interrupted by a quit or crash. Its finished trials count; the rest are missing.
    #[must_use]
    pub const fn is_stopped(self) -> bool {
        matches!(self, Self::Cancelled | Self::Interrupted)
    }
}

// What one step of a try was, as the try viewer lists it.
string_enum!(TryStepKind {
    SkillLoaded => "skill-loaded",
    Read => "read",
    Command => "command",
    FileChanged => "file-changed",
    Reply => "reply",
    Error => "error",
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_ids_are_plain_identifiers() {
        for valid in [
            "run-1",
            "0b6c5f0e-8a3e-4f43-9a1c-2f7d6a9c4e11",
            &"a".repeat(64),
        ] {
            assert_eq!(
                EvalRunId::try_new(valid).map(|id| id.as_str().to_owned()),
                Ok(valid.to_owned())
            );
        }
        for invalid in ["", "../escape", "run 1", "run_1", &"a".repeat(65)] {
            assert_eq!(
                EvalRunId::try_new(invalid).map_err(|error| error.field),
                Err("runId".to_owned()),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn stored_words_parse_back_to_their_variant() {
        let triggers = [
            (EvalTrigger::Manual, "manual"),
            (EvalTrigger::OnSave, "on-save"),
            (EvalTrigger::BeforeUpdate, "before-update"),
            (EvalTrigger::Agent, "agent"),
        ];
        for (trigger, word) in triggers {
            assert_eq!(trigger.wire_value(), word);
            assert_eq!(EvalTrigger::from_wire(word), Some(trigger));
        }
        let statuses = [
            (EvalRunStatus::Running, "running"),
            (EvalRunStatus::Done, "done"),
            (EvalRunStatus::Cancelled, "cancelled"),
            (EvalRunStatus::Failed, "failed"),
            (EvalRunStatus::Interrupted, "interrupted"),
        ];
        for (status, word) in statuses {
            assert_eq!(status.wire_value(), word);
            assert_eq!(EvalRunStatus::from_wire(word), Some(status));
        }
        let kinds = [
            (TryStepKind::SkillLoaded, "skill-loaded"),
            (TryStepKind::Read, "read"),
            (TryStepKind::Command, "command"),
            (TryStepKind::FileChanged, "file-changed"),
            (TryStepKind::Reply, "reply"),
            (TryStepKind::Error, "error"),
        ];
        for (kind, word) in kinds {
            assert_eq!(kind.wire_value(), word);
            assert_eq!(TryStepKind::from_wire(word), Some(kind));
        }
        assert_eq!(EvalTrigger::from_wire("later"), None);
    }
}
