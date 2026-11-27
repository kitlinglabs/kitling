//! Filesystem observation task: debounced watcher batches and presence polling feeding the
//! Library scheduler. Batches reporting Harness folder changes hand off to the supervisor's
//! Harness detection.
//!
//! The task runs on the foreground because it publishes into the registry, but every step that
//! touches the filesystem (presence polls and native rearms) runs on the background executor.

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
use runtime::scheduling::{self, ActivityDebounce, Delay, LibraryScheduler, delay_unless_shutdown};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Weak,
    time::{Duration, Instant},
};

/// Everything needed to start one Library's native watches. Starting stats every root and
/// starts the native stream, so it runs only on the background executor.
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

/// One Library's running watch loop.
pub(super) struct WatchTask {
    task: Task<()>,
    /// Dropping it retires the loop: it admits what it still holds and stops.
    retire: Option<async_channel::Sender<()>>,
    /// The loop this one replaced, still handing over its work.
    retiring: Option<Task<()>>,
}

impl WatchTask {
    /// No loop: the watcher could not start, or a test delivers batches itself.
    pub(super) fn idle() -> Self {
        Self {
            task: Task::ready(()),
            retire: None,
            retiring: None,
        }
    }

    /// Replaces this loop with `next`. This one admits the events and usage activity it still
    /// holds, so nothing observed before the replacement is lost, then stops; `next` keeps it
    /// until then. Both watch for at most the refresh debounce, and their batches coalesce. A
    /// loop retired earlier and still handing over is kept too, never cancelled.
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

    /// The tasks quit awaits.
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

/// Waits for watcher messages, the next timed check, scheduler teardown, or retirement,
/// whichever is first.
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

/// Spawns the task that turns native watcher events into scheduler admission. Every wait in the
/// loop, including the refresh debounce, also observes scheduler teardown.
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
    // The loop owns the runtime; each filesystem-touching step moves it to the background
    // executor and back. However the loop ends, including by cancellation, the guard drops the
    // runtime on the background executor: stopping a native watcher blocks.
    let mut runtime = BackgroundDrop::new(cx.background_executor().clone(), runtime);
    let task = App::spawn(cx, async move |cx| {
        let executor = cx.background_executor().clone();
        loop {
            let timer = executor.timer(watch.time_until_next_check());
            let mut messages = match next_watch_wake(&watch.wake, &shutdown, &retired, timer).await
            {
                WatchWake::Stopped => break,
                WatchWake::Retired => {
                    watch.hand_over(cx, runtime.get());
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
                let mut invalidation = coalesce_watch_messages(&messages);
                if needs_refresh_debounce(invalidation.as_ref()) {
                    let debounce = executor.timer(DEBOUNCE_DELAY);
                    if delay_unless_shutdown(&shutdown, debounce).await == Delay::Shutdown {
                        break;
                    }
                    invalidation = watch.absorb_debounced_messages(runtime.get(), &mut messages);
                }
                if invalidation.as_ref().is_some_and(needs_rearm) {
                    let (returned, rearmed) = rearm(&executor, runtime.take(), &mut messages).await;
                    runtime.put(returned);
                    invalidation = rearmed;
                }
                if !watch.admit_batch(cx, &messages, invalidation, Instant::now()) {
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

/// Owns a watch runtime on the foreground and drops it on the background executor. Stopping a
/// native watcher blocks (`FSEvents` joins its run-loop thread), so it never runs on the
/// foreground.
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

/// Runs one filesystem-touching runtime step on the background executor, moving the runtime
/// there and back.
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

/// Rearms lost native watches. Events delivered while the native stream was stopped are lost,
/// so the batch also gains the runtime's catch-up invalidation.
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

/// Loop-owned watcher state. Methods return `false` once the registry is gone.
struct WatchLoop {
    wake: Receiver<()>,
    state: Weak<RefCell<LibraryRegistry>>,
    library: LibraryId,
    scheduler: LibraryScheduler,
    activity: ActivityDebounce,
    /// Source refreshes held while a Harness reconciliation is queued or running.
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

    /// The wait until the debounced activity or held source deadline, or the next presence poll.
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

    /// Folds events that arrived during the refresh debounce into the current batch.
    fn absorb_debounced_messages(
        &self,
        runtime: &dyn LibraryWatch,
        messages: &mut Vec<WatchMessage>,
    ) -> Option<WatchInvalidation> {
        while self.wake.try_recv().is_ok() {}
        messages.extend(runtime.drain_messages());
        coalesce_watch_messages(messages)
    }

    /// Records usage activity for the debounce and admits the batch's scheduler work before
    /// delivering it to subscribers. A batch reporting Harness folders appearing or vanishing
    /// re-detects Harnesses through the supervisor's single detection path, exactly as a
    /// configuration change does: that pass queues the refresh, scans, and reconciliation, and
    /// re-derives every Library's watches once it lands.
    fn admit_batch(
        &mut self,
        cx: &AsyncApp,
        messages: &[WatchMessage],
        mut invalidation: Option<WatchInvalidation>,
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
            &self.scheduler,
            messages,
            &mut invalidation,
            now,
        );
        let messages = without_echo.as_deref().unwrap_or(messages);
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

    /// While a Harness reconciliation is queued or running, its own deliveries keep changing
    /// harness folders: the batch's source refresh joins the held burst, and one trailing
    /// observation follows once changes go quiet (or the max wait passes). A burst already held
    /// keeps collecting until it is released.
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

    /// Admits everything this replaced loop still holds: undelivered events, without waiting
    /// for their debounce, and usage activity and held source refreshes before they are due.
    /// Its runtime is about to stop, so nothing is re-armed.
    fn hand_over(&mut self, cx: &AsyncApp, runtime: &dyn LibraryWatch) {
        let messages = runtime.drain_messages();
        if !messages.is_empty() {
            let invalidation = coalesce_watch_messages(&messages);
            if !self.admit_batch(cx, &messages, invalidation, Instant::now()) {
                return;
            }
        }
        let activity = self.activity.take_pending();
        let sources = self.held_sources.take_pending();
        self.release_held(activity, sources);
    }

    /// Admits the debounced usage observation and the held source refresh once each one's
    /// quiet period or max wait has passed.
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

/// Drops the parts of a batch that only report this process's own writes, and returns the
/// messages without them, or `None` when the batch is left as it is.
///
/// - The Library part, when it names specific Resources and a mutation of every one of them
///   settled moments ago: that settlement already published and invalidated everything the
///   batch would.
/// - The source part, when every path it reports lies in a harness folder a delivery, restore,
///   or removal wrote moments ago and that still holds exactly what the write left: the
///   reconciliation that wrote it already observed it.
fn drop_own_write_echo(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    scheduler: &LibraryScheduler,
    messages: &[WatchMessage],
    invalidation: &mut Option<WatchInvalidation>,
    now: Instant,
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
                        registration.mutations.wrote_all_recently(resource_ids, now)
                    })
            })
    });
    let sources_echo = current.sources.as_ref().is_some_and(|sources| {
        !sources.root_changed
            && !sources.request.full_scan
            && scheduler
                .own_harness_writes()
                .covers_all(sources.request.changed_paths(), now)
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

/// Splits usage activity out of the batch; it is trailing-debounced separately.
fn take_activity_request(
    invalidation: &mut Option<WatchInvalidation>,
) -> Option<ActivityScanRequest> {
    invalidation
        .as_mut()?
        .activity
        .take()
        .map(|change| change.request)
}

/// Admits `messages` the way the watch task admits a native batch: scheduler work first, then
/// delivery to the Library's subscribers.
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
    // A plugin record changed: the stamp-cached plugin observation reads it, and reconciles only
    // when what plugins provide changed. It runs whether or not automatic checks are paused,
    // since delivery to a harness that loads plugins depends on it.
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
