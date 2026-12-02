//! Canonical immutable Resource revision identity.
//!
//! Revision identity is a domain rule rather than a storage detail. Every producer of a revision
//! (local authoring, inbound sync, and test transports) must hash the same representation, and
//! that representation must never drift with the shape of shared wire types. Identity inputs are
//! therefore dedicated, versioned encodings of primitive fields:
//!
//! [`RevisionHashV1`]: `sha256:<64 lowercase hex>` of the canonical JSON encoding documented in
//! [`crate::canonical_json`]. Every key is always present (`null` for absent optional values);
//! `files` are ordered by relative-path bytes, while `tags` and provenance `sources` keep their
//! semantic order and `parents` keep [`RevisionParents`] order.

use std::ops::Deref;

use crate::bundle_digest::{SHA256_PREFIX, is_prefixed_sha256};
use crate::canonical_json::CanonicalValue;
use crate::digest::sha256_hex;
use crate::{
    errors::ValidationError,
    harness::HarnessId,
    identifiers::{BundleDigest, DeviceId, ResourceId, RevisionId},
    lineage::{RevisionParents, RevisionProvenance},
    resource::{InstructionConfig, InvocationPolicy, ResourceFile, ResourceKind},
};
use serde::{Deserialize, Serialize};

/// Every identity-bearing field of one immutable Resource revision.
///
/// This is the unsealed revision body. It becomes a [`ResourceRevision`] only through
/// [`ResourceRevision::seal`] (new revisions) or [`ResourceRevision::verify`] (stored or remote
/// revisions), both of which bind it to a checked identity.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionContent {
    pub resource_id: ResourceId,
    pub name: String,
    pub description: String,
    pub kind: ResourceKind,
    #[serde(default)]
    pub invocation_policy: InvocationPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<InstructionConfig>,
    pub version: String,
    pub author: String,
    pub tags: Vec<String>,
    pub entrypoint_path: String,
    pub bundle_digest: BundleDigest,
    pub files: Vec<ResourceFile>,
    pub provenance: RevisionProvenance,
    pub created_at: String,
    /// Whether durable local bytes exist. Not part of revision identity.
    pub content_available: bool,
    #[serde(default)]
    pub tombstone: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<DeviceId>,
    /// Ordered parent identities.
    pub parents: RevisionParents,
}

/// Where one revision came from, recorded only so history can be labelled in plain words.
///
/// Origin is display metadata. It is stored beside a revision, never inside [`RevisionContent`],
/// so it cannot change a revision identity or a bundle digest. Revisions written before origins
/// existed have none; consumers label those "Earlier change".
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum RevisionOrigin {
    /// Saved or created in the Kitling editor.
    EditedInKitling,
    /// Adopted from an edit made outside Kitling at a native source path.
    AdoptedFromSource {
        /// The native path the adopted bytes were read from, in its portable form (just the
        /// file name for an import). Revisions written earlier may hold the absolute path.
        path: String,
    },
    /// A copy Kitling delivered to a harness, edited there and taken in as the next version
    /// (docs/library-control-plan.md, Phase 5): the version history says "Edited in
    /// <harness>". Like every origin it is display metadata, so it travels with the history.
    EditedInHarness {
        /// The harness whose copy was edited.
        harness: HarnessId,
        /// The copy's folder or file, in its portable form (`~/…`, or relative to a Project).
        path: String,
    },
    /// A harness copy Kitling saved into Version history before writing its own version over it:
    /// never the head, never pruned, and machine-local (excluded from portable export).
    SavedFromHarness {
        /// The harness whose copy was saved.
        harness: HarnessId,
        /// The copy's folder or file, in its portable form (`~/…`, or relative to a Project).
        path: String,
    },
    /// Produced by resolving a conflict between Kitling and a native source.
    Merged,
    /// Restores the content of an earlier revision of the same Resource.
    Restored {
        /// The earlier revision whose content was restored.
        from_revision_id: RevisionId,
    },
    /// Received from a remote Library through sync.
    ReceivedFromSync {
        /// The remote Library or sync scope the revision arrived from.
        library: String,
    },
    /// Received from an upstream source when the user resolved an update or installed it.
    ReceivedFromUpstream {
        /// What the upstream source is shown as in lists: owner/repository, never a
        /// self-declared name. Display text, like every origin.
        source: String,
        /// The commit the source was pinned to.
        commit: String,
    },
    /// Written by an agent through the command line or MCP: applied at once, so the user can
    /// see who changed it and go back.
    ChangedByAgent {
        /// The agent's name from its `agent:<name>` actor, such as `claude-code`. Self-declared
        /// by the agent: display text, shown through [`agent_display_name`].
        agent: String,
    },
    /// Saved by an agent as an attempt (`save` with `publish: false`): a version that is not the
    /// head and is never delivered until it is published. Stored on the attempt and kept when it
    /// is published; storage reads a published attempt as [`Self::ChangedByAgent`], so history
    /// says "Changed by" for what went live and "Tried by" only for what did not.
    TriedByAgent {
        /// The agent's name from its `agent:<name>` actor; display text, as for
        /// [`Self::ChangedByAgent`].
        agent: String,
    },
}

impl RevisionOrigin {
    /// How a revision with this origin reads once it is the published version: an agent's
    /// attempt reads as its change, every other origin as itself.
    #[must_use]
    pub fn published(self) -> Self {
        match self {
            Self::TriedByAgent { agent } => Self::ChangedByAgent { agent },
            origin => origin,
        }
    }
}

/// How an agent is named in plain words, from the name its client reports.
///
/// Well-known agents (`claude-code`, `codex-mcp-client`) get their product name; `mcp`, the name
/// of a client that never said who it is, is "an agent"; any other name is shown as words.
#[must_use]
pub fn agent_display_name(agent: &str) -> String {
    const KNOWN: [(&str, &str); 6] = [
        ("claude", "Claude"),
        ("codex", "Codex"),
        ("cursor", "Cursor"),
        ("gemini", "Gemini"),
        ("copilot", "Copilot"),
        ("windsurf", "Windsurf"),
    ];
    let lowered = agent.trim().to_ascii_lowercase();
    if let Some((_, name)) = KNOWN.iter().find(|(prefix, _)| lowered.starts_with(prefix)) {
        return (*name).to_owned();
    }
    let words = lowered
        .split(['-', '_', ' '])
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if words.is_empty() || words == "mcp" {
        return "an agent".to_owned();
    }
    let mut characters = words.chars().take(40);
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// Why a Resource revision cannot be restored.
///
/// Every variant leaves the Resource head untouched.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RestoreRevisionError {
    /// The Resource head moved after the caller observed it.
    #[error("Resource {resource_id} head is {actual}, not the expected {expected}")]
    StaleHead {
        resource_id: ResourceId,
        expected: RevisionId,
        actual: RevisionId,
    },
    /// The requested revision does not exist.
    #[error("revision {revision_id} was not found")]
    RevisionNotFound { revision_id: RevisionId },
    /// The requested revision belongs to another Resource.
    #[error("revision {revision_id} does not belong to Resource {resource_id}")]
    WrongResource {
        resource_id: ResourceId,
        revision_id: RevisionId,
    },
    /// The requested revision has no durable local bytes to restore.
    #[error("revision {revision_id} has no local content to restore")]
    ContentUnavailable { revision_id: RevisionId },
    /// An unsaved draft exists; it must be saved or discarded first.
    #[error("Resource {resource_id} has an unsaved draft")]
    DraftPending { resource_id: ResourceId },
    /// The requested revision is already the Resource head.
    #[error("revision {revision_id} is already the current version")]
    AlreadyCurrent { revision_id: RevisionId },
    /// The requested revision has a different Resource kind than the current head.
    #[error("revision {revision_id} has a different Resource kind")]
    KindChanged { revision_id: RevisionId },
}

/// The current metadata state of portable resource intent, bound to its verified identity.
///
/// Locally authored revisions are published only after their exact canonical bundle has been
/// durably pinned and verified, so their `content_available` value is true at first publication.
/// False remains representable for compatible legacy or remote metadata that has not supplied
/// durable local bytes and must never be selected as a local Resource head.
///
/// The identity is private: a value of this type always carries an identity that was computed
/// from (or verified against) its content. Fields are readable through [`Deref`]. The optional
/// [`RevisionOrigin`] is display metadata outside the identity and outside serialization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceRevision {
    revision_id: RevisionId,
    content: RevisionContent,
    origin: Option<RevisionOrigin>,
    /// Whether this revision is an attempt that was never published (display metadata, like
    /// `origin`: outside the identity and outside serialization).
    unpublished: bool,
    /// Whether this revision is a harness copy saved before syncing (display metadata, like
    /// `origin` and `unpublished`: outside the identity and outside serialization).
    saved_copy: bool,
}

impl ResourceRevision {
    /// Seals new revision content with a freshly computed V1 identity.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the content has no device identity or an invalid parent
    /// topology.
    pub fn seal(content: RevisionContent) -> Result<Self, ValidationError> {
        let revision_id = RevisionHashV1::from_content(&content)?.revision_id();
        Ok(Self {
            revision_id,
            content,
            origin: None,
            unpublished: false,
            saved_copy: false,
        })
    }

    /// Binds stored or remote content to a declared identity after recomputing it.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the identity has an unknown shape, the content cannot be
    /// hashed, or the recomputed identity differs.
    pub fn verify(
        revision_id: RevisionId,
        content: RevisionContent,
    ) -> Result<Self, ValidationError> {
        if !is_prefixed_sha256(revision_id.as_str()) {
            return Err(ValidationError::new(
                "Resource revision identity has an unknown scheme",
                "revisionId",
            ));
        }
        let calculated = RevisionHashV1::from_content(&content)?.revision_id();
        if calculated != revision_id {
            return Err(ValidationError::new(
                "Resource revision identity does not match its content",
                "revisionId",
            ));
        }
        Ok(Self {
            revision_id,
            content,
            origin: None,
            unpublished: false,
            saved_copy: false,
        })
    }

    /// Attaches display-only origin metadata; identity and content are unchanged.
    #[must_use]
    pub fn with_origin(mut self, origin: Option<RevisionOrigin>) -> Self {
        self.origin = origin;
        self
    }

    /// Returns where this revision came from, or `None` for revisions recorded before origins.
    #[must_use]
    pub const fn origin(&self) -> Option<&RevisionOrigin> {
        self.origin.as_ref()
    }

    /// Marks whether this revision is an unpublished attempt; identity and content are unchanged.
    #[must_use]
    pub const fn with_unpublished(mut self, unpublished: bool) -> Self {
        self.unpublished = unpublished;
        self
    }

    /// Whether this revision is an attempt that is not published: never the head, never
    /// delivered.
    #[must_use]
    pub const fn is_unpublished(&self) -> bool {
        self.unpublished
    }

    /// Marks whether this revision is a harness copy saved before syncing; identity and content
    /// are unchanged.
    #[must_use]
    pub const fn with_saved_copy(mut self, saved_copy: bool) -> Self {
        self.saved_copy = saved_copy;
        self
    }

    /// Whether this revision is a harness copy saved before syncing: never the head, never
    /// pruned.
    #[must_use]
    pub const fn is_saved_copy(&self) -> bool {
        self.saved_copy
    }

    /// Returns the verified revision identity.
    #[must_use]
    pub const fn revision_id(&self) -> &RevisionId {
        &self.revision_id
    }

    /// Returns the sealed content.
    #[must_use]
    pub const fn content(&self) -> &RevisionContent {
        &self.content
    }

    /// Splits the revision into its identity and content.
    #[must_use]
    pub fn into_parts(self) -> (RevisionId, RevisionContent) {
        (self.revision_id, self.content)
    }
}

impl Deref for ResourceRevision {
    type Target = RevisionContent;

    fn deref(&self) -> &Self::Target {
        &self.content
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RevisionWireRef<'a> {
    revision_id: &'a RevisionId,
    #[serde(flatten)]
    content: &'a RevisionContent,
}

impl Serialize for ResourceRevision {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        RevisionWireRef {
            revision_id: &self.revision_id,
            content: &self.content,
        }
        .serialize(serializer)
    }
}

/// A decoded but not yet verified revision record.
///
/// Storage and transports decode into this type, supply any normalized state kept outside the
/// payload (such as parent edges), and then call [`Self::verify`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RevisionRecord {
    pub revision_id: RevisionId,
    #[serde(flatten)]
    pub content: RevisionContent,
}

impl RevisionRecord {
    /// Verifies the record's declared identity against its content.
    ///
    /// # Errors
    ///
    /// Returns the verification error described by [`ResourceRevision::verify`].
    pub fn verify(self) -> Result<ResourceRevision, ValidationError> {
        ResourceRevision::verify(self.revision_id, self.content)
    }
}

impl<'de> Deserialize<'de> for ResourceRevision {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        RevisionRecord::deserialize(deserializer)?
            .verify()
            .map_err(serde::de::Error::custom)
    }
}

fn require_device_id(content: &RevisionContent) -> Result<&DeviceId, ValidationError> {
    content.device_id.as_ref().ok_or_else(|| {
        ValidationError::new("A Resource revision requires a device identity", "deviceId")
    })
}

pub(crate) fn text(value: &str) -> CanonicalValue {
    CanonicalValue::string(value)
}

pub(crate) fn instruction_value(instruction: Option<&InstructionConfig>) -> CanonicalValue {
    instruction.map_or(CanonicalValue::Null, |instruction| {
        CanonicalValue::object([
            (
                "harness",
                CanonicalValue::optional_string(instruction.harness.map(HarnessId::wire_value)),
            ),
            ("placement", text(instruction.placement.wire_value())),
            (
                "relativePath",
                CanonicalValue::optional_string(instruction.relative_path.as_deref()),
            ),
        ])
    })
}

pub(crate) fn invocation_policy_value(policy: InvocationPolicy) -> CanonicalValue {
    CanonicalValue::object([
        (
            "allowModelInvocation",
            CanonicalValue::Bool(policy.allow_model_invocation),
        ),
        ("user", text(policy.user.wire_value())),
    ])
}

pub(crate) fn files_value(files: &[ResourceFile]) -> CanonicalValue {
    let mut files = files.iter().collect::<Vec<_>>();
    files.sort_by(|left, right| {
        left.relative_path
            .as_bytes()
            .cmp(right.relative_path.as_bytes())
    });
    CanonicalValue::Array(
        files
            .into_iter()
            .map(|file| {
                CanonicalValue::object([
                    ("relativePath", text(&file.relative_path)),
                    ("digest", text(&file.digest)),
                    ("size", CanonicalValue::Integer(file.size)),
                    ("mediaType", text(&file.media_type)),
                    ("executable", CanonicalValue::Bool(file.executable)),
                ])
            })
            .collect(),
    )
}

fn sources_value(sources: &[crate::lineage::RevisionSource]) -> CanonicalValue {
    CanonicalValue::Array(
        sources
            .iter()
            .map(|source| {
                CanonicalValue::object([
                    ("sourceId", text(&source.source_id)),
                    ("harness", text(source.harness.wire_value())),
                    ("scope", text(source.scope.wire_value())),
                    (
                        "projectId",
                        CanonicalValue::optional_string(source.project_id.as_deref()),
                    ),
                    ("logicalPath", text(&source.logical_path)),
                    ("format", text(source.format.wire_value())),
                    ("adoptedDigest", text(&source.adopted_digest)),
                ])
            })
            .collect(),
    )
}

/// The V1 identity input: primitive fields with an explicit canonical encoding.
///
/// Adding, removing, or renaming a key here is an identity-scheme change and requires a new
/// `RevisionHashV2`; it can never happen implicitly through a shared wire type.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionHashV1 {
    document: CanonicalValue,
}

impl RevisionHashV1 {
    /// Schema tag embedded in every V1 identity document.
    pub const SCHEMA: &'static str = "kitling.revision.v1";

    /// Builds the V1 identity input from revision content.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the content has no device identity or an invalid parent
    /// topology.
    pub fn from_content(content: &RevisionContent) -> Result<Self, ValidationError> {
        let device_id = require_device_id(content)?;
        content.parents.validate_for_revision(content.tombstone)?;
        let instruction = instruction_value(content.instruction.as_ref());
        let files = files_value(&content.files);
        let sources = sources_value(&content.provenance.sources);
        let document = CanonicalValue::object([
            ("schema", text(Self::SCHEMA)),
            ("resourceId", text(content.resource_id.as_str())),
            ("name", text(&content.name)),
            ("description", text(&content.description)),
            ("kind", text(content.kind.wire_value())),
            (
                "invocationPolicy",
                invocation_policy_value(content.invocation_policy),
            ),
            ("instruction", instruction),
            ("version", text(&content.version)),
            ("author", text(&content.author)),
            (
                "tags",
                CanonicalValue::Array(content.tags.iter().map(|tag| text(tag)).collect()),
            ),
            ("entrypointPath", text(&content.entrypoint_path)),
            ("bundleDigest", text(content.bundle_digest.as_str())),
            ("files", files),
            (
                "provenance",
                CanonicalValue::object([
                    ("origin", text(content.provenance.origin.wire_value())),
                    ("sources", sources),
                ]),
            ),
            ("createdAt", text(&content.created_at)),
            ("tombstone", CanonicalValue::Bool(content.tombstone)),
            ("deviceId", text(device_id.as_str())),
            (
                "parents",
                CanonicalValue::Array(
                    content
                        .parents
                        .as_slice()
                        .iter()
                        .map(|parent| text(parent.as_str()))
                        .collect(),
                ),
            ),
        ]);
        Ok(Self { document })
    }

    /// Returns the exact canonical bytes that are hashed.
    #[must_use]
    pub fn canonical_json(&self) -> String {
        self.document.encode()
    }

    /// Returns the `sha256:`-prefixed identity of the canonical encoding.
    #[must_use]
    pub fn revision_id(&self) -> RevisionId {
        RevisionId::from_trusted(format!(
            "{SHA256_PREFIX}{}",
            sha256_hex(self.canonical_json())
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lineage::RevisionSource,
        resource::{
            InstructionPlacement, InvocationSetting, RepresentationFormat, ResourceOrigin, Scope,
        },
    };

    fn content(parents: RevisionParents) -> RevisionContent {
        RevisionContent {
            resource_id: ResourceId::new("resource-1"),
            name: "Review \"quoted\"\n".into(),
            description: "Description é".into(),
            kind: ResourceKind::Instruction,
            invocation_policy: InvocationPolicy {
                allow_model_invocation: false,
                user: InvocationSetting::Inherit,
            },
            instruction: Some(InstructionConfig {
                harness: Some(HarnessId::Codex),
                placement: InstructionPlacement::User,
                relative_path: None,
            }),
            version: "1.0.0".into(),
            author: "You".into(),
            tags: vec!["b".into(), "a".into()],
            entrypoint_path: "AGENTS.md".into(),
            bundle_digest: BundleDigest::from_trusted("legacy-bundle".into()),
            files: vec![
                ResourceFile {
                    relative_path: "z.txt".into(),
                    digest: "d2".into(),
                    size: 2,
                    media_type: "text/plain".into(),
                    executable: true,
                },
                ResourceFile {
                    relative_path: "AGENTS.md".into(),
                    digest: "d1".into(),
                    size: 14,
                    media_type: "text/markdown".into(),
                    executable: false,
                },
            ],
            provenance: RevisionProvenance {
                origin: ResourceOrigin::AdoptedFromHarness,
                sources: vec![RevisionSource {
                    source_id: "source-1".into(),
                    harness: HarnessId::Codex,
                    scope: Scope::User,
                    project_id: None,
                    logical_path: ".codex/AGENTS.md".into(),
                    format: RepresentationFormat::PortableMarkdown,
                    adopted_digest: "adopted".into(),
                }],
            },
            created_at: "2026-08-24T00:00:00Z".into(),
            content_available: true,
            tombstone: false,
            device_id: Some(DeviceId::new("device")),
            parents,
        }
    }

    fn golden_parent() -> RevisionParents {
        RevisionParents::ordinary(RevisionId::new("a".repeat(64)))
    }

    const V1_GOLDEN: &str =
        "sha256:9e2cbb917ba0e20b0e3f3eeb04d2ce9ed2ec4ecd9f106500c7a80d3f2af8eb08";

    #[test]
    fn v1_golden_vector_and_canonical_bytes_are_frozen() -> Result<(), ValidationError> {
        let hash = RevisionHashV1::from_content(&content(golden_parent()))?;
        assert_eq!(
            hash.canonical_json(),
            concat!(
                r#"{"author":"You","bundleDigest":"legacy-bundle","createdAt":"2026-08-24T00:00:00Z","#,
                r#""description":"Description é","deviceId":"device","entrypointPath":"AGENTS.md","#,
                r#""files":[{"digest":"d1","executable":false,"mediaType":"text/markdown","relativePath":"AGENTS.md","size":14},"#,
                r#"{"digest":"d2","executable":true,"mediaType":"text/plain","relativePath":"z.txt","size":2}],"#,
                r#""instruction":{"harness":"codex","placement":"user","relativePath":null},"#,
                r#""invocationPolicy":{"allowModelInvocation":false,"user":"inherit"},"#,
                r#""kind":"instruction","name":"Review \"quoted\"\n","#,
                r#""parents":["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"],"#,
                r#""provenance":{"origin":"adopted","sources":[{"adoptedDigest":"adopted","format":"portable-markdown","harness":"codex","logicalPath":".codex/AGENTS.md","projectId":null,"scope":"user","sourceId":"source-1"}]},"#,
                r#""resourceId":"resource-1","schema":"kitling.revision.v1","tags":["b","a"],"tombstone":false,"version":"1.0.0"}"#,
            )
        );
        assert_eq!(hash.revision_id().as_str(), V1_GOLDEN);
        Ok(())
    }

    #[test]
    fn seal_uses_v1_and_verify_rejects_other_identities() -> Result<(), ValidationError> {
        let sealed = ResourceRevision::seal(content(RevisionParents::initial()))?;
        assert!(sealed.revision_id().as_str().starts_with("sha256:"));

        assert!(
            ResourceRevision::verify(
                RevisionId::new("a".repeat(64)),
                content(RevisionParents::initial())
            )
            .is_err()
        );

        let mut tampered = content(RevisionParents::initial());
        tampered.name = "Other".into();
        assert!(ResourceRevision::verify(sealed.revision_id().clone(), tampered).is_err());
        assert!(
            ResourceRevision::verify(
                RevisionId::new("placeholder"),
                content(RevisionParents::initial())
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn identity_ignores_content_availability_and_file_order_but_binds_parents()
    -> Result<(), ValidationError> {
        let base = ResourceRevision::seal(content(RevisionParents::initial()))?;
        let mut unavailable = content(RevisionParents::initial());
        unavailable.content_available = false;
        unavailable.files.reverse();
        assert_eq!(
            ResourceRevision::seal(unavailable)?.revision_id(),
            base.revision_id()
        );
        let child = ResourceRevision::seal(content(RevisionParents::ordinary(
            base.revision_id().clone(),
        )))?;
        assert_ne!(child.revision_id(), base.revision_id());
        Ok(())
    }

    #[test]
    fn origin_is_display_metadata_outside_identity_digest_and_payload()
    -> Result<(), Box<dyn std::error::Error>> {
        let plain = ResourceRevision::seal(content(RevisionParents::initial()))?;
        let restored = ResourceRevision::seal(content(RevisionParents::initial()))?.with_origin(
            Some(RevisionOrigin::Restored {
                from_revision_id: RevisionId::new("sha256:earlier"),
            }),
        );
        assert_eq!(restored.revision_id(), plain.revision_id());
        assert_eq!(restored.bundle_digest, plain.bundle_digest);
        assert_eq!(
            serde_json::to_value(&restored)?,
            serde_json::to_value(&plain)?
        );
        assert_eq!(plain.origin(), None);
        assert_eq!(
            restored.origin(),
            Some(&RevisionOrigin::Restored {
                from_revision_id: RevisionId::new("sha256:earlier"),
            })
        );
        assert_eq!(
            serde_json::to_value(restored.origin())?,
            serde_json::json!({"kind": "restored", "fromRevisionId": "sha256:earlier"})
        );
        for origin in [
            RevisionOrigin::EditedInKitling,
            RevisionOrigin::AdoptedFromSource {
                path: "/home/.claude/skills/a".into(),
            },
            RevisionOrigin::EditedInHarness {
                harness: HarnessId::ClaudeCode,
                path: "~/.claude/skills/kitling/skills/a".into(),
            },
            RevisionOrigin::SavedFromHarness {
                harness: HarnessId::Cursor,
                path: "~/.cursor/skills/a".into(),
            },
            RevisionOrigin::Merged,
            RevisionOrigin::ReceivedFromSync {
                library: "Team".into(),
            },
            RevisionOrigin::ReceivedFromUpstream {
                source: "acme/skills".into(),
                commit: "a".repeat(40),
            },
            RevisionOrigin::ChangedByAgent {
                agent: "claude-code".into(),
            },
        ] {
            let encoded = serde_json::to_string(&origin)?;
            assert_eq!(serde_json::from_str::<RevisionOrigin>(&encoded)?, origin);
        }
        assert_eq!(
            serde_json::to_value(RevisionOrigin::SavedFromHarness {
                harness: HarnessId::Cursor,
                path: "~/.cursor/skills/a".into(),
            })?,
            serde_json::json!({
                "kind": "saved-from-harness",
                "harness": "cursor",
                "path": "~/.cursor/skills/a",
            })
        );
        let saved_copy =
            ResourceRevision::seal(content(RevisionParents::initial()))?.with_saved_copy(true);
        assert!(!plain.is_saved_copy());
        assert!(saved_copy.is_saved_copy());
        assert_eq!(saved_copy.revision_id(), plain.revision_id());
        assert_eq!(
            serde_json::to_value(&saved_copy)?,
            serde_json::to_value(&plain)?
        );
        Ok(())
    }

    #[test]
    fn serde_round_trip_preserves_parents_and_verifies() -> Result<(), Box<dyn std::error::Error>> {
        let parent = ResourceRevision::seal(content(RevisionParents::initial()))?;
        let child = ResourceRevision::seal(content(RevisionParents::ordinary(
            parent.revision_id().clone(),
        )))?;
        let encoded = serde_json::to_value(&child)?;
        assert_eq!(
            encoded["parents"],
            serde_json::json!([parent.revision_id().as_str()])
        );
        assert_eq!(
            serde_json::from_value::<ResourceRevision>(encoded.clone())?,
            child
        );

        let mut forged = encoded;
        forged["name"] = serde_json::json!("forged");
        assert!(serde_json::from_value::<ResourceRevision>(forged).is_err());
        Ok(())
    }
}
