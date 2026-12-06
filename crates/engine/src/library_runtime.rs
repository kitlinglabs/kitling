//! Per-Library work requests.
//!
//! [`crate::coordinator::LibraryCoordinator`] owns generation, cancellation, mutation serialization, and
//! read-model publication. The request types here describe the interactive-read, serialized-write,
//! and background-maintenance work classes; the runtime scheduler owns their admission and
//! coalescing.

use std::path::PathBuf;

use domain::{
    draft::ResourceDraft,
    identifiers::{DraftId, RevisionId},
    lineage::Precondition,
    revision::ResourceRevision,
};

use crate::{
    errors::RequestError,
    queries::ResourcePageRequest,
    read_models::RevisionFiles,
    responder::{Responder, Responders},
    usage::ActivityScanRequest,
};
use domain::{draft::ResourceDraftWriteOutcome, identifiers::ResourceId};

/// A read that answers every caller of identical requests at once.
///
/// The scheduler joins a request to a waiting one that asks for the same read instead of
/// replacing it, so no caller loses its answer and the read runs once.
pub trait JoinedRead {
    /// How many callers this read answers.
    fn callers(&self) -> usize;

    /// Answers `other`'s callers with this read too. `other` asks for the same read.
    fn join(&mut self, other: Self);
}

/// The deletion plan of each Resource of a [`ResourceDeletionPlansRequest`], in member order:
/// a plan, or why that Resource could not be planned.
pub type DeletionPlanReplies =
    Vec<Result<crate::insights::deletion::ResourceDeletionPlan, RequestError>>;

/// One request for the deletion plans of several Resources (a Delete sheet's members), read in
/// one job and answered together, a plan or failure per Resource.
pub struct ResourceDeletionPlansRequest {
    members: Vec<(ResourceId, Precondition)>,
    responses: Responders<DeletionPlanReplies>,
}

impl ResourceDeletionPlansRequest {
    /// Creates a request for each of `members` at its precondition, answered at most once.
    #[must_use]
    pub const fn new(
        members: Vec<(ResourceId, Precondition)>,
        response: Responder<DeletionPlanReplies>,
    ) -> Self {
        Self {
            members,
            responses: Responders::new(response),
        }
    }

    /// The Resources asked about, each at its precondition, in member order.
    #[must_use]
    pub const fn members(&self) -> &[(ResourceId, Precondition)] {
        self.members.as_slice()
    }

    /// Splits the request into its members and the callers its answer goes to.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        Vec<(ResourceId, Precondition)>,
        Responders<DeletionPlanReplies>,
    ) {
        (self.members, self.responses)
    }
}

impl JoinedRead for ResourceDeletionPlansRequest {
    fn callers(&self) -> usize {
        self.responses.callers()
    }

    fn join(&mut self, other: Self) {
        self.responses.join(other.responses);
    }
}

/// The head of each Resource of a [`ResourceHeadsRequest`], in order: its newest published
/// revision, `None` when it has none (it is gone), or why it could not be read.
pub type HeadReplies = Vec<Result<Option<ResourceRevision>, RequestError>>;

/// One request for the heads of several Resources, read in one job and answered together, a
/// head or failure per Resource.
///
/// Remove reads its source's members with one before their Delete sheet opens. It has no bound
/// on members, so a source larger than any queue bound is read whole.
pub struct ResourceHeadsRequest {
    resource_ids: Vec<ResourceId>,
    responses: Responders<HeadReplies>,
}

impl ResourceHeadsRequest {
    /// Creates a request for the head of each of `resource_ids`, answered at most once.
    #[must_use]
    pub const fn new(resource_ids: Vec<ResourceId>, response: Responder<HeadReplies>) -> Self {
        Self {
            resource_ids,
            responses: Responders::new(response),
        }
    }

    /// The Resources asked about, in order.
    #[must_use]
    pub const fn resource_ids(&self) -> &[ResourceId] {
        self.resource_ids.as_slice()
    }

    /// Splits the request into its Resources and the callers its answer goes to.
    #[must_use]
    pub fn into_parts(self) -> (Vec<ResourceId>, Responders<HeadReplies>) {
        (self.resource_ids, self.responses)
    }
}

impl JoinedRead for ResourceHeadsRequest {
    fn callers(&self) -> usize {
        self.responses.callers()
    }

    fn join(&mut self, other: Self) {
        self.responses.join(other.responses);
    }
}

fn supersede<T>(responder: Responder<T>) {
    let delivery = responder.supersede();
    tracing::debug!(outcome = delivery.as_str(), "superseded request answered");
}

/// Maximum immutable revisions returned by one supervisor/coordinator read.
pub const MAX_RESOURCE_REVISION_PAGE_SIZE: usize = 64;

/// Stable scheduling identity for local draft writes.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ResourceDraftKey {
    resource_id: ResourceId,
    draft_id: DraftId,
}

impl ResourceDraftKey {
    /// Creates a scheduling key from the aggregate and draft identities.
    #[must_use]
    pub const fn new(resource_id: ResourceId, draft_id: DraftId) -> Self {
        Self {
            resource_id,
            draft_id,
        }
    }

    /// Returns the Resource aggregate identity.
    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    /// Returns the local draft identity.
    #[must_use]
    pub const fn draft_id(&self) -> &DraftId {
        &self.draft_id
    }
}

/// One read of a Resource's recoverable local draft.
pub struct ResourceDraftReadRequest {
    resource_id: ResourceId,
    responses: Responders<Option<ResourceDraft>>,
}

impl ResourceDraftReadRequest {
    /// Creates a request whose response is delivered at most once.
    #[must_use]
    pub const fn new(resource_id: ResourceId, response: Responder<Option<ResourceDraft>>) -> Self {
        Self {
            resource_id,
            responses: Responders::new(response),
        }
    }

    /// Returns the Resource identity, which says what the read is.
    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    /// Splits the request into its Resource identity and the callers its answer goes to.
    #[must_use]
    pub fn into_parts(self) -> (ResourceId, Responders<Option<ResourceDraft>>) {
        (self.resource_id, self.responses)
    }
}

impl JoinedRead for ResourceDraftReadRequest {
    fn callers(&self) -> usize {
        self.responses.callers()
    }

    fn join(&mut self, other: Self) {
        self.responses.join(other.responses);
    }
}

/// One bounded immutable revision-history read.
pub struct ResourceRevisionRequest {
    resource_id: ResourceId,
    limit: usize,
    include_unpublished: bool,
    responses: Responders<Vec<ResourceRevision>>,
}

impl ResourceRevisionRequest {
    /// Creates a request whose response is delivered at most once.
    ///
    /// Result count is clamped to the supported non-empty page bound.
    #[must_use]
    pub fn new(
        resource_id: ResourceId,
        limit: usize,
        response: Responder<Vec<ResourceRevision>>,
    ) -> Self {
        Self {
            resource_id,
            limit: limit.clamp(1, MAX_RESOURCE_REVISION_PAGE_SIZE),
            include_unpublished: false,
            responses: Responders::new(response),
        }
    }

    /// Lists the unpublished attempts too, each marked, among the published versions.
    #[must_use]
    pub const fn including_unpublished(mut self) -> Self {
        self.include_unpublished = true;
        self
    }

    /// Whether the unpublished attempts are listed too.
    #[must_use]
    pub const fn include_unpublished(&self) -> bool {
        self.include_unpublished
    }

    /// Returns the Resource identity.
    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    /// Returns the validated revision result bound.
    #[must_use]
    pub const fn limit(&self) -> usize {
        self.limit
    }

    /// Splits the request into its bounded command inputs and the callers its answer goes to.
    #[must_use]
    pub fn into_parts(self) -> (ResourceId, usize, Responders<Vec<ResourceRevision>>) {
        (self.resource_id, self.limit, self.responses)
    }
}

impl JoinedRead for ResourceRevisionRequest {
    fn callers(&self) -> usize {
        self.responses.callers()
    }

    fn join(&mut self, other: Self) {
        self.responses.join(other.responses);
    }
}

/// One read of the verified files of one revision, for diffing.
pub struct RevisionFilesRequest {
    resource_id: ResourceId,
    revision_id: RevisionId,
    responses: Responders<RevisionFiles>,
}

impl RevisionFilesRequest {
    /// Creates a request whose response is delivered at most once.
    #[must_use]
    pub const fn new(
        resource_id: ResourceId,
        revision_id: RevisionId,
        response: Responder<RevisionFiles>,
    ) -> Self {
        Self {
            resource_id,
            revision_id,
            responses: Responders::new(response),
        }
    }

    /// Returns the Resource and revision identity, which say what the read is, so the head and
    /// a compared revision can be read together.
    #[must_use]
    pub fn key(&self) -> (ResourceId, RevisionId) {
        (self.resource_id.clone(), self.revision_id.clone())
    }

    /// Splits the request into its identities and the callers its answer goes to.
    #[must_use]
    pub fn into_parts(self) -> (ResourceId, RevisionId, Responders<RevisionFiles>) {
        (self.resource_id, self.revision_id, self.responses)
    }
}

impl JoinedRead for RevisionFilesRequest {
    fn callers(&self) -> usize {
        self.responses.callers()
    }

    fn join(&mut self, other: Self) {
        self.responses.join(other.responses);
    }
}

/// One local draft write sharing the keyed latest-wins persistence lane.
pub enum ResourceDraftWriteRequest {
    /// Persist this validated draft generation.
    Persist {
        draft: Box<ResourceDraft>,
        response: Responder<ResourceDraftWriteOutcome>,
    },
    /// Clear this draft idempotently after a successful Resource commit or explicit discard.
    Clear {
        key: ResourceDraftKey,
        response: Responder<()>,
    },
}

impl ResourceDraftWriteRequest {
    /// Creates a persist request whose response is delivered at most once.
    #[must_use]
    pub fn persist(draft: ResourceDraft, response: Responder<ResourceDraftWriteOutcome>) -> Self {
        Self::Persist {
            draft: Box::new(draft),
            response,
        }
    }

    /// Creates an idempotent clear request sharing the same key as pending persists.
    #[must_use]
    pub const fn clear(
        resource_id: ResourceId,
        draft_id: DraftId,
        response: Responder<()>,
    ) -> Self {
        Self::Clear {
            key: ResourceDraftKey::new(resource_id, draft_id),
            response,
        }
    }

    /// Returns the Resource/draft identity used for keyed coalescing.
    #[must_use]
    pub fn key(&self) -> ResourceDraftKey {
        match self {
            Self::Persist { draft, .. } => {
                ResourceDraftKey::new(draft.resource_id().clone(), draft.draft_id().clone())
            }
            Self::Clear { key, .. } => key.clone(),
        }
    }

    /// Answers this replaced request's responder with `Superseded`.
    pub fn supersede(self) {
        match self {
            Self::Persist { response, .. } => supersede(response),
            Self::Clear { response, .. } => supersede(response),
        }
    }
}

/// The source roots invalidated by one coalesced native-source observation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceRefreshRequest {
    /// A full scan is required because startup, an explicit refresh, a rescan, or root topology
    /// changes cannot be localized safely.
    pub full_scan: bool,
    /// Exact watched source roots that changed. These are only hints; the backend still verifies
    /// current filesystem state before publishing a result.
    pub dirty_roots: Vec<PathBuf>,
    changed_paths: Vec<PathBuf>,
}

impl SourceRefreshRequest {
    const MAX_DIRTY_ROOTS: usize = 256;

    /// Requests a conservative complete source scan.
    #[must_use]
    pub const fn full_scan() -> Self {
        Self {
            full_scan: true,
            dirty_roots: Vec::new(),
            changed_paths: Vec::new(),
        }
    }

    /// Requests a localized source scan for one or more watched roots.
    #[must_use]
    pub fn dirty_roots(dirty_roots: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut request = Self::default();
        for root in dirty_roots {
            if !request.dirty_roots.contains(&root) {
                if request.dirty_roots.len() == Self::MAX_DIRTY_ROOTS {
                    return Self::full_scan();
                }
                request.dirty_roots.push(root);
            }
        }
        request.dirty_roots.sort();
        request.changed_paths.clone_from(&request.dirty_roots);
        request
    }

    /// Retains precise content hints only when every watched root is represented and confined.
    #[must_use]
    pub fn paths(
        roots: impl IntoIterator<Item = PathBuf>,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let mut request = Self::dirty_roots(roots);
        if request.full_scan {
            return request;
        }
        let mut hints = Vec::new();
        for path in paths {
            if !path.is_absolute()
                || path
                    .components()
                    .any(|component| matches!(component, std::path::Component::ParentDir))
                || !request
                    .dirty_roots
                    .iter()
                    .any(|root| path.starts_with(root))
            {
                return request;
            }
            if !hints.contains(&path) {
                if hints.len() == Self::MAX_DIRTY_ROOTS {
                    return request;
                }
                hints.push(path);
            }
        }
        if request
            .dirty_roots
            .iter()
            .all(|root| hints.iter().any(|path| path.starts_with(root)))
        {
            hints.sort();
            request.changed_paths = hints;
        }
        request
    }

    /// Content paths or conservative root hints; metadata equality never authorizes reuse.
    #[must_use]
    pub fn changed_paths(&self) -> &[PathBuf] {
        &self.changed_paths
    }

    pub fn merge(&mut self, other: Self) {
        if self.full_scan || other.full_scan {
            *self = Self::full_scan();
            return;
        }
        let roots = std::mem::take(&mut self.dirty_roots);
        let paths = std::mem::take(&mut self.changed_paths);
        *self = Self::paths(
            roots.into_iter().chain(other.dirty_roots),
            paths.into_iter().chain(other.changed_paths),
        );
    }
}

/// Coalesced refresh work admitted by the per-Library runtime scheduler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReconcileRequest {
    /// Whether the indexed library projection should refresh.
    pub refresh: bool,
    /// Whether bounded native-source observation should run.
    pub sources: bool,
    /// Source locality retained across scheduler coalescing.
    pub source_request: SourceRefreshRequest,
    /// Whether the harness plugin records should be read again. A source observation reads
    /// them too, so this matters only when `sources` is off.
    pub plugins: bool,
}

/// Latency-sensitive projection and planning work admitted by user interaction.
pub enum InteractiveLibraryRead {
    /// Read a bounded resource page.
    Page(ResourcePageRequest),
    /// Read one hydrated resource.
    Resource(ResourceId),
    /// Read one recoverable local Resource draft.
    ResourceDraft(ResourceDraftReadRequest),
    /// Read one bounded immutable Resource revision page.
    ResourceRevisions(ResourceRevisionRequest),
    /// Read the verified files of one revision.
    RevisionFiles(RevisionFilesRequest),
    /// Prepare the reviewed Resource/native-artifact deletion plans of several Resources.
    ResourceDeletionPlans(ResourceDeletionPlansRequest),
    /// Read the heads of several Resources.
    ResourceHeads(ResourceHeadsRequest),
}

/// Work that shares the single durable-write executor.
pub enum SerializedLibraryWrite<M> {
    /// Persist or clear one local Resource draft through a keyed latest-wins slot.
    ResourceDraft(ResourceDraftWriteRequest),
    /// Execute one user mutation in FIFO order.
    Mutation(M),
}

/// Incremental work that maintains fresh derived state without delaying user work.
pub enum BackgroundLibraryMaintenance {
    /// Refresh the indexed projection and/or observe native sources.
    Reconcile(ReconcileRequest),
    /// Observe metadata-only harness activity.
    Activity(ActivityScanRequest),
    /// Bring in the harness plugins a committed plugin observation found (auto-adoption), a
    /// few per run so user writes wait for no more than one short run.
    AdoptPlugins,
}

#[cfg(test)]
mod tests {
    #[test]
    fn source_scope_overflow_widens_to_full_verification() {
        let mut request = super::SourceRefreshRequest::dirty_roots(
            (0..256).map(|index| std::path::PathBuf::from(format!("/source/{index}"))),
        );
        assert!(!request.full_scan);
        request.merge(super::SourceRefreshRequest::dirty_roots([
            std::path::PathBuf::from("/source/256"),
        ]));
        assert!(request.full_scan);
        assert!(request.dirty_roots.is_empty());
        request.merge(super::SourceRefreshRequest::dirty_roots([
            std::path::PathBuf::from("/source/257"),
        ]));
        assert!(request.full_scan);
        assert!(request.dirty_roots.is_empty());
    }

    #[test]
    fn duplicate_source_events_do_not_exhaust_the_scope_budget() {
        let request = super::SourceRefreshRequest::dirty_roots(
            (0..1_000).map(|_| std::path::PathBuf::from("/source/one")),
        );
        assert!(!request.full_scan);
        assert_eq!(request.dirty_roots.len(), 1);
    }
}
