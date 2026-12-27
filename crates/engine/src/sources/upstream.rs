//! Upstream sources: the reviewed install and update a source's commands carry, the reads that
//! show a source, and what accepting a `source` proposal yields.
//!
//! Commands take an [`UpstreamSnapshot`] as input, so the engine has no git port. Installing and
//! resolving are trust grants: both carry what the user reviewed ([`ReviewedUpstream`]), bound
//! to the snapshot's commit and digest and to each member's install preview, and storage refuses
//! any mismatch. An upstream change is applied only when the user resolves it; nothing adopts it
//! on its own.

use domain::{
    content_proposal::{ContentProposal, ProposedChange},
    identifiers::{BundleDigest, ResourceId, ResourceSlug, UpstreamSourceId},
    lineage::Precondition,
    three_way::{FileDecision, ThreeWayPlan},
    upstream::{
        CommitId, UpstreamPath, UpstreamPin, UpstreamSnapshot, UpstreamSource, UpstreamSourceKind,
    },
};

use crate::install_preview::{
    InstallDecision, InstallPreview, InstallRefusal, InstallReviewError, ReviewedInstall,
};
use crate::operation::Actor;
use crate::source_review::ReviewSides;

pub const MAX_UPSTREAM_SOURCE_PAGE: usize = 100;

/// What one member's review answered.
///
/// It names the member folder, the install review of its incoming files (bundle digest, an
/// answer for every permission, deselected Targets), and what to do when its name is taken.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewedMember {
    pub upstream_path: Option<UpstreamPath>,
    pub review: ReviewedInstall,
    pub choice: MemberChoice,
}

/// What a new source's install does with one member.
///
/// A member whose name a Library Resource of its kind already has installs under a longer name,
/// is linked, replaces that Resource, or is skipped. The Resource that has the name keeps it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum MemberChoice {
    #[default]
    Install,
    /// Keep both: a taken name's member installs under this one.
    InstallAs(ResourceSlug),
    Link(ResourceId),
    Replace(ResourceId),
    Skip,
}

impl MemberChoice {
    /// What a one-click install does with a member nobody was asked about: a free name
    /// installs, and a taken one whose Resource holds the same content everywhere
    /// ([`InstallPreview::same_files`]) is taken over: it links when it may follow the source
    /// as it is, and is replaced otherwise (its harness copies leave, and delivery brings the
    /// same content back), which loses nothing. Any other taken name takes the longer one
    /// ([`InstallPreview::keep_both_slug`]); when that is taken too, only the person can name it,
    /// so the member is skipped.
    #[must_use]
    pub fn automatic(preview: &InstallPreview) -> Self {
        if !preview.name_taken {
            return Self::Install;
        }
        if !preview.same_files {
            return keep_both(preview).map_or(Self::Skip, Self::InstallAs);
        }
        match (&preview.linkable, preview.replaceable_id()) {
            (Some(resource_id), _) => Self::Link(resource_id.clone()),
            (None, Some(resource_id)) => Self::Replace(resource_id.clone()),
            (None, None) => Self::Skip,
        }
    }
}

fn keep_both(preview: &InstallPreview) -> Option<ResourceSlug> {
    ResourceSlug::try_new(preview.keep_both_slug.clone()?).ok()
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InstallOrigin {
    #[default]
    Reviewed,
    /// Kitling brought in a plugin a harness has installed, on its own (auto-adoption) and with
    /// the safe defaults: its marketplace is not followed, so it never asks about new plugins.
    HarnessPlugin,
}

/// What the user reviewed for an upstream install or update.
///
/// It names the source (kind with its URL, path, and reference), the pin an update was read
/// against, the commit and upstream digest the preview was read at (never a moving reference),
/// and one review per member.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewedUpstream {
    pub kind: UpstreamSourceKind,
    pub base_pin: Option<UpstreamPin>,
    pub commit: CommitId,
    pub upstream_digest: BundleDigest,
    pub members: Vec<ReviewedMember>,
    pub request_id: Option<String>,
    /// The Project a new source installs into: its new Resources belong to that Project only,
    /// never to user scope. `None` installs for every project (an update keeps membership).
    pub project_id: Option<String>,
    pub origin: InstallOrigin,
}

impl ReviewedUpstream {
    pub fn check_snapshot(&self, snapshot: &UpstreamSnapshot) -> Result<(), InstallReviewError> {
        if snapshot.verify().is_err()
            || snapshot.commit != self.commit
            || snapshot.upstream_digest != self.upstream_digest
        {
            return Err(InstallReviewError::SourceChanged);
        }
        Ok(())
    }

    pub fn check_source(
        &self,
        kind: &UpstreamSourceKind,
        base_pin: Option<&UpstreamPin>,
    ) -> Result<(), InstallReviewError> {
        if &self.kind != kind || self.base_pin.as_ref() != base_pin {
            return Err(InstallReviewError::SourceChanged);
        }
        Ok(())
    }

    pub fn check_members(
        &self,
        previews: &[UpstreamMemberPreview],
    ) -> Result<(), InstallReviewError> {
        if self.members.len() != previews.len() {
            return Err(InstallReviewError::SourceChanged);
        }
        let mut installed = 0;
        for preview in previews {
            let review = self
                .members
                .iter()
                .find(|member| member.upstream_path == preview.upstream_path)
                .ok_or(InstallReviewError::SourceChanged)?;
            if review.choice == MemberChoice::Skip {
                if self.base_pin.is_some() {
                    return Err(InstallReviewError::SourceChanged);
                }
                continue;
            }
            installed += 1;
            let preview = preview
                .preview
                .as_ref()
                .map_err(|_| InstallReviewError::SourceChanged)?;
            review.review.check(preview)?;
            // An update keeps its members: only a new source's install chooses.
            match (&review.choice, self.base_pin.is_some()) {
                (MemberChoice::Install, false) if preview.name_taken => {
                    return Err(InstallReviewError::NameTaken(preview.name.clone()));
                }
                (MemberChoice::Install, _) => {}
                // The Library checks that the name is free when it writes.
                (MemberChoice::InstallAs(_), false) if preview.name_taken => {}
                (MemberChoice::Link(resource_id), false)
                    if preview.linkable.as_ref() == Some(resource_id) => {}
                (MemberChoice::Replace(resource_id), false)
                    if preview.replaceable_id() == Some(resource_id) => {}
                _ => return Err(InstallReviewError::UnknownChoice(preview.name.clone())),
            }
        }
        if installed == 0 {
            return Err(InstallReviewError::NothingChosen);
        }
        Ok(())
    }

    #[must_use]
    pub fn member(&self, path: Option<&UpstreamPath>) -> Option<&ReviewedMember> {
        self.members
            .iter()
            .find(|member| member.upstream_path.as_ref() == path)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamMemberPreview {
    pub upstream_path: Option<UpstreamPath>,
    pub preview: Result<InstallPreview, InstallRefusal>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamInstallPreview {
    pub kind: UpstreamSourceKind,
    pub pin: UpstreamPin,
    pub members: Vec<UpstreamMemberPreview>,
    /// Member folders the Library published itself ("Yours"): never in `members`, so never
    /// installed again; each links to the Resource that published it.
    pub yours: Vec<YourMember>,
}

/// A member folder of a source that the Library published (`crate::publication`): the author's
/// own skill, shown as "Yours" and linked to its Resource instead of installed again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct YourMember {
    pub upstream_path: Option<UpstreamPath>,
    pub resource_id: ResourceId,
}

/// How resolving an update would change one member.
///
/// It holds the three-way plan over its baseline, the Library copy, and the incoming files, the
/// precondition a resolve carries, and the install preview of the incoming files (their scripts
/// and permissions).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamMemberUpdate {
    pub resource_id: ResourceId,
    pub upstream_path: Option<UpstreamPath>,
    pub precondition: Precondition,
    pub plan: ThreeWayPlan,
    /// The Library copy differs from the baseline (derived from `plan`, never stored).
    pub locally_modified: bool,
    pub copy: MemberCopy,
    pub incoming: Result<InstallPreview, InstallRefusal>,
    /// What the Library copy and the incoming files hold that a reviewer must look at, read from
    /// both sides' files; empty when the incoming files cannot be read.
    pub sides: ReviewSides,
    /// Paths whose permissions the person approved for this Resource, at any digest. A changed
    /// permission on one of them waits in Approvals; on any other path it is declined when the
    /// update resolves, so it does not wait.
    pub approved_permissions: Vec<String>,
}

impl UpstreamMemberUpdate {
    /// Whether the update changes this member: its incoming files cannot be read, or a plan row
    /// changed upstream.
    #[must_use]
    pub fn changes(&self) -> bool {
        self.incoming.is_err()
            || self
                .plan
                .changes
                .iter()
                .any(domain::three_way::ThreeWayChange::changed_upstream)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PauseReason {
    WentBack,
    Chosen,
    Checking,
    Regressed,
    /// The incoming version's check couldn't finish (its trials timed out or stopped); a trial
    /// that never finishes counts as failed, so it waits for the user.
    Unfinished,
    /// The incoming version's check moved a measure down without a certain answer ("too close
    /// to call"): updates stay safe, so it waits for the user.
    TooClose,
}

impl PauseReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WentBack => "went_back",
            Self::Chosen => "chosen",
            Self::Checking => "checking",
            Self::Regressed => "regressed",
            Self::Unfinished => "unfinished",
            Self::TooClose => "too_close",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "went_back" => Some(Self::WentBack),
            "chosen" => Some(Self::Chosen),
            "checking" => Some(Self::Checking),
            "regressed" => Some(Self::Regressed),
            "unfinished" => Some(Self::Unfinished),
            "too_close" => Some(Self::TooClose),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FollowUpdates {
    Following,
    Paused,
    HeldForCheck,
    /// The before-update check is off: a hold it caused ends, and the person's own pause stays.
    CheckRemoved,
    Regressed,
    Unfinished,
    TooClose,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemberCopy {
    Source,
    Edited,
    Resumed,
    Paused(PauseReason),
}

impl MemberCopy {
    /// Whether an update keeps this copy instead of replacing it.
    #[must_use]
    pub const fn keeps_copy(self) -> bool {
        matches!(self, Self::Edited | Self::Paused(_))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitingBecause {
    Paused(PauseReason),
    Edited,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FollowState {
    Following,
    Paused(PauseReason),
    UpdateWaiting(WaitingBecause),
}

impl FollowState {
    #[must_use]
    pub const fn paused(self) -> Option<PauseReason> {
        match self {
            Self::Paused(reason) | Self::UpdateWaiting(WaitingBecause::Paused(reason)) => {
                Some(reason)
            }
            Self::Following | Self::UpdateWaiting(WaitingBecause::Edited) => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamUpdatePlan {
    pub source_id: UpstreamSourceId,
    pub pin: UpstreamPin,
    pub incoming: UpstreamPin,
    pub members: Vec<UpstreamMemberUpdate>,
    /// Members the incoming snapshot holds that the source does not follow and this machine
    /// has never answered, with their install previews: a skill added to a followed repository
    /// or bundle plugin since it was installed ("1 new skill in team-plugins"). Resolving the
    /// update never installs them: Add does (`LibraryMutation::AddUpstreamMembers`), and Skip
    /// remembers them (`UpdateCheckWrite::SkipNewMembers`). A member installed, skipped, added,
    /// deleted, or no longer followed is known, and the Library's own published skills are
    /// "Yours" ([`YourMember`]), so none of them is listed.
    pub new_members: Vec<UpstreamMemberPreview>,
}

/// One member's resolve: its precondition (`HeadAndBundle`) and the user's answers.
///
/// A row the user did not answer takes its default side (the side that changed it). A row
/// changed on both sides, and a flagged row (a new or changed script or mode, a new capability
/// field, a changed description, newly flagged content), has none: resolving refuses it
/// unanswered (`engine::source_review::member_decisions`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamMemberResolution {
    pub resource_id: ResourceId,
    pub precondition: Precondition,
    pub answers: Vec<FileDecision>,
}

pub const UPDATE_CHECK_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;

/// Whether what happened daily, last at `at_ms`, is due again at `now_ms`. A time still to come
/// was written while the clock was ahead, and says nothing about when it happened.
#[must_use]
pub const fn due_again(at_ms: i64, now_ms: i64) -> bool {
    at_ms > now_ms || now_ms.saturating_sub(at_ms) >= UPDATE_CHECK_INTERVAL_MS
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdateCheckErrorKind {
    FolderMissing,
    Offline,
    Unavailable,
    Moved,
}

impl UpdateCheckErrorKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FolderMissing => "folder_missing",
            Self::Offline => "offline",
            Self::Unavailable => "unavailable",
            Self::Moved => "moved",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "folder_missing" => Some(Self::FolderMissing),
            "offline" => Some(Self::Offline),
            "unavailable" => Some(Self::Unavailable),
            "moved" => Some(Self::Moved),
            _ => None,
        }
    }
}

/// Why one update check failed: its kind and a typed, sanitised message (never raw stderr).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateCheckFailure {
    pub kind: UpdateCheckErrorKind,
    pub message: String,
}

/// The last update check of a source: machine-local, never authority, export, or sync.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamCheck {
    /// When a check last reached the source (or failed for another reason than being
    /// offline). An offline check keeps the time of the last check that reached the source,
    /// so "Checked 2h ago" names the age of what is shown; `0` when none ever did.
    pub checked_at_ms: i64,
    pub last_error: Option<String>,
    pub error_kind: Option<UpdateCheckErrorKind>,
    pub available: Option<UpstreamPin>,
    /// The members whose files `available` changes, among those still following the source. A
    /// member that stops following leaves this list; when it empties, only new members are
    /// offered.
    pub changed_members: Vec<ResourceId>,
    pub new_members: Vec<Option<UpstreamPath>>,
    pub notified_at_ms: Option<i64>,
    /// The user paused updates from this source on this machine: it is never checked
    /// automatically, and a check of every source skips it.
    pub paused: bool,
}

impl UpstreamCheck {
    #[must_use]
    pub fn offered_update(&self, pin: &UpstreamPin) -> Option<&UpstreamPin> {
        self.offered_changes(pin).or_else(|| {
            self.available
                .as_ref()
                .filter(|_| !self.new_members.is_empty())
        })
    }

    /// The update this check offers that changes members' files: a found pin with another
    /// digest, changing a member that still follows the source. Only this is applied for the
    /// user; new members wait for Add or Skip.
    #[must_use]
    pub fn offered_changes(&self, pin: &UpstreamPin) -> Option<&UpstreamPin> {
        self.available.as_ref().filter(|available| {
            available.upstream_digest != pin.upstream_digest && !self.changed_members.is_empty()
        })
    }

    #[must_use]
    pub const fn unavailable(&self) -> bool {
        matches!(
            self.error_kind,
            Some(
                UpdateCheckErrorKind::Unavailable
                    | UpdateCheckErrorKind::FolderMissing
                    | UpdateCheckErrorKind::Moved
            )
        )
    }

    #[must_use]
    pub fn moved_to(&self) -> Option<&str> {
        matches!(self.error_kind, Some(UpdateCheckErrorKind::Moved))
            .then_some(self.last_error.as_deref())
            .flatten()
    }

    /// Whether the source is due for an automatic check at `now_ms`: at most daily, except
    /// that a check which could not reach the source (offline, busy, timed out) says nothing
    /// about it, so the next automatic pass tries again.
    #[must_use]
    pub const fn due(&self, now_ms: i64) -> bool {
        matches!(self.error_kind, Some(UpdateCheckErrorKind::Offline))
            || due_again(self.checked_at_ms, now_ms)
    }

    #[must_use]
    pub fn may_notify(&self, now_ms: i64) -> bool {
        self.notified_at_ms.is_none_or(|at| due_again(at, now_ms))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FoundUpdate {
    pub pin: UpstreamPin,
    pub changed_members: Vec<ResourceId>,
    /// Member folders the snapshot holds that the source does not follow and this machine has
    /// never answered (`UpstreamUpdatePlan::new_members`).
    pub new_members: Vec<Option<UpstreamPath>>,
}

#[expect(
    clippy::large_enum_variant,
    reason = "one write at a time, moved once; boxing buys nothing"
)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateCheckWrite {
    Checked {
        checked_at_ms: i64,
        base_pin: UpstreamPin,
        kind: UpstreamSourceKind,
        outcome: Result<Option<FoundUpdate>, UpdateCheckFailure>,
    },
    Notified {
        at_ms: i64,
    },
    Paused {
        paused: bool,
    },
    /// The user skipped the new members at `paths`: they are never offered again on this
    /// machine.
    SkipNewMembers {
        paths: Vec<Option<UpstreamPath>>,
    },
    /// The member folders at `paths` were already at the pin of a source that arrived with no
    /// answered folder (imported from a Library file): they are never offered as new.
    FoldersAtPin {
        paths: Vec<Option<UpstreamPath>>,
    },
}

impl UpdateCheckWrite {
    /// Whether this write is the user's own decision (pausing or resuming a source), which the
    /// engine accepts only from the app. A check's result and a notification are recorded for
    /// every caller.
    #[must_use]
    pub const fn is_users_decision(&self) -> bool {
        matches!(self, Self::Paused { .. } | Self::SkipNewMembers { .. })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamMemberStatus {
    pub resource_id: ResourceId,
    /// Display name. Untrusted text.
    pub name: String,
    /// What it says it does; empty when it says nothing or cannot be read. Untrusted text.
    pub description: String,
    /// What it is (skill, agent, ...); `None` when its Resource cannot be read.
    pub kind: Option<domain::resource::ResourceKind>,
    pub upstream_path: Option<UpstreamPath>,
    /// Whether the Library copy differs from the baseline at the pin; `None` when the baseline
    /// cannot be read (fails closed: nothing resolves until it is rebuilt).
    pub locally_modified: Option<bool>,
    pub updates: FollowState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamSourceStatus {
    pub source: UpstreamSource,
    /// Host and owner/repository: the source's identity, never a self-declared name.
    pub identity: String,
    pub members: Vec<UpstreamMemberStatus>,
    pub last_check: Option<UpstreamCheck>,
}

impl UpstreamSourceStatus {
    #[must_use]
    pub fn offered_update(&self) -> Option<&UpstreamPin> {
        self.last_check
            .as_ref()
            .and_then(|check| check.offered_update(&self.source.pin))
    }

    #[must_use]
    pub fn offered_changes(&self) -> Option<&UpstreamPin> {
        self.last_check
            .as_ref()
            .and_then(|check| check.offered_changes(&self.source.pin))
    }

    #[must_use]
    pub fn new_members(&self) -> &[Option<UpstreamPath>] {
        self.last_check
            .as_ref()
            .filter(|check| check.available.is_some())
            .map_or(&[], |check| check.new_members.as_slice())
    }

    #[must_use]
    pub fn paused(&self) -> bool {
        self.last_check.as_ref().is_some_and(|check| check.paused)
    }

    #[must_use]
    pub fn offers_update_to(&self, resource_id: &ResourceId) -> bool {
        self.offered_update().is_some()
            && self
                .last_check
                .as_ref()
                .is_some_and(|check| check.changed_members.contains(resource_id))
    }

    #[must_use]
    pub fn updates_of(&self, resource_id: &ResourceId) -> Option<FollowState> {
        self.members
            .iter()
            .find(|member| member.resource_id == *resource_id)
            .map(|member| member.updates)
    }
}

/// One Skill of the Library by name, whatever it came from.
///
/// A source, a harness folder, or written here: Discover matches its entries against these, so
/// a skill the Library already has shows as in the Library rather than as something to install.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibrarySkill {
    pub resource_id: ResourceId,
    /// Display name. Untrusted text.
    pub name: String,
    pub slug: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpstreamQuery {
    Sources {
        limit: usize,
        offset: usize,
    },
    Source {
        source_id: UpstreamSourceId,
    },
    PreviewInstall {
        kind: UpstreamSourceKind,
        snapshot: Box<UpstreamSnapshot>,
        project_id: Option<String>,
    },
    PlanUpdate {
        source_id: UpstreamSourceId,
        kind: UpstreamSourceKind,
        snapshot: Box<UpstreamSnapshot>,
    },
    Projects,
    ProjectTargets {
        project_id: String,
        resource_ids: Vec<ResourceId>,
    },
    /// What Kitling did with the plugins the harnesses load at user scope, as last observed:
    /// how many each harness's Library follows, which it can't follow and why, and which only
    /// an update check brings in. `automatic_checks` says whether Harness checks are on (so
    /// such a check runs on its own). Reads no harness file. Only the app asks.
    HarnessPlugins {
        automatic_checks: bool,
    },
    HarnessPluginCopies,
    FollowedMarketplaces,
    Publications,
    KnownMembers {
        source_id: UpstreamSourceId,
    },
    LibrarySkills,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "one answer at a time, moved once; boxing buys nothing"
)]
pub enum UpstreamAnswer {
    Sources(Vec<UpstreamSourceStatus>),
    Source(UpstreamSourceStatus),
    PreviewInstall(UpstreamInstallPreview),
    PlanUpdate(UpstreamUpdatePlan),
    Projects(Vec<domain::library::Project>),
    ProjectTargets(Vec<crate::install_preview::PreviewTarget>),
    HarnessPlugins(crate::plugin_provision::HarnessPluginsReport),
    HarnessPluginCopies(Vec<(UpstreamSourceId, crate::plugin_provision::AdoptionCandidate)>),
    FollowedMarketplaces(Vec<crate::marketplace_follow::FollowedMarketplace>),
    Publications(Vec<crate::publication::Publication>),
    KnownMembers(std::collections::BTreeSet<Option<UpstreamPath>>),
    LibrarySkills(Vec<LibrarySkill>),
}

impl UpstreamAnswer {
    #[must_use]
    pub fn answers(&self, query: &UpstreamQuery) -> bool {
        match (self, query) {
            (Self::Sources(sources), UpstreamQuery::Sources { limit, .. }) => {
                sources.len() <= *limit
            }
            (Self::Source(status), UpstreamQuery::Source { source_id }) => {
                &status.source.id == source_id
            }
            (Self::PreviewInstall(_), UpstreamQuery::PreviewInstall { .. })
            | (Self::Projects(_), UpstreamQuery::Projects)
            | (Self::ProjectTargets(_), UpstreamQuery::ProjectTargets { .. })
            | (Self::HarnessPlugins(_), UpstreamQuery::HarnessPlugins { .. })
            | (Self::HarnessPluginCopies(_), UpstreamQuery::HarnessPluginCopies)
            | (Self::FollowedMarketplaces(_), UpstreamQuery::FollowedMarketplaces)
            | (Self::Publications(_), UpstreamQuery::Publications)
            | (Self::KnownMembers(_), UpstreamQuery::KnownMembers { .. })
            | (Self::LibrarySkills(_), UpstreamQuery::LibrarySkills) => true,
            (Self::PlanUpdate(plan), UpstreamQuery::PlanUpdate { source_id, .. }) => {
                &plan.source_id == source_id
            }
            _ => false,
        }
    }
}

#[must_use]
pub fn resolutions(
    plan: &UpstreamUpdatePlan,
    answers: &[(ResourceId, FileDecision)],
) -> Vec<UpstreamMemberResolution> {
    plan.members
        .iter()
        .map(|member| UpstreamMemberResolution {
            resource_id: member.resource_id.clone(),
            precondition: member.precondition.clone(),
            answers: answers
                .iter()
                .filter(|(resource_id, _)| *resource_id == member.resource_id)
                .map(|(_, answer)| answer.clone())
                .collect(),
        })
        .collect()
}

/// The reviews an update carries: every incoming permission answered "Don't allow",
/// so taking an update never grants trust (approvals are given in the approval review).
///
/// Storage records a decline only on a path the person never approved: a changed permission on
/// a path they approved is left unanswered, so it waits in Approvals.
pub fn declined_reviews(plan: &UpstreamUpdatePlan) -> Result<Vec<ReviewedMember>, InstallRefusal> {
    plan.members
        .iter()
        .map(|member| {
            let incoming = member.incoming.as_ref().map_err(Clone::clone)?;
            Ok(ReviewedMember {
                upstream_path: member.upstream_path.clone(),
                review: ReviewedInstall {
                    bundle_digest: Some(incoming.bundle_digest.clone()),
                    allowed: Vec::new(),
                    declined: incoming
                        .decisions
                        .iter()
                        .flat_map(InstallDecision::approvals)
                        .collect(),
                    excluded_target_ids: Vec::new(),
                    request_id: None,
                    project_id: incoming.project_id.clone(),
                },
                choice: MemberChoice::Install,
            })
        })
        .collect()
}

/// The reviews of Add for the new members of `plan` at `paths`.
///
/// They are answered as Kitling installs for the user: every permission "Don't allow", so
/// adding never grants trust (approvals are given in the approval review).
pub fn added_member_reviews(
    plan: &UpstreamUpdatePlan,
    paths: &[Option<UpstreamPath>],
) -> Result<Vec<ReviewedMember>, InstallRefusal> {
    paths
        .iter()
        .map(|path| {
            let member = plan
                .new_members
                .iter()
                .find(|member| &member.upstream_path == path)
                .ok_or(InstallRefusal::NothingToInstall)?;
            let incoming = member.preview.as_ref().map_err(Clone::clone)?;
            Ok(ReviewedMember {
                upstream_path: path.clone(),
                review: ReviewedInstall {
                    bundle_digest: Some(incoming.bundle_digest.clone()),
                    allowed: Vec::new(),
                    declined: incoming
                        .decisions
                        .iter()
                        .flat_map(InstallDecision::approvals)
                        .collect(),
                    excluded_target_ids: Vec::new(),
                    request_id: None,
                    project_id: incoming.project_id.clone(),
                },
                choice: MemberChoice::Install,
            })
        })
        .collect()
}

/// The sources an automatic check is due for at `now_ms`: never checked, or not for a day. A
/// paused source is never due.
#[must_use]
pub fn due_sources(statuses: &[UpstreamSourceStatus], now_ms: i64) -> Vec<&UpstreamSourceStatus> {
    statuses
        .iter()
        .filter(|status| !status.paused())
        .filter(|status| {
            status
                .last_check
                .as_ref()
                .is_none_or(|check| check.due(now_ms))
        })
        .collect()
}

#[must_use]
pub fn sources_to_check<'a>(
    statuses: &'a [UpstreamSourceStatus],
    only: Option<&UpstreamSourceId>,
) -> Vec<&'a UpstreamSourceStatus> {
    statuses
        .iter()
        .filter(|status| only.map_or_else(|| !status.paused(), |only| &status.source.id == only))
        .collect()
}

/// The sources whose offered update the user may be told about at `now_ms`: at most one
/// notification per source per day, and never for a paused source.
#[must_use]
pub fn sources_to_notify(
    statuses: &[UpstreamSourceStatus],
    now_ms: i64,
) -> Vec<&UpstreamSourceStatus> {
    statuses
        .iter()
        .filter(|status| !status.paused() && status.offered_update().is_some())
        .filter(|status| {
            status
                .last_check
                .as_ref()
                .is_some_and(|check| check.may_notify(now_ms))
        })
        .collect()
}

/// What the app opens when the user accepts a `source` proposal: a preview to fetch and show.
/// Never an install: installing needs its own review and trust grant.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamPreviewRequest {
    pub kind: UpstreamSourceKind,
    /// The proposal, consumed only when an install carrying it commits.
    pub request_id: String,
    pub proposed_by: String,
}

/// Why a `source` proposal cannot be accepted.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AcceptSourceError {
    #[error("only the user can accept a source, in Kitling")]
    NotTheUser,
    #[error("the proposal is not a source")]
    NotASource,
}

pub fn accept_source_proposal(
    proposal: &ContentProposal,
    actor: &Actor,
) -> Result<UpstreamPreviewRequest, AcceptSourceError> {
    if actor != &Actor::app() {
        return Err(AcceptSourceError::NotTheUser);
    }
    let ProposedChange::Source(source) = &proposal.change else {
        return Err(AcceptSourceError::NotASource);
    };
    Ok(UpstreamPreviewRequest {
        kind: source.kind(),
        request_id: proposal.id.clone(),
        proposed_by: proposal.actor.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::upstream::{ProposedSource, UpstreamFile};

    fn proposal(change: ProposedChange) -> ContentProposal {
        ContentProposal {
            id: "proposal-1".into(),
            target_id: None,
            base_etag: None,
            title: "github.com/acme/skills".into(),
            actor: "agent:claude-code".into(),
            change,
            created_at: "2026-10-10T00:00:00Z".into(),
            updated_at: "2026-10-10T00:00:00Z".into(),
        }
    }

    fn check(error_kind: Option<UpdateCheckErrorKind>) -> UpstreamCheck {
        UpstreamCheck {
            checked_at_ms: 1_000,
            last_error: error_kind.map(|_| "failed".to_owned()),
            error_kind,
            available: None,
            changed_members: Vec::new(),
            new_members: Vec::new(),
            notified_at_ms: None,
            paused: false,
        }
    }

    #[test]
    fn new_members_offer_an_update_that_is_never_applied_for_the_user()
    -> Result<(), Box<dyn std::error::Error>> {
        let pin = |commit: char, digest: char| -> Result<UpstreamPin, Box<dyn std::error::Error>> {
            Ok(UpstreamPin {
                commit: CommitId::parse(&commit.to_string().repeat(40))?,
                upstream_digest: BundleDigest::try_new(format!(
                    "sha256:{}",
                    digest.to_string().repeat(64)
                ))?,
            })
        };
        let (current, newer) = (pin('a', '1')?, pin('b', '2')?);
        let new = vec![Some(UpstreamPath::parse("skills/added")?)];
        let cases = [
            ("nothing found", None, vec![], vec![], None, None),
            (
                "only new members, newer pin",
                Some(&newer),
                vec![],
                new.clone(),
                Some(&newer),
                None,
            ),
            (
                "only new members, same pin",
                Some(&current),
                vec![],
                new.clone(),
                Some(&current),
                None,
            ),
            (
                "changed files and new members",
                Some(&newer),
                vec![ResourceId::try_new("member")?],
                new,
                Some(&newer),
                Some(&newer),
            ),
            (
                "same pin, nothing new",
                Some(&current),
                vec![],
                vec![],
                None,
                None,
            ),
        ];
        for (case, available, changed_members, new_members, offered, changes) in cases {
            let found = UpstreamCheck {
                available: available.cloned(),
                changed_members,
                new_members,
                ..check(None)
            };
            assert_eq!(found.offered_update(&current), offered, "{case}: offered");
            assert_eq!(found.offered_changes(&current), changes, "{case}: applied");
        }
        Ok(())
    }

    fn status(id: &str, paused: bool) -> Result<UpstreamSourceStatus, Box<dyn std::error::Error>> {
        let kind =
            ProposedSource::parse(&format!("https://github.com/acme/{id}"), None, None)?.kind();
        Ok(UpstreamSourceStatus {
            identity: kind.identity(),
            source: domain::upstream::UpstreamSource {
                id: UpstreamSourceId::try_new(id)?,
                kind,
                pin: UpstreamPin {
                    commit: CommitId::parse(&"a".repeat(40))?,
                    upstream_digest: BundleDigest::try_new(format!("sha256:{}", "0".repeat(64)))?,
                },
                members: Vec::new(),
            },
            members: Vec::new(),
            last_check: paused.then(|| UpstreamCheck {
                checked_at_ms: 0,
                paused: true,
                ..check(None)
            }),
        })
    }

    #[test]
    fn a_paused_source_is_checked_only_when_asked_for_by_name()
    -> Result<(), Box<dyn std::error::Error>> {
        let statuses = vec![status("running", false)?, status("paused", true)?];
        let ids = |picked: Vec<&UpstreamSourceStatus>| {
            picked
                .iter()
                .map(|status| status.source.id.to_string())
                .collect::<Vec<_>>()
        };
        assert!(statuses[1].paused());
        assert_eq!(ids(due_sources(&statuses, 0)), ["running"]);
        assert_eq!(ids(sources_to_check(&statuses, None)), ["running"]);
        let paused = UpstreamSourceId::try_new("paused")?;
        assert_eq!(ids(sources_to_check(&statuses, Some(&paused))), ["paused"]);
        Ok(())
    }

    #[test]
    fn a_paused_source_is_never_notified_about() -> Result<(), Box<dyn std::error::Error>> {
        let with_update = |paused: bool| -> Result<_, Box<dyn std::error::Error>> {
            let mut status = status("acme", false)?;
            status.last_check = Some(UpstreamCheck {
                available: Some(UpstreamPin {
                    commit: CommitId::parse(&"b".repeat(40))?,
                    upstream_digest: BundleDigest::try_new(format!("sha256:{}", "1".repeat(64)))?,
                }),
                changed_members: vec![ResourceId::try_new("member")?],
                paused,
                ..check(None)
            });
            Ok(status)
        };
        let running = [with_update(false)?];
        assert_eq!(sources_to_notify(&running, 0).len(), 1, "positive control");
        let paused = [with_update(true)?];
        assert!(paused[0].offered_update().is_some());
        assert!(sources_to_notify(&paused, 0).is_empty());
        Ok(())
    }

    #[test]
    fn a_check_recorded_while_the_clock_was_ahead_is_due_at_once() {
        let ahead = UpstreamCheck {
            checked_at_ms: 10 * UPDATE_CHECK_INTERVAL_MS,
            notified_at_ms: Some(10 * UPDATE_CHECK_INTERVAL_MS),
            ..check(None)
        };
        assert!(ahead.due(UPDATE_CHECK_INTERVAL_MS));
        assert!(ahead.may_notify(UPDATE_CHECK_INTERVAL_MS));
        for (elapsed, due) in [
            (0, false),
            (UPDATE_CHECK_INTERVAL_MS - 1, false),
            (UPDATE_CHECK_INTERVAL_MS, true),
        ] {
            assert_eq!(due_again(5, 5 + elapsed), due, "{elapsed} ms later");
        }
    }

    #[test]
    fn an_offline_check_does_not_push_the_next_check_back_a_day() {
        let hour = 60 * 60 * 1000;
        assert!(check(Some(UpdateCheckErrorKind::Offline)).due(1_000 + hour));
        for held in [
            None,
            Some(UpdateCheckErrorKind::Unavailable),
            Some(UpdateCheckErrorKind::FolderMissing),
            Some(UpdateCheckErrorKind::Moved),
        ] {
            assert!(!check(held).due(1_000 + hour), "{held:?}");
            assert!(
                check(held).due(1_000 + UPDATE_CHECK_INTERVAL_MS),
                "{held:?}"
            );
        }
    }

    #[test]
    fn a_moved_plugin_is_unavailable_and_names_where_it_went() {
        let mut moved = check(Some(UpdateCheckErrorKind::Moved));
        moved.last_error = Some("gitlab.example.com/tools/release".into());
        assert!(moved.unavailable());
        assert_eq!(moved.moved_to(), Some("gitlab.example.com/tools/release"));
        assert_eq!(
            UpdateCheckErrorKind::parse(UpdateCheckErrorKind::Moved.as_str()),
            Some(UpdateCheckErrorKind::Moved)
        );
        let mut unavailable = check(Some(UpdateCheckErrorKind::Unavailable));
        unavailable.last_error = Some("gitlab.example.com/tools/release".into());
        assert_eq!(unavailable.moved_to(), None);
    }

    #[test]
    fn accepting_a_source_proposal_yields_a_preview_request_for_the_app_only()
    -> Result<(), Box<dyn std::error::Error>> {
        let source = ProposedSource::parse("https://github.com/acme/skills", Some("main"), None)?;
        let proposal = proposal(ProposedChange::Source(source.clone()));
        let request = accept_source_proposal(&proposal, &Actor::app())?;
        assert_eq!(request.kind, source.kind());
        assert_eq!(request.request_id, "proposal-1");
        assert_eq!(request.proposed_by, "agent:claude-code");
        for actor in [Actor::cli("terminal")?, Actor::agent("claude-code")?] {
            assert_eq!(
                accept_source_proposal(&proposal, &actor),
                Err(AcceptSourceError::NotTheUser)
            );
        }
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one collision, each choice and its binding in turn"
    )]
    fn a_name_collision_asks_to_link_replace_or_skip() -> Result<(), Box<dyn std::error::Error>> {
        let digest = BundleDigest::try_new(format!("sha256:{}", "c".repeat(64)))?;
        let folder = UpstreamPath::parse("skills/notes")?;
        let linked = ResourceId::try_new("resource-1")?;
        let preview = |name_taken: bool| UpstreamMemberPreview {
            upstream_path: Some(folder.clone()),
            preview: Ok(InstallPreview {
                address: "github.com/acme/plugins".into(),
                commit: None,
                kind: domain::resource::ResourceKind::Skill,
                name: "release-notes".into(),
                description: String::new(),
                name_taken,
                linkable: name_taken.then(|| linked.clone()),
                replaceable: name_taken.then(|| Ok(linked.clone())),
                same_files: false,
                keep_both_slug: None,
                bundle_digest: digest.clone(),
                files: Vec::new(),
                skipped: Vec::new(),
                targets: Vec::new(),
                project_name: None,
                project_id: None,
                flags: Vec::new(),
                decisions: Vec::new(),
                licence: None,
            }),
        };
        let reviewed = |choice: MemberChoice,
                        base_pin: Option<UpstreamPin>|
         -> Result<ReviewedUpstream, Box<dyn std::error::Error>> {
            Ok(ReviewedUpstream {
                kind: ProposedSource::parse("https://github.com/acme/plugins", None, None)?.kind(),
                base_pin,
                commit: CommitId::parse(&"a".repeat(40))?,
                upstream_digest: digest.clone(),
                members: vec![ReviewedMember {
                    upstream_path: Some(UpstreamPath::parse("skills/notes")?),
                    review: ReviewedInstall {
                        bundle_digest: Some(digest.clone()),
                        ..ReviewedInstall::default()
                    },
                    choice,
                }],
                request_id: None,
                project_id: None,
                origin: InstallOrigin::Reviewed,
            })
        };
        let taken = [preview(true)];
        assert_eq!(
            reviewed(MemberChoice::Install, None)?.check_members(&taken),
            Err(InstallReviewError::NameTaken("release-notes".into()))
        );
        assert_eq!(
            reviewed(MemberChoice::Link(ResourceId::try_new("resource-1")?), None)?
                .check_members(&taken),
            Ok(())
        );
        assert!(
            matches!(
                reviewed(MemberChoice::Link(ResourceId::try_new("resource-2")?), None)?
                    .check_members(&taken),
                Err(InstallReviewError::UnknownChoice(_))
            ),
            "a link names only the Resource that has the name"
        );
        assert_eq!(
            reviewed(MemberChoice::Replace(linked.clone()), None)?.check_members(&taken),
            Ok(()),
            "Replace names the Resource the preview offered"
        );
        assert!(
            matches!(
                reviewed(
                    MemberChoice::Replace(ResourceId::try_new("resource-2")?),
                    None
                )?
                .check_members(&taken),
                Err(InstallReviewError::UnknownChoice(_))
            ),
            "Replace names only the Resource that has the name"
        );
        assert!(
            matches!(
                reviewed(MemberChoice::Replace(linked.clone()), None)?
                    .check_members(&[preview(false)]),
                Err(InstallReviewError::UnknownChoice(_))
            ),
            "a free name has nothing to replace"
        );
        assert_eq!(
            reviewed(MemberChoice::Skip, None)?.check_members(&taken),
            Err(InstallReviewError::NothingChosen),
            "skipping every member installs nothing"
        );
        let free = [preview(false)];
        assert_eq!(
            reviewed(MemberChoice::Install, None)?.check_members(&free),
            Ok(())
        );
        assert!(matches!(
            reviewed(MemberChoice::Link(ResourceId::try_new("resource-1")?), None)?
                .check_members(&free),
            Err(InstallReviewError::UnknownChoice(_))
        ));
        let pin = UpstreamPin {
            commit: CommitId::parse(&"a".repeat(40))?,
            upstream_digest: digest.clone(),
        };
        assert_eq!(
            reviewed(MemberChoice::Install, Some(pin.clone()))?.check_members(&taken),
            Ok(()),
            "an update's member has its own name"
        );
        assert_eq!(
            reviewed(MemberChoice::Skip, Some(pin))?.check_members(&taken),
            Err(InstallReviewError::SourceChanged),
            "an update chooses nothing"
        );
        let incoming = |preview: &UpstreamMemberPreview| {
            preview
                .preview
                .clone()
                .unwrap_or_else(|refusal| panic!("{refusal}"))
        };
        assert_eq!(
            MemberChoice::automatic(&incoming(&free[0])),
            MemberChoice::Install
        );
        let mut different = incoming(&taken[0]);
        assert_eq!(
            MemberChoice::automatic(&different),
            MemberChoice::Skip,
            "another taken name is the person's to answer, and unanswered it is skipped"
        );
        different.same_files = true;
        assert_eq!(
            MemberChoice::automatic(&different),
            MemberChoice::Link(linked.clone()),
            "the same content is taken over without asking"
        );
        different.linkable = None;
        assert_eq!(
            MemberChoice::automatic(&different),
            MemberChoice::Replace(linked.clone()),
            "the same content that cannot follow the source as it is is replaced, losing nothing"
        );
        different.replaceable = Some(Err(crate::install_preview::NotReplaceable::EditedIn(
            domain::harness::HarnessId::Codex,
        )));
        assert_eq!(
            MemberChoice::automatic(&different),
            MemberChoice::Skip,
            "a copy that cannot leave is never taken over, nor installed under another name"
        );
        Ok(())
    }

    #[test]
    fn a_review_binds_to_the_snapshot_commit_and_digest() -> Result<(), Box<dyn std::error::Error>>
    {
        let snapshot = UpstreamSnapshot::new(
            CommitId::parse(&"a".repeat(40))?,
            vec![UpstreamFile {
                path: "SKILL.md".into(),
                content: b"# x\n".to_vec(),
                executable: false,
            }],
        )?;
        let reviewed = ReviewedUpstream {
            kind: ProposedSource::parse("https://github.com/acme/skills", None, None)?.kind(),
            base_pin: None,
            commit: snapshot.commit.clone(),
            upstream_digest: snapshot.upstream_digest.clone(),
            members: Vec::new(),
            request_id: None,
            project_id: None,
            origin: InstallOrigin::Reviewed,
        };
        assert_eq!(reviewed.check_snapshot(&snapshot), Ok(()));
        let mut moved = snapshot.clone();
        moved.commit = CommitId::parse(&"b".repeat(40))?;
        assert_eq!(
            reviewed.check_snapshot(&moved),
            Err(InstallReviewError::SourceChanged),
            "a moved branch installs the previewed commit or nothing"
        );
        let mut tampered = snapshot;
        tampered.files[0].content = b"# y\n".to_vec();
        assert_eq!(
            reviewed.check_snapshot(&tampered),
            Err(InstallReviewError::SourceChanged),
            "the digest is recomputed, never trusted"
        );
        Ok(())
    }
}
