//! The engine-owned Target application Module.
//!
//! This Module is deliberately narrow at its external Seam: it resolves one Resource and one
//! Target, asks the storage and Harness Adapters for verified/rendered evidence, and publishes
//! bounded projections. It never exposes a Harness `TargetArtifact` or canonical file bytes to a
//! caller.

use std::path::{Component, Path};

use domain::{
    harness::HarnessId,
    identifiers::{BundleDigest, RevisionId, TargetId},
    installation::{
        ChangeKind, HarnessTarget, InstallPlan, InstallationReceipt, InstallationStatus,
    },
    library::Project,
    lineage::Precondition,
    resource::{NativeSourceRef, Resource, Scope, SourceStatus},
};

use crate::ports::{HarnessTargetGateway, LibraryRepository};
use domain::identifiers::ResourceId;

pub const TARGET_PREVIEW_PAGE_SIZE: usize = 12;
pub const TARGET_PREVIEW_FILE_BYTES: usize = 4 * 1024;
pub const TARGET_PREVIEW_TOTAL_BYTES: usize = 32 * 1024;
/// Maximum changes accepted in an `InstallPlan` delivered to GPUI.
///
/// A replacement can contain one removal and one creation for every file in the bounded 1,000-file
/// canonical bundle, plus adapter-generated supplemental files.
pub const TARGET_PLAN_CHANGE_LIMIT: usize = 2_048;
pub const TARGET_PLAN_PREVIEW_BYTES: usize = 4 * 1024;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct TargetIdentity {
    pub id: TargetId,
    pub harness: HarnessId,
    pub scope: domain::resource::Scope,
    pub label: String,
    pub root_path: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetPresence {
    Missing,
    Present,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetRepresentation {
    Planned,
    Regular,
    Symlink,
}

impl From<&HarnessTarget> for TargetIdentity {
    fn from(target: &HarnessTarget) -> Self {
        Self {
            id: target.id.clone(),
            harness: target.harness,
            scope: target.scope,
            label: target.label.clone(),
            root_path: target.root_path.clone(),
        }
    }
}

impl TargetIdentity {
    fn for_resource(target: &HarnessTarget, kind: domain::resource::ResourceKind) -> Self {
        let mut identity = Self::from(target);
        identity.root_path = target.install_root(kind).to_string_lossy().into_owned();
        identity
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetArtifactPreviewFile {
    pub relative_path: String,
    pub target_relative_path: String,
    pub preview: Option<String>,
    pub preview_truncated: bool,
    pub size: u64,
    pub media_type: String,
    pub executable: bool,
    pub primary: bool,
}

/// A bounded, read-only Target artifact projection for GPUI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetArtifactPreview {
    pub resource_id: ResourceId,
    pub resource_bundle_digest: BundleDigest,
    pub head_revision_id: RevisionId,
    pub target: TargetIdentity,
    pub artifact_path: String,
    pub directory: bool,
    pub compatibility: domain::resource::Compatibility,
    pub compatibility_note: String,
    pub current_target_fingerprint: Option<String>,
    pub presence: TargetPresence,
    pub representation: TargetRepresentation,
    pub total_files: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
    pub files: Vec<TargetArtifactPreviewFile>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetInstallPlan {
    pub resource_id: ResourceId,
    pub resource_bundle_digest: BundleDigest,
    pub head_revision_id: RevisionId,
    pub target: TargetIdentity,
    pub plan: InstallPlan,
    /// Whether applying it removes a file other than one Kitling delivered and nobody changed,
    /// which a version that drops or renames a file does ([`removes_undelivered_files`]).
    pub removes_undelivered: bool,
    /// Why automatic delivery leaves this Target alone, when it does.
    pub hold: Option<DeliveryHold>,
    /// Whether the in-memory fight guard is blocking automatic overwrites for this
    /// `(resource_id, target_id)` because the copy kept changing.
    pub sync_blocked_by_guard: bool,
}

/// Whether `plan` removes a file that `receipt`, the Target's own, does not record exactly.
#[must_use]
pub fn removes_undelivered_files(
    plan: &InstallPlan,
    receipt: Option<&domain::installation::InstallationReceipt>,
) -> bool {
    plan.changes
        .iter()
        .filter(|change| change.kind == ChangeKind::Remove)
        .any(|change| {
            !receipt.is_some_and(|receipt| {
                receipt.files.iter().any(|file| {
                    file.absolute_path == change.path
                        && change.before_digest.as_deref() == Some(file.digest.as_str())
                        && file.executable == change.executable
                })
            })
        })
}

/// What a delivery would write over.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryHold {
    /// Another Resource, by its copy there or by the name alone where the harness runs Commands
    /// and Skills alike.
    OtherResource,
    /// A folder or file of the person's own with other content.
    PersonsCopy,
    /// Kitling's own copy, edited since it was delivered. Source observation saves the edit
    /// once it settles, and delivery follows.
    UnsavedEdit,
}

impl TargetInstallPlan {
    #[must_use]
    pub fn needs_automatic_delivery(&self, resource: &Resource) -> bool {
        let needs_source_baseline = self.plan.shared_source.as_ref().is_some_and(|shared| {
            shared.sources.iter().any(|identity| {
                resource
                    .sources
                    .iter()
                    .find(|source| source.id == identity.source_id)
                    .is_none_or(|source| {
                        source.delivered_bundle_digest.as_deref()
                            != Some(resource.bundle_digest.as_str())
                    })
            })
        });
        self.hold.is_none()
            && (!self.plan.changes.is_empty() || needs_source_baseline)
            && !self.replaces_unverified_files()
    }

    /// Whether the plan would remove or overwrite native files Kitling holds no receipt for.
    /// A Restore onto the same bytes (Kitling's own copy, left by an earlier Library) replaces
    /// nothing, so it only records the copy; a shared source's files are the Resource's own.
    #[must_use]
    pub fn replaces_unverified_files(&self) -> bool {
        self.plan.shared_source.is_none()
            && self.plan.changes.iter().any(|change| match change.kind {
                ChangeKind::Remove => self.removes_undelivered,
                ChangeKind::Restore => change.before_digest != change.after_digest,
                ChangeKind::Create | ChangeKind::Update => false,
            })
    }

    /// The instruction file this plan would replace although Kitling did not write it for a
    /// Resource of `kind` (the user's own file, or another Instruction's copy): automatic delivery
    /// never applies such a plan, and the Resource detail offers Replace and Keep instead. A
    /// verified link to the owner's copy, or a native source of the Resource itself, is not
    /// taken.
    #[must_use]
    pub fn instruction_file_taken(&self, kind: domain::resource::ResourceKind) -> Option<&str> {
        if kind != domain::resource::ResourceKind::Instruction
            || self.plan.shared_source.is_some()
            || self.plan.linked_alias.is_some()
        {
            return None;
        }
        self.plan
            .changes
            .iter()
            // A Restore onto the same bytes (the Instruction's own source) replaces nothing.
            .find(|change| {
                change.kind == ChangeKind::Restore && change.before_digest != change.after_digest
            })
            .map(|change| change.path.as_str())
    }

    #[must_use]
    pub fn into_plan(self) -> InstallPlan {
        self.plan
    }

    #[must_use]
    pub fn expected_target_fingerprint(&self) -> &str {
        &self.plan.expected_target_fingerprint
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedDeliveryPair {
    pub owner_target_id: TargetId,
    pub alias_target_id: TargetId,
}

/// Harness ordering and pairing policy for automatic Resource delivery.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutomaticDeliveryOrder {
    /// Eligible Targets in the order they must be delivered.
    pub targets: Vec<HarnessTarget>,
    /// Targets that must be delivered together as one linked group, when both are present.
    pub linked_pair: Option<LinkedDeliveryPair>,
}

/// Orders automatic delivery so Codex owns shared Skills and Instructions.
///
/// Codex Targets are delivered first for those kinds. A Claude Code Target in the same scope
/// links to Codex's Instruction as one group; its Skill links to Codex's copy once that is there.
/// An Instruction restricted to one Harness is never linked.
#[must_use]
pub fn automatic_delivery_order(
    resource: &Resource,
    mut targets: Vec<HarnessTarget>,
) -> AutomaticDeliveryOrder {
    let shared_kind = matches!(
        resource.kind,
        domain::resource::ResourceKind::Instruction | domain::resource::ResourceKind::Skill
    );
    if !shared_kind {
        return AutomaticDeliveryOrder {
            targets,
            linked_pair: None,
        };
    }
    targets.sort_by_key(|target| target.harness != HarnessId::Codex);
    let linkable = resource.kind == domain::resource::ResourceKind::Instruction
        && resource
            .instruction
            .as_ref()
            .is_none_or(|instruction| instruction.harness.is_none());
    let linked_pair = linkable
        .then(|| {
            let owner = targets
                .iter()
                .find(|target| target.harness == HarnessId::Codex)?;
            let alias = targets.iter().find(|alias| {
                alias.harness == HarnessId::ClaudeCode
                    && alias.scope == owner.scope
                    && alias.project_id == owner.project_id
            })?;
            Some(LinkedDeliveryPair {
                owner_target_id: owner.id.clone(),
                alias_target_id: alias.id.clone(),
            })
        })
        .flatten();
    AutomaticDeliveryOrder {
        targets,
        linked_pair,
    }
}

/// Applies Resource membership, Target availability, Project trust, and install choices.
///
/// The rule holds independently of host scheduling. An Off Resource is eligible for no Target,
/// present or future, and neither is one withheld by an untrusted Project; a Target the user
/// deselected at install is skipped, and so is a Target an enabled harness plugin already
/// provides the Resource to, or one that waits for the first plugin observation
/// ([`crate::plugin_provision::plugin_targets`]). An Instruction never reaches a Project Target
/// automatically: a Project's instruction file belongs to the repository, so only an explicit
/// install writes one there (see [`TargetApplication::prepare_install_plan`]).
#[must_use]
pub fn automatic_target_is_eligible(
    detail: &crate::read_models::ResourceDetail,
    target: &HarnessTarget,
) -> bool {
    !detail.off
        && target.available
        && (detail.resource.kind != domain::resource::ResourceKind::Instruction
            || target.scope != Scope::Project)
        && !detail.withheld_by_project
        && !detail
            .excluded_target_ids
            .iter()
            .any(|excluded| excluded.as_str() == target.id.as_str())
        && target.supports_kind(detail.resource.kind)
        && detail.plugin_providing(target.id.as_str()).is_none()
        && !detail
            .plugin_deferred
            .iter()
            .any(|deferred| deferred.as_str() == target.id.as_str())
        && !committed_copy_serves_target(&detail.resource, target)
        && target_matches_resource(
            &detail.resource,
            target,
            &detail.projects,
            &detail.installation_receipts,
        )
}

/// Whether `target` steps aside because another active Target—or, at project scope, a live
/// native copy in the repository—already delivers this Skill into a folder `target`'s harness
/// reads.
///
/// At user scope, readers of `~/.agents/skills` (Pi, `DeepSeek`, Gemini CLI, GitHub Copilot, Amp,
/// Cursor) step aside while Codex delivers there, and Cursor and Amp while Claude Code delivers
/// into `~/.claude/skills`: a copy of their own would load the Skill twice. At project scope, Kitling writes copies out of git via
/// `.git/info/exclude`, so every reader of `.claude/skills` (Cursor, Copilot, Cline) or
/// `.agents/skills` (Cursor, `DeepSeek`, Pi, Gemini CLI, Copilot) steps aside whenever that folder
/// already holds the current Skill, leaving the repository with the fewest folders possible.
#[must_use]
pub fn served_through_a_reader(
    detail: &crate::read_models::ResourceDetail,
    target: &HarnessTarget,
    active_harnesses: &[HarnessId],
    readers_of: impl Fn(HarnessId, Scope) -> Vec<HarnessId>,
) -> bool {
    if detail.resource.kind != domain::resource::ResourceKind::Skill {
        return false;
    }
    let served_by_target = detail.targets.iter().any(|other| {
        other.id != target.id
            && other.harness != target.harness
            && other.scope == target.scope
            && other.project_id == target.project_id
            && active_harnesses.contains(&other.harness)
            && readers_of(other.harness, other.scope).contains(&target.harness)
            && automatic_target_is_eligible(detail, other)
    });
    if served_by_target
        || target.scope != Scope::Project
        || detail.off
        || detail.withheld_by_project
    {
        return served_by_target;
    }
    detail.resource.sources.iter().any(|source| {
        source.scope == Scope::Project
            && source.project_id == target.project_id
            && source.status != SourceStatus::Missing
            && source.harness != target.harness
            && source
                .observed_digest
                .as_deref()
                .unwrap_or(&source.adopted_digest)
                == detail.resource.bundle_digest.as_str()
            && readers_of(source.harness, Scope::Project).contains(&target.harness)
    })
}

/// The user Targets the person took the Skill away from whose harness still loads it, each with
/// the active harness whose folder it reads: turning it off there leaves that folder as it is.
#[must_use]
pub fn also_loaded(
    detail: &crate::read_models::ResourceDetail,
    active_harnesses: &[HarnessId],
    readers_of: impl Fn(HarnessId, Scope) -> Vec<HarnessId>,
) -> Vec<crate::read_models::AlsoLoaded> {
    if detail.resource.kind != domain::resource::ResourceKind::Skill {
        return Vec::new();
    }
    let has_it = |target: &HarnessTarget| {
        detail
            .linked_target_ids
            .iter()
            .any(|id| id == target.id.as_str())
            || detail.installation_receipts.iter().any(|receipt| {
                receipt.target_id == target.id
                    && !matches!(
                        receipt.status,
                        domain::installation::InstallationStatus::Missing
                            | domain::installation::InstallationStatus::NotInstalled
                    )
            })
            || detail.resource.sources.iter().any(|source| {
                source.harness == target.harness
                    && source.scope == Scope::User
                    && source.status != SourceStatus::Missing
            })
    };
    detail
        .targets
        .iter()
        .filter(|target| {
            target.scope == Scope::User
                && active_harnesses.contains(&target.harness)
                && detail
                    .excluded_target_ids
                    .iter()
                    .any(|id| id == target.id.as_str())
        })
        .filter_map(|target| {
            detail
                .targets
                .iter()
                .find(|other| {
                    other.harness != target.harness
                        && other.scope == Scope::User
                        && active_harnesses.contains(&other.harness)
                        && readers_of(other.harness, Scope::User).contains(&target.harness)
                        && has_it(other)
                })
                .map(|other| crate::read_models::AlsoLoaded {
                    target_id: target.id.to_string(),
                    from: other.harness,
                })
        })
        .collect()
}

/// Whether the repository's committed copy of `resource` already serves `target`: a Project
/// source git tracks, found by the Target's own Harness in the Target's Project, that Kitling may
/// not modify for the current version (any version other than the one the person saved in
/// Kitling, including the very version committed). That Harness reads the committed files where
/// they are, so Kitling neither plans a write there nor records a receipt over them; other
/// Harnesses of the Project still get their own copy.
///
/// This is the same decision the harness Adapter makes before it changes bytes in a committed
/// source ([`domain::resource::NativeSourceRef::accepts_modification_of`]), so a Target never
/// becomes eligible for a write the Adapter would refuse.
fn committed_copy_serves_target(resource: &Resource, target: &HarnessTarget) -> bool {
    target.scope == Scope::Project
        && resource.sources.iter().any(|source| {
            !source.accepts_modification_of(resource.bundle_digest.as_str())
                && source.scope == Scope::Project
                && source.project_id == target.project_id
                && source.harness == target.harness
        })
}

fn target_matches_resource(
    resource: &Resource,
    target: &HarnessTarget,
    projects: &[Project],
    installation_receipts: &[InstallationReceipt],
) -> bool {
    if !target_harness_matches_resource(resource, target) {
        return false;
    }
    match target.scope {
        Scope::User => resource_is_global(resource, projects),
        Scope::Project => target.project_id.as_deref().is_some_and(|project_id| {
            projects
                .iter()
                .find(|project| project.id == project_id)
                .is_some_and(|project| {
                    resource_is_in_project(resource, project, target, installation_receipts)
                })
        }),
    }
}

fn resource_is_global(resource: &Resource, projects: &[Project]) -> bool {
    let belongs_to_project = projects
        .iter()
        .any(|project| project.includes_resource(&resource.id));
    // A missing Project source still marks the Resource as that Project's: one adopted from a
    // Project never becomes global because its files disappeared.
    let has_project_source = resource
        .sources
        .iter()
        .any(|source| source.scope == Scope::Project);
    let has_user_source = resource
        .sources
        .iter()
        .any(|source| source.scope == Scope::User && source.status != SourceStatus::Missing);
    !belongs_to_project && (!has_project_source || has_user_source)
}

fn resource_is_in_project(
    resource: &Resource,
    project: &Project,
    target: &HarnessTarget,
    installation_receipts: &[InstallationReceipt],
) -> bool {
    project.includes_resource(&resource.id)
        || resource.sources.iter().any(|source| {
            source.scope == Scope::Project
                && source.project_id.as_deref() == Some(project.id.as_str())
                && source.status != SourceStatus::Missing
        })
        || installation_receipts.iter().any(|receipt| {
            receipt.resource_id == resource.id
                && receipt.target_id == target.id
                && !matches!(
                    receipt.status,
                    InstallationStatus::Missing | InstallationStatus::NotInstalled
                )
        })
}

/// Adapter-neutral Target artifact data. It remains inside the engine/harness Seam and is
/// converted to [`TargetArtifactPreview`] before crossing into GPUI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetArtifactDraft {
    pub root_path: String,
    pub artifact_relative_path: String,
    pub directory: bool,
    pub compatibility: domain::resource::Compatibility,
    pub compatibility_note: String,
    pub current_target_fingerprint: Option<String>,
    pub presence: TargetPresence,
    pub representation: TargetRepresentation,
    pub primary_relative_path: String,
    pub files: Vec<TargetArtifactDraftFile>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetArtifactDraftFile {
    pub relative_path: String,
    pub target_relative_path: String,
    /// Generated bytes; never exposed by the engine Interface.
    pub content: Vec<u8>,
    pub executable: bool,
    pub media_type: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetContext {
    pub resource: Resource,
    pub bundle: crate::canonical_bundle::CanonicalBundle,
    pub head_revision_id: RevisionId,
    pub target: HarnessTarget,
    pub existing_receipt: Option<InstallationReceipt>,
    /// The Resource's file approvals, read only when its delivery depends on them (it has an
    /// executable or a capability field); empty otherwise.
    pub approvals: domain::trust::ApprovedFiles,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliveryBundle {
    pub resource: Resource,
    pub bundle: crate::canonical_bundle::CanonicalBundle,
    pub without_permissions: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum TargetApplicationError {
    /// The caller supplied an identity or input that can never be served as given.
    #[error("invalid Target request: {reason}")]
    Invalid { reason: String },
    #[error("stale Target request: {reason}")]
    Stale { reason: String },
    #[error("Target lookup failed: {0}")]
    Repository(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("canonical Resource verification failed: {0}")]
    Bundle(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Harness Target work failed: {0}")]
    HarnessAdapter(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Harness Target work failed: {0}")]
    Harness(String),
    #[error(
        "provided_by_plugin: {harness} loads this skill from its plugin {plugin}, so Kitling does \
         not install a second copy"
    )]
    ProvidedByPlugin { harness: String, plugin: String },
    /// Kitling has not checked this Target's harness plugins yet, so it cannot tell whether an
    /// install would add a second copy.
    #[error(
        "awaiting_plugin_check: Kitling has not checked {harness}'s plugins yet; try again in a \
         moment"
    )]
    AwaitingPluginCheck { harness: String },
    #[error("This project already has its own {file_name}")]
    ProjectInstructionExists { file_name: String },
}

impl TargetApplicationError {
    fn invalid(reason: &str) -> Self {
        Self::Invalid {
            reason: reason.to_owned(),
        }
    }

    fn stale(reason: &str) -> Self {
        Self::Stale {
            reason: reason.to_owned(),
        }
    }
}

fn source_for_target<'a>(
    resource: &'a Resource,
    target: &HarnessTarget,
    artifact_root: &Path,
) -> Result<Option<&'a NativeSourceRef>, TargetApplicationError> {
    let matches_identity = |source: &&NativeSourceRef| {
        source.harness == target.harness
            && source.scope == target.scope
            && source.project_id == target.project_id
    };
    let matches_location = |source: &&NativeSourceRef| {
        matches_identity(source)
            && (paths_equivalent(Path::new(&source.logical_path), artifact_root)
                || paths_equivalent(Path::new(&source.real_path), artifact_root))
    };

    let identity_matches = resource.sources.iter().filter(matches_identity).count();
    let mut matches = resource.sources.iter().filter(matches_location);
    let source = matches.next();
    if matches.next().is_some() {
        return Err(TargetApplicationError::invalid(
            "multiple native sources match the requested Target artifact root",
        ));
    }
    if source.is_none() && identity_matches > 0 {
        return Err(TargetApplicationError::invalid(
            "native source does not belong to the requested Target artifact root",
        ));
    }
    Ok(source)
}

fn paths_equivalent(left: &Path, right: &Path) -> bool {
    left == right
        || match (
            canonical_through_missing(left),
            canonical_through_missing(right),
        ) {
            (Some(left), Some(right)) => left == right,
            _ => false,
        }
}

fn canonical_through_missing(path: &Path) -> Option<std::path::PathBuf> {
    let existing = path.ancestors().find(|ancestor| ancestor.exists())?;
    let missing = path.strip_prefix(existing).ok()?;
    Some(existing.canonicalize().ok()?.join(missing))
}

pub struct TargetApplication<R, H> {
    repository: R,
    harness: H,
}

impl<R, H> TargetApplication<R, H>
where
    R: LibraryRepository,
    H: HarnessTargetGateway,
{
    #[must_use]
    pub const fn new(repository: R, harness: H) -> Self {
        Self {
            repository,
            harness,
        }
    }

    pub fn preview(
        &mut self,
        resource_id: &ResourceId,
        target_id: &str,
        expected_target_root: &str,
        precondition: &Precondition,
        offset: usize,
        limit: usize,
    ) -> Result<TargetArtifactPreview, TargetApplicationError> {
        let context =
            self.resolve_context(resource_id, target_id, expected_target_root, precondition)?;
        let delivery = self
            .repository
            .read_verified(&context)
            .map_err(|error| TargetApplicationError::Bundle(Box::new(error)))?;
        let mut rendered = self
            .harness
            .render_preview(
                &delivery.resource,
                &delivery.bundle,
                &context.target,
                context.existing_receipt.as_ref(),
            )
            .map_err(|error| TargetApplicationError::HarnessAdapter(Box::new(error)))?;
        if delivery.without_permissions {
            domain::trust::mark_without_permissions(
                &mut rendered.compatibility,
                &mut rendered.compatibility_note,
            );
        }
        validate_artifact_draft(&context.resource, &context.target, &rendered)?;
        let artifact_root = Path::new(&rendered.root_path).join(&rendered.artifact_relative_path);
        let source = source_for_target(&context.resource, &context.target, &artifact_root)?;
        let draft = self
            .harness
            .read_target_preview(&context.resource, &context.target, rendered, source)
            .map_err(|error| TargetApplicationError::HarnessAdapter(Box::new(error)))?;
        project_preview(
            resource_id,
            &context.resource,
            &context.head_revision_id,
            &context.target,
            draft,
            offset,
            limit,
        )
    }

    pub fn prepare_install_plan(
        &mut self,
        resource_id: &ResourceId,
        target_id: &str,
        expected_target_root: &str,
        precondition: &Precondition,
    ) -> Result<TargetInstallPlan, TargetApplicationError> {
        self.prepare_install_plan_with_delivery(
            resource_id,
            target_id,
            expected_target_root,
            precondition,
        )
        .map(|(plan, _)| plan)
    }

    /// [`Self::prepare_install_plan`], with the verified bundle it rendered, so a caller that
    /// plans further from the same Resource never reads its files again.
    pub fn prepare_install_plan_with_delivery(
        &mut self,
        resource_id: &ResourceId,
        target_id: &str,
        expected_target_root: &str,
        precondition: &Precondition,
    ) -> Result<(TargetInstallPlan, DeliveryBundle), TargetApplicationError> {
        let context =
            self.resolve_context(resource_id, target_id, expected_target_root, precondition)?;
        let delivery = self
            .repository
            .read_verified(&context)
            .map_err(|error| TargetApplicationError::Bundle(Box::new(error)))?;
        self.refuse_project_instruction_file(&context, &delivery)?;
        let mut plan = self
            .harness
            .render(
                &delivery.resource,
                &delivery.bundle,
                &context.target,
                context.existing_receipt.as_ref(),
            )
            .map_err(|error| TargetApplicationError::HarnessAdapter(Box::new(error)))?;
        if delivery.without_permissions {
            domain::trust::mark_without_permissions(
                &mut plan.compatibility,
                &mut plan.compatibility_note,
            );
        }
        validate_plan(&plan, resource_id, &context.target)?;
        Ok((
            TargetInstallPlan {
                resource_id: resource_id.clone(),
                resource_bundle_digest: context.resource.bundle_digest.clone(),
                head_revision_id: context.head_revision_id.clone(),
                target: TargetIdentity::for_resource(&context.target, context.resource.kind),
                removes_undelivered: removes_undelivered_files(
                    &plan,
                    context.existing_receipt.as_ref(),
                ),
                plan,
                hold: None,
                sync_blocked_by_guard: false,
            },
            delivery,
        ))
    }

    fn refuse_project_instruction_file(
        &self,
        context: &TargetContext,
        delivery: &DeliveryBundle,
    ) -> Result<(), TargetApplicationError> {
        if context.resource.kind != domain::resource::ResourceKind::Instruction
            || context.target.scope != Scope::Project
        {
            return Ok(());
        }
        let draft = self
            .harness
            .render_preview(
                &delivery.resource,
                &delivery.bundle,
                &context.target,
                context.existing_receipt.as_ref(),
            )
            .map_err(|error| TargetApplicationError::HarnessAdapter(Box::new(error)))?;
        let path = Path::new(&draft.root_path).join(&draft.artifact_relative_path);
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| {
                TargetApplicationError::Harness(
                    "Harness returned an unnamed instruction file".into(),
                )
            })?;
        let mut paths = vec![path];
        if context.target.harness == HarnessId::ClaudeCode {
            let project = Path::new(&context.target.root_path);
            paths.extend([project.join("CLAUDE.md"), project.join(".claude/CLAUDE.md")]);
        }
        let own_copy = |path: &Path| {
            context.existing_receipt.as_ref().is_some_and(|receipt| {
                paths_equivalent(Path::new(&receipt.absolute_path), path)
                    || receipt
                        .files
                        .iter()
                        .any(|file| paths_equivalent(Path::new(&file.absolute_path), path))
            })
        };
        if paths
            .iter()
            .any(|path| path.symlink_metadata().is_ok() && !own_copy(path))
        {
            return Err(TargetApplicationError::ProjectInstructionExists { file_name });
        }
        Ok(())
    }

    fn resolve_context(
        &mut self,
        resource_id: &ResourceId,
        target_id: &str,
        expected_target_root: &str,
        precondition: &Precondition,
    ) -> Result<TargetContext, TargetApplicationError> {
        if target_id.trim().is_empty() {
            return Err(TargetApplicationError::invalid(
                "Target identity must not be empty",
            ));
        }
        if expected_target_root.trim().is_empty() {
            return Err(TargetApplicationError::invalid(
                "Target root precondition must not be empty",
            ));
        }
        let context = self
            .repository
            .load_target_context(resource_id, target_id)
            .map_err(|error| TargetApplicationError::Repository(Box::new(error)))?;
        if precondition
            .check(
                resource_id,
                Some(&context.head_revision_id),
                &context.resource,
            )
            .is_err()
        {
            return Err(TargetApplicationError::stale(
                "Resource changed before Target work began; refresh and try again",
            ));
        }
        if context.resource.id != resource_id.as_str() {
            return Err(TargetApplicationError::invalid(
                "resolved Resource identity does not match the request",
            ));
        }
        if !context.target.available {
            return Err(TargetApplicationError::stale(
                "requested Target is unavailable",
            ));
        }
        if !context.target.supports_kind(context.resource.kind) {
            return Err(TargetApplicationError::invalid(
                "requested Target does not support this Resource kind",
            ));
        }
        if !target_harness_matches_resource(&context.resource, &context.target) {
            return Err(TargetApplicationError::invalid(
                "requested Target does not match this Resource's Harness",
            ));
        }
        if context.target.id != target_id {
            return Err(TargetApplicationError::invalid(
                "resolved Target identity does not match the request",
            ));
        }
        let target_root = context
            .target
            .install_root(context.resource.kind)
            .to_string_lossy()
            .into_owned();
        if !paths_equivalent(Path::new(&target_root), Path::new(expected_target_root)) {
            return Err(TargetApplicationError::stale(
                "Target root changed before Target work began; refresh and try again",
            ));
        }
        if context.existing_receipt.as_ref().is_some_and(|receipt| {
            receipt.resource_id != resource_id.as_str() || receipt.target_id != target_id
        }) {
            return Err(TargetApplicationError::invalid(
                "Installation receipt does not match the requested Target",
            ));
        }
        Ok(context)
    }
}

fn target_harness_matches_resource(resource: &Resource, target: &HarnessTarget) -> bool {
    resource.instruction.as_ref().is_none_or(|instruction| {
        instruction
            .harness
            .is_none_or(|harness| harness == target.harness)
    })
}

fn validate_plan(
    plan: &InstallPlan,
    resource_id: &ResourceId,
    target: &HarnessTarget,
) -> Result<(), TargetApplicationError> {
    if plan.resource_id != resource_id.as_str() || plan.target_id != target.id {
        return Err(TargetApplicationError::invalid(
            "Harness returned a plan for a different Resource or Target",
        ));
    }
    if let Some(shared) = &plan.shared_source
        && (shared.sources.is_empty()
            || shared.sources.len() > 1_000
            || shared.root_path.len() > 4_096
            || shared.artifact_path.len() > 4_096
            || shared.sources.iter().any(|source| {
                source.source_id.len() > 4_096
                    || source.logical_path.len() > 4_096
                    || source.real_path.len() > 4_096
            }))
    {
        return Err(TargetApplicationError::Harness(
            "Shared source identities exceed the bounded plan limit".to_owned(),
        ));
    }
    if plan.changes.len() > TARGET_PLAN_CHANGE_LIMIT {
        tracing::warn!(
            resource_id = %resource_id,
            target_id = %target.id,
            change_count = plan.changes.len(),
            change_limit = TARGET_PLAN_CHANGE_LIMIT,
            "target install plan exceeds change limit"
        );
        return Err(TargetApplicationError::Harness(
            "Target artifact has too many changes for a bounded plan".to_owned(),
        ));
    }
    if plan
        .changes
        .iter()
        .any(|change| change.preview.len() > TARGET_PLAN_PREVIEW_BYTES)
    {
        return Err(TargetApplicationError::Harness(
            "Target change preview exceeds the bounded plan limit".to_owned(),
        ));
    }
    Ok(())
}

fn project_preview(
    resource_id: &ResourceId,
    resource: &Resource,
    head_revision_id: &RevisionId,
    target: &HarnessTarget,
    draft: TargetArtifactDraft,
    offset: usize,
    requested_limit: usize,
) -> Result<TargetArtifactPreview, TargetApplicationError> {
    validate_artifact_draft(resource, target, &draft)?;
    let limit = requested_limit.clamp(1, TARGET_PREVIEW_PAGE_SIZE);
    let total_files = draft.files.len();
    let bounded_offset = offset.min(total_files);
    let end = bounded_offset.saturating_add(limit).min(total_files);
    let mut total_preview_bytes = 0;
    let files = draft.files[bounded_offset..end]
        .iter()
        .map(|file| {
            let (preview, preview_truncated) = bounded_preview(
                &file.content,
                &mut total_preview_bytes,
                TARGET_PREVIEW_FILE_BYTES,
                TARGET_PREVIEW_TOTAL_BYTES,
            );
            TargetArtifactPreviewFile {
                relative_path: file.relative_path.clone(),
                target_relative_path: file.target_relative_path.clone(),
                preview,
                preview_truncated,
                size: u64::try_from(file.content.len()).unwrap_or(u64::MAX),
                media_type: file.media_type.clone(),
                executable: file.executable,
                primary: file.target_relative_path == draft.primary_relative_path,
            }
        })
        .collect();
    Ok(TargetArtifactPreview {
        resource_id: resource_id.clone(),
        resource_bundle_digest: resource.bundle_digest.clone(),
        head_revision_id: head_revision_id.clone(),
        target: TargetIdentity::for_resource(target, resource.kind),
        artifact_path: Path::new(&draft.root_path)
            .join(&draft.artifact_relative_path)
            .to_string_lossy()
            .into_owned(),
        directory: draft.directory,
        compatibility: draft.compatibility,
        compatibility_note: draft.compatibility_note,
        current_target_fingerprint: draft.current_target_fingerprint,
        presence: draft.presence,
        representation: draft.representation,
        total_files,
        offset: bounded_offset,
        limit,
        has_more: end < total_files,
        files,
    })
}

fn validate_artifact_draft(
    resource: &Resource,
    target: &HarnessTarget,
    draft: &TargetArtifactDraft,
) -> Result<(), TargetApplicationError> {
    let expected_root = target
        .install_root(resource.kind)
        .to_string_lossy()
        .into_owned();
    if draft.root_path != expected_root {
        return Err(TargetApplicationError::Harness(
            "Harness returned an artifact outside the Target install root".to_owned(),
        ));
    }
    validate_safe_relative_path(&draft.artifact_relative_path, "artifact path")?;
    validate_safe_relative_path(&draft.primary_relative_path, "primary file path")?;
    for file in &draft.files {
        validate_safe_relative_path(&file.relative_path, "Resource file path")?;
        validate_safe_relative_path(&file.target_relative_path, "Target file path")?;
    }
    if draft
        .files
        .iter()
        .filter(|file| file.target_relative_path == draft.primary_relative_path)
        .count()
        != 1
    {
        return Err(TargetApplicationError::Harness(
            "Harness returned a missing or ambiguous primary artifact file".to_owned(),
        ));
    }
    Ok(())
}

fn validate_safe_relative_path(path: &str, label: &str) -> Result<(), TargetApplicationError> {
    if path.is_empty() || path.contains('\\') {
        return Err(TargetApplicationError::Harness(format!(
            "Harness returned an unsafe {label}"
        )));
    }
    let path = Path::new(path);
    if path.is_absolute()
        || path.components().count() == 0
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(TargetApplicationError::Harness(format!(
            "Harness returned an unsafe {label}"
        )));
    }
    Ok(())
}

fn bounded_preview(
    bytes: &[u8],
    total_bytes: &mut usize,
    file_limit: usize,
    total_limit: usize,
) -> (Option<String>, bool) {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return (None, false);
    };
    let remaining = total_limit.saturating_sub(*total_bytes);
    let limit = file_limit.min(remaining);
    let mut end = text.len().min(limit);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = end < text.len();
    let mut preview = text[..end].to_owned();
    if truncated && end > 0 && end.saturating_add("…".len()) <= limit {
        preview.push('…');
    }
    *total_bytes = total_bytes.saturating_add(preview.len());
    (Some(preview), truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        canonical_bundle::{CanonicalBundle, CanonicalBundleFile},
        ports::HarnessTargetGateway,
    };
    use std::error::Error;

    #[derive(Debug)]
    struct TestError;

    impl std::fmt::Display for TestError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("test adapter error")
        }
    }

    impl Error for TestError {}

    struct TestRepository {
        context: TargetContext,
    }

    impl LibraryRepository for TestRepository {
        type Error = TestError;

        fn load_target_context(
            &mut self,
            _resource_id: &ResourceId,
            _target_id: &str,
        ) -> Result<TargetContext, Self::Error> {
            Ok(self.context.clone())
        }

        fn read_verified(&self, context: &TargetContext) -> Result<DeliveryBundle, Self::Error> {
            Ok(DeliveryBundle {
                resource: context.resource.clone(),
                bundle: context.bundle.clone(),
                without_permissions: false,
            })
        }
    }

    fn test_bundle() -> CanonicalBundle {
        CanonicalBundle::from_verified_files(vec![CanonicalBundleFile {
            relative_path: "file".into(),
            content: b"content".to_vec(),
            executable: false,
            media_type: "text/plain".into(),
        }])
        .unwrap_or_else(|error| panic!("invalid test bundle: {error:?}"))
    }

    struct TestHarness;

    impl HarnessTargetGateway for TestHarness {
        type Error = TestError;

        fn render(
            &self,
            _resource: &Resource,
            _bundle: &CanonicalBundle,
            _target: &HarnessTarget,
            _existing: Option<&InstallationReceipt>,
        ) -> Result<InstallPlan, Self::Error> {
            Err(TestError)
        }

        fn render_preview(
            &self,
            _resource: &Resource,
            _bundle: &CanonicalBundle,
            _target: &HarnessTarget,
            _existing: Option<&InstallationReceipt>,
        ) -> Result<TargetArtifactDraft, Self::Error> {
            Err(TestError)
        }

        fn read_target_preview(
            &self,
            _resource: &Resource,
            _target: &HarnessTarget,
            _planned: TargetArtifactDraft,
            _source: Option<&domain::resource::NativeSourceRef>,
        ) -> Result<TargetArtifactDraft, Self::Error> {
            Err(TestError)
        }

        fn apply(
            &self,
            _resource: &Resource,
            _bundle: &CanonicalBundle,
            _target: &HarnessTarget,
            _plan: &InstallPlan,
            _existing: Option<&InstallationReceipt>,
            _installed_at: &str,
        ) -> Result<InstallationReceipt, Self::Error> {
            Err(TestError)
        }

        fn inspect(
            &self,
            _resource: &Resource,
            _target: &HarnessTarget,
            _receipt: Option<&InstallationReceipt>,
        ) -> Result<domain::installation::InstallationStatus, Self::Error> {
            Err(TestError)
        }

        fn remove(
            &self,
            _target: &HarnessTarget,
            _receipt: &InstallationReceipt,
        ) -> Result<(), Self::Error> {
            Err(TestError)
        }
    }

    #[test]
    fn preview_bounds_are_utf8_safe_and_total_bounded() {
        let mut total = 0;
        let (preview, truncated) = bounded_preview("ééé".as_bytes(), &mut total, 3, 3);
        assert_eq!(preview.as_deref(), Some("é"));
        assert!(truncated);
        assert!(total <= 3);
    }

    #[test]
    fn oversized_plan_warning_never_logs_the_preview() -> Result<(), Box<dyn Error>> {
        let target = test_target();
        let resource_id = crate::test_support::test_id::<ResourceId>("plan-capture-resource");
        let plan = InstallPlan {
            id: "plan-capture".into(),
            resource_id: crate::test_support::test_id(resource_id.as_str()),
            target_id: target.id.clone(),
            target_label: target.label.clone(),
            harness: target.harness,
            compatibility: domain::resource::Compatibility::Exact,
            compatibility_note: String::new(),
            expected_target_fingerprint: String::new(),
            shared_skill_harnesses: Vec::new(),
            shared_source: None,
            linked_alias: None,
            changes: vec![
                domain::installation::FileChange {
                    path: "file".into(),
                    kind: domain::installation::ChangeKind::Create,
                    before_digest: None,
                    after_digest: None,
                    preview: "private-preview-sentinel".into(),
                    size: 0,
                    executable: false,
                    binary: false,
                };
                TARGET_PLAN_CHANGE_LIMIT + 1
            ],
        };
        let capture = tempfile::NamedTempFile::new()?;
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(capture.reopen()?))
            .finish();
        let result = tracing::subscriber::with_default(subscriber, || {
            validate_plan(&plan, &resource_id, &target)
        });
        assert!(
            matches!(&result, Err(TargetApplicationError::Harness(reason))
                if reason == "Target artifact has too many changes for a bounded plan"),
            "{result:?}"
        );
        let saved = std::fs::read_to_string(capture.path())?;
        assert!(!saved.contains("private-preview-sentinel"));
        Ok(())
    }

    #[test]
    fn large_skill_plan_within_bundle_bounds_is_accepted() -> Result<(), Box<dyn Error>> {
        const FILE_COUNT: usize = 2_000;

        let target = test_target();
        let resource_id = crate::test_support::test_id::<ResourceId>("large-skill-resource");
        let plan = InstallPlan {
            id: "large-skill-plan".into(),
            resource_id: crate::test_support::test_id(resource_id.as_str()),
            target_id: target.id.clone(),
            target_label: target.label.clone(),
            harness: target.harness,
            compatibility: domain::resource::Compatibility::Exact,
            compatibility_note: String::new(),
            expected_target_fingerprint: String::new(),
            shared_skill_harnesses: Vec::new(),
            shared_source: None,
            linked_alias: None,
            changes: (0..FILE_COUNT)
                .map(|index| domain::installation::FileChange {
                    path: if index < FILE_COUNT / 2 {
                        format!("old/{index}.md")
                    } else {
                        format!("new/{index}.md")
                    },
                    kind: if index < FILE_COUNT / 2 {
                        domain::installation::ChangeKind::Remove
                    } else {
                        domain::installation::ChangeKind::Create
                    },
                    before_digest: (index < FILE_COUNT / 2).then(|| "before".to_owned()),
                    after_digest: (index >= FILE_COUNT / 2).then(|| "after".to_owned()),
                    preview: String::new(),
                    size: 0,
                    executable: false,
                    binary: false,
                })
                .collect(),
        };

        validate_plan(&plan, &resource_id, &target)?;
        Ok(())
    }

    #[test]
    fn target_planning_preserves_the_adapter_error_source() -> Result<(), Box<dyn Error>> {
        let resource = test_resource();
        let target = test_target();
        let root = target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned();
        let mut application = TargetApplication::new(
            TestRepository {
                context: TargetContext {
                    resource: resource.clone(),
                    head_revision_id: crate::test_support::test_id("head"),
                    target: target.clone(),
                    existing_receipt: None,
                    approvals: domain::trust::ApprovedFiles::default(),
                    bundle: test_bundle(),
                },
            },
            TestHarness,
        );
        let error = application
            .prepare_install_plan(
                &crate::test_support::test_id::<ResourceId>(resource.id.clone()),
                &target.id,
                &root,
                &crate::test_support::test_precondition("head", resource.bundle_digest.as_str()),
            )
            .err()
            .ok_or("test Harness unexpectedly produced an install plan")?;
        assert!(matches!(error, TargetApplicationError::HarnessAdapter(_)));
        assert!(error.source().is_some_and(<dyn Error>::is::<TestError>));
        Ok(())
    }

    #[test]
    fn preview_page_is_limited_to_twelve_files() {
        let resource = test_resource();
        let target = test_target();
        let draft = TargetArtifactDraft {
            root_path: "/tmp/root".into(),
            artifact_relative_path: "skill".into(),
            directory: true,
            compatibility: domain::resource::Compatibility::Exact,
            compatibility_note: "exact".into(),
            current_target_fingerprint: Some("fingerprint".into()),
            presence: TargetPresence::Missing,
            representation: TargetRepresentation::Planned,
            primary_relative_path: "file-0".into(),
            files: (0..20)
                .map(|index| TargetArtifactDraftFile {
                    relative_path: format!("file-{index}"),
                    target_relative_path: format!("file-{index}"),
                    content: b"text".to_vec(),
                    executable: false,
                    media_type: "text/plain".into(),
                })
                .collect(),
        };
        let preview = project_preview(
            &crate::test_support::test_id::<ResourceId>("resource"),
            &resource,
            &crate::test_support::test_id("head"),
            &target,
            draft,
            0,
            99,
        )
        .unwrap_or_else(|error| panic!("preview projection should be valid: {error}"));
        assert_eq!(preview.files.len(), TARGET_PREVIEW_PAGE_SIZE);
        assert!(preview.has_more);
    }

    #[test]
    fn preview_rejects_unsafe_adapter_paths_and_wrong_root() {
        let resource = test_resource();
        let target = test_target();
        let mut draft = TargetArtifactDraft {
            root_path: "/tmp/root".into(),
            artifact_relative_path: "skill".into(),
            directory: true,
            compatibility: domain::resource::Compatibility::Exact,
            compatibility_note: "exact".into(),
            current_target_fingerprint: None,
            presence: TargetPresence::Missing,
            representation: TargetRepresentation::Planned,
            primary_relative_path: "safe".into(),
            files: vec![TargetArtifactDraftFile {
                relative_path: "../escape".into(),
                target_relative_path: "safe".into(),
                content: b"text".to_vec(),
                executable: false,
                media_type: "text/plain".into(),
            }],
        };
        let unsafe_path = validate_artifact_draft(&resource, &target, &draft);
        assert!(
            matches!(&unsafe_path, Err(TargetApplicationError::Harness(reason))
                if reason == "Harness returned an unsafe Resource file path"),
            "{unsafe_path:?}"
        );
        draft.files[0].relative_path = "safe".into();
        draft.root_path = "/tmp/other".into();
        let other_root = validate_artifact_draft(&resource, &target, &draft);
        assert!(
            matches!(&other_root, Err(TargetApplicationError::Harness(reason))
                if reason == "Harness returned an artifact outside the Target install root"),
            "{other_root:?}"
        );
    }

    #[test]
    fn preview_marks_primary_in_the_target_relative_coordinate() {
        let resource = test_resource();
        let target = test_target();
        let draft = TargetArtifactDraft {
            root_path: "/tmp/root".into(),
            artifact_relative_path: "skill".into(),
            directory: true,
            compatibility: domain::resource::Compatibility::Exact,
            compatibility_note: "exact".into(),
            current_target_fingerprint: None,
            presence: TargetPresence::Missing,
            representation: TargetRepresentation::Planned,
            primary_relative_path: "native/SKILL.md".into(),
            files: vec![
                TargetArtifactDraftFile {
                    relative_path: "SKILL.md".into(),
                    target_relative_path: "native/SKILL.md".into(),
                    content: b"primary".to_vec(),
                    executable: false,
                    media_type: "text/markdown".into(),
                },
                TargetArtifactDraftFile {
                    relative_path: "native/SKILL.md".into(),
                    target_relative_path: "metadata.json".into(),
                    content: b"supporting".to_vec(),
                    executable: false,
                    media_type: "application/json".into(),
                },
            ],
        };

        validate_artifact_draft(&resource, &target, &draft)
            .unwrap_or_else(|error| panic!("remapped draft should validate: {error}"));
        let preview = project_preview(
            &crate::test_support::test_id::<ResourceId>("resource"),
            &resource,
            &crate::test_support::test_id("head"),
            &target,
            draft,
            0,
            TARGET_PREVIEW_PAGE_SIZE,
        )
        .unwrap_or_else(|error| panic!("remapped draft should project: {error}"));

        assert!(preview.files[0].primary);
        assert!(!preview.files[1].primary);
    }

    #[test]
    fn stale_head_rejects_preview_and_plan_admission() {
        let resource = test_resource();
        let target = test_target();
        let context = TargetContext {
            resource: resource.clone(),
            head_revision_id: crate::test_support::test_id("head"),
            target: target.clone(),
            existing_receipt: None,
            approvals: domain::trust::ApprovedFiles::default(),
            bundle: test_bundle(),
        };
        let mut application = TargetApplication::new(TestRepository { context }, TestHarness);
        let root = target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned();
        let preview = application.preview(
            &crate::test_support::test_id::<ResourceId>(resource.id.clone()),
            &target.id,
            &root,
            &crate::test_support::test_precondition(
                "older-revision",
                resource.bundle_digest.as_str(),
            ),
            0,
            12,
        );
        assert!(matches!(preview, Err(TargetApplicationError::Stale { .. })));
        let plan = application.prepare_install_plan(
            &crate::test_support::test_id::<ResourceId>(resource.id.clone()),
            &target.id,
            &root,
            &crate::test_support::test_precondition(
                "older-revision",
                resource.bundle_digest.as_str(),
            ),
        );
        assert!(matches!(plan, Err(TargetApplicationError::Stale { .. })));
    }

    #[test]
    fn preview_rejects_an_unavailable_target_before_loading_files() {
        let resource = test_resource();
        let mut target = test_target();
        target.available = false;
        let context = TargetContext {
            resource: resource.clone(),
            head_revision_id: crate::test_support::test_id("head"),
            target: target.clone(),
            existing_receipt: None,
            approvals: domain::trust::ApprovedFiles::default(),
            bundle: test_bundle(),
        };
        let mut application = TargetApplication::new(TestRepository { context }, TestHarness);
        let root = target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned();

        let result = application.preview(
            &crate::test_support::test_id::<ResourceId>(resource.id.clone()),
            &target.id,
            &root,
            &crate::test_support::test_precondition("head", resource.bundle_digest.as_str()),
            0,
            12,
        );
        assert!(matches!(
            result,
            Err(TargetApplicationError::Stale { reason })
                if reason.contains("unavailable")
        ));
    }

    #[test]
    fn harness_instructions_only_match_the_selected_tool() {
        let mut fields = test_resource().into_fields();
        fields.kind = domain::resource::ResourceKind::Instruction;
        fields.format = domain::resource::RepresentationFormat::PortableMarkdown;
        fields.instruction = Some(domain::resource::InstructionConfig {
            placement: domain::resource::InstructionPlacement::User,
            relative_path: None,
            harness: Some(HarnessId::Codex),
        });
        let resource = Resource::try_from_fields(fields)
            .unwrap_or_else(|error| panic!("valid instructions: {error}"));
        let mut target = test_target();
        assert!(target_matches_resource(&resource, &target, &[], &[]));
        target.harness = HarnessId::Cursor;
        assert!(!target_matches_resource(&resource, &target, &[], &[]));
        target.scope = Scope::Project;
        target.project_id = Some("project".into());
        assert!(!target_matches_resource(&resource, &target, &[], &[]));
    }

    #[test]
    fn explicit_target_work_rejects_an_instruction_for_another_harness() {
        let mut fields = test_resource().into_fields();
        fields.kind = domain::resource::ResourceKind::Instruction;
        fields.format = domain::resource::RepresentationFormat::PortableMarkdown;
        fields.instruction = Some(domain::resource::InstructionConfig {
            placement: domain::resource::InstructionPlacement::User,
            relative_path: None,
            harness: Some(HarnessId::Codex),
        });
        let resource = Resource::try_from_fields(fields)
            .unwrap_or_else(|error| panic!("valid instructions: {error}"));
        let mut target = test_target();
        target.harness = HarnessId::Cursor;
        let root = target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned();
        let mut application = TargetApplication::new(
            TestRepository {
                context: TargetContext {
                    resource: resource.clone(),
                    head_revision_id: crate::test_support::test_id("head"),
                    target: target.clone(),
                    existing_receipt: None,
                    approvals: domain::trust::ApprovedFiles::default(),
                    bundle: test_bundle(),
                },
            },
            TestHarness,
        );

        let preview = application.preview(
            &crate::test_support::test_id::<ResourceId>(resource.id.clone()),
            &target.id,
            &root,
            &crate::test_support::test_precondition("head", resource.bundle_digest.as_str()),
            0,
            12,
        );
        assert!(matches!(
            preview,
            Err(TargetApplicationError::Invalid { .. })
        ));

        let plan = application.prepare_install_plan(
            &crate::test_support::test_id::<ResourceId>(resource.id.clone()),
            &target.id,
            &root,
            &crate::test_support::test_precondition("head", resource.bundle_digest.as_str()),
        );
        assert!(matches!(plan, Err(TargetApplicationError::Invalid { .. })));
    }

    #[test]
    fn automatic_targets_follow_resource_membership_and_availability() {
        let resource = test_resource();
        let mut target = test_target();
        let mut detail = crate::read_models::ResourceDetail {
            resource,
            head_revision_id: crate::test_support::test_id::<RevisionId>("revision"),
            head_origin: None,
            projects: vec![Project {
                id: "project".into(),
                name: "Project".into(),
                path: "/project".into(),
                resource_ids: Vec::new(),
            }],
            targets: Vec::new(),
            installation_receipts: Vec::new(),
            withheld_by_project: false,
            excluded_target_ids: Vec::new(),
            off: false,
            awaiting_approval: 0,
            declined_permissions: Vec::new(),
            permissions_unreadable: false,
            plugin_provided: Vec::new(),
            plugin_deferred: Vec::new(),
            plugin_may_load: Vec::new(),
            own_copy_targets: Vec::new(),
            removable_copies: Vec::new(),
            taken_instruction_files: Vec::new(),
            instruction_overrides: Vec::new(),
            taken_copies: Vec::new(),
            linked_target_ids: Vec::new(),
            also_loaded: Vec::new(),
            recent_saved_copies: Vec::new(),
        };
        assert!(automatic_target_is_eligible(&detail, &target));
        detail.projects[0]
            .resource_ids
            .push(detail.resource.id.to_string());
        assert!(!automatic_target_is_eligible(&detail, &target));
        target.scope = Scope::Project;
        target.project_id = Some("project".into());
        assert!(automatic_target_is_eligible(&detail, &target));
        target.available = false;
        assert!(!automatic_target_is_eligible(&detail, &target));
        target.available = true;
        target.project_id = Some("other-project".into());
        assert!(!automatic_target_is_eligible(&detail, &target));
    }

    #[test]
    fn an_off_resource_is_eligible_for_no_target() {
        let mut target = test_target();
        let mut detail = crate::read_models::ResourceDetail {
            resource: test_resource(),
            head_revision_id: crate::test_support::test_id::<RevisionId>("revision"),
            head_origin: None,
            projects: Vec::new(),
            targets: Vec::new(),
            installation_receipts: Vec::new(),
            withheld_by_project: false,
            excluded_target_ids: Vec::new(),
            off: false,
            awaiting_approval: 0,
            declined_permissions: Vec::new(),
            permissions_unreadable: false,
            plugin_provided: Vec::new(),
            plugin_deferred: Vec::new(),
            plugin_may_load: Vec::new(),
            own_copy_targets: Vec::new(),
            removable_copies: Vec::new(),
            taken_instruction_files: Vec::new(),
            instruction_overrides: Vec::new(),
            taken_copies: Vec::new(),
            linked_target_ids: Vec::new(),
            also_loaded: Vec::new(),
            recent_saved_copies: Vec::new(),
        };
        assert!(automatic_target_is_eligible(&detail, &target));
        detail.off = true;
        assert!(!automatic_target_is_eligible(&detail, &target));
        target.scope = Scope::Project;
        target.project_id = Some("added-later".into());
        detail.projects.push(Project {
            id: "added-later".into(),
            name: "Added later".into(),
            path: "/added-later".into(),
            resource_ids: vec![detail.resource.id.to_string()],
        });
        assert!(!automatic_target_is_eligible(&detail, &target));
        detail.off = false;
        assert!(automatic_target_is_eligible(&detail, &target));
    }

    #[test]
    fn a_project_resource_whose_sources_went_missing_is_not_global() {
        let mut fields = (*test_resource()).clone();
        fields.sources = vec![domain::resource::NativeSourceRef {
            id: "source".into(),
            harness: HarnessId::ClaudeCode,
            scope: Scope::Project,
            project_id: Some("project".into()),
            logical_path: "/project/.claude/skills/resource".into(),
            real_path: "/project/.claude/skills/resource".into(),
            format: domain::resource::RepresentationFormat::AgentSkill,
            adopted_digest: "digest".into(),
            delivered_bundle_digest: None,
            status: SourceStatus::Missing,
            ownership: domain::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        }];
        let resource = Resource::try_from_fields(fields)
            .unwrap_or_else(|error| panic!("project Resource is valid: {error}"));
        assert!(!resource_is_global(&resource, &[]));
    }

    #[test]
    fn automatic_targets_skip_resources_withheld_by_an_untrusted_project() {
        let mut fields = (*test_resource()).clone();
        fields.sources = vec![domain::resource::NativeSourceRef {
            id: "source".into(),
            harness: HarnessId::ClaudeCode,
            scope: Scope::Project,
            project_id: Some("project".into()),
            logical_path: "/project/.claude/skills/resource".into(),
            real_path: "/project/.claude/skills/resource".into(),
            format: domain::resource::RepresentationFormat::AgentSkill,
            adopted_digest: "digest".into(),
            delivered_bundle_digest: None,
            status: SourceStatus::InSync,
            ownership: domain::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        }];
        let resource = Resource::try_from_fields(fields)
            .unwrap_or_else(|error| panic!("project Resource is valid: {error}"));
        let mut target = test_target();
        target.harness = HarnessId::Codex;
        target.scope = Scope::Project;
        target.project_id = Some("project".into());
        let mut detail = crate::read_models::ResourceDetail {
            resource,
            head_revision_id: crate::test_support::test_id::<RevisionId>("revision"),
            head_origin: None,
            projects: vec![Project {
                id: "project".into(),
                name: "Project".into(),
                path: "/project".into(),
                resource_ids: Vec::new(),
            }],
            targets: Vec::new(),
            installation_receipts: Vec::new(),
            withheld_by_project: false,
            excluded_target_ids: Vec::new(),
            off: false,
            awaiting_approval: 0,
            declined_permissions: Vec::new(),
            permissions_unreadable: false,
            plugin_provided: Vec::new(),
            plugin_deferred: Vec::new(),
            plugin_may_load: Vec::new(),
            own_copy_targets: Vec::new(),
            removable_copies: Vec::new(),
            taken_instruction_files: Vec::new(),
            instruction_overrides: Vec::new(),
            taken_copies: Vec::new(),
            linked_target_ids: Vec::new(),
            also_loaded: Vec::new(),
            recent_saved_copies: Vec::new(),
        };
        detail.withheld_by_project = true;
        assert!(!automatic_target_is_eligible(&detail, &target));
        detail.withheld_by_project = false;
        assert!(automatic_target_is_eligible(&detail, &target));

        detail.plugin_deferred = vec![target.id.to_string()];
        assert!(
            !automatic_target_is_eligible(&detail, &target),
            "a Target waiting for the first plugin observation is not delivered to automatically"
        );
        detail.plugin_deferred.clear();
        detail.plugin_provided = vec![crate::read_models::PluginProvidedTarget {
            target_id: target.id.to_string(),
            plugin: "acme-tools".into(),
            marketplace_repository: None,
            plugin_id: None,
            switch: None,
            from: None,
        }];
        assert!(
            !automatic_target_is_eligible(&detail, &target),
            "a Target a plugin provides is not delivered to automatically"
        );
        detail.plugin_provided.clear();

        detail.own_copy_targets = vec![target.id.to_string()];
        assert!(
            automatic_target_is_eligible(&detail, &target),
            "a user's copy beside Kitling's plugin is reconciled into the plugin automatically"
        );
        detail.own_copy_targets.clear();
        assert!(automatic_target_is_eligible(&detail, &target));
    }

    fn reader_detail(harnesses: &[HarnessId]) -> crate::read_models::ResourceDetail {
        let targets = harnesses
            .iter()
            .map(|&harness| HarnessTarget {
                id: crate::test_support::test_id(format!("{harness:?}-user")),
                harness,
                ..test_target()
            })
            .collect();
        crate::read_models::ResourceDetail {
            resource: test_resource(),
            head_revision_id: crate::test_support::test_id::<RevisionId>("revision"),
            head_origin: None,
            projects: Vec::new(),
            targets,
            installation_receipts: Vec::new(),
            withheld_by_project: false,
            excluded_target_ids: Vec::new(),
            off: false,
            awaiting_approval: 0,
            declined_permissions: Vec::new(),
            permissions_unreadable: false,
            plugin_provided: Vec::new(),
            plugin_deferred: Vec::new(),
            plugin_may_load: Vec::new(),
            own_copy_targets: Vec::new(),
            removable_copies: Vec::new(),
            taken_instruction_files: Vec::new(),
            instruction_overrides: Vec::new(),
            taken_copies: Vec::new(),
            linked_target_ids: Vec::new(),
            also_loaded: Vec::new(),
            recent_saved_copies: Vec::new(),
        }
    }

    fn builtin_readers(harness: HarnessId, scope: Scope) -> Vec<HarnessId> {
        match (harness, scope) {
            (HarnessId::ClaudeCode, Scope::User) => vec![HarnessId::Cursor],
            (HarnessId::ClaudeCode, Scope::Project) => {
                vec![HarnessId::Cursor, HarnessId::Copilot, HarnessId::Cline]
            }
            (HarnessId::Codex, Scope::User) => {
                vec![HarnessId::Cursor, HarnessId::DeepSeek, HarnessId::Pi]
            }
            (HarnessId::Codex, Scope::Project) => vec![
                HarnessId::Cursor,
                HarnessId::DeepSeek,
                HarnessId::Pi,
                HarnessId::Gemini,
                HarnessId::Copilot,
            ],
            _ => Vec::new(),
        }
    }

    fn target_of(detail: &crate::read_models::ResourceDetail, harness: HarnessId) -> HarnessTarget {
        detail
            .targets
            .iter()
            .find(|target| target.harness == harness)
            .cloned()
            .unwrap_or_else(|| panic!("{harness:?} has a Target"))
    }

    #[test]
    fn a_reader_of_codex_folder_steps_aside_for_a_skill_codex_delivers() {
        let detail = reader_detail(&[HarnessId::Codex, HarnessId::Pi]);
        let active = [HarnessId::Codex, HarnessId::Pi];
        let pi = target_of(&detail, HarnessId::Pi);
        let codex = target_of(&detail, HarnessId::Codex);
        assert!(served_through_a_reader(
            &detail,
            &pi,
            &active,
            builtin_readers
        ));
        assert!(!served_through_a_reader(
            &detail,
            &codex,
            &active,
            builtin_readers
        ));

        let mut excluded = detail;
        excluded.excluded_target_ids = vec![codex.id.to_string()];
        assert!(
            !served_through_a_reader(&excluded, &pi, &active, builtin_readers),
            "Pi keeps its own copy when the Skill is excluded from Codex"
        );
    }

    #[test]
    fn cursor_takes_the_copy_it_already_reads_in_another_harnesss_folder() {
        let alone = reader_detail(&[HarnessId::Cursor]);
        let cursor = target_of(&alone, HarnessId::Cursor);
        assert!(!served_through_a_reader(
            &alone,
            &cursor,
            &[HarnessId::Cursor],
            builtin_readers
        ));

        for owner in [HarnessId::ClaudeCode, HarnessId::Codex] {
            let both = [owner, HarnessId::Cursor];
            assert!(
                served_through_a_reader(&reader_detail(&both), &cursor, &both, builtin_readers),
                "a copy of its own beside {owner:?}'s would load the Skill twice"
            );
        }
    }

    #[test]
    fn turning_codex_off_delivers_pis_own_copy_again() {
        let detail = reader_detail(&[HarnessId::Codex, HarnessId::Pi]);
        let pi = target_of(&detail, HarnessId::Pi);
        assert!(served_through_a_reader(
            &detail,
            &pi,
            &[HarnessId::Codex, HarnessId::Pi],
            builtin_readers
        ));
        assert!(!served_through_a_reader(
            &detail,
            &pi,
            &[HarnessId::Pi],
            builtin_readers
        ));
    }

    #[test]
    fn project_readers_step_aside_for_claude_and_agents_folders() {
        let project_id = "project-1";
        let mut detail = reader_detail(&[
            HarnessId::ClaudeCode,
            HarnessId::Codex,
            HarnessId::Cursor,
            HarnessId::Pi,
            HarnessId::Copilot,
            HarnessId::OpenCode,
        ]);
        detail.projects = vec![Project {
            id: project_id.into(),
            name: "ember".into(),
            path: "/ember".into(),
            resource_ids: vec![detail.resource.id.to_string()],
        }];
        for target in &mut detail.targets {
            target.scope = Scope::Project;
            target.project_id = Some(project_id.into());
        }
        let active = [
            HarnessId::ClaudeCode,
            HarnessId::Codex,
            HarnessId::Cursor,
            HarnessId::Pi,
            HarnessId::Copilot,
            HarnessId::OpenCode,
        ];
        for owner in [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::OpenCode] {
            assert!(
                !served_through_a_reader(
                    &detail,
                    &target_of(&detail, owner),
                    &active,
                    builtin_readers
                ),
                "{owner:?} keeps its own project folder"
            );
        }
        for reader in [HarnessId::Cursor, HarnessId::Pi, HarnessId::Copilot] {
            assert!(
                served_through_a_reader(
                    &detail,
                    &target_of(&detail, reader),
                    &active,
                    builtin_readers
                ),
                "{reader:?} should step aside at project scope"
            );
        }

        let mut with_source = detail.clone();
        let mut fields = test_resource().into_fields();
        let digest = fields.bundle_digest.to_string();
        fields.sources = vec![domain::resource::NativeSourceRef {
            id: "src".into(),
            harness: HarnessId::ClaudeCode,
            scope: Scope::Project,
            project_id: Some(project_id.into()),
            logical_path: "/ember/.claude/skills/deploy".into(),
            real_path: "/ember/.claude/skills/deploy".into(),
            format: domain::resource::RepresentationFormat::AgentSkill,
            adopted_digest: digest.clone(),
            delivered_bundle_digest: None,
            status: SourceStatus::InSync,
            ownership: domain::resource::SourceOwnership::Committed,
            approved_digest: None,
            observed_digest: Some(digest),
        }];
        with_source.resource =
            Resource::try_from_fields(fields).unwrap_or_else(|error| panic!("{error}"));
        let claude_code_inactive = [HarnessId::Cursor, HarnessId::Copilot];
        for reader in claude_code_inactive {
            assert!(
                served_through_a_reader(
                    &with_source,
                    &target_of(&with_source, reader),
                    &claude_code_inactive,
                    builtin_readers
                ),
                "a live .claude/skills copy at the current digest serves {reader:?}"
            );
        }
        let mut stale_fields = with_source.resource.into_fields();
        stale_fields.sources[0].observed_digest = Some("older-digest".into());
        with_source.resource =
            Resource::try_from_fields(stale_fields).unwrap_or_else(|error| panic!("{error}"));
        assert!(
            !served_through_a_reader(
                &with_source,
                &target_of(&with_source, HarnessId::Cursor),
                &claude_code_inactive,
                builtin_readers
            ),
            "Cursor gets its own copy once the Resource moves past the on-disk copy"
        );
    }

    #[test]
    fn automatic_delivery_distinguishes_noop_removal_and_shared_baseline() {
        let resource = test_resource();
        let target = test_target();
        let mut projection = TargetInstallPlan {
            resource_id: crate::test_support::test_id::<ResourceId>(resource.id.clone()),
            resource_bundle_digest: resource.bundle_digest.clone(),
            head_revision_id: crate::test_support::test_id("head"),
            target: TargetIdentity::from(&target),
            plan: InstallPlan {
                id: "plan".into(),
                resource_id: resource.id.clone(),
                target_id: target.id,
                target_label: target.label,
                harness: target.harness,
                compatibility: domain::resource::Compatibility::Exact,
                compatibility_note: String::new(),
                expected_target_fingerprint: String::new(),
                shared_skill_harnesses: Vec::new(),
                shared_source: None,
                linked_alias: None,
                changes: Vec::new(),
            },
            removes_undelivered: true,
            hold: None,
            sync_blocked_by_guard: false,
        };
        assert!(!projection.needs_automatic_delivery(&resource));
        projection
            .plan
            .changes
            .push(domain::installation::FileChange {
                path: "SKILL.md".into(),
                kind: ChangeKind::Create,
                before_digest: None,
                after_digest: Some("digest".into()),
                preview: String::new(),
                size: 0,
                executable: false,
                binary: false,
            });
        assert!(projection.needs_automatic_delivery(&resource));
        projection.plan.changes[0].kind = ChangeKind::Remove;
        assert!(!projection.needs_automatic_delivery(&resource));
        projection.plan.changes[0].kind = ChangeKind::Restore;
        assert!(!projection.needs_automatic_delivery(&resource));
        projection.plan.changes[0].before_digest = Some("other".into());
        assert!(!projection.needs_automatic_delivery(&resource));
        projection.plan.changes[0].before_digest = Some("digest".into());
        assert!(projection.needs_automatic_delivery(&resource));
        projection.plan.changes.clear();
        projection.plan.shared_source = Some(domain::installation::SharedSourceDelivery {
            root_path: "/native".into(),
            artifact_path: "review".into(),
            sources: vec![domain::installation::SharedSourceIdentity {
                source_id: "source".into(),
                logical_path: "/native/review".into(),
                real_path: "/native/review".into(),
            }],
        });
        assert!(projection.needs_automatic_delivery(&resource));
        projection
            .plan
            .changes
            .push(domain::installation::FileChange {
                path: "SKILL.md".into(),
                kind: ChangeKind::Restore,
                before_digest: Some("before".into()),
                after_digest: Some("after".into()),
                preview: String::new(),
                size: 0,
                executable: false,
                binary: false,
            });
        assert!(projection.needs_automatic_delivery(&resource));
    }

    #[test]
    fn a_plain_instruction_restore_names_the_taken_file() {
        let instruction = instruction_resource();
        let target = test_target();
        let change = |kind| domain::installation::FileChange {
            path: "/home/.claude/CLAUDE.md".into(),
            kind,
            before_digest: Some("before".into()),
            after_digest: Some("after".into()),
            preview: String::new(),
            size: 0,
            executable: false,
            binary: false,
        };
        let mut projection = TargetInstallPlan {
            resource_id: crate::test_support::test_id::<ResourceId>(instruction.id.clone()),
            resource_bundle_digest: instruction.bundle_digest.clone(),
            head_revision_id: crate::test_support::test_id("head"),
            target: TargetIdentity::from(&target),
            plan: InstallPlan {
                id: "plan".into(),
                resource_id: instruction.id.clone(),
                target_id: target.id,
                target_label: target.label,
                harness: target.harness,
                compatibility: domain::resource::Compatibility::Exact,
                compatibility_note: String::new(),
                expected_target_fingerprint: String::new(),
                shared_skill_harnesses: Vec::new(),
                shared_source: None,
                linked_alias: None,
                changes: vec![change(ChangeKind::Restore)],
            },
            removes_undelivered: true,
            hold: None,
            sync_blocked_by_guard: false,
        };
        assert_eq!(
            projection.instruction_file_taken(instruction.kind),
            Some("/home/.claude/CLAUDE.md")
        );
        assert_eq!(
            projection.instruction_file_taken(test_resource().kind),
            None
        );
        projection.plan.changes = vec![change(ChangeKind::Create)];
        assert_eq!(projection.instruction_file_taken(instruction.kind), None);
        projection.plan.changes = vec![change(ChangeKind::Restore)];
        projection.plan.shared_source = Some(domain::installation::SharedSourceDelivery {
            root_path: "/home/.claude".into(),
            artifact_path: "CLAUDE.md".into(),
            sources: Vec::new(),
        });
        assert_eq!(projection.instruction_file_taken(instruction.kind), None);
    }

    #[test]
    fn a_restore_that_changes_nothing_is_not_a_taken_file() {
        let instruction = instruction_resource();
        let target = test_target();
        let projection = TargetInstallPlan {
            resource_id: crate::test_support::test_id::<ResourceId>(instruction.id.clone()),
            resource_bundle_digest: instruction.bundle_digest.clone(),
            head_revision_id: crate::test_support::test_id("head"),
            target: TargetIdentity::from(&target),
            plan: InstallPlan {
                id: "plan".into(),
                resource_id: instruction.id.clone(),
                target_id: target.id,
                target_label: target.label,
                harness: target.harness,
                compatibility: domain::resource::Compatibility::Exact,
                compatibility_note: String::new(),
                expected_target_fingerprint: String::new(),
                shared_skill_harnesses: Vec::new(),
                shared_source: None,
                linked_alias: None,
                changes: vec![domain::installation::FileChange {
                    path: "/home/.claude/CLAUDE.md".into(),
                    kind: ChangeKind::Restore,
                    before_digest: Some("same".into()),
                    after_digest: Some("same".into()),
                    preview: String::new(),
                    size: 0,
                    executable: false,
                    binary: false,
                }],
            },
            removes_undelivered: true,
            hold: None,
            sync_blocked_by_guard: false,
        };
        assert_eq!(projection.instruction_file_taken(instruction.kind), None);
    }

    fn instruction_resource() -> Resource {
        let mut fields = test_resource().into_fields();
        fields.kind = domain::resource::ResourceKind::Instruction;
        fields.format = domain::resource::RepresentationFormat::PortableMarkdown;
        fields.instruction = Some(domain::resource::InstructionConfig {
            placement: domain::resource::InstructionPlacement::ProjectRoot,
            relative_path: None,
            harness: None,
        });
        Resource::try_from_fields(fields)
            .unwrap_or_else(|error| panic!("valid instructions: {error}"))
    }

    fn project_detail(resource: Resource) -> crate::read_models::ResourceDetail {
        crate::read_models::ResourceDetail {
            resource,
            head_revision_id: crate::test_support::test_id::<RevisionId>("revision"),
            head_origin: None,
            projects: vec![Project {
                id: "project".into(),
                name: "Project".into(),
                path: "/project".into(),
                resource_ids: Vec::new(),
            }],
            targets: Vec::new(),
            installation_receipts: Vec::new(),
            withheld_by_project: false,
            excluded_target_ids: Vec::new(),
            off: false,
            awaiting_approval: 0,
            declined_permissions: Vec::new(),
            permissions_unreadable: false,
            plugin_provided: Vec::new(),
            plugin_deferred: Vec::new(),
            plugin_may_load: Vec::new(),
            own_copy_targets: Vec::new(),
            removable_copies: Vec::new(),
            taken_instruction_files: Vec::new(),
            instruction_overrides: Vec::new(),
            taken_copies: Vec::new(),
            linked_target_ids: Vec::new(),
            also_loaded: Vec::new(),
            recent_saved_copies: Vec::new(),
        }
    }

    #[test]
    fn project_instructions_are_never_delivered_automatically() {
        let project_target = HarnessTarget {
            label: "Claude Code in Project".into(),
            root_path: "/project".into(),
            ..harness_target("claude-project", HarnessId::ClaudeCode, Some("project"))
        };

        let mut member = project_detail(instruction_resource());
        member.projects[0]
            .resource_ids
            .push(member.resource.id.to_string());
        assert!(
            !automatic_target_is_eligible(&member, &project_target),
            "a Project member Instruction"
        );

        let mut fields = instruction_resource().into_fields();
        fields.sources = vec![domain::resource::NativeSourceRef {
            id: "source".into(),
            harness: HarnessId::ClaudeCode,
            scope: Scope::Project,
            project_id: Some("project".into()),
            logical_path: "/project/CLAUDE.md".into(),
            real_path: "/project/CLAUDE.md".into(),
            format: domain::resource::RepresentationFormat::PortableMarkdown,
            adopted_digest: "digest".into(),
            delivered_bundle_digest: None,
            status: SourceStatus::InSync,
            ownership: domain::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        }];
        let sourced = project_detail(
            Resource::try_from_fields(fields)
                .unwrap_or_else(|error| panic!("project instructions are valid: {error}")),
        );
        assert!(
            !automatic_target_is_eligible(&sourced, &project_target),
            "an Instruction adopted from the Project's own files"
        );

        let mut skill = project_detail(test_resource());
        skill.projects[0]
            .resource_ids
            .push(skill.resource.id.to_string());
        assert!(
            automatic_target_is_eligible(&skill, &project_target),
            "a Skill in the same setup still reaches the Project"
        );

        let global = project_detail(instruction_resource());
        assert!(
            automatic_target_is_eligible(
                &global,
                &harness_target("claude-user", HarnessId::ClaudeCode, None)
            ),
            "a global Instruction still reaches the user Target"
        );
    }

    struct InstructionHarness;

    impl InstructionHarness {
        fn file_name(target: &HarnessTarget) -> &'static str {
            if target.harness == HarnessId::ClaudeCode {
                "CLAUDE.md"
            } else {
                "AGENTS.md"
            }
        }
    }

    impl HarnessTargetGateway for InstructionHarness {
        type Error = TestError;

        fn render(
            &self,
            resource: &Resource,
            _bundle: &CanonicalBundle,
            target: &HarnessTarget,
            _existing: Option<&InstallationReceipt>,
        ) -> Result<InstallPlan, Self::Error> {
            Ok(InstallPlan {
                id: "plan".into(),
                resource_id: resource.id.clone(),
                target_id: target.id.clone(),
                target_label: target.label.clone(),
                harness: target.harness,
                compatibility: domain::resource::Compatibility::Exact,
                compatibility_note: String::new(),
                expected_target_fingerprint: String::new(),
                shared_skill_harnesses: Vec::new(),
                shared_source: None,
                linked_alias: None,
                changes: vec![domain::installation::FileChange {
                    path: Self::file_name(target).into(),
                    kind: ChangeKind::Create,
                    before_digest: None,
                    after_digest: Some("digest".into()),
                    preview: String::new(),
                    size: 4,
                    executable: false,
                    binary: false,
                }],
            })
        }

        fn render_preview(
            &self,
            resource: &Resource,
            _bundle: &CanonicalBundle,
            target: &HarnessTarget,
            _existing: Option<&InstallationReceipt>,
        ) -> Result<TargetArtifactDraft, Self::Error> {
            let file_name = Self::file_name(target).to_owned();
            Ok(TargetArtifactDraft {
                root_path: target
                    .install_root(resource.kind)
                    .to_string_lossy()
                    .into_owned(),
                artifact_relative_path: file_name.clone(),
                directory: false,
                compatibility: domain::resource::Compatibility::Exact,
                compatibility_note: String::new(),
                current_target_fingerprint: None,
                presence: TargetPresence::Missing,
                representation: TargetRepresentation::Planned,
                primary_relative_path: file_name.clone(),
                files: vec![TargetArtifactDraftFile {
                    relative_path: file_name.clone(),
                    target_relative_path: file_name,
                    content: b"text".to_vec(),
                    executable: false,
                    media_type: "text/markdown".into(),
                }],
            })
        }

        fn read_target_preview(
            &self,
            _resource: &Resource,
            _target: &HarnessTarget,
            planned: TargetArtifactDraft,
            _source: Option<&domain::resource::NativeSourceRef>,
        ) -> Result<TargetArtifactDraft, Self::Error> {
            Ok(planned)
        }

        fn apply(
            &self,
            _resource: &Resource,
            _bundle: &CanonicalBundle,
            _target: &HarnessTarget,
            _plan: &InstallPlan,
            _existing: Option<&InstallationReceipt>,
            _installed_at: &str,
        ) -> Result<InstallationReceipt, Self::Error> {
            Err(TestError)
        }

        fn inspect(
            &self,
            _resource: &Resource,
            _target: &HarnessTarget,
            _receipt: Option<&InstallationReceipt>,
        ) -> Result<domain::installation::InstallationStatus, Self::Error> {
            Err(TestError)
        }

        fn remove(
            &self,
            _target: &HarnessTarget,
            _receipt: &InstallationReceipt,
        ) -> Result<(), Self::Error> {
            Err(TestError)
        }
    }

    fn plan_project_instruction(
        project: &Path,
        harness: HarnessId,
        existing_receipt: Option<InstallationReceipt>,
    ) -> Result<TargetInstallPlan, TargetApplicationError> {
        let resource = instruction_resource();
        let target = HarnessTarget {
            root_path: project.to_string_lossy().into_owned(),
            ..harness_target("project-target", harness, Some("project"))
        };
        let root = target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned();
        let mut application = TargetApplication::new(
            TestRepository {
                context: TargetContext {
                    resource: resource.clone(),
                    head_revision_id: crate::test_support::test_id("head"),
                    target: target.clone(),
                    existing_receipt,
                    approvals: domain::trust::ApprovedFiles::default(),
                    bundle: test_bundle(),
                },
            },
            InstructionHarness,
        );
        application.prepare_install_plan(
            &crate::test_support::test_id::<ResourceId>(resource.id.clone()),
            &target.id,
            &root,
            &crate::test_support::test_precondition("head", resource.bundle_digest.as_str()),
        )
    }

    type ProjectFiles = Vec<(String, Vec<u8>)>;

    fn project_files(project: &Path) -> Result<ProjectFiles, Box<dyn Error>> {
        let mut files = Vec::new();
        let mut pending = vec![project.to_path_buf()];
        while let Some(folder) = pending.pop() {
            for entry in std::fs::read_dir(folder)? {
                let path = entry?.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    files.push((path.to_string_lossy().into_owned(), std::fs::read(&path)?));
                }
            }
        }
        files.sort();
        Ok(files)
    }

    #[test]
    fn explicit_instruction_install_plans_into_a_project_without_its_own_file()
    -> Result<(), Box<dyn Error>> {
        let project = tempfile::tempdir()?;
        let plan = plan_project_instruction(project.path(), HarnessId::ClaudeCode, None)?;
        assert_eq!(plan.plan.changes.len(), 1);
        let plan = plan_project_instruction(project.path(), HarnessId::Codex, None)?;
        assert_eq!(plan.plan.changes.len(), 1);
        assert!(project_files(project.path())?.is_empty());
        Ok(())
    }

    #[test]
    fn explicit_instruction_install_refuses_a_project_with_its_own_file()
    -> Result<(), Box<dyn Error>> {
        for (harness, existing, file_name) in [
            (HarnessId::ClaudeCode, "CLAUDE.md", "CLAUDE.md"),
            (HarnessId::ClaudeCode, ".claude/CLAUDE.md", "CLAUDE.md"),
            (HarnessId::Codex, "AGENTS.md", "AGENTS.md"),
        ] {
            let project = tempfile::tempdir()?;
            let path = project.path().join(existing);
            std::fs::create_dir_all(path.parent().ok_or("file has a parent")?)?;
            std::fs::write(&path, "# Team rules\n")?;
            let before = project_files(project.path())?;

            let error = plan_project_instruction(project.path(), harness, None)
                .err()
                .ok_or_else(|| format!("{existing} was not refused for {harness:?}"))?;
            assert!(
                matches!(
                    &error,
                    TargetApplicationError::ProjectInstructionExists { file_name: name }
                        if name == file_name
                ),
                "{existing}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!("This project already has its own {file_name}")
            );
            assert_eq!(project_files(project.path())?, before, "{existing} changed");
        }
        Ok(())
    }

    #[test]
    fn explicit_instruction_install_updates_its_own_project_copy() -> Result<(), Box<dyn Error>> {
        let project = tempfile::tempdir()?;
        let path = project.path().join("CLAUDE.md");
        std::fs::write(&path, "text")?;
        let resource = instruction_resource();
        let path_text = path.to_string_lossy().into_owned();
        let receipt = InstallationReceipt {
            id: crate::test_support::test_id("installation"),
            resource_id: resource.id.clone(),
            target_id: crate::test_support::test_id("project-target"),
            harness: HarnessId::ClaudeCode,
            scope: Scope::Project,
            target_label: "Codex".into(),
            absolute_path: path_text.clone(),
            artifact_root: project.path().to_string_lossy().into_owned(),
            digest: "digest".into(),
            files: vec![domain::installation::ReceiptFile {
                relative_path: "CLAUDE.md".into(),
                absolute_path: path_text,
                digest: "digest".into(),
                executable: false,
            }],
            installed_at: "2026-11-15T00:00:00.000Z".into(),
            status: InstallationStatus::InSync,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        };
        plan_project_instruction(project.path(), HarnessId::ClaudeCode, Some(receipt))?;
        Ok(())
    }

    fn harness_target(id: &str, harness: HarnessId, project_id: Option<&str>) -> HarnessTarget {
        HarnessTarget {
            id: crate::test_support::test_id(id),
            harness,
            scope: if project_id.is_some() {
                domain::resource::Scope::Project
            } else {
                domain::resource::Scope::User
            },
            project_id: project_id.map(Into::into),
            ..test_target()
        }
    }

    #[test]
    fn shared_skills_deliver_codex_first_and_claude_keeps_its_own_copy() {
        let order = automatic_delivery_order(
            &test_resource(),
            vec![
                harness_target("claude-user", HarnessId::ClaudeCode, None),
                harness_target("cursor-user", HarnessId::Cursor, None),
                harness_target("claude-project", HarnessId::ClaudeCode, Some("project")),
                harness_target("codex-user", HarnessId::Codex, None),
            ],
        );
        assert_eq!(
            order
                .targets
                .iter()
                .map(|target| target.id.as_str())
                .collect::<Vec<_>>(),
            ["codex-user", "claude-user", "cursor-user", "claude-project"]
        );
        assert_eq!(
            order.linked_pair, None,
            "Claude Code's Skills are copies in Kitling's plugin, never links"
        );
    }

    #[test]
    fn a_global_instruction_links_claude_to_codex_in_the_same_scope() {
        let mut fields = test_resource().into_fields();
        fields.kind = domain::resource::ResourceKind::Instruction;
        fields.format = domain::resource::RepresentationFormat::PortableMarkdown;
        fields.instruction = Some(domain::resource::InstructionConfig {
            placement: domain::resource::InstructionPlacement::User,
            relative_path: None,
            harness: None,
        });
        let instruction = Resource::try_from_fields(fields)
            .unwrap_or_else(|error| panic!("valid instructions: {error}"));
        let order = automatic_delivery_order(
            &instruction,
            vec![
                harness_target("claude-user", HarnessId::ClaudeCode, None),
                harness_target("codex-user", HarnessId::Codex, None),
            ],
        );
        assert_eq!(
            order.linked_pair,
            Some(LinkedDeliveryPair {
                owner_target_id: crate::test_support::test_id("codex-user"),
                alias_target_id: crate::test_support::test_id("claude-user"),
            })
        );
    }

    #[test]
    fn linked_delivery_requires_a_same_scope_pair_and_a_shared_resource() {
        let project_only = automatic_delivery_order(
            &test_resource(),
            vec![
                harness_target("codex-user", HarnessId::Codex, None),
                harness_target("claude-project", HarnessId::ClaudeCode, Some("project")),
            ],
        );
        assert_eq!(project_only.linked_pair, None);

        let mut fields = test_resource().into_fields();
        fields.kind = domain::resource::ResourceKind::Agent;
        fields.format = domain::resource::RepresentationFormat::ClaudeAgentMarkdown;
        let agent = Resource::try_from_fields(fields)
            .unwrap_or_else(|error| panic!("test Agent is valid: {error}"));
        let targets = vec![
            harness_target("claude-user", HarnessId::ClaudeCode, None),
            harness_target("codex-user", HarnessId::Codex, None),
        ];
        let unordered = automatic_delivery_order(&agent, targets.clone());
        assert_eq!(unordered.targets, targets);
        assert_eq!(unordered.linked_pair, None);
    }

    fn test_resource() -> Resource {
        Resource::try_from_fields(domain::resource::ResourceFields {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            instruction: None,
            id: crate::test_support::test_id("resource"),
            name: "Resource".into(),
            slug: crate::test_support::test_id("resource"),
            description: "Resource".into(),
            kind: domain::resource::ResourceKind::Skill,
            version: "1".into(),
            author: "Kitling".into(),
            tags: Vec::new(),
            created_at: "2026-08-03T00:00:00.000Z".into(),
            updated_at: "2026-08-03T00:00:00.000Z".into(),
            origin: domain::resource::ResourceOrigin::Created,
            format: domain::resource::RepresentationFormat::AgentSkill,
            entrypoint_path: "file-0".into(),
            entrypoint_content: "text".into(),
            bundle_digest: crate::test_support::test_id("digest"),
            files: vec![domain::resource::ResourceFile {
                relative_path: "file-0".into(),
                digest: "digest".into(),
                size: 4,
                media_type: "text/plain".into(),
                executable: false,
            }],
            sources: Vec::new(),
        })
        .unwrap_or_else(|error| panic!("test Resource is valid: {error}"))
    }

    fn test_target() -> HarnessTarget {
        HarnessTarget {
            id: crate::test_support::test_id("target"),
            harness: HarnessId::Codex,
            scope: domain::resource::Scope::User,
            label: "Codex".into(),
            root_path: "/tmp/root".into(),
            install_roots: domain::installation::ResourceInstallRoots::default(),
            project_id: None,
            available: true,
        }
    }
}
