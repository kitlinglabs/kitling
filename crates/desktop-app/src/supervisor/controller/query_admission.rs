//! Query-store admission for jobs whose result publishes through a typed query key.
//!
//! A read is admitted before it runs so the query store can fence it against invalidations; its
//! result is accepted only when that admission is still current once the job returns.

use super::ControllerLane;
use crate::library_queries::{LibraryQueryKey, LibraryQueryStore, QueryReadAdmission};
use crate::supervisor::subscriber_delivery::deliver_query_update;
use engine::{
    contexts::ContextCommand, errors::RequestError, library_runtime::InteractiveLibraryRead,
    prompts::PromptCommand,
};
use runtime::{
    execution::ExecutionOutcome,
    scheduling::{ContentReadRequest, ScheduledLibraryWork},
};
use std::sync::Arc;

pub(super) enum QueryAdmission {
    /// Run the job, with the admission to settle when it has a query key.
    Proceed(Option<QueryReadAdmission>),
    /// The registration is gone or was replaced; the lane task must stop.
    Stop,
}

pub(super) enum QuerySettlement {
    /// The admission is current and the outcome carries a result to publish.
    Publish,
    /// The admission was retired or failed here; nothing else is published.
    Settled,
    /// The registration is gone; the lane task must stop.
    Stop,
}

impl ControllerLane {
    pub(super) fn admit_query(&self, work: &ScheduledLibraryWork) -> QueryAdmission {
        let Some(key) = query_key_for_work(work) else {
            return QueryAdmission::Proceed(None);
        };
        let Some(shared_state) = self.state.upgrade() else {
            return QueryAdmission::Stop;
        };
        let mut registry = shared_state.borrow_mut();
        let Some(registration) = registry.libraries.get_mut(&self.library) else {
            return QueryAdmission::Stop;
        };
        if !Arc::ptr_eq(registration.coordinator(), self.runtime.coordinator()) {
            return QueryAdmission::Stop;
        }
        let admission = if registration.mutations.has_pending() {
            registration.queries.admit_read_beside_waiting(key)
        } else {
            registration.queries.admit_read(key)
        };
        QueryAdmission::Proceed(Some(admission))
    }

    /// Answers a Resource page or detail, Prompt, or Context read that a verify scenario faults
    /// (`crate::verify_faults`) instead of running it: busy and failed reads settle with that
    /// error, and a held read never settles. `None` when the read is not faulted and runs as
    /// usual.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub(super) fn fault_query(
        &self,
        admission: &QueryReadAdmission,
        cx: &gpui::AsyncApp,
    ) -> Option<QuerySettlement> {
        let read = crate::verify_faults::Read::for_key(admission.key())?;
        let faults = cx.update(|cx| crate::verify_faults::VerifyFaults::current(cx))?;
        // A registration that is gone is found out by running the read as usual.
        let shared_state = self.state.upgrade()?;
        let mut registry = shared_state.borrow_mut();
        let registration = registry.libraries.get_mut(&self.library)?;
        let holds_rows = registration.queries.holds_rows(admission.key());
        let answer = faults.answer_query(read, holds_rows)?;
        let Some(error) = answer.query_error() else {
            return Some(QuerySettlement::Settled);
        };
        if registration.queries.complete_read(admission, Err(error)) {
            deliver_query_update(&mut registry, &self.library, admission.key());
        }
        Some(QuerySettlement::Settled)
    }

    /// Retires superseded reads and fails panicked ones so windows never wait on them.
    pub(super) fn settle_query(
        &self,
        admission: &QueryReadAdmission,
        outcome: &ExecutionOutcome,
    ) -> QuerySettlement {
        let Some(shared_state) = self.state.upgrade() else {
            return QuerySettlement::Stop;
        };
        let mut registry = shared_state.borrow_mut();
        let Some(registration) = registry.libraries.get_mut(&self.library) else {
            return QuerySettlement::Stop;
        };
        if !registration.queries.accepts_read(admission) {
            tracing::debug!("query result belongs to a retired attempt or registration");
            return QuerySettlement::Settled;
        }
        match outcome {
            ExecutionOutcome::Superseded => {
                registration.queries.retire_read(admission);
                deliver_query_update(&mut registry, &self.library, admission.key());
                QuerySettlement::Settled
            }
            ExecutionOutcome::Panicked => {
                if registration.queries.complete_read(
                    admission,
                    Err(RequestError::Unexpected {
                        detail: "the read panicked".to_owned(),
                    }
                    .into()),
                ) {
                    deliver_query_update(&mut registry, &self.library, admission.key());
                }
                QuerySettlement::Settled
            }
            _ => QuerySettlement::Publish,
        }
    }
}

fn query_key_for_work(work: &ScheduledLibraryWork) -> Option<LibraryQueryKey> {
    match work {
        ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::Page(request)) => {
            Some(LibraryQueryStore::resource_key(request))
        }
        ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::Resource(id)) => {
            Some(LibraryQueryKey::ResourceDetail(id.clone()))
        }
        ScheduledLibraryWork::ContentRead(ContentReadRequest::Prompt { command, .. }) => {
            Some(match command {
                PromptCommand::ReadPage(request) => LibraryQueryStore::prompt_key(request),
                PromptCommand::Read { id } => LibraryQueryKey::PromptDetail(id.as_str().to_owned()),
            })
        }
        ScheduledLibraryWork::ContentRead(ContentReadRequest::Context { command, .. }) => {
            Some(match command {
                ContextCommand::ReadCollections(request) => LibraryQueryStore::context_key(request),
                ContextCommand::ReadDocuments(request) => {
                    LibraryQueryStore::context_documents_key(request)
                }
                ContextCommand::ReadCollection { id } => {
                    LibraryQueryKey::ContextCollectionDetail(id.clone())
                }
                ContextCommand::ReadDocument { id } => LibraryQueryKey::ContextDocument(id.clone()),
                ContextCommand::Render { id } => LibraryQueryKey::ContextRendered(id.clone()),
                // Proposals are read for the proposal inbox directly, never as a query.
                ContextCommand::ReadProposals { .. } | ContextCommand::ReadProposal { .. } => {
                    return None;
                }
            })
        }
        _ => None,
    }
}
