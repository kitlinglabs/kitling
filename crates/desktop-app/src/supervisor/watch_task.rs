//! Filesystem observation task: debounced watcher batches and presence polling feeding the
//! Library scheduler.
//!
//! The task publishes into the registry, so it runs on the foreground, but every step that touches
//! the filesystem runs on the background executor.

use super::SupervisorHandle;
use super::registry::{HarnessStates as _, LibraryRegistry};
use super::subscriber_delivery::deliver_messages;
use crate::{
    library_session::DEBOUNCE_DELAY,
    library_watch::{
        LibraryWatch, LibraryWatchError, LibraryWatcher, PresencePollSchedule, WatchInvalidation,
        WatchMessage, WatchRoots,
    },
};
use async_channel::Receiver;
use engine::ids::LibraryId;
use engine::library_runtime::SourceRefreshRequest;
use engine::usage::ActivityScanRequest;
use gpui::{App, AsyncApp, BackgroundExecutor, Task};
use runtime::harness_host::HarnessHost;
use runtime::scheduling::{self, ActivityDebounce, LibraryScheduler};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Weak,
    time::{Duration, Instant},
};

/// The longest a burst of changes waits. Shorter than an own delivery is remembered, or a run of
/// them would no longer be recognised by the time it is admitted.
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_millis(1_500);

pub(super) struct WatchSpec {
    pub(super) watcher: std::sync::Arc<dyn LibraryWatcher>,
    pub(super) root: PathBuf,
    pub(super) roots: super::registry::WatchRoots,
    pub(super) host: HarnessHost,
}

impl WatchSpec {
    pub(super) fn start(&self) -> Result<Option<Box<dyn LibraryWatch>>, LibraryWatchError> {
        self.watcher.start(&WatchRoots {
            root: &self.root,
            sources: &self.roots.sources,
            plugins: &self.roots.plugins,
            host: &self.host,
        })
    }
}

pub(super) struct WatchTask {
    task: Task<()>,
    retire: Option<async_channel::Sender<()>>,
    retiring: Option<Task<()>>,
}

impl WatchTask {
    pub(super) fn idle() -> Self {
        Self {
            task: Task::ready(()),
            retire: None,
            retiring: None,
        }
    }

    /// This loop admits what it still holds before it stops, so nothing observed before the
    /// replacement is lost. A loop retired earlier and still handing over is never cancelled.
    pub(super) fn replace_with(&mut self, cx: &App, mut next: Self) {
        let previous = std::mem::replace(self, Self::idle());
        drop(previous.retire);
        let task = previous.task;
        next.retiring = Some(match previous.retiring {
            None => task,
            Some(earlier) => cx.spawn(async move |_| {
                earlier.await;
                task.await;
            }),
        });
        *self = next;
    }

    pub(super) fn into_tasks(self) -> impl Iterator<Item = Task<()>> {
        std::iter::once(self.task).chain(self.retiring)
    }
}

enum WatchWake {
    Messages,
    Timer,
    Stopped,
    Retired,
}

async fn next_watch_wake(
    messages: &Receiver<()>,
    shutdown: &Receiver<()>,
    retire: &Receiver<()>,
    timer: Task<()>,
) -> WatchWake {
    use std::{future::Future as _, task::Poll};

    let mut stopped = std::pin::pin!(shutdown.recv());
    let mut retired = std::pin::pin!(retire.recv());
    let mut message = std::pin::pin!(messages.recv());
    let mut timer = std::pin::pin!(timer);
    std::future::poll_fn(|context| {
        if stopped.as_mut().poll(context).is_ready() {
            return Poll::Ready(WatchWake::Stopped);
        }
        if retired.as_mut().poll(context).is_ready() {
            return Poll::Ready(WatchWake::Retired);
        }
        if let Poll::Ready(result) = message.as_mut().poll(context) {
            return Poll::Ready(if result.is_ok() {
                WatchWake::Messages
            } else {
                WatchWake::Stopped
            });
        }
        if timer.as_mut().poll(context).is_ready() {
            return Poll::Ready(WatchWake::Timer);
        }
        Poll::Pending
    })
    .await
}

pub(super) fn spawn_watch_task(
    cx: &App,
    runtime: Box<dyn LibraryWatch>,
    state: Weak<RefCell<LibraryRegistry>>,
    library: LibraryId,
    scheduler: LibraryScheduler,
) -> WatchTask {
    let shutdown = scheduler.shutdown_signal();
    let (retire, retired) = async_channel::bounded::<()>(1);
    let mut watch = WatchLoop::new(runtime.as_ref(), state, library, scheduler);
    // However the loop ends, including by cancellation, the runtime drops off the foreground.
    let mut runtime = BackgroundDrop::new(cx.background_executor().clone(), runtime);
    let task = App::spawn(cx, async move |cx| {
        let executor = cx.background_executor().clone();
        loop {
            let timer = executor.timer(watch.time_until_next_check());
            let mut messages = match next_watch_wake(&watch.wake, &shutdown, &retired, timer).await
            {
                WatchWake::Stopped => break,
                WatchWake::Retired => {
                    // The replacement starts from what is there now, so only this loop can tell
                    // that a harness was installed since its last poll.
                    let (returned, messages) =
                        off_foreground(&executor, runtime.take(), |runtime| {
                            let mut messages = runtime.drain_messages();
                            messages.extend(runtime.poll_presence().map(WatchMessage::Event));
                            messages
                        })
                        .await;
                    runtime.put(returned);
                    watch.hand_over(cx, &messages).await;
                    break;
                }
                WatchWake::Messages => runtime.get_mut().drain_messages(),
                WatchWake::Timer => Vec::new(),
            };
            if watch.presence_poll_due() {
                let (returned, change) =
                    off_foreground(&executor, runtime.take(), |runtime| runtime.poll_presence())
                        .await;
                runtime.put(returned);
                if let Some(change) = change {
                    messages.push(WatchMessage::Event(change));
                }
            }
            if !messages.is_empty() {
                let reported = Instant::now();
                let mut invalidation = coalesce_watch_messages(&messages);
                if needs_refresh_debounce(invalidation.as_ref()) {
                    let burst_ended = watch
                        .absorb_burst(
                            &executor,
                            runtime.get(),
                            (&shutdown, &retired),
                            &mut messages,
                        )
                        .await;
                    if !burst_ended {
                        break;
                    }
                    invalidation = coalesce_watch_messages(&messages);
                }
                if invalidation.as_ref().is_some_and(needs_rearm) {
                    let (returned, rearmed) = rearm(&executor, runtime.take(), &mut messages).await;
                    runtime.put(returned);
                    invalidation = rearmed;
                }
                let sources_echo = is_own_source_echo(
                    &executor,
                    &watch.scheduler,
                    invalidation.as_ref(),
                    reported,
                )
                .await;
                if !watch.admit_batch(
                    cx,
                    &messages,
                    invalidation,
                    sources_echo,
                    reported,
                    Instant::now(),
                ) {
                    break;
                }
            }
            if !watch.release_due_activity() {
                break;
            }
        }
    });
    WatchTask {
        task,
        retire: Some(retire),
        retiring: None,
    }
}

/// Stopping a native watcher blocks (`FSEvents` joins its run-loop thread), so it never runs on
/// the foreground.
pub(super) struct BackgroundDrop {
    executor: BackgroundExecutor,
    runtime: Option<Box<dyn LibraryWatch>>,
}

#[expect(
    clippy::expect_used,
    reason = "the loop takes the runtime only across one await and always puts it back"
)]
impl BackgroundDrop {
    pub(super) fn new(executor: BackgroundExecutor, runtime: Box<dyn LibraryWatch>) -> Self {
        Self {
            executor,
            runtime: Some(runtime),
        }
    }

    fn get(&self) -> &dyn LibraryWatch {
        self.runtime
            .as_deref()
            .expect("the watch runtime is only taken across one await")
    }

    fn get_mut(&mut self) -> &mut dyn LibraryWatch {
        self.runtime
            .as_deref_mut()
            .expect("the watch runtime is only taken across one await")
    }

    fn take(&mut self) -> Box<dyn LibraryWatch> {
        self.runtime
            .take()
            .expect("the watch runtime is only taken across one await")
    }

    fn put(&mut self, runtime: Box<dyn LibraryWatch>) {
        self.runtime = Some(runtime);
    }
}

impl Drop for BackgroundDrop {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            self.executor.spawn(async move { drop(runtime) }).detach();
        }
    }
}

#[allow(
    clippy::future_not_send,
    reason = "awaited by the watch task on the single-threaded GPUI foreground executor"
)]
async fn off_foreground<R: Send + 'static>(
    executor: &BackgroundExecutor,
    mut runtime: Box<dyn LibraryWatch>,
    step: impl FnOnce(&mut Box<dyn LibraryWatch>) -> R + Send + 'static,
) -> (Box<dyn LibraryWatch>, R) {
    executor
        .spawn(async move {
            let result = step(&mut runtime);
            (runtime, result)
        })
        .await
}

#[allow(
    clippy::future_not_send,
    reason = "awaited by the watch task on the single-threaded GPUI foreground executor"
)]
async fn rearm(
    executor: &BackgroundExecutor,
    runtime: Box<dyn LibraryWatch>,
    messages: &mut Vec<WatchMessage>,
) -> (Box<dyn LibraryWatch>, Option<WatchInvalidation>) {
    let (runtime, (rearmed, catch_up)) = off_foreground(executor, runtime, |runtime| {
        (runtime.rearm(), runtime.catch_up_invalidation())
    })
    .await;
    if let Err(error) = rearmed {
        messages.push(WatchMessage::Error(error.to_string()));
    }
    messages.push(WatchMessage::Event(catch_up));
    (runtime, coalesce_watch_messages(messages))
}

struct WatchLoop {
    wake: Receiver<()>,
    state: Weak<RefCell<LibraryRegistry>>,
    library: LibraryId,
    scheduler: LibraryScheduler,
    activity: ActivityDebounce,
    held_sources: ActivityDebounce<SourceRefreshRequest>,
    presence_poll: PresencePollSchedule,
}

impl WatchLoop {
    fn new(
        runtime: &dyn LibraryWatch,
        state: Weak<RefCell<LibraryRegistry>>,
        library: LibraryId,
        scheduler: LibraryScheduler,
    ) -> Self {
        Self {
            wake: runtime.receiver(),
            state,
            library,
            scheduler,
            activity: ActivityDebounce::default(),
            held_sources: ActivityDebounce::default(),
            presence_poll: PresencePollSchedule::starting_at(Instant::now()),
        }
    }

    fn time_until_next_check(&self) -> Duration {
        let wake_at = [self.activity.deadline(), self.held_sources.deadline()]
            .into_iter()
            .flatten()
            .fold(self.presence_poll.deadline(), Instant::min);
        wake_at.saturating_duration_since(Instant::now())
    }

    fn presence_poll_due(&mut self) -> bool {
        let energy_constrained = self
            .state
            .upgrade()
            .is_some_and(|state| state.borrow().energy_constrained);
        self.presence_poll
            .take_due(Instant::now(), energy_constrained)
    }

    /// Takes in what follows until [`DEBOUNCE_DELAY`] passes with nothing new, so a checkout or a
    /// sync is read once it is done. `false` when the Library is closing.
    #[allow(
        clippy::future_not_send,
        reason = "awaited by the watch task on the single-threaded GPUI foreground executor"
    )]
    async fn absorb_burst(
        &self,
        executor: &BackgroundExecutor,
        runtime: &dyn LibraryWatch,
        (shutdown, retired): (&Receiver<()>, &Receiver<()>),
        messages: &mut Vec<WatchMessage>,
    ) -> bool {
        let latest = executor.now() + MAX_DEBOUNCE_WAIT;
        loop {
            let quiet = DEBOUNCE_DELAY.min(latest.saturating_duration_since(executor.now()));
            let timer = executor.timer(quiet);
            match next_watch_wake(&self.wake, shutdown, retired, timer).await {
                WatchWake::Messages => messages.extend(runtime.drain_messages()),
                // A retired loop admits this batch, then hands over the rest.
                WatchWake::Timer | WatchWake::Retired => return true,
                WatchWake::Stopped => return false,
            }
        }
    }

    /// `reported` is when the batch began: an own write is recognised by that, however long the
    /// rest of the batch took.
    fn admit_batch(
        &mut self,
        cx: &AsyncApp,
        messages: &[WatchMessage],
        mut invalidation: Option<WatchInvalidation>,
        sources_echo: bool,
        reported: Instant,
        now: Instant,
    ) -> bool {
        let detect_harnesses = invalidation
            .as_ref()
            .is_some_and(WatchInvalidation::harness_detection_refresh);
        if let Some(request) = take_activity_request(&mut invalidation) {
            self.activity.record(request, now);
        }
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        let without_echo = drop_own_write_echo(
            &mut state.borrow_mut(),
            &self.library,
            messages,
            &mut invalidation,
            sources_echo,
            reported,
        );
        let messages = without_echo.as_deref().unwrap_or(messages);
        if let Some(sources) = invalidation
            .as_ref()
            .and_then(|invalidation| invalidation.sources.as_ref())
        {
            let handle = SupervisorHandle {
                state: std::rc::Rc::clone(&state),
            };
            cx.update(|cx| {
                handle.read_observed_project_changes(&self.library, &sources.request, cx);
            });
        }
        self.hold_sources_during_reconciliation(&mut invalidation, now);
        // Usage activity alone queues nothing and changes nothing a subscriber shows until its
        // debounced scan lands, nor does a held source change. A watcher error never reaches
        // here: it coalesces to a full invalidation.
        if invalidation.as_ref() == Some(&WatchInvalidation::default()) {
            return true;
        }
        let paused = state.borrow().energy_constrained;
        enqueue_watch_invalidation_work(
            &self.scheduler,
            invalidation.as_ref(),
            paused,
            detect_harnesses,
        );
        deliver_messages(
            &mut state.borrow_mut(),
            &self.library,
            messages,
            invalidation.as_ref(),
        );
        if detect_harnesses {
            let _span = scheduling::observation_span("harness_detection", None).entered();
            cx.update(|cx| {
                let handle = SupervisorHandle { state };
                let mut registry = handle.state.borrow_mut();
                let previous_active = registry.harness_read_model().active();
                registry.detect_harnesses(&handle, cx, Some(previous_active));
            });
        }
        true
    }

    fn hold_sources_during_reconciliation(
        &mut self,
        invalidation: &mut Option<WatchInvalidation>,
        now: Instant,
    ) {
        let Some(current) = invalidation.as_mut() else {
            return;
        };
        if current.sources.is_none()
            || !(self.held_sources.is_pending() || self.scheduler.harness_reconciliation_busy())
        {
            return;
        }
        if let Some(sources) = current.sources.take() {
            tracing::debug!("source refresh held while a harness reconciliation runs");
            self.held_sources.record(sources.request, now);
        }
    }

    #[allow(
        clippy::future_not_send,
        reason = "awaited by the watch task on the single-threaded GPUI foreground executor"
    )]
    async fn hand_over(&mut self, cx: &AsyncApp, messages: &[WatchMessage]) {
        if !messages.is_empty() {
            let invalidation = coalesce_watch_messages(messages);
            let now = Instant::now();
            let sources_echo = is_own_source_echo(
                cx.background_executor(),
                &self.scheduler,
                invalidation.as_ref(),
                now,
            )
            .await;
            if !self.admit_batch(cx, messages, invalidation, sources_echo, now, now) {
                return;
            }
        }
        let activity = self.activity.take_pending();
        let sources = self.held_sources.take_pending();
        self.release_held(activity, sources);
    }

    fn release_due_activity(&mut self) -> bool {
        let now = Instant::now();
        let activity = self.activity.take_due(now);
        let sources = self.held_sources.take_due(now);
        self.release_held(activity, sources)
    }

    fn release_held(
        &self,
        activity: Option<ActivityScanRequest>,
        sources: Option<SourceRefreshRequest>,
    ) -> bool {
        if activity.is_none() && sources.is_none() {
            return true;
        }
        let _span = scheduling::observation_span("activity_watch", None).entered();
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        self.scheduler
            .set_automatic_paused(state.borrow().energy_constrained);
        if !self
            .scheduler
            .enqueue_automatic_observation(false, sources, activity)
        {
            tracing::warn!("debounced observation was not admitted");
        }
        true
    }
}

fn needs_refresh_debounce(invalidation: Option<&WatchInvalidation>) -> bool {
    invalidation
        .is_some_and(|invalidation| invalidation.library_refresh() || invalidation.source_refresh())
}

fn needs_rearm(invalidation: &WatchInvalidation) -> bool {
    invalidation.root_changed()
        || invalidation.needs_source_rearm()
        || invalidation.needs_activity_rearm()
        || invalidation.needs_plugin_rearm()
}

/// Whether the batch's source changes are only what this process just wrote.
async fn is_own_source_echo(
    executor: &BackgroundExecutor,
    scheduler: &LibraryScheduler,
    invalidation: Option<&WatchInvalidation>,
    now: Instant,
) -> bool {
    let Some(sources) = invalidation.and_then(|invalidation| invalidation.sources.as_ref()) else {
        return false;
    };
    if sources.root_changed || sources.request.full_scan {
        return false;
    }
    let writes = scheduler.own_harness_writes();
    let paths = sources.request.changed_paths().to_vec();
    executor
        .spawn(async move { writes.covers_all(&paths, now) })
        .await
}

fn drop_own_write_echo(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    messages: &[WatchMessage],
    invalidation: &mut Option<WatchInvalidation>,
    sources_echo: bool,
    reported: Instant,
) -> Option<Vec<WatchMessage>> {
    let current = invalidation.as_mut()?;
    let library_echo = current.library.as_ref().is_some_and(|change| {
        !change.root_changed
            && !change.rescan
            && change.resource_ids.as_deref().is_some_and(|resource_ids| {
                state
                    .libraries
                    .get_mut(library)
                    .is_some_and(|registration| {
                        registration
                            .changes
                            .wrote_all_recently(resource_ids, reported)
                    })
            })
    });
    if !library_echo && !sources_echo {
        return None;
    }
    let strip = |trigger: &mut WatchInvalidation| {
        if library_echo {
            trigger.library = None;
        }
        if sources_echo {
            trigger.sources = None;
        }
    };
    strip(current);
    Some(
        messages
            .iter()
            .filter_map(|message| match message {
                WatchMessage::Event(trigger) => {
                    let mut trigger = trigger.clone();
                    strip(&mut trigger);
                    (trigger != WatchInvalidation::default())
                        .then_some(WatchMessage::Event(trigger))
                }
                WatchMessage::Error(_) => Some(message.clone()),
            })
            .collect(),
    )
}

fn take_activity_request(
    invalidation: &mut Option<WatchInvalidation>,
) -> Option<ActivityScanRequest> {
    invalidation
        .as_mut()?
        .activity
        .take()
        .map(|change| change.request)
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn admit_test_batch(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    messages: &[WatchMessage],
) {
    let invalidation = coalesce_watch_messages(messages);
    let paused = state.energy_constrained;
    if let Some(registration) = state.libraries.get(library) {
        enqueue_watch_invalidation_work(
            &registration.scheduler,
            invalidation.as_ref(),
            paused,
            false,
        );
    }
    deliver_messages(state, library, messages, invalidation.as_ref());
}

pub(super) fn coalesce_watch_messages(messages: &[WatchMessage]) -> Option<WatchInvalidation> {
    WatchInvalidation::coalesce(messages.iter().map(|message| match message {
        WatchMessage::Event(invalidation) => invalidation.clone(),
        WatchMessage::Error(_) => WatchInvalidation::continuity_lost(),
    }))
}

fn enqueue_watch_invalidation_work(
    scheduler: &LibraryScheduler,
    invalidation: Option<&WatchInvalidation>,
    paused: bool,
    detection_refreshing: bool,
) {
    let _span = scheduling::observation_span("filesystem", None).entered();
    let refresh =
        invalidation.is_some_and(WatchInvalidation::library_refresh) && !detection_refreshing;
    let source_request = invalidation.and_then(WatchInvalidation::source_refresh_request);
    let activity_request = invalidation.and_then(WatchInvalidation::activity_scan_request);
    tracing::debug!(
        trigger = "filesystem",
        paused,
        refresh,
        source_roots = source_request
            .as_ref()
            .map_or(0, |request| request.dirty_roots.len()),
        source_paths = source_request
            .as_ref()
            .map_or(0, |request| request.changed_paths().len()),
        source_full_scan = source_request
            .as_ref()
            .is_some_and(|request| request.full_scan),
        activity = activity_request.is_some(),
        "watch batch admitted"
    );
    scheduler.set_automatic_paused(paused);
    // Runs even while automatic checks are paused: delivery to a harness that loads plugins
    // depends on it.
    if invalidation.is_some_and(WatchInvalidation::plugin_observation)
        && !scheduler.enqueue_plugin_observation()
    {
        tracing::warn!("plugin record invalidation was not admitted");
    }
    if (refresh || source_request.is_some() || activity_request.is_some())
        && !scheduler.enqueue_automatic_observation(refresh, source_request, activity_request)
    {
        tracing::warn!("filesystem invalidation was not admitted");
    }
}

#[cfg(test)]
#[path = "watch_task_tests.rs"]
mod tests;
