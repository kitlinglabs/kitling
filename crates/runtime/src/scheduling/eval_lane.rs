//! The eval lane: at most one eval run per Library, and a queue of
//! the runs waiting for it.
//!
//! A run takes minutes and spawns harness processes, so it never runs on the coordinator's
//! interactive, write or maintenance lanes: it runs on a thread of its own
//! (`crate::evals::start`), its trials on threads of their own (every harness side by side, each
//! with Set up evals' trials at once), and only its storage reads and writes go through Library
//! commands. This lane is its admission: a run either is refused while another goes
//! ([`EvalLane::admit`], an agent's run), or waits its turn in a first-in, first-out queue
//! ([`EvalLane::enqueue`], the person's runs and automatic runs). A run that ends hands the lane
//! to the first queued run, so nothing can take it in between. The run's cancel flag lives here so
//! `CancelEvalRun` and the Library's teardown can reach it (cancelling a queued run takes it out
//! of the queue), and closing the scheduler cancels the run in flight and every queued one.
//! Hosts that show runs they did not start (the app showing an agent's) read
//! [`EvalLane::current`] and wake on [`EvalLane::watch`]; a paused run says why there.
//!
//! One admission can record more than one run: a before-update check that lets its update apply
//! records the update's own cases next, under a new id, on the same admission
//! ([`EvalAdmission::recording`]). [`EvalLane::recording`] lists every id the run going records,
//! so a reader never takes one of them for a run a quit left behind.

use domain::eval_run::EvalRunId;
use domain::eval_suite::CaseId;
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use engine::eval_run::RunPause;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RunLabel {
    pub started_by: Option<String>,
    pub skill: String,
    pub resource_id: Option<ResourceId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunningRun {
    pub run_id: EvalRunId,
    pub label: RunLabel,
    /// The trials started and planned so far, one count across the whole run (it never
    /// restarts at 1 for a later pass); `None` before the first.
    pub trial: Option<(usize, usize)>,
    pub at: Option<(HarnessId, CaseId)>,
    pub paused: Option<RunPause>,
}

impl RunningRun {
    const fn new(run_id: EvalRunId, label: RunLabel) -> Self {
        Self {
            run_id,
            label,
            trial: None,
            at: None,
            paused: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum EvalLaneRefusal {
    #[error("another eval run is going for this Library")]
    Busy { running: Box<RunningRun> },
    #[error("the Library closed")]
    Closed,
    #[error("the run was taken out of the queue before it started")]
    Withdrawn,
}

#[derive(Default)]
struct Slot {
    running: Option<(RunningRun, Arc<AtomicBool>)>,
    recording: Vec<EvalRunId>,
    queue: VecDeque<(RunningRun, Arc<AtomicBool>)>,
    closed: bool,
    watchers: Vec<async_channel::Sender<()>>,
}

impl Slot {
    fn wake(&mut self) {
        self.watchers.retain(|watcher| {
            !matches!(
                watcher.try_send(()),
                Err(async_channel::TrySendError::Closed(()))
            )
        });
    }

    fn hand_on(&mut self) {
        if self.running.is_none() {
            self.recording.clear();
            self.running = self.queue.pop_front();
        }
    }
}

#[derive(Default)]
struct Shared {
    slot: Mutex<Slot>,
    turn: Condvar,
}

#[derive(Clone, Default)]
pub struct EvalLane {
    shared: Arc<Shared>,
}

impl EvalLane {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.shared
            .slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn admit(
        &self,
        run_id: EvalRunId,
        label: RunLabel,
    ) -> Result<EvalAdmission, EvalLaneRefusal> {
        let mut slot = self.lock();
        if slot.closed {
            return Err(EvalLaneRefusal::Closed);
        }
        if let Some((running, _)) = slot.running.as_ref().or_else(|| slot.queue.front()) {
            return Err(EvalLaneRefusal::Busy {
                running: Box::new(running.clone()),
            });
        }
        let cancel = Arc::new(AtomicBool::new(false));
        slot.running = Some((RunningRun::new(run_id.clone(), label), Arc::clone(&cancel)));
        slot.wake();
        drop(slot);
        Ok(EvalAdmission {
            lane: self.clone(),
            run_id,
            cancel,
        })
    }

    /// Queues `run_id`, labelled `label`, behind the run going and every run queued before it;
    /// it takes the lane at once when nothing goes or waits. Wait for its turn with
    /// [`QueuedRun::wait`].
    pub fn enqueue(
        &self,
        run_id: EvalRunId,
        label: RunLabel,
    ) -> Result<QueuedRun, EvalLaneRefusal> {
        let mut slot = self.lock();
        if slot.closed {
            return Err(EvalLaneRefusal::Closed);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        slot.queue
            .push_back((RunningRun::new(run_id.clone(), label), Arc::clone(&cancel)));
        slot.hand_on();
        slot.wake();
        drop(slot);
        self.shared.turn.notify_all();
        Ok(QueuedRun {
            lane: self.clone(),
            run_id,
            cancel,
        })
    }

    #[must_use]
    pub fn cancel(&self, run_id: &EvalRunId) -> bool {
        let mut slot = self.lock();
        if let Some((_, cancel)) = slot
            .running
            .as_ref()
            .filter(|(running, _)| &running.run_id == run_id)
        {
            cancel.store(true, Ordering::Relaxed);
            return true;
        }
        let Some(index) = slot
            .queue
            .iter()
            .position(|(queued, _)| &queued.run_id == run_id)
        else {
            return false;
        };
        if let Some((_, cancel)) = slot.queue.remove(index) {
            cancel.store(true, Ordering::Relaxed);
        }
        slot.wake();
        drop(slot);
        self.shared.turn.notify_all();
        true
    }

    #[must_use]
    pub fn running(&self) -> Option<EvalRunId> {
        self.lock()
            .running
            .as_ref()
            .map(|(running, _)| running.run_id.clone())
    }

    #[must_use]
    pub fn recording(&self) -> Vec<EvalRunId> {
        let slot = self.lock();
        slot.running
            .iter()
            .map(|(running, _)| running.run_id.clone())
            .chain(slot.recording.iter().cloned())
            .collect()
    }

    #[must_use]
    pub fn current(&self) -> Option<RunningRun> {
        self.lock()
            .running
            .as_ref()
            .map(|(running, _)| running.clone())
    }

    #[must_use]
    pub fn queued(&self) -> Vec<RunningRun> {
        self.lock()
            .queue
            .iter()
            .map(|(queued, _)| queued.clone())
            .collect()
    }

    #[must_use]
    pub fn watch(&self) -> async_channel::Receiver<()> {
        let (sender, receiver) = async_channel::bounded(1);
        self.lock().watchers.push(sender);
        receiver
    }

    pub(crate) fn close(&self) {
        let mut slot = self.lock();
        slot.closed = true;
        slot.watchers.clear();
        if let Some((_, cancel)) = &slot.running {
            cancel.store(true, Ordering::Relaxed);
        }
        for (_, cancel) in slot.queue.drain(..) {
            cancel.store(true, Ordering::Relaxed);
        }
        drop(slot);
        self.shared.turn.notify_all();
    }
}

pub struct QueuedRun {
    lane: EvalLane,
    run_id: EvalRunId,
    cancel: Arc<AtomicBool>,
}

impl QueuedRun {
    #[must_use]
    pub const fn run_id(&self) -> &EvalRunId {
        &self.run_id
    }

    pub fn wait(self) -> Result<EvalAdmission, EvalLaneRefusal> {
        let mut slot = self.lane.lock();
        loop {
            if slot
                .running
                .as_ref()
                .is_some_and(|(running, _)| running.run_id == self.run_id)
            {
                drop(slot);
                return Ok(EvalAdmission {
                    lane: self.lane.clone(),
                    run_id: self.run_id,
                    cancel: self.cancel,
                });
            }
            if slot.closed {
                return Err(EvalLaneRefusal::Closed);
            }
            if self.cancel.load(Ordering::Relaxed)
                || !slot
                    .queue
                    .iter()
                    .any(|(queued, _)| queued.run_id == self.run_id)
            {
                return Err(EvalLaneRefusal::Withdrawn);
            }
            slot = self
                .lane
                .shared
                .turn
                .wait(slot)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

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

    #[must_use]
    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }

    fn change(&self, change: impl FnOnce(&mut RunningRun)) {
        let mut slot = self.lane.lock();
        if let Some((running, _)) = slot.running.as_mut()
            && running.run_id == self.run_id
        {
            change(running);
            slot.wake();
        }
    }

    pub fn reached(&self, (number, total): (usize, usize), harness: HarnessId, case_id: &CaseId) {
        self.change(|running| {
            running.trial = Some((number, total));
            running.at = Some((harness, case_id.clone()));
        });
    }

    pub fn paused(&self, pause: Option<RunPause>) {
        self.change(|running| running.paused = pause);
    }

    /// Says this admission records `run_id` too (the update's own cases after its check), so
    /// [`EvalLane::recording`] lists it while the admission holds the lane. Cancel still reaches
    /// it through the admission's own id.
    pub fn recording(&self, run_id: &EvalRunId) {
        let mut slot = self.lane.lock();
        if slot
            .running
            .as_ref()
            .is_some_and(|(running, _)| running.run_id == self.run_id)
            && &self.run_id != run_id
            && !slot.recording.contains(run_id)
        {
            slot.recording.push(run_id.clone());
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
            slot.recording.clear();
            slot.hand_on();
            slot.wake();
            drop(slot);
            self.lane.shared.turn.notify_all();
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
                    trial,
                    at,
                    ..RunningRun::new(id("first"), label(Some("agent:codex")))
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

    #[test]
    fn a_watcher_wakes_when_a_run_starts_moves_on_and_ends() {
        let lane = EvalLane::default();
        let watch = lane.watch();
        assert_eq!(watch.try_recv(), Err(async_channel::TryRecvError::Empty));
        let run = lane
            .admit(id("run"), label(Some("agent:claude-code")))
            .unwrap_or_else(|error| panic!("{error}"));
        run.reached((1, 4), HarnessId::ClaudeCode, &case());
        // Two changes, one wake held.
        assert_eq!(watch.try_recv(), Ok(()));
        assert_eq!(watch.try_recv(), Err(async_channel::TryRecvError::Empty));
        let current = lane.current().unwrap_or_else(|| panic!("a run goes"));
        assert_eq!(current.trial, Some((1, 4)));
        assert_eq!(current.at, Some((HarnessId::ClaudeCode, case())));
        assert_eq!(
            current.label.started_by.as_deref(),
            Some("agent:claude-code")
        );
        let pause = RunPause::UsageLimit {
            harness: HarnessId::ClaudeCode,
            resumes_at_ms: 1_800_000_000_000,
        };
        run.paused(Some(pause.clone()));
        assert!(watch.try_recv().is_ok());
        assert_eq!(lane.current().and_then(|run| run.paused), Some(pause));
        run.paused(None);
        assert_eq!(lane.current().and_then(|run| run.paused), None);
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

    #[test]
    fn an_admission_lists_every_run_it_records_until_it_ends() {
        let lane = EvalLane::default();
        assert!(lane.recording().is_empty());
        let check = lane
            .admit(id("check"), label(None))
            .unwrap_or_else(|error| panic!("{error}"));
        check.recording(&id("check"));
        check.recording(&id("own-cases"));
        check.recording(&id("own-cases"));
        assert_eq!(lane.recording(), [id("check"), id("own-cases")]);
        assert_eq!(
            lane.running(),
            Some(id("check")),
            "cancel still names the check"
        );
        let next = lane
            .enqueue(id("next"), label(None))
            .unwrap_or_else(|error| panic!("{error}"));
        drop(check);
        assert_eq!(lane.recording(), [id("next")]);
        drop(next);
    }

    /// Queued runs take the lane in the order they queued, each as the one before ends; an
    /// agent's run asking meanwhile is refused rather than jumping the queue.
    #[test]
    fn queued_runs_start_in_order_and_nothing_jumps_the_queue() {
        let lane = EvalLane::default();
        let first = lane
            .enqueue(id("first"), label(None))
            .and_then(QueuedRun::wait)
            .unwrap_or_else(|error| panic!("{error}"));
        let second = lane
            .enqueue(id("second"), label(None))
            .unwrap_or_else(|error| panic!("{error}"));
        let third = lane
            .enqueue(id("third"), label(None))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            lane.queued()
                .iter()
                .map(|queued| queued.run_id.as_str().to_owned())
                .collect::<Vec<_>>(),
            ["second", "third"]
        );
        let (started, order) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for queued in [third, second] {
                let started = started.clone();
                scope.spawn(move || {
                    let admission = queued.wait().unwrap_or_else(|error| panic!("{error}"));
                    let _ = started.send(admission.run_id().as_str().to_owned());
                });
            }
            drop(started);
            assert!(matches!(
                lane.admit(id("agent"), label(Some("agent:codex"))),
                Err(EvalLaneRefusal::Busy { .. })
            ));
            drop(first);
        });
        assert_eq!(order.iter().collect::<Vec<_>>(), ["second", "third"]);
        assert_eq!(lane.running(), None);
    }

    #[test]
    fn cancelling_a_queued_run_takes_it_out_and_close_ends_every_wait() {
        let lane = EvalLane::default();
        let going = lane
            .admit(id("going"), label(None))
            .unwrap_or_else(|error| panic!("{error}"));
        let queued = lane
            .enqueue(id("queued"), label(None))
            .unwrap_or_else(|error| panic!("{error}"));
        let behind = lane
            .enqueue(id("behind"), label(None))
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(lane.cancel(&id("queued")));
        assert_eq!(queued.wait().err(), Some(EvalLaneRefusal::Withdrawn));
        assert_eq!(lane.queued().len(), 1);
        drop(going);
        assert_eq!(lane.running(), Some(id("behind")));
        let behind = behind.wait().unwrap_or_else(|error| panic!("{error}"));

        let waiting = lane
            .enqueue(id("waiting"), label(None))
            .unwrap_or_else(|error| panic!("{error}"));
        lane.close();
        assert!(behind.cancel_flag().load(Ordering::Relaxed));
        assert_eq!(waiting.wait().err(), Some(EvalLaneRefusal::Closed));
    }
}
