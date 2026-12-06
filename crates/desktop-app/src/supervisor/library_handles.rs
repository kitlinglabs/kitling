//! Window- and host-facing handles that scope supervisor requests to one Library.

use super::{
    LibraryRegistrationHandle, LibraryRequestHandle, LibrarySubscription,
    subscriber_mailbox::SubscriberMailboxReceiver,
};
use crate::library_queries::{CachedQuery, CollectionPage, LibraryQueryKey, LibraryQueryStore};
use crate::pending_changes::PendingResources;
use crate::query_state::QuerySnapshot;
use async_channel::Receiver;
use domain::revision::ResourceRevision;
use domain::{
    draft::{ResourceDraft, ResourceDraftWriteOutcome},
    identifiers::{DraftId, ResourceId, RevisionId},
};
use engine::ids::LibraryId;
use engine::{
    content::ContentPageRequest,
    contexts::{
        ContextCommand, ContextDocumentPageRequest, ContextMutation, ContextMutationOutcome,
    },
    library_runtime::{
        DeletionPlanReplies, HeadReplies, ResourceDeletionPlansRequest, ResourceDraftReadRequest,
        ResourceDraftWriteRequest, ResourceHeadsRequest, ResourceRevisionRequest,
        RevisionFilesRequest,
    },
    mutations::LibraryMutation,
    operation::Actor,
    prompts::{PromptCommand, PromptMutation, PromptMutationOutcome},
    queries::ResourcePageRequest,
    read_models::RevisionFiles,
    responder::Response,
    usage::ActivityScanRequest,
};
use runtime::errors::{RequestQueue, SupervisorError};
use runtime::outcomes::LibraryMutationUpdate;
use runtime::scheduling::{self, MutationRequest};
use std::sync::Arc;

impl LibraryRequestHandle {
    /// The stable identity of the Library this handle reads.
    #[must_use]
    pub const fn library_id(&self) -> &LibraryId {
        &self.library
    }

    /// Reads the newest recoverable local draft for one Resource.
    #[must_use]
    pub fn request_resource_draft(
        &self,
        resource_id: ResourceId,
    ) -> Option<Response<Option<ResourceDraft>>> {
        self.handle.respond(&self.library, |scheduler, sender| {
            scheduler
                .enqueue_resource_draft_read(ResourceDraftReadRequest::new(resource_id, sender))
        })
    }

    /// Reads a bounded newest-first immutable revision page without publishing global state.
    #[must_use]
    pub fn request_resource_revisions(
        &self,
        resource_id: ResourceId,
        limit: usize,
    ) -> Option<Response<Vec<ResourceRevision>>> {
        self.handle.respond(&self.library, |scheduler, sender| {
            scheduler.enqueue_resource_revisions(ResourceRevisionRequest::new(
                resource_id,
                limit,
                sender,
            ))
        })
    }

    /// [`Self::request_resource_revisions`] with the unpublished attempts and saved harness copies
    /// among the versions, each marked: what the version history lists.
    #[must_use]
    pub fn request_resource_history(
        &self,
        resource_id: ResourceId,
        limit: usize,
    ) -> Option<Response<Vec<ResourceRevision>>> {
        self.handle.respond(&self.library, |scheduler, sender| {
            scheduler.enqueue_resource_revisions(
                ResourceRevisionRequest::new(resource_id, limit, sender).including_unpublished(),
            )
        })
    }

    /// Reads the verified files of one revision so it can be diffed against the head.
    #[must_use]
    pub fn request_revision_files(
        &self,
        resource_id: ResourceId,
        revision_id: RevisionId,
    ) -> Option<Response<RevisionFiles>> {
        self.handle.respond(&self.library, |scheduler, sender| {
            scheduler.enqueue_revision_files(RevisionFilesRequest::new(
                resource_id,
                revision_id,
                sender,
            ))
        })
    }

    /// Persists one validated local-only draft through the keyed latest-wins scheduler lane.
    #[must_use]
    pub fn persist_resource_draft(
        &self,
        draft: ResourceDraft,
    ) -> Option<Response<ResourceDraftWriteOutcome>> {
        self.handle.respond(&self.library, |scheduler, sender| {
            scheduler
                .enqueue_resource_draft_write(ResourceDraftWriteRequest::persist(draft, sender))
        })
    }

    /// Clears one draft idempotently after Save or explicit discard.
    #[must_use]
    pub fn clear_resource_draft(
        &self,
        resource_id: ResourceId,
        draft_id: DraftId,
    ) -> Option<Response<()>> {
        self.handle.respond(&self.library, |scheduler, sender| {
            scheduler.enqueue_resource_draft_write(ResourceDraftWriteRequest::clear(
                resource_id,
                draft_id,
                sender,
            ))
        })
    }

    fn with_queries<T>(&self, read: impl FnOnce(&LibraryQueryStore) -> T) -> Option<T> {
        self.handle.with_queries(&self.library, read)
    }

    /// The retained `T` for `key`, sharing its payload. `None` once the Library is gone.
    #[must_use]
    pub fn snapshot<T: CachedQuery>(&self, key: &LibraryQueryKey) -> Option<QuerySnapshot<Arc<T>>> {
        self.with_queries(|queries| queries.snapshot::<T>(key))
    }

    /// The retained collection page for `request`, cut to its window.
    pub fn page_snapshot_for_request<P: CollectionPage>(
        &self,
        request: &P::Request,
    ) -> Option<QuerySnapshot<Arc<P>>> {
        self.with_queries(|queries| queries.page_snapshot_for_request::<P>(request))
    }

    /// Whether the retained page is current and serves `request`, without copying it.
    pub fn page_ready<P: CollectionPage>(&self, request: &P::Request) -> bool {
        self.with_queries(|queries| queries.page_ready::<P>(request))
            .unwrap_or(false)
    }

    #[must_use]
    pub fn request_prompt_page(&self, request: &ContentPageRequest) -> bool {
        self.handle.request_content_query(
            &self.library,
            &LibraryQueryStore::prompt_key(request),
            RequestQueue::Prompt,
            |scheduler| {
                scheduler.enqueue_prompt_command(
                    self.subscriber,
                    PromptCommand::ReadPage(request.clone()),
                )
            },
        )
    }

    #[must_use]
    pub fn request_prompt_detail(&self, id: &domain::identifiers::PromptId) -> bool {
        self.handle.request_content_query(
            &self.library,
            &LibraryQueryKey::PromptDetail(id.as_str().to_owned()),
            RequestQueue::Prompt,
            |scheduler| {
                scheduler
                    .enqueue_prompt_command(self.subscriber, PromptCommand::Read { id: id.clone() })
            },
        )
    }

    #[must_use]
    pub fn request_context_collections(&self, request: &ContentPageRequest) -> bool {
        self.handle.request_content_query(
            &self.library,
            &LibraryQueryStore::context_key(request),
            RequestQueue::Context,
            |scheduler| {
                scheduler.enqueue_context_command(
                    self.subscriber,
                    ContextCommand::ReadCollections(request.clone()),
                )
            },
        )
    }

    #[must_use]
    pub fn request_context_documents(&self, request: &ContextDocumentPageRequest) -> bool {
        self.handle.request_content_query(
            &self.library,
            &LibraryQueryStore::context_documents_key(request),
            RequestQueue::Context,
            |scheduler| {
                scheduler.enqueue_context_command(
                    self.subscriber,
                    ContextCommand::ReadDocuments(request.clone()),
                )
            },
        )
    }

    pub fn request_context_document(&self, id: impl Into<String>) -> bool {
        let id = id.into();
        self.handle.request_content_query(
            &self.library,
            &LibraryQueryKey::ContextDocument(id.clone()),
            RequestQueue::Context,
            |scheduler| {
                scheduler
                    .enqueue_context_command(self.subscriber, ContextCommand::ReadDocument { id })
            },
        )
    }

    /// Requests one Context with its note summaries and file references.
    pub fn request_context_collection(&self, id: impl Into<String>) -> bool {
        let id = id.into();
        self.handle.request_content_query(
            &self.library,
            &LibraryQueryKey::ContextCollectionDetail(id.clone()),
            RequestQueue::Context,
            |scheduler| {
                scheduler
                    .enqueue_context_command(self.subscriber, ContextCommand::ReadCollection { id })
            },
        )
    }

    /// Requests one Context rendered for loading, which reads its files' current status.
    pub fn request_context_render(&self, id: impl Into<String>) -> bool {
        let id = id.into();
        self.handle.request_content_query(
            &self.library,
            &LibraryQueryKey::ContextRendered(id.clone()),
            RequestQueue::Context,
            |scheduler| {
                scheduler.enqueue_context_command(self.subscriber, ContextCommand::Render { id })
            },
        )
    }

    #[must_use]
    pub fn mutate_prompt(
        &self,
        mutation: PromptMutation,
    ) -> Option<Response<PromptMutationOutcome, SupervisorError>> {
        self.handle
            .respond(&self.library, |scheduler, result_sender| {
                scheduler.enqueue_mutation(MutationRequest::Prompt {
                    mutation,
                    actor: Actor::app(),
                    result_sender,
                })
            })
    }

    #[must_use]
    pub fn mutate_context(
        &self,
        mutation: ContextMutation,
    ) -> Option<Response<ContextMutationOutcome, SupervisorError>> {
        self.handle
            .respond(&self.library, |scheduler, result_sender| {
                scheduler.enqueue_mutation(MutationRequest::Context {
                    mutation,
                    actor: Actor::app(),
                    result_sender,
                })
            })
    }
}
impl LibraryRegistrationHandle {
    #[must_use]
    pub const fn library(&self) -> &LibraryId {
        &self.library
    }

    pub fn unregister(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.handle
            .unregister_library(&self.library, self.subscriber);
    }
}
impl LibrarySubscription {
    /// The stable identity of the subscribed library.
    #[must_use]
    pub const fn library_id(&self) -> &LibraryId {
        &self.library
    }

    pub fn source_check_progress(&self) -> scheduling::SourceCheckProgress {
        self.handle
            .state
            .borrow()
            .libraries
            .get(&self.library)
            .map_or_else(scheduling::SourceCheckProgress::default, |registration| {
                registration.scheduler.source_check_progress()
            })
    }

    #[must_use]
    pub fn request_handle(&self) -> LibraryRequestHandle {
        LibraryRequestHandle {
            handle: self.handle.clone(),
            library: self.library.clone(),
            subscriber: self.subscriber,
        }
    }

    /// Clones the subscription's mailbox receiver. The window session and the menu-bar host are
    /// the only callers, so receiver ownership and task cancellation stay together at the UI
    /// boundary.
    #[must_use]
    pub fn mailbox(&self) -> SubscriberMailboxReceiver {
        self.mailbox.clone()
    }

    pub(crate) fn registration_handle(&self) -> LibraryRegistrationHandle {
        self.registration.clone()
    }

    /// Requests a bounded resource page for this library.
    #[must_use]
    pub fn request_page(&self, request: &ResourcePageRequest) -> bool {
        self.handle.request_page(&self.library, request)
    }

    /// The retained detail of `resource_id`, sharing its payload.
    pub(crate) fn resource_detail_snapshot(
        &self,
        resource_id: &ResourceId,
    ) -> Option<QuerySnapshot<Arc<engine::read_models::ResourceDetail>>> {
        self.handle.with_queries(&self.library, |queries| {
            queries.snapshot::<engine::read_models::ResourceDetail>(
                &LibraryQueryKey::ResourceDetail(resource_id.clone()),
            )
        })
    }

    /// The changes to Resources in flight on this Library, as every window overlays them.
    #[must_use]
    pub fn pending_changes(&self) -> Arc<PendingResources> {
        self.handle
            .state
            .borrow()
            .libraries
            .get(&self.library)
            .map_or_default(|registration| registration.changes.snapshot())
    }

    /// Records the Resource page this subscriber's window shows: a change settles only once the
    /// shown page has been read again after it.
    pub(crate) fn show_resource_page(&self, key: LibraryQueryKey) {
        let mut state = self.handle.state.borrow_mut();
        if let Some(mailbox) = state
            .libraries
            .get_mut(&self.library)
            .and_then(|registration| registration.subscribers.get_mut(&self.subscriber))
        {
            mailbox.shown_page = Some(key);
        }
        super::subscriber_delivery::settle_caught_up_changes(&mut state, &self.library);
    }

    /// Records the Resource detail this subscriber's window shows, so the supervisor re-reads
    /// it, and only it, when it goes stale.
    pub(crate) fn show_resource_detail(&self, resource_id: ResourceId) {
        if let Some(mailbox) = self
            .handle
            .state
            .borrow_mut()
            .libraries
            .get_mut(&self.library)
            .and_then(|registration| registration.subscribers.get_mut(&self.subscriber))
        {
            mailbox.shown_resource = Some(resource_id);
        }
    }

    /// Requests a compact indexed refresh without hydrating the full Library snapshot.
    #[must_use]
    pub fn request_refresh(&self) -> bool {
        self.handle.request_refresh(&self.library)
    }

    /// Requests one explicit bounded local activity scan across enabled harness usage sources.
    #[must_use]
    pub fn request_activity_scan(&self) -> bool {
        let _span = scheduling::observation_span("activity", Some(&self.library)).entered();
        self.handle
            .state
            .borrow()
            .libraries
            .get(&self.library)
            .is_some_and(|registration| {
                registration
                    .scheduler
                    .enqueue_activity(ActivityScanRequest::full_scan())
            })
    }

    /// Starts nonessential initial observations after the first Resource page is visible.
    #[must_use]
    pub fn request_initial_background_work(&self) -> bool {
        self.handle
            .state
            .borrow()
            .request_initial_background_work(&self.library)
    }

    /// Requests an explicit indexed and native-source reconciliation even when automatic source
    /// watching is disabled.
    #[must_use]
    pub fn request_source_refresh(&self) -> bool {
        self.handle
            .state
            .borrow_mut()
            .request_source_refresh(&self.library)
    }

    /// Requests one verified resource detail read for this library.
    #[must_use]
    pub fn request_resource(&self, resource_id: ResourceId) -> bool {
        self.handle
            .state
            .borrow()
            .libraries
            .get(&self.library)
            .is_some_and(|registration| {
                !registration.changes.is_writing(&resource_id)
                    && registration.scheduler.enqueue_resource(resource_id)
            })
    }

    /// Requests the read-only, generation-checked deletion plans of `members` (each at its
    /// precondition) in one request, answered in member order with a plan or failure each.
    #[must_use]
    pub fn request_resource_deletion_plans(
        &self,
        members: Vec<(ResourceId, domain::lineage::Precondition)>,
    ) -> Option<Response<DeletionPlanReplies>> {
        #[cfg(any(test, feature = "test-support"))]
        self.deletion_plan_requests
            .set(self.deletion_plan_requests.get() + 1);
        self.handle.respond(&self.library, |scheduler, sender| {
            scheduler
                .enqueue_resource_deletion_plans(ResourceDeletionPlansRequest::new(members, sender))
        })
    }

    /// How many deletion plan requests this subscription has sent.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn deletion_plan_requests(&self) -> usize {
        self.deletion_plan_requests.get()
    }

    /// Requests the heads of `resource_ids` in one request, answered in order with a head (or
    /// none, for one that is gone) or failure each.
    #[must_use]
    pub fn request_resource_heads(
        &self,
        resource_ids: Vec<ResourceId>,
    ) -> Option<Response<HeadReplies>> {
        #[cfg(any(test, feature = "test-support"))]
        self.head_requests.set(self.head_requests.get() + 1);
        self.handle.respond(&self.library, |scheduler, sender| {
            scheduler.enqueue_resource_heads(ResourceHeadsRequest::new(resource_ids, sender))
        })
    }

    /// How many heads requests this subscription has sent.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn head_requests(&self) -> usize {
        self.head_requests.get()
    }

    /// Submits a typed mutation to the library's serialized engine lane.
    pub(crate) fn submit_mutation(
        &self,
        mutation: LibraryMutation,
    ) -> Option<Receiver<LibraryMutationUpdate>> {
        self.handle.submit_mutation(&self.library, mutation)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn unregister(self) {
        self.registration.unregister();
    }
}

impl Drop for LibrarySubscription {
    fn drop(&mut self) {
        self.handle.unsubscribe(&self.library, self.subscriber);
    }
}
