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

pub trait Diagnostics: Send + Sync {
    fn enabled(&self) -> bool;
    fn event(&self, milestone: Milestone);
    fn begin(&self, milestone: Milestone) -> u64;
    fn end(&self, milestone: Milestone, event_id: u64, elapsed: Duration);
}

static SINK: OnceLock<&'static dyn Diagnostics> = OnceLock::new();
static FIRST_INDEXED_DATA: AtomicBool = AtomicBool::new(false);
static CONTENT_RENDERED: AtomicBool = AtomicBool::new(false);

pub fn install(sink: &'static dyn Diagnostics) {
    if SINK.set(sink).is_ok() {
        runtime::timing::install(&RuntimeSteps);
    }
}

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
    WindowRendererReady,
    WindowOrderedFront,
    /// The window's first display link started, so frames can be drawn.
    WindowDisplayLinkStarted,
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
    ResourceMutationSubmitted,
    ResourceMutation,
    QueryEdited,
    PageFrame,
    MutationCommit,
    AttentionRecount,
    SourceReferencesAfterCommit,
    MutationPublication,
    SourcesCurrent,
    ChangeShown,
    DeleteSheetRequested,
    /// Every member of the Delete sheet a window opened has its first plan answer, so Delete
    /// can be pressed.
    DeleteSheetReady,
    ResourceRead,
    RevisionsRead,
    DeletionPlansRead,
    HarnessReconciliation,
    AutomaticHarnessMutation,
    LaneWork,
    SourcesRead,
    HarnessPluginsRead,
    LibrarySkillsRead,
    LibraryDelivery,
    StatusDelivery,
    WaitingApprovalsRead,
}

pub fn enabled() -> bool {
    sink().is_some_and(Diagnostics::enabled)
}

pub fn event(milestone: Milestone) {
    if let Some(sink) = sink() {
        sink.event(milestone);
    }
}

const fn once_flag(milestone: Milestone) -> Option<&'static AtomicBool> {
    match milestone {
        Milestone::FirstIndexedData => Some(&FIRST_INDEXED_DATA),
        Milestone::ContentRendered => Some(&CONTENT_RENDERED),
        _ => None,
    }
}

#[must_use]
pub fn event_once(milestone: Milestone) -> bool {
    let emitted = once_flag(milestone).is_some_and(|flag| flag.swap(true, Ordering::AcqRel));
    if !emitted {
        event(milestone);
    }
    !emitted
}

#[must_use = "the interval ends when dropped"]
pub struct Interval {
    milestone: Milestone,
    event_id: u64,
    started: Instant,
}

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
