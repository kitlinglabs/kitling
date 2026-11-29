//! Who runs evals, and when (docs/evals-plan.md, Runtime and Checks): one [`EvalRuns`] per open
//! Library, owned by the app rather than by any window or page.
//!
//! It holds the Library's one run in flight (its progress, the harnesses skipped, and its
//! cancel), starts the person's runs, and starts the checks that fall due (`due_check`) whenever
//! the Library changes, whichever page shows and whether or not any shows. When a run ends it
//! submits what the check decided (`CheckResult::follow_up`) and tells its observers. Quitting
//! stops the run and waits, bounded, for its thread to end, so no harness child outlives the app.
//! The Evals page only subscribes and renders. Nothing runs before Set up evals is saved: a run
//! uses its harnesses and models, and no check starts without it.
//!
//! A run an agent started (docs/mcp-agent-ux-plan.md, 5.7) runs in this app's runtime too, but
//! the protocol host starts it, not this object. It is followed from the Library's eval lane
//! ([`EvalLibrary::running_run`], woken by [`EvalLibrary::watch_lane`]) and shown as the run in
//! flight, with Stop, the way the person's own runs are.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::time::Duration;

use async_channel::Receiver;
use domain::eval_run::EvalRunId;
use domain::eval_suite::CaseId;
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use engine::eval_checks::{EvalRunStart, RunSubject, due_check};
use engine::eval_overview::EvalOverview;
use engine::ids::LibraryId;
use engine::mutations::LibraryMutation;
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, Subscription, Task};
use runtime::evals::{EvalRunEvent, EvalRunFailure, EvalRunFinished, SkippedHarness};
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use runtime::preferences::eval_setup::EvalSetup;
use runtime::scheduling::eval_lane::RunningRun;

use crate::supervisor::evals::StartedEvalRun;
use crate::supervisor::{LibraryRequestHandle, SupervisorRequestError};

/// How long quitting waits for a stopped run's thread: it notices the stop within a poll and
/// kills its harness's process group.
pub const EVAL_QUIT_WAIT: Duration = Duration::from_secs(2);

/// What [`EvalRuns`] needs from its Library. The supervisor's [`LibraryRequestHandle`] in the
/// app; a fake in tests.
pub trait EvalLibrary {
    /// Reads the overview the checks are decided from.
    fn read_overview(&self, cx: &App) -> Task<Result<EvalOverview, SupervisorRequestError>>;
    /// Plans and starts a run.
    fn start_run(
        &self,
        start: EvalRunStart,
        setup: EvalSetup,
        cx: &App,
    ) -> Task<Result<StartedEvalRun, EvalRunFailure>>;
    /// Asks the run going to stop.
    fn cancel_run(&self, run_id: &EvalRunId) -> bool;
    /// Submits a check's follow-up through the Library's write lane.
    fn submit(&self, mutation: LibraryMutation) -> Option<Receiver<LibraryMutationUpdate>>;
    /// Wakes whenever the Library changed; closes once it is no longer open.
    fn watch_changes(&self) -> Option<Receiver<()>>;
    /// The run holding the eval lane, whoever started it.
    fn running_run(&self) -> Option<RunningRun>;
    /// Wakes whenever a run starts, reaches a trial, or ends; closes once the Library closes.
    fn watch_lane(&self) -> Option<Receiver<()>>;
}

impl EvalLibrary for LibraryRequestHandle {
    fn read_overview(&self, cx: &App) -> Task<Result<EvalOverview, SupervisorRequestError>> {
        self.read_eval_overview(
            std::collections::BTreeMap::new(),
            engine::eval_reuse::RunContext::default(),
            cx,
        )
    }

    fn start_run(
        &self,
        start: EvalRunStart,
        setup: EvalSetup,
        cx: &App,
    ) -> Task<Result<StartedEvalRun, EvalRunFailure>> {
        self.start_eval_run(start, setup, cx)
    }

    fn cancel_run(&self, run_id: &EvalRunId) -> bool {
        self.cancel_eval_run(run_id)
    }

    fn submit(&self, mutation: LibraryMutation) -> Option<Receiver<LibraryMutationUpdate>> {
        self.submit_eval_follow_up(mutation)
    }

    fn watch_changes(&self) -> Option<Receiver<()>> {
        self.watch_library_changes()
    }

    fn running_run(&self) -> Option<RunningRun> {
        self.running_eval_run()
    }

    fn watch_lane(&self) -> Option<Receiver<()>> {
        self.watch_eval_lane()
    }
}

/// "Try 7 of 20 · Codex".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrialProgress {
    pub number: usize,
    pub total: usize,
    pub harness: HarnessId,
    pub case_id: CaseId,
}

/// The one run in flight.
pub struct EvalRun {
    pub resource_id: ResourceId,
    /// The trial going now; `None` while the run is planned.
    pub progress: Option<TrialProgress>,
    /// Chosen harnesses that can't run here, and why.
    pub skipped: Vec<SkippedHarness>,
    /// Whether the person asked it to stop.
    pub stopping: bool,
    /// The agent that started it (`agent:<name>`); `None` for the person's own run.
    pub started_by: Option<String>,
    /// `None` until the run started.
    run_id: Option<EvalRunId>,
    /// Closes once the run's thread is done.
    done: Option<Receiver<()>>,
    _task: Task<()>,
}

/// What [`EvalRuns`] tells its observers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalRunsEvent {
    /// A run started, moved on, or was asked to stop.
    Changed,
    /// A run ended, or couldn't start.
    Finished {
        resource_id: ResourceId,
        result: Result<EvalRunFinished, EvalRunFailure>,
    },
    /// A check's follow-up (applying or holding an update) landed in the Library.
    FollowUpApplied,
    /// A check's follow-up reached the Library, which refused or failed it.
    FollowUpFailed(LibraryMutationError),
    /// A run an agent started ended; its results are in the Library.
    AgentRunEnded { resource_id: ResourceId },
}

type OnClosed = Box<dyn FnOnce(&mut App)>;

/// One Library's eval runs and checks.
pub struct EvalRuns {
    library: Rc<dyn EvalLibrary>,
    /// Whether any skill had a check on at the last read.
    checks_on: bool,
    /// Whether the overview was read once.
    read_once: bool,
    /// The checks already started, by (skill, version tested), so a check that can't run never
    /// loops.
    checks_started: BTreeSet<(ResourceId, String)>,
    run: Option<EvalRun>,
    read_task: Option<Task<()>>,
    /// Runs once the Library closes: the app forgets this Library's runs.
    on_closed: Option<OnClosed>,
    _watch: Task<()>,
    _watch_lane: Task<()>,
    _quit: Subscription,
}

impl EventEmitter<EvalRunsEvent> for EvalRuns {}

/// The app's [`EvalRuns`], one per open Library.
#[derive(Default)]
struct EvalRunsByLibrary(HashMap<LibraryId, Entity<EvalRuns>>);

impl Global for EvalRunsByLibrary {}

impl EvalRuns {
    /// The Library's runs, made the first time it is asked for. It lives until the Library
    /// closes.
    pub fn for_library(handle: &LibraryRequestHandle, cx: &mut App) -> Entity<Self> {
        let library = handle.library_id().clone();
        if let Some(runs) = cx
            .try_global::<EvalRunsByLibrary>()
            .and_then(|by_library| by_library.0.get(&library))
        {
            return runs.clone();
        }
        let library_handle: Rc<dyn EvalLibrary> = Rc::new(handle.clone());
        let closed = library.clone();
        let runs = cx.new(|cx| {
            Self::new(library_handle, cx).on_closed(move |cx| {
                if let Some(by_library) = cx.try_global::<EvalRunsByLibrary>()
                    && by_library.0.contains_key(&closed)
                {
                    cx.global_mut::<EvalRunsByLibrary>().0.remove(&closed);
                }
            })
        });
        cx.default_global::<EvalRunsByLibrary>()
            .0
            .insert(library, runs.clone());
        runs
    }

    /// Runs for `library`: reads the overview once, then again whenever the Library changes
    /// while a check is on, and starts the checks that fall due.
    pub fn new(library: Rc<dyn EvalLibrary>, cx: &mut Context<Self>) -> Self {
        let changes = library.watch_changes();
        let watch = cx.spawn(async move |this, cx| {
            if let Some(changes) = changes {
                while changes.recv().await.is_ok() {
                    if this.update(cx, Self::library_changed).is_err() {
                        return;
                    }
                }
            }
            // The Library closed: nothing is left to run against.
            let _ = this.update(cx, |runs, cx| {
                runs.stop(cx);
                runs.closed(cx);
            });
        });
        let lane = library.watch_lane();
        let watch_lane = cx.spawn(async move |this, cx| {
            if let Some(lane) = lane {
                while lane.recv().await.is_ok() {
                    if this.update(cx, Self::observe_lane).is_err() {
                        return;
                    }
                }
            }
        });
        // Quitting stops the run and waits for its thread, bounded, so no harness child
        // outlives the app.
        let quit = cx.on_app_quit(|runs, cx| {
            runs.stop(cx);
            let done = runs.run.as_ref().and_then(|run| run.done.clone());
            let timer = cx.background_executor().timer(EVAL_QUIT_WAIT);
            async move {
                if let Some(done) = done {
                    let ended = done.recv();
                    futures::pin_mut!(ended);
                    let _ = futures::future::select(ended, timer).await;
                }
            }
        });
        let mut runs = Self {
            library,
            checks_on: false,
            read_once: false,
            checks_started: BTreeSet::new(),
            run: None,
            read_task: None,
            on_closed: None,
            _watch: watch,
            _watch_lane: watch_lane,
            _quit: quit,
        };
        runs.observe_lane(cx);
        runs.refresh_checks(cx);
        runs
    }

    /// Follows the run an agent started from the eval lane: it becomes the run in flight while
    /// it holds the lane (moving on with each trial it reaches), and when it ends observers
    /// read its results. The person's own run is never replaced.
    fn observe_lane(&mut self, cx: &mut Context<Self>) {
        if self
            .run
            .as_ref()
            .is_some_and(|run| run.started_by.is_none())
        {
            return;
        }
        let agent_run = self.library.running_run().and_then(|running| {
            let started_by = running.label.started_by.clone()?;
            let resource_id = running.label.resource_id.clone()?;
            Some((running, started_by, resource_id))
        });
        match agent_run {
            Some((running, started_by, resource_id)) => {
                let progress =
                    running
                        .trial
                        .zip(running.at)
                        .map(|((number, total), (harness, case_id))| TrialProgress {
                            number,
                            total,
                            harness,
                            case_id,
                        });
                match &mut self.run {
                    Some(run) if run.run_id.as_ref() == Some(&running.run_id) => {
                        run.progress = progress;
                    }
                    _ => {
                        self.run = Some(EvalRun {
                            resource_id,
                            progress,
                            skipped: Vec::new(),
                            stopping: false,
                            started_by: Some(started_by),
                            run_id: Some(running.run_id),
                            done: None,
                            _task: Task::ready(()),
                        });
                    }
                }
                cx.emit(EvalRunsEvent::Changed);
                cx.notify();
            }
            None => {
                if let Some(run) = self.run.take() {
                    cx.emit(EvalRunsEvent::AgentRunEnded {
                        resource_id: run.resource_id,
                    });
                    cx.notify();
                    if self.checks_on || !self.read_once {
                        self.refresh_checks(cx);
                    }
                }
            }
        }
    }

    /// `closed` runs once the Library closes.
    fn on_closed(mut self, closed: impl FnOnce(&mut App) + 'static) -> Self {
        self.on_closed = Some(Box::new(closed));
        self
    }

    fn closed(&mut self, cx: &mut Context<Self>) {
        if let Some(closed) = self.on_closed.take() {
            closed(cx);
        }
    }

    /// The run in flight.
    #[must_use]
    pub const fn current(&self) -> Option<&EvalRun> {
        self.run.as_ref()
    }

    /// The harnesses a run uses, in order: the ones Set up evals chose; none before it is saved.
    #[must_use]
    pub fn harnesses(cx: &App) -> Vec<HarnessId> {
        crate::preference_writer::current_eval_setup(cx)
            .0
            .map(|setup| setup.harnesses().collect())
            .unwrap_or_default()
    }

    fn library_changed(&mut self, cx: &mut Context<Self>) {
        // A run's own record changes the Library; the run reads again when it ends.
        if self.run.is_none() && (self.checks_on || !self.read_once) {
            self.refresh_checks(cx);
        }
    }

    /// Reads the overview again and starts the first check that is due. The Evals page calls it
    /// after the person changes a check.
    pub fn refresh_checks(&mut self, cx: &mut Context<Self>) {
        let read = self.library.read_overview(cx);
        self.read_task = Some(cx.spawn(async move |this, cx| {
            let overview = read.await;
            let _ = this.update(cx, |runs, cx| match overview {
                Ok(overview) => runs.receive_overview(&overview, cx),
                Err(error) => tracing::warn!(%error, "could not read evals for their checks"),
            });
        }));
    }

    fn receive_overview(&mut self, overview: &EvalOverview, cx: &mut Context<Self>) {
        self.read_once = true;
        self.checks_on = overview
            .skills
            .iter()
            .any(|card| card.checks.on_save.is_on() || card.checks.before_update.is_on());
        if self.run.is_some() {
            return;
        }
        // Nothing runs before Set up evals is saved; the checks wait for it.
        let harnesses = Self::harnesses(cx);
        if harnesses.is_empty() {
            return;
        }
        for card in &overview.skills {
            let Some(due) = due_check(card, &harnesses) else {
                continue;
            };
            if self
                .checks_started
                .insert((card.resource_id.clone(), due.key))
            {
                self.start(due.start, cx);
                return;
            }
        }
    }

    /// Starts `start` on Set up evals' models unless a run is going; `false` when one is, or
    /// evals aren't set up.
    pub fn start(&mut self, start: EvalRunStart, cx: &mut Context<Self>) -> bool {
        if self.run.is_some() {
            return false;
        }
        let Some(setup) = crate::preference_writer::current_eval_setup(cx).0 else {
            return false;
        };
        let resource_id = start.resource_id.clone();
        let subject = start.subject;
        let started = self.library.start_run(start, setup, cx);
        let task = cx.spawn(async move |this, cx| {
            let started = match started.await {
                Ok(started) => started,
                Err(error) => {
                    let _ = this.update(cx, |runs, cx| runs.finish(Err(error), subject, cx));
                    return;
                }
            };
            let StartedEvalRun {
                run_id,
                skipped,
                events,
                done,
            } = started;
            let alive = this.update(cx, |runs, cx| {
                if let Some(run) = &mut runs.run {
                    run.skipped = skipped;
                    run.done = Some(done);
                    // Stop was pressed while the run was planned.
                    if run.stopping {
                        runs.library.cancel_run(&run_id);
                    }
                    run.run_id = Some(run_id);
                    cx.emit(EvalRunsEvent::Changed);
                    cx.notify();
                }
            });
            if alive.is_err() {
                return;
            }
            let mut result = Err(EvalRunFailure::stopped("the run ended without saying how"));
            while let Ok(event) = events.recv().await {
                match event {
                    EvalRunEvent::TrialStarted {
                        number,
                        total,
                        harness,
                        case_id,
                    } => {
                        let progress = TrialProgress {
                            number,
                            total,
                            harness,
                            case_id,
                        };
                        let _ = this.update(cx, |runs, cx| runs.on_progress(progress, cx));
                    }
                    EvalRunEvent::Finished(finished) => result = finished,
                    // Stored as it ends; the strip counts finished trials in S8, and the
                    // overview reads them back once the run ends.
                    EvalRunEvent::TrialFinished(_) => {}
                }
            }
            let _ = this.update(cx, |runs, cx| runs.finish(result, subject, cx));
        });
        self.run = Some(EvalRun {
            resource_id,
            progress: None,
            skipped: Vec::new(),
            stopping: false,
            started_by: None,
            run_id: None,
            done: None,
            _task: task,
        });
        cx.emit(EvalRunsEvent::Changed);
        cx.notify();
        true
    }

    fn on_progress(&mut self, progress: TrialProgress, cx: &mut Context<Self>) {
        if let Some(run) = &mut self.run {
            run.progress = Some(progress);
            cx.emit(EvalRunsEvent::Changed);
            cx.notify();
        }
    }

    fn finish(
        &mut self,
        result: Result<EvalRunFinished, EvalRunFailure>,
        subject: RunSubject,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.run.take() else {
            return;
        };
        // A before-update check decides the waiting update.
        if let Ok(finished) = &result
            && let Some(mutation) =
                finished
                    .check
                    .follow_up(subject, finished.status, &run.resource_id)
        {
            self.submit(mutation, cx);
        }
        cx.emit(EvalRunsEvent::Finished {
            resource_id: run.resource_id,
            result,
        });
        cx.notify();
        // Another check may be due.
        if self.checks_on || !self.read_once {
            self.refresh_checks(cx);
        }
    }

    fn submit(&self, mutation: LibraryMutation, cx: &Context<Self>) {
        let Some(answer) = self.library.submit(mutation) else {
            tracing::warn!("the Library refused a check's follow-up");
            return;
        };
        cx.spawn(async move |this, cx| {
            let mut last = None;
            while let Ok(update) = answer.recv().await {
                last = Some(update);
            }
            let event = match last {
                Some(LibraryMutationUpdate::Error(error)) => {
                    tracing::warn!(%error, "a check's follow-up failed");
                    EvalRunsEvent::FollowUpFailed(error)
                }
                Some(LibraryMutationUpdate::Completed { .. }) | None => {
                    EvalRunsEvent::FollowUpApplied
                }
            };
            let _ = this.update(cx, |_, cx| cx.emit(event));
        })
        .detach();
    }

    /// Asks the run in flight to stop; it ends after killing its current trial and records what
    /// finished.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if !run.stopping {
            run.stopping = true;
            if let Some(run_id) = &run.run_id {
                self.library.cancel_run(run_id);
            }
            cx.emit(EvalRunsEvent::Changed);
            cx.notify();
        }
    }
}

#[cfg(test)]
#[path = "eval_runs_tests.rs"]
mod tests;
