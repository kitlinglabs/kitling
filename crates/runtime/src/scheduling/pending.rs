//! Pending Library work: plain queue state owned by the scheduler mailbox.
//!
//! Everything here is mutated only under the mailbox's one lock. User mutations keep FIFO order;
//! page and detail reads coalesce per identity, as their answers reach every window through the
//! query store. A read answered to its own caller (a draft, revisions, a revision's files,
//! heads, deletion plans) waits per read: an identical request joins it, so one execution
//! answers every caller and none loses its answer to another's. Draft writes are latest-wins
//! per draft, which belongs to one editor. Maintenance coalesces into one reconcile and one
//! activity request.

use std::{
    collections::{HashMap, VecDeque},
    hash::Hash,
};

use domain::{
    identifiers::{DraftId, ResourceId, RevisionId},
    lineage::Precondition,
};
use engine::{
    library_runtime::{
        BackgroundLibraryMaintenance, InteractiveLibraryRead, JoinedRead, ReconcileRequest,
        ResourceDeletionPlansRequest, ResourceDraftReadRequest, ResourceDraftWriteRequest,
        ResourceHeadsRequest, ResourceRevisionRequest, RevisionFilesRequest,
        SerializedLibraryWrite, SourceRefreshRequest,
    },
    queries::ResourcePageRequest,
    usage::ActivityScanRequest,
};

const MAX_PENDING_QUERY_READS: usize = 64;
/// Callers one waiting read answers at most: windows asking for the same read, and a caller
/// asking again before it answers. One more is refused, as a full queue refuses a new read.
const MAX_CALLERS_PER_READ: usize = 16;
/// Primary turns one write lane serves in a row while secondary work waits.
pub(super) const MAX_CONSECUTIVE_PRIMARY_TURNS: usize = 4;

/// Bounded fairness between a primary queue and a secondary queue that share one lane.
///
/// The primary queue is served first, but after [`MAX_CONSECUTIVE_PRIMARY_TURNS`] in a row a
/// waiting secondary item takes the next turn, so continuously replenished primary work cannot
/// starve it. Only a turn that hands out work counts: an empty take leaves the budget unchanged.
#[derive(Debug, Default)]
pub(super) struct FairTurns {
    consecutive_primary: usize,
}

impl FairTurns {
    pub(super) fn take<T>(
        &mut self,
        primary: impl FnOnce() -> Option<T>,
        mut secondary: impl FnMut() -> Option<T>,
    ) -> Option<T> {
        if self.consecutive_primary >= MAX_CONSECUTIVE_PRIMARY_TURNS
            && let Some(item) = secondary()
        {
            self.consecutive_primary = 0;
            return Some(item);
        }
        if let Some(item) = primary() {
            self.consecutive_primary = self.consecutive_primary.saturating_add(1);
            return Some(item);
        }
        let item = secondary()?;
        self.consecutive_primary = 0;
        Some(item)
    }
}

/// Coalesced reconcile, adoption, and activity requests; each merges into at most one pending
/// request.
#[derive(Debug, Default)]
pub(super) struct MaintenanceSlots {
    reconcile: Option<ReconcileRequest>,
    adopt_plugins: bool,
    activity: Option<ActivityScanRequest>,
}

impl MaintenanceSlots {
    /// Merges refresh and source scope into the pending reconcile, creating it if absent.
    pub(super) fn merge_reconcile(&mut self, refresh: bool, sources: Option<SourceRefreshRequest>) {
        if let Some(existing) = self.reconcile.as_mut() {
            existing.refresh |= refresh;
            if let Some(sources) = sources {
                existing.sources = true;
                existing.source_request.merge(sources);
            }
        } else {
            self.reconcile = Some(ReconcileRequest {
                refresh,
                sources: sources.is_some(),
                source_request: sources.unwrap_or_default(),
                plugins: false,
            });
        }
    }

    /// Merges a plugin observation into the pending reconcile, creating it if absent.
    pub(super) fn merge_plugins(&mut self) {
        if let Some(existing) = self.reconcile.as_mut() {
            existing.plugins = true;
        } else {
            self.reconcile = Some(ReconcileRequest {
                refresh: false,
                sources: false,
                source_request: SourceRefreshRequest::default(),
                plugins: true,
            });
        }
    }

    /// Merges an activity scan into the pending one, keeping the widest requested scope.
    pub(super) fn merge_activity(&mut self, request: ActivityScanRequest) {
        if let Some(current) = &mut self.activity {
            current.merge(request);
        } else {
            self.activity = Some(request);
        }
    }

    /// Asks for a plugin adoption run; one already waiting covers it.
    pub(super) const fn merge_adoption(&mut self) {
        self.adopt_plugins = true;
    }

    pub(super) fn has_pending_sources(&self) -> bool {
        self.reconcile
            .as_ref()
            .is_some_and(|request| request.sources)
    }

    pub(super) const fn is_empty(&self) -> bool {
        self.reconcile.is_none() && !self.adopt_plugins && self.activity.is_none()
    }

    /// Whether an activity scan is waiting to run.
    pub(super) const fn has_activity(&self) -> bool {
        self.activity.is_some()
    }

    /// Takes the reconcile, then the adoption run (so it follows the plugin observation it was
    /// asked after), then the activity scan.
    pub(super) fn take(&mut self) -> Option<BackgroundLibraryMaintenance> {
        self.reconcile
            .take()
            .map(BackgroundLibraryMaintenance::Reconcile)
            .or_else(|| {
                std::mem::take(&mut self.adopt_plugins)
                    .then_some(BackgroundLibraryMaintenance::AdoptPlugins)
            })
            .or_else(|| {
                self.activity
                    .take()
                    .map(BackgroundLibraryMaintenance::Activity)
            })
    }
}

/// Keyed requests served in first-admission order, one waiting per key: a request for a key
/// already waiting merges into the waiting one.
struct KeyedQueue<K, V> {
    requests: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K, V> Default for KeyedQueue<K, V> {
    fn default() -> Self {
        Self {
            requests: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<K: Hash + Eq + Clone, V> KeyedQueue<K, V> {
    /// Admits `request` for `key`. A request already waiting for `key` takes it in through
    /// `merge`, which says whether it was admitted; a new key is refused once `bound` keys wait.
    fn admit(
        &mut self,
        key: K,
        request: V,
        bound: usize,
        merge: impl FnOnce(&mut V, V) -> bool,
    ) -> bool {
        if let Some(waiting) = self.requests.get_mut(&key) {
            return merge(waiting, request);
        }
        if self.requests.len() >= bound {
            return false;
        }
        self.requests.insert(key.clone(), request);
        self.order.push_back(key);
        true
    }

    fn pop(&mut self) -> Option<V> {
        self.pop_entry().map(|(_, request)| request)
    }

    fn pop_entry(&mut self) -> Option<(K, V)> {
        while let Some(key) = self.order.pop_front() {
            if let Some(entry) = self.requests.remove_entry(&key) {
                return Some(entry);
            }
        }
        None
    }
}

impl<K: Hash + Eq + Clone> KeyedQueue<K, ()> {
    /// The oldest pending identity of a queue whose key is the whole request.
    fn pop_key(&mut self) -> Option<K> {
        self.pop_entry().map(|(key, ())| key)
    }
}

/// `newer` asks for the read `waiting` makes: that read answers its caller too, unless it
/// already answers [`MAX_CALLERS_PER_READ`].
fn join_read<R: JoinedRead>(waiting: &mut R, newer: R) -> bool {
    if waiting.callers() >= MAX_CALLERS_PER_READ {
        return false;
    }
    waiting.join(newer);
    true
}

/// A newer write of the same draft, which one editor owns, replaces the waiting one; its caller
/// hears that it was superseded.
fn replace_draft_write(
    waiting: &mut ResourceDraftWriteRequest,
    newer: ResourceDraftWriteRequest,
) -> bool {
    std::mem::replace(waiting, newer).supersede();
    true
}

/// What a revision read returns: the same Resource, page size and listing of unpublished
/// attempts make the same read.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RevisionReadKey {
    resource_id: ResourceId,
    limit: usize,
    include_unpublished: bool,
}

/// Every class of queued work for one Library, bounded per class.
pub(super) struct PendingLibraryWork<M> {
    maintenance: MaintenanceSlots,
    pages: KeyedQueue<ResourcePageRequest, ()>,
    resources: KeyedQueue<ResourceId, ()>,
    revision_reads: KeyedQueue<RevisionReadKey, ResourceRevisionRequest>,
    revision_file_reads: KeyedQueue<(ResourceId, RevisionId), RevisionFilesRequest>,
    draft_reads: KeyedQueue<ResourceId, ResourceDraftReadRequest>,
    draft_writes: KeyedQueue<(ResourceId, DraftId), ResourceDraftWriteRequest>,
    /// Delete sheets' plans, one read per member list.
    deletion_plans: KeyedQueue<Vec<(ResourceId, Precondition)>, ResourceDeletionPlansRequest>,
    /// Several Resources' heads at once (Remove's members), one read per list.
    heads: KeyedQueue<Vec<ResourceId>, ResourceHeadsRequest>,
    mutations: VecDeque<M>,
    /// User mutations are primary; local draft writes are secondary.
    write_turns: FairTurns,
    interactive_cursor: usize,
    max_pending_mutations: usize,
    max_pending_drafts: usize,
    max_pending_keyed_reads: usize,
}

impl<M> PendingLibraryWork<M> {
    /// Creates empty state with independent bounds for committed mutations, draft-write identities
    /// and the identities of each keyed read queue.
    pub(super) fn with_limits(
        max_pending_mutations: usize,
        max_pending_drafts: usize,
        max_pending_keyed_reads: usize,
    ) -> Self {
        Self {
            maintenance: MaintenanceSlots::default(),
            pages: KeyedQueue::default(),
            resources: KeyedQueue::default(),
            revision_reads: KeyedQueue::default(),
            revision_file_reads: KeyedQueue::default(),
            draft_reads: KeyedQueue::default(),
            draft_writes: KeyedQueue::default(),
            deletion_plans: KeyedQueue::default(),
            heads: KeyedQueue::default(),
            mutations: VecDeque::new(),
            write_turns: FairTurns::default(),
            interactive_cursor: 0,
            max_pending_mutations,
            max_pending_drafts,
            max_pending_keyed_reads,
        }
    }

    /// Coalesces refresh requests while retaining both requested lanes.
    pub(super) fn enqueue_reconcile(&mut self, refresh: bool, sources: bool) {
        self.maintenance
            .merge_reconcile(refresh, sources.then(SourceRefreshRequest::full_scan));
    }

    /// Coalesces a source observation while retaining exact dirty-root locality.
    pub(super) fn enqueue_reconcile_with_sources(
        &mut self,
        refresh: bool,
        source_request: SourceRefreshRequest,
    ) {
        self.maintenance
            .merge_reconcile(refresh, Some(source_request));
    }

    /// Coalesces a plugin observation into the pending reconcile.
    pub(super) fn enqueue_plugin_observation(&mut self) {
        self.maintenance.merge_plugins();
    }

    /// Coalesces a plugin adoption run.
    pub(super) const fn enqueue_plugin_adoption(&mut self) {
        self.maintenance.merge_adoption();
    }

    /// Coalesces activity scans while retaining the safest requested scope.
    pub(super) fn enqueue_activity(&mut self, request: ActivityScanRequest) {
        self.maintenance.merge_activity(request);
    }

    /// Coalesces only an identical page request; independent query keys remain schedulable.
    /// Pages reach every window through the query store, so one read serves them all.
    pub(super) fn enqueue_page(&mut self, request: ResourcePageRequest) -> bool {
        self.pages
            .admit(request, (), MAX_PENDING_QUERY_READS, |(), ()| true)
    }

    /// Coalesces only an identical detail identity; details for independent Resources remain
    /// schedulable together.
    pub(super) fn enqueue_resource(&mut self, resource_id: ResourceId) -> bool {
        self.resources
            .admit(resource_id, (), MAX_PENDING_QUERY_READS, |(), ()| true)
    }

    /// Joins a waiting read of the same revisions; another page size or listing is its own read.
    pub(super) fn enqueue_resource_revisions(&mut self, request: ResourceRevisionRequest) -> bool {
        let key = RevisionReadKey {
            resource_id: request.resource_id().clone(),
            limit: request.limit(),
            include_unpublished: request.include_unpublished(),
        };
        self.revision_reads
            .admit(key, request, self.max_pending_keyed_reads, join_read)
    }

    /// Joins a waiting read of the same revision's files.
    pub(super) fn enqueue_revision_files(&mut self, request: RevisionFilesRequest) -> bool {
        let key = request.key();
        self.revision_file_reads
            .admit(key, request, self.max_pending_keyed_reads, join_read)
    }

    /// Joins a waiting read of the same Resource's draft.
    pub(super) fn enqueue_resource_draft_read(
        &mut self,
        request: ResourceDraftReadRequest,
    ) -> bool {
        let key = request.resource_id().clone();
        self.draft_reads
            .admit(key, request, self.max_pending_keyed_reads, join_read)
    }

    /// Replaces a pending persist or clear for the same Resource and draft identity.
    pub(super) fn enqueue_resource_draft_write(
        &mut self,
        request: ResourceDraftWriteRequest,
    ) -> bool {
        let key = request.key();
        let key = (key.resource_id().clone(), key.draft_id().clone());
        self.draft_writes
            .admit(key, request, self.max_pending_drafts, replace_draft_write)
    }

    /// Joins a waiting read of the same members' plans; other members are their own read.
    pub(super) fn enqueue_resource_deletion_plans(
        &mut self,
        request: ResourceDeletionPlansRequest,
    ) -> bool {
        let key = request.members().to_vec();
        self.deletion_plans
            .admit(key, request, self.max_pending_keyed_reads, join_read)
    }

    /// Joins a waiting read of the same Resources' heads; other Resources are their own read.
    pub(super) fn enqueue_resource_heads(&mut self, request: ResourceHeadsRequest) -> bool {
        let key = request.resource_ids().to_vec();
        self.heads
            .admit(key, request, self.max_pending_keyed_reads, join_read)
    }

    /// Appends a mutation until the bounded FIFO is full.
    pub(super) fn enqueue_mutation(&mut self, mutation: M) -> bool {
        if self.mutations.len() >= self.max_pending_mutations {
            return false;
        }
        self.mutations.push_back(mutation);
        true
    }

    /// Whether a queued reconciliation still requires source observation.
    pub(super) fn has_pending_sources(&self) -> bool {
        self.maintenance.has_pending_sources()
    }

    /// Whether a coalesced activity scan is waiting to run.
    pub(super) const fn has_pending_activity(&self) -> bool {
        self.maintenance.has_activity()
    }

    /// Takes one latency-sensitive read, rotating across read classes so none starves.
    pub(super) fn take_interactive_read(&mut self) -> Option<InteractiveLibraryRead> {
        const INTERACTIVE_CLASSES: usize = 7;
        for _ in 0..INTERACTIVE_CLASSES {
            let class = self.interactive_cursor;
            self.interactive_cursor = (self.interactive_cursor + 1) % INTERACTIVE_CLASSES;
            let read = match class {
                0 => self.pages.pop_key().map(InteractiveLibraryRead::Page),
                1 => self
                    .resources
                    .pop_key()
                    .map(InteractiveLibraryRead::Resource),
                2 => self
                    .draft_reads
                    .pop()
                    .map(InteractiveLibraryRead::ResourceDraft),
                3 => self
                    .revision_reads
                    .pop()
                    .map(InteractiveLibraryRead::ResourceRevisions),
                4 => self
                    .deletion_plans
                    .pop()
                    .map(InteractiveLibraryRead::ResourceDeletionPlans),
                5 => self
                    .revision_file_reads
                    .pop()
                    .map(InteractiveLibraryRead::RevisionFiles),
                6 => self.heads.pop().map(InteractiveLibraryRead::ResourceHeads),
                _ => None,
            };
            if read.is_some() {
                return read;
            }
        }
        None
    }

    /// Takes one serialized write. User mutations keep FIFO order while local drafts receive
    /// bounded service.
    pub(super) fn take_serialized_write(&mut self) -> Option<SerializedLibraryWrite<M>> {
        let Self {
            mutations,
            draft_writes,
            write_turns,
            ..
        } = self;
        write_turns.take(
            || mutations.pop_front().map(SerializedLibraryWrite::Mutation),
            || {
                draft_writes
                    .pop()
                    .map(SerializedLibraryWrite::ResourceDraft)
            },
        )
    }

    /// Takes one coalesced maintenance operation without consuming queued user work.
    pub(super) fn take_background_maintenance(&mut self) -> Option<BackgroundLibraryMaintenance> {
        self.maintenance.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_id;
    use domain::{draft::ResourceDraft, identifiers::DraftId};
    use engine::{errors::RequestError, library_runtime::MAX_RESOURCE_REVISION_PAGE_SIZE};

    fn queue<M>(max_pending_mutations: usize) -> PendingLibraryWork<M> {
        PendingLibraryWork::with_limits(
            max_pending_mutations,
            max_pending_mutations,
            max_pending_mutations,
        )
    }

    fn resource_draft(
        resource_id: &str,
        draft_id: &str,
        generation: u64,
        content: &str,
    ) -> ResourceDraft {
        ResourceDraft::try_new(
            test_id::<DraftId>(draft_id),
            test_id::<ResourceId>(resource_id),
            None,
            domain::identifiers::BundleDigest::try_new("test-digest")
                .unwrap_or_else(|error| panic!("bundle digest: {error}")),
            domain::resource::ResourceKind::Skill,
            "Draft".to_owned(),
            String::new(),
            Vec::new(),
            content.to_owned(),
            domain::identifiers::DraftGeneration::try_new(generation)
                .unwrap_or_else(|error| panic!("draft generation: {error}")),
            "2026-08-23T00:00:00Z".to_owned(),
        )
        .unwrap_or_else(|error| panic!("resource draft: {error}"))
    }

    fn precondition(head: &str, bundle_digest: &str) -> domain::lineage::Precondition {
        domain::lineage::Precondition::HeadAndBundle {
            head: test_id(head),
            bundle_digest: test_id(bundle_digest),
        }
    }

    #[test]
    fn fair_turns_serve_waiting_secondary_after_the_primary_budget() {
        let mut turns = FairTurns::default();
        let mut primary = (0..10).collect::<VecDeque<_>>();
        let mut secondary = VecDeque::from([100, 101]);
        let mut served = Vec::new();
        while let Some(item) = turns.take(|| primary.pop_front(), || secondary.pop_front()) {
            served.push(item);
        }
        assert_eq!(served, [0, 1, 2, 3, 100, 4, 5, 6, 7, 101, 8, 9]);
    }

    #[test]
    fn empty_write_turns_do_not_spend_the_mutation_budget() {
        let mut queue = PendingLibraryWork::<u8>::with_limits(8, 1, 1);
        for _ in 0..MAX_CONSECUTIVE_PRIMARY_TURNS {
            assert!(queue.take_serialized_write().is_none());
        }
        let (sender, _receiver) = engine::responder::channel();
        assert!(
            queue.enqueue_resource_draft_write(ResourceDraftWriteRequest::persist(
                resource_draft("resource", "draft", 1, "pending"),
                sender,
            ))
        );
        assert!(queue.enqueue_mutation(1));

        assert!(matches!(
            queue.take_serialized_write(),
            Some(SerializedLibraryWrite::Mutation(1))
        ));
        assert!(matches!(
            queue.take_serialized_write(),
            Some(SerializedLibraryWrite::ResourceDraft(_))
        ));
    }

    #[test]
    fn coalesces_refreshes_and_keeps_writes_in_an_independent_lane() {
        let mut queue = queue(1);
        queue.enqueue_reconcile(false, true);
        queue.enqueue_reconcile(true, false);
        assert!(queue.enqueue_mutation(7_u8));
        assert!(!queue.enqueue_mutation(8_u8));

        assert!(matches!(
            queue.take_serialized_write(),
            Some(SerializedLibraryWrite::Mutation(7))
        ));
        assert!(matches!(
            queue.take_background_maintenance(),
            Some(BackgroundLibraryMaintenance::Reconcile(ReconcileRequest {
                refresh: true,
                sources: true,
                ..
            }))
        ));
        assert!(queue.take_serialized_write().is_none());
        assert!(queue.take_background_maintenance().is_none());
    }

    #[test]
    fn independent_page_and_resource_requests_are_not_lost() {
        let mut queue = queue::<u8>(2);
        assert!(queue.enqueue_page(ResourcePageRequest::new(0, 10, "first", None)));
        assert!(queue.enqueue_page(ResourcePageRequest::new(10, 10, "second", None)));
        assert!(queue.enqueue_resource(test_id::<ResourceId>("first")));
        assert!(queue.enqueue_resource(test_id::<ResourceId>("second")));

        let Some(InteractiveLibraryRead::Page(page)) = queue.take_interactive_read() else {
            panic!("page work was not queued");
        };
        assert_eq!(page.offset, 0);
        let Some(InteractiveLibraryRead::Resource(resource)) = queue.take_interactive_read() else {
            panic!("resource work was not interleaved");
        };
        assert_eq!(resource.as_str(), "first");
        let Some(InteractiveLibraryRead::Page(page)) = queue.take_interactive_read() else {
            panic!("second page work was not interleaved");
        };
        assert_eq!(page.offset, 10);
        let Some(InteractiveLibraryRead::Resource(resource)) = queue.take_interactive_read() else {
            panic!("second resource work was not queued");
        };
        assert_eq!(resource.as_str(), "second");
    }

    #[test]
    fn continuously_replenished_pages_cannot_starve_detail_reads() {
        let mut queue = queue::<u8>(8);
        for offset in 0..4 {
            assert!(queue.enqueue_page(ResourcePageRequest::new(
                offset,
                10,
                offset.to_string(),
                None,
            )));
        }
        assert!(queue.enqueue_resource(test_id::<ResourceId>("detail")));

        assert!(matches!(
            queue.take_interactive_read(),
            Some(InteractiveLibraryRead::Page(_))
        ));
        assert!(matches!(
            queue.take_interactive_read(),
            Some(InteractiveLibraryRead::Resource(resource)) if resource.as_str() == "detail"
        ));
    }

    #[test]
    fn interactive_read_can_be_taken_while_maintenance_remains_queued() {
        let mut queue = queue::<u8>(2);
        queue.enqueue_reconcile_with_sources(
            false,
            SourceRefreshRequest::dirty_roots(["/library/.cursor".into()]),
        );
        queue.enqueue_activity(ActivityScanRequest::full_scan());
        assert!(queue.enqueue_resource(test_id::<ResourceId>("first")));
        assert!(queue.enqueue_resource(test_id::<ResourceId>("latest")));

        assert!(queue.take_serialized_write().is_none());
        assert!(matches!(
            queue.take_interactive_read(),
            Some(InteractiveLibraryRead::Resource(resource_id))
                if resource_id.as_str() == "first"
        ));
        assert!(matches!(
            queue.take_interactive_read(),
            Some(InteractiveLibraryRead::Resource(resource_id))
                if resource_id.as_str() == "latest"
        ));
        assert!(queue.take_interactive_read().is_none());

        assert!(matches!(
            queue.take_background_maintenance(),
            Some(BackgroundLibraryMaintenance::Reconcile(request))
                if request.sources && !request.refresh
        ));
        assert!(matches!(
            queue.take_background_maintenance(),
            Some(BackgroundLibraryMaintenance::Activity(request)) if request.is_full_scan()
        ));
        assert!(queue.take_background_maintenance().is_none());
    }

    #[test]
    fn serialized_writes_preserve_mutation_fifo_and_latest_draft() {
        let mut queue = PendingLibraryWork::<&str>::with_limits(4, 2, 2);
        let (first_sender, first_receiver) = engine::responder::channel();
        let (latest_sender, _latest_receiver) = engine::responder::channel();
        assert!(
            queue.enqueue_resource_draft_write(ResourceDraftWriteRequest::persist(
                resource_draft("resource", "draft", 1, "first"),
                first_sender,
            ))
        );
        assert!(
            queue.enqueue_resource_draft_write(ResourceDraftWriteRequest::persist(
                resource_draft("resource", "draft", 2, "latest"),
                latest_sender,
            ))
        );
        assert!(matches!(
            first_receiver.try_recv(),
            Some(Err(RequestError::Superseded))
        ));
        assert!(queue.enqueue_mutation("first mutation"));
        assert!(queue.enqueue_mutation("second mutation"));

        assert!(matches!(
            queue.take_serialized_write(),
            Some(SerializedLibraryWrite::Mutation("first mutation"))
        ));
        assert!(matches!(
            queue.take_serialized_write(),
            Some(SerializedLibraryWrite::Mutation("second mutation"))
        ));
        let Some(SerializedLibraryWrite::ResourceDraft(ResourceDraftWriteRequest::Persist {
            draft,
            ..
        })) = queue.take_serialized_write()
        else {
            panic!("latest draft write was not retained");
        };
        assert_eq!(draft.generation().value(), 2);
        assert_eq!(draft.content(), "latest");
        assert!(queue.take_serialized_write().is_none());
    }

    #[test]
    fn draft_write_is_served_during_continuously_replenished_mutations() {
        let mut queue = PendingLibraryWork::<usize>::with_limits(8, 1, 1);
        let (sender, _receiver) = engine::responder::channel();
        assert!(
            queue.enqueue_resource_draft_write(ResourceDraftWriteRequest::persist(
                resource_draft("resource", "draft", 1, "pending"),
                sender,
            ))
        );
        for mutation in 0..MAX_CONSECUTIVE_PRIMARY_TURNS {
            assert!(queue.enqueue_mutation(mutation));
        }

        for expected in 0..MAX_CONSECUTIVE_PRIMARY_TURNS {
            assert!(matches!(
                queue.take_serialized_write(),
                Some(SerializedLibraryWrite::Mutation(actual)) if actual == expected
            ));
            assert!(queue.enqueue_mutation(MAX_CONSECUTIVE_PRIMARY_TURNS + expected));
        }

        assert!(matches!(
            queue.take_serialized_write(),
            Some(SerializedLibraryWrite::ResourceDraft(_))
        ));
    }

    #[test]
    fn page_burst_is_bounded_per_query_identity() {
        let mut queue = queue::<u8>(1);
        for offset in 0..64 {
            assert!(queue.enqueue_page(ResourcePageRequest::new(
                offset,
                10,
                offset.to_string(),
                None,
            )));
        }
        assert!(!queue.enqueue_page(ResourcePageRequest::new(64, 10, "64", None)));

        let Some(InteractiveLibraryRead::Page(page)) = queue.take_interactive_read() else {
            panic!("first page request was not retained");
        };
        assert_eq!(page.offset, 0);
        assert_eq!(page.query, "0");
        assert!(queue.take_interactive_read().is_some());
    }

    #[test]
    fn identical_revision_reads_share_one_read_independent_from_committed_mutations() {
        let mut queue = PendingLibraryWork::<u8>::with_limits(8, 2, 2);
        let (first_sender, first_receiver) = engine::responder::channel();
        let (joined_sender, joined_receiver) = engine::responder::channel();
        let (wider_sender, wider_receiver) = engine::responder::channel();
        let first_request =
            ResourceRevisionRequest::new(test_id::<ResourceId>("resource"), 0, first_sender);
        assert_eq!(first_request.limit(), 1);
        assert!(queue.enqueue_resource_revisions(first_request));
        assert!(
            queue.enqueue_resource_revisions(ResourceRevisionRequest::new(
                test_id::<ResourceId>("resource"),
                1,
                joined_sender,
            ))
        );
        assert!(
            queue.enqueue_resource_revisions(ResourceRevisionRequest::new(
                test_id::<ResourceId>("resource"),
                usize::MAX,
                wider_sender,
            ))
        );
        assert!(first_receiver.try_recv().is_none());
        for mutation in 0..6 {
            assert!(queue.enqueue_mutation(mutation));
        }
        let Some(InteractiveLibraryRead::ResourceRevisions(request)) =
            queue.take_interactive_read()
        else {
            panic!("bounded revision work was not retained");
        };
        let (resource_id, limit, responders) = request.into_parts();
        assert_eq!((resource_id.as_str(), limit), ("resource", 1));
        responders.respond(Ok(Vec::new()));
        assert_eq!(first_receiver.try_recv(), Some(Ok(Vec::new())));
        assert_eq!(joined_receiver.try_recv(), Some(Ok(Vec::new())));
        assert!(wider_receiver.try_recv().is_none());
        let Some(InteractiveLibraryRead::ResourceRevisions(request)) =
            queue.take_interactive_read()
        else {
            panic!("a wider revision read was not kept as its own read");
        };
        assert_eq!(request.limit(), MAX_RESOURCE_REVISION_PAGE_SIZE);
        for expected in 0..6 {
            assert!(matches!(
                queue.take_serialized_write(),
                Some(SerializedLibraryWrite::Mutation(actual)) if actual == expected
            ));
        }
    }

    #[test]
    fn keyed_reads_refuse_new_identities_beyond_their_bound() {
        let mut queue = PendingLibraryWork::<u8>::with_limits(1, 1, 1);
        let (first_sender, _first_receiver) = engine::responder::channel();
        let (second_sender, _second_receiver) = engine::responder::channel();
        assert!(
            queue.enqueue_resource_draft_read(ResourceDraftReadRequest::new(
                test_id::<ResourceId>("first"),
                first_sender,
            ))
        );
        assert!(
            !queue.enqueue_resource_draft_read(ResourceDraftReadRequest::new(
                test_id::<ResourceId>("second"),
                second_sender,
            ))
        );
        let Some(InteractiveLibraryRead::ResourceDraft(request)) = queue.take_interactive_read()
        else {
            panic!("admitted draft read was not retained");
        };
        assert_eq!(request.resource_id().as_str(), "first");
        assert!(queue.take_interactive_read().is_none());
    }

    #[test]
    fn draft_reads_share_one_read_and_draft_writes_are_latest_wins_per_draft() {
        let mut queue = PendingLibraryWork::<u8>::with_limits(2, 2, 2);
        let (first_read_sender, first_read_receiver) = engine::responder::channel();
        let (second_read_sender, second_read_receiver) = engine::responder::channel();
        assert!(
            queue.enqueue_resource_draft_read(ResourceDraftReadRequest::new(
                test_id::<ResourceId>("resource"),
                first_read_sender,
            ))
        );
        assert!(
            queue.enqueue_resource_draft_read(ResourceDraftReadRequest::new(
                test_id::<ResourceId>("resource"),
                second_read_sender,
            ))
        );
        assert!(first_read_receiver.try_recv().is_none());

        let (first_write_sender, first_write_receiver) = engine::responder::channel();
        let (second_write_sender, _second_write_receiver) = engine::responder::channel();
        assert!(
            queue.enqueue_resource_draft_write(ResourceDraftWriteRequest::persist(
                resource_draft("resource", "draft", 1, "first"),
                first_write_sender,
            ))
        );
        assert!(
            queue.enqueue_resource_draft_write(ResourceDraftWriteRequest::persist(
                resource_draft("resource", "draft", 2, "second"),
                second_write_sender,
            ))
        );
        assert!(matches!(
            first_write_receiver.try_recv(),
            Some(Err(RequestError::Superseded))
        ));

        let Some(SerializedLibraryWrite::ResourceDraft(ResourceDraftWriteRequest::Persist {
            draft,
            ..
        })) = queue.take_serialized_write()
        else {
            panic!("latest draft persist was not retained");
        };
        assert_eq!(draft.generation().value(), 2);
        assert_eq!(draft.content(), "second");
        let Some(InteractiveLibraryRead::ResourceDraft(read)) = queue.take_interactive_read()
        else {
            panic!("the draft read was not retained");
        };
        let (_, responders) = read.into_parts();
        responders.respond(Ok(None));
        assert_eq!(first_read_receiver.try_recv(), Some(Ok(None)));
        assert_eq!(second_read_receiver.try_recv(), Some(Ok(None)));
        assert!(queue.take_interactive_read().is_none());
    }

    #[test]
    fn clear_supersedes_pending_persist_without_reordering_committed_mutation() {
        let mut queue = PendingLibraryWork::<&str>::with_limits(2, 2, 2);
        let (persist_sender, persist_receiver) = engine::responder::channel();
        let (clear_sender, _clear_receiver) = engine::responder::channel();
        assert!(
            queue.enqueue_resource_draft_write(ResourceDraftWriteRequest::persist(
                resource_draft("resource", "draft", 1, "pending"),
                persist_sender,
            ))
        );
        assert!(queue.enqueue_mutation("commit"));
        assert!(
            queue.enqueue_resource_draft_write(ResourceDraftWriteRequest::clear(
                test_id::<ResourceId>("resource"),
                test_id::<DraftId>("draft"),
                clear_sender,
            ))
        );

        assert!(matches!(
            persist_receiver.try_recv(),
            Some(Err(RequestError::Superseded))
        ));
        assert!(matches!(
            queue.take_serialized_write(),
            Some(SerializedLibraryWrite::Mutation("commit"))
        ));
        let Some(SerializedLibraryWrite::ResourceDraft(ResourceDraftWriteRequest::Clear {
            key,
            ..
        })) = queue.take_serialized_write()
        else {
            panic!("draft clear was not retained after the commit");
        };
        assert_eq!(key.resource_id().as_str(), "resource");
        assert_eq!(key.draft_id().as_str(), "draft");
    }

    #[test]
    fn deletion_plan_requests_join_the_same_read_and_keep_other_members_apart() {
        let mut queue = queue::<u8>(2);
        let (first_sender, first_receiver) = engine::responder::channel();
        let (second_sender, second_receiver) = engine::responder::channel();
        let (again_sender, again_receiver) = engine::responder::channel();
        let first = vec![(
            test_id::<ResourceId>("first"),
            precondition("first-head", "first-digest"),
        )];
        let second = vec![
            (
                test_id::<ResourceId>("second"),
                precondition("second-head", "second-digest"),
            ),
            (
                test_id::<ResourceId>("third"),
                precondition("third-head", "third-digest"),
            ),
        ];
        for (members, sender) in [
            (first.clone(), first_sender),
            (second.clone(), second_sender),
            (first.clone(), again_sender),
        ] {
            assert!(
                queue.enqueue_resource_deletion_plans(ResourceDeletionPlansRequest::new(
                    members, sender,
                ))
            );
        }
        let Some(InteractiveLibraryRead::ResourceDeletionPlans(request)) =
            queue.take_interactive_read()
        else {
            panic!("the first deletion plans were not queued");
        };
        let (members, responders) = request.into_parts();
        assert_eq!(members, first);
        responders.respond(Ok(Vec::new()));
        assert_eq!(first_receiver.try_recv(), Some(Ok(Vec::new())));
        assert_eq!(again_receiver.try_recv(), Some(Ok(Vec::new())));
        assert!(second_receiver.try_recv().is_none());
        let Some(InteractiveLibraryRead::ResourceDeletionPlans(request)) =
            queue.take_interactive_read()
        else {
            panic!("other members' plans were not kept as their own read");
        };
        assert_eq!(request.members(), second.as_slice());
    }

    #[test]
    fn a_read_answers_a_bounded_number_of_callers_and_reads() {
        let mut queue = queue::<u8>(1);
        let mut receivers = Vec::new();
        for _ in 0..MAX_CALLERS_PER_READ {
            let (sender, receiver) = engine::responder::channel();
            assert!(queue.enqueue_resource_heads(ResourceHeadsRequest::new(
                vec![test_id::<ResourceId>("member")],
                sender,
            )));
            receivers.push(receiver);
        }
        let (sender, _refused) = engine::responder::channel();
        assert!(!queue.enqueue_resource_heads(ResourceHeadsRequest::new(
            vec![test_id::<ResourceId>("member")],
            sender,
        )));
        let (sender, _other) = engine::responder::channel();
        assert!(!queue.enqueue_resource_heads(ResourceHeadsRequest::new(
            vec![test_id::<ResourceId>("other")],
            sender,
        )));
        let Some(InteractiveLibraryRead::ResourceHeads(request)) = queue.take_interactive_read()
        else {
            panic!("the heads read was not queued");
        };
        request.into_parts().1.respond(Ok(Vec::new()));
        assert!(
            receivers
                .iter()
                .all(|receiver| receiver.try_recv() == Some(Ok(Vec::new())))
        );
        assert!(queue.take_interactive_read().is_none());
    }

    #[test]
    fn activity_requests_coalesce_to_full_scan_and_are_latest_wins() {
        let mut queue = queue::<u8>(1);
        queue.enqueue_activity(ActivityScanRequest::dirty_harnesses([
            domain::harness::HarnessId::Codex,
        ]));
        queue.enqueue_activity(ActivityScanRequest::full_scan());
        assert!(matches!(
            queue.take_background_maintenance(),
            Some(BackgroundLibraryMaintenance::Activity(request)) if request.is_full_scan()
        ));
    }

    #[test]
    fn coalesced_source_requests_union_dirty_roots_and_preserve_locality() {
        let mut queue = queue::<u8>(1);
        queue.enqueue_reconcile_with_sources(
            false,
            SourceRefreshRequest::dirty_roots(["/home/.cursor".into()]),
        );
        queue.enqueue_reconcile_with_sources(
            true,
            SourceRefreshRequest::dirty_roots(["/home/.codex".into()]),
        );
        assert!(queue.has_pending_sources());
        let Some(BackgroundLibraryMaintenance::Reconcile(request)) =
            queue.take_background_maintenance()
        else {
            panic!("coalesced source request was not retained");
        };
        assert!(request.refresh);
        assert!(request.sources);
        assert!(!request.source_request.full_scan);
        assert_eq!(
            request.source_request.dirty_roots,
            vec![
                std::path::PathBuf::from("/home/.codex"),
                std::path::PathBuf::from("/home/.cursor")
            ]
        );
    }
}
