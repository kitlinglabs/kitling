//! Serialized mutation intents and the bounded outcomes they commit.

use domain::{
    discovery::DiscoveryCandidate,
    harness::HarnessId,
    identifiers::{ResourceId, RevisionId},
    inputs::{AddProjectInput, CreateResourceInput, ImportResourceInput, UpdateResourceInput},
    installation::{InstallPlan, LinkedInstallGroupPlan},
    lineage::Precondition,
};

use crate::insights::deletion::{AvailabilityRemovalPlan, ResourceDeletionPlan};

use crate::read_models::ProjectSummary;
use crate::recovery::RecoveryResolution;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MutationFailure {
    pub item_id: String,
    pub error: String,
}

/// One Resource an install's Replace made follow the source, with its versions.
///
/// Both versions are read inside the install. Undo replace puts back exactly
/// `previous_revision_id`, and only while `revision_id` is still current, so it never
/// overwrites a change made since.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReplacedRevision {
    pub resource_id: ResourceId,
    pub previous_revision_id: RevisionId,
    pub revision_id: RevisionId,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MutationOutcome {
    Resource {
        resource_id: ResourceId,
    },
    ResourceCommitted {
        resource_id: ResourceId,
        head_revision_id: Box<RevisionId>,
        previous_revision_id: Option<Box<RevisionId>>,
        bundle_digest: Box<domain::identifiers::BundleDigest>,
        authored_digest: Box<domain::lineage::AuthoredDigest>,
        updated_at: Box<String>,
    },
    AttemptSaved {
        resource_id: ResourceId,
        revision_id: Box<RevisionId>,
        head_revision_id: Box<RevisionId>,
        authored_digest: Box<domain::lineage::AuthoredDigest>,
    },
    Project {
        project_id: String,
        project: Box<ProjectSummary>,
    },
    ProjectRemoved {
        project_id: String,
        resource_ids: Box<[ResourceId]>,
    },
    Adoption {
        resource_ids: Box<[ResourceId]>,
        adopted_count: u64,
        linked_count: u64,
        remaining_review_count: u64,
        failures: Vec<MutationFailure>,
    },
    Installed {
        installation_id: String,
        resource_id: ResourceId,
    },
    LinkedGroupInstalled {
        installation_ids: Vec<String>,
        resource_id: ResourceId,
    },
    SharedSourceUpdated {
        resource_id: ResourceId,
    },
    AvailabilityRemoved {
        resource_id: ResourceId,
        affected_harnesses: Vec<HarnessId>,
    },
    ResourceDeleted {
        resource_id: ResourceId,
        native_artifact_count: usize,
    },
    ResourcesDeleted {
        deleted: Vec<DeletedResource>,
        skipped: Vec<SkippedDeletion>,
        stopped: Option<StoppedDeletion>,
    },
    /// A durable operation was explicitly resolved after recovery review.
    RecoveryResolved {
        operation_id: String,
        resolution: RecoveryResolution,
    },
    PackageExported {
        destination: String,
    },
    PackageImported {
        resources: usize,
        sources: usize,
    },
    UpstreamCommitted {
        source_id: domain::identifiers::UpstreamSourceId,
        resource_ids: Box<[ResourceId]>,
        replaced: Box<[ReplacedRevision]>,
    },
    UpstreamUpdatesStopped {
        resource_id: ResourceId,
    },
    UpstreamUpdatesSet {
        resource_id: ResourceId,
    },
    UpstreamSourceRemoved {
        source_id: domain::identifiers::UpstreamSourceId,
        resource_ids: Box<[ResourceId]>,
    },
    ProjectTrusted {
        project_id: String,
        resource_ids: Box<[ResourceId]>,
    },
    ResourcesKept {
        kept: Vec<ResourceId>,
        refused: Vec<RefusedResource>,
    },
    ResourcesUnkept {
        resource_ids: Vec<ResourceId>,
    },
    ActivityHistoryCleared {
        events_removed: usize,
        effective_at_ms: i64,
    },
    Completed,
    TurnedOff {
        turned_off: Vec<TurnedOffResource>,
        refused: Vec<RefusedResource>,
    },
    TurnedOn {
        turned_on: Vec<ResourceId>,
        refused: Vec<RefusedResource>,
    },
    Retagged {
        resource_ids: Box<[ResourceId]>,
    },
}

/// One change to the Library's tags.
///
/// Tags are not part of a Resource's content: a change makes no version, and Going back to a
/// version keeps the current tags. A Resource already as asked is left alone. It applies to each
/// Resource's tags as the change commits: a tag is a label added or taken away, not an edit that
/// could overwrite another.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TagChange {
    Add {
        tag: String,
        resource_ids: Vec<ResourceId>,
    },
    Remove {
        tag: String,
        resource_ids: Vec<ResourceId>,
    },
    Rename {
        tag: String,
        to: String,
    },
    Delete {
        tag: String,
    },
}

/// Turn off refused: an Instruction is always on.
///
/// Turning one off would empty a harness's instruction file (`CLAUDE.md`, `AGENTS.md`). Only
/// Skills, Agents and Commands can be off.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("Instructions can't be turned off: their harness instruction file would be emptied")]
pub struct InstructionStaysOn;

/// The most Resources one action on several Resources changes.
///
/// It bounds a [`LibraryMutation::DeleteResources`] run, a [`LibraryMutation::TurnOff`] or
/// [`LibraryMutation::TurnOn`], and a [`LibraryMutation::KeepResources`] or
/// [`LibraryMutation::UnkeepResources`].
pub const MAX_RESOURCES_PER_ACTION: usize = 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefusedResource {
    pub resource_id: ResourceId,
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnedOffResource {
    pub resource_id: ResourceId,
    pub removed: usize,
    pub left: Vec<CopyLeft>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeptResource {
    pub resource_id: ResourceId,
    pub bundle_digest: domain::identifiers::BundleDigest,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeletedResource {
    pub resource_id: ResourceId,
    pub native_artifact_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkippedDeletion {
    pub resource_id: ResourceId,
    pub reason: DeletionSkip,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeletionSkip {
    Changed,
    PlanExpired,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoppedDeletion {
    pub resource_id: ResourceId,
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CopyLeft {
    pub harness: HarnessId,
    pub reason: CopyLeftReason,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyLeftReason {
    Changed,
    /// The user's own copy: one Kitling adopted rather than wrote.
    Own,
}

/// A client-chosen key that makes one create retry-safe.
///
/// A retried create carrying the same key and the same payload returns the Resource the first
/// attempt created instead of creating a duplicate. Keys are 1 to [`IdempotencyKey::MAX_BYTES`]
/// bytes of printable ASCII without whitespace.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct IdempotencyKey(String);

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("idempotency key must be 1 to 128 printable ASCII bytes without whitespace")]
pub struct IdempotencyKeyError;

impl IdempotencyKey {
    pub const MAX_BYTES: usize = 128;

    pub fn new(value: impl Into<String>) -> Result<Self, IdempotencyKeyError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > Self::MAX_BYTES
            || !value.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(IdempotencyKeyError);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryMutation {
    CreateHarnessInstruction {
        harness: HarnessId,
        content: String,
    },
    CreateResource {
        input: CreateResourceInput,
        project_id: Option<String>,
        idempotency_key: Option<IdempotencyKey>,
    },
    UpdateResource {
        input: UpdateResourceInput,
        precondition: Precondition,
    },
    SaveAttempt {
        input: UpdateResourceInput,
        precondition: Precondition,
    },
    PublishAttempt {
        resource_id: ResourceId,
        revision_id: RevisionId,
        precondition: Precondition,
    },
    SaveEvalSuite {
        resource_id: ResourceId,
        files: Vec<(String, Vec<u8>)>,
        expected_head_revision_id: RevisionId,
    },
    RestoreRevision {
        resource_id: ResourceId,
        revision_id: RevisionId,
        expected_head_revision_id: RevisionId,
    },
    ImportResource {
        input: ImportResourceInput,
    },
    /// Adds or reuses one registered project in the library metadata. A new Project is
    /// untrusted: files adopted from it are withheld from other harnesses until it is trusted.
    AddProject {
        input: AddProjectInput,
    },
    RemoveProject {
        project_id: String,
    },
    TrustProject {
        project_id: String,
        resources: Vec<domain::library::ReviewedResource>,
        scripts: Vec<domain::library::ReviewedFile>,
    },
    AdoptNativeResources {
        candidates: Box<[DiscoveryCandidate]>,
    },
    Install {
        plan: Box<InstallPlan>,
    },
    InstallLinkedGroup {
        plan: Box<LinkedInstallGroupPlan>,
    },
    RemoveAvailability {
        plan: Box<AvailabilityRemovalPlan>,
    },
    DeleteResource {
        plan: Box<ResourceDeletionPlan>,
    },
    /// Deletes several Resources everywhere, each with its own reviewed plan, in plan order and
    /// in one write: each keeps its own durable operation record, and their Library metadata
    /// leaves in one publication. The run stops at the first Resource that can't go; the ones
    /// before it are deleted. Only the app submits it.
    DeleteResources {
        plans: Vec<ResourceDeletionPlan>,
    },
    /// Resolves one durable operation after an explicit user review.
    ResolveRecovery {
        operation_id: String,
        resolution: RecoveryResolution,
        reason: String,
    },
    ExportPortablePackage {
        destination: std::path::PathBuf,
    },
    ImportPortablePackage {
        file: std::path::PathBuf,
    },
    ClearActivityHistory {
        effective_at_ms: i64,
    },
    /// Keep: Usage stops suggesting each of these Resources for deletion while its content
    /// stays at its `bundle_digest`, the head digest the user saw. A content change makes it a
    /// candidate again. Machine-local, never exported. Each stands on its own: one whose digest
    /// is no longer the head's, or that is gone, is refused and the rest are kept; with none
    /// kept, the first refusal is the mutation's error.
    KeepResources {
        resources: Vec<KeptResource>,
    },
    UnkeepResources {
        resource_ids: Vec<ResourceId>,
    },
    /// Turn off: no harness loads these Skills, Agents and Commands, now or on a harness or
    /// Project added later. Each is recorded first (portable, never a Revision), all in one
    /// write, then every copy Kitling wrote leaves through its receipt-checked removal
    /// (`RemoveAvailability` rules, each its own operation); a copy changed in the harness or
    /// the user's own stays and is reported. Each Resource stands on its own: an Instruction
    /// ([`InstructionStaysOn`]) or a Resource that is gone is refused and the rest turn off;
    /// with none turned off, the first refusal is the mutation's error. Turn on undoes it, so
    /// any writer may submit it.
    TurnOff {
        resource_ids: Vec<ResourceId>,
    },
    TurnOn {
        resource_ids: Vec<ResourceId>,
    },
    ImportFolder {
        path: String,
        /// The Project the Resource belongs to (a trusted one; never user scope then), or
        /// `None` for user scope. An install answering a command-line request takes the
        /// request's scope.
        project_id: Option<String>,
        reviewed: Box<crate::install_preview::ReviewedInstall>,
    },
    ReplaceWithFolder {
        path: String,
        resource_id: ResourceId,
        reviewed: Box<crate::install_preview::ReviewedInstall>,
    },
    ApproveFiles {
        resource_id: ResourceId,
        approvals: Vec<domain::trust::FileApproval>,
        request_id: Option<String>,
    },
    /// Don't allow: remembers that the user declined these files of one Resource at their
    /// current digests, so they stop waiting until they change. It takes back any approval of
    /// the same files, so they are delivered restricted again.
    DeclineFiles {
        resource_id: ResourceId,
        declines: Vec<domain::trust::FileApproval>,
    },
    IncludeTarget {
        resource_id: ResourceId,
        target_id: String,
    },
    ExcludeTarget {
        resource_id: ResourceId,
        target_id: String,
    },
    /// Replace: writes this Instruction over the global instruction file at `target_id` that
    /// holds content Kitling did not write for it. Refused unless that content is kept in the
    /// Library (a revision of the Resource adopted from it, or another Resource's delivered
    /// copy), so it stays recoverable. Planned and applied as one `Install`.
    ReplaceInstructionFile {
        resource_id: ResourceId,
        target_id: String,
    },
    SyncCopies {
        resource_id: ResourceId,
        target_ids: Vec<String>,
    },
    /// Dismisses the one-time automatic-sync notice so it never shows again.
    DismissAutoSyncNotice,
    InstallFromUpstream {
        kind: domain::upstream::UpstreamSourceKind,
        snapshot: Box<domain::upstream::UpstreamSnapshot>,
        reviewed: Box<crate::upstream::ReviewedUpstream>,
    },
    ResolveUpstream {
        source_id: domain::identifiers::UpstreamSourceId,
        snapshot: Box<domain::upstream::UpstreamSnapshot>,
        members: Vec<crate::upstream::UpstreamMemberResolution>,
        reviewed: Box<crate::upstream::ReviewedUpstream>,
    },
    /// Adds new members of a source (a trust grant): the member folders `reviewed` names, which
    /// `snapshot` holds and the source does not follow yet, become new Resources that follow it,
    /// with their baselines, in one authoring transaction. `snapshot` must be the source's own
    /// pin (an update that brought them resolves first), and the review answers each member as
    /// an install does (`crate::upstream::added_member_reviews`).
    AddUpstreamMembers {
        source_id: domain::identifiers::UpstreamSourceId,
        snapshot: Box<domain::upstream::UpstreamSnapshot>,
        reviewed: Box<crate::upstream::ReviewedUpstream>,
    },
    StopUpstreamUpdates {
        resource_id: ResourceId,
    },
    SetUpstreamUpdates {
        resource_id: ResourceId,
        updates: crate::upstream::FollowUpdates,
    },
    /// Replaces one Resource's content with its source's files at the source's pin (an update it
    /// did not take because the user edited it or paused it), as a new revision; the old
    /// content stays in its history. Its updates resume. Permissions are declined on paths the
    /// user never approved, as an update's are.
    UseSourceVersion {
        resource_id: ResourceId,
    },
    RemoveUpstreamSource {
        source_id: domain::identifiers::UpstreamSourceId,
    },
    /// Allows the permissions an agent's change asked for (a trust grant): the `permissions`
    /// request's fields go onto the Resource's current entrypoint as a new revision, approved
    /// for delivery, and the request goes. Don't allow dismisses the request
    /// (`ContextMutation::DismissProposal`).
    AllowRequestedPermissions {
        request_id: String,
    },
    ChangeTags {
        change: TagChange,
    },
}

impl LibraryMutation {
    /// Whether this mutation grants trust (`Access::Trust`): the one classification the
    /// runtime's request access and the engine's admission share. Only the user may grant trust,
    /// in the app: every other caller is refused, whatever the agent write setting.
    #[must_use]
    pub const fn is_trust_grant(&self) -> bool {
        match self {
            Self::TrustProject { .. }
            | Self::ApproveFiles { .. }
            | Self::InstallFromUpstream { .. }
            | Self::ResolveUpstream { .. }
            | Self::AddUpstreamMembers { .. }
            | Self::AllowRequestedPermissions { .. } => true,
            Self::ImportFolder { reviewed, .. } | Self::ReplaceWithFolder { reviewed, .. } => {
                !reviewed.allowed.is_empty()
            }
            _ => false,
        }
    }
}

impl LibraryMutation {
    /// Whether only the app may submit this mutation, though it grants no trust: removing a
    /// source or a Project, stopping, pausing, or resuming one member's updates, taking an update
    /// it did not take, declining files, answering a name clash, keeping a Resource Usage
    /// suggests deleting (and taking that back), or deleting several Resources at once. No
    /// protocol request becomes one, and the engine refuses it from every actor but the app,
    /// like a trust grant.
    #[must_use]
    pub const fn is_app_only(&self) -> bool {
        matches!(
            self,
            Self::StopUpstreamUpdates { .. }
                | Self::SetUpstreamUpdates { .. }
                | Self::UseSourceVersion { .. }
                | Self::RemoveUpstreamSource { .. }
                | Self::RemoveProject { .. }
                | Self::ExcludeTarget { .. }
                | Self::ReplaceInstructionFile { .. }
                | Self::SyncCopies { .. }
                | Self::DismissAutoSyncNotice
                | Self::DeclineFiles { .. }
                | Self::KeepResources { .. }
                | Self::UnkeepResources { .. }
                | Self::ReplaceWithFolder { .. }
                | Self::DeleteResources { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{IdempotencyKey, IdempotencyKeyError};

    #[test]
    fn idempotency_keys_are_bounded_printable_ascii() {
        assert!(IdempotencyKey::new("req-01HZX").is_ok());
        for invalid in [
            String::new(),
            "has space".to_owned(),
            "x".repeat(129),
            "é".to_owned(),
        ] {
            assert_eq!(
                IdempotencyKey::new(invalid.clone()),
                Err(IdempotencyKeyError),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn source_decisions_are_the_users_own() {
        use crate::upstream::UpdateCheckWrite;
        let source_id =
            crate::test_support::test_id::<domain::identifiers::UpstreamSourceId>("source-1");
        assert!(super::LibraryMutation::RemoveUpstreamSource { source_id }.is_app_only());
        assert!(
            super::LibraryMutation::StopUpstreamUpdates {
                resource_id: crate::test_support::test_id("release-notes")
            }
            .is_app_only()
        );
        for mutation in [
            super::LibraryMutation::SetUpstreamUpdates {
                resource_id: crate::test_support::test_id("release-notes"),
                updates: crate::upstream::FollowUpdates::Paused,
            },
            super::LibraryMutation::UseSourceVersion {
                resource_id: crate::test_support::test_id("release-notes"),
            },
        ] {
            assert!(mutation.is_app_only(), "{mutation:?}");
            assert!(!mutation.is_trust_grant(), "{mutation:?}");
        }
        assert!(
            super::LibraryMutation::RemoveProject {
                project_id: "project".into(),
            }
            .is_app_only(),
            "only the app removes a Project"
        );
        assert!(
            super::LibraryMutation::DeclineFiles {
                resource_id: crate::test_support::test_id("release-notes"),
                declines: Vec::new(),
            }
            .is_app_only(),
            "only the app declines files"
        );
        let resource_id = crate::test_support::test_id::<domain::identifiers::ResourceId>("idle");
        for mutation in [
            super::LibraryMutation::KeepResources {
                resources: vec![super::KeptResource {
                    resource_id: resource_id.clone(),
                    bundle_digest: crate::test_support::test_id("digest-idle"),
                }],
            },
            super::LibraryMutation::UnkeepResources {
                resource_ids: vec![resource_id.clone()],
            },
        ] {
            assert!(mutation.is_app_only(), "only the app keeps: {mutation:?}");
            assert!(!mutation.is_trust_grant(), "{mutation:?}");
        }
        assert!(
            !super::LibraryMutation::TurnOff {
                resource_ids: vec![resource_id]
            }
            .is_app_only(),
            "Turn on undoes it, so any writer may turn off"
        );
        assert!(!super::LibraryMutation::ClearActivityHistory { effective_at_ms: 0 }.is_app_only());
        assert!(UpdateCheckWrite::Paused { paused: true }.is_users_decision());
        assert!(UpdateCheckWrite::Paused { paused: false }.is_users_decision());
        assert!(!UpdateCheckWrite::Notified { at_ms: 1 }.is_users_decision());
    }
}
