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
    contexts::{ContextCommand, ContextMutation, ContextMutationOutcome},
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
    #[must_use]
    pub const fn library_id(&self) -> &LibraryId {
        &self.library
    }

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

    #[must_use]
    pub fn snapshot<T: CachedQuery>(&self, key: &LibraryQueryKey) -> Option<QuerySnapshot<Arc<T>>> {
        self.with_queries(|queries| queries.snapshot::<T>(key))
    }

    pub fn page_snapshot_for_request<P: CollectionPage>(
        &self,
        request: &P::Request,
    ) -> Option<QuerySnapshot<Arc<P>>> {
        self.with_queries(|queries| queries.page_snapshot_for_request::<P>(request))
    }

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

    /// A window became active: something may have been committed, or changed, while it was not.
    pub fn window_activated(&self, cx: &gpui::App) {
        self.handle.read_all_project_changes(&self.library, cx);
    }

    #[must_use]
    pub fn request_handle(&self) -> LibraryRequestHandle {
        LibraryRequestHandle {
            handle: self.handle.clone(),
            library: self.library.clone(),
            subscriber: self.subscriber,
        }
    }

    /// The window session and the menu-bar host are the only callers, so receiver ownership and
    /// task cancellation stay together at the UI boundary.
    #[must_use]
    pub fn mailbox(&self) -> SubscriberMailboxReceiver {
        self.mailbox.clone()
    }

    pub(crate) fn registration_handle(&self) -> LibraryRegistrationHandle {
        self.registration.clone()
    }

    #[must_use]
    pub fn request_page(&self, request: &ResourcePageRequest) -> bool {
        self.handle.request_page(&self.library, request)
    }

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

    #[must_use]
    pub fn pending_changes(&self) -> Arc<PendingResources> {
        self.handle
            .state
            .borrow()
            .libraries
            .get(&self.library)
            .map_or_default(|registration| registration.changes.snapshot())
    }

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

    pub(crate) fn clear_resource_detail(&self) {
        if let Some(mailbox) = self
            .handle
            .state
            .borrow_mut()
            .libraries
            .get_mut(&self.library)
            .and_then(|registration| registration.subscribers.get_mut(&self.subscriber))
        {
            mailbox.shown_resource = None;
        }
    }

    #[must_use]
    pub fn request_refresh(&self) -> bool {
        self.handle.request_refresh(&self.library)
    }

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

    #[must_use]
    pub fn request_initial_background_work(&self) -> bool {
        self.handle
            .state
            .borrow()
            .request_initial_background_work(&self.library)
    }

    #[must_use]
    pub fn request_source_refresh(&self) -> bool {
        self.handle
            .state
            .borrow_mut()
            .request_source_refresh(&self.library)
    }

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

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn deletion_plan_requests(&self) -> usize {
        self.deletion_plan_requests.get()
    }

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

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn head_requests(&self) -> usize {
        self.head_requests.get()
    }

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
