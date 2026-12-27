//! Runs a suite: every selected case, in every arm, on every harness.
//!
//! Harnesses run side by side: separate vendors, separate rate limits. Each harness has up to
//! [`Parallelism::workers_per_harness`] trials going at once (one by default), taken in plan
//! order, so its trials share the person's one login and rate limit for that harness. Progress
//! is reported on the caller's thread only: whoever records the trials never sees two at once.
//!
//! A run pauses when a harness's usage limit refuses a trial, when a harness signs out mid-run,
//! or when the run used its token budget: the refused trial isn't a result, no trial starts
//! while the run waits ([`RunWaits::wait`]), and the refused trial runs again once it goes on.
//! Trials already going finish and are kept.
//!
//! The budget counts every token a trial used, its model judges' included. Before a trial
//! starts, the tokens it is expected to use are reserved: while trials go and the next would
//! take the run past its budget, it waits for one of them to end rather than start, so a run
//! goes past its budget by at most the trials going when it reaches it, never by a full wave
//! of every harness's workers.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, PoisonError, mpsc};
use std::time::Duration;

use domain::eval_result::{Arm, InfrastructureReason, TrialOutcome};
use domain::eval_suite::{CaseId, EvalCase, EvalEffort, EvalSuite};
use domain::harness::HarnessId;
use engine::eval_estimate::{Parallelism, PlannedWork};
use engine::eval_records::{EvalSpend, MICROS_PER_CENT, usd_text};
use engine::eval_run::{
    EvalCell, EvalRunReport, PlannedTrial, RunCells, RunDepth, RunPass, RunPause, TrialRecord,
    changed_cases, plan, tie_breaks,
};
use engine::eval_statistics::CONFIRM_TRIALS;
use engine::eval_trial::reported_cost;
use harnesses::trial::Env;

use super::helper::EvalHelper;
use super::probe::HarnessSetup;
use super::trial::{ArmInput, TrialRequest, run_trial};

/// The trial timeout when a run doesn't set one: a task trial's.
pub const DEFAULT_TRIAL_TIMEOUT: Duration = Duration::from_secs(300);
/// A trigger trial's timeout.
///
/// The skill loads early or not at all, and a trial that runs this long without it is graded
/// "didn't load". It applies to every harness, with or without a turn cap.
pub const TRIGGER_TRIAL_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfirmChanged {
    Yes,
    No,
}

/// What a run does when it can't go on for now: the runtime's clock, sign-in check and token
/// budget in the app; a stand-in in tests.
pub trait RunWaits: Sync {
    fn now_ms(&self) -> i64;
    fn budget(&self) -> Option<NonZeroU64>;
    /// Whether the run pauses on `pause`. A limit or sign-out it doesn't pause on keeps the trial
    /// as an infrastructure failure, as any other.
    fn pauses_on(&self, pause: &RunPause) -> bool;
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

fn system_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

pub struct EvalRunRequest {
    pub suite: EvalSuite,
    pub arms: Vec<ArmInput>,
    pub harnesses: Vec<HarnessSetup>,
    pub models: BTreeMap<HarnessId, String>,
    pub efforts: BTreeMap<HarnessId, EvalEffort>,
    pub cases: Vec<CaseId>,
    pub depth: RunDepth,
    pub cells: RunCells,
    /// Stored trials the run reuses instead of running (`engine::eval_reuse`): counted in its
    /// report as if they ran, never run or recorded again.
    pub reused: Vec<TrialRecord>,
    pub confirm: ConfirmChanged,
    pub timeout: Duration,
    /// The most each trial may spend, for a harness that can cap it.
    pub budget_usd: Option<String>,
    /// The most the whole run may spend, judges included, in millionths of a dollar. It counts
    /// what harnesses report.
    pub run_budget_usd_micros: Option<u64>,
    pub parallelism: Parallelism,
    pub scratch: PathBuf,
    pub judge: Option<EvalHelper>,
    /// The tokens one trial is expected to use, judges included, until the run's own trials
    /// say: what a trial reserves of the token budget before it starts. `None` reserves
    /// nothing until a trial has ended.
    pub expected_trial_tokens: Option<u64>,
}

/// Progress for the run strip: "Quick check: 7 of 13 trials".
///
/// Trials are counted once across the whole run: a later pass (tie breaks, confirm trials)
/// adds to the count, which never restarts at 1.
#[derive(Debug)]
pub enum EvalProgress<'a> {
    Planned {
        pass: RunPass,
        cases: usize,
        work: PlannedWork,
    },
    TrialStarted {
        number: usize,
        total: usize,
        case_id: &'a CaseId,
        harness: HarnessId,
    },
    /// A trial finished: its record lent, and its bounded transcript (up to 1 MiB) handed over
    /// to whoever keeps it, never copied. The run's report holds no transcripts.
    TrialFinished {
        record: &'a TrialRecord,
        transcript: Vec<u8>,
        /// What the trial spent, judges included.
        spent: EvalSpend,
    },
    Paused(RunPause),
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
        usd_budget: request.run_budget_usd_micros,
        capped_workers: request
            .harnesses
            .iter()
            .filter(|setup| caps_dollars(setup))
            .map(|_| u64::from(request.parallelism.workers_per_harness.get()))
            .sum(),
        out_of_dollars: AtomicBool::new(false),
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
            out_of_dollars: false,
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

#[derive(Clone, Copy, Debug, Default)]
struct Count {
    started: usize,
    planned: usize,
}

struct Pausing<'run> {
    waits: &'run dyn RunWaits,
    gate: Mutex<()>,
    ended: AtomicU64,
    used: AtomicU64,
    going: Mutex<Going>,
    landed: Condvar,
    expected: Option<u64>,
    usd_budget: Option<u64>,
    /// How many trials can go at once in the harnesses that cap a trial's dollars.
    capped_workers: u64,
    out_of_dollars: AtomicBool,
}

#[derive(Default)]
struct Going {
    trials: u64,
    reserved: u64,
    ended: u64,
    ended_tokens: u64,
    used_usd: u64,
    reserved_usd: u64,
    capped_trials: u64,
}

/// What a trial about to start may spend of the run's dollars.
enum Dollars {
    /// The run has no limit, or the harness can't be held to one.
    Uncapped,
    UpTo(u64),
    /// The trials going hold all that is left.
    Wait,
    AllSpent,
}

impl Going {
    /// An even share of what is neither spent nor held by a trial going, so trials side by side
    /// never add up to more than `budget`.
    fn dollars(&self, budget: Option<u64>, capped: bool, capped_workers: u64) -> Dollars {
        let Some(budget) = budget else {
            return Dollars::Uncapped;
        };
        let left = budget.saturating_sub(self.used_usd);
        if left < MICROS_PER_CENT {
            return Dollars::AllSpent;
        }
        if !capped {
            return Dollars::Uncapped;
        }
        let free = left.saturating_sub(self.reserved_usd);
        let share = free / capped_workers.saturating_sub(self.capped_trials).max(1);
        // A harness takes its cap in whole cents.
        if share >= MICROS_PER_CENT {
            Dollars::UpTo(share)
        } else if free >= MICROS_PER_CENT {
            Dollars::UpTo(free)
        } else {
            Dollars::Wait
        }
    }

    fn expected(&self, prior: Option<u64>) -> u64 {
        self.ended_tokens
            .checked_div(self.ended)
            .unwrap_or_else(|| prior.unwrap_or(0))
    }
}

const LANDED_POLL: Duration = Duration::from_millis(200);

struct Reserved<'pausing, 'run> {
    pausing: &'pausing Pausing<'run>,
    tokens: u64,
    usd_micros: Option<u64>,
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
        if let Some(cap) = self.usd_micros {
            going.reserved_usd = going.reserved_usd.saturating_sub(cap);
            going.capped_trials = going.capped_trials.saturating_sub(1);
        }
        drop(going);
        self.pausing.landed.notify_all();
    }
}

impl<'run> Pausing<'run> {
    fn wait_out(&self, pause: &RunPause, sender: &mpsc::Sender<Worked<'_>>, cancel: &AtomicBool) {
        let _ = sender.send(Worked::Paused(pause.clone()));
        self.waits.wait(pause, cancel);
        self.ended.fetch_add(1, Ordering::Relaxed);
        let _ = sender.send(Worked::Resumed);
    }

    fn before_trial<'pausing>(
        &'pausing self,
        sender: &mpsc::Sender<Worked<'_>>,
        cancel: &AtomicBool,
        capped: bool,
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
            let dollars = going.dollars(self.usd_budget, capped, self.capped_workers);
            // Nothing going: the trial starts, and the budget pauses the one after it.
            if (over && going.trials > 0) || matches!(dollars, Dollars::Wait) {
                let (still_going, _) = self
                    .landed
                    .wait_timeout(going, LANDED_POLL)
                    .unwrap_or_else(PoisonError::into_inner);
                drop(still_going);
                continue;
            }
            let usd_micros = match dollars {
                Dollars::AllSpent => {
                    self.out_of_dollars.store(true, Ordering::Relaxed);
                    return None;
                }
                Dollars::UpTo(cap) => Some(cap),
                Dollars::Uncapped | Dollars::Wait => None,
            };
            going.trials += 1;
            going.reserved += expected;
            if let Some(cap) = usd_micros {
                going.reserved_usd += cap;
                going.capped_trials += 1;
            }
            drop(going);
            return Some(Reserved {
                pausing: self,
                tokens: expected,
                usd_micros,
            });
        }
    }

    fn run_until_result(
        &self,
        sender: &mpsc::Sender<Worked<'_>>,
        cancel: &AtomicBool,
        cap: Option<u64>,
        mut run: impl FnMut() -> (TrialRecord, Vec<u8>, EvalSpend),
    ) -> Option<(TrialRecord, Vec<u8>, EvalSpend)> {
        loop {
            let ended_before = self.ended.load(Ordering::Relaxed);
            let (record, transcript, judges) = run();
            let Some(pause) =
                RunPause::of_outcome(&record.outcome, record.harness, self.waits.now_ms())
                    .filter(|pause| self.waits.pauses_on(pause))
            else {
                let tokens = record.metrics.input_tokens.unwrap_or(0)
                    + record.metrics.output_tokens.unwrap_or(0);
                let mut spent = EvalSpend {
                    tokens,
                    // A trial stopped before its harness said what it cost may have spent all
                    // it was allowed.
                    usd_micros: reported_cost(&record.events)
                        .or_else(|| cap.filter(|_| tokens > 0)),
                };
                spent += judges;
                self.used.fetch_add(spent.tokens, Ordering::Relaxed);
                let mut going = self.going.lock().unwrap_or_else(PoisonError::into_inner);
                going.ended += 1;
                going.ended_tokens += spent.tokens;
                going.used_usd = going.used_usd.saturating_add(spent.usd_micros.unwrap_or(0));
                drop(going);
                return Some((record, transcript, spent));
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

enum Worked<'a> {
    Started(&'a PlannedTrial<'a>),
    Finished(Box<TrialRecord>, Vec<u8>, EvalSpend),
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
        // Each harness's workers take its trials in plan order. Taking the next trial and
        // reserving its tokens is one step under the queue's lock, so a worker that took a later
        // trial can never reserve and start it before an earlier one.
        let next: Vec<Mutex<usize>> = queues.iter().map(|_| Mutex::new(0)).collect();
        let (request, env, cancel, pausing) = (self.request, self.env, self.cancel, self.pausing);
        std::thread::scope(|scope| {
            let (sender, received) = mpsc::channel::<Worked<'_>>();
            for (queue, next) in queues.iter().zip(&next) {
                for _ in 0..workers.min(queue.len()) {
                    let (sender, refused) = (sender.clone(), &refused);
                    scope.spawn(move || {
                        while !cancel.load(Ordering::Relaxed) && !refused.load(Ordering::Relaxed) {
                            let (trial, reserved) = {
                                let mut taken = next.lock().unwrap_or_else(PoisonError::into_inner);
                                let Some(trial) = queue.get(*taken) else {
                                    return;
                                };
                                let capped = caps_dollars(&request.harnesses[trial.harness]);
                                let Some(reserved) = pausing.before_trial(&sender, cancel, capped)
                                else {
                                    return;
                                };
                                if sender.send(Worked::Started(trial)).is_err() {
                                    return;
                                }
                                *taken += 1;
                                drop(taken);
                                (trial, reserved)
                            };
                            let cap = reserved.usd_micros;
                            let Some((record, transcript, spent)) =
                                pausing.run_until_result(&sender, cancel, cap, || {
                                    run_one(request, trial, cap, env, cancel)
                                })
                            else {
                                return;
                            };
                            if is_refusal(&record.outcome) {
                                refused.store(true, Ordering::Relaxed);
                            }
                            if sender
                                .send(Worked::Finished(Box::new(record), transcript, spent))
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
        self.report.out_of_dollars = pausing.out_of_dollars.load(Ordering::Relaxed);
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
            Worked::Finished(record, transcript, spent) => {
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
                    spent,
                });
                self.report.trials.push(*record);
            }
            Worked::Paused(pause) => (self.progress)(EvalProgress::Paused(pause)),
            Worked::Resumed => (self.progress)(EvalProgress::Resumed),
        }
    }
}

fn run_one(
    request: &EvalRunRequest,
    planned: &PlannedTrial<'_>,
    cap: Option<u64>,
    env: Env<'_>,
    cancel: &AtomicBool,
) -> (TrialRecord, Vec<u8>, EvalSpend) {
    let case = planned.case;
    let setup = &request.harnesses[planned.harness];
    let arm_input = &request.arms[planned.arm];
    let model = request.models.get(&setup.harness).map(String::as_str);
    let effort = request.efforts.get(&setup.harness);
    let share = cap.map(usd_text);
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
            budget_usd: share.as_deref().or(request.budget_usd.as_deref()),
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
    (record, run.transcript, run.judge_spent)
}

const fn caps_dollars(setup: &HarnessSetup) -> bool {
    !setup.spec.budget_args.is_empty()
}

const fn is_refusal(outcome: &TrialOutcome) -> bool {
    matches!(
        outcome,
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::UnknownModel { .. }
        }
    )
}

fn stops_here(report: &EvalRunReport) -> bool {
    report.cancelled || report.out_of_dollars || report.model_refusal().is_some()
}
