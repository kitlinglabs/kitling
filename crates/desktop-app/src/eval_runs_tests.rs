//! `EvalRuns` against a fake Library: the test plays the run's thread through its channels.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use async_channel::{Receiver, Sender};
use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::eval_checks::{CheckResult, EvalRunStart, RunSubject};
use engine::eval_estimate::{CaseShape, TrialStats};
use engine::eval_overview::{EvalOverview, RunTook, build_overview};
use engine::eval_records::{CheckSwitch, EvalChecks, EvalSkill, EvalVersion};
use engine::mutations::LibraryMutation;
use gpui::{App, AppContext as _, Entity, Task, TestAppContext};
use runtime::evals::run::{EvalRunEvent, EvalRunFailure, EvalRunFinished};
use runtime::evals::waits::RunBudget;
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use runtime::preferences::eval_setup::{EvalModel, EvalSetup};
use runtime::scheduling::eval_lane::{RunLabel, RunningRun};

use super::{EvalLibrary, EvalRuns, EvalRunsEvent};
use crate::preference_writer::set_eval_setup_with;
use crate::supervisor::SupervisorRequestError;
use crate::supervisor::evals::StartedEvalRun;

const TOOK: RunTook = RunTook {
    duration_ms: 540_000,
    tokens: 130_000,
};

struct RunEnds {
    events: Sender<EvalRunEvent>,
    _done: Sender<()>,
}

#[derive(Default)]
struct FakeLibrary {
    overview: RefCell<Option<EvalOverview>>,
    started: RefCell<Vec<EvalRunStart>>,
    runs: RefCell<VecDeque<StartedEvalRun>>,
    cancelled: RefCell<Vec<EvalRunId>>,
    submitted: RefCell<Vec<LibraryMutation>>,
    follow_up_answer: RefCell<Option<LibraryMutationUpdate>>,
    changes: RefCell<Option<Receiver<()>>>,
    running: RefCell<Option<RunningRun>>,
    lane: RefCell<Option<Receiver<()>>>,
    setups: RefCell<Vec<EvalSetup>>,
    budgets: RefCell<Vec<RunBudget>>,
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
        budget: RunBudget,
        _: &App,
    ) -> Task<Result<StartedEvalRun, EvalRunFailure>> {
        self.started.borrow_mut().push(start);
        self.setups.borrow_mut().push(setup);
        self.budgets.borrow_mut().push(budget);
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
    fn queue_run(&self, run_id: &str) -> RunEnds {
        let (events, receiver) = async_channel::unbounded();
        let (done, done_receiver) = async_channel::bounded(1);
        self.runs.borrow_mut().push_back(StartedEvalRun {
            run_id: run_id_of(run_id),
            skipped: Vec::new(),
            first_pass: engine::eval_estimate::PlannedWork::default(),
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

fn eval_runs(
    library: &Rc<FakeLibrary>,
    cx: &mut TestAppContext,
) -> (Entity<EvalRuns>, Rc<RefCell<Vec<EvalRunsEvent>>>) {
    cx.update(|cx| drop(set_eval_setup_with(setup(), cx, |_| Ok(()))));
    unset_eval_runs(library, cx)
}

fn turn_on(harnesses: &[HarnessId], cx: &TestAppContext) {
    cx.update(|cx| {
        drop(crate::preference_writer::change_setup(
            crate::preference_writer::SetupPreferenceChange::Harnesses {
                confirmed: true,
                enabled_mask: engine::harness_catalog::harnesses_to_mask(harnesses.iter().copied()),
                offered_mask: 0,
            },
            cx,
        ));
    });
}

fn unset_eval_runs(
    library: &Rc<FakeLibrary>,
    cx: &mut TestAppContext,
) -> (Entity<EvalRuns>, Rc<RefCell<Vec<EvalRunsEvent>>>) {
    turn_on(&[HarnessId::ClaudeCode], cx);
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
    assert!(!runs.update(cx, |runs, cx| runs.start(
        update_check(),
        TrialStats::default(),
        cx
    )));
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
fn a_run_skips_a_saved_harness_turned_off(cx: &TestAppContext) {
    let model = |name: &str| EvalModel::new(name).unwrap_or_else(|error| panic!("{error}"));
    let saved = EvalSetup::new(
        BTreeMap::from([
            (HarnessId::ClaudeCode, model("sonnet")),
            (HarnessId::Codex, model("gpt-5")),
        ]),
        EvalModel::default_drafting(),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    cx.update(|cx| drop(set_eval_setup_with(saved, cx, |_| Ok(()))));
    for (turned_on, runs_in) in [
        (
            vec![HarnessId::ClaudeCode, HarnessId::Codex],
            vec![HarnessId::ClaudeCode, HarnessId::Codex],
        ),
        (vec![HarnessId::ClaudeCode], vec![HarnessId::ClaudeCode]),
        (vec![HarnessId::Cursor], vec![]),
    ] {
        turn_on(&turned_on, cx);
        assert_eq!(
            cx.update(|cx| EvalRuns::harnesses(cx)),
            runs_in,
            "turned on {turned_on:?}"
        );
    }
}

#[gpui::test]
fn a_finished_before_update_check_submits_its_follow_up(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (runs, events) = eval_runs(&library, cx);
    let ends = library.queue_run("run-1");
    let started = runs.update(cx, |runs, cx| {
        runs.start(update_check(), TrialStats::default(), cx)
    });
    assert!(started);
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
            trigger: EvalTrigger::BeforeUpdate,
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
    assert!(runs.update(cx, |runs, cx| runs.start(
        update_check(),
        TrialStats::default(),
        cx
    )));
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
        events.contains(&EvalRunsEvent::FollowUpFailed {
            resource_id: update_check().resource_id,
            error: refused,
        }),
        "{events:?}"
    );
    assert!(
        !events.contains(&EvalRunsEvent::FollowUpApplied),
        "{events:?}"
    );
}

#[gpui::test]
fn a_running_run_counts_its_trials_once_and_says_what_is_left(cx: &mut TestAppContext) {
    use domain::eval_result::TrialOutcome;
    use domain::eval_suite::{CaseId, TrialKind};
    use engine::eval_estimate::{PlannedGroup, PlannedWork, TimeLeft};
    use engine::eval_run::RunPass;
    use runtime::evals::run::{FinishedTrial, PlannedPass};

    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (runs, _) = eval_runs(&library, cx);
    let ends = library.queue_run("run-1");
    assert!(runs.update(cx, |runs, cx| runs.start(
        update_check(),
        TrialStats::default(),
        cx
    )));
    cx.run_until_parked();
    let left = |cx: &mut TestAppContext, now_ms| {
        runs.read_with(cx, |runs, _| {
            runs.current().and_then(|run| run.time_left(now_ms))
        })
    };
    assert_eq!(
        left(cx, 0),
        None,
        "nothing is left to say before the run starts"
    );

    let pass = |pass, trials| {
        EvalRunEvent::Planned(PlannedPass {
            pass,
            cases: 1,
            work: PlannedWork {
                groups: vec![PlannedGroup {
                    harness: HarnessId::ClaudeCode,
                    model: Some("sonnet".to_owned()),
                    kind: TrialKind::ShouldLoad,
                    trials,
                    judge_calls: 0,
                }],
                confirm_up_to: 0,
            },
        })
    };
    let ended = FinishedTrial {
        arm: domain::eval_result::Arm::NoSkill,
        harness: HarnessId::ClaudeCode,
        case_id: CaseId::try_new("asks").unwrap_or_else(|error| panic!("{error:?}")),
        trial_no: 1,
        kind: TrialKind::ShouldLoad,
        outcome: TrialOutcome::Pass,
        tokens: Some(2_000),
        usd_micros: None,
        duration_ms: 30_000,
        steps: Vec::new(),
    };
    for event in [
        EvalRunEvent::Begun { started_at_ms: 0 },
        pass(RunPass::First, 2),
        EvalRunEvent::TrialFinished(ended.clone()),
        pass(RunPass::Confirm, 3),
    ] {
        let _ = ends.events.try_send(event);
    }
    cx.run_until_parked();
    runs.read_with(cx, |runs, _| {
        let live = runs
            .current()
            .and_then(|run| run.live.as_ref())
            .unwrap_or_else(|| panic!("the person's run keeps its trials"));
        assert_eq!(
            (live.planned.trials(), live.finished.len(), live.pass),
            (5, 1, Some((RunPass::Confirm, 1)))
        );
        assert_eq!(live.finished, [ended]);
    });
    // Measured only by the one 30 s trial, the 4 left take 120–180 s: about 150 s.
    assert_eq!(
        left(cx, 30_000),
        Some(TimeLeft::About(std::time::Duration::from_secs(150)))
    );
    // The defaults put the five at 75–112.5 s; past 1.5 times that, no time is given.
    assert_eq!(left(cx, 170_000), Some(TimeLeft::LongerThanUsual));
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
fn an_unfinished_check_holds_the_update_until_it_is_checked_again(cx: &mut TestAppContext) {
    use engine::upstream::{FollowUpdates, PauseReason};
    let library = Rc::new(FakeLibrary::default());
    let (library_changed, watch) = async_channel::bounded(1);
    *library.changes.borrow_mut() = Some(watch);
    let waiting = |reason| {
        let mut overview = overview(EvalChecks {
            before_update: CheckSwitch::On,
            ..EvalChecks::default()
        });
        overview.skills[0].update_waiting = Some(reason);
        overview
    };
    *library.overview.borrow_mut() = Some(waiting(PauseReason::Checking));
    let ends = library.queue_run("check-1");
    let (runs, _) = eval_runs(&library, cx);
    assert_eq!(
        library
            .started
            .borrow()
            .iter()
            .map(|start| start.subject)
            .collect::<Vec<_>>(),
        [RunSubject::IncomingUpdate]
    );

    let _ = ends
        .events
        .try_send(EvalRunEvent::Finished(Ok(EvalRunFinished {
            status: EvalRunStatus::Done,
            trials: 6,
            check: CheckResult::Unfinished(engine::eval_checks::UnfinishedTrials {
                count: 3,
                how: engine::eval_checks::HowUnfinished::TimedOut,
            }),
            subject: RunSubject::IncomingUpdate,
            took: TOOK,
        })));
    drop(ends);
    cx.run_until_parked();
    assert_eq!(
        *library.submitted.borrow(),
        [LibraryMutation::SetUpstreamUpdates {
            resource_id: resource(),
            updates: FollowUpdates::Unfinished,
        }],
        "the update waits"
    );
    *library.overview.borrow_mut() = Some(waiting(PauseReason::Unfinished));
    let _ = library_changed.try_send(());
    cx.run_until_parked();
    assert_eq!(
        library.started.borrow().len(),
        1,
        "nothing starts on its own"
    );

    let _again = library.queue_run("check-2");
    runs.update(cx, |runs, _| runs.check_again(&resource()));
    *library.overview.borrow_mut() = Some(waiting(PauseReason::Checking));
    let _ = library_changed.try_send(());
    cx.run_until_parked();
    assert_eq!(
        library
            .started
            .borrow()
            .iter()
            .map(|start| start.subject)
            .collect::<Vec<_>>(),
        [RunSubject::IncomingUpdate, RunSubject::IncomingUpdate]
    );
}

#[gpui::test]
fn stop_cancels_the_run_even_while_it_is_planned(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (runs, _) = eval_runs(&library, cx);
    let ends = library.queue_run("run-1");
    runs.update(cx, |runs, cx| {
        assert!(runs.start(update_check(), TrialStats::default(), cx));
        runs.stop(cx);
    });
    cx.run_until_parked();
    assert_eq!(*library.cancelled.borrow(), [run_id_of("run-1")]);
    assert!(runs.read_with(cx, |runs, _| runs.current().is_some_and(|run| run.stopping)));
    drop(ends);
    cx.run_until_parked();
    assert!(runs.read_with(cx, |runs, _| runs.current().is_none()));
}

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
        paused: None,
    }
}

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
    let _queued = library.queue_run("run-1");
    assert!(
        runs.update(cx, |runs, cx| runs.start(
            update_check(),
            TrialStats::default(),
            cx
        )),
        "the person's run queues for the lane"
    );
    cx.run_until_parked();
    assert_eq!(runs.read_with(cx, |runs, _| runs.queued().count()), 1);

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
    runs.read_with(cx, |runs, _| {
        let run = runs
            .current()
            .unwrap_or_else(|| panic!("the queued run moved up"));
        assert_eq!(run.started_by, None);
        assert_eq!(runs.queued().count(), 0);
    });
    assert!(
        events.borrow().contains(&EvalRunsEvent::AgentRunEnded {
            resource_id: resource()
        }),
        "{:?}",
        events.borrow()
    );
}

#[gpui::test]
fn the_persons_own_run_is_not_replaced_by_the_lane(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (lane_moved, lane) = async_channel::bounded(1);
    *library.lane.borrow_mut() = Some(lane);
    let (runs, _) = eval_runs(&library, cx);
    let _ends = library.queue_run("run-1");
    assert!(runs.update(cx, |runs, cx| runs.start(
        update_check(),
        TrialStats::default(),
        cx
    )));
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

fn finished_ok() -> EvalRunEvent {
    EvalRunEvent::Finished(Ok(EvalRunFinished {
        status: EvalRunStatus::Done,
        trials: 2,
        check: CheckResult::NoRegression,
        subject: RunSubject::IncomingUpdate,
        took: TOOK,
    }))
}

#[gpui::test]
fn a_run_asked_for_while_another_goes_queues_and_goes_after_it(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (runs, events) = eval_runs(&library, cx);
    let first = library.queue_run("run-1");
    let second = library.queue_run("run-2");
    let third = library.queue_run("run-3");
    for _ in 0..3 {
        assert!(runs.update(cx, |runs, cx| runs.start(
            update_check(),
            TrialStats::default(),
            cx
        )));
    }
    cx.run_until_parked();
    let order = |cx: &mut TestAppContext| {
        runs.read_with(cx, |runs, _| {
            runs.current()
                .into_iter()
                .chain(runs.queued())
                .filter_map(|run| run.run_id.as_ref().map(|id| id.as_str().to_owned()))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(order(cx), ["run-1", "run-2", "run-3"]);
    assert_eq!(
        runs.read_with(cx, |runs, _| runs
            .last_in_line()
            .and_then(|run| run.run_id.clone())),
        Some(run_id_of("run-3"))
    );

    runs.update(cx, |runs, cx| runs.unqueue(&resource(), cx));
    assert_eq!(*library.cancelled.borrow(), [run_id_of("run-2")]);
    assert_eq!(order(cx), ["run-1", "run-3"]);
    let _ = second
        .events
        .try_send(EvalRunEvent::Finished(Err(EvalRunFailure::stopped(
            "withdrawn",
        ))));
    drop(second);
    cx.run_until_parked();
    let finished = |events: &Rc<RefCell<Vec<EvalRunsEvent>>>| {
        events
            .borrow()
            .iter()
            .filter(|event| matches!(event, EvalRunsEvent::Finished { .. }))
            .count()
    };
    assert_eq!(finished(&events), 0);

    // The queued run's thread may start before the one before it says it ended.
    let _ = third
        .events
        .try_send(EvalRunEvent::Begun { started_at_ms: 5 });
    let _ = first.events.try_send(finished_ok());
    drop(first);
    cx.run_until_parked();
    assert_eq!(order(cx), ["run-3"]);
    assert_eq!(
        runs.read_with(cx, |runs, _| runs
            .current()
            .and_then(|run| run.live.as_ref())
            .and_then(|live| live.started_at_ms)),
        Some(5)
    );
    let _ = third.events.try_send(finished_ok());
    drop(third);
    cx.run_until_parked();
    assert_eq!(order(cx), Vec::<String>::new());
    assert_eq!(finished(&events), 2);
}

/// Each run is planned on its own, so the second can be ready, and take the lane, first.
#[gpui::test]
fn the_run_that_begins_first_is_the_one_shown_and_stopped(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (runs, _events) = eval_runs(&library, cx);
    let first = library.queue_run("run-1");
    let second = library.queue_run("run-2");
    for _ in 0..2 {
        assert!(runs.update(cx, |runs, cx| runs.start(
            update_check(),
            TrialStats::default(),
            cx
        )));
    }
    cx.run_until_parked();
    let order = |cx: &mut TestAppContext| {
        runs.read_with(cx, |runs, _| {
            runs.current()
                .into_iter()
                .chain(runs.queued())
                .filter_map(|run| run.run_id.as_ref().map(|id| id.as_str().to_owned()))
                .collect::<Vec<_>>()
        })
    };
    let _ = second
        .events
        .try_send(EvalRunEvent::Begun { started_at_ms: 5 });
    cx.run_until_parked();
    assert_eq!(order(cx), ["run-2", "run-1"]);

    runs.update(cx, EvalRuns::stop);
    assert_eq!(*library.cancelled.borrow(), [run_id_of("run-2")]);
    let _ = second.events.try_send(finished_ok());
    drop(second);
    let _ = first
        .events
        .try_send(EvalRunEvent::Begun { started_at_ms: 9 });
    cx.run_until_parked();
    assert_eq!(order(cx), ["run-1"]);
}

#[gpui::test]
fn a_paused_run_says_why_and_a_raised_budget_reaches_it(cx: &mut TestAppContext) {
    use engine::eval_run::RunPause;
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let budget = std::num::NonZeroU64::new;
    cx.update(|cx| {
        drop(set_eval_setup_with(
            setup().with_run_token_budget(budget(400_000)),
            cx,
            |_| Ok(()),
        ));
    });
    let (runs, _) = unset_eval_runs(&library, cx);
    let ends = library.queue_run("run-1");
    assert!(runs.update(cx, |runs, cx| runs.start(
        update_check(),
        TrialStats::default(),
        cx
    )));
    cx.run_until_parked();
    let given = library.budgets.borrow()[0].clone();
    assert_eq!(given.get(), budget(400_000));

    let pause = RunPause::Budget { used: 400_100 };
    let _ = ends.events.try_send(EvalRunEvent::Paused {
        pause: pause.clone(),
        at_ms: 1_000,
    });
    cx.run_until_parked();
    assert_eq!(
        runs.read_with(cx, |runs, _| runs
            .current()
            .and_then(|run| run.paused.clone())),
        Some(pause)
    );
    cx.update(|cx| {
        drop(set_eval_setup_with(
            setup().with_run_token_budget(budget(1_000_000)),
            cx,
            |_| Ok(()),
        ));
    });
    cx.run_until_parked();
    assert_eq!(given.get(), budget(1_000_000));
    let _ = ends.events.try_send(EvalRunEvent::Resumed { at_ms: 2_000 });
    cx.run_until_parked();
    assert_eq!(
        runs.read_with(cx, |runs, _| runs
            .current()
            .and_then(|run| run.paused.clone())),
        None
    );
}

#[gpui::test]
fn a_stopped_before_update_check_waits_for_the_person(cx: &mut TestAppContext) {
    use engine::upstream::PauseReason;
    let library = Rc::new(FakeLibrary::default());
    let (library_changed, watch) = async_channel::bounded(1);
    *library.changes.borrow_mut() = Some(watch);
    let mut checking = overview(EvalChecks {
        before_update: CheckSwitch::On,
        ..EvalChecks::default()
    });
    checking.skills[0].update_waiting = Some(PauseReason::Checking);
    *library.overview.borrow_mut() = Some(checking);
    let ends = library.queue_run("check-1");
    let (runs, _) = eval_runs(&library, cx);
    assert_eq!(library.started.borrow().len(), 1, "the due check starts");
    let stopped = |runs: &Entity<EvalRuns>, cx: &mut TestAppContext| {
        runs.read_with(cx, |runs, _| {
            (
                runs.check_stopped(&resource()),
                runs.waiting_update(&resource())
                    .is_some_and(|waiting| waiting.check_stopped),
            )
        })
    };
    assert_eq!(stopped(&runs, cx), (false, false));

    runs.update(cx, EvalRuns::stop);
    let _ = ends
        .events
        .try_send(EvalRunEvent::Finished(Ok(EvalRunFinished {
            status: EvalRunStatus::Cancelled,
            trials: 1,
            check: CheckResult::NoRegression,
            subject: RunSubject::IncomingUpdate,
            took: TOOK,
        })));
    drop(ends);
    cx.run_until_parked();
    assert!(library.submitted.borrow().is_empty(), "no follow-up");
    assert_eq!(stopped(&runs, cx), (true, true));
    let _ = library_changed.try_send(());
    cx.run_until_parked();
    assert_eq!(
        library.started.borrow().len(),
        1,
        "nothing starts on its own"
    );
    assert_eq!(
        stopped(&runs, cx),
        (true, true),
        "still stopped after a read"
    );

    let _again = library.queue_run("check-2");
    runs.update(cx, |runs, cx| runs.restart_stopped_check(&resource(), cx));
    cx.run_until_parked();
    assert_eq!(library.started.borrow().len(), 2);
    assert_eq!(stopped(&runs, cx), (false, false));
}

#[gpui::test]
fn a_before_update_check_that_cannot_start_reads_as_stopped(cx: &mut TestAppContext) {
    use engine::upstream::PauseReason;
    let library = Rc::new(FakeLibrary::default());
    let mut checking = overview(EvalChecks {
        before_update: CheckSwitch::On,
        ..EvalChecks::default()
    });
    checking.skills[0].update_waiting = Some(PauseReason::Checking);
    *library.overview.borrow_mut() = Some(checking);
    let (runs, _) = eval_runs(&library, cx);
    assert!(runs.read_with(cx, |runs, _| runs.check_stopped(&resource())));
}

#[gpui::test]
fn a_run_going_ticks_and_a_paused_one_does_not(cx: &mut TestAppContext) {
    let library = Rc::new(FakeLibrary::default());
    *library.overview.borrow_mut() = Some(overview(EvalChecks::default()));
    let (runs, events) = eval_runs(&library, cx);
    let ticks = |events: &Rc<RefCell<Vec<EvalRunsEvent>>>| {
        events
            .borrow()
            .iter()
            .filter(|event| **event == EvalRunsEvent::Tick)
            .count()
    };
    cx.executor().advance_clock(super::LIVE_TICK * 2);
    cx.run_until_parked();
    assert_eq!(ticks(&events), 0, "idle: no tick");
    let ends = library.queue_run("run-1");
    runs.update(cx, |runs, cx| {
        assert!(runs.start(update_check(), TrialStats::default(), cx));
    });
    cx.run_until_parked();
    cx.executor().advance_clock(super::LIVE_TICK);
    cx.run_until_parked();
    cx.executor().advance_clock(super::LIVE_TICK);
    cx.run_until_parked();
    assert_eq!(ticks(&events), 2);
    let _ = ends.events.try_send(EvalRunEvent::Paused {
        pause: engine::eval_run::RunPause::Budget { used: 10 },
        at_ms: 0,
    });
    cx.run_until_parked();
    cx.executor().advance_clock(super::LIVE_TICK * 3);
    cx.run_until_parked();
    assert_eq!(ticks(&events), 2, "paused: no tick");
    drop(ends);
}
