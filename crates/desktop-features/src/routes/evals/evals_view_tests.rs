use std::collections::BTreeMap;

use super::*;
use crate::actions::ShowEvals;
use crate::routes::evals::evals_presenters::tests::{
    card, case, case_id, model, named, overview_of, resource, revision, summary,
};
use crate::routes::evals::evals_presenters::{EvalsPage, evals_page};
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{
    TempLibrary, advance_quietly, click, drawn, fault_in, open_library, settle, settle_library,
    shell_window,
};
use desktop_ui::rendered_node;
use domain::eval_result::{GraderFailure, TrialOutcome};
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

/// Evals, delivering to Claude Code and Codex, the harnesses its runs use.
fn show_evals(shell: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) -> Entity<EvalsView> {
    cx.update(|_, cx| {
        crate::test_harness::deliver_to(&[HarnessId::ClaudeCode, HarnessId::Codex], cx);
    });
    shell.update_in(cx, |shell, window, cx| {
        shell.show_evals(&ShowEvals, window, cx);
    });
    settle(cx);
    evals_view(shell, cx)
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

#[gpui::test]
fn see_a_try_opens_the_failing_harness_s_tries(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_of(vec![two_harness_skill()]), 0, cx);
        view.select(resource("frontend-design"), cx);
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

#[gpui::test]
fn a_read_keeps_the_selection_or_returns_to_overview(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    assert_eq!(selected(&view, cx), None, "starts on overview");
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
    assert_eq!(selected(&view, cx), None, "gone: returns to overview");
    assert_eq!(page(&view, cx).selected(), None);
}

#[gpui::test]
fn opening_a_sheet_selects_its_skill(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    assert_eq!(selected(&view, cx), None);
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

fn set_up(cx: &mut VisualTestContext) {
    use runtime::preferences::eval_setup::{EvalModel, EvalSetup};
    let sonnet = model("sonnet");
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

/// Set up evals names each model menu for what it chooses: the harness row's menu and the
/// drafting menu, both on Claude Code, never share a name.
#[gpui::test]
fn set_up_evals_names_each_model_menu_apart(cx: &mut gpui::TestAppContext) {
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
    let menu_name = |id: &'static str, cx: &mut VisualTestContext| {
        cx.update(|window, _| rendered_node(window, id).label().map(str::to_owned))
    };
    assert_eq!(
        (
            menu_name("eval-setup-model-claude-code", cx),
            menu_name("eval-setup-drafting-change", cx),
        ),
        (
            Some("Model for Claude Code".to_owned()),
            Some("Model for drafting and judging".to_owned()),
        )
    );
}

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

#[gpui::test]
fn a_check_switched_on_before_setup_waits_for_it(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
        view.select(resource("alpha"), cx);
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

#[gpui::test]
fn an_overview_read_before_a_check_is_saved_never_reverts_it(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = open_library(cx, &library);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
        view.select(resource("alpha"), cx);
        view.set_check(CheckKind::OnSave, CheckSwitch::On, cx);
        view.receive(view.generation, 0, Ok(three_skills()), cx);
        view.set_check(CheckKind::BeforeUpdate, CheckSwitch::On, cx);
        let checks = view.selected_card().map(|card| &card.checks);
        assert_eq!(
            checks.map(|checks| (checks.on_save, checks.before_update)),
            Some((CheckSwitch::On, CheckSwitch::On))
        );
    });
}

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
    view.update_in(cx, |view, window, cx| {
        assert!(view.sheet_cancelled(window, cx));
    });
    settle(cx);
    let route = shell.read_with(cx, |shell, cx| shell.shell_state().read(cx).route());
    assert_eq!(route, Route::Skills);
}

/// Escape and Cancel close a sheet that holds nothing, and ask first about cases that were
/// written or drafted and not saved.
#[gpui::test]
fn escape_asks_before_dropping_unsaved_cases(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    let open = |view: &Entity<EvalsView>, cx: &VisualTestContext| {
        view.read_with(cx, |view, _| view.sheet().cloned())
    };
    for written in [false, true] {
        view.update_in(cx, |view, window, cx| {
            view.open_sheet(&resource("gamma"), window, cx);
        });
        settle(cx);
        let sheet = open(&view, cx).unwrap_or_else(|| panic!("the sheet is open"));
        let window = crate::test_harness::topmost_sheet(cx)
            .unwrap_or_else(|| panic!("the sheet has a window"));
        window
            .update(cx, |_, window, cx| {
                sheet.update(cx, |sheet, cx| {
                    sheet.write_own(window, cx);
                    if written {
                        sheet.model.cases.set_prompt(
                            crate::routes::evals::eval_sheet::CaseSection::Should,
                            0,
                            "Review this change",
                        );
                    }
                });
            })
            .unwrap_or_else(|error| panic!("{error}"));
        settle(cx);
        let escape = |cx: &mut VisualTestContext| {
            cx.cx.dispatch_keystroke(
                window,
                gpui::Keystroke::parse("escape").unwrap_or_else(|error| panic!("{error}")),
            );
            settle(cx);
        };
        escape(cx);
        assert_eq!(cx.has_pending_prompt(), written, "written: {written}");
        if written {
            assert!(open(&view, cx).is_some(), "it stays until answered");
            cx.simulate_prompt_answer("Keep editing");
            settle(cx);
            assert_eq!(
                open(&view, cx)
                    .map(|sheet| sheet.read_with(cx, |sheet, _| sheet.model.save_count())),
                Some(1)
            );
            escape(cx);
            cx.simulate_prompt_answer("Discard changes");
            settle(cx);
        }
        assert!(open(&view, cx).is_none(), "written: {written}");
        assert!(crate::test_harness::topmost_sheet(cx).is_none());
    }
}

fn failed_run() -> Result<EvalRunFinished, EvalRunFailure> {
    Err(EvalRunFailure {
        kind: EvalRunFailureKind::Plan,
        detail: "no harness can run".to_owned(),
    })
}

#[gpui::test]
fn how_a_run_ended_is_said_on_its_own_skill_only(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
        view.select(resource("beta"), cx);
        view.finished(
            resource("alpha"),
            domain::eval_run::EvalTrigger::Manual,
            &failed_run(),
            cx,
        );
    });
    for (skill, says) in [("beta", false), ("alpha", true), ("gamma", false)] {
        view.update(cx, |view, cx| view.select(resource(skill), cx));
        settle(cx);
        let notice = cx.update(|window, cx| {
            _ = window.draw(cx);
            gpui_base::test_support::find(window, &[], &"evals-run-notice".into()).is_some()
        });
        assert_eq!(notice, says, "{skill}");
    }
}

/// A run that ends while Kitling is in the background selects its skill. A question still open
/// about the skill selected before must not then be answered for this one.
#[gpui::test]
fn a_run_ending_in_the_background_ends_the_question_about_another_skill(
    cx: &mut gpui::TestAppContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = open_library(cx, &library);
    set_up(cx);
    let view = show_evals(&shell, cx);
    cx.deactivate_window();
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
        view.select(resource("alpha"), cx);
        view.ask_automatic_run(CheckKind::OnSave, cx);
        assert!(view.asking.is_some());
        view.finished(
            resource("beta"),
            domain::eval_run::EvalTrigger::Manual,
            &failed_run(),
            cx,
        );
        view.receive(view.generation, 0, Ok(three_skills()), cx);
        assert_eq!(view.selected, Some(resource("beta")));
        view.turn_on_automatic_run(cx);
        let on = view.overview.as_deref().map_or_default(|overview| {
            overview
                .skills
                .iter()
                .filter(|card| card.checks.on_save == CheckSwitch::On)
                .map(|card| card.name.clone())
                .collect::<Vec<_>>()
        });
        assert_eq!(on, [] as [String; 0]);
    });
}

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

#[gpui::test]
fn move_try_stays_inside_the_test_s_tries(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_of(vec![two_harness_skill()]), 0, cx);
        view.select(resource("frontend-design"), cx);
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
    view.update(cx, |view, cx| view.select(resource("beta"), cx));
    let selected = page(&view, cx);
    assert!(!Rc::ptr_eq(&read, &selected));
    assert_eq!(selected.selected().map(ResourceId::as_str), Some("beta"));
    view.update(cx, |view, cx| view.select(resource("beta"), cx));
    assert!(
        Rc::ptr_eq(&selected, &page(&view, cx)),
        "the same selection derives nothing"
    );
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "evals-inspector").label(),
            selected
                .inspector
                .as_ref()
                .map(|inspector| inspector.region_label.as_ref())
        );
    });
}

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
    let first = overview.skills.first().map(|card| card.resource_id.clone());
    view.update(cx, |view, cx| {
        let runs = cx.new(|cx| EvalRuns::new(library, cx));
        view.follow_runs(runs, cx);
        view.show_overview_for_test(overview, 0, cx);
        if let Some(first) = first {
            view.select(first, cx);
        }
    });
    settle(cx);
    (view, started, cx)
}

fn popover_open(view: &Entity<EvalsView>, cx: &VisualTestContext) -> bool {
    view.read_with(cx, |view, _| view.run_popover.is_some())
}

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
            Some("Triggers 5 of 6 so far, Task 1 of 1 so far")
        );
        rendered_node(window, "evals-finish-run")
    });
    assert_eq!(finish.label(), Some("Finish run (6 trials)"));
    click("evals-finish-run", cx);
    settle(cx);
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
    settle(cx);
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
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view
            .run_popover
            .as_ref()
            .map(|open| open.choices.depth)),
        Some(Depth::Standard)
    );
    assert!(started.borrow().is_empty(), "nothing started");
}

#[gpui::test]
fn run_eval_opens_the_popover_and_starts_nothing_alone(cx: &mut gpui::TestAppContext) {
    let tested = card(summary(Some(86), None, Vec::new()), true);
    let (view, started, cx) = recording_view(overview_of(vec![tested]), cx);
    click("evals-run", cx);
    settle(cx);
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
    settle(cx);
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

#[gpui::test]
fn run_n_trials_starts_the_chosen_run(cx: &mut gpui::TestAppContext) {
    use crate::routes::evals::run_popover::{CaseChoice, Depth};
    let mut tested = card(summary(Some(86), None, Vec::new()), true);
    tested.failed_cases = vec![case_id("task-1")];
    let (view, started, cx) = recording_view(overview_of(vec![tested]), cx);
    click("evals-run", cx);
    settle(cx);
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
    let skill_id = skill.resource_id.clone();
    view.update(cx, |view, cx| {
        view.follow_runs(runs, cx);
        view.show_overview_for_test(overview_of(vec![skill]), 0, cx);
        view.select(skill_id, cx);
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
        crate::test_harness::deliver_to(&[HarnessId::ClaudeCode, HarnessId::Codex], cx);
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

fn untested(name: &str) -> engine::eval_overview::UntestedSkill {
    engine::eval_overview::UntestedSkill {
        resource_id: resource(name),
        name: name.to_owned(),
        head: Some((revision('c'), 1)),
        quality: Vec::new(),
    }
}

#[gpui::test]
fn empty_picker_page_filters_skills_and_opens_sheet(cx: &mut gpui::TestAppContext) {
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
    let search = view.read_with(cx, |view, _| {
        view.picker_search
            .clone()
            .unwrap_or_else(|| panic!("the empty page draws the search field"))
    });
    cx.update(|window, cx| {
        gpui::Focusable::focus_handle(search.read(cx), cx).focus(window, cx);
    });
    cx.simulate_input("sql");
    settle(cx);
    assert!(
        drawn(desktop_ui::keyed_id("evals-picker-row", "sql-review"), cx),
        "matching skill stays visible"
    );
    assert!(
        !drawn(desktop_ui::keyed_id("evals-picker-row", "code-review"), cx),
        "non-matching skill is filtered out"
    );

    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(
        view.read_with(cx, |view, _| view.sheet.is_some()),
        "Return opens the first matching skill's sheet"
    );
}

#[gpui::test]
fn a_long_picker_draws_the_rows_near_what_shows(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    let row = |index: usize| {
        desktop_ui::keyed_id("evals-picker-row", format!("skill-{index:03}").as_str())
    };
    view.update(cx, |view, cx| {
        let mut overview = EvalOverview {
            untested: (0..501)
                .map(|index| untested(&format!("skill-{index:03}")))
                .collect(),
            ..overview_of(Vec::new())
        };
        overview.loads.insert(
            resource("skill-500"),
            engine::eval_overview::RecentLoads { week: 5, month: 5 },
        );
        view.show_overview_for_test(overview, 0, cx);
    });
    let drawn_rows = |cx: &mut VisualTestContext| {
        settle(cx);
        cx.update(|window, _| crate::test_harness::keyed_rows("evals-picker-row", window).len())
    };
    let count = drawn_rows(cx);
    assert!(count < 100, "{count} rows drawn");
    assert!(
        drawn(row(0), cx) && drawn(row(499), cx),
        "its ends are drawn"
    );
    assert!(!drawn(row(250), cx));

    let first = cx.update(|window, _| rendered_node(window, row(0)).bounds());
    cx.simulate_event(gpui::ScrollEvent {
        position: first.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), first.size.height * -250.)),
        ..Default::default()
    });
    assert!(drawn_rows(cx) < 100);
    assert_eq!(
        cx.update(|window, _| rendered_node(window, row(250)).bounds().origin),
        first.origin,
        "250 rows down, row 250 is where row 0 was"
    );

    let search = view.read_with(cx, |view, _| {
        view.picker_search
            .clone()
            .unwrap_or_else(|| panic!("the empty page draws the search field"))
    });
    cx.update(|window, cx| {
        gpui::Focusable::focus_handle(search.read(cx), cx).focus(window, cx);
    });
    cx.simulate_input("SKILL-25");
    assert_eq!(drawn_rows(cx), 10, "any case matches");
    assert!(drawn(row(250), cx));
    for _ in 0..2 {
        cx.simulate_keystrokes("backspace");
    }
    cx.simulate_input("500");
    assert_eq!(drawn_rows(cx), 1);
    assert!(drawn(row(500), cx), "a search finds a suggested skill");
}

/// The keys, among `ids`, of the elements Tab reaches from here, each seen whole on the page.
fn tabbed_through(
    ids: &[gpui::ElementId],
    scroll: &gpui::ScrollHandle,
    cx: &mut VisualTestContext,
) -> Vec<gpui::ElementId> {
    let mut reached: Vec<gpui::ElementId> = Vec::new();
    for _ in 0..ids.len() + 40 {
        desktop_ui::press(cx, "tab");
        settle(cx);
        settle(cx);
        let page = scroll.bounds();
        let focused = cx.update(|window, _| {
            ids.iter()
                .filter_map(|id| Some((id, gpui_base::test_support::find(window, &[], id)?)))
                .find(|(_, node)| node.focused() == Some(true))
                .map(|(id, node)| (id.clone(), node.bounds()))
        });
        if let Some((id, bounds)) = focused {
            assert!(
                bounds.top() >= page.top() && bounds.bottom() <= page.bottom(),
                "{id:?} at {bounds:?} is outside {page:?}"
            );
            reached.push(id);
        }
        if reached.len() == ids.len() {
            break;
        }
    }
    reached
}

#[gpui::test]
fn the_keyboard_reaches_every_skill_of_the_picker_and_opens_it(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        let mut overview = EvalOverview {
            untested: (0..101)
                .map(|index| untested(&format!("skill-{index:03}")))
                .collect(),
            ..overview_of(Vec::new())
        };
        overview.loads.insert(
            resource("skill-100"),
            engine::eval_overview::RecentLoads { week: 5, month: 5 },
        );
        view.show_overview_for_test(overview, 0, cx);
    });
    settle(cx);
    cx.update(|window, cx| view.read(cx).focus.clone().focus(window, cx));
    let skills = std::iter::once(desktop_ui::keyed_id("evals-picker-suggested", "skill-100"))
        .chain((0..100).map(|index| {
            desktop_ui::keyed_id("evals-picker-row", format!("skill-{index:03}").as_str())
        }))
        .collect::<Vec<_>>();
    let scroll = view.read_with(cx, |view, _| view.picker_scroll.clone());
    assert_eq!(tabbed_through(&skills, &scroll, cx), skills);

    let opened = |cx: &VisualTestContext| view.read_with(cx, |view, _| view.sheet.is_some());
    for key in ["enter", "space"] {
        assert!(!opened(cx));
        desktop_ui::press(cx, key);
        settle(cx);
        assert!(opened(cx), "{key} opens the last skill's sheet");
        view.update(cx, |view, cx| {
            if let Some(dialog) = view.sheet_dialog.take() {
                dialog.close(cx);
            }
            view.sheet = None;
            view.close_detail(cx);
        });
        settle(cx);
    }
}

#[gpui::test]
fn empty_picker_page_renders_suggested_cards_and_opens_sheet_on_click(
    cx: &mut gpui::TestAppContext,
) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        let mut overview = EvalOverview {
            untested: vec![untested("rust-review"), untested("sql-review")],
            ..overview_of(Vec::new())
        };
        overview.loads.insert(
            resource("rust-review"),
            engine::eval_overview::RecentLoads { week: 5, month: 5 },
        );
        view.show_overview_for_test(overview, 0, cx);
    });
    settle(cx);

    assert!(
        drawn(
            desktop_ui::keyed_id("evals-picker-suggested", "rust-review"),
            cx
        ),
        "recently used skill renders in Suggested cards"
    );
    assert!(
        drawn(desktop_ui::keyed_id("evals-picker-row", "sql-review"), cx),
        "remaining skill renders in All skills list"
    );

    click(
        desktop_ui::keyed_id("evals-picker-suggested", "rust-review"),
        cx,
    );
    settle(cx);
    assert!(
        view.read_with(cx, |view, _| view.sheet.is_some()),
        "clicking a Suggested card opens its sheet"
    );
}

#[gpui::test]
fn overview_cards_open_detail_and_back_returns_to_overview(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    settle(cx);
    assert_eq!(selected(&view, cx), None, "starts on overview");
    click(desktop_ui::keyed_id("evals-row", "beta"), cx);
    settle(cx);
    assert_eq!(selected(&view, cx).as_deref(), Some("beta"));
    click("evals-back", cx);
    settle(cx);
    assert_eq!(selected(&view, cx), None, "back returns to overview");
}

#[gpui::test]
fn the_keyboard_reaches_every_skill_with_evals_and_opens_it(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    set_up(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    settle(cx);
    cx.update(|window, cx| view.read(cx).focus.clone().focus(window, cx));
    let rows = cx.update(|window, _| crate::test_harness::keyed_rows("evals-row", window));
    assert_eq!(rows.len(), 3);
    let mut reached = Vec::new();
    for _ in 0..40 {
        desktop_ui::press(cx, "tab");
        settle(cx);
        reached.extend(cx.update(|window, _| {
            rows.iter()
                .find(|row| rendered_node(window, (*row).clone()).focused() == Some(true))
                .cloned()
        }));
        if reached.len() == rows.len() {
            break;
        }
    }
    assert_eq!(reached, rows);
    desktop_ui::press(cx, "space");
    settle(cx);
    let opened = selected(&view, cx).unwrap_or_else(|| panic!("Space opens the last row"));
    assert_eq!(
        rows.last(),
        Some(&desktop_ui::keyed_id("evals-row", opened))
    );
}

/// A busy Library is asked again quietly: the page goes on loading, then shows what it read.
#[gpui::test]
fn a_busy_overview_is_read_again_quietly(cx: &mut gpui::TestAppContext) {
    use desktop_app::verify_faults::{FaultAnswer, ReadFault};
    use engine::commands::OperationKind;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = open_library(cx, &library);
    set_up(cx);
    // The window's runs read the overview too.
    fault_in(
        &[ReadFault::new(OperationKind::ReadEvalSkills, FaultAnswer::Busy).times(3)],
        cx,
    );
    show_evals(&shell, cx);
    settle_library(cx);
    assert!(drawn("evals-loading", cx), "the first answer is busy");
    advance_quietly(&["evals-error"], 40, cx);
    assert!(!drawn("evals-loading", cx), "the page shows");
}

#[gpui::test]
fn a_failed_first_read_offers_try_again(cx: &mut gpui::TestAppContext) {
    use desktop_app::verify_faults::{FaultAnswer, ReadFault};
    use engine::commands::OperationKind;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = open_library(cx, &library);
    set_up(cx);
    let overview = |answer| ReadFault::new(OperationKind::ReadEvalSkills, answer);
    fault_in(&[overview(FaultAnswer::Fail)], cx);
    show_evals(&shell, cx);
    settle_library(cx);
    assert!(drawn("evals-error", cx));

    fault_in(&[overview(FaultAnswer::Hold)], cx);
    click("evals-retry", cx);
    settle_library(cx);
    assert!(!drawn("evals-error", cx), "retrying clears the error");
    assert!(drawn("evals-loading", cx), "and shows the read running");
}

/// Use this version on an attempt Evals lists publishes it under its own skill's name, whatever
/// the Library has selected.
#[gpui::test]
fn using_an_attempt_from_evals_names_the_attempt_s_skill(cx: &mut gpui::TestAppContext) {
    crate::test_harness::check((|| {
        let library = TempLibrary::new()?;
        let selected = library.create_skill("Alpha", "# Alpha")?;
        let tried = library.create_skill("Beta", "# Beta")?;
        let head = library.head(&tried)?;
        storage::authoring::ResourceAuthoring::default().save_attempt(
            library.path(),
            domain::inputs::UpdateResourceInput {
                id: tried.clone(),
                name: "Beta".into(),
                description: String::new(),
                content: "# Beta, tried".into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
            &domain::lineage::Precondition::Head(head),
            "agent:claude-code",
        )?;
        let (shell, cx) = open_library(cx, &library);
        crate::test_harness::select(&shell, &selected, cx);
        let history = shell.read_with(cx, |shell, cx| {
            shell.resource_route.read(cx).version_history().clone()
        });
        history.update(cx, |history, cx| {
            history.open_attempts(tried.clone(), "Beta".into(), cx);
        });
        settle_library(cx);
        let agent = history.read_with(cx, |history, _| {
            history
                .selected_item()
                .and_then(|item| item.attempt.as_ref())
                .map(|attempt| attempt.agent.clone())
        });
        let agent = agent.ok_or("Evals opens the newest attempt")?;
        history.update(cx, |_, cx| {
            cx.emit(crate::routes::resources::version_history::VersionHistoryEvent::UseVersion);
        });
        settle_library(cx);
        assert_eq!(
            library.revision_count(&tried)?,
            2,
            "the attempt is published"
        );
        let expected = crate::routes::resources::resource_route::version_restore::restore_notice(
            "Beta",
            crate::routes::resources::resource_route::version_restore::AfterRestore::Undo,
            Some(&agent),
            None,
        );
        crate::test_harness::redraw(cx);
        let alerts = cx.update(|window, _| {
            gpui_base::test_support::snapshots(window)
                .iter()
                .filter(|node| node.role() == Some(gpui::Role::Alert))
                .filter_map(|node| node.label().map(str::to_owned))
                .collect::<Vec<_>>()
        });
        assert_eq!(alerts, [expected]);
        Ok(())
    })());
}

/// Set up evals, and its harness list, never shows without a harness turned on and a skill: the
/// empty state comes first, before Setup, while no harness is chosen, and with no skill.
#[gpui::test]
fn the_empty_state_comes_before_set_up_evals(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    cx.update(|_, cx| {
        desktop_app::eval_harnesses::EvalHarnesses::install_fixed(
            vec![(HarnessId::ClaudeCode, "2.1.330")],
            cx,
        );
    });
    let view = show_evals(&shell, cx);
    let shown = |cx: &mut VisualTestContext| {
        let title = cx.update(|window, cx| {
            _ = window.draw(cx);
            gpui_base::test_support::find(window, &[], &"evals-empty-state-title".into())
                .and_then(|node| node.label().map(str::to_owned))
        });
        let form = view.read_with(cx, |view, _| view.setup.is_some());
        (title, form)
    };
    // (confirmed, turned on, overview) => (empty state's title, Set up evals shown)
    for ((confirmed, turned_on, overview), expected) in [
        (
            (false, vec![], three_skills()),
            (Some("Choose your AI harnesses"), false),
        ),
        (
            (true, vec![], three_skills()),
            (Some("No AI harness chosen"), false),
        ),
        (
            (true, vec![HarnessId::ClaudeCode], EvalOverview::default()),
            (Some("No skills to evaluate yet"), false),
        ),
        (
            (true, vec![HarnessId::ClaudeCode], three_skills()),
            (None, true),
        ),
    ] {
        cx.update(|_, cx| {
            drop(preference_writer::change_setup(
                preference_writer::SetupPreferenceChange::Harnesses {
                    confirmed,
                    enabled_mask: engine::harness_catalog::harnesses_to_mask(
                        turned_on.iter().copied(),
                    ),
                    offered_mask: 0,
                },
                cx,
            ));
        });
        view.update(cx, |view, cx| {
            view.show_overview_for_test(overview, 0, cx);
        });
        settle(cx);
        assert_eq!(
            shown(cx),
            (expected.0.map(str::to_owned), expected.1),
            "confirmed {confirmed}, turned on {turned_on:?}"
        );
        if expected.0.is_some() {
            // It fills the page under the toolbar, so its content centres there.
            cx.update(|window, _| {
                let page = rendered_node(window, "evals-route").bounds();
                let empty = rendered_node(window, "evals-empty-state").bounds();
                assert_eq!(empty.bottom(), page.bottom(), "{confirmed}, {turned_on:?}");
            });
        }
    }
}

/// Set up evals offers only the harnesses turned on: Codex, installed but off, is not listed.
#[gpui::test]
fn set_up_evals_lists_only_harnesses_turned_on(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    cx.update(|_, cx| {
        desktop_app::eval_harnesses::EvalHarnesses::install_fixed(
            vec![
                (HarnessId::ClaudeCode, "2.1.330"),
                (HarnessId::Codex, "0.98"),
            ],
            cx,
        );
    });
    let view = show_evals(&shell, cx);
    cx.update(|_, cx| crate::test_harness::deliver_to(&[HarnessId::ClaudeCode], cx));
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    settle(cx);
    let setup = setup_view(&view, cx).unwrap_or_else(|| panic!("Set up evals shows"));
    let listed = setup.read_with(cx, |setup, _| match &setup.page {
        super::super::eval_setup::SetupPage::Form(form) => {
            form.rows.iter().map(|row| row.harness).collect::<Vec<_>>()
        }
        other => panic!("the form shows, not {other:?}"),
    });
    assert_eq!(listed, [HarnessId::ClaudeCode]);
}

#[gpui::test]
fn a_change_is_sent_while_another_one_is_in_flight(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        let mutations = view.library.read(cx).mutation_state().clone();
        let _outstanding = mutations.update(cx, MutationState::begin);
        view.submit(
            resource("resource:held"),
            LibraryMutation::UseSourceVersion {
                resource_id: resource("resource:held"),
            },
            cx,
        );
        assert!(
            view.notice.is_some(),
            "it was submitted, and without a Library it says why nothing changed"
        );
    });
}

#[gpui::test]
fn another_skill_starts_on_its_own_cases_tab(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
        let ids = view.overview.as_deref().map_or_default(|overview| {
            overview
                .skills
                .iter()
                .map(|card| card.resource_id.clone())
                .collect::<Vec<_>>()
        });
        view.select(ids[0].clone(), cx);
        view.open.tests = Some(false);
        view.select(ids[0].clone(), cx);
        assert_eq!(view.open.tests, Some(false), "the same skill keeps it");
        view.select(ids[1].clone(), cx);
        assert_eq!(view.open.tests, None);
    });
}

#[gpui::test]
fn a_setup_that_could_not_be_stored_says_so_on_the_page(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    set_up(cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    settle(cx);
    assert!(!drawn("evals-setup-error-notice", cx));
    cx.update(|_, cx| {
        let setup = preference_writer::current_eval_setup(cx)
            .0
            .unwrap_or_else(|| panic!("evals are set up"));
        preference_writer::set_eval_setup_with(setup, cx, |_| Err("The disk is full.".to_owned()))
            .detach();
    });
    settle(cx);
    assert!(drawn("evals-setup-error-notice", cx));
}
