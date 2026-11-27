//! Revision provenance, parent lineage, heads, and write preconditions.

use crate::bundle_digest::{SHA256_PREFIX, is_prefixed_sha256};
use crate::canonical_json::CanonicalValue;
use crate::digest::sha256_hex;
use crate::errors::ValidationError;
use crate::harness::HarnessId;
use crate::identifiers::{BundleDigest, ResourceId, RevisionId};
use crate::model_support::deserialize_required_nullable;
use crate::resource::{RepresentationFormat, Resource, ResourceOrigin, Scope};
use crate::revision::{files_value, instruction_value, invocation_policy_value, text};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Component, Path};

/// Native-source provenance safe to retain with the current portable library state.
///
/// Machine-local real paths are deliberately excluded. The source capsule remains a local
/// artifact addressed by the app, while this value is safe to use in a logical revision record.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionSource {
    pub source_id: String,
    pub harness: HarnessId,
    pub scope: Scope,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub project_id: Option<String>,
    pub logical_path: String,
    pub format: RepresentationFormat,
    pub adopted_digest: String,
}

/// Turns an absolute native path into a path that names no machine.
///
/// A Project-scope path under `project_root` becomes relative to that root (`.` for the root
/// itself). A User-scope path under `home_dir` becomes `~/` plus its path below home (`~` for
/// home itself). Any other absolute path keeps only its final component, the bundle or file
/// name, so no machine-specific prefix survives. A relative path is already portable and is
/// returned unchanged. Separators are always `/`.
#[must_use]
pub fn portable_source_path(
    native_path: &str,
    scope: Scope,
    project_root: Option<&Path>,
    home_dir: Option<&Path>,
) -> String {
    let path = Path::new(native_path);
    if !path.is_absolute() {
        return native_path.to_owned();
    }
    let (root, prefix, itself) = match scope {
        Scope::Project => (project_root, "", "."),
        Scope::User => (home_dir, "~/", "~"),
    };
    if let Some(relative) = root.and_then(|root| path.strip_prefix(root).ok()) {
        let relative = relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_string_lossy()),
                _ => None,
            })
            .collect::<Vec<_>>();
        return if relative.is_empty() {
            itself.to_owned()
        } else {
            format!("{prefix}{}", relative.join("/"))
        };
    }
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Provenance attached to one current portable resource state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionProvenance {
    pub origin: ResourceOrigin,
    pub sources: Vec<RevisionSource>,
}

/// Ordered parent identities for an immutable Resource revision.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct RevisionParents(Vec<RevisionId>);

impl RevisionParents {
    /// Constructs the zero-parent state of an initial revision.
    #[must_use]
    pub const fn initial() -> Self {
        Self(Vec::new())
    }

    /// Constructs the one-parent state of an ordinary revision.
    #[must_use]
    pub fn ordinary(parent: RevisionId) -> Self {
        Self(vec![parent])
    }

    /// Constructs the required one-parent state for a tombstone revision.
    #[must_use]
    pub fn tombstone(deleted_head: RevisionId) -> Self {
        Self(vec![deleted_head])
    }

    /// Constructs the two-parent state of a merge revision.
    ///
    /// # Errors
    ///
    /// Returns a validation error when both parent identities are the same.
    pub fn merge(left: RevisionId, right: RevisionId) -> Result<Self, ValidationError> {
        Self::try_new(vec![left, right])
    }

    /// Validates an ordered set of zero, one, or two distinct revision parents.
    ///
    /// # Errors
    ///
    /// Returns a validation error for more than two parents or a duplicate parent identity.
    pub fn try_new(parents: Vec<RevisionId>) -> Result<Self, ValidationError> {
        if parents.len() > 2 {
            return Err(ValidationError::new(
                "A Resource revision may have at most two parents",
                "parents",
            ));
        }
        if parents.len() == 2 && parents[0] == parents[1] {
            return Err(ValidationError::new(
                "A merge revision requires two distinct parents",
                "parents",
            ));
        }
        let mut parents = parents;
        parents.sort_unstable();
        Ok(Self(parents))
    }

    #[must_use]
    pub fn as_slice(&self) -> &[RevisionId] {
        &self.0
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Validates the parent shape against the revision's tombstone flag.
    ///
    /// # Errors
    ///
    /// Returns a validation error when a tombstone does not identify exactly one deleted head.
    pub fn validate_for_revision(&self, tombstone: bool) -> Result<(), ValidationError> {
        if tombstone && self.len() != 1 {
            return Err(ValidationError::new(
                "A tombstone revision requires exactly one parent",
                "parents",
            ));
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for RevisionParents {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let parents = Vec::<RevisionId>::deserialize(deserializer)?;
        Self::try_new(parents).map_err(serde::de::Error::custom)
    }
}

/// Selected local head for one current Resource projection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceHead {
    pub resource_id: ResourceId,
    pub revision_id: RevisionId,
}

impl ResourceHead {
    #[must_use]
    pub const fn new(resource_id: ResourceId, revision_id: RevisionId) -> Self {
        Self {
            resource_id,
            revision_id,
        }
    }
}

/// A digest of what was authored into a Resource, ignoring how its head got there.
///
/// It covers the Resource's identity and every field a person or agent writes: name,
/// description, kind, invocation policy, instruction placement, version, author, tags,
/// entrypoint path, bundle digest, and file manifest. Provenance (native sources and origin),
/// timestamps, parents, and device identity are left out, so a metadata-only revision, such as
/// linking a delivered native copy, keeps the digest while any authored change moves it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct AuthoredDigest(String);

impl AuthoredDigest {
    /// Schema tag embedded in every V1 authored-state document.
    pub const SCHEMA: &'static str = "kitling.authored.v1";

    /// Computes the authored digest of a Resource's current state.
    #[must_use]
    pub fn of(resource: &Resource) -> Self {
        let document = CanonicalValue::object([
            ("schema", text(Self::SCHEMA)),
            ("resourceId", text(resource.id.as_str())),
            ("name", text(&resource.name)),
            ("description", text(&resource.description)),
            ("kind", text(resource.kind.wire_value())),
            (
                "invocationPolicy",
                invocation_policy_value(resource.invocation_policy),
            ),
            (
                "instruction",
                instruction_value(resource.instruction.as_ref()),
            ),
            ("version", text(&resource.version)),
            ("author", text(&resource.author)),
            (
                "tags",
                CanonicalValue::Array(resource.tags.iter().map(|tag| text(tag)).collect()),
            ),
            ("entrypointPath", text(&resource.entrypoint_path)),
            ("bundleDigest", text(resource.bundle_digest.as_str())),
            ("files", files_value(&resource.files)),
        ]);
        Self(format!("{SHA256_PREFIX}{}", sha256_hex(document.encode())))
    }

    /// Validates a digest received back from a caller.
    ///
    /// # Errors
    ///
    /// Returns a validation error unless the value is `sha256:` and 64 lowercase hex characters.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if !is_prefixed_sha256(&value) {
            return Err(ValidationError::new(
                "An authored digest must be sha256: followed by 64 lowercase hex characters",
                "authoredDigest",
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AuthoredDigest {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl fmt::Display for AuthoredDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Optimistic concurrency evidence captured from the read model before a mutation or plan.
///
/// The immutable head revision identifies the complete Resource state, so the app and every
/// plan pin it exactly. Workflows whose correctness depends on the canonical bytes
/// (installation, preview, deletion) additionally pin the bundle digest they reviewed. Agents
/// name only the authored state they read, because metadata-only revisions (a delivered copy
/// linked back, usage, sync) move the head without changing anything they wrote. Wall-clock
/// timestamps are never used as preconditions.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Precondition {
    /// The Resource head must still be exactly this revision.
    Head(RevisionId),
    /// The Resource head and its canonical bundle must both be unchanged.
    HeadAndBundle {
        head: RevisionId,
        bundle_digest: BundleDigest,
    },
    /// The Resource's authored state must be unchanged, whichever revision is its head.
    Authored(AuthoredDigest),
}

impl Precondition {
    /// Returns the expected head revision, when the precondition pins one.
    #[must_use]
    pub const fn head(&self) -> Option<&RevisionId> {
        match self {
            Self::Head(head) | Self::HeadAndBundle { head, .. } => Some(head),
            Self::Authored(_) => None,
        }
    }

    /// Returns the expected canonical bundle digest, when bytes are pinned separately.
    #[must_use]
    pub const fn bundle_digest(&self) -> Option<&BundleDigest> {
        match self {
            Self::Head(_) | Self::Authored(_) => None,
            Self::HeadAndBundle { bundle_digest, .. } => Some(bundle_digest),
        }
    }

    /// Checks the precondition against the current authoritative state: the Resource's selected
    /// head (`None` when it has none) and the Resource at that head.
    ///
    /// # Errors
    ///
    /// Returns a typed conflict naming the Resource when the head, pinned bundle, or authored
    /// state changed, or when the Resource has no head.
    pub fn check(
        &self,
        resource_id: &ResourceId,
        actual_head: Option<&RevisionId>,
        actual: &Resource,
    ) -> Result<(), crate::errors::ConflictError> {
        let unchanged = actual_head.is_some()
            && match self {
                Self::Head(head) => actual_head == Some(head),
                Self::HeadAndBundle {
                    head,
                    bundle_digest,
                } => actual_head == Some(head) && *bundle_digest == actual.bundle_digest,
                Self::Authored(expected) => *expected == AuthoredDigest::of(actual),
            };
        if !unchanged {
            return Err(crate::errors::ConflictError::stale_resource(
                "The Resource changed since it was reviewed; refresh and try again",
                resource_id.as_str(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::portable_source_path;
    use crate::resource::Scope;
    use std::path::Path;

    fn home() -> &'static Path {
        Path::new("/Users/ada")
    }

    fn project() -> &'static Path {
        Path::new("/Users/ada/code/app")
    }

    #[test]
    fn project_paths_become_relative_to_the_project_root() {
        assert_eq!(
            portable_source_path(
                "/Users/ada/code/app/.cursor/skills/review",
                Scope::Project,
                Some(project()),
                Some(home())
            ),
            ".cursor/skills/review"
        );
        assert_eq!(
            portable_source_path(
                "/Users/ada/code/app",
                Scope::Project,
                Some(project()),
                Some(home())
            ),
            "."
        );
    }

    #[test]
    fn user_paths_under_home_become_home_relative() {
        assert_eq!(
            portable_source_path(
                "/Users/ada/.cursor/skills/review",
                Scope::User,
                Some(project()),
                Some(home())
            ),
            "~/.cursor/skills/review"
        );
        assert_eq!(
            portable_source_path("/Users/ada", Scope::User, Some(project()), Some(home())),
            "~"
        );
    }

    /// A user root outside home, such as a `CLAUDE_CONFIG_DIR` override, and a Project path
    /// outside its root keep only their bundle or file name.
    #[test]
    fn paths_outside_their_root_keep_only_their_final_component() {
        assert_eq!(
            portable_source_path(
                "/opt/claude-config/skills/review",
                Scope::User,
                Some(project()),
                Some(home())
            ),
            "review"
        );
        assert_eq!(
            portable_source_path(
                "/Users/ada/.claude/CLAUDE.md",
                Scope::Project,
                Some(project()),
                Some(home())
            ),
            "CLAUDE.md"
        );
        assert_eq!(
            portable_source_path(
                "/Users/ada/.cursor/skills/review",
                Scope::User,
                Some(project()),
                None
            ),
            "review"
        );
        assert_eq!(
            portable_source_path(
                "/Users/ada/code/app/AGENTS.md",
                Scope::Project,
                None,
                Some(home())
            ),
            "AGENTS.md"
        );
        // A user path is never read relative to a Project root, nor a Project path to home.
        assert_eq!(
            portable_source_path(
                "/Users/ada/code/app/AGENTS.md",
                Scope::User,
                Some(project()),
                None
            ),
            "AGENTS.md"
        );
    }

    #[test]
    fn relative_paths_are_already_portable() {
        for path in [
            "~/.cursor/skills/review",
            ".agents/skills/review",
            "review.md",
        ] {
            assert_eq!(
                portable_source_path(path, Scope::User, Some(project()), Some(home())),
                path
            );
        }
    }
}
