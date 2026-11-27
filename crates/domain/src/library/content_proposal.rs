//! Saves, and the requests that wait for the user's yes.
//!
//! Agents change Library text (Resources, Prompts and Contexts) directly. Only what gives them
//! more power waits: tools an agent's change asks to run without asking ([`ProposedPermissions`],
//! on the Resource it changed), an upstream source an agent or the command line proposed, and a
//! trust grant asked for from the command line.
//!
//! A [`ContextSave`] is one atomic change to a Context: its fields, the notes to write or remove,
//! and the files to reference or drop. An agent's proposed Prompt or Context applies directly;
//! the Prompt and Context proposals earlier builds stored are dropped when a Library opens.

use crate::errors::ValidationError;
use crate::identifiers::CanonicalRelativePath;
use crate::model_support::{validate_text_field, validate_timestamp};
use crate::prompt_context::ContentFormat;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// A note a save writes: created at `path`, or replacing the note already there.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NoteChange {
    pub path: String,
    pub body: String,
    /// Display name; a new note without one is named after its path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// One atomic change to a new or existing Context.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContextSave {
    /// The existing Context, by id or slug; `None` creates one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Required for a new Context; `None` keeps an existing title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `None` keeps an existing description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The Project whose folder file paths are relative to; `None` keeps an existing one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<NoteChange>,
    /// Paths of notes to remove.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_notes: Vec<String>,
    /// Paths of files to reference, inside the Project folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Paths of file references to drop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_files: Vec<String>,
}

impl ContextSave {
    /// Checks the save's own shape: a title for a new Context, canonical and distinct paths, and
    /// bounded text.
    ///
    /// # Errors
    ///
    /// Returns a validation error naming the first malformed field.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.context.is_none()
            && self
                .title
                .as_deref()
                .is_none_or(|title| title.trim().is_empty())
        {
            return Err(ValidationError::new("A new context needs a title", "title"));
        }
        if let Some(description) = &self.description {
            validate_text_field(description, "description", 4_096)?;
        }
        let mut notes = HashSet::new();
        for note in &self.notes {
            CanonicalRelativePath::try_new(note.path.clone())?;
            if !notes.insert(note.path.as_str()) {
                return Err(ValidationError::new(
                    "A note is written twice",
                    "notes.path",
                ));
            }
        }
        for path in &self.remove_notes {
            CanonicalRelativePath::try_new(path.clone())?;
            if notes.contains(path.as_str()) {
                return Err(ValidationError::new(
                    "A note is both written and removed",
                    "remove_notes",
                ));
            }
        }
        let mut files = HashSet::new();
        for path in self.files.iter().chain(&self.remove_files) {
            CanonicalRelativePath::try_new(path.clone())?;
            if !files.insert(path.as_str()) {
                return Err(ValidationError::new("A file is named twice", "files"));
            }
        }
        Ok(())
    }

    /// Whether the save changes nothing beyond the Context's own fields.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.notes.is_empty()
            && self.remove_notes.is_empty()
            && self.files.is_empty()
            && self.remove_files.is_empty()
    }
}

/// A Prompt an agent proposes: a new one, or new fields for an existing one. It applies as a
/// create or an update would.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProposedPrompt {
    /// The existing Prompt, by id or slug; `None` proposes a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub content: String,
    #[serde(default)]
    pub content_format: ContentFormat,
}

/// A trust grant asked for from the command line. Nothing runs until the user approves it in
/// the app, where it is reviewed again against the current files.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProposedTrust {
    /// The serialized `kitling.cli/1` request. Untrusted: the app re-reads what it names.
    pub request: String,
}

/// Tools and other permissions an agent's change to a Resource asked for, held back from the
/// change until the user allows them. The rest of the change applied as a new version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProposedPermissions {
    /// The entrypoint the agent wrote. Allow takes from its permission fields only what
    /// `added` names onto the Resource's current entrypoint. Untrusted text.
    pub requested: String,
    /// What the change adds, as the user reads it: each tool (`Bash(git push:*)`), or the name
    /// of another permission field (`hooks`). Untrusted text: show it through the sanitiser.
    pub added: Vec<String>,
}

/// Largest serialized trust request kept, in bytes.
pub const MAX_PROPOSED_TRUST_BYTES: usize = 256 * 1024;

/// What a proposal would change.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProposedChange {
    Trust(ProposedTrust),
    /// An upstream source to review: its URL, reference, and path, never fetched bytes.
    /// Accepting it opens the install preview; it never installs.
    Source(crate::upstream::ProposedSource),
    /// Permissions an agent's change asked for, waiting on the Resource it changed (the
    /// proposal's `target_id`).
    Permissions(ProposedPermissions),
}

impl ProposedChange {
    /// The stable kind name: `trust`, `source`, or `permissions`.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Trust(_) => "trust",
            Self::Source(_) => "source",
            Self::Permissions(_) => "permissions",
        }
    }
}

/// A request waiting for the user to accept or dismiss it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContentProposal {
    pub id: String,
    /// The existing item's id, or `None` for a proposed new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    /// The existing item's etag when the agent read it; accepting checks it still matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_etag: Option<String>,
    /// What the proposal is called in the inbox: the item's title or name.
    pub title: String,
    /// Who proposed it, such as `agent:claude-code`.
    pub actor: String,
    pub change: ProposedChange,
    pub created_at: String,
    pub updated_at: String,
}

impl ContentProposal {
    /// Validates the proposal's identity, timestamps, and change.
    ///
    /// # Errors
    ///
    /// Returns a validation error when a field is malformed.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.id.is_empty() || self.id.len() > 128 {
            return Err(ValidationError::new("Proposal id is invalid", "id"));
        }
        validate_text_field(&self.title, "title", 512)?;
        validate_timestamp(&self.created_at, "createdAt")?;
        validate_timestamp(&self.updated_at, "updatedAt")?;
        match &self.change {
            ProposedChange::Trust(trust)
                if trust.request.is_empty() || trust.request.len() > MAX_PROPOSED_TRUST_BYTES =>
            {
                Err(ValidationError::new(
                    "A trust request must be between 1 byte and 256 KiB",
                    "request",
                ))
            }
            ProposedChange::Permissions(permissions)
                if self.target_id.is_none()
                    || permissions.requested.is_empty()
                    || permissions.added.is_empty() =>
            {
                Err(ValidationError::new(
                    "A permission request needs its Resource, entrypoint and permissions",
                    "permissions",
                ))
            }
            ProposedChange::Trust(_)
            | ProposedChange::Source(_)
            | ProposedChange::Permissions(_) => Ok(()),
        }
    }
}
