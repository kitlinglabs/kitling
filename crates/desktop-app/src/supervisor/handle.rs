//! Process-level supervisor operations: Harness configuration, registration, and lifecycle.

use super::registry::{
    HarnessDetectionCache, HarnessStates as _, LibraryRegistry, OpenHandoff, OpeningEntry,
    ShutdownWork, open_library, prepare_root, reconfigure,
};
use super::{LibrarySubscription, LibrarySubscriptionInterest, SupervisorHandle};
use domain::harness::HarnessId;
use engine::ids::LibraryId;
use engine::library_runtime::SourceRefreshRequest;
use futures::FutureExt as _;
use gpui::{App, AppContext as _, AsyncApp, BackgroundExecutor, Task};
use runtime::errors::SupervisorError;
use runtime::scheduling::SubscriberId;
use std::path::{Path, PathBuf};

fn detected(
    read_model: &engine::harness_catalog::HarnessConfigurationReadModel,
) -> impl Iterator<Item = HarnessId> + '_ {
    read_model
        .harnesses
        .iter()
        .filter(|state| state.detected)
        .map(|state| state.harness)
}

impl SupervisorHandle {
    /// Windows re-render only when it changed.
    pub(super) fn publish_harness_availability(&self, cx: &mut App) {
        let (availability, read_model, detection_landed, root_changes) = {
            let state = self.state.borrow();
            let Some(availability) = state.harness_availability.clone() else {
                return;
            };
            (
                availability,
                state.current_harness_read_model(),
                matches!(state.harness_detection, HarnessDetectionCache::Detected(..)),
                state.root_changes.clone(),
            )
        };
        availability.update(cx, |availability, cx| {
            if availability.read_model != read_model
                || availability.detection_landed != detection_landed
                || availability.root_changes != root_changes
            {
                availability.read_model = read_model;
                availability.detection_landed = detection_landed;
                availability.root_changes = root_changes;
                cx.notify();
            }
        });
    }

    /// Looks now for harnesses installed or removed since the last detection, off the foreground
    /// and whatever the Mac's energy state: a person is waiting to see them. When the ones found
    /// are the ones known, nothing else is read again.
    pub fn look_for_harnesses(&self, cx: &App) -> Task<()> {
        let (detector, host) = {
            let state = self.state.borrow();
            (
                std::sync::Arc::clone(&state.harness_detector),
                state.harness_host.clone(),
            )
        };
        let state = std::rc::Rc::downgrade(&self.state);
        cx.spawn(async move |cx| {
            let found = cx.background_spawn(async move { detector(&host) }).await;
            cx.update(|cx| {
                let Some(state) = state.upgrade() else {
                    return;
                };
                let handle = Self { state };
                let mut registry = handle.state.borrow_mut();
                let known = registry.current_harness_read_model();
                // A pass already under way reports what changed itself.
                if registry.harness_detection_pass.is_none()
                    && detected(&found).ne(detected(&known))
                {
                    registry.detect_harnesses(&handle, cx, Some(known.active()));
                }
            });
        })
    }

    pub fn use_new_harness_folder(&self, harness: HarnessId, cx: &mut App) {
        {
            let mut state = self.state.borrow_mut();
            state
                .root_changes
                .retain(|change| change.harness != harness);
            state.harness_host.release_delivery(harness);
            for registration in state.libraries.values() {
                let _ = registration
                    .scheduler
                    .enqueue_harness_reconciliation(harness);
            }
        }
        self.publish_harness_availability(cx);
    }

    /// For the rest of this session Kitling delivers nothing to `harness`'s new folder, so the
    /// folder it used before stays as it was.
    pub fn keep_previous_harness_folder(&self, harness: HarnessId, cx: &mut App) {
        self.state
            .borrow_mut()
            .root_changes
            .retain(|change| change.harness != harness);
        self.publish_harness_availability(cx);
    }

    /// Applies the selection at once; reconciliation and re-armed watchers follow once the
    /// background re-detection lands, so they always see the new configuration.
    pub fn configure_harnesses(
        &self,
        cx: &mut App,
        confirmed: bool,
        enabled_harnesses: impl IntoIterator<Item = HarnessId>,
    ) -> bool {
        let enabled_harnesses = engine::harness_catalog::harnesses_from_mask(
            engine::harness_catalog::harnesses_to_mask(enabled_harnesses),
        );
        {
            let mut state = self.state.borrow_mut();
            let previous = state.harness_host.snapshot();
            if previous.confirmed == confirmed && previous.enabled_harnesses == enabled_harnesses {
                return false;
            }
            // Until the fresh pass lands, the cached detection re-applied stands in for it.
            let previous_active = state.harness_read_model().active();
            state
                .harness_host
                .replace(confirmed, enabled_harnesses.iter().copied());
            let configuration = state.harness_host.snapshot();
            if let HarnessDetectionCache::Detected(read_model, _) = &mut state.harness_detection {
                reconfigure(read_model, &configuration);
            }
            state.detect_harnesses(self, cx, Some(previous_active));
        }
        self.publish_harness_availability(cx);
        true
    }

    pub fn set_automatic_source_checks(&self, enabled: bool, cx: &App) {
        let libraries = {
            let mut state = self.state.borrow_mut();
            state.automatic_source_checks = enabled;
            state.refresh_harness_source_roots(self, cx, true);
            if enabled {
                for registration in state.libraries.values() {
                    let _ = registration.scheduler.enqueue_reconcile(
                        engine::library_runtime::ReconcileRequest::refresh_and_sources(
                            SourceRefreshRequest::full_scan(),
                        ),
                    );
                }
            }
            state.libraries.keys().cloned().collect::<Vec<_>>()
        };
        for library in libraries {
            self.read_harness_plugins_again(&library, cx);
        }
    }

    /// Runs adoption now rather than on the next plugin change.
    pub fn adopt_harness_plugins(&self) {
        for registration in self.state.borrow().libraries.values() {
            let _ = registration.scheduler.enqueue_plugin_adoption();
        }
    }

    /// Opening runs on the background executor; an existing registration is reused.
    pub fn register_library(
        &self,
        cx: &App,
        data_root: &Path,
    ) -> Task<Result<LibrarySubscription, SupervisorError>> {
        self.register_library_with_interest(cx, data_root, LibrarySubscriptionInterest::WINDOW)
    }

    pub fn register_library_with_interest(
        &self,
        cx: &App,
        data_root: &Path,
        interest: LibrarySubscriptionInterest,
    ) -> Task<Result<LibrarySubscription, SupervisorError>> {
        if self.state.borrow().shutting_down {
            return Task::ready(Err(SupervisorError::ShuttingDown));
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(error) = self.state.borrow_mut().refuse_next_registration.take() {
            return Task::ready(Err(error));
        }
        let handle = self.clone();
        let data_root = data_root.to_path_buf();
        cx.spawn(async move |cx| open_and_subscribe(&handle, &data_root, interest, cx).await)
    }

    /// For tests of what a registration serves rather than how it is scheduled.
    #[cfg(any(test, feature = "test-support"))]
    pub fn register_library_blocking(
        &self,
        cx: &App,
        data_root: &Path,
    ) -> Result<LibrarySubscription, SupervisorError> {
        let root = prepare_root(data_root)?;
        let interest = LibrarySubscriptionInterest::WINDOW;
        let mut state = self.state.borrow_mut();
        if let Some(subscribed) = state.subscribe_if_registered(self.clone(), &root, interest) {
            return subscribed;
        }
        let detection_ticket = state.next_detection_ticket();
        let release = state.owner_release(&root);
        let opened = open_library(
            &root,
            &state.harness_host,
            state.automatic_source_checks,
            detection_ticket,
            std::sync::Arc::clone(&state.library_watcher),
            release,
        )?;
        state
            .register_opened(self, cx, opened)
            .map_err(|refused| refused.error)?;
        state
            .subscribe_if_registered(self.clone(), &root, interest)
            .unwrap_or(Err(SupervisorError::RegistrationLost))
    }

    pub(super) fn unregister_library(&self, library: &LibraryId, subscriber: SubscriberId) {
        self.state
            .borrow_mut()
            .unregister_library(library, subscriber);
    }

    pub(super) fn unsubscribe(&self, library: &LibraryId, subscriber: SubscriberId) {
        self.state.borrow_mut().unsubscribe(library, subscriber);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn refuse_next_registration_for_test(&self, error: SupervisorError) {
        self.state.borrow_mut().refuse_next_registration = Some(error);
    }
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn hold_open_for_test(&self) -> async_channel::Sender<()> {
        let (release, gate) = async_channel::bounded(1);
        self.state.borrow_mut().open_gate = Some(gate);
        release
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_query_for_test(
        &self,
        library: &LibraryId,
        key: &crate::library_queries::LibraryQueryKey,
        error: SupervisorError,
    ) {
        let mut state = self.state.borrow_mut();
        let Some(registration) = state.libraries.get_mut(library) else {
            panic!("fail_query_for_test: the Library is not registered");
        };
        registration.queries.fail_key(key, error);
        super::subscriber_delivery::deliver_query_update(&mut state, library, key);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn invalidate_prompt_queries_for_test(&self, library: &LibraryId) {
        super::subscriber_delivery::invalidate_prompt_queries(
            &mut self.state.borrow_mut(),
            library,
        );
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn invalidate_context_queries_for_test(&self, library: &LibraryId) {
        super::subscriber_delivery::invalidate_context_queries(
            &mut self.state.borrow_mut(),
            library,
        );
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn invalidate_sources_for_test(&self, library: &LibraryId) {
        super::subscriber_delivery::invalidate_sources(&mut self.state.borrow_mut(), library);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn invalidate_resource_queries_for_test(&self, library: &LibraryId, explicit: bool) {
        self.state
            .borrow_mut()
            .invalidate_resource_queries(library, explicit);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn take_harness_reconciliation_for_test(&self, library: &LibraryId) -> bool {
        let state = self.state.borrow();
        let Some(registration) = state.libraries.get(library) else {
            panic!("take_harness_reconciliation_for_test: the Library is not registered");
        };
        std::iter::from_fn(|| {
            registration
                .scheduler
                .take_next_scheduled(runtime::scheduling::LibraryExecutionClass::Maintenance)
        })
        .filter(|work| {
            matches!(
                work,
                runtime::scheduling::ScheduledLibraryWork::HarnessReconciliation(_)
            )
        })
        .count()
            != 0
    }

    /// Libraries registered from now on deliver to the Harnesses detected under `home`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn use_scratch_home_for_test(&self, home: &std::path::Path) {
        self.state.borrow_mut().harness_host =
            runtime::harness_host::HarnessHost::at_home(home, false, []);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn command_line_host_for_test(&self) -> std::sync::Arc<runtime::host::Host> {
        self.state
            .borrow()
            .agent_hosts
            .find(None)
            .unwrap_or_else(|error| panic!("no Library serves the command line: {}", error.message))
    }

    #[cfg(test)]
    pub(crate) fn automatic_source_checks_for_test(&self) -> bool {
        self.state.borrow().automatic_source_checks
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn shutdown(&self) {
        drop(self.state.borrow_mut().take_shutdown_tasks(None));
    }

    /// GPUI bounds quit futures by `SHUTDOWN_TIMEOUT` while parking the main thread, so every
    /// future awaited by [`ShutdownWork::drain`] must be driven by a background thread.
    pub(super) fn begin_shutdown(&self, background: &BackgroundExecutor) -> ShutdownWork {
        self.state
            .borrow_mut()
            .take_shutdown_tasks(Some(background))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn shutdown_and_drain(
        &self,
        background: &BackgroundExecutor,
    ) -> impl Future<Output = ()> + Send + use<> {
        self.begin_shutdown(background).drain()
    }

    /// Native watches must be recreated after a sleep/wake cycle; each Library then gets one
    /// automatic catch-up observation.
    pub fn rearm_all(&self, cx: &App) {
        self.state.borrow_mut().rearm_all(self, cx);
    }

    /// Holds only watcher-triggered refreshes; explicit user actions keep running.
    pub fn set_energy_constrained(&self, constrained: bool) {
        self.state.borrow_mut().set_energy_constrained(constrained);
    }
}

/// A folder already opening is awaited rather than opened again, and a failed open fails everyone
/// awaiting it.
#[expect(
    clippy::future_not_send,
    reason = "holds GPUI Rc<RefCell<LibraryRegistry>> across awaits on the foreground executor"
)]
async fn open_and_subscribe(
    handle: &SupervisorHandle,
    data_root: &Path,
    interest: LibrarySubscriptionInterest,
    cx: &AsyncApp,
) -> Result<LibrarySubscription, SupervisorError> {
    let data_root = data_root.to_path_buf();
    let root = cx
        .background_spawn(async move { prepare_root(&data_root) })
        .await?;
    loop {
        let opening = {
            let mut state = handle.state.borrow_mut();
            if let Some(subscribed) = state.subscribe_if_registered(handle.clone(), &root, interest)
            {
                return subscribed;
            }
            if let Some(opening) = state.opening.get(&root) {
                opening.task.clone()
            } else {
                let opening = start_open(handle, &mut state, root.clone(), cx);
                let task = opening.task.clone();
                state.opening.insert(root.clone(), opening);
                task
            }
        };
        opening.await?;
    }
}

fn start_open(
    handle: &SupervisorHandle,
    registry: &mut LibraryRegistry,
    root: PathBuf,
    cx: &AsyncApp,
) -> OpeningEntry {
    let state = std::rc::Rc::downgrade(&handle.state);
    let host = registry.harness_host.clone();
    let automatic_source_checks = registry.automatic_source_checks;
    let detection_ticket = registry.next_detection_ticket();
    let watcher = std::sync::Arc::clone(&registry.library_watcher);
    let release = registry.owner_release(&root);
    let gate = registry.open_gate();
    let handoff = std::sync::Arc::new(OpenHandoff::new());
    let (background_done_tx, background_done) = async_channel::bounded::<()>(1);
    let bg_handoff = std::sync::Arc::clone(&handoff);
    let fg_handoff = std::sync::Arc::clone(&handoff);
    let task = cx
        .spawn(async move |cx| {
            let opening_root = root.clone();
            let taken = if fg_handoff.is_shutting_down() {
                Err(SupervisorError::ShuttingDown)
            } else {
                cx.background_spawn(async move {
                    let _done = background_done_tx;
                    if let Some(gate) = gate {
                        let _ = gate.recv().await;
                    }
                    if bg_handoff.is_shutting_down() {
                        return Err(SupervisorError::ShuttingDown);
                    }
                    let opened = open_library(
                        &opening_root,
                        &host,
                        automatic_source_checks,
                        detection_ticket,
                        watcher,
                        release,
                    )?;
                    bg_handoff.store_opened(opened)
                })
                .await
                .and_then(|()| fg_handoff.take_opened())
            };
            let (registered, refused) = cx.update(|cx| {
                let Some(state) = state.upgrade() else {
                    return (
                        Err(SupervisorError::RegistrationLost),
                        taken.ok().map(Box::new),
                    );
                };
                let handle = SupervisorHandle { state };
                // Only the registry's own handle is left, so nobody would ever unregister it.
                let abandoned = handle
                    .state
                    .borrow()
                    .opening
                    .get(&root)
                    .and_then(|entry| entry.task.strong_count())
                    == Some(1);
                let settled = match taken {
                    Ok(opened) if abandoned => (
                        Err(SupervisorError::RegistrationLost),
                        Some(Box::new(opened)),
                    ),
                    Ok(opened) => match handle
                        .state
                        .borrow_mut()
                        .register_opened(&handle, cx, opened)
                    {
                        Ok(()) => (Ok(()), None),
                        Err(refused) => (Err(refused.error), Some(refused.opened)),
                    },
                    Err(error) => (Err(error), None),
                };
                handle.publish_harness_availability(cx);
                settled
            });
            // Released before the open settles, so quit awaiting it finds the Library free.
            // Stopping its native watcher blocks, so never on the foreground.
            if let Some(refused) = refused {
                cx.background_spawn(async move { drop(refused) }).await;
            }
            cx.update(|_| {
                if let Some(state) = state.upgrade() {
                    // Safe to drop the registry's handle on this task: it settles in this poll.
                    let opening = state.borrow_mut().opening.remove(&root);
                    drop(opening);
                }
            });
            registered
        })
        .shared();
    OpeningEntry {
        task,
        handoff,
        background_done,
    }
}
