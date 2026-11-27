//! The Diagnostics port: privacy-safe lifecycle milestones for local performance profiles.
//!
//! Application and presentation code mark milestones here; the composition root installs the
//! sink (`infrastructure::performance` in the app). Without one (tests, the verify sandbox)
//! milestones are dropped. Which milestones are once-only is decided here, so callers behave the
//! same whether or not a sink is installed.

use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

/// Where milestones go.
pub trait Diagnostics: Send + Sync {
    /// Whether milestones are being captured, so a caller can skip optional work.
    fn enabled(&self) -> bool;
    /// One point-in-time milestone.
    fn event(&self, milestone: Milestone);
    /// The start of a timed milestone; returns the id its [`Diagnostics::end`] carries.
    fn begin(&self, milestone: Milestone) -> u64;
    /// The end of a timed milestone `begin` returned `event_id` for.
    fn end(&self, milestone: Milestone, event_id: u64, elapsed: Duration);
}

static SINK: OnceLock<&'static dyn Diagnostics> = OnceLock::new();
static FIRST_INDEXED_DATA: AtomicBool = AtomicBool::new(false);
static CONTENT_RENDERED: AtomicBool = AtomicBool::new(false);

/// Installs the process's sink. Only the first install takes effect.
pub fn install(sink: &'static dyn Diagnostics) {
    let _ = SINK.set(sink);
}

fn sink() -> Option<&'static dyn Diagnostics> {
    SINK.get().copied()
}

#[derive(Clone, Copy, Debug)]
pub enum Milestone {
    ProcessEntry,
    AppRunEntered,
    ComponentInitComplete,
    MenuBarReady,
    SupervisorRegistered,
    WindowRequested,
    /// Inside the platform's window creation: the window's renderer exists.
    WindowRendererReady,
    /// Inside the platform's window creation: the window was ordered to the front.
    WindowOrderedFront,
    /// The window's first display link started, so frames can be drawn.
    WindowDisplayLinkStarted,
    /// The platform window and its renderer exist; the shell is not built yet.
    WindowPlatformReady,
    WindowRootCreated,
    Reconcile,
    ResourcePage,
    FirstIndexedData,
    PageReceived,
    PageAccepted,
    ContentRendered,
    AfterContentFrame,
    SetupReadyRendered,
    AfterSetupReadyFrame,
    NativeAdoptionBatch,
    SourceObservation,
    ActivityObservation,
    /// A Resource add, edit, or removal was admitted.
    ResourceMutationSubmitted,
    /// The write lane's work for a mutation: its commit and any inline Harness delivery.
    ResourceMutation,
    /// A keystroke changed the Library's search field.
    QueryEdited,
    /// An accepted first page has been drawn; recorded at the start of the frame after it.
    PageFrame,
}

/// Whether milestones are being captured.
pub fn enabled() -> bool {
    sink().is_some_and(Diagnostics::enabled)
}

/// Records `milestone`.
pub fn event(milestone: Milestone) {
    if let Some(sink) = sink() {
        sink.event(milestone);
    }
}

/// The once-only flag for `milestone`, or `None` for milestones that may repeat.
const fn once_flag(milestone: Milestone) -> Option<&'static AtomicBool> {
    match milestone {
        Milestone::FirstIndexedData => Some(&FIRST_INDEXED_DATA),
        Milestone::ContentRendered => Some(&CONTENT_RENDERED),
        _ => None,
    }
}

/// Records `milestone` the first time it is reached; later calls record nothing. Returns whether
/// this call recorded it, so a caller can do one-time follow-up work such as a frame callback.
#[must_use]
pub fn event_once(milestone: Milestone) -> bool {
    let emitted = once_flag(milestone).is_some_and(|flag| flag.swap(true, Ordering::AcqRel));
    if !emitted {
        event(milestone);
    }
    !emitted
}

/// A timed milestone, ended when dropped.
pub(crate) struct Interval {
    milestone: Milestone,
    event_id: u64,
    started: Instant,
}

/// Starts timing `milestone`.
pub(crate) fn interval(milestone: Milestone) -> Interval {
    let event_id = sink().map_or(0, |sink| sink.begin(milestone));
    Interval {
        milestone,
        event_id,
        started: Instant::now(),
    }
}

impl Drop for Interval {
    fn drop(&mut self) {
        if let Some(sink) = sink() {
            sink.end(self.milestone, self.event_id, self.started.elapsed());
        }
    }
}
