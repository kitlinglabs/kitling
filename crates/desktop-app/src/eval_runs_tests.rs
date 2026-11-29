//! `EvalRuns` against a fake Library: the test plays the run's thread through its channels.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use async_channel::{Receiver, Sender};
use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::eval_checks::{CheckResult, EvalRunStart, RunSubject};
use engine::eval_estimate::CaseShape;
use engine::eval_overview::{EvalOverview, RunTook, build_overview};
use engine::eval_records::{CheckSwitch, EvalChecks, EvalSkill, EvalVersion};
use engine::mutations::LibraryMutation;
use gpui::{App, AppContext as _, Entity, Task, TestAppContext};
use runtime::evals::{EvalRunEvent, EvalRunFailure, EvalRunFinished};
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use runtime::preferences::eval_setup::{EvalModel, EvalSetup};
use runtime::scheduling::eval_lane::{RunLabel, RunningRun};

use super::{EvalLibrary, EvalRuns, EvalRunsEvent};
use crate::preference_writer::set_eval_setup_with;
use crate::supervisor::SupervisorRequestError;
use crate::supervisor::evals::StartedEvalRun;

/// What a played run took: 9 minutes and 130k tokens.
const TOOK: RunTook = RunTook {
    duration_ms: 540_000,
    tokens: 130_000,
};

/// The test's ends of one started run.
struct RunEnds {
    events: Sender<EvalRunEvent>,
    _done: Sender<()>,
}

#[derive(Default)]
struct FakeLibrary {
    overview: RefCell<Option<EvalOverview>>,
    started: RefCell<Vec<EvalRunStart>>,
    /// What each start answers, in order.
    runs: RefCell<VecDeque<StartedEvalRun>>,
    cancelled: RefCell<Vec<EvalRunId>>,
    submitted: RefCell<Vec<LibraryMutation>>,
    /// What the Library answers a submitted follow-up; none closes the answer at once.
    follow_up_answer: RefCell<Option<LibraryMutationUpdate>>,
    changes: RefCell<Option<Receiver<()>>>,
    /// The run holding the eval lane, as the lane reports it.
    running: RefCell<Option<RunningRun>>,
    lane: RefCell<Option<Receiver<()>>>,
    /// The setup each start ran on.
    setups: RefCell<Vec<EvalSetup>>,
}

impl EvalLibrary for Rc<FakeLibrary> {
    fn read_overview(&self, _: &App) -> Task<Result<EvalOverview, SupervisorRequestError>> {
        Task::ready(
            self.overview
                .borrow()
                .clone()
                .ok_or_else(|| SupervisorRequestError::Failed("no overview".to_owned())),
        )
    }

    fn start_run(
        &self,
        start: EvalRunStart,
        setup: EvalSetup,
        _: &App,
    ) -> Task<Result<StartedEvalRun, EvalRunFailure>> {
        self.started.borrow_mut().push(start);
        self.setups.borrow_mut().push(setup);
        Task::ready(
            self.runs
                .borrow_mut()
                .pop_front()
                .ok_or_else(|| EvalRunFailure::stopped("no run")),
        )
    }

    fn cancel_run(&self, run_id: &EvalRunId) -> bool {
        self.cancelled.borrow_mut().push(run_id.clone());
        true
    }

    fn submit(&self, mutation: LibraryMutation) -> Option<Receiver<LibraryMutationUpdate>> {
        self.submitted.borrow_mut().push(mutation);
        // Answered at once: the sender drops here.
        let (answer, answered) = async_channel::bounded(1);
        if let Some(update) = self.follow_up_answer.borrow_mut().take() {
            let _ = answer.try_send(update);
        }
        Some(answered)
    }

    fn watch_changes(&self) -> Option<Receiver<()>> {
        self.changes.borrow_mut().take()
    }

    fn running_run(&self) -> Option<RunningRun> {
        self.running.borrow().clone()
    }

    fn watch_lane(&self) -> Option<Receiver<()>> {
        self.lane.borrow_mut().take()
    }
}

impl FakeLibrary {
    /// Queues a run for the next start and returns the test's ends of it.
    fn queue_run(&self, run_id: &str) -> RunEnds {
        let (events, receiver) = async_channel::unbounded();
        let (done, done_receiver) = async_channel::bounded(1);
        self.runs.borrow_mut().push_back(StartedEvalRun {
            run_id: run_id_of(run_id),
            skipped: Vec::new(),
            events: receiver,
            done: done_receiver,
        });
        RunEnds {
            events,
            _done: done,
        }
    }
}

fn run_id_of(value: &str) -> EvalRunId {
    EvalRunId::try_new(value).unwrap_or_else(|error| panic!("{error:?}"))
}

fn resource() -> ResourceId {
    ResourceId::try_new("haiku").unwrap_or_else(|error| panic!("{error}"))
}

fn revision(letter: char) -> RevisionId {
    RevisionId::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
        .unwrap_or_else(|error| panic!("{error:?}"))
}

/// One skill in two versions with one test, nothing run yet, and `checks`.
fn overview(checks: EvalChecks) -> EvalOverview {
    let skill = EvalSkill {
        resource_id: resource(),
        name: "haiku".to_owned(),
        has_suite: true,
        ran: false,
        checks,
        update_waiting: None,
        from_source: false,
        versions: vec![
            EvalVersion {
                revision_id: revision('b'),
                number: 2,
            },
            EvalVersion {
                revision_id: revision('a'),
                number: 1,
            },
        ],
    };
    let mut overview = build_overview(
        &[skill],
        &engine::eval_records::LatestEvalResults::default(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &engine::eval_reuse::RunContext::default(),
    );
    for card in &mut overview.skills {
        card.cases = vec![CaseShape {
            id: domain::eval_suite::CaseId::try_new("asks")
                .unwrap_or_else(|error| panic!("{error:?}")),
            kind: domain::eval_suite::TrialKind::Task,
            judge_calls: 0,
        }];
    }
    overview
}

/// Evals set up in Claude Code on sonnet.
fn setup() -> EvalSetup {
    EvalSetup::new(
        BTreeMap::from([(
            HarnessId::ClaudeCode,
            EvalModel::new("sonnet").unwrap_or_else(|error| panic!("{error}")),
        )]),
        EvalModel::default_drafting(),
    )
    .unwrap_or_else(|error| panic!("{error}"))
}

fn update_check() -> EvalRunStart {
    EvalRunStart {
        resource_id: resource(),
        head: revision('b'),
        baseline: None,
        harnesses: vec![HarnessId::ClaudeCode],
        uplift: false,
        depth: engine::eval_run::RunDepth::Trials(std::num::NonZeroU32::MIN.saturating_add(2)),
        trigger: EvalTrigger::BeforeUpdate,
        cases: Vec::new(),
        subject: RunSubject::IncomingUpdate,
        cells: engine::eval_run::RunCells::All,
        models: domain::eval_suite::ModelPins::default(),
        stored: engine::eval_checks::StoredResults::Reuse,
    }
}

/// The runs of `library`, with evals set up ([`setup`]).
fn eval_runs(
    library: &Rc<FakeLibrary>,
    cx: &mut TestAppContext,
) -> (Entity<EvalRuns>, Rc<RefCell<Vec<EvalRunsEvent>>>) {
    cx.update(|cx| drop(set_eval_setup_with(setup(), cx, |_| Ok(()))));
    unset_eval_runs(library, cx)
}

/// The runs of `library`, before evals are set up.
fn unset_eval_runs(
    library: &Rc<FakeLibrary>,
    cx: &mut TestAppContext,
) -> (Entity<EvalRuns>, Rc<RefCell<Vec<EvalRunsEvent>>>) {
    let port: Rc<dyn EvalLibrary> = Rc::new(Rc::clone(library));
    let runs = cx.new(|cx| EvalRuns::new(port, cx));
    let events = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&events);
    cx.update(|cx| {
        cx.subscribe(&runs, move |_, event, _| {
            seen.borrow_mut().push(event.clone());
        })
        .detach();
    });
    cx.run_until_parked();
    (runs, events)
}

/// Nothing runs before Set up evals is saved: no due check, no run; after it, the check
/// runs on the setup's harnesses and models.
#[gpui::test]
fn nothing_runs_until_evals_are_set_up(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    let (library_changed, watch) = async_channel::bounded(1);
    *library.changes.borrow_mut() = Some(watch);
    *library.overview.borrow_mut() = Some(overview(EvalChecks {
        on_save: CheckSwitch::On,
        ..EvalChecks::default()
    }));
    let _ends = library.queue_run("run-1");
    let (runs, _) = unset_eval_runs(&library, cx);
    assert!(
        library.started.borrow().is_empty(),
        "a due check waits for setup"
    );
    assert!(!runs.update(cx, |runs, cx| runs.start(update_check(), cx)));
    assert!(library.started.borrow().is_empty());
    assert_eq!(cx.update(|cx| EvalRuns::harnesses(cx)), []);

    cx.update(|cx| drop(set_eval_setup_with(setup(), cx, |_| Ok(()))));
    let _ = library_changed.try_send(());
    cx.run_until_parked();
    let started = library.started.borrow().clone();
    assert_eq!(
        started
            .iter()
            .map(|start| (start.trigger, start.harnesses.clone()))
            .collect::<Vec<_>>(),
        [(EvalTrigger::OnSave, vec![HarnessId::ClaudeCode])]
    );
    assert_eq!(*library.setups.borrow(), [setup()]);
}

#[gpui::test]
fn a_finished_before_update_check_submits_its_follow_up(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (runs, events) = eval_runs(&library, cx);
    let ends = library.queue_run("run-1");
    let started = runs.update(cx, |runs, cx| runs.start(update_check(), cx));
    assert!(started);
    cx.run_until_parked();
    assert!(
        !runs.update(cx, |runs, cx| runs.start(update_check(), cx)),
        "one run at a time"
    );

    let finished = EvalRunFinished {
        status: EvalRunStatus::Done,
        trials: 6,
        check: CheckResult::NoRegression,
        subject: RunSubject::IncomingUpdate,
        took: TOOK,
    };
    let _ = ends.events.try_send(EvalRunEvent::Finished(Ok(finished)));
    drop(ends);
    cx.run_until_parked();

    assert_eq!(
        *library.submitted.borrow(),
        [LibraryMutation::UseSourceVersion {
            resource_id: resource()
        }]
    );
    assert!(runs.read_with(cx, |runs, _| runs.current().is_none()));
    let events = events.borrow();
    assert!(
        events.contains(&EvalRunsEvent::Finished {
            resource_id: resource(),
            result: Ok(finished),
        }),
        "{events:?}"
    );
    assert!(
        events.contains(&EvalRunsEvent::FollowUpApplied),
        "{events:?}"
    );
}

#[gpui::test]
fn a_failed_follow_up_is_reported_not_applied(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let refused = LibraryMutationError::rejected("the update is gone");
    *library.follow_up_answer.borrow_mut() = Some(LibraryMutationUpdate::Error(refused.clone()));
    let (runs, events) = eval_runs(&library, cx);
    let ends = library.queue_run("run-1");
    assert!(runs.update(cx, |runs, cx| runs.start(update_check(), cx)));
    cx.run_until_parked();

    let finished = EvalRunFinished {
        status: EvalRunStatus::Done,
        trials: 6,
        check: CheckResult::NoRegression,
        subject: RunSubject::IncomingUpdate,
        took: TOOK,
    };
    let _ = ends.events.try_send(EvalRunEvent::Finished(Ok(finished)));
    drop(ends);
    cx.run_until_parked();

    let events = events.borrow();
    assert!(
        events.contains(&EvalRunsEvent::FollowUpFailed(refused)),
        "{events:?}"
    );
    assert!(
        !events.contains(&EvalRunsEvent::FollowUpApplied),
        "{events:?}"
    );
}

#[gpui::test]
fn a_due_check_starts_once_whatever_shows(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    let (library_changed, watch) = async_channel::bounded(1);
    *library.changes.borrow_mut() = Some(watch);
    *library.overview.borrow_mut() = Some(overview(EvalChecks {
        on_save: CheckSwitch::On,
        ..EvalChecks::default()
    }));
    let ends = library.queue_run("run-1");
    let (runs, _) = eval_runs(&library, cx);

    let started = library.started.borrow().clone();
    assert_eq!(
        started
            .iter()
            .map(|start| (start.trigger, start.baseline.clone()))
            .collect::<Vec<_>>(),
        [(EvalTrigger::OnSave, Some(revision('a')))],
        "the saved head is tested against the version before"
    );

    // The run ends; the Library changes again with the same head: the check doesn't rerun.
    let _ = ends
        .events
        .try_send(EvalRunEvent::Finished(Ok(EvalRunFinished {
            status: EvalRunStatus::Done,
            trials: 2,
            check: CheckResult::NoRegression,
            subject: RunSubject::Head,
            took: TOOK,
        })));
    drop(ends);
    cx.run_until_parked();
    let _ = library_changed.try_send(());
    cx.run_until_parked();
    assert_eq!(library.started.borrow().len(), 1);
    assert!(
        library.submitted.borrow().is_empty(),
        "an on-save check changes nothing"
    );
    assert!(runs.read_with(cx, |runs, _| runs.current().is_none()));
}

#[gpui::test]
fn stop_cancels_the_run_even_while_it_is_planned(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (runs, _) = eval_runs(&library, cx);
    let ends = library.queue_run("run-1");
    runs.update(cx, |runs, cx| {
        assert!(runs.start(update_check(), cx));
        // Stop before the plan answered.
        runs.stop(cx);
    });
    cx.run_until_parked();
    assert_eq!(*library.cancelled.borrow(), [run_id_of("run-1")]);
    assert!(runs.read_with(cx, |runs, _| runs.current().is_some_and(|run| run.stopping)));
    drop(ends);
    cx.run_until_parked();
    assert!(runs.read_with(cx, |runs, _| runs.current().is_none()));
}

/// An agent's run holding the lane: `trial` reached in Codex on `writes-a-haiku`.
fn agent_run(trial: Option<(usize, usize)>) -> RunningRun {
    RunningRun {
        run_id: run_id_of("agent-run"),
        label: RunLabel {
            started_by: Some("agent:claude-code".to_owned()),
            skill: "haiku".to_owned(),
            resource_id: Some(resource()),
        },
        trial,
        at: trial.map(|_| {
            (
                domain::harness::HarnessId::Codex,
                domain::eval_suite::CaseId::try_new("writes-a-haiku")
                    .unwrap_or_else(|error| panic!("{error:?}")),
            )
        }),
    }
}

/// An agent's run shows as the run in flight, follows its trials, stops on Stop, and when it
/// ends observers read its results; no run of the person's starts while it holds the lane.
#[gpui::test]
fn an_agents_run_shows_as_the_run_in_flight_and_stop_cancels_it(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (lane_moved, lane) = async_channel::bounded(1);
    *library.lane.borrow_mut() = Some(lane);
    *library.running.borrow_mut() = Some(agent_run(None));
    let (runs, events) = eval_runs(&library, cx);
    runs.read_with(cx, |runs, _| {
        let run = runs
            .current()
            .unwrap_or_else(|| panic!("the agent's run shows"));
        assert_eq!(run.started_by.as_deref(), Some("agent:claude-code"));
        assert_eq!(run.resource_id, resource());
        assert_eq!(run.progress, None);
    });

    *library.running.borrow_mut() = Some(agent_run(Some((2, 6))));
    let _ = lane_moved.try_send(());
    cx.run_until_parked();
    assert_eq!(
        runs.read_with(cx, |runs, _| runs.current().and_then(|run| run
            .progress
            .as_ref()
            .map(|progress| (progress.number, progress.total)))),
        Some((2, 6))
    );
    assert!(
        !runs.update(cx, |runs, cx| runs.start(update_check(), cx)),
        "the person's run waits for the lane"
    );

    runs.update(cx, EvalRuns::stop);
    assert_eq!(*library.cancelled.borrow(), [run_id_of("agent-run")]);
    assert!(runs.read_with(cx, |runs, _| runs.current().is_some_and(|run| run.stopping)));

    // A later trial keeps it stopping.
    *library.running.borrow_mut() = Some(agent_run(Some((3, 6))));
    let _ = lane_moved.try_send(());
    cx.run_until_parked();
    assert!(runs.read_with(cx, |runs, _| runs.current().is_some_and(|run| run.stopping)));

    *library.running.borrow_mut() = None;
    let _ = lane_moved.try_send(());
    cx.run_until_parked();
    assert!(runs.read_with(cx, |runs, _| runs.current().is_none()));
    assert!(
        events.borrow().contains(&EvalRunsEvent::AgentRunEnded {
            resource_id: resource()
        }),
        "{:?}",
        events.borrow()
    );
}

/// The person's own run is never taken for an agent's, even while the lane names it.
#[gpui::test]
fn the_persons_own_run_is_not_replaced_by_the_lane(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (lane_moved, lane) = async_channel::bounded(1);
    *library.lane.borrow_mut() = Some(lane);
    let (runs, _) = eval_runs(&library, cx);
    let _ends = library.queue_run("run-1");
    assert!(runs.update(cx, |runs, cx| runs.start(update_check(), cx)));
    cx.run_until_parked();
    let mut own = agent_run(None);
    own.run_id = run_id_of("run-1");
    own.label.started_by = None;
    *library.running.borrow_mut() = Some(own);
    let _ = lane_moved.try_send(());
    cx.run_until_parked();
    runs.read_with(cx, |runs, _| {
        let run = runs
            .current()
            .unwrap_or_else(|| panic!("the person's run goes"));
        assert_eq!(run.started_by, None);
    });
}
