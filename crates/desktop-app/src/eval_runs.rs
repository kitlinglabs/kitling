//! Who runs evals, and when (docs/evals-plan.md, Runtime and Checks): one [`EvalRuns`] per open
//! Library, owned by the app rather than by any window or page.
//!
//! It holds the Library's one run in flight (its progress, the harnesses skipped, why it is
//! paused, and its cancel) and the person's runs queued behind it, starts the person's runs,
//! and starts the checks that fall due (`due_check`) whenever the Library changes, whichever page
//! shows and whether or not any shows. A run asked for while another goes queues in the Library's
//! eval lane and starts when its turn comes (docs/evals-plan.md, E5 "Another run is going");
//! automatic runs queue the same way. When a run ends it submits what the check decided
//! (`CheckResult::follow_up`) and tells its observers. Quitting stops the run and waits, bounded,
//! for its thread to end, so no harness child outlives the app. The Evals page only subscribes and
//! renders. Nothing runs before Set up evals is saved: a run uses its harnesses and models, and no
//! check starts without it. Each run carries Set up evals' token budget; raising it in Settings
//! reaches the runs going and queued, so a run paused on it goes on.
//!
//! A run an agent started (docs/mcp-agent-ux-plan.md, 5.7) runs in this app's runtime too, but
//! the protocol host starts it, not this object. It is followed from the Library's eval lane
//! ([`EvalLibrary::running_run`], woken by [`EvalLibrary::watch_lane`]) and shown as the run in
//! flight, with Stop, the way the person's own runs are.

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
use runtime::evals::run_models;
use runtime::evals::waits::RunBudget;
use runtime::evals::{
    EvalRunEvent, EvalRunFailure, EvalRunFinished, FinishedTrial, PlannedPass, SkippedHarness,
};
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use runtime::preferences::eval_setup::{EvalModel, EvalSetup};
use runtime::scheduling::eval_lane::RunningRun;

use crate::supervisor::evals::StartedEvalRun;
use crate::supervisor::{LibraryRequestHandle, SupervisorRequestError};

/// How long quitting waits for a stopped run's thread: it notices the stop within a poll and
/// kills its harness's process group.
pub const EVAL_QUIT_WAIT: Duration = Duration::from_secs(2);

/// How often a run going says time passed ([`EvalRunsEvent::Tick`]).
///
/// Its time left, "Taking longer than usual" and the Library's "about N min" move on between
/// its trial events, which can be minutes apart.
pub const LIVE_TICK: Duration = Duration::from_secs(20);

/// What [`EvalRuns`] needs from its Library. The supervisor's [`LibraryRequestHandle`] in the
/// app; a fake in tests.
pub trait EvalLibrary {
    /// Reads the overview the checks are decided from.
    fn read_overview(&self, cx: &App) -> Task<Result<EvalOverview, SupervisorRequestError>>;
    /// Plans and starts a run, or queues it behind the run going; `budget` is its token budget,
    /// which may be raised while it goes.
    fn start_run(
        &self,
        start: EvalRunStart,
        setup: EvalSetup,
        budget: RunBudget,
        cx: &App,
    ) -> Task<Result<StartedEvalRun, EvalRunFailure>>;
    /// Asks the run going to stop, or takes a queued run out of the queue.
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
            // The checks use no loads, so the system clock serves.
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| {
                    i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
                }),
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

/// "Trial 7 of 20 · Codex": the trial started last, counted once across the whole run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrialProgress {
    pub number: usize,
    pub total: usize,
    pub harness: HarnessId,
    pub case_id: CaseId,
}

/// The person's own run as its trials land: what the run strip, the list row and the sidebar
/// say while it goes (docs/evals-plan.md, E6 and E8). An agent's run, followed from the lane,
/// has none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveRun {
    /// How deep it runs: a quick check, standard, or exactly some trials (Finish run).
    pub depth: RunDepth,
    /// How many trials go at once, for its time left.
    pub parallelism: Parallelism,
    /// The measured trials its time left starts from: the overview's when it started.
    pub stats: TrialStats,
    /// When it was recorded as started; `None` until then (while it is planned or queued).
    pub started_at_ms: Option<i64>,
    /// Every pass planned so far: the run's one count.
    pub planned: PlannedWork,
    /// The pass going now and how many cases it runs; `None` until the first is planned.
    pub pass: Option<(RunPass, usize)>,
    /// Its finished trials, in the order they ended.
    pub finished: Vec<FinishedTrial>,
    /// Its first pass as planned before it started: what a queued run is expected to take.
    pub first_pass: Option<PlannedWork>,
    /// When the pause going now began; `None` while it goes.
    paused_since_ms: Option<i64>,
    /// How long its ended pauses took, left out of its time left.
    paused_ms: i64,
}

impl LiveRun {
    /// A run of `depth` with `parallelism` trials at once, estimated from `stats`, before
    /// anything is planned.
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

    /// About how long the whole run takes on `resource_id`, from its first pass as planned
    /// (the middle of the estimate's range); `None` before it was planned.
    #[must_use]
    pub fn expected(&self, resource_id: &ResourceId) -> Option<Duration> {
        let work = self.first_pass.as_ref()?;
        let duration = estimate(work, &self.stats, resource_id, self.parallelism).duration;
        Some((duration.low + duration.high) / 2)
    }

    /// What is left of the run on `resource_id` as of `now_ms`; `None` before it started and
    /// planned its first pass.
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

    /// The run paused at `at_ms` (`Some`), or went on at `at_ms` (`None`): its time left counts
    /// only the time it went.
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

    /// Takes in what the run's thread said: its start, a planned pass, or a stored trial.
    fn apply(&mut self, event: EvalRunEvent) {
        match event {
            EvalRunEvent::Begun { started_at_ms } => self.started_at_ms = Some(started_at_ms),
            EvalRunEvent::Planned(PlannedPass { pass, cases, work }) => {
                // A queued run is planned again once it has the lane: its first pass as it
                // runs is what it is expected to take.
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

/// A run in flight or queued, the person's or an agent's.
pub struct EvalRun {
    pub resource_id: ResourceId,
    /// The trial started last; `None` while the run is planned.
    pub progress: Option<TrialProgress>,
    /// The person's own run's trials as they land; `None` for an agent's run.
    pub live: Option<LiveRun>,
    /// Chosen harnesses that can't run here, and why.
    pub skipped: Vec<SkippedHarness>,
    /// Whether the person asked it to stop.
    pub stopping: bool,
    /// The agent that started it (`agent:<name>`); `None` for the person's own run.
    pub started_by: Option<String>,
    /// What started it: the person, an automatic run (after a save, before an update), or an
    /// agent. A list row says "Checking v4" while an automatic run goes.
    pub trigger: EvalTrigger,
    /// Why the run waits now (a usage limit, a sign-out, its token budget); `None` while it
    /// goes.
    pub paused: Option<RunPause>,
    /// Which of [`EvalRuns`]' runs this is, so its thread's events reach it in the queue too.
    key: u64,
    /// `None` until the run started.
    run_id: Option<EvalRunId>,
    /// Its token budget, raised with Set up evals'; `None` for an agent's run.
    budget: Option<RunBudget>,
    /// Closes once the run's thread is done.
    done: Option<Receiver<()>>,
    _task: Task<()>,
}

impl EvalRun {
    /// What is left of the run as of `now_ms`; `None` for an agent's run, or before the run
    /// started and planned its first pass.
    #[must_use]
    pub fn time_left(&self, now_ms: i64) -> Option<TimeLeft> {
        self.live.as_ref()?.time_left(&self.resource_id, now_ms)
    }

    /// About how long is left of it as of `now_ms`, as a duration: its time left once it goes,
    /// else (queued) how long it is expected to take. `None` when nothing says (an agent's run,
    /// a run not yet planned, or one taking longer than usual).
    #[must_use]
    pub fn left(&self, now_ms: i64) -> Option<Duration> {
        match self.time_left(now_ms) {
            Some(TimeLeft::About(left)) => Some(left),
            Some(TimeLeft::LongerThanUsual) => None,
            None => self.live.as_ref()?.expected(&self.resource_id),
        }
    }
}

/// A skill's update that waits on its before-update check, as the overview last read it: what
/// the Library's row and details say about it while it waits (docs/evals-plan.md, E12).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitingUpdate {
    /// Why it waits: its check is due or going, or what the check found.
    pub because: PauseReason,
    /// The skill's version now; the update would be the next.
    pub head: u32,
    /// How many cases the check runs: those the version now passed every time; 0 when none
    /// did, so it runs every case.
    pub cases: usize,
    /// Where the check runs: each harness on its model (the eval's, else Set up evals').
    pub runs_on: Vec<(HarnessId, String)>,
    /// Of the cases the version now passed every time, how many fail with the update, once
    /// its check ran.
    pub failing: Option<u32>,
    /// The update's trials that never finished, when its check couldn't finish.
    pub unfinished: Option<UnfinishedTrials>,
    /// Its check was stopped, or couldn't start, and isn't running or queued: the update waits
    /// for the person (Run check again, or Use the update anyway).
    pub check_stopped: bool,
}

impl WaitingUpdate {
    /// `card`'s waiting update, run on `models` where its eval names none; `None` when no
    /// update waits.
    fn of(card: &EvalSkillCard, models: &BTreeMap<HarnessId, EvalModel>) -> Option<Self> {
        let because = card.update_waiting?;
        let harnesses: Vec<HarnessId> = models.keys().copied().collect();
        Some(Self {
            because,
            head: card.head.as_ref().map_or(0, |(_, number)| *number),
            cases: card.head_regression_cases.len(),
            runs_on: runtime::evals::chosen_models(&run_models(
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

/// What [`EvalRuns`] tells its observers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalRunsEvent {
    /// A run started, moved on, or was asked to stop.
    Changed,
    /// Time passed while a run goes ([`LIVE_TICK`]): what it says of its time left moves on.
    Tick,
    /// A run ended, or couldn't start, with what started it: an automatic check notifies
    /// only on a regression.
    Finished {
        resource_id: ResourceId,
        trigger: EvalTrigger,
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
    /// Skills whose before-update check was stopped or couldn't start, while their update
    /// still waits on it: nothing starts it again until the person asks.
    checks_stopped: BTreeSet<ResourceId>,
    run: Option<EvalRun>,
    /// The person's runs and automatic runs waiting behind [`Self::run`], first to start first;
    /// one taken out of the queue stays here, stopping, until its thread ends.
    queued: Vec<EvalRun>,
    /// The key the next run gets.
    next_key: u64,
    read_task: Option<Task<()>>,
    /// Each skill whose update waits on its check, as the last overview read it.
    waiting_updates: BTreeMap<ResourceId, WaitingUpdate>,
    /// Runs once the Library closes: the app forgets this Library's runs.
    on_closed: Option<OnClosed>,
    /// Ticks while the run in flight goes ([`LIVE_TICK`]); `None` while idle or paused.
    tick: Option<Task<()>>,
    _watch: Task<()>,
    _watch_lane: Task<()>,
    _quit: Subscription,
    _budget: Subscription,
    /// Set up evals' token budget as last passed to the runs; the writer notifies for every
    /// preference, so the runs hear only a change to this.
    last_budget: Option<std::num::NonZeroU64>,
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
        // Raising the token budget in Settings reaches the runs going and queued.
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

    /// Follows the run an agent started from the eval lane: it becomes the run in flight while
    /// it holds the lane (moving on with each trial it reaches, and saying why it waits), and
    /// when it ends observers read its results and the first queued run moves up. The person's
    /// own run is never replaced.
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

    /// The runs waiting behind the one in flight, first to start first.
    pub fn queued(&self) -> impl Iterator<Item = &EvalRun> {
        self.queued.iter().filter(|run| !run.stopping)
    }

    /// The run a run started now would start after: the last queued, else the one in flight.
    #[must_use]
    pub fn last_in_line(&self) -> Option<&EvalRun> {
        self.queued().last().or(self.run.as_ref())
    }

    /// The run of `resource_id` in flight or queued.
    #[must_use]
    pub fn run_of(&self, resource_id: &ResourceId) -> Option<&EvalRun> {
        self.run
            .iter()
            .chain(self.queued())
            .find(|run| &run.resource_id == resource_id)
    }

    /// The update of `resource_id` waiting on its before-update check, as the overview last
    /// read it; `None` when none waits.
    #[must_use]
    pub fn waiting_update(&self, resource_id: &ResourceId) -> Option<&WaitingUpdate> {
        self.waiting_updates.get(resource_id)
    }

    /// About how long until the queued run on `resource_id` starts, as of `now_ms`: what is
    /// left of the run in flight and of every run queued before it. The outer `None` when no
    /// such run waits; the inner one when some run before it can't say.
    #[must_use]
    pub fn starts_in(&self, resource_id: &ResourceId, now_ms: i64) -> Option<Option<Duration>> {
        let position = self
            .queued()
            .position(|run| &run.resource_id == resource_id)?;
        Some(self.wait_for(position, now_ms))
    }

    /// About how long a run started now waits for the runs before it, as of `now_ms`; `None`
    /// when one of them can't say. Zero when nothing goes.
    #[must_use]
    pub fn next_starts_in(&self, now_ms: i64) -> Option<Duration> {
        self.wait_for(self.queued().count(), now_ms)
    }

    /// The time left of the run in flight and of the first `queued` runs.
    fn wait_for(&self, queued: usize, now_ms: i64) -> Option<Duration> {
        self.run
            .iter()
            .chain(self.queued().take(queued))
            .map(|run| run.left(now_ms))
            .sum()
    }

    /// The harnesses a run uses, in order: the ones Set up evals chose; none before it is saved.
    #[must_use]
    pub fn harnesses(cx: &App) -> Vec<HarnessId> {
        crate::preference_writer::current_eval_setup(cx)
            .0
            .map_or_default(|setup| setup.harnesses().collect())
    }

    /// Set up evals changed: its token budget reaches every run going or queued.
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

    /// Forgets the checks already started for `resource_id`, so its check starts again once it
    /// is due (Run check again: the update is held for its check again).
    pub fn check_again(&mut self, resource_id: &ResourceId) {
        self.checks_started
            .retain(|(started, _)| started != resource_id);
        if self.checks_stopped.remove(resource_id)
            && let Some(waiting) = self.waiting_updates.get_mut(resource_id)
        {
            waiting.check_stopped = false;
        }
    }

    /// Run check again on a check that was stopped: the update still waits for it, so it
    /// starts as soon as the overview is read again.
    pub fn restart_stopped_check(&mut self, resource_id: &ResourceId, cx: &mut Context<Self>) {
        self.check_again(resource_id);
        cx.emit(EvalRunsEvent::Changed);
        cx.notify();
        self.refresh_checks(cx);
    }

    /// Every skill whose before-update check was stopped, or couldn't start, while its update
    /// waits on it.
    #[must_use]
    pub const fn stopped_checks(&self) -> &BTreeSet<ResourceId> {
        &self.checks_stopped
    }

    /// Whether `resource_id`'s before-update check was stopped, or couldn't start, while its
    /// update waits on it.
    #[must_use]
    pub fn check_stopped(&self, resource_id: &ResourceId) -> bool {
        self.checks_stopped.contains(resource_id)
    }

    /// Starts the first check that is due; while a run goes, it queues behind it.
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
        // A stopped check stays stopped while its update still waits on it.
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
        // Nothing runs before Set up evals is saved; the checks wait for it.
        let harnesses = Self::harnesses(cx);
        if harnesses.is_empty() {
            return;
        }
        for card in &overview.skills {
            // A stopped check waits for the person's Run check again.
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

    /// Shows `event` of the run `key` as it happens; the run's task reads its end
    /// ([`EvalRunEvent::Finished`]) itself.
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
            // Its start, a planned pass, or a stored trial: what the strip counts.
            event @ (EvalRunEvent::Begun { .. }
            | EvalRunEvent::Planned(_)
            | EvalRunEvent::TrialFinished(_)) => self.on_live(key, event, cx),
        }
    }

    /// Starts `start` on Set up evals' models, or queues it behind the run going (and every
    /// run queued before it); `false` when evals aren't set up. Its time left is estimated from
    /// `stats` and its own trials as they end.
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
                    // Stop was pressed (or the run taken out of the queue) while it was planned.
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

    /// The run `key`, in flight or queued.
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

    /// Shows `run`, started by `trigger`, as the run in flight, without starting anything:
    /// verify scenarios and tests show a run with trials already landed. Hold the eval lane
    /// alongside it so nothing else starts.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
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

    /// Shows `resource_id`'s before-update check as stopped, without running anything: verify
    /// scenarios show "Check stopped".
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub fn show_check_stopped(&mut self, resource_id: &ResourceId, cx: &mut Context<Self>) {
        self.stopped_check(resource_id);
        cx.emit(EvalRunsEvent::Changed);
        cx.notify();
    }

    /// Shows the run in flight paused for `pause` since `at_ms` (or going on again at `at_ms`),
    /// as its thread would say: verify scenarios show a paused run without a harness meeting a
    /// limit.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub fn show_paused(&mut self, pause: Option<RunPause>, at_ms: i64, cx: &mut Context<Self>) {
        if let Some(key) = self.run.as_ref().map(|run| run.key) {
            self.on_paused(key, pause, at_ms, cx);
        }
    }

    /// Shows `live` as the person's run queued on `resource_id` behind the run in flight,
    /// without starting anything: verify scenarios show the queue.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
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

    /// The run `key` ended, or couldn't start. The run in flight hands on to the first queued
    /// run; a queued run taken out of the queue ends quietly.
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
        // A before-update check decides the waiting update; one stopped, or that couldn't
        // start, leaves it waiting on a check that isn't running.
        let follow_up = result.as_ref().ok().and_then(|finished| {
            finished
                .check
                .follow_up(subject, finished.status, &run.resource_id)
        });
        match follow_up {
            Some(mutation) => self.submit(mutation, cx),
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
        // Another check may be due.
        if self.run.is_none() && (self.checks_on || !self.read_once) {
            self.refresh_checks(cx);
        }
    }

    /// `resource_id`'s before-update check ended without deciding its update.
    fn stopped_check(&mut self, resource_id: &ResourceId) {
        self.checks_stopped.insert(resource_id.clone());
        if let Some(waiting) = self.waiting_updates.get_mut(resource_id) {
            waiting.check_stopped = true;
        }
    }

    /// Keeps [`LIVE_TICK`] going while the run in flight goes, and stops it while nothing goes
    /// or the run waits (a paused run's line names when it resumes, which doesn't move).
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

    /// The lane is free of the run in flight: the first queued run (one not taken out) is in
    /// flight now. The lane hands on in the same order.
    fn promote(&mut self, cx: &mut Context<Self>) {
        if self.run.is_none()
            && let Some(index) = self.queued.iter().position(|run| !run.stopping)
        {
            self.run = Some(self.queued.remove(index));
            cx.emit(EvalRunsEvent::Changed);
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
    /// finished. The runs queued behind it start in turn.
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

    /// Takes the queued run on `resource_id` out of the queue: it never starts.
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
