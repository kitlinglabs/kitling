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

/// Installs the process's sink, which also receives the runtime's timed write steps
/// (`runtime::timing`). Only the first install takes effect.
pub fn install(sink: &'static dyn Diagnostics) {
    if SINK.set(sink).is_ok() {
        runtime::timing::install(&RuntimeSteps);
    }
}

/// Forwards the runtime's timed write steps to the installed sink as milestones.
struct RuntimeSteps;

impl runtime::timing::StepSink for RuntimeSteps {
    fn begin(&self, step: runtime::timing::Step) -> u64 {
        sink().map_or(0, |sink| sink.begin(Milestone::from(step)))
    }

    fn end(&self, step: runtime::timing::Step, event_id: u64, elapsed: Duration) {
        if let Some(sink) = sink() {
            sink.end(Milestone::from(step), event_id, elapsed);
        }
    }
}

impl From<runtime::timing::Step> for Milestone {
    fn from(step: runtime::timing::Step) -> Self {
        match step {
            runtime::timing::Step::Commit => Self::MutationCommit,
            runtime::timing::Step::AttentionRecount => Self::AttentionRecount,
            runtime::timing::Step::SourceReferencesAfterCommit => Self::SourceReferencesAfterCommit,
        }
    }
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
    /// A window submitted a Library mutation (an add, edit, removal, Turn off, Keep, …).
    ResourceMutationSubmitted,
    /// The write lane's work for a mutation: its commit and any inline Harness delivery.
    ResourceMutation,
    /// A keystroke changed the Library's search field.
    QueryEdited,
    /// An accepted first page has been drawn; recorded at the start of the frame after it.
    PageFrame,
    /// A mutation's own commit inside the write lane (`runtime::timing::Step::Commit`).
    MutationCommit,
    /// The committed status's attention counted again (`runtime::timing`).
    AttentionRecount,
    /// The git sources cache told what a commit changed (`runtime::timing`).
    SourceReferencesAfterCommit,
    /// A committed mutation published to the query store and the windows.
    MutationPublication,
    /// A window's Library sources were read again and are current.
    SourcesCurrent,
    /// The views of a window first hold the expected result of the change it last submitted
    /// (its Resources gone, or switched off or on); the frame that draws it follows.
    ChangeShown,
    /// A window asked for a Delete sheet (Delete, a bulk Delete, Remove › Delete N
    /// everywhere), before any version or plan of its Resources is read.
    DeleteSheetRequested,
    /// Every member of the Delete sheet a window opened has its first plan answer, so Delete
    /// can be pressed.
    DeleteSheetReady,
    /// The interactive lane read one Resource's details.
    ResourceRead,
    /// The interactive lane read the versions of one or more Resources.
    RevisionsRead,
    /// The interactive lane read the deletion plans of a Delete sheet's members.
    DeletionPlansRead,
    /// The maintenance lane delivered to, or checked, the harnesses' folders.
    HarnessReconciliation,
    /// The write lane ran an automatic harness change (a copy taken in, a delivery repaired).
    AutomaticHarnessMutation,
    /// Any other lane job: drafts, revision files, Prompt and Context reads and writes, plugin
    /// adoption.
    LaneWork,
    /// The sources (every member's three-way plan) read into the query store.
    SourcesRead,
    /// The harnesses' plugins read into the query store.
    HarnessPluginsRead,
    /// The Library's Skills by name read into the query store.
    LibrarySkillsRead,
    /// A window applied one drained mailbox delivery (watch, status, sources, query keys,
    /// pending changes).
    LibraryDelivery,
    /// The status part of a window's delivery: the published read model taken in.
    StatusDelivery,
    /// Which Resources' permissions wait for the user, read again after the Library changed.
    WaitingApprovalsRead,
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
#[must_use = "the interval ends when dropped"]
pub struct Interval {
    milestone: Milestone,
    event_id: u64,
    started: Instant,
}

/// Starts timing `milestone`.
pub fn interval(milestone: Milestone) -> Interval {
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
