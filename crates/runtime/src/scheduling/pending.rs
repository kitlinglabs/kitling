//! Pending Library work: plain queue state owned by the scheduler mailbox.
//!
//! Everything here is mutated only under the mailbox's one lock. User mutations keep FIFO order;
//! draft, revision and detail reads coalesce per identity; maintenance coalesces into one
//! reconcile and one activity request.

use std::{
    collections::{HashMap, VecDeque},
    hash::Hash,
};

use domain::identifiers::{DraftId, ResourceId, RevisionId};
use engine::{
    library_runtime::{
        BackgroundLibraryMaintenance, InteractiveLibraryRead, ReconcileRequest,
        ResourceDeletionPlansRequest, ResourceDraftReadRequest, ResourceDraftWriteRequest,
        ResourceHeadsRequest, ResourceRevisionRequest, RevisionFilesRequest,
        SerializedLibraryWrite, SourceRefreshRequest,
    },
    queries::ResourcePageRequest,
    usage::ActivityScanRequest,
};

const MAX_PENDING_QUERY_READS: usize = 64;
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

/// Keyed latest-wins requests served in first-admission order.
struct LatestByKey<K, V> {
    requests: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K, V> Default for LatestByKey<K, V> {
    fn default() -> Self {
        Self {
            requests: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<K: Hash + Eq + Clone, V> LatestByKey<K, V> {
    /// Replaces a pending request for `key`, superseding the replaced one; refuses a new key once
    /// `bound` identities are pending.
    fn admit(&mut self, key: K, request: V, bound: usize, supersede: impl FnOnce(V)) -> bool {
        if let Some(previous) = self.requests.insert(key.clone(), request) {
            supersede(previous);
            return true;
        }
        if self.requests.len() > bound {
            self.requests.remove(&key);
            return false;
        }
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

impl<K: Hash + Eq + Clone> LatestByKey<K, ()> {
    /// The oldest pending identity of a queue whose key is the whole request.
    fn pop_key(&mut self) -> Option<K> {
        self.pop_entry().map(|(key, ())| key)
    }
}

/// Every class of queued work for one Library, bounded per class.
pub(super) struct PendingLibraryWork<M> {
    maintenance: MaintenanceSlots,
    pages: LatestByKey<ResourcePageRequest, ()>,
    resources: LatestByKey<ResourceId, ()>,
    revision_reads: LatestByKey<ResourceId, ResourceRevisionRequest>,
    revision_file_reads: LatestByKey<(ResourceId, RevisionId), RevisionFilesRequest>,
    draft_reads: LatestByKey<ResourceId, ResourceDraftReadRequest>,
    draft_writes: LatestByKey<(ResourceId, DraftId), ResourceDraftWriteRequest>,
    /// One Delete sheet's plans at a time: a newer request replaces a waiting one.
    deletion_plans: Option<ResourceDeletionPlansRequest>,
    /// One read of several Resources' heads at a time: a newer request replaces a waiting one.
    heads: Option<ResourceHeadsRequest>,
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
            pages: LatestByKey::default(),
            resources: LatestByKey::default(),
            revision_reads: LatestByKey::default(),
            revision_file_reads: LatestByKey::default(),
            draft_reads: LatestByKey::default(),
            draft_writes: LatestByKey::default(),
            deletion_plans: None,
            heads: None,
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
    pub(super) fn enqueue_page(&mut self, request: ResourcePageRequest) -> bool {
        self.pages.admit(request, (), MAX_PENDING_QUERY_READS, drop)
    }

    /// Coalesces only an identical detail identity; details for independent Resources remain
    /// schedulable together.
    pub(super) fn enqueue_resource(&mut self, resource_id: ResourceId) -> bool {
        self.resources
            .admit(resource_id, (), MAX_PENDING_QUERY_READS, drop)
    }

    /// Replaces a pending revision read for the same Resource with the newest request.
    pub(super) fn enqueue_resource_revisions(&mut self, request: ResourceRevisionRequest) -> bool {
        let key = request.resource_id().clone();
        self.revision_reads.admit(
            key,
            request,
            self.max_pending_keyed_reads,
            ResourceRevisionRequest::supersede,
        )
    }

    /// Replaces a pending read of the same revision's files with the newest request.
    pub(super) fn enqueue_revision_files(&mut self, request: RevisionFilesRequest) -> bool {
        let key = request.key();
        self.revision_file_reads.admit(
            key,
            request,
            self.max_pending_keyed_reads,
            RevisionFilesRequest::supersede,
        )
    }

    /// Replaces a pending draft read for the same Resource with the newest request.
    pub(super) fn enqueue_resource_draft_read(
        &mut self,
        request: ResourceDraftReadRequest,
    ) -> bool {
        let key = request.resource_id().clone();
        self.draft_reads.admit(
            key,
            request,
            self.max_pending_keyed_reads,
            ResourceDraftReadRequest::supersede,
        )
    }

    /// Replaces a pending persist or clear for the same Resource and draft identity.
    pub(super) fn enqueue_resource_draft_write(
        &mut self,
        request: ResourceDraftWriteRequest,
    ) -> bool {
        let key = request.key();
        let key = (key.resource_id().clone(), key.draft_id().clone());
        self.draft_writes.admit(
            key,
            request,
            self.max_pending_drafts,
            ResourceDraftWriteRequest::supersede,
        )
    }

    /// Replaces a pending deletion plans request and completes the replaced response safely.
    pub(super) fn enqueue_resource_deletion_plans(
        &mut self,
        request: ResourceDeletionPlansRequest,
    ) {
        if let Some(previous) = self.deletion_plans.replace(request) {
            previous.supersede();
        }
    }

    /// Replaces a pending heads request and completes the replaced response safely.
    pub(super) fn enqueue_resource_heads(&mut self, request: ResourceHeadsRequest) {
        if let Some(previous) = self.heads.replace(request) {
            previous.supersede();
        }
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
                    .take()
                    .map(InteractiveLibraryRead::ResourceDeletionPlans),
                5 => self
                    .revision_file_reads
                    .pop()
                    .map(InteractiveLibraryRead::RevisionFiles),
                6 => self.heads.take().map(InteractiveLibraryRead::ResourceHeads),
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
    fn revision_reads_are_bounded_latest_wins_and_independent_from_committed_mutations() {
        let mut queue = PendingLibraryWork::<u8>::with_limits(8, 2, 2);
        let (first_sender, first_receiver) = engine::responder::channel();
        let (latest_sender, latest_receiver) = engine::responder::channel();
        let first_request =
            ResourceRevisionRequest::new(test_id::<ResourceId>("resource"), 0, first_sender);
        assert_eq!(first_request.limit(), 1);
        assert!(queue.enqueue_resource_revisions(first_request));
        assert!(
            queue.enqueue_resource_revisions(ResourceRevisionRequest::new(
                test_id::<ResourceId>("resource"),
                usize::MAX,
                latest_sender,
            ))
        );
        assert!(matches!(
            first_receiver.try_recv(),
            Some(Err(RequestError::Superseded))
        ));
        for mutation in 0..6 {
            assert!(queue.enqueue_mutation(mutation));
        }
        let Some(InteractiveLibraryRead::ResourceRevisions(request)) =
            queue.take_interactive_read()
        else {
            panic!("bounded revision work was not retained");
        };
        let (resource_id, limit, _responder) = request.into_parts();
        assert_eq!(resource_id.as_str(), "resource");
        assert_eq!(limit, MAX_RESOURCE_REVISION_PAGE_SIZE);
        assert!(latest_receiver.try_recv().is_none());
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
    fn draft_reads_and_writes_are_latest_wins_per_identity() {
        let mut queue = PendingLibraryWork::<u8>::with_limits(2, 2, 2);
        let (first_read_sender, first_read_receiver) = engine::responder::channel();
        let (second_read_sender, _second_read_receiver) = engine::responder::channel();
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
        assert!(matches!(
            first_read_receiver.try_recv(),
            Some(Err(RequestError::Superseded))
        ));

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
        assert!(matches!(
            queue.take_interactive_read(),
            Some(InteractiveLibraryRead::ResourceDraft(_))
        ));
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
    fn deletion_plan_requests_are_latest_wins_and_complete_the_replaced_response() {
        let mut queue = queue::<u8>(2);
        let (first_sender, first_receiver) = engine::responder::channel();
        let (second_sender, _second_receiver) = engine::responder::channel();
        queue.enqueue_resource_deletion_plans(ResourceDeletionPlansRequest::new(
            vec![(
                test_id::<ResourceId>("first"),
                precondition("first-head", "first-digest"),
            )],
            first_sender,
        ));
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
        queue.enqueue_resource_deletion_plans(ResourceDeletionPlansRequest::new(
            second.clone(),
            second_sender,
        ));
        assert!(matches!(
            first_receiver.try_recv(),
            Some(Err(RequestError::Superseded))
        ));
        let Some(InteractiveLibraryRead::ResourceDeletionPlans(request)) =
            queue.take_interactive_read()
        else {
            panic!("latest deletion plans were not queued");
        };
        let (members, _) = request.into_parts();
        assert_eq!(members, second);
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
