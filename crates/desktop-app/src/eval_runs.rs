//! Who runs evals, and when: one [`EvalRuns`] per open Library, owned by the app rather than by
//! any window or page, so due checks (`due_check`) start whether or not a page shows.
//!
//! Quitting stops the run and waits, bounded, for its thread to end, so no harness child outlives
//! the app. Nothing runs before Set up evals is saved. A run an agent started is started by the
//! protocol host and only followed here, from the Library's eval lane.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::time::Duration;

use async_channel::Receiver;
use domain::eval_run::{EvalRunId, EvalTrigger};
use domain::eval_suite::CaseId;
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use engine::eval_checks::{EvalRunStart, RunSubject, UnfinishedTrials, due_check};
use engine::eval_estimate::{
    FinishedTime, Parallelism, PlannedWork, TimeLeft, TrialStats, estimate, time_left,
};
use engine::eval_overview::{EvalOverview, EvalSkillCard};
use engine::eval_run::{RunDepth, RunPass, RunPause};
use engine::ids::LibraryId;
use engine::mutations::LibraryMutation;
use engine::upstream::PauseReason;
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, Subscription, Task};
use runtime::evals::plan::SkippedHarness;
use runtime::evals::plan::run_models;
use runtime::evals::run::{
    EvalRunEvent, EvalRunFailure, EvalRunFinished, FinishedTrial, PlannedPass,
};
use runtime::evals::waits::RunBudget;
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use runtime::preferences::eval_setup::{EvalModel, EvalSetup};
use runtime::scheduling::eval_lane::RunningRun;

use crate::supervisor::evals::StartedEvalRun;
use crate::supervisor::{LibraryRequestHandle, SupervisorRequestError};

pub const EVAL_QUIT_WAIT: Duration = Duration::from_secs(2);

/// Time left moves on between trial events, which can be minutes apart.
pub const LIVE_TICK: Duration = Duration::from_secs(20);

pub trait EvalLibrary {
    fn read_overview(&self, cx: &App) -> Task<Result<EvalOverview, SupervisorRequestError>>;
    fn start_run(
        &self,
        start: EvalRunStart,
        setup: EvalSetup,
        budget: RunBudget,
        cx: &App,
    ) -> Task<Result<StartedEvalRun, EvalRunFailure>>;
    fn cancel_run(&self, run_id: &EvalRunId) -> bool;
    fn submit(&self, mutation: LibraryMutation) -> Option<Receiver<LibraryMutationUpdate>>;
    fn watch_changes(&self) -> Option<Receiver<()>>;
    fn running_run(&self) -> Option<RunningRun>;
    fn watch_lane(&self) -> Option<Receiver<()>>;
}

impl EvalLibrary for LibraryRequestHandle {
    fn read_overview(&self, cx: &App) -> Task<Result<EvalOverview, SupervisorRequestError>> {
        self.read_eval_overview(
            engine::eval_reuse::RunContext::default(),
            runtime::now_ms(),
            cx,
        )
    }

    fn start_run(
        &self,
        start: EvalRunStart,
        setup: EvalSetup,
        budget: RunBudget,
        cx: &App,
    ) -> Task<Result<StartedEvalRun, EvalRunFailure>> {
        self.start_eval_run(start, setup, budget, cx)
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrialProgress {
    pub number: usize,
    pub total: usize,
    pub harness: HarnessId,
    pub case_id: CaseId,
}

/// The person's own run as its trials land. An agent's run has none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveRun {
    pub depth: RunDepth,
    pub parallelism: Parallelism,
    pub stats: TrialStats,
    pub started_at_ms: Option<i64>,
    pub planned: PlannedWork,
    pub pass: Option<(RunPass, usize)>,
    pub finished: Vec<FinishedTrial>,
    pub first_pass: Option<PlannedWork>,
    paused_since_ms: Option<i64>,
    paused_ms: i64,
}

impl LiveRun {
    #[must_use]
    pub fn new(depth: RunDepth, parallelism: Parallelism, stats: TrialStats) -> Self {
        Self {
            depth,
            parallelism,
            stats,
            started_at_ms: None,
            planned: PlannedWork::default(),
            pass: None,
            finished: Vec::new(),
            first_pass: None,
            paused_since_ms: None,
            paused_ms: 0,
        }
    }

    #[must_use]
    pub fn expected(&self, resource_id: &ResourceId) -> Option<Duration> {
        let work = self.first_pass.as_ref()?;
        let duration = estimate(work, &self.stats, resource_id, self.parallelism).duration;
        Some((duration.low + duration.high) / 2)
    }

    #[must_use]
    pub fn time_left(&self, resource_id: &ResourceId, now_ms: i64) -> Option<TimeLeft> {
        let started_at_ms = self.started_at_ms?;
        self.pass?;
        let finished: Vec<FinishedTime> = self
            .finished
            .iter()
            .map(|trial| FinishedTime {
                harness: trial.harness,
                kind: trial.kind,
                took: (!matches!(
                    trial.outcome,
                    domain::eval_result::TrialOutcome::Infrastructure { .. }
                ))
                .then(|| Duration::from_millis(trial.duration_ms)),
            })
            .collect();
        let paused_ms = self.paused_ms
            + self
                .paused_since_ms
                .map_or(0, |since| now_ms.saturating_sub(since).max(0));
        let elapsed = Duration::from_millis(
            u64::try_from(now_ms - started_at_ms - paused_ms).unwrap_or_default(),
        );
        Some(time_left(
            &self.planned,
            &finished,
            &self.stats,
            resource_id,
            self.parallelism,
            elapsed,
        ))
    }

    pub fn pause(&mut self, pause: Option<&RunPause>, at_ms: i64) {
        match (pause, self.paused_since_ms) {
            (Some(_), None) => self.paused_since_ms = Some(at_ms),
            (None, Some(since)) => {
                self.paused_ms += at_ms.saturating_sub(since).max(0);
                self.paused_since_ms = None;
            }
            (Some(_), Some(_)) | (None, None) => {}
        }
    }

    fn apply(&mut self, event: EvalRunEvent) {
        match event {
            EvalRunEvent::Begun { started_at_ms } => self.started_at_ms = Some(started_at_ms),
            EvalRunEvent::Planned(PlannedPass { pass, cases, work }) => {
                // A queued run is planned again once it has the lane.
                if pass == RunPass::First {
                    self.first_pass = Some(work.clone());
                }
                self.planned.extend(work);
                self.pass = Some((pass, cases));
            }
            EvalRunEvent::TrialFinished(trial) => self.finished.push(trial),
            EvalRunEvent::TrialStarted { .. }
            | EvalRunEvent::Paused { .. }
            | EvalRunEvent::Resumed { .. }
            | EvalRunEvent::Finished(_) => {}
        }
    }
}

pub struct EvalRun {
    pub resource_id: ResourceId,
    pub progress: Option<TrialProgress>,
    pub live: Option<LiveRun>,
    /// Chosen harnesses that can't run here, and why.
    pub skipped: Vec<SkippedHarness>,
    pub stopping: bool,
    pub started_by: Option<String>,
    pub trigger: EvalTrigger,
    pub paused: Option<RunPause>,
    key: u64,
    run_id: Option<EvalRunId>,
    budget: Option<RunBudget>,
    done: Option<Receiver<()>>,
    _task: Task<()>,
}

impl EvalRun {
    #[must_use]
    pub fn time_left(&self, now_ms: i64) -> Option<TimeLeft> {
        self.live.as_ref()?.time_left(&self.resource_id, now_ms)
    }

    /// A queued run reports how long it is expected to take.
    #[must_use]
    pub fn left(&self, now_ms: i64) -> Option<Duration> {
        match self.time_left(now_ms) {
            Some(TimeLeft::About(left)) => Some(left),
            Some(TimeLeft::LongerThanUsual) => None,
            None => self.live.as_ref()?.expected(&self.resource_id),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitingUpdate {
    pub because: PauseReason,
    pub head: u32,
    pub cases: usize,
    pub runs_on: Vec<(HarnessId, String)>,
    pub failing: Option<u32>,
    /// The update's trials that never finished, when its check couldn't finish.
    pub unfinished: Option<UnfinishedTrials>,
    pub check_stopped: bool,
}

impl WaitingUpdate {
    fn of(card: &EvalSkillCard, models: &BTreeMap<HarnessId, EvalModel>) -> Option<Self> {
        let because = card.update_waiting?;
        let harnesses: Vec<HarnessId> = models.keys().copied().collect();
        Some(Self {
            because,
            head: card.head.as_ref().map_or(0, |(_, number)| *number),
            cases: card.head_regression_cases.len(),
            runs_on: runtime::evals::plan::chosen_models(&run_models(
                &card.models,
                &harnesses,
                models,
                &BTreeMap::new(),
            ))
            .into_iter()
            .collect(),
            failing: card.update_check_failing,
            unfinished: card.update_check_unfinished,
            check_stopped: false,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalRunsEvent {
    Changed,
    Tick,
    /// An automatic check notifies only on a regression.
    Finished {
        resource_id: ResourceId,
        trigger: EvalTrigger,
        result: Result<EvalRunFinished, EvalRunFailure>,
    },
    FollowUpApplied,
    FollowUpFailed {
        resource_id: ResourceId,
        error: LibraryMutationError,
    },
    AgentRunEnded {
        resource_id: ResourceId,
    },
}

type OnClosed = Box<dyn FnOnce(&mut App)>;

pub struct EvalRuns {
    library: Rc<dyn EvalLibrary>,
    checks_on: bool,
    read_once: bool,
    /// By (skill, version tested), so a check that can't run never loops.
    checks_started: BTreeSet<(ResourceId, String)>,
    checks_stopped: BTreeSet<ResourceId>,
    run: Option<EvalRun>,
    queued: Vec<EvalRun>,
    next_key: u64,
    read_task: Option<Task<()>>,
    waiting_updates: BTreeMap<ResourceId, WaitingUpdate>,
    on_closed: Option<OnClosed>,
    tick: Option<Task<()>>,
    _watch: Task<()>,
    _watch_lane: Task<()>,
    _quit: Subscription,
    _budget: Subscription,
    last_budget: Option<std::num::NonZeroU64>,
}

impl EventEmitter<EvalRunsEvent> for EvalRuns {}

#[derive(Default)]
struct EvalRunsByLibrary(HashMap<LibraryId, Entity<EvalRuns>>);

impl Global for EvalRunsByLibrary {}

impl EvalRuns {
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
        let quit = cx.on_app_quit(|runs, cx| {
            let token = crate::shutdown::track(cx);
            runs.stop(cx);
            let done = runs.run.as_ref().and_then(|run| run.done.clone());
            let timer = cx.background_executor().timer(EVAL_QUIT_WAIT);
            async move {
                let _token = token;
                if let Some(done) = done {
                    let ended = done.recv();
                    futures::pin_mut!(ended);
                    let _ = futures::future::select(ended, timer).await;
                }
            }
        });
        let budget =
            cx.observe_global::<crate::preference_writer::PreferenceWriter>(Self::budget_changed);
        let mut runs = Self {
            library,
            checks_on: false,
            read_once: false,
            checks_started: BTreeSet::new(),
            checks_stopped: BTreeSet::new(),
            run: None,
            queued: Vec::new(),
            next_key: 0,
            read_task: None,
            waiting_updates: BTreeMap::new(),
            on_closed: None,
            tick: None,
            _watch: watch,
            _watch_lane: watch_lane,
            _quit: quit,
            _budget: budget,
            last_budget: crate::preference_writer::current_eval_setup(cx)
                .0
                .and_then(|setup| setup.run_token_budget()),
        };
        runs.observe_lane(cx);
        runs.refresh_checks(cx);
        runs
    }

    const fn next_key(&mut self) -> u64 {
        let key = self.next_key;
        self.next_key += 1;
        key
    }

    /// An agent's run becomes the run in flight while it holds the lane, but never replaces the
    /// person's own run.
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
                        run.paused = running.paused;
                    }
                    _ => {
                        let key = self.next_key();
                        self.run = Some(EvalRun {
                            resource_id,
                            progress,
                            live: None,
                            skipped: Vec::new(),
                            stopping: false,
                            started_by: Some(started_by),
                            trigger: EvalTrigger::Agent,
                            paused: running.paused,
                            key,
                            run_id: Some(running.run_id),
                            budget: None,
                            done: None,
                            _task: Task::ready(()),
                        });
                    }
                }
                self.sync_tick(cx);
                cx.emit(EvalRunsEvent::Changed);
                cx.notify();
            }
            None => {
                if let Some(run) = self.run.take() {
                    cx.emit(EvalRunsEvent::AgentRunEnded {
                        resource_id: run.resource_id,
                    });
                    self.promote(cx);
                    self.sync_tick(cx);
                    cx.notify();
                    if self.checks_on || !self.read_once {
                        self.refresh_checks(cx);
                    }
                }
            }
        }
    }

    fn on_closed(mut self, closed: impl FnOnce(&mut App) + 'static) -> Self {
        self.on_closed = Some(Box::new(closed));
        self
    }

    fn closed(&mut self, cx: &mut Context<Self>) {
        if let Some(closed) = self.on_closed.take() {
            closed(cx);
        }
    }

    #[must_use]
    pub const fn current(&self) -> Option<&EvalRun> {
        self.run.as_ref()
    }

    pub fn queued(&self) -> impl Iterator<Item = &EvalRun> {
        self.queued.iter().filter(|run| !run.stopping)
    }

    #[must_use]
    pub fn last_in_line(&self) -> Option<&EvalRun> {
        self.queued().last().or(self.run.as_ref())
    }

    #[must_use]
    pub fn run_of(&self, resource_id: &ResourceId) -> Option<&EvalRun> {
        self.run
            .iter()
            .chain(self.queued())
            .find(|run| &run.resource_id == resource_id)
    }

    #[must_use]
    pub fn waiting_update(&self, resource_id: &ResourceId) -> Option<&WaitingUpdate> {
        self.waiting_updates.get(resource_id)
    }

    /// The outer `None` when no such run waits; the inner one when some run before it can't say.
    #[must_use]
    pub fn starts_in(&self, resource_id: &ResourceId, now_ms: i64) -> Option<Option<Duration>> {
        let position = self
            .queued()
            .position(|run| &run.resource_id == resource_id)?;
        Some(self.wait_for(position, now_ms))
    }

    /// `None` when one of the runs before it can't say.
    #[must_use]
    pub fn next_starts_in(&self, now_ms: i64) -> Option<Duration> {
        self.wait_for(self.queued().count(), now_ms)
    }

    fn wait_for(&self, queued: usize, now_ms: i64) -> Option<Duration> {
        self.run
            .iter()
            .chain(self.queued().take(queued))
            .map(|run| run.left(now_ms))
            .sum()
    }

    #[must_use]
    pub fn harnesses(cx: &App) -> Vec<HarnessId> {
        let turned_on = crate::preference_writer::turned_on_harnesses(cx);
        crate::preference_writer::current_eval_setup(cx)
            .0
            .map_or_default(|setup| {
                setup
                    .harnesses()
                    .filter(|harness| turned_on.contains(harness))
                    .collect()
            })
    }

    fn budget_changed(&mut self, cx: &mut Context<Self>) {
        let budget = crate::preference_writer::current_eval_setup(cx)
            .0
            .and_then(|setup| setup.run_token_budget());
        if budget == self.last_budget {
            return;
        }
        self.last_budget = budget;
        for run in self.run.iter().chain(&self.queued) {
            if let Some(run_budget) = &run.budget {
                run_budget.set(budget);
            }
        }
    }

    fn library_changed(&mut self, cx: &mut Context<Self>) {
        // A run's own record changes the Library, so it reads again only when it ends.
        if self.may_start_a_check() {
            self.refresh_checks(cx);
        }
    }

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

    pub fn check_again(&mut self, resource_id: &ResourceId) {
        self.checks_started
            .retain(|(started, _)| started != resource_id);
        if self.checks_stopped.remove(resource_id)
            && let Some(waiting) = self.waiting_updates.get_mut(resource_id)
        {
            waiting.check_stopped = false;
        }
    }

    pub fn restart_stopped_check(&mut self, resource_id: &ResourceId, cx: &mut Context<Self>) {
        self.check_again(resource_id);
        cx.emit(EvalRunsEvent::Changed);
        cx.notify();
        self.refresh_checks(cx);
    }

    #[must_use]
    pub const fn stopped_checks(&self) -> &BTreeSet<ResourceId> {
        &self.checks_stopped
    }

    #[must_use]
    pub fn check_stopped(&self, resource_id: &ResourceId) -> bool {
        self.checks_stopped.contains(resource_id)
    }

    fn receive_overview(&mut self, overview: &EvalOverview, cx: &mut Context<Self>) {
        self.read_once = true;
        self.checks_on = overview
            .skills
            .iter()
            .any(|card| card.checks.on_save.is_on() || card.checks.before_update.is_on());
        let models = crate::preference_writer::current_eval_setup(cx)
            .0
            .map_or_default(|setup| setup.models().clone());
        let waiting: BTreeMap<ResourceId, WaitingUpdate> = overview
            .skills
            .iter()
            .filter_map(|card| {
                WaitingUpdate::of(card, &models).map(|update| (card.resource_id.clone(), update))
            })
            .collect();
        self.checks_stopped.retain(|resource_id| {
            waiting
                .get(resource_id)
                .is_some_and(|update| update.because == PauseReason::Checking)
        });
        let waiting: BTreeMap<ResourceId, WaitingUpdate> = waiting
            .into_iter()
            .map(|(resource_id, mut update)| {
                update.check_stopped = self.checks_stopped.contains(&resource_id);
                (resource_id, update)
            })
            .collect();
        if waiting != self.waiting_updates {
            self.waiting_updates = waiting;
            cx.emit(EvalRunsEvent::Changed);
            cx.notify();
        }
        let harnesses = Self::harnesses(cx);
        if harnesses.is_empty() {
            return;
        }
        for card in &overview.skills {
            if self.checks_stopped.contains(&card.resource_id) {
                continue;
            }
            let Some(due) = due_check(card, &harnesses) else {
                continue;
            };
            if self
                .checks_started
                .insert((card.resource_id.clone(), due.key))
            {
                self.start(due.start, overview.trial_stats.clone(), cx);
                return;
            }
        }
    }

    fn on_event(&mut self, key: u64, event: EvalRunEvent, cx: &mut Context<Self>) {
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
                self.on_progress(key, progress, cx);
            }
            EvalRunEvent::Paused { pause, at_ms } => self.on_paused(key, Some(pause), at_ms, cx),
            EvalRunEvent::Resumed { at_ms } => self.on_paused(key, None, at_ms, cx),
            EvalRunEvent::Finished(_) => {}
            event @ EvalRunEvent::Begun { .. } => {
                self.show_begun(key);
                self.on_live(key, event, cx);
            }
            event @ (EvalRunEvent::Planned(_) | EvalRunEvent::TrialFinished(_)) => {
                self.on_live(key, event, cx);
            }
        }
    }

    /// Queues behind the run going; `false` when evals aren't set up.
    pub fn start(
        &mut self,
        start: EvalRunStart,
        stats: TrialStats,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(setup) = crate::preference_writer::current_eval_setup(cx).0 else {
            return false;
        };
        let key = self.next_key();
        let resource_id = start.resource_id.clone();
        let subject = start.subject;
        let trigger = start.trigger;
        let live = LiveRun::new(start.depth, setup.parallelism(), stats);
        let budget = RunBudget::new(setup.run_token_budget());
        let started = self.library.start_run(start, setup, budget.clone(), cx);
        let task = cx.spawn(async move |this, cx| {
            let started = match started.await {
                Ok(started) => started,
                Err(error) => {
                    let _ = this.update(cx, |runs, cx| {
                        runs.finish(key, Err(error), (subject, trigger), cx);
                    });
                    return;
                }
            };
            let StartedEvalRun {
                run_id,
                skipped,
                first_pass,
                events,
                done,
            } = started;
            let alive = this.update(cx, |runs, cx| {
                let library = Rc::clone(&runs.library);
                if let Some(run) = runs.run_mut(key) {
                    run.skipped = skipped;
                    run.done = Some(done);
                    if let Some(live) = &mut run.live {
                        live.first_pass = Some(first_pass);
                    }
                    // Stopped, or taken out of the queue, while it was planned.
                    if run.stopping {
                        library.cancel_run(&run_id);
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
                if let EvalRunEvent::Finished(finished) = event {
                    result = finished;
                } else {
                    let _ = this.update(cx, |runs, cx| runs.on_event(key, event, cx));
                }
            }
            let _ = this.update(cx, |runs, cx| {
                runs.finish(key, result, (subject, trigger), cx);
            });
        });
        let run = EvalRun {
            resource_id,
            progress: None,
            live: Some(live),
            skipped: Vec::new(),
            stopping: false,
            started_by: None,
            trigger,
            paused: None,
            key,
            run_id: None,
            budget: Some(budget),
            done: None,
            _task: task,
        };
        if self.run.is_some() {
            self.queued.push(run);
        } else {
            self.run = Some(run);
        }
        self.sync_tick(cx);
        cx.emit(EvalRunsEvent::Changed);
        cx.notify();
        true
    }

    /// Makes the run that began the one shown and stopped, ahead of one still being planned.
    /// Each is planned on its own, so they need not begin in the order they were asked for.
    fn show_begun(&mut self, key: u64) {
        let planning = self.run.as_ref().is_some_and(|run| {
            run.live
                .as_ref()
                .is_some_and(|live| live.started_at_ms.is_none())
        });
        if planning
            && let Some(index) = self.queued.iter().position(|run| run.key == key)
            && let Some(waiting) = self.run.replace(self.queued.remove(index))
        {
            self.queued.insert(0, waiting);
        }
    }

    fn run_mut(&mut self, key: u64) -> Option<&mut EvalRun> {
        self.run
            .iter_mut()
            .chain(self.queued.iter_mut())
            .find(|run| run.key == key)
    }

    fn on_progress(&mut self, key: u64, progress: TrialProgress, cx: &mut Context<Self>) {
        if let Some(run) = self.run_mut(key) {
            run.progress = Some(progress);
            cx.emit(EvalRunsEvent::Changed);
            cx.notify();
        }
    }

    fn on_paused(&mut self, key: u64, pause: Option<RunPause>, at_ms: i64, cx: &mut Context<Self>) {
        if let Some(run) = self.run_mut(key) {
            if let Some(live) = &mut run.live {
                live.pause(pause.as_ref(), at_ms);
            }
            run.paused = pause;
            self.sync_tick(cx);
            cx.emit(EvalRunsEvent::Changed);
            cx.notify();
        }
    }

    fn on_live(&mut self, key: u64, event: EvalRunEvent, cx: &mut Context<Self>) {
        if let Some(live) = self.run_mut(key).and_then(|run| run.live.as_mut()) {
            live.apply(event);
            cx.emit(EvalRunsEvent::Changed);
            cx.notify();
        }
    }

    /// Starts nothing: hold the eval lane alongside it so nothing else starts either.
    #[cfg(any(test, feature = "test-support"))]
    pub fn show_run(
        &mut self,
        resource_id: ResourceId,
        run_id: EvalRunId,
        live: LiveRun,
        trigger: EvalTrigger,
        cx: &mut Context<Self>,
    ) {
        let key = self.next_key();
        self.run = Some(EvalRun {
            resource_id,
            progress: None,
            live: Some(live),
            skipped: Vec::new(),
            stopping: false,
            started_by: None,
            trigger,
            paused: None,
            key,
            run_id: Some(run_id),
            budget: None,
            done: None,
            _task: Task::ready(()),
        });
        cx.emit(EvalRunsEvent::Changed);
        cx.notify();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn show_check_stopped(&mut self, resource_id: &ResourceId, cx: &mut Context<Self>) {
        self.stopped_check(resource_id);
        cx.emit(EvalRunsEvent::Changed);
        cx.notify();
    }

    /// Pauses (or resumes) the run in flight without a harness meeting a limit.
    #[cfg(any(test, feature = "test-support"))]
    pub fn show_paused(&mut self, pause: Option<RunPause>, at_ms: i64, cx: &mut Context<Self>) {
        if let Some(key) = self.run.as_ref().map(|run| run.key) {
            self.on_paused(key, pause, at_ms, cx);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn show_queued(
        &mut self,
        resource_id: ResourceId,
        run_id: EvalRunId,
        live: LiveRun,
        cx: &mut Context<Self>,
    ) {
        let key = self.next_key();
        self.queued.push(EvalRun {
            resource_id,
            progress: None,
            live: Some(live),
            skipped: Vec::new(),
            stopping: false,
            started_by: None,
            trigger: EvalTrigger::Manual,
            paused: None,
            key,
            run_id: Some(run_id),
            budget: None,
            done: None,
            _task: Task::ready(()),
        });
        cx.emit(EvalRunsEvent::Changed);
        cx.notify();
    }

    fn finish(
        &mut self,
        key: u64,
        result: Result<EvalRunFinished, EvalRunFailure>,
        (subject, trigger): (RunSubject, EvalTrigger),
        cx: &mut Context<Self>,
    ) {
        let in_flight = self.run.as_ref().is_some_and(|run| run.key == key);
        let run = if in_flight {
            self.run.take()
        } else {
            self.queued
                .iter()
                .position(|run| run.key == key)
                .map(|index| self.queued.remove(index))
        };
        let Some(run) = run else {
            return;
        };
        if in_flight {
            self.promote(cx);
        }
        let withdrawn = run.stopping
            && run
                .live
                .as_ref()
                .is_some_and(|live| live.started_at_ms.is_none());
        if withdrawn {
            if trigger == EvalTrigger::BeforeUpdate {
                self.stopped_check(&run.resource_id);
            }
            self.sync_tick(cx);
            cx.emit(EvalRunsEvent::Changed);
            cx.notify();
            return;
        }
        // A before-update check that stopped, or couldn't start, leaves its update waiting.
        let follow_up = result.as_ref().ok().and_then(|finished| {
            finished
                .check
                .follow_up(subject, finished.status, &run.resource_id)
        });
        match follow_up {
            Some(mutation) => self.submit(run.resource_id.clone(), mutation, cx),
            None if trigger == EvalTrigger::BeforeUpdate
                && subject == RunSubject::IncomingUpdate =>
            {
                self.stopped_check(&run.resource_id);
            }
            None => {}
        }
        self.sync_tick(cx);
        cx.emit(EvalRunsEvent::Finished {
            resource_id: run.resource_id,
            trigger,
            result,
        });
        cx.notify();
        if self.may_start_a_check() {
            self.refresh_checks(cx);
        }
    }

    const fn may_start_a_check(&self) -> bool {
        self.run.is_none() && (self.checks_on || !self.read_once)
    }

    fn stopped_check(&mut self, resource_id: &ResourceId) {
        self.checks_stopped.insert(resource_id.clone());
        if let Some(waiting) = self.waiting_updates.get_mut(resource_id) {
            waiting.check_stopped = true;
        }
    }

    /// A paused run names when it resumes, which doesn't move, so it needs no tick.
    fn sync_tick(&mut self, cx: &Context<Self>) {
        let going = self
            .run
            .as_ref()
            .is_some_and(|run| run.paused.is_none() && !run.stopping);
        if !going {
            self.tick = None;
            return;
        }
        if self.tick.is_some() {
            return;
        }
        self.tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LIVE_TICK).await;
                let ticked = this.update(cx, |_, cx| {
                    cx.emit(EvalRunsEvent::Tick);
                    cx.notify();
                });
                if ticked.is_err() {
                    return;
                }
            }
        }));
    }

    fn promote(&mut self, cx: &mut Context<Self>) {
        if self.run.is_none()
            && let Some(index) = self.queued.iter().position(|run| !run.stopping)
        {
            self.run = Some(self.queued.remove(index));
            cx.emit(EvalRunsEvent::Changed);
        }
    }

    fn submit(&self, resource_id: ResourceId, mutation: LibraryMutation, cx: &Context<Self>) {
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
                    EvalRunsEvent::FollowUpFailed { resource_id, error }
                }
                Some(LibraryMutationUpdate::Completed { .. }) | None => {
                    EvalRunsEvent::FollowUpApplied
                }
            };
            let _ = this.update(cx, |_, cx| cx.emit(event));
        })
        .detach();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if !run.stopping {
            run.stopping = true;
            if let Some(run_id) = &run.run_id {
                self.library.cancel_run(run_id);
            }
            self.sync_tick(cx);
            cx.emit(EvalRunsEvent::Changed);
            cx.notify();
        }
    }

    pub fn unqueue(&mut self, resource_id: &ResourceId, cx: &mut Context<Self>) {
        let library = Rc::clone(&self.library);
        let Some(run) = self
            .queued
            .iter_mut()
            .find(|run| !run.stopping && &run.resource_id == resource_id)
        else {
            return;
        };
        run.stopping = true;
        if let Some(run_id) = &run.run_id {
            library.cancel_run(run_id);
        }
        cx.emit(EvalRunsEvent::Changed);
        cx.notify();
    }
}

#[cfg(test)]
#[path = "eval_runs_tests.rs"]
mod tests;
