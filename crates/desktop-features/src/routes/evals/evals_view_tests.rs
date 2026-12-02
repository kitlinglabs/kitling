use super::*;
use crate::actions::ShowEvals;
use crate::routes::evals::evals_presenters::tests::{card, case, summary};
use crate::routes::evals::evals_presenters::{EvalsPage, evals_page};
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{notification_counter, settle, shell_window};
use desktop_ui::rendered_node;
use domain::eval_result::{GraderFailure, TrialOutcome};
use domain::eval_suite::CaseId;
use domain::harness::HarnessId;
use engine::eval_overview::{EvalFailure, EvalRanOn, TryComparison, TryView};
use engine::eval_statistics::{CaseChange, ChangeVerdict};
use gpui::VisualTestContext;

fn evals_view(shell: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> Entity<EvalsView> {
    shell.read_with(cx, |shell, _| {
        shell
            .evals_view
            .clone()
            .unwrap_or_else(|| panic!("visiting Evals builds its view"))
    })
}

fn show_evals(shell: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) -> Entity<EvalsView> {
    shell.update_in(cx, |shell, window, cx| {
        shell.show_evals(&ShowEvals, window, cx);
    });
    settle(cx);
    evals_view(shell, cx)
}

fn case_id(id: &str) -> CaseId {
    CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid"))
}

fn failed_try() -> TryView {
    TryView {
        trial_no: 1,
        outcome: TrialOutcome::Fail {
            failed: vec![GraderFailure {
                check: "the skill loads".to_owned(),
                observed: "the skill didn't load".to_owned(),
            }],
        },
        steps: Vec::new(),
    }
}

fn tries(id: &str, harness: HarnessId) -> TryComparison {
    TryComparison {
        case_id: case_id(id),
        harness,
        prompt: None,
        criterion: None,
        current: vec![failed_try(), failed_try()],
        baseline: Vec::new(),
    }
}

/// A skill that ran in Claude Code and Codex, where only Codex failed `asks`; the tries list
/// both harnesses' tries of `asks`, Claude Code's first.
fn two_harness_skill() -> EvalSkillCard {
    let mut card = card(
        summary(
            Some(86),
            Some(ChangeVerdict::Worse),
            vec![
                case("asks", 3, Some(3), CaseChange::Same),
                engine::eval_summary::CaseSummary {
                    harness: HarnessId::Codex,
                    ..case("asks", 0, Some(3), CaseChange::Regressed)
                },
            ],
        ),
        true,
    );
    card.ran_on.push(EvalRanOn {
        effort: None,
        harness: HarnessId::Codex,
        version: "0.140.0".to_owned(),
        model: "gpt".to_owned(),
    });
    card.failures = vec![EvalFailure {
        case_id: case_id("asks"),
        harness: HarnessId::Codex,
        outcome: failed_try().outcome,
    }];
    card.tries = vec![
        tries("asks", HarnessId::ClaudeCode),
        tries("asks", HarnessId::Codex),
    ];
    card
}

fn overview_of(cards: Vec<EvalSkillCard>) -> EvalOverview {
    EvalOverview {
        skills: cards,
        untested: Vec::new(),
        loads: std::collections::BTreeMap::new(),
        trial_stats: engine::eval_estimate::TrialStats::default(),
        context: engine::eval_reuse::RunContext::default(),
    }
}

fn named(name: &str, card: EvalSkillCard) -> EvalSkillCard {
    EvalSkillCard {
        resource_id: resource(name),
        name: name.to_owned(),
        ..card
    }
}

fn resource(name: &str) -> ResourceId {
    ResourceId::try_new(name).unwrap_or_else(|error| panic!("{error:?}: valid"))
}

/// Three tested skills, listed alpha, beta, gamma.
fn three_skills() -> EvalOverview {
    let tested = || {
        card(
            summary(
                Some(92),
                None,
                vec![case("asks", 3, None, CaseChange::NoBaseline)],
            ),
            false,
        )
    };
    overview_of(vec![
        named("gamma", tested()),
        named("alpha", tested()),
        named("beta", tested()),
    ])
}

fn selected(view: &Entity<EvalsView>, cx: &VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| {
        view.selected.as_ref().map(|id| id.as_str().to_owned())
    })
}

fn page(view: &Entity<EvalsView>, cx: &VisualTestContext) -> Rc<EvalsPage> {
    view.read_with(cx, |view, _| {
        view.page
            .clone()
            .unwrap_or_else(|| panic!("a shown overview has a page"))
    })
}

/// See a try opens the tries of the harness that failed, not the first harness's tries of a
/// test with the same name.
#[gpui::test]
fn see_a_try_opens_the_failing_harness_s_tries(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_of(vec![two_harness_skill()]), 0, cx);
    });
    settle(cx);
    let see = cx.update(|window, _| rendered_node(window, ("evals-see-try", 0_usize)));
    cx.simulate_click(see.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.viewer),
        Some(TryViewer {
            comparison: 1,
            index: 0
        })
    );
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "evals-try-viewer").label(),
            Some("Trials in Codex")
        );
    });
}

/// A read keeps the selection while its skill is still listed and moves it to the first row
/// when it is gone; the page shows the selected skill.
#[gpui::test]
fn a_read_keeps_the_selection_or_moves_it_to_the_first_row(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    assert_eq!(
        selected(&view, cx).as_deref(),
        Some("alpha"),
        "the first row"
    );
    view.update(cx, |view, cx| view.select(resource("gamma"), cx));
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    assert_eq!(
        selected(&view, cx).as_deref(),
        Some("gamma"),
        "still listed"
    );
    let mut without_gamma = three_skills();
    without_gamma.skills.retain(|card| card.name != "gamma");
    view.update(cx, |view, cx| {
        view.show_overview_for_test(without_gamma, 0, cx);
    });
    assert_eq!(
        selected(&view, cx).as_deref(),
        Some("alpha"),
        "gone: the first row"
    );
    assert_eq!(
        page(&view, cx).selected().map(ResourceId::as_str),
        Some("alpha")
    );
}

/// Opening a listed skill's sheet selects that skill, so the page behind the sheet is the
/// skill it is for.
#[gpui::test]
fn opening_a_sheet_selects_its_skill(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    assert_eq!(selected(&view, cx).as_deref(), Some("alpha"));
    view.update_in(cx, |view, window, cx| {
        view.open_sheet(&resource("gamma"), window, cx);
    });
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.sheet().is_some()));
    assert_eq!(selected(&view, cx).as_deref(), Some("gamma"));
    assert_eq!(
        page(&view, cx).selected().map(ResourceId::as_str),
        Some("gamma")
    );
}

/// More actions → Add eval in the Library opens the Evals page on that skill, so the page
/// behind its sheet is the skill the sheet is for.
#[gpui::test]
fn add_eval_from_the_library_selects_its_skill(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update_in(cx, |view, window, _| {
        view.add_eval_when_read(resource("gamma"), window);
    });
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    assert_eq!(selected(&view, cx).as_deref(), Some("gamma"));
    assert_eq!(
        page(&view, cx).selected().map(ResourceId::as_str),
        Some("gamma")
    );
}

/// Saves a setup (Claude Code on sonnet) without touching any store.
fn set_up(cx: &mut VisualTestContext) {
    use runtime::preferences::eval_setup::{EvalModel, EvalSetup};
    let sonnet = EvalModel::new("sonnet").unwrap_or_else(|error| panic!("{error}"));
    let setup = EvalSetup::new(
        BTreeMap::from([(HarnessId::ClaudeCode, sonnet)]),
        EvalModel::default_drafting(),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    cx.update(|_, cx| {
        drop(preference_writer::set_eval_setup_with(
            setup,
            cx,
            |_| Ok(()),
        ));
    });
}

fn setup_view(view: &Entity<EvalsView>, cx: &VisualTestContext) -> Option<Entity<EvalSetupView>> {
    view.read_with(cx, |view, _| {
        view.setup.as_ref().map(|(setup, _)| setup.clone())
    })
}

/// Before evals are set up the page is Set up evals; Add eval from the Library waits for it,
/// and its sheet opens once Save and continue saved a setup.
#[gpui::test]
fn add_eval_from_the_library_sets_up_evals_first(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    cx.update(|_, cx| {
        desktop_app::eval_harnesses::EvalHarnesses::install_fixed(
            vec![(HarnessId::ClaudeCode, "2.1.330")],
            cx,
        );
    });
    let view = show_evals(&shell, cx);
    view.update_in(cx, |view, window, _| {
        view.add_eval_when_read(resource("gamma"), window);
    });
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    settle(cx);
    assert!(
        view.read_with(cx, |view, _| view.sheet().is_none()),
        "the sheet waits"
    );
    let setup = setup_view(&view, cx).unwrap_or_else(|| panic!("Set up evals shows"));
    // The only harness is ticked, with no model: Save and continue says so and saves nothing.
    setup.update(cx, EvalSetupView::save);
    assert!(!cx.update(|_, cx| preference_writer::evals_set_up(cx)));
    let problems = setup.read_with(cx, |setup, _| match &setup.page {
        super::super::eval_setup::SetupPage::Form(form) => form
            .shown_problems(&|_| String::new())
            .iter()
            .map(super::super::eval_setup::SetupProblem::message)
            .collect::<Vec<_>>(),
        other => panic!("the form shows, not {other:?}"),
    });
    assert_eq!(problems, ["Choose a model for Claude Code."]);
    setup.update_in(cx, |setup, window, cx| {
        setup.pick(
            super::super::eval_setup::ModelSlot::Harness(HarnessId::ClaudeCode),
            super::super::model_picker::ModelValue {
                pick: super::super::eval_setup::ModelPick::Chosen("sonnet".to_owned()),
                effort: None,
            },
            window,
            cx,
        );
        setup.save(cx);
    });
    let saved = cx.update(|_, cx| preference_writer::current_eval_setup(cx).0);
    assert_eq!(
        saved
            .as_ref()
            .and_then(|setup| setup.model_for(HarnessId::ClaudeCode))
            .map(runtime::preferences::eval_setup::EvalModel::as_str),
        Some("sonnet")
    );
    assert!(setup_view(&view, cx).is_none(), "the page shows");
    // The read after saving answers, and the held sheet opens.
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.sheet().is_some()));
}

/// Switching a check on before evals are set up shows Set up evals and holds the check; saving
/// writes it.
#[gpui::test]
fn a_check_switched_on_before_setup_waits_for_it(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
        view.set_check(CheckKind::OnSave, CheckSwitch::On, cx);
    });
    settle(cx);
    let held = view.read_with(cx, |view, _| view.check_after_setup.clone());
    assert_eq!(
        held,
        Some((resource("alpha"), CheckKind::OnSave, CheckSwitch::On))
    );
    assert!(setup_view(&view, cx).is_some(), "Set up evals shows");
    set_up(cx);
    view.update(cx, EvalsView::setup_saved);
    assert_eq!(
        view.read_with(cx, |view, _| view.check_after_setup.clone()),
        None
    );
}

/// Cancelling a sheet opened from the Library goes back to the Library, where the person was.
#[gpui::test]
fn cancelling_add_eval_from_the_library_goes_back(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update_in(cx, |view, window, _| {
        view.add_eval_when_read(resource("gamma"), window);
    });
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.sheet().is_some()));
    view.update(cx, |view, cx| assert!(view.sheet_cancelled(cx)));
    settle(cx);
    let route = shell.read_with(cx, |shell, cx| shell.shell_state().read(cx).route());
    assert_eq!(route, Route::Resources);
}

/// A stale read's answer changes nothing.
#[gpui::test]
fn a_stale_read_is_ignored(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    let shown = page(&view, cx);
    view.update(cx, |view, cx| {
        let stale = view.generation.wrapping_sub(1);
        view.receive(stale, 0, Ok(EvalOverview::default()), cx);
    });
    assert!(Rc::ptr_eq(&shown, &page(&view, cx)));
}

/// ↑ and ↓ move the selection a row at a time and stop at either end of the list.
#[gpui::test]
fn select_by_stays_inside_the_list(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    for (step, expected) in [
        (-1, "alpha"),
        (1, "beta"),
        (1, "gamma"),
        (1, "gamma"),
        (-5, "alpha"),
        (5, "gamma"),
    ] {
        view.update(cx, |view, cx| view.select_by(step, cx));
        assert_eq!(selected(&view, cx).as_deref(), Some(expected), "{step}");
    }
}

/// ← and → move between a test's tries and stop at its first and last.
#[gpui::test]
fn move_try_stays_inside_the_test_s_tries(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_of(vec![two_harness_skill()]), 0, cx);
    });
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_try(1, window, cx)));
    for (step, expected) in [(-1, 0), (1, 1), (1, 1), (-3, 0)] {
        view.update(cx, |view, cx| view.move_try(step, cx));
        assert_eq!(
            view.read_with(cx, |view, _| view.viewer),
            Some(TryViewer {
                comparison: 1,
                index: expected
            }),
            "{step}"
        );
    }
    view.update(cx, |view, cx| view.select(resource("frontend-design"), cx));
    assert!(
        view.read_with(cx, |view, _| view.viewer.is_some()),
        "same skill: stays open"
    );
}

/// The page is derived once per read and once per new selection, never by a frame: drawing
/// again reuses it, and it equals the presenter's page for the same overview.
#[gpui::test]
fn the_page_is_derived_per_read_not_per_frame(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    let overview = three_skills();
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview.clone(), 0, cx);
    });
    settle(cx);
    let read = page(&view, cx);
    let sonnet =
        crate::routes::evals::evals_presenters::tests::setup(&[(HarnessId::ClaudeCode, "sonnet")]);
    assert_eq!(
        *read,
        evals_page(
            &overview,
            None,
            0,
            &sonnet,
            &crate::routes::evals::evals_presenters::PageRuns::idle()
        )
    );
    view.update(cx, |_, cx| cx.notify());
    settle(cx);
    assert!(
        Rc::ptr_eq(&read, &page(&view, cx)),
        "a frame derives nothing"
    );
    view.update(cx, |view, cx| view.select(resource("alpha"), cx));
    assert!(
        Rc::ptr_eq(&read, &page(&view, cx)),
        "the same selection derives nothing"
    );
    view.update(cx, |view, cx| view.select(resource("beta"), cx));
    let selected = page(&view, cx);
    assert!(!Rc::ptr_eq(&read, &selected));
    assert_eq!(selected.selected().map(ResourceId::as_str), Some("beta"));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "evals-inspector").label(),
            selected
                .inspector
                .as_ref()
                .map(|inspector| inspector.region_label.as_ref())
        );
        assert_eq!(
            rendered_node(window, desktop_ui::keyed_id("evals-row", "beta")).selected(),
            Some(true)
        );
    });
}

/// A Library that records each run it is asked to start and starts none.
pub(in crate::routes::evals) struct StartRecorder(
    pub(in crate::routes::evals) Rc<std::cell::RefCell<Vec<engine::eval_checks::EvalRunStart>>>,
);

impl desktop_app::eval_runs::EvalLibrary for StartRecorder {
    fn read_overview(
        &self,
        _: &App,
    ) -> Task<Result<EvalOverview, desktop_app::supervisor::SupervisorRequestError>> {
        Task::ready(Err(
            desktop_app::supervisor::SupervisorRequestError::Failed("no overview".to_owned()),
        ))
    }

    fn start_run(
        &self,
        start: engine::eval_checks::EvalRunStart,
        _: runtime::preferences::eval_setup::EvalSetup,
        _: runtime::evals::waits::RunBudget,
        _: &App,
    ) -> Task<Result<desktop_app::supervisor::evals::StartedEvalRun, EvalRunFailure>> {
        self.0.borrow_mut().push(start);
        Task::ready(Err(EvalRunFailure::stopped("recorded only")))
    }

    fn cancel_run(&self, _: &domain::eval_run::EvalRunId) -> bool {
        false
    }

    fn submit(
        &self,
        _: engine::mutations::LibraryMutation,
    ) -> Option<async_channel::Receiver<LibraryMutationUpdate>> {
        None
    }

    fn watch_changes(&self) -> Option<async_channel::Receiver<()>> {
        None
    }

    fn running_run(&self) -> Option<runtime::scheduling::eval_lane::RunningRun> {
        None
    }

    fn watch_lane(&self) -> Option<async_channel::Receiver<()>> {
        None
    }
}

/// A view following runs that `library` starts (and records), showing `overview`.
fn recording_view(
    overview: EvalOverview,
    cx: &mut gpui::TestAppContext,
) -> (
    Entity<EvalsView>,
    Rc<std::cell::RefCell<Vec<engine::eval_checks::EvalRunStart>>>,
    &mut VisualTestContext,
) {
    let (shell, cx) = shell_window(cx);
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    set_up(cx);
    let view = show_evals(&shell, cx);
    let started = Rc::new(std::cell::RefCell::new(Vec::new()));
    let library: Rc<dyn desktop_app::eval_runs::EvalLibrary> =
        Rc::new(StartRecorder(started.clone()));
    view.update(cx, |view, cx| {
        let runs = cx.new(|cx| EvalRuns::new(library, cx));
        view.follow_runs(runs, cx);
        view.show_overview_for_test(overview, 0, cx);
    });
    settle(cx);
    (view, started, cx)
}

fn click(id: &'static str, cx: &mut VisualTestContext) {
    let node = cx.update(|window, _| rendered_node(window, id));
    cx.simulate_click(node.bounds().center(), gpui::Modifiers::none());
    settle(cx);
}

fn popover_open(view: &Entity<EvalsView>, cx: &VisualTestContext) -> bool {
    view.read_with(cx, |view, _| view.run_popover.is_some())
}

/// A stopped run shows how far it got, and Finish run opens the popover set to exactly the
/// trials it is missing.
#[gpui::test]
fn finish_run_starts_exactly_the_missing_trials(cx: &mut gpui::TestAppContext) {
    use crate::routes::evals::evals_presenters::tests::{stopped, stopped_cells};
    use domain::eval_run::EvalRunStatus;
    use engine::eval_run::RunCells;

    let (_view, started, cx) =
        recording_view(overview_of(vec![stopped(EvalRunStatus::Interrupted)]), cx);
    let finish = cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "evals-run-stopped-line").label(),
            Some("Stopped at 7 of 13 trials.")
        );
        assert_eq!(
            rendered_node(window, "evals-run-stopped-counts").label(),
            Some("Triggers 5 of 6 so far · Task 1 of 1 so far")
        );
        rendered_node(window, "evals-finish-run")
    });
    assert_eq!(finish.label(), Some("Finish run · 6 trials"));
    click("evals-finish-run", cx);
    assert!(
        started.borrow().is_empty(),
        "the popover opens; nothing starts yet"
    );
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "evals-run-popover-finishing").label(),
            Some("The 6 trials the stopped run is missing.")
        );
        assert_eq!(
            rendered_node(window, "evals-run-popover-start").label(),
            Some("Run 6 trials")
        );
    });
    click("evals-run-popover-start", cx);
    let started = started.borrow();
    assert_eq!(started.len(), 1, "one run starts");
    assert_eq!(
        started[0].cells,
        RunCells::Only(stopped_cells().into_iter().collect())
    );
    assert_eq!(
        Some(&started[0]),
        engine::eval_checks::finish_run(&stopped(EvalRunStatus::Interrupted)).as_ref()
    );
}

/// Run standard under a quick check opens the Run popover set to Standard; it starts nothing
/// alone.
#[gpui::test]
fn run_standard_opens_the_popover_set_to_standard(cx: &mut gpui::TestAppContext) {
    use crate::routes::evals::run_popover::Depth;
    let mut quick = summary(None, None, Vec::new());
    quick.quick_check = true;
    let mut checked = card(quick, false);
    checked.summary.cases = vec![case("task-0", 1, None, CaseChange::NoBaseline)];
    checked.summary.cases[0].counts = domain::eval_result::CaseCounts::try_new(1, 1, 0)
        .unwrap_or_else(|error| panic!("{error:?}"));
    let (view, started, cx) = recording_view(overview_of(vec![checked]), cx);
    click("evals-run-standard", cx);
    assert_eq!(
        view.read_with(cx, |view, _| view
            .run_popover
            .as_ref()
            .map(|open| open.choices.depth)),
        Some(Depth::Standard)
    );
    assert!(started.borrow().is_empty(), "nothing started");
}

/// Run eval and ⌘R open the Run popover with focus in it; Cancel and Esc close it; none of
/// them starts a run. Options with no cases aren't offered.
#[gpui::test]
fn run_eval_opens_the_popover_and_starts_nothing_alone(cx: &mut gpui::TestAppContext) {
    let tested = card(summary(Some(86), None, Vec::new()), true);
    let (view, started, cx) = recording_view(overview_of(vec![tested]), cx);
    click("evals-run", cx);
    assert!(popover_open(&view, cx));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "evals-run-popover-title").label(),
            Some("Run eval on v6")
        );
        assert_eq!(
            rendered_node(window, "evals-run-popover-start").label(),
            Some("Run 12 trials")
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &("evals-run-popover-cases-option", 1usize).into()
            )
            .is_none(),
            "no case failed or changed: only All is offered"
        );
    });
    click("evals-run-popover-cancel", cx);
    assert!(!popover_open(&view, cx));

    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus, cx);
    });
    cx.simulate_keystrokes("cmd-r");
    settle(cx);
    assert!(popover_open(&view, cx), "⌘R opens it too");
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!popover_open(&view, cx), "Esc closes it");
    assert!(started.borrow().is_empty(), "nothing started");
}

/// Run N trials (or Return) starts what the popover says: the depth, cases, harnesses and
/// this run's model.
#[gpui::test]
fn run_n_trials_starts_the_chosen_run(cx: &mut gpui::TestAppContext) {
    use crate::routes::evals::run_popover::{CaseChoice, Depth};
    let mut tested = card(summary(Some(86), None, Vec::new()), true);
    tested.failed_cases = vec![case_id("task-1")];
    let (view, started, cx) = recording_view(overview_of(vec![tested]), cx);
    click("evals-run", cx);
    view.update(cx, |view, cx| {
        view.change_run_choices(
            |choices| {
                choices.depth = Depth::QuickCheck;
                choices.cases = CaseChoice::Failed;
            },
            cx,
        );
        view.choose_run_model(
            HarnessId::ClaudeCode,
            &super::super::model_picker::ModelValue {
                pick: super::super::eval_setup::ModelPick::Chosen("opus".to_owned()),
                effort: domain::eval_suite::EvalEffort::new("high").ok(),
            },
            cx,
        );
    });
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "evals-run-popover-start").label(),
            Some("Run 1 trial")
        );
    });
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(!popover_open(&view, cx));
    let started = started.borrow();
    assert_eq!(started.len(), 1, "Return starts the run");
    assert_eq!(started[0].depth, engine::eval_run::RunDepth::QuickCheck);
    assert_eq!(started[0].cases, [case_id("task-1")]);
    assert_eq!(started[0].harnesses, [HarnessId::ClaudeCode]);
    assert_eq!(
        started[0].models.model_for(HarnessId::ClaudeCode),
        Some("opus")
    );
    assert_eq!(
        started[0]
            .models
            .effort_for(HarnessId::ClaudeCode)
            .map(domain::eval_suite::EvalEffort::as_str),
        Some("high"),
        "this run's effort goes with its model"
    );
}

/// See a trial on a failure that landed while the run goes opens that trial's steps, listed
/// after the result's own tries.
#[gpui::test]
fn see_a_trial_opens_a_failure_while_the_run_goes(cx: &mut gpui::TestAppContext) {
    use crate::routes::evals::run_strip::tests::{live_run, shown};
    let skill = two_harness_skill();
    let runs = shown(
        &skill,
        live_run(false),
        domain::eval_run::EvalTrigger::Manual,
        cx,
    );
    let (shell, cx) = shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.follow_runs(runs, cx);
        view.show_overview_for_test(overview_of(vec![skill]), 0, cx);
    });
    settle(cx);
    let see = cx.update(|window, _| {
        let see = rendered_node(window, ("evals-run-see-try", 0_usize));
        assert_eq!(
            see.label(),
            Some("See a trial of follows conventional commits")
        );
        see
    });
    cx.simulate_click(see.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.viewer),
        Some(TryViewer {
            comparison: 2,
            index: 0
        }),
        "after the result's two tries of asks"
    );
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "evals-try-viewer").label(),
            Some("Trials in Claude Code")
        );
    });
}

#[test]
fn automatic_runs_notify_only_on_a_regression() {
    use domain::eval_run::{EvalRunStatus, EvalTrigger};
    use engine::eval_checks::{CheckResult, RunSubject};
    use engine::eval_overview::RunTook;

    let ended = |check| {
        Ok(EvalRunFinished {
            status: EvalRunStatus::Done,
            trials: 13,
            check,
            subject: RunSubject::Head,
            took: RunTook {
                duration_ms: 540_000,
                tokens: 130_000,
            },
        })
    };
    let failed = Err(EvalRunFailure {
        kind: EvalRunFailureKind::Plan,
        detail: "no harness can run".to_owned(),
    });
    let results = [
        ended(CheckResult::Regressed),
        ended(CheckResult::TooCloseDown { newly_failing: 1 }),
        ended(CheckResult::NoRegression),
        ended(CheckResult::NotCompared),
        failed,
    ];
    let said = |trigger| {
        results
            .iter()
            .map(|result| notifies(trigger, result))
            .collect::<Vec<_>>()
    };
    assert_eq!(said(EvalTrigger::Manual), [true, true, true, true, true]);
    // A measure that moved down too close to call asks the person, like a regression.
    assert_eq!(said(EvalTrigger::OnSave), [true, true, false, false, false]);
    assert_eq!(
        said(EvalTrigger::BeforeUpdate),
        [true, true, false, false, false]
    );
}

/// A probe that never answers: what a slow harness's version command looks like.
struct NeverAnswers;

impl desktop_app::eval_harnesses::HarnessProbe for NeverAnswers {
    fn probe(&self, cx: &gpui::App) -> gpui::Task<Vec<EvalHarness>> {
        cx.background_spawn(std::future::pending())
    }
}

/// What Set up evals shows: the form's harnesses with whether each is ticked, its model and
/// version; `None` while it waits on its first probe.
fn setup_rows(
    setup: &Entity<EvalSetupView>,
    cx: &VisualTestContext,
) -> Option<Vec<(HarnessId, bool, String, String)>> {
    use super::super::eval_setup::{ModelPick, SetupPage};
    setup.read_with(cx, |setup, _| match &setup.page {
        SetupPage::Form(form) => Some(
            form.rows
                .iter()
                .map(|row| {
                    let model = match &row.model {
                        ModelPick::Chosen(model) => model.clone(),
                        ModelPick::Unchosen | ModelPick::Other => String::new(),
                    };
                    (row.harness, row.ticked, model, row.version.clone())
                })
                .collect(),
        ),
        SetupPage::Checking => None,
        SetupPage::NoHarness => Some(Vec::new()),
    })
}

/// Settings › Evals never hides the saved setup behind a probe: before any probe answered it
/// shows the saved harness on its model; with nothing saved and nothing probed it waits on its
/// placeholder; and once a probe answered, a form opened later shows it at once.
#[gpui::test]
fn set_up_evals_shows_what_it_knows_before_the_probe_answers(cx: &mut gpui::TestAppContext) {
    use super::super::eval_setup::SetupMode;
    let (_, cx) = shell_window(cx);
    cx.update(|_, cx| {
        cx.set_global(desktop_app::eval_harnesses::EvalHarnesses::new(Rc::new(
            NeverAnswers,
        )));
    });
    let cold = cx.update(|_, cx| cx.new(|cx| EvalSetupView::new(None, SetupMode::Settings, cx)));
    assert_eq!(
        setup_rows(&cold, cx),
        None,
        "nothing to show yet: the placeholder"
    );

    set_up(cx);
    let saved = cx.update(|_, cx| cx.new(|cx| EvalSetupView::new(None, SetupMode::Settings, cx)));
    assert_eq!(
        setup_rows(&saved, cx),
        Some(vec![(
            HarnessId::ClaudeCode,
            true,
            "sonnet".to_owned(),
            String::new()
        )]),
        "the saved setup, before its version is known"
    );

    cx.update(|_, cx| {
        desktop_app::eval_harnesses::EvalHarnesses::install_fixed(
            vec![
                (HarnessId::ClaudeCode, "2.1.330"),
                (HarnessId::Codex, "0.98"),
            ],
            cx,
        );
        desktop_app::eval_harnesses::EvalHarnesses::warm(cx);
    });
    settle(cx);
    let probed = cx.update(|_, cx| cx.new(|cx| EvalSetupView::new(None, SetupMode::Settings, cx)));
    assert_eq!(
        setup_rows(&probed, cx),
        Some(vec![
            (
                HarnessId::ClaudeCode,
                true,
                "sonnet".to_owned(),
                "2.1.330".to_owned()
            ),
            (HarnessId::Codex, false, String::new(), "0.98".to_owned()),
        ]),
        "the probe's answer at once, as saved"
    );
}

/// A skill with no eval yet, which the picker offers.
fn untested(name: &str) -> engine::eval_overview::UntestedSkill {
    engine::eval_overview::UntestedSkill {
        resource_id: resource(name),
        name: name.to_owned(),
        head: Some((
            domain::identifiers::RevisionId::try_new(format!("sha256:{}", "c".repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}")),
            1,
        )),
        quality: Vec::new(),
    }
}

/// No skill has an eval: the page is Kit's command palette. Typing narrows it without
/// redrawing the page (the palette holds the query), and Return opens the highlighted skill.
#[gpui::test]
fn typing_in_the_picker_redraws_only_the_picker(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        let overview = EvalOverview {
            untested: vec![untested("code-review"), untested("sql-review")],
            ..overview_of(Vec::new())
        };
        view.show_overview_for_test(overview, 0, cx);
    });
    settle(cx);
    let state = view.read_with(cx, |view, _| {
        view.picker
            .clone()
            .unwrap_or_else(|| panic!("the empty page draws the picker"))
    });
    let (notifications, _subscription) = notification_counter(&view, cx);
    cx.update(|window, cx| {
        gpui::Focusable::focus_handle(state.read(cx), cx).focus(window, cx);
    });
    cx.simulate_input("sql");
    settle(cx);
    assert_eq!(notifications.get(), 0, "the page did not redraw");
    assert_eq!(state.read_with(cx, |state, _| state.matched_count()), 1);

    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(
        view.read_with(cx, |view, _| view.sheet.is_some()),
        "Return opens the highlighted skill's sheet"
    );
}

/// The list is virtual: a Library of many tested skills builds only the rows in view, and
/// moving the selection past them scrolls the selected row into view.
#[gpui::test]
fn the_list_builds_only_the_rows_in_view(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    let tested = || {
        card(
            summary(
                Some(92),
                None,
                vec![case("asks", 3, None, CaseChange::NoBaseline)],
            ),
            false,
        )
    };
    let names = (0..200)
        .map(|index| format!("skill-{index:03}"))
        .collect::<Vec<_>>();
    view.update(cx, |view, cx| {
        let cards = names.iter().map(|name| named(name, tested())).collect();
        view.show_overview_for_test(overview_of(cards), 0, cx);
    });
    settle(cx);
    let drawn = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            crate::test_harness::keyed_rows("evals-row", window)
        })
    };
    let first = drawn(cx);
    assert!(
        !first.is_empty() && first.len() < 50,
        "{} of 200 rows built",
        first.len()
    );

    view.update(cx, |view, cx| view.select_by(150, cx));
    settle(cx);
    assert_eq!(selected(&view, cx).as_deref(), Some("skill-150"));
    assert!(
        drawn(cx).contains(&desktop_ui::keyed_id("evals-row", "skill-150")),
        "the selected row scrolled into view"
    );
}
