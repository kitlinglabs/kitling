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

/// A bounded failure returned for one item in a batch mutation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MutationFailure {
    /// Stable identity of the item that could not be committed.
    pub item_id: String,
    /// Safe, user-facing description of the failure.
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

/// The bounded result identity returned after a serialized mutation commits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MutationOutcome {
    /// A resource was created or imported.
    Resource { resource_id: ResourceId },
    /// An existing resource was committed with its new canonical head identity.
    ResourceCommitted {
        resource_id: ResourceId,
        head_revision_id: Box<RevisionId>,
        /// The version the commit replaced (the new head's parent), read with the head, so an
        /// Undo goes back to exactly it; `None` for a Resource's first version.
        previous_revision_id: Option<Box<RevisionId>>,
        bundle_digest: Box<domain::identifiers::BundleDigest>,
        /// Digest of the committed head's authored fields, the state an agent's etag names.
        authored_digest: Box<domain::lineage::AuthoredDigest>,
        updated_at: Box<String>,
    },
    /// An attempt was saved as an unpublished revision; the head did not move.
    AttemptSaved {
        resource_id: ResourceId,
        /// The attempt's revision, the id `PublishAttempt` takes.
        revision_id: Box<RevisionId>,
        /// The head it was saved on, still the published version.
        head_revision_id: Box<RevisionId>,
        /// Digest of the published head's authored fields: the etag publishing it needs.
        authored_digest: Box<domain::lineage::AuthoredDigest>,
    },
    /// A project was created or an existing project was reused.
    Project {
        /// Stable identity retained for callers that only need the project key.
        project_id: String,
        /// Authoritative bounded catalogue entry committed by the mutation.
        project: Box<ProjectSummary>,
    },
    /// A Project left the Library, with the Resources that came only from its repository.
    ProjectRemoved {
        project_id: String,
        /// Resources removed with it; the repository keeps its own files.
        resource_ids: Box<[ResourceId]>,
    },
    /// A setup adoption batch completed, possibly with review failures.
    Adoption {
        /// Distinct Resources actually adopted or updated, for targeted reconciliation.
        resource_ids: Box<[ResourceId]>,
        adopted_count: u64,
        linked_count: u64,
        remaining_review_count: u64,
        failures: Vec<MutationFailure>,
    },
    /// A tracked native installation of `resource_id` was applied and its receipt recorded.
    Installed {
        installation_id: String,
        resource_id: ResourceId,
    },
    /// A regular owner of `resource_id` and all of its linked members were recorded together.
    LinkedGroupInstalled {
        installation_ids: Vec<String>,
        resource_id: ResourceId,
    },
    /// One shared native artifact and all of its tracked source baselines were updated.
    SharedSourceUpdated { resource_id: ResourceId },
    /// One physical native availability group was removed while retaining its Resource.
    AvailabilityRemoved {
        resource_id: ResourceId,
        affected_harnesses: Vec<HarnessId>,
    },
    /// A Resource and its reviewed native artifacts were removed.
    ResourceDeleted {
        resource_id: ResourceId,
        native_artifact_count: usize,
    },
    /// Several Resources were deleted at once ([`LibraryMutation::DeleteResources`]): `deleted`
    /// went, in plan order, each with its reviewed native artifacts. `skipped` stayed exactly
    /// as they were, each for a reason of its own (it changed since its plan); the run went on
    /// without them. A failure of the whole run (I/O, storage, recovery) stops it at the
    /// Resource named in `stopped`; the Resources not deleted or skipped then stay too.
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
    /// The Library was written as a Library file.
    PackageExported { destination: String },
    /// A Library file was imported into this Library: how many Resources, and how many sources
    /// they follow (each to be checked again at its Pin).
    PackageImported { resources: usize, sources: usize },
    /// An upstream source was installed or resolved: its members, for targeted reconciliation.
    UpstreamCommitted {
        source_id: domain::identifiers::UpstreamSourceId,
        resource_ids: Box<[ResourceId]>,
        /// The Resources an install's Replace took over, with their versions; empty for a
        /// resolve.
        replaced: Box<[ReplacedRevision]>,
    },
    /// A Resource stopped following its upstream source; it and its revisions stay.
    UpstreamUpdatesStopped { resource_id: ResourceId },
    /// One member's updates from its source were paused, resumed, or held for its check
    /// ([`LibraryMutation::SetUpstreamUpdates`]).
    UpstreamUpdatesSet { resource_id: ResourceId },
    /// An upstream source was removed with its baseline; every former member stays, without
    /// updates.
    UpstreamSourceRemoved {
        source_id: domain::identifiers::UpstreamSourceId,
        resource_ids: Box<[ResourceId]>,
    },
    /// The user trusted a Project; its adopted Resources may now be delivered.
    ProjectTrusted {
        project_id: String,
        /// The Resources adopted from the Project, for targeted reconciliation.
        resource_ids: Box<[ResourceId]>,
    },
    /// Usage stops suggesting each of `kept` for deletion while its content stays at the digest
    /// the user saw (Keep). `refused` changed since it was shown, or is gone.
    ResourcesKept {
        kept: Vec<ResourceId>,
        refused: Vec<RefusedResource>,
    },
    /// Keeps were taken back: Usage judges these Resources again.
    ResourcesUnkept { resource_ids: Vec<ResourceId> },
    /// Local activity history was cleared and a new collection baseline was recorded.
    ActivityHistoryCleared {
        /// Number of historical activity observations removed by the clear.
        events_removed: usize,
        /// Effective Unix-millisecond baseline used by subsequent observers.
        effective_at_ms: i64,
    },
    /// The mutation committed without a more specific identity.
    Completed,
    /// Resources were turned off: from each of `turned_off`, the copies Kitling wrote left the
    /// harness folders, and the copies that stayed are listed (changed in the harness, or the
    /// user's own). `refused` stay on, each with why (an Instruction, or gone).
    TurnedOff {
        turned_off: Vec<TurnedOffResource>,
        refused: Vec<RefusedResource>,
    },
    /// Resources were turned on again; automatic delivery puts their copies back. `refused`
    /// were gone.
    TurnedOn {
        turned_on: Vec<ResourceId>,
        refused: Vec<RefusedResource>,
    },
    /// Tags changed: each Resource in `resource_ids` got a new version with its new tags.
    /// Resources the change left as they were are not listed.
    Retagged { resource_ids: Box<[ResourceId]> },
}

/// One change to the Library's tags (docs/library-control-plan.md, Phase 3).
///
/// Tags are part of a Resource's content, so every Resource it changes gets a new version; one
/// already as asked is left alone. It applies to each Resource's head as the change commits: a
/// tag is a label added or taken away, not an edit that could overwrite another.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TagChange {
    /// Gives `tag` (as typed: [`domain::identifiers::tag_name`] makes it lowercase words and
    /// hyphens) to each Resource.
    Add {
        tag: String,
        resource_ids: Vec<ResourceId>,
    },
    /// Takes `tag` (as stored) from each Resource.
    Remove {
        tag: String,
        resource_ids: Vec<ResourceId>,
    },
    /// Rename tag: every Resource carrying `tag` carries `to` instead (as typed). One already
    /// carrying `to` keeps it once.
    Rename { tag: String, to: String },
    /// Remove tag: every Resource carrying `tag` stops carrying it. No Resource is deleted.
    Delete { tag: String },
}

/// Turn off refused: an Instruction is always on.
///
/// Turning one off would empty a harness's instruction file (`CLAUDE.md`, `AGENTS.md`). Only
/// Skills, Agents and Commands can be off (docs/library-control-plan.md, Decision 2).
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("Instructions can't be turned off: their harness instruction file would be emptied")]
pub struct InstructionStaysOn;

/// The most Resources one action on several Resources changes.
///
/// It bounds a [`LibraryMutation::DeleteResources`] run, a [`LibraryMutation::TurnOff`] or
/// [`LibraryMutation::TurnOn`], and a [`LibraryMutation::KeepResources`] or
/// [`LibraryMutation::UnkeepResources`].
pub const MAX_RESOURCES_PER_ACTION: usize = 1024;

/// A Resource an action on several Resources left as it was, and why. The others still changed:
/// each Resource of a Turn off, Turn on or Keep stands on its own.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefusedResource {
    pub resource_id: ResourceId,
    pub reason: String,
}

/// One Resource a [`LibraryMutation::TurnOff`] turned off: how many copies Kitling wrote left
/// the harness folders, and the copies that stayed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnedOffResource {
    pub resource_id: ResourceId,
    pub removed: usize,
    pub left: Vec<CopyLeft>,
}

/// One Resource [`LibraryMutation::KeepResources`] keeps, at the head digest the user saw.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeptResource {
    pub resource_id: ResourceId,
    pub bundle_digest: domain::identifiers::BundleDigest,
}

/// One Resource a [`LibraryMutation::DeleteResources`] run deleted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeletedResource {
    pub resource_id: ResourceId,
    /// Native artifacts removed with it, as [`MutationOutcome::ResourceDeleted`] counts them.
    pub native_artifact_count: usize,
}

/// A Resource a [`LibraryMutation::DeleteResources`] run left exactly as it was, and why; the
/// run went on with the rest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkippedDeletion {
    pub resource_id: ResourceId,
    pub reason: DeletionSkip,
}

/// Why a Delete run skipped a Resource: a failure that belongs to that Resource alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeletionSkip {
    /// It, or one of its copies in a harness, changed since its plan was read.
    Changed,
    /// Its plan is older than a Delete may use.
    PlanExpired,
}

/// The Resource a [`LibraryMutation::DeleteResources`] run stopped at, and why it could not go.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoppedDeletion {
    pub resource_id: ResourceId,
    pub reason: String,
}

/// A copy of an Off Resource that Turn off left in a harness folder, and why.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CopyLeft {
    pub harness: HarnessId,
    pub reason: CopyLeftReason,
}

/// Why Turn off left a copy where it is: it only removes copies exactly as Kitling wrote them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyLeftReason {
    /// A copy Kitling wrote that was changed in the harness since, or one it could not check.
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

/// A key that is empty, too long, or not printable ASCII.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("idempotency key must be 1 to 128 printable ASCII bytes without whitespace")]
pub struct IdempotencyKeyError;

impl IdempotencyKey {
    /// Maximum key length in bytes.
    pub const MAX_BYTES: usize = 128;

    /// Validates a client key.
    ///
    /// # Errors
    ///
    /// Returns [`IdempotencyKeyError`] for an empty, oversized, or non-printable key.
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

    /// Returns the key text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The current mutation intents understood by the engine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryMutation {
    /// Creates user instructions restricted to one Harness.
    CreateHarnessInstruction { harness: HarnessId, content: String },
    /// Creates a portable resource and optionally assigns it to one registered local Project.
    ///
    /// With an idempotency key, a retry of the same payload returns the original Resource and a
    /// reused key with a different payload is rejected as a conflict.
    CreateResource {
        input: CreateResourceInput,
        project_id: Option<String>,
        idempotency_key: Option<IdempotencyKey>,
    },
    /// Updates an existing portable resource.
    ///
    /// The head-revision precondition is required: a blind overwrite is not representable.
    UpdateResource {
        input: UpdateResourceInput,
        precondition: Precondition,
    },
    /// Saves an agent's attempt at a Resource (docs/mcp-agent-ux-plan.md, 5.1): a revision on
    /// the head `precondition` names, recorded as unpublished, that the head does not move to.
    /// Nothing is delivered or adopted.
    SaveAttempt {
        input: UpdateResourceInput,
        precondition: Precondition,
    },
    /// Publishes an attempt: the head moves to `revision_id` when it is still the attempt's
    /// parent and `precondition` names it (a fast-forward), and delivery runs as for any new
    /// head. The same actor's other attempts on that head are deleted.
    PublishAttempt {
        resource_id: ResourceId,
        revision_id: RevisionId,
        precondition: Precondition,
    },
    /// Replaces a skill's `evals/` folder with `files` as a new revision on top of the head the
    /// caller saw: the Add tests sheet's Save. Every other file stays as it is.
    SaveEvalSuite {
        resource_id: ResourceId,
        /// `(path, content)`, each path inside `evals/`.
        files: Vec<(String, Vec<u8>)>,
        expected_head_revision_id: RevisionId,
    },
    /// Restores the content of an earlier revision as a new head revision.
    ///
    /// The head only moves forward: the restored content is appended as a new revision whose
    /// parent is the current head, so a restore can itself be undone by another restore.
    RestoreRevision {
        resource_id: ResourceId,
        /// The earlier revision of the same Resource whose content is restored.
        revision_id: RevisionId,
        /// The head the caller observed; a moved head rejects the restore.
        expected_head_revision_id: RevisionId,
    },
    /// Imports one user-selected local resource file into the canonical library.
    ImportResource { input: ImportResourceInput },
    /// Adds or reuses one registered project in the library metadata. A new Project is
    /// untrusted: files adopted from it are withheld from other harnesses until it is trusted.
    AddProject { input: AddProjectInput },
    /// Removes one Project: Kitling's copies in it (each only while it is what Kitling wrote),
    /// what this machine recorded about it, and the Resources that came only from its
    /// repository. Nothing the repository tracks is touched.
    RemoveProject { project_id: String },
    /// Trusts one Project on this machine, recording the scripts the user reviewed (a trust
    /// grant). Only the in-process app may submit it; any other actor is refused.
    TrustProject {
        project_id: String,
        /// Every Project Resource the user was shown, with its bundle digest. The grant is
        /// refused if the Project's Resources differ when it commits.
        resources: Vec<domain::library::ReviewedResource>,
        /// Every script the user was shown, exactly as reviewed.
        scripts: Vec<domain::library::ReviewedFile>,
    },
    /// Adopts a bounded set of read-only discovery candidates into the canonical library.
    AdoptNativeResources {
        candidates: Box<[DiscoveryCandidate]>,
    },
    /// Applies a previously reviewed native installation plan.
    Install { plan: Box<InstallPlan> },
    /// Applies one reviewed regular owner and its aliases as a linked group.
    InstallLinkedGroup { plan: Box<LinkedInstallGroupPlan> },
    /// Removes one reviewed physical availability group while retaining its Resource.
    RemoveAvailability { plan: Box<AvailabilityRemovalPlan> },
    /// Removes a Resource and every reviewed native harness artifact represented by its plan.
    DeleteResource { plan: Box<ResourceDeletionPlan> },
    /// Deletes several Resources everywhere, each with its own reviewed plan, in plan order and
    /// in one write: each keeps its own durable operation record, and their Library metadata
    /// leaves in one publication. The run stops at the first Resource that can't go; the ones
    /// before it are deleted. Only the app submits it.
    DeleteResources { plans: Vec<ResourceDeletionPlan> },
    /// Resolves one durable operation after an explicit user review.
    ResolveRecovery {
        operation_id: String,
        resolution: RecoveryResolution,
        reason: String,
    },
    /// Export Library: writes the Library as one Library file (`.kitling-library`) at
    /// `destination`: its Resources, their history, and the sources they follow with their
    /// Pins, without machine-local state.
    ExportPortablePackage { destination: std::path::PathBuf },
    /// Import Library: imports the Library file at `file` into this Library, which must have no
    /// Resources or sources.
    ImportPortablePackage { file: std::path::PathBuf },
    /// Clears all local activity observations and establishes a new history baseline. Keep
    /// decisions are not history and stay.
    ClearActivityHistory { effective_at_ms: i64 },
    /// Keep: Usage stops suggesting each of these Resources for deletion while its content
    /// stays at its `bundle_digest`, the head digest the user saw. A content change makes it a
    /// candidate again. Machine-local, never exported. Each stands on its own: one whose digest
    /// is no longer the head's, or that is gone, is refused and the rest are kept; with none
    /// kept, the first refusal is the mutation's error.
    KeepResources { resources: Vec<KeptResource> },
    /// Takes back the Keeps of these Resources (Keep's Undo). One not kept is left as it is.
    UnkeepResources { resource_ids: Vec<ResourceId> },
    /// Turn off: no harness loads these Skills, Agents and Commands, now or on a harness or
    /// Project added later. Each is recorded first (portable, never a Revision), all in one
    /// write, then every copy Kitling wrote leaves through its receipt-checked removal
    /// (`RemoveAvailability` rules, each its own operation); a copy changed in the harness or
    /// the user's own stays and is reported. Each Resource stands on its own: an Instruction
    /// ([`InstructionStaysOn`]) or a Resource that is gone is refused and the rest turn off;
    /// with none turned off, the first refusal is the mutation's error. Turn on undoes it, so
    /// any writer may submit it.
    TurnOff { resource_ids: Vec<ResourceId> },
    /// Turn on: automatic delivery reaches every Target again and puts the copies back. A
    /// Resource that is gone is refused, as by [`Self::TurnOff`].
    TurnOn { resource_ids: Vec<ResourceId> },
    /// Imports one skill folder through the discovery bundle reader, bound to what the user
    /// reviewed: the bundle digest and an answer for every permission. Allowing any
    /// of them is a trust grant.
    ImportFolder {
        path: String,
        /// The Project the Resource belongs to (a trusted one; never user scope then), or
        /// `None` for user scope. An install answering a command-line request takes the
        /// request's scope.
        project_id: Option<String>,
        reviewed: Box<crate::install_preview::ReviewedInstall>,
    },
    /// Replace yours, on a name clash in the Install sheet: the skill folder at `path` becomes
    /// the newest version of `resource_id`, the Resource that has its name (the preview's
    /// replaceable one), bound to what the user reviewed as [`Self::ImportFolder`] is. Its
    /// earlier versions stay, so Undo puts the one before back. Only the app submits it.
    ReplaceWithFolder {
        path: String,
        resource_id: ResourceId,
        reviewed: Box<crate::install_preview::ReviewedInstall>,
    },
    /// Approves files of one Resource at their reviewed digests, so executables are delivered
    /// executable and capability fields are kept (a trust grant). `request_id` names the
    /// command-line trust request it answers, consumed in the same transaction.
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
    /// Lets automatic delivery reach a Target the user deselected at install again.
    IncludeTarget {
        resource_id: ResourceId,
        target_id: String,
    },
    /// Keep: automatic delivery skips `target_id` for this Resource from now on, as if it was
    /// deselected at install (a taken instruction file the user keeps as it is). A copy there
    /// Kitling delivered and the user edited since becomes theirs: its receipt is forgotten
    /// (the files stay), so it no longer counts as needing attention.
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
    /// Automatic backup-and-sync: saves the differing copy of this Resource at each of `target_ids`
    /// into Version history without moving the head (plan-first fingerprint check), then syncs the
    /// Library's version over it (or moves a beside-plugin copy into the plugin).
    SyncCopies {
        resource_id: ResourceId,
        target_ids: Vec<String>,
    },
    /// Dismisses the one-time automatic-sync notice (D1) so it never shows again.
    DismissAutoSyncNotice,
    /// Installs an upstream snapshot as a new source (a trust grant): every member's canonical
    /// bytes, its baseline capsule, the source and member rows, and the allowed approvals in one
    /// authoring transaction, bound to what the user reviewed.
    InstallFromUpstream {
        kind: domain::upstream::UpstreamSourceKind,
        snapshot: Box<domain::upstream::UpstreamSnapshot>,
        reviewed: Box<crate::upstream::ReviewedUpstream>,
    },
    /// Resolves an upstream update of a whole source (a trust grant): each member's new revision
    /// (`ReceivedFromUpstream`, or `Merged` when both sides contribute), new baseline capsule,
    /// and the new pin in one authoring transaction. Every member carries a `HeadAndBundle`
    /// precondition and a decision for every plan row.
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
    /// Stops one Resource following its upstream source: its member row goes (and the source
    /// with its last member); the Resource and its revisions stay.
    StopUpstreamUpdates { resource_id: ResourceId },
    /// Pauses or resumes the updates of one Resource that follows a source. A paused one keeps
    /// its content when the source updates; the rest of the source updates as usual. Resuming
    /// lets the next update replace its content again, even an earlier version the user went
    /// back to. `LibraryMutation::RestoreRevision` pauses it on its own.
    SetUpstreamUpdates {
        resource_id: ResourceId,
        updates: crate::upstream::FollowUpdates,
    },
    /// Replaces one Resource's content with its source's files at the source's pin (an update it
    /// did not take because the user edited it or paused it), as a new revision; the old
    /// content stays in its history. Its updates resume. Permissions are declined on paths the
    /// user never approved, as an update's are.
    UseSourceVersion { resource_id: ResourceId },
    /// Removes an upstream source in one transaction: every member stops following it, and the
    /// source, its baseline, and its machine-local check row go. The Resources and their
    /// revisions stay.
    RemoveUpstreamSource {
        source_id: domain::identifiers::UpstreamSourceId,
    },
    /// Allows the permissions an agent's change asked for (a trust grant): the `permissions`
    /// request's fields go onto the Resource's current entrypoint as a new revision, approved
    /// for delivery, and the request goes. Don't allow dismisses the request
    /// (`ContextMutation::DismissProposal`).
    AllowRequestedPermissions { request_id: String },
    /// Tags one or several Resources, untags them, or renames or removes a tag everywhere, as
    /// one operation ([`TagChange`]).
    ChangeTags { change: TagChange },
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
    use super::IdempotencyKey;

    #[test]
    fn idempotency_keys_are_bounded_printable_ascii() {
        assert!(IdempotencyKey::new("req-01HZX").is_ok());
        for invalid in [
            String::new(),
            "has space".to_owned(),
            "x".repeat(129),
            "é".to_owned(),
        ] {
            assert!(IdempotencyKey::new(invalid.clone()).is_err(), "{invalid:?}");
        }
    }

    /// Removing a source, stopping a member's updates, and pausing or skipping are decisions
    /// only the app submits; a check result and a notification are recorded for any caller.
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
