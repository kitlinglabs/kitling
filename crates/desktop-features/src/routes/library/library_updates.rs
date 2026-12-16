//! The Library subscription and its mailbox: attaching a registration, the task that drains the
//! mailbox, and the status, source, and query updates it delivers. The session applies what it
//! owns (status, Resource paging, Setup's source checks, global search) and reports every changed
//! query as [`LibrarySessionEvent::Query`] to the entities that follow it.

use super::{LibrarySessionController, LibrarySessionEvent};
use crate::features::library_unavailable::SLOW_OPEN;
use crate::routes::library::library_route::{LibraryRoute, ResourcePageAcceptance};
use crate::routes::query_observation::{Observed, observe};
use crate::shell::menu_bar::MenuBarHost;
use desktop_app::diagnostics::{self, Milestone};
use desktop_app::library_queries::{LibraryQueryKey, LibraryQueryStore};
use desktop_app::library_session::{
    LibrarySessionEpoch, LibraryWatchStatus, LibraryWatchStatusError,
};
use desktop_app::query_state::QuerySnapshot;
use desktop_app::setup::{SetupError, SetupSession, SetupState};
use desktop_app::supervisor::subscriber_mailbox::{SubscriberDelivery, SubscriberMailboxReceiver};
use desktop_app::supervisor::{ApplicationSupervisor, LibrarySubscription};
use engine::errors::RequestError;
use gpui::{Context, Task, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::errors::SupervisorError;
use runtime::outcomes::{LibrarySourceUpdate, LibraryStatusUpdate};
use std::path::PathBuf;

impl LibrarySessionController {
    #[cfg(test)]
    pub(crate) fn deliver_status_for_test(
        &mut self,
        update: LibraryStatusUpdate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.receive_library_status_update(update, window, cx);
    }

    fn receive_library_status_update(
        &mut self,
        update: LibraryStatusUpdate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match update {
            LibraryStatusUpdate::Updated(read_model) => {
                // Only the first indexed data is a milestone; later pages need no follow-up.
                let _ = diagnostics::event_once(Milestone::FirstIndexedData);
                LibraryRoute::mutate(&self.library_route, cx, |route| {
                    route.accept_project_catalog(&read_model.projects);
                    route.accept_status(read_model);
                });
                self.refresh_project_suggestions(cx);
                self.ensure_setup_source_scan(cx);
                self.request_missing_resource_page(cx);
                // Any change can leave permissions waiting on a Resource's files, or answer them.
                self.requests.update(
                    cx,
                    crate::routes::library::library_requests::LibraryRequests::refresh_waiting,
                );
                cx.emit(LibrarySessionEvent::StatusUpdated);
            }
            LibraryStatusUpdate::ActivityUpdated(read_model) => {
                LibraryRoute::mutate(&self.library_route, cx, |route| {
                    route.accept_project_catalog(&read_model.projects);
                    route.accept_status(read_model);
                    route.clear_activity_coverage_error();
                });
                self.refresh_project_suggestions(cx);
                self.set_status(LibraryWatchStatus::Watching, cx);
                self.request_missing_resource_page(cx);
                cx.emit(LibrarySessionEvent::StatusUpdated);
            }
            LibraryStatusUpdate::ActivityUnavailable => {
                let became_unavailable = self.mark_activity_coverage_unavailable(cx);
                // The read stopped: Usage stops saying it is reading, and its incomplete
                // coverage holds verdicts back instead.
                self.set_usage_history_read(true, cx);
                self.request_missing_resource_page(cx);
                if became_unavailable {
                    window.push_notification(
                        Notification::error(
                            "Usage summaries couldn’t be refreshed. Your existing Library remains available.",
                        ),
                        cx,
                    );
                }
            }
            LibraryStatusUpdate::Error(RequestError::Unusable) => self.mark_library_unusable(cx),
            LibraryStatusUpdate::Error(error) => self.report_refresh_failure(&error, cx),
        }
    }

    fn request_missing_resource_page(&mut self, cx: &mut Context<Self>) {
        let request = self.current_resource_page_request(cx);
        let held = self
            .session
            .read(cx)
            .resource_collection_snapshot(&request)
            .is_some_and(|snapshot| snapshot.is_ready() || snapshot.is_loading());
        if !held {
            self.request_library_resource_page(cx);
        }
    }

    fn mark_library_unusable(&self, cx: &mut Context<Self>) {
        if !self.session.read(cx).open().is_unusable() {
            tracing::error!("the Library stopped serving after an internal error");
        }
        self.session
            .update(cx, |session, _| session.library_unusable());
        cx.notify();
    }

    fn receive_library_source_update(
        &mut self,
        update: LibrarySourceUpdate,
        cx: &mut Context<Self>,
    ) {
        let requested = self.setup_session(cx, SetupSession::source_scan_requested);
        let pending = self
            .session
            .read(cx)
            .subscription()
            .is_some_and(|subscription| subscription.source_check_progress().pending);
        match update {
            LibrarySourceUpdate::Updated(result) => {
                // The supervisor keeps the result, so the window takes its own copy.
                self.receive_source_refresh(std::sync::Arc::unwrap_or_clone(result), cx);
                if requested && pending {
                    self.update_setup_session(cx, |session| session.begin_source_scan(true));
                }
            }
            LibrarySourceUpdate::Error(error) => {
                self.update_setup_session(cx, |session| {
                    session.receive_scan(None, Err(SetupError::ScanFailed(error.to_string())));
                    if requested && pending {
                        session.begin_source_scan(true);
                    }
                });
                tracing::warn!(error = %error, "could not check AI harnesses");
                if !requested {
                    self.clear_pending_auto_trust_projects(cx);
                }
            }
        }
    }

    pub(super) fn begin_library_subscription(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(PathBuf, Task<Result<LibrarySubscription, SupervisorError>>)> {
        self.session
            .update(cx, |session, _| session.detach_window());
        self.global_search_route.update(cx, |route, cx| {
            if route.is_active() {
                route.open(cx);
                cx.notify();
            }
        });
        cx.emit(LibrarySessionEvent::Detached);
        // A newly attached Library reads its own usage history.
        self.usage_history_read = false;
        self.usage_history_reading.clear();
        self.library_route
            .update(cx, |route, _| route.clear_tasks());
        LibraryRoute::mutate(
            &self.library_route,
            cx,
            LibraryRoute::reset_subscription_state,
        );
        let Some(data_root) = self.data_root.clone() else {
            self.session.update(cx, |session, _| {
                *session.open_mut() = desktop_app::library_session::LibraryOpen::no_library();
            });
            self.connection = super::LibraryConnectionTask::Idle;
            self.sync_gate(cx);
            self.set_status(
                LibraryWatchStatus::Error(LibraryWatchStatusError::MissingLibraryPath),
                cx,
            );
            return None;
        };
        // A retry keeps the screen it retries until it answers; a first open holds the bare
        // window canvas quietly until `SLOW_OPEN` elapses.
        let retrying = self.unavailable_screen(cx);
        let in_use_attempts =
            if retrying == Some(crate::features::library_unavailable::UnavailableScreen::InUse) {
                self.connection.in_use_attempts()
            } else {
                0
            };
        self.session
            .update(cx, |session, _| session.open_mut().begin_registration());
        let slow_open_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_OPEN).await;
            let _ = this.update(cx, |this, cx| {
                if this.session.read(cx).open().is_registering()
                    && let super::LibraryConnectionTask::Registering { slow_open, .. } =
                        &mut this.connection
                {
                    *slow_open = true;
                    this.sync_gate(cx);
                    cx.notify();
                }
            });
        });
        self.connection = super::LibraryConnectionTask::Registering {
            slow_open: false,
            retrying,
            in_use_attempts,
            _slow_open_task: slow_open_task,
            _registration_task: None,
        };
        self.sync_gate(cx);
        MenuBarHost::bind_library(&data_root, cx);
        let supervisor = cx.global::<ApplicationSupervisor>().handle();
        let registration = supervisor.register_library(cx, &data_root);
        Some((data_root, registration))
    }
}

impl LibrarySessionController {
    pub(super) fn attach_library_subscription(
        &mut self,
        registered: Result<LibrarySubscription, SupervisorError>,
        cx: &mut Context<Self>,
    ) -> Option<(LibrarySessionEpoch, SubscriberMailboxReceiver)> {
        let subscription = match registered {
            Ok(subscription) => subscription,
            Err(error) => {
                tracing::warn!(error = %error, "could not open the Library");
                self.set_status(
                    LibraryWatchStatus::Error(LibraryWatchStatusError::RegistrationFailed),
                    cx,
                );
                // Setup's check cannot run without the Library, whichever way it failed.
                if self.setup_session(cx, |session| session.state() == SetupState::Scanning) {
                    let detail = error.to_string();
                    self.update_setup_session(cx, |session| {
                        session.receive_scan(None, Err(SetupError::LibraryUnavailable(detail)));
                    });
                }
                // A Library registration cannot open, own, or watch shows the Library error
                // page; any other failure shows the refresh banner. Either way Refresh
                // registers again.
                self.session.update(cx, |session, _| {
                    session.open_mut().registration_failed(error);
                });
                self.connection = super::LibraryConnectionTask::Idle;
                self.sync_gate(cx);
                cx.notify();
                return None;
            }
        };
        let request_handle = subscription.request_handle();
        let status_handle = request_handle.clone();
        // The Library's eval runs and checks run whichever page shows.
        desktop_app::eval_runs::EvalRuns::for_library(&request_handle, cx);
        cx.emit(LibrarySessionEvent::Attached(request_handle));
        let pending = subscription.pending_changes();
        // Flows that wait for a Library observe the session: it notifies once one attaches.
        let lease = self.session.update(cx, |session, cx| {
            let lease = session.attach_subscription(subscription);
            cx.notify();
            lease
        });
        self.accept_pending_changes(pending, cx);
        let epoch = lease.epoch();
        let mailbox = lease.mailbox();
        self.sync_gate(cx);
        self.set_status(LibraryWatchStatus::Starting, cx);
        if let Some(status) = status_handle
            .snapshot::<engine::read_models::LibraryStatusReadModel>(&LibraryQueryKey::Status)
        {
            let (read_model, error) = match status {
                QuerySnapshot::Failed { retained, error } => (retained, Some(error)),
                other => (other.into_data(), None),
            };
            if let Some(read_model) = read_model {
                LibraryRoute::mutate(&self.library_route, cx, |route| {
                    route.accept_project_catalog(&read_model.projects);
                    route.accept_status(read_model);
                });
                self.refresh_project_suggestions(cx);
            }
            // The latest status failed before this window attached: say so as an attached
            // window was told.
            match error {
                Some(SupervisorError::Request(RequestError::Unusable)) => {
                    self.mark_library_unusable(cx);
                }
                Some(error) => self.report_refresh_failure(&error, cx),
                None => {}
            }
        }
        // Ask for the opening resource page immediately instead of waiting for the initial
        // indexed status update to round-trip through the mailbox first.
        self.request_missing_resource_page(cx);
        self.request_global_search_page(cx);
        Some((epoch, mailbox))
    }

    pub(super) fn spawn_library_subscription_task(
        window: &Window,
        cx: &Context<Self>,
        epoch: LibrarySessionEpoch,
        mailbox: SubscriberMailboxReceiver,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(delivery) = mailbox.recv().await {
                // Also times what the delivery's events and notifications run once it returns.
                let _interval = diagnostics::interval(Milestone::LibraryDelivery);
                let result = this.update_in(cx, |this, window, cx| {
                    if this.session.read(cx).is_current_epoch(epoch) {
                        this.receive_library_delivery(delivery, window, cx);
                    }
                });
                if result.is_err() {
                    return;
                }
            }
        })
    }

    fn receive_library_delivery(
        &mut self,
        delivery: SubscriberDelivery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let SubscriberDelivery {
            watch,
            status,
            source,
            queries,
            usage_history_reading,
            usage_history_read,
            pending_changes,
        } = delivery;
        for message in watch {
            self.receive_watch_message(message, cx);
        }
        if let Some(update) = status {
            let _interval = diagnostics::interval(Milestone::StatusDelivery);
            // Copies only the shared read-model handle while other subscribers hold the update.
            self.receive_library_status_update(std::sync::Arc::unwrap_or_clone(update), window, cx);
        }
        if let Some(update) = source {
            self.receive_library_source_update(update, cx);
        }
        for key in queries {
            self.receive_library_query_key(key, window, cx);
        }
        // After the reads it may have waited for: a change that settled leaves its rows to the
        // page read after it, taken in above, in the same frame.
        if let Some(pending) = pending_changes {
            self.accept_pending_changes(pending, cx);
        }
        if let Some(harnesses) = usage_history_reading {
            self.set_usage_history_reading(harnesses, cx);
        }
        if usage_history_read {
            self.set_usage_history_reading(Vec::new(), cx);
            self.set_usage_history_read(true, cx);
        }
        self.check_change_watch(cx);
    }

    fn receive_library_query_key(
        &mut self,
        key: LibraryQueryKey,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        match &key {
            LibraryQueryKey::ResourceCollection(_) => {
                if let Some(handle) = self.request_handle(cx) {
                    self.global_search_route.update(cx, |route, cx| {
                        route.receive_resource_query_update(&key, &handle, cx);
                    });
                }
                self.receive_resource_page_query(&key, window, cx);
            }
            LibraryQueryKey::Sources => self.discover.update(
                cx,
                crate::routes::discover::sources::sources_controller::DiscoverFlow::show_sources,
            ),
            LibraryQueryKey::LibrarySkills => self
                .discover
                .update(cx, |flow, cx| flow.show_library_skills(cx)),
            LibraryQueryKey::HarnessPlugins => self
                .install
                .update(cx, |flow, cx| flow.show_harness_plugins(cx)),
            LibraryQueryKey::PromptCollection { .. }
            | LibraryQueryKey::ContextCollection { .. } => {
                if let Some(handle) = self.request_handle(cx) {
                    self.global_search_route.update(cx, |route, cx| {
                        route.receive_query_update(&key, &handle, cx);
                    });
                }
            }
            _ => {}
        }
        cx.emit(LibrarySessionEvent::Query(key));
    }

    /// Asks again quietly for the page a busy Library answered; one its queue refused already
    /// was, where it was refused. `false` when no request waits on the page or its retries ran
    /// out.
    fn retried_busy_resource_page(
        &mut self,
        key: &LibraryQueryKey,
        error: &SupervisorError,
        cx: &Context<Self>,
    ) -> bool {
        let Some(pending) = self.library_route.read(cx).pending_resource_page_for(key) else {
            return false;
        };
        matches!(error, SupervisorError::QueueFull(_))
            || self.retry_busy_resource_page(&pending, cx)
    }

    /// Ends the Resource page request the Library failed to answer.
    fn fail_resource_page(
        &self,
        key: &LibraryQueryKey,
        offset: usize,
        error: &SupervisorError,
        cx: &mut Context<Self>,
    ) {
        // An unusable lane fails every read alike: the Library shows its notice, not a retry.
        if matches!(error, SupervisorError::Request(RequestError::Unusable)) {
            // The request ends, so nothing shows as still loading.
            LibraryRoute::mutate(&self.library_route, cx, |route| {
                route.fail_resource_page_query(key)
            });
            self.mark_library_unusable(cx);
            return;
        }
        let accepted = LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.fail_resource_page_query(key)
        });
        if accepted {
            tracing::warn!(%error, offset, "resource page load failed");
        }
        // The refresh that asked for the page ends with it, so the list shows the failure and its
        // retry rather than a refresh still running.
        if matches!(self.session.read(cx).status(), LibraryWatchStatus::Pending) {
            self.set_status(LibraryWatchStatus::Watching, cx);
        }
    }

    fn receive_resource_page_query(
        &mut self,
        key: &LibraryQueryKey,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let request = self.current_resource_page_request(cx);
        if LibraryQueryStore::resource_key(&request) != *key {
            return;
        }
        let Some(snapshot) = self.session.read(cx).resource_collection_snapshot(&request) else {
            return;
        };
        let page = match observe(snapshot) {
            Observed::Ready(page) => page,
            Observed::NeedsRead(_) => {
                self.request_library_resource_page(cx);
                return;
            }
            Observed::Waiting(_) => return,
            Observed::Busy { error, .. } => {
                if !self.retried_busy_resource_page(key, &error, cx) {
                    self.fail_resource_page(key, request.offset, &error, cx);
                }
                return;
            }
            Observed::Failed { error, .. } => {
                self.fail_resource_page(key, request.offset, &error, cx);
                return;
            }
        };
        let acceptance = LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.accept_library_page(page)
        });
        if acceptance != ResourcePageAcceptance::Ignored {
            self.begin_resource_page_read();
        }
        if acceptance == ResourcePageAcceptance::Revalidating {
            self.request_next_resource_page(cx);
            return;
        }
        if acceptance == ResourcePageAcceptance::Ignored {
            return;
        }
        if acceptance == ResourcePageAcceptance::Initial {
            diagnostics::event(Milestone::PageReceived);
            diagnostics::event(Milestone::PageAccepted);
            // The first accepted page is the content the next frame draws. A next-frame callback
            // forces a frame, so it is registered once per process, not per page.
            if diagnostics::event_once(Milestone::ContentRendered) {
                window.on_next_frame(|_, _| diagnostics::event(Milestone::AfterContentFrame));
            }
            // A next-frame callback runs before that frame draws, so the second one marks the page
            // as drawn. Only a profile pays for the frame this forces.
            if diagnostics::enabled() {
                window.on_next_frame(|window, _| {
                    window.on_next_frame(|_, _| diagnostics::event(Milestone::PageFrame));
                });
            }
            // Later first pages (a refresh, a filter, a sort) start no background work.
            let first_page = !self.session.read(cx).has_received_initial_resource_page();
            self.session
                .update(cx, |session, _| session.finish_initial_resource_page());
            if first_page && let Some(subscription) = self.session.read(cx).subscription() {
                let _ = subscription.request_initial_background_work();
            }
            if !matches!(self.session.read(cx).status(), LibraryWatchStatus::Error(_)) {
                self.set_status(LibraryWatchStatus::Watching, cx);
            }
        }
        cx.emit(LibrarySessionEvent::ResourcePageAccepted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use std::cell::Cell;
    use std::rc::Rc;

    #[gpui::test]
    fn only_the_first_page_of_a_session_starts_harness_reconciliation(
        cx: &mut gpui::TestAppContext,
    ) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        library
            .create_skill("Review", "# Review")
            .unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            let handle = cx.global::<ApplicationSupervisor>().handle();
            view.library.update(cx, |library, cx| {
                let library_id = library
                    .session
                    .read(cx)
                    .subscription()
                    .unwrap_or_else(|| panic!("no subscription"))
                    .library_id()
                    .clone();
                assert!(
                    library
                        .session
                        .read(cx)
                        .has_received_initial_resource_page()
                );
                // Drains the queued work; whether it held a reconciliation is not this test's point.
                let _ = handle.take_harness_reconciliation_for_test(&library_id);

                library.request_library_resource_page(cx);
                let key =
                    LibraryQueryStore::resource_key(&library.current_resource_page_request(cx));
                library.receive_resource_page_query(&key, window, cx);

                assert!(
                    !library.library_route.read(cx).resource_page_pending(),
                    "the page was not accepted"
                );
                assert!(
                    !handle.take_harness_reconciliation_for_test(&library_id),
                    "a later first page started a Harness reconciliation"
                );
            });
        });
    }

    /// Refresh Status whose list re-read fails ends as a failure with Try again, never as a
    /// refresh that goes on.
    #[gpui::test]
    fn a_refresh_whose_page_read_fails_offers_try_again(cx: &mut gpui::TestAppContext) {
        use crate::test_harness::{drawn, fault_in};
        use desktop_app::verify_faults::{FaultAnswer, ReadFault};
        use engine::commands::OperationKind;
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        library
            .create_skill("Review", "# Review")
            .unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        fault_in(
            &[ReadFault::new(
                OperationKind::ReadResourcePage,
                FaultAnswer::Fail,
            )],
            cx,
        );
        view.update_in(cx, |view, window, cx| {
            view.library
                .update(cx, |library, cx| library.reload(window, cx));
        });
        for _ in 0..10 {
            cx.executor().advance_clock(super::super::DEBOUNCE_DELAY);
            settle_library(cx);
        }
        assert!(!drawn("resources-updating", cx), "the refresh ended");
        assert!(drawn("resources-refresh-failed", cx));
        assert!(drawn("resources-refresh-retry", cx));
    }

    #[gpui::test]
    fn a_status_update_does_not_request_the_page_the_window_already_has(
        cx: &mut gpui::TestAppContext,
    ) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        library
            .create_skill("Review", "# Review")
            .unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        let controller = view.read_with(cx, |view, _| view.library.clone());
        let accepted = Rc::new(Cell::new(0));
        let _subscription = cx.update(|_, cx| {
            let accepted = Rc::clone(&accepted);
            cx.subscribe(&controller, move |_, event, _| {
                if matches!(event, LibrarySessionEvent::ResourcePageAccepted) {
                    accepted.set(accepted.get() + 1);
                }
            })
        });
        let (library_id, read_model) = controller.read_with(cx, |library, cx| {
            let subscription = library
                .session
                .read(cx)
                .subscription()
                .unwrap_or_else(|| panic!("no subscription"));
            let read_model = subscription
                .request_handle()
                .snapshot::<engine::read_models::LibraryStatusReadModel>(&LibraryQueryKey::Status)
                .and_then(QuerySnapshot::into_data)
                .unwrap_or_else(|| panic!("no status"));
            (subscription.library_id().clone(), read_model)
        });
        let updates = || {
            [
                LibraryStatusUpdate::Updated(read_model.clone()),
                LibraryStatusUpdate::ActivityUpdated(read_model.clone()),
                LibraryStatusUpdate::ActivityUnavailable,
            ]
        };

        for update in updates() {
            controller.update_in(cx, |library, window, cx| {
                library.deliver_status_for_test(update, window, cx);
                assert!(
                    !library.library_route.read(cx).resource_page_pending(),
                    "the shown page was requested again"
                );
            });
        }
        settle_library(cx);
        assert_eq!(accepted.get(), 0, "the shown page was delivered again");

        for update in updates() {
            controller.update_in(cx, |library, window, cx| {
                cx.global::<ApplicationSupervisor>()
                    .handle()
                    .invalidate_resource_queries_for_test(&library_id, false);
                library.deliver_status_for_test(update, window, cx);
                assert!(
                    library.library_route.read(cx).resource_page_pending(),
                    "a stale page was not requested"
                );
            });
            settle_library(cx);
        }
    }
}
