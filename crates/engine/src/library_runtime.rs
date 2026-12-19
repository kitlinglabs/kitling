//! Per-Library work requests.
//!
//! [`crate::coordinator::LibraryCoordinator`] owns generation, cancellation, mutation
//! serialization, and read-model publication. The request types here describe the
//! interactive-read, serialized-write, and background-maintenance work classes; the runtime
//! scheduler owns their admission and coalescing.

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
    fn callers(&self) -> usize;

    fn join(&mut self, other: Self);
}

pub type DeletionPlanReplies =
    Vec<Result<crate::insights::deletion::ResourceDeletionPlan, RequestError>>;

pub struct ResourceDeletionPlansRequest {
    members: Vec<(ResourceId, Precondition)>,
    responses: Responders<DeletionPlanReplies>,
}

impl ResourceDeletionPlansRequest {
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

    #[must_use]
    pub const fn members(&self) -> &[(ResourceId, Precondition)] {
        self.members.as_slice()
    }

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
    #[must_use]
    pub const fn new(resource_ids: Vec<ResourceId>, response: Responder<HeadReplies>) -> Self {
        Self {
            resource_ids,
            responses: Responders::new(response),
        }
    }

    #[must_use]
    pub const fn resource_ids(&self) -> &[ResourceId] {
        self.resource_ids.as_slice()
    }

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

pub const MAX_RESOURCE_REVISION_PAGE_SIZE: usize = 64;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ResourceDraftKey {
    resource_id: ResourceId,
    draft_id: DraftId,
}

impl ResourceDraftKey {
    #[must_use]
    pub const fn new(resource_id: ResourceId, draft_id: DraftId) -> Self {
        Self {
            resource_id,
            draft_id,
        }
    }

    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    #[must_use]
    pub const fn draft_id(&self) -> &DraftId {
        &self.draft_id
    }
}

pub struct ResourceDraftReadRequest {
    resource_id: ResourceId,
    responses: Responders<Option<ResourceDraft>>,
}

impl ResourceDraftReadRequest {
    #[must_use]
    pub const fn new(resource_id: ResourceId, response: Responder<Option<ResourceDraft>>) -> Self {
        Self {
            resource_id,
            responses: Responders::new(response),
        }
    }

    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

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

    #[must_use]
    pub const fn including_unpublished(mut self) -> Self {
        self.include_unpublished = true;
        self
    }

    #[must_use]
    pub const fn include_unpublished(&self) -> bool {
        self.include_unpublished
    }

    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    #[must_use]
    pub const fn limit(&self) -> usize {
        self.limit
    }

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

pub struct RevisionFilesRequest {
    resource_id: ResourceId,
    revision_id: RevisionId,
    responses: Responders<RevisionFiles>,
}

impl RevisionFilesRequest {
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

    #[must_use]
    pub fn key(&self) -> (ResourceId, RevisionId) {
        (self.resource_id.clone(), self.revision_id.clone())
    }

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

pub enum ResourceDraftWriteRequest {
    Persist {
        draft: Box<ResourceDraft>,
        response: Responder<ResourceDraftWriteOutcome>,
    },
    Clear {
        key: ResourceDraftKey,
        response: Responder<()>,
    },
}

impl ResourceDraftWriteRequest {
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

    #[must_use]
    pub fn key(&self) -> ResourceDraftKey {
        match self {
            Self::Persist { draft, .. } => {
                ResourceDraftKey::new(draft.resource_id().clone(), draft.draft_id().clone())
            }
            Self::Clear { key, .. } => key.clone(),
        }
    }

    pub fn supersede(self) {
        match self {
            Self::Persist { response, .. } => supersede(response),
            Self::Clear { response, .. } => supersede(response),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceRefreshRequest {
    /// A full scan is required because startup, an explicit refresh, a rescan, or root topology
    /// changes cannot be localized safely.
    pub full_scan: bool,
    pub dirty_roots: Vec<PathBuf>,
    changed_paths: Vec<PathBuf>,
}

impl SourceRefreshRequest {
    const MAX_DIRTY_ROOTS: usize = 256;

    #[must_use]
    pub const fn full_scan() -> Self {
        Self {
            full_scan: true,
            dirty_roots: Vec::new(),
            changed_paths: Vec::new(),
        }
    }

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReconcileRequest {
    pub refresh: bool,
    pub sources: Option<SourceRefreshRequest>,
    /// Whether the harness plugin records should be read again. A source observation reads
    /// them too, so this matters only when `sources` is `None`.
    pub plugins: bool,
}

impl ReconcileRequest {
    #[must_use]
    pub const fn refresh() -> Self {
        Self {
            refresh: true,
            sources: None,
            plugins: false,
        }
    }

    #[must_use]
    pub const fn sources(request: SourceRefreshRequest) -> Self {
        Self {
            refresh: false,
            sources: Some(request),
            plugins: false,
        }
    }

    #[must_use]
    pub const fn refresh_and_sources(request: SourceRefreshRequest) -> Self {
        Self {
            refresh: true,
            sources: Some(request),
            plugins: false,
        }
    }
}

pub enum InteractiveLibraryRead {
    Page(ResourcePageRequest),
    Resource(ResourceId),
    ResourceDraft(ResourceDraftReadRequest),
    ResourceRevisions(ResourceRevisionRequest),
    RevisionFiles(RevisionFilesRequest),
    ResourceDeletionPlans(ResourceDeletionPlansRequest),
    ResourceHeads(ResourceHeadsRequest),
}

/// Work that shares the single durable-write executor.
pub enum SerializedLibraryWrite<M> {
    ResourceDraft(ResourceDraftWriteRequest),
    Mutation(M),
}

pub enum BackgroundLibraryMaintenance {
    Reconcile(ReconcileRequest),
    Activity(ActivityScanRequest),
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
