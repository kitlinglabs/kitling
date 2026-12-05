//! Library-scoped query admission, snapshots, and command submission for `SupervisorHandle`.

use super::{LATEST_CHANNEL_CAPACITY, SupervisorHandle, subscriber_delivery};
use crate::diagnostics::{self, Milestone};
use crate::library_queries::{LibraryQueryKey, LibraryQueryStore};
use crate::pending_changes::Expected;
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

    /// Admits `mutation` to the Library's write lane. A change to Resources is first admitted
    /// as a pending change, all or nothing over its Resources, and every window shows its
    /// expected result from here; `None` when it was refused (one of its Resources is busy) or
    /// the lane is full.
    pub(super) fn submit_mutation(
        &self,
        library: &LibraryId,
        mutation: LibraryMutation,
    ) -> Option<Receiver<LibraryMutationUpdate>> {
        let (result_sender, result_receiver) = async_channel::bounded(LATEST_CHANNEL_CAPACITY);
        let mut state = self.state.borrow_mut();
        let registration = state.libraries.get_mut(library)?;
        diagnostics::event(Milestone::ResourceMutationSubmitted);
        let change = match pending_change(&mutation) {
            Some((resources, expected)) => {
                let generation = registration.queries.status_generation();
                match registration
                    .changes
                    .request(resources, expected, generation)
                {
                    Ok(change) => Some(change),
                    Err(error) => {
                        tracing::debug!(%error, "a change to Resources was refused");
                        return None;
                    }
                }
            }
            None => None,
        };
        let enqueued = registration
            .scheduler
            .enqueue_mutation(MutationRequest::Library {
                mutation,
                result_sender,
                journal_id: change,
            });
        if let Some(change) = change {
            let moved = if enqueued {
                registration.changes.submitted(change)
            } else {
                registration.changes.failed(change).map(drop)
            };
            if let Err(error) = moved {
                tracing::warn!(%error, "a change to Resources could not move");
            }
            subscriber_delivery::post_pending_changes(registration);
        }
        enqueued.then_some(result_receiver)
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

/// The pending change a mutation a window submits makes: the existing Resources it changes (none
/// for a create or an import, which have none yet) and the result every view shows from the
/// click on. `None` for a mutation that changes no Resource this way.
fn pending_change(mutation: &LibraryMutation) -> Option<(Vec<ResourceId>, Expected)> {
    match mutation {
        LibraryMutation::CreateResource { .. } | LibraryMutation::ImportResource { .. } => {
            Some((Vec::new(), Expected::Written))
        }
        LibraryMutation::UpdateResource { input, .. } => {
            Some((vec![input.id.clone()], Expected::Written))
        }
        LibraryMutation::RemoveAvailability { plan } => {
            Some((vec![plan.resource_id.clone()], Expected::Written))
        }
        LibraryMutation::DeleteResource { plan } => {
            Some((vec![plan.resource_id.clone()], Expected::Deleted))
        }
        LibraryMutation::DeleteResources { plans } => Some((
            plans.iter().map(|plan| plan.resource_id.clone()).collect(),
            Expected::Deleted,
        )),
        LibraryMutation::TurnOff { resource_ids } => {
            Some((resource_ids.clone(), Expected::Off(true)))
        }
        LibraryMutation::TurnOn { resource_ids } => {
            Some((resource_ids.clone(), Expected::Off(false)))
        }
        LibraryMutation::KeepResources { resources } => Some((
            resources
                .iter()
                .map(|kept| kept.resource_id.clone())
                .collect(),
            Expected::Kept(true),
        )),
        LibraryMutation::UnkeepResources { resource_ids } => {
            Some((resource_ids.clone(), Expected::Kept(false)))
        }
        LibraryMutation::CreateHarnessInstruction { .. }
        | LibraryMutation::SaveAttempt { .. }
        | LibraryMutation::PublishAttempt { .. }
        | LibraryMutation::SaveEvalSuite { .. }
        | LibraryMutation::RestoreRevision { .. }
        | LibraryMutation::AddProject { .. }
        | LibraryMutation::RemoveProject { .. }
        | LibraryMutation::TrustProject { .. }
        | LibraryMutation::AdoptNativeResources { .. }
        | LibraryMutation::Install { .. }
        | LibraryMutation::InstallLinkedGroup { .. }
        | LibraryMutation::ResolveRecovery { .. }
        | LibraryMutation::ExportPortablePackage { .. }
        | LibraryMutation::ImportPortablePackage { .. }
        | LibraryMutation::ClearActivityHistory { .. }
        | LibraryMutation::ImportFolder { .. }
        | LibraryMutation::ReplaceWithFolder { .. }
        | LibraryMutation::ApproveFiles { .. }
        | LibraryMutation::DeclineFiles { .. }
        | LibraryMutation::IncludeTarget { .. }
        | LibraryMutation::ExcludeTarget { .. }
        | LibraryMutation::ReplaceInstructionFile { .. }
        | LibraryMutation::SyncCopies { .. }
        | LibraryMutation::DismissAutoSyncNotice
        | LibraryMutation::InstallFromUpstream { .. }
        | LibraryMutation::ResolveUpstream { .. }
        | LibraryMutation::AddUpstreamMembers { .. }
        | LibraryMutation::StopUpstreamUpdates { .. }
        | LibraryMutation::SetUpstreamUpdates { .. }
        | LibraryMutation::UseSourceVersion { .. }
        | LibraryMutation::RemoveUpstreamSource { .. }
        | LibraryMutation::AllowRequestedPermissions { .. }
        | LibraryMutation::ChangeTags { .. } => None,
    }
}
