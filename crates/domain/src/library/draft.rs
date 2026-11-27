//! Autosaved Resource drafts.

use crate::errors::ValidationError;
use crate::identifiers::{BundleDigest, DraftGeneration, DraftId, ResourceId, RevisionId, TagSet};
use crate::resource::{InvocationPolicy, ResourceKind};
use serde::{Deserialize, Serialize};

/// A bounded, recoverable local working copy of one Resource editor.
///
/// A draft intentionally permits incomplete name and content text while the user is editing. It
/// still rejects unsafe or unbounded values and therefore remains safe to persist. Committing a
/// draft runs the stricter Resource authoring validation separately.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceDraft {
    draft_id: DraftId,
    resource_id: ResourceId,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_revision_id: Option<RevisionId>,
    base_bundle_digest: BundleDigest,
    kind: ResourceKind,
    name: String,
    description: String,
    tags: TagSet,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    invocation_policy: Option<InvocationPolicy>,
    generation: DraftGeneration,
    updated_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResourceDraftFields {
    draft_id: DraftId,
    resource_id: ResourceId,
    #[serde(default)]
    base_revision_id: Option<RevisionId>,
    base_bundle_digest: BundleDigest,
    kind: ResourceKind,
    name: String,
    description: String,
    tags: TagSet,
    content: String,
    #[serde(default)]
    invocation_policy: Option<InvocationPolicy>,
    generation: DraftGeneration,
    updated_at: String,
}

impl ResourceDraft {
    /// Maximum UTF-8 bytes retained for an in-progress Resource name.
    pub const MAX_NAME_BYTES: usize = 512;
    /// Maximum UTF-8 bytes retained for an in-progress Resource description.
    pub const MAX_DESCRIPTION_BYTES: usize = 32 * 1024;
    /// Maximum UTF-8 bytes retained for an in-progress Resource entrypoint.
    pub const MAX_CONTENT_BYTES: usize = 10 * 1024 * 1024;
    /// Maximum bytes retained for a draft timestamp.
    pub const MAX_TIMESTAMP_BYTES: usize = 128;

    /// Builds a validated, recoverable Resource draft.
    ///
    /// Empty name and content values are accepted because they are valid transient editor states.
    /// The explicit commit boundary remains responsible for complete Resource validation.
    ///
    /// # Errors
    ///
    /// Returns a validation error for unsupported Resource kinds, NUL-containing or over-limit
    /// text, invalid tags, or an invalid timestamp.
    #[allow(
        clippy::too_many_arguments,
        reason = "validated constructor: one argument per invariant-checked field"
    )]
    pub fn try_new(
        draft_id: DraftId,
        resource_id: ResourceId,
        base_revision_id: Option<RevisionId>,
        base_bundle_digest: BundleDigest,
        kind: ResourceKind,
        name: String,
        description: String,
        tags: Vec<String>,
        content: String,
        generation: DraftGeneration,
        updated_at: String,
    ) -> Result<Self, ValidationError> {
        validate_bounded_draft_text(&name, "name", Self::MAX_NAME_BYTES, true)?;
        validate_bounded_draft_text(
            &description,
            "description",
            Self::MAX_DESCRIPTION_BYTES,
            true,
        )?;
        validate_bounded_draft_text(&content, "content", Self::MAX_CONTENT_BYTES, true)?;
        if updated_at.trim().is_empty()
            || updated_at.len() > Self::MAX_TIMESTAMP_BYTES
            || updated_at.contains('\0')
        {
            return Err(ValidationError::new(
                "Resource draft timestamp is invalid",
                "updatedAt",
            ));
        }
        Ok(Self {
            draft_id,
            resource_id,
            base_revision_id,
            base_bundle_digest,
            kind,
            name,
            description,
            tags: TagSet::try_new(tags)?,
            content,
            invocation_policy: None,
            generation,
            updated_at,
        })
    }

    #[must_use]
    pub const fn draft_id(&self) -> &DraftId {
        &self.draft_id
    }

    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    #[must_use]
    pub const fn base_revision_id(&self) -> Option<&RevisionId> {
        self.base_revision_id.as_ref()
    }

    #[must_use]
    pub const fn base_bundle_digest(&self) -> &BundleDigest {
        &self.base_bundle_digest
    }

    #[must_use]
    pub const fn kind(&self) -> ResourceKind {
        self.kind
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    #[must_use]
    pub fn tags(&self) -> &[String] {
        self.tags.as_slice()
    }

    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }

    /// Retains an explicit policy, including a deliberate reset to the default.
    #[must_use]
    pub const fn with_invocation_policy(mut self, policy: InvocationPolicy) -> Self {
        self.invocation_policy = Some(policy);
        self
    }

    /// Returns `None` when the editor did not capture invocation policy.
    #[must_use]
    pub const fn invocation_policy(&self) -> Option<InvocationPolicy> {
        self.invocation_policy
    }

    #[must_use]
    pub const fn generation(&self) -> DraftGeneration {
        self.generation
    }

    #[must_use]
    pub fn updated_at(&self) -> &str {
        &self.updated_at
    }
}

impl TryFrom<ResourceDraftFields> for ResourceDraft {
    type Error = ValidationError;

    fn try_from(fields: ResourceDraftFields) -> Result<Self, Self::Error> {
        Self::try_new(
            fields.draft_id,
            fields.resource_id,
            fields.base_revision_id,
            fields.base_bundle_digest,
            fields.kind,
            fields.name,
            fields.description,
            fields.tags.into_inner(),
            fields.content,
            fields.generation,
            fields.updated_at,
        )
        .map(|mut draft| {
            draft.invocation_policy = fields.invocation_policy;
            draft
        })
    }
}

impl<'de> Deserialize<'de> for ResourceDraft {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let fields = ResourceDraftFields::deserialize(deserializer)?;
        Self::try_from(fields).map_err(serde::de::Error::custom)
    }
}

/// Typed result of attempting to persist a generated Resource draft snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceDraftWriteOutcome {
    /// The draft was inserted or replaced by a newer generation.
    Persisted { generation: DraftGeneration },
    /// This generation was already durable, so the stored snapshot was left unchanged.
    AlreadyCurrent { generation: DraftGeneration },
    /// A newer generation was already durable, so this stale completion was ignored.
    IgnoredStale {
        attempted_generation: DraftGeneration,
        persisted_generation: DraftGeneration,
    },
}

fn validate_bounded_draft_text(
    value: &str,
    field: &'static str,
    max_bytes: usize,
    allow_empty: bool,
) -> Result<(), ValidationError> {
    if (!allow_empty && value.is_empty()) || value.len() > max_bytes || value.contains('\0') {
        return Err(ValidationError::new(
            "Resource draft text is invalid or exceeds the size limit",
            field,
        ));
    }
    Ok(())
}
