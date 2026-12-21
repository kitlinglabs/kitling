#[path = "resource/lifecycle.rs"]
mod lifecycle;

use crate::harness::HarnessId;
use crate::identifiers::{BundleDigest, ResourceId, ResourceSlug};
use crate::model_support::deserialize_required_nullable;
use crate::prompt_context::ContentFormat;
use serde::{Deserialize, Serialize};
use std::ops::Deref;

string_enum!(ResourceKind {
    Skill => "skill",
    Agent => "agent",
    Command => "command",
    Instruction => "instruction",
});

/// Why a Resource cannot take a name: another Resource of the same kind already has the slug the
/// name makes. Names the Resource that has it, so a caller can read or change that one instead.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error(
    "A resource with this name already exists ({} {:?})",
    .kind.wire_value(),
    .slug.as_str()
)]
pub struct ResourceNameTaken {
    pub id: ResourceId,
    pub slug: ResourceSlug,
    pub kind: ResourceKind,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum InvocationSetting {
    #[default]
    #[serde(rename = "inherit")]
    Inherit,
    #[serde(rename = "allow")]
    Allow,
    #[serde(rename = "deny")]
    Deny,
}

impl InvocationSetting {
    #[must_use]
    pub const fn wire_value(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvocationPolicy {
    #[serde(default)]
    pub allow_model_invocation: bool,
    #[serde(default)]
    pub user: InvocationSetting,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum InstructionPlacement {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "projectRoot")]
    #[default]
    ProjectRoot,
}

impl InstructionPlacement {
    #[must_use]
    pub const fn wire_value(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::ProjectRoot => "projectRoot",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstructionConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessId>,
    #[serde(default)]
    pub placement: InstructionPlacement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
}

string_enum!(Scope {
    User => "user",
    Project => "project",
});

string_enum!(Compatibility {
    Exact => "exact",
    Mapped => "mapped",
    Lossy => "lossy",
    Unsupported => "unsupported",
});

string_enum!(ResourceOrigin {
    Created => "created",
    ImportedFromFile => "imported",
    AdoptedFromHarness => "adopted",
});

// Whether Kitling has a tracked copy of a discovered resource. Existing discovery wire values
// remain unchanged for format compatibility.
string_enum!(SourceTracking {
    Tracked => "managed",
    Untracked => "external",
});

string_enum!(RepresentationFormat {
    AgentSkill => "agent-skill",
    ClaudeAgentMarkdown => "claude-agent-markdown",
    ClaudeCommandMarkdown => "claude-command-markdown",
    CodexAgentToml => "codex-agent-toml",
    CodexPromptMarkdown => "codex-prompt-markdown",
    CursorAgentMarkdown => "cursor-agent-markdown",
    CursorCommandMarkdown => "cursor-command-markdown",
    OpenCodeAgentMarkdown => "opencode-agent-markdown",
    OpenCodeCommandMarkdown => "opencode-command-markdown",
    PiPromptMarkdown => "pi-prompt-markdown",
    AntigravityAgentMarkdown => "antigravity-agent-markdown",
    OmpAgentMarkdown => "omp-agent-markdown",
    OmpPromptMarkdown => "omp-prompt-markdown",
    KitlingContent => "kitling-content",
    KitlingText => "kitling-text",
    KitlingMarkdown => "kitling-markdown",
    KitlingXml => "kitling-xml",
    PortableMarkdown => "portable-markdown",
});

impl RepresentationFormat {
    #[must_use]
    pub const fn content_format(self) -> Option<ContentFormat> {
        match self {
            Self::KitlingText => Some(ContentFormat::PlainText),
            Self::KitlingMarkdown | Self::KitlingContent => Some(ContentFormat::Markdown),
            Self::KitlingXml => Some(ContentFormat::Xml),
            _ => None,
        }
    }
}

// Persisted status of a Native source.
string_enum!(SourceStatus {
    InSync => "in-sync",
    Missing => "missing",
});

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceFile {
    pub relative_path: String,
    pub digest: String,
    pub size: u64,
    pub media_type: String,
    pub executable: bool,
}

impl ResourceFile {
    /// Returns whether both entries hold the same content: digest and executable bit.
    ///
    /// Size and media type are derived, and the path is compared separately by callers.
    #[must_use]
    pub fn same_content(&self, other: &Self) -> bool {
        self.digest == other.digest && self.executable == other.executable
    }

    #[must_use]
    pub fn matches_approval(&self, approval: &crate::trust::FileApproval) -> bool {
        (self.relative_path.as_str(), self.digest.as_str())
            == (approval.path.as_str(), approval.digest.as_str())
    }
}

/// Whether git has a native source's files in its history.
///
/// It says nothing about who the files belong to: a solo or dotfiles repository is committed
/// and still the person's own.
///
/// Kitling never writes a committed file on its own (sync, updates, delivery, repair). Only a
/// version the person saved in Kitling may be written there, which leaves a change in git for
/// them to commit ([`NativeSourceRef::approved_digest`]). Sources outside a repository, and every
/// user-scope source, are uncommitted.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceOwnership {
    #[default]
    #[serde(alias = "personal")]
    Uncommitted,
    /// Files git tracks, or files in a repository git could not read (Kitling never writes
    /// when unsure).
    #[serde(alias = "team")]
    Committed,
}

impl SourceOwnership {
    #[must_use]
    pub const fn is_uncommitted(&self) -> bool {
        matches!(self, Self::Uncommitted)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSourceRef {
    pub id: String,
    pub harness: HarnessId,
    pub scope: Scope,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub project_id: Option<String>,
    pub logical_path: String,
    pub real_path: String,
    pub format: RepresentationFormat,
    pub adopted_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_bundle_digest: Option<String>,
    pub status: SourceStatus,
    #[serde(default, skip_serializing_if = "SourceOwnership::is_uncommitted")]
    pub ownership: SourceOwnership,
    /// The bundle digest of the version the person saved or restored in Kitling, the only
    /// version Kitling may write over a committed source. An agent's edit, an update, or sync
    /// moves the Resource past it, and the committed files are left alone again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_digest: Option<String>,
    /// The copy's own bundle digest when Kitling last read it (as discovery computes it,
    /// comparable with the Resource's), recorded at adoption, by each observation, and by each
    /// write Kitling makes there. A copy that held the Library's head when last read and has
    /// changed since is an edit to that version, which observation may adopt as the new head.
    /// `None` until the first observation of a source tracked before this was recorded.
    /// Machine-local observation state: never part of a revision or a portable package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_digest: Option<String>,
}

impl NativeSourceRef {
    /// Whether Kitling may record or write a Resource whose bundle is `bundle_digest` at this
    /// source: always for uncommitted files. For committed ones, only the version the person saved
    /// in Kitling, or the very version that was committed (recording an already-identical copy
    /// without changing any bytes git sees, so the person's next save can update it in place).
    #[must_use]
    pub fn accepts_write_of(&self, bundle_digest: &str) -> bool {
        self.ownership.is_uncommitted()
            || self.approved_digest.as_deref() == Some(bundle_digest)
            || self.adopted_digest == bundle_digest
    }

    /// Whether Kitling may modify bytes on disk at this source for `bundle_digest`: always for
    /// uncommitted files, and for committed ones only the version the person saved or restored in
    /// Kitling (`approved_digest`). The adopted version alone may be recorded in place when the
    /// rendered bytes already match, never rewritten.
    #[must_use]
    pub fn accepts_modification_of(&self, bundle_digest: &str) -> bool {
        self.ownership.is_uncommitted() || self.approved_digest.as_deref() == Some(bundle_digest)
    }
}

/// The serializable/read-only projection of a [`Resource`].
///
/// The projection remains public so existing read models and harness renderers can inspect a
/// resource without owning its transitions. Callers cannot mutate a [`Resource`] through this
/// projection because the aggregate intentionally implements [`Deref`] but not [`DerefMut`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceFields {
    pub id: ResourceId,
    pub name: String,
    pub slug: ResourceSlug,
    pub description: String,
    pub kind: ResourceKind,
    #[serde(default)]
    pub invocation_policy: InvocationPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<InstructionConfig>,
    pub version: String,
    pub author: String,
    pub tags: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub origin: ResourceOrigin,
    pub format: RepresentationFormat,
    pub entrypoint_path: String,
    pub entrypoint_content: String,
    pub bundle_digest: BundleDigest,
    pub files: Vec<ResourceFile>,
    pub sources: Vec<NativeSourceRef>,
}

/// The invariant-bearing Resource aggregate.
///
/// Serialized field names and values remain compatible with portable package version 5 through the
/// transparent [`ResourceFields`] representation. Mutation must go through the methods in the
/// `lifecycle` module so identity, bundle, source, and timestamp invariants are revalidated at the
/// transition boundary.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Resource {
    fields: ResourceFields,
    /// The marketplace plugin this Resource follows as one of its members (`cloudflare`), which
    /// names it where Kitling delivers it at user scope (`cloudflare-wrangler`). Never stored
    /// with the Resource: the Library store reads it from the upstream membership on load.
    #[serde(skip)]
    plugin: Option<String>,
}

impl<'de> Deserialize<'de> for Resource {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let fields = ResourceFields::deserialize(deserializer)?;
        Self::try_from_fields(fields).map_err(serde::de::Error::custom)
    }
}

impl Deref for Resource {
    type Target = ResourceFields;

    fn deref(&self) -> &Self::Target {
        &self.fields
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResourceEffect {
    /// An input used to render a Target artifact changed, so tracked Installation receipts must
    /// be reconsidered by the application layer.
    TargetArtifactChanged {
        resource_id: ResourceId,
        previous_digest: BundleDigest,
        next_digest: BundleDigest,
    },
}

impl ResourceEffect {
    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        match self {
            Self::TargetArtifactChanged { resource_id, .. } => resource_id,
        }
    }

    #[must_use]
    pub const fn invalidates_installations(&self) -> bool {
        matches!(self, Self::TargetArtifactChanged { .. })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceTransition {
    next_resource: Resource,
    effect: Option<ResourceEffect>,
}

impl ResourceTransition {
    #[must_use]
    pub const fn next_resource(&self) -> &Resource {
        &self.next_resource
    }

    #[must_use]
    pub const fn effect(&self) -> Option<&ResourceEffect> {
        self.effect.as_ref()
    }

    /// Splits the transition for one atomic storage publication.
    #[must_use]
    pub fn into_parts(self) -> (Resource, Option<ResourceEffect>) {
        (self.next_resource, self.effect)
    }
}

/// Converts a display name into the stable ASCII slug used by the current schema.
///
/// ASCII letters and digits are kept (lowercased) and every other run of characters becomes one
/// `-`. The result is bounded to the [`ResourceSlug`] length. A name without any ASCII
/// alphanumeric character (for example `你好`) falls back to the stable
/// `resource-<first 8 hex of sha256(trimmed name)>` so every valid authored name has a slug.
///
/// Adoption, imports and installs take this slug, so a harness folder keeps its own name. A
/// Resource Kitling creates or renames takes [`ResourceSlug::for_invocation`], this slug capped
/// to the 64-byte identifier harnesses accept.
#[must_use]
pub fn slugify(value: &str) -> ResourceSlug {
    let mut slug = String::new();
    let mut pending_separator = false;

    for character in value.trim().to_lowercase().chars() {
        if character.is_ascii_alphanumeric() {
            if pending_separator && !slug.is_empty() {
                slug.push('-');
            }
            slug.push(character);
            pending_separator = false;
        } else {
            pending_separator = true;
        }
    }

    if slug.len() > ResourceSlug::MAX_BYTES {
        slug.truncate(ResourceSlug::MAX_BYTES);
        while slug.ends_with('-') {
            slug.pop();
        }
    }
    if slug.is_empty() {
        let digest = crate::digest::sha256_hex(value.trim());
        slug = format!("resource-{}", &digest[..8]);
    }
    ResourceSlug::from_trusted(slug)
}
