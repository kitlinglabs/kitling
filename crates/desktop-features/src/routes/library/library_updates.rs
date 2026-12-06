//! The Library subscription and its mailbox: attaching a registration, the task that drains the
//! mailbox, and the status, source, and query updates it delivers. The session applies what it
//! owns (status, Resource paging, Setup's source checks, global search) and reports every changed
//! query as [`LibrarySessionEvent::Query`] to the entities that follow it.

use super::{LibrarySessionController, LibrarySessionEvent};
use crate::features::library_unavailable::SLOW_OPEN;
use crate::routes::library::library_route::{LibraryRoute, ResourcePageAcceptance};
use crate::shell::menu_bar::MenuBarHost;
use desktop_app::diagnostics::{self, Milestone};
use desktop_app::library_queries::{LibraryQueryKey, LibraryQueryStore};
use desktop_app::library_session::{
    LibrarySessionEpoch, LibraryWatchStatus, LibraryWatchStatusError,
};
use desktop_app::query_state::QueryLoadState;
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
    /// Test hook: delivers `update` as the subscription's mailbox would.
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

    /// Requests the Resource page a status update found missing. A page the session already holds
    /// or is loading is not asked for again: the supervisor would deliver the same page to every
    /// window, and a changed page arrives as its invalidated query key.
    fn request_missing_resource_page(&mut self, cx: &mut Context<Self>) {
        let request = self.current_resource_page_request(cx);
        let held = self
            .session
            .resource_collection_snapshot(&request)
            .is_some_and(|snapshot| {
                matches!(
                    snapshot.state,
                    QueryLoadState::Ready | QueryLoadState::Loading | QueryLoadState::Refreshing
                )
            });
        if !held {
            self.request_library_resource_page(cx);
        }
    }

    /// The Library stopped serving after an internal error (`RequestError::Unusable`), seen on
    /// its status or on a page read.
    fn mark_library_unusable(&mut self, cx: &mut Context<Self>) {
        if !self.session.open().is_unusable() {
            tracing::error!("the Library stopped serving after an internal error");
        }
        self.session.library_unusable();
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
            }
        }
    }

    /// Detaches the current subscription and starts registering the Library off the foreground.
    /// Returns the data root being registered and the pending registration.
    pub(super) fn begin_library_subscription(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(PathBuf, Task<Result<LibrarySubscription, SupervisorError>>)> {
        self.session.detach_window();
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
            *self.session.open_mut() = desktop_app::library_session::LibraryOpen::no_library();
            self.set_status(
                LibraryWatchStatus::Error(LibraryWatchStatusError::MissingLibraryPath),
                cx,
            );
            return None;
        };
        // A retry keeps the screen it retries until it answers; a first open says it is opening
        // only once it runs long.
        self.retrying_screen = self.unavailable_screen();
        self.slow_open = false;
        self.session.open_mut().begin_registration();
        self.slow_open_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_OPEN).await;
            let _ = this.update(cx, |this, cx| {
                if this.session.open().is_registering() {
                    this.slow_open = true;
                    cx.notify();
                }
            });
        }));
        MenuBarHost::bind_library(&data_root, cx);
        let supervisor = cx.global::<ApplicationSupervisor>().handle();
        let registration = supervisor.register_library(cx, &data_root);
        Some((data_root, registration))
    }
}

/// The status of a Library being opened: starting when its folder is there, else waiting for
/// it to appear.
pub(super) const fn library_folder_status(folder_exists: bool) -> LibraryWatchStatus {
    if folder_exists {
        LibraryWatchStatus::Starting
    } else {
        LibraryWatchStatus::WaitingForLibrary
    }
}

impl LibrarySessionController {
    /// Binds a settled registration to the window's session; `None` when it failed.
    /// `folder_exists` is whether the Library folder was there once it settled.
    pub(super) fn attach_library_subscription(
        &mut self,
        folder_exists: bool,
        registered: Result<LibrarySubscription, SupervisorError>,
        cx: &mut Context<Self>,
    ) -> Option<(LibrarySessionEpoch, SubscriberMailboxReceiver)> {
        // The open answered: it no longer runs long, and its own outcome replaces the screen of
        // the failure it retried.
        self.slow_open = false;
        self.slow_open_task = None;
        self.retrying_screen = None;
        let subscription = match registered {
            Ok(subscription) => {
                self.in_use_attempts = 0;
                self.in_use_retry = None;
                subscription
            }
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
                self.session.open_mut().registration_failed(error);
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
        let lease = self.session.attach_subscription(subscription);
        self.accept_pending_changes(pending, cx);
        let epoch = lease.epoch();
        let mailbox = lease.mailbox();
        self.set_status(library_folder_status(folder_exists), cx);
        if let Some(status) = status_handle
            .snapshot::<engine::read_models::LibraryStatusReadModel>(&LibraryQueryKey::Status)
        {
            if let Some(read_model) = status.data {
                LibraryRoute::mutate(&self.library_route, cx, |route| {
                    route.accept_project_catalog(&read_model.projects);
                    route.accept_status(read_model);
                });
                self.refresh_project_suggestions(cx);
            }
            // The latest status failed before this window attached: say so as an attached
            // window was told.
            match status.error {
                Some(SupervisorError::Request(RequestError::Unusable)) => {
                    self.mark_library_unusable(cx);
                }
                Some(error) => self.report_refresh_failure(&error, cx),
                None => {}
            }
        }
        self.request_global_search_page(cx);
        Some((epoch, mailbox))
    }

    /// Spawns the one task that drains the subscription's mailbox. Each wake delivers everything
    /// published since the previous one, checked against the session epoch before it touches
    /// route state.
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
                    if this.session.is_current_epoch(epoch) {
                        this.receive_library_delivery(delivery, window, cx);
                    }
                });
                if result.is_err() {
                    return;
                }
            }
        })
    }

    /// Applies one drained delivery: watch state first, then the latest status and source
    /// updates, then every changed query key.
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

    /// Applies a changed query the session owns (Resource paging, global search, the sources,
    /// Discover's index of the Library's Skills, and the harnesses' plugins), then reports it to
    /// the entities that follow the session.
    fn receive_library_query_key(
        &mut self,
        key: LibraryQueryKey,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        match &key {
            LibraryQueryKey::ResourceCollection(_) => {
                if let Some(handle) = self.request_handle() {
                    self.global_search_route.update(cx, |route, cx| {
                        route.receive_resource_query_update(&key, &handle, cx);
                    });
                }
                self.receive_resource_page_query(&key, window, cx);
            }
            LibraryQueryKey::Sources => self.show_sources(cx),
            LibraryQueryKey::LibrarySkills => self.show_library_skills(cx),
            LibraryQueryKey::HarnessPlugins => self.show_harness_plugins(cx),
            LibraryQueryKey::PromptCollection { .. }
            | LibraryQueryKey::ContextCollection { .. } => {
                if let Some(handle) = self.request_handle() {
                    self.global_search_route.update(cx, |route, cx| {
                        route.receive_query_update(&key, &handle, cx);
                    });
                }
            }
            _ => {}
        }
        cx.emit(LibrarySessionEvent::Query(key));
    }

    /// Accepts the Library route's current Resource page when `key` answers it.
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
        let Some(snapshot) = self.session.resource_collection_snapshot(&request) else {
            return;
        };
        if let Some(message) = snapshot.error {
            // An unusable lane fails every read alike: the Library shows its notice, not a retry.
            if matches!(message, SupervisorError::Request(RequestError::Unusable)) {
                // The request ends, so nothing shows as still loading.
                LibraryRoute::mutate(&self.library_route, cx, |route| {
                    route.fail_resource_page_query(key)
                });
                self.mark_library_unusable(cx);
                return;
            }
            // A busy Library is asked again quietly; a request its queue refused already was,
            // where it was refused.
            let pending = self.library_route.read(cx).pending_resource_page_for(key);
            match (&message, pending) {
                (SupervisorError::QueueFull(_), Some(_)) => return,
                (SupervisorError::Request(RequestError::Busy { .. }), Some(pending))
                    if self.retry_busy_resource_page(&pending, cx) =>
                {
                    return;
                }
                _ => {}
            }
            let accepted = LibraryRoute::mutate(&self.library_route, cx, |route| {
                route.fail_resource_page_query(key)
            });
            if accepted {
                tracing::warn!(error = %message, offset = request.offset, "resource page load failed");
            }
            return;
        }
        if matches!(
            snapshot.state,
            QueryLoadState::Stale | QueryLoadState::NeverLoaded
        ) {
            self.request_library_resource_page(cx);
            return;
        }
        if snapshot.state != QueryLoadState::Ready {
            return;
        }
        let Some(page) = snapshot.data else {
            return;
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
            let first_page = !self.session.has_received_initial_resource_page();
            self.session.finish_initial_resource_page();
            if first_page && let Some(subscription) = self.session.subscription() {
                let _ = subscription.request_initial_background_work();
            }
            self.set_status(LibraryWatchStatus::Watching, cx);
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

    /// A later first page (a refresh, a filter, a sort) started a full Harness reconciliation
    /// each time; only the first page of a session starts the initial background work.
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
                    .subscription()
                    .unwrap_or_else(|| panic!("no subscription"))
                    .library_id()
                    .clone();
                assert!(library.session.has_received_initial_resource_page());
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

    /// A status publication asked for the page the window already shows, and the supervisor
    /// delivered the same page again. A page that went stale is still asked for.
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
        let (library_id, read_model) = controller.read_with(cx, |library, _| {
            let subscription = library
                .session
                .subscription()
                .unwrap_or_else(|| panic!("no subscription"));
            let read_model = subscription
                .request_handle()
                .snapshot::<engine::read_models::LibraryStatusReadModel>(&LibraryQueryKey::Status)
                .and_then(|status| status.data)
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
