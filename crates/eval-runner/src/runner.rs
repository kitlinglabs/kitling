//! Runs a suite: every selected case, in every arm, on every harness.
//!
//! Harnesses run side by side (docs/evals-plan.md, Engine: time 2): separate vendors, separate
//! rate limits. Each harness has up to [`Parallelism::workers_per_harness`] trials going at once
//! (one by default), taken in plan order, so its trials share the person's one login and rate
//! limit for that harness. Progress is reported on the caller's thread only: whoever records the
//! trials never sees two at once.
//!
//! A run pauses (Engine: time 5, E7) when a harness's usage limit refuses a trial, when a
//! harness signs out mid-run, or when the run used its token budget: the refused trial isn't a
//! result, no trial starts while the run waits ([`RunWaits::wait`]), and the refused trial runs
//! again once it goes on. Trials already going finish and are kept.
//!
//! The budget counts every token a trial used, its model judges' included. Before a trial
//! starts, the tokens it is expected to use are reserved: while trials go and the next would
//! take the run past its budget, it waits for one of them to end rather than start, so a run
//! goes past its budget by at most the trials going when it reaches it, never by a full wave
//! of every harness's workers.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError, mpsc};
use std::time::Duration;

use domain::eval_result::{Arm, InfrastructureReason, TrialOutcome};
use domain::eval_suite::{CaseId, EvalCase, EvalEffort, EvalSuite};
use domain::harness::HarnessId;
use engine::eval_estimate::{Parallelism, PlannedWork};
use engine::eval_run::{
    EvalCell, EvalRunReport, PlannedTrial, RunCells, RunDepth, RunPass, RunPause, TrialRecord,
    changed_cases, plan, tie_breaks,
};
use engine::eval_statistics::CONFIRM_TRIALS;
use harnesses::trial::Env;

use super::helper::ClaudeHelper;
use super::probe::HarnessSetup;
use super::trial::{ArmInput, TrialRequest, run_trial};

/// The trial timeout when a run doesn't set one: a task trial's.
pub const DEFAULT_TRIAL_TIMEOUT: Duration = Duration::from_secs(300);
/// A trigger trial's timeout (docs/evals-plan.md, Engine: time 1).
///
/// The skill loads early or not at all, and a trial that runs this long without it is graded
/// "didn't load". It applies to every harness, with or without a turn cap.
pub const TRIGGER_TRIAL_TIMEOUT: Duration = Duration::from_secs(60);

/// Whether changed cases get confirm trials.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfirmChanged {
    /// After the first pass, a case whose count moved between two Revisions gets
    /// [`CONFIRM_TRIALS`] more trials in both arms.
    Yes,
    No,
}

/// What a run does when it can't go on for now: the runtime's clock, sign-in check and token
/// budget in the app; a stand-in in tests.
pub trait RunWaits: Sync {
    /// Now, in Unix milliseconds.
    fn now_ms(&self) -> i64;
    /// The most tokens the run's own trials may use; read before each trial starts, so raising
    /// it resumes a run paused on it.
    fn budget(&self) -> Option<NonZeroU64>;
    /// Whether the run pauses on `pause`. A limit or sign-out it doesn't pause on keeps the trial
    /// as an infrastructure failure, as any other.
    fn pauses_on(&self, pause: &RunPause) -> bool;
    /// Blocks until the run may go on after `pause`, or `cancel` is set.
    fn wait(&self, pause: &RunPause, cancel: &AtomicBool);
}

/// A run that never pauses: every limited or signed-out trial is kept as infrastructure, and
/// no budget applies.
#[derive(Clone, Copy, Debug, Default)]
pub struct NeverPause;

impl RunWaits for NeverPause {
    fn now_ms(&self) -> i64 {
        system_now_ms()
    }

    fn budget(&self) -> Option<NonZeroU64> {
        None
    }

    fn pauses_on(&self, _pause: &RunPause) -> bool {
        false
    }

    fn wait(&self, _pause: &RunPause, _cancel: &AtomicBool) {}
}

/// The system clock in Unix milliseconds.
fn system_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

/// One run.
pub struct EvalRunRequest {
    pub suite: EvalSuite,
    /// The arms, baseline first.
    pub arms: Vec<ArmInput>,
    pub harnesses: Vec<HarnessSetup>,
    /// The model each harness runs on: the eval's own model for it, else the one chosen in Set
    /// up evals. A harness with none runs on its own default.
    pub models: BTreeMap<HarnessId, String>,
    /// The effort each harness runs at, chosen with its model; a harness with none runs at its
    /// (or the model's) own default.
    pub efforts: BTreeMap<HarnessId, EvalEffort>,
    /// The cases to run; empty means all.
    pub cases: Vec<CaseId>,
    /// How many trials each case gets before confirm trials.
    pub depth: RunDepth,
    /// Which of the planned trials run: all, or only some (Finish run, or the cells nothing
    /// stored fills).
    pub cells: RunCells,
    /// Stored trials the run reuses instead of running (`engine::eval_reuse`): counted in its
    /// report as if they ran, never run or recorded again.
    pub reused: Vec<TrialRecord>,
    pub confirm: ConfirmChanged,
    pub timeout: Duration,
    pub budget_usd: Option<String>,
    /// How many trials go at once in each harness; harnesses always run side by side.
    pub parallelism: Parallelism,
    /// Where trial folders are made; each is deleted after its trial.
    pub scratch: PathBuf,
    /// The model judge for `llm` graders.
    pub judge: Option<ClaudeHelper>,
    /// The tokens one trial is expected to use, judges included, until the run's own trials
    /// say: what a trial reserves of the token budget before it starts. `None` reserves
    /// nothing until a trial has ended.
    pub expected_trial_tokens: Option<u64>,
}

/// Progress for the run strip: "Quick check · 7 of 13 trials".
///
/// Trials are counted once across the whole run: a later pass (tie breaks, confirm trials)
/// adds to the count, which never restarts at 1.
#[derive(Debug)]
pub enum EvalProgress<'a> {
    /// A pass planned its trials, counted per harness and kind: they add to the run's total.
    Planned {
        pass: RunPass,
        /// The cases the pass runs.
        cases: usize,
        work: PlannedWork,
    },
    TrialStarted {
        /// 1-based, across the whole run.
        number: usize,
        /// Trials planned so far, across the whole run.
        total: usize,
        case_id: &'a CaseId,
        harness: HarnessId,
    },
    /// A trial finished: its record lent, and its bounded transcript (up to 1 MiB) handed over
    /// to whoever keeps it, never copied. The run's report holds no transcripts.
    TrialFinished {
        record: &'a TrialRecord,
        transcript: Vec<u8>,
        /// The tokens its model judges used, apart from the trial's own metrics.
        judge_tokens: u64,
    },
    /// The run waits, for `RunPause`'s reason; no trial starts until [`Self::Resumed`].
    Paused(RunPause),
    /// The run goes on after a pause.
    Resumed,
}

/// Runs `request`, reporting each trial to `progress`, until done or `cancel` is set.
///
/// Every harness runs at once, each on up to `request.parallelism` workers; `progress` is
/// called on this thread only, in the order trials start and end. Setting `cancel` stops every
/// trial going and starts no other. A usage limit, a sign-out or the token budget pauses the run
/// as `waits` says.
pub fn run_eval(
    request: &EvalRunRequest,
    env: Env<'_>,
    waits: &dyn RunWaits,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(EvalProgress<'_>),
) -> EvalRunReport {
    let cases: Vec<&EvalCase> = request
        .suite
        .cases()
        .iter()
        .filter(|case| request.cases.is_empty() || request.cases.contains(&case.id))
        .collect();
    let arms: Vec<Arm> = request.arms.iter().map(ArmInput::arm).collect();
    let harness_ids: Vec<HarnessId> = request
        .harnesses
        .iter()
        .map(|setup| setup.harness)
        .collect();
    let pausing = Pausing {
        waits,
        gate: Mutex::new(()),
        ended: AtomicU64::new(0),
        used: AtomicU64::new(0),
        going: Mutex::new(Going::default()),
        landed: Condvar::new(),
        expected: request.expected_trial_tokens,
    };
    let mut run = Passes {
        request,
        env,
        cancel,
        harnesses: &harness_ids,
        progress,
        count: Count::default(),
        pausing: &pausing,
        report: EvalRunReport {
            trials: request.reused.clone(),
            reused: request.reused.len(),
            cancelled: false,
        },
    };
    let first_pass = plan(
        &harness_ids,
        &arms,
        &cases,
        1,
        request.depth.first_pass(),
        &request.cells,
    );
    run.pass(RunPass::First, &first_pass);
    if stops_here(&run.report) {
        return run.report;
    }
    if request.depth.breaks_ties() {
        let third = tie_breaks(&run.report);
        if !third.is_empty() {
            let third = plan(
                &harness_ids,
                &arms,
                &cases,
                engine::eval_run::TIE_BREAK_TRIAL,
                engine::eval_run::TIE_BREAK_TRIAL,
                &RunCells::Only(third),
            );
            run.pass(RunPass::TieBreaks, &third);
            if stops_here(&run.report) {
                return run.report;
            }
        }
    }
    if request.confirm == ConfirmChanged::No {
        return run.report;
    }
    let most = request.depth.most_per_case();
    let changed = changed_cases(&cases, &arms, &harness_ids, &run.report, most);
    if changed.is_empty() {
        return run.report;
    }
    // A confirm trial already stored (reused) isn't run again.
    let held: BTreeSet<EvalCell> = run.report.trials.iter().map(TrialRecord::cell).collect();
    let confirm: Vec<PlannedTrial<'_>> = plan(
        &harness_ids,
        &arms,
        &changed,
        most + 1,
        most + CONFIRM_TRIALS,
        &RunCells::All,
    )
    .into_iter()
    .filter(|trial| !held.contains(&trial.cell(&arms, &harness_ids)))
    .collect();
    run.pass(RunPass::Confirm, &confirm);
    run.report
}

/// The run's one count: trials started and planned so far, across every pass.
#[derive(Clone, Copy, Debug, Default)]
struct Count {
    started: usize,
    planned: usize,
}

/// How a run's workers wait together: one pause at a time, held in `gate` while it lasts.
struct Pausing<'run> {
    waits: &'run dyn RunWaits,
    /// Held while the run waits; every worker takes it before a trial starts.
    gate: Mutex<()>,
    /// Pauses ended so far: a worker whose trial met a limit that a pause already waited out
    /// runs it again at once.
    ended: AtomicU64,
    /// Tokens the run's own trials (and their judges) used, against its budget.
    used: AtomicU64,
    /// The trials going and what they reserved of the budget.
    going: Mutex<Going>,
    /// Signalled whenever a trial going ends.
    landed: Condvar,
    /// What a trial is expected to use before any has ended.
    expected: Option<u64>,
}

/// The trials going, what they reserved, and what the ended ones used.
#[derive(Default)]
struct Going {
    trials: u64,
    reserved: u64,
    ended: u64,
    ended_tokens: u64,
}

impl Going {
    /// What the next trial is expected to use: the mean of those ended, else `prior`.
    fn expected(&self, prior: Option<u64>) -> u64 {
        self.ended_tokens
            .checked_div(self.ended)
            .unwrap_or_else(|| prior.unwrap_or(0))
    }
}

/// How long a worker waiting for a trial to end looks again for a cancel.
const LANDED_POLL: Duration = Duration::from_millis(200);

/// A trial's reservation of the budget, released when it drops.
struct Reserved<'pausing, 'run> {
    pausing: &'pausing Pausing<'run>,
    tokens: u64,
}

impl Drop for Reserved<'_, '_> {
    fn drop(&mut self) {
        let mut going = self
            .pausing
            .going
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        going.trials = going.trials.saturating_sub(1);
        going.reserved = going.reserved.saturating_sub(self.tokens);
        drop(going);
        self.pausing.landed.notify_all();
    }
}

impl<'run> Pausing<'run> {
    /// Waits out `pause`, telling the run's thread as it starts and ends. The caller holds the
    /// gate.
    fn wait_out(&self, pause: &RunPause, sender: &mpsc::Sender<Worked<'_>>, cancel: &AtomicBool) {
        let _ = sender.send(Worked::Paused(pause.clone()));
        self.waits.wait(pause, cancel);
        self.ended.fetch_add(1, Ordering::Relaxed);
        let _ = sender.send(Worked::Resumed);
    }

    /// Before a trial starts: waits while another worker waits, and while the run's token
    /// budget is used up (the run pauses); while trials go and this one would take the run
    /// past its budget, waits for one of them to end. Returns the trial's reservation; `None`
    /// once the run is cancelled.
    fn before_trial<'pausing>(
        &'pausing self,
        sender: &mpsc::Sender<Worked<'_>>,
        cancel: &AtomicBool,
    ) -> Option<Reserved<'pausing, 'run>> {
        loop {
            {
                let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
                let used = self.used.load(Ordering::Relaxed);
                if self
                    .waits
                    .budget()
                    .is_some_and(|budget| used >= budget.get())
                {
                    self.wait_out(&RunPause::Budget { used }, sender, cancel);
                }
            }
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let mut going = self.going.lock().unwrap_or_else(PoisonError::into_inner);
            let expected = going.expected(self.expected);
            let over = self.waits.budget().is_some_and(|budget| {
                self.used
                    .load(Ordering::Relaxed)
                    .saturating_add(going.reserved)
                    .saturating_add(expected)
                    > budget.get()
            });
            // Nothing going: the trial starts, and the budget pauses the one after it.
            if over && going.trials > 0 {
                let (still_going, _) = self
                    .landed
                    .wait_timeout(going, LANDED_POLL)
                    .unwrap_or_else(PoisonError::into_inner);
                drop(still_going);
                continue;
            }
            going.trials += 1;
            going.reserved += expected;
            drop(going);
            return Some(Reserved {
                pausing: self,
                tokens: expected,
            });
        }
    }

    /// Runs `trial` until it is a result: a trial a limit or a sign-out refused is waited out
    /// and run again. `None` once the run is cancelled while it waited.
    fn run_until_result(
        &self,
        sender: &mpsc::Sender<Worked<'_>>,
        cancel: &AtomicBool,
        mut run: impl FnMut() -> (TrialRecord, Vec<u8>, u64),
    ) -> Option<(TrialRecord, Vec<u8>, u64)> {
        loop {
            let ended_before = self.ended.load(Ordering::Relaxed);
            let (record, transcript, judge_tokens) = run();
            let Some(pause) =
                RunPause::of_outcome(&record.outcome, record.harness, self.waits.now_ms())
                    .filter(|pause| self.waits.pauses_on(pause))
            else {
                let tokens = record.metrics.input_tokens.unwrap_or(0)
                    + record.metrics.output_tokens.unwrap_or(0)
                    + judge_tokens;
                self.used.fetch_add(tokens, Ordering::Relaxed);
                let mut going = self.going.lock().unwrap_or_else(PoisonError::into_inner);
                going.ended += 1;
                going.ended_tokens += tokens;
                drop(going);
                return Some((record, transcript, judge_tokens));
            };
            let gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
            // A pause that ended since this trial started already waited this limit out.
            if self.ended.load(Ordering::Relaxed) == ended_before {
                self.wait_out(&pause, sender, cancel);
            }
            drop(gate);
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
        }
    }
}

/// A run going pass after pass, reporting to its caller.
struct Passes<'run, 'progress> {
    request: &'run EvalRunRequest,
    env: Env<'run>,
    cancel: &'run AtomicBool,
    harnesses: &'run [HarnessId],
    progress: &'progress mut dyn FnMut(EvalProgress<'_>),
    count: Count,
    pausing: &'run Pausing<'run>,
    report: EvalRunReport,
}

/// What a worker tells the run's thread.
enum Worked<'a> {
    Started(&'a PlannedTrial<'a>),
    Finished(Box<TrialRecord>, Vec<u8>, u64),
    Paused(RunPause),
    Resumed,
}

impl Passes<'_, '_> {
    /// Runs `planned`: each harness's trials in plan order on its own workers, every harness
    /// at once. A cancel stops the trials going and starts no other; a model the harness
    /// doesn't know fails every trial alike, so no trial starts after the first refusal.
    fn pass(&mut self, pass: RunPass, planned: &[PlannedTrial<'_>]) {
        if planned.is_empty() {
            return;
        }
        self.count.planned += planned.len();
        let cases: BTreeSet<&CaseId> = planned.iter().map(|trial| &trial.case.id).collect();
        (self.progress)(EvalProgress::Planned {
            pass,
            cases: cases.len(),
            work: PlannedWork::of_trials(planned, self.harnesses, &self.request.models),
        });
        let queues: Vec<Vec<&PlannedTrial<'_>>> = (0..self.harnesses.len())
            .map(|harness| {
                planned
                    .iter()
                    .filter(|trial| trial.harness == harness)
                    .collect()
            })
            .collect();
        let workers = usize::try_from(self.request.parallelism.workers_per_harness.get())
            .unwrap_or(usize::MAX);
        let refused = AtomicBool::new(false);
        // Each harness's workers take its trials in plan order.
        let next: Vec<AtomicUsize> = queues.iter().map(|_| AtomicUsize::new(0)).collect();
        let (request, env, cancel, pausing) = (self.request, self.env, self.cancel, self.pausing);
        std::thread::scope(|scope| {
            let (sender, received) = mpsc::channel::<Worked<'_>>();
            for (queue, next) in queues.iter().zip(&next) {
                for _ in 0..workers.min(queue.len()) {
                    let (sender, refused) = (sender.clone(), &refused);
                    scope.spawn(move || {
                        while !cancel.load(Ordering::Relaxed) && !refused.load(Ordering::Relaxed) {
                            let Some(trial) = queue.get(next.fetch_add(1, Ordering::Relaxed))
                            else {
                                return;
                            };
                            let Some(reserved) = pausing.before_trial(&sender, cancel) else {
                                return;
                            };
                            if sender.send(Worked::Started(trial)).is_err() {
                                return;
                            }
                            let Some((record, transcript, judge_tokens)) = pausing
                                .run_until_result(&sender, cancel, || {
                                    run_one(request, trial, env, cancel)
                                })
                            else {
                                return;
                            };
                            if is_refusal(&record.outcome) {
                                refused.store(true, Ordering::Relaxed);
                            }
                            if sender
                                .send(Worked::Finished(Box::new(record), transcript, judge_tokens))
                                .is_err()
                            {
                                return;
                            }
                            // Its tokens count as used now, and it ended before the next starts:
                            // the reservation ends.
                            drop(reserved);
                        }
                    });
                }
            }
            drop(sender);
            for worked in received {
                self.receive(worked);
            }
        });
        if cancel.load(Ordering::Relaxed) {
            self.report.cancelled = true;
        }
    }

    fn receive(&mut self, worked: Worked<'_>) {
        match worked {
            Worked::Started(trial) => {
                self.count.started += 1;
                (self.progress)(EvalProgress::TrialStarted {
                    number: self.count.started,
                    total: self.count.planned,
                    case_id: &trial.case.id,
                    harness: self.harnesses[trial.harness],
                });
            }
            Worked::Finished(record, transcript, judge_tokens) => {
                if matches!(
                    record.outcome,
                    TrialOutcome::Infrastructure {
                        reason: InfrastructureReason::Cancelled
                    }
                ) {
                    self.report.cancelled = true;
                }
                (self.progress)(EvalProgress::TrialFinished {
                    record: &record,
                    transcript,
                    judge_tokens,
                });
                self.report.trials.push(*record);
            }
            Worked::Paused(pause) => (self.progress)(EvalProgress::Paused(pause)),
            Worked::Resumed => (self.progress)(EvalProgress::Resumed),
        }
    }
}

/// Runs one planned trial and says what it was, with its transcript and the tokens its
/// judges used.
fn run_one(
    request: &EvalRunRequest,
    planned: &PlannedTrial<'_>,
    env: Env<'_>,
    cancel: &AtomicBool,
) -> (TrialRecord, Vec<u8>, u64) {
    let case = planned.case;
    let setup = &request.harnesses[planned.harness];
    let arm_input = &request.arms[planned.arm];
    let model = request.models.get(&setup.harness).map(String::as_str);
    let effort = request.efforts.get(&setup.harness);
    let run = run_trial(
        &TrialRequest {
            setup,
            case,
            arm: arm_input,
            model,
            effort: effort.map(EvalEffort::as_str),
            timeout: if case.trigger().is_some() {
                request.timeout.min(TRIGGER_TRIAL_TIMEOUT)
            } else {
                request.timeout
            },
            budget_usd: request.budget_usd.as_deref(),
            scratch: &request.scratch,
            env,
            judge: request.judge.as_ref(),
            mcp: None,
        },
        cancel,
    );
    let ran_on = run
        .reported_model
        .clone()
        .or_else(|| model.map(str::to_owned));
    let record = TrialRecord {
        arm: arm_input.arm(),
        harness: setup.harness,
        case_id: case.id.clone(),
        trial_no: planned.trial_no,
        outcome: run.outcome,
        metrics: run.metrics,
        model: model.map(str::to_owned),
        effort: effort.cloned(),
        ran_on,
        harness_version: setup.version.clone(),
        case_digest: case.digest(),
        judge_model: request
            .judge
            .as_ref()
            .filter(|_| case.is_model_judged())
            .map(|judge| judge.model.clone()),
        events: run.events,
    };
    (record, run.transcript, run.judge_tokens)
}

/// Whether the harness refused the trial's model.
const fn is_refusal(outcome: &TrialOutcome) -> bool {
    matches!(
        outcome,
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::UnknownModel { .. }
        }
    )
}

/// Whether the run ends after a pass: it was cancelled, or a harness refused its model.
fn stops_here(report: &EvalRunReport) -> bool {
    report.cancelled || report.model_refusal().is_some()
}
