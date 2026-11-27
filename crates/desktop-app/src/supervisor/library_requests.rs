//! Library-scoped query admission, snapshots, and command submission for `SupervisorHandle`.

use super::{LATEST_CHANNEL_CAPACITY, SupervisorHandle, subscriber_delivery};
use crate::diagnostics::{self, Milestone};
use crate::library_queries::{LibraryQueryKey, LibraryQueryStore};
use async_channel::Receiver;
use domain::identifiers::ResourceId;
use engine::ids::LibraryId;
use engine::{
    mutations::LibraryMutation,
    queries::ResourcePageRequest,
    responder::{self, Responder, Response},
};
use runtime::errors::{RequestQueue, SupervisorError};
use runtime::outcomes::LibraryMutationUpdate;
use runtime::scheduling::{self, LibraryScheduler, MutationRequest};

impl SupervisorHandle {
    pub(super) fn request_page(&self, library: &LibraryId, request: &ResourcePageRequest) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(registration) = state.libraries.get_mut(library) else {
            return false;
        };
        let key = LibraryQueryStore::resource_key(request);
        if registration
            .queries
            .page_ready::<engine::read_models::ResourcePage>(request)
        {
            subscriber_delivery::deliver_query_update(&mut state, library, &key);
            return true;
        }
        // Settling the mutation invalidates and delivers this key. Delivering it here would make
        // the window, which re-requests a stale key, ask again in a loop.
        if registration.mutations.has_pending() {
            registration.queries.retain_key(&key);
            return true;
        }
        let started = registration.queries.begin_key(&key);
        let enqueued = registration.scheduler.enqueue_page(request.clone());
        if !enqueued && started {
            let _ = registration
                .queries
                .fail_key(&key, SupervisorError::QueueFull(RequestQueue::Resource));
            subscriber_delivery::deliver_query_update(&mut state, library, &key);
        }
        enqueued
    }

    /// Reads the Library's shared query store, if it is registered.
    pub(super) fn with_queries<T>(
        &self,
        library: &LibraryId,
        read: impl FnOnce(&LibraryQueryStore) -> T,
    ) -> Option<T> {
        self.state
            .borrow()
            .libraries
            .get(library)
            .map(|registration| read(&registration.queries))
    }

    /// Requests an indexed refresh for a registered library.
    #[must_use]
    pub fn request_refresh(&self, library: &LibraryId) -> bool {
        let _span = scheduling::observation_span("refresh", Some(library)).entered();
        let mut state = self.state.borrow_mut();
        state.invalidate_resource_queries(library, true);
        state
            .libraries
            .get(library)
            .is_some_and(|registration| registration.scheduler.enqueue_reconcile(true, false))
    }

    /// Admits one request whose typed result answers through a one-shot responder. `None` when
    /// the Library is not registered or its lane refused the request.
    pub(super) fn respond<T, E>(
        &self,
        library: &LibraryId,
        enqueue: impl FnOnce(&LibraryScheduler, Responder<T, E>) -> bool,
    ) -> Option<Response<T, E>> {
        let (sender, receiver) = responder::channel();
        let state = self.state.borrow();
        enqueue(&state.libraries.get(library)?.scheduler, sender).then_some(receiver)
    }

    pub(super) fn submit_mutation(
        &self,
        library: &LibraryId,
        mutation: LibraryMutation,
    ) -> Option<Receiver<LibraryMutationUpdate>> {
        let (result_sender, result_receiver) = async_channel::bounded(LATEST_CHANNEL_CAPACITY);
        let mut state = self.state.borrow_mut();
        let invalidated_keys = {
            let registration = state.libraries.get_mut(library)?;
            let resource_id = targeted_resource(&mutation);
            let journal_id = if is_journaled(&mutation) {
                diagnostics::event(Milestone::ResourceMutationSubmitted);
                Some(registration.mutations.admit(resource_id.clone()).ok()?)
            } else {
                None
            };
            if !registration
                .scheduler
                .enqueue_mutation(MutationRequest::Library {
                    mutation,
                    result_sender,
                    journal_id,
                })
            {
                if let Some(journal_id) = journal_id
                    && let Err(error) = registration.mutations.complete(journal_id)
                {
                    tracing::warn!(
                        %error,
                        "Resource mutation journal could not record a rejection"
                    );
                }
                return None;
            }
            // Create and import have no existing identity to fence.
            if journal_id.is_some() {
                let ids = resource_id.into_iter().collect::<Vec<_>>();
                subscriber_delivery::invalidate_resource_ids(registration, Some(&ids))
            } else {
                Vec::new()
            }
        };
        for key in invalidated_keys {
            subscriber_delivery::deliver_query_update(&mut state, library, &key);
        }
        Some(result_receiver)
    }

    /// Admits one Prompt or Context read for `key`. A read the full content lane rejects fails
    /// the query it started so windows leave the loading state.
    pub(super) fn request_content_query(
        &self,
        library: &LibraryId,
        key: &LibraryQueryKey,
        queue: RequestQueue,
        enqueue: impl FnOnce(&LibraryScheduler) -> bool,
    ) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(registration) = state.libraries.get_mut(library) else {
            return false;
        };
        let started = registration.queries.begin_key(key);
        let enqueued = enqueue(&registration.scheduler);
        if !enqueued && started {
            let _ = registration
                .queries
                .fail_key(key, SupervisorError::QueueFull(queue));
            subscriber_delivery::deliver_query_update(&mut state, library, key);
        }
        enqueued
    }
}

/// Whether the Resource mutation journal tracks `mutation`.
const fn is_journaled(mutation: &LibraryMutation) -> bool {
    matches!(
        mutation,
        LibraryMutation::CreateResource { .. }
            | LibraryMutation::UpdateResource { .. }
            | LibraryMutation::ImportResource { .. }
            | LibraryMutation::DeleteResource { .. }
    )
}

/// The existing Resource a journaled mutation targets; create and import have none yet.
fn targeted_resource(mutation: &LibraryMutation) -> Option<ResourceId> {
    match mutation {
        LibraryMutation::UpdateResource { input, .. } => Some(input.id.clone()),
        LibraryMutation::DeleteResource { plan } => Some(plan.resource_id.clone()),
        _ => None,
    }
}
