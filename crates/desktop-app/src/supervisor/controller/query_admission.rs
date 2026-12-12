//! Query-store admission for jobs whose result publishes through a typed query key.
//!
//! A read is admitted before it runs so the query store can fence it against invalidations; its
//! result is accepted only when that admission is still current once the job returns.

use super::ControllerLane;
use crate::library_queries::{LibraryQueryKey, LibraryQueryStore, QueryReadAdmission};
use crate::query_state::ReadCompletion;
use crate::supervisor::subscriber_delivery::deliver_query_update;
use engine::{errors::RequestError, library_runtime::InteractiveLibraryRead};
use runtime::{execution::ExecutionOutcome, scheduling::ScheduledLibraryWork};
use std::sync::Arc;

pub(super) enum QueryAdmission {
    Proceed(Option<QueryReadAdmission>),
    Stop,
}

pub(super) enum QuerySettlement {
    Publish,
    Settled,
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
        QueryAdmission::Proceed(Some(registration.queries.admit_read(key)))
    }

    /// Answers a Resource page or detail, sources, Prompt, or Context read that a verify scenario
    /// faults (`crate::verify_faults`) instead of running it: busy and failed reads settle with
    /// that error, and a held read never settles. `None` when the read is not faulted and runs as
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
        if registration.queries.complete_read(admission, Err(error)) == ReadCompletion::Published {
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
        if registration.queries.retire_invalidated(admission) {
            deliver_query_update(&mut registry, &self.library, admission.key());
            return QuerySettlement::Settled;
        }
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
                ) == ReadCompletion::Published
                {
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
        ScheduledLibraryWork::ContentRead(request) => LibraryQueryStore::content_read_key(request),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query_state::QuerySnapshot;
    use crate::supervisor::registry::{LibraryRegistry, remove_library_subscriber};
    use crate::supervisor::subscriber_mailbox::SubscriberMailboxReceiver;
    use crate::supervisor::tests::{subscribed_delivery_registry, test_library};
    use crate::supervisor::{SupervisorHandle, subscriber_delivery};
    use engine::content::ContentPageRequest;
    use engine::prompts::{PromptCommand, PromptCommandResult, PromptPage};
    use runtime::errors::RequestQueue;
    use runtime::execution::content::ContentOutcome;
    use runtime::scheduling::LibraryExecutionClass;
    use std::{cell::RefCell, rc::Rc};

    /// The Library's state, its interactive lane, the handle windows ask through, and the one
    /// window's mailbox.
    fn interactive_lane() -> (
        Rc<RefCell<LibraryRegistry>>,
        ControllerLane,
        SupervisorHandle,
        SubscriberMailboxReceiver,
    ) {
        let (registry, receiver) = subscribed_delivery_registry();
        let runtime = Arc::clone(&registry.libraries[&test_library()].runtime);
        let state = Rc::new(RefCell::new(registry));
        let lane = ControllerLane {
            state: Rc::downgrade(&state),
            library: test_library(),
            runtime,
            execution_class: LibraryExecutionClass::InteractiveRead,
        };
        let handle = SupervisorHandle {
            state: Rc::clone(&state),
        };
        (state, lane, handle, receiver)
    }

    fn search(query: &str) -> ContentPageRequest {
        ContentPageRequest::new(0, 25, query)
    }

    /// The window (subscriber 1) asks for the Prompt page answering `request`.
    fn ask(handle: &SupervisorHandle, request: &ContentPageRequest) -> bool {
        handle.request_content_query(
            &test_library(),
            &LibraryQueryStore::prompt_key(request),
            RequestQueue::Prompt,
            |scheduler| {
                scheduler.enqueue_prompt_command(1, PromptCommand::ReadPage(request.clone()))
            },
        )
    }

    fn snapshot(
        state: &RefCell<LibraryRegistry>,
        request: &ContentPageRequest,
    ) -> QuerySnapshot<Arc<PromptPage>> {
        state.borrow().libraries[&test_library()]
            .queries
            .snapshot::<PromptPage>(&LibraryQueryStore::prompt_key(request))
    }

    /// Takes the next queued read off the lane and admits it, as the lane's task does.
    fn admit(lane: &ControllerLane) -> QueryReadAdmission {
        let work = lane
            .runtime
            .scheduler()
            .take_next_scheduled(LibraryExecutionClass::InteractiveRead)
            .unwrap_or_else(|| panic!("a read is queued"));
        match lane.admit_query(&work) {
            QueryAdmission::Proceed(Some(admission)) => admission,
            QueryAdmission::Proceed(None) | QueryAdmission::Stop => {
                panic!("the read publishes through a query")
            }
        }
    }

    fn empty_page(request: &ContentPageRequest) -> PromptPage {
        PromptPage {
            offset: request.offset,
            limit: request.limit,
            query: request.query.clone(),
            total_count: 0,
            entries: Vec::new(),
        }
    }

    /// Ends an admitted read with `page`, as the lane's task does once the read returns.
    fn finish(lane: &ControllerLane, admission: &QueryReadAdmission, page: PromptPage) {
        let outcome = ExecutionOutcome::Content(ContentOutcome::PromptCommand(Ok(
            PromptCommandResult::Page(page),
        )));
        if matches!(
            lane.settle_query(admission, &outcome),
            QuerySettlement::Publish
        ) {
            let _ = lane.publisher(Some(admission)).publish(outcome);
        }
    }

    #[test]
    fn a_prompt_search_replaced_before_it_runs_leaves_nothing_loading() {
        let (state, lane, handle, _receiver) = interactive_lane();
        let (first, newer) = (search("a"), search("ab"));
        assert!(ask(&handle, &first));
        assert!(ask(&handle, &newer));

        // The scheduler dropped the queued "a" read for "ab", so nothing will finish "a".
        assert_eq!(snapshot(&state, &first), QuerySnapshot::Unrequested);
        let admission = admit(&lane);
        assert_eq!(admission.key(), &LibraryQueryStore::prompt_key(&newer));
        assert!(
            lane.runtime
                .scheduler()
                .take_next_scheduled(LibraryExecutionClass::InteractiveRead)
                .is_none()
        );
        finish(&lane, &admission, empty_page(&newer));
        assert_eq!(
            snapshot(&state, &newer),
            QuerySnapshot::Ready(Arc::new(empty_page(&newer)))
        );
    }

    #[test]
    fn a_closed_window_s_queued_read_leaves_its_key_to_be_asked_for_again() {
        let (state, _lane, handle, _receiver) = interactive_lane();
        let request = search("");
        assert!(ask(&handle, &request));
        assert!(snapshot(&state, &request).is_loading());

        let mut registry = state.borrow_mut();
        let registration = registry
            .libraries
            .get_mut(&test_library())
            .unwrap_or_else(|| panic!("registration"));
        remove_library_subscriber(registration, 1);
        drop(registry);
        assert_eq!(
            snapshot(&state, &request),
            QuerySnapshot::Stale { retained: None }
        );
    }

    #[test]
    fn a_prompt_page_invalidated_mid_read_is_read_again_when_the_window_asks() {
        let (state, lane, handle, receiver) = interactive_lane();
        let request = search("");
        let key = LibraryQueryStore::prompt_key(&request);
        assert!(ask(&handle, &request));
        let admission = admit(&lane);
        subscriber_delivery::invalidate_prompt_queries(&mut state.borrow_mut(), &test_library());
        assert!(snapshot(&state, &request).is_loading());
        while receiver.try_recv().is_some() {}

        // The read returns: its page predates the change, so it is dropped and the window told.
        finish(&lane, &admission, empty_page(&request));
        assert_eq!(
            snapshot(&state, &request),
            QuerySnapshot::Stale { retained: None }
        );
        assert!(
            receiver
                .try_recv()
                .is_some_and(|delivery| delivery.queries.contains(&key))
        );

        // The window asks again, and the fresh read settles the page.
        assert!(ask(&handle, &request));
        let admission = admit(&lane);
        finish(&lane, &admission, empty_page(&request));
        assert_eq!(
            snapshot(&state, &request),
            QuerySnapshot::Ready(Arc::new(empty_page(&request)))
        );
    }
}
