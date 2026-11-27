//! The eval lane (docs/evals-plan.md, Runtime): at most one eval run per Library.
//!
//! A run takes minutes and spawns harness processes, so it never runs on the coordinator's
//! interactive, write or maintenance lanes: it runs on a thread of its own
//! (`crate::evals::start`) and only its storage reads and its one record go through Library
//! commands. This lane is its admission: a second run is refused while one goes, the run's
//! cancel flag lives here so `CancelEvalRun` and the Library's teardown can reach it, and
//! closing the scheduler cancels the run in flight. Hosts that show runs they did not start (the
//! app showing an agent's) read [`EvalLane::current`] and wake on [`EvalLane::watch`].

use domain::eval_run::EvalRunId;
use domain::eval_suite::CaseId;
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Trials one Library runs at a time. Every trial shares the person's one harness login and
/// rate limit, which is also why `claude plugin eval` defaults to one.
pub const EVAL_CONCURRENCY: usize = 1;

/// Who started a run and what it runs, so a refused caller can be told whose run holds the
/// lane (docs/mcp-agent-ux-plan.md, 5.2).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RunLabel {
    /// `agent:<name>` for an agent's run; `None` for the user's.
    pub started_by: Option<String>,
    /// The skill's slug.
    pub skill: String,
    /// The skill's Resource, when the run tests one.
    pub resource_id: Option<ResourceId>,
}

/// The run going now: its id, label, and the trial it has reached.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunningRun {
    pub run_id: EvalRunId,
    pub label: RunLabel,
    /// The trial started last and its pass's total; `None` before the first.
    pub trial: Option<(usize, usize)>,
    /// The harness and case of the trial started last; `None` before the first.
    pub at: Option<(HarnessId, CaseId)>,
}

/// Why the lane didn't admit a run.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum EvalLaneRefusal {
    /// Another run of this Library is going.
    #[error("another eval run is going for this Library")]
    Busy { running: Box<RunningRun> },
    /// The Library is closing.
    #[error("the Library closed")]
    Closed,
}

#[derive(Default)]
struct Slot {
    running: Option<(RunningRun, Arc<AtomicBool>)>,
    closed: bool,
    /// Woken whenever the run going starts, moves on, or ends.
    watchers: Vec<async_channel::Sender<()>>,
}

impl Slot {
    /// Wakes every watcher; a watcher that is gone is forgotten. A full channel already holds
    /// a wake, so a slow watcher reads the latest state once.
    fn wake(&mut self) {
        self.watchers.retain(|watcher| {
            !matches!(
                watcher.try_send(()),
                Err(async_channel::TrySendError::Closed(()))
            )
        });
    }
}

/// One Library's eval admission. Clones share the slot.
#[derive(Clone, Default)]
pub struct EvalLane {
    slot: Arc<Mutex<Slot>>,
}

impl EvalLane {
    /// The slot only holds an id and a flag, so a panic while holding it leaves it coherent.
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Admits `run_id`, labelled `label`, when no other run goes. The returned admission holds
    /// the slot until it drops.
    ///
    /// # Errors
    ///
    /// Returns [`EvalLaneRefusal::Busy`] with the run that holds the lane while another run
    /// goes, or [`EvalLaneRefusal::Closed`] once the Library closed.
    pub fn admit(
        &self,
        run_id: EvalRunId,
        label: RunLabel,
    ) -> Result<EvalAdmission, EvalLaneRefusal> {
        let mut slot = self.lock();
        if slot.closed {
            return Err(EvalLaneRefusal::Closed);
        }
        if let Some((running, _)) = &slot.running {
            return Err(EvalLaneRefusal::Busy {
                running: Box::new(running.clone()),
            });
        }
        let cancel = Arc::new(AtomicBool::new(false));
        slot.running = Some((
            RunningRun {
                run_id: run_id.clone(),
                label,
                trial: None,
                at: None,
            },
            Arc::clone(&cancel),
        ));
        slot.wake();
        drop(slot);
        Ok(EvalAdmission {
            lane: self.clone(),
            run_id,
            cancel,
        })
    }

    /// Asks `run_id` to stop; it ends after killing its current trial. `false` when that run
    /// isn't the one going.
    #[must_use]
    pub fn cancel(&self, run_id: &EvalRunId) -> bool {
        let slot = self.lock();
        match &slot.running {
            Some((running, cancel)) if &running.run_id == run_id => {
                cancel.store(true, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }

    /// The run going now, if any.
    #[must_use]
    pub fn running(&self) -> Option<EvalRunId> {
        self.lock()
            .running
            .as_ref()
            .map(|(running, _)| running.run_id.clone())
    }

    /// The run going now with its label and progress, if any.
    #[must_use]
    pub fn current(&self) -> Option<RunningRun> {
        self.lock()
            .running
            .as_ref()
            .map(|(running, _)| running.clone())
    }

    /// Wakes (holding at most one wake) whenever a run starts, reaches a trial, or ends; read
    /// [`Self::current`] then. Closes when the lane is dropped.
    #[must_use]
    pub fn watch(&self) -> async_channel::Receiver<()> {
        let (sender, receiver) = async_channel::bounded(1);
        self.lock().watchers.push(sender);
        receiver
    }

    /// Refuses every later run, cancels the one going, and closes every watch.
    pub(crate) fn close(&self) {
        let mut slot = self.lock();
        slot.closed = true;
        slot.watchers.clear();
        if let Some((_, cancel)) = &slot.running {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// A run the lane admitted; dropping it frees the lane.
pub struct EvalAdmission {
    lane: EvalLane,
    run_id: EvalRunId,
    cancel: Arc<AtomicBool>,
}

impl EvalAdmission {
    #[must_use]
    pub const fn run_id(&self) -> &EvalRunId {
        &self.run_id
    }

    /// Set once the run is asked to stop.
    #[must_use]
    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }

    /// Records that trial `number` of `total` started, of `case_id` in `harness`, for a refused
    /// caller and the lane's watchers to read.
    pub fn reached(&self, (number, total): (usize, usize), harness: HarnessId, case_id: &CaseId) {
        let mut slot = self.lane.lock();
        if let Some((running, _)) = slot.running.as_mut()
            && running.run_id == self.run_id
        {
            running.trial = Some((number, total));
            running.at = Some((harness, case_id.clone()));
            slot.wake();
        }
    }
}

impl Drop for EvalAdmission {
    fn drop(&mut self) {
        let mut slot = self.lane.lock();
        if slot
            .running
            .as_ref()
            .is_some_and(|(running, _)| running.run_id == self.run_id)
        {
            slot.running = None;
            slot.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: &str) -> EvalRunId {
        EvalRunId::try_new(value).unwrap_or_else(|error| panic!("{error:?}"))
    }

    fn label(started_by: Option<&str>) -> RunLabel {
        RunLabel {
            started_by: started_by.map(str::to_owned),
            skill: "haiku-writer".to_owned(),
            resource_id: None,
        }
    }

    fn case() -> CaseId {
        CaseId::try_new("writes-a-haiku").unwrap_or_else(|error| panic!("{error:?}"))
    }

    #[test]
    fn one_run_at_a_time_and_a_refusal_names_whose_run_holds_the_lane_and_how_far() {
        let lane = EvalLane::default();
        let first = lane
            .admit(id("first"), label(Some("agent:codex")))
            .unwrap_or_else(|error| panic!("{error}"));
        let busy = |trial, at| {
            Some(EvalLaneRefusal::Busy {
                running: Box::new(RunningRun {
                    run_id: id("first"),
                    label: label(Some("agent:codex")),
                    trial,
                    at,
                }),
            })
        };
        assert_eq!(
            lane.admit(id("second"), label(None)).err(),
            busy(None, None)
        );
        first.reached((3, 12), HarnessId::Codex, &case());
        assert_eq!(
            lane.admit(id("second"), label(None)).err(),
            busy(Some((3, 12)), Some((HarnessId::Codex, case())))
        );
        drop(first);
        assert_eq!(lane.running(), None);
        assert!(lane.admit(id("second"), label(None)).is_ok());
    }

    /// A watcher wakes once per change it has not read yet, and reads the run's progress.
    #[test]
    fn a_watcher_wakes_when_a_run_starts_moves_on_and_ends() {
        let lane = EvalLane::default();
        let watch = lane.watch();
        assert!(watch.try_recv().is_err());
        let run = lane
            .admit(id("run"), label(Some("agent:claude-code")))
            .unwrap_or_else(|error| panic!("{error}"));
        run.reached((1, 4), HarnessId::ClaudeCode, &case());
        // Two changes, one wake held.
        assert!(watch.try_recv().is_ok());
        assert!(watch.try_recv().is_err());
        let current = lane.current().unwrap_or_else(|| panic!("a run goes"));
        assert_eq!(current.trial, Some((1, 4)));
        assert_eq!(current.at, Some((HarnessId::ClaudeCode, case())));
        assert_eq!(
            current.label.started_by.as_deref(),
            Some("agent:claude-code")
        );
        drop(run);
        assert!(watch.try_recv().is_ok());
        assert_eq!(lane.current(), None);
    }

    #[test]
    fn cancel_reaches_only_the_run_going_and_close_cancels_it() {
        let lane = EvalLane::default();
        let run = lane
            .admit(id("run"), label(None))
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(!lane.cancel(&id("other")));
        assert!(!run.cancel_flag().load(Ordering::Relaxed));
        assert!(lane.cancel(&id("run")));
        assert!(run.cancel_flag().load(Ordering::Relaxed));

        let closing = EvalLane::default();
        let run = closing
            .admit(id("run"), label(None))
            .unwrap_or_else(|error| panic!("{error}"));
        closing.close();
        assert!(run.cancel_flag().load(Ordering::Relaxed));
        drop(run);
        assert_eq!(
            closing.admit(id("later"), label(None)).err(),
            Some(EvalLaneRefusal::Closed)
        );
    }
}
