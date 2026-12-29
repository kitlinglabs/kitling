//! The eval runs agents started in this host.
//!
//! An agent starts a run over MCP and then asks how far it is, often from a new `kitling mcp`
//! process: an MCP client may restart its server between calls. So the run lives here, in the
//! host serving the Library (the Kitling app), never in the process that asked for it. Each run
//! keeps who started it, the skill, and what its events said so far; a thread per run reads its
//! progress channel ([`crate::evals::run::EvalRunHandle::events`]) into that state and wakes every
//! waiter, so `eval_status` can long-poll without polling.
//!
//! Finished runs stay listed (the newest [`MAX_KEPT_RUNS`]) so a late `eval_status` still
//! answers; older ones are read back from the Library's records instead.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use domain::eval_run::EvalRunId;
use domain::harness::HarnessId;
use domain::identifiers::RevisionId;
use engine::operation::Actor;

use crate::evals::run::{
    EvalRunEvent, EvalRunFailure, EvalRunFinished, EvalRunHandle, FinishedTrial,
};
use crate::ipc::{CLIENT_GONE_POLL, ClientGone};

pub const MAX_KEPT_RUNS: usize = 64;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RunProgress {
    pub trials_started: u64,
    pub last: Option<(usize, usize, HarnessId)>,
    pub finished: Option<Result<EvalRunFinished, EvalRunFailure>>,
    pub updated_at_ms: i64,
}

pub struct AgentRun {
    pub run_id: EvalRunId,
    pub skill: String,
    pub actor: Actor,
    pub versions: (RevisionId, Option<RevisionId>),
    pub started_at_ms: i64,
    progress: Mutex<RunProgress>,
    moved: Condvar,
}

impl AgentRun {
    fn lock(&self) -> MutexGuard<'_, RunProgress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn progress(&self) -> RunProgress {
        self.lock().clone()
    }

    /// Waits until the run ends, starts a trial past `after`, `timeout` passes, or the client
    /// is `gone`.
    #[must_use]
    pub fn wait(&self, timeout: Duration, after: Option<u64>, gone: ClientGone<'_>) -> RunProgress {
        let still = |progress: &mut RunProgress| {
            progress.finished.is_none()
                && after.is_none_or(|after| progress.trials_started <= after)
        };
        let deadline = Instant::now() + timeout;
        let mut progress = self.lock();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let (guard, waited) = self
                .moved
                .wait_timeout_while(progress, left.min(CLIENT_GONE_POLL), still)
                .unwrap_or_else(PoisonError::into_inner);
            progress = guard;
            if !waited.timed_out() || left <= CLIENT_GONE_POLL || gone() {
                return progress.clone();
            }
        }
    }

    fn apply(&self, event: &EvalRunEvent) {
        let mut progress = self.lock();
        match event {
            EvalRunEvent::TrialStarted {
                number,
                total,
                harness,
                ..
            } => {
                progress.trials_started += 1;
                progress.last = Some((*number, *total, *harness));
            }
            EvalRunEvent::Finished(finished) => progress.finished = Some(finished.clone()),
            // An agent follows trials as they start; a stored trial, a planned pass or a pause
            // changes nothing it reads (the lane says why a run waits).
            EvalRunEvent::TrialFinished(_)
            | EvalRunEvent::Begun { .. }
            | EvalRunEvent::Planned(_)
            | EvalRunEvent::Paused { .. }
            | EvalRunEvent::Resumed { .. } => return,
        }
        progress.updated_at_ms = crate::now_ms().max(progress.updated_at_ms);
        drop(progress);
        self.moved.notify_all();
    }
}

type Kept = BTreeMap<EvalRunId, (u64, Arc<AgentRun>)>;

#[derive(Clone, Default)]
pub struct AgentRuns {
    runs: Arc<Mutex<Kept>>,
    next: Arc<AtomicU64>,
}

impl AgentRuns {
    fn runs(&self) -> MutexGuard<'_, Kept> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps `handle`'s run as `actor`'s run of `skill` and follows its events on a thread of
    /// its own. `on_trial` runs on that thread as each trial ends, before anyone waiting sees
    /// the next one start or the run finish, so what it records (the run's spend) is there by
    /// then.
    pub fn follow(
        &self,
        handle: EvalRunHandle,
        skill: String,
        actor: Actor,
        versions: (RevisionId, Option<RevisionId>),
        mut on_trial: impl FnMut(&FinishedTrial) + Send + 'static,
    ) -> std::io::Result<Arc<AgentRun>> {
        let started_at_ms = crate::now_ms();
        let run = Arc::new(AgentRun {
            run_id: handle.run_id.clone(),
            skill,
            actor,
            versions,
            started_at_ms,
            progress: Mutex::new(RunProgress {
                updated_at_ms: started_at_ms,
                ..RunProgress::default()
            }),
            moved: Condvar::new(),
        });
        let followed = Arc::clone(&run);
        std::thread::Builder::new()
            .name("kitling-agent-eval-run".to_owned())
            .spawn(move || {
                while let Ok(event) = handle.events.recv_blocking() {
                    if let EvalRunEvent::TrialFinished(trial) = &event {
                        on_trial(trial);
                    }
                    followed.apply(&event);
                }
                // A run whose thread ended without its last event still ends for its waiters.
                if followed.lock().finished.is_none() {
                    followed.apply(&EvalRunEvent::Finished(Err(EvalRunFailure::stopped(
                        "the run stopped without saying how it ended",
                    ))));
                }
            })?;
        let mut runs = self.runs();
        let order = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        runs.insert(run.run_id.clone(), (order, Arc::clone(&run)));
        while runs.len() > MAX_KEPT_RUNS {
            // Each run's own lock is taken only while the registry's is held, never the other
            // way round, so this cannot deadlock with a run's thread.
            let oldest = runs
                .iter()
                .filter(|(_, (_, run))| run.lock().finished.is_some())
                .min_by_key(|(_, (order, _))| *order)
                .map(|(run_id, _)| run_id.clone());
            let Some(oldest) = oldest else { break };
            runs.remove(&oldest);
        }
        drop(runs);
        Ok(run)
    }

    #[must_use]
    pub fn get(&self, run_id: &EvalRunId) -> Option<Arc<AgentRun>> {
        self.runs().get(run_id).map(|(_, run)| Arc::clone(run))
    }
}
