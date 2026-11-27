//! Harness targets, install plans, installation receipts, and harness summaries.

use crate::harness::HarnessId;
use crate::identifiers::{BundleDigest, InstallationId, ResourceId, RevisionId, TargetId};
use crate::model_support::deserialize_required_nullable;
use crate::resource::{Compatibility, ResourceKind, Scope};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

string_enum!(InstallationStatus {
    InSync => "in-sync",
    Outdated => "outdated",
    Modified => "modified",
    Missing => "missing",
    Blocked => "blocked",
    NotInstalled => "not-installed",
});

string_enum!(ChangeKind {
    Create => "create",
    Update => "update",
    Restore => "restore",
    Remove => "remove",
});

string_enum!(HarnessSummaryStatus {
    Ready => "ready",
    Attention => "attention",
    Unavailable => "unavailable",
});

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceInstallRoots {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
}

impl ResourceInstallRoots {
    #[must_use]
    pub fn for_kind(&self, kind: ResourceKind) -> Option<&str> {
        match kind {
            ResourceKind::Skill => self.skill.as_deref(),
            ResourceKind::Agent => self.agent.as_deref(),
            ResourceKind::Command => self.command.as_deref(),
            ResourceKind::Instruction => self.instruction.as_deref(),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        [
            self.skill.as_deref(),
            self.agent.as_deref(),
            self.command.as_deref(),
            self.instruction.as_deref(),
        ]
        .into_iter()
        .flatten()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.skill.is_none()
            && self.agent.is_none()
            && self.command.is_none()
            && self.instruction.is_none()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessTarget {
    pub id: TargetId,
    pub harness: HarnessId,
    pub scope: Scope,
    pub label: String,
    pub root_path: String,
    #[serde(default, skip_serializing_if = "ResourceInstallRoots::is_empty")]
    pub install_roots: ResourceInstallRoots,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub project_id: Option<String>,
    pub available: bool,
}

impl HarnessTarget {
    #[must_use]
    pub fn install_root(&self, kind: ResourceKind) -> PathBuf {
        self.install_roots
            .for_kind(kind)
            .map_or_else(|| PathBuf::from(&self.root_path), PathBuf::from)
    }

    /// Returns whether this target has an explicit install surface for the resource kind.
    ///
    /// Empty roots are legacy wire data and retain their historical root-path fallback.
    #[must_use]
    pub fn supports_kind(&self, kind: ResourceKind) -> bool {
        self.install_roots.is_empty() || self.install_roots.for_kind(kind).is_some()
    }

    /// The root an artifact at `artifact_root` is confined to: for a Project Target the Project
    /// root itself, so every folder below it (`.claude`, `skills`) is opened without following
    /// a link; for a user Target the install root holding it, else the Target root.
    #[must_use]
    pub fn confinement_root_for(&self, artifact_root: &Path) -> Option<PathBuf> {
        let project_root =
            (self.scope == crate::resource::Scope::Project).then_some(self.root_path.as_str());
        project_root
            .into_iter()
            .chain(self.install_roots.iter())
            .chain(std::iter::once(self.root_path.as_str()))
            .map(Path::new)
            .find(|root| artifact_root.starts_with(root) && *root != artifact_root)
            .map(Path::to_path_buf)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptFile {
    pub relative_path: String,
    pub absolute_path: String,
    pub digest: String,
    pub executable: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationReceipt {
    pub id: InstallationId,
    pub resource_id: ResourceId,
    pub target_id: TargetId,
    pub harness: HarnessId,
    pub scope: Scope,
    pub target_label: String,
    pub absolute_path: String,
    pub artifact_root: String,
    pub digest: String,
    pub files: Vec<ReceiptFile>,
    pub installed_at: String,
    pub status: InstallationStatus,
    /// Harnesses whose skill controls were composed into this physical bundle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_skill_harnesses: Vec<HarnessId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_alias: Option<LinkedAlias>,
}

impl InstallationReceipt {
    #[must_use]
    pub fn receipt_matches(&self, other: &Self) -> bool {
        self.id == other.id
            && self.resource_id == other.resource_id
            && self.target_id == other.target_id
            && self.harness == other.harness
            && self.scope == other.scope
            && self.target_label == other.target_label
            && self.absolute_path == other.absolute_path
            && self.artifact_root == other.artifact_root
            && self.digest == other.digest
            && self.files == other.files
            && self.installed_at == other.installed_at
            && self.shared_skill_harnesses == other.shared_skill_harnesses
            && self.linked_alias == other.linked_alias
    }
}

/// A Kitling-created native path that points to another verified installation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedAlias {
    #[serde(default = "default_linked_kind")]
    pub resource_kind: ResourceKind,
    pub owner_target_id: TargetId,
    pub owner_receipt_id: InstallationId,
    pub owner_path: String,
    pub owner_digest: String,
    pub link_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_skill_harnesses: Vec<HarnessId>,
    /// The alias's own folder of a Project is a link (committed there, not made by Kitling)
    /// into the owner's folder, so the alias reads the owner's one copy through it: Kitling
    /// writes nothing at the alias path, `link_text` is empty, and removing the alias only
    /// drops its receipt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub through_folder: bool,
}

const fn default_linked_kind() -> ResourceKind {
    ResourceKind::Instruction
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    pub kind: ChangeKind,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub before_digest: Option<String>,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub after_digest: Option<String>,
    pub preview: String,
    pub size: u64,
    pub executable: bool,
    pub binary: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPlan {
    pub id: String,
    pub resource_id: ResourceId,
    pub target_id: TargetId,
    pub target_label: String,
    pub harness: HarnessId,
    pub compatibility: Compatibility,
    pub compatibility_note: String,
    pub expected_target_fingerprint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_skill_harnesses: Vec<HarnessId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_source: Option<SharedSourceDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_alias: Option<LinkedAlias>,
    pub changes: Vec<FileChange>,
}

/// One reviewed regular owner and its linked native Harness members.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedInstallGroupPlan {
    pub id: String,
    pub resource_id: ResourceId,
    pub expected_bundle_digest: BundleDigest,
    /// Immutable Resource head the plan was reviewed against.
    pub expected_head_revision_id: RevisionId,
    pub owner_target: HarnessTarget,
    pub owner_plan: InstallPlan,
    pub aliases: Vec<LinkedInstallGroupAlias>,
}

/// One native alias and its exact reviewed Target root and install plan.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedInstallGroupAlias {
    pub target: HarnessTarget,
    pub plan: InstallPlan,
}

/// Reviewed physical destination and tracked aliases for one shared native update.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedSourceDelivery {
    pub root_path: String,
    pub artifact_path: String,
    pub sources: Vec<SharedSourceIdentity>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedSourceIdentity {
    pub source_id: String,
    pub logical_path: String,
    pub real_path: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessSummary {
    pub harness: HarnessId,
    pub name: String,
    pub available: bool,
    pub discovered_count: u64,
    #[serde(rename = "managedCount")]
    pub tracked_count: u64,
    pub attention_count: u64,
    pub status: HarnessSummaryStatus,
}
