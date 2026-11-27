//! Native discovery locations, candidates, scans, and reports.

use crate::harness::HarnessId;
use crate::model_support::deserialize_required_nullable;
use crate::resource::{
    InvocationPolicy, RepresentationFormat, ResourceFile, ResourceKind, Scope, SourceOwnership,
    SourceTracking,
};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

string_enum!(DiscoveryStatus {
    New => "new",
    Adopted => "adopted",
    Updated => "updated",
    Superseded => "superseded",
    Conflict => "conflict",
    Invalid => "invalid",
    Blocked => "blocked",
});

impl DiscoveryStatus {
    /// Returns the source-tracking label implied by discovery classification.
    #[must_use]
    pub const fn tracking(self) -> SourceTracking {
        match self {
            Self::Adopted | Self::Updated | Self::Superseded => SourceTracking::Tracked,
            Self::New | Self::Conflict | Self::Invalid | Self::Blocked => SourceTracking::Untracked,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryLocation {
    pub harness: HarnessId,
    pub scope: Scope,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub project_id: Option<String>,
    pub logical_path: String,
    pub real_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    pub format: RepresentationFormat,
    pub fingerprint: String,
    /// Whether git tracks the files here (the team's) or not (the person's own).
    #[serde(default, skip_serializing_if = "SourceOwnership::is_uncommitted")]
    pub ownership: SourceOwnership,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredResource {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub kind: ResourceKind,
    pub entrypoint_path: String,
    pub fingerprint: String,
    pub status: DiscoveryStatus,
    pub files: Vec<ResourceFile>,
    pub locations: Vec<DiscoveryLocation>,
    pub diagnostics: Vec<String>,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub linked_resource_id: Option<String>,
}

/// One safely read native file belonging to an observed source.
///
/// This representation is intentionally adapter-neutral: the harness adapter owns how bytes
/// are discovered, while the application layer owns whether they may be adopted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryFile {
    pub manifest: ResourceFile,
    pub content: Vec<u8>,
}

/// A deterministic metadata repair that can be applied to the Library representation without
/// changing the native source bundle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MetadataRepair {
    MissingDescription { suggested_description: String },
}

/// A bounded, read-only observation of one native source and its verified bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryCandidate {
    pub item: DiscoveredResource,
    /// Immutable verified bytes shared by cloned discovery and reconciliation projections.
    pub files: Arc<[DiscoveryFile]>,
    pub metadata_repair: Option<MetadataRepair>,
    pub invocation_policy: InvocationPolicy,
}

/// What a copy's own files state about its Resource.
///
/// Discovery otherwise derives the description from the body and takes the Harness's default
/// invocation policy. Of copies of one Resource in several Harness formats, the one stating more
/// is the fuller version: an `OpenCode` command states both, a Codex prompt neither.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DeclaredMetadata {
    pub description: bool,
    pub invocation_policy: bool,
}

impl DeclaredMetadata {
    /// How many of the two the copy states.
    #[must_use]
    pub fn fullness(self) -> u8 {
        u8::from(self.description) + u8::from(self.invocation_policy)
    }
}

/// Read-only native discovery output. Adoption is a separate application command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryScan {
    pub report: DiscoveryReport,
    pub candidates: Vec<DiscoveryCandidate>,
}

/// Why discovery skipped something or could not finish a Harness scan.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum DiscoveryDiagnosticKind {
    /// A resource entry is a symbolic link whose target does not resolve or cannot be read.
    BrokenSymlink,
    /// A skill-tree entry is a symbolic link to something other than a Skill bundle.
    SymlinkNotSkillBundle,
    SymlinkInsideBundle,
    SpecialFileAtRoot,
    SpecialFileInsideBundle,
    OversizedFile,
    FileCountLimitExceeded,
    TotalByteLimitExceeded,
    /// A bundle holds a name that is not UTF-8 or not one plain path component.
    UnreadableName,
    /// Two names in a bundle would be one file on a case- or normalisation-insensitive disk.
    CollidingNames,
    /// A version-control folder (`.git`, `.hg`, `.svn`) was left out of a bundle.
    VersionControlFolder,
    /// One bundle could not be read (it changed while being read, or a folder in it may not be
    /// listed). The rest of the Harness was scanned; the bundle's last observation, if any, is
    /// kept and blocked until a later scan reads it.
    UnreadableBundle,
    /// A Harness's user or project roots could not be scanned, so the observation is incomplete.
    DiscoveryUnavailable {
        scope: Scope,
        harness_name: String,
    },
}

/// One structured discovery diagnostic.
///
/// `Display` renders the user-facing message, which never includes a path or file content.
/// `path` identifies the affected native entry for in-process reconciliation only (for example to
/// tell a tracked broken link from an untracked one); it is excluded from `Display` and from the
/// serialized form so a report stays path-free wherever it is shown or written.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryDiagnostic {
    #[serde(flatten)]
    pub kind: DiscoveryDiagnosticKind,
    /// The Harness whose scan produced the diagnostic, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessId>,
    #[serde(skip)]
    pub path: Option<PathBuf>,
}

impl DiscoveryDiagnostic {
    #[must_use]
    pub const fn new(kind: DiscoveryDiagnosticKind) -> Self {
        Self {
            kind,
            harness: None,
            path: None,
        }
    }

    /// Records the affected native entry; see the type docs for how it is kept private.
    #[must_use]
    pub fn at(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Returns whether part of the observation is unknown, as opposed to a complete observation
    /// that skipped a known-bad entry.
    #[must_use]
    pub const fn is_incomplete_observation(&self) -> bool {
        matches!(
            self.kind,
            DiscoveryDiagnosticKind::DiscoveryUnavailable { .. }
        )
    }
}

impl fmt::Display for DiscoveryDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match &self.kind {
            DiscoveryDiagnosticKind::BrokenSymlink => {
                "Skipped broken or inaccessible symbolic link"
            }
            DiscoveryDiagnosticKind::SymlinkNotSkillBundle => {
                "Skipped symbolic link that does not point to a Skill bundle"
            }
            DiscoveryDiagnosticKind::SymlinkInsideBundle => "Skipped symbolic link inside bundle",
            DiscoveryDiagnosticKind::SpecialFileAtRoot => {
                "Skipped special file at a discovery root"
            }
            DiscoveryDiagnosticKind::SpecialFileInsideBundle => {
                "Skipped special file inside bundle"
            }
            DiscoveryDiagnosticKind::OversizedFile => "Skipped oversized bundle file",
            DiscoveryDiagnosticKind::FileCountLimitExceeded => {
                "Skipped bundle because the file-count limit was exceeded"
            }
            DiscoveryDiagnosticKind::TotalByteLimitExceeded => {
                "Skipped bundle because the total byte limit was exceeded"
            }
            DiscoveryDiagnosticKind::UnreadableName => {
                "Skipped bundle because a file name is not valid UTF-8"
            }
            DiscoveryDiagnosticKind::CollidingNames => {
                "Skipped bundle because two file names differ only by case or accents"
            }
            DiscoveryDiagnosticKind::VersionControlFolder => "Skipped version-control folder",
            DiscoveryDiagnosticKind::UnreadableBundle => {
                "Skipped a bundle that could not be read; its last reading is kept"
            }
            DiscoveryDiagnosticKind::DiscoveryUnavailable {
                scope,
                harness_name,
            } => {
                return write!(
                    formatter,
                    "{harness_name} {} discovery was unavailable",
                    scope.wire_value()
                );
            }
        };
        formatter.write_str(message)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryReport {
    /// Timestamp of the complete source discovery pass represented by this report.
    pub scanned_at: String,
    pub items: Vec<DiscoveredResource>,
    pub diagnostics: Vec<DiscoveryDiagnostic>,
    pub excluded_surfaces: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconciliationSummary {
    pub scanned_count: u64,
    pub adopted_count: u64,
    pub linked_count: u64,
    pub updated_count: u64,
    pub attention_count: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_messages_are_path_free_and_serialize_without_paths()
    -> Result<(), serde_json::Error> {
        let broken = DiscoveryDiagnostic {
            harness: Some(HarnessId::ClaudeCode),
            ..DiscoveryDiagnostic::new(DiscoveryDiagnosticKind::BrokenSymlink)
                .at("/home/user/.claude/skills/private")
        };
        assert_eq!(
            broken.to_string(),
            "Skipped broken or inaccessible symbolic link"
        );
        assert!(!broken.is_incomplete_observation());
        let json = serde_json::to_value(&broken)?;
        assert_eq!(
            json,
            serde_json::json!({"kind": "broken-symlink", "harness": "claude-code"})
        );
        let decoded: DiscoveryDiagnostic = serde_json::from_value(json)?;
        assert_eq!(decoded.kind, broken.kind);
        assert_eq!(decoded.path, None);

        let unavailable = DiscoveryDiagnostic::new(DiscoveryDiagnosticKind::DiscoveryUnavailable {
            scope: Scope::User,
            harness_name: "Claude Code".to_owned(),
        });
        assert_eq!(
            unavailable.to_string(),
            "Claude Code user discovery was unavailable"
        );
        assert!(unavailable.is_incomplete_observation());
        assert_eq!(
            serde_json::to_value(&unavailable)?,
            serde_json::json!({
                "kind": "discovery-unavailable",
                "scope": "user",
                "harnessName": "Claude Code"
            })
        );
        Ok(())
    }
}
